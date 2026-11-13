/**
 * `argus-build commits` against real git repositories created per test: the local `git` binary
 * writes the history, the code under test reads it.
 */
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { main } from '../src/cli';
import {
  COMMIT_LIMITS,
  NotAGitRepositoryError,
  collectCommits,
  fitPayload,
  ownerPatternMatches,
  ownersOf,
  parseCodeowners,
  parsePatch,
  parseRaw,
  uploadCommits,
  type CommitEntry,
  type CommitsPayload,
} from '../src/commits';
import { withArgus } from '../src/next';
import { fakeServer } from './fake-server';
import { MAP, cleanup, tree } from './util';

// Every test starts dozens of git processes. Alone a test takes a second or two; next to the other
// packages' suites (`pnpm -r test`) process creation is several times slower.
vi.setConfig({ testTimeout: 60_000 });

beforeAll(() => {
  // The developer's own git configuration must not shape what the tests see.
  process.env.GIT_CONFIG_GLOBAL = '/dev/null';
  process.env.GIT_CONFIG_NOSYSTEM = '1';
});

const IDENT = { GIT_AUTHOR_NAME: 'Ada Lovelace', GIT_AUTHOR_EMAIL: 'ada@example.com', GIT_COMMITTER_NAME: 'Build Bot', GIT_COMMITTER_EMAIL: 'bot@example.com' };

function git(cwd: string, args: string[], env: Record<string, string> = {}): string {
  return execFileSync('git', ['-c', 'commit.gpgsign=false', '-c', 'init.defaultBranch=main', '-c', 'protocol.file.allow=always', ...args], {
    cwd,
    encoding: 'utf8',
    stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, ...IDENT, ...env },
  }).trim();
}

function write(root: string, files: Record<string, string | null>): void {
  for (const [rel, content] of Object.entries(files)) {
    const p = join(root, rel);
    if (content === null) {
      rmSync(p);
    } else {
      mkdirSync(dirname(p), { recursive: true });
      writeFileSync(p, content);
    }
  }
}

/** Writes the files, stages everything and commits. Returns the commit id. */
function commit(root: string, message: string, files: Record<string, string | null>, env: Record<string, string> = {}): string {
  write(root, files);
  git(root, ['add', '-A']);
  git(root, ['commit', '-q', '--allow-empty', '-m', message], env);
  return git(root, ['rev-parse', 'HEAD']);
}

const lines = (n: number, mark = ''): string => Array.from({ length: n }, (_, i) => `line ${i + 1}${mark}`).join('\n') + '\n';

function repo(files: Record<string, string> = { 'src/offer.ts': lines(30), 'README.md': 'readme\n' }): { root: string; first: string } {
  const root = tree({});
  git(root, ['init', '-q']);
  return { root, first: commit(root, 'Initial commit', files) };
}

const byPath = (c: CommitEntry | undefined, path: string) => c?.files.find((f) => f.path === path);

afterEach(cleanup);

describe('collectCommits: what a build sends', () => {
  it('lists the commits since the previous build with changed paths and line ranges, and nothing of the contents', () => {
    const { root, first } = repo();
    const second = commit(root, 'Tighten the offer limit\n\nThe body explains why and may name a customer.', {
      'src/offer.ts': lines(30).replace('line 16\n', 'line 16 changed\nline 16b\n').replace('line 3\n', ''),
      'src/new.ts': 'export const SECRET_SAUCE = 42;\n',
    });
    const third = commit(root, 'Update the readme', { 'README.md': 'readme\nmore\n' });

    const payload = collectCommits({ cwd: root, since: first });
    expect(payload).toMatchObject({ schema_version: 1, head_sha: third, base_sha: first, path_prefix: '', identity: 'name', range: { complete: true }, owners: null });
    expect(payload.commits.map((c) => c.sha)).toEqual([third, second]);
    const c = payload.commits[1]!;
    expect(c).toMatchObject({ parents: [first], subject: 'Tighten the offer limit', author: { name: 'Ada Lovelace' } });
    expect(c.committed_at).toMatch(/^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.000Z$/);
    // [new_start, new_count, old_start, old_count]: line 3 removed (old 3), old line 16 became two lines (new 15-16).
    expect(byPath(c, 'src/offer.ts')).toEqual({ path: 'src/offer.ts', change: 'modified', hunks: [[2, 0, 3, 1], [15, 2, 16, 1]] });
    expect(byPath(c, 'src/new.ts')).toEqual({ path: 'src/new.ts', change: 'added', hunks: [[1, 1, 0, 0]] });
    expect(payload.commits[0]!.files).toEqual([{ path: 'README.md', change: 'modified', hunks: [[2, 1, 1, 0]] }]);

    // Personal data and prose stay home by default: no e-mail, no committer, no message body.
    const sent = JSON.stringify(payload);
    for (const absent of ['ada@example.com', 'Build Bot', 'bot@example.com', 'may name a customer', 'SECRET_SAUCE', 'line 16 changed']) expect(sent).not.toContain(absent);
  });

  it('sends as much about authors as the identity mode says', () => {
    const { root, first } = repo();
    commit(root, 'Subject line\n\nBody text.', { 'README.md': 'x\n' });
    const one = (options: Partial<Parameters<typeof collectCommits>[0]>) => collectCommits({ cwd: root, since: first, ...options }).commits[0]!;
    expect(one({}).author).toEqual({ name: 'Ada Lovelace' });
    expect(one({ identity: 'none' }).author).toBeUndefined();
    expect(one({ identity: 'name+email' }).author).toEqual({ name: 'Ada Lovelace', email: 'ada@example.com' });
    expect(one({}).body).toBeUndefined();
    expect(one({ includeBody: true }).body).toBe('Body text.');
    expect(() => collectCommits({ cwd: root, identity: 'hash' as never })).toThrow(/unknown commit identity/);
  });

  it('reports a renamed file with its old path and a deleted file without line ranges', () => {
    const { root, first } = repo();
    mkdirSync(join(root, 'src/billing'));
    git(root, ['mv', 'src/offer.ts', 'src/billing/charge.ts']);
    const renamed = commit(root, 'Move the offer code', { 'src/billing/charge.ts': lines(30).replace('line 7\n', 'line seven\n') });
    const deleted = commit(root, 'Drop the readme', { 'README.md': null });
    const payload = collectCommits({ cwd: root, since: first });
    expect(payload.commits.map((c) => c.sha)).toEqual([deleted, renamed]);
    expect(payload.commits[1]!.files).toEqual([{ path: 'src/billing/charge.ts', old_path: 'src/offer.ts', change: 'renamed', hunks: [[7, 1, 7, 1]] }]);
    expect(payload.commits[0]!.files).toEqual([{ path: 'README.md', change: 'deleted', hunks: [] }]);
  });

  it('gives a merge its own conflict resolution and the diff against each parent', () => {
    const { root, first } = repo();
    git(root, ['checkout', '-q', '-b', 'feature']);
    const feature = commit(root, 'Feature: change line 10', { 'src/offer.ts': lines(30).replace('line 10\n', 'line 10 feature\n') });
    git(root, ['checkout', '-q', 'main']);
    const mainline = commit(root, 'Main: change line 10 and add a header', { 'src/offer.ts': `header\n${lines(30).replace('line 10\n', 'line 10 main\n')}` });
    // Both sides changed line 10: the merge conflicts and is resolved by hand.
    expect(() => git(root, ['merge', '--no-ff', '-m', 'Merge feature', 'feature'])).toThrow();
    write(root, { 'src/offer.ts': `header\n${lines(30).replace('line 10\n', 'line 10 resolved\n')}` });
    git(root, ['add', '-A']);
    git(root, ['commit', '-q', '--no-edit']);
    const merge = git(root, ['rev-parse', 'HEAD']);

    const payload = collectCommits({ cwd: root, since: first });
    expect(new Set(payload.commits.map((c) => c.sha))).toEqual(new Set([merge, mainline, feature]));
    const m = payload.commits.find((c) => c.sha === merge)!;
    expect(m.parents).toEqual([mainline, feature]);
    // What the merge itself wrote: the resolved line 11, no old side.
    expect(m.files).toEqual([{ path: 'src/offer.ts', change: 'modified', hunks: [[11, 1]] }]);
    // Against main only the resolved line differs; against the feature branch also the header main added.
    expect(m.parent_diffs).toEqual([
      { parent: mainline, files: [{ path: 'src/offer.ts', change: 'modified', hunks: [[11, 1, 11, 1]] }] },
      { parent: feature, files: [{ path: 'src/offer.ts', change: 'modified', hunks: [[1, 1, 0, 0], [11, 1, 10, 1]] }] },
    ]);
    // The merged commits carry their own changes.
    expect(byPath(payload.commits.find((c) => c.sha === feature), 'src/offer.ts')?.hunks).toEqual([[10, 1, 10, 1]]);

    // A merge without conflicts changed nothing itself.
    git(root, ['checkout', '-q', '-b', 'docs']);
    commit(root, 'Docs', { 'README.md': 'docs\n' });
    git(root, ['checkout', '-q', 'main']);
    commit(root, 'Main moves on', { 'src/other.ts': 'x\n' });
    git(root, ['merge', '-q', '--no-ff', '-m', 'Merge docs', 'docs']);
    const clean = collectCommits({ cwd: root, since: merge }).commits[0]!;
    expect(clean.parents).toHaveLength(2);
    expect(clean.files).toEqual([]);
    expect(clean.parent_diffs!.map((d) => d.files!.map((f) => f.path))).toEqual([['README.md'], ['src/other.ts']]);
  });

  it('in a shallow clone reports an incomplete range instead of failing', () => {
    const { root, first } = repo();
    const second = commit(root, 'Second', { 'src/offer.ts': lines(30, ' v2') });
    const third = commit(root, 'Third', { 'README.md': 'three\n' });
    const fourth = commit(root, 'Fourth', { 'src/offer.ts': lines(30, ' v4') });
    const clone = join(tree({}), 'clone');
    git(dirname(clone), ['clone', '-q', '--depth', '2', `file://${root}`, clone]);

    // The previous build's commit is not in the clone.
    const payload = collectCommits({ cwd: clone, candidates: [first] });
    expect(payload).toMatchObject({ head_sha: fourth, base_sha: null, range: { complete: false, reason: 'shallow_clone' } });
    expect(payload.commits.map((c) => c.sha)).toEqual([fourth, third]);
    expect(byPath(payload.commits[0], 'src/offer.ts')?.hunks).toEqual([[1, 30, 1, 30]]);
    // The commit at the edge of the clone: its real parent is named, its diff cannot be computed
    // (git would show every file as added).
    expect(payload.commits[1]).toMatchObject({ sha: third, parents: [second], files: [], diff_unavailable: 'shallow_boundary' });

    // A base that is inside the clone gives a complete range.
    const within = collectCommits({ cwd: clone, since: third });
    expect(within).toMatchObject({ base_sha: third, range: { complete: true } });
    expect(within.commits.map((c) => c.sha)).toEqual([fourth]);
    // `--since` naming a commit the clone does not have: incomplete, with the reason.
    expect(collectCommits({ cwd: clone, since: first }).range).toEqual({ complete: false, reason: 'shallow_clone' });
  });

  it('maps a monorepo subdirectory through the path prefix and keeps repository paths', () => {
    const { root, first } = repo({ 'apps/web/src/page.tsx': lines(5), 'packages/ui/button.tsx': lines(5), 'apps/web/package.json': '{}\n' });
    commit(root, 'Touch app and shared package', { 'apps/web/src/page.tsx': lines(5, '!'), 'packages/ui/button.tsx': lines(5, '!') });
    const fromApp = collectCommits({ cwd: join(root, 'apps/web'), since: first });
    expect(fromApp.path_prefix).toBe('apps/web');
    // Paths stay as the repository has them (CODEOWNERS and shared packages need that); the
    // prefix tells the server that the frame `src/page.tsx` is `apps/web/src/page.tsx`.
    expect(fromApp.commits[0]!.files.map((f) => f.path)).toEqual(['apps/web/src/page.tsx', 'packages/ui/button.tsx']);
    expect(collectCommits({ cwd: root, since: first }).path_prefix).toBe('');
    expect(collectCommits({ cwd: root, since: first, pathPrefix: '/apps/web/' }).path_prefix).toBe('apps/web');
    expect(() => collectCommits({ cwd: root, pathPrefix: '../outside' })).toThrow(/not a path inside the repository/);
  });

  it('bounds commits, files and hunks, and flags every cut', () => {
    const { root, first } = repo();
    const many: Record<string, string> = {};
    for (let i = 0; i < 6; i++) many[`gen/f${i}.ts`] = 'x\n';
    commit(root, 'Six files', many);
    // Every other line changes: 15 separate hunks.
    commit(root, 'Many hunks', { 'src/offer.ts': lines(30).replace(/line (\d+)\n/g, (m, n: string) => (Number(n) % 2 ? `line ${n} odd\n` : m)) });
    const last = commit(root, 'Last', { 'README.md': 'z\n' });

    const all = collectCommits({ cwd: root, since: first });
    expect(all.commits).toHaveLength(3);
    expect(all.commits.some((c) => c.files_truncated || c.files.some((f) => f.hunks_truncated))).toBe(false);

    const cut = collectCommits({ cwd: root, since: first, maxCommits: 2, maxFilesPerCommit: 4, maxHunksPerFile: 5 });
    expect(cut).toMatchObject({ base_sha: first, range: { complete: false, reason: 'max_commits' } });
    expect(cut.commits.map((c) => c.subject)).toEqual(['Last', 'Many hunks']);
    expect(byPath(cut.commits[1], 'src/offer.ts')).toMatchObject({ hunks_truncated: true });
    expect(byPath(cut.commits[1], 'src/offer.ts')!.hunks).toHaveLength(5);
    const files = collectCommits({ cwd: root, since: first, maxFilesPerCommit: 4 }).commits[2]!;
    expect([files.files.length, files.files_truncated]).toEqual([4, true]);
    // Options cannot ask for more than the server accepts.
    expect(collectCommits({ cwd: root, since: first, maxCommits: 10_000 }).commits).toHaveLength(3);

    // An upload over the size budget loses merge parent diffs first, then the oldest commits.
    const big: CommitsPayload = JSON.parse(JSON.stringify(all)) as CommitsPayload;
    big.commits[0]!.parent_diffs = [{ parent: first, files: [{ path: 'p'.repeat(600), change: 'modified', hunks: [] }] }];
    const size = (p: CommitsPayload) => Buffer.byteLength(JSON.stringify(p));
    const fitted = fitPayload(JSON.parse(JSON.stringify(big)) as CommitsPayload, size(big) - 300);
    expect(fitted.commits[0]!.parent_diffs).toEqual([{ parent: first, unavailable: 'payload_limit' }]);
    expect(fitted.commits).toHaveLength(3);
    const halved = fitPayload(JSON.parse(JSON.stringify(all)) as CommitsPayload, size(all) - 10);
    expect(halved.commits.map((c) => c.sha)).toEqual([last]);
    expect(halved.range).toEqual({ complete: false, reason: 'max_bytes' });
    expect(COMMIT_LIMITS.commits).toBe(500);
  });

  it('without a known previous build sends a bounded lookback, and an empty range for the same commit', () => {
    const { root, first } = repo();
    for (let i = 0; i < 5; i++) commit(root, `Change ${i}`, { 'README.md': `${i}\n` });
    const head = git(root, ['rev-parse', 'HEAD']);
    const firstBuild = collectCommits({ cwd: root, lookback: 3 });
    expect(firstBuild).toMatchObject({ base_sha: null, range: { complete: false, reason: 'no_base' } });
    expect(firstBuild.commits.map((c) => c.subject)).toEqual(['Change 4', 'Change 3', 'Change 2']);
    // The root commit has no parent: its files are additions.
    expect(collectCommits({ cwd: root, lookback: 20 }).commits.at(-1)).toMatchObject({ sha: first, parents: [] });
    expect(byPath(collectCommits({ cwd: root, lookback: 20 }).commits.at(-1), 'README.md')).toEqual({ path: 'README.md', change: 'added', hunks: [[1, 1, 0, 0]] });

    // Two releases from one commit: nothing between them, and that is a complete answer.
    expect(collectCommits({ cwd: root, since: head })).toMatchObject({ base_sha: head, commits: [], range: { complete: true } });
    // Candidates from the server: the newest one that is an ancestor of HEAD; unknown ids are skipped.
    const unknown = 'f'.repeat(40);
    expect(collectCommits({ cwd: root, candidates: [unknown, first] })).toMatchObject({ base_sha: first, range: { complete: true } });
    expect(collectCommits({ cwd: root, candidates: [unknown] }).range).toEqual({ complete: false, reason: 'base_not_found' });
    // A commit that exists but is not in HEAD's history cannot start the range.
    git(root, ['checkout', '-q', '-b', 'side', first]);
    const side = commit(root, 'Side', { 'side.txt': 's\n' });
    git(root, ['checkout', '-q', 'main']);
    expect(collectCommits({ cwd: root, since: side }).range).toEqual({ complete: false, reason: 'base_not_ancestor' });
    expect(collectCommits({ cwd: root, candidates: [side, first] }).base_sha).toBe(first);
  });

  it('passes nothing through a shell and survives unusual file names', () => {
    const { root, first } = repo();
    const marker = join(root, 'pwned');
    commit(root, 'Odd names $(touch pwned) `touch pwned`', {
      'src/with space.ts': 'a\n',
      'src/$(touch pwned).ts': 'b\n',
      'src/quote"d.ts': 'c\n',
      'src/ünï.ts': 'd\n',
      'bin/blob.bin': '\u0000\u0001\u0002binary\u0000',
    });
    // Not a commit id: never reaches git as an argument.
    for (const since of ['--upload-pack=touch pwned', '$(touch pwned)', 'HEAD; touch pwned', `${first} --output=pwned`]) {
      expect(collectCommits({ cwd: root, since }).range).toEqual({ complete: false, reason: 'base_not_found' });
    }
    const c = collectCommits({ cwd: root, since: first }).commits[0]!;
    expect(existsSync(marker)).toBe(false);
    expect(c.subject).toBe('Odd names $(touch pwned) `touch pwned`');
    expect(byPath(c, 'src/with space.ts')).toEqual({ path: 'src/with space.ts', change: 'added', hunks: [[1, 1, 0, 0]] });
    expect(byPath(c, 'src/$(touch pwned).ts')?.hunks).toEqual([[1, 1, 0, 0]]);
    expect(byPath(c, 'src/ünï.ts')?.hunks).toEqual([[1, 1, 0, 0]]);
    // git quotes this name in the patch header: the file is listed, its lines are unknown.
    expect(byPath(c, 'src/quote"d.ts')).toEqual({ path: 'src/quote"d.ts', change: 'added', hunks: [], hunks_truncated: true });
    expect(byPath(c, 'bin/blob.bin')).toEqual({ path: 'bin/blob.bin', change: 'added', hunks: [], binary: true });
  });

  it('says so when there is no repository', () => {
    const dir = tree({ 'a.txt': 'x' });
    expect(() => collectCommits({ cwd: dir })).toThrow(NotAGitRepositoryError);
    expect(() => collectCommits({ cwd: dir, git: 'definitely-not-git' })).toThrow(NotAGitRepositoryError);
  });
});

describe('diff parsing', () => {
  it('reads raw records and hunk headers, never content', () => {
    expect(parseRaw(':100644 100644 a b M\0src/a.ts\0:000000 100644 0 b A\0new file.ts\0:100644 000000 a 0 D\0gone.ts\0:100644 100644 a b R087\0old/x.ts\0new/x.ts\0')).toEqual([
      { path: 'src/a.ts', change: 'modified' },
      { path: 'new file.ts', change: 'added' },
      { path: 'gone.ts', change: 'deleted' },
      { path: 'new/x.ts', oldPath: 'old/x.ts', change: 'renamed' },
    ]);
    const patch = [
      'diff --git a/src/a.ts b/src/a.ts',
      'index 1..2 100644',
      '--- a/src/a.ts',
      '+++ b/src/a.ts',
      '@@ -3 +2,0 @@ function x() {',
      '-removed',
      '@@ -16 +15,2 @@',
      '-old',
      '+@@ -1,1 +1,1 @@ a content line that looks like a header',
      '+diff --git a/fake b/fake',
      'diff --git a/bin b/bin',
      'Binary files a/bin and b/bin differ',
    ].join('\n');
    const sections = parsePatch(patch);
    expect([...sections.keys()]).toEqual(['diff --git a/src/a.ts b/src/a.ts', 'diff --git a/bin b/bin']);
    expect(sections.get('diff --git a/src/a.ts b/src/a.ts')!.hunks).toEqual([[2, 0, 3, 1], [15, 2, 16, 1]]);
    expect(sections.get('diff --git a/bin b/bin')!.binary).toBe(true);
    // The combined diff of a merge: the last range is the merge's own version.
    expect(parsePatch('diff --cc src/a.ts\n@@@ -10,1 -11,2 +11,3 @@@\n++x')!.get('diff --cc src/a.ts')!.hunks).toEqual([[11, 3]]);
  });
});

describe('CODEOWNERS', () => {
  const FILE = [
    '# Lines starting with # are comments.',
    '*                 @org/everyone',
    '*.ts              @org/web   # inline comment',
    '/src/payments/    @org/payments lead@example.com',
    '/src/payments/generated/',
    'docs/*            @org/docs',
    'apps/             @org/apps',
    'with\\ space/*.md  @org/writers',
    '',
    '[Section]         @org/gitlab',
    '!negated.ts       @org/nobody',
    'file[0-9].ts      @org/ranges',
  ].join('\n');

  it('parses rules in file order and skips what the format does not define', () => {
    const { rules, skipped } = parseCodeowners(FILE);
    expect(rules).toEqual([
      { pattern: '*', owners: ['@org/everyone'], line: 2 },
      { pattern: '*.ts', owners: ['@org/web'], line: 3 },
      { pattern: '/src/payments/', owners: ['@org/payments', 'lead@example.com'], line: 4 },
      { pattern: '/src/payments/generated/', owners: [], line: 5 },
      { pattern: 'docs/*', owners: ['@org/docs'], line: 6 },
      { pattern: 'apps/', owners: ['@org/apps'], line: 7 },
      { pattern: 'with space/*.md', owners: ['@org/writers'], line: 8 },
    ]);
    expect(skipped).toBe(3);
    expect(parseCodeowners('\uFEFF*.js @a\r\n\r\n   \r\n').rules).toEqual([{ pattern: '*.js', owners: ['@a'], line: 1 }]);
  });

  it('gives a path to the last matching rule', () => {
    const { rules } = parseCodeowners(FILE);
    const owners = (path: string) => ownersOf(rules, path)?.owners;
    expect(owners('LICENSE')).toEqual(['@org/everyone']);
    expect(owners('src/app.ts')).toEqual(['@org/web']);
    // Later, more specific rules override `*.ts`; a rule without owners leaves the path unowned.
    expect(owners('src/payments/charge.ts')).toEqual(['@org/payments', 'lead@example.com']);
    expect(owners('src/payments/generated/api.ts')).toEqual([]);
    expect(owners('docs/readme.md')).toEqual(['@org/docs']);
    // `docs/*` does not reach into subdirectories; `apps/` matches at any depth.
    expect(owners('docs/guide/install.md')).toEqual(['@org/everyone']);
    expect(owners('packages/apps/web/page.tsx')).toEqual(['@org/apps']);
    expect(owners('with space/notes.md')).toEqual(['@org/writers']);
    expect(ownersOf([], 'a.ts')).toBeUndefined();
    // Order is the only precedence.
    expect(ownersOf([...rules].reverse(), 'src/payments/charge.ts')?.owners).toEqual(['@org/everyone']);
  });

  it('matches patterns like the server does', () => {
    const yes: [string, string][] = [['*.ts', 'a/b/c.ts'], ['/build/logs/', 'build/logs/deep/x.log'], ['/apps/web', 'apps/web/src/page.tsx'], ['**/logs', 'a/logs/x.log'], ['src/**/test.ts', 'src/test.ts'], ['/src/**', 'src/a/b.ts'], ['offer?.ts', 'src/offer1.ts'], ['Makefile', 'tools/Makefile']];
    const no: [string, string][] = [['*.ts', 'c.tsx'], ['/build/logs/', 'other/build/logs/x.log'], ['docs/*', 'docs/build/x.md'], ['/apps/web', 'apps/website/page.tsx'], ['apps/', 'apps'], ['src/*.ts', 'src/a/b.ts'], ['/', 'a.ts']];
    for (const [pattern, path] of yes) expect(ownerPatternMatches(pattern, path), `${pattern} ~ ${path}`).toBe(true);
    for (const [pattern, path] of no) expect(ownerPatternMatches(pattern, path), `${pattern} !~ ${path}`).toBe(false);
    expect(ownerPatternMatches(`${'*a'.repeat(40)}b`, 'a'.repeat(400))).toBe(false);
  });

  it('is read from the commit of the build, from the first of the usual locations', () => {
    const { root, first } = repo({ 'CODEOWNERS': '* @root\n', 'src/a.ts': 'a\n' });
    expect(collectCommits({ cwd: root, since: first }).owners).toEqual({ source: 'CODEOWNERS', rules: [{ pattern: '*', owners: ['@root'], line: 1 }], truncated: false, skipped_lines: 0 });
    commit(root, 'Owners move to .github', { '.github/CODEOWNERS': '*.ts @web\n[Docs] @docs\n' });
    expect(collectCommits({ cwd: root, since: first }).owners).toEqual({ source: '.github/CODEOWNERS', rules: [{ pattern: '*.ts', owners: ['@web'], line: 1 }], truncated: false, skipped_lines: 1 });
    // An uncommitted edit is not what the build's commit says.
    write(root, { '.github/CODEOWNERS': '* @someone-else\n' });
    expect(collectCommits({ cwd: root, since: first }).owners!.rules[0]!.owners).toEqual(['@web']);
  });
});

describe('uploadCommits and the build hook', () => {
  let stop: (() => Promise<void>) | undefined;
  afterEach(async () => {
    await stop?.();
    stop = undefined;
  });
  const start = async (opts: Parameters<typeof fakeServer>[0] = {}) => {
    const srv = fakeServer(opts);
    const url = await srv.start();
    stop = srv.stop;
    return { srv, url };
  };
  const KEY = 'argus_up_test';

  it('asks the server for the previous build, sends the range since it, and is idempotent', async () => {
    const { srv, url } = await start();
    const { root, first } = repo();
    const log: string[] = [];
    const up = (release: string, extra: Partial<Parameters<typeof uploadCommits>[0]> = {}) => uploadCommits({ url, uploadKey: KEY, release, cwd: root, log: (l) => log.push(l), ...extra });

    // First build: nothing to start from.
    expect(await up('web@1')).toMatchObject({ status: 'recorded', headSha: first, baseSha: null, complete: false, reason: 'no_base', commits: 1 });
    expect(log.join('\n')).toMatch(/commit range of release web@1 is incomplete \(no earlier build is known/);

    const second = commit(root, 'Second', { 'README.md': '2\n' });
    const third = commit(root, 'Third', { 'README.md': '3\n' });
    expect(await up('web@2', { platform: 'web' })).toMatchObject({ status: 'recorded', headSha: third, baseSha: first, complete: true, commits: 2 });
    expect(srv.commits.get('web@2')).toMatchObject({ head_sha: third, base_sha: first, platform: 'web', identity: 'name' });
    expect((srv.commits.get('web@2') as CommitsPayload).commits.map((c) => c.sha)).toEqual([third, second]);
    expect(srv.requests.filter((r) => r.includes('web%402'))).toEqual(['GET /v1/releases/web%402/commits?platform=web', 'POST /v1/releases/web%402/commits']);

    // Again: the release is recorded, nothing is listed or sent.
    const before = srv.requests.length;
    expect(await up('web@2')).toMatchObject({ status: 'already_recorded', commits: 2 });
    expect(srv.requests.slice(before)).toEqual(['GET /v1/releases/web%402/commits']);

    // The same release name from another commit is refused before anything is sent.
    commit(root, 'Fourth', { 'README.md': '4\n' });
    await expect(up('web@2')).rejects.toThrow(/already recorded as built from commit .* one release name identifies one commit/);

    // --since overrides what the server suggests; --dry-run sends nothing at all.
    const requests = srv.requests.length;
    const printed: string[] = [];
    expect(await uploadCommits({ url, uploadKey: KEY, release: 'web@3', cwd: root, since: second, dryRun: true, log: (l) => printed.push(l) })).toMatchObject({ status: 'dry_run', baseSha: second, commits: 2 });
    expect(srv.requests.length).toBe(requests);
    expect(JSON.parse(printed.join('\n'))).toMatchObject({ schema_version: 1, base_sha: second });
    await expect(up('  ')).rejects.toThrow(/release name/);
    await expect(uploadCommits({ url, uploadKey: 'wrong', release: 'web@4', cwd: root, log: () => {} })).rejects.toThrow(/HTTP 401/);
  });

  it('argus-build commits: uploads, or prints with --dry-run, and fails loudly', async () => {
    const { srv, url } = await start();
    const { root, first } = repo();
    commit(root, 'Second', { 'README.md': '2\n' });
    const out: string[] = [];
    const err: string[] = [];
    const io = { out: (t: string) => out.push(t), err: (t: string) => err.push(t), cwd: root, env: { ARGUS_URL: url, ARGUS_UPLOAD_KEY: KEY } as Record<string, string | undefined> };

    expect(await main(['commits', '--release', 'api@1', '--since', first, '--identity', 'name+email', '--include-body', '--path-prefix', 'services/api'], io)).toBe(0);
    expect(srv.commits.get('api@1')).toMatchObject({ base_sha: first, identity: 'name+email', path_prefix: 'services/api', range: { complete: true } });
    expect((srv.commits.get('api@1') as CommitsPayload).commits[0]!.author).toEqual({ name: 'Ada Lovelace', email: 'ada@example.com' });
    expect(err.join('\n')).toMatch(/commits of release api@1: 1 commit\(s\) since [0-9a-f]{12}, 0 owner rule\(s\) → recorded/);

    out.length = 0;
    expect(await main(['commits', '--release', 'api@2', '--dry-run', '--identity', 'none'], { ...io, env: {} })).toBe(0);
    expect(JSON.parse(out.join('\n'))).toMatchObject({ identity: 'none', base_sha: null });
    expect(srv.commits.has('api@2')).toBe(false);

    // The release comes from ARGUS_RELEASE when the flag is absent.
    expect(await main(['commits'], { ...io, env: { ...io.env, ARGUS_RELEASE: 'api@3', ARGUS_COMMIT_IDENTITY: 'none' } })).toBe(0);
    expect(srv.commits.get('api@3')).toMatchObject({ identity: 'none' });

    for (const [argv, env, code, message] of [
      [['commits'], io.env, 2, /--release is required/],
      [['commits', '--release', 'r'], {}, 2, /ARGUS_URL is not set/],
      [['commits', '--release', 'r'], { ARGUS_URL: url }, 2, /ARGUS_UPLOAD_KEY is not set/],
      [['commits', '--release', 'r', '--identity', 'hash'], io.env, 2, /--identity must be/],
      [['commits', '--release', 'r', '--max-commits', '0'], io.env, 2, /positive number/],
      [['commits', '--release', 'r'], { ARGUS_URL: url, ARGUS_UPLOAD_KEY: 'wrong' }, 1, /HTTP 401/],
    ] as const) {
      err.length = 0;
      expect(await main([...argv], { ...io, env: env as Record<string, string | undefined> })).toBe(code);
      expect(err.join('\n')).toMatch(message);
    }
  });

  type Hook = (metadata: { projectDir: string; distDir: string }) => Promise<void>;
  const hookOf = (config: Record<string, unknown>): Hook => (config.compiler as { runAfterProductionCompile: Hook }).runAfterProductionCompile;
  /** A repository whose work tree looks like a finished Next build (the build output is not committed). */
  const build = (root: string): void =>
    write(root, { '.next/static/chunks/main-abc.js': 'console.log(1)', '.next/static/chunks/main-abc.js.map': MAP, '.next/server/app/page.js': 'module.exports = 1', '.next/server/app/page.js.map': MAP });
  const builtRepo = (): { root: string; first: string; head: string } => {
    const { root, first } = repo({ 'app/page.tsx': lines(10), '.gitignore': '.next\n', '.github/CODEOWNERS': '* @org/web\n' });
    const head = commit(root, 'Change the page', { 'app/page.tsx': lines(10, '!') });
    build(root);
    return { root, first, head };
  };

  it('withArgus uploads the commits of the build after its source maps', async () => {
    const { srv, url } = await start();
    const { root, first, head } = builtRepo();
    // A fresh environment per build: withArgus keeps the generated artifact set id in it.
    const env = (): Record<string, string | undefined> => ({ ARGUS_URL: url, ARGUS_UPLOAD_KEY: KEY, NODE_ENV: 'production', ARGUS_ENVIRONMENT: 'production' });
    const log: string[] = [];
    await hookOf(withArgus({}, { env: { ...env(), ARGUS_RELEASE: 'web@1.0.0' }, log: (l) => log.push(l) }))({ projectDir: root, distDir: join(root, '.next') });
    const sent = srv.commits.get('web@1.0.0') as CommitsPayload;
    expect(sent).toMatchObject({ head_sha: head, base_sha: null, platform: 'web', environment: 'production', identity: 'name', path_prefix: '' });
    expect(sent.commits.map((c) => c.sha)).toEqual([head, first]);
    expect(sent.owners).toMatchObject({ source: '.github/CODEOWNERS', rules: [{ pattern: '*', owners: ['@org/web'] }] });
    // Artifacts first, commits after.
    const order = srv.requests.map((r) => r.split('?')[0]);
    expect(order.indexOf('POST /v1/releases/web%401.0.0/commits')).toBeGreaterThan(order.lastIndexOf(order.find((r) => r.endsWith('/finalize'))!));
    expect(log.join('\n')).toMatch(/commits of release web@1\.0\.0: 2 commit\(s\), 1 owner rule\(s\) → recorded/);

    // The next build of the next release sends exactly what is new, with the configured identity.
    const next = commit(root, 'Another change', { 'app/page.tsx': lines(10, '?') });
    build(root);
    await hookOf(withArgus({}, { env: env(), release: 'web@1.0.1', commitIdentity: 'none', commitPathPrefix: 'apps/web', log: () => {} }))({ projectDir: root, distDir: join(root, '.next') });
    // The `release` option also names the artifact sets of the build.
    expect([...srv.sets.values()].filter((s) => s.manifest.release === 'web@1.0.1')).toHaveLength(2);
    expect(srv.commits.get('web@1.0.1')).toMatchObject({ head_sha: next, base_sha: head, identity: 'none', path_prefix: 'apps/web', range: { complete: true } });
    expect((srv.commits.get('web@1.0.1') as CommitsPayload).commits.map((c) => [c.sha, c.author])).toEqual([[next, undefined]]);
  });

  it('withArgus sends no commits when switched off, without a release, or outside a repository — and says why', async () => {
    const { srv, url } = await start();
    const { root } = builtRepo();
    const env = { ARGUS_URL: url, ARGUS_UPLOAD_KEY: KEY, NODE_ENV: 'production' };
    const run = async (options: Parameters<typeof withArgus>[1], dir = root): Promise<string> => {
      const log: string[] = [];
      await hookOf(withArgus({}, { ...options, log: (l) => log.push(l) }))({ projectDir: dir, distDir: join(dir, '.next') });
      return log.join('\n');
    };
    expect(await run({ env: { ...env, ARGUS_RELEASE: 'web@1' }, uploadCommits: false })).not.toMatch(/commit/);
    expect(await run({ env })).toMatch(/commit metadata was not uploaded: no release name/);
    const plain = tree({ '.next/static/chunks/a.js': '1', '.next/static/chunks/a.js.map': MAP });
    expect(await run({ env: { ...env, ARGUS_RELEASE: 'web@1' } }, plain)).toMatch(/commit metadata was not uploaded: .* is not inside a git work tree/);
    expect(srv.commits.size).toBe(0);
    expect(srv.requests.some((r) => r.includes('/commits'))).toBe(false);
  });

  it('withArgus applies onUploadError to a failed commit upload', async () => {
    const { srv, url } = await start({ rejectCommits: true });
    const { root } = builtRepo();
    const env = { ARGUS_URL: url, ARGUS_UPLOAD_KEY: KEY, NODE_ENV: 'production', ARGUS_RELEASE: 'web@1' };
    const log: string[] = [];
    // Default: a warning, the build goes on (and the browser maps are still removed).
    await hookOf(withArgus({}, { env, log: (l) => log.push(l) }))({ projectDir: root, distDir: join(root, '.next') });
    expect(log.join('\n')).toMatch(/warning: commit upload failed, the build continues .*HTTP 503/);
    expect(existsSync(join(root, '.next/static/chunks/main-abc.js.map'))).toBe(false);
    expect(srv.sets.size).toBe(2);

    const again = builtRepo();
    await expect(hookOf(withArgus({}, { env, onUploadError: 'fail', log: () => {} }))({ projectDir: again.root, distDir: join(again.root, '.next') })).rejects.toThrow(/Argus: commit upload failed: .*HTTP 503/);
  });

  it('a server that predates commit uploads is not a build failure', async () => {
    const { srv, url } = await start({ noCommits: true });
    const { root } = builtRepo();
    const env = { ARGUS_URL: url, ARGUS_UPLOAD_KEY: KEY, NODE_ENV: 'production', ARGUS_RELEASE: 'web@1' };
    const log: string[] = [];
    // Even with the strict policy: the source maps went up, and the server has no place for commits.
    await hookOf(withArgus({}, { env, onUploadError: 'fail', log: (l) => log.push(l) }))({ projectDir: root, distDir: join(root, '.next') });
    expect(log.join('\n')).toMatch(/commit metadata was not uploaded: this Argus server does not accept commit uploads yet/);
    expect(srv.sets.size).toBe(2);
    // The explicit command says the same and fails.
    const err: string[] = [];
    expect(await main(['commits', '--release', 'web@1'], { cwd: root, env, out: () => {}, err: (t) => err.push(t) })).toBe(1);
    expect(err.join('\n')).toMatch(/does not accept commit uploads yet/);
  });

  it('does not let the git configuration of the machine change what is read', () => {
    const { root, first } = repo();
    commit(root, 'Two nearby changes', { 'src/offer.ts': lines(30).replace('line 10\n', 'line ten\n').replace('line 13\n', 'line thirteen\n') });
    const config = join(tree({}), 'gitconfig');
    writeFileSync(config, '[diff]\n\tnoprefix = true\n\tinterHunkContext = 10\n\tmnemonicPrefix = true\n[log]\n\tshowSignature = true\n[color]\n\tui = always\n');
    const before = process.env.GIT_CONFIG_GLOBAL;
    process.env.GIT_CONFIG_GLOBAL = config;
    try {
      const c = collectCommits({ cwd: root, since: first }).commits[0]!;
      expect(c.subject).toBe('Two nearby changes');
      expect(byPath(c, 'src/offer.ts')).toEqual({ path: 'src/offer.ts', change: 'modified', hunks: [[10, 1, 10, 1], [13, 1, 13, 1]] });
    } finally {
      process.env.GIT_CONFIG_GLOBAL = before;
    }
  });
});

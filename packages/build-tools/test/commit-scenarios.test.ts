/**
 * The repository shapes suspect-commit ranking is known to degrade on (P4 G14): a large repository
 * (more commits than a build sends, a commit with more files than it sends), a shallow CI clone,
 * a monorepo built from a subdirectory, and a first build without any build history. Each repository
 * is generated here with real git, its two builds' uploads are collected by `collectCommits`, and
 * the result is checked against `fixtures/commits/<scenario>.json`. The server side of the same
 * fixtures — that each degraded answer says what is missing — is
 * `crates/e2e/tests/commits.rs::generated_repositories_say_what_their_commit_data_is_missing`.
 *
 * Dates and identities are fixed, so the commit ids are the same on every machine. Regenerate the
 * fixtures with `ARGUS_WRITE_COMMIT_FIXTURES=1 pnpm --filter @getargus/build-tools test commit-scenarios`.
 */
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { collectCommits, type CommitsPayload } from '../src/commits';
import { cleanup, tree } from './util';

vi.setConfig({ testTimeout: 120_000 });

const ROOT = resolve(__dirname, '../../..');
const FIXTURES = join(ROOT, 'fixtures/commits');
const WRITE = process.env.ARGUS_WRITE_COMMIT_FIXTURES === '1';
const DATE = '2026-11-01T10:00:00+00:00';
const ENV = {
  GIT_AUTHOR_NAME: 'Ada Lovelace', GIT_AUTHOR_EMAIL: 'ada@example.com', GIT_COMMITTER_NAME: 'Build Bot', GIT_COMMITTER_EMAIL: 'bot@example.com',
  GIT_AUTHOR_DATE: DATE, GIT_COMMITTER_DATE: DATE,
};

beforeAll(() => {
  process.env.GIT_CONFIG_GLOBAL = '/dev/null';
  process.env.GIT_CONFIG_NOSYSTEM = '1';
});
afterEach(cleanup);

function git(cwd: string, args: string[], input?: string): string {
  return execFileSync('git', ['-c', 'commit.gpgsign=false', '-c', 'init.defaultBranch=main', '-c', 'protocol.file.allow=always', ...args], {
    cwd, encoding: 'utf8', input, stdio: [input === undefined ? 'ignore' : 'pipe', 'pipe', 'pipe'], env: { ...process.env, ...ENV },
    maxBuffer: 64 * 1024 * 1024,
  }).trim();
}

// The failing build's sources are the source-map fixture's (fixtures/js/src): validateOffer
// throws at src/offer.ts:16, called from src/app.ts:4. The cause is the commit that lowered the
// limit on line 15; before it the limit was 5000.
const OFFER = readFileSync(join(ROOT, 'fixtures/js/src/offer.ts'), 'utf8');
const APP = readFileSync(join(ROOT, 'fixtures/js/src/app.ts'), 'utf8');
const OFFER_BEFORE = OFFER.replace('offer.amount > 1000', 'offer.amount > 5000');
const CAUSE = 'Lower the offer limit to 1000';

/** One commit per entry through `git fast-import`: hundreds of commits in one process. */
function history(root: string, base: string, prefix: string, commits: Array<{ message: string; files: Record<string, string> }>): void {
  const time = Math.floor(Date.parse(DATE) / 1000);
  let stream = '';
  let mark = 1;
  for (const c of commits) {
    stream += `commit refs/heads/main\nmark :${mark++}\nauthor Ada Lovelace <ada@example.com> ${time} +0000\ncommitter Build Bot <bot@example.com> ${time} +0000\n`;
    stream += `data ${Buffer.byteLength(c.message)}\n${c.message}\n`;
    if (mark === 2) stream += `from ${base}\n`;
    for (const [path, content] of Object.entries(c.files)) stream += `M 100644 inline ${prefix}${path}\ndata ${Buffer.byteLength(content)}\n${content}\n`;
  }
  git(root, ['fast-import', '--quiet'], stream);
  git(root, ['reset', '-q', '--hard', 'main']);
}

function start(prefix = ''): { root: string; base: string; built: CommitsPayload } {
  const root = tree({});
  git(root, ['init', '-q']);
  mkdirSync(join(root, prefix, 'src'), { recursive: true });
  writeFileSync(join(root, prefix, 'src/offer.ts'), OFFER_BEFORE);
  writeFileSync(join(root, prefix, 'src/app.ts'), APP);
  writeFileSync(join(root, 'README.md'), 'shop\n');
  git(root, ['add', '-A']);
  git(root, ['commit', '-q', '-m', 'Initial import']);
  // The previous release was built from this commit: its upload, collected while HEAD was there.
  return { root, base: git(root, ['rev-parse', 'HEAD']), built: collectCommits({ cwd: join(root, prefix) }) };
}

const filler = (n: number, prefix = '') => ({ message: `Tune catalogue entry ${n}`, files: { [`${prefix}catalogue/c${n % 40}.ts`]: `export const c = ${n};\n` } });
const cause = (prefix = '') => ({ message: CAUSE, files: { [`${prefix}src/offer.ts`]: OFFER } });

interface Scenario {
  description: string;
  /** The upload of the build of the previous release, and of the failing one. */
  base: CommitsPayload;
  head: CommitsPayload;
}

function check(name: string, scenario: Scenario): void {
  const file = join(FIXTURES, `${name}.json`);
  if (WRITE) {
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, JSON.stringify(scenario, null, 2) + '\n');
  }
  expect(JSON.parse(JSON.stringify(scenario))).toEqual(JSON.parse(readFileSync(file, 'utf8')));
}

describe('generated repositories (fixtures/commits)', () => {
  it('large: more commits than a build sends, and a commit with more files than it sends', () => {
    const { root, base, built } = start();
    const wide: Record<string, string> = {};
    for (let i = 0; i < 340; i++) wide[`generated/locale-${i}.json`] = `{"n": ${i}}\n`;
    // The cause first, then 51 commits after it: the newest 40 (the build's --max-commits here) do not reach it.
    history(root, base, '', [cause(), ...Array.from({ length: 25 }, (_, i) => filler(i)), { message: 'Regenerate locales', files: wide }, ...Array.from({ length: 25 }, (_, i) => filler(200 + i))]);
    // (The default bounds are 200 commits and 300 files; a bound of 40 commits keeps the test fast
    // and takes the same code path as a range of thousands.)
    const head = collectCommits({ cwd: root, candidates: [base], maxCommits: 40 });
    expect(head.range).toEqual({ complete: false, reason: 'max_commits' });
    expect(head.commits).toHaveLength(40);
    expect(head.commits.some((c) => c.subject === CAUSE)).toBe(false);
    const regen = head.commits.find((c) => c.subject === 'Regenerate locales')!;
    expect([regen.files.length, regen.files_truncated]).toEqual([300, true]);
    check('large', { description: 'the cause is older than the newest 40 commits the build sends (--max-commits 40); one commit has 340 files, 300 are sent', base: built, head });
  });

  it('shallow: the CI clone does not reach the previous build', () => {
    const { root, base, built } = start();
    history(root, base, '', [cause(), filler(1), filler(2)]);
    const clone = join(tree({}), 'clone');
    git(dirname(clone), ['clone', '-q', '--depth', '2', `file://${root}`, clone]);
    const head = collectCommits({ cwd: clone, candidates: [base] });
    expect(head.range).toEqual({ complete: false, reason: 'shallow_clone' });
    expect(head.commits.at(-1)).toMatchObject({ diff_unavailable: 'shallow_boundary' });
    check('shallow', { description: 'depth-2 clone: the cause and the previous build are outside it', base: built, head });
  });

  it('monorepo: the app is built from apps/web, a shared package changes too', () => {
    const { root, base, built } = start('apps/web/');
    history(root, base, '', [{ message: 'Shared button styles', files: { 'packages/ui/button.tsx': 'export const b = 1;\n' } }, cause('apps/web/'), filler(3, 'apps/web/')]);
    const head = collectCommits({ cwd: join(root, 'apps/web'), candidates: [base] });
    expect([head.path_prefix, head.range.complete]).toEqual(['apps/web', true]);
    check('monorepo', { description: 'path prefix apps/web: frames are src/…, repository paths apps/web/src/…', base: built, head });
  });

  it('missing build history: the first build Argus hears of', () => {
    const { root, base, built } = start();
    history(root, base, '', [cause(), filler(4), filler(5)]);
    const head = collectCommits({ cwd: root, lookback: 20 });
    expect(head.range).toEqual({ complete: false, reason: 'no_base' });
    expect(head.base_sha).toBeNull();
    check('missing-history', { description: 'no earlier build: a lookback of recent commits, not a range', base: built, head });
  });
});

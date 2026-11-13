/**
 * Commit metadata for a release (`argus-build commits`, and `withArgus` at the end of a build).
 *
 * The Argus server never sees the repository. This runs where the checkout is and sends facts:
 * the commit the build was made from and, for the commits since the previous build, their ids,
 * parents, author (display name by default), time, subject, the paths they changed and the
 * changed line ranges — never file contents, never a diff body. Plus the CODEOWNERS rules.
 * The server uses them to say which commits between two releases touched a failing stack.
 *
 * Only Node and the local `git` binary: every call is an argument array (no shell), with
 * external diff drivers and textconv filters switched off. Everything is bounded; what is cut
 * is flagged, and an incomplete range (shallow clone, unknown previous build) is reported as
 * incomplete instead of failing the build.
 */
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import type { HttpFetch } from './http-upload';

export type CommitIdentity = 'none' | 'name' | 'name+email';
export type FileChange = 'added' | 'modified' | 'deleted' | 'renamed';
/** `[new_start, new_count, old_start, old_count]`; a merge's own changes have no old side. */
export type Hunk = [number, number, number, number] | [number, number];

export interface CommitFile {
  path: string;
  change: FileChange;
  old_path?: string;
  hunks: Hunk[];
  hunks_truncated?: true;
  binary?: true;
}

export interface ParentDiff {
  parent: string;
  files?: CommitFile[];
  files_truncated?: true;
  unavailable?: string;
}

export interface CommitEntry {
  sha: string;
  parents: string[];
  author?: { name?: string; email?: string };
  committed_at?: string;
  subject: string;
  body?: string;
  files: CommitFile[];
  files_truncated?: true;
  diff_unavailable?: string;
  parent_diffs?: ParentDiff[];
}

export interface OwnerRule {
  pattern: string;
  owners: string[];
  line: number;
}

export interface OwnersPayload {
  source: string;
  rules: OwnerRule[];
  truncated: boolean;
  skipped_lines: number;
}

export interface CommitsPayload {
  schema_version: 1;
  head_sha: string;
  base_sha: string | null;
  platform?: string;
  environment?: string;
  path_prefix: string;
  identity: CommitIdentity;
  range: { complete: boolean; reason?: string };
  commits: CommitEntry[];
  owners: OwnersPayload | null;
}

/** Server-side limits (docs/protocol/commits-v1.md). The defaults below stay well inside them. */
export const COMMIT_LIMITS = { commits: 500, filesPerCommit: 500, hunksPerFile: 200, ownerRules: 2000, ownersPerRule: 20, uploadBytes: 4 * 1024 * 1024 } as const;
const DEFAULTS = { maxCommits: 200, maxFilesPerCommit: 300, maxHunksPerFile: 100, lookback: 20 } as const;
const SUBJECT_CHARS = 300;
const BODY_CHARS = 4000;
const NAME_CHARS = 200;
const PATH_BYTES = 1024;
const CODEOWNERS_PATHS = ['.github/CODEOWNERS', 'CODEOWNERS', 'docs/CODEOWNERS', '.gitlab/CODEOWNERS'];
const CODEOWNERS_MAX_BYTES = 1024 * 1024;
/** Left under the server's body limit for the JSON envelope. */
const PAYLOAD_BUDGET = COMMIT_LIMITS.uploadBytes - 256 * 1024;

export interface CollectCommitsOptions {
  /** A directory inside the repository; the project directory of the build. */
  cwd: string;
  /** The previous build's commit: the range is `since..HEAD`. Wins over `candidates`. */
  since?: string;
  /** Commits of earlier builds, newest first (from the server). The first one that is an ancestor of HEAD starts the range. */
  candidates?: string[];
  /**
   * What is sent about commit authors — personal data of your contributors. `'name'` (default):
   * the display name. `'none'`: nothing. `'name+email'`: name and e-mail address.
   */
  identity?: CommitIdentity;
  /** Send commit message bodies too (first line is always sent). Default false. */
  includeBody?: boolean;
  /**
   * Directory of the application inside the repository (`apps/web`): joins the source paths in
   * resolved stack frames to repository paths. Default: where `cwd` is inside the repository.
   */
  pathPrefix?: string;
  maxCommits?: number;
  maxFilesPerCommit?: number;
  maxHunksPerFile?: number;
  /** Commits listed when no earlier build is known. Default 20. */
  lookback?: number;
  /** The git binary. Default `git`. */
  git?: string;
  platform?: string;
  environment?: string;
}

/** `git` could not be run, or `cwd` is not inside a work tree: there is nothing to send. */
export class NotAGitRepositoryError extends Error {}

/** The server answered 404 for the commit endpoint: it predates commit uploads. */
export class CommitsNotSupportedError extends Error {}

type Git = (args: string[], opts?: { allowFail?: boolean }) => string | undefined;

function gitRunner(bin: string, cwd: string): Git {
  return (args, opts) => {
    try {
      return execFileSync(bin, ['-c', 'core.quotePath=false', '-c', 'core.fsmonitor=false', ...args], {
        cwd,
        encoding: 'utf8',
        maxBuffer: 64 * 1024 * 1024,
        timeout: 60_000,
        stdio: ['ignore', 'pipe', 'pipe'],
        env: { ...process.env, GIT_OPTIONAL_LOCKS: '0', GIT_TERMINAL_PROMPT: '0', LC_ALL: 'C' },
      });
    } catch (e) {
      if (opts?.allowFail) return undefined;
      const err = e as NodeJS.ErrnoException & { stderr?: string };
      if (err.code === 'ENOENT') throw new NotAGitRepositoryError(`cannot run "${bin}"`);
      throw new Error(`git ${args[0]} failed: ${(err.stderr || err.message || '').toString().trim().split('\n')[0]}`);
    }
  };
}

const clip = (s: string, max: number): string => (s.length <= max ? s : s.slice(0, max));
/** One line, no control characters: what the server accepts for names and subjects. */
// eslint-disable-next-line no-control-regex
const oneLine = (s: string, max: number): string => clip(s.replace(/[\u0000-\u001f\u007f-\u009f]+/g, ' ').trim(), max);
const pathOk = (p: string): boolean => p.length > 0 && Buffer.byteLength(p) <= PATH_BYTES && !/[\u0000-\u001f\u007f]/.test(p) && !p.split('/').some((s) => s === '' || s === '.' || s === '..');

interface RawEntry {
  path: string;
  oldPath?: string;
  change: FileChange;
}

/** Parses `git diff-tree --raw -z`: `:modes shas STATUS\0path\0` and, for renames, a second path. */
export function parseRaw(out: string): RawEntry[] {
  const parts = out.split('\0');
  const entries: RawEntry[] = [];
  for (let i = 0; i < parts.length; ) {
    const meta = parts[i++]!;
    if (!meta.startsWith(':')) continue;
    const status = meta.slice(meta.lastIndexOf(' ') + 1);
    const first = parts[i++];
    if (first === undefined) break;
    if (status.startsWith('R') || status.startsWith('C')) {
      const second = parts[i++];
      if (second === undefined) break;
      // A copy leaves the source in place: for the new file it is an addition.
      entries.push(status.startsWith('R') ? { path: second, oldPath: first, change: 'renamed' } : { path: second, change: 'added' });
    } else {
      entries.push({ path: first, change: status === 'A' ? 'added' : status === 'D' ? 'deleted' : 'modified' });
    }
  }
  return entries;
}

interface Section {
  hunks: Hunk[];
  binary: boolean;
  added?: boolean;
  deleted?: boolean;
}

const HUNK = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;
const COMBINED_HUNK = /^@@@+ (.+?) @@@+/;

/**
 * Reads the hunk headers of a `-U0` patch, keyed by the `diff --git` / `diff --cc` header line.
 * Content lines are skipped unread: only `@@` headers and file markers are looked at, and a
 * content line can never start a section because it begins with `+`, `-`, ` ` or `\`.
 */
export function parsePatch(out: string): Map<string, Section> {
  const sections = new Map<string, Section>();
  let current: Section | undefined;
  for (const line of out.split('\n')) {
    if (line.startsWith('diff --git ') || line.startsWith('diff --cc ') || line.startsWith('diff --combined ')) {
      current = { hunks: [], binary: false };
      sections.set(line, current);
    } else if (!current) {
      continue;
    } else if (line.startsWith('@@@')) {
      const m = COMBINED_HUNK.exec(line);
      const added = m?.[1]!.split(' ').pop();
      const n = added && /^\+(\d+)(?:,(\d+))?$/.exec(added);
      if (n) current.hunks.push([Number(n[1]), n[2] === undefined ? 1 : Number(n[2])]);
    } else if (line.startsWith('@@ ')) {
      const m = HUNK.exec(line);
      if (m) current.hunks.push([Number(m[3]), m[4] === undefined ? 1 : Number(m[4]), Number(m[1]), m[2] === undefined ? 1 : Number(m[2])]);
    } else if (line.startsWith('Binary files ') || line === 'GIT binary patch') {
      current.binary = true;
    } else if (line === '--- /dev/null') {
      current.added = true;
    } else if (line === '+++ /dev/null') {
      current.deleted = true;
    }
  }
  return sections;
}

interface Bounds {
  maxFiles: number;
  maxHunks: number;
}

function bounded(files: CommitFile[], b: Bounds): { files: CommitFile[]; truncated: boolean } {
  const kept = files.filter((f) => pathOk(f.path) && (f.old_path === undefined || pathOk(f.old_path)));
  // A path the server would refuse is left out; the list is then known to be incomplete.
  let truncated = kept.length !== files.length;
  if (kept.length > b.maxFiles) {
    kept.length = b.maxFiles;
    truncated = true;
  }
  for (const f of kept) {
    if (f.hunks.length > b.maxHunks) {
      f.hunks.length = b.maxHunks;
      f.hunks_truncated = true;
    }
  }
  return { files: kept, truncated };
}

// Explicit, so the user's git configuration (diff.noprefix, diff.interHunkContext, an external
// diff driver, colours) cannot change what is parsed here.
const DIFF_FLAGS = ['--no-color', '--no-ext-diff', '--no-textconv', '--src-prefix=a/', '--dst-prefix=b/', '--inter-hunk-context=0'];

/** Files and line ranges of one diff: `revs` is one commit (against its parent) or `[parent, commit]`. */
function diffFiles(git: Git, revs: string[], b: Bounds): { files: CommitFile[]; truncated: boolean } {
  const raw = parseRaw(git(['diff-tree', '-r', '-M', '--root', '--no-commit-id', '--raw', '-z', ...revs]) ?? '');
  const sections = parsePatch(git(['diff-tree', '-r', '-M', '--root', '--no-commit-id', '-p', '-U0', ...DIFF_FLAGS, ...revs]) ?? '');
  const files = raw.map((e): CommitFile => {
    const file: CommitFile = { path: e.path, change: e.change, hunks: [] };
    if (e.oldPath !== undefined) file.old_path = e.oldPath;
    const section = sections.get(`diff --git a/${e.oldPath ?? e.path} b/${e.path}`);
    if (!section) {
      // The header did not match (git quotes unusual paths): the file changed, where is unknown.
      file.hunks_truncated = true;
    } else if (section.binary) {
      file.binary = true;
    } else if (e.change !== 'deleted') {
      file.hunks = section.hunks;
    }
    return file;
  });
  return bounded(files, b);
}

/** What a merge commit itself changed: lines that differ from every parent (conflict resolutions). */
function mergeOwnFiles(git: Git, sha: string, b: Bounds): { files: CommitFile[]; truncated: boolean } {
  const sections = parsePatch(git(['diff-tree', '--cc', '-r', '--no-commit-id', '-U0', ...DIFF_FLAGS, sha]) ?? '');
  const files: CommitFile[] = [];
  let unreadable = false;
  for (const [header, section] of sections) {
    const path = header.replace(/^diff --(?:cc|combined) /, '');
    if (path.startsWith('"')) {
      unreadable = true;
      continue;
    }
    const file: CommitFile = { path, change: section.deleted ? 'deleted' : section.added ? 'added' : 'modified', hunks: section.deleted ? [] : section.hunks };
    if (section.binary) file.binary = true;
    files.push(file);
  }
  const out = bounded(files, b);
  return { files: out.files, truncated: out.truncated || unreadable };
}

// ---------------------------------------------------------------------------------------------
// CODEOWNERS
// ---------------------------------------------------------------------------------------------

/**
 * Parses a CODEOWNERS file (GitHub syntax) into rules in file order. `#` starts a comment, a
 * space inside a pattern is written `\ `. Lines the format does not define are skipped and
 * counted: `!` negation, `[ ]` character ranges, and GitLab section headers (`[Section]`).
 */
export function parseCodeowners(text: string): { rules: OwnerRule[]; skipped: number } {
  const rules: OwnerRule[] = [];
  let skipped = 0;
  text.split(/\r?\n/).forEach((raw, index) => {
    const line = raw.replace(/^﻿/, '').trim();
    if (!line || line.startsWith('#')) return;
    const tokens: string[] = [];
    let token = '';
    for (let i = 0; i < line.length; i++) {
      const c = line[i]!;
      if (c === '\\' && line[i + 1] === ' ') {
        token += ' ';
        i++;
      } else if (c === ' ' || c === '\t') {
        if (token) tokens.push(token);
        token = '';
      } else if (c === '#' && token === '') {
        break;
      } else {
        token += c;
      }
    }
    if (token) tokens.push(token);
    const [pattern, ...owners] = tokens;
    if (!pattern) return;
    if (pattern.startsWith('!') || pattern.startsWith('[') || pattern.startsWith('^[') || /[[\]]/.test(pattern) || pattern.length > 500) {
      skipped++;
      return;
    }
    rules.push({ pattern, owners: owners.filter((o) => o.length <= 200).slice(0, COMMIT_LIMITS.ownersPerRule), line: index + 1 });
  });
  return { rules, skipped };
}

function globSegment(pattern: string, name: string): boolean {
  let p = 0;
  let n = 0;
  let star = -1;
  let mark = 0;
  while (n < name.length) {
    if (p < pattern.length && (pattern[p] === '?' || pattern[p] === name[n])) {
      p++;
      n++;
    } else if (p < pattern.length && pattern[p] === '*') {
      star = p++;
      mark = n;
    } else if (star !== -1) {
      p = star + 1;
      n = ++mark;
    } else {
      return false;
    }
  }
  while (p < pattern.length && pattern[p] === '*') p++;
  return p === pattern.length;
}

function segmentsMatch(pattern: string[], path: string[], prefixOk: boolean): boolean {
  let rest: boolean[] = path.map(() => prefixOk).concat(true);
  for (let i = pattern.length - 1; i >= 0; i--) {
    const row: boolean[] = new Array<boolean>(path.length + 1).fill(false);
    for (let j = path.length; j >= 0; j--) {
      row[j] = pattern[i] === '**' ? rest[j]! || (j < path.length && row[j + 1]!) : j < path.length && globSegment(pattern[i]!, path[j]!) && rest[j + 1]!;
    }
    rest = row;
  }
  return rest[0]!;
}

/** Whether one CODEOWNERS pattern matches a repository-relative path. Same rules as the server. */
export function ownerPatternMatches(pattern: string, path: string): boolean {
  const segments = path.split('/').filter(Boolean);
  if (segments.length === 0) return false;
  const directoryOnly = pattern.endsWith('/');
  const trimmed = pattern.replace(/\/+$/, '');
  const parts = trimmed.split('/').filter(Boolean);
  if (parts.length === 0) return false;
  // A slash anywhere but at the end anchors the pattern to the repository root.
  if (!trimmed.includes('/')) parts.unshift('**');
  if (directoryOnly) {
    for (let cut = 1; cut < segments.length; cut++) if (segmentsMatch(parts, segments.slice(0, cut), false)) return true;
    return false;
  }
  // `docs/*` owns the files directly in docs/; any other pattern that matches a directory owns what is inside.
  const directChildrenOnly = parts.length > 1 && parts[parts.length - 1] === '*';
  return segmentsMatch(parts, segments, !directChildrenOnly);
}

/** The rule that owns `path`: the last one that matches (CODEOWNERS precedence). */
export function ownersOf(rules: readonly OwnerRule[], path: string): OwnerRule | undefined {
  for (let i = rules.length - 1; i >= 0; i--) if (ownerPatternMatches(rules[i]!.pattern, path)) return rules[i];
  return undefined;
}

/** The CODEOWNERS file of a commit, from the first of the usual locations that exists in its tree. */
function readCodeowners(git: Git, commit: string): OwnersPayload | null {
  for (const source of CODEOWNERS_PATHS) {
    const size = git(['cat-file', '-s', `${commit}:${source}`], { allowFail: true });
    if (size === undefined) continue;
    if (Number(size.trim()) > CODEOWNERS_MAX_BYTES) return { source, rules: [], truncated: true, skipped_lines: 0 };
    const { rules, skipped } = parseCodeowners(git(['cat-file', 'blob', `${commit}:${source}`]) ?? '');
    const truncated = rules.length > COMMIT_LIMITS.ownerRules;
    return { source, rules: rules.slice(0, COMMIT_LIMITS.ownerRules), truncated, skipped_lines: skipped };
  }
  return null;
}

// ---------------------------------------------------------------------------------------------
// The commit range
// ---------------------------------------------------------------------------------------------

/** The commit a directory's checkout is at. Throws `NotAGitRepositoryError` outside a work tree. */
export function headCommit(cwd: string, gitBin = 'git'): string {
  const git = gitRunner(gitBin, cwd);
  const head = git(['rev-parse', '--verify', 'HEAD^{commit}'], { allowFail: true });
  if (!head) throw new NotAGitRepositoryError(`${cwd} is not inside a git work tree with a commit`);
  return head.trim();
}

const SEP = '\x1f';

/**
 * Collects what a build sends about its commits. Never throws for an incomplete history: a
 * shallow clone or an unknown previous build yields `range.complete: false` with a reason.
 */
export function collectCommits(options: CollectCommitsOptions): CommitsPayload {
  const cwd = resolve(options.cwd);
  const git = gitRunner(options.git ?? 'git', cwd);
  const head = headCommit(cwd, options.git);
  const identity = options.identity ?? 'name';
  if (identity !== 'none' && identity !== 'name' && identity !== 'name+email') throw new Error(`Argus: unknown commit identity "${String(identity)}" (none, name or name+email)`);
  const cap = (value: number | undefined, fallback: number, hard: number): number => Math.max(1, Math.min(Math.floor(value ?? fallback) || fallback, hard));
  const maxCommits = cap(options.maxCommits, DEFAULTS.maxCommits, COMMIT_LIMITS.commits);
  const bounds: Bounds = { maxFiles: cap(options.maxFilesPerCommit, DEFAULTS.maxFilesPerCommit, COMMIT_LIMITS.filesPerCommit), maxHunks: cap(options.maxHunksPerFile, DEFAULTS.maxHunksPerFile, COMMIT_LIMITS.hunksPerFile) };
  const lookback = cap(options.lookback, DEFAULTS.lookback, maxCommits);

  const pathPrefix = (options.pathPrefix ?? git(['rev-parse', '--show-prefix'])!.trim()).replace(/\\/g, '/').replace(/^\/+|\/+$/g, '');
  if (pathPrefix && !pathOk(pathPrefix)) throw new Error(`Argus: path prefix "${pathPrefix}" is not a path inside the repository`);

  const shallow = git(['rev-parse', '--is-shallow-repository'])!.trim() === 'true';
  // Commits at the edge of a shallow clone: git has them, their parents it does not.
  const boundary = new Set<string>();
  if (shallow) {
    try {
      const file = git(['rev-parse', '--git-path', 'shallow'])!.trim();
      for (const line of readFileSync(resolve(cwd, file), 'utf8').split('\n')) if (/^[0-9a-f]{40,64}$/.test(line.trim())) boundary.add(line.trim());
    } catch {
      // No list of edges: every commit without a visible parent is treated as one below.
    }
  }

  const resolveCommit = (rev: string): string | undefined => (/^[0-9a-fA-F]{7,64}$/.test(rev) ? git(['rev-parse', '--verify', '--quiet', `${rev}^{commit}`], { allowFail: true })?.trim() : undefined);
  const isAncestor = (older: string): boolean => older === head || git(['merge-base', '--is-ancestor', older, head], { allowFail: true }) !== undefined;

  let base: string | undefined;
  let reason: string | undefined;
  if (options.since !== undefined) {
    const found = resolveCommit(options.since);
    if (found && isAncestor(found)) base = found;
    else reason = found ? 'base_not_ancestor' : shallow ? 'shallow_clone' : 'base_not_found';
  } else if (options.candidates && options.candidates.length > 0) {
    base = options.candidates.map(resolveCommit).find((c): c is string => c !== undefined && isAncestor(c));
    if (!base) reason = shallow ? 'shallow_clone' : 'base_not_found';
  } else {
    reason = 'no_base';
  }

  const fields = ['%H', '%P', '%an', '%ae', '%cI', '%s'];
  if (options.includeBody) fields.push('%b');
  // --no-show-signature: log.showSignature would put gpg output between the records.
  const logArgs = ['log', '-z', '--topo-order', '--no-show-signature', '--encoding=UTF-8', `--format=${fields.join('%x1f')}`];
  let complete = base !== undefined;
  let listed: string[] = [];
  if (base === head) {
    listed = [];
  } else if (base) {
    listed = (git([...logArgs, `--max-count=${maxCommits + 1}`, `${base}..${head}`]) ?? '').split('\0').filter(Boolean);
    if (listed.length > maxCommits) {
      listed.length = maxCommits;
      complete = false;
      reason = 'max_commits';
    }
  } else {
    listed = (git([...logArgs, `--max-count=${lookback}`, head]) ?? '').split('\0').filter(Boolean);
  }

  const commits: CommitEntry[] = [];
  for (const record of listed) {
    const [sha, parentList, name, email, date, subject, ...bodyParts] = record.replace(/^\n+/, '').split(SEP);
    if (!sha || !/^[0-9a-f]{40,64}$/.test(sha)) continue;
    let parents = (parentList ?? '').split(' ').filter(Boolean);
    const atEdge = boundary.has(sha) || (shallow && boundary.size === 0 && parents.length === 0);
    if (atEdge) {
      // git hides the parents of an edge commit; the commit object still names them.
      const object = git(['cat-file', 'commit', sha], { allowFail: true }) ?? '';
      parents = object.split('\n\n')[0]!.split('\n').filter((l) => l.startsWith('parent ')).map((l) => l.slice(7).trim());
    }
    const entry: CommitEntry = { sha, parents: parents.slice(0, 8), subject: oneLine(subject ?? '', SUBJECT_CHARS), files: [] };
    if (identity !== 'none' && name) {
      entry.author = { name: oneLine(name, NAME_CHARS) };
      if (identity === 'name+email' && email) entry.author.email = oneLine(email, 320);
    }
    if (date && !Number.isNaN(Date.parse(date))) entry.committed_at = new Date(date).toISOString();
    const body = options.includeBody ? clip(bodyParts.join(SEP).replace(/[\u0000-\u0008\u000b-\u001f\u007f]/g, ' ').trim(), BODY_CHARS) : '';
    if (body) entry.body = body;

    if (atEdge) {
      entry.diff_unavailable = 'shallow_boundary';
      complete = false;
      reason = 'shallow_clone';
    } else {
      try {
        if (entry.parents.length > 1) {
          const own = mergeOwnFiles(git, sha, bounds);
          entry.files = own.files;
          if (own.truncated) entry.files_truncated = true;
          entry.parent_diffs = entry.parents.map((parent): ParentDiff => {
            if (!resolveCommit(parent)) return { parent, unavailable: 'parent_not_in_clone' };
            try {
              const d = diffFiles(git, [parent, sha], bounds);
              return d.truncated ? { parent, files: d.files, files_truncated: true } : { parent, files: d.files };
            } catch {
              return { parent, unavailable: 'diff_failed' };
            }
          });
        } else {
          const own = diffFiles(git, [sha], bounds);
          entry.files = own.files;
          if (own.truncated) entry.files_truncated = true;
        }
      } catch {
        entry.files = [];
        entry.diff_unavailable = 'diff_failed';
      }
    }
    commits.push(entry);
  }

  const payload: CommitsPayload = {
    schema_version: 1,
    head_sha: head,
    base_sha: base ?? null,
    path_prefix: pathPrefix,
    identity,
    range: { complete },
    commits,
    owners: readCodeowners(git, head),
  };
  if (reason && !complete) payload.range.reason = reason;
  if (options.platform) payload.platform = options.platform;
  if (options.environment) payload.environment = options.environment;
  return fitPayload(payload);
}

/**
 * Keeps the upload under the server's body limit. First the diffs of merges against their
 * parents go (they only serve to carry line numbers across the merge), then the oldest commits —
 * and the range is then reported as incomplete.
 */
export function fitPayload(payload: CommitsPayload, budget: number = PAYLOAD_BUDGET): CommitsPayload {
  const size = (): number => Buffer.byteLength(JSON.stringify(payload));
  if (size() <= budget) return payload;
  for (let i = payload.commits.length - 1; i >= 0 && size() > budget; i--) {
    const c = payload.commits[i]!;
    if (c.parent_diffs) c.parent_diffs = c.parent_diffs.map((d) => ({ parent: d.parent, unavailable: 'payload_limit' }));
  }
  while (payload.commits.length > 1 && size() > budget) {
    payload.commits.length = Math.max(1, Math.floor(payload.commits.length / 2));
    payload.range = { complete: false, reason: 'max_bytes' };
  }
  return payload;
}

// ---------------------------------------------------------------------------------------------
// Upload
// ---------------------------------------------------------------------------------------------

export interface UploadCommitsOptions extends Omit<CollectCommitsOptions, 'candidates'> {
  /** Server base URL. */
  url: string;
  /** Upload key (kind `upload`). */
  uploadKey: string;
  /** The release exactly as the SDK reports it: commit data is stored per release. */
  release: string;
  dryRun?: boolean;
  fetch?: HttpFetch;
  log?: (line: string) => void;
}

export interface UploadCommitsResult {
  /** `recorded`, `replaced_incomplete_range`, `already_recorded` or `dry_run`. */
  status: string;
  headSha: string;
  baseSha: string | null;
  commits: number;
  complete: boolean;
  reason?: string;
  ownerRules: number;
}

const defaultFetch: HttpFetch = async (url, init) => {
  const res = await fetch(url, init as RequestInit);
  return { status: res.status, text: () => res.text() };
};

async function call(doFetch: HttpFetch, method: 'GET' | 'POST', url: string, key: string, json?: unknown): Promise<Record<string, unknown>> {
  const headers: Record<string, string> = { authorization: `Bearer ${key}` };
  const init: { method: string; headers: Record<string, string>; body?: string } = { method, headers };
  if (json !== undefined) {
    headers['content-type'] = 'application/json';
    init.body = JSON.stringify(json);
  }
  let res;
  try {
    res = await doFetch(url, init);
  } catch (e) {
    throw new Error(`Argus: cannot reach ${new URL(url).origin} (${e instanceof Error ? e.message : String(e)})`);
  }
  const text = await res.text();
  let parsed: unknown;
  try {
    parsed = text ? JSON.parse(text) : {};
  } catch {
    parsed = undefined;
  }
  if (res.status < 200 || res.status >= 300) {
    const error = (parsed as { error?: { message?: string } } | undefined)?.error?.message;
    // The status call is the first one made: a server without the route does not know commits.
    if (res.status === 404 && method === 'GET') throw new CommitsNotSupportedError('this Argus server does not accept commit uploads yet (upgrade the server)');
    throw new Error(`Argus: ${method} ${new URL(url).pathname} → HTTP ${res.status} ${error ?? text.slice(0, 300)}`);
  }
  if (!parsed || typeof parsed !== 'object') throw new Error(`Argus: ${method} ${new URL(url).pathname} did not return JSON (is ARGUS_URL the server's base URL?)`);
  return parsed as Record<string, unknown>;
}

/**
 * Asks the server which commits earlier builds came from, lists the commits since the newest
 * one that is in this checkout's history, and uploads them for `release`. Idempotent: a release
 * that is already recorded for this commit uploads nothing.
 */
export async function uploadCommits(options: UploadCommitsOptions): Promise<UploadCommitsResult> {
  const log = options.log ?? ((line: string) => console.error(line));
  const release = options.release.trim();
  // eslint-disable-next-line no-control-regex
  if (!release || release.length > 200 || /[\u0000-\u001f\u007f]/.test(release)) throw new Error('Argus: the release name must be 1 to 200 characters');
  const base = options.url.replace(/\/+$/, '');
  if (!/^https?:\/\//i.test(base)) throw new Error('Argus: ARGUS_URL must be the server base URL (https://host)');
  const endpoint = `${base}/v1/releases/${encodeURIComponent(release)}/commits`;
  const doFetch = options.fetch ?? defaultFetch;
  const head = headCommit(options.cwd, options.git);

  const collect: CollectCommitsOptions = { ...options };
  if (!options.dryRun) {
    const query = new URLSearchParams();
    if (options.platform) query.set('platform', options.platform);
    if (options.environment) query.set('environment', options.environment);
    const qs = query.toString();
    const status = await call(doFetch, 'GET', qs ? `${endpoint}?${qs}` : endpoint, options.uploadKey);
    const recorded = status.recorded as { head_sha?: string; base_sha?: string | null; commits?: number; range?: { complete?: boolean; reason?: string }; owners?: { rules?: number } } | null | undefined;
    if (recorded && recorded.head_sha !== head) {
      throw new Error(`Argus: release ${release} is already recorded as built from commit ${String(recorded.head_sha).slice(0, 12)}, this checkout is at ${head.slice(0, 12)}; one release name identifies one commit`);
    }
    if (recorded?.range?.complete) {
      log(`[argus] commits of release ${release} are already recorded (${recorded.commits ?? 0} commit(s))`);
      return { status: 'already_recorded', headSha: head, baseSha: recorded.base_sha ?? null, commits: recorded.commits ?? 0, complete: true, ownerRules: recorded.owners?.rules ?? 0 };
    }
    if (options.since === undefined) {
      const previous = Array.isArray(status.previous) ? (status.previous as { head_sha?: unknown }[]) : [];
      collect.candidates = previous.map((p) => p.head_sha).filter((s): s is string => typeof s === 'string');
    }
  }

  const payload = collectCommits(collect);
  const result: UploadCommitsResult = { status: 'dry_run', headSha: payload.head_sha, baseSha: payload.base_sha, commits: payload.commits.length, complete: payload.range.complete, ownerRules: payload.owners?.rules.length ?? 0 };
  if (payload.range.reason) result.reason = payload.range.reason;
  if (options.dryRun) {
    log(JSON.stringify(payload, null, 2));
    return result;
  }
  const answer = await call(doFetch, 'POST', endpoint, options.uploadKey, payload);
  result.status = typeof answer.status === 'string' ? answer.status : 'recorded';
  const since = payload.base_sha ? ` since ${payload.base_sha.slice(0, 12)}` : '';
  log(`[argus] commits of release ${release}: ${payload.commits.length} commit(s)${since}, ${result.ownerRules} owner rule(s) → ${result.status}`);
  if (!payload.range.complete) log(`[argus] warning: the commit range of release ${release} is incomplete (${explain(payload.range.reason)}); suspect commits for this release will say so`);
  return result;
}

function explain(reason: string | undefined): string {
  switch (reason) {
    case 'shallow_clone':
      return 'shallow clone: the previous build\'s commit is not in this checkout — fetch more history, e.g. fetch-depth: 0';
    case 'no_base':
      return 'no earlier build is known to the server; the most recent commits were sent';
    case 'base_not_found':
      return 'the previous build\'s commit is not in this repository';
    case 'base_not_ancestor':
      return 'the commit given with --since is not an ancestor of HEAD';
    case 'max_commits':
      return 'more commits than the limit; the newest were sent';
    case 'max_bytes':
      return 'the upload size limit was reached; the newest commits were sent';
    default:
      return reason ?? 'unknown reason';
  }
}

/**
 * Where the project starts and which packages it has: the workspace definition the package
 * manager itself uses (`pnpm-workspace.yaml`, `workspaces` in package.json), never a directory
 * crawl — a crawl would find worktrees, build output and vendored copies.
 */
import { dirname, join, resolve } from 'node:path';
import { parse as parseYaml } from 'yaml';
import { isDir, isFile, listDir, readPackageJson, readText, rel, SKIP_DIRS, type PackageJson } from './fsx';

export type PackageManagerName = 'pnpm' | 'yarn' | 'npm' | 'bun';

export interface PackageManagerInfo {
  name: PackageManagerName;
  version?: string;
  /** What said so: the `packageManager` field or a lockfile. */
  source: string;
  lockfile?: string;
}

export interface WorkspacePackage {
  dir: string;
  /** Relative to the workspace root. */
  path: string;
  pkg: PackageJson;
}

export interface Workspace {
  root: string;
  kind: 'pnpm' | 'npm' | 'yarn' | 'bun' | 'single';
  globs: string[];
  packageManager: PackageManagerInfo | undefined;
  packages: WorkspacePackage[];
  /** Problems reading the definition (each one also makes the package list incomplete). */
  problems: string[];
}

const LOCKFILES: [string, PackageManagerName][] = [
  ['pnpm-lock.yaml', 'pnpm'],
  ['yarn.lock', 'yarn'],
  ['bun.lock', 'bun'],
  ['bun.lockb', 'bun'],
  ['package-lock.json', 'npm'],
];

function workspaceGlobs(dir: string, problems: string[]): { kind: Workspace['kind']; globs: string[] } | undefined {
  const pnpm = join(dir, 'pnpm-workspace.yaml');
  if (isFile(pnpm)) {
    try {
      const doc = parseYaml(readText(pnpm) ?? '') as { packages?: unknown } | null;
      const globs = Array.isArray(doc?.packages) ? doc.packages.filter((g): g is string => typeof g === 'string') : [];
      return { kind: 'pnpm', globs };
    } catch (e) {
      problems.push(`pnpm-workspace.yaml does not parse: ${e instanceof Error ? e.message : String(e)}`);
      return { kind: 'pnpm', globs: [] };
    }
  }
  const pkg = readPackageJson(dir);
  const ws = pkg?.workspaces;
  const globs = Array.isArray(ws) ? ws : Array.isArray(ws?.packages) ? ws.packages : undefined;
  if (globs) return { kind: isFile(join(dir, 'yarn.lock')) ? 'yarn' : isFile(join(dir, 'bun.lock')) || isFile(join(dir, 'bun.lockb')) ? 'bun' : 'npm', globs: globs.filter((g) => typeof g === 'string') };
  return undefined;
}

/** The nearest directory above `start` (inclusive) that defines a workspace containing `start`, else `start`'s own package. */
export function findWorkspaceRoot(start: string): string {
  const from = resolve(start);
  for (let d = from; ; d = dirname(d)) {
    const def = workspaceGlobs(d, []);
    if (def) {
      if (d === from) return d;
      // Only if start is one of its packages (or inside one): an unrelated parent workspace does not count.
      const members = expandGlobs(d, def.globs);
      if (members.some((m) => from === m || from.startsWith(`${m}/`))) return d;
    }
    if (dirname(d) === d) break;
  }
  for (let d = from; ; d = dirname(d)) {
    if (isFile(join(d, 'package.json'))) return d;
    if (dirname(d) === d) return from;
  }
}

function segmentRegex(segment: string): RegExp {
  return new RegExp(`^${segment.replace(/[.+^$(){}|[\]\\]/g, '\\$&').replace(/\*/g, '[^/]*').replace(/\?/g, '[^/]')}$`);
}

/** Directories (absolute) matched by workspace globs: `apps/*`, `packages/**`, `!examples/x`. */
export function expandGlobs(root: string, globs: string[]): string[] {
  const included = new Set<string>();
  const match = (pattern: string): string[] => {
    const segments = pattern.replace(/^\.\//, '').replace(/\/+$/, '').split('/').filter(Boolean);
    const out: string[] = [];
    const visit = (dir: string, i: number): void => {
      if (i === segments.length) {
        out.push(dir);
        return;
      }
      const seg = segments[i]!;
      if (seg === '**') {
        visit(dir, i + 1);
        for (const name of listDir(dir)) if (!SKIP_DIRS.has(name) && !name.startsWith('.') && isDir(join(dir, name))) visit(join(dir, name), i);
        return;
      }
      if (!/[*?]/.test(seg)) {
        if (isDir(join(dir, seg))) visit(join(dir, seg), i + 1);
        return;
      }
      const re = segmentRegex(seg);
      for (const name of listDir(dir)) if (re.test(name) && !SKIP_DIRS.has(name) && isDir(join(dir, name))) visit(join(dir, name), i + 1);
    };
    visit(root, 0);
    return out;
  };
  for (const g of globs) {
    if (g.startsWith('!')) for (const d of match(g.slice(1))) included.delete(d);
    else for (const d of match(g)) if (isFile(join(d, 'package.json'))) included.add(d);
  }
  return [...included].sort();
}

export function detectPackageManagerAt(root: string, pkg: PackageJson | undefined): PackageManagerInfo | undefined {
  const lockfile = LOCKFILES.find(([f]) => isFile(join(root, f)));
  const declared = typeof pkg?.packageManager === 'string' ? /^(pnpm|yarn|npm|bun)@([^+\s]+)/.exec(pkg.packageManager) : null;
  if (declared) {
    const info: PackageManagerInfo = { name: declared[1] as PackageManagerName, version: declared[2]!, source: 'package.json "packageManager"' };
    if (lockfile && lockfile[1] === info.name) info.lockfile = lockfile[0];
    return info;
  }
  if (lockfile) return { name: lockfile[1], source: lockfile[0], lockfile: lockfile[0] };
  return undefined;
}

export function readWorkspace(start: string): Workspace {
  const root = findWorkspaceRoot(start);
  const problems: string[] = [];
  const def = workspaceGlobs(root, problems);
  const rootPkg = readPackageJson(root);
  const pm = detectPackageManagerAt(root, rootPkg);
  const dirs = def ? expandGlobs(root, def.globs) : rootPkg ? [root] : [];
  const packages: WorkspacePackage[] = [];
  for (const dir of dirs) {
    const pkg = readPackageJson(dir);
    if (pkg) packages.push({ dir, path: rel(root, dir), pkg });
    else problems.push(`${rel(root, dir)}/package.json does not parse`);
  }
  return { root, kind: def?.kind ?? 'single', globs: def?.globs ?? [], packageManager: pm, packages, problems };
}

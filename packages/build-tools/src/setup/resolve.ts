/**
 * Module resolution for discovery: relative paths (with the `.js` → `.ts` mapping TypeScript
 * uses), `compilerOptions.paths` of the nearest tsconfig, and workspace packages through their
 * `exports` / `main`. A bare specifier that is not a workspace package is external: its name is
 * returned, its code is never read.
 */
import { dirname, isAbsolute, join, resolve } from 'node:path';
import { isDir, isFile, readJson } from './fsx';
import type { Workspace } from './workspace';

export type Resolved = { kind: 'file'; file: string } | { kind: 'external'; name: string; subpath: string } | { kind: 'unresolved'; reason: string };

const EXTS = ['.ts', '.tsx', '.mts', '.cts', '.js', '.jsx', '.mjs', '.cjs'];

function asFile(p: string): string | undefined {
  if (isFile(p)) return p;
  // ESM TypeScript writes the emitted name: './x.js' is './x.ts' on disk.
  const m = /^(.*)\.(m|c)?js$/.exec(p);
  if (m) for (const e of m[2] === 'm' ? ['.mts'] : m[2] === 'c' ? ['.cts'] : ['.ts', '.tsx']) if (isFile(m[1] + e)) return m[1] + e;
  for (const e of EXTS) if (isFile(p + e)) return p + e;
  if (isDir(p)) for (const e of EXTS) if (isFile(join(p, `index${e}`))) return join(p, `index${e}`);
  return undefined;
}

export function packageNameOf(spec: string): { name: string; subpath: string } {
  const parts = spec.split('/');
  const n = spec.startsWith('@') ? 2 : 1;
  return { name: parts.slice(0, n).join('/'), subpath: parts.length > n ? `./${parts.slice(n).join('/')}` : '.' };
}

interface TsPaths {
  base: string;
  paths: [pattern: string, targets: string[]][];
}

const CONDITIONS = ['types', 'import', 'module', 'react-native', 'node', 'default', 'require'];

function pickTarget(value: unknown): string | undefined {
  if (typeof value === 'string') return value;
  if (Array.isArray(value)) {
    for (const v of value) {
      const t = pickTarget(v);
      if (t) return t;
    }
    return undefined;
  }
  if (value && typeof value === 'object') {
    // Source-first: a workspace package that points `types` at its sources is read from there.
    for (const c of CONDITIONS) if (c in (value as Record<string, unknown>)) {
      const t = pickTarget((value as Record<string, unknown>)[c]);
      if (t) return t;
    }
  }
  return undefined;
}

/** `exports` subpath resolution, including `"./*"` patterns. */
export function resolveExports(exportsField: unknown, subpath: string): string | undefined {
  if (exportsField === undefined || exportsField === null) return undefined;
  if (typeof exportsField === 'string' || Array.isArray(exportsField)) return subpath === '.' ? pickTarget(exportsField) : undefined;
  const map = exportsField as Record<string, unknown>;
  const keys = Object.keys(map);
  if (!keys.some((k) => k.startsWith('.'))) return subpath === '.' ? pickTarget(map) : undefined;
  if (subpath in map) return pickTarget(map[subpath]);
  for (const k of keys) {
    const star = k.indexOf('*');
    if (star === -1) continue;
    const pre = k.slice(0, star);
    const post = k.slice(star + 1);
    if (subpath.startsWith(pre) && subpath.endsWith(post) && subpath.length >= pre.length + post.length) {
      const t = pickTarget(map[k]);
      return t?.replace(/\*/g, subpath.slice(pre.length, subpath.length - post.length));
    }
  }
  return undefined;
}

export class Resolver {
  private readonly tsconfigCache = new Map<string, TsPaths | null>();
  private readonly workspaceDirs: Map<string, string>;

  constructor(private readonly workspace: Workspace) {
    this.workspaceDirs = new Map(workspace.packages.filter((p) => p.pkg.name).map((p) => [p.pkg.name!, p.dir]));
  }

  isWorkspacePackage(name: string): boolean {
    return this.workspaceDirs.has(name);
  }

  private readonly memo = new Map<string, Resolved>();

  resolve(fromFile: string, spec: string): Resolved {
    const key = `${dirname(fromFile)}\0${spec}`;
    let hit = this.memo.get(key);
    if (!hit) this.memo.set(key, (hit = this.resolveUncached(fromFile, spec)));
    return hit;
  }

  private resolveUncached(fromFile: string, spec: string): Resolved {
    if (spec.startsWith('.') || isAbsolute(spec)) {
      const f = asFile(resolve(dirname(fromFile), spec));
      return f ? { kind: 'file', file: f } : { kind: 'unresolved', reason: `${spec} does not exist` };
    }
    if (spec.startsWith('node:')) return { kind: 'external', name: spec, subpath: '.' };
    const ts = this.tsPaths(dirname(fromFile));
    if (ts) {
      for (const [pattern, targets] of ts.paths) {
        const star = pattern.indexOf('*');
        const hit = star === -1 ? (spec === pattern ? '' : undefined) : spec.startsWith(pattern.slice(0, star)) && spec.endsWith(pattern.slice(star + 1)) ? spec.slice(star, spec.length - (pattern.length - star - 1)) : undefined;
        if (hit === undefined) continue;
        for (const t of targets) {
          const f = asFile(resolve(ts.base, t.replace('*', hit)));
          if (f) return { kind: 'file', file: f };
        }
      }
    }
    const { name, subpath } = packageNameOf(spec);
    const dir = this.workspaceDirs.get(name);
    if (!dir) return { kind: 'external', name, subpath };
    const pkg = (readJson(join(dir, 'package.json')) ?? {}) as { exports?: unknown; main?: string; module?: string; types?: string };
    const viaExports = resolveExports(pkg.exports, subpath);
    const candidates = viaExports ? [viaExports] : subpath === '.' ? [pkg.types, pkg.module, pkg.main, 'index'].filter((x): x is string => !!x) : [subpath];
    for (const c of candidates) {
      // A `types` target in dist (`./dist/x.d.ts`) is useless here; the sources usually sit in src/.
      const f = asFile(resolve(dir, c.replace(/\.d\.(m|c)?ts$/, '')));
      if (f && !f.endsWith('.d.ts')) return { kind: 'file', file: f };
    }
    return { kind: 'unresolved', reason: `workspace package ${name} has no source for ${subpath}` };
  }

  /** `paths` of the nearest tsconfig.json / jsconfig.json, following `extends`. */
  private tsPaths(dir: string): TsPaths | undefined {
    if (this.tsconfigCache.has(dir)) return this.tsconfigCache.get(dir) ?? undefined;
    let found: TsPaths | null = null;
    for (const name of ['tsconfig.json', 'jsconfig.json']) {
      const file = join(dir, name);
      if (isFile(file)) {
        found = this.readPaths(file, 0) ?? null;
        this.tsconfigCache.set(dir, found);
        return found ?? undefined;
      }
    }
    const parent = dirname(dir);
    if (parent !== dir && parent.startsWith(this.workspace.root)) found = this.tsPaths(parent) ?? null;
    this.tsconfigCache.set(dir, found);
    return found ?? undefined;
  }

  private readPaths(file: string, depth: number): TsPaths | undefined {
    if (depth > 8) return undefined;
    const json = readJson(file) as { extends?: string | string[]; compilerOptions?: { baseUrl?: string; paths?: Record<string, string[]> } } | undefined;
    if (!json) return undefined;
    const opts = json.compilerOptions ?? {};
    if (opts.paths) {
      const base = resolve(dirname(file), opts.baseUrl ?? '.');
      return { base, paths: Object.entries(opts.paths) };
    }
    for (const ext of ([] as string[]).concat(json.extends ?? []).reverse()) {
      let target: string | undefined;
      if (ext.startsWith('.')) target = resolve(dirname(file), ext.endsWith('.json') ? ext : `${ext}.json`);
      else {
        const { name, subpath } = packageNameOf(ext);
        const pkgDir = this.workspaceDirs.get(name) ?? join(dirname(file), 'node_modules', name);
        target = subpath === '.' ? join(pkgDir, 'tsconfig.json') : join(pkgDir, subpath.endsWith('.json') ? subpath : `${subpath}.json`);
      }
      if (target && isFile(target)) {
        const inherited = this.readPaths(target, depth + 1);
        if (inherited) return inherited;
      }
    }
    return undefined;
  }
}

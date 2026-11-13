/**
 * Versions: what is installed (node_modules, else the lockfile), and what the support matrix says
 * about it. The matrix is `support-matrix.json`, the same data docs/VERIFICATION.md shows.
 */
import { dirname, join, resolve } from 'node:path';
import { parse as parseYaml } from 'yaml';
import { isFile, readJson, readText, rel } from './fsx';
import matrix from './support-matrix.json';

export type SupportClass = 'supported' | 'expected-unverified' | 'unsupported';

interface MatrixRow {
  group: string;
  component: string;
  version: string;
  status: string;
  evidence: string;
  class: SupportClass;
  match?: { package: string; range: string; appliesTo?: string[]; when?: Record<string, string>[] };
}

export const MATRIX_ROWS: readonly MatrixRow[] = (matrix as { rows: MatrixRow[] }).rows;
export const SUPPORT_CLASSES: Record<SupportClass, string> = (matrix as { classes: Record<SupportClass, string> }).classes;

/* ----------------------------------------------------------------------------- semver (subset) */

export type Version = [number, number, number];

export function parseVersion(v: string | undefined): Version | undefined {
  const m = /^\s*v?(\d+)(?:\.(\d+))?(?:\.(\d+))?/.exec(v ?? '');
  return m ? [Number(m[1]), Number(m[2] ?? 0), Number(m[3] ?? 0)] : undefined;
}

const cmp = (a: Version, b: Version): number => a[0] - b[0] || a[1] - b[1] || a[2] - b[2];

/** `*`, exact `1.2.3`, comparators `>=1 <2` and `||` alternatives: what the matrix uses. */
export function satisfies(version: Version, range: string): boolean {
  return range.split('||').some((alt) => {
    const parts = alt.trim().split(/\s+/).filter(Boolean);
    if (parts.length === 0 || (parts.length === 1 && parts[0] === '*')) return true;
    return parts.every((p) => {
      const m = /^(>=|<=|>|<|=)?(.+)$/.exec(p);
      const v = parseVersion(m?.[2]);
      if (!m || !v) return false;
      const c = cmp(version, v);
      switch (m[1]) {
        case '>=':
          return c >= 0;
        case '<=':
          return c <= 0;
        case '>':
          return c > 0;
        case '<':
          return c < 0;
        default:
          return c === 0;
      }
    });
  });
}

/** A declared dependency spec that names exactly one version (`15.5.29`, `=15.5.29`). */
export function exactSpec(spec: string | undefined): string | undefined {
  const m = /^\s*=?\s*v?(\d+\.\d+\.\d+(?:-[\w.]+)?)\s*$/.exec(spec ?? '');
  return m?.[1];
}

/* ----------------------------------------------------------------------------- installed versions */

export interface InstalledVersion {
  version: string | undefined;
  /** node_modules/<pkg>/package.json, a lockfile, the declared exact version, or nothing. */
  source: string;
}

const lockCache = new Map<string, unknown>();

function lock(path: string): unknown {
  if (!lockCache.has(path)) {
    let v: unknown;
    try {
      v = path.endsWith('.yaml') ? parseYaml(readText(path) ?? '', { maxAliasCount: -1 }) : readJson(path);
    } catch {
      v = undefined;
    }
    lockCache.set(path, v);
  }
  return lockCache.get(path);
}

/** Version of `name` as `appDir` resolves it: node_modules up to `root`, then the root lockfile. */
export function installedVersion(appDir: string, root: string, name: string, declared: string | undefined): InstalledVersion {
  for (let d = resolve(appDir); ; d = dirname(d)) {
    const v = (readJson(join(d, 'node_modules', name, 'package.json')) as { version?: unknown } | undefined)?.version;
    if (typeof v === 'string') return { version: v, source: `${d === resolve(appDir) ? '' : '(workspace) '}node_modules/${name}` };
    if (d === resolve(root) || dirname(d) === d) break;
  }
  const relApp = rel(resolve(root), resolve(appDir));
  const pnpmLock = join(root, 'pnpm-lock.yaml');
  if (isFile(pnpmLock)) {
    const importers = (lock(pnpmLock) as { importers?: Record<string, Record<string, Record<string, { version?: string }>>> } | undefined)?.importers;
    const imp = importers?.[relApp];
    for (const section of ['dependencies', 'devDependencies', 'optionalDependencies']) {
      const v = imp?.[section]?.[name]?.version;
      if (typeof v === 'string' && /^\d/.test(v)) return { version: v.replace(/\(.*$/, ''), source: 'pnpm-lock.yaml' };
    }
  }
  const npmLock = join(root, 'package-lock.json');
  if (isFile(npmLock)) {
    const pkgs = (lock(npmLock) as { packages?: Record<string, { version?: string }> } | undefined)?.packages;
    const v = pkgs?.[relApp === '.' ? `node_modules/${name}` : `${relApp}/node_modules/${name}`]?.version ?? pkgs?.[`node_modules/${name}`]?.version;
    if (typeof v === 'string') return { version: v, source: 'package-lock.json' };
  }
  const exact = exactSpec(declared);
  if (exact) return { version: exact, source: 'declared (exact)' };
  return { version: undefined, source: 'not installed and no lockfile entry' };
}

/* ----------------------------------------------------------------------------- the matrix */

export interface SupportVerdict {
  class: SupportClass;
  /** The matrix row's own words ("Supported", "Partly verified" …), or why no row applies. */
  status: string;
  /** The row ("Next.js 15.5.29, App Router, …") or undefined. */
  row: string | undefined;
  evidence: string | undefined;
}

export interface MatchContext {
  /** App kind the package is used in (`next`, `expo`, …). */
  appKind: string;
  /** Facts a row may require (`router`, `bundler`, `output`); a missing fact never satisfies a row. */
  facts: Record<string, string | undefined>;
}

/** The first matrix row that covers the version; no row → expected-unverified (nothing excludes it). */
export function classify(pkg: string, version: string | undefined, ctx: MatchContext): SupportVerdict | undefined {
  const rows = MATRIX_ROWS.filter((r) => r.match?.package === pkg && (!r.match.appliesTo || r.match.appliesTo.includes(ctx.appKind)));
  if (rows.length === 0) return undefined;
  const v = parseVersion(version);
  if (!v) return { class: 'expected-unverified', status: 'could not determine the installed version', row: undefined, evidence: undefined };
  for (const r of rows) {
    const m = r.match!;
    if (!satisfies(v, m.range)) continue;
    if (m.when && !m.when.some((w) => Object.entries(w).every(([k, want]) => ctx.facts[k] === want))) continue;
    return { class: r.class, status: r.status, row: `${r.component} ${r.version}`, evidence: r.evidence };
  }
  return { class: 'expected-unverified', status: 'no matrix row covers this version or configuration; nothing excludes it', row: undefined, evidence: undefined };
}

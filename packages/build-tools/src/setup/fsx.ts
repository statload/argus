/** Small, total filesystem helpers for the read-only discovery: they return undefined, never throw. */
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { isAbsolute, join, relative, resolve, sep } from 'node:path';

export function readText(path: string): string | undefined {
  try {
    return readFileSync(path, 'utf8');
  } catch {
    return undefined;
  }
}

export const isFile = (p: string): boolean => {
  try {
    return statSync(p).isFile();
  } catch {
    return false;
  }
};

export const isDir = (p: string): boolean => {
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
};

export const exists = (p: string): boolean => existsSync(p);

export function listDir(dir: string): string[] {
  try {
    return readdirSync(dir);
  } catch {
    return [];
  }
}

/** True when `p` is `dir` or inside it (after resolving both; no symlink resolution). */
export function isInside(dir: string, p: string): boolean {
  const r = relative(resolve(dir), resolve(p));
  return r === '' || (!r.startsWith('..') && !isAbsolute(r));
}

/** Path relative to `root` with forward slashes (what reports and the JSON show). */
export function rel(root: string, p: string): string {
  return relative(root, p).split(sep).join('/') || '.';
}

/**
 * JSON with comments and trailing commas (tsconfig.json, app.json written by hand), parsed by
 * removing both outside strings. Returns undefined for anything that is still not JSON.
 */
export function parseJsonc(text: string): unknown {
  let out = '';
  let i = 0;
  while (i < text.length) {
    const c = text[i]!;
    if (c === '"') {
      let j = i + 1;
      while (j < text.length && text[j] !== '"') j += text[j] === '\\' ? 2 : 1;
      out += text.slice(i, j + 1);
      i = j + 1;
    } else if (c === '/' && text[i + 1] === '/') {
      while (i < text.length && text[i] !== '\n') i++;
    } else if (c === '/' && text[i + 1] === '*') {
      const end = text.indexOf('*/', i + 2);
      i = end === -1 ? text.length : end + 2;
    } else {
      out += c;
      i++;
    }
  }
  try {
    return JSON.parse(out.replace(/,(\s*[}\]])/g, '$1'));
  } catch {
    return undefined;
  }
}

export function readJson(path: string): unknown {
  const text = readText(path);
  if (text === undefined) return undefined;
  try {
    return JSON.parse(text);
  } catch {
    return parseJsonc(text);
  }
}

export interface PackageJson {
  name?: string;
  version?: string;
  type?: string;
  main?: string;
  module?: string;
  types?: string;
  bin?: string | Record<string, string>;
  exports?: unknown;
  packageManager?: string;
  workspaces?: string[] | { packages?: string[] };
  scripts?: Record<string, string>;
  dependencies?: Record<string, string>;
  devDependencies?: Record<string, string>;
  peerDependencies?: Record<string, string>;
  engines?: Record<string, string>;
  private?: boolean;
  [key: string]: unknown;
}

export function readPackageJson(dir: string): PackageJson | undefined {
  const v = readJson(join(dir, 'package.json'));
  return v && typeof v === 'object' && !Array.isArray(v) ? (v as PackageJson) : undefined;
}

export const allDeps = (pkg: PackageJson): Record<string, string> => ({ ...pkg.peerDependencies, ...pkg.devDependencies, ...pkg.dependencies });

/** Directories never looked into: dependencies, build output, native projects, VCS and tool state. */
export const SKIP_DIRS = new Set([
  'node_modules',
  '.git',
  '.next',
  '.next-prod',
  '.turbo',
  '.expo',
  '.argus',
  'dist',
  'build',
  'out',
  'coverage',
  'ios',
  'android',
  'storybook-static',
  'test-results',
  '.claude',
  '.vercel',
  '.output',
]);

const SOURCE_EXT = /\.(?:[cm]?[jt]sx?)$/;

/** Every JS / TS source file below `dir`, skipping SKIP_DIRS and dot directories. */
export function sourceFiles(dir: string, limit = 20000): string[] {
  const out: string[] = [];
  const visit = (d: string): void => {
    for (const name of listDir(d)) {
      if (out.length >= limit) return;
      const p = join(d, name);
      if (isDir(p)) {
        if (!SKIP_DIRS.has(name) && !name.startsWith('.')) visit(p);
      } else if (SOURCE_EXT.test(name) && !name.endsWith('.d.ts')) out.push(p);
    }
  };
  visit(dir);
  return out;
}

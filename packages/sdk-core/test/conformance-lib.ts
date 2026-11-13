/**
 * Shared plumbing of the conformance corpus (`fixtures/conformance`, ADR 0009).
 *
 * The corpus is the contract between this TypeScript SDK and the Rust mobile core
 * (`crates/mobile-core`): inputs plus what the TypeScript implementation answers. It is generated
 * from the code in this repository and checked in. Both sides replay it:
 *   * here, every run regenerates it in memory and compares it with the files — a behaviour change
 *     in TypeScript fails until the corpus is regenerated on purpose
 *     (`ARGUS_UPDATE_CONFORMANCE=1 pnpm -r test`);
 *   * `cargo test -p argus-mobile-core` runs the same inputs through Rust and compares outputs.
 */
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
export const CORPUS_DIR = resolve(here, '../../../fixtures/conformance');
export const UPDATE = process.env.ARGUS_UPDATE_CONFORMANCE === '1';

export type Json = string | number | boolean | null | Json[] | { [k: string]: Json };

/** One case per line: reviewable diffs, and a merge conflict stays local to a case. */
function render(cases: unknown[]): string {
  return `{"cases":[\n${cases.map((c) => JSON.stringify(c)).join(',\n')}\n]}\n`;
}

/**
 * Compares the generated cases with `fixtures/conformance/<name>.json`, or rewrites the file when
 * `ARGUS_UPDATE_CONFORMANCE=1`. Returns a message when they differ.
 */
export function checkCorpus(name: string, cases: unknown[]): string | undefined {
  const file = resolve(CORPUS_DIR, `${name}.json`);
  const text = render(cases);
  if (UPDATE) {
    mkdirSync(CORPUS_DIR, { recursive: true });
    writeFileSync(file, text);
    return undefined;
  }
  if (!existsSync(file)) return `${file} is missing: run ARGUS_UPDATE_CONFORMANCE=1 pnpm -r test`;
  const stored = readFileSync(file, 'utf8');
  if (stored === text) return undefined;
  const a = stored.split('\n');
  const b = text.split('\n');
  let line = 0;
  while (line < a.length && a[line] === b[line]) line++;
  return (
    `fixtures/conformance/${name}.json differs from what this code produces (first at line ${line + 1}).\n` +
    `  stored:   ${(a[line] ?? '<end>').slice(0, 300)}\n  produced: ${(b[line] ?? '<end>').slice(0, 300)}\n` +
    'If the change is intended, regenerate with ARGUS_UPDATE_CONFORMANCE=1 pnpm -r test and make the same change in crates/mobile-core.'
  );
}

/** Inputs are what both sides read back from the file: plain JSON, nothing JS-only. */
export function jsonClone<T>(v: T): T {
  return JSON.parse(JSON.stringify(v)) as T;
}

/**
 * `{"$repeat": ["ab", 3]}` → `"ababab"`, `{"$concat": [a, b, …]}` → the parts joined, and
 * `{"$fill": [value, 3]}` → an array of three copies, anywhere inside a value. Keeps the cases
 * that need long inputs (up to 600 KiB) out of the repository.
 */
export function expand(v: Json): Json {
  if (v === null || typeof v !== 'object') return v;
  if (Array.isArray(v)) return v.map(expand);
  const keys = Object.keys(v);
  if (keys.length === 1 && keys[0] === '$repeat') {
    const [unit, n] = v.$repeat as [string, number];
    return unit.repeat(n);
  }
  if (keys.length === 1 && keys[0] === '$concat') return (v.$concat as Json[]).map((p) => expand(p) as string).join('');
  if (keys.length === 1 && keys[0] === '$fill') {
    const [item, n] = v.$fill as [Json, number];
    return Array.from({ length: n }, () => expand(item));
  }
  const out: { [k: string]: Json } = {};
  for (const k of keys) out[k] = expand(v[k]!);
  return out;
}

export const repeat = (unit: string, n: number): Json => ({ $repeat: [unit, n] });
export const concat = (...parts: Json[]): Json => ({ $concat: parts });
export const fill = (item: Json, n: number): Json => ({ $fill: [item, n] });

/** FNV-1a 64 over the UTF-8 bytes, as 16 hex digits: the stand-in for an output too large to store. */
export function fnv1a64(s: string): string {
  let h = 0xcbf29ce484222325n;
  for (const byte of new TextEncoder().encode(s)) {
    h ^= BigInt(byte);
    h = (h * 0x100000001b3n) & 0xffffffffffffffffn;
  }
  return h.toString(16).padStart(16, '0');
}

/** Outputs above this size are stored as `{bytes, fnv1a64, head}`. */
export const INLINE_OUTPUT_BYTES = 2000;

export function storedOutput(json: string): Json {
  const bytes = new TextEncoder().encode(json).length;
  return bytes <= INLINE_OUTPUT_BYTES ? json : { bytes, fnv1a64: fnv1a64(json), head: Array.from(json).slice(0, 120).join('') };
}

/** mulberry32: a fixed seed gives the same corpus on every machine. */
export function prng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function picker(rand: () => number) {
  const int = (n: number): number => Math.floor(rand() * n);
  const pick = <T>(items: readonly T[]): T => items[int(items.length)]!;
  return { int, pick, chance: (p: number): boolean => rand() < p };
}

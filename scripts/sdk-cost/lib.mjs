// Shared helpers of the SDK cost scripts (scripts/sdk-cost/*.mjs): paths, summaries, machine
// label, and a throwaway copy of examples/node-basic whose `.argus-spool` lands in scratch space.
import { execFileSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, realpathSync, symlinkSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
export const NODE_EXAMPLE = path.join(REPO, 'examples/node-basic');
export const WEB_EXAMPLE = path.join(REPO, 'examples/web-basic');
/** The built ESM entry of @getargus/node (the module the example's `@getargus/node` import resolves to). */
export const NODE_SDK_ENTRY = path.join(REPO, 'packages/sdk-node/dist/index.js');
export const NODE_SDK_URL = pathToFileURL(NODE_SDK_ENTRY).href;
export const CHROME = process.env.CHROME_BIN ?? '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';

/** Default output dir: OUT_DIR, else the session scratchpad given in SDK_COST_SCRATCH, else os.tmpdir(). */
export function outDir() {
  const dir = process.env.OUT_DIR ?? process.env.SDK_COST_SCRATCH ?? path.join(os.tmpdir(), 'argus-sdk-cost');
  mkdirSync(dir, { recursive: true });
  return dir;
}

/** { median, min, max, n } of numbers (median of an even count = mean of the two middle values). */
export function summary(xs) {
  const s = xs.filter((x) => Number.isFinite(x)).sort((a, b) => a - b);
  if (s.length === 0) return { median: null, min: null, max: null, n: 0 };
  const m = s.length >> 1;
  const median = s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
  return { median, min: s[0], max: s[s.length - 1], n: s.length };
}

/** "12.3 (11.0–14.2)" for a summary, with `digits` decimals. */
export function fmt(sum, digits = 1) {
  if (!sum || sum.median === null) return 'n/a';
  const f = (x) => x.toFixed(digits);
  return sum.n > 1 ? `${f(sum.median)} (${f(sum.min)}–${f(sum.max)})` : f(sum.median);
}

export function machine(extra = {}) {
  let chip = os.cpus()[0]?.model ?? 'unknown';
  if (process.platform === 'darwin') {
    try {
      chip = execFileSync('sysctl', ['-n', 'machdep.cpu.brand_string'], { encoding: 'utf8' }).trim() || chip;
    } catch {
      /* keep os.cpus() */
    }
  }
  return {
    date: new Date().toISOString(),
    os: `${os.type()} ${os.release()} (${process.platform}/${os.arch()})`,
    cpu: chip,
    cpus: os.cpus().length,
    memory_gib: Math.round((os.totalmem() / 2 ** 30) * 10) / 10,
    loadavg_1m: Math.round(os.loadavg()[0] * 100) / 100,
    node: process.version,
    ...extra,
  };
}

/**
 * A copy of examples/node-basic (package.json + src/*.mjs, byte for byte) under `parent`, with
 * `node_modules/@getargus/node` linked to the workspace package. The example's
 * `spoolDir: ../.argus-spool` then resolves inside the copy, so runs start clean and the example
 * directory stays untouched.
 */
export function nodeExampleCopy(parent) {
  mkdirSync(parent, { recursive: true });
  const dir = mkdtempSync(path.join(parent, 'node-basic-'));
  mkdirSync(path.join(dir, 'src'));
  for (const f of ['package.json', 'src/setup.mjs', 'src/main.mjs', 'src/crash.mjs']) copyFileSync(path.join(NODE_EXAMPLE, f), path.join(dir, f));
  mkdirSync(path.join(dir, 'node_modules/@getargus'), { recursive: true });
  symlinkSync(realpathSync(path.join(NODE_EXAMPLE, 'node_modules/@getargus/node')), path.join(dir, 'node_modules/@getargus/node'));
  return dir;
}

/** Polls `cond` (sync or async) every `everyMs` until it is truthy; throws after `timeoutMs`. */
export async function waitFor(cond, { timeoutMs = 30_000, everyMs = 100, what = 'condition' } = {}) {
  const end = Date.now() + timeoutMs;
  for (;;) {
    try {
      const v = await cond();
      if (v) return v;
    } catch {
      /* not yet */
    }
    if (Date.now() > end) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, everyMs));
  }
}

/** True when nothing accepts TCP connections on 127.0.0.1:port. */
export async function portIsFree(port) {
  const net = await import('node:net');
  return new Promise((resolve) => {
    const s = net.connect({ port, host: '127.0.0.1' });
    s.once('connect', () => {
      s.destroy();
      resolve(false);
    });
    s.once('error', () => resolve(true));
  });
}

/** Least-squares slope and intercept of y over x. */
export function linearFit(points) {
  const n = points.length;
  if (n < 2) return { slope: 0, intercept: points[0]?.[1] ?? 0 };
  let sx = 0, sy = 0, sxx = 0, sxy = 0;
  for (const [x, y] of points) {
    sx += x;
    sy += y;
    sxx += x * x;
    sxy += x * y;
  }
  const slope = (n * sxy - sx * sy) / (n * sxx - sx * sx);
  return { slope, intercept: (sy - slope * sx) / n };
}

#!/usr/bin/env node
/**
 * G8 Next.js / browser matrix: runs scripts/next-matrix/matrix.json against real production builds
 * of examples/next-matrix and checks what Argus recorded. Entry point: scripts/next-matrix.sh (it
 * starts Postgres-backed `argus server` + `argus worker`; this script needs them running).
 *
 * Per build of the matrix:
 *   * a project of its own (`argus bootstrap`), a real `next build` (webpack or `--turbopack`,
 *     `output: 'standalone'`, `serverExternalPackages`) whose maps withArgus uploads to that project;
 *   * a real server: `next start`, or the standalone `server.js` with `.next/static` copied next to it
 *     as Next documents. The browser DSN reaches the page at runtime (meta tags) and points at a
 *     recording proxy in front of Argus, which tells a sendBeacon from a fetch;
 *   * the server cells over HTTP, the browser cells in every engine of the build (Playwright:
 *     Chromium, Firefox, WebKit — an engine that cannot be launched here is `not_run`);
 *   * then the checks, read back through the API: every expected issue exists with exactly the
 *     expected occurrences (per browser: by the `[engine]` tag in the message), the right mechanism
 *     and attributes, the build's own artifact set id and release, and the top in-app frame at the
 *     site's file, line and function after symbolication; and no issue that no site explains.
 *
 * Env: ARGUS_URL, ARGUS_BIN (the `argus` binary), ARGUS_DATABASE_URL + ARGUS_MIGRATE_DATABASE_URL
 * (for `argus bootstrap`), NEXT_MATRIX_OUT (result directory), MATRIX_BUILDS / MATRIX_ENGINES /
 * MATRIX_CELLS (comma lists to run a subset), MATRIX_CI=1 (only the cells marked "ci"),
 * APP_PORT (default 56110), PROXY_PORT (56111), ARGUS_WAIT_FACTOR (stretches every deadline).
 */
import { spawn, spawnSync } from 'node:child_process';
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { createRequire } from 'node:module';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, '..', '..');
const APP = join(ROOT, 'examples', 'next-matrix');
const matrix = JSON.parse(readFileSync(join(HERE, 'matrix.json'), 'utf8'));
const pw = createRequire(join(APP, 'package.json'))('playwright');
const { diagnose, diagnosticInput } = await import(pathToFileURL(join(ROOT, 'packages', 'sdk-core', 'dist', 'index.js')).href);

const ARGUS_URL = must('ARGUS_URL');
const ARGUS_BIN = process.env.ARGUS_BIN || join(ROOT, 'target', 'debug', 'argus');
const OUT = process.env.NEXT_MATRIX_OUT || join(ROOT, '.dev', `next-matrix-${Date.now()}`);
const APP_PORT = Number(process.env.APP_PORT || 56110);
const PROXY_PORT = Number(process.env.PROXY_PORT || 56111);
const WAIT = Number(process.env.ARGUS_WAIT_FACTOR || 1);
const RUN = process.env.MATRIX_RUN_ID || String(Math.floor(Date.now() / 1000));
const only = (name) => (process.env[name] ? new Set(process.env[name].split(',').map((s) => s.trim()).filter(Boolean)) : undefined);
const ONLY_BUILDS = only('MATRIX_BUILDS');
const ONLY_ENGINES = only('MATRIX_ENGINES');
const ONLY_CELLS = only('MATRIX_CELLS');
const CI = process.env.MATRIX_CI === '1';
/** Repetitions of the cells marked "repeat" (the delivery cells): MATRIX_REPEAT=100 is the acceptance bar. */
const REPEAT = Math.max(1, Number(process.env.MATRIX_REPEAT || 1));
const repeatsOf = (cell) => (cell.repeat ? Math.min(REPEAT, cell.repeat_max ?? REPEAT) : 1);
/** Letters only: a run of digits in a message can look like a card number to the scrubber. */
const letters = (n = 10) => Array.from({ length: n }, () => 'abcdefghijklmnopqrstuvwxyz'[Math.floor(Math.random() * 26)]).join('');
mkdirSync(OUT, { recursive: true });

function must(name) {
  const v = process.env[name];
  if (!v) throw new Error(`${name} is not set (run scripts/next-matrix.sh)`);
  return v;
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (msg) => console.log(`${new Date().toISOString().slice(11, 19)} ${msg}`);

/** Polls `fn` until it returns a truthy value or the deadline passes (then the last value). */
async function until(fn, ms, every = 500) {
  const end = Date.now() + ms * WAIT;
  let last;
  for (;;) {
    try {
      last = await fn();
    } catch (e) {
      last = undefined;
      if (Date.now() > end) throw e;
    }
    if (last || Date.now() > end) return last;
    await sleep(every);
  }
}

/* ------------------------------------------------------------------------------------- sites */

/** A site's expected frame: the first line of its file containing the needle. */
function resolveSites() {
  const out = {};
  for (const [id, s] of Object.entries(matrix.sites)) {
    // A site without its own title is found by its message, which (in the browser) ends with the
    // engine tag: its occurrences are counted per engine. Others (chunk, hydration) per build.
    const site = { id, ...s, titles: s.title ?? (s.needle ? [s.needle] : []), tagged: !s.title };
    if (s.file && s.needle) {
      const lines = readFileSync(join(APP, s.file), 'utf8').split('\n');
      const n = lines.findIndex((l) => l.includes(s.needle));
      if (n < 0) throw new Error(`fixture changed: ${JSON.stringify(s.needle)} not found in ${s.file}`);
      site.line = n + 1;
    }
    out[id] = site;
  }
  return out;
}
const SITES = resolveSites();

/* ------------------------------------------------------------------------------- ingest proxy */

/**
 * The browser's DSN points here. Every request is forwarded to Argus unchanged; what is kept is
 * how it was sent: a sendBeacon carries the key in the query and a text/plain body, a fetch an
 * Authorization header. Nothing of the key or body is written anywhere.
 */
/** The CORS-relevant headers of a request or response, for the evidence of a failed cell. */
function corsHeaders(headers) {
  const out = {};
  for (const [k, v] of Object.entries(headers)) if (k === 'origin' || k === 'vary' || k.startsWith('access-control-')) out[k] = String(v);
  return out;
}

class IngestProxy {
  constructor(port, upstream) {
    this.port = port;
    this.upstream = new URL(upstream);
    this.entries = [];
    /** CORS preflights: the header names the browser asked for and Argus's answer. */
    this.preflights = [];
  }
  start() {
    this.server = http.createServer((req, res) => {
      const chunks = [];
      req.on('data', (c) => chunks.push(c));
      req.on('end', () => {
        const body = Buffer.concat(chunks);
        const url = new URL(req.url, 'http://x');
        if (req.method === 'POST') {
          // The body stays in memory only (labels of the delivery cells are looked up in it).
          this.entries.push({ at: Date.now(), transport: url.searchParams.has('key') ? 'beacon' : 'fetch', type: String(req.headers['content-type'] ?? ''), bytes: body.length, text: body.toString('utf8'), pageHeader: req.headers[PAGE_HEADER] !== undefined });
        }
        // Forwarded like every request: Argus itself answers the preflight, the proxy only notes it.
        if (req.method === 'OPTIONS') this.preflights.push({ at: Date.now(), asked: String(req.headers['access-control-request-headers'] ?? ''), request: corsHeaders(req.headers) });
        const entry = req.method === 'POST' ? this.entries[this.entries.length - 1] : req.method === 'OPTIONS' ? this.preflights[this.preflights.length - 1] : undefined;
        const headers = { ...req.headers, host: this.upstream.host };
        const up = http.request({ host: this.upstream.hostname, port: this.upstream.port, path: req.url, method: req.method, headers }, (r) => {
          if (entry) entry.status = r.statusCode;
          if (entry && req.method === 'OPTIONS') {
            entry.allowed = String(r.headers['access-control-allow-headers'] ?? '');
            entry.response = corsHeaders(r.headers);
          }
          res.writeHead(r.statusCode ?? 502, r.headers);
          r.pipe(res);
        });
        up.on('error', (e) => {
          if (entry) entry.error = String(e.code ?? e.message);
          res.writeHead(502);
          res.end();
        });
        up.end(body);
      });
    });
    return new Promise((r) => this.server.listen(this.port, '127.0.0.1', r));
  }
  stop() {
    return new Promise((r) => (this.server ? this.server.close(() => r()) : r()));
  }
}

/* ---------------------------------------------------------------------------------- Argus API */

function bootstrap(slug) {
  const r = spawnSync(ARGUS_BIN, ['bootstrap', '--project', slug, '--public-url', ARGUS_URL, '--json'], { encoding: 'utf8' });
  if (r.status !== 0) throw new Error(`argus bootstrap failed: ${r.stderr}`);
  return JSON.parse(r.stdout);
}

function apiOf(project) {
  return async (path) => {
    const res = await fetch(`${ARGUS_URL}/api/v1/projects/${project.project}${path}`, { headers: { authorization: `Bearer ${project.read_key}` } });
    if (!res.ok) throw new Error(`GET ${path}: HTTP ${res.status}`);
    return res.json();
  };
}

/* ------------------------------------------------------------------------- build and server */

function nextBin() {
  return join(APP, 'node_modules', 'next', 'dist', 'bin', 'next');
}

function runLogged(cmd, args, env, file, cwd = APP) {
  return new Promise((resolve) => {
    const child = spawn(cmd, args, { cwd, env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
    const out = [];
    child.stdout.on('data', (d) => out.push(d));
    child.stderr.on('data', (d) => out.push(d));
    child.on('close', (code) => {
      const text = Buffer.concat(out).toString('utf8');
      writeFileSync(file, text);
      resolve({ code, text });
    });
  });
}

async function buildApp(build, project, dir) {
  rmSync(join(APP, '.next'), { recursive: true, force: true });
  const web = `g8-${RUN}-${build.id}`;
  const release = `next-matrix@${RUN}-${build.id}`;
  const env = {
    ARGUS_URL,
    ARGUS_UPLOAD_KEY: project.upload_key,
    ARGUS_ARTIFACT_SET_ID: web,
    ARGUS_RELEASE: release,
    MATRIX_OUTPUT: build.output === 'standalone' ? 'standalone' : '',
    MATRIX_EXTERNAL: build.external ? '1' : '',
    NEXT_TELEMETRY_DISABLED: '1',
    // The build machine has no browser DSN: what a prerendered page then carries is a cell.
    ARGUS_BROWSER_DSN: '',
    ARGUS_DSN: '',
  };
  const args = [nextBin(), 'build', ...(build.bundler === 'turbopack' ? ['--turbopack'] : [])];
  const t0 = Date.now();
  const r = await runLogged(process.execPath, args, env, join(dir, 'build.log'));
  const info = { web, node: `${web}-node`, release, ms: Date.now() - t0, log: r.text, ok: r.code === 0 };
  if (!info.ok) return info;
  if (build.output === 'standalone') {
    // As Next documents for standalone: the server does not serve .next/static unless it is copied.
    const server = findStandaloneServer(join(APP, '.next', 'standalone'));
    if (!server) return { ...info, ok: false, error: 'no server.js under .next/standalone' };
    cpSync(join(APP, '.next', 'static'), join(dirname(server), '.next', 'static'), { recursive: true });
    info.server = server;
  }
  return info;
}

function findStandaloneServer(dir) {
  const want = join(dir, relative(ROOT, APP), 'server.js');
  if (existsSync(want)) return want;
  return existsSync(join(dir, 'server.js')) ? join(dir, 'server.js') : undefined;
}

/** Servers still up: a run that throws stops them on its way out. */
const running = new Set();

class AppServer {
  constructor(build, info, env, file) {
    this.build = build;
    this.info = info;
    this.env = env;
    this.file = file;
  }
  async start() {
    running.add(this);
    const env = { ...process.env, ...this.env, PORT: String(APP_PORT), HOSTNAME: '127.0.0.1', NODE_ENV: 'production', NEXT_TELEMETRY_DISABLED: '1' };
    const [cmd, args, cwd] = this.info.server
      ? [process.execPath, [this.info.server], dirname(this.info.server)]
      : [process.execPath, [nextBin(), 'start', '-p', String(APP_PORT), '-H', '127.0.0.1'], APP];
    this.out = [];
    this.child = spawn(cmd, args, { cwd, env, stdio: ['ignore', 'pipe', 'pipe'], detached: true });
    this.child.stdout.on('data', (d) => this.out.push(d));
    this.child.stderr.on('data', (d) => this.out.push(d));
    const up = await until(async () => (await fetch(`http://127.0.0.1:${APP_PORT}/work`)).status === 200, 30_000, 250);
    if (!up) throw new Error(`the ${this.build.id} server did not answer on :${APP_PORT}`);
  }
  async stop() {
    if (!this.child) return;
    const done = new Promise((r) => this.child.once('exit', r));
    try {
      process.kill(-this.child.pid, 'SIGTERM'); // next start forks next-server: the whole group
    } catch {
      /* gone */
    }
    await Promise.race([done, sleep(5000)]);
    try {
      process.kill(-this.child.pid, 'SIGKILL');
    } catch {
      /* gone */
    }
    writeFileSync(this.file, Buffer.concat(this.out).toString('utf8'));
    this.child = undefined;
    running.delete(this);
  }
}

/* --------------------------------------------------------------------------------- browsers */

const launched = new Map();
async function engine(name) {
  if (launched.has(name)) return launched.get(name);
  let entry;
  try {
    entry = { browser: await pw[name].launch(), version: '' };
    entry.version = entry.browser.version();
  } catch (e) {
    entry = { error: String(e.message ?? e).split('\n')[0] };
  }
  launched.set(name, entry);
  return entry;
}

const BLOCK_STORAGE = () => {
  const deny = () => {
    throw new DOMException('The operation is insecure.', 'SecurityError');
  };
  try {
    Object.defineProperty(window, 'indexedDB', { configurable: true, get: () => ({ open: deny, deleteDatabase: deny, databases: deny }) });
  } catch {
    /* ignore */
  }
  for (const name of ['localStorage', 'sessionStorage']) {
    try {
      Object.defineProperty(window, name, { configurable: true, get: deny });
    } catch {
      /* ignore */
    }
  }
};

/**
 * What a test harness, a browser extension, a corporate proxy's injected script or a service
 * worker does: every `fetch` of the page carries one more header. Installed before the page's
 * scripts, so the SDK's own (captured) fetch is the wrapped one too.
 */
const PAGE_HEADER = 'x-matrix-smoke';
const ADD_PAGE_HEADER = (name) => {
  const original = window.fetch;
  window.fetch = function (input, init) {
    const headers = new Headers((init && init.headers) || (input instanceof Request ? input.headers : undefined));
    headers.set(name, '1');
    return original.call(this, input, { ...init, headers });
  };
};

async function pageDiagnosis(page) {
  const input = await page.evaluate(`(${diagnosticInput.toString()})()`);
  return diagnose(input);
}

/* -------------------------------------------------------------------------------- the drives */

/**
 * One function per `drive` of the matrix: performs the cell and returns what it observed for the
 * checks (status codes, diagnostics, proxy entries, …). Browser drives get a fresh context.
 */
const DRIVES = {
  async http(cell) {
    const res = await fetch(`http://127.0.0.1:${APP_PORT}${cell.path}`);
    const body = await res.text();
    const problems = [];
    if (cell.status !== undefined && res.status !== cell.status) problems.push(`HTTP ${res.status}, expected ${cell.status}`);
    if (cell.body && !body.includes(cell.body)) problems.push(`the response does not contain ${JSON.stringify(cell.body)}`);
    return { problems };
  },
  async edge_capabilities(cell, ctx) {
    // A second Edge failure: its flush carries the health report the first error queued. Read at
    // once: the API lists the latest 20 reporting runtimes, and the browser cells bring dozens.
    const o = await DRIVES.http({ path: cell.path, status: 500 });
    o.health = await until(async () => {
      const r = await ctx.api('/health/sdk?hours=1');
      return JSON.stringify(r.data ?? r).includes(cell.expect.health_sdk) ? r : undefined;
    }, 30_000, 1000);
    return o;
  },
  async browser_click(cell, ctx) {
    const page = await ctx.newPage(cell);
    if (cell.click) await page.click(cell.click);
    if (cell.wait_selector) await page.waitForSelector(cell.wait_selector, { timeout: 15_000 * WAIT });
    if (cell.wait_text) await page.waitForSelector(`text=${cell.wait_text}`, { timeout: 15_000 * WAIT });
    await ctx.settle(page);
    return { problems: [] };
  },
  async browser_goto(cell, ctx) {
    return DRIVES.browser_click({ ...cell, click: undefined }, ctx);
  },
  async chunk_blocked(cell, ctx) {
    const page = await ctx.newPage(cell);
    await page.waitForLoadState('networkidle');
    // Only requests made from now on: the page itself is loaded, its lazy chunk is not.
    await page.route('**/_next/static/**', (r) => r.abort('connectionrefused'));
    await page.click('#load-panel');
    await ctx.settle(page);
    return { problems: [] };
  },
  /**
   * The delivery cells, each repetition with its own label in the message (`{label}` in the path).
   * After the page is gone the browser (profile) stays open for a few seconds, as a real one does
   * after a navigation or a tab close; `quit` closes the whole profile at once instead.
   */
  async leave(cell, ctx) {
    return repeatDelivery(cell, ctx, async (page) => {
      await page.click('#leave', { noWaitAfter: true });
      await page.waitForURL('**/work/next', { timeout: 15_000 * WAIT });
      await sleep(3000);
      await page.close();
    });
  },
  async leave_close(cell, ctx) {
    return repeatDelivery(cell, ctx, async (page) => {
      // The error and the close in one go: no timer of the page runs in between. The button does
      // not navigate: closing a Chromium page while its own navigation starts could hang the close.
      await page.evaluate(() => {
        setTimeout(() => document.getElementById('leave-stay')?.click(), 0);
      });
      await sleep(30);
      if (!cell.quit) {
        await closePage(page);
        await sleep(3000);
      } else {
        // The whole browser process goes away with the tab (its own browser, see repeatDelivery):
        // no pagehide work, no in-flight request of the page survives it.
        await closeBrowser(page.context().browser());
      }
    });
  },
  /** Offline, the error, the tab closes at once; back online, the site is opened again in the same profile. */
  async revisit(cell, ctx) {
    return repeatDelivery(cell, ctx, async (page) => {
      const context = page.context();
      await context.setOffline(true);
      await page.evaluate(() => {
        setTimeout(() => document.getElementById('leave-stay')?.click(), 0);
      });
      await sleep(30);
      await closePage(page);
      await context.setOffline(false);
      const again = await context.newPage();
      await again.goto(`http://127.0.0.1:${APP_PORT}/work?e=${ctx.engineName}`);
      await ctx.settle(again);
    });
  },
  async storage_blocked(cell, ctx) {
    const page = await ctx.newPage(cell, { initScript: BLOCK_STORAGE });
    await sleep(300);
    await page.click(cell.click);
    const d = await pageDiagnosis(page);
    await ctx.settle(page);
    return { problems: [], diagnose: d };
  },
  /**
   * Every fetch of the page carries an extra header: the error is delivered and the console stays clean.
   * Judged on what the page sends while it is open (the error at capture, the 5 s flush). Closing the
   * page sends once more from pagehide (a keepalive fetch, a beacon); a request that the close itself
   * tears down is recorded in the evidence, not counted: the browser decides whether it survives the
   * page, as in the unload / close cells.
   *
   * The error also leaves at capture by sendBeacon (key in the query, text/plain: no preflight, and no
   * page header — a beacon is not a fetch). Firefox 157 under Playwright reports every cross-origin
   * sendBeacon as a failed request (NS_ERROR_DOM_NETWORK_ERR) although the server got it and answered
   * 200, whatever the CORS answer (measured 2026-11-15 against a bare server: with `*` and with the
   * origin + credentials alike; no console message; Chromium and WebKit report nothing). The SDK never
   * reads a beacon's answer (`unconfirmed`, resent by fetch). Such a beacon counts only when Argus did
   * not answer it 200 (the proxy's record); otherwise it is noted.
   */
  async page_header(cell, ctx) {
    const label = `${cell.label}-${letters()}`;
    const since = Date.now();
    const page = await ctx.newPage({ ...cell, path: cell.path.replace('{label}', label) }, { initScript: [ADD_PAGE_HEADER, PAGE_HEADER] });
    const consoleErrors = [];
    const failed = [];
    let closing = false;
    page.on('console', (m) => {
      if (m.type() === 'error' && !m.text().includes('matrix delivery')) consoleErrors.push(m.text().slice(0, 300));
    });
    page.on('requestfailed', (r) => {
      if (!r.url().includes(`:${PROXY_PORT}/`)) return;
      const h = r.headers();
      failed.push({ closing, at: Date.now() - since, method: r.method(), url: r.url().replace(/key=[^&]+/, 'key=…'), beacon: r.url().includes('key='), error: r.failure()?.errorText ?? 'failed', page_header: h[PAGE_HEADER] !== undefined, type: h['content-type'] });
    });
    await page.waitForLoadState('networkidle');
    await page.click(cell.click);
    // The SDK's 5 s flush, then every preflight of the page must have its answer.
    await sleep(6000);
    await until(() => ctx.proxy.preflights.filter((p) => p.at >= since).every((p) => p.status !== undefined || p.error), 10_000, 200);
    const open = { preflights: ctx.proxy.preflights.filter((p) => p.at >= since), sent: ctx.proxy.entries.filter((e) => e.at >= since) };
    closing = true;
    await ctx.settle(page);
    const problems = [];
    const describe = (p) => `${p.status ?? p.error ?? 'no answer'}: asked ${JSON.stringify(p.request)}, answered ${JSON.stringify(p.response ?? {})}`;
    const asked = open.preflights.filter((p) => p.asked.toLowerCase().includes(PAGE_HEADER));
    const sent = open.sent.filter((e) => e.transport === 'fetch' && e.pageHeader);
    if (!asked.length) problems.push(`no preflight asked for ${PAGE_HEADER}: the wrapper did not reach the SDK's fetch`);
    for (const p of asked) if (!(p.status < 400) || !(p.allowed ?? '').toLowerCase().includes(PAGE_HEADER)) problems.push(`a preflight failed (${describe(p)})`);
    if (!sent.some((e) => e.status === 200)) problems.push(`no fetch with ${PAGE_HEADER} was answered 200 (${sent.map((e) => e.status ?? e.error).join(', ') || 'none sent'})`);
    const beacons = open.sent.filter((e) => e.transport === 'beacon');
    const beaconOk = beacons.length > 0 && beacons.every((e) => e.status === 200);
    const answerOnly = failed.filter((f) => !f.closing && f.beacon && beaconOk);
    const whileOpen = failed.filter((f) => !f.closing && !answerOnly.includes(f));
    if (answerOnly.length) log(`   note: ${cell.id} ${ctx.engineName}: ${answerOnly.length} beacon(s) reported failed by the browser, answered ${beacons.map((e) => e.status).join(', ')} by Argus (Firefox reports every cross-origin sendBeacon so)`);
    if (whileOpen.length) problems.push(`ingest requests failed while the page was open: ${JSON.stringify(whileOpen)}; preflights: ${open.preflights.map(describe).join(' | ')}`);
    if (consoleErrors.length) problems.push(`console errors: ${consoleErrors.join(' | ')}`);
    const atClose = failed.filter((f) => f.closing);
    if (atClose.length) log(`   note: ${cell.id} ${ctx.engineName}: torn down with the page (not counted): ${JSON.stringify(atClose)}`);
    return { problems, labels: [label], copies: [[]], transports: [...new Set(sent.map((e) => e.transport))] };
  },
  async offline(cell, ctx) {
    const page = await ctx.newPage(cell);
    await page.waitForLoadState('networkidle');
    const before = ctx.proxy.entries.length;
    await page.context().setOffline(true);
    await page.click(cell.click);
    // The SDK's 5 s flush runs while offline: nothing may reach Argus, nothing may be dropped.
    await sleep(7000);
    const whileOffline = ctx.proxy.entries.length - before;
    await page.context().setOffline(false);
    await ctx.settle(page);
    return { problems: whileOffline > 0 ? [`${whileOffline} request(s) reached the proxy while the browser was offline`] : [] };
  },
  async csp(cell, ctx) {
    const page = await ctx.newPage(cell);
    await page.click(cell.click);
    // The violation happens on the first send (the 5 s flush).
    const d = await until(async () => {
      const r = await pageDiagnosis(page);
      return r.problems.some((p) => p.code === 'csp_blocked') ? r : undefined;
    }, 15_000);
    return { problems: [], diagnose: d ?? (await pageDiagnosis(page)) };
  },
  async static_page(cell, ctx) {
    const page = await ctx.newPage(cell);
    const html = await page.content();
    const d = await pageDiagnosis(page);
    const problems = [];
    if (/name="argus-dsn"/.test(html)) problems.push('the prerendered page carries a DSN meta tag');
    let doctor;
    if (ctx.engineName === 'chromium') {
      doctor = await runDoctor(`http://127.0.0.1:${APP_PORT}${cell.path}`, ctx);
      writeFileSync(join(ctx.dir, 'doctor-static-page.json'), JSON.stringify(doctor, null, 1));
    }
    return { problems, diagnose: d, doctor };
  },
  async behaviour(cell, ctx) {
    const sample = async (query) => {
      const page = await ctx.newPage({ path: `${cell.path}${query}` });
      await page.waitForFunction(() => !!window.__work);
      for (let i = 0; i < 12; i++) {
        await page.click('#work-click');
        await sleep(60);
      }
      await page.click('#work-fetch');
      await page.waitForFunction(() => !!window.__work?.echo);
      await page.click('#work-throw');
      await sleep(300);
      // Client navigations there and back (popstate), five times: the median is compared.
      for (let i = 1; i <= 5; i++) {
        await page.click('#work-nav');
        await page.waitForSelector('#work-next');
        await page.waitForFunction((n) => (window.__work?.navs.length ?? 0) >= n, i);
        if (i < 5) {
          await page.goBack();
          await page.waitForSelector('#work-click');
        }
      }
      const probe = await page.evaluate(() => window.__work ?? null);
      // Away to another document and back: restored from the bfcache, the old window (and its
      // probe) is still there; otherwise the page loads afresh without one.
      await sleep(5500); // the SDK's own flush, before the page goes away
      await page.goto(`http://127.0.0.1:${APP_PORT}/static-page`);
      await page.goBack({ waitUntil: 'load' });
      await page.waitForSelector('#work-next');
      // A late redirect of the restored page can still replace the context once: read again then.
      let persisted;
      for (let i = 0; i < 3 && persisted === undefined; i++) {
        persisted = await page.evaluate(() => !!window.__work).catch(async () => {
          await page.waitForLoadState('load');
          return undefined;
        });
      }
      if (probe) probe.persisted = !!persisted;
      await page.close();
      return probe;
    };
    // Once each way first, unmeasured: the first visit of a route pays for the server's own warm-up.
    await sample(`?argus=off&e=${ctx.engineName}`);
    await sample(`?e=${ctx.engineName}`);
    const off = await sample(`?argus=off&e=${ctx.engineName}`);
    const on = await sample(`?e=${ctx.engineName}`);
    return { problems: compareBehaviour(off, on, cell.expect), off, on };
  },
};

/**
 * Closes a tab the way a user does; bounded, because Playwright's close of a Chromium page has been
 * seen to hang on the Linux runner. A close that does not answer is counted (`closeTimeouts`),
 * not waited for: the browser goes on, as it would for a user.
 */
let closeTimeouts = 0;
async function closePage(page) {
  const closed = await Promise.race([page.close({ runBeforeUnload: false }).then(() => true, () => true), sleep(15_000).then(() => false)]);
  if (!closed) closeTimeouts++;
}

async function closeBrowser(browser) {
  await Promise.race([browser.close().catch(() => undefined), sleep(10_000)]);
}

async function repeatDelivery(cell, ctx, act) {
  const labels = [];
  for (let n = 0; n < repeatsOf(cell); n++) {
    const label = `${cell.label}-${letters()}`;
    const path = cell.path.replace('{label}', label);
    let page;
    if (cell.quit) {
      // A browser of its own per repetition: quitting it must not end the other cells' browser.
      const own = await pw[ctx.engineName].launch();
      page = await (await own.newContext()).newPage();
      await page.goto(`http://127.0.0.1:${APP_PORT}${path}&e=${ctx.engineName}`);
    } else page = await ctx.newPage({ ...cell, path });
    await page.waitForLoadState('networkidle');
    await act(page);
    labels.push(label);
  }
  await sleep(1500);
  const copies = labels.map((l) => ctx.proxy.entries.filter((e) => e.text.includes(`(${l})`)).map((e) => `${e.transport}${e.status && e.status !== 200 ? `:${e.status}` : ''}`));
  const timeouts = closeTimeouts;
  closeTimeouts = 0;
  return { problems: [], labels, copies, transports: [...new Set(copies.flat())], closeTimeouts: timeouts };
}

function median(xs) {
  const s = [...xs].sort((a, b) => a - b);
  return s.length ? s[Math.floor(s.length / 2)] : NaN;
}

function compareBehaviour(off, on, expect) {
  const problems = [];
  if (!off || !on) return ['the work page did not record its probe'];
  const same = (what, a, b) => {
    if (JSON.stringify(a) !== JSON.stringify(b)) problems.push(`${what}: ${JSON.stringify(a)} without the SDK, ${JSON.stringify(b)} with it`);
  };
  same('fetch result', off.echo, on.echo);
  same('window.onerror calls', off.onerrorCalls, on.onerrorCalls);
  same('unhandledrejection events', off.rejectionEvents, on.rejectionEvents);
  same('rejection default prevented', off.rejectionPrevented, on.rejectionPrevented);
  same('restored from bfcache', !!off.persisted, !!on.persisted);
  const types = (p) => Object.keys(p.observed).filter((k) => p.observed[k] > 0).sort();
  for (const t of types(off)) if (!types(on).includes(t)) problems.push(`the app's own PerformanceObserver got no ${t} entries with the SDK on`);
  // clicks = [total, handler, total, handler, …]: compare click → next frame.
  const frame = (p) => median(p.clicks.filter((_, i) => i % 2 === 0));
  const overhead = frame(on) - frame(off);
  if (!(overhead <= expect.max_click_overhead_ms)) problems.push(`click → next frame median ${frame(on)} ms with the SDK, ${frame(off)} ms without (more than ${expect.max_click_overhead_ms} ms)`);
  const nav = median(on.navs) - median(off.navs);
  if (!(nav <= expect.max_nav_overhead_ms)) problems.push(`client navigation median ${median(on.navs)} ms with the SDK (${on.navs.join(', ')}), ${median(off.navs)} ms without (${off.navs.join(', ')}): more than ${expect.max_nav_overhead_ms} ms`);
  return problems;
}

/** Not spawnSync: the ingest proxy the doctor probes runs in this process's event loop. */
async function runDoctor(appUrl, ctx) {
  const chrome = pw.chromium.executablePath();
  const args = [join(ROOT, 'packages', 'build-tools', 'bin', 'argus-build.cjs'), 'doctor', '--dir', APP, '--dsn', ctx.browserDsn, '--app-url', appUrl, '--browser', chrome, '--page-wait', '4', '--work-dir', ctx.dir, '--json'];
  const r = await runLogged(process.execPath, args, {}, join(ctx.dir, 'doctor-static-page.log'), ctx.dir);
  try {
    return JSON.parse(r.text.slice(r.text.indexOf('{')));
  } catch {
    return { error: r.text.slice(0, 300) };
  }
}

/* -------------------------------------------------------------------------------- the checks */

function frameOf(event) {
  const frames = (event.derived?.exceptions ?? []).flatMap((e) => e.frames ?? []);
  return { frames, top: frames.find((f) => f.in_app) };
}

/**
 * The app's file, named from the app directory (webpack) or from the bundler's root, which in this
 * monorepo is the repository root (Turbopack: `examples/next-matrix/lib/…`). Both are the right
 * file; which one a build produces is recorded in the evidence, not hidden.
 */
const APP_FROM_ROOT = relative(ROOT, APP);
function sameFile(file, want) {
  return file === want || file === `${APP_FROM_ROOT}/${want}`;
}

function titleMatches(site, title) {
  return site.titles.some((t) => title.includes(t));
}

/** Every stored event of the project's issues of a platform, with its issue id and title; cached per check pass. */
const eventCache = new Map();
async function projectEvents(api, platform) {
  const cache = eventCache.get(api) ?? new Map();
  eventCache.set(api, cache);
  if (cache.has(platform)) return cache.get(platform);
  const issues = (await allIssues(api)).filter((i) => i.platform === platform);
  const out = [];
  for (const i of issues) for (const e of await issueEvents(api, i)) out.push({ ...e, issue_id: i.id, issue_title: i.title });
  cache.set(platform, out);
  return out;
}

/** Every page of a list endpoint (`next_cursor`): a repeated cell has more occurrences than one page. */
async function allPages(api, path) {
  const out = [];
  let cursor;
  for (let i = 0; i < 1000; i++) {
    const sep = path.includes('?') ? '&' : '?';
    const r = await api(`${path}${sep}limit=100${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`);
    out.push(...(r.data ?? []));
    cursor = r.next_cursor;
    if (!cursor) break;
  }
  return out;
}
const allIssues = (api) => allPages(api, '/issues');

async function issueEvents(api, issue) {
  const rows = await allPages(api, `/issues/${issue.id}/events`);
  // A row may be the stored event itself or a reference to it.
  return Promise.all(rows.map(async (row) => (row.raw ? row : (await api(`/events/${row.event_id ?? row.id}`)).data)));
}

/**
 * Checks one cell's expectation against the project. `expected` is the number of occurrences of
 * the site this cell is responsible for in this engine (browser) or build (server).
 */
async function checkIssue(cell, exp, ctx) {
  const problems = [];
  const site = SITES[exp.site];
  const tag = ctx.engineName ? `[${ctx.engineName}]` : undefined;
  // The message template is part of an issue's identity: a tagged site is one issue per engine
  // (and per cell message). An untagged one (chunk, hydration) may be one issue per engine too,
  // because the engines' own frames differ: its occurrences are summed over the issues.
  // Occurrences are found by their own message, not by issue title: an issue is titled after its
  // first event, and the issue identity (message template + frames) may put two engines, or the
  // error and the rejection of one handler, into one issue. What must hold is per occurrence.
  const all = await projectEvents(ctx.api, exp.platform);
  const messageOf = (e) => (e.raw?.exception?.values ?? []).map((v) => `${v.type ?? ''}: ${v.message ?? ''}`).join(' ');
  const mine = all.filter((e) => {
    const msg = messageOf(e);
    // A site found by its own message matches on the message only; the others (a React or bundler
    // error whose text the server may normalise) also on the issue's title.
    if (!site.titles.some((t) => msg.includes(t) || (!site.tagged && (e.issue_title ?? '').includes(t)))) return false;
    if (exp.message && !msg.includes(exp.message)) return false;
    return exp.platform === 'web' && tag && site.tagged ? msg.includes(tag) : true;
  });
  const issueIds = new Set(mine.map((e) => e.issue_id));
  const want = ctx.expectedCount(cell, exp);
  if (mine.length !== want) problems.push(`${mine.length} occurrence(s) of this cell, expected ${want} (in ${issueIds.size} issue(s))`);
  const ev = mine[0];
  if (!ev) return problems;
  const raw = ev.raw;
  const exc = raw.exception ?? {};
  if (exp.mechanism && exc.mechanism !== exp.mechanism) problems.push(`mechanism ${exc.mechanism}, expected ${exp.mechanism}`);
  const set = exp.platform === 'web' ? ctx.build.web : ctx.serverSet;
  // Every occurrence, not only the sample: each must name the build that produced it.
  for (const e of mine) {
    if (set !== null && e.raw.artifact_set_id !== set) problems.push(`artifact_set_id ${e.raw.artifact_set_id}, expected ${set} (this build)`);
    if (e.raw.release !== ctx.build.release) problems.push(`release ${e.raw.release}, expected ${ctx.build.release}`);
  }
  for (const [k, v] of Object.entries(exp.attributes ?? {})) {
    if ((raw.attributes ?? {})[k] !== v) problems.push(`attribute ${k}=${JSON.stringify((raw.attributes ?? {})[k])}, expected ${JSON.stringify(v)}`);
  }
  if (exp.digest && !(raw.attributes ?? {}).digest) problems.push('no digest recorded');
  const { top } = frameOf(ev);
  let where = top ? `${top.file}:${top.line} ${top.function ?? ''}`.trim() : 'no in-app frame';
  if (site.frames === 'build_only') {
    where = mine.map((e) => {
      const t = frameOf(e).top;
      return t ? `${t.file}:${t.line}` : 'no in-app frame';
    }).join(', ');
  } else if (site.frames === 'none_in_app') {
    if (top) problems.push(`an in-app frame was expected nowhere (React internals), got ${where}`);
  } else if (site.file) {
    // Every occurrence's own top in-app frame, resolved from this build's maps. An event whose other
    // frames did not all resolve is `partial` (Firefox: frames of browser internals); that is noted.
    for (const e of mine) {
      const t = frameOf(e).top;
      const at = t ? `${t.file}:${t.line} ${t.function ?? ''}`.trim() : 'no in-app frame';
      if (!['symbolicated', 'partial'].includes(e.symbolication_status)) problems.push(`symbolication ${e.symbolication_status} (${e.derived?.detail ?? ''})`);
      else if (!t || t.status !== 'symbolicated' || !sameFile(t.file, site.file) || t.line !== site.line) problems.push(`top in-app frame ${at}, expected ${site.file}:${site.line}`);
      else if (site.function && t.function !== site.function) problems.push(`function ${t.function}, expected ${site.function}`);
    }
    const partial = mine.filter((e) => e.symbolication_status === 'partial').length;
    if (partial) where += ` (${partial} of ${mine.length} event(s) partial: other frames unresolved)`;
  }
  if (exp.timeline || exp.observed_digest) {
    const sessionEvents = [];
    for (const e of exp.observed_digest ? ctx.browserSessions : [raw.session_id]) {
      if (!e) continue;
      const t = await ctx.api(`/sessions/${e}/timeline`);
      sessionEvents.push(...(t.data?.events ?? []));
    }
    if (exp.timeline) {
      const hit = sessionEvents.find((x) => x.name === exp.timeline.name && Object.entries(exp.timeline.attributes).every(([k, v]) => (x.attributes ?? x.raw?.attributes ?? {})[k] === v));
      if (!hit) problems.push(`the session has no ${exp.timeline.name} ${JSON.stringify(exp.timeline.attributes)} before the error`);
    }
    if (exp.observed_digest) {
      const digests = new Set(mine.map((e) => e.raw?.attributes?.digest).filter(Boolean));
      const seen = sessionEvents.filter((x) => x.name === 'next.server_error.observed' && digests.has((x.attributes ?? x.raw?.attributes ?? {}).digest));
      if (seen.length === 0) problems.push('no next.server_error.observed with the server digest in the browser session');
    }
  }
  return { problems: [...new Set(problems)], where };
}

/* ---------------------------------------------------------------------------------- the run */

/** Occurrences are counted per site and platform; per engine for tagged browser sites; per message where a cell names one. */
function countKey(site, platform, engineName, message = '') {
  const eng = platform === 'web' && SITES[site]?.tagged && engineName ? engineName : '-';
  return `${site}|${platform}|${eng}|${message ?? ''}`;
}

const results = [];
function record(build, engineName, cell, status, detail, extra = {}) {
  results.push({ build: build.id, engine: engineName ?? '-', cell: cell.id, title: cell.title, status, detail, ...extra });
  log(`   ${status.padEnd(11)} ${build.id} ${engineName ?? '-'} ${cell.id}${detail ? `: ${detail}` : ''}`);
}

function cellsFor(build, scope) {
  return matrix.cells.filter((c) => c.scope === scope && (!c.builds || c.builds.includes(build.id)) && (!ONLY_CELLS || ONLY_CELLS.has(c.id)) && (!CI || c.ci !== false));
}

function enginesFor(build, cell) {
  return build.engines.filter((e) => (!cell.engines || cell.engines.includes(e)) && (!ONLY_ENGINES || ONLY_ENGINES.has(e)));
}

async function main() {
  const builds = matrix.builds.filter((b) => (!ONLY_BUILDS || ONLY_BUILDS.has(b.id)) && (!CI || b.ci));
  const proxy = new IngestProxy(PROXY_PORT, ARGUS_URL);
  await proxy.start();
  let skewPage; // the version-skew page of the previous build, still open
  let nextSkew; // this build's, opened before its server stops
  let failed = 0;
  try {
    for (const [index, build] of builds.entries()) {
      const dir = join(OUT, build.id);
      mkdirSync(dir, { recursive: true });
      log(`== ${build.id}: ${build.bundler}, output ${build.output}, @getargus/node ${build.external ? 'external' : 'compiled'}`);
      const project = bootstrap(`g8-${RUN}-${build.id}`);
      const info = await buildApp(build, project, dir);
      const buildChecks = [];
      if (!info.ok) {
        for (const cell of matrix.cells) record(build, undefined, cell, 'failed', `build failed: ${info.error ?? info.log.split('\n').filter((l) => /error|failed/i.test(l)).slice(0, 3).join(' / ')}`);
        failed++;
        continue;
      }
      log(`   built in ${(info.ms / 1000).toFixed(0)} s`);
      for (const id of [info.web, info.node]) {
        const st = await apiOf(project)(`/artifact-sets/${id}`).catch((e) => ({ data: { status: String(e.message) } }));
        const status = st.data?.status ?? st.status;
        if (status !== 'ready') buildChecks.push(`artifact set ${id} is ${status} (see build.log)`);
      }
      if (build.external && !/is in serverExternalPackages/.test(info.log)) buildChecks.push('no build note about the external @getargus/node');
      const dsnUrl = new URL(project.dsn);
      dsnUrl.port = String(PROXY_PORT);
      const browserDsn = dsnUrl.toString().replace(/\/$/, '');
      const serverEnv = { ARGUS_DSN: project.dsn, ARGUS_BROWSER_DSN: browserDsn, ARGUS_RELEASE: info.release, ARGUS_ENVIRONMENT: 'g8-matrix' };
      // No ARGUS_SERVER_ARTIFACT_SET_ID for the external build either: whether the id still reaches
      // the server SDK is what that build checks.
      const server = new AppServer(build, info, serverEnv, join(dir, 'server.log'));
      await server.start();

      // The previous build's page asks for its chunk now that this build serves.
      if (skewPage) {
        await skewPage.page.click('#load-panel').catch(() => undefined);
        await sleep(3000);
        skewPage.done = true;
      }

      const api = apiOf(project);
      const counts = new Map(); // site|platform|engine|message → occurrences the run caused
      const bump = (site, platform, eng, n = 1, message = '') => {
        const k = countKey(site, platform, eng, message);
        counts.set(k, (counts.get(k) ?? 0) + n);
      };
      const browserSessions = [];
      const observations = [];
      const base = { build: { ...info }, api, browserSessions, serverSet: build.external ? info.node : info.node };

      // Server cells.
      for (const cell of cellsFor(build, 'server')) {
        try {
          const ctxE = { ...base, engineName: undefined };
          let o;
          if (cell.drive === 'browser_click') {
            const eng = await engine('chromium');
            if (eng.error) {
              record(build, undefined, cell, 'not_run', `chromium: ${eng.error}`);
              continue;
            }
            log(`   … ${cell.id}`);
            o = await bounded(cell.id, withContext(eng.browser, 'chromium', { proxy, dir, browserDsn, sessions: browserSessions }, (c) => DRIVES[cell.drive](cell, c)));
          } else o = await bounded(cell.id, DRIVES[cell.drive](cell, ctxE));
          if (cell.expect.site) bump(cell.expect.site, cell.expect.platform, undefined, cell.expect.count ?? 1, cell.expect.message);
          observations.push({ cell, engineName: undefined, o });
        } catch (e) {
          record(build, undefined, cell, 'failed', `drive: ${e.message}`);
          failed++;
        }
      }

      // Browser cells, per engine.
      for (const engineName of build.engines.filter((e) => !ONLY_ENGINES || ONLY_ENGINES.has(e))) {
        const eng = await engine(engineName);
        for (const cell of cellsFor(build, 'browser')) {
          if (!enginesFor(build, cell).includes(engineName)) continue;
          if (eng.error) {
            record(build, engineName, cell, 'not_run', `${engineName} could not be launched here: ${eng.error}`);
            continue;
          }
          if (cell.drive === 'skew') {
            if (index === builds.length - 1) {
              record(build, engineName, cell, 'not_run', 'last build of the run: no later build replaces it');
              continue;
            }
            const context = await eng.browser.newContext();
            const page = await context.newPage();
            await page.goto(`http://127.0.0.1:${APP_PORT}/chunk?e=${engineName}`);
            await page.waitForLoadState('networkidle');
            // Takes over from the previous build's page once that one is checked (end of this build).
            // Its occurrence is not counted here: it happens during the next build.
            nextSkew = { page, context, build, info, project, cell, engineName, api, counts };
            continue;
          }
          try {
            log(`   … ${engineName} ${cell.id}`);
            const o = await bounded(cell.id, withContext(eng.browser, engineName, { proxy, dir, browserDsn, sessions: browserSessions }, (c) => DRIVES[cell.drive](cell, c)), (cell.drive === 'behaviour' ? 240_000 : 120_000) * repeatsOf(cell));
            if (cell.expect.site) bump(cell.expect.site, cell.expect.platform, engineName, (cell.expect.count ?? 1) * repeatsOf(cell), cell.expect.message);
            for (const s of cell.expect.sites ?? []) bump(s, 'web', engineName, cell.expect.count ?? 1);
            observations.push({ cell, engineName, o });
          } catch (e) {
            record(build, engineName, cell, 'failed', `drive: ${String(e.message).split('\n')[0]}`);
            failed++;
          }
        }
      }

      // Wait until the worker has processed everything the cells caused, then check.
      // Every occurrence the cells caused is stored and grouped (none provisional any more).
      const expected = [...counts.values()].reduce((a, n) => a + n, 0);
      await until(async () => {
        const issues = await allIssues(api);
        return issues.reduce((a, i) => a + i.occurrence_count, 0) >= expected && issues.every((i) => !i.provisional);
      }, 60_000, 1000);
      eventCache.clear();
      await sleep(2000); // a late duplicate would show up now

      const ctxFor = (engineName) => ({
        ...base,
        engineName,
        expectedCount: (cell, exp) => counts.get(countKey(exp.site, exp.platform, engineName, exp.message)) ?? 0,
      });

      for (const { cell, engineName, o } of observations) {
        const problems = [...(o.problems ?? [])];
        const exp = cell.expect;
        let where = '';
        if (exp.site) {
          const r = await checkIssue(cell, exp, ctxFor(engineName));
          problems.push(...(Array.isArray(r) ? r : r.problems));
          where = Array.isArray(r) ? '' : r.where;
        }
        for (const s of exp.sites ?? []) {
          const r = await checkIssue(cell, { site: s, platform: 'web' }, ctxFor(engineName));
          problems.push(...(Array.isArray(r) ? r : r.problems).map((p) => `${s}: ${p}`));
        }
        let open;
        if (o.labels) {
          // One occurrence per repetition, whatever reached the server how many times.
          const stored = await projectEvents(api, 'web');
          const msgs = stored.map((e) => (e.raw?.exception?.values ?? []).map((v) => v.message ?? '').join(' '));
          const per = o.labels.map((l) => msgs.filter((m) => m.includes(`(${l})`)).length);
          const lost = per.filter((n) => n === 0).length;
          const doubled = per.filter((n) => n > 1).length;
          const resent = o.copies.filter((c) => c.length > 1).length;
          if (lost) problems.push(`${lost} of ${per.length} repetition(s) not delivered`);
          if (doubled) problems.push(`${doubled} of ${per.length} repetition(s) stored more than once`);
          // Whether a copy is cancelled with the page is the browser's choice: with a few repetitions
          // none may have gone twice. From 10 on, at least one must have (MATRIX_REPEAT=100: all but a few).
          if (exp.dedup && resent === 0 && per.length >= 10) problems.push('no repetition reached the server twice: deduplication was not exercised');
          if (exp.from_storage) {
            // A keepalive or beacon copy is plain JSON the proxy can read; the next visit's spool
            // drain is gzip. Chromium may still send the closed tab's keepalive request once the
            // network is back: either way the occurrence must be there exactly once.
            const early = o.copies.filter((c) => c.length > 0).length;
            where = `${per.length} repetition(s), each stored once: ${per.length - early} sent by the next visit from storage, ${early} by the closed tab's own request once back online`;
          } else where = `${per.length} repetition(s), each stored once; ${resent} reached the server more than once (${o.transports.join(', ')})`;
          if (o.closeTimeouts) where += `; ${o.closeTimeouts} tab close(s) did not answer within 15 s (Playwright; the browser went on)`;
        }
        if (exp.transport) {
          const gap = exp.open?.[engineName];
          if (!o.transports?.length) problems.push('the proxy saw no ingest request after the page left');
          else if (!o.transports.some((t) => t.startsWith(exp.transport))) {
            // A known gap of this engine is recorded as open, never as passed.
            if (gap) open = `sent by ${o.transports.join(', ')}, not ${exp.transport}: ${gap}`;
            else problems.push(`sent by ${o.transports.join(', ')}, expected ${exp.transport}`);
          }
          if (!o.labels) where = `sent by ${o.transports?.join(', ')}`;
        }
        for (const code of exp.diagnose ?? []) {
          const codes = (o.diagnose?.problems ?? []).map((p) => p.code);
          if (!codes.includes(code)) problems.push(`getDiagnostics() has no ${code} (it has: ${codes.join(', ') || 'none'})`);
          else where = `${where ? `${where}; ` : ''}diagnostics: ${code}`;
        }
        if (exp.doctor && o.doctor !== undefined) {
          const c = (o.doctor.checks ?? []).find((x) => x.id === exp.doctor.id);
          if (!c || c.status !== exp.doctor.status) problems.push(`argus-build doctor ${exp.doctor.id}: ${c ? c.status : 'absent'}${o.doctor.error ? ` (${o.doctor.error})` : ''}`);
          else where = `${where}; doctor ${c.id} ${c.status}`;
        }
        if (cell.drive === 'behaviour' && o.on && o.off) {
          const fr = (p) => median(p.clicks.filter((_, i) => i % 2 === 0));
          where = `click→frame ${fr(o.off)} / ${fr(o.on)} ms, navigation median ${median(o.off.navs)} / ${median(o.on.navs)} ms (off / on), bfcache ${!!o.off.persisted}/${!!o.on.persisted}`;
        }
        if (cell.drive === 'edge_capabilities') {
          const h = o.health;
          const text = JSON.stringify(h ?? {});
          if (!h) problems.push(`no sdk.health from ${exp.health_sdk}`);
          for (const [k, v] of Object.entries(exp.capabilities)) if (!text.includes(`"${k}":${JSON.stringify(v)}`)) problems.push(`capability ${k}=${JSON.stringify(v)} not reported`);
          where = 'reported through sdk.health';
          writeFileSync(join(dir, 'health-sdk.json'), JSON.stringify(h ?? null, null, 1));
        }
        if (problems.length) failed++;
        record(build, engineName, cell, problems.length ? 'failed' : open ? 'open' : cell.support ? 'reported' : 'passed', problems.length ? `${problems.join('; ')}${o.transports ? ` (the proxy saw: ${o.transports.join(', ') || 'nothing'})` : ''}` : open ?? where, { support: cell.support });
      }

      // Every issue must be explained by a site the run caused (the duplicate check).
      const issues = await allIssues(api);
      const caused = new Set([...counts.keys()].map((k) => k.split('|').slice(0, 2).join('|')));
      const extra = issues.filter((i) => ![...caused].some((k) => {
        const [site, platform] = k.split('|');
        return titleMatches(SITES[site], i.title) && i.platform === platform;
      }));
      const dup = { id: 'no_duplicates', title: 'No issue that no site explains (one failure, one issue)' };
      if (extra.length || buildChecks.length) failed++;
      record(build, undefined, dup, extra.length ? 'failed' : 'passed', extra.length ? `unexplained: ${extra.map((i) => `${i.platform} ${i.title} x${i.occurrence_count}`).join(' | ')}` : `${issues.length} issue(s), all explained`);
      record(build, undefined, { id: 'build', title: 'Build: both artifact sets uploaded; warnings where a capability is lost' }, buildChecks.length ? 'failed' : 'passed', buildChecks.join('; ') || `browser ${info.web}, server ${info.node}`);

      // Keep the skew page of this build open across the next build; stop the server.
      await server.stop();

      // The skew page of the PREVIOUS build has clicked by now: check it in its own project.
      if (skewPage && skewPage.done && skewPage.build !== build) {
        const s = skewPage;
        eventCache.clear(); // that project has new occurrences since its check pass
        await until(async () => {
          const seen = (await allIssues(s.api)).filter((i) => titleMatches(SITES.chunk, i.title)).reduce((a, i) => a + i.occurrence_count, 0);
          const total = [...s.counts.entries()].filter(([k]) => k.startsWith('chunk|web|')).reduce((a, [, v]) => a + v, 0);
          return seen >= total + 1;
        }, 30_000, 1000);
        // One more than the build's own chunk cells caused; every one of them carries this build's identity.
        const r = await checkIssue(s.cell, { ...s.cell.expect }, { ...base, build: { ...s.info }, api: s.api, engineName: s.engineName, serverSet: s.info.node, expectedCount: () => (s.counts.get(countKey('chunk', 'web', s.engineName)) ?? 0) + 1 });
        const problems = Array.isArray(r) ? r : r.problems;
        if (problems.length) failed++;
        record(s.build, s.engineName, s.cell, problems.length ? 'failed' : 'passed', problems.length ? problems.join('; ') : `after ${build.id} replaced it: ${r.where}`);
        await s.context.close();
        skewPage = undefined;
      }
      if (nextSkew) {
        skewPage = nextSkew;
        nextSkew = undefined;
      }
    }
  } finally {
    for (const srv of [...running]) await srv.stop().catch(() => undefined);
    for (const { browser } of launched.values()) await browser?.close().catch(() => undefined);
    await proxy.stop();
  }
  writeResults(failed);
  return failed;
}

/** A fresh browser context per cell: no storage, cookies or service state carried between cells. */
/** A cell that hangs fails on its own instead of stalling the whole run. */
function bounded(label, promise, ms = 120_000) {
  let timer;
  return Promise.race([promise, new Promise((_, reject) => (timer = setTimeout(() => reject(new Error(`${label}: no result after ${(ms * WAIT) / 1000} s`)), ms * WAIT)))]).finally(() => clearTimeout(timer));
}

async function withContext(browser, engineName, shared, fn) {
  const contexts = [];
  const ctx = {
    engineName,
    proxy: shared.proxy,
    dir: shared.dir,
    browserDsn: shared.browserDsn,
    async newPage(cell, opts = {}) {
      const context = await browser.newContext();
      contexts.push(context);
      if (Array.isArray(opts.initScript)) await context.addInitScript(opts.initScript[0], opts.initScript[1]);
      else if (opts.initScript) await context.addInitScript(opts.initScript);
      const page = await context.newPage();
      const sep = cell.path.includes('?') ? '&' : '?';
      await page.goto(`http://127.0.0.1:${APP_PORT}${cell.path}${/[?&]e=/.test(cell.path) ? '' : `${sep}e=${engineName}`}`);
      return page;
    },
    /** Lets the SDK's 5 s flush run, notes the page's session, then a page hide delivers the rest. */
    async settle(page) {
      await sleep(6000);
      if (page.isClosed()) return;
      try {
        // The session of the page's client (the process-wide slot the SDK registers itself in).
        const sid = await page.evaluate(() => globalThis[Symbol.for('argus.client')]?.client?.session?.id);
        if (sid) shared.sessions.push(sid);
      } catch {
        /* no SDK on this page */
      }
      await page.close().catch(() => undefined);
    },
  };
  try {
    return await fn(ctx);
  } finally {
    for (const c of contexts) await Promise.race([c.close().catch(() => undefined), sleep(15_000)]);
  }
}

function writeResults(failed) {
  const engines = {};
  for (const [name, e] of launched) engines[name] = e.version || e.error;
  const summary = {};
  for (const r of results) summary[r.status] = (summary[r.status] ?? 0) + 1;
  const doc = { schema: 'argus.next-matrix', version: 1, run: RUN, generated_at: new Date().toISOString(), node: process.version, next: readNextVersion(), engines, summary, failed, results };
  writeFileSync(join(OUT, 'results.json'), JSON.stringify(doc, null, 1));
  const lines = ['| Build | Engine | Cell | Result | Evidence |', '|---|---|---|---|---|'];
  for (const r of results) lines.push(`| ${r.build} | ${r.engine} | ${r.cell} | ${r.status} | ${String(r.detail).replace(/\|/g, '\\|').slice(0, 300)} |`);
  writeFileSync(join(OUT, 'results.md'), `${lines.join('\n')}\n`);
  log(`== ${JSON.stringify(summary)} — engines ${JSON.stringify(engines)} — ${join(OUT, 'results.md')}`);
}

function readNextVersion() {
  try {
    return JSON.parse(readFileSync(join(APP, 'node_modules', 'next', 'package.json'), 'utf8')).version;
  } catch {
    return undefined;
  }
}

const failedCount = await main();
process.exit(failedCount > 0 ? 1 : 0);

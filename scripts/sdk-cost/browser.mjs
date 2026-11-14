#!/usr/bin/env node
// Cost of @getargus/browser on examples/web-basic, in headless Chrome driven over CDP.
//
//   pnpm install --frozen-lockfile && pnpm --filter @getargus/core --filter @getargus/browser --filter @getargus/build-tools build
//   node scripts/sdk-cost/browser.mjs                  # results: $OUT_DIR/browser.json (+ stdout)
//   REPS=9 SINK_PORT=56446 PORT=56444 BASELINE_PORT=56445 CHROME_PORT=56450 node scripts/sdk-cost/browser.mjs
//
// What is compared:
//   sdk       examples/web-basic built by its own build.mjs with ARGUS_DSN pointing at the sink
//             (writes the example's dist/ and src/generated/, both git-ignored, removed at the end
//             unless they were there before) and served by its serve.mjs on PORT;
//   baseline  the SAME src/main.ts and index.html, bundled with the same esbuild options, but with
//             `@getargus/browser` resolved to a stub that exports the same six functions as no-ops
//             (init returns a disabled client). Served by a copy of serve.mjs (the server code is
//             byte for byte the example's; only its directory differs) on BASELINE_PORT.
// So every difference is the SDK: its bytes, its parse/compile/evaluation, init, collectors.
//
// Per repetition and variant (interleaved), in a fresh browser context (empty cache, IndexedDB,
// sessionStorage), cache disabled:
//   - app.js transferred bytes (Network.loadingFinished encodedDataLength; serve.mjs does not
//     compress, so gzip / brotli sizes of the bundle are computed here as well);
//   - Performance.getMetrics after load + HeapProfiler.collectGarbage: ScriptDuration,
//     TaskDuration, JSHeapUsedSize;
//   - time from navigation start until the page set `#status` (main.ts does it right after
//     init() returns; a MutationObserver installed before any page script records
//     performance.now()), and the load event end; the SDK cost is the difference to baseline;
//   - sink traffic of the load itself (after clicking "Flush + health"), then of one click on each
//     event button (throw, reject, handled, fetch 404, fetch network error, navigate, operation)
//     followed by "Flush + health": requests, CORS preflights, bytes on the wire, events. This
//     part runs with the browser cache on (a disabled cache also skips Chrome's preflight cache).
//     The example's "Operation" button fails at random (50 %), so the event count varies by one.
//
// Not measurable here (needs a device): frame time on a mid/low-end phone, battery, mobile memory.
import { spawn, spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { startSink } from './ingest-sink.mjs';
import { CHROME, WEB_EXAMPLE, fmt, machine, outDir, portIsFree, summary, waitFor } from './lib.mjs';

const SELF = fileURLToPath(import.meta.url);
const REPS = Number(process.env.REPS ?? 7);
const SINK_PORT = Number(process.env.SINK_PORT ?? 56446);
const PORT = Number(process.env.PORT ?? 56444);
const BASELINE_PORT = Number(process.env.BASELINE_PORT ?? 56445);
const CHROME_PORT = Number(process.env.CHROME_PORT ?? 56450);
const BUTTONS = ['throw', 'reject', 'handled', 'fetch-404', 'fetch-fail', 'navigate', 'operation'];

const STUB = `// @getargus/browser stand-in for the baseline bundle: same exports, no SDK.
export const init = () => ({ enabled: false });
export const captureException = () => undefined;
export const flush = async () => true;
export const getHealth = async () => undefined;
export const track = () => {};
export const startOperation = (name) => ({ operation_id: '', name, succeed() {}, fail() {}, cancel() {}, track() {}, captureException: () => undefined });
`;

// Runs before any page script: records when main.ts wrote #status (right after init()).
const STATUS_PROBE = `(() => {
  const mo = new MutationObserver(() => {
    const s = document.getElementById('status');
    if (s && s.textContent !== 'starting…' && window.__statusAt === undefined) { window.__statusAt = performance.now(); mo.disconnect(); }
  });
  mo.observe(document, { subtree: true, childList: true, characterData: true });
})();`;

/* ---------------------------------------------------------------------------------------------- */

function buildBundles(work, dsn) {
  // sdk: the example's own build.
  const b = spawnSync(process.execPath, [path.join(WEB_EXAMPLE, 'build.mjs')], {
    cwd: WEB_EXAMPLE,
    env: { ...process.env, ARGUS_DSN: dsn, ARGUS_ARTIFACT_SET_ID: 'web-basic-sdk-cost' },
    encoding: 'utf8',
  });
  if (b.status !== 0) throw new Error(`web-basic build failed: ${b.stderr}`);
  // baseline: same entry and options as build.mjs, @getargus/browser → stub.
  const base = path.join(work, 'baseline');
  mkdirSync(path.join(base, 'dist'), { recursive: true });
  writeFileSync(path.join(base, 'stub.mjs'), STUB);
  copyFileSync(path.join(WEB_EXAMPLE, 'serve.mjs'), path.join(base, 'serve.mjs'));
  copyFileSync(path.join(WEB_EXAMPLE, 'src/index.html'), path.join(base, 'dist/index.html'));
  const esbuild = createRequire(path.join(WEB_EXAMPLE, 'package.json'))('esbuild');
  esbuild.buildSync({
    entryPoints: [path.join(WEB_EXAMPLE, 'src/main.ts')],
    outfile: path.join(base, 'dist/app.js'),
    bundle: true,
    minify: true,
    sourcemap: 'external',
    format: 'iife',
    target: 'es2020',
    define: { 'process.env.ARGUS_DSN': JSON.stringify(dsn), 'process.env.ARGUS_RELEASE': JSON.stringify('web-basic@0.0.0') },
    alias: { '@getargus/browser': path.join(base, 'stub.mjs') },
    logLevel: 'warning',
  });
  const sizes = (file) => {
    const buf = readFileSync(file);
    return {
      raw: buf.length,
      gzip_6: zlib.gzipSync(buf, { level: 6 }).length,
      gzip_9: zlib.gzipSync(buf, { level: 9 }).length,
      brotli_11: zlib.brotliCompressSync(buf, { params: { [zlib.constants.BROTLI_PARAM_QUALITY]: 11 } }).length,
    };
  };
  return {
    sdk: { serveScript: path.join(WEB_EXAMPLE, 'serve.mjs'), bundle: sizes(path.join(WEB_EXAMPLE, 'dist/app.js')) },
    baseline: { serveScript: path.join(base, 'serve.mjs'), bundle: sizes(path.join(base, 'dist/app.js')) },
  };
}

function startServer(script, port) {
  const p = spawn(process.execPath, [script], { env: { ...process.env, PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  return p;
}

/** Minimal CDP client over the browser endpoint, flat sessions. */
async function cdpConnect(wsUrl) {
  const ws = new WebSocket(wsUrl);
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = reject;
  });
  let id = 0;
  const pending = new Map();
  const listeners = new Set();
  ws.onmessage = (m) => {
    const d = JSON.parse(m.data);
    if (d.id !== undefined) {
      const p = pending.get(d.id);
      pending.delete(d.id);
      if (d.error) p?.reject(new Error(`${d.error.message} (${p.method})`));
      else p?.resolve(d.result);
    } else for (const l of listeners) l(d);
  };
  const send = (method, params = {}, sessionId) =>
    new Promise((resolve, reject) => {
      pending.set(++id, { resolve, reject, method });
      ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  return { send, on: (fn) => (listeners.add(fn), () => listeners.delete(fn)), close: () => ws.close() };
}

async function measurePage(cdp, url, sink, { clicks }) {
  const { browserContextId } = await cdp.send('Target.createBrowserContext', { disposeOnDetach: true });
  const { targetId } = await cdp.send('Target.createTarget', { url: 'about:blank', browserContextId });
  const { sessionId } = await cdp.send('Target.attachToTarget', { targetId, flatten: true });
  const s = (method, params) => cdp.send(method, params, sessionId);
  const appJs = { requestId: null, encoded: null };
  let loaded = false;
  const off = cdp.on((d) => {
    if (d.sessionId !== sessionId) return;
    if (d.method === 'Network.requestWillBeSent' && /\/app\.js$/.test(d.params.request.url)) appJs.requestId = d.params.requestId;
    if (d.method === 'Network.loadingFinished' && d.params.requestId === appJs.requestId) appJs.encoded = d.params.encodedDataLength;
    if (d.method === 'Page.loadEventFired') loaded = true;
  });
  const evalJs = async (expression) => {
    const r = await s('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error(`page: ${r.exceptionDetails.text}`);
    return r.result.value;
  };
  try {
    await s('Network.enable');
    await s('Network.setCacheDisabled', { cacheDisabled: true });
    await s('Page.enable');
    await s('Performance.enable');
    await s('Page.addScriptToEvaluateOnNewDocument', { source: STATUS_PROBE });
    sink?.reset();
    await s('Page.navigate', { url });
    await waitFor(() => loaded, { what: 'load event', timeoutMs: 30_000, everyMs: 20 });
    await waitFor(() => evalJs('window.__statusAt !== undefined && document.readyState === "complete"'), { what: '#status', everyMs: 20 });
    await waitFor(() => appJs.encoded !== null, { what: 'app.js loadingFinished', everyMs: 20 });
    const timing = await evalJs(`(() => { const n = performance.getEntriesByType('navigation')[0]; const a = performance.getEntriesByType('resource').find((e) => e.name.endsWith('/app.js'));
      return { status_at: window.__statusAt, load_event_end: n.loadEventEnd, dom_content_loaded: n.domContentLoadedEventEnd, app_js_response_end: a ? a.responseEnd : null, status: document.getElementById('status').textContent }; })()`);
    await s('HeapProfiler.enable');
    await s('HeapProfiler.collectGarbage');
    const metrics = Object.fromEntries((await s('Performance.getMetrics')).metrics.map((m) => [m.name, m.value]));
    const out = {
      app_js_encoded_bytes: appJs.encoded,
      status_at_ms: timing.status_at,
      app_js_to_status_ms: timing.app_js_response_end === null ? null : timing.status_at - timing.app_js_response_end,
      load_event_end_ms: timing.load_event_end,
      dom_content_loaded_ms: timing.dom_content_loaded,
      script_duration_ms: metrics.ScriptDuration * 1000,
      task_duration_ms: metrics.TaskDuration * 1000,
      js_heap_used_kib: metrics.JSHeapUsedSize / 1024,
      js_heap_total_kib: metrics.JSHeapTotalSize / 1024,
      status: timing.status,
    };
    if (clicks && sink) {
      // The disabled cache also bypasses Chrome's CORS preflight cache; the traffic part runs with
      // the normal cache so preflights are counted as a real page would send them.
      await s('Network.setCacheDisabled', { cacheDisabled: false });
      const flushes = () => evalJs(`(document.getElementById('log').textContent.match(/flush (done|timed out)/g) || []).length`);
      // What the load sent: session start, example.loaded, … — made deterministic by a flush.
      await evalJs(`document.getElementById('flush').click()`);
      await waitFor(async () => (await flushes()) >= 1, { what: 'flush after load', everyMs: 50 });
      out.load_traffic = sink.stats();
      sink.reset();
      const lines = () => evalJs(`document.getElementById('log').textContent.split('\\n').filter(Boolean).length`);
      for (const b of BUTTONS) {
        const before = await lines();
        await evalJs(`document.getElementById('${b}').click()`);
        // Every button logs one line when it is done (the operation after 150 ms, fetches when they settle).
        await waitFor(async () => (await lines()) > before, { what: `log line of ${b}`, everyMs: 20 });
      }
      await evalJs(`document.getElementById('flush').click()`);
      await waitFor(async () => (await flushes()) >= 2, { what: 'flush after clicks', everyMs: 50 });
      out.click_traffic = sink.stats();
      out.flush_log = await evalJs(`document.getElementById('log').textContent.split('\\n').filter((l) => l.includes('flush')).join(' | ')`);
    }
    return out;
  } finally {
    off();
    await cdp.send('Target.closeTarget', { targetId }).catch(() => {});
    await cdp.send('Target.disposeBrowserContext', { browserContextId }).catch(() => {});
  }
}

export async function runBrowser() {
  const OUT = outDir();
  const work = path.join(OUT, 'browser-work');
  rmSync(work, { recursive: true, force: true });
  mkdirSync(work, { recursive: true });
  for (const p of [SINK_PORT, PORT, BASELINE_PORT, CHROME_PORT]) if (!(await portIsFree(p))) throw new Error(`port ${p} is in use`);
  // build.mjs writes the example's (git-ignored) dist/ and src/generated/; removed again at the
  // end unless they were there before.
  const leftovers = ['dist', 'src/generated'].map((d) => path.join(WEB_EXAMPLE, d)).filter((d) => !existsSync(d));
  const sink = await startSink({ port: SINK_PORT });
  const dsn = `http://sdkcostkey@127.0.0.1:${sink.port}`;
  const procs = [];
  let cdp;
  const result = { config: { reps: REPS, sink_port: SINK_PORT, port: PORT, baseline_port: BASELINE_PORT, chrome_port: CHROME_PORT, buttons: BUTTONS } };
  try {
    const bundles = buildBundles(work, dsn);
    procs.push(startServer(bundles.sdk.serveScript, PORT), startServer(bundles.baseline.serveScript, BASELINE_PORT));
    for (const p of [PORT, BASELINE_PORT]) await waitFor(async () => (await fetch(`http://127.0.0.1:${p}/app.js`)).ok, { what: `server on ${p}` });
    const chrome = spawn(CHROME, ['--headless=new', `--remote-debugging-port=${CHROME_PORT}`, `--user-data-dir=${path.join(work, 'chrome-profile')}`, '--no-first-run', '--no-default-browser-check', '--window-size=1200,800', 'about:blank'], { stdio: 'ignore' });
    procs.push(chrome);
    const version = await waitFor(async () => (await fetch(`http://127.0.0.1:${CHROME_PORT}/json/version`)).json(), { what: 'Chrome DevTools endpoint', everyMs: 100 });
    result.machine = machine({ chrome: version.Browser });
    cdp = await cdpConnect(version.webSocketDebuggerUrl);
    // One unmeasured load each: warms Chrome's process and code caches for both alike.
    await measurePage(cdp, `http://127.0.0.1:${PORT}/`, null, { clicks: false });
    await measurePage(cdp, `http://127.0.0.1:${BASELINE_PORT}/`, null, { clicks: false });
    const runs = { sdk: [], baseline: [] };
    for (let r = 0; r < REPS; r++) {
      runs.baseline.push(await measurePage(cdp, `http://127.0.0.1:${BASELINE_PORT}/`, null, { clicks: false }));
      runs.sdk.push(await measurePage(cdp, `http://127.0.0.1:${PORT}/`, sink, { clicks: true }));
    }
    const pick = (xs, k) => xs.map((x) => x[k]);
    const per = (v) => ({
      app_js_encoded_bytes: summary(pick(runs[v], 'app_js_encoded_bytes')),
      status_at_ms: summary(pick(runs[v], 'status_at_ms')),
      app_js_to_status_ms: summary(pick(runs[v], 'app_js_to_status_ms')),
      load_event_end_ms: summary(pick(runs[v], 'load_event_end_ms')),
      script_duration_ms: summary(pick(runs[v], 'script_duration_ms')),
      task_duration_ms: summary(pick(runs[v], 'task_duration_ms')),
      js_heap_used_kib: summary(pick(runs[v], 'js_heap_used_kib')),
      status_text: runs[v][0]?.status,
    });
    const delta = (k) => summary(runs.sdk.map((x, i) => x[k] - runs.baseline[i][k]));
    const traffic = (k) => {
      const xs = runs.sdk.map((x) => x[k]);
      return {
        requests: summary(xs.map((t) => t.requests)),
        preflights: summary(xs.map((t) => t.preflights)),
        gzip_requests: summary(xs.map((t) => t.gzip_requests)),
        events: summary(xs.map((t) => t.events)),
        events_by_name: xs[0]?.events_by_name,
        body_bytes_wire: summary(xs.map((t) => t.body_bytes_wire)),
        body_bytes_decompressed: summary(xs.map((t) => t.body_bytes_decompressed)),
        header_bytes_approx: summary(xs.map((t) => t.header_bytes_approx)),
        preflight_header_bytes_approx: summary(xs.map((t) => t.preflight_header_bytes_approx)),
        wire_bytes_per_event: summary(xs.map((t) => (t.body_bytes_wire + t.header_bytes_approx + t.preflight_header_bytes_approx) / t.events)),
      };
    };
    Object.assign(result, {
      bundles: { sdk: bundles.sdk.bundle, baseline: bundles.baseline.bundle },
      sdk: per('sdk'),
      baseline: per('baseline'),
      delta: {
        app_js_encoded_bytes: delta('app_js_encoded_bytes'),
        status_at_ms: delta('status_at_ms'),
        app_js_to_status_ms: delta('app_js_to_status_ms'),
        load_event_end_ms: delta('load_event_end_ms'),
        script_duration_ms: delta('script_duration_ms'),
        task_duration_ms: delta('task_duration_ms'),
        js_heap_used_kib: delta('js_heap_used_kib'),
      },
      load_traffic: traffic('load_traffic'),
      click_traffic: traffic('click_traffic'),
      flush_log_last_run: runs.sdk.at(-1)?.flush_log,
      not_run: ['mobile frame time', 'battery', 'mobile memory'].map((m) => `${m}: not run (needs a device)`),
    });
  } finally {
    cdp?.close();
    await sink.close();
    for (const p of procs) p.kill('SIGTERM');
    await Promise.all(procs.map((p) => (p.exitCode !== null ? null : new Promise((r) => p.once('exit', r)))));
    rmSync(work, { recursive: true, force: true });
    for (const d of leftovers) rmSync(d, { recursive: true, force: true });
  }
  writeFileSync(path.join(OUT, 'browser.json'), JSON.stringify(result, null, 2));
  return result;
}

export function browserMarkdown(r) {
  const b = r.bundles;
  const lt = r.load_traffic;
  const ct = r.click_traffic;
  const row = (label, k, unit, d = 1) => `| ${label} | ${fmt(r.baseline[k], d)} | ${fmt(r.sdk[k], d)} | ${fmt(r.delta[k], d)} ${unit} |`;
  return [
    `### Browser SDK (@getargus/browser) on examples/web-basic, ${r.machine?.chrome ?? 'Chrome'} headless, ${r.config.reps} reps, median (min–max)`,
    '',
    '| Measure | Baseline (SDK stubbed) | With SDK | SDK cost (paired difference) |',
    '|---|---|---|---|',
    `| app.js raw / gzip -6 / brotli -11 (bytes) | ${b.baseline.raw} / ${b.baseline.gzip_6} / ${b.baseline.brotli_11} | ${b.sdk.raw} / ${b.sdk.gzip_6} / ${b.sdk.brotli_11} | ${b.sdk.raw - b.baseline.raw} / ${b.sdk.gzip_6 - b.baseline.gzip_6} / ${b.sdk.brotli_11 - b.baseline.brotli_11} B |`,
    row('app.js transferred (encodedDataLength, uncompressed server)', 'app_js_encoded_bytes', 'B', 0),
    row('navigation start → #status set (after init)', 'status_at_ms', 'ms'),
    row('app.js responseEnd → #status set', 'app_js_to_status_ms', 'ms'),
    row('loadEventEnd', 'load_event_end_ms', 'ms'),
    row('ScriptDuration (Performance.getMetrics, after load)', 'script_duration_ms', 'ms'),
    row('TaskDuration (Performance.getMetrics, after load)', 'task_duration_ms', 'ms'),
    row('JSHeapUsedSize after load + collectGarbage', 'js_heap_used_kib', 'KiB'),
    '',
    '| Sink traffic (with SDK) | Requests (+ preflights) | Events | Body on wire / decompressed | Wire bytes per event (body + heads + preflights) |',
    '|---|---|---|---|---|',
    `| page load, then "Flush + health" | ${fmt(lt.requests, 0)} (+ ${fmt(lt.preflights, 0)}) | ${fmt(lt.events, 0)} | ${fmt(lt.body_bytes_wire, 0)} / ${fmt(lt.body_bytes_decompressed, 0)} B | ${fmt(lt.wire_bytes_per_event, 0)} B |`,
    `| one click on each of ${r.config.buttons.length} buttons, then "Flush + health" | ${fmt(ct.requests, 0)} (+ ${fmt(ct.preflights, 0)}) | ${fmt(ct.events, 0)} | ${fmt(ct.body_bytes_wire, 0)} / ${fmt(ct.body_bytes_decompressed, 0)} B | ${fmt(ct.wire_bytes_per_event, 0)} B |`,
    '',
    `Load events: ${Object.entries(lt.events_by_name ?? {}).map(([k, v]) => `${k} ×${v}`).join(', ')}. Click events: ${Object.entries(ct.events_by_name ?? {}).map(([k, v]) => `${k} ×${v}`).join(', ')}.`,
    '',
    ...r.not_run.map((x) => `- ${x}`),
  ].join('\n');
}

if (process.argv[1] === SELF) {
  const r = await runBrowser();
  console.log(JSON.stringify(r, null, 2));
  console.log('\n' + browserMarkdown(r));
}

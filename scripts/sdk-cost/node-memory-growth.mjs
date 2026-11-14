#!/usr/bin/env node
// Long-lived Node worker with @getargus/node: does the SDK's memory stay flat?
//
//   pnpm --filter @getargus/core --filter @getargus/node build
//   node scripts/sdk-cost/node-memory-growth.mjs                       # sink up, 10 min
//   SINK=down DURATION_S=180 node scripts/sdk-cost/node-memory-growth.mjs   # ingest unreachable, 3 min
//   node scripts/sdk-cost/node-memory-growth.mjs --short               # 60 s, for a CI-like run
//   NO_SDK=1 node scripts/sdk-cost/node-memory-growth.mjs              # baseline: the same worker, every SDK call a no-op
//
// Three processes: this orchestrator, the sink (ingest-sink.mjs, its own process so its memory is
// not measured; not started with SINK=down, and the DSN then points at a port nothing listens
// on, i.e. connection refused) and the worker (this file with --worker, under --expose-gc). The
// worker initialises the SDK with the init options of examples/node-basic/src/setup.mjs (in a
// throwaway copy of the example, so the durable file spool lives in OUT_DIR) plus a counting
// `beforeSend`, and runs RATE units of work per second:
//   - one HTTP request to its own server wrapped in wrapHttpHandler → a `server` span, two
//     breadcrumbs, a `track`, and every 10th request a handled error tied to the request;
//   - one operation in a subject context → started + completed (every 25th: failed + its error);
//   - one `track` → about 6.2 events per unit (1 span, 4.04 domain, 0.14 error), plus breadcrumbs
//     without a trace (render.start), which the flight recorder sends along with the next error:
//     ~5 sent events per unit, ~125 events/s at the default RATE=25.
// Every SAMPLE_S seconds it runs gc() twice and records heapUsed, RSS, external, the SDK's queue
// depth and drop counters, and CPU time.
//
// Verdict: least-squares slope of heapUsed over the analysis window, against THRESHOLD_KIB_PER_MIN
// (default 64). Window: the second half of the run. With SINK=down the spool is expected to grow
// until it is bounded, so first: it must never exceed its caps (else fail); and the window starts
// no earlier than the sample at which the spool reached its terminal size. That is the 10 MiB
// byte cap, not the 10 000-event cap: at the event cap, eviction takes the lowest priority first
// (spans/domain before errors), so the larger error events keep replacing small ones and the
// spooled bytes (and the heap) still grow until the byte cap. A run that ends before the byte cap
// with a slope above the threshold is inconclusive (exit 2), not a pass. At RATE=25 the byte cap
// is ~25 min away; `SINK=down RATE=100 DURATION_S=600` reaches it after ~6 min.
//
// Why 64 KiB/min: at RATE=25 a worker produces ~7500 events and 1500 requests a minute. The
// smallest leak worth finding — one retained object or closure per event (≥ ~40–80 B each) —
// grows the heap by ≥ 290 KiB/min, well above 64; a per-request leak of ≥ 44 B (1500/min) is
// caught too. heapUsed after a full gc() wanders by a few tens of KiB between samples, so 64
// KiB/min over ≥ 5 min (≥ 60 samples) is not tripped by noise. The short 60 s run
// fits over 30 s only: it catches gross leaks, not slow ones.
//
// SDK bounds being exercised (packages/sdk-core): spool cap `maxSpoolEvents` 10 000 events and
// `maxSpoolBytes` 10 MiB (delivery.ts DEFAULT_DELIVERY_CONFIG, wire.ts LIMITS.SPOOL_MAX_BYTES;
// the file spool also keeps every live record in a Map, so these bound RAM too), oldest/lowest
// priority evicted first; the in-RAM going-away tail TAIL_MAX_EVENTS 100; batches ≤ 50 events /
// 256 KiB; flight recorder per class (SERVER_RECORDER_BUDGETS with ringScope 'trace': ≤ 200–400
// entries and 128–256 KiB per class); retry backoff capped at 5 min.
//
// Two more checks, both modes: the worker counts the events the SDK accepts (beforeSend), so
// emitted − (queue depth + dropped + delivered) is what the SDK accepted but has not yet written
// to its spool — a queue the caps above do not cover (DeliveryEngine.enqueue chains each write
// on an unbounded promise chain). It fails when that backlog ends above PENDING_MAX (2000) and
// still grows by > PENDING_MAX/10 per minute. And a fit whose residual σ exceeds 16 × threshold
// is inconclusive rather than a pass.
//
// RSS bound (what the host sees, which heapUsed alone does not): the same worker without the SDK
// runs at the same time (BASELINE_PORT, default WORKER_PORT + 2) and the SDK worker fails when its
// RSS, median over the analysis window, is more than the bound above the baseline's over the same
// seconds. Comparing against a worker run at the same time on the same machine is what keeps machine
// load out of the verdict (both see it); a median over the window keeps single spikes out. The
// bounds are regression guards from today's state, per variant (RSS_BOUND_MIB below, for RATE 25
// and 600 s; a shorter run measures less, a higher RATE more — pass RSS_OVERHEAD_MAX_MIB then).
// There is no automatic rerun: a failure prints the heap spaces; rerun once, and a regression
// fails again. The owner's target, 30 MiB, is not met: V8 grows the young generation while a
// process allocates more than ~1 MB/s (STATUS "G16: SDK maliyeti"). Each sample records V8's committed size per heap space, so a
// failure names where the RSS sits (in G16 it was the young generation: V8 grows `new_space` while
// a process allocates more than ~1 MB/s and objects survive scavenges, and shrinks it only below
// that rate or on a memory-reducing GC). BASELINE=0 skips the baseline.
//
// Diagnostics: SAMPLE_GC=0 samples without the two gc() calls (the process as it runs in
// production; heapUsed is then too noisy for the slope, the RSS bound still holds);
// WORKER_NODE_FLAGS passes node flags to both workers (`--trace-gc-nvp`, `--heap-prof`, a host
// setting such as `--max-semi-space-size=…`); their non-JSON output lands in `<result>.worker.log`.
//
// Exit: 0 slope within threshold and RSS within its bound, 1 above either or a growing backlog,
// 2 inconclusive or a run error.
import { spawn } from 'node:child_process';
import http from 'node:http';
import { rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import v8 from 'node:v8';
import { NODE_SDK_URL, linearFit, machine, nodeExampleCopy, outDir, portIsFree, summary } from './lib.mjs';

const SELF = fileURLToPath(import.meta.url);
const HERE = path.dirname(SELF);

/* ------------------------------------------------------------------------------------------------
 * Worker: `node --expose-gc node-memory-growth.mjs --worker <example copy>`
 * --------------------------------------------------------------------------------------------- */
function noSdk() {
  const nothing = () => {};
  return {
    init: () => ({ enabled: true }),
    wrapHttpHandler: (h) => h,
    breadcrumb: nothing,
    track: nothing,
    captureException: nothing,
    runWithContext: (_ctx, fn) => fn(),
    startOperation: () => ({ fail: nothing, succeed: nothing }),
    getHealth: async () => ({ queue_depth: 0, queue_bytes: 0, delivered: 0, dropped: {} }),
    flush: async () => true,
    close: nothing,
  };
}

async function worker(copy) {
  const DURATION_S = Number(process.env.DURATION_S);
  const RATE = Number(process.env.RATE);
  const SAMPLE_S = Number(process.env.SAMPLE_S);
  const PORT = Number(process.env.WORKER_PORT);
  const emit = (o) => process.stdout.write(JSON.stringify(o) + '\n');

  // NO_SDK=1: the same worker with every SDK call a no-op — the baseline RSS / heap of the
  // process itself (HTTP server, client, timers), to read the SDK's share of the other runs.
  const sdk = process.env.NO_SDK === '1' ? noSdk() : await import(NODE_SDK_URL);
  // examples/node-basic/src/setup.mjs's init options verbatim (spoolDir resolves inside the copy),
  // plus a `beforeSend` that only counts: it runs once per event on its way to the spool,
  // including flight-recorder entries that travel with an error.
  let emitted = 0;
  const client = sdk.init({
    dsn: process.env.ARGUS_DSN,
    release: process.env.ARGUS_RELEASE ?? 'node-basic@0.0.0',
    environment: process.env.ARGUS_ENVIRONMENT ?? 'development',
    artifactSetId: process.env.ARGUS_ARTIFACT_SET_ID,
    spoolDir: path.join(copy, '.argus-spool'),
    beforeSend: (event) => (emitted++, event),
  });
  if (!client.enabled) throw new Error('client disabled');

  const server = http.createServer(
    sdk.wrapHttpHandler((req, res) => {
      const n = Number(/\/(\d+)/.exec(req.url ?? '')?.[1] ?? 0);
      sdk.breadcrumb('order.lookup', { order: n });
      sdk.track('order.viewed', { order: `ord_${n}`, items: (n % 7) + 1 });
      if (n % 10 === 0) {
        try {
          throw Object.assign(new Error(`order ${n}: upstream timed out`), { code: 'ETIMEDOUT' });
        } catch (err) {
          sdk.captureException(err, { attributes: { order: n } });
        }
        res.writeHead(503, { 'content-type': 'application/json' }).end('{"error":"unavailable"}');
        return;
      }
      sdk.breadcrumb('order.loaded', { order: n });
      res.writeHead(200, { 'content-type': 'application/json' }).end(`{"id":${n}}`);
    }),
  );
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(PORT, '127.0.0.1', resolve);
  });
  const agent = new http.Agent({ keepAlive: true, maxSockets: 16 });
  const get = (p) =>
    new Promise((resolve) => {
      const req = http.get({ host: '127.0.0.1', port: PORT, path: p, agent, headers: { 'x-request-id': `req-${p.slice(8)}` } }, (res) => {
        res.resume();
        res.on('end', resolve);
      });
      req.on('error', resolve);
    });

  let units = 0;
  let inflight = 0;
  let skipped = 0;
  const unit = async (i) => {
    inflight++;
    try {
      await get(`/orders/${i}`);
      await sdk.runWithContext({ subject_id: `user-${i % 1000}` }, async () => {
        const op = sdk.startOperation('invoice.render', { invoice: `inv_${i}` });
        sdk.breadcrumb('render.start', { invoice: `inv_${i}` });
        await new Promise((r) => setImmediate(r));
        if (i % 25 === 0) op.fail('RENDER_TIMEOUT', new Error(`render of inv_${i} timed out`));
        else op.succeed({ pages: (i % 9) + 1 });
      });
      sdk.track('job.finished', { queue: 'default', attempt: 1 });
    } finally {
      inflight--;
    }
  };

  const t0 = performance.now();
  let cpu0 = process.cpuUsage();
  let lastSample = 0;
  const sample = async (phase) => {
    if (process.env.SAMPLE_GC !== '0') {
      globalThis.gc();
      globalThis.gc();
    }
    const m = process.memoryUsage();
    // Where heapTotal sits: V8's committed size per space (new / old / large-object / code …).
    const spaces = Object.fromEntries(v8.getHeapSpaceStatistics().map((s) => [s.space_name, s.space_size]));
    const h = await sdk.getHealth();
    const cpu = process.cpuUsage(cpu0);
    cpu0 = process.cpuUsage();
    const t = (performance.now() - t0) / 1000;
    const dropped = Object.values(h.dropped ?? {}).reduce((a, b) => a + (Number(b) || 0), 0);
    // Accepted by the API but not yet in the spool (nor dropped, nor delivered): the delivery
    // engine's pending write chain.
    const pending = emitted - h.queue_depth - dropped - h.delivered;
    emit({ type: 'sample', phase, t, emitted, pending, heapUsed: m.heapUsed, heapTotal: m.heapTotal, rss: m.rss, external: m.external, arrayBuffers: m.arrayBuffers, spaces, queue_depth: h.queue_depth, queue_bytes: h.queue_bytes, delivered: h.delivered, dropped, dropped_by_reason: h.dropped, units, inflight, skipped, cpu_ms: (cpu.user + cpu.system) / 1000, interval_s: t - lastSample, last_failure: h.last_failure ?? null });
    lastSample = t;
  };
  await sample('start');

  // Scheduler: a fixed-rate tick (100 ms); a tick that finds more than 4 s of work in flight skips
  // (the machine is stalled) instead of piling up requests, and counts it.
  const perTick = RATE / 10;
  let due = 0;
  let nextSampleAt = SAMPLE_S;
  await new Promise((resolve) => {
    const tick = setInterval(async () => {
      const t = (performance.now() - t0) / 1000;
      if (t >= DURATION_S) {
        clearInterval(tick);
        resolve();
        return;
      }
      due += perTick;
      while (due >= 1) {
        due--;
        if (inflight > RATE * 4) {
          skipped++;
          continue;
        }
        void unit(units++);
      }
      if (t >= nextSampleAt) {
        nextSampleAt += SAMPLE_S;
        await sample('run');
      }
    }, 100);
  });
  // Let in-flight work finish (condition, not a fixed wait), then a last delivery attempt.
  const settleEnd = Date.now() + 10_000;
  while (inflight > 0 && Date.now() < settleEnd) await new Promise((r) => setTimeout(r, 20));
  const flushed = await sdk.flush(process.env.SINK === 'down' ? 2000 : 30_000);
  await sample('end');
  emit({ type: 'done', units, skipped, flushed });
  agent.destroy();
  await new Promise((r) => server.close(r));
  sdk.close();
}

if (process.argv[2] === '--worker') {
  try {
    await worker(process.argv[3]);
    process.exit(0);
  } catch (e) {
    console.error(e);
    process.exit(3);
  }
}

/* ------------------------------------------------------------------------------------------------
 * Orchestrator
 * --------------------------------------------------------------------------------------------- */

const SHORT = process.argv.includes('--short');
const MODE = process.env.SINK === 'down' ? 'down' : 'up';
const DURATION_S = Number(process.env.DURATION_S ?? (SHORT ? 60 : 600));
const RATE = Number(process.env.RATE ?? 25);
const THRESHOLD = Number(process.env.THRESHOLD_KIB_PER_MIN ?? 64);
const SINK_PORT = Number(process.env.SINK_PORT ?? 56442);
const WORKER_PORT = Number(process.env.WORKER_PORT ?? 56443);
const MAX_SPOOL_EVENTS = 10_000; // DEFAULT_DELIVERY_CONFIG.maxSpoolEvents
const MAX_SPOOL_BYTES = 10 * 1024 * 1024; // LIMITS.SPOOL_MAX_BYTES
const PENDING_MAX = Number(process.env.PENDING_MAX ?? 2000);
// RSS bound: the SDK worker's RSS over the analysis window (median) minus that of the same worker
// without the SDK, run at the same time. BASELINE=0 skips it (and NO_SDK=1 runs are the baseline).
const BASELINE = process.env.NO_SDK !== '1' && process.env.BASELINE !== '0';
const BASELINE_PORT = Number(process.env.BASELINE_PORT ?? WORKER_PORT + 2);
// Regression bounds from today's state (STATUS "G16: SDK maliyeti"), per variant. Three 600 s runs at
// RATE 25 (2026-11-14, Apple M2, two of them with up and down side by side) measured an overhead of
// 38.0 / 38.4 / 38.9 MiB with ingest up and 66.1 / 67.5 / 68.9 MiB with it down: a spread of 0.9 and
// 2.8 MiB. The bounds leave about 15 % over the highest (6 and 11 MiB, several times the spread);
// the regression they are for — the young generation one step larger (64 → 128 MiB) — adds 25 MiB
// or more. The owner's target is 30 MiB; it is not met (V8 young-generation sizing, see the
// header). RSS_OVERHEAD_MAX_MIB overrides both.
const RSS_BOUND_MIB = { up: 45, down: 80 };
const RSS_OVERHEAD_MAX_MIB = process.env.RSS_OVERHEAD_MAX_MIB === undefined ? undefined : Number(process.env.RSS_OVERHEAD_MAX_MIB);

function startProcess(args, env) {
  const p = spawn(process.execPath, args, { env, stdio: ['ignore', 'pipe', 'pipe'] });
  const lines = [];
  let buf = '';
  let err = '';
  const listeners = new Set();
  p.stdout.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      lines.push(line);
      for (const l of listeners) l(line);
    }
  });
  p.stderr.on('data', (d) => (err += d));
  const exited = new Promise((resolve) => p.on('close', (code) => resolve(code)));
  return { p, lines, onLine: (fn) => listeners.add(fn), stderr: () => err, exited };
}

/** One run; every option defaults to its environment variable (see the header). */
export async function runMemoryGrowth({
  mode = MODE,
  durationS = DURATION_S,
  rate = RATE,
  sampleS,
  sinkPort = SINK_PORT,
  workerPort = WORKER_PORT,
  baseline = BASELINE,
  baselinePort = BASELINE_PORT,
  rssOverheadMaxMib = RSS_OVERHEAD_MAX_MIB,
} = {}) {
  rssOverheadMaxMib ??= RSS_BOUND_MIB[mode];
  const RATE = rate;
  const SAMPLE_S = sampleS ?? Number(process.env.SAMPLE_S ?? (durationS <= 120 ? 1 : 5));
  const SINK_PORT = sinkPort;
  const WORKER_PORT = workerPort;
  const OUT = outDir();
  const work = path.join(OUT, `memory-growth-${mode}-work`);
  for (const port of baseline ? [WORKER_PORT, SINK_PORT, baselinePort] : [WORKER_PORT, SINK_PORT]) {
    if (!(await portIsFree(port))) throw new Error(`port ${port} is in use`);
  }
  let sink;
  if (mode === 'up') {
    sink = startProcess([path.join(HERE, 'ingest-sink.mjs'), '--port', String(SINK_PORT)], process.env);
    await new Promise((resolve, reject) => {
      sink.onLine((l) => l.startsWith('{"port"') && resolve());
      void sink.exited.then((c) => reject(new Error(`sink exited ${c}: ${sink.stderr()}`)));
    });
  }
  const copy = nodeExampleCopy(work);
  const env = {
    ...process.env,
    ARGUS_DSN: `http://sdkcostkey@127.0.0.1:${SINK_PORT}`,
    DURATION_S: String(durationS),
    RATE: String(RATE),
    SAMPLE_S: String(SAMPLE_S),
    WORKER_PORT: String(WORKER_PORT),
    SINK: mode,
  };
  delete env.NODE_OPTIONS;
  const started = new Date().toISOString();
  // WORKER_NODE_FLAGS: diagnostics for the worker only (e.g. `--trace-gc`, `--heap-prof
  // --heap-prof-dir=…`); its non-JSON stdout lines are ignored.
  const extra = (process.env.WORKER_NODE_FLAGS ?? '').split(/\s+/).filter(Boolean);
  const w = startProcess([...extra, '--expose-gc', SELF, '--worker', copy], env);
  const killer = setTimeout(() => w.p.kill('SIGKILL'), (durationS + 120) * 1000);
  // The same worker without the SDK, at the same time (same machine load), for the RSS bound.
  let base;
  if (baseline) {
    const baseCopy = nodeExampleCopy(path.join(OUT, `memory-growth-${mode}-baseline-work`));
    // Same node flags: a host setting (e.g. --max-semi-space-size) applies to both.
    base = startProcess([...extra.filter((f) => !f.startsWith('--import')), '--expose-gc', SELF, '--worker', baseCopy], { ...env, NO_SDK: '1', WORKER_PORT: String(baselinePort) });
    base.copy = baseCopy;
    base.killer = setTimeout(() => base.p.kill('SIGKILL'), (durationS + 120) * 1000);
  }
  let lastPrint = 0;
  w.onLine((l) => {
    try {
      const o = JSON.parse(l);
      if (o.type === 'sample' && o.t - lastPrint >= 60) {
        lastPrint = o.t;
        console.error(`[${mode}] t=${o.t.toFixed(0)}s heapUsed=${(o.heapUsed / 1024).toFixed(0)} KiB rss=${(o.rss / 2 ** 20).toFixed(1)} MiB queue=${o.queue_depth} delivered=${o.delivered} dropped=${o.dropped}`);
      }
    } catch {
      /* not JSON */
    }
  });
  const code = await w.exited;
  clearTimeout(killer);
  let baseSamples = null;
  if (base) {
    const baseCode = await base.exited;
    clearTimeout(base.killer);
    rmSync(path.dirname(base.copy), { recursive: true, force: true });
    const parsed = base.lines.flatMap((l) => {
      try {
        return [JSON.parse(l)];
      } catch {
        return [];
      }
    });
    if (baseCode === 0) baseSamples = parsed.filter((r) => r.type === 'sample' && r.phase === 'run');
  }
  let sinkStats = null;
  if (sink) {
    try {
      sinkStats = await (await fetch(`http://127.0.0.1:${SINK_PORT}/__stats`)).json();
    } catch {
      /* reported as null */
    }
    sink.p.kill('SIGTERM');
    await sink.exited;
  }
  rmSync(work, { recursive: true, force: true });

  // Parsed JSON records, and the raw text of any other line (diagnostic output).
  const records = w.lines.map((l) => {
    try {
      const o = JSON.parse(l);
      return o && typeof o === 'object' ? o : l;
    } catch {
      return l;
    }
  });
  const samples = records.filter((r) => r.type === 'sample' && r.phase === 'run');
  const done = records.find((r) => r.type === 'done');
  const result = {
    machine: machine(),
    started,
    config: { mode, duration_s: durationS, rate_units_per_s: RATE, sample_s: SAMPLE_S, threshold_kib_per_min: THRESHOLD, sink_port: SINK_PORT, worker_port: WORKER_PORT, baseline, rss_overhead_max_mib: baseline ? rssOverheadMaxMib : null, sample_gc: process.env.SAMPLE_GC !== '0', worker_node_flags: extra.join(' ') || undefined },
    worker_exit: code,
    worker_stderr: w.stderr().slice(-2000) || undefined,
  };
  if (code !== 0 || samples.length < 4 || !done) {
    result.verdict = 'error';
    result.reason = `worker exit ${code}, ${samples.length} samples`;
    return finish(result, records, 2);
  }
  let windowStart = durationS / 2;
  let fullAt = null;
  let bytesFullAt = null;
  let downNote;
  if (mode === 'down') {
    // Hard bound first: the spool never holds more than its caps (one event of slack for the write
    // that triggers the prune).
    const over = samples.find((s) => s.queue_depth > MAX_SPOOL_EVENTS + 1 || s.queue_bytes > MAX_SPOOL_BYTES + 32 * 1024);
    if (over) {
      result.verdict = 'fail';
      result.reason = `spool above its cap at t=${over.t.toFixed(0)} s: ${over.queue_depth} events, ${over.queue_bytes} B`;
      return finish(result, records, 1);
    }
    fullAt = samples.find((s) => s.queue_depth >= MAX_SPOOL_EVENTS * 0.99)?.t ?? null;
    if (fullAt === null) {
      result.verdict = 'inconclusive';
      result.reason = `the spool never filled (max queue depth ${Math.max(...samples.map((s) => s.queue_depth))}); raise RATE or DURATION_S`;
      return finish(result, records, 2);
    }
    // At the event cap the spool still changes: eviction takes the lowest priority first, so
    // errors (largest events, kept longest) replace spans and domain events and the spooled bytes
    // grow until the 10 MiB byte cap. Only from then on is the spool's size constant.
    bytesFullAt = samples.find((s) => s.queue_bytes >= MAX_SPOOL_BYTES * 0.98)?.t ?? null;
    windowStart = Math.max(windowStart, bytesFullAt ?? fullAt);
    if (bytesFullAt === null) {
      const w = samples.filter((s) => s.t >= windowStart);
      const qb = linearFit(w.map((s) => [s.t / 60, s.queue_bytes / 1024])).slope;
      const lastQ = w.at(-1)?.queue_bytes ?? 0;
      downNote = `spool at its event cap since ${fullAt.toFixed(0)} s but not yet at its byte cap: spooled bytes still grow ${qb.toFixed(0)} KiB/min (now ${(lastQ / 2 ** 20).toFixed(2)} MiB of 10 MiB, ~${qb > 0 ? ((MAX_SPOOL_BYTES - lastQ) / 1024 / qb).toFixed(0) : '∞'} min to go at this rate)`;
    }
  }
  const win = samples.filter((s) => s.t >= windowStart);
  if (win.length < 4) {
    result.verdict = 'inconclusive';
    result.reason = `only ${win.length} samples in the analysis window`;
    return finish(result, records, 2);
  }
  const fit = linearFit(win.map((s) => [s.t / 60, s.heapUsed / 1024]));
  const pendingFit = linearFit(win.map((s) => [s.t / 60, s.pending]));
  const rssFit = linearFit(win.map((s) => [s.t / 60, s.rss / 1024]));
  const first = records.find((r) => r.type === 'sample' && r.phase === 'start');
  const last = records.filter((r) => r.type === 'sample').at(-1);
  const runSeconds = samples.at(-1).t;
  result.analysis = {
    window_s: [windowStart, win.at(-1).t],
    window_samples: win.length,
    spool_full_at_s: fullAt,
    spool_bytes_cap_reached_at_s: bytesFullAt,
    heap_used_slope_kib_per_min: fit.slope,
    rss_slope_kib_per_min: rssFit.slope,
    heap_used_kib: { start: first.heapUsed / 1024, window: summary(win.map((s) => s.heapUsed / 1024)), max_whole_run: Math.max(...samples.map((s) => s.heapUsed)) / 1024, end: last.heapUsed / 1024 },
    rss_mib: { start: first.rss / 2 ** 20, max_whole_run: Math.max(...samples.map((s) => s.rss)) / 2 ** 20, end: last.rss / 2 ** 20 },
    // Residual noise of the window around the fit, so the threshold can be read against it.
    heap_residual_stddev_kib: Math.sqrt(win.reduce((a, s) => a + (s.heapUsed / 1024 - (fit.intercept + fit.slope * (s.t / 60))) ** 2, 0) / win.length),
    queue_depth: { max: Math.max(...samples.map((s) => s.queue_depth)), end: last.queue_depth },
    queue_mib: { max: Math.max(...samples.map((s) => s.queue_bytes)) / 2 ** 20, end: last.queue_bytes / 2 ** 20 },
    units: done.units,
    units_per_s: done.units / runSeconds,
    events_per_s: samples.at(-1).emitted / runSeconds,
    // Events accepted by the API but not yet written to the spool (see the worker's `pending`).
    pending_writes: { max: Math.max(...samples.map((s) => s.pending)), end: samples.at(-1).pending, slope_per_min: pendingFit.slope },
    skipped_ticks: done.skipped,
    delivered: last.delivered,
    dropped: last.dropped,
    dropped_by_reason: last.dropped_by_reason,
    last_failure: last.last_failure,
    cpu_ms_per_s: summary(samples.slice(1).map((s) => s.cpu_ms / s.interval_s)),
    final_flush_ok: done.flushed,
    sink: sinkStats && { requests: sinkStats.requests, events: sinkStats.events, events_by_kind: sinkStats.events_by_kind, events_by_name: sinkStats.events_by_name, body_bytes_wire: sinkStats.body_bytes_wire, bad_requests: sinkStats.bad_requests },
  };
  // A write backlog that keeps growing is unbounded memory whatever the heap slope says (the
  // heap then swings with the backlog and the fit says little).
  const lastPending = samples.at(-1).pending;
  if (lastPending > PENDING_MAX && pendingFit.slope > PENDING_MAX / 10) {
    result.verdict = 'fail';
    result.reason = `the SDK's pending spool writes keep growing: ${lastPending} events accepted but not yet spooled at the end, +${pendingFit.slope.toFixed(0)} events/min over the window (limit ${PENDING_MAX}); heapUsed slope ${fit.slope.toFixed(1)} KiB/min, residual σ ${result.analysis.heap_residual_stddev_kib.toFixed(0)} KiB`;
    return finish(result, records, 1);
  }
  // RSS the SDK adds to the process: window median against the no-SDK worker's over the same
  // seconds. This is what the host sees (V8's young generation, old space, external memory and
  // the allocator), which heapUsed alone does not show.
  if (baseline) {
    const bwin = (baseSamples ?? []).filter((s) => s.t >= windowStart && s.t <= win.at(-1).t + SAMPLE_S);
    if (bwin.length < 4) {
      result.verdict = 'inconclusive';
      result.reason = `no-SDK baseline worker ${baseSamples ? `has only ${bwin.length} samples in the window` : 'failed'}; RSS overhead not measured`;
      return finish(result, records, 2);
    }
    const sdkRss = summary(win.map((s) => s.rss / 2 ** 20));
    const baseRss = summary(bwin.map((s) => s.rss / 2 ** 20));
    const overhead = sdkRss.median - baseRss.median;
    result.analysis.rss_overhead = {
      max_mib: rssOverheadMaxMib,
      overhead_mib: overhead,
      sdk_window_mib: sdkRss,
      baseline_window_mib: baseRss,
      sdk_heap_total_end_mib: last.heapTotal / 2 ** 20,
      sdk_spaces_end_mib: last.spaces && Object.fromEntries(Object.entries(last.spaces).map(([k, v]) => [k, v / 2 ** 20])),
      baseline_heap_total_end_mib: bwin.at(-1).heapTotal / 2 ** 20,
    };
    if (overhead > rssOverheadMaxMib) {
      result.verdict = 'fail';
      result.reason = `RSS overhead ${overhead.toFixed(1)} MiB over the no-SDK worker (window median ${sdkRss.median.toFixed(1)} vs ${baseRss.median.toFixed(1)} MiB; bound ${rssOverheadMaxMib} MiB); SDK worker's new space at the end ${((last.spaces?.new_space ?? 0) / 2 ** 20).toFixed(0)} MiB; heapUsed slope ${fit.slope.toFixed(1)} KiB/min`;
      return finish(result, records, 1);
    }
  }
  const pass = fit.slope <= THRESHOLD;
  if (result.analysis.heap_residual_stddev_kib > 16 * THRESHOLD) {
    result.verdict = 'inconclusive';
    result.reason = `heapUsed too noisy to fit: residual σ ${result.analysis.heap_residual_stddev_kib.toFixed(0)} KiB (slope ${fit.slope.toFixed(1)} KiB/min)`;
    return finish(result, records, 2);
  }
  result.reason = `heapUsed slope ${fit.slope.toFixed(1)} KiB/min over ${win.length} samples (${windowStart.toFixed(0)}–${win.at(-1).t.toFixed(0)} s), threshold ${THRESHOLD} KiB/min`;
  const ro = result.analysis.rss_overhead;
  if (ro) result.reason += `; RSS overhead ${ro.overhead_mib.toFixed(1)} MiB over the no-SDK worker (bound ${ro.max_mib} MiB)`;
  if (!pass && downNote) {
    // Growth while the bounded spool is still filling up to its byte cap is expected, not a leak;
    // it proves neither a plateau nor a leak.
    result.verdict = 'inconclusive';
    result.reason += `; ${downNote}. Run longer or with a higher RATE to reach the byte cap`;
    return finish(result, records, 2);
  }
  result.verdict = pass ? 'pass' : 'fail';
  if (downNote) result.reason += `; ${downNote}`;
  return finish(result, records, pass ? 0 : 1);
}

function finish(result, records, exitCode) {
  const file = path.join(outDir(), `memory-growth-${result.config.mode}-${result.config.duration_s}s-r${result.config.rate_units_per_s}.json`);
  // The worker's non-JSON stdout (WORKER_NODE_FLAGS diagnostics such as --trace-gc) goes next to it.
  const log = records.filter((r) => typeof r === 'string');
  if (log.length) writeFileSync(file.replace(/\.json$/, '.worker.log'), log.join('\n') + '\n');
  writeFileSync(file, JSON.stringify({ ...result, samples: records.filter((r) => r.type === 'sample') }, null, 2));
  result.file = file;
  result.exit_code = exitCode;
  return result;
}

export function memoryGrowthMarkdown(results) {
  const rows = results.map((r) => {
    const a = r.analysis;
    if (!a) return `| sink ${r.config.mode} | ${r.config.duration_s} s, RATE ${r.config.rate_units_per_s} | **${r.verdict}**: ${r.reason} | | | | | | | |`;
    const f = (x, d = 0) => (x === null || x === undefined ? 'n/a' : Number(x).toFixed(d));
    const ro = a.rss_overhead;
    const rss = ro ? `+${f(ro.overhead_mib, 1)} MiB (${f(ro.sdk_window_mib.median, 1)} vs ${f(ro.baseline_window_mib.median, 1)}; bound ${ro.max_mib}); new space ${f(ro.sdk_spaces_end_mib?.new_space, 0)} MiB` : 'not measured';
    return `| sink ${r.config.mode} | ${r.config.duration_s} s, ${f(a.units_per_s, 1)} units/s (~${f(a.events_per_s, 0)} events/s) | **${r.verdict}** — ${f(a.heap_used_slope_kib_per_min, 1)} KiB/min over ${f(a.window_s[0])}–${f(a.window_s[1])} s (threshold ${r.config.threshold_kib_per_min}; residual σ ${f(a.heap_residual_stddev_kib, 0)} KiB) | ${f(a.heap_used_kib.start)} → ${f(a.heap_used_kib.window.median)} (max ${f(a.heap_used_kib.max_whole_run)}) KiB | ${f(a.rss_mib.start, 1)} → ${f(a.rss_mib.end, 1)} (max ${f(a.rss_mib.max_whole_run, 1)}) MiB | ${rss} | max ${a.queue_depth.max} / ${f(a.queue_mib.max, 2)} MiB, end ${a.queue_depth.end}${a.spool_full_at_s !== null ? `; event cap at ${f(a.spool_full_at_s)} s, byte cap ${a.spool_bytes_cap_reached_at_s === null ? 'not reached' : `at ${f(a.spool_bytes_cap_reached_at_s)} s`}` : ''} | ${a.delivered} / ${a.dropped} | max ${a.pending_writes.max}, end ${a.pending_writes.end} | ${f(a.cpu_ms_per_s.median, 1)} ms/s |`;
  });
  return [
    '### Long-lived Node worker: heap after gc()',
    '',
    '| Variant | Run | heapUsed slope (analysis window) | heapUsed start → window median | RSS start → end | RSS over the no-SDK worker (window median) | Queue depth | Delivered / dropped | Pending spool writes | Worker CPU |',
    '|---|---|---|---|---|---|---|---|---|---|',
    ...rows,
  ].join('\n');
}

if (process.argv[1] === SELF) {
  const r = await runMemoryGrowth();
  console.log(JSON.stringify({ ...r, machine: undefined }, null, 2));
  console.log('\n' + memoryGrowthMarkdown([r]));
  process.exit(r.exit_code);
}

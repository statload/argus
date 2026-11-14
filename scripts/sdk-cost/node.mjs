#!/usr/bin/env node
// Cost of @getargus/node in a plain Node process, measured through the real examples/node-basic
// setup path (`src/setup.mjs`: `init({ dsn, release, environment, spoolDir: ../.argus-spool })`)
// with the DSN pointing at the local sink (ingest-sink.mjs). Every child runs in a throwaway copy
// of the example (lib.mjs `nodeExampleCopy`) so `.argus-spool` never lands in examples/.
//
//   pnpm install --frozen-lockfile && pnpm --filter @getargus/core --filter @getargus/node build
//   node scripts/sdk-cost/node.mjs                    # results: $OUT_DIR/node.json (+ stdout)
//   REPS=11 EVENTS=10000 SINK_PORT=56441 OUT_DIR=/tmp/x node scripts/sdk-cost/node.mjs
//
// (a) cold start: wall time of separate `node --input-type=module -e …` children — nothing, import
//     of @getargus/node, import + setup() (natural exit, so the async spool open is included) —
//     reported as the difference to the empty child; plus in-process import / init / ready times.
// (b) memory: RSS and heapUsed after `gc()` (node --expose-gc) of an empty child, after the import,
//     and after import + setup() + flush(); the SDK cost is the difference to the empty child.
// (c) network: `src/main.mjs` of the example, unmodified, against the sink: requests, bytes on the
//     wire, events — per run and per event.
// (d) steady state: EVENTS events of a fixed mix through the public API (see `steadyChild`),
//     delivered to the sink: wire bytes per event and CPU time (user + system) per event.
//
// Reps are interleaved so drift of a loaded machine hits every variant alike. Wall-clock numbers
// include whatever else the machine was doing; compare medians, not single runs.
import { spawn, spawnSync } from 'node:child_process';
import { rmSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { startSink } from './ingest-sink.mjs';
import { NODE_SDK_URL, fmt, machine, nodeExampleCopy, outDir, summary } from './lib.mjs';

const SELF = fileURLToPath(import.meta.url);

/* ------------------------------------------------------------------------------------------------
 * (d) child: `node node.mjs --child steady <example copy> <events> <file|memory>`
 * One cycle = 10 events: 3 spans (2 server, 1 client), 4 operation events (2 × started +
 * completed), 2 `track` events, 1 handled error with a real stack; plus 2 breadcrumbs (flight
 * recorder only, not sent). Emitted 100 events per macrotask so the delivery engine runs between
 * chunks like it would in a busy server, then flush() until the spool is empty.
 * --------------------------------------------------------------------------------------------- */
async function steadyChild(copy, total, spool) {
  const sdk = await import(NODE_SDK_URL);
  const { setup } = await import(pathToFileURL(path.join(copy, 'src/setup.mjs')).href);
  // `memory`: the same options as setup.mjs without spoolDir (the serverless configuration).
  const client =
    spool === 'memory'
      ? sdk.init({ dsn: process.env.ARGUS_DSN, release: process.env.ARGUS_RELEASE ?? 'node-basic@0.0.0', environment: process.env.ARGUS_ENVIRONMENT ?? 'development' })
      : setup();
  await sdk.flush(5000);
  const cycles = Math.ceil(total / 10);
  const attrs = (i) => ({ cart: `c_${i % 97}`, items: (i % 7) + 1, currency: 'TRY', channel: i % 2 ? 'web' : 'app' });
  function loadOrder(id) {
    if (!/^\d+$/.test(id)) throw new TypeError(`order id is not numeric: ${id}`);
    return { id };
  }
  const cycle = (i) => {
    sdk.withSpan('GET /orders/:id', { kind: 'server', root: true, attributes: { method: 'GET', route: '/orders/:id', status_code: 200 } }, () => {
      sdk.breadcrumb('order.lookup', { order: i });
      sdk.track('order.viewed', attrs(i));
      sdk.withSpan('SELECT orders', { kind: 'client', attributes: { 'db.system': 'postgresql' } }, () => {});
    });
    sdk.runWithContext({ subject_id: `user-${i % 500}` }, () => {
      sdk.startOperation('checkout.submit', { cart: `c_${i}` }).succeed({ amount: 100 + (i % 900) });
      sdk.startOperation('offer.submit', { listing: `L${i % 50}` }).succeed();
    });
    sdk.withSpan('POST /cart', { kind: 'server', root: true, attributes: { method: 'POST', route: '/cart', status_code: 200 } }, () => {
      sdk.breadcrumb('cart.add', { sku: `sku-${i % 300}` });
    });
    sdk.track('cart.updated', attrs(i));
    try {
      loadOrder(`ord-${i}`);
    } catch (err) {
      sdk.captureException(err, { attributes: { field: 'order_id' } });
    }
  };
  // flush() joins a cycle already in flight, which may have started before the last spool write:
  // flush again until the queue is empty (the second flush awaits every pending write).
  const drain = async () => {
    for (let tries = 0; tries < 20; tries++) {
      await sdk.flush(30_000);
      if (tries > 0 && (await sdk.getHealth()).queue_depth === 0) return true;
    }
    return false;
  };
  for (let i = 0; i < 200; i++) cycle(i); // warm-up (JIT), delivered before the measurement
  await drain();
  // Hand-shake with the parent (see the (d) loop): it snapshots the sink between "warm" and "go".
  process.stdout.write('warm\n');
  await new Promise((resolve) => process.stdin.once('data', resolve));
  process.stdin.pause();
  const before = await sdk.getHealth();
  const cpu0 = process.cpuUsage();
  const t0 = performance.now();
  let emitCpuUs = 0;
  for (let i = 0; i < cycles; i += 10) {
    const c0 = process.cpuUsage();
    for (let j = i; j < Math.min(cycles, i + 10); j++) cycle(j);
    const d = process.cpuUsage(c0);
    emitCpuUs += d.user + d.system;
    await new Promise((r) => setImmediate(r));
  }
  const flushed = await drain();
  const cpu = process.cpuUsage(cpu0);
  const wallMs = performance.now() - t0;
  const h = await sdk.getHealth();
  process.stdout.write(
    JSON.stringify({
      emitted: cycles * 10,
      cpu_total_us: cpu.user + cpu.system,
      cpu_emit_us: emitCpuUs,
      wall_ms: wallMs,
      flushed,
      delivered: h.delivered - before.delivered,
      queue_depth: h.queue_depth,
      dropped: h.dropped,
      enabled: client.enabled,
    }) + '\n',
  );
  sdk.close();
}

if (process.argv[2] === '--child') {
  if (process.argv[3] === 'steady') await steadyChild(process.argv[4], Number(process.argv[5]), process.argv[6]);
  process.exit(0);
}

/* ------------------------------------------------------------------------------------------------ */

const REPS = Number(process.env.REPS ?? 9);
const STEADY_REPS = Number(process.env.STEADY_REPS ?? 3);
const EVENTS = Number(process.env.EVENTS ?? 10_000);
const SINK_PORT = Number(process.env.SINK_PORT ?? 56441);
const OUT = outDir();
const WORK = path.join(OUT, 'node-work');

const CODE = {
  empty: '',
  import: "await import('@getargus/node');",
  init: "const { setup } = await import('./src/setup.mjs'); setup();",
  breakdown: [
    'const t0 = performance.now();',
    "const sdk = await import('@getargus/node');",
    'const t1 = performance.now();',
    "const { setup } = await import('./src/setup.mjs');",
    'const t2 = performance.now(); setup(); const t3 = performance.now();',
    'await sdk.flush(5000); const t4 = performance.now();',
    'console.log(JSON.stringify({ import_ms: t1 - t0, init_ms: t3 - t2, ready_ms: t4 - t3, since_start_ms: t4 }));',
  ].join('\n'),
  mem_empty: 'await new Promise((r) => setTimeout(r, 100)); gc(); gc(); console.log(JSON.stringify(process.memoryUsage()));',
  mem_import: "await import('@getargus/node'); await new Promise((r) => setTimeout(r, 100)); gc(); gc(); console.log(JSON.stringify(process.memoryUsage()));",
  mem_init: [
    "const sdk = await import('@getargus/node');",
    "const { setup } = await import('./src/setup.mjs'); setup(); await sdk.flush(5000);",
    'await new Promise((r) => setTimeout(r, 100)); gc(); gc(); console.log(JSON.stringify(process.memoryUsage()));',
  ].join('\n'),
};

function runChild(code, env, flags = []) {
  const cwd = nodeExampleCopy(WORK);
  const t0 = process.hrtime.bigint();
  const r = spawnSync(process.execPath, [...flags, '--input-type=module', '-e', code], { cwd, env, encoding: 'utf8' });
  const wallMs = Number(process.hrtime.bigint() - t0) / 1e6;
  rmSync(cwd, { recursive: true, force: true });
  if (r.status !== 0) throw new Error(`child failed (${r.status}): ${r.stderr}`);
  return { wallMs, out: r.stdout.trim() };
}

/** Spawns and collects output; `onLine(line, child)` sees each stdout line as it arrives. */
function runAsync(cmd, args, opts, onLine) {
  return new Promise((resolve, reject) => {
    const t0 = process.hrtime.bigint();
    const p = spawn(cmd, args, { ...opts, stdio: ['pipe', 'pipe', 'pipe'] });
    let out = '';
    let err = '';
    let pending = '';
    p.stdout.on('data', (d) => {
      out += d;
      pending += d;
      let i;
      while ((i = pending.indexOf('\n')) >= 0) {
        const line = pending.slice(0, i);
        pending = pending.slice(i + 1);
        onLine?.(line, p);
      }
    });
    p.stderr.on('data', (d) => (err += d));
    p.on('error', reject);
    p.on('close', (code) => resolve({ code, out, err, wallMs: Number(process.hrtime.bigint() - t0) / 1e6 }));
  });
}

const STEADY_MIX = '10 % handled errors (with stack), 40 % operation events, 30 % spans (server + client), 20 % track; 2 breadcrumbs per 10 events (recorder only)';

/** STEADY_REPS runs of the (d) child with `spool` = file (setup.mjs, spoolDir) or memory (no spoolDir). */
async function steadyRuns(sink, env, spool) {
  const steady = [];
  for (let r = 0; r < STEADY_REPS; r++) {
    const cwd = nodeExampleCopy(WORK);
    sink.reset();
    // The child delivers its warm-up, prints "warm" and waits for "go" on stdin: the sink
    // snapshot taken in between separates warm-up traffic from the measured part.
    let s0;
    const done = await runAsync(process.execPath, [SELF, '--child', 'steady', cwd, String(EVENTS), spool], { cwd, env }, (line, child) => {
      if (line === 'warm') {
        s0 = sink.stats();
        child.stdin.write('go\n');
      }
    });
    const s1 = sink.stats();
    rmSync(cwd, { recursive: true, force: true });
    if (done.code !== 0 || !s0) throw new Error(`steady child failed (${done.code}): ${done.err}`);
    const c = JSON.parse(done.out.trim().split('\n').at(-1));
    const kinds = {};
    const jsonByKind = {};
    for (const k of Object.keys(s1.events_by_kind)) {
      const n = s1.events_by_kind[k] - (s0.events_by_kind[k] ?? 0);
      if (n <= 0) continue;
      kinds[k] = n;
      jsonByKind[k] = (s1.event_json_bytes_by_kind[k] - (s0.event_json_bytes_by_kind[k] ?? 0)) / n;
    }
    const d = (key) => s1[key] - s0[key];
    steady.push({ child: c, events: d('events'), kinds, jsonByKind, requests: d('requests'), body_wire: d('body_bytes_wire'), body_decompressed: d('body_bytes_decompressed'), headers: d('header_bytes_approx') });
  }
  return {
    spool,
    runs: steady.map((s) => ({ emitted: s.child.emitted, delivered_by_sdk: s.child.delivered, received: s.events, flushed: s.child.flushed, dropped: s.child.dropped, requests: s.requests })),
    events_by_kind: steady[0]?.kinds,
    json_bytes_per_event_by_kind: steady[0]?.jsonByKind,
    wire_bytes_per_event: summary(steady.map((s) => (s.body_wire + s.headers) / s.events)),
    body_wire_bytes_per_event: summary(steady.map((s) => s.body_wire / s.events)),
    decompressed_bytes_per_event: summary(steady.map((s) => s.body_decompressed / s.events)),
    compression_ratio: summary(steady.map((s) => s.body_decompressed / s.body_wire)),
    events_per_request: summary(steady.map((s) => s.events / s.requests)),
    cpu_us_per_event_total: summary(steady.map((s) => s.child.cpu_total_us / s.events)),
    cpu_us_per_event_emit_only: summary(steady.map((s) => s.child.cpu_emit_us / s.child.emitted)),
    wall_ms: summary(steady.map((s) => s.child.wall_ms)),
  };
}

export async function runNode() {
  const sink = await startSink({ port: SINK_PORT });
  const env = { ...process.env, ARGUS_DSN: `http://sdkcostkey@127.0.0.1:${sink.port}` };
  delete env.NODE_OPTIONS;
  const result = { machine: machine(), config: { reps: REPS, steady_reps: STEADY_REPS, events: EVENTS, sink_port: sink.port } };
  try {
    /* (a) cold start + (b) memory ------------------------------------------------------------ */
    const wall = { empty: [], import: [], init: [] };
    const inproc = { import_ms: [], init_ms: [], ready_ms: [], since_start_ms: [] };
    const mem = { empty: [], import: [], init: [] };
    runChild(CODE.empty, env); // warm the disk cache for node itself
    runChild(CODE.init, env);
    for (let r = 0; r < REPS; r++) {
      for (const v of ['empty', 'import', 'init']) wall[v].push(runChild(CODE[v], env).wallMs);
      const b = JSON.parse(runChild(CODE.breakdown, env).out);
      for (const k of Object.keys(inproc)) inproc[k].push(b[k]);
      for (const v of ['empty', 'import', 'init']) mem[v].push(JSON.parse(runChild(CODE[`mem_${v}`], env, ['--expose-gc']).out));
    }
    const diff = (xs, base) => xs.map((x, i) => x - base[i]);
    const kib = (xs, key) => xs.map((m) => m[key] / 1024);
    result.cold_start_ms = {
      empty_process: summary(wall.empty),
      import_process: summary(wall.import),
      import_init_process: summary(wall.init),
      import_minus_empty: summary(diff(wall.import, wall.empty)),
      import_init_minus_empty: summary(diff(wall.init, wall.empty)),
      in_process_import: summary(inproc.import_ms),
      in_process_init_sync: summary(inproc.init_ms),
      in_process_init_to_spool_ready: summary(inproc.ready_ms),
      in_process_since_node_start: summary(inproc.since_start_ms),
    };
    result.memory_kib = {
      empty_rss: summary(kib(mem.empty, 'rss')),
      empty_heap_used: summary(kib(mem.empty, 'heapUsed')),
      import_rss_delta: summary(diff(kib(mem.import, 'rss'), kib(mem.empty, 'rss'))),
      import_heap_used_delta: summary(diff(kib(mem.import, 'heapUsed'), kib(mem.empty, 'heapUsed'))),
      init_rss_delta: summary(diff(kib(mem.init, 'rss'), kib(mem.empty, 'rss'))),
      init_heap_used_delta: summary(diff(kib(mem.init, 'heapUsed'), kib(mem.empty, 'heapUsed'))),
      init_external_delta: summary(diff(kib(mem.init, 'external'), kib(mem.empty, 'external'))),
    };

    /* (c) the example's main.mjs ------------------------------------------------------------ */
    const runs = [];
    for (let r = 0; r < REPS; r++) {
      const cwd = nodeExampleCopy(WORK);
      sink.reset();
      const p = await runAsync(process.execPath, ['src/main.mjs'], { cwd, env });
      const s = sink.stats();
      rmSync(cwd, { recursive: true, force: true });
      runs.push({ exit: p.code, wallMs: p.wallMs, ...s, health: p.out.split('\n').find((l) => l.startsWith('health:')) });
    }
    const total = (s) => s.body_bytes_wire + s.header_bytes_approx;
    result.example_main = {
      exit_codes: runs.map((r) => r.exit),
      wall_ms: summary(runs.map((r) => r.wallMs)),
      requests: summary(runs.map((r) => r.requests)),
      events: summary(runs.map((r) => r.events)),
      events_by_kind: runs[0]?.events_by_kind,
      events_by_name: runs[0]?.events_by_name,
      body_bytes_wire: summary(runs.map((r) => r.body_bytes_wire)),
      body_bytes_decompressed: summary(runs.map((r) => r.body_bytes_decompressed)),
      header_bytes_approx: summary(runs.map((r) => r.header_bytes_approx)),
      gzip_requests: summary(runs.map((r) => r.gzip_requests)),
      response_bytes: summary(runs.map((r) => r.response_bytes)),
      wire_bytes_per_event: summary(runs.map((r) => total(r) / r.events)),
      last_health: runs.at(-1)?.health,
    };

    /* (d) steady state, with the example's file spool and with the memory spool ---------------- */
    result.steady_state = {
      mix: STEADY_MIX,
      file_spool: await steadyRuns(sink, env, 'file'),
      memory_spool: await steadyRuns(sink, env, 'memory'),
    };
  } finally {
    await sink.close();
    rmSync(WORK, { recursive: true, force: true });
  }
  writeFileSync(path.join(OUT, 'node.json'), JSON.stringify(result, null, 2));
  return result;
}

export function nodeMarkdown(r) {
  const c = r.cold_start_ms;
  const m = r.memory_kib;
  const e = r.example_main;
  const s = r.steady_state;
  return [
    `### Node SDK (@getargus/node), ${r.config.reps} reps, median (min–max)`,
    '',
    '| Measure | Value |',
    '|---|---|',
    `| empty \`node -e\` process, wall | ${fmt(c.empty_process)} ms |`,
    `| import @getargus/node, wall minus empty | ${fmt(c.import_minus_empty)} ms |`,
    `| import + setup() (examples/node-basic), wall minus empty | ${fmt(c.import_init_minus_empty)} ms |`,
    `| in process: import | ${fmt(c.in_process_import)} ms |`,
    `| in process: init (synchronous part) | ${fmt(c.in_process_init_sync)} ms |`,
    `| in process: init → file spool open (first flush returns) | ${fmt(c.in_process_init_to_spool_ready)} ms |`,
    `| RSS after import, minus empty | ${fmt(m.import_rss_delta, 0)} KiB |`,
    `| RSS after init, minus empty | ${fmt(m.init_rss_delta, 0)} KiB |`,
    `| heapUsed after import, minus empty | ${fmt(m.import_heap_used_delta, 0)} KiB |`,
    `| heapUsed after init, minus empty | ${fmt(m.init_heap_used_delta, 0)} KiB |`,
    `| examples/node-basic main.mjs: events / requests | ${fmt(e.events, 0)} / ${fmt(e.requests, 0)} (exit codes ${e.exit_codes.join(',')}) |`,
    `| … body on the wire / decompressed / request heads | ${fmt(e.body_bytes_wire, 0)} / ${fmt(e.body_bytes_decompressed, 0)} / ${fmt(e.header_bytes_approx, 0)} B |`,
    `| … wire bytes per event (body + heads) | ${fmt(e.wire_bytes_per_event, 0)} B |`,
    ...['file_spool', 'memory_spool'].flatMap((k) => {
      const x = s[k];
      const label = k === 'file_spool' ? 'file spool (setup.mjs spoolDir)' : 'memory spool (no spoolDir)';
      return [
        `| steady state, ${label}, ${r.config.events} events × ${r.config.steady_reps}: wire bytes per event (body + heads) | ${fmt(x.wire_bytes_per_event, 0)} B |`,
        `| … body only, gzip as sent / decompressed | ${fmt(x.body_wire_bytes_per_event, 0)} / ${fmt(x.decompressed_bytes_per_event, 0)} B (ratio ${fmt(x.compression_ratio, 1)}) |`,
        `| … events per request | ${fmt(x.events_per_request, 0)} |`,
        `| … CPU per event, emit + spool + gzip + send | ${fmt(x.cpu_us_per_event_total, 1)} µs |`,
        `| … CPU per event, emit only (synchronous API calls) | ${fmt(x.cpu_us_per_event_emit_only, 1)} µs |`,
      ];
    }),
    '',
    `Steady-state mix: ${s.mix}. Uncompressed JSON per event by kind (inside the batch, shared fields hoisted): ${Object.entries(s.file_spool.json_bytes_per_event_by_kind ?? {})
      .map(([k, v]) => `${k} ${Math.round(v)} B`)
      .join(', ')}.`,
  ].join('\n');
}

if (process.argv[1] === SELF) {
  const r = await runNode();
  console.log(JSON.stringify(r, null, 2));
  console.log('\n' + nodeMarkdown(r));
}

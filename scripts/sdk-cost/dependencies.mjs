#!/usr/bin/env node
// Cost per call of the Node SDK's dependency instrumentation (@getargus/node/pg, /postgres,
// /redis, /bullmq) against a local PostgreSQL and Redis: the same trivial statements / commands /
// jobs through the real drivers with and without Argus.
//
//   pnpm install --frozen-lockfile && pnpm --filter @getargus/core --filter @getargus/node build
//   ARGUS_DEV_PG_PORT=54495 scripts/dev-pg.sh start
//   redis-server --port 57360 --bind 127.0.0.1 --save '' --appendonly no --daemonize yes
//   SDK_COST_PG=postgres://postgres@127.0.0.1:54495/argus SDK_COST_REDIS=redis://127.0.0.1:57360 \
//     SINK_PORT=57361 node scripts/sdk-cost/dependencies.mjs          # ~10 min on a loaded machine
//
// Environment: SDK_COST_PG (else ARGUS_TEST_PG), SDK_COST_REDIS (default redis://127.0.0.1:6379),
// SINK_PORT (local ingest sink, default: a free port), ONLY (comma list of pg,postgres,redis,bullmq),
// ROUNDS (7), CALLS (calls per batch, 2000; jobs 500), BATCHES (5), WARMUP (2000 calls; 300 jobs),
// CHILD_NODE_FLAGS (e.g. `--cpu-prof --cpu-prof-dir=/tmp/x` to profile the children), OUT_DIR
// (results.json goes to $OUT_DIR/dependencies.json; see lib.mjs).
//
// Variants, each in its own child process (prototype patches are process-wide), interleaved per
// round with a rotating order so drift of a loaded machine hits every variant alike:
//   off      the plain driver, @getargus/node not even imported;
//   on       init({ dsn }) pointing at the local sink + the integration, every batch inside one
//            request span (`withSpan`, a root server span): each successful call builds a span
//            event for the flight recorder — the realistic case of calls made by a request;
//   on-bare  the same, outside any request (statistics only, no event);
//   noinit   the integration installed, init() never called (the one-check path);
//   (bullmq) on = instrumentBullmq only, on+redis = also instrumentRedis on BullMQ's ioredis.
// Per child: WARMUP calls, then BATCHES × CALLS sequential awaited calls; per batch wall µs per
// call (the round trip) and the process's CPU µs per call (user + system: the driver's work and the
// SDK's; less disturbed than wall time when other processes compete for the cores).
// Allocation per call: bytes the V8 heap allocated over the measured batches (v8.GCProfiler: freed
// by every GC + heap growth), divided by calls. Retained per call: heap after gc() following the
// last batch minus after the first, divided by the calls in between (unbounded growth shows here).
// The "on" children then make one failing call and flush: the script checks that the sink got
// the failed call's event and the `argus.dependency.stats` counts (the patched path ran).
import { spawn } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import v8 from 'node:v8';
import { startSink } from './ingest-sink.mjs';
import { REPO, machine, outDir, summary } from './lib.mjs';

const SELF = fileURLToPath(import.meta.url);
const SDK_DIR = path.join(REPO, 'packages/sdk-node');
const sdkRequire = createRequire(path.join(SDK_DIR, 'package.json'));
const jobsRequire = createRequire(path.join(REPO, 'examples/node-jobs/package.json'));
const distUrl = (f) => pathToFileURL(path.join(SDK_DIR, 'dist', f)).href;

const PG_URL = process.env.SDK_COST_PG ?? process.env.ARGUS_TEST_PG;
const REDIS_URL = process.env.SDK_COST_REDIS ?? 'redis://127.0.0.1:6379';
const TABLE = 'sdk_cost_items';
const PK_SQL = `SELECT id, name FROM ${TABLE} WHERE id = $1`;

const DRIVERS = {
  pg: { variants: ['off', 'on', 'on-bare', 'noinit'], unit: 'statement' },
  postgres: { variants: ['off', 'on', 'on-bare', 'noinit'], unit: 'statement' },
  redis: { variants: ['off', 'on', 'on-bare', 'noinit'], unit: 'command' },
  bullmq: { variants: ['off', 'on', 'on+redis', 'noinit'], unit: 'job' },
};

/* ------------------------------------------------------------------------------------------------
 * Child: `node --expose-gc dependencies.mjs --child <driver> <variant>`; one JSON line on stdout.
 * --------------------------------------------------------------------------------------------- */

function allocationMeter() {
  const profiler = new v8.GCProfiler();
  const used0 = v8.getHeapStatistics().used_heap_size;
  profiler.start();
  return () => {
    const stats = profiler.stop();
    let freed = 0;
    for (const s of stats.statistics) freed += s.beforeGC.heapStatistics.usedHeapSize - s.afterGC.heapStatistics.usedHeapSize;
    return v8.getHeapStatistics().used_heap_size - used0 + freed;
  };
}

/** Runs `call(i)` sequentially: WARMUP, then BATCHES × calls. `perCall` divides each batch (pipelines). */
async function measure(call, { calls, batches, warmup, perCall = 1, inBatch }) {
  for (let i = 0; i < warmup; i++) await call(i);
  globalThis.gc();
  const heaps = [];
  const usPerCall = [];
  const cpuPerCall = [];
  // The forced gc() after the first and the last batch is recorded by the profiler like any other.
  const meter = allocationMeter();
  for (let b = 0; b < batches; b++) {
    const t0 = process.hrtime.bigint();
    const c0 = process.cpuUsage();
    await inBatch(async () => {
      for (let i = 0; i < calls; i++) await call(i);
    });
    const c = process.cpuUsage(c0);
    usPerCall.push(Number(process.hrtime.bigint() - t0) / 1000 / (calls * perCall));
    cpuPerCall.push((c.user + c.system) / (calls * perCall));
    if (b === 0 || b === batches - 1) {
      globalThis.gc();
      heaps.push(v8.getHeapStatistics().used_heap_size);
    }
  }
  const allocated = meter();
  const total = calls * perCall * batches;
  const between = calls * perCall * Math.max(1, batches - 1);
  return {
    us_per_call: summary(usPerCall).median,
    cpu_us_per_call: summary(cpuPerCall).median,
    batches_us: usPerCall,
    alloc_bytes_per_call: allocated / total,
    retained_bytes_per_call: heaps.length > 1 ? (heaps[1] - heaps[0]) / between : null,
  };
}

async function child(driver, variant) {
  const calls = Number(process.env.CALLS ?? (driver === 'bullmq' ? 500 : 2000));
  const batches = Number(process.env.BATCHES ?? 5);
  const warmup = Number(process.env.WARMUP ?? (driver === 'bullmq' ? 300 : 2000));
  const sdkOn = variant === 'on' || variant === 'on-bare' || variant === 'on+redis';
  const instrumented = variant !== 'off';
  const sdk = instrumented ? await import(distUrl('index.js')) : undefined;
  if (sdkOn) {
    const client = sdk.init({ dsn: process.env.ARGUS_DSN, release: 'sdk-cost@0.0.0', environment: 'bench', captureProcessErrors: false });
    if (!client.enabled) throw new Error('client disabled');
  }
  const inBatch = variant === 'on' ? (fn) => sdk.withSpan('GET /bench', { kind: 'server', root: true }, fn) : (fn) => fn();
  const opts = { calls, batches, warmup, inBatch };
  const out = { driver, variant, workloads: {} };
  let verify = async () => {};

  if (driver === 'pg') {
    const pg = sdkRequire('pg');
    if (instrumented) (await import(distUrl('pg.js'))).instrumentPg(pg);
    const client = new pg.Client({ connectionString: PG_URL });
    await client.connect();
    const pool = new pg.Pool({ connectionString: PG_URL, max: 1 });
    out.workloads['Client.query SELECT 1'] = await measure(() => client.query('SELECT 1'), opts);
    out.workloads['Client.query PK lookup'] = await measure((i) => client.query(PK_SQL, [(i % 1000) + 1]), opts);
    out.workloads['Pool.query PK lookup'] = await measure((i) => pool.query(PK_SQL, [(i % 1000) + 1]), opts);
    verify = () => client.query('SELECT 1/0').catch(() => {});
    const end = async () => {
      await client.end();
      await pool.end();
    };
    if (sdkOn) await verify();
    await finishChild(sdk, sdkOn, out, end);
    return;
  }
  if (driver === 'postgres') {
    const postgres = sdkRequire('postgres');
    const sql = postgres(PG_URL, { max: 1, onnotice: () => {} });
    if (instrumented) (await import(distUrl('postgres.js'))).instrumentPostgres(sql);
    out.workloads['sql`SELECT 1`'] = await measure(() => sql`SELECT 1`, opts);
    out.workloads['sql`… WHERE id = ${id}`'] = await measure((i) => sql`SELECT id, name FROM sdk_cost_items WHERE id = ${(i % 1000) + 1}`, opts);
    if (sdkOn) await sql`SELECT 1/0`.catch(() => {});
    await finishChild(sdk, sdkOn, out, () => sql.end());
    return;
  }
  if (driver === 'redis') {
    const Redis = sdkRequire('ioredis');
    if (instrumented) (await import(distUrl('redis.js'))).instrumentRedis(Redis);
    const redis = new Redis(REDIS_URL, { maxRetriesPerRequest: 1 });
    await redis.set('sdkcost:item:1', 'x'.repeat(32));
    out.workloads['GET'] = await measure(() => redis.get('sdkcost:item:1'), opts);
    out.workloads['SET'] = await measure((i) => redis.set(`sdkcost:item:${i % 1000}`, 'value'), opts);
    const pipeOpts = { ...opts, calls: Math.ceil(calls / 10), perCall: 10, warmup: Math.ceil(warmup / 10) };
    out.workloads['pipeline of 10 GET (per command)'] = await measure(() => {
      const p = redis.pipeline();
      for (let k = 0; k < 10; k++) p.get(`sdkcost:item:${k}`);
      return p.exec();
    }, pipeOpts);
    if (sdkOn) await redis.incr('sdkcost:item:1').catch(() => {}); // ERR value is not an integer
    await finishChild(sdk, sdkOn, out, async () => {
      await redis.del('sdkcost:item:1');
      for (let k = 0; k < 1000; k += 100) await redis.del(...Array.from({ length: 100 }, (_, j) => `sdkcost:item:${k + j}`));
      await redis.quit();
    });
    return;
  }
  if (driver === 'bullmq') {
    const bullmq = jobsRequire('bullmq');
    if (instrumented) (await import(distUrl('bullmq.js'))).instrumentBullmq(bullmq);
    if (variant === 'on+redis') {
      const IORedis = createRequire(jobsRequire.resolve('bullmq'))('ioredis');
      (await import(distUrl('redis.js'))).instrumentRedis(IORedis);
    }
    const u = new URL(REDIS_URL);
    const connection = { host: u.hostname, port: Number(u.port || 6379), maxRetriesPerRequest: null };
    const queueName = `sdkcost-${process.pid}`;
    const queue = new bullmq.Queue(queueName, { connection });
    let completed = 0;
    let wanted = 0;
    let wake = () => {};
    const worker = new bullmq.Worker(queueName, async (job) => (job.data.fail ? Promise.reject(new Error('job failed')) : job.data.n), {
      connection,
      autorun: false,
      concurrency: 1,
      removeOnComplete: { count: 0 },
      removeOnFail: { count: 0 },
    });
    worker.on('completed', () => {
      if (++completed >= wanted) wake();
    });
    worker.on('failed', () => {});
    void worker.run();
    await worker.waitUntilReady();
    // One "call" = add a batch of jobs while the worker is idle, then time until all completed.
    // Per job: the wall time of the batch from the first add to the last completion / jobs.
    const runJobs = async (n) => {
      completed = 0;
      wanted = n;
      const done = new Promise((r) => (wake = r));
      await queue.addBulk(Array.from({ length: n }, (_, i) => ({ name: 'noop', data: { n: i } })));
      await done;
    };
    await runJobs(warmup);
    globalThis.gc();
    const meter = allocationMeter();
    const usPerJob = [];
    const cpuPerJob = [];
    for (let b = 0; b < batches; b++) {
      const t0 = process.hrtime.bigint();
      const c0 = process.cpuUsage();
      await runJobs(calls);
      const c = process.cpuUsage(c0);
      usPerJob.push(Number(process.hrtime.bigint() - t0) / 1000 / calls);
      cpuPerJob.push((c.user + c.system) / calls);
    }
    const allocated = meter();
    out.workloads['Worker, trivial job (add + process)'] = { us_per_call: summary(usPerJob).median, cpu_us_per_call: summary(cpuPerJob).median, batches_us: usPerJob, alloc_bytes_per_call: allocated / (calls * batches), retained_bytes_per_call: null };
    if (sdkOn) {
      completed = 0;
      wanted = 1;
      const failed = new Promise((r) => worker.once('failed', r));
      await queue.add('noop', { fail: true });
      await failed;
    }
    await finishChild(sdk, sdkOn, out, async () => {
      await worker.close();
      await queue.obliterate({ force: true });
      await queue.close();
    });
  }
}

async function finishChild(sdk, sdkOn, out, end) {
  await end();
  if (sdkOn) {
    (await import(distUrl('pg.js'))).flushDependencyStats();
    out.flushed = await sdk.flush(10_000);
    sdk.close();
  }
  process.stdout.write(JSON.stringify(out) + '\n');
}

/* ------------------------------------------------------------------------------------------------
 * Orchestrator
 * --------------------------------------------------------------------------------------------- */

function runChild(driver, variant, env) {
  return new Promise((resolve, reject) => {
    const flags = (process.env.CHILD_NODE_FLAGS ?? '').split(' ').filter(Boolean);
    const p = spawn(process.execPath, ['--expose-gc', ...flags, SELF, '--child', driver, variant], { env, stdio: ['ignore', 'pipe', 'inherit'] });
    let stdout = '';
    p.stdout.on('data', (d) => (stdout += d));
    p.on('error', reject);
    p.on('exit', (code) => {
      if (code !== 0) return reject(new Error(`${driver}/${variant} exited with ${code}`));
      try {
        resolve(JSON.parse(stdout.trim().split('\n').pop()));
      } catch (e) {
        reject(new Error(`${driver}/${variant}: no result (${e.message})`));
      }
    });
  });
}

async function prepareDatabase() {
  const pg = sdkRequire('pg');
  const c = new pg.Client({ connectionString: PG_URL });
  await c.connect();
  await c.query(`CREATE TABLE IF NOT EXISTS ${TABLE} (id int PRIMARY KEY, name text NOT NULL)`);
  await c.query(`INSERT INTO ${TABLE} SELECT g, 'item ' || g FROM generate_series(1, 1000) g ON CONFLICT DO NOTHING`);
  await c.end();
}

async function dropTable() {
  const pg = sdkRequire('pg');
  const c = new pg.Client({ connectionString: PG_URL });
  await c.connect();
  await c.query(`DROP TABLE IF EXISTS ${TABLE}`);
  await c.end();
}

const f1 = (x) => (x === null || x === undefined ? 'n/a' : x.toFixed(1));
const range = (s) => `${f1(s.min)}–${f1(s.max)}`;

async function main() {
  const only = new Set((process.env.ONLY ?? Object.keys(DRIVERS).join(',')).split(',').filter(Boolean));
  const rounds = Number(process.env.ROUNDS ?? 7);
  if ((only.has('pg') || only.has('postgres')) && !PG_URL) {
    console.error('SDK_COST_PG (or ARGUS_TEST_PG) is not set');
    process.exit(2);
  }
  // Per child: what the sink got — span events of failed calls, the stats event's call counts.
  let tally;
  const resetTally = () => (tally = { events: 0, failed_spans: 0, stats_calls: 0, job_spans: 0, job_failures: 0, by_name: {} });
  resetTally();
  const sink = await startSink({
    port: Number(process.env.SINK_PORT ?? 0),
    onBatch: (batch) => {
      for (const ev of batch.events) {
        tally.events++;
        tally.by_name[ev.name] = (tally.by_name[ev.name] ?? 0) + 1;
        if (ev.kind === 'span' && (ev.level === 'warning' || ev.outcome === 'error' || ev.outcome === 'timeout') && /^(postgresql|redis) /.test(ev.name)) tally.failed_spans++;
        if (ev.name === 'argus.dependency.stats') for (const e of ev.attributes?.entries ?? []) tally.stats_calls += e.n;
        if (ev.kind === 'span' && /^bullmq\..*\.process$/.test(ev.name)) tally.job_spans++;
        if (ev.name === 'bullmq.job.attempt_failed') tally.job_failures++;
      }
    },
  });
  const env = { ...process.env, ARGUS_DSN: `http://sdkcostkey@127.0.0.1:${sink.port}`, SDK_COST_PG: PG_URL ?? '', SDK_COST_REDIS: REDIS_URL };
  if (only.has('pg') || only.has('postgres')) await prepareDatabase();

  const results = { machine: machine({ label: 'dev machine, loaded by parallel work' }), rounds, drivers: {} };
  const checks = [];
  try {
    for (const driver of Object.keys(DRIVERS).filter((d) => only.has(d))) {
      const variants = DRIVERS[driver].variants;
      const raw = Object.fromEntries(variants.map((v) => [v, []]));
      for (let r = 0; r < rounds; r++) {
        const order = variants.map((_, i) => variants[(i + r) % variants.length]);
        for (const variant of order) {
          resetTally();
          const res = await runChild(driver, variant, env);
          res.sink = tally;
          raw[variant].push(res);
          process.stderr.write(`${driver} round ${r + 1}/${rounds} ${variant}: ${Object.entries(res.workloads).map(([k, w]) => `${k} ${f1(w.us_per_call)} µs`).join(', ')}\n`);
          if (r === 0) checks.push(checkPatched(driver, variant, res));
        }
      }
      results.drivers[driver] = summarize(driver, raw);
    }
  } finally {
    await sink.close();
    if (only.has('pg') || only.has('postgres')) await dropTable();
  }
  results.checks = checks;
  const file = path.join(outDir(), 'dependencies.json');
  writeFileSync(file, JSON.stringify(results, null, 2));
  console.log(markdown(results));
  console.log(`\nraw results: ${file}`);
  if (checks.some((c) => !c.ok)) process.exit(1);
}

/** Proves the instrumentation was active in the "on" children and silent in the others. */
function checkPatched(driver, variant, res) {
  const s = res.sink;
  const calls = Object.values(res.workloads).length;
  let ok;
  let what;
  if (variant === 'off' || variant === 'noinit') {
    ok = s.events === 0;
    what = `no event reached the sink (${s.events})`;
  } else if (driver === 'bullmq') {
    ok = s.job_spans > 0 && s.job_failures === 1 && (variant !== 'on+redis' || s.stats_calls > 0);
    what = `job spans ${s.job_spans}, failed attempt captured ${s.job_failures}, redis calls counted ${s.stats_calls}`;
  } else {
    ok = s.failed_spans >= 1 && s.stats_calls > 0 && calls > 0;
    what = `failed-call span ${s.failed_spans}, calls counted in argus.dependency.stats ${s.stats_calls}`;
  }
  return { driver, variant, ok, what };
}

function summarize(driver, raw) {
  const variants = Object.keys(raw);
  const workloads = Object.keys(raw.off[0].workloads);
  const out = {};
  for (const w of workloads) {
    const per = {};
    for (const v of variants) {
      const us = raw[v].map((r) => r.workloads[w].us_per_call);
      const cpu = raw[v].map((r) => r.workloads[w].cpu_us_per_call);
      per[v] = {
        us: summary(us),
        cpu_us: summary(cpu),
        alloc_bytes_per_call: summary(raw[v].map((r) => r.workloads[w].alloc_bytes_per_call)),
        retained_bytes_per_call: summary(raw[v].map((r) => r.workloads[w].retained_bytes_per_call).filter((x) => x !== null)),
        runs: us,
      };
      if (v !== 'off') {
        // Paired per round (the off child of the same round), so drift between rounds cancels.
        per[v].delta_us = summary(raw[v].map((r, i) => r.workloads[w].us_per_call - raw.off[i].workloads[w].us_per_call));
        per[v].delta_cpu_us = summary(raw[v].map((r, i) => r.workloads[w].cpu_us_per_call - raw.off[i].workloads[w].cpu_us_per_call));
      }
    }
    out[w] = per;
  }
  return { unit: DRIVERS[driver].unit, workloads: out };
}

function markdown(results) {
  const m = results.machine;
  const lines = [
    `Dev machine, loaded by parallel work: ${m.cpu} (${m.cpus} cores), ${m.os}, Node ${m.node}, load average ${m.loadavg_1m} at the end; ${results.rounds} rounds, median over rounds (min–max); delta paired per round against "off".`,
    '',
    '| Driver / call | variant | wall µs/call off → variant | wall delta µs | delta % of round trip | CPU µs/call off → variant | CPU delta µs | alloc B/call off → variant |',
    '|---|---|---|---|---|---|---|---|',
  ];
  for (const [driver, d] of Object.entries(results.drivers)) {
    for (const [w, per] of Object.entries(d.workloads)) {
      const off = per.off;
      for (const [v, p] of Object.entries(per)) {
        if (v === 'off') continue;
        const pct = (p.delta_us.median / off.us.median) * 100;
        const sign = (x) => `${x >= 0 ? '+' : ''}${f1(x)}`;
        lines.push(
          `| ${driver} ${w} | ${v} | ${f1(off.us.median)} → ${f1(p.us.median)} | ${sign(p.delta_us.median)} (${range(p.delta_us)}) | ${pct.toFixed(0)} % | ${f1(off.cpu_us.median)} → ${f1(p.cpu_us.median)} | ${sign(p.delta_cpu_us.median)} (${range(p.delta_cpu_us)}) | ${Math.round(off.alloc_bytes_per_call.median)} → ${Math.round(p.alloc_bytes_per_call.median)} |`,
        );
      }
    }
  }
  lines.push('', 'Retained heap per call after gc() (last batch vs first; bounded rings make this ~0 once full):');
  for (const [driver, d] of Object.entries(results.drivers)) {
    for (const [w, per] of Object.entries(d.workloads)) {
      const parts = Object.entries(per)
        .filter(([, p]) => p.retained_bytes_per_call.n > 0)
        .map(([v, p]) => `${v} ${f1(p.retained_bytes_per_call.median)}`);
      if (parts.length) lines.push(`- ${driver} ${w}: ${parts.join(', ')} B`);
    }
  }
  lines.push('', 'Instrumentation active (round 1):');
  for (const c of results.checks) lines.push(`- ${c.ok ? 'ok' : 'FAILED'} ${c.driver}/${c.variant}: ${c.what}`);
  return lines.join('\n');
}

if (process.argv[2] === '--child') {
  child(process.argv[3], process.argv[4]).catch((e) => {
    console.error(e);
    process.exit(1);
  });
} else if (process.argv[1] === SELF) {
  await main();
}

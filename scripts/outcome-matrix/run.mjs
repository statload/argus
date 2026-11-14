#!/usr/bin/env node
// Outcome expectations scenario matrix (docs/adr/0039): scripts/outcome-matrix/matrix.json against
// a REAL local Argus (server + worker of this commit, target/debug/argus), a real redis-server and
// real PostgreSQL, driving the payment → order → worker chain of examples/node-jobs/outcome-chain.mjs
// (BullMQ, postgres.js, @getargus/node from this workspace). Each scenario gets its own Argus
// project; the verdicts are read back through the API and compared with the scenario's `check`.
// Waits are conditions with deadlines, never fixed sleeps.
//
//   ARGUS_DEV_PG_PORT=54503 scripts/dev-pg.sh start
//   cargo build -p argus-cli && pnpm --filter @getargus/core --filter @getargus/node build
//   PG_PORT=54503 node scripts/outcome-matrix/run.mjs [--only id,id] [--out dir]
//
// Ports (env): ARGUS_PORT 58000, REDIS_PORT 58010, API_PORT 58020, PROXY_PORT 58030.
// Writes <out>/results.json (per scenario: pass / FAIL, counts, paths, cost) and the logs.
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

const here = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(here, '../..');
const APP = path.join(ROOT, 'examples/node-jobs/outcome-chain.mjs');
const matrix = JSON.parse(fs.readFileSync(path.join(here, 'matrix.json'), 'utf8'));
const argv = process.argv.slice(2);
const arg = (n) => (argv.indexOf(n) >= 0 ? argv[argv.indexOf(n) + 1] : undefined);
const only = arg('--only')?.split(',');
const RUN = Date.now();
const OUT = path.resolve(arg('--out') ?? path.join(ROOT, `.dev/outcome-matrix-${RUN}`));
const env = process.env;
const PG_PORT = Number(env.PG_PORT ?? 54503);
const ARGUS_PORT = Number(env.ARGUS_PORT ?? 58000);
const REDIS_PORT = Number(env.REDIS_PORT ?? 58010);
const API_PORT = Number(env.API_PORT ?? 58020);
const PROXY_PORT = Number(env.PROXY_PORT ?? 58030);
const ARGUS = path.join(ROOT, 'target/debug/argus');
const PSQL = env.PSQL ?? (fs.existsSync('/opt/homebrew/opt/postgresql@18/bin/psql') ? '/opt/homebrew/opt/postgresql@18/bin/psql' : 'psql');
const URL_ = `http://127.0.0.1:${ARGUS_PORT}`;
fs.mkdirSync(OUT, { recursive: true });
const log = (m) => console.log(`${new Date().toISOString().slice(11, 19)} ${m}`);
const procs = new Set();

async function portOpen(port) {
  return new Promise((resolve) => {
    const s = net.connect(port, '127.0.0.1', () => (s.destroy(), resolve(true)));
    s.on('error', () => resolve(false));
  });
}
async function until(cond, ms, what) {
  const deadline = Date.now() + ms;
  let last;
  while (Date.now() < deadline) {
    last = await cond();
    if (last) return last;
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`timed out after ${ms / 1000} s waiting for ${what}`);
}
function start(name, cmd, args, extraEnv, onLine) {
  const p = spawn(cmd, args, { env: { ...env, ...extraEnv }, stdio: ['ignore', 'pipe', 'pipe'] });
  const file = fs.createWriteStream(path.join(OUT, `${name}.log`), { flags: 'a' });
  const lines = [];
  for (const s of [p.stdout, p.stderr]) {
    let buf = '';
    s.on('data', (d) => {
      file.write(d);
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i);
        buf = buf.slice(i + 1);
        lines.push(line);
        onLine?.(line);
      }
    });
  }
  p.lines = lines;
  p.exited = new Promise((r) => p.on('exit', (code, sig) => r({ code, sig })));
  procs.add(p);
  p.on('exit', () => procs.delete(p));
  return p;
}
async function stop(p, signal = 'SIGTERM') {
  if (!p || p.exitCode !== null || p.signalCode !== null) return;
  p.kill(signal);
  await Promise.race([p.exited, new Promise((r) => setTimeout(r, 15_000))]);
  if (p.exitCode === null && p.signalCode === null) p.kill('SIGKILL');
}
const psql = (db, sql) => execFileSync(PSQL, ['-h', '127.0.0.1', '-p', String(PG_PORT), '-U', 'postgres', '-d', db, '-At', '-c', sql], { encoding: 'utf8' }).trim();

async function api(project, p, key = 'read_key', method = 'GET', body) {
  const res = await fetch(`${URL_}/api/v1/projects/${project.project}${p}`, {
    method,
    headers: { authorization: `Bearer ${project[key]}`, 'content-type': 'application/json' },
    body: body ? JSON.stringify(body) : undefined,
  });
  return { status: res.status, body: await res.json().catch(() => null) };
}

/* ------------------------------------------------------- the lossy path of the fulfilling side */

// Forwards every batch to Argus except those carrying an outcome fulfilment, which it refuses with
// 400 as a broken network path / gateway would: the SDK drops them (`bad_request`) and says so in
// its next health report, which travels in a batch of its own.
let refused = 0;
const proxy = http.createServer(async (req, res) => {
  const chunks = [];
  for await (const c of req) chunks.push(c);
  let raw = Buffer.concat(chunks);
  const text = (req.headers['content-encoding'] === 'gzip' ? zlib.gunzipSync(raw) : raw).toString('utf8');
  if (text.includes('"outcome_event":"fulfil"')) {
    refused++;
    res.writeHead(400, { 'content-type': 'application/json' });
    res.end('{"error":{"code":"bad_request","message":"refused by the lossy path"}}');
    return;
  }
  const headers = { ...req.headers, host: `127.0.0.1:${ARGUS_PORT}` };
  delete headers['content-length'];
  const up = await fetch(`${URL_}${req.url}`, { method: req.method, headers, body: req.method === 'POST' ? raw : undefined });
  res.writeHead(up.status, { 'content-type': up.headers.get('content-type') ?? 'application/json' });
  res.end(Buffer.from(await up.arrayBuffer()));
});

/* ------------------------------------------------------------------------------- the scenario */

async function runScenario(s, project, appDb) {
  const dsn = project.dsn;
  const proxyDsn = dsn.replace(`127.0.0.1:${ARGUS_PORT}`, `127.0.0.1:${PROXY_PORT}`);
  const common = { REDIS_PORT: String(REDIS_PORT), APP_DATABASE_URL: `postgres://postgres@127.0.0.1:${PG_PORT}/${appDb}`, WITHIN: matrix.within };
  const spool = path.join(OUT, `spool-${s.id}`);
  let worker;
  let api_;
  const failures = [];
  const cost = {};
  const startWorker = async (via) => {
    worker = start(`${s.id}-worker`, process.execPath, [APP], { ...common, ROLE: 'worker', ARGUS_DSN: via === 'lossy' ? proxyDsn : dsn, ARGUS_HEALTH_MS: '1000', SPOOL_DIR: `${spool}-worker` });
    await until(() => worker.lines.some((l) => l.includes('"ready":true')), 20_000, 'the worker');
  };
  api_ = start(`${s.id}-api`, process.execPath, [APP], { ...common, ROLE: 'api', PORT: String(API_PORT), ARGUS_DSN: dsn, SPOOL_DIR: `${spool}-api` });
  await until(() => api_.lines.some((l) => l.includes('"listening"')), 20_000, 'the API');
  let seq = 0;
  const counts = async () => (await api(project, '/outcomes/order.paid?hours=2')).body?.data?.expectation?.counts;
  try {
    for (const step of s.steps) {
      if (step.do === 'worker') {
        if (step.state === 'down') await stop(worker);
        else await startWorker(step.via);
      } else if (step.do === 'orders') {
        const ids = Array.from({ length: step.n }, () => `ord-${s.id}-${++seq}`);
        const t0 = Date.now();
        const send = async (orderId) => {
          for (let r = 0; r < (step.repeat ?? 1); r++) {
            const res = await fetch(`http://127.0.0.1:${API_PORT}/payment/callback`, {
              method: 'POST',
              body: JSON.stringify({ orderId, amount: (1000 + (seq % 97) * 3.5).toFixed(2), fault: step.fault }),
            });
            if (res.status !== 200) throw new Error(`callback ${orderId}: ${res.status} ${await res.text()}`);
          }
        };
        const width = step.concurrency ?? 1;
        for (let i = 0; i < ids.length; i += width) await Promise.all(ids.slice(i, i + width).map(send));
        cost.send_ms = (cost.send_ms ?? 0) + (Date.now() - t0);
        await fetch(`http://127.0.0.1:${API_PORT}/flush`);
      } else if (step.do === 'wait') {
        const t0 = Date.now();
        await until(
          async () => {
            const c = await counts();
            return c && Object.entries(step.verdicts).every(([k, v]) => c[k] === v);
          },
          (step.timeout ?? 120) * 1000,
          JSON.stringify(step.verdicts),
        ).catch(async (e) => {
          throw new Error(`${e.message} (counts now ${JSON.stringify(await counts())})`);
        });
        cost.last_wait_ms = Date.now() - t0;
      } else if (step.do === 'measure') {
        // The job metrics are written every 10 s: wait until they count every stored signal.
        if (step.phase === 'after') {
          await until(() => { const m = measure(project); return (m.job_metrics['process_event:health']?.jobs ?? 0) >= m.signal_events; }, 60_000, 'the job metrics of every signal');
        }
        cost[step.phase] = measure(project);
      } else if (step.do === 'check') {
        const d = (await api(project, '/outcomes/order.paid?hours=2&limit=100')).body.data.expectation;
        for (const [k, v] of Object.entries(step.verdicts)) if (d.counts[k] !== v) failures.push(`${k}: ${d.counts[k]} (expected ${v})`);
        for (const [kind, n] of Object.entries(step.paths ?? {})) {
          const got = d.unmet_paths.find((p) => p.kind === kind)?.count ?? 0;
          if (got !== n) failures.push(`path ${kind}: ${got} (expected ${n}; ${JSON.stringify(d.unmet_paths)})`);
        }
        if (step.issues !== undefined && d.issues.length !== step.issues) failures.push(`issues: ${d.issues.length} (expected ${step.issues})`);
        if (step.duplicates_at_least !== undefined && d.counts.duplicates < step.duplicates_at_least) failures.push(`duplicates: ${d.counts.duplicates}`);
        if (step.expected !== undefined && d.counts.expected !== step.expected) failures.push(`expected: ${d.counts.expected} (expected ${step.expected})`);
        if (step.mismatched) {
          const wrong = d.recent_failures.filter((f) => f.verdict === 'wrong');
          if (!wrong.length || !wrong.every((f) => f.check?.mismatched?.includes(step.mismatched))) failures.push(`wrong instances do not name ${step.mismatched}`);
        }
        if (step.loss_reason) {
          const unknown = d.recent_failures.filter((f) => f.verdict === 'unknown');
          if (!unknown.length || !unknown.every((f) => (f.loss?.sdk_dropped ?? {})[step.loss_reason] > 0)) failures.push(`unknown instances do not name ${step.loss_reason}: ${JSON.stringify(unknown.map((f) => f.loss))}`);
        }
        if (step.late_after_all !== undefined) {
          const issue = d.issues.find((i) => i.mode === 'unmet');
          const io = issue && (await api(project, `/issues/${issue.issue_id}/outcome`)).body.data;
          if (io?.totals?.late_after_all !== step.late_after_all) failures.push(`late_after_all: ${io?.totals?.late_after_all}`);
        }
        cost.paths = d.unmet_paths;
        cost.counts = d.counts;
        cost.example = d.recent_failures[0] ?? null;
      }
    }
  } catch (e) {
    failures.push(String(e?.message ?? e));
  } finally {
    await stop(api_);
    await stop(worker);
  }
  return { failures, cost };
}

/** Storage and worker time of a project's outcomes, from the database and the job metrics. */
function measure(project) {
  const db = env.ARGUS_DB;
  const pid = project.project_id;
  const one = (sql) => psql(db, sql);
  return {
    at: Date.now(),
    instances: Number(one(`SELECT count(*) FROM outcome_instances WHERE project_id = '${pid}'`)),
    // Heap + index + TOAST of the tables, shared by every project of this database.
    instances_bytes: Number(one(`SELECT pg_total_relation_size('outcome_instances')`)),
    buckets_bytes: Number(one(`SELECT pg_total_relation_size('outcome_buckets')`)),
    signal_events: Number(one(`SELECT count(*) FROM events WHERE project_id = '${pid}' AND name = 'argus.outcome'`)),
    signal_payload_bytes: Number(one(`SELECT COALESCE(sum(pg_column_size(payload)), 0) FROM events WHERE project_id = '${pid}' AND name = 'argus.outcome'`)),
    instance_row_bytes: Number(one(`SELECT COALESCE(sum(pg_column_size(i.*)), 0) FROM outcome_instances i WHERE project_id = '${pid}'`)),
    // Event jobs of this project's health events (outcome signals, and its few sdk.health
    // reports) and the tenant's sweeper runs: completed jobs and the time they ran.
    job_metrics: JSON.parse(
      one(
        `SELECT COALESCE(json_object_agg(kind, json_build_object('jobs', jobs, 'run_ms', run_ms)), '{}') FROM (SELECT kind, sum(completed)::bigint AS jobs, round(sum(run_ms_sum))::bigint AS run_ms FROM job_metrics WHERE (project_id = '${pid}' AND kind = 'process_event:health') OR (tenant_id = '${project.tenant_id}' AND kind = 'sweep_outcomes') GROUP BY kind) m`,
      ),
    ),
  };
}

/* ------------------------------------------------------------------------------------- main */

async function main() {
  for (const port of [ARGUS_PORT, REDIS_PORT, API_PORT, PROXY_PORT]) if (await portOpen(port)) throw new Error(`port ${port} is in use`);
  const db = `argus_outcomes_${RUN}`;
  const appDb = `outcome_shop_${RUN}`;
  env.ARGUS_DB = db;
  psql('postgres', `CREATE DATABASE ${db}`);
  psql('postgres', `CREATE DATABASE ${appDb}`);
  psql(appDb, `CREATE TABLE orders (id text PRIMARY KEY, state text NOT NULL, total numeric); CREATE TABLE payments (order_id text PRIMARY KEY, amount numeric NOT NULL, state text NOT NULL)`);
  const argusEnv = {
    ARGUS_MIGRATE_DATABASE_URL: `postgres://postgres@127.0.0.1:${PG_PORT}/${db}`,
    ARGUS_APP_DB_PASSWORD: 'argus_app_test',
    ARGUS_DATABASE_URL: `postgres://argus_app:argus_app_test@127.0.0.1:${PG_PORT}/${db}`,
    ARGUS_DATA_DIR: path.join(OUT, 'data'),
    ARGUS_URL: URL_,
  };
  Object.assign(env, argusEnv);
  execFileSync(ARGUS, ['migrate', '--set-app-password'], { env, stdio: 'ignore' });
  const scenarios = matrix.scenarios.filter((s) => !only || only.includes(s.id));
  const projects = {};
  for (const s of scenarios) projects[s.id] = JSON.parse(execFileSync(ARGUS, ['bootstrap', '--project', `om-${s.id.replace(/_/g, '-')}`, '--public-url', URL_, '--json'], { env, encoding: 'utf8' }));
  const redis = start('redis', 'redis-server', ['--port', String(REDIS_PORT), '--bind', '127.0.0.1', '--save', '', '--appendonly', 'no']);
  await until(() => portOpen(REDIS_PORT), 5000, 'redis-server');
  const server = start('argus-server', ARGUS, ['server'], { ARGUS_BIND: `127.0.0.1:${ARGUS_PORT}`, ARGUS_INGEST_RATE: '100000', ARGUS_INGEST_BURST: '100000' });
  const worker = start('argus-worker', ARGUS, ['worker', '--no-maintenance'], { ARGUS_OUTCOME_SETTLE_SECS: String(matrix.settle_seconds) });
  await until(async () => (await fetch(`${URL_}/health`).catch(() => null))?.ok, 30_000, 'the Argus server');
  await new Promise((r) => proxy.listen(PROXY_PORT, '127.0.0.1', r));
  const results = [];
  try {
    for (const s of scenarios) {
      log(`== ${s.id}: ${s.title}`);
      const cpu0 = cpuSeconds(worker.pid);
      const t0 = Date.now();
      const { failures, cost } = await runScenario(s, projects[s.id], appDb);
      cost.argus_worker_cpu_s = +(cpuSeconds(worker.pid) - cpu0).toFixed(2);
      cost.wall_s = +((Date.now() - t0) / 1000).toFixed(1);
      if (s.id === 'telemetry_lost') cost.batches_refused_by_lossy_path = refused;
      const r = { scenario: s.id, title: s.title, result: failures.length ? 'FAIL' : 'pass', failures, cost };
      results.push(r);
      log(`   ${r.result}${failures.length ? `: ${failures.join('; ')}` : ''}  ${JSON.stringify(cost.counts ?? {})}`);
    }
  } finally {
    fs.writeFileSync(path.join(OUT, 'results.json'), `${JSON.stringify({ run: RUN, within: matrix.within, settle_seconds: matrix.settle_seconds, results }, null, 2)}\n`);
    proxy.close();
    for (const p of [...procs]) await stop(p);
    await stop(redis);
    await stop(server);
    await stop(worker);
  }
  const burst = results.find((r) => r.scenario === 'burst_1000');
  if (burst?.cost.before && burst.cost.after) {
    const b = burst.cost.before;
    const a = burst.cost.after;
    const n = a.instances - b.instances;
    log(
      `burst: ${n} expectations; instance rows ${((a.instance_row_bytes - b.instance_row_bytes) / n).toFixed(0)} B each, outcome_instances table +${((a.instances_bytes - b.instances_bytes) / n).toFixed(0)} B each, stored signal payload ${((a.signal_payload_bytes - b.signal_payload_bytes) / n).toFixed(0)} B per expectation (2 events); Argus worker CPU ${burst.cost.argus_worker_cpu_s} s for the whole scenario; job metrics ${JSON.stringify(a.job_metrics)}`,
    );
  }
  const failed = results.filter((r) => r.result !== 'pass');
  log(`${results.length - failed.length}/${results.length} scenarios passed; results in ${path.relative(ROOT, OUT)}/results.json`);
  process.exit(failed.length ? 1 : 0);
}

function cpuSeconds(pid) {
  try {
    const t = execFileSync('ps', ['-o', 'time=', '-p', String(pid)], { encoding: 'utf8' }).trim();
    const parts = t.split(':').map(Number);
    return parts.reduce((acc, x) => acc * 60 + x, 0);
  } catch {
    return 0;
  }
}

main().catch(async (e) => {
  console.error(e);
  for (const p of [...procs]) p.kill('SIGKILL');
  process.exit(1);
});

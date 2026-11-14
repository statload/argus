#!/usr/bin/env node
// G10 fault matrix driver: runs scripts/bullmq-matrix/matrix.json against a real redis-server it
// starts itself (and the PostgreSQL in APP_DATABASE_URL for `needs: postgres`).
//
// Per scenario × BullMQ major × variant (baseline without Argus, then each instrumentation mode)
// it runs the application (examples/node-jobs/app.mjs), injects the faults of the scenario's
// steps (SIGKILL / SIGTERM, Redis stop + restart, signals) and records:
//   - what the APPLICATION observed (`APP` lines: job events, attempt counters, listener counts),
//     its exit status and BullMQ's stderr — baseline and Argus runs must agree;
//   - every batch the SDK delivered over HTTP to this driver's recording ingest (one DSN key per
//     run), decoded — the chain in `expect` must be there.
// Waits are conditions (a line on stdout / stderr, a process exit), each with a deadline.
//
// With ARGUS_URL + ARGUS_INGEST_KEY + ARGUS_API_KEY + ARGUS_PROJECT the recording ingest also
// FORWARDS every batch to that Argus server, and after the matrix every error event of every run
// is read back through the API (`GET …/events/{id}`): stored, grouped, and examined with the
// queue attempt and the failing dependency call on its causal path (docs/adr/0016, 0024).
//
// Usage: node scripts/bullmq-matrix/run.mjs [--only id,id] [--bullmq 5,6] [--out dir]
// Env: REDIS_PORT (default 56310), INGEST_PORT (default 56311), APP_DATABASE_URL (optional),
//      MATRIX_WAIT_FACTOR (stretches every deadline).
import { spawn, execFileSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import net from 'node:net';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';

const here = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(here, '../..');
const APP_DIR = path.join(ROOT, 'examples/node-jobs');
const matrix = JSON.parse(fs.readFileSync(path.join(here, 'matrix.json'), 'utf8'));
const argv = process.argv.slice(2);
const arg = (name) => {
  const i = argv.indexOf(name);
  return i >= 0 ? argv[i + 1] : undefined;
};
const only = arg('--only')?.split(',');
const majors = arg('--bullmq')?.split(',') ?? matrix.bullmq;
const OUT = path.resolve(arg('--out') ?? path.join(ROOT, '.dev/bullmq-matrix', new Date().toISOString().replace(/[:.]/g, '-')));
const REDIS_PORT = Number(process.env.REDIS_PORT ?? 56310);
const INGEST_PORT = Number(process.env.INGEST_PORT ?? 56311);
const FACTOR = Number(process.env.MATRIX_WAIT_FACTOR ?? 1);
const PG = process.env.APP_DATABASE_URL;
fs.mkdirSync(OUT, { recursive: true });

const log = (m) => console.log(`${new Date().toISOString().slice(11, 19)} ${m}`);

/* ------------------------------------------------------------------ redis-server, own port */

let redis;
async function portOpen(port) {
  return new Promise((resolve) => {
    const s = net.connect(port, '127.0.0.1', () => (s.destroy(), resolve(true)));
    s.on('error', () => resolve(false));
  });
}
async function until(cond, ms, what) {
  const deadline = Date.now() + ms * FACTOR;
  for (;;) {
    if (await cond()) return;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 25));
  }
}
async function redisStart() {
  if (await portOpen(REDIS_PORT)) throw new Error(`port ${REDIS_PORT} is in use: not starting anyone else's Redis`);
  redis = spawn('redis-server', ['--port', String(REDIS_PORT), '--bind', '127.0.0.1', '--save', '', '--appendonly', 'no'], { stdio: 'ignore' });
  await until(() => portOpen(REDIS_PORT), 5000, 'redis-server');
}
async function redisStop() {
  if (!redis) return;
  const p = redis;
  redis = undefined;
  const exited = new Promise((r) => p.once('exit', r));
  p.kill('SIGKILL');
  await exited;
  await until(async () => !(await portOpen(REDIS_PORT)), 5000, 'redis-server to stop');
}
function redisCli(...args) {
  return execFileSync('redis-cli', ['-p', String(REDIS_PORT), ...args], { encoding: 'utf8' });
}

/* ------------------------------------------------------------------ recording ingest */

const batches = new Map(); // DSN key → decoded batches
const SERVER = process.env.ARGUS_URL ? { url: process.env.ARGUS_URL.replace(/\/$/, ''), ingestKey: process.env.ARGUS_INGEST_KEY, apiKey: process.env.ARGUS_API_KEY, project: process.env.ARGUS_PROJECT } : undefined;
if (SERVER && !(SERVER.ingestKey && SERVER.apiKey && SERVER.project)) throw new Error('ARGUS_URL needs ARGUS_INGEST_KEY, ARGUS_API_KEY and ARGUS_PROJECT');

async function forward(raw, headers) {
  const res = await fetch(`${SERVER.url}/v1/events`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', authorization: `Bearer ${SERVER.ingestKey}`, ...(headers['content-encoding'] ? { 'content-encoding': headers['content-encoding'] } : {}) },
    body: raw,
  });
  return { status: res.status, body: await res.text() };
}

const ingest = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', async () => {
    try {
      const raw = Buffer.concat(chunks);
      const body = req.headers['content-encoding'] === 'gzip' ? zlib.gunzipSync(raw) : raw;
      const batch = JSON.parse(body.toString('utf8'));
      const key = String(req.headers.authorization ?? '').replace(/^Bearer /, '');
      if (!batches.has(key)) batches.set(key, []);
      batches.get(key).push(batch);
      if (SERVER) {
        // The SDK sees the server's real answer (per-event ACK, quota, rejection).
        const up = await forward(raw, req.headers);
        res.writeHead(up.status, { 'content-type': 'application/json' });
        res.end(up.body);
        return;
      }
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ schema_version: 1, batch_id: batch.batch_id, results: batch.events.map((e) => ({ event_id: e.event_id, status: 'accepted' })) }));
    } catch {
      res.writeHead(400).end();
    }
  });
});

/** Reads every error event of the Argus runs back through the API, once the worker examined them. */
async function serverCheck(runs) {
  const api = async (p) => {
    const res = await fetch(`${SERVER.url}/api/v1/projects/${SERVER.project}${p}`, { headers: { authorization: `Bearer ${SERVER.apiKey}` } });
    return { status: res.status, json: res.status === 200 ? await res.json() : undefined };
  };
  const out = [];
  for (const run of runs) {
    const fails = [];
    const errors = run.events.filter((e) => e.kind === 'error' && e.name === 'bullmq.job.attempt_failed');
    const exhausted = run.events.find((e) => e.name === 'bullmq.job.retries_exhausted');
    for (const e of errors) {
      let got;
      // Grouping is immediate; the dependency examination runs some seconds after it.
      const deadline = Date.now() + 120_000 * FACTOR;
      for (;;) {
        got = await api(`/events/${e.event_id}`);
        const status = got.json?.data?.dependencies?.status;
        if (got.status === 200 && status && status !== 'not_examined') break;
        if (Date.now() > deadline) break;
        await new Promise((r) => setTimeout(r, 1000));
      }
      const d = got.json?.data;
      if (got.status !== 200 || !d) {
        fails.push(`event ${e.event_id} not readable (${got.status})`);
        continue;
      }
      if (!d.issue_id && !d.issue?.id) fails.push(`event ${e.event_id} not grouped into an issue`);
      const deps = d.dependencies ?? {};
      if (deps.status === 'not_examined' || !deps.status) {
        fails.push(`event ${e.event_id} not examined within the deadline`);
        continue;
      }
      const ja = deps.job_attempt ?? {};
      const a = e.attributes ?? {};
      if (ja.attempt !== a.attempt) fails.push(`stored attempt ${ja.attempt} ≠ ${a.attempt}`);
      const final = exhausted && exhausted.attributes?.capture_id === e.exception?.capture_id;
      const want = final ? 'exhausted' : a.attempt < (a.max_attempts ?? 1) ? 'will_retry' : 'exhausted';
      if (ja.outcome !== want) fails.push(`attempt ${a.attempt}: outcome ${ja.outcome} ≠ ${want}`);
      const dep = run.scenario.expect.dependency;
      if (dep) {
        const call = (deps.on_causal_path ?? []).find((c) => c.system === dep.system && c.failed);
        if (!call) fails.push(`attempt ${a.attempt}: no failed ${dep.system} call on the causal path (status ${deps.status})`);
        // The server names the class: `57014 query_canceled`, `wrongtype`.
        else if (!String(call.error_class ?? '').toLowerCase().startsWith(dep.error_code.toLowerCase())) fails.push(`error class ${call.error_class}`);
      }
      if (JSON.stringify(got.json).includes('needle')) fails.push('a needle value is stored');
    }
    out.push({ scenario: run.scenario.id, bullmq: run.major, mode: run.mode, result: fails.length ? 'FAIL' : 'pass', detail: fails.join('; '), checked_errors: errors.length });
  }
  return out;
}

/* ------------------------------------------------------------------ application processes */

class AppProc {
  constructor(role, env) {
    this.role = role;
    this.facts = [];
    this.stderr = '';
    this.exit = undefined;
    this.child = spawn(process.execPath, ['app.mjs'], { cwd: APP_DIR, env: { PATH: process.env.PATH, ROLE: role, ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
    let buf = '';
    this.child.stdout.on('data', (d) => {
      buf += d;
      let i;
      while ((i = buf.indexOf('\n')) >= 0) {
        const line = buf.slice(0, i);
        buf = buf.slice(i + 1);
        if (line.startsWith('APP ')) this.facts.push(JSON.parse(line.slice(4)));
      }
    });
    this.child.stderr.on('data', (d) => (this.stderr += d));
    this.exited = new Promise((resolve) => this.child.once('exit', (status, signal) => resolve((this.exit = { status, signal }))));
  }
  has(key) {
    return this.facts.some((f) => f[key] !== undefined || f.event === key);
  }
}

async function runSteps(scenario, env) {
  const procs = new Map();
  const timeout = 20_000;
  for (const step of scenario.steps) {
    if (step.run) {
      const name = step.as ?? step.run;
      const p = new AppProc(step.run, { ...env, ...scenario.env, ...step.env });
      procs.set(name, p);
      await until(() => p.has(step.until) || p.exit !== undefined, timeout, `${name}: ${step.until}`);
      if (!p.has(step.until)) throw new Error(`${name} exited before ${step.until}: ${p.stderr.slice(-600)}`);
    } else if (step.await) {
      const p = procs.get(step.await);
      if (step.until) await until(() => p.has(step.until) || p.exit !== undefined, timeout, `${step.await}: ${step.until}`);
      if (step.stderr) await until(() => p.stderr.includes(step.stderr), timeout, `${step.await} stderr: ${step.stderr}`);
      if (step.exit) await Promise.race([p.exited, until(() => false, timeout, `${step.await} to exit`)]);
    } else if (step.kill) {
      const p = procs.get(step.kill);
      p.child.kill(step.signal);
      await p.exited;
    } else if (step.signal) {
      const p = procs.get(step.signal);
      if (step.retry_until) {
        // e.g. SIGUSR2 → "add a job" while Redis comes back: repeat until the application saw it through.
        let last = 0;
        await until(() => {
          if (p.has(step.retry_until) || p.exit) return true;
          if (Date.now() - last > 500) {
            last = Date.now();
            p.child.kill(step.sig);
          }
          return false;
        }, timeout, `${step.signal}: ${step.retry_until}`);
      } else {
        p.child.kill(step.sig);
      }
    } else if (step.server_monitor) {
      // The monitor of the scheduled job, as the server evaluates it (every 30 s).
      if (env.ARGUS_OFF === '1') continue;
      const slug = `${env.QUEUE}-${step.server_monitor}`.toLowerCase();
      const seen = [];
      await until(async () => {
        const res = await fetch(`${SERVER.url}/api/v1/projects/${SERVER.project}/monitors`, { headers: { authorization: `Bearer ${SERVER.apiKey}` } });
        const m = res.status === 200 ? ((await res.json()).data ?? []).find((x) => x.slug === slug) : undefined;
        if (m && seen.at(-1) !== m.state) seen.push(m.state);
        return m?.state === step.state;
      }, 120_000, `monitor ${slug} to be ${step.state} (seen: ${seen.join(' → ')})`);
      monitorLog.push({ slug, want: step.state, seen });
    } else if (step.redis === 'stop') {
      await redisStop();
    } else if (step.redis === 'start') {
      await redisStart();
    }
  }
  // Every process ends by itself (or was killed); give it the deadline.
  for (const [name, p] of procs) await Promise.race([p.exited, until(() => false, timeout, `${name} to exit`)]);
  return procs;
}

/* ------------------------------------------------------------------ checks */

const attrs = (e) => e.attributes ?? {};
const isAttempt = (e) => e.kind === 'span' && e.span?.kind === 'consumer' && /^bullmq\./.test(e.name ?? '');

/** What the application observed, in a form that does not depend on timing. */
function appView(procs, mode) {
  const out = {};
  for (const [name, p] of procs) {
    // The first error code of an outage depends on when the socket noticed (ECONNRESET / ECONNREFUSED).
    const facts = p.facts.filter((f) => f.flushed === undefined).map(({ role: _r, ...f }) => (f.app_error_listener ? { app_error_listener: true } : f));
    if (mode === 'set') out[name] = [...new Set(facts.map((f) => JSON.stringify(f)))].sort();
    else if (mode === 'count') out[name] = { completed: facts.filter((f) => f.event === 'completed').length >= 3, failed: facts.filter((f) => f.event === 'failed').length, listeners: facts.find((f) => f.listeners)?.listeners };
    else out[name] = facts;
    out[`${name}.exit`] = p.exit;
  }
  return out;
}

function check(scenario, events, procs, baseline) {
  const x = scenario.expect;
  const fails = [];
  const ok = (cond, msg) => {
    if (!cond) fails.push(msg);
  };
  const errors = events.filter((e) => e.kind === 'error');
  const attempts = events.filter(isAttempt);
  // The application's behaviour is the baseline's.
  const mode = x.app_compare ?? 'exact';
  const a = JSON.stringify(appView(procs, mode));
  const b = JSON.stringify(appView(baseline, mode));
  ok(a === b, `application behaviour differs from the run without Argus:\n  with:    ${a}\n  without: ${b}`);
  if (x.stderr_same) {
    for (const [name, p] of procs) ok(p.stderr.includes(x.stderr_same) === baseline.get(name).stderr.includes(x.stderr_same), `${name}: stderr "${x.stderr_same}" present ${p.stderr.includes(x.stderr_same)} vs baseline ${baseline.get(name).stderr.includes(x.stderr_same)}`);
  }
  if (x.errors) {
    const got = errors.map((e) => [e.name, attrs(e).attempt]);
    ok(JSON.stringify(got) === JSON.stringify(x.errors), `errors ${JSON.stringify(got)} ≠ ${JSON.stringify(x.errors)}`);
    // each failure is recorded inside its attempt span
    // (a failure BullMQ decides outside the processor, like the stall limit, has no attempt span)
    if (!x.outside_boundary) for (const e of errors.filter((e) => e.name === 'bullmq.job.attempt_failed')) ok(attempts.some((s) => s.span_id === e.span_id && attrs(s).attempt === attrs(e).attempt), `error of attempt ${attrs(e).attempt} is not inside its attempt span`);
  }
  if (x.attempt_spans) {
    const got = attempts.sort((p, q) => (attrs(p).attempt ?? 0) - (attrs(q).attempt ?? 0)).map((s) => s.span.status);
    ok(JSON.stringify(got) === JSON.stringify(x.attempt_spans), `attempt spans ${JSON.stringify(got)} ≠ ${JSON.stringify(x.attempt_spans)}`);
    ok(new Set(attempts.map((s) => s.span_id)).size === attempts.length, 'attempt span ids are not distinct');
  }
  const bull = events.filter((e) => attrs(e).execution_id);
  if (x.same_execution) {
    const ids = new Set(bull.map((e) => attrs(e).execution_id));
    ok(ids.size === 1, `execution ids: ${[...ids].join(', ')}`);
    ok([...ids].every((id) => /^ex1[a-p]{32}$/.test(id)), 'execution id format');
    const jobIds = new Set(bull.map((e) => attrs(e).job_id));
    if (x.job_id) ok(jobIds.size === 1 && jobIds.has(x.job_id), `job ids: ${[...jobIds].join(', ')}`);
  }
  if (x.linked_to_request) {
    // The job was queued inside this request span: every attempt continues its trace.
    const req = events.find((e) => e.kind === 'span' && e.span?.kind === 'server' && e.name === x.linked_to_request);
    ok(req, `no request span "${x.linked_to_request}"`);
    ok(req && attempts.length > 0 && attempts.every((s) => s.trace_id === req.trace_id && s.parent_span_id === req.span_id), `attempt spans are not linked to the request that queued the job: ${JSON.stringify(attempts.map((s) => s.parent_span_id ?? null))}`);
  }
  for (const [name, n] of Object.entries(x.domain ?? {})) {
    const got = events.filter((e) => e.name === name).length;
    ok(got === n, `${name}: ${got} ≠ ${n}`);
  }
  if (x.exhausted) {
    const ex = events.find((e) => e.name === 'bullmq.job.retries_exhausted');
    ok(ex && attrs(ex).attempt === x.exhausted.attempt && attrs(ex).final_state_source === x.exhausted.final_state_source, `retries_exhausted ${JSON.stringify(ex && attrs(ex))}`);
    const err = errors[x.exhausted.capture_of_error - 1];
    ok(ex && err && attrs(ex).capture_id === err.exception?.capture_id, 'retries_exhausted does not name the capture of the last attempt');
    if (x.exhausted.backoff_type) ok(ex && attrs(ex).backoff_type === x.exhausted.backoff_type, 'backoff type missing');
  }
  if (x.stalled_attempt) {
    const s = attempts.find((e) => attrs(e).stalled_count !== undefined);
    ok(s && attrs(s).attempt === x.stalled_attempt.attempt && attrs(s).stalled_count === x.stalled_attempt.stalled_count, `stalled attempt ${JSON.stringify(s && attrs(s))}`);
    const st = events.find((e) => e.name === 'bullmq.job.stalled');
    ok(st && attrs(st).job_id === 'job-stalled', 'stalled signal does not name the job');
  }
  if (x.worker_errors) {
    const n = errors.filter((e) => e.name === 'bullmq.worker.error').length;
    ok(n >= x.worker_errors.min && n <= x.worker_errors.max, `bullmq.worker.error: ${n} (one per distinct message and minute: ECONNRESET, then ECONNREFUSED)`);
    ok(errors.filter((e) => e.name === 'bullmq.worker.error').every((e) => e.exception?.handled === true && attrs(e).infrastructure === true), 'worker error not marked infrastructure');
  }
  if (x.checkins) {
    const c = events.filter((e) => e.name === 'argus.monitor.checkin').map((e) => attrs(e));
    const runs = new Map();
    for (const ci of c) {
      if (!runs.has(ci.check_in_id)) runs.set(ci.check_in_id, []);
      runs.get(ci.check_in_id).push(ci.status);
    }
    const complete = [...runs.values()].filter((s) => s[0] === 'in_progress' && s.includes('ok'));
    ok(complete.length >= x.checkins.runs, `complete monitored runs: ${complete.length} (${JSON.stringify([...runs.values()])})`);
    if (x.checkins.every_seconds) ok(c.every((ci) => ci.schedule?.every_seconds === x.checkins.every_seconds), 'schedule every_seconds');
    // overlap: a run started before an earlier one ended
    let open = 0;
    let overlapped = false;
    for (const ci of c) {
      if (ci.status === 'in_progress') open++;
      else open--;
      if (open > 1) overlapped = true;
    }
    ok(overlapped === x.checkins.overlap, `overlapping runs: ${overlapped}`);
  }
  if (x.dependency) {
    const d = x.dependency;
    const deps = events.filter((e) => attrs(e)['db.system'] === d.system && e.outcome !== 'ok');
    ok(deps.length > 0, `no failed ${d.system} call`);
    for (const dep of deps) {
      ok(dep.error_code === d.error_code && dep.outcome === d.outcome, `${d.system} call ${dep.error_code}/${dep.outcome}`);
      const parent = attempts.find((s) => s.span_id === dep.parent_span_id);
      ok(parent && parent.trace_id === dep.trace_id, `${d.system} call is not a child of an attempt span`);
      const err = errors.find((e) => e.span_id === dep.parent_span_id);
      ok(err, 'no error captured in the attempt that the failing call belongs to');
    }
    if (d.per_attempt) ok(new Set(deps.map((x2) => x2.parent_span_id)).size === deps.length, 'one failing call per attempt');
  }
  if (x.exit) {
    for (const [name, want] of Object.entries(x.exit)) {
      const got = procs.get(name)?.exit ?? {};
      for (const [k, v] of Object.entries(want)) ok(got[k] === v, `${name} exit ${k}: ${got[k]} ≠ ${v}`);
    }
  }
  const json = JSON.stringify(events);
  for (const needle of x.absent ?? []) ok(!json.includes(needle), `"${needle}" was sent`);
  ok(!/needle/.test(json), 'a needle value was sent');
  const report = x.report_attempts ? attempts.map((s) => ({ attempt: attrs(s).attempt, status: s.span.status, execution: attrs(s).execution_id })) : undefined;
  return { fails, report };
}

/* ------------------------------------------------------------------ run */

const results = [];
const serverRuns = [];
const monitorLog = [];
await redisStart();
await new Promise((r) => ingest.listen(INGEST_PORT, '127.0.0.1', r));
let n = 0;
try {
  for (const scenario of matrix.scenarios) {
    if (only && !only.includes(scenario.id)) continue;
    for (const major of majors) {
      if (scenario.bullmq && !scenario.bullmq.includes(major)) continue;
      if (scenario.needs === 'postgres' && !PG) {
        results.push({ scenario: scenario.id, bullmq: major, mode: '-', result: 'not run', detail: 'APP_DATABASE_URL not set' });
        continue;
      }
      if (scenario.needs === 'server' && !SERVER) {
        results.push({ scenario: scenario.id, bullmq: major, mode: '-', result: 'not run', detail: 'needs a server (ARGUS_URL)' });
        continue;
      }
      const runOnce = async (variant) => {
        redisCli('FLUSHALL');
        const key = `pk_matrix_${++n}`;
        const env = {
          SCENARIO: scenario.app ?? scenario.id,
          BULLMQ: major,
          MODE: variant,
          REDIS_PORT: String(REDIS_PORT),
          QUEUE: `q-${scenario.id}-${n}`,
          ARGUS_DSN: `http://${key}@127.0.0.1:${INGEST_PORT}`,
          ...(variant === 'off' ? { ARGUS_OFF: '1' } : {}),
          ...(PG ? { APP_DATABASE_URL: PG } : {}),
        };
        const procs = await runSteps(scenario, env);
        if (!redis) await redisStart();
        const events = (batches.get(key) ?? []).flatMap((bt) => bt.events.map((e) => ({ ...bt.defaults, ...e })));
        fs.writeFileSync(path.join(OUT, `${scenario.id}.bullmq${major}.${variant}.json`), JSON.stringify({ app: Object.fromEntries([...procs].map(([k, p]) => [k, { facts: p.facts, exit: p.exit, stderr: p.stderr.slice(-4000) }])), events }, null, 1));
        return { procs, events };
      };
      let baseline;
      try {
        baseline = (await runOnce('off')).procs;
      } catch (err) {
        results.push({ scenario: scenario.id, bullmq: major, mode: 'off', result: 'error', detail: String(err.message ?? err) });
        continue;
      }
      for (const mode of scenario.modes) {
        try {
          const { procs, events } = await runOnce(mode);
          const { fails, report } = check(scenario, events, procs, baseline);
          if (SERVER) serverRuns.push({ scenario, major, mode, events });
          results.push({ scenario: scenario.id, bullmq: major, mode, result: fails.length ? 'FAIL' : 'pass', detail: fails.join('; '), report, events: events.length });
        } catch (err) {
          results.push({ scenario: scenario.id, bullmq: major, mode, result: 'error', detail: String(err.message ?? err) });
        }
        const r = results.at(-1);
        log(`${r.result.padEnd(7)} ${scenario.id} bullmq ${major} ${mode}${r.detail ? ` — ${r.detail}` : ''}${r.report ? ` ${JSON.stringify(r.report)}` : ''}`);
      }
    }
  }
} finally {
  await redisStop();
}
let server;
if (SERVER) {
  log(`reading ${serverRuns.length} runs back from ${SERVER.url}`);
  server = await serverCheck(serverRuns);
  for (const r of server) log(`server ${r.result.padEnd(5)} ${r.scenario} bullmq ${r.bullmq} ${r.mode} (${r.checked_errors} errors)${r.detail ? ` — ${r.detail}` : ''}`);
}
ingest.close();
const versions = Object.fromEntries(['bullmq', 'bullmq6', 'ioredis', 'postgres', 'drizzle-orm'].map((p) => [p, JSON.parse(fs.readFileSync(path.join(APP_DIR, 'node_modules', p, 'package.json'), 'utf8')).version]));
const redisVersion = execFileSync('redis-server', ['--version'], { encoding: 'utf8' }).match(/v=(\S+)/)?.[1];
fs.writeFileSync(path.join(OUT, 'result.json'), JSON.stringify({ at: new Date().toISOString(), node: process.version, redis: redisVersion, versions, results, server, monitors: monitorLog }, null, 1));
const passed = results.filter((r) => r.result === 'pass').length;
console.log(`\n${passed}/${results.length} pass, ${results.filter((r) => r.result === 'not run').length} not run · node ${process.version} · redis ${redisVersion} · ${JSON.stringify(versions)}\nresults: ${OUT}`);
if (server) console.log(`server: ${server.filter((r) => r.result === 'pass').length}/${server.length} pass`);
process.exit(results.every((r) => r.result === 'pass' || r.result === 'not run') && (server ?? []).every((r) => r.result === 'pass') ? 0 : 1);

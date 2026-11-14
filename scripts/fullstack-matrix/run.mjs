#!/usr/bin/env node
// Full-stack matrix driver: scripts/fullstack-matrix/matrix.json on a PHYSICAL Android phone.
//
// Phone (examples/rn-expo Release build, @getargus/react-native, real @trpc/client) → tRPC backend
// (backend.mjs, @getargus/node) → PostgreSQL / Redis / partner HTTP → BullMQ workers (jobs.mjs).
// One invocation = one run in a fresh Argus project. Per scenario: the steps (app launches by
// intent — no screen taps —, host faults), then everything read back from Argus (API + database)
// and checked against the scenario's `expect`. Results: <out>/run-<n>.json + .md.
//
//   node scripts/fullstack-matrix/run.mjs --run 1 [--only a,b] [--out dir] [--apk path] [--no-install] [--keep-artifacts]
//
// Env: ARGUS_URL (local Argus), ARGUS_BIN, ARGUS_ADMIN_DATABASE_URL (owner role: bootstrap and the
// read-back queries), APP_DATABASE_URL (the backend's own database), ANDROID_SERIAL (required: the
// phone; never guessed), LAN_HOST (this machine's address on the phone's Wi-Fi: the airplane-mode
// scenarios need the phone's real network path, `adb reverse` goes over USB).
import { execFile, execFileSync, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import zlib from 'node:zlib';
import { IngestProxy, Phone, Proc, faultServer, lanGate, log, partnerStub, redisServer, sleep, startRedis, stopRedis, until } from './infra.mjs';
import { SECRETS } from './lib.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(here, '../..');
const APP = path.join(ROOT, 'examples/rn-expo');
const matrix = JSON.parse(fs.readFileSync(path.join(here, 'matrix.json'), 'utf8'));
const argv = process.argv.slice(2);
const arg = (n, d) => (argv.includes(n) ? argv[argv.indexOf(n) + 1] : d);
const RUN = Number(arg('--run', '1'));
const only = arg('--only')?.split(',');
const OUT = path.resolve(arg('--out', path.join(ROOT, '.dev/fullstack-matrix')));
const APK = arg('--apk', path.join(APP, 'android/app/build/outputs/apk/release/app-release.apk'));
const PSQL = process.env.PSQL ?? '/opt/homebrew/opt/postgresql@18/bin/psql';
const ARGUS = process.env.ARGUS_URL.replace(/\/$/, '');
const ARGUS_PORT = Number(new URL(ARGUS).port);
const BIN = process.env.ARGUS_BIN ?? path.join(ROOT, 'target/debug/argus');
const ADMIN_DB = process.env.ARGUS_ADMIN_DATABASE_URL;
const SERIAL = process.env.ANDROID_SERIAL;
const LAN = process.env.LAN_HOST;
if (!SERIAL || !ADMIN_DB || !process.env.APP_DATABASE_URL) throw new Error('ANDROID_SERIAL, ARGUS_ADMIN_DATABASE_URL and APP_DATABASE_URL are required');
const P = { ingest: 56603, backend: 56610, partner: 56615, fault: 56616, dead: 56619, qredis: 56620, credis: 56621, lanIngest: 56630, lanApi: 56631 };
fs.mkdirSync(OUT, { recursive: true });
const LOGS = path.join(OUT, `run-${RUN}-logs`);
fs.mkdirSync(LOGS, { recursive: true });
const runStarted = path.join(LOGS, '.started');
fs.writeFileSync(runStarted, '');

/* ------------------------------------------------------------------ Argus access */

function sql(query) {
  const out = execFileSync(PSQL, [ADMIN_DB, '-At', '-v', 'ON_ERROR_STOP=1', '-c', `SELECT COALESCE(json_agg(t), '[]') FROM (${query}) t`], { encoding: 'utf8', maxBuffer: 256 << 20 });
  return JSON.parse(out.trim() || '[]');
}
const lit = (s) => `'${String(s).replace(/'/g, "''")}'`;
let project;
async function api(p, opts = {}) {
  const res = await fetch(`${ARGUS}/api/v1/projects/${project.project}${p}`, { headers: { authorization: `Bearer ${project.read_key}` }, ...opts });
  const text = await res.text();
  apiLog.push({ path: p, status: res.status, body: text });
  if (!res.ok) throw new Error(`GET ${p} → ${res.status} ${text.slice(0, 200)}`);
  return JSON.parse(text);
}
const apiLog = [];
const iso = (t) => new Date(t).toISOString();
async function settle(ms = 90_000) {
  await until(() => sql(`SELECT count(*)::int AS n FROM jobs WHERE project_id = ${lit(project.project_id)} AND state IN ('queued','running') AND kind = 'process_event'`)[0].n === 0, ms, 'the worker to settle').catch(() => log('  (worker did not settle in time)'));
}

/* ------------------------------------------------------------------ infrastructure */

const phone = new Phone(SERIAL);
const qredis = redisServer(P.qredis, LOGS);
const credis = redisServer(P.credis, LOGS);
const ingest = new IngestProxy(P.ingest, ARGUS_PORT);
let backend;
let workers = {};
const servers = [];

function dsnFor(host, port, key = project.ingest_key) {
  return `http://${key}@${host}:${port}`;
}
function backendEnv() {
  return {
    ARGUS_DSN: dsnFor('127.0.0.1', P.ingest),
    ARGUS_ENVIRONMENT: 'fs-backend',
    APP_DATABASE_URL: process.env.APP_DATABASE_URL,
    QUEUE_REDIS_PORT: String(P.qredis),
    CACHE_REDIS_PORT: String(P.credis),
    PARTNER_URL: `http://127.0.0.1:${P.partner}`,
    NODE_ENV: 'production',
    SPOOL_DIR: path.join(LOGS, 'backend-spool'),
  };
}
async function startBackend() {
  backend = new Proc('backend', process.execPath, [path.join(here, 'backend.mjs')], { env: { ...backendEnv(), PORT: String(P.backend) }, logFile: path.join(LOGS, 'backend.log') }).start();
  await until(() => backend.lines.some((l) => l.line.includes('BACKEND listening')), 30_000, 'backend');
}
async function startWorker(name) {
  const w = new Proc(`worker-${name}`, process.execPath, [path.join(here, 'jobs.mjs')], {
    env: { ...backendEnv(), WORKER: name, ...(name === 'a' ? { SCHEDULE_EVERY_MS: '30000' } : {}) },
    logFile: path.join(LOGS, `worker-${name}.log`),
  }).start();
  workers[name] = w;
  await w.waitLine(/"ready":true/, 30_000);
}
const allWorkerFacts = () => Object.values(workerHistory).flatMap((w) => w.facts());
const workerHistory = {};
async function workersStart() {
  for (const n of ['a', 'b']) {
    await startWorker(n);
    workerHistory[`${n}-${Date.now()}`] = workers[n];
  }
}
async function workersStop() {
  for (const w of Object.values(workers)) await w.stop('SIGTERM');
  workers = {};
}

async function setup() {
  const name = `fs-run${RUN}-${Math.floor(Date.now() / 1000)}`;
  project = JSON.parse(execFileSync(BIN, ['bootstrap', '--project', name, '--public-url', `http://127.0.0.1:${P.ingest}`, '--json'], { encoding: 'utf8', env: { ...process.env, ARGUS_DATABASE_URL: ADMIN_DB } }));
  project.project = name;
  log(`project ${name}`);
  // Keys of this local test project, for follow-up reads (triage): kept under .dev, never in evidence.
  fs.writeFileSync(path.join(LOGS, 'project-keys.json'), JSON.stringify(project), { mode: 0o600 });
  // The build's own symbols, uploaded again into this run's project (the APK is the same build).
  if (!argv.includes('--no-symbols')) {
    const up = spawnSync('npx', ['argus-build', 'retry-upload', '--platform', 'android'], { cwd: APP, encoding: 'utf8', env: { ...process.env, ARGUS_UPLOAD_KEY: project.upload_key, ARGUS_URL: ARGUS } });
    fs.writeFileSync(path.join(LOGS, 'symbol-upload.log'), `${up.stdout}\n${up.stderr}`);
    if (up.status !== 0) throw new Error(`symbol upload failed: ${up.stderr.slice(-400)}`);
    log(`  symbols: ${(up.stdout + up.stderr).split('\n').filter((l) => /artifact set|uploaded:/.test(l)).slice(-1)[0] ?? 'uploaded'}`);
  }
  await startRedis(qredis, P.qredis);
  await startRedis(credis, P.credis);
  await ingest.start();
  servers.push(await partnerStub(P.partner), await faultServer(P.fault));
  if (LAN) servers.push(await lanGate(LAN, P.lanIngest, P.ingest), await lanGate(LAN, P.lanApi, P.backend));
  await startBackend();
  await workersStart();
  for (const port of [P.ingest, P.backend, P.fault, P.dead]) phone.reverse(port);
  if (!argv.includes('--no-install')) {
    // A phone asks Play Protect about every unknown APK: answered "Don't send" for this app only.
    const pp = new Proc('play-protect', 'python3', [path.join(ROOT, 'scripts/android-play-protect.py'), SERIAL, '--seconds', '240'], { logFile: path.join(LOGS, 'play-protect.log') }).start();
    log(`  install: ${phone.install(APK).trim().split('\n').pop()}`);
    await pp.stop('SIGTERM');
  }
}

async function teardown() {
  phone.stop();
  try {
    if (phone.airplaneState()) phone.airplane(false);
  } catch {
    /* the phone is gone */
  }
  await workersStop();
  await backend?.stop('SIGTERM');
  await ingest.close();
  for (const s of servers) s.close();
  await qredis.stop('SIGKILL');
  await credis.stop('SIGKILL');
  // The run's symbol upload (≈ 0.7 GB for this example: unstripped native libraries of four ABIs)
  // is no longer read once the checks are done. Only for a local server whose data directory is
  // under this checkout's .dev; the database rows stay (a throwaway installation). --keep-artifacts keeps them.
  const dataDir = process.env.ARGUS_DATA_DIR;
  if (project && dataDir && path.resolve(dataDir).startsWith(path.join(ROOT, '.dev')) && !argv.includes('--keep-artifacts')) {
    const dir = path.join(dataDir, 'blobs', project.tenant_id, project.project_id);
    if (fs.existsSync(dir)) {
      fs.rmSync(dir, { recursive: true, force: true });
      log(`  removed this run's uploaded artifacts (${dir})`);
    }
  }
}

/* ------------------------------------------------------------------ steps */

function placeholder(v) {
  const map = {
    api: `http://127.0.0.1:${P.backend}`,
    api_lan: `http://${LAN}:${P.lanApi}`,
    dead: `http://127.0.0.1:${P.dead}`,
    nxdomain: 'http://fs-matrix-no-such-host.invalid',
    fault_hang: `http://127.0.0.1:${P.fault}/hang`,
    fault_reset: `http://127.0.0.1:${P.fault}/reset`,
    fault_502: `http://127.0.0.1:${P.fault}/html502`,
    dsn_lan: dsnFor(LAN, P.lanIngest),
    // Well-formed, but no project has it (as when an app ships the key of a deleted project).
    dsn_badkey: dsnFor('127.0.0.1', P.ingest, `${project.ingest_key.slice(0, -6)}${project.ingest_key.endsWith('000000') ? '111111' : '000000'}`),
  };
  return map[v] ?? v;
}

let launchN = 0;
function configString(sc, cfg) {
  const c = { env: `fs-${sc.id}`, dsn: dsnFor('127.0.0.1', P.ingest), api: `http://127.0.0.1:${P.backend}`, tag: `r${RUN}-${sc.id}-${++launchN}`, user: 'user-fs-1', ...cfg };
  for (const k of Object.keys(c)) c[k] = placeholder(c[k]);
  return Object.entries(c)
    .map(([k, v]) => `${k}=${v}`)
    .join(',');
}

async function waitDone(id, ms) {
  return until(() => phone.facts().find((f) => f.scenario === id && f.done), ms, `app scenario ${id} to finish`).catch((e) => {
    log(`  ${e.message}`);
    return undefined;
  });
}

async function step(st, sc, marks) {
  if (st.airplane !== undefined) {
    phone.airplane(st.airplane);
    marks.network.push({ t: Date.now(), airplane: st.airplane });
    const wifiUp = () => /inet \d/.test(phone.shell('ip -4 addr show wlan0 2>/dev/null || true'));
    if (st.airplane) {
      // A phone may keep Wi-Fi on in airplane mode (a remembered user choice): then Wi-Fi goes too.
      const dropped = await until(() => !wifiUp(), 12_000, 'Wi-Fi to drop').catch(() => false);
      if (!dropped) {
        log('  Wi-Fi stayed on in airplane mode: turning Wi-Fi off as well');
        marks.wifiForcedOff = true;
        phone.wifi(false);
        await until(() => !wifiUp(), 20_000, 'Wi-Fi to drop');
      }
    } else if (marks.wifiForcedOff) {
      phone.wifi(true);
    }
  }
  if (st.wait_wifi) await phone.waitWifi(90_000);
  if (st.stop) {
    phone.stop();
    log('  app stopped');
  }
  if (st.sleep) {
    log(`  sleep ${st.sleep} s`);
    await sleep(st.sleep * 1000);
  }
  if (st.cache_redis === 'stop') await stopRedis(credis, P.credis);
  if (st.cache_redis === 'start') await startRedis(credis, P.credis);
  if (st.ingest) {
    await ingest.setMode(st.ingest);
    marks.ingest.push({ t: Date.now(), mode: st.ingest });
  }
  if (st.workers === 'stop') await workersStop();
  if (st.workers === 'start' || (st.workers === 'restart' && !Object.keys(workers).length)) await workersStart();
  if (st.workers === 'restart') {
    await workersStop();
    await workersStart();
  }
  if (st.kill_worker_running) {
    const kind = st.kill_worker_running;
    const w = await until(
      () => Object.values(workers).find((x) => x.facts(marks.t0).some((f) => f.event === 'start' && f.name === kind)),
      30_000,
      `a worker to start the ${kind} job`,
    );
    await sleep(1500);
    log(`  SIGKILL worker ${w.name} (pid ${w.pid}) mid-job`);
    w.child.kill('SIGKILL');
    await w.exited;
    marks.killed = w.name;
  }
  if (st.await_job) {
    await until(() => allWorkerFacts().some((f) => f.t >= marks.t0 && String(f.id ?? '').startsWith(st.await_job) && (f.event === 'completed' || f.event === 'failed')), (st.timeout ?? 60) * 1000, `job ${st.await_job} to finish`).catch((e) => log(`  ${e.message}`));
  }
  if (st.await_monitor) {
    const seen = (marks.monitor ??= []);
    await until(async () => {
      const ms = (await api('/monitors')).data ?? [];
      const m = ms.find((x) => x.slug === st.await_monitor);
      if (m && seen.at(-1) !== m.state) seen.push(m.state);
      return m?.state === st.state;
    }, (st.timeout ?? 120) * 1000, `monitor ${st.await_monitor} to be ${st.state}`).catch((e) => log(`  ${e.message} (seen ${seen.join(' → ')})`));
  }
  if (st.backend_flush) await fetch(`http://127.0.0.1:${P.backend}/__flush`).then((r) => r.text());
  if (st.doctor) marks.doctor.push({ state: st.doctor, ...(await doctor(sc, st.doctor)) });
  if (st.launch) {
    phone.stop();
    await sleep(800);
    const cfg = { ...(sc.cfg ?? {}), ...(st.cfg ?? {}) };
    const conf = configString(sc, cfg);
    log(`  launch ${st.launch}${st.cfg ? ` ${JSON.stringify(st.cfg)}` : ''}`);
    // Each launch reads its own device log: the facts of earlier launches are kept first.
    marks.facts.push(...phone.facts());
    phone.clearLog();
    const t = Date.now();
    phone.launch(st.launch, conf);
    marks.launches.push({ t, launch: st.launch, mark: st.mark });
    if (st.wait === 'done') {
      const done = await waitDone(st.launch.replace(/^fs\./, ''), (st.timeout ?? 45) * 1000);
      if (!done) marks.harness.push(`launch ${st.launch} did not finish`);
      await sleep(1500); // the scenario's own flush + health line after `done`
    } else {
      await sleep((st.wait ?? 10) * 1000);
    }
    marks.launches.at(-1).end = Date.now();
  }
}

/* ------------------------------------------------------------------ doctor / diagnosis */

/** Async: the doctor probes the ingest proxy that runs in THIS process, so the loop must stay free. */
function run(cmd, args, opts) {
  return new Promise((resolve) => {
    execFile(cmd, args, { encoding: 'utf8', maxBuffer: 64 << 20, ...opts }, (err, stdout, stderr) => resolve({ status: err ? (err.code ?? 1) : 0, stdout, stderr }));
  });
}

async function doctor(sc, state) {
  // The SDK's own diagnosis from the running app (getDiagnostics → ARGUS_DIAGNOSTICS in the log).
  phone.stop();
  phone.clearLog();
  const cfg = state === 'broken_key' ? { dsn: 'dsn_badkey' } : {};
  phone.launch('fs.diagnostics', configString(sc, cfg));
  let diag;
  await until(() => {
    const out = phone.adb(['logcat', '-d', '-s', 'ReactNativeJS:V']);
    const m = out.match(/ARGUS_DIAGNOSTICS (\{.*\})/);
    diag = m?.[1];
    return diag;
  }, 40_000, 'ARGUS_DIAGNOSTICS').catch(() => undefined);
  const file = path.join(LOGS, `diagnostics-${sc.id}.json`);
  if (diag) fs.writeFileSync(file, diag);
  const dsn = state === 'broken_key' ? placeholder('dsn_badkey') : dsnFor('127.0.0.1', P.ingest);
  const build = await run('npx', ['argus-build', 'doctor', '--dir', APP, '--dsn', dsn, '--url', ARGUS, '--project', project.project, '--platform', 'android', '--minutes', '10', '--json', ...(diag ? ['--diagnostics', file] : [])], {
    cwd: APP,
    encoding: 'utf8',
    env: { ...process.env, ARGUS_API_KEY: project.read_key },
    timeout: 180_000,
  });
  const server = await run(BIN, ['diagnose', '--url', ARGUS, '--project', project.project, '--platform', 'android', '--minutes', '10', '--json'], { encoding: 'utf8', env: { ...process.env, ARGUS_API_KEY: project.read_key } });
  fs.writeFileSync(path.join(LOGS, `doctor-${sc.id}.json`), build.stdout || build.stderr);
  fs.writeFileSync(path.join(LOGS, `diagnose-${sc.id}.json`), server.stdout || server.stderr);
  // The project-wide diagnosis too (phone + backend + jobs), recorded, not asserted.
  const whole = await run(BIN, ['diagnose', '--url', ARGUS, '--project', project.project, '--minutes', '10', '--json'], { encoding: 'utf8', env: { ...process.env, ARGUS_API_KEY: project.read_key } });
  fs.writeFileSync(path.join(LOGS, `diagnose-all-${sc.id}.json`), whole.stdout || whole.stderr);
  let b;
  let s;
  try {
    b = JSON.parse(build.stdout);
  } catch {
    b = { unparsed: (build.stdout + build.stderr).slice(0, 2000) };
  }
  try {
    s = JSON.parse(server.stdout);
  } catch {
    s = { unparsed: (server.stdout + server.stderr).slice(0, 2000) };
  }
  phone.stop();
  return { build: b, server: s, sdk: diag ? JSON.parse(diag) : null, build_exit: build.status, server_exit: server.status };
}

/* ------------------------------------------------------------------ read-back */

function eventsIn(sc, t0, t1) {
  const pid = lit(project.project_id);
  const phoneRows = sql(
    `SELECT e.event_id, e.kind, e.platform, e.issue_id, e.trace_id, e.subject_id, e.session_id, e.release, e.artifact_set_id, e.received_at, e.payload, e.derived, i.title, i.level AS issue_level, i.error_type, i.short_id
     FROM error_events e LEFT JOIN issues i ON i.id = e.issue_id WHERE e.project_id = ${pid} AND e.environment = ${lit(`fs-${sc.id}`)} ORDER BY e.received_at`,
  );
  const nodeRows = sql(
    `SELECT e.event_id, e.kind, e.platform, e.issue_id, e.trace_id, e.subject_id, e.received_at, e.payload, e.derived, i.title, i.level AS issue_level, i.error_type, i.short_id
     FROM error_events e LEFT JOIN issues i ON i.id = e.issue_id WHERE e.project_id = ${pid} AND e.platform = 'node'
     AND e.received_at >= ${lit(iso(t0))} AND e.received_at < ${lit(iso(t1))} ORDER BY e.received_at`,
  );
  return { phone: phoneRows, node: nodeRows };
}
function domainEventsIn(t0, t1, names) {
  return sql(`SELECT name, trace_id, span_id, parent_span_id, outcome, payload->'attributes' AS attributes, received_at FROM events WHERE project_id = ${lit(project.project_id)}
    AND received_at >= ${lit(iso(t0))} AND received_at < ${lit(iso(t1))} AND name = ANY(ARRAY[${names.map(lit).join(',')}]::text[]) ORDER BY occurred_at`);
}
function phoneNetwork(sc) {
  return sql(`SELECT event_id, name, trace_id, span_id, outcome, error_code, duration_ms, payload->'attributes' AS attributes, payload->'network' AS network FROM events
    WHERE project_id = ${lit(project.project_id)} AND environment = ${lit(`fs-${sc.id}`)} AND kind = 'network' ORDER BY occurred_at`);
}

function topFrame(ev) {
  const frames = (ev.derived?.exceptions ?? []).flatMap((e) => e.frames ?? []);
  return frames.find((f) => f.in_app) ?? frames[0] ?? {};
}
function lineOf(rel, needle, nth = 1) {
  const hits = fs
    .readFileSync(path.join(APP, rel), 'utf8')
    .split('\n')
    .map((l, i) => (l.includes(needle) ? i + 1 : 0))
    .filter(Boolean);
  if (hits.length < nth) throw new Error(`example changed: ${needle} not in ${rel}`);
  return hits[nth - 1];
}

/* ------------------------------------------------------------------ checks */

async function check(sc, ctx) {
  const e = sc.expect;
  const fail = [];
  const notes = [];
  const out = {};
  const need = (cond, what) => (cond ? true : (fail.push(what), false));
  const { rows, facts } = ctx;
  const byPlatform = { android: rows.phone, node: rows.node };
  const counted = (pl) => byPlatform[pl].filter((r) => r.issue_id);
  out.issues = Object.fromEntries(
    Object.entries(byPlatform).map(([pl, rs]) => [
      pl,
      Object.values(
        rs
          .filter((r) => r.issue_id)
          .reduce((acc, r) => {
            (acc[r.issue_id] ??= { short_id: r.short_id, title: r.title, level: r.issue_level, type: r.error_type, kind: r.kind, n: 0, event_levels: [] }).n++;
            acc[r.issue_id].event_levels.push(r.payload.level);
            return acc;
          }, {}),
      ),
    ]),
  );

  for (const want of e.phone ?? []) {
    need(facts.some((f) => Object.entries(want).every(([k, v]) => f[k] === v)), `app did not report ${JSON.stringify(want)} (saw ${JSON.stringify(facts.filter((f) => f.call).map((f) => [f.call, f.outcome, f.code]))})`);
  }
  for (const want of e.issues ?? []) {
    const rs = counted(want.platform).filter(
      (r) =>
        (!want.type || (r.error_type ?? '').includes(want.type) || (r.title ?? '').includes(want.type)) &&
        // The event's own exception (type + message), not only the issue title: grouping may put an
        // occurrence under another issue's title, and that is judged by the grouping check.
        (!want.title || `${r.title ?? ''} ${r.derived?.exceptions?.[0]?.type ?? ''} ${r.derived?.exceptions?.[0]?.message ?? ''} ${r.payload?.exception?.values?.[0]?.message ?? ''}`.includes(want.title)) &&
        (!want.kind || r.kind === want.kind) &&
        (!want.procedure || r.payload.attributes?.procedure_path === want.procedure),
    );
    const ids = [...new Set(rs.map((r) => r.issue_id))];
    need(rs.length === (want.occurrences ?? 1), `${want.platform} ${want.type ?? want.title ?? want.procedure ?? want.kind}: ${rs.length} occurrence(s), expected ${want.occurrences ?? 1} (issues ${JSON.stringify(out.issues[want.platform].map((i) => [i.short_id, i.title?.slice(0, 50), i.level, i.n]))})`);
    need(ids.length <= 1, `${want.platform} ${want.type ?? want.title}: split over ${ids.length} issues`);
    const r = rs[0];
    if (!r) continue;
    if (want.level) need(r.payload.level === want.level, `${want.platform} event level ${r.payload.level}, expected ${want.level}`);
    if (want.subject) need(r.subject_id === want.subject, `${want.platform} subject ${r.subject_id}, expected ${want.subject}`);
    if (want.identity) {
      for (const f of ['session_id', 'release', 'artifact_set_id']) need(r[f], `${want.platform}: no ${f}`);
      // fs.* scenarios identify user-fs-1 first; the crash-lab ones run anonymously.
      if (sc.steps.some((st) => String(st.launch ?? '').startsWith('fs.'))) need(r.subject_id === 'user-fs-1', `phone subject ${r.subject_id}`);
      out.identity = { subject: r.subject_id, session: r.session_id, release: r.release, artifact_set_id: r.artifact_set_id, process_run_id: r.payload.process_run_id };
    }
    if (want.cause_types) {
      const types = (r.derived?.exceptions ?? []).map((x) => x.type);
      for (const t of want.cause_types) need(types.includes(t), `cause chain ${JSON.stringify(types)} lacks ${t}`);
      out.cause_chain = types;
    }
    if (want.frame) {
      const fd = matrix.frames[want.frame];
      const ev = (await api(`/events/${r.event_id}`)).data;
      const top = topFrame(ev);
      const got = `${String(top.file ?? '').split('/').pop()}:${top.line}`;
      const exp = `${fd.file.split('/').pop()}:${lineOf(fd.file, fd.needle, fd.nth)}`;
      out.frame = `${got} ${top.function ?? ''}`.trim();
      need(ev.symbolication_status === 'symbolicated', `symbolication ${ev.symbolication_status}`);
      need(got === exp, `top in-app frame ${got}, expected ${exp}`);
    }
    if (want.distinct_from) out.distinct_from = { issue: r.issue_id, others: want.distinct_from };
  }
  for (const pl of e.no_error_issue ?? []) {
    const bad = counted(pl).filter((r) => ['error', 'fatal'].includes(r.payload.level));
    need(!bad.length, `${pl}: error-level occurrence(s) ${JSON.stringify(bad.map((r) => r.title?.slice(0, 60)))}`);
  }
  for (const [pl, on] of Object.entries(e.no_issue ?? {})) {
    if (on) need(!counted(pl).length, `${pl}: unexpected issue(s) ${JSON.stringify(counted(pl).map((r) => r.title?.slice(0, 60)))}`);
  }
  for (const [pl, max] of Object.entries(e.max_issues ?? {})) {
    need(new Set(counted(pl).map((r) => r.issue_id)).size <= max, `${pl}: ${new Set(counted(pl).map((r) => r.issue_id)).size} issues, at most ${max}`);
  }
  if (e.no_crash) need(!rows.phone.some((r) => r.kind === 'crash' && r.issue_id), 'a crash issue appeared');

  // The phone's request spans (network events) of this scenario.
  const net = phoneNetwork(sc);
  out.network = net.map((n) => `${n.attributes?.method ?? ''} ${n.attributes?.route ?? n.network?.route ?? ''} ${n.outcome} ${n.attributes?.status ?? n.network?.status ?? ''} ${n.error_code ?? ''}`.trim());
  if (e.request_failed) need(net.some((n) => n.outcome && n.outcome !== 'ok'), `no failed request span (${JSON.stringify(out.network)})`);
  if (e.request_outcome) need(net.some((n) => n.outcome === e.request_outcome), `request outcome ${JSON.stringify(net.map((n) => n.outcome))}, expected ${e.request_outcome}`);
  if (e.request_status) need(net.some((n) => JSON.stringify(n).includes(`${e.request_status}`)), `no request span with status ${e.request_status}`);
  if (e.batches) {
    // httpBatchLink: one request for the queries (GET), one for the mutations (POST) of a tick.
    const trpc = net.filter((n) => JSON.stringify(n).includes('trpc'));
    need(trpc.length === e.batches, `${trpc.length} tRPC request spans, expected ${e.batches} batches`);
  }

  // Causal chain: phone error → request → procedure → backend error → dependency.
  if (e.chain) {
    out.chain = [];
    for (const c of e.chain) {
      const client = rows.phone.find((r) => r.issue_id && (r.payload.attributes?.call === c.call || r.payload.error_code === undefined) && r.payload.attributes?.call === c.call);
      const server = rows.node.find((r) => r.payload.attributes?.procedure_path === c.call);
      const link = { call: c.call, client: client?.event_id ?? null, server: server?.event_id ?? null };
      need(server, `no backend error for ${c.call}`);
      need(client, `no phone error for ${c.call}`);
      if (client) {
        need(client.payload.trace_id && client.payload.span_id, `phone error for ${c.call} carries no request identity`);
        const g = await api(`/events/${client.event_id}/causal-graph`);
        const a = g.data.analysis?.[0] ?? {};
        const roots = a.root_candidates ?? [];
        const up = [...(a.upstream ?? []), ...roots];
        link.roots = roots.map((x) => `${x.label} [${x.strength}]`);
        link.client_call = client.payload.attributes?.call;
        const reachesServer = server && up.some((x) => (x.error_events ?? []).includes(server.event_id) || x.event_id === server.event_id);
        need(reachesServer, `${c.call}: the phone error's causal graph does not reach the backend error (roots ${JSON.stringify(link.roots)})`);
        if (e.chain_exclusive) {
          const others = rows.node.filter((r) => r.payload.attributes?.procedure_path && r.payload.attributes.procedure_path !== c.call).map((r) => r.event_id);
          const wrong = up.filter((x) => (x.error_events ?? []).some((id) => others.includes(id)) || others.includes(x.event_id));
          need(!wrong.length, `${c.call}: the phone error is also linked to other procedures' errors ${JSON.stringify(wrong.map((x) => x.label))}`);
        }
        if (c.dependency) {
          // Root labels: "postgresql SELECT …", "redis LPUSH", and for HTTP the request ("GET /quote/:id → 503").
          const isDep = (label) => label.startsWith(c.dependency.system) || (c.dependency.system === 'http' && /^(GET|POST|PUT|PATCH|DELETE|HEAD) \//.test(label));
          const dep = up.find((x) => isDep(x.label ?? ''));
          link.dependency_root = dep ? `${dep.label} [${dep.strength}]` : null;
          need(dep, `${c.call}: no ${c.dependency.system} call in the phone error's causal chain`);
        }
      }
      if (server && c.dependency) {
        // Dependency context is examined by a background job after the event is processed.
        const ev = await until(async () => {
          const x = (await api(`/events/${server.event_id}`)).data;
          return x.dependencies?.status && x.dependencies.status !== 'not_examined' ? x : undefined;
        }, 90_000, 'dependency examination').catch(async () => (await api(`/events/${server.event_id}`)).data);
        const d = (ev.dependencies?.on_causal_path ?? []).find((x) => x.system === c.dependency.system);
        link.server_dependency = d ? `${d.system} ${d.operation ?? ''} ${d.shape ?? ''} ${d.error_class ?? ''} [${d.strength}]` : null;
        need(d, `${c.call}: backend error has no ${c.dependency.system} call on its causal path (${JSON.stringify(ev.dependencies?.status)})`);
        if (d && c.dependency.error_class) need(String(d.error_class ?? '').toLowerCase().includes(c.dependency.error_class.toLowerCase()), `${c.call}: dependency error class ${d.error_class}, expected ${c.dependency.error_class}`);
      }
      out.chain.push(link);
    }
  }

  // Phone delivery: nothing while offline, every event accepted once, no re-send after the ACK.
  const phoneBatches = ingest.between(ctx.t0, ctx.t1).filter((b) => b.platform === 'android' || /okhttp|Argus RN|android/i.test(b.ua ?? '') || (b.sdk ?? '').includes('react-native'));
  if (e.nothing_from_phone) {
    const errorish = phoneBatches.filter((b) => b.kinds.some((k) => k === 'error' || k === 'crash'));
    need(!phoneBatches.length, `${phoneBatches.length} phone batch(es) reached ingest while consent was withheld (${errorish.length} with errors)`);
    need(!rows.phone.length, `${rows.phone.length} phone error event(s) stored while consent was withheld`);
  }
  if (e.nothing_received_while === 'airplane') {
    const on = ctx.marks.network.find((m) => m.airplane === true)?.t;
    const offAt = ctx.marks.network.find((m) => m.airplane === false)?.t;
    const during = phoneBatches.filter((b) => on && offAt && b.t > on && b.t < offAt);
    need(!during.length, `${during.length} phone batch(es) arrived while the phone was in airplane mode`);
  }
  if (e.delivered_once) {
    const accepted = {};
    for (const b of phoneBatches) for (const [id, st] of Object.entries(b.statuses ?? {})) (accepted[id] ??= []).push(st);
    const twice = Object.entries(accepted).filter(([, s]) => s.length > 1);
    out.resends = twice.map(([id, s]) => `${id.slice(0, 8)}:${s.join('/')}`);
    need(!twice.length, `sent more than once: ${out.resends.join(', ')}`);
  }
  if (e.offline_sequence) {
    const seqRows = rows.phone.filter((r) => /fs offline error #/.test(JSON.stringify(r.payload.exception ?? r.payload)));
    const seqs = seqRows.map((r) => r.payload.attributes?.seq).filter((x) => x !== undefined);
    out.offline = { received: seqs, issues: new Set(seqRows.map((r) => r.issue_id)).size };
    need(seqRows.length === e.offline_sequence.count, `${seqRows.length} offline errors stored, expected ${e.offline_sequence.count}`);
    need(new Set(seqs).size === seqs.length, `duplicates in ${JSON.stringify(seqs)}`);
    // Order = what each event says about when it happened (captured offline, sent minutes later):
    // occurred_at and the SDK sequence must follow the order of capture. The order of sending is
    // recorded, not required (a batch may hold them in any order).
    const byOccurred = [...seqRows].sort((a, b) => String(a.payload.occurred_at).localeCompare(String(b.payload.occurred_at))).map((r) => r.payload.attributes?.seq);
    need(JSON.stringify(byOccurred) === JSON.stringify([...seqs].sort((a, b) => a - b)), `occurred_at order ${JSON.stringify(byOccurred)} is not the capture order`);
    const late = seqRows.map((r) => (new Date(r.received_at) - new Date(r.payload.occurred_at)) / 1000);
    out.offline.delivered_after_s = { min: Math.round(Math.min(...late)), max: Math.round(Math.max(...late)) };
    const sendOrder = [];
    for (const b of ingest.between(ctx.t0, ctx.t1)) for (const id of b.ids) {
      const r = seqRows.find((x) => x.event_id === id);
      if (r && !sendOrder.includes(r.payload.attributes?.seq)) sendOrder.push(r.payload.attributes?.seq);
    }
    out.offline.send_order = sendOrder;
    if (seqRows[0]) {
      const fd = matrix.frames[e.offline_sequence.frame];
      const ev = (await api(`/events/${seqRows[0].event_id}`)).data;
      const top = topFrame(ev);
      out.frame = `${String(top.file ?? '').split('/').pop()}:${top.line}`;
      need(out.frame === `${fd.file.split('/').pop()}:${lineOf(fd.file, fd.needle)}`, `offline error frame ${out.frame}`);
    }
  }
  if (e.no_traceparent_from_phone) {
    // Consent withheld: the call still happens, but must it carry the phone's trace context? Recorded.
    const srv = rows.node.find((r) => r.payload.attributes?.procedure_path === e.no_traceparent_from_phone);
    out.server_parent_from_phone = srv ? Boolean(srv.payload.parent_span_id) : null;
  }

  // BullMQ: what the WORKERS saw, what Argus recorded, the trace from the tap.
  if (e.worker) {
    const wf = allWorkerFacts().filter((f) => f.t >= ctx.t0 && String(f.id ?? '').startsWith(`${e.worker.kind}-`));
    out.worker = wf.map((f) => `${f.worker}:${f.event}${f.attempt ? `#${f.attempt}` : ''}`);
    if (e.worker.starts) need(wf.filter((f) => f.event === 'start').length === e.worker.starts, `worker starts ${wf.filter((f) => f.event === 'start').length}, expected ${e.worker.starts}`);
    if (e.worker.final) need(wf.some((f) => f.event === e.worker.final), `job never ${e.worker.final} (${out.worker.join(' ')})`);
    if (e.worker.stalled) need(wf.some((f) => f.event === 'stalled') || allWorkerFacts().some((f) => f.t >= ctx.t0 && f.event === 'stalled'), `no stalled event seen by the workers (${out.worker.join(' ')})`);
  }
  if (e.job_errors || e.job_domain || e.job_trace) {
    const jobErrors = rows.node.filter((r) => r.payload.exception?.mechanism === 'bullmq' || (r.payload.name ?? '').startsWith('bullmq'));
    out.job_errors = jobErrors.map((r) => `${r.payload.name}#${r.payload.attributes?.attempt ?? r.payload.attributes?.['job.attempt'] ?? '?'} ${r.payload.level}`);
    if (e.job_errors) {
      const af = jobErrors.filter((r) => r.payload.name === 'bullmq.job.attempt_failed');
      need(af.length === e.job_errors.attempt_failed, `attempt_failed errors ${af.length}, expected ${e.job_errors.attempt_failed}`);
      const dom = domainEventsIn(ctx.t0, ctx.t1, ['bullmq.job.retries_exhausted']);
      need(dom.length === e.job_errors.exhausted, `retries_exhausted ${dom.length}, expected ${e.job_errors.exhausted}`);
      if (e.job_errors.dependency && af[0]) {
        const ev = await until(async () => {
          const x = (await api(`/events/${af[0].event_id}`)).data;
          return x.dependencies?.status && x.dependencies.status !== 'not_examined' ? x : undefined;
        }, 90_000, 'dependency examination').catch(async () => (await api(`/events/${af[0].event_id}`)).data);
        const d = (ev.dependencies?.on_causal_path ?? []).find((x) => x.system === e.job_errors.dependency);
        out.job_dependency = d ? `${d.system} ${d.error_class} [${d.strength}]` : (ev.dependencies?.status ?? null);
        need(d, `job error has no ${e.job_errors.dependency} call on its causal path`);
        out.job_attempt = ev.dependencies?.job_attempt ?? null;
      }
    }
    if (e.job_domain) {
      for (const [name, n] of Object.entries(e.job_domain)) {
        const dom = domainEventsIn(ctx.t0, ctx.t1, [name]);
        need(dom.length >= n, `${name}: ${dom.length}, expected ≥ ${n}`);
      }
    }
    if (e.job_trace) {
      const start = net.find((n) => JSON.stringify(n).includes('job.start'));
      const attempts = sql(`SELECT name, trace_id, outcome FROM events WHERE project_id = ${lit(project.project_id)} AND platform = 'node' AND received_at >= ${lit(iso(ctx.t0))} AND received_at < ${lit(iso(ctx.t1))} AND name LIKE 'bullmq.%'`);
      out.job_spans = [...new Set(attempts.map((a) => `${a.name}:${a.outcome ?? '-'}`))];
      const linked = start && attempts.filter((a) => a.trace_id === start.trace_id);
      out.job_trace = start ? `${linked.length}/${attempts.length} job events in the tap's trace ${start.trace_id.slice(0, 8)}` : 'no job.start request span on the phone';
      need(start && linked.length > 0, `the job's events are not in the trace of the tap (${out.job_trace})`);
    }
  }
  if (e.monitor) {
    out.monitor = ctx.marks.monitor ?? [];
    let i = 0;
    for (const s of out.monitor) if (s === e.monitor.seen[i]) i++;
    need(i === e.monitor.seen.length, `monitor states ${out.monitor.join(' → ')}, expected ${e.monitor.seen.join(' → ')}`);
  }
  if (e.argus_down) Object.assign(out, await checkArgusDown(e.argus_down, ctx, need, notes));
  if (e.doctor) Object.assign(out, checkDoctor(e.doctor, ctx, need, notes));
  for (const h of ctx.marks.harness) fail.push(`harness: ${h}`);
  return { result: fail.length ? 'failed' : 'passed', failures: fail, notes, ...out };
}

async function checkArgusDown(want, ctx, need, notes) {
  const out = {};
  const bursts = ctx.facts.filter((f) => f.burst !== undefined);
  const lat = (mark) => {
    const ranges = ctx.marks.launches.filter((l) => l.mark === mark);
    return bursts.filter((b) => ranges.some((r) => b.ts >= r.t && b.ts <= (r.end ?? Infinity))).map((b) => b.ms);
  };
  // Facts carry no timestamp: the app prints them in launch order; split by count instead.
  const base = bursts.slice(0, 15).map((b) => b.ms);
  const down = bursts.slice(15).map((b) => b.ms);
  const med = (a) => (a.length ? [...a].sort((x, y) => x - y)[Math.floor(a.length / 2)] : null);
  out.latency_ms = { baseline_median: med(base), outage_median: med(down), outage_max: down.length ? Math.max(...down) : null, n: down.length };
  void lat;
  need(down.length === want.phone_errors, `app finished ${down.length} calls during the outage, expected ${want.phone_errors}`);
  if (med(base) && med(down)) need(med(down) <= Math.max(med(base) * want.latency_factor, med(base) + 30), `the app's latency changed during the outage: median ${med(base)} → ${med(down)} ms`);
  const phoneErr = ctx.rows.phone.filter((r) => (r.title ?? '').includes('revenue') || JSON.stringify(r.payload.exception ?? '').includes('revenue'));
  const nodeErr = ctx.rows.node.filter((r) => r.payload.attributes?.procedure_path === 'report.build');
  out.delivered = { phone_errors: phoneErr.length, backend_errors: nodeErr.length };
  const h = ctx.backendHealth;
  out.backend = h;
  const dropped = (x) => Object.values(x ?? {}).reduce((a, b) => a + (Number(b) || 0), 0);
  const phoneHealth = ctx.rows.phoneHealth ?? [];
  out.phone_health = phoneHealth;
  // Everything deliverable arrives, or the SDK says what it dropped.
  const phoneDropped = phoneHealth.reduce((a, x) => a + dropped(typeof x.dropped === 'string' ? JSON.parse(x.dropped) : x.dropped), 0);
  need(phoneErr.length + phoneDropped >= want.phone_errors + 15, `phone: ${phoneErr.length} error events stored + ${phoneDropped} counted as dropped, expected ${want.phone_errors + 15}`);
  need(nodeErr.length + dropped(h?.after?.health?.dropped) >= want.backend_errors + 15, `backend: ${nodeErr.length} stored + ${dropped(h?.after?.health?.dropped)} dropped, expected ${want.backend_errors + 15}`);
  if (h?.during && h?.before) {
    out.backend_rss_mb = { before: Math.round(h.before.rss / 1e6), during: Math.round(h.during.rss / 1e6), after: Math.round(h.after.rss / 1e6) };
    need(h.during.rss < h.before.rss + 150e6, `backend memory grew ${Math.round((h.during.rss - h.before.rss) / 1e6)} MB during the outage`);
  }
  const spool = path.join(LOGS, 'backend-spool');
  out.backend_spool_kb = fs.existsSync(spool) ? Math.round(fs.readdirSync(spool).reduce((a, f) => a + fs.statSync(path.join(spool, f)).size, 0) / 1024) : 0;
  notes.push('phone memory: dumpsys meminfo TOTAL PSS before / during / after in phone_pss_kb');
  out.phone_pss_kb = ctx.phoneMem;
  return out;
}

function checkDoctor(want, ctx, need, notes) {
  const out = {};
  for (const d of ctx.marks.doctor) {
    const b = d.build ?? {};
    const s = d.server ?? {};
    const sd = s.data ?? s;
    const notPass = (checks) => (checks ?? []).filter((c) => c.status && c.status !== 'pass').map((c) => `${c.status} ${c.id ?? c.code ?? c.name}: ${String(c.detail ?? c.summary ?? c.message ?? '').slice(0, 160)}`);
    out.doctor = {
      build_exit: d.build_exit,
      build_verdict: b.verdict?.status ?? null,
      build_summary: b.verdict?.summary ?? b.unparsed ?? null,
      build_not_pass: notPass(b.checks),
      server_verdict: sd.verdict?.status ?? sd.verdict?.summary ?? null,
      server_not_pass: notPass(sd.checks),
      sdk_problems: (d.sdk?.problems ?? []).map((p) => `${p.severity} ${p.code}`),
    };
    const failing = [...out.doctor.build_not_pass, ...out.doctor.server_not_pass].filter((x) => x.startsWith('fail')).join(' ').toLowerCase();
    if (want.state === 'healthy') {
      // Healthy = nothing fails; a warning is recorded (and judged in the report), not a failure.
      need(b.verdict && b.verdict.status !== 'problems', `argus-build doctor verdict ${b.verdict?.status} (${out.doctor.build_not_pass.join('; ')})`);
      if (b.verdict?.status === 'warnings') notes.push(`doctor warnings: ${out.doctor.build_not_pass.join('; ')}`);
      need(!out.doctor.server_not_pass.some((x) => x.startsWith('fail')), `server diagnosis has failures: ${out.doctor.server_not_pass.join('; ')}`);
    } else {
      need(b.verdict?.status === 'problems' || out.doctor.server_not_pass.some((x) => x.startsWith('fail')), 'neither the doctor nor the server diagnosis reports a problem in a broken state');
      need(want.names.some((n) => failing.includes(n)), `no failing check names the cause (${want.names.join('/')}): ${failing.slice(0, 300)}`);
    }
  }
  if (!ctx.marks.doctor.length) need(false, 'doctor step did not run');
  void notes;
  return out;
}

/* ------------------------------------------------------------------ privacy sweep */

async function privacySweep() {
  const needles = Object.entries(SECRETS).flatMap(([k, v]) => [[k, v], ...(k === 'email' ? [['email_urlenc', encodeURIComponent(v)]] : []), ...(k === 'phone' ? [['phone_compact', v.replace(/ /g, '')]] : [])]);
  const found = [];
  // 1. The database, as text (owner role, no row level security).
  // Every row of every table that has this run's project_id (all local projects share one tenant).
  const tables = sql(`SELECT DISTINCT c.table_name AS tbl FROM information_schema.columns c JOIN information_schema.tables t ON t.table_name = c.table_name AND t.table_schema = c.table_schema
    WHERE c.table_schema = 'public' AND c.column_name = 'project_id' AND t.table_type = 'BASE TABLE'`).map((r) => r.tbl);
  let dbBytes = 0;
  const dbHits = {};
  for (const t of tables) {
    const out = execFileSync(PSQL, [ADMIN_DB, '-At', '-c', `SELECT x::text FROM "${t}" x WHERE project_id = ${lit(project.project_id)}`], { encoding: 'utf8', maxBuffer: 1 << 30 });
    dbBytes += out.length;
    for (const [k, v] of needles) if (out.includes(v)) (dbHits[k] ??= []).push(t);
  }
  for (const [k, ts] of Object.entries(dbHits)) found.push(`database: ${k} in ${[...new Set(ts)].join(', ')}`);
  const dump = { stdout: { length: dbBytes } };
  // 2. Every API answer this run read, plus the issue-level documents.
  const issues = (await api('/issues?limit=200')).data ?? [];
  for (const i of issues) for (const p of ['', '/handoff', '/repro', '/events', '/causal-graph', '/dependencies']) await api(`/issues/${i.id}${p}`).catch(() => {});
  const all = apiLog.map((a) => a.body).join('\n');
  for (const [k, v] of needles) if (all.includes(v)) found.push(`api: ${k}`);
  // 3. MCP tool output (stdio server, read key).
  const mcp = await mcpSweep(issues.slice(0, 12));
  for (const [k, v] of needles) if (mcp.text.includes(v)) found.push(`mcp: ${k}`);
  // 4. Blobs on disk (raw batches, artifacts).
  const dataDir = process.env.ARGUS_DATA_DIR;
  if (dataDir && fs.existsSync(dataDir)) {
    // Files written during this run only (the data directory is shared by every project).
    const files = spawnSync('find', [dataDir, '-type', 'f', '-newer', runStarted], { encoding: 'utf8' }).stdout.split('\n').filter(Boolean);
    // Build artifacts (the app's own bundle, source map, mapping) contain the app's source code,
    // which here defines the test values: they are code, not captured data.
    const artifacts = new Set(sql(`SELECT sha256 FROM artifacts WHERE project_id = ${lit(project.project_id)}`).map((r) => r.sha256));
    for (const f of files) {
      if (artifacts.has(path.basename(f))) continue;
      const buf = fs.readFileSync(f);
      let text = buf.toString('latin1');
      try {
        text += zlib.gunzipSync(buf).toString('utf8');
      } catch {
        /* not gzip */
      }
      for (const [k, v] of needles) if (text.includes(v)) found.push(`data dir: ${k} in ${path.relative(dataDir, f)}`);
    }
  }
  return { found: [...new Set(found)], mcp_tools_called: mcp.calls, api_answers_searched: apiLog.length, database_bytes: dump.stdout.length };
}

async function mcpSweep(issues) {
  const { spawn } = await import('node:child_process');
  const child = spawn(BIN, ['mcp'], { env: { ...process.env, ARGUS_API_KEY: project.read_key, ARGUS_PROJECT: project.project, ARGUS_URL: ARGUS }, stdio: ['pipe', 'pipe', 'ignore'] });
  let buf = '';
  const pending = new Map();
  child.stdout.on('data', (d) => {
    buf += d;
    let i;
    while ((i = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, i);
      buf = buf.slice(i + 1);
      try {
        const msg = JSON.parse(line);
        pending.get(msg.id)?.(msg);
      } catch {
        /* not JSON-RPC */
      }
    }
  });
  let id = 0;
  const rpc = (method, params) =>
    new Promise((resolve) => {
      const n = ++id;
      pending.set(n, resolve);
      child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: n, method, params })}\n`);
      setTimeout(() => resolve({ timeout: true }), 30_000);
    });
  let text = '';
  let calls = 0;
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'fs-matrix', version: '1' } });
  child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
  const tools = (await rpc('tools/list', {})).result?.tools ?? [];
  text += JSON.stringify(tools);
  for (const tool of tools) {
    const props = Object.keys(tool.inputSchema?.properties ?? {});
    const argsets = [];
    if (props.includes('issue_id') || props.includes('issue')) for (const i of issues) argsets.push({ [props.includes('issue_id') ? 'issue_id' : 'issue']: i.id });
    else argsets.push({});
    for (const a of argsets.slice(0, 12)) {
      if (props.includes('project')) a.project = project.project;
      const r = await rpc('tools/call', { name: tool.name, arguments: a });
      calls++;
      text += JSON.stringify(r);
    }
  }
  child.kill();
  fs.writeFileSync(path.join(LOGS, 'mcp-output.json'), text);
  return { text, calls };
}

/* ------------------------------------------------------------------ main */

async function main() {
  const results = [];
  const started = new Date().toISOString();
  await setup();
  try {
    phone.clearLog();
    phone.launch('idle', configString({ id: 'warmup' }, {}));
    await sleep(15_000);
    for (const sc of matrix.scenarios) {
      if (only && !only.includes(sc.id)) continue;
      log(`-- ${sc.id}: ${sc.title}`);
      const marks = { t0: Date.now(), network: [], ingest: [], launches: [], harness: [], doctor: [], facts: [] };
      phone.clearLog();
      const ctx = { t0: marks.t0, marks };
      if (sc.expect.argus_down) {
        ctx.backendHealth = { before: await (await fetch(`http://127.0.0.1:${P.backend}/__health`)).json() };
        ctx.phoneMem = { before: phone.memInfo() };
      }
      try {
        for (const st of sc.steps) {
          await step(st, sc, marks);
          if (sc.expect.argus_down && st.mark === 'outage' && !ctx.backendHealth.during) {
            ctx.backendHealth.during = await (await fetch(`http://127.0.0.1:${P.backend}/__health`)).json();
            ctx.phoneMem.during = phone.memInfo();
          }
        }
      } catch (err) {
        marks.harness.push(`step failed: ${err.message}`);
      }
      ctx.facts = [...marks.facts, ...phone.facts()];
      if (sc.expect.argus_down) ctx.phoneMem.after = phone.memInfo();
      phone.stop();
      if (ingest.mode !== 'online') await ingest.setMode('online');
      if (phone.airplaneState()) phone.airplane(false);
      if (marks.wifiForcedOff) phone.wifi(true);
      // Deliver what the job workers hold (their SDK sends on its own schedule otherwise).
      await Promise.all(
        Object.values(workers).map(async (w) => {
          const since = Date.now();
          w.child.kill('SIGUSR2');
          await w.waitLine(/"flushed":/, 20_000, since).catch(() => log(`  (${w.name} did not flush in time)`));
        }),
      );
      await fetch(`http://127.0.0.1:${P.backend}/__flush`).then((r) => r.text()).catch(() => {});
      await sleep(2500);
      ctx.t1 = Date.now();
      await settle();
      if (sc.expect.argus_down) ctx.backendHealth.after = await (await fetch(`http://127.0.0.1:${P.backend}/__health`)).json();
      ctx.rows = eventsIn(sc, ctx.t0, ctx.t1 + 1);
      ctx.rows.phoneHealth = sql(`SELECT payload->'attributes' AS a FROM events WHERE project_id = ${lit(project.project_id)} AND environment = ${lit(`fs-${sc.id}`)} AND name = 'example.health'`).map((r) => r.a);
      let res;
      try {
        res = await check(sc, ctx);
      } catch (err) {
        res = { result: 'failed', failures: [`check crashed: ${err.stack}`] };
      }
      results.push({ id: sc.id, group: sc.group, title: sc.title, window: [iso(ctx.t0), iso(ctx.t1)], facts: ctx.facts, ...res });
      log(`   ${res.result.toUpperCase()} ${(res.failures ?? []).join('; ').slice(0, 600)}`);
    }
    // Grouping across the whole run: errors of different procedures are different issues
    // (on the phone: the call each tRPC client error is about; on the backend: the procedure).
    {
      const rows = sql(`SELECT e.platform, e.issue_id, i.short_id, i.title, COALESCE(e.payload->'attributes'->>'call', e.payload->'attributes'->>'procedure_path') AS call,
          e.payload->'exception'->'values'->0->>'type' AS type FROM error_events e JOIN issues i ON i.id = e.issue_id
          WHERE e.project_id = ${lit(project.project_id)} AND (e.payload->'attributes' ? 'call' OR e.payload->'attributes' ? 'procedure_path')`);
      const byIssue = {};
      for (const r of rows) (byIssue[r.issue_id] ??= { platform: r.platform, short_id: r.short_id, title: r.title, calls: new Set(), types: new Set() }).calls.add(r.call);
      const merged = Object.values(byIssue).filter((i) => i.calls.size > 1).map((i) => `${i.platform} #${i.short_id} "${String(i.title).slice(0, 60)}" holds ${[...i.calls].join(', ')}`);
      // Errors the app raised itself (no procedure): different messages of different code paths.
      const own = sql(`SELECT e.issue_id, i.short_id, i.title, regexp_replace(e.payload->'exception'->'values'->0->>'message', '[0-9]+', '#', 'g') AS msg
          FROM error_events e JOIN issues i ON i.id = e.issue_id WHERE e.project_id = ${lit(project.project_id)} AND e.platform = 'android' AND e.kind = 'error'
          AND NOT (e.payload->'attributes' ? 'call') AND e.payload->'exception'->'values'->0->>'type' = 'Error'`);
      const ownBy = {};
      for (const r of own) (ownBy[r.issue_id] ??= { short_id: r.short_id, title: r.title, msgs: new Set() }).msgs.add(String(r.msg).slice(0, 40));
      for (const i of Object.values(ownBy)) if (i.msgs.size > 1) merged.push(`android #${i.short_id} "${String(i.title).slice(0, 60)}" holds different app errors: ${[...i.msgs].join(' | ')}`);
      results.push({ id: 'grouping', group: 'grouping', title: 'errors of different procedures are different issues (phone and backend)', result: merged.length ? 'failed' : 'passed', failures: merged, issues_checked: Object.keys(byIssue).length });
      log(`-- grouping: ${merged.length ? `FAILED ${merged.join(' | ')}` : 'passed'}`);
    }
    if (!only || only.includes('privacy')) {
      log('-- privacy sweep: database, API answers, MCP tool output, data directory');
      const sweep = await privacySweep();
      const r = results.find((x) => x.id === 'privacy');
      if (r) {
        r.sweep = sweep;
        if (sweep.found.length) {
          r.result = 'failed';
          r.failures.push(`personal data in Argus: ${sweep.found.join(', ')}`);
        }
      }
      log(`   sweep: ${sweep.found.length ? sweep.found.join(', ') : 'nothing found'} (${sweep.api_answers_searched} API answers, ${sweep.mcp_tools_called} MCP calls)`);
    }
  } finally {
    await teardown();
    const file = path.join(OUT, `run-${RUN}.json`);
    fs.writeFileSync(file, JSON.stringify({ run: RUN, started, finished: new Date().toISOString(), project: project?.project, device: SERIAL, results, ingest: ingest.entries.map(({ raw, ...e }) => e) }, null, 1));
    fs.writeFileSync(path.join(OUT, `run-${RUN}.md`), render(results));
    console.log(`\n${render(results)}`);
    log(`results: ${file}`);
  }
}

function render(results) {
  const lines = ['| scenario | group | result | detail |', '|---|---|---|---|'];
  for (const r of results) {
    const detail = r.failures?.length ? r.failures.join('; ') : [r.frame, r.chain?.map((c) => `${c.call}→${c.dependency_root ?? c.roots?.[0] ?? ''}`).join(', '), r.job_trace, r.monitor?.join('→')].filter(Boolean).join(' · ');
    lines.push(`| ${r.id} | ${r.group} | ${r.result} | ${String(detail).replace(/\|/g, '/').replace(/\s+/g, ' ').slice(0, 400)} |`);
  }
  const counts = results.reduce((a, r) => ((a[r.result] = (a[r.result] ?? 0) + 1), a), {});
  return `${lines.join('\n')}\n\n${Object.entries(counts).map(([k, v]) => `${k}: ${v}`).join(', ')}\n`;
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});

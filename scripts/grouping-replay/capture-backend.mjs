// Records what the full-stack matrix backend (scripts/fullstack-matrix/backend.mjs) and its BullMQ
// worker (jobs.mjs) really send to Argus for the failures of the `grouping` scenario, as input of
// the grouping replay (crates/symbolication/tests/grouping_replay.rs, docs/adr/0035).
//
// No Argus server: the SDK's DSN points at a sink that answers like ingest and keeps every batch.
// Each tRPC call is followed by a flush, so every recorded error event is labelled with the call
// that produced it — the truth the replay compares issues with ("which failure was this").
// Every call runs several times: the same failure must stay one issue whatever differs per call
// (backend pid, attempt number, the job's id).
//
// Needs: a Postgres (APP_DATABASE_URL, a database the backend may create tables in), redis-server
// on PATH, the SDK built (`pnpm --filter @getargus/node... build`). Ports: BASE_PORT .. BASE_PORT+4.
// Usage: APP_DATABASE_URL=postgres://postgres@127.0.0.1:54497/fsapp BASE_PORT=57501 \
//        node scripts/grouping-replay/capture-backend.mjs fixtures/grouping/backend-capture.json
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { Proc, partnerStub, portOpen, redisServer, startRedis, stopRedis } from '../fullstack-matrix/infra.mjs';
import { SECRETS } from '../fullstack-matrix/lib.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const FS = path.join(HERE, '..', 'fullstack-matrix');
const out = process.argv[2];
if (!out || !process.env.APP_DATABASE_URL) {
  console.error('usage: APP_DATABASE_URL=… [BASE_PORT=57501] node scripts/grouping-replay/capture-backend.mjs <out.json>');
  process.exit(2);
}
const base = Number(process.env.BASE_PORT ?? 57501);
const P = { sink: base, backend: base + 1, partner: base + 2, queue: base + 3, cache: base + 4 };
for (const [name, port] of Object.entries(P)) if (await portOpen(port)) throw new Error(`port ${port} (${name}) is in use`);
const logDir = fs.mkdtempSync(path.join(process.env.TMPDIR ?? '/tmp', 'grouping-capture-'));

/* ---------------------------------------------------------------- the sink: ingest without Argus */
let label = 'startup';
const batches = [];
const sink = http.createServer((req, res) => {
  const chunks = [];
  req.on('data', (c) => chunks.push(c));
  req.on('end', () => {
    let body = Buffer.concat(chunks);
    if (req.headers['content-encoding'] === 'gzip') body = zlib.gunzipSync(body);
    const envelope = JSON.parse(body.toString('utf8'));
    batches.push({ label, sdk: envelope.sdk?.name, envelope });
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ schema_version: 1, batch_id: envelope.batch_id ?? null, results: envelope.events.map((e) => ({ event_id: e.event_id, status: 'accepted' })) }));
  });
});
await new Promise((r) => sink.listen(P.sink, '127.0.0.1', r));
const dsn = `http://capture_ingest_key@127.0.0.1:${P.sink}`;

/* ---------------------------------------------------------------- the backend and one job worker */
const queueRedis = redisServer(P.queue, logDir);
const cacheRedis = redisServer(P.cache, logDir);
await startRedis(queueRedis, P.queue);
await startRedis(cacheRedis, P.cache);
const partner = await partnerStub(P.partner);
const env = {
  ARGUS_DSN: dsn,
  APP_DATABASE_URL: process.env.APP_DATABASE_URL,
  QUEUE_REDIS_PORT: String(P.queue),
  CACHE_REDIS_PORT: String(P.cache),
  PARTNER_URL: `http://127.0.0.1:${P.partner}`,
  ARGUS_ENVIRONMENT: 'grouping-capture',
};
const backend = new Proc('backend', process.execPath, [path.join(FS, 'backend.mjs')], { env: { ...env, PORT: String(P.backend) }, logFile: path.join(logDir, 'backend.log') }).start();
const jobs = new Proc('jobs', process.execPath, [path.join(FS, 'jobs.mjs')], { env: { ...env, WORKER: 'a' }, logFile: path.join(logDir, 'jobs.log') }).start();
await backend.waitLine(/BACKEND listening/, 30_000);
await jobs.waitLine(/"ready":true/, 30_000);

const api = `http://127.0.0.1:${P.backend}`;
async function flushBackend() {
  await fetch(`${api}/__flush`).then((r) => r.text());
}
async function call(path_, input, { mutation = false, auth = true } = {}) {
  const headers = { 'content-type': 'application/json', ...(auth ? { authorization: SECRETS.bearer } : {}) };
  const url = mutation ? `${api}/trpc/${path_}` : `${api}/trpc/${path_}${input === undefined ? '' : `?input=${encodeURIComponent(JSON.stringify(input))}`}`;
  const res = await fetch(url, { method: mutation ? 'POST' : 'GET', headers, ...(mutation ? { body: JSON.stringify(input ?? null) } : {}) });
  return res.status;
}
/** One failure, several times; every event it produced is labelled with `name`. */
async function scenario(name, times, run) {
  for (let i = 0; i < times; i++) {
    label = name;
    await run(i);
    await flushBackend();
  }
  label = 'between';
}

await scenario('db.timeout', 3, () => call('db.timeout'));
await scenario('db.unique', 3, () => call('db.unique', null, { mutation: true }));
await scenario('db.lost', 3, () => call('db.lost'));
await scenario('cache.wrongtype', 3, () => call('cache.wrongtype', null, { mutation: true }));
await stopRedis(cacheRedis, P.cache);
await scenario('cache.read(down)', 3, () => call('cache.read'));
await startRedis(cacheRedis, P.cache);
await scenario('partner.quote(503)', 3, () => call('partner.quote', { mode: '503' }));
await scenario('partner.quote(reset)', 3, () => call('partner.quote', { mode: 'reset' }));
await scenario('partner.quote(hang)', 2, () => call('partner.quote', { mode: 'hang' }));
await scenario('report.build', 3, () => call('report.build'));
await scenario('flaky.ping', 2, (i) => call('flaky.ping', { key: `k${i}`, fail: 3 }).then(() => call('flaky.ping', { key: `k${i}`, fail: 3 })).then(() => call('flaky.ping', { key: `k${i}`, fail: 3 })));
await scenario('account.me(no session)', 2, () => call('account.me', undefined, { auth: false }));
await scenario('order.place(stock)', 3, (i) => call('order.place', { listing: 2, qty: i + 1 }, { mutation: true }));
await scenario('profile.update(invalid)', 2, (i) => call('profile.update', { email: `not-an-email-${i}`, phone: '1', tckn: '1', password: 'short' }, { mutation: true }));
await scenario('listing.get(invalid)', 2, (i) => call('listing.get', { id: `x${i}` }));
await scenario('unknown procedure', 2, (i) => call(`nope.missing${i}`));

/* ---------------------------------------------------------------- jobs */
async function job(kind, tag) {
  const since = Date.now();
  label = `job.${kind}`;
  await call('job.start', { kind, tag }, { mutation: true });
  await flushBackend();
  const done = kind === 'retry_ok' ? `"event":"completed","id":"${kind}-${tag}"` : `"event":"failed","id":"${kind}-${tag}","attemptsMade":3`;
  await jobs.waitLine(new RegExp(done), 60_000, since);
  const flushed = Date.now();
  jobs.child.kill('SIGUSR2');
  await jobs.waitLine(/"flushed"/, 30_000, flushed);
  label = 'between';
}
for (const tag of ['t1', 't2']) await job('retry_ok', tag);
for (const tag of ['t1', 't2']) await job('exhaust', tag);

/* ---------------------------------------------------------------- done */
await backend.stop();
await jobs.stop();
await stopRedis(queueRedis, P.queue);
await stopRedis(cacheRedis, P.cache);
partner.close();
sink.close();

// Only what grouping reads: error and crash events, labelled. The rest (spans, health) is dropped.
const recorded = [];
for (const b of batches) {
  const events = b.envelope.events.filter((e) => e.kind === 'error' || e.kind === 'crash');
  if (events.length) recorded.push({ label: b.label, sdk: b.sdk, defaults: b.envelope.defaults ?? null, events });
}
const doc = {
  _about:
    'Recorded by scripts/grouping-replay/capture-backend.mjs: the error events @getargus/node sent for the failures of the full-stack matrix backend (scripts/fullstack-matrix/backend.mjs, jobs.mjs) against real Postgres 18, redis-server, a partner HTTP stub and BullMQ. `label` is the call that produced the batch (the truth of the replay). Values in messages are the matrix\'s synthetic SECRETS, scrubbed by ingest in the replay.',
  recorded_at: new Date().toISOString(),
  batches: recorded,
};
fs.mkdirSync(path.dirname(out), { recursive: true });
// The checkout's location says who recorded it; the replay needs only the paths below it.
const root = path.resolve(HERE, '..', '..');
fs.writeFileSync(out, `${JSON.stringify(doc, null, 1).split(`file://${root}/`).join('file:///app/').split(`${root}/`).join('/app/')}\n`);
console.log(`recorded ${recorded.reduce((n, b) => n + b.events.length, 0)} error events in ${recorded.length} batches → ${out}`);
fs.rmSync(logDir, { recursive: true, force: true });
process.exit(0);

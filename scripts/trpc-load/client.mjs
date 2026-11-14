// The clients of the tRPC load run: USERS users, each with BATCHES batches fired at once (a tab or
// a device each: one tRPC client per batch, so the calls of one tick are one HTTP request per
// type). Every failing call is captured by the "app" as a browser would; the plan of what each
// call really was is written to <work>/plan.json for the checker.
//
// The client side runs @getargus/node's fetch instrumentation — the same core the browser and
// mobile SDKs use to link a `TRPCClientError` to its request and name its call.
//   ARGUS_DSN=… node scripts/trpc-load/client.mjs <server url> <work dir>
import fs from 'node:fs';
import path from 'node:path';
import { load, loadSdk, KINDS, SECRETS } from './lib.mjs';

const { createTRPCClient, httpBatchLink } = await load('@trpc/client');
const argus = await loadSdk('index');
const { instrumentHttp } = await loadSdk('http');

const [base, work] = process.argv.slice(2);
const USERS = Number(process.env.USERS ?? 24);
const BATCHES = Number(process.env.BATCHES ?? 6);

argus.init({ dsn: process.env.ARGUS_DSN, release: 'trpc-load-client@1.0.0', environment: 'e2e', captureProcessErrors: false, tracePropagationTargets: [base] });
// Every request becomes an event (the browser SDK sends each one; here the ring would hold them).
instrumentHttp({ sampleRate: 1, maxSentPerMinute: 1_000_000 });

/** Deterministic pseudo random numbers (mulberry32). */
function rng(seed) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let x = Math.imul(a ^ (a >>> 15), 1 | a);
    x = (x + Math.imul(x ^ (x >>> 7), 61 | x)) ^ x;
    return ((x ^ (x >>> 14)) >>> 0) / 4294967296;
  };
}

const random = rng(Number(process.env.SEED ?? 11));
const names = Object.keys(KINDS);
const plan = [];
const runs = [];
for (let u = 0; u < USERS; u++) {
  const user = `${u % 4 === 0 ? 'admin' : 'user'}${u}`;
  for (let b = 0; b < BATCHES; b++) {
    const batch = `${user}b${b}`;
    const size = 2 + Math.floor(random() * 5);
    const seen = { query: 0, mutation: 0 };
    const calls = [];
    for (let i = 0; i < size; i++) {
      const kind = names[Math.floor(random() * names.length)];
      const k = KINDS[kind];
      const cls = kind === 'forbidden' && user.startsWith('admin') ? 'ok' : k.cls;
      calls.push({ user, batch, kind, path: k.path, type: k.type, code: cls === 'ok' ? null : k.code, cls, tag: `${batch}c${i}`, index: seen[k.type]++, delay: Math.floor(random() * 25) });
    }
    plan.push(...calls);
    const api = createTRPCClient({ links: [httpBatchLink({ url: `${base}/api/trpc`, headers: { 'x-user': user } })] });
    const send = (c) => {
      const p = { tag: c.tag, delay: c.delay };
      switch (c.kind) {
        case 'ok':
          return api.ok.echo.query(p);
        case 'ledger':
          return api.ledger.post.mutate({ ...p, secret: SECRETS.inputSecret });
        case 'limit':
          return api.offer.limit.mutate(p);
        case 'forbidden':
          return api.secret.read.query(p);
        case 'invalid':
          return api.profile.update.mutate({ ...p, email: SECRETS.email, password: SECRETS.password });
        case 'ignored':
          return api.session.check.query(p);
      }
      throw new Error(c.kind);
    };
    // A page span around the batch, the subject of the client; the app captures what failed.
    runs.push(
      argus.runWithContext({ subject_id: `client-${user}` }, () =>
        argus.withSpan('page', {}, async () => {
          const settled = await Promise.allSettled(calls.map(send));
          settled.forEach((s, i) => {
            if (s.status === 'rejected') argus.captureException(s.reason, { attributes: { tag: calls[i].tag } });
          });
          return settled.map((s) => s.status);
        }),
      ),
    );
  }
}
const started = Date.now();
const outcomes = (await Promise.all(runs)).flat();
const ms = Date.now() - started;
await argus.flush({ timeoutMs: 60_000 });
fs.writeFileSync(path.join(work, 'plan.json'), JSON.stringify({ users: USERS, batches: BATCHES, ms, plan }, null, 1));
const failed = outcomes.filter((s) => s === 'rejected').length;
const health = await argus.getHealth();
console.log(`${USERS} users × ${BATCHES} batches = ${USERS * BATCHES} concurrent batches, ${plan.length} calls (${failed} failed) in ${ms} ms; SDK queue ${health?.queue_depth}, dropped ${JSON.stringify(health?.dropped)}`);

#!/usr/bin/env node
// Cost of the PostgreSQL integration per query (docs/adr/0016): the same round trips through
// the real `pg` driver against a local server, without and with `instrumentPg`.
//
//   pnpm --filter @getargus/node build
//   ARGUS_TEST_PG=postgres://postgres@127.0.0.1:54447/postgres node scripts/bench-dependency-overhead.mjs
//
// The instrumented runs are inside a request span (the realistic case: every successful query
// builds one event for the ring) and outside any context (statistics only). Events go to a
// transport that accepts and discards them.
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const sdkDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../packages/sdk-node');
const require = createRequire(path.join(sdkDir, 'package.json'));
const pg = require('pg');
const sdk = require('./dist/index.cjs');
const { instrumentPg } = require('./dist/pg.cjs');

const url = process.env.ARGUS_TEST_PG;
if (!url) {
  console.error('ARGUS_TEST_PG is not set');
  process.exit(2);
}
const ROUNDS = Number(process.env.ROUNDS ?? 7);
const QUERIES = Number(process.env.QUERIES ?? 4000);
const SQL = 'SELECT $1::int AS id, $2::text AS status, now() AS at';

const transport = { send: async (req) => ({ type: 'response', status: 200, response: { schema_version: 1, batch_id: req.batch.batch_id, results: req.batch.events.map((e) => ({ event_id: e.event_id, status: 'accepted' })) } }) };
sdk.init({ transport, captureProcessErrors: false, healthIntervalMs: 0 });

async function run(client, n) {
  const t0 = process.hrtime.bigint();
  for (let i = 0; i < n; i++) await client.query(SQL, [i, 'open']);
  return Number(process.hrtime.bigint() - t0) / n / 1000; // µs per query
}

const plain = new pg.Client({ connectionString: url });
await plain.connect();
// A second connection whose `query` is wrapped on the instance: the first stays untouched.
const wrapped = instrumentPg(new pg.Client({ connectionString: url }));
await wrapped.connect();

const median = (xs) => [...xs].sort((a, b) => a - b)[Math.floor(xs.length / 2)];
const results = { plain: [], inSpan: [], noContext: [] };
await run(plain, 500);
await run(wrapped, 500);
for (let r = 0; r < ROUNDS; r++) {
  // Interleaved, so drift of the machine hits every variant alike.
  results.plain.push(await run(plain, QUERIES));
  results.inSpan.push(await sdk.withSpan('GET /bench', { kind: 'server', root: true }, () => run(wrapped, QUERIES)));
  results.noContext.push(await run(wrapped, QUERIES));
}
await plain.end();
await wrapped.end();
sdk.close();

const base = median(results.plain);
const line = (name, xs) => `${name.padEnd(34)} median ${median(xs).toFixed(1)} µs/query   (+${(median(xs) - base).toFixed(1)} µs, ${(((median(xs) - base) / base) * 100).toFixed(1)} %)   runs: ${xs.map((x) => x.toFixed(0)).join(' ')}`;
console.log(`${ROUNDS} rounds × ${QUERIES} sequential queries, node ${process.version}, pg ${require('pg/package.json').version}`);
console.log(line('unwrapped', results.plain));
console.log(line('instrumented, inside a request span', results.inSpan));
console.log(line('instrumented, no context', results.noContext));

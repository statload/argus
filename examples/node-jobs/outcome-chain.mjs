// The application of the outcome scenario matrix (scripts/outcome-matrix/run.mjs, docs/adr/0039):
// payment callback → order job → order paid, with app-agnostic names. Two roles, two processes:
//
//   ROLE=api     an HTTP server (wrapHttpHandler). POST /payment/callback {orderId, amount} commits
//                the captured payment in PostgreSQL, enqueues the BullMQ job `orders/settle` and
//                says what must follow: orderPaid.expect(orderId, { amount }).
//   ROLE=worker  the BullMQ worker of `orders`: settles the order in PostgreSQL (state paid, total)
//                and, once the row is written, orderPaid.fulfil(orderId, { amount: total }, 'paid').
//
// Faults the scenarios inject (env, or per request in the callback body as `fault`):
//   skip_enqueue   the API commits and expects, but never enqueues the job (a missed `if`)
//   noop           the job completes without writing the order (an early return)
//   wrong_amount   the job writes a different total than the payment captured
//   expect_late_ms the API says what it expects only this long after enqueueing (the worker's
//                  fulfilment reaches Argus first: out of order)
// It prints `APP {json}` lines (listening, job events) for the driver.
//
// Env: ROLE, PORT (api), REDIS_PORT, APP_DATABASE_URL, ARGUS_DSN, ARGUS_HEALTH_MS, SPOOL_DIR.
import http from 'node:http';
import { Redis } from 'ioredis';

const env = process.env;
const ROLE = env.ROLE;
const fact = (o) => process.stdout.write(`APP ${JSON.stringify({ role: ROLE, ...o })}\n`);
const bullmq = await import('bullmq');
const argus = await import('@getargus/node');
const { instrumentBullmq } = await import('@getargus/node/bullmq');
const postgres = (await import('postgres')).default;

argus.init({
  dsn: env.ARGUS_DSN,
  release: 'shop@1.0.0',
  environment: 'matrix',
  healthIntervalMs: Number(env.ARGUS_HEALTH_MS ?? 0),
  ...(env.SPOOL_DIR ? { spoolDir: env.SPOOL_DIR } : {}),
});
instrumentBullmq(bullmq);
(await import('@getargus/node/redis')).instrumentRedis(Redis, { slowMs: 60_000 });

const sql = postgres(env.APP_DATABASE_URL, { max: 5, onnotice: () => {} });
const connection = { host: '127.0.0.1', port: Number(env.REDIS_PORT), maxRetriesPerRequest: null };
// One constant, imported by both sides in a real app (outcomes.ts).
const orderPaid = argus.defineOutcome('order.paid', { within: env.WITHIN ?? '5s', states: ['paid'], critical: true });

if (ROLE === 'api') {
  const queue = new bullmq.Queue('orders', { connection });
  const handler = argus.wrapHttpHandler(async (req, res) => {
    let body = '';
    for await (const chunk of req) body += chunk;
    const { orderId, amount, fault } = JSON.parse(body || '{}');
    await sql.begin(async (tx) => {
      await tx`INSERT INTO orders (id, state) VALUES (${orderId}, 'created') ON CONFLICT (id) DO NOTHING`;
      await tx`INSERT INTO payments (order_id, amount, state) VALUES (${orderId}, ${amount}, 'captured') ON CONFLICT (order_id) DO NOTHING`;
    });
    const expect = () => orderPaid.expect(orderId, { amount: String(amount) });
    const late = Number(fault === 'expect_late' ? (env.EXPECT_LATE_MS ?? 3000) : 0);
    if (!late) expect();
    if (fault !== 'skip_enqueue') {
      // jobId: a re-delivered callback enqueues nothing new (BullMQ deduplicates by id).
      await queue.add('settle', { orderId, fault }, { jobId: `settle-${orderId}`, attempts: 3, backoff: { type: 'fixed', delay: 200 } });
    }
    if (late) setTimeout(expect, late);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end('{"ok":true}');
  });
  const server = http.createServer((req, res) => {
    if (req.url === '/flush') {
      argus.flush(10_000).then((ok) => (res.writeHead(200), res.end(JSON.stringify({ flushed: ok }))));
      return;
    }
    handler(req, res).catch((e) => {
      res.writeHead(500);
      res.end(String(e?.message ?? e));
    });
  });
  server.listen(Number(env.PORT), '127.0.0.1', () => fact({ listening: Number(env.PORT) }));
} else {
  const worker = new bullmq.Worker(
    'orders',
    async (job) => {
      const { orderId, fault } = job.data;
      const [payment] = await sql`SELECT amount FROM payments WHERE order_id = ${orderId}`;
      if (fault === 'noop') return 'skipped'; // the silent break: completes, writes nothing
      const total = fault === 'wrong_amount' ? (Number(payment.amount) * 1.1).toFixed(2) : String(payment.amount);
      const [order] = await sql`UPDATE orders SET state = 'paid', total = ${total} WHERE id = ${orderId} RETURNING id, state, total`;
      if (order?.state === 'paid') orderPaid.fulfil(order.id, { amount: String(order.total) }, 'paid');
      return 'settled';
    },
    { connection, concurrency: 8 },
  );
  worker.on('completed', (job, rv) => fact({ event: 'completed', id: job.id, rv }));
  worker.on('failed', (job, err) => fact({ event: 'failed', id: job?.id, reason: err?.message }));
  await worker.waitUntilReady();
  fact({ ready: true });
  const stop = async () => {
    await worker.close();
    fact({ flushed: await argus.flush(10_000) });
    process.exit(0);
  };
  process.on('SIGTERM', () => void stop());
}

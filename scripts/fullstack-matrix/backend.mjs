// The backend the phone talks to in the full-stack matrix (scripts/fullstack-matrix/run.mjs): a
// real tRPC 11 router over HTTP batch (fetch adapter on node:http), real PostgreSQL through `pg`,
// two real Redis servers through ioredis (BullMQ's and a cache), a partner HTTP API, and a BullMQ
// producer whose jobs a separate worker process runs (jobs.mjs). Instrumented as the @getargus/node
// README says: tRPC middleware + onError with `classify` and `subject`, instrumentPg,
// instrumentRedis, instrumentHttp, instrumentBullmq.
//
// Env: ARGUS_DSN, PORT, APP_DATABASE_URL, QUEUE_REDIS_PORT, CACHE_REDIS_PORT, PARTNER_URL,
//      ARGUS_ENVIRONMENT, SPOOL_DIR (optional, the SDK's file spool), ARGUS_OFF=1 (no SDK).
// GET /__flush delivers what the SDK holds; GET /__health: SDK health + process memory.
import http from 'node:http';
import { load, loadJobs, loadSdk, SECRETS, sleep } from './lib.mjs';

const env = process.env;
const off = env.ARGUS_OFF === '1';
const { initTRPC, TRPCError } = await load('@trpc/server');
const { fetchRequestHandler } = await load('@trpc/server/adapters/fetch');
const { z } = await load('zod');
const pg = (await load('pg')).default;
const { Redis } = await load('ioredis');
const bullmq = await loadJobs('bullmq');

let argus;
let trpcMiddleware = () => (opts) => opts.next();
let trpcOnError;
let withJobTrace = (o) => o;
if (!off) {
  argus = await loadSdk('index');
  argus.init({
    dsn: env.ARGUS_DSN,
    release: 'fs-backend@1.0.0',
    environment: env.ARGUS_ENVIRONMENT ?? 'fullstack',
    captureProcessErrors: true,
    ...(env.SPOOL_DIR ? { spoolDir: env.SPOOL_DIR } : {}),
  });
  (await loadSdk('pg')).instrumentPg(pg);
  (await loadSdk('redis')).instrumentRedis(Redis);
  (await loadSdk('http')).instrumentHttp({ ignoreUrls: [/\/__/] });
  const b = await loadSdk('bullmq');
  b.instrumentBullmq(bullmq);
  // Producer side (README): the job carries the trace of the request that enqueued it.
  withJobTrace = b.withJobTrace;
  const t = await loadSdk('trpc');
  trpcMiddleware = t.createTrpcMiddleware;
  trpcOnError = t.createTrpcOnError;
}

/** A rule of the business said no: an outcome the app expects, not a defect. */
class BusinessRuleError extends Error {
  name = 'BusinessRuleError';
}
class OrderRejectedError extends BusinessRuleError {
  name = 'OrderRejectedError';
}
class StockExhaustedError extends Error {
  name = 'StockExhaustedError';
}
class PartnerUnavailableError extends Error {
  name = 'PartnerUnavailableError';
}

const options = {
  // The pseudonymous user id the session resolved, never the e-mail or the token.
  subject: (ctx) => ctx.userId,
  classify: (error) => (error.cause instanceof BusinessRuleError ? 'expected' : undefined),
};

const db = new pg.Pool({ connectionString: env.APP_DATABASE_URL, max: 6, application_name: 'fs-backend' });
const admin = new pg.Pool({ connectionString: env.APP_DATABASE_URL, max: 1, application_name: 'fs-admin' });
await db.query(`CREATE TABLE IF NOT EXISTS fs_listings (id int PRIMARY KEY, title text NOT NULL, stock int NOT NULL)`);
await db.query(`CREATE TABLE IF NOT EXISTS fs_accounts (id serial PRIMARY KEY, email text UNIQUE NOT NULL)`);
await db.query(`INSERT INTO fs_listings VALUES (1, 'Lamp', 3), (2, 'Chair', 0) ON CONFLICT DO NOTHING`);
await db.query(`INSERT INTO fs_accounts (email) VALUES ('${SECRETS.email}') ON CONFLICT DO NOTHING`);

const queueConn = { host: '127.0.0.1', port: Number(env.QUEUE_REDIS_PORT), maxRetriesPerRequest: null };
const cache = new Redis({ host: '127.0.0.1', port: Number(env.CACHE_REDIS_PORT), maxRetriesPerRequest: 1, enableOfflineQueue: false, connectTimeout: 500, retryStrategy: () => 500 });
cache.on('error', () => {}); // the outage is the scenario; ioredis would print every reconnect
const queue = new bullmq.Queue('fs-jobs', { connection: queueConn });

const JOBS = {
  retry_ok: { attempts: 3, backoff: { type: 'fixed', delay: 300 } },
  exhaust: { attempts: 3, backoff: { type: 'fixed', delay: 300 } },
  stall: { attempts: 2 },
  long: { attempts: 2 },
  delayed: { attempts: 1, delay: 15_000 },
};

const flaky = new Map();
const t = initTRPC.context().create();
const procedure = t.procedure.use(trpcMiddleware(options));

const router = t.router({
  listing: t.router({
    get: procedure.input(z.object({ id: z.number().int() })).query(async ({ input }) => {
      const { rows } = await db.query('SELECT id, title, stock FROM fs_listings WHERE id = $1', [input.id]);
      return rows[0] ?? null;
    }),
  }),
  search: t.router({
    // A GET query: tRPC puts the input (here an e-mail address) into the URL.
    find: procedure.input(z.object({ q: z.string() })).query(({ input }) => ({ hits: 0, q: input.q.length })),
  }),
  profile: t.router({
    update: procedure
      .input(z.object({ email: z.email(), phone: z.string().regex(/^\+90 5\d\d \d{3} \d\d \d\d$/), tckn: z.string().length(11), password: z.string().min(40) }))
      .mutation(() => ({ ok: true })),
  }),
  account: t.router({
    me: procedure.query(({ ctx }) => {
      if (!ctx.userId) throw new TRPCError({ code: 'UNAUTHORIZED', message: 'session expired' });
      return { id: ctx.userId };
    }),
  }),
  order: t.router({
    place: procedure.input(z.object({ listing: z.number().int(), qty: z.number().int() })).mutation(async ({ input }) => {
      const { rows } = await db.query('SELECT stock FROM fs_listings WHERE id = $1', [input.listing]);
      const stock = rows[0]?.stock ?? 0;
      if (input.qty > stock) {
        throw new OrderRejectedError(`order of ${input.qty} rejected for ${SECRETS.email}`, {
          cause: new StockExhaustedError(`listing ${input.listing} has ${stock} left`),
        });
      }
      return { ok: true };
    }),
  }),
  report: t.router({
    build: procedure.query(() => {
      const totals = undefined;
      return totals.revenue; // TypeError: an unexpected server error
    }),
  }),
  flaky: t.router({
    ping: procedure.input(z.object({ key: z.string(), fail: z.number().int() })).query(({ input }) => {
      const n = (flaky.get(input.key) ?? 0) + 1;
      flaky.set(input.key, n);
      if (n <= input.fail) throw new Error(`flaky upstream (attempt ${n})`);
      return { attempt: n };
    }),
  }),
  slow: t.router({
    wait: procedure.input(z.object({ ms: z.number().int() })).query(async ({ input, signal }) => {
      await new Promise((resolve) => {
        const timer = setTimeout(resolve, input.ms);
        signal?.addEventListener('abort', () => (clearTimeout(timer), resolve()));
      });
      return { waited: input.ms };
    }),
  }),
  db: t.router({
    timeout: procedure.query(async () => {
      const client = await db.connect();
      try {
        await client.query('BEGIN');
        await client.query('SET LOCAL statement_timeout = 150');
        // A literal and a parameter that are personal data: neither may reach Argus.
        await client.query(`SELECT pg_sleep(1), '${SECRETS.phone}' AS contact, $1::text AS tckn`, [SECRETS.tckn]);
      } finally {
        await client.query('ROLLBACK').catch(() => {});
        client.release();
      }
    }),
    unique: procedure.mutation(async () => {
      await db.query(`INSERT INTO fs_accounts (email) VALUES ('${SECRETS.email}')`);
    }),
    lost: procedure.query(async () => {
      const client = await db.connect();
      client.on('error', () => {}); // the pool's idle-error path; the query's own rejection is the scenario
      const { rows } = await client.query('SELECT pg_backend_pid() AS pid');
      setTimeout(() => void admin.query('SELECT pg_terminate_backend($1)', [rows[0].pid]).catch(() => {}), 300);
      try {
        await client.query('SELECT pg_sleep(3)');
      } finally {
        client.release(true);
      }
    }),
  }),
  cache: t.router({
    wrongtype: procedure.mutation(async () => {
      const key = `fs:cart:${SECRETS.phoneDigits}`;
      await cache.set(key, 'x');
      await cache.lpush(key, 'y'); // WRONGTYPE
    }),
    read: procedure.query(async () => ({ v: await cache.get('fs:banner') })),
  }),
  partner: t.router({
    quote: procedure.input(z.object({ mode: z.enum(['ok', '503', 'reset', 'hang']) })).query(async ({ input }) => {
      let res;
      try {
        res = await fetch(`${env.PARTNER_URL}/quote/${input.mode}?email=${encodeURIComponent(SECRETS.email)}`, {
          headers: { authorization: SECRETS.bearer },
          signal: AbortSignal.timeout(1500),
        });
      } catch (err) {
        throw new PartnerUnavailableError('quote service unreachable', { cause: err });
      }
      if (!res.ok) throw new PartnerUnavailableError(`quote service answered ${res.status}`);
      return res.json();
    }),
  }),
  job: t.router({
    start: procedure.input(z.object({ kind: z.enum(Object.keys(JOBS)), tag: z.string() })).mutation(async ({ input }) => {
      const job = await queue.add(input.kind, { kind: input.kind, tag: input.tag, contact: SECRETS.email }, withJobTrace({ jobId: `${input.kind}-${input.tag}`, ...JOBS[input.kind] }));
      return { id: job.id };
    }),
    status: procedure.input(z.object({ id: z.string() })).query(async ({ input }) => {
      const job = await queue.getJob(input.id);
      return { state: job ? await job.getState() : 'missing', attemptsMade: job?.attemptsMade ?? 0, failedReason: job?.failedReason ?? null };
    }),
  }),
});

const TOKENS = new Map([[SECRETS.bearer, 'user-fs-1']]);
const fetchHandler = (req) =>
  fetchRequestHandler({
    endpoint: '/trpc',
    req,
    router,
    createContext: () => ({ userId: TOKENS.get(req.headers.get('authorization') ?? '') }),
    ...(trpcOnError ? { onError: trpcOnError(options) } : {}),
  });
const handler = argus ? argus.wrapFetchHandler(fetchHandler, { route: '/trpc/[trpc]' }) : fetchHandler;

const port = Number(env.PORT);
const latencies = [];
const server = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url ?? '/', `http://127.0.0.1:${port}`);
    if (url.pathname === '/__flush') {
      const end = Date.now() + 60_000;
      let h = await argus?.getHealth();
      while (h && h.queue_depth > 0 && Date.now() < end) {
        await argus.flush({ timeoutMs: 20_000, ignoreBackoff: true });
        h = await argus.getHealth();
        if (h && h.queue_depth > 0) await sleep(250);
      }
      res.end(JSON.stringify({ queue_depth: h?.queue_depth, delivered: h?.delivered, dropped: h?.dropped }));
      return;
    }
    if (url.pathname === '/__health') {
      const h = await argus?.getHealth();
      const m = process.memoryUsage();
      res.end(JSON.stringify({ health: h, rss: m.rss, heap: m.heapUsed, latencies: latencies.splice(0) }));
      return;
    }
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const headers = new Headers();
    for (const [k, v] of Object.entries(req.headers)) if (typeof v === 'string') headers.set(k, v);
    const method = req.method ?? 'GET';
    const t0 = performance.now();
    const response = await handler(new Request(url, { method, headers, body: method === 'GET' ? undefined : Buffer.concat(chunks) }));
    const body = Buffer.from(await response.arrayBuffer());
    latencies.push(Math.round(performance.now() - t0));
    if (latencies.length > 10_000) latencies.splice(0, 5_000);
    res.writeHead(response.status, Object.fromEntries(response.headers));
    res.end(body);
  } catch (e) {
    console.error('bridge failed', e);
    res.statusCode = 500;
    res.end();
  }
});
server.listen(port, '127.0.0.1', () => console.log(`BACKEND listening ${port}`));
for (const sig of ['SIGTERM', 'SIGINT']) {
  process.on(sig, async () => {
    server.close();
    await argus?.flush(5000);
    process.exit(0);
  });
}

// The application of the G10 fault matrix (scripts/bullmq-matrix/run.mjs). One process: a BullMQ
// worker and, depending on the scenario, its producer. It prints what IT observes — job events,
// final states, attempt counters, listener counts — as `APP {json}` lines, so the driver can
// compare a run without Argus (ARGUS_OFF=1) with a run with Argus: the application's behaviour
// must be identical. Argus itself delivers over HTTP to the DSN (the driver's recording ingest).
//
// Env: SCENARIO, ROLE (main | producer | worker), BULLMQ (5 | 6), MODE (auto | explicit),
// REDIS_PORT, QUEUE, ARGUS_DSN, ARGUS_OFF, APP_DATABASE_URL, APP_ERROR_LISTENER, SIGTERM_HANDLER.
import { Redis } from 'ioredis';

const env = process.env;
const S = env.SCENARIO;
const ROLE = env.ROLE ?? 'main';
const off = env.ARGUS_OFF === '1';
const bullmq = await import(env.BULLMQ === '6' ? 'bullmq6' : 'bullmq');
const { Queue, Worker, UnrecoverableError, DelayedError } = bullmq;
const connection = { host: '127.0.0.1', port: Number(env.REDIS_PORT), maxRetriesPerRequest: null };
const queueName = env.QUEUE;
const fact = (o) => process.stdout.write(`APP ${JSON.stringify({ role: ROLE, ...o })}\n`);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

let argus;
let wrap = (fn) => fn;
let observeWorker = () => {};
let jobTrace = (opts) => opts;
let inRequest = (name, fn) => fn();
let postgresjs;
// Monitor tolerances of the scheduled jobs (`{ graceSeconds, maxRuntimeSeconds }`), or just on.
const monitor = env.MONITOR ? JSON.parse(env.MONITOR) : true;
if (!off) {
  argus = await import('@getargus/node');
  const b = await import('@getargus/node/bullmq');
  argus.init({ dsn: env.ARGUS_DSN, release: 'jobs@1.0.0', environment: 'matrix', healthIntervalMs: 0, ...(env.SPOOL_DIR ? { spoolDir: env.SPOOL_DIR } : {}) });
  (await import('@getargus/node/redis')).instrumentRedis(Redis, { slowMs: 60_000 });
  inRequest = (name, fn) => argus.withSpan(name, { kind: 'server', root: true }, fn);
  if (env.MODE === 'explicit') {
    wrap = (fn) => b.wrapProcessor(fn, { monitor });
    observeWorker = (w) => b.instrumentWorker(w, { monitor });
    jobTrace = b.withJobTrace;
  } else {
    b.instrumentBullmq(bullmq, { monitor });
  }
}
if (env.APP_DATABASE_URL) {
  postgresjs = (await import('postgres')).default;
}

async function finish(worker, queue, extra = {}) {
  await worker?.close();
  await queue?.close();
  if (argus) {
    (await import('@getargus/node/redis')).flushDependencyStats();
    fact({ flushed: await argus.flush(5000) });
  }
  fact({ done: true, ...extra });
  process.exit(0);
}

function makeWorker(processor, opts = {}) {
  const worker = new Worker(queueName, wrap(processor), { connection, ...opts });
  observeWorker(worker);
  if (env.APP_ERROR_LISTENER === '1') worker.on('error', (err) => fact({ app_error_listener: String(err?.code ?? err?.message ?? err) }));
  worker.on('active', (job) => fact({ event: 'active', id: job.id, attemptsMade: job.attemptsMade, attemptsStarted: job.attemptsStarted, stalledCounter: job.stalledCounter }));
  worker.on('completed', (job, rv) => fact({ event: 'completed', id: job.id, attemptsMade: job.attemptsMade, returnvalue: rv }));
  worker.on('failed', (job, err) => fact({ event: 'failed', id: job?.id, attemptsMade: job?.attemptsMade, reason: err?.message, finished: typeof job?.finishedOn === 'number' }));
  worker.on('stalled', (id) => fact({ event: 'stalled', id }));
  fact({ listeners: { error: worker.listenerCount('error'), failed: worker.listenerCount('failed'), stalled: worker.listenerCount('stalled') } });
  return worker;
}

const queue = new Queue(queueName, { connection });
const runs = new Map();
const count = (id) => {
  const n = (runs.get(id) ?? 0) + 1;
  runs.set(id, n);
  return n;
};

switch (S) {
  case 'retry_success': {
    const worker = makeWorker(async (job) => {
      if (count(job.id) < 3) throw new Error(`transient failure ${runs.get(job.id)}`);
      return 'ok';
    });
    worker.on('completed', () => void finish(worker, queue));
    // Queued inside a request: plain `queue.add` (auto: the producer patch links it), `withJobTrace` (explicit).
    await inRequest('POST /signup', () => queue.add('send', { to: 'needle-data@example.com' }, jobTrace({ jobId: 'job-retry', attempts: 3, backoff: { type: 'fixed', delay: 100 } })));
    break;
  }
  case 'exhausted': {
    const worker = makeWorker(async () => {
      throw new Error('smtp down');
    });
    worker.on('failed', (job) => {
      if (job && job.attemptsMade >= 2) void finish(worker, queue);
    });
    await queue.add('send', { secret: 'needle-data' }, { jobId: 'job-exhausted', attempts: 2, backoff: { type: 'exponential', delay: 100 } });
    break;
  }
  case 'unrecoverable': {
    const worker = makeWorker(async () => {
      throw new UnrecoverableError('card declined for good');
    });
    worker.on('failed', () => void finish(worker, queue));
    await queue.add('charge', {}, { jobId: 'job-unrecoverable', attempts: 3 });
    break;
  }
  case 'delayed': {
    // A delayed job, and a processor that postpones itself once (moveToDelayed + DelayedError).
    const worker = makeWorker(async (job, token) => {
      if (count(job.id) === 1) {
        await job.moveToDelayed(Date.now() + 200, token);
        throw new DelayedError();
      }
      return 'later';
    });
    worker.on('completed', () => void finish(worker, queue));
    await queue.add('remind', {}, { jobId: 'job-delayed', delay: 300, attempts: 2 });
    break;
  }
  case 'stalled': {
    // ROLE=producer adds one long job; ROLE=worker processes it. The driver SIGKILLs the first
    // worker while the job is active and starts a second one, which finds the job stalled.
    if (ROLE === 'producer') {
      await queue.add('report', {}, { jobId: 'job-stalled', attempts: 2 });
      await queue.close();
      fact({ done: true });
      process.exit(0);
    }
    const worker = makeWorker(
      async () => {
        await sleep(Number(env.JOB_MS ?? 1500));
        return 'survived';
      },
      { lockDuration: 1000, stalledInterval: 500, maxStalledCount: Number(env.MAX_STALLED ?? 1) },
    );
    worker.on('completed', () => void finish(worker, queue));
    worker.on('failed', () => void finish(worker, queue));
    break;
  }
  case 'redis_outage': {
    // The driver stops Redis after `ready`, restarts it, and the producer side adds a job then.
    const worker = makeWorker(async () => 'after outage');
    await worker.waitUntilReady();
    fact({ ready: true });
    process.on('SIGUSR2', async () => {
      try {
        await queue.add('after', {}, { jobId: 'job-after-outage' });
      } catch (err) {
        fact({ add_failed: String(err?.message) });
      }
    });
    worker.on('completed', () => void finish(worker, queue));
    break;
  }
  case 'scheduler':
  case 'scheduler_overlap': {
    const overlap = S === 'scheduler_overlap';
    const every = 1000; // monitors take whole seconds
    const worker = makeWorker(
      async () => {
        await sleep(overlap ? 2500 : 50);
        return 'tick';
      },
      { concurrency: overlap ? 3 : 1 },
    );
    let done = 0;
    worker.on('completed', () => {
      if (++done === 3) void queue.removeJobScheduler('tick').then(() => finish(worker, queue));
    });
    await queue.upsertJobScheduler('tick', { every }, { name: 'tick', opts: { attempts: 1 } });
    break;
  }
  case 'pg_timeout': {
    // A statement timeout inside a job, through Drizzle on postgres.js.
    const { drizzle } = await import('drizzle-orm/postgres-js');
    const { sql: dsql } = await import('drizzle-orm');
    const sql = postgresjs(env.APP_DATABASE_URL, { max: 1, onnotice: () => {} });
    if (!off) (await import('@getargus/node/postgres')).instrumentPostgres(sql);
    const db = drizzle(sql);
    const worker = makeWorker(async () => {
      await db.execute(dsql`SET statement_timeout = 100`);
      await db.execute(dsql`SELECT pg_sleep(${2}), ${'needle-param'}::text`);
    });
    worker.on('failed', async (job) => {
      if (job && job.attemptsMade >= 2) {
        await sql.end();
        void finish(worker, queue);
      }
    });
    await queue.add('report', {}, { jobId: 'job-pg', attempts: 2, backoff: { type: 'fixed', delay: 50 } });
    break;
  }
  case 'redis_command': {
    // A Redis command error inside a job, on the application's own ioredis connection.
    const redis = new Redis(connection);
    const worker = makeWorker(async () => {
      await redis.set('cart:needle-key-42:items', 'x');
      await redis.lpush('cart:needle-key-42:items', 'y'); // WRONGTYPE
    });
    worker.on('failed', async () => {
      redis.disconnect();
      void finish(worker, queue);
    });
    await queue.add('cart', {}, { jobId: 'job-redis', attempts: 1 });
    break;
  }
  case 'sigterm': {
    // The driver sends SIGTERM while a job is active. With SIGTERM_HANDLER=1 the application
    // closes the worker gracefully; without, Node's default (terminated by the signal).
    const worker = makeWorker(async () => {
      fact({ processing: true });
      await sleep(800);
      return 'finished during shutdown';
    });
    if (env.SIGTERM_HANDLER === '1') {
      process.on('SIGTERM', async () => {
        fact({ sigterm: true });
        await worker.close();
        await queue.close();
        if (argus) await argus.flush(3000);
        process.exit(0);
      });
    }
    await queue.add('long', {}, { jobId: 'job-sigterm' });
    break;
  }
  case 'manual_retry': {
    // A failed job retried by hand: what is the attempt number of the re-run?
    const worker = makeWorker(async (job) => {
      if (count(job.id) <= 2) throw new Error('down');
      return 'ok on manual retry';
    });
    worker.on('failed', async (job) => {
      if (job && job.attemptsMade >= 2 && runs.get(job.id) === 2) await job.retry('failed');
    });
    worker.on('completed', () => void finish(worker, queue));
    await queue.add('send', {}, { jobId: 'job-manual', attempts: 2 });
    break;
  }
  default:
    throw new Error(`unknown scenario ${S}`);
}

// The BullMQ worker process of the full-stack matrix: runs the jobs the backend's `job.start`
// procedure enqueued for a tap on the phone, plus a scheduled job with monitor check-ins. Two of
// these run at once (WORKER=a|b) so a stalled or killed job is picked up by the other.
// Prints `APP {json}` lines (job events) for the driver.
// Env: ARGUS_DSN, QUEUE_REDIS_PORT, APP_DATABASE_URL, PARTNER_URL, WORKER, ARGUS_ENVIRONMENT,
//      SCHEDULE_EVERY_MS (the scheduled job's interval; the driver sets it), ARGUS_OFF=1.
import { load, loadJobs, loadSdk, SECRETS, sleep } from './lib.mjs';

const env = process.env;
const off = env.ARGUS_OFF === '1';
const bullmq = await loadJobs('bullmq');
const pg = (await load('pg')).default;
const { Redis } = await load('ioredis');
const fact = (o) => process.stdout.write(`APP ${JSON.stringify({ worker: env.WORKER, ...o })}\n`);

let argus;
if (!off) {
  argus = await loadSdk('index');
  argus.init({ dsn: env.ARGUS_DSN, release: 'fs-jobs@1.0.0', environment: env.ARGUS_ENVIRONMENT ?? 'fullstack' });
  (await loadSdk('pg')).instrumentPg(pg);
  (await loadSdk('redis')).instrumentRedis(Redis);
  (await loadSdk('http')).instrumentHttp();
  (await loadSdk('bullmq')).instrumentBullmq(bullmq, { monitor: { graceSeconds: 0 } });
}

class PartnerUnavailableError extends Error {
  name = 'PartnerUnavailableError';
}

const db = new pg.Pool({ connectionString: env.APP_DATABASE_URL, max: 2, application_name: `fs-jobs-${env.WORKER}` });
const connection = { host: '127.0.0.1', port: Number(env.QUEUE_REDIS_PORT), maxRetriesPerRequest: null };

function busy(ms) {
  const until = Date.now() + ms;
  while (Date.now() < until);
}

async function processor(job) {
  fact({ event: 'start', id: job.id, name: job.name, attempt: job.attemptsMade + 1 });
  switch (job.name) {
    case 'retry_ok':
      await db.query('SELECT 1');
      if (job.attemptsMade < 2) throw new Error(`mail relay busy (attempt ${job.attemptsMade + 1})`);
      return 'sent';
    case 'exhaust': {
      let res;
      try {
        res = await fetch(`${env.PARTNER_URL}/quote/503?contact=${encodeURIComponent(SECRETS.email)}`, { signal: AbortSignal.timeout(1500) });
      } catch (err) {
        throw new PartnerUnavailableError('invoice partner unreachable', { cause: err });
      }
      throw new PartnerUnavailableError(`invoice partner answered ${res.status}`);
    }
    case 'stall':
      // The event loop is blocked longer than the lock: the lock is not renewed, the other
      // worker moves the job back (stalled).
      busy(Number(env.STALL_MS ?? 7000));
      return 'finished late';
    case 'long':
      await sleep(Number(env.LONG_MS ?? 8000));
      return 'long done';
    case 'delayed':
      return 'reminded';
    case 'tick':
      await db.query('SELECT 1');
      return 'tick';
    default:
      throw new Error(`unknown job ${job.name}`);
  }
}

const worker = new bullmq.Worker('fs-jobs', processor, { connection, concurrency: 1, lockDuration: 2000, stalledInterval: 1000, maxStalledCount: 1 });
worker.on('completed', (job) => fact({ event: 'completed', id: job.id, attemptsMade: job.attemptsMade }));
worker.on('failed', (job, err) => fact({ event: 'failed', id: job?.id, attemptsMade: job?.attemptsMade, reason: err?.message }));
worker.on('stalled', (id) => fact({ event: 'stalled', id }));
worker.on('error', (err) => fact({ event: 'error', message: String(err?.message ?? err) }));
await worker.waitUntilReady();
if (env.SCHEDULE_EVERY_MS) {
  const queue = new bullmq.Queue('fs-jobs', { connection });
  await queue.upsertJobScheduler('fs-tick', { every: Number(env.SCHEDULE_EVERY_MS) }, { name: 'tick', opts: { attempts: 1 } });
  await queue.close();
}
fact({ ready: true, pid: process.pid });

// The driver asks for delivery at the end of a scenario (the SDK otherwise sends on its own schedule).
process.on('SIGUSR2', () => {
  void (async () => {
    (await loadSdk('redis')).flushDependencyStats?.();
    fact({ flushed: await argus?.flush(10_000) });
  })();
});

for (const sig of ['SIGTERM', 'SIGINT']) {
  process.on(sig, async () => {
    await worker.close();
    await argus?.flush(5000);
    fact({ stopped: true });
    process.exit(0);
  });
}

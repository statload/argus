// BullMQ worker: one job that fails on every attempt (2 attempts → retries exhausted), one that succeeds.
import { Queue, Worker } from 'bullmq';
import { init, flush } from '@argus-sdk/node';
import { instrumentWorker, withJobTrace, wrapProcessor } from '@argus-sdk/node/bullmq';
import { sendReceipt } from './mail';

const connection = { host: '127.0.0.1', port: Number(process.env.REDIS_PORT ?? 6390) };
const queueName = `mail-${process.env.RUN_ID ?? 'x'}`;

init({ dsn: process.env.ARGUS_DSN!, release: 'worker@1.0.0', environment: 'e2e', artifactSetId: process.env.ARGUS_WORKER_ARTIFACT_SET_ID });

const queue = new Queue(queueName, { connection });
const worker = new Worker(
  queueName,
  wrapProcessor(async (job: { name: string; data: { orderId: string } }) => {
    if (job.name === 'receipt') await sendReceipt(job.data.orderId);
    return 'ok';
  }) as never,
  { connection },
);
instrumentWorker(worker as never);

let settled = 0;
const finish = async () => {
  if (++settled < 2) return;
  await flush(5000);
  await worker.close();
  await queue.close();
  console.log('worker-done');
  process.exit(0);
};
worker.on('completed', () => void finish());
worker.on('failed', (job, _err) => {
  if (job && job.attemptsMade >= (job.opts.attempts ?? 1)) void finish();
});

await queue.add('receipt', { orderId: 'O-9', secretNote: 'job data must never be captured' }, withJobTrace({ attempts: 2, backoff: { type: 'fixed', delay: 200 } }));
await queue.add('noop', { orderId: 'O-10' }, withJobTrace({ attempts: 1 }));

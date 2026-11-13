// BullMQ worker: one job that fails. Runs its TypeScript directly (Node strips the types).
import { Queue, Worker } from 'bullmq';
import { sendReceipt } from './mail.ts';

const connection = { host: '127.0.0.1', port: Number(process.env.REDIS_PORT ?? 6379) };
const queueName = process.env.QUEUE_NAME ?? 'mail';

const queue = new Queue(queueName, { connection });
const worker = new Worker(
  queueName,
  async (job: { data: { orderId: string } }) => {
    await sendReceipt(job.data.orderId);
  },
  { connection },
);

worker.on('failed', (job) => console.log(`job ${job?.id} failed`));
await queue.add('receipt', { orderId: 'O-1' }, { attempts: 1 });
console.log('worker ready');

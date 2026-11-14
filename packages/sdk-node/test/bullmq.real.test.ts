/**
 * The producer side of `instrumentBullmq` against REAL BullMQ (5 and 6, the copies installed for
 * examples/node-jobs) and a `redis-server` started here on a private port: a job queued inside a
 * request with plain `queue.add` / `addBulk` / `FlowProducer.add` is linked to that request, the
 * caller's options are not changed, and nothing is added without a span. Skips, visibly, when
 * redis-server or the example's BullMQ is not available.
 */
import { execFileSync, spawn, type ChildProcess } from 'node:child_process';
import { createRequire } from 'node:module';
import net, { type AddressInfo } from 'node:net';
import { fileURLToPath } from 'node:url';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { formatTraceparent } from '@getargus/core';
import { instrumentBullmq, withJobTrace } from '../src/bullmq';
import { withSpan } from '../src/index';
import { makeClient } from './util';

type Ev = Record<string, any>;
const requireApp = createRequire(fileURLToPath(new URL('../../../examples/node-jobs/package.json', import.meta.url)));
const load = (name: string): any => {
  try {
    return requireApp(name);
  } catch {
    return undefined;
  }
};
const majors = [['5', load('bullmq')], ['6', load('bullmq6')]] as const;
function hasRedisServer(): boolean {
  try {
    execFileSync('redis-server', ['--version'], { stdio: 'ignore' });
    return true;
  } catch {
    return false;
  }
}
const available = hasRedisServer() && majors.every(([, m]) => m);

let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => current?.client.close());

describe.skipIf(!available)('instrumentBullmq producer side, real BullMQ against a real redis-server', () => {
  let server: ChildProcess;
  let port = 0;
  beforeAll(async () => {
    const s = net.createServer();
    await new Promise<void>((resolve) => s.listen(0, '127.0.0.1', resolve));
    port = (s.address() as AddressInfo).port;
    await new Promise((resolve) => s.close(resolve));
    server = spawn('redis-server', ['--port', String(port), '--bind', '127.0.0.1', '--save', '', '--appendonly', 'no'], { stdio: 'ignore' });
    for (let i = 0; i < 200; i++) {
      const up = await new Promise<boolean>((resolve) => {
        const c = net.connect(port, '127.0.0.1', () => (c.destroy(), resolve(true)));
        c.on('error', () => resolve(false));
      });
      if (up) return;
      await new Promise((r) => setTimeout(r, 25));
    }
    throw new Error('redis-server did not start');
  });
  afterAll(() => {
    server?.kill('SIGKILL');
  });

  describe.each(majors)('BullMQ %s', (major, bullmq) => {
    const connection = () => ({ host: '127.0.0.1', port, maxRetriesPerRequest: null });
    let n = 0;

    /** Queues `jobs` through `enqueue`, runs them through a patched worker; the attempt spans and stored jobs. */
    async function run(count: number, enqueue: (queue: any, flows: any) => Promise<unknown>) {
      current = makeClient();
      const off = instrumentBullmq(bullmq);
      const name = `link-${major}-${++n}`;
      const queue = new bullmq.Queue(name, { connection: connection() });
      const flows = new bullmq.FlowProducer({ connection: connection() });
      let done = 0;
      let allDone!: () => void;
      const finished = new Promise<void>((r) => (allDone = r));
      const worker = new bullmq.Worker(name, async () => 'ok', { connection: connection() });
      worker.on('completed', () => ++done === count && allDone());
      try {
        await enqueue(queue, flows);
        await finished;
        const stored = await queue.getJobs(['completed']);
        const spans = (await current.events()).filter((e: Ev) => e.kind === 'span' && e.span?.kind === 'consumer');
        return { spans, stored: stored.map((j: any) => j.opts.telemetry?.metadata) as (string | undefined)[] };
      } finally {
        await worker.close();
        await flows.close();
        await queue.obliterate({ force: true });
        await queue.close();
        off();
      }
    }

    async function inRequest<T>(fn: () => Promise<T>) {
      let tp = '';
      let span = { trace: '', id: '' };
      await withSpan('POST /signup', { kind: 'server', root: true }, async (s) => {
        span = { trace: s.trace_id, id: s.span_id };
        tp = formatTraceparent({ trace_id: s.trace_id, span_id: s.span_id });
        await fn();
      });
      return { tp, span };
    }

    it('plain queue.add inside a request: the attempt span is linked to the request; the caller\'s options unchanged', async () => {
      const opts = { attempts: 2, jobId: `j-${major}` };
      let req!: Awaited<ReturnType<typeof inRequest>>;
      const { spans, stored } = await run(1, async (queue) => {
        req = await inRequest(() => queue.add('welcome', { to: 'x' }, opts));
      });
      expect(opts).toEqual({ attempts: 2, jobId: `j-${major}` });
      expect(stored).toEqual([req.tp]);
      expect(spans).toHaveLength(1);
      expect(spans[0]).toMatchObject({ trace_id: req.span.trace, parent_span_id: req.span.id, attributes: { job_id: `j-${major}` } });
    });

    it('addBulk inside a request: every job linked; the caller\'s entries unchanged', async () => {
      const jobs = [{ name: 'a', data: {}, opts: { attempts: 1 } }, { name: 'b', data: {} }];
      const before = structuredClone(jobs);
      let req!: Awaited<ReturnType<typeof inRequest>>;
      const { spans, stored } = await run(2, async (queue) => {
        req = await inRequest(() => queue.addBulk(jobs));
      });
      expect(jobs).toEqual(before);
      expect(stored).toEqual([req.tp, req.tp]);
      expect(spans.map((s: Ev) => [s.trace_id, s.parent_span_id])).toEqual([[req.span.trace, req.span.id], [req.span.trace, req.span.id]]);
    });

    it('FlowProducer.add inside a request: parent and child linked', async () => {
      let req!: Awaited<ReturnType<typeof inRequest>>;
      const { spans, stored } = await run(2, async (queue, flows) => {
        req = await inRequest(() => flows.add({ name: 'parent', queueName: queue.name, children: [{ name: 'child', queueName: queue.name, data: {} }] }));
      });
      expect(stored).toEqual([req.tp, req.tp]);
      expect(spans.every((s: Ev) => s.trace_id === req.span.trace && s.parent_span_id === req.span.id)).toBe(true);
    });

    it('no span: no trace fields', async () => {
      const { spans, stored } = await run(1, (queue) => queue.add('nightly', {}, { attempts: 1 }));
      expect(stored).toEqual([undefined]);
      expect(spans[0].parent_span_id).toBeUndefined();
    });

    it('withJobTrace with the patch on: the same single trace', async () => {
      let req!: Awaited<ReturnType<typeof inRequest>>;
      const { spans, stored } = await run(1, async (queue) => {
        req = await inRequest(() => queue.add('welcome', {}, withJobTrace({ attempts: 1 })));
      });
      expect(stored).toEqual([req.tp]);
      expect(spans).toHaveLength(1);
      expect(spans[0]).toMatchObject({ trace_id: req.span.trace, parent_span_id: req.span.id });
    });
  });
});

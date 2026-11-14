import { EventEmitter } from 'node:events';
import { afterEach, describe, expect, it } from 'vitest';
import { captureException, formatTraceparent, setClient, track } from '@getargus/core';
import { executionId, instrumentBullmq, instrumentWorker, withJobTrace, wrapProcessor, type JobLike } from '../src/bullmq';
import { getContext, runWithContext, setContext, startSpan, withSpan, wrapHttpHandler } from '../src/index';
import { createOnRequestError } from '../src/next';
import { createTrpcMiddleware, createTrpcOnError } from '../src/trpc';
import { makeClient } from './util';

const TP = '00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01';
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => current?.client.close());
const fresh = () => (current = makeClient());

class TRPCError extends Error {
  code: string;
  constructor(code: string, message: string, cause?: unknown) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'TRPCError';
    this.code = code;
  }
}

describe('AsyncLocalStorage context', () => {
  it('parallel requests never see each other; no global mutable user', async () => {
    const { events } = fresh();
    const request = (user: string, delay: number) =>
      runWithContext({ subject_id: user, request_id: `req-${user}`, attributes: { tenant: user } }, async () => {
        await sleep(delay);
        track('step.one');
        await sleep(delay);
        expect(getContext()!.subject_id).toBe(user);
        captureException(new Error(`fail ${user}`));
      });
    await Promise.all([request('A', 15), request('B', 5), request('C', 10)]);
    track('outside');
    const ev = await events();
    for (const u of ['A', 'B', 'C']) {
      const mine = ev.filter((e) => e.request_id === `req-${u}`);
      expect(mine).toHaveLength(2);
      expect(mine.every((e) => e.subject_id === u && (e.attributes as any).tenant === u)).toBe(true);
    }
    const outside = ev.find((e) => e.name === 'outside')!;
    expect(outside.subject_id).toBeUndefined();
    expect(outside.request_id).toBeUndefined();
    expect(ev.every((e) => e.session_id === undefined)).toBe(true);
    expect(getContext()).toBeUndefined();
  });

  it('nested contexts layer; setContext updates only the current request', async () => {
    fresh();
    expect(setContext({ subject_id: 'nobody' })).toBe(false);
    await runWithContext({ request_id: 'r1', attributes: { a: 1 } }, async () => {
      setContext({ subject_id: 'u1', attributes: { b: 2 } });
      await sleep(1);
      expect(getContext()).toMatchObject({ request_id: 'r1', subject_id: 'u1', attributes: { a: 1, b: 2 } });
      runWithContext({ operation_id: 'op', attributes: { c: 3 } }, () => {
        expect(getContext()).toMatchObject({ request_id: 'r1', subject_id: 'u1', operation_id: 'op', attributes: { a: 1, b: 2, c: 3 } });
      });
      expect(getContext()!.operation_id).toBeUndefined();
    });
  });
});

describe('spans', () => {
  it('HTTP request span continues an incoming traceparent; events inside are correlated', async () => {
    const { events } = fresh();
    const res = Object.assign(new EventEmitter(), { statusCode: 200 });
    const handler = wrapHttpHandler((_req: any, r: typeof res) => {
      track('inside.request');
      r.statusCode = 503;
      r.emit('finish');
      r.emit('close');
      return 'ret';
    });
    expect(handler({ method: 'get', url: '/users/42/offers?token=abc', headers: { traceparent: TP, 'x-request-id': 'req-77' } }, res)).toBe('ret');
    const ev = await events();
    const span = ev.find((e) => e.kind === 'span')!;
    expect(ev.filter((e) => e.kind === 'span')).toHaveLength(1);
    expect(span).toMatchObject({
      name: 'GET /users/:id/offers',
      trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
      parent_span_id: '00f067aa0ba902b7',
      outcome: 'error',
      span: { kind: 'server', status: 'error' },
      attributes: { method: 'GET', route: '/users/:id/offers', status_code: 503 },
    });
    expect(span.span_id).toMatch(/^[0-9a-f]{16}$/);
    expect(span.span_id).not.toBe('00f067aa0ba902b7');
    expect(span.duration_ms).toBeTypeOf('number');
    expect(span.span!.start).toBe(span.occurred_at);
    const inside = ev.find((e) => e.name === 'inside.request')!;
    expect(inside).toMatchObject({ trace_id: span.trace_id, span_id: span.span_id, request_id: 'req-77' });
  });

  it('withSpan nests, propagates errors unchanged and ignores a malformed parent', async () => {
    const { events } = fresh();
    const boom = new Error('boom');
    await expect(
      withSpan('outer', { kind: 'internal', traceparent: 'garbage' }, async (outer) => {
        withSpan('inner-sync', {}, (inner) => {
          expect(inner.trace_id).toBe(outer.trace_id);
          expect(inner.parent_span_id).toBe(outer.span_id);
        });
        await sleep(1);
        throw boom;
      }),
    ).rejects.toBe(boom);
    expect(() => withSpan('sync-throw', {}, () => { throw boom; })).toThrow(boom);
    const spans = (await events()).filter((e) => e.kind === 'span');
    expect(spans.map((s) => [s.name, s.span!.status])).toEqual([['inner-sync', 'unset'], ['outer', 'error'], ['sync-throw', 'error']]);
    expect(spans[1]!.parent_span_id).toBeUndefined();
    expect(getContext()).toBeUndefined();
    const s = startSpan('once');
    s.end('ok');
    s.end('error');
    expect((await events()).filter((e) => e.name === 'once')).toHaveLength(1);
  });
});

describe('Next onRequestError', () => {
  it('records route template, runtime, digest, request/trace context; header allowlist; no body', async () => {
    const { events } = fresh();
    const onRequestError = createOnRequestError({ headerAllowlist: ['user-agent', 'cookie', 'x-missing'], awaitFlush: false });
    const err = Object.assign(new Error('render failed for ayse@example.com'), { digest: '2877094732' });
    await onRequestError(
      err,
      { path: '/listings/42?preview=1', method: 'GET', headers: { traceparent: TP, 'x-request-id': 'req-1', 'user-agent': 'UA/1', cookie: 'sid=secret', authorization: 'Bearer abcdefghijkl' } },
      { routerKind: 'App Router', routePath: '/listings/[id]', routeType: 'render', renderSource: 'react-server-components' },
    );
    const [e] = (await events()).filter((x) => x.kind === 'error');
    expect(e).toMatchObject({
      trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
      parent_span_id: '00f067aa0ba902b7', // the caller's span; the error joins the incoming trace
      request_id: 'req-1',
      level: 'error',
      exception: { mechanism: 'next_request', handled: false, values: [{ message: 'render failed for [email]' }] },
      attributes: {
        route: '/listings/[id]',
        router_kind: 'App Router',
        route_type: 'render',
        render_source: 'react-server-components',
        runtime: 'nodejs',
        digest: '2877094732',
        method: 'GET',
        path: '/listings/:id',
        headers: { 'user-agent': 'UA/1', cookie: '[redacted]' },
      },
    });
    const json = JSON.stringify(e);
    expect(json).not.toContain('sid=secret');
    expect(json).not.toContain('abcdefghijkl');
    expect(json).not.toContain('preview');
  });

  it('a path that carries a token: `:token` in `path`; the route is Next’s template', async () => {
    const { events } = fresh();
    const token = 'cRk4Tq9-Lm2xZ7vB_Np3sW8aYf6Hd1Jg';
    await createOnRequestError({ awaitFlush: false })(new Error('x'), { path: `/reset/${token}`, method: 'GET', headers: {} }, { routePath: '/reset/[token]' });
    const [e] = (await events()).filter((x) => x.kind === 'error');
    expect(e!.attributes).toMatchObject({ route: '/reset/[token]', path: '/reset/:token' });
  });

  it('awaits a bounded flush on serverless and never throws', async () => {
    const { transport } = fresh();
    const onRequestError = createOnRequestError({ flushTimeoutMs: 500 });
    await onRequestError(new Error('x'), { headers: new Headers({ 'x-request-id': 'h' }) }, {});
    expect(transport.events.filter((e) => e.kind === 'error')).toHaveLength(1); // already delivered when the hook resolves
    expect(transport.events[0]!.request_id).toBe('h');
    await expect(onRequestError(undefined, undefined as never, undefined as never)).resolves.toBeUndefined();
  });
});

describe('tRPC', () => {
  it('onError: path/type/code, cause chain, no input; expected 4xx downgraded', async () => {
    const { events } = fresh();
    const onError = createTrpcOnError();
    const cause = new Error('db timeout for veli@example.com');
    onError({ error: new TRPCError('INTERNAL_SERVER_ERROR', 'Internal', cause), type: 'mutation', path: 'offer.submit', input: { password: 'hunter2', amount: 5 }, ctx: { user: { email: 'a@b.co' } } });
    onError({ error: new TRPCError('NOT_FOUND', 'Listing not found'), type: 'query', path: 'listing.byId', input: { id: 'secret-id' } });
    const ev = (await events()).filter((e) => e.kind === 'error');
    expect(ev).toHaveLength(2);
    expect(ev[0]).toMatchObject({
      name: 'trpc.offer.submit',
      level: 'error',
      error_code: 'INTERNAL_SERVER_ERROR',
      exception: { mechanism: 'trpc', handled: false, values: [{ type: 'TRPCError', message: 'Internal' }, { type: 'Error', message: 'db timeout for [email]' }] },
      attributes: { procedure_path: 'offer.submit', procedure_type: 'mutation', trpc_code: 'INTERNAL_SERVER_ERROR', expected: false },
    });
    expect(ev[1]).toMatchObject({ level: 'warning', error_code: 'NOT_FOUND', exception: { handled: true }, attributes: { expected: true } });
    const json = JSON.stringify(ev);
    for (const leak of ['hunter2', 'secret-id', 'a@b.co', 'amount']) expect(json).not.toContain(leak);
  });

  it('classify: the app decides error / expected / ignore; undefined keeps the default; a throwing classify falls back', async () => {
    const { events } = fresh();
    class DomainError extends Error {}
    const seen: unknown[] = [];
    const onError = createTrpcOnError({
      classify: (e, call) => {
        seen.push(call);
        if (call.path === 'boom') throw new Error('classify bug');
        if (e.cause instanceof DomainError) return 'expected';
        if (call.code === 'BAD_REQUEST') return 'ignore';
        if (call.code === 'NOT_FOUND') return 'error'; // a missing listing is a bug in this app
        return undefined;
      },
    });
    onError({ error: new TRPCError('BAD_REQUEST', 'bad'), path: 'a', type: 'query' });
    onError({ error: new TRPCError('INTERNAL_SERVER_ERROR', 'limit', new DomainError('OFFER_LIMIT')), path: 'b', type: 'mutation' });
    onError({ error: new TRPCError('INTERNAL_SERVER_ERROR', 'real'), path: 'c', type: 'mutation' });
    onError({ error: new TRPCError('NOT_FOUND', 'gone'), path: 'd', type: 'query' });
    onError({ error: new TRPCError('FORBIDDEN', 'no'), path: 'e', type: 'query' });
    onError({ error: new TRPCError('FORBIDDEN', 'no'), path: 'boom', type: 'query' });
    const ev = (await events()).filter((e) => e.kind === 'error');
    expect(ev.map((e) => [e.name, e.level, e.exception!.handled, (e.attributes as any).expected])).toEqual([
      ['trpc.b', 'warning', true, true],
      ['trpc.c', 'error', false, false],
      ['trpc.d', 'error', false, false],
      ['trpc.e', 'warning', true, true], // undefined → default (FORBIDDEN is expected)
      ['trpc.boom', 'warning', true, true], // classify threw → default
    ]);
    expect(seen[0]).toEqual({ path: 'a', type: 'query', code: 'BAD_REQUEST' });
  });

  it('subject: the user comes from the tRPC context of the call; a throwing or odd subject records none', async () => {
    const { events } = fresh();
    const onError = createTrpcOnError({ subject: (ctx: { userId?: unknown }) => ctx.userId as string });
    const mw = createTrpcMiddleware({ subject: (ctx: { userId?: unknown }) => ctx.userId as string });
    await runWithContext({ subject_id: 'request-level' }, async () => {
      await mw({ path: 'p.one', type: 'query', ctx: { userId: 'u-7' }, batchIndex: 2, next: async () => (track('inside'), { ok: true }) });
      onError({ error: new TRPCError('NOT_FOUND', 'x'), path: 'p.two', type: 'query', ctx: { userId: 42 as never } });
      onError({ error: new TRPCError('NOT_FOUND', 'y'), path: 'p.three', type: 'query', ctx: undefined });
    });
    const ev = await events();
    expect(ev.find((e) => e.name === 'inside')!.subject_id).toBe('u-7');
    expect(ev.find((e) => e.name === 'trpc.p.one')).toMatchObject({ subject_id: 'u-7', attributes: { batch_index: 2, procedure_path: 'p.one' } });
    expect(ev.find((e) => e.name === 'trpc.p.two')!.subject_id).toBe('42');
    expect(ev.find((e) => e.name === 'trpc.p.three')!.subject_id).toBe('request-level'); // no context: the request's own
  });

  it('HTTP batch: one capture per procedure, each in its own span; adapter + middleware + Next hook share one capture id', async () => {
    const { events } = fresh();
    const onError = createTrpcOnError();
    const mw = createTrpcMiddleware();
    const onRequestError = createOnRequestError({ awaitFlush: false });
    const errors: TRPCError[] = [];
    const originals: Error[] = [];
    const call = (path: string, fail: boolean) =>
      mw({
        path,
        type: 'mutation',
        next: async () => {
          await sleep(path === 'a.slow' ? 10 : 1);
          track(`${path}.work`);
          if (!fail) return { ok: true as const, data: 1 };
          const original = new Error(`${path} exploded`);
          originals.push(original);
          const error = new TRPCError('INTERNAL_SERVER_ERROR', original.message, original);
          errors.push(error);
          return { ok: false as const, error };
        },
      });
    // one HTTP request carrying three procedures
    await withSpan('POST /api/trpc', { kind: 'server', traceparent: TP }, async (requestSpan) => {
      const results = await Promise.all([call('a.slow', true), call('b.ok', false), call('c.fast', true)]);
      expect(results.map((r) => r.ok)).toEqual([false, true, false]);
      // the adapter then reports each failing procedure…
      for (const error of errors) onError({ error, type: 'mutation', path: error.message.split(' ')[0] });
      // …and a framework hook may see the original thrown instance as well
      for (const original of originals) await onRequestError(original, { path: '/api/trpc' }, { routePath: '/api/trpc/[trpc]' });
      expect(requestSpan.trace_id).toBe('4bf92f3577b34da6a3ce929d0e0e4736');
    });
    const ev = await events();
    const errs = ev.filter((e) => e.kind === 'error');
    expect(errs.map((e) => e.name).sort()).toEqual(['trpc.a.slow', 'trpc.c.fast']);
    expect(new Set(errs.map((e) => e.exception!.capture_id)).size).toBe(2);
    const spans = ev.filter((e) => e.kind === 'span');
    const request = spans.find((s) => s.name === 'POST /api/trpc')!;
    const procs = spans.filter((s) => s.name!.startsWith('trpc.'));
    expect(procs.map((s) => [s.name, s.span!.status]).sort()).toEqual([['trpc.a.slow', 'error'], ['trpc.b.ok', 'ok'], ['trpc.c.fast', 'error']]);
    // a single request trace; every procedure is its own child span (never several traceparents)
    expect(procs.every((s) => s.trace_id === request.trace_id && s.parent_span_id === request.span_id)).toBe(true);
    expect(new Set(procs.map((s) => s.span_id)).size).toBe(3);
    for (const e of errs) {
      const proc = procs.find((s) => s.name === e.name)!;
      expect(e.span_id).toBe(proc.span_id); // captured inside the procedure's own context
      expect(ev.find((x) => x.name === `${e.name!.slice(5)}.work`)!.span_id).toBe(proc.span_id);
    }
  });

  it('middleware preserves thrown errors and return values', async () => {
    const { events } = fresh();
    const mw = createTrpcMiddleware();
    const boom = new TRPCError('FORBIDDEN', 'no');
    await expect(mw({ path: 'x', type: 'query', next: async () => { throw boom; } })).rejects.toBe(boom);
    const value = { ok: true, data: { n: 1 } };
    expect(await mw({ path: 'y', type: 'query', next: async () => value })).toBe(value);
    expect((await events()).filter((e) => e.kind === 'error')).toHaveLength(1);
  });
});

describe('BullMQ', () => {
  const job = (over: Partial<JobLike> = {}): JobLike & { data: unknown } => ({
    id: '17',
    name: 'send-mail',
    queueName: 'mail',
    queueQualifiedName: 'bull:mail',
    attemptsMade: 0,
    timestamp: 1794477600000,
    opts: { attempts: 3 },
    data: { to: 'ayse@example.com', token: 'tok_secret_value' },
    ...over,
  });

  it('processor boundary: captures once, rethrows the same error, never records job data', async () => {
    const { events } = fresh();
    const worker = new EventEmitter();
    instrumentWorker(worker);
    const boom = new Error('smtp down');
    const processor = wrapProcessor(async (j: JobLike, token?: string) => {
      track('mail.render');
      expect(token).toBe('lock-token');
      expect(getContext()!.attributes).toMatchObject({ job_id: '17', attempt: 1 });
      throw boom;
    });
    const j = job();
    await expect(processor(j, 'lock-token')).rejects.toBe(boom);
    // BullMQ: attemptsMade is incremented, job goes back to wait, `failed` fires
    j.attemptsMade = 1;
    worker.emit('failed', j, boom, 'active');
    const ev = await events();
    const errs = ev.filter((e) => e.kind === 'error');
    expect(errs).toHaveLength(1); // `failed` did not count the attempt again
    expect(errs[0]).toMatchObject({
      name: 'bullmq.job.attempt_failed',
      exception: { mechanism: 'bullmq', handled: false, values: [{ message: 'smtp down' }] },
      attributes: { queue_namespace: 'bull:mail', job_id: '17', job_name: 'send-mail', execution_id: executionId(j, 'bull:mail'), attempt: 1, max_attempts: 3, final_attempt_estimate: false },
    });
    expect(ev.filter((e) => e.name === 'bullmq.job.retries_exhausted')).toHaveLength(0);
    const json = JSON.stringify(ev);
    expect(json).not.toContain('ayse@example.com');
    expect(json).not.toContain('tok_secret_value');
    const span = ev.find((e) => e.kind === 'span')!;
    expect(span).toMatchObject({ name: 'bullmq.mail.process', span: { kind: 'consumer', status: 'error' }, attributes: { attempt: 1 } });
    expect(errs[0]!.span_id).toBe(span.span_id);
    expect(ev.find((e) => e.name === 'mail.render')!.trace_id).toBe(span.trace_id);
  });

  it('the attempt span and the context carry the same job identity', async () => {
    const { events } = fresh();
    let seen: Record<string, unknown> | undefined;
    const processor = wrapProcessor(async () => {
      seen = { ...getContext()!.attributes };
    });
    const j = job();
    await processor(j);
    const span = (await events()).find((e) => e.kind === 'span')!;
    expect(seen).toEqual({ queue_namespace: 'bull:mail', job_id: '17', job_name: 'send-mail', execution_id: executionId(j, 'bull:mail'), attempt: 1, max_attempts: 3 });
    // The span adds the route (`<queue>/<job name>`), the context does not carry it.
    const { route, ...rest } = span.attributes as Record<string, unknown>;
    expect(rest).toEqual(seen);
    expect(typeof route).toBe('string');
  });

  it('attempt failure vs retries exhausted; each attempt is a new span; reused job id is a new execution', async () => {
    const { events } = fresh();
    const worker = new EventEmitter();
    instrumentWorker(worker);
    const processor = wrapProcessor(async () => {
      throw new Error('still down');
    });
    const j = job({ opts: { attempts: 2 } });
    for (let attempt = 1; attempt <= 2; attempt++) {
      j.attemptsMade = attempt - 1;
      let thrown: unknown;
      await processor(j).catch((e) => (thrown = e));
      j.attemptsMade = attempt;
      if (attempt === 2) j.finishedOn = Date.now(); // moved to the failed set
      worker.emit('failed', j, thrown, 'active');
    }
    // same job id enqueued again later → different execution
    const again = job({ timestamp: 1794477699999, opts: { attempts: 1 } });
    await processor(again).catch(() => {});
    const ev = await events();
    const errs = ev.filter((e) => e.kind === 'error');
    expect(errs.map((e) => [(e.attributes as any).execution_id, (e.attributes as any).attempt])).toEqual([
      [executionId(j, 'bull:mail'), 1],
      [executionId(j, 'bull:mail'), 2],
      [executionId(again, 'bull:mail'), 1],
    ]);
    expect(executionId(again, 'bull:mail')).not.toBe(executionId(j, 'bull:mail'));
    const exhausted = ev.filter((e) => e.name === 'bullmq.job.retries_exhausted');
    expect(exhausted).toHaveLength(1);
    expect(exhausted[0]).toMatchObject({ kind: 'domain', outcome: 'error', level: 'error', attributes: { attempt: 2, max_attempts: 2, final_state_source: 'finished_on', capture_id: errs[1]!.exception!.capture_id } });
    const spans = ev.filter((e) => e.kind === 'span');
    expect(new Set(spans.map((s) => s.span_id)).size).toBe(3);
  });

  it('`failed` without the wrapper captures the failure; worker `error` is infrastructure; `stalled` is not an exception', async () => {
    const { events } = fresh();
    const worker = Object.assign(new EventEmitter(), { name: 'mail' });
    worker.on('error', () => {}); // the application's own listener (a plain EventEmitter throws without one)
    const off = instrumentWorker(worker);
    worker.emit('failed', job({ attemptsMade: 3, finishedOn: 1 }), new Error('job stalled more than allowable limit'), 'active');
    worker.emit('failed', undefined, new Error('missing lock'), 'active');
    const infra = () => new Error('connect ECONNREFUSED 127.0.0.1:6379');
    worker.emit('error', infra());
    worker.emit('error', infra()); // reconnect loop → throttled
    worker.emit('stalled', '99', 'active');
    off();
    worker.emit('stalled', '100', 'active'); // ignored after off
    const ev = await events();
    const errs = ev.filter((e) => e.kind === 'error');
    expect(errs.map((e) => e.name)).toEqual(['bullmq.job.attempt_failed', 'bullmq.job.attempt_failed', 'bullmq.worker.error']);
    expect(errs[0]!.attributes).toMatchObject({ attempt: 3, job_id: '17' });
    expect(errs[1]!.attributes).toMatchObject({ job_missing: true, queue_namespace: 'bull:mail' });
    expect(errs[2]).toMatchObject({ exception: { handled: true }, attributes: { infrastructure: true, signal: 'worker_error', queue_namespace: 'bull:mail' } });
    expect((errs[2]!.attributes as any).job_id).toBeUndefined();
    const stalled = ev.find((e) => e.name === 'bullmq.job.stalled')!;
    expect(stalled).toMatchObject({ kind: 'domain', level: 'warning', attributes: { job_id: '99', queue_namespace: 'bull:mail' } });
    expect(stalled.exception).toBeUndefined();
    expect(ev.filter((e) => e.name === 'bullmq.job.retries_exhausted')).toHaveLength(1);
    expect((await current!.client.getHealth()).dropped.throttled).toBe(1);
  });

  it('trace context travels in job metadata; success path returns the value and ends the span ok', async () => {
    const { events } = fresh();
    let jobOpts: { attempts?: number; telemetry?: { metadata?: string } } = {};
    let producerSpan = '';
    withSpan('POST /offers', { kind: 'server', traceparent: TP }, (s) => {
      producerSpan = s.span_id;
      jobOpts = withJobTrace({ attempts: 3 });
    });
    expect(jobOpts.telemetry!.metadata).toBe(formatTraceparent({ trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', span_id: producerSpan }));
    expect(withJobTrace({ attempts: 1 })).toEqual({ attempts: 1 }); // no ambient trace → untouched
    const processor = wrapProcessor(async (j: JobLike) => `done:${j.id}`);
    expect(await processor(job({ opts: jobOpts }))).toBe('done:17');
    const span = (await events()).find((e) => e.name === 'bullmq.mail.process')!;
    expect(span).toMatchObject({ trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', parent_span_id: producerSpan, outcome: 'ok', span: { kind: 'consumer', status: 'ok' } });
  });

  it('adds no listener: an `error` without an app listener behaves exactly as before (BullMQ prints it)', async () => {
    fresh();
    // What BullMQ's QueueBase.emit does: a throwing emit falls back to `error`, then console.error.
    class FakeWorker extends EventEmitter {
      name = 'mail';
      printed: unknown[] = [];
      override emit(event: string | symbol, ...args: unknown[]): boolean {
        try {
          return super.emit(event, ...args);
        } catch (err) {
          this.printed.push(err);
          return false;
        }
      }
    }
    const worker = new FakeWorker();
    const off = instrumentWorker(worker);
    expect(['failed', 'error', 'stalled'].map((e) => worker.listenerCount(e))).toEqual([0, 0, 0]);
    const boom = new Error('connect ECONNREFUSED 127.0.0.1:6379');
    expect(worker.emit('error', boom)).toBe(false);
    expect(worker.printed).toEqual([boom]);
    expect(instrumentWorker(worker)).toBeTypeOf('function'); // second call: no second observation
    off();
    expect(Object.prototype.hasOwnProperty.call(worker, 'emit')).toBe(false); // restored
  });

  it('control-flow errors (DelayedError, WaitingChildrenError, manual rate limit) are not failures', async () => {
    const { events } = fresh();
    const worker = new EventEmitter();
    instrumentWorker(worker);
    const named = (name: string, message = name) => Object.assign(new Error(message), { name });
    for (const err of [named('DelayedError'), named('WaitingError'), named('WaitingChildrenError'), new Error('bullmq:rateLimitExceeded')]) {
      await expect(wrapProcessor(async () => { throw err; })(job())).rejects.toBe(err);
      worker.emit('failed', job({ attemptsMade: 1 }), err, 'active'); // not emitted by BullMQ; ignored anyway
    }
    const ev = await events();
    expect(ev.filter((e) => e.kind === 'error')).toHaveLength(0);
    expect(ev.filter((e) => e.kind === 'span').map((s) => s.span!.status)).toEqual(['ok', 'ok', 'ok', 'ok']);
  });

  it('instrumentBullmq: one call reports every worker of the class, without double reports and without listeners', async () => {
    const { client, events } = fresh();
    class Worker extends EventEmitter {
      processFn: (job: JobLike) => Promise<unknown>;
      constructor(readonly name: string, fn: (job: JobLike) => Promise<unknown>) {
        super();
        this.processFn = fn;
      }
      callProcessJob(job: JobLike): Promise<unknown> {
        return this.processFn(job);
      }
      // what Worker.processJob does around the boundary
      async process(j: JobLike): Promise<void> {
        try {
          await this.callProcessJob(j);
        } catch (err) {
          j.attemptsMade = (j.attemptsMade ?? 0) + 1;
          this.emit('failed', j, err, 'active');
        }
      }
    }
    const before = new Worker('mail', async () => { throw new Error('created before the patch'); });
    const off = instrumentBullmq({ Worker });
    const after = new Worker('mail', async () => { throw new Error('created after the patch'); });
    const wrapped = new Worker('mail', wrapProcessor(async () => { throw new Error('already wrapped'); }));
    instrumentWorker(after); // redundant call: no second report
    for (const w of [before, after, wrapped]) await w.process(job({ opts: { attempts: 1 } }));
    expect([before, after, wrapped].map((w) => w.listenerCount('failed') + w.listenerCount('error'))).toEqual([0, 0, 0]);
    const ev = await events();
    const errs = ev.filter((e) => e.kind === 'error');
    expect(errs.map((e) => e.exception!.values[0]!.message)).toEqual(['created before the patch', 'created after the patch', 'already wrapped']);
    // each failure inside its own attempt span (the boundary), none outside
    const spans = ev.filter((e) => e.kind === 'span');
    expect(spans).toHaveLength(3);
    expect(errs.every((e) => spans.some((s) => s.span_id === e.span_id))).toBe(true);
    expect(ev.filter((e) => e.name === 'bullmq.job.retries_exhausted')).toHaveLength(3);
    expect((await client.getHealth()).capabilities.bullmq_processor_boundary).toBe(true);
    expect(instrumentBullmq({ Worker })).toBeTypeOf('function'); // idempotent
    off();
    expect(Worker.prototype.callProcessJob.name).toBe('callProcessJob');
    expect(Object.prototype.hasOwnProperty.call(Worker.prototype, 'emit')).toBe(false);
  });

  it('instrumentBullmq, producer side: add / addBulk / flows get a COPY with the trace, only when there is one to add', () => {
    const { client } = fresh();
    const calls: unknown[][] = [];
    class Worker extends EventEmitter {}
    class Queue {
      opts: { telemetry?: unknown } = {};
      jobsOpts: Record<string, unknown> = {};
      add(...args: unknown[]) {
        calls.push(args);
        return 'job';
      }
      addBulk(...args: unknown[]) {
        calls.push(args);
      }
    }
    class FlowProducer {
      add(...args: unknown[]) {
        calls.push(args);
      }
      addBulk(...args: unknown[]) {
        calls.push(args);
      }
    }
    const off = instrumentBullmq({ Worker, Queue, FlowProducer });
    const q = new Queue();
    const flows = new FlowProducer();
    const last = () => calls[calls.length - 1]!;
    const opts = { attempts: 3, jobId: 'j-1' };
    expect(q.add('a', {}, opts)).toBe('job');
    expect(last()[2]).toBe(opts); // no span: the caller's object itself
    let tp = '';
    withSpan('POST /offers', { kind: 'server', root: true }, (s) => {
      tp = formatTraceparent({ trace_id: s.trace_id, span_id: s.span_id });
      q.add('a', { d: 1 }, opts);
      expect(last()).toEqual(['a', { d: 1 }, { attempts: 3, jobId: 'j-1', telemetry: { metadata: tp } }]);
      expect(opts).toEqual({ attempts: 3, jobId: 'j-1' }); // not mutated
      q.add('b', {});
      expect(last()[2]).toEqual({ telemetry: { metadata: tp } });
      // left as they are: an explicit trace (no second one), repeatable jobs, omitContext
      for (const keep of [withJobTrace({ attempts: 1 }), { repeat: { every: 60_000 } }, { telemetry: { omitContext: true } }]) {
        q.add('c', {}, keep);
        expect(last()[2]).toBe(keep);
      }
      expect((last()[2] as { telemetry: unknown }).telemetry).toEqual({ omitContext: true });
      // the queue's default `telemetry` (BullMQ merges shallowly): kept, or respected
      q.jobsOpts = { telemetry: { omitContext: true } };
      const plain = { attempts: 1 };
      q.add('d', {}, plain);
      expect(last()[2]).toBe(plain);
      q.jobsOpts = {};
      // BullMQ's own telemetry configured: it owns the metadata
      q.opts.telemetry = { tracer: {} };
      q.add('e', {}, plain);
      expect(last()[2]).toBe(plain);
      q.opts = {};
      const bulk = [{ name: 'x', data: {}, opts: { attempts: 2 } }, { name: 'y', data: {} }];
      const bulkCopy = structuredClone(bulk);
      q.addBulk(bulk);
      expect(last()[0]).toEqual([
        { name: 'x', data: {}, opts: { attempts: 2, telemetry: { metadata: tp } } },
        { name: 'y', data: {}, opts: { telemetry: { metadata: tp } } },
      ]);
      expect(bulk).toEqual(bulkCopy);
      const flow = { name: 'parent', queueName: 'q', children: [{ name: 'child', queueName: 'q', opts: { attempts: 2 }, children: [{ name: 'leaf', queueName: 'r' }] }] };
      const flowCopy = structuredClone(flow);
      flows.add(flow, { queuesOptions: {} });
      const sent = last()[0] as { opts: unknown; children: { opts: unknown; children: { opts: unknown }[] }[] };
      expect([sent.opts, sent.children[0]!.opts, sent.children[0]!.children[0]!.opts]).toEqual([{ telemetry: { metadata: tp } }, { attempts: 2, telemetry: { metadata: tp } }, { telemetry: { metadata: tp } }]);
      expect(last()[1]).toEqual({ queuesOptions: {} });
      expect(flow).toEqual(flowCopy);
      flows.addBulk([flow]);
      expect((last()[0] as { opts: unknown }[])[0]!.opts).toEqual({ telemetry: { metadata: tp } });
    });
    expect(instrumentBullmq({ Worker, Queue, FlowProducer })).toBeTypeOf('function'); // idempotent: one trace, not two
    withSpan('GET /x', { kind: 'server', root: true }, () => q.add('f', {}, {}));
    expect((last()[2] as { telemetry: unknown }).telemetry).toEqual({ metadata: expect.stringMatching(/^00-/) });
    setClient(undefined);
    const noClient = { attempts: 1 };
    withSpan('GET /x', { kind: 'server', root: true }, () => q.add('g', {}, noClient));
    expect(last()[2]).toBe(noClient); // no Argus client: untouched
    setClient(client);
    off();
    expect([Queue.prototype.add.name, Queue.prototype.addBulk.name, FlowProducer.prototype.add.name, FlowProducer.prototype.addBulk.name]).toEqual(['add', 'addBulk', 'add', 'addBulk']);
    withSpan('GET /x', { kind: 'server', root: true }, () => q.add('h', {}, noClient));
    expect(last()[2]).toBe(noClient); // patch removed
  });

  it('telemetry failure never fails the job', async () => {
    const { client } = fresh();
    client.captureException = () => {
      throw new Error('sdk bug');
    };
    client.emit = () => {
      throw new Error('sdk bug');
    };
    const boom = new Error('real failure');
    await expect(wrapProcessor(async () => { throw boom; })(job())).rejects.toBe(boom);
    await expect(wrapProcessor(async () => 42)(job())).resolves.toBe(42);
  });
});

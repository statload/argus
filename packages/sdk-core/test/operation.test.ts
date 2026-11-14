import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ArgusClient, MemorySpool, defaultErrorCode, setClient, withOperation, type ArgusOptions } from '../src/index';
import { FakeTransport, fakeClock } from './helpers';

function make(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const client = new ArgusClient({
    transport,
    spool: new MemorySpool(),
    clock: fakeClock(),
    release: 'app@1.2.0+34',
    environment: 'test',
    platform: 'web',
    healthIntervalMs: 0,
    ...opts,
  });
  setClient(client);
  return { client, transport };
}

/** Microtask turns until `p` settles (bounded). */
async function turns(p: Promise<unknown>): Promise<number> {
  let settled = false;
  p.then(
    () => (settled = true),
    () => (settled = true),
  );
  let n = 0;
  while (!settled && n < 50) {
    await Promise.resolve();
    n++;
  }
  return n;
}

class CodedError extends Error {
  constructor(readonly code: string) {
    super(`failed: ${code}`);
  }
}

describe('operation start time on the result', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-12T10:00:00.000Z'));
  });
  afterEach(() => {
    vi.useRealTimers();
    setClient(undefined);
  });

  it('the start and every result carry the start event time, set after app attributes', async () => {
    const { client, transport } = make();
    const ok = client.startOperation('listing.publish', { operation_started_at: 'app value' });
    const bad = client.startOperation('offer.submit');
    const gone = client.startOperation('checkout');
    await vi.advanceTimersByTimeAsync(1_500);
    ok.succeed({ operation_started_at: 'extra value' });
    bad.fail('OFFER_LIMIT');
    gone.cancel();
    await client.flush();
    const by = (n: string) => transport.events.find((e) => e.name === n)!;
    for (const name of ['listing.publish', 'offer.submit', 'checkout']) {
      const start = by(`${name}.started`);
      expect(start.occurred_at).toBe('2026-11-12T10:00:00.000Z');
      expect(start.attributes?.operation_started_at).toBe('2026-11-12T10:00:00.000Z');
    }
    for (const name of ['listing.publish.completed', 'offer.submit.failed', 'checkout.cancelled']) {
      expect(by(name).occurred_at).toBe('2026-11-12T10:00:01.500Z');
      expect(by(name).attributes?.operation_started_at).toBe('2026-11-12T10:00:00.000Z');
    }
    expect(by('listing.publish.completed').duration_ms).toBe(1_500);
  });
});

describe('withOperation', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-12T10:00:00.000Z'));
  });
  afterEach(() => {
    vi.useRealTimers();
    setClient(undefined);
  });

  const results = (t: FakeTransport) => t.events.filter((e) => e.attributes?.operation_event === 'result');
  const errors = (t: FakeTransport) => t.events.filter((e) => e.kind === 'error');

  it('sync: returns the value synchronously and completes the run', async () => {
    const { client, transport } = make();
    const value = { id: 1 };
    let id = '';
    const out = withOperation('offer.submit', (op) => {
      id = op.operation_id;
      op.track('offer.validated');
      return value;
    }, { critical: true, attributes: { channel: 'app' } });
    expect(out).toBe(value);
    await client.flush();
    const ev = transport.events.filter((e) => e.operation_id === id);
    expect(ev.map((e) => e.name)).toEqual(['offer.submit.started', 'offer.validated', 'offer.submit.completed']);
    expect(ev[2]).toMatchObject({ outcome: 'ok', attributes: { channel: 'app', critical: true, operation_event: 'result' } });
  });

  it('async: resolves to the same value, the run completes when it settles', async () => {
    const { client, transport } = make();
    const value = { id: 2 };
    const p = withOperation('listing.publish', async () => {
      await vi.advanceTimersByTimeAsync(250);
      return value;
    });
    expect(p).toBeInstanceOf(Promise);
    expect(await p).toBe(value);
    await client.flush();
    expect(results(transport)).toEqual([expect.objectContaining({ name: 'listing.publish.completed', outcome: 'ok', duration_ms: 250 })]);
  });

  it('sync throw: the same error is thrown synchronously; failed with its code, captured once', async () => {
    const { client, transport } = make();
    const err = new CodedError('OFFER_LIMIT');
    let thrown: unknown;
    try {
      withOperation('offer.submit', () => {
        throw err;
      });
    } catch (e) {
      thrown = e;
    }
    expect(thrown).toBe(err);
    await client.flush();
    const [result] = results(transport);
    expect(result).toMatchObject({ name: 'offer.submit.failed', outcome: 'error', error_code: 'OFFER_LIMIT' });
    expect(errors(transport)).toHaveLength(1);
    expect(errors(transport)[0]).toMatchObject({ operation_id: result!.operation_id, error_code: 'OFFER_LIMIT' });
  });

  it('async reject: rejects with the same error; no code without a code-like `code`', async () => {
    const { client, transport } = make();
    const err = Object.assign(new Error('boom'), { code: 'not a code, a sentence' });
    await expect(withOperation('offer.submit', async () => Promise.reject(err))).rejects.toBe(err);
    await client.flush();
    const [result] = results(transport);
    expect(result).toMatchObject({ name: 'offer.submit.failed', outcome: 'error' });
    expect(result!.error_code).toBeUndefined();
    expect(errors(transport)).toHaveLength(1);
  });

  it('a non-Error throw is re-thrown as it is and still captured; a thrown undefined has nothing to capture', async () => {
    const { client, transport } = make();
    expect(() =>
      withOperation('a', () => {
        throw 'plain string';
      }),
    ).toThrow('plain string');
    await expect(withOperation('b', () => Promise.reject(undefined))).rejects.toBeUndefined();
    await client.flush();
    expect(results(transport).map((e) => [e.name, e.outcome])).toEqual([
      ['a.failed', 'error'],
      ['b.failed', 'error'],
    ]);
    expect(errors(transport)).toHaveLength(1);
  });

  it('expected rejection: failed with its code, no error captured', async () => {
    const { client, transport } = make();
    const err = new CodedError('INSUFFICIENT_BALANCE');
    const expected = (e: unknown) => e instanceof CodedError;
    await expect(withOperation('offer.submit', async () => Promise.reject(err), { expected })).rejects.toBe(err);
    await client.flush();
    expect(results(transport)).toEqual([expect.objectContaining({ name: 'offer.submit.failed', outcome: 'error', error_code: 'INSUFFICIENT_BALANCE' })]);
    expect(errors(transport)).toHaveLength(0);
  });

  it('errorCode chooses the code; a throwing errorCode or expected falls back to the defaults', async () => {
    const { client, transport } = make();
    const tagged = new Error('LISTING_EXPIRED'); // e.g. an RPC error whose message is the code
    await expect(
      withOperation('a', async () => Promise.reject(tagged), { errorCode: (e) => (e instanceof Error ? e.message : undefined) }),
    ).rejects.toBe(tagged);
    const coded = new CodedError('E_DEFAULT');
    const boom = () => {
      throw new Error('app callback bug');
    };
    await expect(withOperation('b', async () => Promise.reject(coded), { errorCode: boom, expected: boom })).rejects.toBe(coded);
    await client.flush();
    expect(results(transport).map((e) => [e.name, e.error_code])).toEqual([
      ['a.failed', 'LISTING_EXPIRED'],
      ['b.failed', 'E_DEFAULT'],
    ]);
    expect(errors(transport)).toHaveLength(2);
  });

  it('an AbortError cancels the run and captures nothing', async () => {
    const { client, transport } = make();
    const abort = Object.assign(new Error('The operation was aborted'), { name: 'AbortError' });
    await expect(withOperation('search', async () => Promise.reject(abort))).rejects.toBe(abort);
    await client.flush();
    expect(results(transport)).toEqual([expect.objectContaining({ name: 'search.cancelled', outcome: 'cancelled' })]);
    expect(errors(transport)).toHaveLength(0);
  });

  it('a result fn sets itself wins: one result per run', async () => {
    const { client, transport } = make();
    const out = withOperation('offer.submit', (op) => {
      op.fail('REJECTED_BY_RULE'); // a result-shaped failure that is returned, not thrown
      return { ok: false };
    });
    expect(out).toEqual({ ok: false });
    await client.flush();
    expect(results(transport).map((e) => [e.name, e.error_code])).toEqual([['offer.submit.failed', 'REJECTED_BY_RULE']]);
  });

  it('nested operations are separate runs, each with its own result', async () => {
    const { client, transport } = make();
    const ids: string[] = [];
    await withOperation('outer', async (outer) => {
      ids.push(outer.operation_id);
      await withOperation('inner', async (inner) => {
        ids.push(inner.operation_id);
      });
    });
    await client.flush();
    expect(new Set(ids).size).toBe(2);
    expect(results(transport).map((e) => [e.name, e.operation_id])).toEqual([
      ['inner.completed', ids[1]],
      ['outer.completed', ids[0]],
    ]);
  });

  it('without a client, or with a disabled one, fn runs exactly once and its own promise is returned', async () => {
    for (const client of [undefined, new ArgusClient({ enabled: false })]) {
      setClient(client);
      let calls = 0;
      const own = Promise.resolve(7);
      const out = withOperation('x', (op) => {
        calls++;
        expect(op.operation_id).toBe('');
        return own;
      });
      expect(out).toBe(own);
      const err = new Error('e');
      expect(() =>
        withOperation('y', () => {
          calls++;
          throw err;
        }),
      ).toThrow(err);
      expect(calls).toBe(2);
    }
  });

  it('timing: settles at most one microtask after fn’s own promise; no extra rejection when the app handles it', async () => {
    make();
    vi.useRealTimers();
    const unhandled: unknown[] = [];
    const onUnhandled = (r: unknown) => unhandled.push(r);
    process.on('unhandledRejection', onUnhandled);
    try {
      const raw = (await turns(Promise.reject(new Error('raw')).then(undefined, (e) => Promise.reject(e))));
      const err = new Error('wrapped');
      const p = withOperation('t', () => Promise.reject(err).then(undefined, (e) => Promise.reject(e)));
      const wrapped = await turns(p);
      expect(wrapped).toBeLessThanOrEqual(raw + 1);
      await expect(p).rejects.toBe(err);
      const ok = await turns(withOperation('u', () => Promise.resolve(1)));
      expect(ok).toBeLessThanOrEqual((await turns(Promise.resolve(1))) + 1);
      await new Promise((r) => setTimeout(r, 10));
      expect(unhandled).toEqual([]);
    } finally {
      process.off('unhandledRejection', onUnhandled);
    }
  });

  it('defaultErrorCode reads only a short code-like string `code`', () => {
    expect(defaultErrorCode(Object.assign(new Error(), { code: 'ECONNREFUSED' }))).toBe('ECONNREFUSED');
    expect(defaultErrorCode({ code: 'ERR_HTTP2_STREAM_ERROR' })).toBe('ERR_HTTP2_STREAM_ERROR');
    expect(defaultErrorCode({ code: 23505 })).toBeUndefined();
    expect(defaultErrorCode({ code: 'has spaces' })).toBeUndefined();
    expect(defaultErrorCode({ code: 'X'.repeat(65) })).toBeUndefined();
    expect(defaultErrorCode(null)).toBeUndefined();
    expect(defaultErrorCode('E_STRING')).toBeUndefined();
  });
});

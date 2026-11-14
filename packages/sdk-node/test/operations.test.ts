import { afterEach, describe, expect, it } from 'vitest';
import { ArgusClient, captureException, setClient } from '@getargus/core';
import { getContext, startSpan, withOperation } from '../src/index';
import { makeClient } from './util';

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => {
  current?.client.close();
  setClient(undefined);
});
const fresh = () => (current = makeClient());

describe('withOperation (Node)', () => {
  it('fn runs in the operation context: errors and spans inside carry its id', async () => {
    const { events } = fresh();
    let id = '';
    const err = new Error('payment provider down');
    await expect(
      withOperation('offer.submit', async (op) => {
        id = op.operation_id;
        expect(getContext()?.operation_id).toBe(id);
        await sleep(1);
        startSpan('provider.charge').end('ok');
        captureException(new Error('handled inside'));
        throw err;
      }, { critical: true }),
    ).rejects.toBe(err);
    expect(getContext()).toBeUndefined();
    const ev = await events();
    expect(ev.find((e) => e.name === 'provider.charge')).toMatchObject({ kind: 'span', operation_id: id });
    const errors = ev.filter((e) => e.kind === 'error');
    expect(errors).toHaveLength(2);
    expect(errors.every((e) => e.operation_id === id)).toBe(true);
    expect(ev.find((e) => e.name === 'offer.submit.failed')).toMatchObject({ operation_id: id, outcome: 'error', attributes: { critical: true } });
  });

  it('nested operations: the inner run has its own context, the outer one is restored after it', async () => {
    const { events } = fresh();
    const seen: Array<[string, string | undefined]> = [];
    const value = await withOperation('listing.publish', async (outer) => {
      await withOperation('listing.media.upload', async (inner) => {
        seen.push([inner.operation_id, getContext()?.operation_id]);
      });
      seen.push([outer.operation_id, getContext()?.operation_id]);
      return 'published';
    });
    expect(value).toBe('published');
    for (const [id, ctx] of seen) expect(ctx).toBe(id);
    const results = (await events()).filter((e) => e.attributes?.operation_event === 'result').map((e) => e.name);
    expect(results).toEqual(['listing.media.upload.completed', 'listing.publish.completed']);
  });

  it('sync value and sync throw pass through unchanged; a disabled client just runs fn', async () => {
    fresh();
    const value = { n: 1 };
    expect(withOperation('a', () => value)).toBe(value);
    const err = new TypeError('bad');
    expect(() =>
      withOperation('b', () => {
        throw err;
      }),
    ).toThrow(err);
    setClient(new ArgusClient({ enabled: false }));
    const own = Promise.resolve(3);
    let calls = 0;
    expect(withOperation('c', () => (calls++, own))).toBe(own);
    expect(calls).toBe(1);
  });
});

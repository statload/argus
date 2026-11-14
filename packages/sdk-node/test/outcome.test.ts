import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { setClient } from '@getargus/core';
import { OUTCOME_EVENT_NAME, defineOutcome, expectOutcome, fulfilOutcome, outcomeWithinMs, runWithContext } from '../src/index';
import { makeClient } from './util';

let current: ReturnType<typeof makeClient> | undefined;
afterEach(() => {
  current?.client.close();
  current = undefined;
  setClient(undefined);
});
const fresh = (opts: Parameters<typeof makeClient>[0] = {}) => (current = makeClient(opts));
type Sent = { kind: string; name: string; trace_id?: string; attributes: Record<string, unknown> };
const sent = async (events: () => Promise<Array<Record<string, unknown>>>) => (await events()).filter((e) => e.name === OUTCOME_EVENT_NAME) as unknown as Sent[];

describe('outcome expectations', () => {
  it('sends one health event per side with the deadline, values and states as the wire defines them', async () => {
    const { events } = fresh();
    expect(expectOutcome('order.paid', { key: 'ord_1', within: '2m', values: { amount: '120.50', currency: 'TRY' }, states: ['paid'], critical: true })).toBe(true);
    expect(fulfilOutcome('order.paid', { key: 'ord_1', values: { amount: 120.5 }, state: 'paid' })).toBe(true);
    const [e, f, ...rest] = await sent(events);
    expect(rest).toHaveLength(0);
    expect(e).toMatchObject({
      kind: 'health',
      attributes: { outcome: 'order.paid', outcome_event: 'expect', key: 'ord_1', within_ms: 120000, values: { amount: '120.50', currency: 'TRY' }, states: ['paid'], critical: true },
    });
    expect(f).toMatchObject({ kind: 'health', attributes: { outcome: 'order.paid', outcome_event: 'fulfil', key: 'ord_1', values: { amount: 120.5 }, state: 'paid' } });
    expect(f!.attributes.within_ms).toBeUndefined();
  });

  it('is never sampled out, and a numeric key survives the SDK scrubber', async () => {
    const { events } = fresh({ sampleRate: 0 });
    // A 16-digit id that passes the card checksum: scrubbed as text anywhere else.
    expectOutcome('invoice.issued', { key: '4111111111111111', within: 60_000 });
    fulfilOutcome('invoice.issued', { key: 4111111111111111 });
    const [e, f] = await sent(events);
    expect(e!.attributes.key).toBe('4111111111111111');
    expect(f!.attributes.key).toBe(4111111111111111);
  });

  it('a key that looks like personal data is scrubbed by the SDK (and then refused by the server, not tracked)', async () => {
    const { events } = fresh();
    expectOutcome('x', { key: 'someone@example.com', within: '1m' });
    const [e] = await sent(events);
    expect(e!.attributes.key).not.toContain('someone@example.com');
  });

  it('carries the trace and context of where it is called (a job, a request)', async () => {
    const { events } = fresh();
    runWithContext({ trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', span_id: '00f067aa0ba902b7', attributes: { queue_namespace: 'bull:orders', job_name: 'process' } }, () => {
      fulfilOutcome('order.paid', { key: 'ord_1' });
    });
    const [f] = await sent(events);
    expect(f!.trace_id).toBe('4bf92f3577b34da6a3ce929d0e0e4736');
    expect(f!.attributes).toMatchObject({ queue_namespace: 'bull:orders', job_name: 'process', outcome_event: 'fulfil' });
  });

  it('an app attribute cannot change what the event is; unusable arguments send nothing and never throw', async () => {
    const { events } = fresh();
    expect(fulfilOutcome('a', { key: 'k', values: { outcome_event: 'expect' } as never })).toBe(true);
    for (const bad of [{ key: '', within: '1m' }, { key: 'k', within: '1 fortnight' }, { key: 'k', within: 10 }, { key: { id: 1 } as never, within: '1m' }, null as never]) {
      expect(() => expectOutcome('a', bad)).not.toThrow();
      expect(expectOutcome('a', bad)).toBe(false);
    }
    const hostile = { get key(): string { throw new Error('getter'); }, within: '1m' };
    expect(expectOutcome('a', hostile)).toBe(false);
    const all = await sent(events);
    expect(all).toHaveLength(1);
    expect(all[0]!.attributes.outcome_event).toBe('fulfil');
  });

  it('defineOutcome types both sides once; a decimal object is sent as its text', async () => {
    const { events } = fresh();
    const orderPaid = defineOutcome<{ amount: string | number }, 'paid' | 'escrow'>('order.paid', { within: '2m', states: ['paid'] });
    const decimal = { toFixed: () => '99.90', toString: () => '99.90' };
    expect(orderPaid.expect('ord_9', { amount: decimal as never })).toBe(true);
    expect(orderPaid.fulfil('ord_9', { amount: 99.9 }, 'paid')).toBe(true);
    // @ts-expect-error — a state the outcome does not declare is a type error
    orderPaid.fulfil('ord_9', {}, 'refunded');
    const [e, f] = await sent(events);
    expect(e!.attributes).toMatchObject({ values: { amount: '99.90' }, states: ['paid'], within_ms: 120000 });
    expect(f!.attributes).toMatchObject({ values: { amount: 99.9 }, state: 'paid' });
  });

  it('is inert without an enabled client', () => {
    setClient(undefined);
    expect(expectOutcome('a', { key: 'k', within: '1m' })).toBe(false);
    expect(fulfilOutcome('a', { key: 'k' })).toBe(false);
    expect(defineOutcome('a', { within: '1m' }).expect('k')).toBe(false);
  });

  it('records the batch the server tests replay (fixtures/wire-compat/node-outcomes.json)', async () => {
    const { transport, events } = fresh({ release: 'shop@2.0.0', environment: 'production' } as never);
    const orderPaid = defineOutcome<{ amount: string | number; currency: string }, 'paid'>('order.paid', { within: '2m', states: ['paid'], critical: true });
    orderPaid.expect('ord_wire_1', { amount: '120.50', currency: 'TRY' });
    orderPaid.fulfil('ord_wire_1', { amount: 120.5, currency: 'TRY' }, 'paid');
    orderPaid.expect('ord_wire_2', { amount: '10.00', currency: 'TRY' });
    orderPaid.fulfil('ord_wire_2', { amount: 12, currency: 'TRY' }, 'paid');
    expect(await sent(events)).toHaveLength(4);
    if (process.env.ARGUS_WRITE_WIRE_FIXTURE === '1') {
      const file = resolve(__dirname, '../../../fixtures/wire-compat/node-outcomes.json');
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, JSON.stringify({ sdk: '@getargus/node', version: 'main', captured: 'packages/sdk-node/test/outcome.test.ts', batches: transport.batches }, null, 2) + '\n');
    }
  });

  it('parses deadlines', () => {
    expect([outcomeWithinMs('30s'), outcomeWithinMs('2m'), outcomeWithinMs('6h'), outcomeWithinMs('7d'), outcomeWithinMs('1.5h'), outcomeWithinMs(5000)]).toEqual([
      30000, 120000, 21600000, 604800000, 5400000, 5000,
    ]);
    expect([outcomeWithinMs('8d'), outcomeWithinMs('500ms'), outcomeWithinMs('2 weeks'), outcomeWithinMs(Number.NaN)]).toEqual([undefined, undefined, undefined, undefined]);
  });
});

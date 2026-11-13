import { describe, expect, it } from 'vitest';
import { ArgusClient, MemorySpool, type ArgusOptions, type EventInput } from '../src/index';
import { FakeTransport } from './helpers';

function make(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const client = new ArgusClient({ transport, spool: new MemorySpool(), platform: 'node', sessions: false, healthIntervalMs: 0, ...opts });
  const sent = async () => {
    await client.flush();
    return transport.events.map((e) => e.name);
  };
  return { client, sent };
}

const span = (name: string, trace: string, delivery?: EventInput['delivery']): EventInput => {
  const input: EventInput = { kind: 'span', name, trace_id: trace, span_id: 'b'.repeat(16), span: { kind: 'client', start: '2026-11-13T10:00:00.000Z', status: 'ok' } };
  if (delivery) input.delivery = delivery;
  return input;
};

describe('EventInput.delivery: a collector overrides sampling for one event', () => {
  const [T1, T2] = ['1'.repeat(32), '2'.repeat(32)];

  it('`always` is sent although everything is sampled out; `ring` is not sent although everything is sampled in', async () => {
    const out = make({ sampleRate: 0 });
    out.client.emit(span('sampled-out', T1));
    out.client.emit(span('failed-call', T1, 'always'));
    expect(await out.sent()).toEqual(['failed-call']);

    const all = make({ sampleRate: 1 });
    all.client.emit(span('ordinary', T1));
    all.client.emit(span('successful-call', T1, 'ring'));
    expect(await all.sent()).toEqual(['ordinary']);
    expect((await all.client.getHealth()).ring_depth).toBe(1);
  });

  it('a ring-held event travels with an error of its own trace, in order, and only once', async () => {
    const { client, sent } = make({ ringScope: 'trace' });
    client.emit(span('query-of-request-1', T1, 'ring'));
    client.emit(span('query-of-request-2', T2, 'ring'));
    client.captureException(new Error('request 1 failed'), { traceId: T1, name: 'error-1' });
    expect(await sent()).toEqual(['query-of-request-1', 'error-1']);
    client.captureException(new Error('again'), { traceId: T1, name: 'error-1b' });
    client.captureException(new Error('request 2 failed'), { traceId: T2, name: 'error-2' });
    expect(await sent()).toEqual(['query-of-request-1', 'error-1', 'error-1b', 'query-of-request-2', 'error-2']);
  });

  it('aging out of the ring is not a drop: the event was never owed to the server', async () => {
    const { client } = make({ ringSize: 3 });
    for (let i = 0; i < 10; i++) client.emit(span(`call-${i}`, T1, 'ring'));
    const health = await client.getHealth();
    expect(health.ring_depth).toBe(3);
    expect(health.dropped).toEqual({});
    // With no ring at all the event is simply not kept.
    const none = make({ ringSize: 0 });
    none.client.emit(span('call', T1, 'ring'));
    expect((await none.client.getHealth()).dropped).toEqual({});
  });
});

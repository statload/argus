import { describe, expect, it } from 'vitest';
import { ArgusClient, MemorySpool, createCompat, type ArgusEvent, type ArgusOptions } from '../src/index';
import { FakeTransport, fakeClock } from './helpers';

function setup(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  let client: ArgusClient | undefined;
  const api = createCompat<ArgusOptions>({
    init: (o) => (client = new ArgusClient({ transport, spool: new MemorySpool(), clock: fakeClock(), healthIntervalMs: 0, sessions: false, ...opts, ...o })),
    getClient: () => client,
  });
  // Everything delivered so far, in delivery order (events carry a per-runtime sequence).
  const events = async (): Promise<ArgusEvent[]> => {
    await client?.flush(1000);
    return transport.batches.flatMap((b) => b.events as ArgusEvent[]).sort((x, y) => (x.sequence ?? 0) - (y.sequence ?? 0));
  };
  return { api, events };
}

describe('breadcrumb ring', () => {
  it('holds breadcrumbs in memory and sends them, in order, only when an error follows', async () => {
    const { api, events } = setup();
    api.init({});
    api.addBreadcrumb({ category: 'http', message: 'GET /a', level: 'info', data: { status_code: 200 } });
    api.addBreadcrumb({ category: 'efatura', data: { step: 2 } });
    expect(await events()).toHaveLength(0);

    api.captureException(new Error('boom'));
    const sent = await events();
    expect(sent.map((e) => `${e.kind}:${e.name ?? ''}`)).toEqual(['domain:http', 'domain:efatura', 'error:']);
    expect(sent[0]!.attributes).toMatchObject({ status_code: 200, message: 'GET /a' });

    // The ring was consumed: the next error does not repeat them.
    api.captureException(new Error('again'));
    expect((await events()).filter((e) => e.kind === 'domain')).toHaveLength(2);
  });

  it('keeps only the newest entries and does not count aged-out breadcrumbs as drops', async () => {
    const { api, events } = setup({ ringSize: 3 });
    const client = api.init({});
    for (let i = 0; i < 10; i++) api.addBreadcrumb({ category: `c${i}` });
    api.captureMessage('alarm');
    expect((await events()).filter((e) => e.kind === 'domain').map((e) => e.name)).toEqual(['c7', 'c8', 'c9']);
    expect((await client.getHealth()).dropped).toEqual({});
  });

  it("ringScope 'trace': an error takes its own trace's breadcrumbs and untraced ones, others stay", async () => {
    const { api, events } = setup({ ringScope: 'trace' });
    let trace: string | undefined;
    api.init({ contextProvider: () => (trace ? { trace_id: trace } : undefined) } as ArgusOptions);
    trace = 'a'.repeat(32);
    api.addBreadcrumb({ category: 'req-a' });
    trace = 'b'.repeat(32);
    api.addBreadcrumb({ category: 'req-b' });
    trace = undefined;
    api.addBreadcrumb({ category: 'background' });

    trace = 'a'.repeat(32);
    api.captureException(new Error('a failed'));
    expect((await events()).filter((e) => e.kind === 'domain').map((e) => e.name)).toEqual(['req-a', 'background']);

    trace = 'b'.repeat(32);
    api.captureException(new Error('b failed'));
    // Sorted by creation order here; `req-b` was held back until its own trace failed.
    expect((await events()).filter((e) => e.kind === 'domain').map((e) => e.name)).toEqual(['req-a', 'req-b', 'background']);
  });
});

describe('compat call shapes', () => {
  it('captureMessage: level, tags, extra, contexts and fingerprint; a bare message is info', async () => {
    const { api, events } = setup();
    api.init({ tracesSampleRate: 0.05, sendDefaultPii: false });
    api.captureMessage('bank.key_unstable', { level: 'warning', tags: { provider: 'garanti' }, extra: { ref: 'r-1' }, fingerprint: ['bank', 'key'], contexts: { job: { id: 7 } } });
    api.captureMessage('plain');
    api.captureMessage('as level', 'log');
    const [a, b, c] = await events();
    expect(a).toMatchObject({ kind: 'error', level: 'warning', fingerprint: ['bank', 'key'], attributes: { ref: 'r-1', tags: { provider: 'garanti' }, contexts: { job: { id: 7 } } } });
    expect(a!.exception!.values[0]).toMatchObject({ type: 'Message', message: 'bank.key_unstable' });
    expect(b!.level).toBe('info');
    expect(c!.level).toBe('info');
  });

  it('scopes: global tags apply everywhere, withScope is isolated, "{{ default }}" keeps computed grouping', async () => {
    const { api, events } = setup();
    api.init({});
    api.setTag('service', 'workers');
    api.withScope((scope) => {
      scope.setTag('queue', 'payout').setExtra('jobId', '7').setLevel('fatal').setFingerprint(['{{ default }}', 'payout']);
      api.captureException(new Error('inside'));
    });
    api.captureException(new Error('outside'), (scope) => scope.setExtra('only', 'here'));
    const [inside, outside] = await events();
    expect(inside).toMatchObject({ level: 'fatal', attributes: { jobId: '7', tags: { service: 'workers', queue: 'payout' } } });
    expect(inside!.fingerprint).toBeUndefined();
    expect(outside!.attributes).toEqual({ only: 'here', tags: { service: 'workers' } });
  });

  it('setUser keeps only the opaque id; null logs out', async () => {
    const { api, events } = setup();
    api.init({});
    api.setUser({ id: 42, email: 'a@example.com', ip_address: '203.0.113.7' });
    api.captureMessage('m1');
    api.setUser(null);
    api.captureMessage('m2');
    const [m1, m2] = await events();
    expect(m1!.subject_id).toBe('42');
    expect(JSON.stringify(m1)).not.toContain('example.com');
    expect(m2!.subject_id).toBeUndefined();
  });

  it('is inert before init and never throws', async () => {
    const { api } = setup();
    expect(api.captureException(new Error('x'))).toBe('');
    expect(api.captureMessage('x')).toBe('');
    api.addBreadcrumb({ category: 'x' });
    api.setUser({ id: 1 });
    await expect(api.flush()).resolves.toBe(true);
    await expect(api.close()).resolves.toBe(true);
  });
});

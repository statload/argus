import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  ArgusClient,
  MemorySpool,
  captureException,
  getCaptureId,
  getClient,
  hashToUnit,
  init,
  isSensitiveKey,
  linkToRequest,
  scrubEvent,
  startOperation,
  track,
  type ArgusOptions,
  type PersistedSession,
} from '../src/index';
import { FakeTransport, fakeClock } from './helpers';

function make(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const spool = new MemorySpool();
  const client = new ArgusClient({
    transport,
    spool,
    clock: fakeClock(),
    release: 'app@1.2.0+34',
    environment: 'test',
    platform: 'web',
    healthIntervalMs: 0,
    ...opts,
  });
  return { client, transport, spool };
}

describe('client', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-12T10:00:00.000Z'));
  });
  afterEach(() => vi.useRealTimers());

  it('emits session.start first; sequence is strictly increasing per runtime_id', async () => {
    const { client, transport } = make();
    client.track('a');
    client.track('b', { n: 1 });
    await client.flush();
    const ev = transport.events;
    expect(ev.map((e) => e.name)).toEqual(['session.start', 'a', 'b']);
    expect(ev.map((e) => e.sequence)).toEqual([1, 2, 3]);
    expect(new Set(ev.map((e) => e.runtime_id)).size).toBe(1);
    expect(ev[0]!.runtime_id).toBe(client.runtimeId);
    expect(ev[1]).toMatchObject({ kind: 'domain', release: 'app@1.2.0+34', environment: 'test', platform: 'web', occurred_at: '2026-11-12T10:00:00.000Z' });
    expect(ev[1]!.monotonic_ms).toBeTypeOf('number');
    expect(ev[1]!.event_id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  });

  it('session rotates after 30 min of inactivity (session ≠ runtime)', async () => {
    const { client, transport } = make();
    client.track('a');
    const s1 = client.getSessionId();
    await vi.advanceTimersByTimeAsync(29 * 60_000);
    client.track('b');
    expect(client.getSessionId()).toBe(s1);
    await vi.advanceTimersByTimeAsync(29 * 60_000); // activity keeps it alive
    client.track('c');
    expect(client.getSessionId()).toBe(s1);
    await vi.advanceTimersByTimeAsync(30 * 60_000);
    client.track('d');
    const s2 = client.getSessionId();
    expect(s2).not.toBe(s1);
    await client.flush();
    const ev = transport.events;
    expect(ev.filter((e) => e.name === 'session.start').map((e) => e.session_id)).toEqual([s1, s2]);
    expect(ev.find((e) => e.name === 'd')!.session_id).toBe(s2);
    expect(new Set(ev.map((e) => e.runtime_id)).size).toBe(1);
  });

  it('resumes a persisted session without a second session.start', async () => {
    let stored: PersistedSession | null = { id: 'persisted-session', startedAt: Date.now() - 60_000, lastActivityAt: Date.now() - 60_000 };
    const sessionStore = { load: () => stored, save: (s: PersistedSession) => void (stored = s) };
    const { client, transport } = make({ sessionStore });
    client.track('a');
    await client.flush();
    expect(transport.events.map((e) => e.name)).toEqual(['a']);
    expect(transport.events[0]!.session_id).toBe('persisted-session');
    // expired persisted session → new one
    stored = { id: 'old', startedAt: 0, lastActivityAt: Date.now() - 31 * 60_000 };
    const second = make({ sessionStore });
    second.client.track('b');
    expect(second.client.getSessionId()).not.toBe('old');
    expect(stored!.id).toBe(second.client.getSessionId());
  });

  it('reset() clears user scope: the old subject never leaks to new events', async () => {
    const { client, transport } = make();
    client.identify('user-1');
    const epoch = client.getIdentityEpoch();
    client.track('a');
    const op = client.startOperation('offer.submit');
    const s1 = client.getSessionId();
    client.reset();
    expect(client.getIdentityEpoch()).toBe(epoch + 1);
    client.track('b');
    op.succeed();
    client.identify('user-2');
    client.track('c');
    await client.flush();
    const by = (n: string) => transport.events.find((e) => e.name === n)!;
    expect(by('a').subject_id).toBe('user-1');
    expect(by('b').subject_id).toBeUndefined();
    expect(by('b').session_id).not.toBe(s1);
    expect(by('offer.submit.completed').subject_id).toBeUndefined();
    expect(by('offer.submit.completed').attributes).toMatchObject({ identity_changed: true });
    expect(by('c').subject_id).toBe('user-2');
  });

  it('a critical operation marks its start and result events for the server', async () => {
    const { client, transport } = make();
    // An app attribute with the same name cannot unset the flag.
    const pay = client.startOperation('checkout.pay', { cart: 'C1', critical: 'no' }, { critical: true });
    pay.fail('CARD_DECLINED', undefined, { step: 'charge' });
    client.startOperation('search').succeed();
    await client.flush();
    const by = (name: string) => transport.events.find((e) => e.name === name)!;
    const started = '2026-11-12T10:00:00.000Z';
    expect(by('checkout.pay.started').attributes).toEqual({ cart: 'C1', critical: true, operation_event: 'start', operation_started_at: started });
    expect(by('checkout.pay.failed').attributes).toEqual({ cart: 'C1', step: 'charge', critical: true, operation_event: 'result', operation_started_at: started });
    expect(by('search.started').attributes).toEqual({ operation_event: 'start', operation_started_at: started });
    expect(by('search.completed').attributes).toEqual({ operation_event: 'result', operation_started_at: started });
  });

  it("an operation's start and result are marked; its steps are not, whatever they are named", async () => {
    const { client, transport } = make();
    // An app attribute of the same name cannot change the marker.
    const op = client.startOperation('checkout', { operation_event: 'result' });
    op.track('payment.completed', { amount: 5 });
    op.succeed();
    await client.flush();
    const ev = transport.events.filter((e) => e.operation_id === op.operation_id);
    expect(ev.map((e) => [e.name, e.attributes?.operation_event])).toEqual([
      ['checkout.started', 'start'],
      ['payment.completed', undefined],
      ['checkout.completed', 'result'],
    ]);
  });

  it('startOperation emits typed domain events with duration/outcome', async () => {
    const { client, transport } = make();
    const ok = client.startOperation('listing.publish', { listing: 'L1' });
    await vi.advanceTimersByTimeAsync(420);
    ok.succeed();
    ok.fail('LATE'); // ignored: already finished
    const bad = client.startOperation('offer.submit');
    await vi.advanceTimersByTimeAsync(100);
    const err = new Error('limit');
    bad.fail('OFFER_LIMIT', err);
    const cancelled = client.startOperation('checkout');
    cancelled.cancel();
    await client.flush();
    const ev = transport.events;
    const names = ev.map((e) => e.name ?? e.kind);
    expect(names).toEqual(['session.start', 'listing.publish.started', 'listing.publish.completed', 'offer.submit.started', 'error', 'offer.submit.failed', 'checkout.started', 'checkout.cancelled']);
    const completed = ev[2]!;
    expect(completed).toMatchObject({ kind: 'domain', outcome: 'ok', duration_ms: 420, operation_id: ok.operation_id, attributes: { listing: 'L1' } });
    const failed = ev[5]!;
    expect(failed).toMatchObject({ outcome: 'error', error_code: 'OFFER_LIMIT', duration_ms: 100, operation_id: bad.operation_id });
    expect(ev[4]).toMatchObject({ kind: 'error', operation_id: bad.operation_id, error_code: 'OFFER_LIMIT' });
    expect(ev[7]).toMatchObject({ outcome: 'cancelled' });
    expect(ok.operation_id).not.toBe(bad.operation_id);
  });

  it('capture-id dedup: the same Error via explicit + global + boundary yields ONE event', async () => {
    const { client, transport } = make();
    const err = new TypeError('boom');
    const id1 = client.captureException(err);
    const id2 = client.captureException(err, { mechanism: 'onerror', handled: false });
    const id3 = client.captureException(err, { mechanism: 'error_boundary', componentStack: 'at App' });
    expect(id1).toBeDefined();
    expect(id2).toBe(id1);
    expect(id3).toBe(id1);
    expect(getCaptureId(err)).toBe(id1);
    // a wrapper whose cause was already captured is the same occurrence
    const wrapper = new Error('wrapped', { cause: err });
    expect(client.captureException(wrapper, { mechanism: 'trpc' })).toBe(id1);
    // and the other way round: capturing a wrapper marks its cause chain
    const root = new Error('root');
    const outer = new Error('outer', { cause: root });
    const id4 = client.captureException(outer);
    expect(client.captureException(root)).toBe(id4);
    await client.flush();
    const errors = transport.events.filter((e) => e.kind === 'error');
    expect(errors).toHaveLength(2);
    expect(errors[0]!.exception).toMatchObject({ capture_id: id1, mechanism: 'explicit', handled: true, fatal: false });
    expect(errors[0]!.exception!.values[0]).toMatchObject({ type: 'TypeError', message: 'boom' });
    expect(errors[1]!.exception!.values.map((v) => v.message)).toEqual(['outer', 'root']);
  });

  it('cause chain is bounded and cycle-safe; non-Error throwables are normalised', async () => {
    const { client, transport } = make();
    const a: any = new Error('a');
    const b: any = new Error('b', { cause: a });
    a.cause = b;
    client.captureException(b);
    let deep: Error = new Error('e0');
    for (let i = 1; i < 20; i++) deep = new Error(`e${i}`, { cause: deep });
    client.captureException(deep);
    client.captureException('plain string with a@b.co');
    client.captureException({ code: 7, secretValue: 'x' });
    client.captureException(null);
    client.captureException(undefined);
    client.captureException(42);
    client.captureException({ name: 'CustomError', message: 'duck', stack: 'CustomError: duck\n    at f (/a.js:1:1)' });
    await client.flush();
    const errors = transport.events.filter((e) => e.kind === 'error').map((e) => e.exception!.values);
    expect(errors[0]!.map((v) => v.message)).toEqual(['b', 'a']);
    expect(errors[1]).toHaveLength(8);
    expect(errors[1]![0]!.message).toBe('e19');
    expect(errors[2]).toEqual([{ type: 'NonError', message: 'plain string with [email]' }]);
    expect(errors[3]).toEqual([{ type: 'NonError', message: 'Non-Error object thrown with keys: code, secretValue' }]);
    expect(errors[4]![0]!.message).toBe('null');
    expect(errors[5]![0]!.message).toBe('undefined');
    expect(errors[6]![0]!.message).toBe('42');
    expect(errors[7]![0]).toMatchObject({ type: 'CustomError', message: 'duck' });
    expect(errors[7]![0]!.stack!.frames[0]).toMatchObject({ function: 'f', file: '/a.js', line: 1, column: 1 });
  });

  it('scrubs before spooling', async () => {
    const { client, spool } = make();
    client.track('login.failed', { email: 'a@b.co', password: 'hunter2', url: 'https://api.example.com/users/42?token=abc' });
    client.captureException(new Error('user ayse@example.com failed'));
    await client.settled();
    const raw = JSON.stringify(await spool.peekBatch({ maxEvents: 10, maxBytes: 1e9 }));
    expect(raw).not.toContain('a@b.co');
    expect(raw).not.toContain('hunter2');
    expect(raw).not.toContain('ayse@example.com');
    expect(raw).not.toContain('token=abc');
    expect(raw).toContain('https://api.example.com/users/:id');
  });

  it('deterministic session sampling: unsampled sessions hold low-value events in a ring promoted by errors', async () => {
    // Find ids on both sides of the 0.5 threshold through the injected id generator.
    const mk = (sampledWanted: boolean) => {
      let n = 0;
      const base = make().client.ids;
      const ids = {
        ...base,
        uuid: () => {
          for (;;) {
            const id = base.uuid();
            // call #2 is the first session id (call #1 is the runtime id)
            if (++n !== 2 || hashToUnit(id) < 0.5 === sampledWanted) return id;
            n--;
          }
        },
      };
      return make({ sampleRate: 0.5, ids, ringSize: 3 });
    };
    const sampled = mk(true);
    sampled.client.track('a');
    await sampled.client.flush();
    expect(sampled.transport.events.map((e) => e.name)).toEqual(['session.start', 'a']);
    expect((await sampled.client.getHealth()).sampled).toBe(true);

    const un = mk(false);
    for (const n of ['a', 'b', 'c', 'd']) un.client.track(n);
    un.client.emit({ kind: 'network', name: 'http.client', attributes: { method: 'GET' } });
    await un.client.flush();
    // session.start is always sent (coverage for crash-free maths); telemetry is held back
    expect(un.transport.events.map((e) => e.name)).toEqual(['session.start']);
    let h = await un.client.getHealth();
    expect(h).toMatchObject({ sampled: false, sample_rate: 0.5, ring_depth: 3 });
    expect(h.dropped).toEqual({ sampled_out: 2 });
    // an error is always sent and promotes the ring, in order, before itself; over the shared
    // ring a successful request gives way before the operation steps
    un.client.captureException(new Error('boom'));
    await un.client.flush();
    expect(un.transport.events.map((e) => e.name ?? e.kind)).toEqual(['session.start', 'b', 'c', 'd', 'error']);
    h = await un.client.getHealth();
    expect(h.ring_depth).toBe(0);
    const seqs = un.transport.events.map((e) => e.sequence!);
    expect([...seqs].sort((x, y) => x - y)).toEqual(seqs);
  });

  it('sdk.health event carries queue depth, drops, last success, capabilities and survives scrubbing', async () => {
    const { client, transport } = make({ sampleRate: 1 });
    client.setCapability('unhandled_rejection', 'fatal_only');
    client.setCapability('durable_spool', false);
    client.track('a');
    await client.flush();
    client.health.drop('overflow_low', 2);
    client.health.drop('rejected:invalid_schema');
    await client.emitHealth();
    await client.flush();
    const h = transport.events.find((e) => e.kind === 'health')!;
    expect(h.name).toBe('sdk.health');
    expect(h.attributes).toMatchObject({
      queue_depth: 0,
      dropped: { overflow_low: 2, 'rejected:invalid_schema': 1 },
      last_success_at: '2026-11-12T10:00:00.000Z',
      capabilities: { unhandled_rejection: 'fatal_only', durable_spool: false },
      storage: 'memory',
      sample_rate: 1,
      sampled: true,
    });
    expect(JSON.stringify(h)).not.toContain('[redacted]');
    for (const k of Object.keys(h.attributes!)) expect(isSensitiveKey(k), k).toBe(false);
    expect(scrubEvent(h)).toEqual(h); // idempotent: the server-side pass changes nothing
  });

  it('periodic health only when counters changed', async () => {
    const { client, transport } = make({ healthIntervalMs: 60_000 });
    client.track('a');
    await vi.advanceTimersByTimeAsync(61_000 + 5_000);
    expect(transport.events.filter((e) => e.kind === 'health')).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(transport.events.filter((e) => e.kind === 'health')).toHaveLength(1);
    client.health.drop('ttl_expired');
    await vi.advanceTimersByTimeAsync(66_000);
    expect(transport.events.filter((e) => e.kind === 'health')).toHaveLength(2);
    client.close();
  });

  it('ambient context provider (per request) overrides global scope without leaking', async () => {
    let ambient: Record<string, unknown> | undefined;
    const { client, transport } = make({ sessions: false, contextProvider: () => ambient });
    ambient = { subject_id: 'req-user', trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', span_id: '00f067aa0ba902b7', request_id: 'req-1', attributes: { route: '/a' } };
    client.track('in');
    ambient = undefined;
    client.track('out');
    await client.flush();
    const [a, b] = transport.events;
    expect(a).toMatchObject({ subject_id: 'req-user', trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', span_id: '00f067aa0ba902b7', request_id: 'req-1', attributes: { route: '/a' } });
    expect(a!.session_id).toBeUndefined();
    expect(b!.subject_id).toBeUndefined();
    expect(b!.trace_id).toBeUndefined();
  });

  it('beforeSend can drop; a throwing hook or adapter never reaches the host', async () => {
    const { client, transport } = make({ beforeSend: (e) => (e.name === 'drop' ? null : e) });
    client.track('drop');
    client.track('keep');
    await client.flush();
    expect(transport.events.map((e) => e.name)).toEqual(['session.start', 'keep']);
    expect((await client.getHealth()).dropped.before_send).toBe(1);

    const hostile = make({
      beforeSend: () => {
        throw new Error('hook');
      },
      contextProvider: () => {
        throw new Error('ctx');
      },
    });
    expect(() => hostile.client.track('x')).not.toThrow();
    expect(() => hostile.client.captureException(new Error('y'))).not.toThrow();
    expect((await hostile.client.getHealth()).sdk_errors).toBeGreaterThan(0);
  });

  it('global facade is safe before init and with a disabled client', async () => {
    expect(() => track('x')).not.toThrow();
    expect(startOperation('op').operation_id).toBe('');
    const c = init({}); // no DSN / transport → disabled
    expect(c.enabled).toBe(false);
    expect(getClient()).toBe(c);
    expect(captureException(new Error('x'))).toBeUndefined();
    const live = init({ dsn: 'https://pk_live_abc@ingest.example.com:8443', fetch: (async () => ({ status: 503, headers: { get: () => null }, text: async () => '' })) as never, healthIntervalMs: 0 });
    expect(live.enabled).toBe(true);
    expect(live.ingestUrl).toBe('https://ingest.example.com:8443/v1/events');
    expect(init({ dsn: 'not a dsn' }).enabled).toBe(false);
    live.close();
  });

  it('trace headers only for allowlisted first-party origins', () => {
    const { client } = make({ tracePropagationTargets: ['https://api.example.com', /^https:\/\/.*\.internal\.example$/] });
    const ctx = { trace_id: '4bf92f3577b34da6a3ce929d0e0e4736', span_id: '00f067aa0ba902b7' };
    expect(client.traceHeaders('https://api.example.com/v1/x', ctx)).toEqual({ traceparent: '00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01' });
    expect(client.traceHeaders('https://svc.internal.example/x', ctx).traceparent).toBeDefined();
    expect(client.traceHeaders('https://evil.example/x?u=https://api.example.com', ctx)).toEqual({});
    expect(client.traceHeaders('https://api.example.com.evil.io/x', ctx)).toEqual({});
    expect(client.traceHeaders('/relative', ctx, 'https://api.example.com')).toHaveProperty('traceparent');
    // Same-origin is first-party by definition; another origin still needs an allowlist entry.
    expect(client.traceHeaders('/relative', ctx, 'https://app.example.com')).toHaveProperty('traceparent');
    expect(client.traceHeaders('https://app.example.com/x', ctx, 'https://app.example.com')).toHaveProperty('traceparent');
    expect(client.traceHeaders('https://cdn.example.net/x', ctx, 'https://app.example.com')).toEqual({});
    expect(make().client.traceHeaders('/relative', ctx, 'https://app.example.com')).toHaveProperty('traceparent');
    expect(make().client.traceHeaders('https://api.example.com/x', ctx)).toEqual({});
  });

  it('captureMessage emits a stackless error with level, attributes and a bounded fingerprint', async () => {
    const { client, spool } = make();
    const events = async () => (await spool.peekBatch({ maxEvents: 50, maxBytes: 1e9 })).map((r) => r.event);
    const id = client.captureMessage('kart mutabakat farki', { level: 'warning', attributes: { alan: 'tutar', email: 'a@b.co' }, fingerprint: ['kart-mutabakat', '', 'x'.repeat(300), ...Array(10).fill('p')] });
    expect(id).toMatch(/^[0-9a-f-]{36}$/);
    await client.settled();
    const ev = (await events()).find((e) => e.kind === 'error')!;
    expect(ev.level).toBe('warning');
    expect(ev.exception).toMatchObject({ handled: true, mechanism: 'message', capture_id: id, values: [{ type: 'Message', message: 'kart mutabakat farki' }] });
    expect(ev.attributes).toEqual({ alan: 'tutar', email: '[email]' });
    expect(ev.fingerprint).toHaveLength(8);
    expect(ev.fingerprint![0]).toBe('kart-mutabakat');
    expect(ev.fingerprint![1]).toHaveLength(128);
    // captureException passes the key through as well.
    client.captureException(new Error('x'), { fingerprint: ['teklif-odeme-degismez'] });
    await client.settled();
    expect((await events()).filter((e) => e.kind === 'error')[1]!.fingerprint).toEqual(['teklif-odeme-degismez']);
  });
});

describe('the call of a tRPC batch (ADR 0025)', () => {
  it('names the call only for an error proven to come from its request; an app attribute wins; hostile shapes name nothing', async () => {
    const { client, transport } = make();
    const response = {};
    linkToRequest(response, { trace_id: 'a'.repeat(32), span_id: 'b'.repeat(16) });
    const trpcError = (path: unknown, meta: unknown = { response }) => Object.assign(new Error('x'), { shape: {}, data: { path }, meta });
    client.captureException(trpcError('offer.quote'));
    client.captureException(trpcError('offer.quote'), { attributes: { procedure_path: 'mine' } });
    client.captureException(trpcError('offer.quote', null)); // no request: nothing proves the call either
    client.captureException(trpcError('jane doe@example.com'));
    client.captureException(Object.defineProperty(Object.assign(new Error('y'), { meta: { response } }), 'data', { get: () => { throw new Error('hostile'); } }));
    await client.flush();
    const errors = transport.events.filter((e) => e.kind === 'error');
    expect(errors.map((e) => [e.span_id, (e.attributes as Record<string, unknown> | undefined)?.procedure_path])).toEqual([
      ['b'.repeat(16), 'offer.quote'],
      ['b'.repeat(16), 'mine'],
      [undefined, undefined],
      ['b'.repeat(16), undefined],
      ['b'.repeat(16), undefined],
    ]);
  });
});

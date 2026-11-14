import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DELIVERY_CONFIG,
  DeliveryEngine,
  HealthState,
  MemorySpool,
  PRIORITY,
  createIdGenerator,
  type ArgusEvent,
  type DeliveryConfig,
  type EventKind,
  type Spool,
} from '../src/index';
import { FakeTransport, acceptAll, fakeClock, networkError, status } from './helpers';

const ids = createIdGenerator();
let seq = 0;
function ev(kind: EventKind = 'domain', extra: Partial<ArgusEvent> = {}): ArgusEvent {
  return {
    event_id: ids.uuid(),
    kind,
    name: `e${++seq}`,
    occurred_at: new Date().toISOString(),
    sequence: seq,
    runtime_id: 'rt-1',
    release: 'app@1.0.0',
    ...extra,
  };
}

function setup(config: Partial<DeliveryConfig> = {}, spool: Spool = new MemorySpool(), random = () => 0.5) {
  const transport = new FakeTransport();
  const health = new HealthState();
  const engine = new DeliveryEngine({
    spool,
    transport,
    clock: fakeClock(),
    timers: { setTimeout: (fn, ms) => setTimeout(fn, ms), clearTimeout: (h) => clearTimeout(h as never) },
    ids,
    random,
    sdk: { name: 'test', version: '0' },
    health,
    config: { ...DEFAULT_DELIVERY_CONFIG, ...config },
  });
  return { transport, health, engine, spool };
}

describe('delivery engine', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-12T10:00:00.000Z'));
  });
  afterEach(() => vi.useRealTimers());

  it('an event spooled again while its first copy is in flight is gone once the ACK arrives (no re-send)', async () => {
    // A crash report the next launch drains again while the queue's copy is being uploaded
    // (G6 crash matrix, `ack_loss` with the Rust core: one extra upload after the ACK).
    const inner = new MemorySpool();
    let puts = 0;
    const slow: Spool = {
      kind: 'slow',
      // The second write (the re-spooled copy) takes 10 ms, like a native or SQLite write.
      put: async (r) => (++puts === 2 ? await new Promise((d) => setTimeout(d, 10)) : undefined, inner.put(r)),
      peekBatch: (o) => inner.peekBatch(o),
      ack: (i) => inner.ack(i),
      delete: (i) => inner.delete(i),
      size: () => inner.size(),
      prune: (o) => inner.prune(o),
    };
    const { engine, transport, spool } = setup({}, slow);
    const crash = ev('crash');
    engine.enqueue(crash);
    let release!: () => void;
    const gate = new Promise<void>((r) => (release = r));
    transport.script(async (req) => {
      await gate;
      return acceptAll(req);
    });
    const flushed = engine.flush();
    await vi.advanceTimersByTimeAsync(0);
    expect(transport.requests).toHaveLength(1);
    engine.enqueue({ ...crash }); // same event id, put while the request is in flight
    await vi.advanceTimersByTimeAsync(0);
    release();
    await vi.advanceTimersByTimeAsync(20);
    await flushed;
    await engine.settled();
    expect((await spool.size()).count).toBe(0);
    await engine.flush();
    expect(transport.requests).toHaveLength(1);
  });

  it('flushes after 5 s and deletes only after ACK', async () => {
    const { engine, transport, spool, health } = setup();
    engine.enqueue(ev());
    engine.enqueue(ev());
    await vi.advanceTimersByTimeAsync(4_999);
    expect(transport.requests).toHaveLength(0);
    expect((await spool.size()).count).toBe(2);
    await vi.advanceTimersByTimeAsync(1);
    expect(transport.requests).toHaveLength(1);
    expect(transport.batches[0]!.events).toHaveLength(2);
    expect((await spool.size()).count).toBe(0);
    expect(health.delivered).toBe(2);
    expect(health.lastSuccessAt).toBeDefined();
  });

  it('flushes immediately at 50 events', async () => {
    const { engine, transport } = setup();
    for (let i = 0; i < 50; i++) engine.enqueue(ev());
    await vi.advanceTimersByTimeAsync(0);
    expect(transport.requests).toHaveLength(1);
    expect(transport.batches[0]!.events).toHaveLength(50);
  });

  it('flushes immediately at the 256 KiB byte target and splits batches by bytes', async () => {
    const { engine, transport } = setup();
    const big = { blob: 'x'.repeat(2000) };
    for (let i = 0; i < 10; i++) {
      engine.enqueue(ev('domain', { attributes: Object.fromEntries(Array.from({ length: 14 }, (_, k) => [`k${k}`, big.blob])) }));
    }
    await vi.advanceTimersByTimeAsync(0);
    expect(transport.requests.length).toBeGreaterThanOrEqual(1);
    for (const r of transport.requests) expect(r.body.length).toBeLessThanOrEqual(256 * 1024 + 1024);
    expect(transport.requests.flatMap((r) => r.batch.events)).toHaveLength(10);
  });

  it('hoists identical fields into defaults', async () => {
    const { engine, transport } = setup();
    engine.enqueue(ev('domain', { session_id: 's1' }));
    engine.enqueue(ev('domain', { session_id: 's1', environment: 'prod' }));
    await engine.flush();
    const b = transport.batches[0]!;
    expect(b.schema_version).toBe(1);
    expect(b.defaults).toEqual({ release: 'app@1.0.0', runtime_id: 'rt-1', session_id: 's1' });
    expect(b.events[0]!.release).toBeUndefined();
    expect(b.events[1]!.environment).toBe('prod'); // present in only one event → stays on the event
    expect(b.events[0]!.sequence).toBeDefined();
  });

  it('per-event ACK: accepted/duplicate deleted, rejected deleted + counted, retryable kept', async () => {
    const { engine, transport, spool, health } = setup();
    const events = [ev(), ev(), ev(), ev()];
    for (const e of events) engine.enqueue(e);
    const outcomes = ['accepted', 'duplicate', 'rejected', 'retryable'] as const;
    transport.script((req) => ({
      type: 'response',
      status: 200,
      response: {
        schema_version: 1,
        batch_id: req.batch.batch_id,
        results: req.batch.events.map((e, i) =>
          i === 2
            ? { event_id: e.event_id, status: 'rejected', reason: 'invalid_schema' }
            : i === 3
              ? { event_id: e.event_id, status: 'retryable', reason: 'quota' }
              : { event_id: e.event_id, status: outcomes[i]! },
        ),
      },
    }));
    await engine.flush();
    expect((await spool.size()).count).toBe(1);
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 1e9 }))[0]!.id).toBe(events[3]!.event_id);
    expect(health.dropped).toEqual({ 'rejected:invalid_schema': 1 });
    expect(health.delivered).toBe(2);
    // retried later with the SAME event id
    await vi.advanceTimersByTimeAsync(10_000);
    expect(transport.requests).toHaveLength(2);
    expect(transport.ids(1)).toEqual([events[3]!.event_id]);
    expect((await spool.size()).count).toBe(0);
  });

  it('server quota / sampling drops are terminal: deleted, counted by reason, never retried, no backoff', async () => {
    const { engine, transport, spool, health } = setup();
    const events = [ev('network'), ev('network'), ev('span'), ev('error')];
    for (const e of events) engine.enqueue(e);
    const reasons = ['quota_exceeded', 'quota_exceeded', 'sampled'] as const;
    transport.script((req) => ({
      type: 'response',
      status: 200,
      response: {
        schema_version: 1,
        batch_id: req.batch.batch_id,
        results: req.batch.events.map((e, i) =>
          i < 3 ? { event_id: e.event_id, status: 'rejected', reason: reasons[i]! } : { event_id: e.event_id, status: 'accepted' },
        ),
      },
    }));
    await engine.flush();
    expect((await spool.size()).count).toBe(0);
    expect(health.dropped).toEqual({ 'rejected:quota_exceeded': 2, 'rejected:sampled': 1 });
    expect(health.delivered).toBe(1);
    // Not a delivery failure: the next event goes out on the normal schedule, without the dropped ones.
    expect(health.consecutiveFailures).toBe(0);
    expect(health.lastFailure).toBeUndefined();
    const next = ev();
    engine.enqueue(next);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(transport.requests).toHaveLength(2);
    expect(transport.ids(1)).toEqual([next.event_id]);
    await vi.advanceTimersByTimeAsync(600_000);
    expect(transport.requests).toHaveLength(2);
  });

  it('event the server did not mention stays spooled; null event_id + index is honoured', async () => {
    const { engine, transport, spool, health } = setup();
    const a = ev();
    const b = ev();
    const c = ev();
    for (const e of [a, b, c]) engine.enqueue(e);
    transport.script((req) => ({
      type: 'response',
      status: 200,
      response: {
        schema_version: 1,
        batch_id: req.batch.batch_id,
        results: [
          { event_id: a.event_id, status: 'accepted' },
          { event_id: null, index: 1, status: 'rejected', reason: 'invalid_schema' },
        ],
      },
    }));
    await engine.flush();
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 1e9 })).map((r) => r.id)).toEqual([c.event_id]);
    expect(health.dropped['rejected:invalid_schema']).toBe(1);
  });

  it('ACK loss (network error / timeout) retries the same event ids with a stable batch_id', async () => {
    const { engine, transport, spool, health } = setup();
    const a = ev();
    const b = ev();
    engine.enqueue(a);
    engine.enqueue(b);
    // The server may have committed, but the response never arrived.
    transport.script(networkError, () => ({ type: 'network_error', timeout: true }));
    await engine.flush();
    expect((await spool.size()).count).toBe(2);
    expect(health.lastFailure).toBe('network');
    await vi.advanceTimersByTimeAsync(60_000);
    expect(transport.requests).toHaveLength(3);
    expect(transport.ids(1)).toEqual([a.event_id, b.event_id]);
    expect(transport.ids(2)).toEqual([a.event_id, b.event_id]);
    expect(transport.batches[1]!.batch_id).toBe(transport.batches[0]!.batch_id);
    expect(transport.batches[2]!.batch_id).toBe(transport.batches[0]!.batch_id);
    expect((await spool.size()).count).toBe(0);
    expect(health.consecutiveFailures).toBe(0);
  });

  it('200 with an unreadable body is an unknown outcome → keep and retry', async () => {
    const { engine, transport, spool } = setup();
    engine.enqueue(ev());
    transport.script(status(200));
    await engine.flush();
    expect((await spool.size()).count).toBe(1);
    await vi.advanceTimersByTimeAsync(10_000);
    expect((await spool.size()).count).toBe(0);
  });

  it('413 halves the batch; a single event that still gets 413 is dropped as too_large', async () => {
    const { engine, transport, spool, health } = setup();
    const events = Array.from({ length: 8 }, () => ev());
    for (const e of events) engine.enqueue(e);
    const poison = events[0]!.event_id;
    transport.fallback = (req) =>
      req.batch.events.some((e) => e.event_id === poison) ? { type: 'response', status: 413 } : acceptAll(req);
    await engine.flush();
    expect(transport.requests.map((r) => r.batch.events.length).slice(0, 4)).toEqual([8, 4, 2, 1]);
    expect(health.dropped).toEqual({ too_large: 1 });
    expect((await spool.size()).count).toBe(0);
    expect(health.delivered).toBe(7);
    // every other event was delivered exactly once
    const delivered = transport.requests.filter((r) => !r.batch.events.some((e) => e.event_id === poison)).flatMap((r) => r.batch.events.map((e) => e.event_id));
    expect(delivered.sort()).toEqual(events.slice(1).map((e) => e.event_id).sort());
  });

  it('400 is terminal for the batch', async () => {
    const { engine, transport, spool, health } = setup();
    engine.enqueue(ev());
    engine.enqueue(ev());
    transport.script(status(400));
    await engine.flush();
    expect((await spool.size()).count).toBe(0);
    expect(health.dropped).toEqual({ bad_request: 2 });
    expect(transport.requests).toHaveLength(1);
  });

  it('429/503: exponential backoff with full jitter, capped at 5 min', async () => {
    const { engine, transport, spool } = setup({}, new MemorySpool(), () => 0.999999);
    engine.enqueue(ev());
    transport.fallback = status(503);
    await engine.flush();
    const times: number[] = [Date.now()];
    let seen = 1;
    for (let i = 0; i < 12; i++) {
      // step until the next attempt happens
      while (transport.requests.length === seen) await vi.advanceTimersByTimeAsync(250);
      seen = transport.requests.length;
      times.push(Date.now());
    }
    const gaps = times.slice(1).map((t, i) => t - times[i]!);
    // ceilings: 1s, 2s, 4s, … (random≈1 → delay≈ceiling)
    expect(gaps[0]).toBeGreaterThanOrEqual(900);
    expect(gaps[0]).toBeLessThanOrEqual(1_500);
    expect(gaps[2]).toBeGreaterThanOrEqual(3_900);
    expect(gaps[2]).toBeLessThanOrEqual(4_500);
    expect(Math.max(...gaps)).toBeLessThanOrEqual(5 * 60_000 + 500);
    expect(gaps[gaps.length - 1]).toBeGreaterThanOrEqual(5 * 60_000 - 500);
    expect((await spool.size()).count).toBe(1);
  });

  it('full jitter uses the random source (0 → immediate eligibility)', async () => {
    const { engine, transport } = setup({}, new MemorySpool(), () => 0);
    engine.enqueue(ev());
    transport.script(status(429));
    await engine.flush();
    await vi.advanceTimersByTimeAsync(60);
    expect(transport.requests).toHaveLength(2);
  });

  it('honours Retry-After', async () => {
    const { engine, transport, spool } = setup();
    engine.enqueue(ev());
    transport.script(status(429, 120_000));
    await engine.flush();
    await vi.advanceTimersByTimeAsync(119_000);
    expect(transport.requests).toHaveLength(1);
    // an explicit flush during the window does not hammer the server either
    await engine.flush();
    expect(transport.requests).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1_100);
    expect(transport.requests).toHaveLength(2);
    expect((await spool.size()).count).toBe(0);
  });

  it('401/403 opens an exponential circuit breaker (max 1 h) and keeps the spool', async () => {
    const { engine, transport, spool, health } = setup();
    engine.enqueue(ev());
    transport.fallback = status(401);
    await engine.flush();
    expect(engine.circuitOpen).toBe(true);
    expect(health.circuitOpen).toBe(true);
    // new events while open are spooled but not sent
    engine.enqueue(ev());
    await vi.advanceTimersByTimeAsync(59_000);
    await engine.flush({ ignoreBackoff: true });
    expect(transport.requests).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(1_100); // 60 s
    expect(transport.requests).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(119_000);
    expect(transport.requests).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1_100); // +120 s
    expect(transport.requests).toHaveLength(3);
    // keep failing: the window never exceeds one hour
    const before = transport.requests.length;
    await vi.advanceTimersByTimeAsync(24 * 3600_000);
    const attempts = transport.requests.length - before;
    expect(attempts).toBeGreaterThanOrEqual(22);
    expect(attempts).toBeLessThanOrEqual(30);
    expect((await spool.size()).count).toBe(2);
    // credential fixed → closes and drains
    transport.fallback = acceptAll;
    await vi.advanceTimersByTimeAsync(3600_000);
    expect((await spool.size()).count).toBe(0);
    expect(engine.circuitOpen).toBe(false);
  });

  it('TTL: 72 h for normal events, 7 d for errors', async () => {
    const { engine, transport, spool, health } = setup();
    transport.fallback = networkError;
    engine.enqueue(ev('domain'));
    engine.enqueue(ev('error', { exception: { values: [{ type: 'Error', message: 'x' }] } }));
    await engine.flush();
    await vi.advanceTimersByTimeAsync(72 * 3600_000 + 10 * 60_000);
    expect((await spool.size()).count).toBe(1);
    expect(health.dropped.ttl_expired).toBe(1);
    await vi.advanceTimersByTimeAsync(4 * 24 * 3600_000);
    expect((await spool.size()).count).toBe(0);
    expect(health.dropped.ttl_expired).toBe(2);
  });

  it('bounded spool: drops debug/network first, then domain, errors last — each counted', async () => {
    const { engine, spool, health, transport } = setup({ maxSpoolEvents: 6, flushAt: 1000 });
    transport.fallback = networkError;
    const net = [ev('network'), ev('network')];
    const dbg = ev('domain', { level: 'debug' });
    const dom = [ev('domain'), ev('domain')];
    const err = ev('error', { exception: { values: [{ type: 'Error', message: 'x' }] } });
    for (const e of [net[0]!, dom[0]!, err, dbg, net[1]!, dom[1]!]) engine.enqueue(e);
    await engine.settled();
    expect((await spool.size()).count).toBe(6);
    const idsLeft = async () => (await spool.peekBatch({ maxEvents: 100, maxBytes: 1e9 })).map((r) => r.id);
    // +2 errors → the two oldest low-priority records go
    const e2 = ev('error', { exception: { values: [{ type: 'Error', message: 'y' }] } });
    const e3 = ev('error', { exception: { values: [{ type: 'Error', message: 'z' }] } });
    engine.enqueue(e2);
    engine.enqueue(e3);
    await engine.settled();
    expect(await idsLeft()).toEqual([dom[0]!.event_id, err.event_id, net[1]!.event_id, dom[1]!.event_id, e2.event_id, e3.event_id]);
    expect(health.dropped).toEqual({ overflow_low: 2 });
    // +2 crashes → last low one, then the oldest domain
    engine.enqueue(ev('crash', { exception: { values: [{ type: 'Error', message: 'c' }] } }));
    engine.enqueue(ev('crash', { exception: { values: [{ type: 'Error', message: 'c' }] } }));
    await engine.settled();
    expect(health.dropped).toEqual({ overflow_low: 3, overflow_normal: 1 });
    // fill with crashes: domain goes, then errors (oldest first), crashes are the last to go
    for (let i = 0; i < 4; i++) engine.enqueue(ev('crash', { exception: { values: [{ type: 'Error', message: 'c' }] } }));
    await engine.settled();
    expect(health.dropped).toEqual({ overflow_low: 3, overflow_normal: 2, overflow_error: 3 });
    expect((await spool.peekBatch({ maxEvents: 100, maxBytes: 1e9 })).every((r) => r.priority === PRIORITY.CRASH)).toBe(true);
  });

  it('bounded spool by bytes', async () => {
    const { engine, spool, health, transport } = setup({ maxSpoolBytes: 4000, flushAt: 1000, batchBytes: 1e9 });
    transport.fallback = networkError;
    for (let i = 0; i < 10; i++) engine.enqueue(ev('network', { attributes: { pad: 'x'.repeat(900) } }));
    await engine.settled();
    const size = await spool.size();
    expect(size.bytes).toBeLessThanOrEqual(4000);
    expect(health.dropped.overflow_low).toBe(10 - size.count);
  });

  it('oversized event: stack/attributes are truncated to fit 32 KiB, hopeless ones are dropped', async () => {
    const { engine, spool, health } = setup({ flushAt: 1000 });
    const frames = Array.from({ length: 128 }, (_, i) => ({ function: `fn${i}`, file: `https://app.example/static/chunk-${i}.js`, line: i + 1, column: 1, in_app: true }));
    engine.enqueue(
      ev('error', {
        attributes: { a: 'x'.repeat(2000), b: 'y'.repeat(2000) },
        exception: { values: [{ type: 'Error', message: 'boom', stack: { format: 'js', frames, raw: 'r'.repeat(16000) } }, { type: 'Error', message: 'cause', stack: { format: 'js', frames, raw: 'r'.repeat(16000) } }] },
      }),
    );
    await engine.settled();
    const [rec] = await spool.peekBatch({ maxEvents: 1, maxBytes: 1e9 });
    expect(rec!.bytes).toBeLessThanOrEqual(32 * 1024);
    expect(rec!.event.exception!.values[0]!.stack!.raw).toBeUndefined();
    expect(rec!.event.exception!.values[0]!.stack!.frames[0]!.function).toBe('fn0');
    expect(rec!.event.attributes!.argus_truncated).toBe(true);
    // cannot be made to fit
    engine.enqueue(ev('domain', { name: 'x', span: { kind: 'internal', start: 's'.repeat(40_000) } as never }));
    await engine.settled();
    expect(health.dropped.too_large).toBe(1);
    expect((await spool.size()).count).toBe(1);
  });

  it('keepalive flush: sized for the channel, unconfirmed (beacon) is not an ACK', async () => {
    const { engine, transport, spool } = setup({ flushAt: 1000 });
    transport.keepaliveMaxBytes = 600;
    for (let i = 0; i < 5; i++) engine.enqueue(ev('domain', { attributes: { pad: 'x'.repeat(150) } }));
    transport.script(() => ({ type: 'unconfirmed' }));
    await engine.flush({ keepalive: true });
    expect(transport.requests).toHaveLength(1);
    expect(transport.requests[0]!.keepalive).toBe(true);
    expect(transport.requests[0]!.body.length).toBeLessThanOrEqual(900);
    expect((await spool.size()).count).toBe(5); // nothing deleted
    await vi.advanceTimersByTimeAsync(5_000);
    expect((await spool.size()).count).toBe(0); // resent normally; server dedups
  });

  // Found in real Chrome: a report emitted in `pagehide` never left the page, because the unloading
  // document runs no async work — neither the spool write nor the cycle that reads the spool back.
  it('going-away flush: events not yet in the spool leave in the same turn, on the keepalive channel', async () => {
    const stuck = new MemorySpool();
    stuck.put = () => new Promise(() => {}); // the page dies before the write completes
    const { engine, transport } = setup({}, stuck);
    transport.keepaliveMaxBytes = 48 * 1024;
    const a = ev('navigation', { name: 'web_vitals' });
    const b = ev('lifecycle', { name: 'app.background' });
    engine.enqueue(a);
    engine.enqueue(b);
    void engine.flush({ keepalive: true });
    // No await between the flush call and these assertions.
    expect(transport.requests).toHaveLength(1);
    expect(transport.requests[0]!.keepalive).toBe(true);
    expect(transport.ids(0)).toEqual([a.event_id, b.event_id]);
    // A second signal in the same unload (pagehide, then visibilitychange) sends only what is new.
    const c = ev();
    engine.enqueue(c);
    void engine.flush({ keepalive: true });
    expect(transport.requests).toHaveLength(2);
    expect(transport.ids(1)).toEqual([c.event_id]);
  });

  it('an error leaves at once on the keepalive channel; a going-away send repeats it while that request is unanswered', async () => {
    const stuck = new MemorySpool();
    stuck.put = () => new Promise(() => {}); // the page dies before the write completes
    const { engine, transport } = setup({}, stuck);
    transport.keepaliveMaxBytes = 48 * 1024;
    transport.script(() => new Promise(() => {})); // the capture-time request never answers (cancelled with the page)
    const err = ev('error', { level: 'error' });
    engine.enqueue(err);
    // In the same turn as the capture: no timer, no spool write in between.
    expect(transport.requests).toHaveLength(1);
    expect(transport.requests[0]).toMatchObject({ keepalive: true, beacon: true });
    expect(transport.ids(0)).toEqual([err.event_id]);
    // Non-error events wait for the batch as before.
    engine.enqueue(ev('navigation'));
    expect(transport.requests).toHaveLength(1);
    // pagehide: the error goes again with the same id (the server dedups), the navigation with it.
    void engine.flush({ keepalive: true });
    expect(transport.requests).toHaveLength(2);
    expect(transport.ids(1)).toContain(err.event_id);
    // A second going-away signal does not send it a third time.
    void engine.flush({ keepalive: true });
    expect(transport.requests.filter((r) => r.batch.events.some((e) => e.event_id === err.event_id))).toHaveLength(2);
  });

  it('a storm of errors makes a bounded number of capture-time requests; the rest go with the batch', async () => {
    const { engine, transport, spool } = setup({ flushAt: 10_000 });
    transport.keepaliveMaxBytes = 48 * 1024;
    const storm = Array.from({ length: 1000 }, () => ev('error', { level: 'error' }));
    for (const e of storm) engine.enqueue(e);
    expect(transport.requests).toHaveLength(3);
    await vi.advanceTimersByTimeAsync(10_000);
    engine.enqueue(ev('error', { level: 'error' }));
    expect(transport.requests.filter((r) => r.beacon)).toHaveLength(4);
    // Everything is still delivered exactly once per id by the normal cycle (the 4 confirmed are acked).
    await engine.flush();
    const sent = new Set(transport.events.map((e) => e.event_id));
    expect(sent.size).toBe(1001);
    expect((await spool.size()).count).toBe(0);
  });

  it('no capture-time send without a keepalive channel (Node, React Native)', () => {
    const { engine, transport } = setup();
    engine.enqueue(ev('error', { level: 'error' }));
    expect(transport.requests).toHaveLength(0);
  });

  it('going-away flush: a confirmed event is acked in the spool once written and is not sent again', async () => {
    const { engine, transport, spool, health } = setup();
    transport.keepaliveMaxBytes = 48 * 1024;
    const a = ev();
    engine.enqueue(a);
    await engine.flush({ keepalive: true });
    expect(transport.requests).toHaveLength(1);
    expect((await spool.size()).count).toBe(0);
    expect(health.delivered).toBe(1);
    await vi.advanceTimersByTimeAsync(10_000);
    await engine.flush({ keepalive: true }); // nothing new: no empty request
    expect(transport.requests).toHaveLength(1);
  });

  it('going-away flush: newest events first within the channel budget; older ones follow from the spool', async () => {
    const { engine, transport, spool } = setup({ flushAt: 1000 });
    transport.keepaliveMaxBytes = 600;
    const sent = Array.from({ length: 5 }, () => ev('domain', { attributes: { pad: 'x'.repeat(150) } }));
    for (const e of sent) engine.enqueue(e);
    await engine.flush({ keepalive: true });
    const first = transport.ids(0);
    expect(first[first.length - 1]).toBe(sent[4]!.event_id);
    expect(first.length).toBeLessThan(5);
    const all = transport.requests.flatMap((_, i) => transport.ids(i));
    expect([...all].sort()).toEqual(sent.map((e) => e.event_id).sort()); // each exactly once
    expect(transport.requests.every((r) => r.keepalive === true)).toBe(true);
    expect((await spool.size()).count).toBe(0);
  });

  it('going-away flush: only on transports with a keepalive channel, and never through an open circuit', async () => {
    const plain = setup();
    plain.engine.enqueue(ev());
    void plain.engine.flush({ keepalive: true });
    expect(plain.transport.requests).toHaveLength(0); // Node / React Native: the normal cycle delivers
    await plain.engine.flush();
    expect(plain.transport.requests).toHaveLength(1);

    const blocked = setup();
    blocked.transport.keepaliveMaxBytes = 48 * 1024;
    blocked.transport.script(status(401));
    blocked.engine.enqueue(ev());
    await blocked.engine.flush();
    expect(blocked.transport.requests).toHaveLength(1);
    blocked.engine.enqueue(ev());
    void blocked.engine.flush({ keepalive: true });
    expect(blocked.transport.requests).toHaveLength(1);
  });

  it('bounded awaited flush resolves false on timeout and never rejects', async () => {
    const { engine, transport } = setup();
    engine.enqueue(ev());
    transport.script(() => new Promise(() => {}));
    const p = engine.flush({ timeoutMs: 2_000 });
    await vi.advanceTimersByTimeAsync(2_000);
    await expect(p).resolves.toBe(false);
  });

  it('spool and transport failures never throw into the caller', async () => {
    const broken: Spool = {
      kind: 'broken',
      put: () => Promise.reject(new Error('quota')),
      peekBatch: () => Promise.reject(new Error('io')),
      ack: () => Promise.reject(new Error('io')),
      delete: () => Promise.reject(new Error('io')),
      size: () => Promise.reject(new Error('io')),
      prune: () => Promise.reject(new Error('io')),
    };
    const { engine, health, transport } = setup({}, broken);
    transport.script(() => {
      throw new Error('transport exploded');
    });
    expect(() => engine.enqueue(ev())).not.toThrow();
    await expect(engine.flush()).resolves.toBe(true);
    expect(health.dropped.spool_error).toBeGreaterThanOrEqual(1);
  });

  it('notifyOnline clears transient backoff', async () => {
    const { engine, transport, spool } = setup({}, new MemorySpool(), () => 0.999);
    engine.enqueue(ev());
    transport.script(networkError, networkError, networkError, networkError);
    await engine.flush();
    await vi.advanceTimersByTimeAsync(8_000);
    const n = transport.requests.length;
    engine.notifyOnline();
    await vi.advanceTimersByTimeAsync(0);
    expect(transport.requests.length).toBe(n + 1);
    void spool;
  });

  it('a spool that cannot keep up bounds the backlog by priority, counts the drops, and writes and prunes in batches', async () => {
    // A full spool on a slow disk (G16): every write prunes. The events accepted meanwhile must
    // neither pile up without bound nor cost one write and one prune each.
    const inner = new MemorySpool();
    let release!: () => void;
    let gate: Promise<void> = new Promise((r) => (release = r));
    const puts: number[] = [];
    let prunes = 0;
    const slow: Spool = {
      kind: 'slow',
      put: async (r) => {
        puts.push(r.length);
        await gate;
        return inner.put(r);
      },
      peekBatch: (o) => inner.peekBatch(o),
      ack: (i) => inner.ack(i),
      delete: (i) => inner.delete(i),
      size: () => inner.size(),
      prune: (o) => (prunes++, inner.prune(o)),
    };
    const { engine, health } = setup({ maxSpoolEvents: 50 }, slow);
    const errors = new Set<string>();
    engine.enqueue(ev('domain'));
    await vi.advanceTimersByTimeAsync(0); // its write has started and hangs
    expect(puts).toEqual([1]);
    for (let i = 0; i < 3000; i++) {
      const e = i % 10 === 0 ? ev('error') : ev('domain');
      if (e.kind === 'error') errors.add(e.event_id);
      engine.enqueue(e);
    }
    // 3001 accepted while one write hangs: at most 1000 wait, the rest were dropped by priority.
    const dropped = health.dropped;
    expect(Object.values(dropped).reduce((a, b) => a + b, 0)).toBe(3001 - 1 - 1000);
    expect(dropped.overflow_error ?? 0).toBe(0); // errors outrank the domain events that went
    release();
    gate = Promise.resolve();
    await engine.settled();
    // One write for the first event, one for the whole backlog; one prune for that batch.
    expect(puts).toEqual([1, 1000]);
    expect(prunes).toBe(1);
    const kept = await inner.peekBatch({ maxEvents: 100, maxBytes: 1 << 30 });
    expect(kept.length).toBe(50);
    // Errors are kept before domain events when the spool's own cap applies too.
    expect(kept.every((r) => errors.has(r.id))).toBe(true);
  });
});

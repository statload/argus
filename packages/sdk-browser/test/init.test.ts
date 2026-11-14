import 'fake-indexeddb/auto';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { SDK_VERSION, close, createBrowserTransport, flush, getHealth, init, track } from '../src/index';
import { tick } from './util';

const realFetch = window.fetch;
afterEach(() => {
  close();
  window.fetch = realFetch;
  vi.restoreAllMocks();
});

function ingestStub() {
  const calls: { url: string; init: RequestInit }[] = [];
  const f = vi.fn(async (url: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ url: String(url), init: init ?? {} });
    if (String(url).includes('/v1/events')) {
      let text = typeof init?.body === 'string' ? init.body : '';
      if (init?.body instanceof Uint8Array) {
        const ds = new Blob([init.body as BlobPart]).stream().pipeThrough(new DecompressionStream('gzip'));
        text = await new Response(ds).text();
      }
      const batch = JSON.parse(text);
      (f as any).batches.push(batch);
      return new Response(JSON.stringify({ schema_version: 1, batch_id: batch.batch_id, results: batch.events.map((e: any) => ({ event_id: e.event_id, status: 'accepted' })) }), { status: 200 });
    }
    return new Response('{}', { status: 200 });
  });
  (f as any).batches = [];
  window.fetch = f as unknown as typeof fetch;
  return { f, calls, batches: (f as any).batches as any[] };
}

describe('browser init', () => {
  it('wires spool, transport and collectors; ingest calls are never observed by the SDK itself', async () => {
    const { calls, batches } = ingestStub();
    const client = init({ dsn: 'https://pk_test@ingest.argus.test', release: 'web@1.0.0', environment: 'test', healthIntervalMs: 0 });
    expect(client.enabled).toBe(true);
    track('offer.submit.started', { amount: 5 });
    await fetch('/api/things/1');
    await tick(5);
    await flush();
    await flush(); // a second cycle would carry any event produced by observing the first one
    const events = batches.flatMap((b) => b.events.map((e: any) => ({ ...b.defaults, ...e })));
    expect(batches[0].sdk).toEqual({ name: 'argus-browser', version: SDK_VERSION });
    expect(events.map((e) => e.name)).toEqual(expect.arrayContaining(['session.start', 'app.cold_start', 'navigation', 'offer.submit.started', 'http.client']));
    expect(events.filter((e) => e.kind === 'network')).toHaveLength(1);
    expect(events.every((e) => e.platform === 'web' && e.release === 'web@1.0.0')).toBe(true);
    const ingest = calls.filter((c) => c.url.includes('/v1/events'));
    expect(ingest.length).toBeGreaterThanOrEqual(1);
    expect(new Headers(ingest[0]!.init.headers).get('authorization')).toBe('Bearer pk_test');
    const health = (await getHealth())!;
    expect(health.storage).toBe('indexeddb');
    expect(health.queue_depth).toBe(0);
    expect(health.capabilities).toMatchObject({ durable_spool: true, errors: true, network: true, navigation: true, lifecycle: true });
  });

  it('falls back to a memory spool when IndexedDB is unusable and reports it in health', async () => {
    ingestStub();
    const open = vi.spyOn(indexedDB, 'open').mockImplementation(() => {
      throw new DOMException('The operation is insecure.', 'SecurityError');
    });
    init({ dsn: 'https://pk_test@ingest.argus.test', healthIntervalMs: 0 });
    expect(() => track('a')).not.toThrow();
    await flush();
    const health = (await getHealth())!;
    expect(open).toHaveBeenCalled();
    expect(health.storage).toBe('memory_fallback');
    expect(health.capabilities.durable_spool).toBe(false);
    expect(health.delivered).toBeGreaterThan(0);
  });

  it('visibility: lifecycle events + keepalive flush on hidden', async () => {
    const { calls } = ingestStub();
    init({ dsn: 'https://pk_test@ingest.argus.test', healthIntervalMs: 0, collect: { navigation: false, fetch: false, xhr: false } });
    track('before-hide');
    await tick(5);
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    document.dispatchEvent(new Event('visibilitychange'));
    await tick(20);
    const ingest = calls.filter((c) => c.url.includes('/v1/events'));
    expect(ingest).toHaveLength(1);
    expect(ingest[0]!.init.keepalive).toBe(true);
    expect(typeof ingest[0]!.init.body).toBe('string'); // no async compression on the unload path
    expect(JSON.parse(ingest[0]!.init.body as string).events.map((e: any) => e.name)).toEqual(expect.arrayContaining(['before-hide', 'app.background']));
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
  });

  // Real Chrome: an unloading document runs no async work, so whatever was emitted in the last
  // turn (the Web Vitals report, app.background) must be on the wire before the listener returns.
  it('page going away: the last events are sent synchronously in pagehide / visibilitychange', () => {
    const { calls } = ingestStub();
    init({ dsn: 'https://pk_test@ingest.argus.test', healthIntervalMs: 0, webVitals: false, collect: { navigation: false, fetch: false, xhr: false } });
    track('last-thing');
    const sent = () => calls.filter((c) => c.url.includes('/v1/events'));
    const names = (i: number) => JSON.parse(sent()[i]!.init.body as string).events.map((e: any) => e.name);
    window.dispatchEvent(new Event('pagehide'));
    expect(sent()).toHaveLength(1); // no await since track()
    expect(sent()[0]!.init.keepalive).toBe(true);
    expect(names(0)).toContain('last-thing');
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' });
    document.dispatchEvent(new Event('visibilitychange'));
    expect(sent()).toHaveLength(2);
    expect(names(1)).toEqual(['app.background']); // queued before the flush listener ran; nothing repeated
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' });
  });

  it('is a safe no-op without a DSN', () => {
    const c = init({});
    expect(c.enabled).toBe(false);
    expect(() => track('x')).not.toThrow();
  });
});

describe('browser transport keepalive / beacon', () => {
  const batch = { schema_version: 1 as const, batch_id: 'b', sdk: { name: 't', version: '0' }, events: [] };
  it('fetch keepalive first; beacon when fetch fails — beacon success is NOT an ACK', async () => {
    const beacons: { url: string; type: string; size: number }[] = [];
    const sendBeacon = (url: string, data: Blob) => {
      beacons.push({ url, type: data.type, size: data.size });
      return true;
    };
    let fail = false;
    const fetchImpl = vi.fn(async () => {
      if (fail) throw new TypeError('Failed to fetch');
      return { status: 200, headers: { get: () => null }, text: async () => JSON.stringify({ schema_version: 1, batch_id: 'b', results: [] }) };
    });
    const t = createBrowserTransport({ endpoint: 'https://ingest.argus.test/v1/events', ingestKey: 'pk test', fetch: fetchImpl as never, sendBeacon });
    expect(t.keepaliveMaxBytes).toBeLessThan(64 * 1024);
    expect(await t.send({ batch, body: '{}', keepalive: true, timeoutMs: 1000 })).toMatchObject({ type: 'response', status: 200 });
    expect(beacons).toHaveLength(0);
    fail = true;
    expect(await t.send({ batch, body: '{"a":1}', keepalive: true, timeoutMs: 1000 })).toEqual({ type: 'unconfirmed' });
    expect(beacons[0]).toMatchObject({ url: 'https://ingest.argus.test/v1/events?key=pk%20test', size: 7 });
    expect(beacons[0]!.type).toContain('text/plain');
    // too large for fetch keepalive → straight to beacon
    fetchImpl.mockClear();
    expect(await t.send({ batch, body: 'x'.repeat(61 * 1024), keepalive: true, timeoutMs: 1000 })).toEqual({ type: 'unconfirmed' });
    expect(fetchImpl).not.toHaveBeenCalled();
    // non-keepalive failures are plain network errors (retry later, same ids)
    expect(await t.send({ batch, body: '{}', timeoutMs: 1000 })).toMatchObject({ type: 'network_error' });
    // beacon refused by the browser
    const t2 = createBrowserTransport({ endpoint: 'https://i/v1/events', ingestKey: 'k', fetch: fetchImpl as never, sendBeacon: () => false });
    expect(await t2.send({ batch, body: '{}', keepalive: true, timeoutMs: 1000 })).toMatchObject({ type: 'network_error' });
  });

  it('a capture-time send (beacon: true) goes by sendBeacon first, in the same turn; refused, it falls back to keepalive fetch', async () => {
    const beacons: string[] = [];
    const fetchImpl = vi.fn(async () => ({ status: 200, headers: { get: () => null }, text: async () => JSON.stringify({ schema_version: 1, batch_id: 'b', results: [] }) }));
    const t = createBrowserTransport({ endpoint: 'https://i/v1/events', ingestKey: 'k', fetch: fetchImpl as never, sendBeacon: (u) => (beacons.push(u), true) });
    const out = t.send({ batch, body: '{"e":1}', keepalive: true, beacon: true, timeoutMs: 1000 });
    expect(beacons).toHaveLength(1); // before any await
    expect(await out).toEqual({ type: 'unconfirmed' });
    expect(fetchImpl).not.toHaveBeenCalled();
    const refused = createBrowserTransport({ endpoint: 'https://i/v1/events', ingestKey: 'k', fetch: fetchImpl as never, sendBeacon: () => false });
    expect(await refused.send({ batch, body: '{"e":1}', keepalive: true, beacon: true, timeoutMs: 1000 })).toMatchObject({ type: 'response', status: 200 });
    expect(fetchImpl).toHaveBeenCalledTimes(1);
  });
});

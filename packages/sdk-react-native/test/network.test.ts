import { afterEach, describe, expect, it } from 'vitest';
import { close, getHealth } from '../src/index';
import { fakeNetworkHost, start, tick } from './util';

type Fetch = (url: string, init?: Record<string, unknown>) => Promise<{ status: number }>;
const net = (events: { kind: string }[]) =>
  events.filter((e) => e.kind === 'network') as unknown as { attributes: Record<string, unknown>; outcome: string; trace_id?: string; span_id?: string; request_id?: string; duration_ms: number }[];

afterEach(() => close());

describe('network collector: XHR is the single owner', () => {
  it('a fetch implemented on XHR yields exactly ONE record, tagged as fetch-originated', async () => {
    const n = fakeNetworkHost();
    const { events } = start({ runtime: { networkHost: n.host }, tracePropagationTargets: ['https://api.example.com'] });
    const p = (n.host.fetch as Fetch)('https://api.example.com/offers/123/submit?token=zq9-never-recorded', { method: 'post', headers: { 'Content-Type': 'application/json' }, body: '{"secret":1}' });
    expect(n.sent).toHaveLength(1);
    n.sent[0]!.respond(201, { 'X-Request-Id': 'req-9' });
    expect((await p).status).toBe(201);
    const records = net(await events());
    expect(records).toHaveLength(1);
    expect(records[0]!.attributes).toEqual({ method: 'POST', host: 'api.example.com', route: '/offers/:id/submit', status_code: 201, initiator: 'fetch' });
    expect(records[0]!.outcome).toBe('ok');
    expect(records[0]!.request_id).toBe('req-9');
    // traceparent went out on the wire once and matches the recorded ids.
    expect(n.sent[0]!.requestHeaders.traceparent).toBe(`00-${records[0]!.trace_id}-${records[0]!.span_id}-01`);
    // The marker cannot occur in a hex trace/span id or a UUID ("abc" could, and once did).
    expect(JSON.stringify(records[0])).not.toMatch(/token|secret|zq9-never-recorded/);
    expect((await getHealth())!.capabilities).toMatchObject({ network: 'xhr', trace_propagation: 'targets' });
  });

  it('health says trace propagation is off without targets (networkHosts alone, the default, network disabled)', async () => {
    for (const opts of [{ networkHosts: ['api.example.com'] }, {}, { tracePropagationTargets: [] }, { tracePropagationTargets: ['api.example.com'], collect: { network: false } }]) {
      start({ runtime: { networkHost: fakeNetworkHost().host }, ...opts });
      expect((await getHealth())!.capabilities.trace_propagation, JSON.stringify(opts)).toBe('off');
      close();
    }
  });

  it('a plain XHR is recorded once as xhr; failures map to outcomes', async () => {
    const n = fakeNetworkHost();
    const { events } = start({ runtime: { networkHost: n.host }, networkHosts: ['api.example.com'] });
    const X = n.FakeXHR;
    const ok = new X();
    ok.open('get', 'https://api.example.com/v1/listings');
    ok.send();
    ok.respond(500);
    const failed = new X();
    failed.open('GET', 'https://api.example.com/v1/slow');
    failed.send();
    failed.fail('timeout');
    const aborted = new X();
    aborted.open('GET', 'https://api.example.com/v1/x');
    aborted.send();
    aborted.fail('abort');
    const records = net(await events());
    expect(records.map((r) => [r.attributes.initiator, r.attributes.route, r.attributes.status_code, r.outcome])).toEqual([
      ['xhr', '/v1/listings', 500, 'error'],
      ['xhr', '/v1/slow', 0, 'timeout'],
      ['xhr', '/v1/x', 0, 'cancelled'],
    ]);
    // networkHosts allows host/route to be recorded but does not enable trace propagation:
    // the request is a span of its own whose ids never left the device.
    expect(ok.requestHeaders.traceparent).toBeUndefined();
    expect(records.map((r) => [r.attributes.trace_propagated, /^[0-9a-f]{32}$/.test(r.trace_id ?? ''), /^[0-9a-f]{16}$/.test(r.span_id ?? '')])).toEqual([
      [false, true, true],
      [false, true, true],
      [false, true, true],
    ]);
    expect(new Set(records.map((r) => r.span_id)).size).toBe(3);
  });

  it('traceparent only for allowlisted origins; other hosts are recorded as [external] without route or request id', async () => {
    const n = fakeNetworkHost();
    const { events } = start({ runtime: { networkHost: n.host }, tracePropagationTargets: ['https://api.example.com'] });
    const p = (n.host.fetch as Fetch)('https://cdn.thirdparty.io/users/42/avatar.png');
    n.sent[0]!.respond(200, { 'x-request-id': 'third-party-id' });
    await p;
    const [r] = net(await events());
    expect(n.sent[0]!.requestHeaders.traceparent).toBeUndefined();
    expect(r!.attributes).toEqual({ method: 'GET', host: '[external]', status_code: 200, initiator: 'fetch', trace_propagated: false });
    expect(r!.request_id).toBeUndefined();
    expect(r!.trace_id).toMatch(/^[0-9a-f]{32}$/);
  });

  it('an application-provided traceparent wins and no second one is written', async () => {
    const n = fakeNetworkHost();
    const { events } = start({ runtime: { networkHost: n.host }, tracePropagationTargets: ['api.example.com'] });
    const mine = '00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01';
    const p = (n.host.fetch as Fetch)('https://api.example.com/a', { headers: { TraceParent: mine } });
    n.sent[0]!.respond(200);
    await p;
    expect(n.sent[0]!.requestHeaders.traceparent).toBe(mine);
    // The request travelled under the application's ids: the SDK's own are marked as not sent.
    const [r] = net(await events());
    expect(r!.attributes.trace_propagated).toBe(false);
    expect(mine).not.toContain(r!.trace_id);
  });

  it('request id: configurable header name, request header set by the app preferred', async () => {
    const n = fakeNetworkHost();
    const { events } = start({ runtime: { networkHost: n.host }, networkHosts: ['api.example.com'], requestIdHeader: 'X-Correlation-Id' });
    const a = (n.host.fetch as Fetch)('https://api.example.com/a', { headers: { 'x-correlation-id': 'from-app', Authorization: 'Bearer abcdefghijkl' } });
    n.sent[0]!.respond(200, { 'x-correlation-id': 'from-server' });
    const b = (n.host.fetch as Fetch)('https://api.example.com/b');
    n.sent[1]!.respond(200, { 'x-correlation-id': 'from-server' });
    await Promise.all([a, b]);
    const records = net(await events());
    expect(records.map((r) => r.request_id)).toEqual(['from-app', 'from-server']);
    expect(JSON.stringify(records)).not.toContain('abcdefghijkl');
  });

  it("the SDK's own ingest requests are never recorded and never get traceparent, even though its fetch runs on the patched XHR", async () => {
    const n = fakeNetworkHost();
    n.autoRespond((xhr) => {
      if (!xhr.url.startsWith('https://ingest.argus.test')) return xhr.respond(204);
      // A well-formed ingest answer; per-event ACKs are not what this test is about.
      xhr.respond(200, {}, JSON.stringify({ schema_version: 1, batch_id: 'b', results: [] }));
    });
    const { client } = start({
      transport: undefined,
      dsn: 'https://pk_test@ingest.argus.test',
      runtime: { networkHost: n.host },
      tracePropagationTargets: [/.*/],
    } as never);
    expect(client.enabled).toBe(true);
    await (n.host.fetch as Fetch)('https://api.example.com/ping');
    client.track('something');
    await client.flush();
    await tick(5);
    await client.flush();
    const ingest = n.sent.filter((x) => x.url.startsWith('https://ingest.argus.test'));
    const app = n.sent.filter((x) => !x.url.startsWith('https://ingest.argus.test'));
    expect(ingest.length).toBeGreaterThan(0);
    expect(app).toHaveLength(1);
    for (const x of ingest) {
      expect(x.requestHeaders.traceparent).toBeUndefined();
      expect(x.requestHeaders.authorization).toBe('Bearer pk_test');
    }
    expect(app[0]!.requestHeaders.traceparent).toBeDefined();
  });

  it('ignoreUrls and non-http schemes are not recorded (and a fetch on XHR is still not double counted)', async () => {
    const n = fakeNetworkHost();
    n.autoRespond((xhr) => xhr.respond(200));
    const { events } = start({ runtime: { networkHost: n.host }, ignoreUrls: ['https://uploads.example.com/', /\/health$/] });
    await (n.host.fetch as Fetch)('https://uploads.example.com/artifacts/1');
    await (n.host.fetch as Fetch)('https://api.example.com/health');
    await (n.host.fetch as Fetch)('file:///data/user/0/app/files/a.json');
    await (n.host.fetch as Fetch)('https://api.example.com/ok');
    expect(net(await events())).toHaveLength(1);
  });

  it('a fetch that is NOT built on XHR is recorded by the marker wrapper itself — still one record', async () => {
    const n = fakeNetworkHost();
    const seen: Record<string, unknown>[] = [];
    n.host.fetch = async (_url: string, init: Record<string, unknown> = {}) => {
      seen.push(init);
      return { status: 404, headers: { get: () => null } };
    };
    const { events } = start({ runtime: { networkHost: n.host }, tracePropagationTargets: ['api.example.com'] });
    await (n.host.fetch as Fetch)('https://api.example.com/items/7');
    await (n.host.fetch as Fetch)('https://api.example.com/items/8', { headers: { Accept: 'application/json' } });
    const records = net(await events());
    expect(records.map((r) => [r.attributes.initiator, r.attributes.route, r.attributes.status_code, r.outcome])).toEqual([
      ['fetch', '/items/:id', 404, 'error'],
      ['fetch', '/items/:id', 404, 'error'],
    ]);
    expect(n.sent).toHaveLength(0);
    // traceparent is added through init.headers from the FIRST request on (Expo's native
    // `expo/fetch` is the global fetch: found on a phone, where every run's first call was untraced).
    expect((seen[0]!.headers as Record<string, string>).traceparent).toBe(`00-${records[0]!.trace_id}-${records[0]!.span_id}-01`);
    expect(records[0]!.attributes.trace_propagated).toBeUndefined();
    expect((seen[1]!.headers as Record<string, string>).traceparent).toBe(`00-${records[1]!.trace_id}-${records[1]!.span_id}-01`);
    expect((seen[1]!.headers as Record<string, string>).Accept).toBe('application/json');
    expect((await getHealth())!.capabilities.network_fetch_transport).toBe('native');
  });

  it('React Native\'s whatwg fetch (`fetch.polyfill`) gets its traceparent from the XHR; a fetch on XHR without the flag records under the ids the fetch wrapper sent', async () => {
    for (const flagged of [true, false]) {
      const n = fakeNetworkHost();
      if (flagged) (n.host.fetch as unknown as { polyfill: boolean }).polyfill = true;
      const { events } = start({ runtime: { networkHost: n.host }, tracePropagationTargets: ['https://api.example.com'] });
      const p = (n.host.fetch as Fetch)('https://api.example.com/first');
      expect(n.sent).toHaveLength(1);
      n.sent[0]!.respond(200);
      await p;
      const records = net(await events());
      expect(records).toHaveLength(1);
      // One header on the wire, and it names the recorded span.
      expect(n.sent[0]!.requestHeaders.traceparent).toBe(`00-${records[0]!.trace_id}-${records[0]!.span_id}-01`);
      expect(records[0]!.attributes.trace_propagated).toBeUndefined();
      close();
    }
  });

  it('an aborted call on a native fetch is cancelled, whatever error the fetch rejects with', async () => {
    const n = fakeNetworkHost();
    const ac = new AbortController();
    // Expo's native fetch: an abort rejects with "fetch failed: java.io.IOException: …", not an AbortError.
    n.host.fetch = async () => {
      ac.abort();
      throw new TypeError('fetch failed: java.io.IOException: unexpected end of stream');
    };
    const { events } = start({ runtime: { networkHost: n.host }, tracePropagationTargets: ['api.example.com'] });
    await expect((n.host.fetch as Fetch)('https://api.example.com/slow', { signal: ac.signal })).rejects.toThrow('unexpected end of stream');
    const records = net(await events());
    expect(records.map((r) => r.outcome)).toEqual(['cancelled']);
  });

  it('a native fetch ended by AbortSignal.timeout() is a timeout, not a cancellation', async () => {
    const n = fakeNetworkHost();
    const signal = AbortSignal.timeout(1);
    n.host.fetch = async () => {
      await new Promise((r) => setTimeout(r, 20));
      throw new TypeError('fetch failed: java.io.IOException: unexpected end of stream');
    };
    const { events } = start({ runtime: { networkHost: n.host }, tracePropagationTargets: ['api.example.com'] });
    await expect((n.host.fetch as Fetch)('https://api.example.com/slow', { signal })).rejects.toThrow('unexpected end of stream');
    expect(net(await events()).map((r) => r.outcome)).toEqual(['timeout']);
  });

  it('close() restores XHR and fetch; re-init does not double wrap', async () => {
    const n = fakeNetworkHost();
    const proto = n.FakeXHR.prototype;
    const original = { open: proto.open, send: proto.send, setRequestHeader: proto.setRequestHeader, fetch: n.host.fetch };
    start({ runtime: { networkHost: n.host } });
    expect(proto.send).not.toBe(original.send);
    const { events } = start({ runtime: { networkHost: n.host } });
    const p = (n.host.fetch as Fetch)('https://x.example.com/a');
    n.sent[0]!.respond(200);
    await p;
    expect(net(await events())).toHaveLength(1);
    close();
    expect({ open: proto.open, send: proto.send, setRequestHeader: proto.setRequestHeader, fetch: n.host.fetch }).toEqual(original);
  });
});

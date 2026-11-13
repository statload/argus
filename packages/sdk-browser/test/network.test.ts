import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Unsubscribe } from '@getargus/core';
import { installNetworkCollectors } from '../src/index';
import { makeClient, tick } from './util';

class FakeXHR extends EventTarget {
  static sent: FakeXHR[] = [];
  static nextStatus = 200;
  static fail: 'error' | 'abort' | undefined;
  method = '';
  url = '';
  status = 0;
  requestHeaders: Record<string, string> = {};
  responseText = '';
  open(method: string, url: string) {
    this.method = method;
    this.url = url;
  }
  setRequestHeader(k: string, v: string) {
    this.requestHeaders[k.toLowerCase()] = v;
  }
  getAllResponseHeaders() {
    return 'content-type: application/json\r\nx-request-id: req-9\r\n';
  }
  getResponseHeader(h: string) {
    return h.toLowerCase() === 'x-request-id' ? 'req-9' : null;
  }
  send(_body?: unknown) {
    FakeXHR.sent.push(this);
    const fail = FakeXHR.fail;
    const status = FakeXHR.nextStatus;
    queueMicrotask(() => {
      if (fail) {
        this.dispatchEvent(new Event(fail));
      } else {
        this.status = status;
        this.dispatchEvent(new Event('load'));
      }
      this.dispatchEvent(new Event('loadend'));
    });
  }
}

const realFetch = globalThis.fetch;
const realXHR = globalThis.XMLHttpRequest;
let uninstall: Unsubscribe | undefined;
let fetchCalls: { url: string; init?: RequestInit }[] = [];

function stubFetch(impl?: (url: string, init?: RequestInit) => Promise<Response>) {
  fetchCalls = [];
  const f = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = input instanceof Request ? input.url : String(input);
    fetchCalls.push(init ? { url, init } : { url });
    if (impl) return impl(url, init);
    return new Response('{}', { status: 200, headers: { 'x-request-id': 'req-1' } });
  });
  window.fetch = f as unknown as typeof fetch;
  return f;
}

describe('fetch / XHR collectors', () => {
  beforeEach(() => {
    FakeXHR.sent = [];
    FakeXHR.nextStatus = 200;
    FakeXHR.fail = undefined;
    window.XMLHttpRequest = FakeXHR as unknown as typeof XMLHttpRequest;
    window.happyDOM?.setURL?.('https://app.example.com/home');
  });
  afterEach(() => {
    uninstall?.();
    uninstall = undefined;
    window.fetch = realFetch;
    window.XMLHttpRequest = realXHR;
  });

  it('fetch: one network event with method, host, normalised route, status, duration, ids — no query, no bodies', async () => {
    const native = stubFetch();
    const { client, events } = makeClient({ tracePropagationTargets: ['https://api.example.com'] });
    uninstall = installNetworkCollectors(client);
    expect(window.fetch).not.toBe(native);
    const res = await fetch('https://api.example.com/v1/users/42/offers?token=abc&email=a@b.co', { method: 'post', body: JSON.stringify({ password: 'hunter2' }), headers: { Authorization: 'Bearer secret-token-value' } });
    expect(res.status).toBe(200);
    await tick();
    const ev = (await events()).filter((e) => e.kind === 'network');
    expect(ev).toHaveLength(1);
    expect(ev[0]).toMatchObject({ name: 'http.client', outcome: 'ok', request_id: 'req-1', attributes: { method: 'POST', host: 'api.example.com', route: '/v1/users/:id/offers', status_code: 200 } });
    expect(ev[0]!.duration_ms).toBeTypeOf('number');
    expect(ev[0]!.trace_id).toMatch(/^[0-9a-f]{32}$/);
    const json = JSON.stringify(ev);
    for (const leak of ['token', 'a@b.co', 'hunter2', 'secret-token-value', 'Bearer']) expect(json).not.toContain(leak);
    // traceparent was injected, existing headers and body untouched, no baggage
    const sent = new Headers(fetchCalls[0]!.init!.headers);
    expect(sent.get('traceparent')).toBe(`00-${ev[0]!.trace_id}-${ev[0]!.span_id}-01`);
    expect(sent.get('authorization')).toBe('Bearer secret-token-value');
    expect(sent.get('baggage')).toBeNull();
    expect(fetchCalls[0]!.init!.body).toBe(JSON.stringify({ password: 'hunter2' }));
  });

  it('trace headers only go to allowlisted origins; other hosts are recorded as [external] without route', async () => {
    stubFetch();
    const { client, events } = makeClient({ tracePropagationTargets: ['https://api.example.com'] });
    uninstall = installNetworkCollectors(client);
    await fetch('https://third-party.io/collect/users/42');
    await fetch('/same-origin/items/7?x=1');
    await tick();
    expect(fetchCalls[0]!.init?.headers).toBeUndefined();
    // Same-origin is always first-party: it carries the trace without an allowlist entry.
    expect(new Headers(fetchCalls[1]!.init?.headers).get('traceparent')).toMatch(/^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);
    const ev = (await events()).filter((e) => e.kind === 'network');
    // The request is still a span of its own (an error made from it must be able to name it);
    // the event says that its ids were never sent.
    expect(ev[0]!.attributes).toEqual({ method: 'GET', host: '[external]', status_code: 200, trace_propagated: false });
    expect([ev[0]!.trace_id, ev[0]!.span_id]).toEqual([expect.stringMatching(/^[0-9a-f]{32}$/), expect.stringMatching(/^[0-9a-f]{16}$/)]);
    expect(ev[0]!.request_id).toBeUndefined();
    expect(ev[1]!.attributes).toEqual({ method: 'GET', host: 'app.example.com', route: '/same-origin/items/:id', status_code: 200 });
    expect(ev[1]!.trace_id).toMatch(/^[0-9a-f]{32}$/);
  });

  it('never instruments the SDK ingest endpoint or ignored URLs', async () => {
    stubFetch();
    const { client, events } = makeClient();
    uninstall = installNetworkCollectors(client, { ignoreUrls: ['https://uploads.example.com/'] });
    await fetch('https://ingest.argus.test/v1/events', { method: 'POST', body: '{}' });
    await fetch('https://ingest.argus.test/v1/events?key=pk');
    await fetch('https://uploads.example.com/artifact');
    await fetch('data:text/plain,hi');
    const xhr = new XMLHttpRequest();
    xhr.open('POST', 'https://ingest.argus.test/v1/events');
    xhr.send('{}');
    await tick();
    expect((await events()).filter((e) => e.kind === 'network')).toHaveLength(0);
    expect(fetchCalls).toHaveLength(4);
  });

  it('fetch failure and HTTP errors: outcome recorded, caller semantics unchanged', async () => {
    stubFetch(async (url) => {
      if (url.includes('down')) throw new TypeError('Failed to fetch');
      if (url.includes('abort')) throw new DOMException('aborted', 'AbortError');
      return new Response('nope', { status: 503 });
    });
    const { client, events } = makeClient();
    uninstall = installNetworkCollectors(client);
    await expect(fetch('/down')).rejects.toThrow('Failed to fetch');
    await expect(fetch('/abort')).rejects.toMatchObject({ name: 'AbortError' });
    expect((await fetch('/busy')).status).toBe(503);
    await tick();
    const ev = (await events()).filter((e) => e.kind === 'network');
    expect(ev.map((e) => [e.outcome, e.attributes!.status_code, e.level])).toEqual([
      ['error', 0, 'warning'],
      ['cancelled', 0, 'info'],
      ['error', 503, 'warning'],
    ]);
    // the network path does not create error occurrences on its own
    expect((await events()).filter((e) => e.kind === 'error')).toHaveLength(0);
  });

  it('XHR: one event, traceparent for allowlisted origin, request id from exposed header', async () => {
    stubFetch();
    const { client, events } = makeClient({ tracePropagationTargets: [/^https:\/\/api\.example\.com$/] });
    uninstall = installNetworkCollectors(client);
    FakeXHR.nextStatus = 404;
    const xhr = new XMLHttpRequest();
    xhr.open('get', 'https://api.example.com/v1/listings/0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f#frag');
    xhr.send();
    await tick();
    const ev = (await events()).filter((e) => e.kind === 'network');
    expect(ev).toHaveLength(1);
    expect(ev[0]).toMatchObject({ outcome: 'error', request_id: 'req-9', attributes: { method: 'GET', host: 'api.example.com', route: '/v1/listings/:id', status_code: 404 } });
    expect(FakeXHR.sent[0]!.requestHeaders.traceparent).toBe(`00-${ev[0]!.trace_id}-${ev[0]!.span_id}-01`);
    FakeXHR.fail = 'abort';
    const x2 = new XMLHttpRequest();
    x2.open('GET', '/x');
    x2.send();
    await tick();
    expect((await events()).filter((e) => e.kind === 'network')[1]).toMatchObject({ outcome: 'cancelled', attributes: { status_code: 0 } });
  });

  it('single ownership: a fetch implemented on top of XHR produces ONE event', async () => {
    // XHR-backed fetch (polyfill / RN style): the XHR is created synchronously inside fetch().
    window.fetch = ((input: RequestInfo | URL, init?: RequestInit) =>
      new Promise<Response>((resolve) => {
        const xhr = new XMLHttpRequest();
        xhr.open(init?.method ?? 'GET', String(input));
        xhr.addEventListener('loadend', () => resolve(new Response('{}', { status: xhr.status })));
        xhr.send();
      })) as typeof fetch;
    const { client, events } = makeClient();
    uninstall = installNetworkCollectors(client);
    await fetch('/via-polyfill/1');
    await tick();
    let ev = (await events()).filter((e) => e.kind === 'network');
    expect(ev).toHaveLength(1);
    expect(ev[0]!.attributes).toMatchObject({ route: '/via-polyfill/:id', status_code: 200 });
    expect(FakeXHR.sent).toHaveLength(1);
    // a direct XHR afterwards is still owned by the XHR collector
    const xhr = new XMLHttpRequest();
    xhr.open('GET', '/direct');
    xhr.send();
    await tick();
    ev = (await events()).filter((e) => e.kind === 'network');
    expect(ev).toHaveLength(2);
  });

  it('installing twice does not double-wrap; uninstall restores the originals', async () => {
    const native = stubFetch();
    const { client, events } = makeClient();
    const u1 = installNetworkCollectors(client);
    const wrapped = window.fetch;
    const u2 = installNetworkCollectors(client);
    expect(window.fetch).toBe(wrapped);
    await fetch('/once');
    const xhr = new XMLHttpRequest();
    xhr.open('GET', '/once-xhr');
    xhr.send();
    await tick();
    expect((await events()).filter((e) => e.kind === 'network')).toHaveLength(2);
    u2();
    u1();
    expect(window.fetch).toBe(native);
    expect(XMLHttpRequest.prototype.send).toBe(FakeXHR.prototype.send);
  });

  it('a broken collector never breaks the request', async () => {
    stubFetch();
    const { client } = makeClient();
    uninstall = installNetworkCollectors(client);
    vi.spyOn(client, 'emit').mockImplementation(() => {
      throw new Error('sdk bug');
    });
    vi.spyOn(client, 'traceHeaders').mockImplementation(() => {
      throw new Error('sdk bug');
    });
    await expect(fetch('/ok')).resolves.toMatchObject({ status: 200 });
    await tick();
    expect(client.health.sdkErrors).toBeGreaterThan(0);
  });
});

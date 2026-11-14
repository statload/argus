/**
 * An error and the request it came from (docs/adr/0011, addendum 1): the error event carries the
 * `trace_id` + `span_id` of that request's `network` event when — and only when — an object
 * proves which request it was. Nothing here may be linked because of when it happened.
 */
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { createTRPCClient, httpBatchLink, httpLink, TRPCClientError } from '@trpc/client';
import type { ArgusEvent, Unsubscribe } from '@getargus/core';
import { captureException, captureMessage, installErrorCollectors, installNetworkCollectors, linkErrorToResponse } from '../src/index';
import { makeClient, tick } from './util';

const realFetch = globalThis.fetch;
const realXHR = globalThis.XMLHttpRequest;
let teardown: Unsubscribe[] = [];

type Handler = (url: string, init?: RequestInit) => Promise<Response> | Response;

/** The "native" fetch of this page: every call is answered by `handler`. */
function serve(handler: Handler): void {
  window.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => handler(input instanceof Request ? input.url : String(input), init)) as typeof fetch;
}

function setup(opts: Parameters<typeof makeClient>[0] = {}) {
  const made = makeClient(opts);
  teardown.push(installNetworkCollectors(made.client), installErrorCollectors(made.client));
  const collected = async () => {
    await tick();
    const all = await made.events();
    return {
      requests: all.filter((e) => e.kind === 'network'),
      errors: all.filter((e) => e.kind === 'error'),
    };
  };
  return { ...made, collected };
}

/** What the browser does with a rejection nobody handled. */
function unhandled(reason: unknown): void {
  const ev = new Event('unhandledrejection');
  Object.assign(ev, { reason, promise: Promise.resolve() });
  window.dispatchEvent(ev);
}

const ids = (e: ArgusEvent | undefined) => [e?.trace_id, e?.span_id];
const HEX = [expect.stringMatching(/^[0-9a-f]{32}$/), expect.stringMatching(/^[0-9a-f]{16}$/)];
const message = (e: ArgusEvent) => e.exception!.values[0]!.message;

const trpcError = (message: string, path: string) => ({ error: { message, code: -32603, data: { code: 'INTERNAL_SERVER_ERROR', httpStatus: 500, path } } });
const json = (body: unknown, status: number) => new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

beforeEach(() => {
  window.happyDOM?.setURL?.('https://app.example.com/checkout');
});
afterEach(() => {
  for (const t of teardown.splice(0)) t();
  teardown = [];
  window.fetch = realFetch;
  window.XMLHttpRequest = realXHR;
});

describe('an error is linked to the request it came from', () => {
  it('network failure: the rejection of that fetch names its request, on every capture path', async () => {
    serve(() => {
      throw new TypeError('Failed to fetch');
    });
    const { collected } = setup();
    const rejected = await fetch('/api/pay', { method: 'POST' }).catch((e: unknown) => e);
    // …which nobody handled: the browser reports it.
    unhandled(rejected);
    // A second failed call, wrapped by the application before it is thrown.
    const second = await fetch('/api/quote').catch((e: unknown) => e);
    captureException(new Error('Could not load the quote', { cause: second }));

    const { requests, errors } = await collected();
    expect(requests.map((r) => [r.attributes!.route, r.outcome])).toEqual([
      ['/api/pay', 'error'],
      ['/api/quote', 'error'],
    ]);
    expect(ids(requests[0])).toEqual(HEX);
    expect(errors.map((e) => [message(e), e.exception!.mechanism])).toEqual([
      ['Failed to fetch', 'unhandledrejection'],
      ['Could not load the quote', 'explicit'],
    ]);
    expect(ids(errors[0])).toEqual(ids(requests[0]));
    expect(ids(errors[1])).toEqual(ids(requests[1]));
    expect(requests[0]!.span_id).not.toBe(requests[1]!.span_id);
    // The error is IN the request's span, not a span of its own, and claims no parent.
    expect(errors[0]!.parent_span_id).toBeUndefined();
  });

  it('HTTP 500 and an error the application makes itself: explicit API, `response` option, `cause`, a wrapper holding the response', async () => {
    serve(() => new Response('nope', { status: 500 }));
    const { collected } = setup();

    const a = await fetch('/api/a');
    const viaApi = new Error('a failed');
    expect(linkErrorToResponse(viaApi, a)).toBe(true);
    captureException(viaApi);

    const b = await fetch('/api/b');
    captureException(new Error('b failed'), { response: b });

    const c = await fetch('/api/c');
    // Two errors made from one response are two errors.
    captureException(new Error('c failed', { cause: c }));
    captureException(new Error('c failed again', { cause: c }));

    const d = await fetch('/api/d');
    class HttpError extends Error {
      constructor(readonly response: Response) {
        super(`HTTP ${response.status}`);
      }
    }
    unhandled(new HttpError(d));

    const e = await fetch('/api/e');
    captureMessage('e answered 500', { response: e });

    const { requests, errors } = await collected();
    const span = (route: string) => ids(requests.find((r) => r.attributes!.route === route));
    expect(errors.map((x) => [message(x), ids(x)])).toEqual([
      ['a failed', span('/api/a')],
      ['b failed', span('/api/b')],
      ['c failed', span('/api/c')],
      ['c failed again', span('/api/c')],
      ['HTTP 500', span('/api/d')],
      ['e answered 500', span('/api/e')],
    ]);
    expect(new Set(requests.map((r) => r.span_id)).size).toBe(5);
    // The response given as `cause` says where the error came from; it is not a second exception.
    expect(errors[2]!.exception!.values).toHaveLength(1);
  });

  it('tRPC: the errors of the real client are linked without any setup — single call, batch, network failure', async () => {
    const seen: string[] = [];
    serve((url) => {
      seen.push(new URL(url).pathname);
      if (url.includes('/offline/')) throw new TypeError('Failed to fetch');
      if (url.includes('offer.quote,health.ping,offer.forbidden')) {
        return json([trpcError('quote failed', 'offer.quote'), { result: { data: 'pong' } }, trpcError('not your listing', 'offer.forbidden')], 207);
      }
      return json(trpcError('offer ledger rejected write', 'offer.submit'), 500);
    });
    const { collected } = setup();
    const call = (input: RequestInfo | URL, init?: RequestInit) => window.fetch(input, init);
    // eslint-disable-next-line @typescript-eslint/no-explicit-any -- no router type: only the wire matters here
    const single = createTRPCClient<any>({ links: [httpLink({ url: 'https://app.example.com/api/trpc', fetch: call })] }) as any;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const batch = createTRPCClient<any>({ links: [httpBatchLink({ url: 'https://app.example.com/api/trpc', fetch: call })] }) as any;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const offline = createTRPCClient<any>({ links: [httpLink({ url: 'https://app.example.com/offline/trpc', fetch: call })] }) as any;

    const mutation = await single.offer.submit.mutate({ amount: 1 }).catch((e: unknown) => e);
    expect(mutation).toBeInstanceOf(TRPCClientError);
    unhandled(mutation);

    const [quote, ping, forbidden] = await Promise.allSettled([batch.offer.quote.query(), batch.health.ping.query(), batch.offer.forbidden.query()]);
    expect([quote.status, ping.status, forbidden.status]).toEqual(['rejected', 'fulfilled', 'rejected']);
    captureException((quote as PromiseRejectedResult).reason);
    captureException((forbidden as PromiseRejectedResult).reason);

    const down = await offline.health.ping.query().catch((e: unknown) => e);
    expect(down).toBeInstanceOf(TRPCClientError);
    unhandled(down);

    expect(seen).toEqual(['/api/trpc/offer.submit', '/api/trpc/offer.quote,health.ping,offer.forbidden', '/offline/trpc/health.ping']);
    const { requests, errors } = await collected();
    expect(requests).toHaveLength(3);
    const [submitReq, batchReq, offlineReq] = requests;
    expect(errors.map((e) => [e.exception!.values[0]!.type, message(e), ids(e)])).toEqual([
      ['TRPCClientError', 'offer.submit INTERNAL_SERVER_ERROR', ids(submitReq)],
      // One HTTP request failed two procedures: both errors name that one request.
      ['TRPCClientError', 'offer.quote INTERNAL_SERVER_ERROR', ids(batchReq)],
      ['TRPCClientError', 'offer.forbidden INTERNAL_SERVER_ERROR', ids(batchReq)],
      ['TRPCClientError', 'Failed to fetch', ids(offlineReq)],
    ]);
    expect(new Set(requests.map((r) => r.span_id)).size).toBe(3);
    // …and each names its call of the batch: the procedure path the server keeps on the call's span.
    // A network failure has no answer, so no call to name.
    expect(errors.map((e) => e.attributes?.procedure_path)).toEqual(['offer.submit', 'offer.quote', 'offer.forbidden', undefined]);
    // Same origin: the ids on the error are the ones the server received in `traceparent`.
    expect(submitReq!.attributes!.trace_propagated).toBeUndefined();
  });

  it('concurrent requests, one fails: only its error is linked, and to its own request', async () => {
    const pending = new Map<string, { resolve: (r: Response) => void; reject: (e: unknown) => void }>();
    serve((url) => new Promise<Response>((resolve, reject) => pending.set(url, { resolve, reject })));
    const { collected } = setup();
    const settled = Promise.allSettled([fetch('/api/a'), fetch('/api/b'), fetch('/api/c')]);
    await tick();
    // Out of order, the failure in the middle.
    pending.get('/api/c')!.resolve(new Response('{}', { status: 200 }));
    pending.get('/api/b')!.reject(new TypeError('Failed to fetch'));
    pending.get('/api/a')!.resolve(new Response('{}', { status: 200 }));
    const [a, b, c] = await settled;
    expect([a.status, b.status, c.status]).toEqual(['fulfilled', 'rejected', 'fulfilled']);
    unhandled((b as PromiseRejectedResult).reason);

    const { requests, errors } = await collected();
    const failed = requests.filter((r) => r.outcome === 'error');
    expect(failed.map((r) => r.attributes!.route)).toEqual(['/api/b']);
    expect(errors).toHaveLength(1);
    expect(ids(errors[0])).toEqual(ids(failed[0]));
  });

  it('an unrelated error right after a failed request stays unlinked', async () => {
    serve((url) => {
      if (url.endsWith('/down')) throw new TypeError('Failed to fetch');
      return new Response('nope', { status: 503 });
    });
    const { collected } = setup();
    await fetch('/api/down').catch(() => undefined);
    const res = await fetch('/api/busy');
    // Thrown in the same tick as the failures, even with their message; nothing ties them to a request.
    unhandled(new TypeError('Failed to fetch'));
    captureException(new Error('render exploded'));
    captureException(new Error(`HTTP ${res.status}`));
    // A copy is another object: not proof. (The clone of a response is not the response.)
    captureException(new Error('from a clone', { cause: res.clone() }));
    expect(linkErrorToResponse(new Error('x'), { status: 503 })).toBe(false);
    expect(linkErrorToResponse(new Error('x'), undefined)).toBe(false);

    const { requests, errors } = await collected();
    expect(requests.map((r) => r.outcome)).toEqual(['error', 'error']);
    expect(errors).toHaveLength(4);
    for (const e of errors) expect([e.trace_id, e.span_id, e.request_id]).toEqual([undefined, undefined, undefined]);
  });

  it('a third-party request: nothing is propagated, the error is still linked to the request', async () => {
    const sent: (string | null)[] = [];
    serve((_url, init) => {
      sent.push(new Headers(init?.headers).get('traceparent'));
      throw new TypeError('Failed to fetch');
    });
    const { collected } = setup({ tracePropagationTargets: ['https://api.example.com'] });
    unhandled(await fetch('https://maps.thirdparty.io/geocode?q=secret').catch((e: unknown) => e));
    const { requests, errors } = await collected();
    expect(sent).toEqual([null]);
    expect(requests[0]!.attributes).toEqual({ method: 'GET', host: '[external]', status_code: 0, trace_propagated: false });
    expect(ids(requests[0])).toEqual(HEX);
    expect(ids(errors[0])).toEqual(ids(requests[0]));
  });

  it('an object two requests share proves neither: a shared abort reason, a cancelled request', async () => {
    const reason = new Error('user left the page');
    serve((url) => {
      if (url.endsWith('/cancelled')) throw new DOMException('The user aborted a request.', 'AbortError');
      throw reason; // what fetch rejects with when a signal was aborted with a custom reason
    });
    const { collected } = setup();
    const one = await fetch('/api/one').catch((e: unknown) => e);
    await fetch('/api/two').catch(() => undefined);
    expect(one).toBe(reason);
    unhandled(one);
    unhandled(await fetch('/api/cancelled').catch((e: unknown) => e));
    const { requests, errors } = await collected();
    expect(requests.map((r) => r.outcome)).toEqual(['error', 'error', 'cancelled']);
    expect(errors).toHaveLength(2);
    for (const e of errors) expect(ids(e)).toEqual([undefined, undefined]);
  });

  it('ids the caller passes win; XHR: an axios-style error names the XHR, and a reused XHR means its latest request', async () => {
    serve(() => new Response('nope', { status: 500 }));
    class FakeXHR extends EventTarget {
      status = 0;
      open(): void {}
      setRequestHeader(): void {}
      getAllResponseHeaders(): string {
        return '';
      }
      getResponseHeader(): null {
        return null;
      }
      send(): void {
        queueMicrotask(() => {
          this.status = 502;
          this.dispatchEvent(new Event('loadend'));
        });
      }
    }
    window.XMLHttpRequest = FakeXHR as unknown as typeof XMLHttpRequest;
    const { collected } = setup();

    const res = await fetch('/api/a');
    captureException(new Error('explicit ids'), { response: res, traceId: 'a'.repeat(32), spanId: 'b'.repeat(16) });

    const xhr = new XMLHttpRequest();
    xhr.open('GET', '/api/first');
    xhr.send();
    await tick();
    xhr.open('GET', '/api/second');
    xhr.send();
    await tick();
    captureException(Object.assign(new Error('Request failed with status code 502'), { name: 'AxiosError', request: xhr }));

    const { requests, errors } = await collected();
    expect(ids(errors[0])).toEqual(['a'.repeat(32), 'b'.repeat(16)]);
    const second = requests.find((r) => r.attributes!.route === '/api/second');
    expect(ids(errors[1])).toEqual(ids(second));
    expect(ids(second)).toEqual(HEX);
  });

  it('a failed fetch nobody awaits is still an unhandled rejection, with the same error object', async () => {
    const failure = new TypeError('Failed to fetch');
    serve(() => {
      throw failure;
    });
    const { collected } = setup();
    // Node reports the rejection on `process`; the test runner's own listeners are parked meanwhile.
    const parked = process.listeners('unhandledRejection');
    process.removeAllListeners('unhandledRejection');
    const seen: unknown[] = [];
    const listener = (reason: unknown) => {
      seen.push(reason);
      unhandled(reason);
    };
    process.on('unhandledRejection', listener);
    try {
      void fetch('/api/fire-and-forget');
      await tick(20);
    } finally {
      process.off('unhandledRejection', listener);
      for (const l of parked) process.on('unhandledRejection', l);
    }
    expect(seen).toEqual([failure]);
    const { requests, errors } = await collected();
    expect(errors).toHaveLength(1);
    expect(ids(errors[0])).toEqual(ids(requests[0]));
    // And a caller that does await gets exactly what the platform fetch gave.
    const res = new Response('{}', { status: 200 });
    serve(() => res);
    for (const t of teardown.splice(0)) t();
    setup();
    expect(await fetch('/api/ok')).toBe(res);
  });
});

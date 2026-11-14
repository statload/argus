/**
 * An error and the request it came from, on React Native (docs/adr/0011, addendum 1). Here XHR
 * records the request and `fetch` runs on top of it, so the collector hands the request's span
 * from the XHR to what the fetch settles with. Linked by object identity only — never by time.
 */
import { afterEach, describe, expect, it } from 'vitest';
import { createTRPCClient, httpBatchLink, TRPCClientError } from '@trpc/client';
import { captureException, close, linkErrorToResponse, type HermesInternalLike, type RejectionTrackerOptions } from '../src/index';
import { fakeNetworkHost, start, tick } from './util';

type Res = { status: number; ok: boolean };
type Fetch = (url: string, init?: Record<string, unknown>) => Promise<Res>;
type Ev = { kind: string; trace_id?: string; span_id?: string; outcome?: string; attributes?: Record<string, unknown>; exception?: { mechanism: string; values: { type: string; message: string }[] } };

afterEach(() => close());

function setup(over: Parameters<typeof start>[0] = {}, host = fakeNetworkHost()) {
  const tracker: RejectionTrackerOptions[] = [];
  const hermes: HermesInternalLike = { hasPromise: () => true, enablePromiseRejectionTracker: (o) => void tracker.push(o) };
  const started = start({ ...over, runtime: { networkHost: host.host, hermesInternal: hermes, ...over.runtime } });
  let rejection = 0;
  return {
    n: host,
    fetch: ((url: string, init?: Record<string, unknown>) => (host.host.fetch as Fetch)(url, init)) as Fetch,
    /** What Hermes does with a rejection nobody handled. */
    unhandled: (reason: unknown) => tracker[0]!.onUnhandled(++rejection, reason),
    collected: async () => {
      await tick();
      const all = (await started.events()) as unknown as Ev[];
      return { requests: all.filter((e) => e.kind === 'network'), errors: all.filter((e) => e.kind === 'error') };
    },
  };
}

const ids = (e: Ev | undefined) => [e?.trace_id, e?.span_id];
const HEX = [expect.stringMatching(/^[0-9a-f]{32}$/), expect.stringMatching(/^[0-9a-f]{16}$/)];
const message = (e: Ev) => e.exception!.values[0]!.message;
const trpcError = (text: string, path: string) => ({ error: { message: text, code: -32603, data: { code: 'INTERNAL_SERVER_ERROR', httpStatus: 500, path } } });

describe('an error is linked to the request it came from (fetch on XHR)', () => {
  it('network failure: the error the fetch rejected with names the request the XHR recorded', async () => {
    const { n, fetch, unhandled, collected } = setup({ tracePropagationTargets: ['https://api.example.com'] });
    const p = fetch('https://api.example.com/v1/pay', { method: 'POST' }).catch((e: unknown) => e);
    n.sent[0]!.fail('error');
    const rejected = await p;
    expect(rejected).toBeInstanceOf(TypeError);
    unhandled(rejected);
    // A second one, wrapped by the application before it is reported.
    const q = fetch('https://api.example.com/v1/quote').catch((e: unknown) => e);
    n.sent[1]!.fail('timeout');
    captureException(new Error('Could not load the quote', { cause: await q }));

    const { requests, errors } = await collected();
    expect(requests.map((r) => [r.attributes!.route, r.outcome, r.attributes!.initiator])).toEqual([
      ['/v1/pay', 'error', 'fetch'],
      ['/v1/quote', 'timeout', 'fetch'],
    ]);
    expect(errors.map((e) => [message(e), e.exception!.mechanism, ids(e)])).toEqual([
      ['Network request failed', 'unhandledrejection', ids(requests[0])],
      ['Could not load the quote', 'explicit', ids(requests[1])],
    ]);
    // Propagated: the ids on the error are the ones the backend received.
    expect(n.sent[0]!.requestHeaders.traceparent).toBe(`00-${errors[0]!.trace_id}-${errors[0]!.span_id}-01`);
  });

  it('HTTP 500 and an error the application makes itself: explicit API, `response` option, `cause`', async () => {
    const { n, fetch, collected } = setup({ networkHosts: ['api.example.com'] });
    n.autoRespond((xhr) => xhr.respond(500));
    const a = await fetch('https://api.example.com/a');
    const viaApi = new Error('a failed');
    expect(linkErrorToResponse(viaApi, a)).toBe(true);
    captureException(viaApi);
    captureException(new Error('b failed'), { response: await fetch('https://api.example.com/b') });
    captureException(new Error('c failed', { cause: await fetch('https://api.example.com/c') }));
    // A plain XHR (axios on React Native): the error holds the XHR.
    const xhr = new (n.FakeXHR as unknown as new () => { open(m: string, u: string): void; send(): void })();
    xhr.open('GET', 'https://api.example.com/d');
    xhr.send();
    await tick();
    captureException(Object.assign(new Error('Request failed with status code 500'), { name: 'AxiosError', request: xhr }));

    const { requests, errors } = await collected();
    const span = (route: string) => ids(requests.find((r) => r.attributes!.route === route));
    expect(errors.map((e) => [message(e), ids(e)])).toEqual([
      ['a failed', span('/a')],
      ['b failed', span('/b')],
      ['c failed', span('/c')],
      ['Request failed with status code 500', span('/d')],
    ]);
    expect(span('/a')).toEqual(HEX);
    expect(new Set(requests.map((r) => r.span_id)).size).toBe(4);
    expect(errors[2]!.exception!.values).toHaveLength(1);
    // Not a propagation target: recorded and linked, and marked as never sent.
    expect(requests.every((r) => r.attributes!.trace_propagated === false)).toBe(true);
    expect(n.sent.every((x) => x.requestHeaders.traceparent === undefined)).toBe(true);
  });

  it('tRPC: the errors of the real client are linked without any setup', async () => {
    const { n, fetch, unhandled, collected } = setup({ tracePropagationTargets: ['https://api.example.com'] });
    n.autoRespond((xhr) => {
      if (xhr.url.includes('offline')) return xhr.fail('error');
      if (xhr.url.includes('offer.quote,health.ping')) return xhr.respond(207, {}, JSON.stringify([trpcError('quote failed', 'offer.quote'), { result: { data: 'pong' } }]));
      xhr.respond(500, {}, JSON.stringify([trpcError('offer ledger rejected write', 'offer.submit')]));
    });
    const call = fetch as unknown as typeof globalThis.fetch;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any -- no router type: only the wire matters here
    const api = createTRPCClient<any>({ links: [httpBatchLink({ url: 'https://api.example.com/trpc', fetch: call })] }) as any;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    const offline = createTRPCClient<any>({ links: [httpBatchLink({ url: 'https://api.example.com/offline', fetch: call })] }) as any;

    const mutation = await api.offer.submit.mutate({ amount: 1 }).catch((e: unknown) => e);
    expect(mutation).toBeInstanceOf(TRPCClientError);
    unhandled(mutation);
    const [quote, ping] = await Promise.allSettled([api.offer.quote.query(), api.health.ping.query()]);
    expect([quote.status, ping.status]).toEqual(['rejected', 'fulfilled']);
    captureException((quote as PromiseRejectedResult).reason);
    unhandled(await offline.health.ping.query().catch((e: unknown) => e));

    const { requests, errors } = await collected();
    expect(requests).toHaveLength(3);
    expect(errors.map((e) => [e.exception!.values[0]!.type, message(e), ids(e)])).toEqual([
      ['TRPCClientError', 'offer.submit INTERNAL_SERVER_ERROR', ids(requests[0])],
      ['TRPCClientError', 'offer.quote INTERNAL_SERVER_ERROR', ids(requests[1])],
      ['TRPCClientError', 'Network request failed', ids(requests[2])],
    ]);
    expect(new Set(requests.map((r) => r.span_id)).size).toBe(3);
  });

  it('concurrent requests, one fails: only its error is linked, and to its own request', async () => {
    const { n, fetch, unhandled, collected } = setup({ networkHosts: ['api.example.com'] });
    const settled = Promise.allSettled([fetch('https://api.example.com/a'), fetch('https://api.example.com/b'), fetch('https://api.example.com/c')]);
    // Out of order, the failure in the middle.
    n.sent[2]!.respond(200);
    n.sent[1]!.fail('error');
    n.sent[0]!.respond(200);
    const [a, b, c] = await settled;
    expect([a.status, b.status, c.status]).toEqual(['fulfilled', 'rejected', 'fulfilled']);
    unhandled((b as PromiseRejectedResult).reason);
    const { requests, errors } = await collected();
    const failed = requests.filter((r) => r.outcome === 'error');
    expect(failed.map((r) => r.attributes!.route)).toEqual(['/b']);
    expect(errors).toHaveLength(1);
    expect(ids(errors[0])).toEqual(ids(failed[0]));
  });

  it('an unrelated error right after a failed request stays unlinked; so does a cancelled request', async () => {
    const { n, fetch, unhandled, collected } = setup({ networkHosts: ['api.example.com'] });
    const down = fetch('https://api.example.com/down').catch(() => undefined);
    n.sent[0]!.fail('error');
    await down;
    const busy = fetch('https://api.example.com/busy');
    n.sent[1]!.respond(503);
    const res = await busy;
    // Thrown right after, even with the failure's own message: nothing ties them to a request.
    unhandled(new TypeError('Network request failed'));
    captureException(new Error('render exploded'));
    captureException(new Error(`HTTP ${res.status}`));
    expect(linkErrorToResponse(new Error('x'), { status: 503 })).toBe(false);

    const { requests, errors } = await collected();
    expect(requests.map((r) => r.outcome)).toEqual(['error', 'error']);
    expect(errors).toHaveLength(3);
    for (const e of errors) expect(ids(e)).toEqual([undefined, undefined]);
  });
});

describe('an error is linked to the request it came from (fetch that is its own transport)', () => {
  it('network failure, HTTP error and cancellation', async () => {
    const host = fakeNetworkHost();
    host.host.fetch = async (url: string) => {
      if (url.endsWith('/down')) throw new TypeError('Network request failed');
      if (url.endsWith('/cancelled')) throw Object.assign(new Error('Aborted'), { name: 'AbortError' });
      return { status: 500, ok: false, headers: { get: () => null } };
    };
    const { fetch, unhandled, collected } = setup({ tracePropagationTargets: ['api.example.com'] }, host);
    unhandled(await fetch('https://api.example.com/down').catch((e: unknown) => e));
    captureException(new Error('HTTP 500', { cause: await fetch('https://api.example.com/items/7') }));
    unhandled(await fetch('https://api.example.com/cancelled').catch((e: unknown) => e));
    captureException(new Error('unrelated'));

    const { requests, errors } = await collected();
    expect(host.sent).toHaveLength(0);
    expect(requests.map((r) => [r.attributes!.route, r.outcome, r.attributes!.initiator])).toEqual([
      ['/down', 'error', 'fetch'],
      ['/items/:id', 'error', 'fetch'],
      ['/cancelled', 'cancelled', 'fetch'],
    ]);
    expect(errors.map((e) => [message(e), ids(e)])).toEqual([
      ['Network request failed', ids(requests[0])],
      ['HTTP 500', ids(requests[1])],
      ['Aborted', [undefined, undefined]],
      ['unrelated', [undefined, undefined]],
    ]);
    expect(ids(requests[0])).toEqual(HEX);
  });
});

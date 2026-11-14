/**
 * Network collector with ONE recording owner (RFC §7).
 *
 * In React Native the global `fetch` is implemented on top of `XMLHttpRequest`, so patching both
 * would record every fetch twice. Here XHR is the recorder. `fetch` only gets a thin marker
 * wrapper: an XHR sent synchronously inside a `fetch()` call is tagged `initiator: "fetch"` and
 * claims that call. Only if a fetch call was NOT claimed by any XHR (a fetch implementation that
 * is not built on XHR) does the marker wrapper record it itself — still exactly one record.
 *
 * Every request is a span of its own (`trace_id` + `span_id`), whether or not `traceparent` was
 * sent; `trace_propagated: false` says the ids never left the device. The ids are what an error
 * made from this request is stamped with (core `request-link.ts`): the XHR, and for a fetch the
 * `Response` it resolved with or the error it rejected with, are tied to the request here.
 *
 * Never recorded: bodies, query strings, header values (other than the configured request id).
 * The SDK's own ingest requests are excluded twice: by an in-flight marker set by the transport
 * and by URL.
 */
import {
  generateTraceContext,
  globalSingleton,
  linkToRequest,
  normalizePath,
  shouldPropagate,
  type ArgusClient,
  type EventInput,
  type FetchLike,
  type PropagationTarget,
  type TraceContext,
  type Unsubscribe,
} from '@getargus/core';

export interface NetworkCollectorOptions {
  /** Hosts (besides trace propagation targets) whose host and normalised route may be recorded. Others show as `[external]`. */
  networkHosts?: PropagationTarget[];
  /** URL prefixes / patterns that are never instrumented (e.g. artifact uploads). */
  ignoreUrls?: (string | RegExp)[];
  /** Header carrying the app-level request id (request header set by the app, else response header). Default `x-request-id`. */
  requestIdHeader?: string | string[];
}

/** Structural view of an XHR instance; only what the collector touches. */
interface XhrLike {
  status?: number;
  setRequestHeader(name: string, value: string): void;
  getResponseHeader?(name: string): string | null;
  addEventListener?(type: string, listener: () => void): void;
}

interface XhrPrototypeLike {
  open(this: XhrLike, method: string, url: unknown, ...rest: unknown[]): unknown;
  send(this: XhrLike, body?: unknown): unknown;
  setRequestHeader(this: XhrLike, name: string, value: string): unknown;
}

export interface NetworkHost {
  XMLHttpRequest?: unknown;
  fetch?: unknown;
}

type Failure = 'error' | 'cancelled' | 'timeout';

interface RequestMeta {
  method: string;
  url: string;
  /** The value of a `traceparent` the request already had (the application's, or this SDK's fetch wrapper's). */
  appTraceparent?: string;
  requestId?: string;
}

interface FetchCall {
  claimed: boolean;
  /** Span of the XHR that carried this call, when that XHR is recorded. */
  ctx?: TraceContext;
  /** `traceparent` the fetch wrapper wrote (with `ownCtx`): an XHR carrying it records under those ids. */
  ownTraceparent?: string;
  ownCtx?: TraceContext;
}

interface RequestSpan {
  ctx: TraceContext;
  /** `traceparent` with these ids was written to the request. */
  propagated: boolean;
}

interface NetState {
  /** > 0 while the SDK's own transport is synchronously starting a request. */
  ownDepth: number;
}

const netState = (): NetState => globalSingleton<NetState>('rn.network', () => ({ ownDepth: 0 }));

const WRAPPED = '__argus_wrapped__';

/**
 * Wraps the transport's fetch so that requests started by the SDK itself are never observed by
 * the collector, even when that fetch is implemented on the patched XHR.
 */
export function markOwnRequests(fetchImpl: FetchLike): FetchLike {
  return (url, init) => {
    const state = netState();
    state.ownDepth++;
    try {
      return fetchImpl(url, init);
    } finally {
      state.ownDepth--;
    }
  };
}

function pathOf(url: string): string {
  const m = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/?#]*([^?#]*)/.exec(url);
  return normalizePath(m ? m[1] || '/' : url);
}

function hostOf(url: string): string | undefined {
  const m = /^[a-zA-Z][a-zA-Z0-9+.-]*:\/\/(?:[^/?#@]*@)?([^/?#]+)/.exec(url);
  return m ? m[1]!.toLowerCase() : undefined;
}

function urlOfFetchInput(input: unknown): string {
  if (typeof input === 'string') return input;
  const o = input as { url?: unknown; href?: unknown } | null;
  if (o && typeof o.url === 'string') return o.url;
  if (o && typeof o.href === 'string') return o.href;
  return String(input);
}

export type NetworkOwner = 'xhr' | 'fetch' | 'none';

export function installNetworkCollector(
  client: ArgusClient,
  opts: NetworkCollectorOptions = {},
  host: NetworkHost = globalThis as NetworkHost,
): { owner: NetworkOwner; uninstall: Unsubscribe } {
  const allow: PropagationTarget[] = [...(client.options.tracePropagationTargets ?? []), ...(opts.networkHosts ?? [])];
  const ingest = client.ingestUrl;
  const idHeaders = (Array.isArray(opts.requestIdHeader) ? opts.requestIdHeader : [opts.requestIdHeader ?? 'x-request-id']).map((h) => h.toLowerCase());
  const state = netState();
  const fetchCalls: FetchCall[] = [];
  const undo: Unsubscribe[] = [];
  let owner: NetworkOwner = 'none';
  /** Learned at runtime: this runtime's fetch does not go through XHR. */
  let fetchIsNative = false;

  const ignored = (url: string): boolean => {
    if (!/^https?:/i.test(url)) return true; // file:, data:, blob:, asset: …
    if (ingest && url.startsWith(ingest)) return true;
    for (const i of opts.ignoreUrls ?? []) {
      if (typeof i === 'string' ? url.startsWith(i) : (i.lastIndex = 0, i.test(url))) return true;
    }
    return false;
  };

  const record = (
    meta: RequestMeta,
    initiator: 'xhr' | 'fetch',
    startMono: number,
    statusCode: number,
    span: RequestSpan,
    requestId: string | undefined,
    failure?: Failure,
  ): void => {
    try {
      let recordedHost = '[external]';
      let route: string | undefined;
      if (allow.length > 0 && shouldPropagate(meta.url, allow)) {
        recordedHost = hostOf(meta.url) ?? '[external]';
        route = pathOf(meta.url);
      }
      const durationMs = client.clock.monotonic() - startMono;
      const input: EventInput = {
        kind: 'network',
        name: 'http.client',
        level: failure === 'error' || failure === 'timeout' || statusCode >= 500 ? 'warning' : 'info',
        duration_ms: durationMs,
        // Timed events are stamped at their start; the timeline and trace waterfall rely on it.
        occurredAtMs: client.clock.now() - durationMs,
        outcome: failure ?? (statusCode >= 400 ? 'error' : 'ok'),
        attributes: { method: meta.method, host: recordedHost, route, status_code: statusCode, initiator, ...(span.propagated ? {} : { trace_propagated: false }) },
        trace_id: span.ctx.trace_id,
        span_id: span.ctx.span_id,
      };
      if (requestId && recordedHost !== '[external]') input.request_id = requestId.slice(0, 128);
      client.emit(input);
    } catch {
      client.health.sdkError();
    }
  };

  /* -------------------------------------------------------------------- XHR */
  const XHR = host.XMLHttpRequest as unknown;
  const proto = typeof XHR === 'function' ? (XHR as { prototype?: XhrPrototypeLike }).prototype : undefined;
  if (proto && typeof proto.open === 'function' && typeof proto.send === 'function' && !(proto.send as { [WRAPPED]?: boolean })[WRAPPED]) {
    const originalOpen = proto.open;
    const originalSend = proto.send;
    const originalSetHeader = proto.setRequestHeader;
    const metas = new WeakMap<object, RequestMeta>();

    const open = function (this: XhrLike, method: string, url: unknown, ...rest: unknown[]): unknown {
      try {
        metas.set(this, { method: String(method).toUpperCase(), url: String(url) });
      } catch {
        /* ignore */
      }
      return originalOpen.call(this, method, url, ...rest);
    };
    const setRequestHeader = function (this: XhrLike, name: string, value: string): unknown {
      try {
        const meta = metas.get(this);
        if (meta) {
          const lower = String(name).toLowerCase();
          // Only the NAME of traceparent and the value of the configured request id header are looked at.
          if (lower === 'traceparent') meta.appTraceparent = String(value);
          else if (idHeaders.includes(lower) && typeof value === 'string') meta.requestId = value;
        }
      } catch {
        /* ignore */
      }
      return originalSetHeader.call(this, name, value);
    };
    const send = function (this: XhrLike, body?: unknown): unknown {
      const meta = metas.get(this);
      const call = fetchCalls[fetchCalls.length - 1];
      if (meta && state.ownDepth === 0 && !ignored(meta.url) && typeof this.addEventListener === 'function') {
        // Claim the enclosing fetch call (if any): that fetch must not be recorded a second time.
        if (call) call.claimed = true;
        try {
          const initiator = call ? 'fetch' : 'xhr';
          const start = client.clock.monotonic();
          // The fetch wrapper already wrote this request's traceparent: record under those ids.
          const own = call?.ownCtx !== undefined && meta.appTraceparent === call.ownTraceparent;
          const span: RequestSpan = own ? { ctx: call!.ownCtx!, propagated: true } : { ctx: generateTraceContext(client.ids), propagated: false };
          // An application-provided traceparent wins: the request then travels under the
          // application's ids, not these.
          if (!own && meta.appTraceparent === undefined) {
            const header = client.traceHeaders(meta.url, span.ctx).traceparent;
            if (header) {
              originalSetHeader.call(this, 'traceparent', header);
              span.propagated = true;
            }
          }
          // An XHR opened again is a new request: the object always names its latest one.
          linkToRequest(this, span.ctx, true);
          if (call) call.ctx = span.ctx;
          let failure: Failure | undefined;
          this.addEventListener('error', () => (failure = 'error'));
          this.addEventListener('abort', () => (failure = 'cancelled'));
          this.addEventListener('timeout', () => (failure = 'timeout'));
          this.addEventListener('loadend', () => {
            let requestId = meta.requestId;
            const status = typeof this.status === 'number' ? this.status : 0;
            if (!requestId && status > 0 && typeof this.getResponseHeader === 'function') {
              try {
                for (const h of idHeaders) requestId ||= this.getResponseHeader(h) ?? undefined;
              } catch {
                /* ignore */
              }
            }
            record(meta, initiator, start, status, span, requestId, failure ?? (status === 0 ? 'error' : undefined));
          });
        } catch {
          client.health.sdkError();
        }
      } else if (call && meta && (state.ownDepth > 0 || ignored(meta.url))) {
        // An ignored request still went through XHR: the fetch wrapper must not record it either.
        call.claimed = true;
      }
      return originalSend.call(this, body);
    };
    (send as { [WRAPPED]?: boolean })[WRAPPED] = true;
    proto.open = open;
    proto.send = send;
    proto.setRequestHeader = setRequestHeader;
    owner = 'xhr';
    undo.push(() => {
      if (proto.send === send) proto.send = originalSend;
      if (proto.open === open) proto.open = originalOpen;
      if (proto.setRequestHeader === setRequestHeader) proto.setRequestHeader = originalSetHeader;
    });
  }

  /* --------------------------------------------------- fetch marker wrapper */
  type AnyFetch = ((this: unknown, input: unknown, init?: Record<string, unknown>) => unknown) & { [WRAPPED]?: boolean };
  const originalFetch = host.fetch as AnyFetch | undefined;
  if (typeof originalFetch === 'function' && !originalFetch[WRAPPED]) {
    const xhrBackedFetch = (originalFetch as { polyfill?: unknown }).polyfill === true;
    const withTraceparent = (init: Record<string, unknown> | undefined, header: string): Record<string, unknown> | undefined => {
      const h = init?.headers as unknown;
      if (h === undefined || h === null) return { ...init, headers: { traceparent: header } };
      if (Array.isArray(h)) {
        if (h.some((pair) => Array.isArray(pair) && String(pair[0]).toLowerCase() === 'traceparent')) return undefined;
        return { ...init, headers: [...h, ['traceparent', header]] };
      }
      if (typeof h === 'object' && typeof (h as { get?: unknown }).get !== 'function') {
        if (Object.keys(h as object).some((k) => k.toLowerCase() === 'traceparent')) return undefined;
        return { ...init, headers: { ...(h as Record<string, string>), traceparent: header } };
      }
      return undefined; // Headers instance: left untouched rather than guessing how to clone it
    };

    const wrapped = function (this: unknown, input: unknown, init?: Record<string, unknown>): unknown {
      if (state.ownDepth > 0) return originalFetch.call(this, input, init);
      let meta: RequestMeta | undefined;
      let span: RequestSpan | undefined;
      let args: [unknown, Record<string, unknown> | undefined] = [input, init];
      let start = 0;
      const call: FetchCall = { claimed: false };
      try {
        const url = urlOfFetchInput(input);
        if (!ignored(url)) {
          const method = init?.method ?? (input as { method?: unknown } | null)?.method ?? 'GET';
          meta = { method: String(method).toUpperCase(), url };
          start = client.clock.monotonic();
          span = { ctx: generateTraceContext(client.ids), propagated: false };
          // React Native's own fetch (whatwg-fetch, `fetch.polyfill`) runs on XHR, and the XHR
          // wrapper adds the header. Any other fetch (Expo's native `expo/fetch`, the global fetch
          // since Expo SDK 52) may never touch XHR: the header goes in here, from the FIRST
          // request on — learning it from a first untraced request left every run's first call
          // unlinkable. An XHR that does carry this call records under the same ids (`ownCtx`).
          if ((!xhrBackedFetch || fetchIsNative) && typeof input === 'string') {
            const header = client.traceHeaders(url, span.ctx).traceparent;
            const next = header ? withTraceparent(init, header) : undefined;
            if (next) {
              args = [input, next];
              span.propagated = true;
              call.ownTraceparent = header;
              call.ownCtx = span.ctx;
            }
          }
        }
      } catch {
        client.health.sdkError();
        meta = undefined;
        span = undefined;
        args = [input, init];
      }
      fetchCalls.push(call);
      let result: unknown;
      try {
        result = originalFetch.apply(this, args);
      } finally {
        fetchCalls.pop();
      }
      const p = result as { then?: (ok: (res: unknown) => unknown, err: (e: unknown) => unknown) => unknown } | null;
      if (!p || typeof p.then !== 'function') return result;
      // A cancellation is the caller's signal firing. Expo's native fetch rejects an aborted call
      // with an IOException-shaped error ("fetch failed: … unexpected end of stream"), not an
      // AbortError: the signal itself is the reliable answer.
      const signalOf = (v: unknown): { aborted?: unknown; reason?: { name?: unknown } } | undefined => {
        try {
          return (v as { signal?: { aborted?: unknown; reason?: { name?: unknown } } } | null | undefined)?.signal ?? undefined;
        } catch {
          return undefined;
        }
      };
      const fired = (): { aborted?: unknown; reason?: { name?: unknown } } | undefined =>
        [signalOf(init), signalOf(input)].find((sig) => sig?.aborted === true);
      // `AbortSignal.timeout()` fires with a TimeoutError: the request timed out, nobody cancelled it.
      const timedOut = (err: unknown): boolean => (err as { name?: string } | null)?.name === 'TimeoutError' || fired()?.reason?.name === 'TimeoutError';
      const cancelled = (err: unknown): boolean => !timedOut(err) && ((err as { name?: string } | null)?.name === 'AbortError' || fired() !== undefined);
      // In both branches below the caller gets a promise that settles exactly as the original
      // (same response object, same rejection reason) after the observation ran. Passing through
      // — not branching off with a handler of our own — matters for a fetch nobody awaits: a
      // rejection handler on the original promise would mark it handled, and its failure would
      // never reach the rejection tracker.
      if (call.claimed) {
        // An XHR carried and records this call. What the fetch settles with belongs to that
        // request: the Response the polyfill built from the XHR, or the error it rejected with.
        // A cancellation is the application's own decision, not the request's failure.
        const ctx = call.ctx;
        if (!ctx) return result;
        return p.then(
          (res) => {
            linkToRequest(res, ctx);
            return res;
          },
          (err) => {
            if (!cancelled(err)) linkToRequest(err, ctx);
            throw err;
          },
        );
      }
      if (meta && span) {
        // No XHR carried this call: fetch is its own transport here, so this wrapper is the owner.
        if (!fetchIsNative) {
          fetchIsNative = true;
          client.setCapability('network_fetch_transport', 'native');
        }
        const m = meta;
        const s = span;
        return p.then(
          (res) => {
            try {
              linkToRequest(res, s.ctx);
              const r = res as { status?: unknown; headers?: { get?(name: string): string | null } } | null;
              let requestId: string | undefined;
              try {
                for (const h of idHeaders) requestId ||= r?.headers?.get?.(h) ?? undefined;
              } catch {
                /* opaque response */
              }
              record(m, 'fetch', start, typeof r?.status === 'number' ? r.status : 0, s, requestId);
            } catch {
              client.health.sdkError();
            }
            return res;
          },
          (err) => {
            try {
              if (!cancelled(err)) linkToRequest(err, s.ctx);
              record(m, 'fetch', start, 0, s, undefined, cancelled(err) ? 'cancelled' : timedOut(err) ? 'timeout' : 'error');
            } catch {
              client.health.sdkError();
            }
            throw err;
          },
        );
      }
      return result;
    } as AnyFetch;
    wrapped[WRAPPED] = true;
    host.fetch = wrapped;
    if (owner === 'none') owner = 'fetch';
    undo.push(() => {
      if (host.fetch === wrapped) host.fetch = originalFetch;
    });
  }

  return {
    owner,
    uninstall: () => {
      for (const u of undo) u();
    },
  };
}

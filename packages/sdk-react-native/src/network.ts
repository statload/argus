/**
 * Network collector with ONE recording owner (RFC §7).
 *
 * In React Native the global `fetch` is implemented on top of `XMLHttpRequest`, so patching both
 * would record every fetch twice. Here XHR is the recorder. `fetch` only gets a thin marker
 * wrapper: an XHR sent synchronously inside a `fetch()` call is tagged `initiator: "fetch"` and
 * claims that call. Only if a fetch call was NOT claimed by any XHR (a fetch implementation that
 * is not built on XHR) does the marker wrapper record it itself — still exactly one record.
 *
 * Never recorded: bodies, query strings, header values (other than the configured request id).
 * The SDK's own ingest requests are excluded twice: by an in-flight marker set by the transport
 * and by URL.
 */
import {
  generateTraceContext,
  globalSingleton,
  normalizePath,
  shouldPropagate,
  type ArgusClient,
  type EventInput,
  type FetchLike,
  type PropagationTarget,
  type TraceContext,
  type Unsubscribe,
} from '@argus-sdk/core';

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
  appTraceparent?: boolean;
  requestId?: string;
}

interface FetchCall {
  claimed: boolean;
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
    trace: TraceContext | undefined,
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
        attributes: { method: meta.method, host: recordedHost, route, status_code: statusCode, initiator },
      };
      if (trace) {
        input.trace_id = trace.trace_id;
        input.span_id = trace.span_id;
      }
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
          if (lower === 'traceparent') meta.appTraceparent = true;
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
          let trace: TraceContext | undefined;
          if (!meta.appTraceparent) {
            const ctx = generateTraceContext(client.ids);
            const header = client.traceHeaders(meta.url, ctx).traceparent;
            if (header) {
              originalSetHeader.call(this, 'traceparent', header);
              trace = ctx;
            }
          }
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
            record(meta, initiator, start, status, trace, requestId, failure ?? (status === 0 ? 'error' : undefined));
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
      let trace: TraceContext | undefined;
      let args: [unknown, Record<string, unknown> | undefined] = [input, init];
      let start = 0;
      try {
        const url = urlOfFetchInput(input);
        if (!ignored(url)) {
          const method = init?.method ?? (input as { method?: unknown } | null)?.method ?? 'GET';
          meta = { method: String(method).toUpperCase(), url };
          start = client.clock.monotonic();
          // Headers can only be added here when it is already known that no XHR will carry this call.
          if (fetchIsNative && typeof input === 'string') {
            const ctx = generateTraceContext(client.ids);
            const header = client.traceHeaders(url, ctx).traceparent;
            const next = header ? withTraceparent(init, header) : undefined;
            if (next) {
              args = [input, next];
              trace = ctx;
            }
          }
        }
      } catch {
        client.health.sdkError();
        meta = undefined;
        args = [input, init];
      }
      const call: FetchCall = { claimed: false };
      fetchCalls.push(call);
      let result: unknown;
      try {
        result = originalFetch.apply(this, args);
      } finally {
        fetchCalls.pop();
      }
      if (meta && !call.claimed) {
        // No XHR carried this call: fetch is its own transport here, so this wrapper is the owner.
        if (!fetchIsNative) {
          fetchIsNative = true;
          client.setCapability('network_fetch_transport', 'native');
        }
        const m = meta;
        const p = result as { then?: (ok: (res: unknown) => void, err: (e: unknown) => void) => unknown } | null;
        if (p && typeof p.then === 'function') {
          // Observe on a side branch: the caller's promise and its rejection semantics are untouched.
          p.then(
            (res) => {
              const r = res as { status?: unknown; headers?: { get?(name: string): string | null } } | null;
              let requestId: string | undefined;
              try {
                for (const h of idHeaders) requestId ||= r?.headers?.get?.(h) ?? undefined;
              } catch {
                /* opaque response */
              }
              record(m, 'fetch', start, typeof r?.status === 'number' ? r.status : 0, trace, requestId);
            },
            (err) => record(m, 'fetch', start, 0, trace, undefined, (err as { name?: string } | null)?.name === 'AbortError' ? 'cancelled' : 'error'),
          );
        }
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

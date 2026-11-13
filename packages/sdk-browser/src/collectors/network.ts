import {
  generateTraceContext,
  linkToRequest,
  normalizePath,
  shouldPropagate,
  type ArgusClient,
  type EventInput,
  type PropagationTarget,
  type TraceContext,
  type Unsubscribe,
} from '@getargus/core';

export interface NetworkCollectorOptions {
  fetch?: boolean;
  xhr?: boolean;
  /** Hosts (besides same-origin and trace propagation targets) whose host/route may be recorded. */
  networkHosts?: PropagationTarget[];
  /** Extra URL prefixes that must never be instrumented (e.g. artifact uploads). */
  ignoreUrls?: (string | RegExp)[];
}

const WRAPPED = '__argus_wrapped__';
const REQUEST_ID_HEADERS = ['x-request-id', 'x-correlation-id'];

interface RequestMeta {
  method: string;
  url: string;
}

interface RequestSpan {
  ctx: TraceContext;
  /** `traceparent` with these ids was written to the request. */
  propagated: boolean;
}

/**
 * fetch + XHR instrumentation with a single owner per request: when a fetch implementation is
 * built on XHR (polyfills, RN-style stacks) the XHR created synchronously inside our fetch
 * wrapper is marked as owned and not reported a second time. The SDK's own ingest calls are
 * excluded twice: the transport uses the native fetch, and the ingest URL is ignored here.
 * Recorded: method, allowlisted host, normalised route, status, duration, trace/request id.
 * Never recorded: bodies, query strings, headers.
 *
 * Every request is a span of its own (`trace_id` + `span_id`), whether or not `traceparent` was
 * sent: the ids are what an error made from this request is stamped with (core
 * `request-link.ts`), so a failed third-party call and the error it caused are joined by proof
 * although no backend can ever be joined to it. `trace_propagated: false` says the ids never
 * left the browser. What is tied to the request here is only what belongs to this one call:
 * the `Response` it resolved with, the error it rejected with, the XHR that carried it.
 */
export function installNetworkCollectors(client: ArgusClient, opts: NetworkCollectorOptions = {}, win: Window & typeof globalThis = window): Unsubscribe {
  const origin = win.location?.origin && win.location.origin !== 'null' ? win.location.origin : undefined;
  const allow: PropagationTarget[] = [...(client.options.tracePropagationTargets ?? []), ...(opts.networkHosts ?? [])];
  const ingest = client.ingestUrl;
  let fetchDepth = 0;
  const undo: Unsubscribe[] = [];

  const absolute = (url: string): string => {
    try {
      return new URL(url, win.location?.href).href;
    } catch {
      return url;
    }
  };

  const ignored = (url: string): boolean => {
    if (ingest && url.startsWith(ingest)) return true;
    for (const i of opts.ignoreUrls ?? []) {
      if (typeof i === 'string' ? url.startsWith(i) : i.test(url)) return true;
    }
    return !/^https?:/i.test(url); // data:, blob:, chrome-extension: …
  };

  const record = (meta: RequestMeta, startMono: number, statusCode: number, span: RequestSpan, requestId: string | undefined, failure?: 'error' | 'cancelled' | 'timeout'): void => {
    try {
      let host = '[external]';
      let route: string | undefined;
      try {
        const u = new URL(meta.url);
        if (u.origin === origin || shouldPropagate(meta.url, allow)) {
          host = u.host;
          route = normalizePath(u.pathname);
        }
      } catch {
        /* keep [external] */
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
        attributes: { method: meta.method, host, route, status_code: statusCode, ...(span.propagated ? {} : { trace_propagated: false }) },
        trace_id: span.ctx.trace_id,
        span_id: span.ctx.span_id,
      };
      if (requestId && host !== '[external]') input.request_id = requestId.slice(0, 128);
      client.emit(input);
    } catch {
      client.health.sdkError();
    }
  };

  /* ------------------------------------------------------------------ fetch */
  const originalFetch = win.fetch as (typeof fetch & { [WRAPPED]?: boolean }) | undefined;
  if (opts.fetch !== false && typeof originalFetch === 'function' && !originalFetch[WRAPPED]) {
    const wrapped = function (this: unknown, input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
      let meta: RequestMeta | undefined;
      let span: RequestSpan | undefined;
      let args: [RequestInfo | URL, RequestInit | undefined] = [input, init];
      let start = 0;
      try {
        const isRequest = typeof Request !== 'undefined' && input instanceof Request;
        const url = absolute(isRequest ? input.url : String(input));
        if (!ignored(url)) {
          meta = { method: String(init?.method ?? (isRequest ? input.method : 'GET')).toUpperCase(), url };
          start = client.clock.monotonic();
          const ctx = generateTraceContext(client.ids);
          span = { ctx, propagated: false };
          const header = client.traceHeaders(url, ctx, origin).traceparent;
          if (header) {
            const headers = new Headers(init?.headers ?? (isRequest ? input.headers : undefined));
            // An application-provided traceparent wins; we never write a second one. The request
            // then travels under the application's ids, not these: not propagated.
            if (!headers.has('traceparent')) {
              headers.set('traceparent', header);
              args = [input, { ...init, headers }];
              span.propagated = true;
            }
          }
        }
      } catch {
        client.health.sdkError();
        meta = undefined;
        span = undefined;
        args = [input, init];
      }
      let promise: Promise<Response>;
      fetchDepth++;
      try {
        promise = originalFetch.apply(this ?? win, args);
      } finally {
        fetchDepth--;
      }
      if (meta && span) {
        const m = meta;
        const s = span;
        // The caller gets a promise that settles exactly as the original (same Response object,
        // same rejection reason) after this observation ran: what application code then sees is
        // already tied to its request. Passing through — not branching off with a handler of
        // our own — matters for a fetch nobody awaits: a rejection handler on the original
        // promise would mark it handled, and its failure would never reach `unhandledrejection`.
        return promise.then(
          (res) => {
            try {
              linkToRequest(res, s.ctx);
              let requestId: string | undefined;
              try {
                for (const h of REQUEST_ID_HEADERS) requestId ??= res.headers.get(h) ?? undefined;
              } catch {
                /* opaque response */
              }
              record(m, start, res.status, s, requestId);
            } catch {
              client.health.sdkError();
            }
            return res;
          },
          (err: unknown) => {
            try {
              const cancelled = (err as { name?: string } | null)?.name === 'AbortError';
              // A cancellation is the application's own decision, and its reason is one object
              // for every request that shared the signal: not the failure of this request.
              if (!cancelled) linkToRequest(err, s.ctx);
              record(m, start, 0, s, undefined, cancelled ? 'cancelled' : 'error');
            } catch {
              client.health.sdkError();
            }
            throw err;
          },
        );
      }
      return promise;
    } as typeof fetch & { [WRAPPED]?: boolean };
    wrapped[WRAPPED] = true;
    win.fetch = wrapped;
    undo.push(() => {
      if (win.fetch === wrapped) win.fetch = originalFetch;
    });
  }

  /* -------------------------------------------------------------------- XHR */
  const XHR = win.XMLHttpRequest as (typeof XMLHttpRequest & { prototype: XMLHttpRequest }) | undefined;
  if (opts.xhr !== false && typeof XHR === 'function' && !(XHR.prototype.send as { [WRAPPED]?: boolean })[WRAPPED]) {
    const proto = XHR.prototype;
    const originalOpen = proto.open;
    const originalSend = proto.send;
    const metas = new WeakMap<XMLHttpRequest, RequestMeta>();

    const open = function (this: XMLHttpRequest, method: string, url: string | URL, ...rest: unknown[]): void {
      try {
        metas.set(this, { method: String(method).toUpperCase(), url: absolute(String(url)) });
      } catch {
        /* ignore */
      }
      return (originalOpen as (...a: unknown[]) => void).call(this, method, url, ...rest);
    };
    const send = function (this: XMLHttpRequest, body?: Document | XMLHttpRequestBodyInit | null): void {
      const meta = metas.get(this);
      // fetchDepth > 0 → this XHR is the implementation detail of an instrumented fetch call.
      if (meta && fetchDepth === 0 && !ignored(meta.url)) {
        try {
          const start = client.clock.monotonic();
          const span: RequestSpan = { ctx: generateTraceContext(client.ids), propagated: false };
          const header = client.traceHeaders(meta.url, span.ctx, origin).traceparent;
          if (header) {
            this.setRequestHeader('traceparent', header);
            span.propagated = true;
          }
          // An XHR opened again is a new request: the object always names its latest one.
          linkToRequest(this, span.ctx, true);
          let failure: 'error' | 'cancelled' | 'timeout' | undefined;
          this.addEventListener('error', () => (failure = 'error'));
          this.addEventListener('abort', () => (failure = 'cancelled'));
          this.addEventListener('timeout', () => (failure = 'timeout'));
          this.addEventListener('loadend', () => {
            let requestId: string | undefined;
            try {
              // Reading a non-exposed header logs a console error; check the exposed list first.
              const all = this.getAllResponseHeaders().toLowerCase();
              for (const h of REQUEST_ID_HEADERS) {
                if (!requestId && all.includes(`${h}:`)) requestId = this.getResponseHeader(h) ?? undefined;
              }
            } catch {
              /* ignore */
            }
            record(meta, start, this.status || 0, span, requestId, failure ?? (this.status === 0 ? 'error' : undefined));
          });
        } catch {
          client.health.sdkError();
        }
      }
      return originalSend.call(this, body);
    };
    (send as { [WRAPPED]?: boolean })[WRAPPED] = true;
    proto.open = open as typeof proto.open;
    proto.send = send;
    undo.push(() => {
      if (proto.send === send) proto.send = originalSend;
      if (proto.open === (open as typeof proto.open)) proto.open = originalOpen;
    });
  }

  return () => {
    for (const u of undo) u();
  };
}

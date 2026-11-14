import {
  getClient,
  parseTraceparent,
  formatTraceparent,
  type EventInput,
  type SpanKind,
  type SpanLink,
  type SpanStatus,
} from '@getargus/core';
import { getContext, runWithContext, type ArgusContext } from './context';
import { routeOf } from './route';

export type HeadersLike =
  | { get(name: string): string | null }
  | Record<string, string | string[] | undefined>
  | undefined
  | null;

export function getHeader(headers: HeadersLike, name: string): string | undefined {
  if (!headers) return undefined;
  try {
    if (typeof (headers as { get?: unknown }).get === 'function') {
      return (headers as { get(n: string): string | null }).get(name) ?? undefined;
    }
    const rec = headers as Record<string, string | string[] | undefined>;
    const v = rec[name] ?? rec[name.toLowerCase()];
    return Array.isArray(v) ? v[0] : v;
  } catch {
    return undefined;
  }
}

/** W3C context from incoming headers. The incoming sampled flag is not trusted for any decision. */
export function extractTraceContext(headers: HeadersLike): { trace_id: string; span_id: string } | undefined {
  const ctx = parseTraceparent(getHeader(headers, 'traceparent'));
  return ctx ? { trace_id: ctx.trace_id, span_id: ctx.span_id } : undefined;
}

/** `traceparent` for the current context (outgoing first-party calls, job metadata). */
export function getTraceparent(): string | undefined {
  const ctx = getContext();
  return ctx?.trace_id && ctx.span_id ? formatTraceparent({ trace_id: ctx.trace_id, span_id: ctx.span_id }) : undefined;
}

export interface SpanOptions {
  kind?: SpanKind;
  /** Explicit remote parent (`traceparent` header value or job metadata). Wins over the ambient context. */
  traceparent?: string | null | undefined;
  /** Start a new trace even when an ambient context exists. */
  root?: boolean;
  attributes?: Record<string, unknown>;
  links?: SpanLink[];
}

export interface SpanHandle {
  readonly name: string;
  readonly trace_id: string;
  readonly span_id: string;
  readonly parent_span_id: string | undefined;
  /** Header value that makes this span the parent of downstream work. */
  readonly traceparent: string;
  /** Context to pass to `runWithContext` so events inside the span are correlated. */
  readonly context: ArgusContext;
  setStatus(status: SpanStatus): void;
  setAttributes(attrs: Record<string, unknown>): void;
  /** Emits the `kind: "span"` event. Idempotent. */
  end(status?: SpanStatus): void;
}

const NOOP_ID = { trace: '0'.repeat(32), span: '0'.repeat(16) };

export function startSpan(name: string, opts: SpanOptions = {}): SpanHandle {
  const client = getClient();
  const ambient = opts.root ? undefined : getContext();
  const remote = parseTraceparent(opts.traceparent ?? undefined);
  const traceId = remote?.trace_id ?? ambient?.trace_id ?? client?.ids.traceId() ?? NOOP_ID.trace;
  const parentSpanId = remote?.span_id ?? (ambient?.trace_id ? ambient.span_id : undefined);
  const spanId = client?.ids.spanId() ?? NOOP_ID.span;
  const startWall = client?.clock.now() ?? Date.now();
  const startMono = client?.clock.monotonic() ?? 0;
  let status: SpanStatus = 'unset';
  let attributes = opts.attributes;
  let ended = false;
  const context: ArgusContext = { trace_id: traceId, span_id: spanId };
  if (parentSpanId) context.parent_span_id = parentSpanId;
  return {
    name,
    trace_id: traceId,
    span_id: spanId,
    parent_span_id: parentSpanId,
    traceparent: formatTraceparent({ trace_id: traceId, span_id: spanId }),
    context,
    setStatus(s) {
      status = s;
    },
    setAttributes(attrs) {
      attributes = { ...attributes, ...attrs };
    },
    end(final) {
      if (ended || !client) return;
      ended = true;
      if (final) status = final;
      try {
        const input: EventInput = {
          kind: 'span',
          name,
          level: 'info',
          trace_id: traceId,
          span_id: spanId,
          duration_ms: client.clock.monotonic() - startMono,
          occurredAtMs: startWall,
          span: { kind: opts.kind ?? 'internal', start: new Date(startWall).toISOString(), status },
        };
        if (parentSpanId) input.parent_span_id = parentSpanId;
        if (status !== 'unset') input.outcome = status === 'error' ? 'error' : 'ok';
        if (opts.links?.length) input.span!.links = opts.links;
        if (attributes) input.attributes = attributes;
        client.emit(input);
      } catch {
        client.health.sdkError();
      }
    },
  };
}

function isThenable(v: unknown): v is PromiseLike<unknown> {
  return !!v && typeof (v as { then?: unknown }).then === 'function';
}

/**
 * Runs `fn` inside a new span + context. The span ends when `fn` returns or its promise
 * settles; a throw/rejection marks it `error` and is re-thrown unchanged.
 */
export function withSpan<T>(name: string, opts: SpanOptions, fn: (span: SpanHandle) => T): T {
  const span = startSpan(name, opts);
  return runWithContext(span.context, () => {
    let result: T;
    try {
      result = fn(span);
    } catch (e) {
      span.end('error');
      throw e;
    }
    if (isThenable(result)) {
      return (result as PromiseLike<unknown>).then(
        (v) => {
          span.end(undefined);
          return v;
        },
        (e) => {
          span.end('error');
          throw e;
        },
      ) as T;
    }
    span.end(undefined);
    return result;
  });
}

/**
 * `attributes.route` of a request span: the server keys route latency by it (docs/adr/0013), so it
 * must be a low-cardinality template. The app's template when given (ids it left in are still
 * replaced, the query cut), else the normalised path: ids → `:id`, opaque tokens → `:token` (`routeOf`:
 * an unmatched URL is text the client chose and may carry a token). A throwing `route` option falls back.
 */
function requestRoute(custom: (() => string | undefined) | undefined, path: string): string {
  let r: string | undefined;
  try {
    r = custom?.();
  } catch {
    r = undefined;
  }
  return routeOf(typeof r === 'string' && r !== '' ? r.slice(0, 200) : path);
}

const METHODS = ['GET', 'HEAD', 'POST', 'PUT', 'DELETE', 'CONNECT', 'OPTIONS', 'TRACE', 'PATCH'];

/** The request's method, or `OTHER`: a fetch `Request` accepts any token the client sends. */
function requestMethod(method: string | undefined): string {
  const m = (method ?? 'GET').toUpperCase();
  return METHODS.includes(m) ? m : 'OTHER';
}

interface IncomingLike {
  method?: string;
  url?: string;
  headers: Record<string, string | string[] | undefined>;
}
interface ServerResponseLike {
  statusCode: number;
  once(event: 'finish' | 'close', cb: () => void): unknown;
}

/**
 * Wraps a Node `http` request listener: one `server` span per request (continuing an incoming
 * `traceparent`), request context for everything inside, `x-request-id` as `request_id`.
 * `attributes.route` is the normalised path (ids → `:id`, no query); pass `route` for a template
 * (`/listings/:id`).
 */
export function wrapHttpHandler<Req extends IncomingLike, Res extends ServerResponseLike, R>(
  handler: (req: Req, res: Res) => R,
  opts: { route?: (req: Req) => string | undefined } = {},
): (req: Req, res: Res) => R {
  return (req, res) => {
    let span: SpanHandle;
    let ctx: ArgusContext;
    try {
      const method = requestMethod(req.method);
      const route = requestRoute(opts.route && (() => opts.route!(req)), req.url ?? '/');
      span = startSpan(`${method} ${route}`, {
        kind: 'server',
        root: true,
        traceparent: getHeader(req.headers, 'traceparent'),
        attributes: { method, route },
      });
      ctx = { ...span.context };
      const requestId = getHeader(req.headers, 'x-request-id');
      if (requestId) ctx.request_id = requestId.slice(0, 128);
      let done = false;
      const finish = (): void => {
        if (done) return;
        done = true;
        span.setAttributes({ status_code: res.statusCode });
        span.end(res.statusCode >= 500 ? 'error' : 'ok');
      };
      res.once('finish', finish);
      res.once('close', finish);
    } catch {
      return handler(req, res); // telemetry must never fail the request
    }
    return runWithContext(ctx, () => handler(req, res));
  };
}

interface FetchRequestLike {
  method?: string;
  url: string;
  headers: HeadersLike;
}

/**
 * Wraps a fetch-style handler `(request, ...rest) => Response` (Next.js route handlers, tRPC's
 * fetch adapter, Hono, …): one `server` span per request continuing an incoming `traceparent`,
 * and a request context for everything inside. Spans started inside (one per tRPC procedure of
 * an HTTP batch, for example) become children of this request span. `attributes.route` is the
 * normalised path, or the `route` you pass (a Next.js template such as `/api/listings/[id]`).
 */
export function wrapFetchHandler<Req extends FetchRequestLike, Rest extends unknown[], R>(
  handler: (req: Req, ...rest: Rest) => R,
  opts: { route?: string | ((req: Req) => string | undefined) } = {},
): (req: Req, ...rest: Rest) => R {
  return (req, ...rest) => {
    let span: SpanHandle;
    let ctx: ArgusContext;
    try {
      const method = requestMethod(req.method);
      let path = '/';
      try {
        path = new URL(req.url, 'http://localhost').pathname;
      } catch {
        /* keep "/" */
      }
      const custom = opts.route;
      const route = requestRoute(custom === undefined ? undefined : () => (typeof custom === 'function' ? custom(req) : custom), path);
      span = startSpan(`${method} ${route}`, { kind: 'server', root: true, traceparent: getHeader(req.headers, 'traceparent'), attributes: { method, route } });
      ctx = { ...span.context };
      const requestId = getHeader(req.headers, 'x-request-id');
      if (requestId) ctx.request_id = requestId.slice(0, 128);
    } catch {
      return handler(req, ...rest); // telemetry must never fail the request
    }
    const finish = (res: unknown): void => {
      const status = (res as { status?: unknown } | null)?.status;
      if (typeof status === 'number') {
        span.setAttributes({ status_code: status });
        span.end(status >= 500 ? 'error' : 'ok');
      } else {
        span.end(undefined);
      }
    };
    return runWithContext(ctx, () => {
      let result: R;
      try {
        result = handler(req, ...rest);
      } catch (e) {
        span.end('error');
        throw e;
      }
      if (isThenable(result)) {
        return (result as PromiseLike<unknown>).then(
          (v) => {
            finish(v);
            return v;
          },
          (e) => {
            span.end('error');
            throw e;
          },
        ) as R;
      }
      finish(result);
      return result;
    });
  };
}

/**
 * Which request did this error come from? (docs/adr/0011, addendum 1)
 *
 * The causal graph joins an error to a request only when the error event carries the request's
 * own `trace_id` + `span_id`. This module is where an SDK gets that proof from — and the only
 * thing it accepts as proof is OBJECT IDENTITY:
 *
 *  - the error object a failed `fetch` rejected with is created by the runtime for that one call;
 *  - a `Response` / `XMLHttpRequest` object belongs to one request. An error that references it
 *    (`cause`, `response`, `request`, tRPC's `meta.response`), or that the application ties to it
 *    with `linkErrorToResponse`, names its request.
 *
 * Nothing here looks at time, order, URLs or messages: "an error was thrown right after a
 * request failed" stays what it is, a correlation the server labels as such (`preceded`).
 *
 * The association lives in a WeakMap, not in a property on the object: it works on frozen and
 * cross-library objects, cannot be seen or copied by application code (a spread or
 * `structuredClone` of an error must not carry a request's identity to another error), is shared
 * between bundles through the global registry like capture marks, and ends with the object.
 */
import type { TraceContext } from './trace';
import { globalSingleton } from './util';
import { LIMITS } from './wire';

/** The client request span: the `trace_id` + `span_id` of its `network` event. */
export interface RequestIdentity {
  trace_id: string;
  span_id: string;
  /** The span the request was made in: the reported error keeps its place in the trace. */
  parent_span_id?: string;
  // The call of a multi-call request (tRPC batch) the error is about (ADR 0025).
  call?: string;
}

/** `null`: the object was seen for two different requests, so it identifies neither. */
const registry = (): WeakMap<object, RequestIdentity | null> =>
  globalSingleton('requestLinks', () => new WeakMap<object, RequestIdentity | null>());

function isObject(v: unknown): v is object {
  return (typeof v === 'object' && v !== null) || typeof v === 'function';
}

/**
 * Collector side: `carrier` (a rejection, a `Response`, an XHR) belongs to `request`.
 *
 * One object claimed by two requests proves nothing about either — an `AbortSignal`'s reason is
 * the rejection of every fetch that used the signal, a test double may hand out one `Response`
 * twice — so the second claim withdraws the first for good. `replace` is for a carrier that is
 * reused by design and always means its latest request (an XHR opened again).
 */
export function linkToRequest(carrier: unknown, request: TraceContext | RequestIdentity, replace = false): void {
  if (!isObject(carrier)) return;
  const map = registry();
  const known = map.get(carrier);
  const same = known !== undefined && known !== null && known.trace_id === request.trace_id && known.span_id === request.span_id;
  if (known === undefined || replace) {
    const id: RequestIdentity = { trace_id: request.trace_id, span_id: request.span_id };
    const parent = (request as RequestIdentity).parent_span_id;
    if (parent) id.parent_span_id = parent;
    map.set(carrier, id);
  }
  else if (!same) map.set(carrier, null);
}

function direct(v: unknown): RequestIdentity | undefined {
  return isObject(v) ? (registry().get(v) ?? undefined) : undefined;
}

/** True for a `Response` / XHR of an instrumented request — not for an error linked to one. */
export function isRequestCarrier(v: unknown): boolean {
  return direct(v) !== undefined && !(v instanceof Error);
}

function read(obj: object, key: string): unknown {
  try {
    return (obj as Record<string, unknown>)[key];
  } catch {
    return undefined; // hostile getter
  }
}

/**
 * The request an object names, by reference: itself, or the response / request object it holds.
 * `response`: fetch wrappers (ky, ofetch, hand-written `HttpError`s). `request`: axios keeps the
 * XHR there. `meta.response`: tRPC's `TRPCClientError` — one batch response fails several
 * procedures, and each of their errors holds that same response.
 */
function named(obj: object): RequestIdentity | undefined {
  const own = direct(obj);
  if (own) return own;
  for (const key of ['response', 'request'] as const) {
    const held = direct(read(obj, key));
    if (held) return held;
  }
  const meta = read(obj, 'meta');
  const id = isObject(meta) ? direct(read(meta, 'response')) : undefined;
  // One batch response, several calls: the error shape names this one (`data.path`).
  const call = id && read(read(obj, 'data') as object, 'path');
  return typeof call == 'string' && /^[\w$.-]{1,200}$/.test(call) ? { ...id!, call } : id;
}

/**
 * The request a throwable came from, or `undefined` when nothing proves one. `hint` is what the
 * application passed as `{ response }`. The throwable itself is asked first, then its cause
 * chain: a wrapper thrown for one request around the failure of another is about its own.
 */
export function requestOf(thrown: unknown, hint?: unknown): RequestIdentity | undefined {
  if (isObject(hint)) {
    const hinted = named(hint);
    if (hinted) return hinted;
  }
  const seen = new Set<object>();
  let current = thrown;
  while (isObject(current) && seen.size < LIMITS.MAX_CAUSE_CHAIN && !seen.has(current)) {
    seen.add(current);
    const found = named(current);
    if (found) return found;
    current = read(current, 'cause');
  }
  return undefined;
}

/**
 * Explicit form for code that turns a response into its own error:
 *
 *   const res = await fetch('/api/pay', …);
 *   if (!res.ok) {
 *     const err = new PaymentError(res.status);
 *     linkErrorToResponse(err, res);
 *     throw err;
 *   }
 *
 * (`new PaymentError(…, { cause: res })` and `captureException(err, { response: res })` say the
 * same without this call.) `response` is the `Response` (or XHR) of an instrumented request, or
 * anything that names one (an axios / tRPC error). Returns false — and links nothing — when it
 * does not: an error is never attached to "the last request".
 */
export function linkErrorToResponse(error: unknown, response: unknown): boolean {
  if (!isObject(error) || !isObject(response)) return false;
  const request = named(response);
  if (!request) return false;
  linkToRequest(error, request, true);
  return true;
}

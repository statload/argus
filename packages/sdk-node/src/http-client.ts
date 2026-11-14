/**
 * Outgoing HTTP integration (`@getargus/node/http`): the global `fetch` (undici) and
 * `http.request` / `https.request` (and everything built on them: axios, got, node-fetch).
 *
 *   import { instrumentHttp } from '@getargus/node/http';
 *   instrumentHttp();
 *
 * One `network` event (`http.client`, the same event the browser and mobile SDKs send) per
 * request, a child of the request / job span it was made in. Sent: method, host, the normalised
 * route (ids → `:id`, opaque tokens → `:token`, see `routeOf`), status, duration to the response headers, an error class. Never sent:
 * the query string, headers, bodies. `traceparent` is added only for `tracePropagationTargets`;
 * a request to any other host says `trace_propagated: false`.
 *
 * Requests to the Argus ingest endpoint are never recorded.
 */
import http from 'node:http';
import https from 'node:https';
import { syncBuiltinESMExports } from 'node:module';
import { getClient, linkToRequest, normalizePath, type Outcome, type Unsubscribe } from '@getargus/core';
import { beginCall, endCall, errnoOf, patched, sdkOff, transportClass, type CallEnd, type CallStart, type DependencyOptions } from './dependency';
import { fingerprintOf } from './sql-normalize';

export interface HttpOptions extends DependencyOptions {
  /** Default 1000 ms (to the response headers). */
  slowMs?: number;
  /** Requests whose URL starts with a string / matches a pattern are not recorded. */
  ignoreUrls?: (string | RegExp)[];
  /**
   * The host as it is reported. Default: the request's host (with its port). Return something
   * coarser when host names carry customer identifiers (`acme.example-shop.com`).
   */
  host?: (host: string) => string;
  /**
   * The route as it is reported. Default: the normalised path (`routeOf`). Given the request's
   * URL and the default route; return `undefined` for the default. For paths whose segments
   * carry what the default rule cannot recognise (`/v1/tenants/acme-shop/orders` →
   * `/v1/tenants/:tenant/orders`).
   */
  route?: (url: URL, route: string) => string | undefined;
  /** Patch the global `fetch`. Default true. */
  fetch?: boolean;
  /** Patch `http.request` / `https.request` (and `.get`). Default true. */
  httpModule?: boolean;
}

const DEFAULT_SLOW_MS = 1000;

const RE_TOKEN_ALPHABET = /^[A-Za-z0-9_\-.:~=+%]+$/;

function charClass(c: number): number {
  if (c >= 97 && c <= 122) return 0; // a-z
  if (c >= 65 && c <= 90) return 1; // A-Z
  if (c >= 48 && c <= 57) return 2; // 0-9
  return 3;
}

/**
 * An opaque token as a path segment: a push endpoint's registration token
 * (`/fcm/send/<token>`), a signed download key, an API key in the path. The rule: at least 16
 * characters of the base64url / token alphabet, and one of
 *  - the character class (lower, upper, digit, other) changes between at least 35 % of
 *    neighbouring characters — random base64url changes at about 64 %, while words,
 *    `kebab-case`, `snake_case` and `camelCase` names change at 5–27 %
 *    (`create-subscription-with-payment-method` 20 %, `getAllUsersByOrg` 27 %);
 *  - letters with at least three separate runs of digits (`k3j9x2…`: random base36 / base32);
 *    names hold at most two (`IMG_20241114_123456.jpg`, `my-project-123`);
 *  - 48 characters or longer with a digit (no route name is that long).
 * Measured in http-route tests on random tokens and real-looking API paths: a false positive
 * costs a coarser route, a false negative sends the token.
 */
export function isOpaqueSegment(seg: string): boolean {
  const n = seg.length;
  if (n < 16 || !RE_TOKEN_ALPHABET.test(seg)) return false;
  if (n >= 48 && /\d/.test(seg)) return true;
  let changes = 0;
  let digitRuns = 0;
  let letters = false;
  let prev = -1;
  for (let i = 0; i < n; i++) {
    const c = charClass(seg.charCodeAt(i));
    if (c === 2 && prev !== 2) digitRuns++;
    if (c < 2) letters = true;
    if (prev >= 0 && c !== prev) changes++;
    prev = c;
  }
  return changes >= 0.35 * (n - 1) || (letters && digitRuns >= 3);
}

/** The reported route of a path: `normalizePath` (ids → `:id`), then opaque tokens → `:token`. */
export function routeOf(pathname: string): string {
  return normalizePath(pathname)
    .split('/')
    .map((seg) => (isOpaqueSegment(seg) ? ':token' : seg))
    .join('/');
}
const PATCHED = Symbol.for('argus.http.patched');
const RETRY_HEADERS = ['x-retry-count', 'x-stainless-retry-count'];
const RE_METHOD = /^[A-Z]{1,12}$/;

interface Target {
  method: string;
  url: URL;
}

function ignored(url: URL, options: HttpOptions): boolean {
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return true;
  const href = url.href;
  const ingest = getClient()?.ingestUrl;
  if (ingest && href.startsWith(ingest)) return true;
  for (const i of options.ignoreUrls ?? []) {
    if (typeof i === 'string' ? href.startsWith(i) : i.test(href)) return true;
  }
  return false;
}

function retryCount(read: (name: string) => unknown): number | undefined {
  for (const name of RETRY_HEADERS) {
    const v = read(name);
    if ((typeof v === 'string' || typeof v === 'number') && /^\d{1,3}$/.test(String(v))) return Number(v);
  }
  return undefined;
}

interface Result {
  status?: number;
  error?: unknown;
  /** The caller gave up (abort, destroy): not a failure of the dependency. */
  cancelled?: boolean;
  timedOut?: boolean;
}

function finish(start: CallStart, target: Target, propagated: boolean, retries: number | undefined, options: HttpOptions, result: Result): void {
  const method = RE_METHOD.test(target.method) ? target.method : 'OTHER';
  let host = target.url.host.toLowerCase();
  try {
    if (options.host) host = String(options.host(host)).slice(0, 200);
  } catch {
    host = '[unknown]';
  }
  let route = routeOf(target.url.pathname);
  if (options.route) {
    try {
      const r = options.route(target.url, route);
      if (typeof r === 'string') route = r.slice(0, 200);
    } catch {
      route = '[unknown]';
    }
  }
  const fingerprint = fingerprintOf(['http', method, host, route]);
  const attributes: Record<string, unknown> = { method, host, route, status_code: result.status ?? 0, 'http.fingerprint': fingerprint };
  if (!propagated) attributes.trace_propagated = false;
  if (retries !== undefined) attributes.retry_count = retries;
  let failed = false;
  let outcome: Outcome | undefined;
  let errorCode: string | undefined;
  if (result.cancelled) {
    outcome = 'cancelled';
  } else if (result.error !== undefined || result.timedOut) {
    failed = true;
    errorCode = errnoOf(result.error);
    const name = (result.error as { name?: unknown } | null | undefined)?.name;
    const timeout = result.timedOut || name === 'TimeoutError' || transportClass(errorCode) === 'timeout';
    outcome = timeout ? 'timeout' : 'error';
    attributes['error.type'] = timeout ? 'timeout' : transportClass(errorCode) === 'connection' ? 'connection' : 'error';
  } else if (result.status !== undefined && result.status >= 500) {
    failed = true;
    outcome = 'error';
    errorCode = String(result.status);
    attributes['error.type'] = 'http_5xx';
  } else if (result.status !== undefined && result.status >= 400) {
    // A 4xx is an answer, not a failure of the dependency — and not `ok` either: no outcome.
    attributes['error.type'] = 'http_4xx';
  } else {
    outcome = 'ok';
  }
  const end: CallEnd = { system: 'http', eventKind: 'network', name: 'http.client', fingerprint, attributes, failed, errorCode };
  if (outcome) end.outcome = outcome;
  endCall(start, end, options, DEFAULT_SLOW_MS);
}

function isAbort(err: unknown): boolean {
  const name = (err as { name?: unknown } | null | undefined)?.name;
  const code = (err as { code?: unknown } | null | undefined)?.code;
  return name === 'AbortError' || code === 'ABORT_ERR';
}

/* ------------------------------------------------------------------------------------ fetch */

type FetchFn = typeof globalThis.fetch;

function wrapFetch(original: FetchFn, options: HttpOptions): FetchFn {
  const wrapped = function (this: unknown, input: Parameters<FetchFn>[0], init?: Parameters<FetchFn>[1]): Promise<Response> {
    let start: CallStart | undefined;
    let target: Target | undefined;
    let propagated = false;
    let retries: number | undefined;
    let args: [Parameters<FetchFn>[0], Parameters<FetchFn>[1]] = [input, init];
    try {
      const isRequest = typeof Request !== 'undefined' && input instanceof Request;
      const url = new URL(isRequest ? input.url : String(input));
      start = ignored(url, options) ? undefined : beginCall();
      if (start) {
        target = { method: String(init?.method ?? (isRequest ? input.method : 'GET')).toUpperCase(), url };
        const headers = new Headers(init?.headers ?? (isRequest ? input.headers : undefined));
        retries = retryCount((name) => headers.get(name));
        const header = start.client.traceHeaders(url.href, { trace_id: start.traceId, span_id: start.spanId }).traceparent;
        // An application-provided traceparent wins: the request then travels under its ids.
        if (header && !headers.has('traceparent')) {
          headers.set('traceparent', header);
          args = [input, { ...init, headers }];
          propagated = true;
        }
      }
    } catch {
      start = undefined; // an unparsable URL: fetch itself reports it
    }
    const out = original.apply(this, args as Parameters<FetchFn>);
    if (!start || !target) return out;
    const s = start;
    const t = target;
    // A new promise that settles exactly as the original (see pg.ts).
    return out.then(
      (res) => {
        try {
          linkToRequest(res, s.link);
          finish(s, t, propagated, retries, options, { status: res.status });
        } catch {
          s.client.health.sdkError();
        }
        return res;
      },
      (err: unknown) => {
        try {
          if (isAbort(err)) finish(s, t, propagated, retries, options, { cancelled: true });
          else {
            linkToRequest(err, s.link);
            finish(s, t, propagated, retries, options, { error: err ?? new Error('fetch failed') });
          }
        } catch {
          s.client.health.sdkError();
        }
        throw err;
      },
    );
  } as FetchFn;
  (wrapped as { [PATCHED]?: boolean })[PATCHED] = true;
  return wrapped;
}

/* ----------------------------------------------------------------------------- http / https */

/* eslint-disable @typescript-eslint/no-explicit-any -- node's own overloads */
type AnyFn = (...args: any[]) => any;

interface RequestOptionsLike {
  protocol?: string | null;
  host?: string | null;
  hostname?: string | null;
  port?: string | number | null;
  path?: string | null;
  method?: string;
  headers?: Record<string, unknown> | unknown[];
}

/** The URL a `request(url?, options?, cb?)` call is for, without making it. */
function targetOf(args: unknown[], defaultProtocol: string): Target | undefined {
  let url: URL | undefined;
  let opts: RequestOptionsLike | undefined;
  for (const a of args.slice(0, 2)) {
    if (typeof a === 'string') url = new URL(a);
    else if (a instanceof URL) url = a;
    else if (a && typeof a === 'object') opts = a as RequestOptionsLike;
  }
  if (!url) {
    if (!opts) return undefined;
    const protocol = opts.protocol ?? defaultProtocol;
    const host = String(opts.hostname ?? opts.host ?? 'localhost');
    const bare = host.includes(':') && !host.startsWith('[') && opts.hostname ? `[${host}]` : host;
    const port = opts.port && !/:\d+$/.test(bare) ? `:${opts.port}` : '';
    url = new URL(`${protocol}//${bare}${port}${opts.path ?? '/'}`);
  }
  return { method: String(opts?.method ?? 'GET').toUpperCase(), url };
}

function headerOf(headers: RequestOptionsLike['headers'], name: string): unknown {
  if (!headers) return undefined;
  if (Array.isArray(headers)) {
    for (let i = 0; i + 1 < headers.length; i += 2) if (String(headers[i]).toLowerCase() === name) return headers[i + 1];
    return undefined;
  }
  for (const k of Object.keys(headers)) if (k.toLowerCase() === name) return headers[k];
  return undefined;
}

/** The same arguments with one more header, without touching the caller's objects. */
function withHeader(args: unknown[], name: string, value: string): unknown[] {
  const out = [...args];
  const at = out.findIndex((a, i) => i < 2 && a && typeof a === 'object' && !(a instanceof URL));
  if (at === -1) {
    // request(url[, cb]) → request(url, { headers }[, cb])
    out.splice(1, 0, { headers: { [name]: value } });
    return out;
  }
  const opts = out[at] as RequestOptionsLike;
  const headers = Array.isArray(opts.headers) ? [...opts.headers, name, value] : { ...opts.headers, [name]: value };
  out[at] = { ...opts, headers };
  return out;
}

function wrapRequest(original: AnyFn, defaultProtocol: string, options: HttpOptions): AnyFn {
  const wrapped = function (this: unknown, ...args: any[]): unknown {
    let start: CallStart | undefined;
    let target: Target | undefined;
    let propagated = false;
    let retries: number | undefined;
    let callArgs: unknown[] = args;
    try {
      target = targetOf(args, defaultProtocol);
      start = !target || ignored(target.url, options) ? undefined : beginCall();
      if (start && target) {
        const opts = args.slice(0, 2).find((a) => a && typeof a === 'object' && !(a instanceof URL)) as RequestOptionsLike | undefined;
        retries = retryCount((name) => headerOf(opts?.headers, name));
        const header = start.client.traceHeaders(target.url.href, { trace_id: start.traceId, span_id: start.spanId }).traceparent;
        if (header && headerOf(opts?.headers, 'traceparent') === undefined) {
          // In the arguments, not `req.setHeader`: `http.get` has ended the request by the time it returns.
          callArgs = withHeader(args, 'traceparent', header);
          propagated = true;
        }
      }
    } catch {
      start = undefined;
    }
    const req = original.apply(this, callArgs);
    if (!start || !target || !req || typeof req.emit !== 'function') return req;
    const s = start;
    const t = target;
    let done = false;
    let timedOut = false;
    const settle = (result: Result): void => {
      if (done) return;
      done = true;
      try {
        if (result.error !== undefined && !result.cancelled) linkToRequest(result.error, s.link);
        finish(s, t, propagated, retries, options, result);
      } catch {
        s.client.health.sdkError();
      }
    };
    // Observed through `emit`, not listeners: an `error` listener of ours would turn a request
    // error nobody handles (which must crash the process) into one that is silently handled.
    const emit = req.emit as AnyFn;
    req.emit = function (this: unknown, event: string, ...rest: unknown[]) {
      try {
        if (event === 'response') settle({ status: (rest[0] as { statusCode?: number } | undefined)?.statusCode ?? 0 });
        else if (event === 'timeout') timedOut = true;
        else if (event === 'error') {
          // After `timeout` the application destroys the request: that error is the timeout.
          if (timedOut) settle({ error: rest[0], timedOut: true });
          else if (isAbort(rest[0])) settle({ cancelled: true });
          else settle({ error: rest[0] ?? new Error('request failed') });
        } else if (event === 'close') settle(timedOut ? { timedOut: true } : { cancelled: true });
      } catch {
        /* never in the way of the request's own events */
      }
      return emit.apply(this, [event, ...rest]);
    };
    return req;
  };
  (wrapped as { [PATCHED]?: boolean })[PATCHED] = true;
  return wrapped;
}

/**
 * Starts recording outgoing HTTP. Idempotent; returns a function that removes the patches.
 * Call it before the modules that capture `fetch` / `http.request` into their own variables load.
 */
export function instrumentHttp(options: HttpOptions = {}): Unsubscribe {
  const undo: Unsubscribe[] = [];
  // `init` ran and the SDK is off: nothing would be recorded, so nothing is patched.
  if (sdkOff()) return () => {};
  try {
    const g = globalThis as { fetch?: FetchFn & { [PATCHED]?: boolean } };
    if (options.fetch !== false && typeof g.fetch === 'function' && !g.fetch[PATCHED]) {
      const original = g.fetch;
      g.fetch = wrapFetch(original, options);
      undo.push(() => {
        g.fetch = original;
      });
    }
    if (options.httpModule !== false) {
      for (const [mod, protocol] of [
        [http, 'http:'],
        [https, 'https:'],
      ] as const) {
        for (const method of ['request', 'get'] as const) {
          const original = mod[method] as AnyFn & { [PATCHED]?: boolean };
          if (typeof original !== 'function' || original[PATCHED]) continue;
          (mod as unknown as Record<string, AnyFn>)[method] = wrapRequest(original, protocol, options);
          undo.push(() => {
            (mod as unknown as Record<string, AnyFn>)[method] = original;
          });
        }
      }
      // `import { request } from 'node:http'` reads a snapshot of the exports.
      syncBuiltinESMExports();
      undo.push(() => syncBuiltinESMExports());
    }
  } catch {
    getClient()?.health.sdkError();
  }
  const remove = (): void => {
    for (const u of undo.splice(0)) u();
  };
  patched(remove);
  return remove;
}

export { flushDependencyStats } from './dependency';

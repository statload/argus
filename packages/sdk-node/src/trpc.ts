/**
 * tRPC server integration (`@getargus/node/trpc`). Structurally typed: no dependency on @trpc/server.
 *
 *   const argus = { classify, subject: (ctx) => ctx.userId };       // one options object for both
 *   const procedure = t.procedure.use(createTrpcMiddleware(argus));
 *   fetchRequestHandler({ …, onError: createTrpcOnError(argus) });
 *
 * The middleware gives every call its own span and context (an HTTP batch shares the request
 * trace; each procedure is a child span of the request span) and reports the call's error in it.
 * `onError` reports what never reached a procedure (unknown path, bad batch, a failing
 * `createContext`); for an error the middleware already reported it adds nothing. tRPC turns
 * procedure errors into responses, so they never reach process handlers or Next's `onRequestError`.
 *
 * The input, the output and the tRPC context are never recorded. `subject` reads one id out of
 * the context; nothing else of it is touched.
 *
 * Validation errors (a `BAD_REQUEST` whose cause is a ZodError, or any error with `issues`) are
 * sent with a value-free message (`Invalid input` and one `path: code` line per issue, see
 * validation-errors.ts) and grouped per procedure: one issue for `profile.update`'s invalid
 * input, whatever was submitted.
 *
 * What tRPC answers before any procedure runs quotes what the client sent: the path of an unknown
 * procedure (`No procedure found on path "…"`), a content type, a path that is not valid URL
 * encoding, a JSON parse error quoting the input. On the event (never on the error the app and
 * the client see) those messages become the same text for every request: one issue for an unknown
 * procedure per app (`TRPCError: unknown procedure`, fingerprint `['trpc', 'unknown_procedure']`)
 * whatever was asked, the requested path kept only as the bounded, normalised `requested_path`.
 *
 * Subscriptions (SSE or WebSocket) are not instrumented: no span, and no lifecycle is claimed. An
 * error tRPC reports for one through `onError` is captured like any other (docs/adr/0025).
 */
import { addMessageRewriter, captureException, causeChain, getCaptureId, getClient, type CaptureOptions } from '@getargus/core';
import { getContext, runWithContext, type ArgusContext } from './context';
import { routeOf } from './route';
import { startSpan } from './spans';
import { installValidationMessageRewriter, isValidationError } from './validation-errors';

export interface TrpcErrorLike {
  code?: string;
  message?: string;
  cause?: unknown;
}

export interface TrpcOnErrorArgs<Ctx = unknown> {
  error: TrpcErrorLike;
  type?: string; // 'query' | 'mutation' | 'subscription' | 'unknown'
  path?: string | undefined;
  /** Present in tRPC's callback; never read. */
  input?: unknown;
  /** Read only through `subject`; `undefined` when `createContext` failed. */
  ctx?: Ctx | undefined;
  req?: unknown;
}

/**
 * What a failed call is:
 *  - `error`: a fault of the server — reported unhandled, level `error`;
 *  - `expected`: an answer the application meant to give (validation, auth, a business rule) —
 *    reported handled, level `warning`, and the call's span is not marked failed;
 *  - `ignore`: not reported at all (the span still records the call and its code).
 */
export type TrpcErrorClass = 'error' | 'expected' | 'ignore';

/** The call a classification is asked about. */
export interface TrpcCall {
  path: string | undefined;
  type: string | undefined;
  /** tRPC error code, e.g. `FORBIDDEN`. */
  code: string | undefined;
}

/** Client-caused codes: `expected` unless `classify` says otherwise. Everything else is `error`. */
export const TRPC_EXPECTED_CODES: readonly string[] = [
  'PARSE_ERROR',
  'BAD_REQUEST',
  'UNAUTHORIZED',
  'PAYMENT_REQUIRED',
  'FORBIDDEN',
  'NOT_FOUND',
  'METHOD_NOT_SUPPORTED',
  'TIMEOUT',
  'CONFLICT',
  'PRECONDITION_FAILED',
  'PAYLOAD_TOO_LARGE',
  'UNSUPPORTED_MEDIA_TYPE',
  'UNPROCESSABLE_CONTENT',
  'TOO_MANY_REQUESTS',
  'CLIENT_CLOSED_REQUEST',
];

/** The default classification: by code. */
export function defaultTrpcClass(call: TrpcCall): TrpcErrorClass {
  return call.code !== undefined && TRPC_EXPECTED_CODES.includes(call.code) ? 'expected' : 'error';
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any -- the application's tRPC context type, inferred from `subject`
type AnyContext = any;

export interface TrpcOptions<Ctx = AnyContext> {
  /**
   * Classifies a failed call. Return `undefined` to keep the default (`defaultTrpcClass`: the
   * codes in `TRPC_EXPECTED_CODES` are `expected`, the rest `error`). Examples:
   *   classify: (err) => (err.cause instanceof DomainError ? 'expected' : undefined)
   *   classify: (_, call) => (call.code === 'UNAUTHORIZED' ? 'ignore' : undefined)
   * A throwing `classify` falls back to the default.
   */
  classify?: (error: TrpcErrorLike, call: TrpcCall) => TrpcErrorClass | undefined;
  /**
   * The user of a call, read from tRPC's context (`(ctx) => ctx.userId`): recorded as
   * `subject_id` on the call's span and on everything recorded inside it. Use a pseudonymous id,
   * never an e-mail address or a name.
   */
  subject?: (ctx: Ctx) => string | number | null | undefined;
  /**
   * Extra attributes per call (must not include input). Called when the call starts (no `error`:
   * the result goes on the span and on everything the call reports) and again when it fails,
   * with the error and its classification (the result goes on the error event and the span):
   *   attributes: ({ error }) => (error?.cause instanceof DomainError ? { reason: error.cause.reason } : undefined)
   */
  attributes?: (call: TrpcAttributesCall) => Record<string, unknown> | undefined;
  /**
   * At most this many `expected` events per tRPC code per minute in this process (for example
   * UNAUTHORIZED from expired tokens). Beyond it the call is still recorded on its span; the event
   * is not sent and is counted in the SDK health as `throttled` (occurrence counts of those issues
   * are then lower bounds). Default: no limit. `error` events are never limited; `classify`
   * returning `ignore` drops a code entirely.
   */
  expectedPerMinute?: number;
}

/** What `TrpcOptions.attributes` is asked about. */
export interface TrpcAttributesCall {
  path: string | undefined;
  type: string | undefined;
  /** Only when the call failed. */
  error?: TrpcErrorLike;
  /** Only when the call failed: what `classify` (or the default) made of it. */
  classification?: TrpcErrorClass;
}

/**
 * A procedure path as tRPC routers name them. Anything else is text the client chose (an unknown
 * path in the URL) and is not used as an event name or attribute.
 */
const PROCEDURE_PATH = /^[A-Za-z0-9_$-]+(?:\.[A-Za-z0-9_$-]+){0,15}$/;

function procedurePath(path: unknown): string | undefined {
  return typeof path === 'string' && path.length <= 200 && PROCEDURE_PATH.test(path) ? path : undefined;
}

/**
 * The path a client asked for that no procedure has, as the `requested_path` attribute: per `.`
 * segment ids → `:id` and opaque tokens → `:token` (`routeOf`: a path can carry a token), at most
 * 128 characters; the scrubber runs over it as over every attribute.
 */
function requestedPath(path: unknown): string | undefined {
  if (typeof path !== 'string' || path === '') return undefined;
  const p = path.slice(0, 1024).split('.').map(routeOf).join('.');
  return p.length > 128 ? `${p.slice(0, 127)}…` : p;
}

/** tRPC's message for a path no procedure has (11: `No procedure found on path "x"`, 10: `No "query"-procedure on path "x"`). */
const RE_NO_PROCEDURE = /^No (?:"\w+"-)?procedure (?:found )?on path "/;
/** The message (and so the title) of an unknown procedure's event. */
const UNKNOWN_PROCEDURE_MESSAGE = 'unknown procedure';
const STANDARD_METHODS = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'HEAD', 'OPTIONS'];

/** The message an event carries instead of the error's own, for errors whose message quotes the client. */
const replaced = new WeakMap<object, string>();
let rewriter: (() => void) | undefined;

function installRewriters(): void {
  rewriter ??= addMessageRewriter((error) => replaced.get(error));
  installValidationMessageRewriter();
}

function messageOf(error: unknown): string {
  try {
    const m = (error as { message?: unknown } | null)?.message;
    return typeof m === 'string' ? m : '';
  } catch {
    return '';
  }
}

/** A path tRPC's resolver found no procedure for (such an error reaches `onError` only). */
function isUnknownProcedure(error: TrpcErrorLike, type: string | undefined): boolean {
  return codeOf(error) === 'NOT_FOUND' && (type === 'unknown' || RE_NO_PROCEDURE.test(messageOf(error)));
}

/**
 * Gives the errors of a report whose message tRPC built from what the client sent the text the
 * event carries instead. Returns what is worth keeping of it as attributes.
 */
function replaceClientText(error: TrpcErrorLike, code: string | undefined, unknownProcedure: boolean): Record<string, unknown> | undefined {
  const message = messageOf(error);
  if (unknownProcedure) {
    replaced.set(error, UNKNOWN_PROCEDURE_MESSAGE);
  } else if (code === 'UNSUPPORTED_MEDIA_TYPE' && message.startsWith('Unsupported content-type "')) {
    replaced.set(error, 'Unsupported content-type');
    const type = /^Unsupported content-type "([\w!#$&^.+-]{1,64}\/[\w!#$&^.+-]{1,64})(?:;|$)/.exec(message)?.[1];
    return type ? { content_type: type.toLowerCase() } : undefined;
  } else if (code === 'BAD_REQUEST' && message.startsWith('Invalid URL-encoding in path "')) {
    replaced.set(error, 'Invalid URL-encoding in path');
  } else if (code === 'METHOD_NOT_SUPPORTED') {
    // The procedure exists (the path is a router's name); the method is the client's token.
    const method = /^Unsupported (\S{1,32}?)-request to \w{1,16} procedure at path "/.exec(message)?.[1];
    if (method && !STANDARD_METHODS.includes(method)) replaced.set(error, message.replace(`Unsupported ${method}-request`, 'Unsupported non-standard request'));
  } else if (code === 'BAD_REQUEST' || code === 'PARSE_ERROR') {
    // Input that is not JSON: V8 quotes a piece of it (`Unexpected token 'b', "bad" is not valid JSON`).
    // tRPC's wrapper copies the message and gets the replacement with it (normalizeException).
    for (const link of causeChain(error)) {
      if (link !== null && typeof link === 'object' && (link as { name?: unknown }).name === 'SyntaxError') replaced.set(link, 'Invalid JSON input');
    }
  }
  return undefined;
}

function classOf(error: TrpcErrorLike, call: TrpcCall, options: TrpcOptions): TrpcErrorClass {
  if (options.classify) {
    try {
      const c = options.classify(error, call);
      if (c === 'error' || c === 'expected' || c === 'ignore') return c;
    } catch {
      /* the default below */
    }
  }
  return defaultTrpcClass(call);
}

function codeOf(error: TrpcErrorLike | undefined): string | undefined {
  const code = error?.code;
  return typeof code === 'string' ? code.slice(0, 64) : undefined;
}

function subjectOf(ctx: unknown, options: TrpcOptions): string | undefined {
  if (!options.subject || ctx === undefined) return undefined;
  try {
    const v = options.subject(ctx);
    if (typeof v === 'number' && Number.isFinite(v)) return String(v);
    return typeof v === 'string' && v !== '' ? v.slice(0, 128) : undefined;
  } catch {
    return undefined;
  }
}

function extraAttributes(call: TrpcAttributesCall, options: TrpcOptions): Record<string, unknown> | undefined {
  try {
    const out = options.attributes?.(call);
    return out !== null && typeof out === 'object' ? out : undefined;
  } catch {
    return undefined;
  }
}

/** A call's attributes: what the span and the error both carry. */
function callAttributes(path: string | undefined, type: string | undefined, batchIndex: number | undefined, options: TrpcOptions): Record<string, unknown> {
  const extra = extraAttributes({ path, type }, options);
  const out: Record<string, unknown> = { ...extra, procedure_path: path, procedure_type: type };
  if (batchIndex !== undefined) out.batch_index = batchIndex;
  return out;
}

/** `expected` events sent per code in the current minute (`expectedPerMinute`). */
const windows = new Map<string, { start: number; n: number }>();
/** Errors already held back, so the middleware and `onError` count one call once. */
const heldBack = new WeakSet<object>();

function overLimit(code: string | undefined, options: TrpcOptions): boolean {
  const limit = options.expectedPerMinute;
  if (typeof limit !== 'number' || !(limit >= 0)) return false;
  const now = Date.now();
  const key = code ?? '';
  let w = windows.get(key);
  if (!w || now - w.start >= 60_000) {
    if (!w && windows.size >= 64) windows.clear();
    w = { start: now, n: 0 };
    windows.set(key, w);
  }
  return ++w.n > limit;
}

/**
 * Reports one failed call. Every layer that sees the error (the middleware, the adapter's
 * `onError`, Next's hook, the application's own `captureException`) shares the first report's
 * capture id: one thrown error is one event. Returns the class it was given.
 */
function report(
  error: TrpcErrorLike,
  call: TrpcCall,
  attributes: Record<string, unknown>,
  options: TrpcOptions,
  onSpan?: (extra: Record<string, unknown>) => void,
  unknownProcedure = false,
): TrpcErrorClass {
  const cls = classOf(error, call, options);
  const extra = options.attributes ? extraAttributes({ path: call.path, type: call.type, error, classification: cls }, options) : undefined;
  if (extra) onSpan?.(extra);
  if (getCaptureId(error) ?? causeChain(error).map(getCaptureId).find(Boolean)) return cls;
  if (cls === 'ignore' || heldBack.has(error)) return cls;
  const expected = cls === 'expected';
  if (expected && overLimit(call.code, options)) {
    heldBack.add(error);
    getClient()?.health.drop('throttled');
    return cls;
  }
  const fromRequest = replaceClientText(error, call.code, unknownProcedure);
  const opts: CaptureOptions = {
    mechanism: 'trpc',
    handled: expected,
    level: expected ? 'warning' : 'error',
    attributes: { ...attributes, ...fromRequest, ...extra, procedure_path: call.path, procedure_type: call.type, trpc_code: call.code, expected },
    name: `trpc.${call.path ?? 'unknown'}`,
  };
  if (call.code) opts.errorCode = call.code;
  // One issue per procedure for its invalid input, whatever was submitted (the message lists the fields).
  if (isValidationError(error)) opts.fingerprint = ['trpc', call.path ?? 'unknown', 'invalid_input'];
  // One issue for every path no procedure has, whatever the client asked for.
  if (unknownProcedure) opts.fingerprint = ['trpc', 'unknown_procedure'];
  captureException(error, opts);
  return cls;
}

/**
 * `onError` for any tRPC adapter (`fetchRequestHandler`, `createNextApiHandler`, …). With HTTP
 * batching tRPC calls it once per failing call. Pass the same options as to the middleware.
 */
export function createTrpcOnError<Ctx = AnyContext>(options: TrpcOptions<Ctx> = {}): (args: TrpcOnErrorArgs<Ctx>) => void {
  installRewriters();
  return (args) => {
    try {
      if (!getClient()?.enabled || !args?.error) return;
      const type = typeof args.type === 'string' ? args.type.slice(0, 32) : undefined;
      // A path no procedure has is the client's text, whatever it looks like: never a procedure name.
      const unknown = isUnknownProcedure(args.error, type);
      const path = unknown ? undefined : procedurePath(args.path);
      const call: TrpcCall = { path, type, code: codeOf(args.error) };
      const attributes = callAttributes(path, type, undefined, options);
      if (unknown) attributes.requested_path = requestedPath(args.path);
      const subject = subjectOf(args.ctx, options);
      const run = (): TrpcErrorClass => report(args.error, call, attributes, options, undefined, unknown);
      if (subject) runWithContext({ subject_id: subject }, run);
      else run();
    } catch {
      /* never break error handling */
    }
  };
}

interface MiddlewareResultLike {
  ok?: boolean;
  error?: TrpcErrorLike;
}

/** What the middleware reads of tRPC's middleware options. */
export interface TrpcMiddlewareOptions<Ctx, R> {
  path?: string;
  type?: string;
  ctx?: Ctx;
  batchIndex?: number;
  next: () => Promise<R>;
}

/**
 * Procedure boundary middleware: one child span per call (`trpc.<path>`, parented to the request
 * span of the current context), the call's own context (its span, its `subject`), and the call's
 * error reported in it. Usage: `t.procedure.use(createTrpcMiddleware(options))` — put it first,
 * so input validation and auth middlewares run inside it. Return values and throws pass through
 * unchanged.
 */
export function createTrpcMiddleware<Ctx = AnyContext>(options: TrpcOptions<Ctx> = {}) {
  installRewriters();
  return async function argusTrpcMiddleware<R>(opts: TrpcMiddlewareOptions<Ctx, R>): Promise<R> {
    // A subscription returns its stream at once; a span here would claim a lifecycle it does not see.
    if (!getClient()?.enabled || opts.type === 'subscription') return opts.next();
    let span: ReturnType<typeof startSpan>;
    let ctx: ArgusContext;
    let call: TrpcCall;
    let attributes: Record<string, unknown>;
    try {
      const path = procedurePath(opts.path);
      const type = typeof opts.type === 'string' ? opts.type.slice(0, 32) : undefined;
      const batchIndex = typeof opts.batchIndex === 'number' && Number.isInteger(opts.batchIndex) && opts.batchIndex >= 0 ? opts.batchIndex : undefined;
      call = { path, type, code: undefined };
      attributes = callAttributes(path, type, batchIndex, options);
      // `route` is the procedure path (the server keys latency by it, docs/adr/0013). A call that no
      // request span encloses (the tRPC endpoint is not wrapped in `wrapFetchHandler`) is itself the
      // server's handling of the request: its span is the `server` span, else a child of the request's.
      const parent = getContext();
      span = startSpan(`trpc.${path ?? 'unknown'}`, { kind: parent?.trace_id ? 'internal' : 'server', attributes: path ? { ...attributes, route: path } : attributes });
      ctx = { ...parent, ...span.context };
      const subject = subjectOf(opts.ctx, options);
      if (subject) ctx.subject_id = subject;
    } catch {
      return opts.next();
    }
    const s = span;
    const failed = (error: TrpcErrorLike | undefined): void => {
      try {
        const c = { ...call, code: codeOf(error) };
        s.setAttributes({ trpc_code: c.code });
        const cls = error ? report(error, c, attributes, options, (extra) => s.setAttributes(extra)) : 'error';
        s.end(cls === 'error' ? 'error' : undefined);
      } catch {
        /* ignore */
      }
    };
    return runWithContext(ctx, async () => {
      let result: R;
      try {
        result = await opts.next();
      } catch (e) {
        // tRPC normally returns { ok: false } instead of throwing; keep throw semantics intact.
        failed(e as TrpcErrorLike);
        throw e;
      }
      const r = result as MiddlewareResultLike | undefined;
      if (r && r.ok === false) failed(r.error);
      else s.end('ok');
      return result;
    });
  };
}

/**
 * tRPC server integration (`@argus-sdk/node/trpc`). Structurally typed: no dependency on @trpc/server.
 *
 * `onError` is the mandatory capture point: tRPC turns procedure errors into HTTP responses, so
 * they never reach process handlers or Next's `onRequestError`.
 */
import { captureException, causeChain, getCaptureId, getClient, type CaptureOptions, type Level } from '@argus-sdk/core';
import { getContext, runWithContext } from './context';
import { startSpan } from './spans';

export interface TrpcErrorLike {
  code?: string;
  message?: string;
  cause?: unknown;
}

export interface TrpcOnErrorArgs {
  error: TrpcErrorLike;
  type?: string; // 'query' | 'mutation' | 'subscription' | 'unknown'
  path?: string | undefined;
  /** Present in tRPC's callback; deliberately never read. */
  input?: unknown;
  ctx?: unknown;
  req?: unknown;
}

/** Client-caused / expected outcomes. Everything else is treated as a server fault. */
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

export interface TrpcOptions {
  /** Codes considered expected (4xx-like). Default `TRPC_EXPECTED_CODES`. */
  expectedCodes?: readonly string[];
  /** Extra predicate for expected domain errors (e.g. `err.cause instanceof DomainError`). */
  isExpected?: (error: TrpcErrorLike) => boolean;
  /**
   * What to do with expected errors: `downgrade` (default) records them as handled with
   * `expectedLevel`; `ignore` records nothing.
   */
  expected?: 'downgrade' | 'ignore';
  /** Default `warning`. */
  expectedLevel?: Level;
  /** Extra attributes per call (must not include input). */
  attributes?: (args: { path: string | undefined; type: string | undefined }) => Record<string, unknown> | undefined;
}

function report(error: TrpcErrorLike, path: string | undefined, type: string | undefined, options: TrpcOptions): string | undefined {
  // Adapter onError, the middleware and Next's hook may all see this error (or its cause):
  // the first report wins and everyone shares its capture id.
  const existing = getCaptureId(error) ?? causeChain(error).map(getCaptureId).find(Boolean);
  if (existing) return existing;
  const code = typeof error?.code === 'string' ? error.code : undefined;
  let expected = code !== undefined && (options.expectedCodes ?? TRPC_EXPECTED_CODES).includes(code);
  if (!expected && options.isExpected) {
    try {
      expected = options.isExpected(error) === true;
    } catch {
      expected = false;
    }
  }
  if (expected && options.expected === 'ignore') return undefined;
  const attributes: Record<string, unknown> = {
    ...options.attributes?.({ path, type }),
    procedure_path: path,
    procedure_type: type,
    trpc_code: code,
    expected,
  };
  const opts: CaptureOptions = {
    mechanism: 'trpc',
    handled: expected,
    level: expected ? (options.expectedLevel ?? 'warning') : 'error',
    attributes,
  };
  if (path) opts.name = `trpc.${path}`;
  if (code) opts.errorCode = code;
  return captureException(error, opts);
}

/**
 * `onError` for any tRPC adapter (`fetchRequestHandler`, `createNextApiHandler`, …).
 * With HTTP batching tRPC calls it once per failing procedure; each call yields one capture.
 * The procedure input is never recorded.
 */
export function createTrpcOnError(options: TrpcOptions = {}): (args: TrpcOnErrorArgs) => void {
  return (args) => {
    try {
      if (!getClient()?.enabled || !args?.error) return;
      report(args.error, args.path, args.type, options);
    } catch {
      /* never break error handling */
    }
  };
}

interface MiddlewareResultLike {
  ok?: boolean;
  error?: TrpcErrorLike;
}

/**
 * Procedure boundary middleware: one child span per procedure (`trpc.<path>`, parented to the
 * request span of the current context — a batch shares the request trace but each procedure
 * has its own span and context) and capture inside that context. Usage: `t.procedure.use(mw)`.
 */
export function createTrpcMiddleware(options: TrpcOptions = {}) {
  return async function argusTrpcMiddleware<R>(opts: { path?: string; type?: string; next: () => Promise<R> }): Promise<R> {
    if (!getClient()?.enabled) return opts.next();
    let span: ReturnType<typeof startSpan> | undefined;
    try {
      span = startSpan(`trpc.${opts.path ?? 'unknown'}`, { kind: 'internal', attributes: { procedure_path: opts.path, procedure_type: opts.type } });
    } catch {
      return opts.next();
    }
    const s = span;
    return runWithContext({ ...getContext(), ...s.context }, async () => {
      let result: R;
      try {
        result = await opts.next();
      } catch (e) {
        // tRPC normally returns { ok: false } instead of throwing; keep throw semantics intact.
        try {
          report(e as TrpcErrorLike, opts.path, opts.type, options);
          s.end('error');
        } catch {
          /* ignore */
        }
        throw e;
      }
      try {
        const r = result as MiddlewareResultLike | undefined;
        if (r && r.ok === false && r.error) {
          report(r.error, opts.path, opts.type, options);
          s.end('error');
        } else {
          s.end('ok');
        }
      } catch {
        /* ignore */
      }
      return result;
    });
  };
}

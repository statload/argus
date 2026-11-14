import type { OperationHandle, OperationOptions } from './client';

export interface WithOperationOptions extends OperationOptions {
  /** Attributes of the operation's start and result events (never an id in the name: put it here). */
  attributes?: Record<string, unknown>;
  /**
   * The `error_code` of a failed run. Default: the error's own `code` when it is a short code-like
   * string (`ECONNREFUSED`, `OFFER_LIMIT`), else none. A throwing callback falls back to the default.
   */
  errorCode?: (error: unknown) => string | undefined;
  /**
   * A rejection the app means to give (a business rule, validation): the run is `failed` with its
   * code, but the error is not captured, so it opens no error issue. Default: none is expected.
   */
  expected?: (error: unknown) => boolean;
}

const CODE = /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,63}$/;

/** The default `errorCode`: an error's own string `code` (`err.code`) when it reads as a code. */
export function defaultErrorCode(error: unknown): string | undefined {
  try {
    const code = (error as { code?: unknown } | null)?.code;
    return typeof code === 'string' && CODE.test(code) ? code : undefined;
  } catch {
    return undefined;
  }
}

function isAbort(error: unknown): boolean {
  try {
    return (error as { name?: unknown } | null)?.name === 'AbortError';
  } catch {
    return false;
  }
}

function isThenable(v: unknown): v is PromiseLike<unknown> {
  try {
    return !!v && (typeof v === 'object' || typeof v === 'function') && typeof (v as { then?: unknown }).then === 'function';
  } catch {
    return false;
  }
}

/** Settles the run from a throw. Never throws: telemetry must not replace the app's error. */
function failed(op: OperationHandle, error: unknown, options: WithOperationOptions | undefined): void {
  try {
    if (isAbort(error)) {
      op.cancel();
      return;
    }
    let code: string | undefined;
    try {
      code = options?.errorCode ? options.errorCode(error) : defaultErrorCode(error);
    } catch {
      code = defaultErrorCode(error);
    }
    if (typeof code !== 'string' || code === '') code = undefined;
    let expected = false;
    try {
      expected = options?.expected?.(error) === true;
    } catch {
      /* not expected */
    }
    // A thrown `undefined` is still a failure; there is just nothing to capture.
    if (expected || error === undefined) op.fail(code);
    else op.fail(code, error);
  } catch {
    /* ignore */
  }
}

function succeeded(op: OperationHandle): void {
  try {
    op.succeed();
  } catch {
    /* ignore */
  }
}

/**
 * Runs `fn` as the body of an operation that is already started, and settles the operation from
 * how `fn` ends: returns / resolves → `succeed`; throws / rejects → `fail(code, error)` (or `cancel`
 * for an `AbortError`). What `fn` returns or throws reaches the caller unchanged: the same value, the
 * same error object, a synchronous throw stays synchronous. A result `fn` sets itself (`op.fail`,
 * `op.cancel`) wins: an operation has one result. Platform packages build `withOperation` on it.
 */
export function runInOperation<T, H extends OperationHandle = OperationHandle>(op: H, fn: (op: H) => T, options?: WithOperationOptions): T {
  // Disabled or no client: nothing to settle, so not even the promise is touched.
  if (!op.operation_id) return fn(op);
  let result: T;
  try {
    result = fn(op);
  } catch (e) {
    failed(op, e, options);
    throw e;
  }
  if (!isThenable(result)) {
    succeeded(op);
    return result;
  }
  // The caller gets the derived promise: it settles with the same value or the same error, one
  // microtask after `result`. Observing `result` on the side instead would either swallow an
  // unhandled rejection or add a second one.
  let derived: T;
  try {
    derived = result.then(
      (v) => {
        succeeded(op);
        return v;
      },
      (e: unknown) => {
        failed(op, e, options);
        throw e;
      },
    ) as T;
  } catch {
    return result; // a thenable whose `then` throws: left to the app as it is
  }
  return derived;
}

/** `critical` of the start options, without passing the run options themselves on. */
export function startOptions(options: WithOperationOptions | undefined): OperationOptions | undefined {
  return options?.critical === true ? { critical: true } : undefined;
}

import { AsyncLocalStorage } from 'node:async_hooks';
import {
  globalSingleton,
  runInOperation,
  startOperation,
  type AmbientContext,
  type OperationHandle,
  type WithOperationOptions,
} from '@getargus/core';

/** Per-request / per-job context. There is deliberately no process-global user or session. */
export type ArgusContext = AmbientContext;

// One store per process even if this module is loaded from several bundles (ESM + CJS subpaths).
const storage = (): AsyncLocalStorage<ArgusContext> =>
  globalSingleton('node.als', () => new AsyncLocalStorage<ArgusContext>());

/** Runs `fn` with `ctx` layered over the current context. Parallel requests never see each other's values. */
export function runWithContext<T>(ctx: ArgusContext, fn: () => T): T {
  const parent = storage().getStore();
  const merged: ArgusContext = { ...parent, ...ctx };
  if (parent?.attributes || ctx.attributes) merged.attributes = { ...parent?.attributes, ...ctx.attributes };
  let result: T;
  try {
    result = storage().run(merged, fn);
  } catch (e) {
    rememberErrorContext(e, merged);
    throw e;
  }
  if (result instanceof Promise) {
    // Re-thrown on a derived promise, so an unhandled rejection stays unhandled (and fatal).
    return result.then(undefined, (e: unknown) => {
      rememberErrorContext(e, merged);
      throw e;
    }) as T;
  }
  return result;
}

// By the time `uncaughtExceptionMonitor` runs, the async context of the failing request/job is
// gone. Remembering it on the way out lets the fatal record carry the context that was prepared
// during normal operation, without any work on the fatal path itself.
const errorContexts = (): WeakMap<object, ArgusContext> =>
  globalSingleton('node.errorContexts', () => new WeakMap<object, ArgusContext>());

function rememberErrorContext(error: unknown, ctx: ArgusContext): void {
  if (typeof error === 'object' && error !== null && !errorContexts().has(error)) errorContexts().set(error, ctx);
}

/** Context that was active where this error left a `runWithContext` scope (innermost wins). */
export function getErrorContext(error: unknown): Readonly<ArgusContext> | undefined {
  return typeof error === 'object' && error !== null ? errorContexts().get(error) : undefined;
}

/**
 * Runs `fn` with exactly `ctx` as the context — no layering, and `undefined` means none. For
 * telemetry that is emitted after the fact from a callback (a driver's socket handler, a
 * response event) that fires in some other request's context or in none.
 */
export function runInContext<T>(ctx: Readonly<ArgusContext> | undefined, fn: () => T): T {
  return storage().run(ctx as ArgusContext, fn);
}

export function getContext(): Readonly<ArgusContext> | undefined {
  return storage().getStore();
}

/**
 * Updates the CURRENT context in place (e.g. set `subject_id` after authentication).
 * Returns false when called outside `runWithContext`.
 */
export function setContext(patch: ArgusContext): boolean {
  const store = storage().getStore();
  if (!store) return false;
  const { attributes, ...rest } = patch;
  Object.assign(store, rest);
  if (attributes) store.attributes = { ...store.attributes, ...attributes };
  return true;
}

/** Core's `withOperation`, with `fn` run in `runWithContext({ operation_id })`: errors and spans inside carry the id. */
export function withOperation<T>(name: string, fn: (op: OperationHandle) => T, options?: WithOperationOptions): T {
  const op = startOperation(name, options?.attributes, options?.critical === true ? { critical: true } : undefined);
  if (!op.operation_id) return fn(op);
  return runWithContext({ operation_id: op.operation_id }, () => runInOperation(op, fn, options));
}

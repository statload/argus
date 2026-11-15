/**
 * JS error paths with single ownership (RFC §6 "JS hata yolları ve tek sahiplik").
 *
 *  - `ErrorUtils` global handler: records fatal / non-fatal and ALWAYS calls the handler that was
 *    installed before us, with the same arguments, so the framework's fatal behaviour is kept.
 *  - Hermes promise rejection tracker: capability-checked; one telemetry owner per runtime.
 *
 * Both installs are idempotent per JS runtime: the wrapper is installed once and dispatches to a
 * replaceable sink, so calling `init` again never stacks a second wrapper.
 */
import { globalSingleton, type ArgusClient, type Unsubscribe } from '@getargus/core';

export type GlobalErrorHandler = (error: unknown, isFatal?: boolean) => void;

/** React Native's `ErrorUtils` global (structural). */
export interface ErrorUtilsLike {
  getGlobalHandler(): GlobalErrorHandler | undefined | null;
  setGlobalHandler(handler: GlobalErrorHandler): void;
}

export interface RejectionTrackerOptions {
  allRejections: boolean;
  onUnhandled(id: number, rejection: unknown): void;
  onHandled(id: number): void;
}

/** `globalThis.HermesInternal` (structural). Every member is optional: the surface is internal to Hermes. */
export interface HermesInternalLike {
  enablePromiseRejectionTracker?(options: RejectionTrackerOptions): void;
  hasPromise?(): boolean;
}

/** A `promise/setimmediate/rejection-tracking`-style module, for runtimes that use the JS Promise polyfill. */
export interface RejectionTrackingModuleLike {
  enable(options: RejectionTrackerOptions): void;
}

type TimerGlobals = { setTimeout(fn: () => void, ms: number): unknown; clearTimeout(h: unknown): void };
const timers = (): TimerGlobals => globalThis as unknown as TimerGlobals;

/* ------------------------------------------------------- ErrorUtils handler */

type ErrorSink = (error: unknown, isFatal: boolean) => Promise<void> | undefined;

interface ErrorOwner {
  errorUtils?: ErrorUtilsLike;
  wrapper?: GlobalErrorHandler;
  previous?: GlobalErrorHandler | undefined;
  sink?: ErrorSink | undefined;
}

const errorOwner = (): ErrorOwner => globalSingleton<ErrorOwner>('rn.errorHandler', () => ({}));

export interface GlobalHandlerOptions {
  /**
   * A fatal error normally ends the process right after the framework handler runs. To give the
   * error event a chance to reach the SQLite spool, the previous handler is called only after the
   * spool write settled or this many ms passed, whichever comes first. 0 = call it synchronously.
   * Default 300. Non-fatal errors always chain synchronously.
   */
  fatalPersistTimeoutMs?: number;
  /**
   * Whether the queue outlives the process (SQLite, MMKV, the native queue). When it does not (an
   * in-memory queue: `persist: false`, no storage module), a fatal error can only survive by being
   * sent before the process ends, so within the same bound the queue is also flushed, and the
   * previous handler is called once that send settled or the bound passed.
   */
  durable?: () => boolean;
}

export type GlobalHandlerStatus = 'installed' | 'unavailable';

/**
 * Wraps the `ErrorUtils` global handler. Returns `unavailable` (and installs nothing) when
 * `ErrorUtils` does not exist. Note that the presence of `ErrorUtils` does not prove that every
 * New Architecture error path goes through it; health only states that this hook is installed.
 */
export function installGlobalErrorHandler(
  client: ArgusClient,
  errorUtils: ErrorUtilsLike | undefined | null,
  opts: GlobalHandlerOptions = {},
): { status: GlobalHandlerStatus; uninstall: Unsubscribe } {
  if (!errorUtils || typeof errorUtils.setGlobalHandler !== 'function' || typeof errorUtils.getGlobalHandler !== 'function') {
    return { status: 'unavailable', uninstall: () => {} };
  }
  const owner = errorOwner();
  const waitMs = Math.max(0, opts.fatalPersistTimeoutMs ?? 300);

  const sink: ErrorSink = (error, isFatal) => {
    client.captureException(error, { mechanism: 'errorutils', handled: false, fatal: isFatal });
    if (!isFatal || waitMs === 0) return undefined;
    let durable = true;
    try {
      durable = opts.durable?.() !== false;
    } catch {
      /* unknown: as durable, the previous behaviour */
    }
    return new Promise<void>((resolve) => {
      const started = Date.now();
      const t = timers().setTimeout(resolve, waitMs);
      const done = (): void => (timers().clearTimeout(t), resolve());
      void client
        .settled()
        .then(() => (durable ? undefined : client.flush({ timeoutMs: Math.max(0, waitMs - (Date.now() - started)), ignoreBackoff: true })))
        .then(done, done);
    });
  };

  if (!(owner.wrapper && owner.errorUtils === errorUtils)) {
    const previous = errorUtils.getGlobalHandler() ?? undefined;
    const wrapper: GlobalErrorHandler = (error, isFatal) => {
      const prev = owner.previous;
      let wait: Promise<void> | undefined;
      try {
        wait = owner.sink?.(error, isFatal === true);
      } catch {
        /* telemetry must never replace the framework's own handling */
      }
      if (!wait) {
        prev?.(error, isFatal);
        return;
      }
      void wait.then(() => {
        try {
          prev?.(error, isFatal);
        } catch (e) {
          // Keep a throwing framework handler visible instead of turning it into a rejection.
          timers().setTimeout(() => {
            throw e;
          }, 0);
        }
      });
    };
    owner.errorUtils = errorUtils;
    owner.previous = previous === owner.wrapper ? owner.previous : previous;
    owner.wrapper = wrapper;
    errorUtils.setGlobalHandler(wrapper);
  }
  owner.sink = sink;

  return {
    status: 'installed',
    uninstall: () => {
      if (owner.sink !== sink) return; // a newer init owns the hook
      owner.sink = undefined;
      // Restore only if nobody wrapped us in the meantime; otherwise stay as a pass-through link.
      if (owner.wrapper && errorUtils.getGlobalHandler() === owner.wrapper) {
        if (owner.previous) errorUtils.setGlobalHandler(owner.previous);
        owner.wrapper = undefined;
        owner.previous = undefined;
        owner.errorUtils = undefined;
      }
    },
  };
}

/* ------------------------------------------------- promise rejection tracker */

type RejectionSink = { onUnhandled(id: number, rejection: unknown): void; onHandled(id: number): void };

interface RejectionOwner {
  /** The tracker object our callbacks are registered on. */
  target?: object | undefined;
  sink?: RejectionSink | undefined;
}

const rejectionOwner = (): RejectionOwner => globalSingleton<RejectionOwner>('rn.rejectionTracker', () => ({}));

export type RejectionTrackerStatus =
  /** Hermes tracker (or an injected tracking module) is enabled and owned by Argus. */
  | 'hermes'
  | 'polyfill'
  /** No tracker API in this runtime: unhandled rejections are NOT captured. */
  | 'unavailable';

export interface RejectionTrackerDeps {
  hermes?: HermesInternalLike | undefined | null;
  /** Used when Hermes' native Promise is not in use (JSC / Promise polyfill). */
  trackingModule?: RejectionTrackingModuleLike | undefined | null;
  /** Dev builds: keep a console warning, since enabling our tracker replaces the framework's dev one. */
  warn?: ((message: string) => void) | undefined;
}

const MAX_TRACKED_REJECTIONS = 512;

function describeRejection(rejection: unknown): string {
  try {
    if (rejection && typeof rejection === 'object' && typeof (rejection as { message?: unknown }).message === 'string') {
      return (rejection as { message: string }).message;
    }
    return String(rejection);
  } catch {
    return '[unprintable]';
  }
}

/**
 * Enables promise rejection tracking. The tracker slot of a runtime holds exactly one set of
 * callbacks, so enabling ours replaces whatever was there (in dev builds: React Native's own
 * warning tracker) and anything enabled later replaces ours — that cannot be detected.
 */
export function installRejectionTracker(client: ArgusClient, deps: RejectionTrackerDeps): { status: RejectionTrackerStatus; uninstall: Unsubscribe } {
  const hermes = deps.hermes;
  const hermesUsable =
    !!hermes && typeof hermes.enablePromiseRejectionTracker === 'function' && (typeof hermes.hasPromise !== 'function' || safeBool(() => hermes.hasPromise!()));
  const moduleUsable = !!deps.trackingModule && typeof deps.trackingModule.enable === 'function';
  if (!hermesUsable && !moduleUsable) return { status: 'unavailable', uninstall: () => {} };

  const reported = new Map<number, string | null>();
  const sink: RejectionSink = {
    onUnhandled(id, rejection) {
      try {
        // Non-Error rejections are normalised by core; an Error already captured elsewhere keeps its capture id.
        const captureId = client.captureException(rejection, { mechanism: 'unhandledrejection', handled: false });
        reported.set(id, captureId ?? null);
        if (reported.size > MAX_TRACKED_REJECTIONS) {
          const oldest = reported.keys().next();
          if (!oldest.done) reported.delete(oldest.value);
        }
        deps.warn?.(`Possible unhandled promise rejection (id: ${id}): ${describeRejection(rejection)}`);
      } catch {
        client.health.sdkError();
      }
    },
    onHandled(id) {
      try {
        if (!reported.has(id)) return;
        const captureId = reported.get(id) ?? null;
        reported.delete(id);
        // Late-handled: the earlier report stands; this records that a handler was attached afterwards.
        client.emit({ kind: 'domain', name: 'argus.rejection_handled', level: 'info', attributes: { capture_id: captureId, rejection_id: id } });
      } catch {
        client.health.sdkError();
      }
    },
  };

  const owner = rejectionOwner();
  const target: object = hermesUsable ? hermes! : deps.trackingModule!;
  if (owner.target !== target) {
    const options: RejectionTrackerOptions = {
      allRejections: true,
      onUnhandled: (id, rejection) => owner.sink?.onUnhandled(id, rejection),
      onHandled: (id) => owner.sink?.onHandled(id),
    };
    if (hermesUsable) hermes!.enablePromiseRejectionTracker!(options);
    else deps.trackingModule!.enable(options);
    owner.target = target;
  }
  owner.sink = sink;
  return {
    status: hermesUsable ? 'hermes' : 'polyfill',
    uninstall: () => {
      // The tracker API has no "disable": the callbacks stay registered but become no-ops.
      if (owner.sink === sink) owner.sink = undefined;
    },
  };
}

function safeBool(fn: () => unknown): boolean {
  try {
    return fn() === true;
  } catch {
    return false;
  }
}

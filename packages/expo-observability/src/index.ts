import { requireOptionalNativeModule } from 'expo';

import type {
  AppStartTiming,
  ArgusContext,
  CaptureHealth,
  ConsentResult,
  DrainedReport,
  InstallOptions,
  NativeQueuePruneResult,
  NativeQueueSize,
  PersistContextOptions,
  PerformanceSample,
  PersistContextResult,
  RunInfo,
} from './types';

export type * from './types';

interface NativeArgusObservability {
  install(options: { context_debounce_ms?: number }): Promise<RunInfo>;
  getRunInfo(): Promise<RunInfo>;
  persistContext(set: Record<string, string>, clear: string[], critical: boolean): Promise<PersistContextResult>;
  resetIdentity(): Promise<PersistContextResult>;
  drainReports(): Promise<DrainedReport[]>;
  ackReports(ids: string[]): Promise<void>;
  getCaptureHealth(): Promise<CaptureHealth>;
  // Absent in a binary built with an older version of this module.
  setConsent?(granted: boolean): Promise<ConsentResult>;
  // Synchronous (JSI) functions; absent in a binary built with an older version of this module.
  getAppStartTiming?(): AppStartTiming;
  startHangMonitor?(thresholdMs: number, severeMs: number): boolean;
  stopHangMonitor?(): void;
  takePerformanceSample?(): PerformanceSample;
  // The queue of the Rust mobile core; absent in a binary built with an older version of this module.
  isNativeQueueEnabled?(crashReportsBeforeJs: boolean): boolean;
  nativeQueuePut?(recordsJson: string): Promise<void>;
  nativeQueuePeek?(maxEvents: number, maxBytes: number): Promise<string>;
  nativeQueueRemove?(ids: string[]): Promise<void>;
  nativeQueueSize?(): Promise<NativeQueueSize>;
  nativeQueuePrune?(now: number, maxBytes: number, maxEvents: number): Promise<NativeQueuePruneResult>;
}

const CONTEXT_KEYS = ['session_id', 'operation_id', 'subject_id', 'artifact_set_id', 'release'] as const;

/** Thrown by every function when the native module is not in the binary (Expo Go, web, missing prebuild). */
export class ArgusNativeUnavailableError extends Error {
  readonly code = 'ERR_ARGUS_NATIVE_UNAVAILABLE';
  constructor() {
    super(
      '@getargus/expo: native module "ArgusObservability" is not available. ' +
        'It requires a development or release build (not Expo Go) on iOS or Android.',
    );
    this.name = 'ArgusNativeUnavailableError';
  }
}

let cached: NativeArgusObservability | null | undefined;

function native(): NativeArgusObservability {
  if (cached === undefined) {
    cached = requireOptionalNativeModule<NativeArgusObservability>('ArgusObservability');
  }
  if (!cached) throw new ArgusNativeUnavailableError();
  return cached;
}

/** True when the native module is linked into this binary. Never throws. */
export function isAvailable(): boolean {
  try {
    native();
    return true;
  } catch {
    return false;
  }
}

/** Splits a context patch into native `set` / `clear` arguments. Exported for tests. */
export function splitContextPatch(context: ArgusContext): { set: Record<string, string>; clear: string[] } {
  const set: Record<string, string> = {};
  const clear: string[] = [];
  for (const key of CONTEXT_KEYS) {
    const value = context[key];
    if (value === undefined) continue;
    if (value === null || value === '') clear.push(key);
    else set[key] = String(value);
  }
  return { set, clear };
}

/**
 * Binds JS to native capture. Crash capture itself normally started earlier, from the application
 * lifecycle (see `RunInfo.installed_before_js`); if that hook did not run, capture starts here.
 * Idempotent.
 */
export async function install(options: InstallOptions = {}): Promise<RunInfo> {
  const module = native();
  const nativeOptions: { context_debounce_ms?: number } = {};
  if (typeof options.contextDebounceMs === 'number' && Number.isFinite(options.contextDebounceMs)) {
    nativeOptions.context_debounce_ms = Math.round(options.contextDebounceMs);
  }
  const info = await module.install(nativeOptions);
  if (options.context) {
    const result = await persistContext(options.context, { critical: true });
    return { ...info, context_revision: result.context_revision, identity_epoch: result.identity_epoch };
  }
  return info;
}

/** `installation_id` and the native `process_run_id` of the current run. */
export function getRunInfo(): Promise<RunInfo> {
  return native().getRunInfo();
}

/**
 * Updates the pre-crash context snapshot of the CURRENT run. Nothing is asked of JS at crash
 * time: whatever was persisted here is what a later crash report of this run carries.
 *
 * With `{ critical: true }` the promise resolves only after the snapshot is on disk.
 */
export function persistContext(
  context: ArgusContext,
  options: PersistContextOptions = {},
): Promise<PersistContextResult> {
  const { set, clear } = splitContextPatch(context);
  return native().persistContext(set, clear, options.critical === true);
}

/**
 * Logout. Advances the identity epoch first, then clears `subject_id`, `session_id` and
 * `operation_id`; resolves only after the cleared snapshot is on disk. Reports of earlier runs
 * keep the context of their own run and are never rewritten.
 */
export function resetIdentity(): Promise<PersistContextResult> {
  return native().resetIdentity();
}

/**
 * Returns every report left by PREVIOUS runs, already shaped as wire-v1 crash event fragments.
 * Draining is read-only and repeatable: the same report always has the same `event_id`.
 */
export function drainReports(): Promise<DrainedReport[]> {
  return native().drainReports();
}

/**
 * Deletes reports locally. Call only with `event_id`s the server answered `accepted`,
 * `duplicate` or (terminal) `rejected`. This is the only way a report leaves the device store.
 */
export function ackReports(ids: string[]): Promise<void> {
  if (ids.length === 0) return Promise.resolve();
  return native().ackReports(ids);
}

export function getCaptureHealth(): Promise<CaptureHealth> {
  return native().getCaptureHealth();
}

/**
 * Persists the user's telemetry consent natively: for this run and, read before JavaScript, for
 * the next launches. While it is withheld, and for reports of a run that ended while it was
 * withheld, `drainReports` (and the Rust core's before-JavaScript path) delete reports on the
 * device instead of handing them out. `@getargus/react-native`'s `setConsent` calls this.
 */
export function setConsent(granted: boolean): Promise<ConsentResult> {
  const m = native();
  if (typeof m.setConsent !== 'function') throw new ArgusNativeUnavailableError();
  return m.setConsent(granted);
}

/* ----------------------------------------------------------------- performance */

/**
 * Where the process is in its start, measured at the moment of the call (synchronous: no bridge
 * latency in the numbers). The first call consumes the cold start — after a JS reload in the same
 * process it answers `consumed: true`. `null` when the native module is absent or older than
 * this function.
 */
export function getAppStartTiming(): AppStartTiming | null {
  try {
    return native().getAppStartTiming?.() ?? null;
  } catch {
    return null;
  }
}

/**
 * Starts counting main-thread hangs (iOS: main run-loop observer; Android: main-looper lag
 * sampler). Nothing runs until this is called. Returns false when unavailable.
 */
export function startHangMonitor(options: { thresholdMs?: number; severeMs?: number } = {}): boolean {
  try {
    return native().startHangMonitor?.(options.thresholdMs ?? 250, options.severeMs ?? 2000) === true;
  } catch {
    return false;
  }
}

export function stopHangMonitor(): void {
  try {
    native().stopHangMonitor?.();
  } catch {
    /* nothing to stop */
  }
}

/** Hangs and warm starts since the previous call; the counters start over. One consumer. */
export function takePerformanceSample(): PerformanceSample | null {
  try {
    return native().takePerformanceSample?.() ?? null;
  } catch {
    return null;
  }
}

/* ---------------------------------------------------------------- native queue */

// The durable queue of the Rust mobile core (docs/adr/0009-mobile-rust-core.md). It exists only in
// an app built with `{ rustCore: true }` in this package's config plugin; `@getargus/react-native`
// then uses it as its queue, so JS events and the crash reports native code queued before
// JavaScript started share one file. Apps do not call these functions themselves.

function queue<K extends keyof NativeArgusObservability>(name: K): NonNullable<NativeArgusObservability[K]> {
  const fn = native()[name];
  if (typeof fn !== 'function') throw new ArgusNativeUnavailableError();
  return fn as NonNullable<NativeArgusObservability[K]>;
}

/**
 * True when this binary was built with the Rust core, it is switched on, and its queue opened.
 * Never throws. Calling it claims the queue for the JS SDK of this run.
 *
 * `crashReportsBeforeJs: true` allows native code to scrub and queue the crash reports of previous
 * runs itself — from now on, and on later launches before JavaScript starts. Leave it false when
 * JavaScript has to see them first (a `beforeSend` hook): they then stay in the native store until
 * `drainReports()`.
 */
export function isNativeQueueEnabled(options: { crashReportsBeforeJs?: boolean } = {}): boolean {
  try {
    return native().isNativeQueueEnabled?.(options.crashReportsBeforeJs === true) === true;
  } catch {
    return false;
  }
}

/** `JSON.stringify(SpoolRecord[])` → appended to the queue (same id again: replaced in place). */
export function nativeQueuePut(recordsJson: string): Promise<void> {
  return queue('nativeQueuePut')(recordsJson);
}

/** `JSON.stringify(SpoolRecord[])`, oldest first, bounded by both limits, at least one record. */
export function nativeQueuePeek(maxEvents: number, maxBytes: number): Promise<string> {
  return queue('nativeQueuePeek')(maxEvents, maxBytes);
}

export function nativeQueueRemove(ids: string[]): Promise<void> {
  if (ids.length === 0) return Promise.resolve();
  return queue('nativeQueueRemove')(ids);
}

export function nativeQueueSize(): Promise<NativeQueueSize> {
  return queue('nativeQueueSize')();
}

/** Removes expired records, then evicts lowest drop priority / oldest first down to both bounds. */
export function nativeQueuePrune(now: number, maxBytes: number, maxEvents: number): Promise<NativeQueuePruneResult> {
  return queue('nativeQueuePrune')(now, maxBytes, maxEvents);
}

import { requireOptionalNativeModule } from 'expo';

import type {
  ArgusContext,
  CaptureHealth,
  DrainedReport,
  InstallOptions,
  PersistContextOptions,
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
}

const CONTEXT_KEYS = ['session_id', 'operation_id', 'subject_id', 'artifact_set_id', 'release'] as const;

/** Thrown by every function when the native module is not in the binary (Expo Go, web, missing prebuild). */
export class ArgusNativeUnavailableError extends Error {
  readonly code = 'ERR_ARGUS_NATIVE_UNAVAILABLE';
  constructor() {
    super(
      '@argus-sdk/expo: native module "ArgusObservability" is not available. ' +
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

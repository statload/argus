/**
 * The contract between a platform SDK and a native capture module — types only.
 *
 * One definition, two sides: `@getargus/react-native` consumes it (`init({ native })`), and
 * `@getargus/expo` is checked against it in its own type test, so the module object an app imports
 * (`import * as ArgusNative from '@getargus/expo'`) can be passed without a cast.
 *
 * Deliberately the MINIMUM the SDK reads: every field it does not strictly need is optional, and
 * no type here has an index signature — a module's own, richer interfaces (which TypeScript never
 * treats as indexable) must stay assignable.
 */

export interface NativeRunInfo {
  process_run_id?: string;
  installation_id?: string | null;
  platform?: string;
  native_capture_installed?: boolean;
  installed_before_js?: boolean;
  artifact_set_id?: string;
  release?: string;
}

/** A string sets the field, `null` clears it, absent leaves it unchanged. */
export interface NativeContextPatch {
  session_id?: string | null;
  operation_id?: string | null;
  subject_id?: string | null;
  artifact_set_id?: string | null;
  release?: string | null;
}

export interface NativeCaptureHealth {
  platform?: string;
  /** `{ name: boolean }`; typed as `object` so a module may declare its capabilities as an interface. */
  capabilities?: object;
  native_capture_installed?: boolean;
  installed_before_js?: boolean;
  pending_report_count?: number;
  crash_store_bytes?: { total?: number };
  counters?: object;
  last_errors?: readonly unknown[];
  collector?: { name?: string; version?: string };
  api_level?: number;
}

/**
 * A drained report: a wire-v1 crash event fragment plus the module's bookkeeping fields. Only the
 * two fields every report must have are named; the SDK copies the wire fields it knows and drops
 * the rest.
 */
export interface NativeDrainedReport {
  event_id: string;
  occurred_at: string;
}

export interface NativeAppStartTiming {
  consumed?: boolean;
  since_process_start_ms?: number;
  since_native_init_ms?: number;
  process_start_source?: string;
  launch_hook?: boolean;
  prewarmed?: boolean;
  launched_in_background?: boolean;
  background_count?: number;
  foreground?: boolean;
  first_frame_ms?: number;
}

export interface NativePerformanceSample {
  hangs?: { count?: number; severe_count?: number; total_ms?: number; max_ms?: number };
  warm_starts?: readonly { at_unix_ms?: number; duration_ms?: number; activity_recreated?: boolean }[];
}

/** Performance functions. All optional: a binary built with an older module does not have them. */
export interface NativePerformanceModule {
  getAppStartTiming?(): NativeAppStartTiming | null | undefined;
  startHangMonitor?(options?: { thresholdMs?: number; severeMs?: number }): boolean;
  stopHangMonitor?(): void;
  takePerformanceSample?(): NativePerformanceSample | null | undefined;
}

/** What a native capture module must offer. `@getargus/expo` is the implementation. */
export interface NativeBridgeModule extends NativePerformanceModule {
  /** False where the native code is not in the binary (Expo Go, web). Absent means available. */
  isAvailable?(): boolean;
  install(options?: { contextDebounceMs?: number }): Promise<NativeRunInfo>;
  getRunInfo(): Promise<NativeRunInfo>;
  persistContext(context: NativeContextPatch, options?: { critical?: boolean }): Promise<unknown>;
  resetIdentity(): Promise<unknown>;
  drainReports(): Promise<NativeDrainedReport[]>;
  ackReports(ids: string[]): Promise<void>;
  getCaptureHealth(): Promise<NativeCaptureHealth>;
}

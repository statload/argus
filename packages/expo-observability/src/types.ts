/**
 * Public types of `@getargus/expo`.
 *
 * `DrainedReport` is structurally a wire-v1 crash **event fragment** (docs/protocol/wire-v1.md §3, §5):
 * add `kind`, batch defaults and send. This package has no runtime dependency on `@getargus/core`;
 * the shapes below mirror `packages/sdk-core/src/wire.ts` and are assignable to it.
 */

export type JsonValue = string | number | boolean | null | JsonValue[] | { [key: string]: JsonValue };

export type NativePlatform = 'ios' | 'android';

export type ReportFormat = 'kscrash_json' | 'argus_android_uncaught' | 'android_exit_info' | 'android_tombstone_pb';

export interface DrainedReportDevice {
  os?: string;
  os_version?: string;
  model?: string;
  arch?: string;
  api_level?: number;
}

export interface DrainedReportApp {
  version?: string;
  build?: string;
}

/** wire-v1 §5 `report`. Exactly one of `payload` / `payload_b64` is present. */
export interface DrainedReportBody {
  format: ReportFormat;
  /** Collector/report schema version: KSCrash's `report.version` field, or "1" for the Argus Android formats. */
  version: string;
  /** Raw JSON record (`kscrash_json`, `argus_android_uncaught`, `android_exit_info`). */
  payload?: { [key: string]: JsonValue };
  /** Base64 binary record (`android_tombstone_pb`). */
  payload_b64?: string;
}

/** wire-v1 §5 `crash_context`. Always describes the crashed run's own sidecar. */
export interface DrainedCrashContext {
  /** Revision of the persisted snapshot that was joined. 0 when no snapshot of that run was readable. */
  context_revision: number;
  /** When that snapshot was produced. Absent when no snapshot of that run was readable. */
  context_persisted_at?: string;
  /** 0 when unknown. */
  identity_epoch: number;
  collector_report_id: string;
  installation_id: string;
  /** True when the context active at crash time cannot be proven. See `uncertain_reasons`. */
  uncertain: boolean;
}

/**
 * How the consumer must count a drained report.
 *
 * - `crash`        — one crash occurrence. Send with `kind: "crash"`.
 * - `duplicate`    — the same crash as `duplicate_of_event_id` (an exit-info record proven to match
 *                    an uncaught-handler report, or the exit-info companion of a native tombstone).
 *                    It must NOT become a second crash: attach it to the primary or just ACK it.
 * - `observation`  — an abnormal process end that is not a crash (ANR, low-memory kill, signal, …)
 *                    or a crash-reason exit record whose relation to an already captured crash is
 *                    ambiguous. Never label it a crash.
 */
export type ReportDisposition = 'crash' | 'duplicate' | 'observation';

export type UncertainReason =
  | 'run_unknown'
  | 'run_resolved_by_fallback'
  | 'context_missing'
  | 'torn_context_slot'
  | 'context_newer_than_persisted'
  | `exit_match_ambiguous:${string}`;

export interface DrainedReport {
  /** UUIDv5(6ba7b811-9dad-11d1-80b4-00c04fd430c8, `${installation_id}/${process_run_id|"unknown"}/${collector_report_id}`). Stable across drains and restarts. */
  event_id: string;
  /** RFC 3339 UTC, millisecond precision; when the crash / exit happened, not when it was drained. */
  occurred_at: string;
  /** The CRASHED run. Absent only when the run could not be identified (then `crash_context.uncertain` is true). */
  process_run_id?: string;
  session_id?: string;
  operation_id?: string;
  subject_id?: string;
  artifact_set_id?: string;
  release?: string;
  platform: NativePlatform;
  /** Device / app as recorded when the crashed run started. Absent if that run's descriptor is gone. */
  device?: DrainedReportDevice;
  app?: DrainedReportApp;
  report: DrainedReportBody;
  crash_context: DrainedCrashContext;

  // ---- not wire fields: strip before sending, use for counting / diagnostics ----
  disposition: ReportDisposition;
  duplicate_of_event_id?: string;
  uncertain_reasons?: UncertainReason[];
  /** iOS: non-crashed threads were dropped to fit the 512 KiB crash-event limit. */
  report_trimmed?: boolean;
}

export interface InstallOptions {
  /**
   * Upper bound, in ms, between a non-critical `persistContext` call and its write to disk.
   * Clamped to 50…5000. Default 500.
   */
  contextDebounceMs?: number;
  /** Initial context applied right after install (e.g. the OTA update's `artifact_set_id`). */
  context?: ArgusContext;
}

/**
 * Mutable context fields. `process_run_id`, `identity_epoch`, `context_revision` and `updated_at`
 * are owned by native code.
 *
 * Patch semantics: a string sets the field, `null` clears it, `undefined`/absent leaves it unchanged.
 * Ids are capped at 128 UTF-8 bytes, `release` at 200.
 */
export interface ArgusContext {
  session_id?: string | null;
  operation_id?: string | null;
  /** Changing this (set, replace or clear) bumps the identity epoch and forces a durable write. */
  subject_id?: string | null;
  artifact_set_id?: string | null;
  release?: string | null;
}

export interface PersistContextOptions {
  /**
   * `true`: the returned promise resolves only after the snapshot has been written and synced to
   * disk (rejects with `ERR_ARGUS_PERSIST` if that fails).
   * `false` (default): resolves once the update is accepted in memory; it reaches disk within
   * `contextDebounceMs`. A crash inside that window yields the previous revision and
   * `crash_context.uncertain = true`.
   */
  critical?: boolean;
}

export interface PersistContextResult {
  /** In-memory revision after this call (monotonically increasing per process run). */
  context_revision: number;
  identity_epoch: number;
  /** True when `context_revision` is on disk at the time the promise resolved. */
  durable: boolean;
  /** Present when `durable` is true. */
  persisted_at?: string;
}

export interface RunInfo {
  /** Generated natively at process start, before JS. Not the JS runtime id. */
  process_run_id: string;
  /** Null only if the app-private directory could not be written. */
  installation_id: string | null;
  started_at: string;
  platform: NativePlatform;
  native_capture_installed: boolean;
  /** False means capture only started when JS called into the module (lifecycle hook did not run). */
  installed_before_js: boolean;
  context_revision: number;
  identity_epoch: number;
  artifact_set_id?: string;
  release?: string;
}

export interface CaptureCapabilities {
  ios_kscrash: boolean;
  android_uncaught: boolean;
  /** Android API ≥ 30. */
  android_exit_info: boolean;
  /** Android API ≥ 31. */
  android_tombstone: boolean;
}

export interface CrashStoreBytes {
  /** iOS: KSCrash install directory. Android: uncaught records + materialised exit-info/tombstone reports. */
  collector: number;
  /** Per-run context sidecars and run descriptors. */
  context_sidecars: number;
  total: number;
  android_uncaught?: number;
  android_exit_reports?: number;
}

export interface CaptureError {
  at: string;
  scope: string;
  message: string;
}

export interface CaptureHealth {
  platform: NativePlatform;
  capabilities: CaptureCapabilities;
  native_capture_installed: boolean;
  installed_before_js: boolean;
  /** Reports on disk awaiting drain + ACK. */
  pending_report_count: number;
  crash_store_bytes: CrashStoreBytes;
  context_revision: number;
  persisted_context_revision: number;
  identity_epoch: number;
  last_context_persist_at: string | null;
  /** Monotonic counters since process start, e.g. `error:context_write`, `runs_pruned`, `exit_ignored:USER_REQUESTED`. */
  counters: { [name: string]: number };
  /** Most recent native errors (at most 8). */
  last_errors: CaptureError[];
  collector?: { name: string; version: string };
  /** Android only. */
  api_level?: number;
  /** The Rust mobile core (config plugin `rustCore`). Absent in a binary built before it existed. */
  core?: CoreHealth;
  /** The consent native code has on disk; null when the app never set one (reports are sent). */
  consent?: 'granted' | 'withheld' | null;
}

/** Result of `setConsent`. */
export interface ConsentResult {
  consent: 'granted' | 'withheld';
  durable: boolean;
}

/** State of the Rust mobile core in this binary (docs/adr/0009-mobile-rust-core.md). */
export interface CoreHealth {
  /** The app asked for the core (`rustCore: true`). */
  enabled: boolean;
  /** The library is in the binary, its ABI matches and the queue file is open. */
  available: boolean;
  /** ABI version of the linked library; absent when it is not linked. */
  abi_version?: number;
  /** Crash reports of previous runs that native code scrubbed and moved into the queue in THIS run. */
  moved_reports: number;
  /** Why the core is not available, or the last failed call. */
  last_error: string | null;
  /** Present when available. */
  queue?: NativeQueueSize;
}

export interface NativeQueueSize {
  count: number;
  bytes: number;
}

export interface NativeQueuePruneResult {
  /** Records removed because their TTL passed. */
  expired: number;
  /** Records evicted for capacity, per drop priority (`"0"` low … `"3"` crash). */
  evicted: { [priority: string]: number };
}

/* ----------------------------------------------------------------- performance */

export interface AppStartTiming {
  platform: NativePlatform;
  /** True when an earlier call already took this process's cold start (JS reload). */
  consumed: boolean;
  /** Kernel process start, wall clock. iOS: `kinfo_proc.p_starttime`; Android: `Process.getStartElapsedRealtime()`. */
  process_start_unix_ms?: number;
  /** Process start → this call. */
  since_process_start_ms?: number;
  process_start_source?: 'sysctl_kinfo_proc' | 'process_start_elapsed_realtime';
  /** App-launch hook → this call (monotonic). Absent when the hook did not run. */
  since_native_init_ms?: number;
  /** False when capture was started from JS: how the process was launched is then unknown. */
  launch_hook: boolean;
  /** iOS 15+ pre-warming (`ActivePrewarm`): the process existed before the user opened the app. */
  prewarmed: boolean;
  /** The process was created without the user opening the app (push, background fetch, receiver, job). */
  launched_in_background?: boolean;
  /** Times the app went to the background since process start. */
  background_count: number;
  foreground?: boolean;
  /** Process start → first frame after the first activation. A native frame, not app content. */
  first_frame_ms?: number;
}

export interface HangSample {
  count: number;
  /** Subset of `count` at or above the severe threshold. */
  severe_count: number;
  total_ms: number;
  max_ms: number;
}

export interface WarmStartSample {
  /** When the first frame after the return was drawn. */
  at_unix_ms: number;
  /** iOS: `willEnterForeground` → first frame. Android: activity `onCreate` / `onStart` → first frame. */
  duration_ms: number;
  /** Android only: the activity had been destroyed and was rebuilt. */
  activity_recreated?: boolean;
}

export interface PerformanceSample {
  /** Absent while the hang monitor is not running. */
  hangs?: HangSample;
  warm_starts: WarmStartSample[];
}

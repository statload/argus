/**
 * Argus wire protocol v1 — TypeScript source of truth.
 * Mirrors docs/protocol/wire-v1.md. Do not add fields here without an ADR.
 */

export const SCHEMA_VERSION = 1 as const;

/** Protocol and SDK-default limits (wire-v1 §1, §3, §4, §9). */
export const LIMITS = {
  MAX_REQUEST_BYTES: 1024 * 1024,
  MAX_BATCH_EVENTS: 200,
  MAX_EVENT_BYTES: 32 * 1024,
  MAX_CRASH_EVENT_BYTES: 512 * 1024,
  MAX_JSON_DEPTH: 16,
  MAX_NAME_CHARS: 200,
  MAX_SUBJECT_ID_CHARS: 128,
  MAX_REQUEST_ID_CHARS: 128,
  MAX_ARTIFACT_SET_ID_CHARS: 128,
  MAX_ERROR_CODE_CHARS: 100,
  MAX_ATTRIBUTE_KEYS: 64,
  MAX_ATTRIBUTE_KEY_CHARS: 64,
  MAX_ATTRIBUTE_STRING_BYTES: 2048,
  MAX_ATTRIBUTE_DEPTH: 6,
  /** exception.values length bound: thrown error + causes (server MAX_EXCEPTION_CHAIN). */
  MAX_CAUSE_CHAIN: 8,
  MAX_MESSAGE_BYTES: 2048,
  MAX_FRAMES: 128,
  MAX_RAW_STACK_BYTES: 16 * 1024,
  MAX_COMPONENT_STACK_BYTES: 8 * 1024,
  /** `flags`: entries per event, key and string-variant length in UTF-16 units (wire-v1 §3.2). */
  MAX_FLAGS: 64,
  MAX_FLAG_KEY_CHARS: 64,
  MAX_FLAG_VARIANT_CHARS: 64,
  FLUSH_INTERVAL_MS: 5_000,
  FLUSH_AT_EVENTS: 50,
  BATCH_TARGET_BYTES: 256 * 1024,
  TTL_NORMAL_MS: 72 * 60 * 60 * 1000,
  TTL_ERROR_MS: 7 * 24 * 60 * 60 * 1000,
  SPOOL_MAX_BYTES: 10 * 1024 * 1024,
  RETRY_BASE_MS: 1_000,
  RETRY_CAP_MS: 5 * 60 * 1000,
  CIRCUIT_BASE_MS: 60 * 1000,
  CIRCUIT_CAP_MS: 60 * 60 * 1000,
  BREADCRUMB_RING: 100,
  SESSION_TIMEOUT_MS: 30 * 60 * 1000,
} as const;

export type EventKind =
  | 'error'
  | 'crash'
  | 'domain'
  | 'network'
  | 'navigation'
  | 'lifecycle'
  | 'session'
  | 'span'
  | 'health';

export type Level = 'debug' | 'info' | 'warning' | 'error' | 'fatal';
export type Outcome = 'ok' | 'error' | 'cancelled' | 'timeout';
export type Platform = 'ios' | 'android' | 'web' | 'node';

export type Mechanism =
  | 'onerror'
  | 'unhandledrejection'
  | 'error_boundary'
  | 'explicit'
  | 'message'
  | 'errorutils'
  | 'next_request'
  | 'trpc'
  | 'bullmq'
  | 'node_uncaught'
  | 'node_rejection'
  | 'native_ios'
  | 'native_android'
  | 'android_exit_info';

export type JsonValue = string | number | boolean | null | JsonValue[] | { [key: string]: JsonValue };
export type Attributes = { [key: string]: JsonValue };

export interface SdkInfo {
  name: string;
  version: string;
}

export interface DeviceInfo {
  os?: string;
  os_version?: string;
  model?: string;
  arch?: string;
  api_level?: number;
  /** Reproduction context (wire-v1 §3): BCP 47 language tag of the runtime, e.g. `tr-TR`. */
  locale?: string;
  /** IANA time zone of the runtime, e.g. `Europe/Istanbul`. */
  timezone?: string;
  /** Browser family (`Chrome`, `Firefox`, `Safari`, `Edge`, …) and its major version. */
  browser?: string;
  browser_version?: string;
  /** Effective connection type when the SDK started (`4g`, `3g`, `2g`, `slow-2g`), where the runtime reports one. */
  connection?: string;
}

export interface AppInfo {
  version?: string;
  build?: string;
  runtime_version?: string;
  update_id?: string;
  is_embedded?: boolean;
}

export type StackFormat = 'js' | 'hermes' | 'java' | 'native';

export interface StackFrame {
  function?: string;
  file?: string;
  /** 1-based. */
  line?: number;
  /** 1-based for `js`; the bytecode offset as reported by Hermes for hermes bytecode frames. */
  column?: number;
  debug_id?: string;
  in_app?: boolean;
  // java
  module?: string;
  // native
  instruction_addr?: string;
  image_addr?: string;
  image_uuid?: string;
  symbol_addr?: string;
  package?: string;
}

export interface Stack {
  format: StackFormat;
  premapped?: boolean;
  /** frames[0] = top of stack (most recent call). */
  frames: StackFrame[];
  raw?: string;
}

export interface ExceptionValue {
  type: string;
  message: string;
  stack?: Stack;
}

export interface DebugImage {
  type: 'macho' | 'elf';
  uuid?: string;
  build_id?: string;
  arch?: string;
  image_addr?: string;
  image_size?: number;
  name?: string;
}

export interface Exception {
  handled?: boolean;
  fatal?: boolean;
  mechanism?: Mechanism;
  capture_id?: string;
  /** values[0] = thrown error, values[1..] = cause chain. */
  values: ExceptionValue[];
  component_stack?: string;
  debug_images?: DebugImage[];
}

export type ReportFormat = 'kscrash_json' | 'argus_android_uncaught' | 'android_exit_info' | 'android_tombstone_pb';

export interface Report {
  format: ReportFormat;
  version?: string;
  payload?: { [key: string]: JsonValue };
  payload_b64?: string;
}

export interface CrashContext {
  context_revision?: number;
  context_persisted_at?: string;
  identity_epoch?: number;
  collector_report_id?: string;
  installation_id?: string;
  uncertain?: boolean;
}

/** A feature flag / experiment evaluation: the variant name, or the flag's own value. */
export type FlagVariant = string | number | boolean;
/** `{ flag key: variant }` in effect when the event happened (wire-v1 §3.2). */
export type Flags = { [key: string]: FlagVariant };

/** The recorder classes of wire-v1 §9.1. */
export type RecorderClassName = 'navigation' | 'network' | 'operation' | 'dependency' | 'breadcrumb' | 'state' | 'console' | 'interaction';

export interface RecorderClassSummary {
  /** Entries flushed with this event. */
  count: number;
  /** Their size as the recorder accounted it (estimated serialized bytes). */
  bytes: number;
  /** Older entries of the class that had been evicted before the flush. */
  evicted: number;
}

/** What the flight recorder flushed with an error / crash event (wire-v1 §3.1). */
export interface RecorderSummary {
  window_ms: number;
  scope?: 'process' | 'trace';
  classes: { [K in RecorderClassName]?: RecorderClassSummary };
  evicted_exact?: boolean;
  recovered?: boolean;
}

export type SpanKind = 'server' | 'client' | 'internal' | 'producer' | 'consumer';
export type SpanStatus = 'ok' | 'error' | 'unset';

export interface SpanLink {
  trace_id: string;
  span_id: string;
}

export interface Span {
  kind: SpanKind;
  start: string;
  status?: SpanStatus;
  links?: SpanLink[];
}

/** Named ArgusEvent to avoid clashing with the DOM `Event` global. */
export interface ArgusEvent {
  event_id: string;
  kind: EventKind;
  name?: string;
  occurred_at: string;
  monotonic_ms?: number;
  sequence?: number;

  session_id?: string;
  runtime_id?: string;
  process_run_id?: string;
  operation_id?: string;
  subject_id?: string;
  trace_id?: string;
  span_id?: string;
  parent_span_id?: string;
  request_id?: string;

  release?: string;
  dist?: string;
  environment?: string;
  platform?: Platform;
  artifact_set_id?: string;

  level?: Level;
  duration_ms?: number;
  outcome?: Outcome;
  error_code?: string;

  device?: DeviceInfo;
  app?: AppInfo;

  /** Application-chosen grouping key (error | crash). Replaces computed grouping; ≤ 8 parts × 128 chars. */
  fingerprint?: string[];
  attributes?: Attributes;
  /** Flag evaluations in effect (error | crash | session). */
  flags?: Flags;
  /** Account of the flight recorder flushed with this event (error | crash). */
  recorder?: RecorderSummary;

  exception?: Exception;
  report?: Report;
  crash_context?: CrashContext;
  span?: Span;
}

/** Any event field except the per-event identity ones (wire-v1 §2). */
export type BatchDefaults = Partial<Omit<ArgusEvent, 'event_id' | 'kind' | 'name' | 'occurred_at' | 'sequence'>>;

export interface Batch {
  schema_version: typeof SCHEMA_VERSION;
  batch_id: string;
  sent_at?: string;
  sdk: SdkInfo;
  defaults?: BatchDefaults;
  events: ArgusEvent[];
}

export type EventResultStatus = 'accepted' | 'duplicate' | 'rejected' | 'retryable';
export type RejectReason =
  | 'invalid_schema'
  | 'too_large'
  | 'unsupported_kind'
  | 'subject_deleted'
  | 'too_old'
  | 'duplicate_in_batch'
  /** Over the project's per-minute limit (wire-v1 §12). Terminal: a retry would resend the load being shed. */
  | 'quota_exceeded'
  /** Outside the project's server-side sample (wire-v1 §12). Terminal. */
  | 'sampled';
export type RetryableReason = 'quota' | 'backpressure';

export interface EventResult {
  event_id: string | null;
  /** Present when `event_id` was unparsable. */
  index?: number;
  status: EventResultStatus;
  reason?: RejectReason | RetryableReason | (string & {});
  detail?: string;
}

export interface BatchResponse {
  schema_version: number;
  batch_id: string;
  results: EventResult[];
}

/** Fields that may be hoisted into `Batch.defaults` when identical across a batch. */
export const DEFAULTABLE_FIELDS = [
  'release',
  'dist',
  'environment',
  'platform',
  'artifact_set_id',
  'runtime_id',
  'process_run_id',
  'session_id',
  'subject_id',
  'device',
  'app',
] as const satisfies readonly (keyof BatchDefaults)[];

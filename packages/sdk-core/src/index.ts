/**
 * @getargus/core — platform-neutral Argus client. No DOM, no Node built-ins.
 * Platform packages (browser, node, react-native) inject adapters and re-export this facade.
 */
import {
  ArgusClient,
  type ArgusOptions,
  type CaptureOptions,
  type ConsentState,
  type EventInput,
  type OperationHandle,
  type OperationOptions,
  type TrackOptions,
} from './client';
import type { FlushOptions } from './delivery';
import { runInOperation, startOptions, type WithOperationOptions } from './operation';
import type { FlagSource } from './flags';
import type { HealthSnapshot } from './health';
import type { RecorderSnapshot } from './recorder';
import type { FlagVariant, Flags } from './wire';
import { globalSingleton } from './util';

/**
 * The process-wide slot, shared by every copy of this package in the runtime (a global symbol):
 * the client, how often `init` ran, and which copies of the package called it.
 */
interface Slot {
  client: ArgusClient | undefined;
  inits?: number;
  copies?: object[];
}
const slot = (): Slot => globalSingleton('client', () => ({ client: undefined as ArgusClient | undefined }));
/** This copy of the package: two bundles (or two versions) in one runtime are two copies. */
const COPY = {};

/** Creates the process-wide client (replacing and closing a previous one). Never throws. */
export function init(options: ArgusOptions): ArgusClient {
  const s = slot();
  s.inits = (s.inits ?? 0) + 1;
  const copies = (s.copies ??= []);
  if (!copies.includes(COPY)) copies.push(COPY);
  try {
    s.client?.close();
  } catch {
    /* ignore */
  }
  let client: ArgusClient;
  try {
    client = new ArgusClient(options);
  } catch {
    // Misconfiguration must not break the host app: fall back to a disabled client.
    client = new ArgusClient({ enabled: false });
  }
  s.client = client;
  // Only when it says something: a second init replaced the first (and its options).
  if (s.inits > 1) client.setCapability('init_count', s.inits);
  if (copies.length > 1) client.setCapability('sdk_copies', copies.length);
  return client;
}

export function getClient(): ArgusClient | undefined {
  return slot().client;
}

/** Installs an externally constructed client as the process-wide one (tests, custom wiring). */
export function setClient(client: ArgusClient | undefined): void {
  slot().client = client;
}

export function identify(subjectId: string): void {
  slot().client?.identify(subjectId);
}

/** The user's telemetry consent (see `ArgusOptions.consent`). `withheld` drops new events and clears the queue. */
export function setConsent(state: ConsentState): void {
  slot().client?.setConsent(state);
}

/** Logout: clears user scope, bumps the identity epoch and rotates the session. */
export function reset(): void {
  slot().client?.reset();
}

export function track(name: string, attrs?: Record<string, unknown>, opts?: TrackOptions): string | undefined {
  return slot().client?.track(name, attrs, opts);
}

/** Context for a possible later error: held in memory, sent only if an error follows. */
export function breadcrumb(name: string, attrs?: Record<string, unknown>, opts?: Pick<TrackOptions, 'level' | 'operationId'>): void {
  slot().client?.breadcrumb(name, attrs, opts);
}

/**
 * A state change worth knowing before an error: connectivity, a memory warning, app or auth state
 * (never the identity). Held in the flight recorder's `state` class, sent only if an error follows.
 */
export function mark(name: string, attrs?: Record<string, unknown>, opts?: Pick<TrackOptions, 'level'>): void {
  slot().client?.mark(name, attrs, opts);
}

/** Per-class fill, budgets and evictions of the flight recorder, for debugging. */
export function getRecorder(): RecorderSnapshot | undefined {
  return slot().client?.getRecorder();
}

/** Declares the flag / experiment evaluations the user currently has, replacing the previous set. */
export function setFlags(flags: Record<string, unknown>): void {
  slot().client?.setFlags(flags);
}

/** Sets one flag evaluation; `null` / `undefined` removes it. */
export function setFlag(key: string, variant: FlagVariant | null | undefined): void {
  slot().client?.setFlag(key, variant);
}

export function clearFlags(): void {
  slot().client?.clearFlags();
}

/** The evaluations an error captured now would carry. */
export function getFlags(): Flags {
  return slot().client?.getFlags() ?? {};
}

/** Follows a flag provider (`getAll` + optional `onChange`). Returns the function that stops following. */
export function watchFlags(source: FlagSource): () => void {
  return slot().client?.watchFlags(source) ?? (() => {});
}

export function captureException(err: unknown, opts?: CaptureOptions): string | undefined {
  return slot().client?.captureException(err, opts);
}

/** Reports a non-exception condition (alarm, broken invariant) as a stackless error event. */
export function captureMessage(message: string, opts?: Omit<CaptureOptions, 'componentStack' | 'force' | 'fatal'>): string | undefined {
  return slot().client?.captureMessage(message, opts);
}

export function startOperation(name: string, attrs?: Record<string, unknown>, opts?: OperationOptions): OperationHandle {
  const c = slot().client;
  if (c) return c.startOperation(name, attrs, opts);
  return {
    operation_id: '',
    name,
    succeed() {},
    fail() {},
    cancel() {},
    track() {},
    captureException: () => undefined,
  };
}

/**
 * Runs `fn` as one run of the operation `name` and records how it ended: returns / resolves →
 * `<name>.completed`; throws / rejects → `<name>.failed` with `error_code` and the error captured
 * once (`expected` errors are not captured); an `AbortError` → `<name>.cancelled`. `fn` may be sync
 * or async and gets the handle (`op.track` for steps). Its value or error reaches the caller
 * unchanged — same value, same error object, a synchronous throw stays synchronous. Without a
 * client, or with a disabled one, `fn` just runs.
 */
export function withOperation<T>(name: string, fn: (op: OperationHandle) => T, options?: WithOperationOptions): T {
  return runInOperation(startOperation(name, options?.attributes, startOptions(options)), fn, options);
}

export function emit(input: EventInput): string | undefined {
  return slot().client?.emit(input);
}

export function flush(opts?: FlushOptions | number): Promise<boolean> {
  const c = slot().client;
  return c ? c.flush(opts) : Promise.resolve(true);
}

export function getHealth(): Promise<HealthSnapshot | undefined> {
  const c = slot().client;
  return c ? c.getHealth() : Promise.resolve(undefined);
}

export { getDiagnostics, diagnose, diagnosticInput, maskDsn, keyKind, DIAGNOSTICS_SCHEMA } from './diagnostics';
export type { SdkDiagnostics, DiagnosticInput, DiagnosticProblem } from './diagnostics';

export { ArgusClient, CORE_SDK_VERSION, SESSION_FLAGS_EVENT } from './client';
export {
  FlightRecorder,
  RECORDER_CLASSES,
  DEFAULT_RECORDER_BUDGETS,
  SERVER_RECORDER_BUDGETS,
  snapshotAttributes,
  recoveredMeta,
  formatConsoleArgs,
} from './recorder';
export type {
  RecorderClass,
  RecorderBudget,
  RecorderBudgets,
  RecorderOptions,
  RecorderMeta,
  RecorderClassStats,
  RecorderSnapshot,
  RecorderStore,
  RecorderHead,
  PersistedRecorderEntry,
  PersistedRecorderRun,
  ConsoleLike,
} from './recorder';
export { FlagState, openFeatureHook } from './flags';
export type { FlagSource, FlagChange, OpenFeatureHookLike } from './flags';
export { createCompat } from './compat';
export type { CompatApi, CompatScope, CompatContext, CompatBreadcrumb, CompatLevel, CompatInitOptions, CompatUser } from './compat';
export type { ArgusOptions, ConsentState, CaptureOptions, EventInput, OperationHandle, OperationOptions, TrackOptions } from './client';
export { runInOperation, defaultErrorCode } from './operation';
export type { WithOperationOptions } from './operation';
export * from './wire';
export * from './adapters';
export { createIdGenerator, uuidv7, isUuid } from './ids';
export { linkErrorToResponse, linkToRequest, requestOf } from './request-link';
export type { RequestIdentity } from './request-link';
export { MemorySpool, FallbackSpool, SpoolIndex, planPrune, summarizeEvictions } from './memory-spool';
export { DeliveryEngine, DEFAULT_DELIVERY_CONFIG, buildBatch } from './delivery';
export type { DeliveryConfig, DeliveryDeps, FlushOptions } from './delivery';
export { HealthState, healthAttributes } from './health';
export type { HealthSnapshot, CapabilityValue } from './health';
export { fitEvent, priorityOf, maxBytesFor } from './fit';
export {
  scrubEvent,
  scrubAttributes,
  scrubException,
  scrubReportPayload,
  scrubFlags,
  scrubText,
  scrubCodeText,
  normalizeUrl,
  normalizePath,
  stripQuery,
  isSensitiveKey,
  keySegments,
  luhnOk,
  tcknOk,
  REDACTED,
  TRUNCATED,
} from './scrub';
export type { ScrubOptions } from './scrub';
export { parseStack, defaultInApp } from './stack';
export type { StackParseOptions } from './stack';
export { normalizeException, getCaptureId, getCaptureMark, markCaptured, causeChain, addMessageRewriter } from './exception';
export type { CaptureMark, MessageRewriter } from './exception';
export {
  parseTraceparent,
  formatTraceparent,
  generateTraceContext,
  shouldPropagate,
  propagationHeaders,
  originOf,
  hostOf,
} from './trace';
export type { TraceContext, PropagationTarget } from './trace';
export { createFetchTransport, parseDsn, eventsEndpoint, parseRetryAfter, parseBatchResponse, networkErrorCode } from './transport';
export type { Dsn, FetchLike, FetchResponseLike, FetchTransportOptions } from './transport';
export { utf8Length, truncateUtf8, hashToUnit, globalSingleton } from './util';
export type { Unsubscribe } from './util';
export type {
  NativeBridgeModule,
  NativePerformanceModule,
  NativeQueueModule,
  NativeRunInfo,
  NativeContextPatch,
  NativeCaptureHealth,
  NativeDrainedReport,
  NativeAppStartTiming,
  NativePerformanceSample,
} from './native-bridge';

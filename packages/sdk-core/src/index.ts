/**
 * @getargus/core — platform-neutral Argus client. No DOM, no Node built-ins.
 * Platform packages (browser, node, react-native) inject adapters and re-export this facade.
 */
import {
  ArgusClient,
  type ArgusOptions,
  type CaptureOptions,
  type EventInput,
  type OperationHandle,
  type OperationOptions,
  type TrackOptions,
} from './client';
import type { FlushOptions } from './delivery';
import type { HealthSnapshot } from './health';
import { globalSingleton } from './util';

const slot = (): { client: ArgusClient | undefined } =>
  globalSingleton('client', () => ({ client: undefined as ArgusClient | undefined }));

/** Creates the process-wide client (replacing and closing a previous one). Never throws. */
export function init(options: ArgusOptions): ArgusClient {
  const s = slot();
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

export { ArgusClient, CORE_SDK_VERSION } from './client';
export { createCompat } from './compat';
export type { CompatApi, CompatScope, CompatContext, CompatBreadcrumb, CompatLevel, CompatInitOptions, CompatUser } from './compat';
export type { ArgusOptions, CaptureOptions, EventInput, OperationHandle, OperationOptions, TrackOptions } from './client';
export * from './wire';
export * from './adapters';
export { createIdGenerator, uuidv7, isUuid } from './ids';
export { linkErrorToResponse, linkToRequest, requestOf } from './request-link';
export type { RequestIdentity } from './request-link';
export { MemorySpool, FallbackSpool, planPrune, summarizeEvictions } from './memory-spool';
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
export { normalizeException, getCaptureId, getCaptureMark, markCaptured, causeChain } from './exception';
export type { CaptureMark } from './exception';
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
export { createFetchTransport, parseDsn, eventsEndpoint, parseRetryAfter, parseBatchResponse } from './transport';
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

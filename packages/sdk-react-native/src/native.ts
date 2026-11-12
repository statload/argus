/**
 * Bridge to native crash capture (`@argus-sdk/expo`). The native module is optional at runtime:
 * without it JS capture keeps working and health says that native capture is absent.
 *
 * Responsibilities:
 *  - `install` → `getRunInfo` → native `process_run_id` and the embedded build's artifact set;
 *  - mirror session / subject / operation / artifact set / release into the native pre-crash
 *    context (`persistContext`), critical where the caller asked for durability;
 *  - logout: `resetIdentity` is issued before the JS scope is cleared;
 *  - startup: `drainReports` → strip non-wire fields → `ingestPrepared` → `ackReports` ONLY for
 *    event ids the server confirmed (`accepted` / `duplicate`).
 */
import type { ArgusClient, ArgusEvent, PruneOptions, PruneResult, Spool, SpoolRecord, SpoolSize, Unsubscribe } from '@argus-sdk/core';
import { resolveArtifactSetId, type ArtifactSetResolution, type UpdatesInfoLike } from './identity';

/* ------------------------------------------------------ structural native API */

export interface NativeRunInfo {
  process_run_id?: string;
  installation_id?: string | null;
  platform?: string;
  native_capture_installed?: boolean;
  installed_before_js?: boolean;
  artifact_set_id?: string;
  release?: string;
}

export interface NativeContextPatch {
  session_id?: string | null;
  operation_id?: string | null;
  subject_id?: string | null;
  artifact_set_id?: string | null;
  release?: string | null;
}

export interface NativeCaptureHealth {
  platform?: string;
  capabilities?: { [name: string]: boolean | undefined };
  native_capture_installed?: boolean;
  installed_before_js?: boolean;
  pending_report_count?: number;
  crash_store_bytes?: { total?: number };
  counters?: { [name: string]: number };
  last_errors?: unknown[];
  collector?: { name?: string; version?: string };
  api_level?: number;
}

/** A drained report: a wire-v1 crash event fragment plus non-wire bookkeeping fields. */
export interface NativeDrainedReport {
  event_id: string;
  occurred_at: string;
  [key: string]: unknown;
}

/** The surface of `@argus-sdk/expo` that is used (structural; the package is not imported at build time). */
export interface NativeModuleLike {
  isAvailable?(): boolean;
  install(options?: { contextDebounceMs?: number }): Promise<NativeRunInfo>;
  getRunInfo(): Promise<NativeRunInfo>;
  persistContext(context: NativeContextPatch, options?: { critical?: boolean }): Promise<unknown>;
  resetIdentity(): Promise<unknown>;
  drainReports(): Promise<NativeDrainedReport[]>;
  ackReports(ids: string[]): Promise<void>;
  getCaptureHealth(): Promise<NativeCaptureHealth>;
}

/* ------------------------------------------------------------ ACK observation */

/**
 * Spool decorator that reports which records the delivery engine confirmed. Core calls
 * `Spool.ack` exactly for event ids the server answered `accepted` or `duplicate` (terminal
 * rejections and local drops go through `delete`), which makes it the per-event ACK hook.
 */
export class AckObservingSpool implements Spool {
  private readonly listeners = new Set<(ids: string[]) => void>();

  constructor(private readonly inner: Spool) {}

  get kind(): string {
    return this.inner.kind;
  }

  onAck(listener: (ids: string[]) => void): Unsubscribe {
    this.listeners.add(listener);
    return () => void this.listeners.delete(listener);
  }

  put(records: SpoolRecord[]): Promise<void> {
    return this.inner.put(records);
  }
  peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    return this.inner.peekBatch(opts);
  }
  async ack(ids: string[]): Promise<void> {
    try {
      await this.inner.ack(ids);
    } finally {
      // The server confirmed these ids whether or not the local delete worked.
      for (const l of [...this.listeners]) {
        try {
          l(ids);
        } catch {
          /* a listener must not fail the delivery cycle */
        }
      }
    }
  }
  delete(ids: string[]): Promise<void> {
    return this.inner.delete(ids);
  }
  size(): Promise<SpoolSize> {
    return this.inner.size();
  }
  prune(opts: PruneOptions): Promise<PruneResult> {
    return this.inner.prune(opts);
  }
  async close(): Promise<void> {
    await this.inner.close?.();
  }
}

/* ------------------------------------------------------------- crash reports */

/** Every top-level wire-v1 event field a drained report may carry. Anything else is bookkeeping and is dropped. */
const WIRE_FIELDS = [
  'event_id',
  'occurred_at',
  'name',
  'process_run_id',
  'session_id',
  'operation_id',
  'subject_id',
  'release',
  'dist',
  'environment',
  'platform',
  'artifact_set_id',
  'device',
  'app',
  'exception',
  'report',
  'crash_context',
] as const;

/**
 * Drained report → wire-v1 `crash` event. Non-wire fields (`disposition`, `duplicate_of_event_id`,
 * `uncertain_reasons`, `report_trimmed`, …) are stripped. Every report is sent as `kind: "crash"`;
 * the server decides what becomes an issue. Ids stay those of the CRASHED run — nothing of the
 * uploading run is filled in.
 */
export function toCrashEvent(report: NativeDrainedReport, environment?: string): ArgusEvent | undefined {
  if (!report || typeof report !== 'object' || typeof report.event_id !== 'string' || !report.event_id) return undefined;
  if (typeof report.occurred_at !== 'string') return undefined;
  const event: Record<string, unknown> = { kind: 'crash' };
  for (const field of WIRE_FIELDS) {
    const v = report[field];
    if (v !== undefined && v !== null) event[field] = v;
  }
  if (event.report === undefined && event.exception === undefined) return undefined;
  // The exit-info companion of a shipped tombstone: native proved it is the same crash as
  // `duplicate_of_event_id` but the payload does not say so (there is no uncaught-handler match).
  // Tell the server through the payload, so one native crash is not counted twice (wire-v1 §5).
  const dup = report.duplicate_of_event_id;
  const body = event.report as { payload?: Record<string, unknown> } | undefined;
  if (report.disposition === 'duplicate' && typeof dup === 'string' && dup && body && body.payload && typeof body.payload === 'object') {
    const matched = body.payload.matched_uncaught_event_id;
    if (matched === undefined || matched === null) {
      event.report = { ...body, payload: { ...body.payload, matched_event_id: dup } };
    }
  }
  // The environment is a property of the installed app, not of a run.
  if (event.environment === undefined && environment) event.environment = environment;
  return event as unknown as ArgusEvent;
}

/* -------------------------------------------------------------------- bridge */

export interface NativeBridgeDeps {
  module: NativeModuleLike | null | undefined;
  spool: AckObservingSpool | undefined;
  explicitArtifactSetId?: string | undefined;
  injectedArtifactSetId?: string | undefined;
  updates?: UpdatesInfoLike | undefined | null;
  release?: string | undefined;
  environment?: string | undefined;
  contextDebounceMs?: number | undefined;
  /** Drain and send native crash reports. Default true. */
  drainReports?: boolean | undefined;
}

type ContextKey = keyof NativeContextPatch;
const MAX_REMEMBERED_ACKS = 2000;

export class NativeBridge {
  readonly available: boolean;
  /** Native process run of THIS run; stamped on events once known. */
  processRunId: string | undefined;
  platform: string | undefined;
  artifactSet: ArtifactSetResolution;
  /** Resolves when the startup sequence (install → run info → context → drain → health) finished. Never rejects. */
  ready: Promise<void> = Promise.resolve();
  /** Resolves as soon as `install` + `getRunInfo` answered (or failed). Never rejects. */
  runInfoReady: Promise<void> = Promise.resolve();

  private readonly module: NativeModuleLike | undefined;
  private chain: Promise<unknown> = Promise.resolve();
  private inFlight = 0;
  private readonly mirrored: { [K in ContextKey]?: string | null } = {};
  private readonly activeOperations: string[] = [];
  private readonly pending = new Set<string>();
  private readonly acked = new Set<string>();
  private errors = 0;
  private unsubscribeAck: Unsubscribe | undefined;
  private stopped = false;

  constructor(
    private readonly client: ArgusClient,
    private readonly deps: NativeBridgeDeps,
  ) {
    let available = false;
    const m = deps.module;
    if (m && typeof m.install === 'function') {
      try {
        available = typeof m.isAvailable === 'function' ? m.isAvailable() === true : true;
      } catch {
        available = false;
      }
    }
    this.available = available;
    this.module = available ? (m as NativeModuleLike) : undefined;
    // Until native answers, only the explicit / bundle-injected id can be trusted.
    this.artifactSet = resolveArtifactSetId({ explicit: deps.explicitArtifactSetId, injected: deps.injectedArtifactSetId, updates: deps.updates });
    this.publishArtifactSet();
    client.setCapability('native_module', available);
    if (!available) client.setCapability('native_crash_capture', false);
  }

  private publishArtifactSet(): void {
    this.client.setCapability('artifact_set_source', this.artifactSet.source);
  }

  private fail(scope: string): void {
    this.errors++;
    this.client.setCapability('native_bridge_errors', this.errors);
    this.client.setCapability('native_bridge_last_error', scope);
  }

  /**
   * Native calls leave JS in call order; a failed call never blocks the ones after it. When
   * nothing is queued the call is issued synchronously, so e.g. `resetIdentity` is already on
   * its way to native before the caller's next statement runs.
   */
  private enqueue<T>(scope: string, call: (m: NativeModuleLike) => Promise<T>): Promise<T | undefined> {
    const m = this.module;
    if (!m || this.stopped) return Promise.resolve(undefined);
    const invoke = (): Promise<T> => {
      try {
        return Promise.resolve(call(m));
      } catch (e) {
        return Promise.reject(e);
      }
    };
    const started = this.inFlight === 0 ? invoke() : this.chain.then(invoke);
    this.inFlight++;
    const next = started.then(
      (v) => {
        this.inFlight--;
        return v;
      },
      () => {
        this.inFlight--;
        this.fail(scope);
        return undefined;
      },
    );
    this.chain = next;
    return next;
  }

  /** Startup sequence. Safe to call when the module is unavailable. */
  start(): Promise<void> {
    if (!this.module) return this.ready;
    const spool = this.deps.spool;
    if (spool) this.unsubscribeAck = spool.onAck((ids) => this.onServerAck(ids));
    this.runInfoReady = (async () => {
      const installOpts = typeof this.deps.contextDebounceMs === 'number' ? { contextDebounceMs: this.deps.contextDebounceMs } : {};
      const installed = await this.enqueue('install', (m) => m.install(installOpts));
      const info = (await this.enqueue('run_info', (m) => m.getRunInfo())) ?? installed;
      if (info) {
        if (typeof info.process_run_id === 'string' && info.process_run_id) this.processRunId = info.process_run_id;
        if (typeof info.platform === 'string') this.platform = info.platform;
        this.artifactSet = resolveArtifactSetId({
          explicit: this.deps.explicitArtifactSetId,
          injected: this.deps.injectedArtifactSetId,
          nativeArtifactSetId: info.artifact_set_id,
          updates: this.deps.updates,
        });
        this.publishArtifactSet();
      }
    })().catch(() => this.fail('start'));
    this.ready = (async () => {
      await this.runInfoReady;
      // The JS artifact set wins over the embedded build's id for crashes of THIS run (OTA).
      const initial: NativeContextPatch = {};
      if (this.artifactSet.artifactSetId && this.artifactSet.source !== 'native') initial.artifact_set_id = this.artifactSet.artifactSetId;
      if (this.deps.release) initial.release = this.deps.release;
      const session = this.client.getSessionId();
      if (session) initial.session_id = session;
      const subject = this.client.getSubjectId();
      if (subject) initial.subject_id = subject;
      // Durable, not debounced: a crash in the first moments after start must already know its
      // session and build. This is one small write per process start.
      await this.mirror(initial, true);
      if (this.deps.drainReports !== false) await this.drain();
      await this.refreshHealth();
    })().catch(() => this.fail('start'));
    return this.ready;
  }

  /* ------------------------------------------------------------ context mirror */

  /** Sends only what changed (or everything given when `critical`, to obtain the durability promise). */
  mirror(patch: NativeContextPatch, critical = false): Promise<boolean> {
    if (!this.module) return Promise.resolve(false);
    const out: NativeContextPatch = {};
    let changed = false;
    for (const key of Object.keys(patch) as ContextKey[]) {
      const value = patch[key];
      if (value === undefined) continue;
      const normalized = value === '' ? null : value;
      const known = this.mirrored[key];
      if (known === normalized || (known === undefined && normalized === null)) {
        if (critical && normalized !== null) out[key] = normalized;
        continue;
      }
      out[key] = normalized;
      this.mirrored[key] = normalized;
      changed = true;
    }
    if (!changed && !(critical && Object.keys(out).length > 0)) return Promise.resolve(true);
    return this.enqueue('persist_context', (m) => m.persistContext(out, critical ? { critical: true } : {})).then((r) => r !== undefined);
  }

  /** Called for every event built by the client: keeps session and subject in sync without core hooks. */
  observeEvent(event: ArgusEvent): void {
    if (!this.module) return;
    try {
      const patch: NativeContextPatch = {};
      // Server-side ambient contexts do not exist in RN: the event's session is the product session.
      let critical = false;
      if (event.session_id && event.session_id !== this.mirrored.session_id) {
        // A new session is rare (start, 30 min inactivity) and losing it detaches a crash from
        // everything the user did: write it durably.
        patch.session_id = event.session_id;
        critical = true;
      }
      const subject = this.client.getSubjectId() ?? null;
      const known = this.mirrored.subject_id ?? null;
      if (subject !== known) {
        patch.subject_id = subject;
        critical = true;
      }
      if (Object.keys(patch).length > 0) void this.mirror(patch, critical);
    } catch {
      this.fail('observe');
    }
  }

  /** `identify`: identity changes are always durable before the promise resolves. */
  identified(subjectId: string): Promise<boolean> {
    const patch: NativeContextPatch = { subject_id: subjectId };
    const session = this.client.getSessionId();
    if (session) patch.session_id = session;
    return this.mirror(patch, true);
  }

  operationStarted(operationId: string, critical: boolean): Promise<boolean> {
    if (!operationId) return Promise.resolve(false);
    this.activeOperations.push(operationId);
    return this.mirror({ operation_id: operationId }, critical);
  }

  operationFinished(operationId: string): void {
    const i = this.activeOperations.lastIndexOf(operationId);
    if (i === -1) return;
    this.activeOperations.splice(i, 1);
    // The most recently started operation that is still running, or none.
    void this.mirror({ operation_id: this.activeOperations[this.activeOperations.length - 1] ?? null });
  }

  /**
   * Logout. MUST be called before the JS scope is cleared: the native identity epoch is advanced
   * (and subject / session / operation cleared natively) ahead of any context written afterwards.
   */
  resetIdentity(): Promise<boolean> {
    if (!this.module) return Promise.resolve(false);
    this.activeOperations.length = 0;
    this.mirrored.subject_id = null;
    this.mirrored.session_id = null;
    this.mirrored.operation_id = null;
    return this.enqueue('reset_identity', (m) => m.resetIdentity()).then((r) => r !== undefined);
  }

  /* -------------------------------------------------------------- crash drain */

  /** Reports of previous runs → crash events. Returns how many were handed to the delivery engine. */
  async drain(): Promise<number> {
    const reports = await this.enqueue('drain', (m) => m.drainReports());
    if (!Array.isArray(reports)) return 0;
    let ingested = 0;
    const alreadyConfirmed: string[] = [];
    for (const report of reports) {
      const event = toCrashEvent(report, this.deps.environment);
      if (!event) {
        this.client.health.drop('native_report_invalid');
        continue;
      }
      if (this.acked.has(event.event_id)) {
        // Confirmed earlier in this run (it was still in the durable spool): only the native ACK is missing.
        alreadyConfirmed.push(event.event_id);
        continue;
      }
      this.pending.add(event.event_id);
      this.client.ingestPrepared(event);
      ingested++;
    }
    if (alreadyConfirmed.length > 0) void this.ackNative(alreadyConfirmed);
    if (ingested > 0) void this.client.flush();
    return ingested;
  }

  private onServerAck(ids: string[]): void {
    const mine: string[] = [];
    for (const id of ids) {
      if (this.pending.delete(id)) mine.push(id);
      else if (this.acked.size < MAX_REMEMBERED_ACKS) this.acked.add(id);
    }
    if (mine.length > 0) void this.ackNative(mine);
  }

  private async ackNative(ids: string[]): Promise<void> {
    // A failed native ACK leaves the report on the device; it is drained again on the next start
    // with the same event_id, the server answers `duplicate`, and the ACK is retried.
    await this.enqueue('ack_reports', (m) => m.ackReports(ids));
    await this.refreshHealth();
  }

  /* -------------------------------------------------------------------- health */

  /** Merges `getCaptureHealth()` into `sdk.health` capabilities. */
  async refreshHealth(): Promise<void> {
    const h = await this.enqueue('capture_health', (m) => m.getCaptureHealth());
    if (!h || typeof h !== 'object') return;
    const cap = (name: string, value: unknown): void => {
      if (typeof value === 'boolean' || typeof value === 'number' || typeof value === 'string') this.client.setCapability(name, value);
    };
    cap('native_crash_capture', h.native_capture_installed === true);
    cap('native_installed_before_js', h.installed_before_js);
    cap('native_platform', h.platform);
    for (const name of Object.keys(h.capabilities ?? {})) cap(`native_${name}`, h.capabilities![name]);
    cap('native_pending_reports', h.pending_report_count);
    cap('native_crash_store_bytes', h.crash_store_bytes?.total);
    cap('native_error_count', Array.isArray(h.last_errors) ? h.last_errors.length : undefined);
    if (h.collector?.name) cap('native_collector', `${h.collector.name}@${h.collector.version ?? '?'}`);
    cap('native_api_level', h.api_level);
  }

  stop(): void {
    this.stopped = true;
    this.unsubscribeAck?.();
    this.unsubscribeAck = undefined;
  }
}

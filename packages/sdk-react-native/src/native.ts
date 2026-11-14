/**
 * Bridge to native crash capture (`@getargus/expo`). The native module is optional at runtime:
 * without it JS capture keeps working and health says that native capture is absent.
 *
 * Responsibilities:
 *  - `install` → `getRunInfo` → native `process_run_id` and the embedded build's artifact set;
 *  - mirror session / subject / operation / artifact set / release into the native pre-crash
 *    context (`persistContext`), critical where the caller asked for durability;
 *  - logout: `resetIdentity` is issued before the JS scope is cleared;
 *  - startup: `drainReports` → strip non-wire fields → `ingestPrepared` → `ackReports` ONLY for
 *    event ids the server confirmed (`accepted` / `duplicate`);
 *  - pre-crash context: the flight recorder and the flag evaluations of the run that died are
 *    read back from the recorder store (keyed by the native `process_run_id`) and travel with
 *    its crash report — the entries ahead of it, `flags` and `recorder` on it.
 */
import type {
  ArgusClient,
  ArgusEvent,
  NativeBridgeModule as NativeModuleLike,
  NativeContextPatch,
  NativeDrainedReport,
  PruneOptions,
  PruneResult,
  Spool,
  SpoolRecord,
  SpoolSize,
  Unsubscribe,
} from '@getargus/core';
import { resolveArtifactSetId, type ArtifactSetResolution, type UpdatesInfoLike } from './identity';

/* ------------------------------------------------------ structural native API */

// The contract lives in core (`native-bridge.ts`), where `@getargus/expo` is checked against the
// same definition. The names below are this package's long-standing aliases.
export type {
  NativeRunInfo,
  NativeContextPatch,
  NativeCaptureHealth,
  NativeDrainedReport,
  NativeBridgeModule as NativeModuleLike,
} from '@getargus/core';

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
  async clear(): Promise<number> {
    if (this.inner.clear) return this.inner.clear();
    const res = await this.inner.prune({ now: Date.now(), maxBytes: 0, maxEvents: 0 });
    return Object.values(res.evicted).reduce((n, v) => n + v, res.expired);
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
  'flags',
  'recorder',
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
  // The contract names two fields; everything else is read as untyped data.
  const fields = report as unknown as Record<string, unknown>;
  const event: Record<string, unknown> = { kind: 'crash' };
  for (const field of WIRE_FIELDS) {
    const v = fields[field];
    if (v !== undefined && v !== null) event[field] = v;
  }
  if (event.report === undefined && event.exception === undefined) return undefined;
  // The exit-info companion of a shipped tombstone: native proved it is the same crash as
  // `duplicate_of_event_id` but the payload does not say so (there is no uncaught-handler match).
  // Tell the server through the payload, so one native crash is not counted twice (wire-v1 §5).
  const dup = fields.duplicate_of_event_id;
  const body = event.report as { payload?: Record<string, unknown> } | undefined;
  if (fields.disposition === 'duplicate' && typeof dup === 'string' && dup && body && body.payload && typeof body.payload === 'object') {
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
  /**
   * The APP's `beforeSend` (not the SDK's wrapper around it, which stamps values of the current
   * run). Applied to every drained report before it is spooled; see `applyBeforeSend`.
   */
  beforeSend?: ((event: ArgusEvent) => ArgusEvent | null) | undefined;
  /** Consent at `init` (default granted): handed to native code before the first drain. */
  consent?: 'granted' | 'withheld' | undefined;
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
  /** Native loss counters as last turned into drops (they are monotonic per process). */
  private readonly nativeLosses = new Map<string, number>();
  /** Crash event id → the run whose stored recorder travelled with it; forgotten once the server has both. */
  private readonly contextRuns = new Map<string, string>();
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
        if (typeof info.process_run_id === 'string' && info.process_run_id) {
          this.processRunId = info.process_run_id;
          // From here on the recorder of THIS run is written under the id native code will put
          // on its crash report.
          this.client.setRecorderRun(info.process_run_id);
        }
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
      // Before the drain: native code deletes, instead of handing out, the reports that must not
      // be sent (consent withheld now, or when their run ended). Only when the app uses consent,
      // so a module that predates it sees no new call.
      if (this.deps.consent !== undefined) await this.setConsent(this.deps.consent === 'granted');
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

  /**
   * Persists the consent natively (for this run and for the next launches, before JavaScript).
   * Resolves false when the module has no consent support: then only JavaScript applies it.
   */
  setConsent(granted: boolean): Promise<boolean> {
    const m = this.module;
    if (!m || typeof m.setConsent !== 'function') return Promise.resolve(false);
    return this.enqueue('set_consent', (mod) => mod.setConsent!(granted)).then((r) => r !== undefined);
  }

  /* -------------------------------------------------------------- crash drain */

  /** Reports of previous runs → crash events. Returns how many were handed to the delivery engine. */
  async drain(): Promise<number> {
    const reports = await this.enqueue('drain', (m) => m.drainReports());
    if (!Array.isArray(reports)) return 0;
    let ingested = 0;
    const alreadyConfirmed: string[] = [];
    const stored = new Set(await this.client.recorderRuns());
    /** Runs whose recorder entries already travel with a report of this drain. */
    const attached = new Set<string>();
    const referenced = new Set<string>();
    // A run can have several reports (Android: the uncaught record and its exit-info companion).
    // The entries go with the one that is the crash; the others only get the flags.
    const primary = new Map<string, string>();
    for (const wanted of ['crash', undefined]) {
      for (const report of reports) {
        const r = report as unknown as { process_run_id?: unknown; disposition?: unknown; event_id?: unknown };
        if (typeof r.process_run_id !== 'string' || typeof r.event_id !== 'string' || primary.has(r.process_run_id)) continue;
        if (wanted === undefined || r.disposition === wanted) primary.set(r.process_run_id, r.event_id);
      }
    }
    for (const report of reports) {
      const event = toCrashEvent(report, this.deps.environment);
      if (!event) {
        this.client.health.drop('native_report_invalid');
        continue;
      }
      let context: ArgusEvent[] | undefined;
      const run = event.process_run_id;
      if (run && stored.has(run)) {
        referenced.add(run);
        const at = Date.parse(event.occurred_at);
        const found = await this.client.recoverRecorder(run, Number.isFinite(at) ? at : Date.now());
        if (found) {
          // What native code persisted wins; the store only fills what the report does not have.
          if (found.flags && event.flags === undefined) event.flags = found.flags;
          if (primary.get(run) === event.event_id && !attached.has(run)) {
            attached.add(run);
            event.recorder = found.recorder;
            context = found.entries;
            this.contextRuns.set(event.event_id, run);
          }
        }
      }
      if (this.acked.has(event.event_id)) {
        // Confirmed earlier in this run (it was still in the durable spool): only the native ACK is missing.
        alreadyConfirmed.push(event.event_id);
        continue;
      }
      const out = this.applyBeforeSend(event);
      if (!out) {
        // The app decided this report must not leave the device. That decision is terminal: the
        // report is deleted natively too, or it would be drained and judged again on every start.
        this.client.health.drop('before_send');
        alreadyConfirmed.push(event.event_id);
        continue;
      }
      this.pending.add(out.event_id);
      this.client.ingestPrepared(out, context);
      ingested++;
    }
    // A run with no report ended without a crash (or its report is gone): its recorder is of no
    // use to anyone. Runs with a report are kept until the server confirmed the report.
    for (const run of stored) {
      if (!referenced.has(run)) void this.client.forgetRecorderRun(run);
    }
    for (const id of alreadyConfirmed) this.forgetContext(id);
    if (alreadyConfirmed.length > 0) void this.ackNative(alreadyConfirmed);
    if (ingested > 0) void this.client.flush();
    return ingested;
  }

  /**
   * The app's `beforeSend` for a crash event, with the contract of JS events: `null` drops, a
   * throw sends the event as it was (a broken hook must not cost a crash), and the result is still
   * scrubbed by the SDK afterwards. What the hook cannot change is what the report IS: its
   * `event_id` (dedup key, and the key of the native ACK), `kind` and `occurred_at` are put back,
   * and a result without `report` and `exception` is not a crash event — the original is sent.
   */
  private applyBeforeSend(event: ArgusEvent): ArgusEvent | null {
    const hook = this.deps.beforeSend;
    if (!hook) return event;
    const { event_id, kind, occurred_at } = event;
    let pristine: ArgusEvent;
    try {
      // The hook may edit in place; keep what a failing hook must fall back to.
      pristine = JSON.parse(JSON.stringify(event)) as ArgusEvent;
    } catch {
      return event; // not serialisable: it could not be sent anyway, core will reject it
    }
    let out: ArgusEvent | null;
    try {
      out = hook(event);
    } catch {
      this.client.health.sdkError();
      return pristine;
    }
    if (out === null || out === undefined) return null;
    if (typeof out !== 'object' || (out.report === undefined && out.exception === undefined)) {
      this.client.health.sdkError();
      return pristine;
    }
    return { ...out, event_id, kind, occurred_at };
  }

  private forgetContext(eventId: string): void {
    const run = this.contextRuns.get(eventId);
    if (run === undefined) return;
    this.contextRuns.delete(eventId);
    void this.client.forgetRecorderRun(run);
  }

  private onServerAck(ids: string[]): void {
    const mine: string[] = [];
    for (const id of ids) {
      if (this.pending.delete(id)) {
        mine.push(id);
        // The crash and the context spooled ahead of it are on the server: the copy can go.
        this.forgetContext(id);
      } else if (this.acked.size < MAX_REMEMBERED_ACKS) this.acked.add(id);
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
    const capabilities = (h.capabilities ?? {}) as Record<string, unknown>;
    for (const name of Object.keys(capabilities)) cap(`native_${name}`, capabilities[name]);
    cap('native_pending_reports', h.pending_report_count);
    cap('native_crash_store_bytes', h.crash_store_bytes?.total);
    cap('native_error_count', Array.isArray(h.last_errors) ? h.last_errors.length : undefined);
    if (h.collector?.name) cap('native_collector', `${h.collector.name}@${h.collector.version ?? '?'}`);
    cap('native_api_level', h.api_level);
    this.countNativeLosses(h.counters);
    if (h.core) {
      // The Rust mobile core (ADR 0009): whether this binary has it, and what it did on this launch.
      cap('native_core', h.core.available === true);
      cap('native_core_moved_reports', h.core.moved_reports);
      if (typeof h.core.last_error === 'string' && h.core.last_error) cap('native_core_error', h.core.last_error.slice(0, 120));
    }
  }

  /**
   * Reports native code removed without sending them count as drops: the server's coverage reads
   * only `dropped`, so a loss known here and missing there would read as complete data. Only the
   * increase since the last refresh is added. Everything else in `counters` is bookkeeping (pruned
   * runs, ignored exit reasons, ACKs of unknown ids), not a lost event.
   */
  private countNativeLosses(counters: unknown): void {
    if (!counters || typeof counters !== 'object') return;
    for (const [key, value] of Object.entries(counters as Record<string, unknown>)) {
      const reason = nativeLossReason(key);
      if (!reason || typeof value !== 'number' || !Number.isFinite(value)) continue;
      const before = this.nativeLosses.get(key) ?? 0;
      if (value > before) this.client.health.drop(reason, Math.floor(value - before));
      this.nativeLosses.set(key, Math.max(before, value));
    }
  }

  stop(): void {
    this.stopped = true;
    this.unsubscribeAck?.();
    this.unsubscribeAck = undefined;
  }
}

/**
 * The drop reason of a native capture counter that means a report was lost, else undefined:
 * `core_report_dropped:<reason>` (the core refused a report for good), the Android exit-info store
 * over its quota or unreadable, an uncaught-exception record quarantined as unreadable, and
 * reports deleted because consent was withheld.
 */
export function nativeLossReason(counter: string): string | undefined {
  const token = (s: string): string => s.toLowerCase().replace(/[^a-z0-9_]/g, '_').slice(0, 40) || 'unknown';
  if (counter.startsWith('core_report_dropped:')) return `native_report_dropped:${token(counter.slice('core_report_dropped:'.length))}`;
  if (counter === 'exit_report_dropped_quota') return 'native_report_dropped:quota';
  if (counter === 'exit_report_corrupt') return 'native_report_dropped:corrupt';
  if (counter.startsWith('uncaught_record_')) return `native_report_dropped:uncaught_${token(counter.slice('uncaught_record_'.length))}`;
  if (counter === 'consent_report_deleted') return 'consent';
  return undefined;
}

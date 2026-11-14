import {
  createSystemClock,
  createSystemTimers,
  type Clock,
  type ContextProvider,
  type FlushLock,
  type IdGenerator,
  type Lifecycle,
  type PersistedSession,
  type SessionStore,
  type Spool,
  type Timers,
  type Transport,
} from './adapters';
import { DEFAULT_DELIVERY_CONFIG, DeliveryEngine, type DeliveryConfig, type FlushOptions } from './delivery';
import { causeChain, getCaptureMark, markCaptured, normalizeException } from './exception';
import { FlagState, type FlagSource } from './flags';
import { HealthState, healthAttributes, type CapabilityValue, type HealthSnapshot } from './health';
import { createIdGenerator } from './ids';
import { MemorySpool } from './memory-spool';
import {
  DEFAULT_RECORDER_BUDGETS,
  FlightRecorder,
  RECORDER_CLASSES,
  RECORDER_EAGER_SCRUB_BYTES,
  SERVER_RECORDER_BUDGETS,
  captureConsole,
  classOfEvent,
  estimateEntryBytes,
  recoveredMeta,
  resolveBudgets,
  snapshotAttributes,
  type ConsoleLike,
  type RecorderClass,
  type RecorderEntry,
  type RecorderHead,
  type RecorderMeta,
  type RecorderOptions,
  type RecorderSnapshot,
} from './recorder';
import { RecorderPersister } from './recorder-persist';
import { requestOf } from './request-link';
import { trpcClientCall } from './trpc-client';
import { scrubEvent, type ScrubOptions } from './scrub';
import type { StackParseOptions } from './stack';
import { formatTraceparent, shouldPropagate, type PropagationTarget, type TraceContext } from './trace';
import { createFetchTransport, eventsEndpoint, parseDsn, type FetchLike } from './transport';
import { hashToUnit, utf8Length, type Unsubscribe } from './util';
import {
  LIMITS,
  type AppInfo,
  type ArgusEvent,
  type DeviceInfo,
  type EventKind,
  type FlagVariant,
  type Flags,
  type Level,
  type Mechanism,
  type Outcome,
  type Platform,
  type SdkInfo,
  type Span,
} from './wire';

export const CORE_SDK_VERSION = '0.6.0';

/** Session event that declares a flag set which changed after the session started (wire-v1 §3.2). */
export const SESSION_FLAGS_EVENT = 'session.flags';
/** One event for a burst of flag changes. */
const FLAG_EXPOSURE_DEBOUNCE_MS = 1000;
/** A provider that changes flags all the time must not turn into traffic. */
const MAX_FLAG_EXPOSURES_PER_SESSION = 20;
/** An error takes a health report along at most this often (so a short session is not silent). */
const HEALTH_WITH_ERROR_MS = 60_000;

/** The user's decision about telemetry; see `ArgusOptions.consent`. */
export type ConsentState = 'granted' | 'withheld';

export interface ArgusOptions {
  /** `https://<ingest key>@<host>[:port]`. Alternatively pass `endpoint` + `ingestKey`, or a custom `transport`. */
  dsn?: string;
  /** Base URL (`https://host`), used with `ingestKey`. */
  endpoint?: string;
  ingestKey?: string;
  /** Default true. When false every API is a no-op. */
  enabled?: boolean;
  /**
   * The user's telemetry consent. Default `granted` (the behaviour without a consent flow).
   * `withheld`: every event is dropped before the queue (health counts `consent`) and nothing
   * already queued is sent; change it at run time with `setConsent`. Pass the stored decision
   * here, at `init`: an event captured while consent is withheld is never sent later.
   */
  consent?: ConsentState;

  release?: string;
  dist?: string;
  environment?: string;
  platform?: Platform;
  /** Exact build/OTA artifact identity (artifacts-v1). */
  artifactSetId?: string;
  device?: DeviceInfo;
  app?: AppInfo;
  /** Native process run (mobile) / OS process (node). */
  processRunId?: string;
  sdk?: SdkInfo;

  /** Session-based deterministic sample rate for non-error telemetry, 0..1. Errors are always sent. Default 1. */
  sampleRate?: number;
  /** Product sessions with inactivity timeout. Default true (servers pass false and use ambient context). */
  sessions?: boolean;
  sessionTimeoutMs?: number;
  /**
   * The flight recorder: what is kept in memory for a possible later error, per record class, and
   * whether it is mirrored to a store (wire-v1 §9.1).
   */
  recorder?: RecorderOptions;
  /**
   * One cap for the whole recorder, as before it had classes: any class may use all of it.
   * Prefer `recorder`. `0` switches the recorder off.
   */
  ringSize?: number;
  /**
   * What an error takes out of the recorder. `process` (default): everything — right for one user
   * per runtime (browser, mobile). `trace`: only entries of the error's own trace plus entries that
   * have no trace — right for servers, where many requests share the process.
   */
  ringScope?: 'process' | 'trace';
  /**
   * Report flag evaluations of sessions that have no error: the current set travels on
   * `session.start`, and a change later in the session sends one `session.flags` event. This is
   * the denominator of the flag correlation ("how many sessions had this variant at all").
   * Default true; without sessions there is nothing to report.
   */
  flagExposure?: boolean;
  scrub?: ScrubOptions;
  /** Last chance to drop (return null) or edit an event. Runs before scrubbing; must be fast and must not throw. */
  beforeSend?: (event: ArgusEvent) => ArgusEvent | null;
  stack?: StackParseOptions;
  /** First-party origins that receive `traceparent`. Default none. */
  tracePropagationTargets?: PropagationTarget[];
  /**
   * Periodic `sdk.health` emission when counters changed. 0 disables (also the report that goes
   * with the first error of a session). Default 5 min.
   */
  healthIntervalMs?: number;
  /**
   * Debug mode: logs (console.warn, or this function) why the SDK is disabled and every delivery
   * failure whose reason changed, as one short line with a code. Never logs events, keys or URLs.
   * `getDiagnostics()` gives the cause and the fix for each.
   */
  debug?: boolean | ((message: string) => void);
  delivery?: Partial<DeliveryConfig>;

  // --- platform adapters -------------------------------------------------
  spool?: Spool;
  transport?: Transport;
  clock?: Clock;
  timers?: Timers;
  ids?: IdGenerator;
  lifecycle?: Lifecycle;
  sessionStore?: SessionStore;
  contextProvider?: ContextProvider;
  flushLock?: FlushLock;
  random?: () => number;
  /** Un-instrumented fetch for the default transport. Defaults to `globalThis.fetch` at init time. */
  fetch?: FetchLike;
  gzip?: (body: string) => Promise<Uint8Array | undefined>;
}

/** Low-level event input used by collectors (network, navigation, lifecycle, spans). */
export interface EventInput {
  kind: EventKind;
  name?: string;
  level?: Level;
  attributes?: Record<string, unknown>;
  duration_ms?: number;
  outcome?: Outcome;
  error_code?: string;
  operation_id?: string;
  subject_id?: string;
  session_id?: string;
  trace_id?: string;
  span_id?: string;
  parent_span_id?: string;
  request_id?: string;
  span?: Span;
  exception?: ArgusEvent['exception'];
  fingerprint?: string[];
  /** Flag evaluations of this event only, over the client's set (error | crash | session events). */
  flags?: Record<string, unknown>;
  /** Override the event time (ms since epoch), e.g. for a span that started earlier. */
  occurredAtMs?: number;
  /** Do not attach any subject (used when the identity changed while the work was in flight). */
  omitSubject?: boolean;
  /**
   * Overrides sampling for this one event. `always`: sent whatever the sample rate says (a failed
   * or slow dependency call). `ring`: never sent by itself — it waits in the flight recorder's
   * `dependency` class and travels only with an error that follows (a successful dependency
   * call: high volume, useful only as context). The class has its own budget, so these events
   * cannot evict breadcrumbs or operations; aging out of it is not counted as a drop.
   */
  delivery?: 'always' | 'ring';
}

export interface TrackOptions {
  level?: Level;
  operationId?: string;
  outcome?: Outcome;
  errorCode?: string;
  durationMs?: number;
}

export interface CaptureOptions {
  mechanism?: Mechanism;
  /** Default true for explicit captures. */
  handled?: boolean;
  fatal?: boolean;
  level?: Level;
  name?: string;
  attributes?: Record<string, unknown>;
  componentStack?: string;
  operationId?: string;
  errorCode?: string;
  /**
   * Grouping key chosen by the application. Replaces computed grouping: use it for alarms that
   * must stay one issue whatever their text says. Never put personal data in it.
   */
  fingerprint?: string[];
  /**
   * Flag evaluations for this error, merged over the client's set. For servers, where flags are
   * evaluated per request and a process-wide `setFlags` would be wrong.
   */
  flags?: Record<string, unknown>;
  /** Share a capture id decided elsewhere (e.g. propagated from another layer). */
  captureId?: string;
  traceId?: string;
  spanId?: string;
  parentSpanId?: string;
  requestId?: string;
  /**
   * The `Response` (or XHR) this error was made from, when the error object does not already
   * reference it: the event then carries that request's trace and span id, which is what lets
   * the server prove the link instead of guessing it from time. See `linkErrorToResponse`.
   * Ignored when `traceId` / `spanId` are given.
   */
  response?: unknown;
  /**
   * Build an event even if this throwable was already captured (it keeps the SAME capture id so
   * the server can collapse the two observations). Reserved for the fatal path, where the
   * earlier in-memory report may die with the process.
   */
  force?: boolean;
}

export interface OperationOptions {
  /**
   * A business flow that must not fail silently (checkout, payment, sign-up). The operation's
   * events carry `attributes.critical = true`, so the server can list the critical flows an
   * error affected by name.
   */
  critical?: boolean;
}

export interface OperationHandle {
  readonly operation_id: string;
  readonly name: string;
  /** Emits `<name>.completed` with `outcome: ok` and `duration_ms`. */
  succeed(attrs?: Record<string, unknown>): void;
  /** Emits `<name>.failed` with `outcome: error`; `err` is captured once and linked by operation id. */
  fail(errorCode?: string, err?: unknown, attrs?: Record<string, unknown>): void;
  /** Emits `<name>.cancelled` with `outcome: cancelled`. */
  cancel(attrs?: Record<string, unknown>): void;
  /** Domain event inside this operation. */
  track(name: string, attrs?: Record<string, unknown>, opts?: TrackOptions): void;
  captureException(err: unknown, opts?: CaptureOptions): string | undefined;
}

const NOOP_OPERATION = (name: string): OperationHandle => ({
  operation_id: '',
  name,
  succeed() {},
  fail() {},
  cancel() {},
  track() {},
  captureException: () => undefined,
});

export class ArgusClient {
  readonly ids: IdGenerator;
  readonly clock: Clock;
  readonly health = new HealthState();
  readonly runtimeId: string;
  readonly enabled: boolean;
  /** Ingest URL; collectors must never instrument requests to it. */
  readonly ingestUrl: string | undefined;
  readonly options: Readonly<ArgusOptions>;
  /**
   * Why `enabled` is false: `disabled` (enabled: false), `no_dsn` (neither dsn nor endpoint +
   * ingestKey nor a transport), `invalid_dsn`, `no_fetch` (no fetch in this runtime).
   */
  readonly disabledReason: 'disabled' | 'no_dsn' | 'invalid_dsn' | 'no_fetch' | undefined;

  private readonly timers: Timers;
  private readonly spool: Spool;
  private readonly engine: DeliveryEngine | undefined;
  private readonly sessionStore: SessionStore | undefined;
  private readonly unsubscribe: Unsubscribe[] = [];
  /** What platform packages and the delivery engine install while the client is active; see `whenActive`. */
  private readonly installs: { install: () => Unsubscribe | void; undo?: Unsubscribe | void }[] = [];
  private readonly recorder: FlightRecorder;
  private readonly persister: RecorderPersister | undefined;
  /** Entries the application's `beforeSend` dropped: the hook is not asked twice. */
  private readonly dropped = new WeakSet<RecorderEntry>();
  private readonly flagState = new FlagState();
  private readonly flagExposure: boolean;
  private flagExposureTimer: unknown;
  /** `session.flags` events sent in the current session. */
  private flagExposures = 0;
  private readonly sampleRate: number;
  private readonly sessionsEnabled: boolean;
  private readonly sessionTimeoutMs: number;

  private sequence = 0;
  private consent: ConsentState = 'granted';
  private subjectId: string | undefined;
  private identityEpoch = 0;
  private session: PersistedSession | undefined;
  private sessionSampled = true;
  private sessionSavedAt = 0;
  private healthTimer: unknown;
  private healthRevision = -1;
  private healthWithErrorAt = -Infinity;
  private closed = false;

  constructor(options: ArgusOptions) {
    this.options = options;
    this.clock = options.clock ?? createSystemClock();
    this.timers = options.timers ?? createSystemTimers();
    this.ids = options.ids ?? createIdGenerator({ now: () => this.clock.now() });
    this.health.now = () => this.clock.now();
    this.runtimeId = this.ids.uuid();
    this.spool = options.spool ?? new MemorySpool();
    this.sessionStore = options.sessionStore;
    const legacyRing = typeof options.ringSize === 'number' && Number.isFinite(options.ringSize) ? Math.max(0, Math.floor(options.ringSize)) : undefined;
    const scope = options.ringScope === 'trace' ? 'trace' : 'process';
    const base = scope === 'trace' ? SERVER_RECORDER_BUDGETS : DEFAULT_RECORDER_BUDGETS;
    const { budgets, maxEntries } = resolveBudgets(base, options.recorder, legacyRing);
    this.recorder = new FlightRecorder(budgets, maxEntries, scope);
    this.flagExposure = options.flagExposure !== false;
    if (options.consent === 'withheld') this.consent = 'withheld';
    this.sampleRate = Math.min(1, Math.max(0, options.sampleRate ?? 1));
    this.sessionsEnabled = options.sessions !== false;
    this.sessionTimeoutMs = options.sessionTimeoutMs ?? LIMITS.SESSION_TIMEOUT_MS;

    let transport = options.transport;
    let ingestUrl: string | undefined;
    let reason: ArgusClient['disabledReason'];
    if (!transport) {
      let base = options.endpoint;
      let key = options.ingestKey;
      if (options.dsn) {
        try {
          const dsn = parseDsn(options.dsn);
          base = dsn.base;
          key = dsn.key;
        } catch {
          this.health.sdkError();
          reason = 'invalid_dsn';
        }
      }
      const fetchImpl = options.fetch ?? (globalThis as { fetch?: FetchLike }).fetch;
      reason ??= !base || !key ? 'no_dsn' : typeof fetchImpl !== 'function' ? 'no_fetch' : undefined;
      if (base && key && typeof fetchImpl === 'function') {
        ingestUrl = eventsEndpoint(base);
        const bound = options.fetch ?? fetchImpl.bind(globalThis);
        const transportOpts = { endpoint: ingestUrl, ingestKey: key, fetch: bound, now: () => this.clock.now() };
        transport = createFetchTransport(options.gzip ? { ...transportOpts, gzip: options.gzip } : transportOpts);
      }
    } else if (options.endpoint) {
      ingestUrl = eventsEndpoint(options.endpoint);
    } else if (options.dsn) {
      try {
        ingestUrl = eventsEndpoint(parseDsn(options.dsn).base);
      } catch {
        /* custom transport: DSN is optional */
      }
    }
    this.ingestUrl = ingestUrl;
    this.enabled = options.enabled !== false && transport !== undefined;
    this.disabledReason = this.enabled ? undefined : options.enabled === false ? 'disabled' : (reason ?? 'no_dsn');
    const debug = options.debug;
    if (debug) {
      const log = typeof debug === 'function' ? debug : (m: string) => (globalThis as { console?: { warn?(m: string): void } }).console?.warn?.(m);
      if (this.disabledReason) log(`[argus] SDK disabled: ${this.disabledReason}`);
      this.health.onFailure = (code, detail) => log(`[argus] delivery failed: ${detail}${detail === code ? '' : ` (${code})`}; getDiagnostics() names the cause`);
    }
    if (options.consent !== undefined) this.health.setCapability('consent', this.consent);

    if (this.enabled && transport) {
      const deps = {
        spool: this.spool,
        transport,
        clock: this.clock,
        timers: this.timers,
        ids: this.ids,
        random: options.random ?? Math.random,
        sdk: options.sdk ?? { name: 'argus-core', version: CORE_SDK_VERSION },
        health: this.health,
        config: { ...DEFAULT_DELIVERY_CONFIG, ...options.delivery },
      };
      const engine = (this.engine = new DeliveryEngine(options.flushLock ? { ...deps, flushLock: options.flushLock } : deps));
      const lc = options.lifecycle;
      // Only while consent is granted: the lifecycle hooks, the spool (opened here, not before) and
      // the health timer. Withheld, the queue is cleared — leftovers of a previous run included.
      this.whenActive(() => {
        const subs = [lc?.onBackground?.(() => void this.flush({ keepalive: true })), lc?.onForeground?.(() => void this.flush()), lc?.onOnline?.(() => engine.notifyOnline())];
        // Leftovers from a previous run (durable spool) should not wait for the first new event.
        void this.spool.size().then(
          (s) => {
            if (s.count > 0) void this.flush();
          },
          () => this.health.drop('spool_error'),
        );
        this.scheduleHealth();
        return () => {
          for (const u of subs) if (typeof u === 'function') u();
          if (this.healthTimer !== undefined) this.timers.clearTimeout(this.healthTimer);
          this.healthTimer = undefined;
          engine.stop();
        };
      });
      if (this.consent === 'withheld') void this.purgeQueue();
    }
    const store = options.recorder?.store;
    if (this.enabled && store && this.recorder.enabled) {
      this.persister = new RecorderPersister({
        store,
        timers: this.timers,
        intervalMs: Math.max(0, options.recorder?.persistIntervalMs ?? 1000),
        batch: Math.max(1, options.recorder?.persistBatch ?? 32),
        materialize: (entry) => this.materialize(entry),
        head: () => this.recorderHead(),
        onFailure: () => this.health.setCapability('recorder_persist', false),
      });
      this.health.setCapability('recorder_store', this.persister.kind);
      this.health.setCapability('recorder_persist', true);
      // A backgrounded app is the one the OS kills without notice.
      this.whenActive(() => options.lifecycle?.onBackground?.(() => void this.persister?.flush()));
    }
  }

  /** Enabled, not closed and consent granted: the only state in which the SDK installs anything or touches storage. */
  get active(): boolean {
    return this.enabled && !this.closed && this.consent === 'granted';
  }

  /**
   * For platform packages: runs `install` (listeners, patches, timers, storage) while the client
   * is active — now, or when consent is granted later — and the function it returns when consent
   * is withheld or the client is closed. A disabled client never runs it.
   */
  whenActive(install: () => Unsubscribe | void): void {
    const item: (typeof this.installs)[number] = { install };
    this.installs.push(item);
    if (this.active) this.toggle(item, true);
  }

  private toggle(item: (typeof this.installs)[number], on: boolean): void {
    try {
      if (on) item.undo = item.install();
      else {
        const undo = item.undo;
        item.undo = undefined;
        if (typeof undo === 'function') undo();
      }
    } catch {
      this.health.sdkError();
    }
  }

  /** Runs SDK code so that a failure is counted in health instead of reaching the host app. */
  private guard<T>(fn: () => T, fallback: T): T {
    try {
      return fn();
    } catch {
      this.health.sdkError();
      return fallback;
    }
  }

  /* -------------------------------------------------------------- identity */

  /** Sets the opaque subject id (an UNVERIFIED client claim). Bumps the identity epoch on change. */
  identify(subjectId: string): void {
    this.guard(() => {
      if (typeof subjectId !== 'string' || !subjectId) return;
      if (subjectId !== this.subjectId) this.identityEpoch++;
      this.subjectId = subjectId;
    }, undefined);
  }

  /**
   * Logout: bumps the identity epoch, clears user scope and rotates the session so that no
   * context of the previous user is attached to later events.
   */
  reset(): void {
    this.guard(() => {
      this.identityEpoch++;
      this.subjectId = undefined;
      // Neither the recorder nor the flag evaluations of the previous user may reach a later event.
      const cleared = this.recorder.clear();
      this.persister?.remove(cleared);
      this.flagState.clear();
      if (this.consent === 'granted') this.persister?.touchHead(true);
      if (this.sessionsEnabled && this.enabled) this.startSession(this.clock.now());
    }, undefined);
  }

  /* --------------------------------------------------------------- consent */

  /**
   * The user's decision about sending telemetry (`consent` option). `withheld`: nothing is put
   * into the queue any more (every event is dropped, counted as `consent`), and what is already
   * queued is removed — so nothing captured leaves the device until consent is `granted` again.
   * Events captured while consent was withheld are never sent later.
   */
  setConsent(state: ConsentState): void {
    this.guard(() => {
      if (state !== 'granted' && state !== 'withheld') return;
      const was = this.active;
      this.consent = state;
      this.health.setCapability('consent', state);
      if (was === this.active) return;
      if (was) {
        // Undone newest first: a collector goes before the delivery it reports to.
        for (const item of [...this.installs].reverse()) this.toggle(item, false);
        // Nothing recorded so far may travel with an error captured after consent is granted again.
        this.persister?.remove(this.recorder.clear());
        this.cancelFlagExposure();
        void this.purgeQueue();
      } else for (const item of this.installs) this.toggle(item, true);
    }, undefined);
  }

  getConsent(): ConsentState {
    return this.consent;
  }

  private async purgeQueue(): Promise<void> {
    try {
      let n: number;
      if (this.spool.clear) n = await this.spool.clear();
      else {
        // Pruning to zero bytes / zero events removes every record, whatever its priority.
        const res = await this.spool.prune({ now: this.clock.now(), maxBytes: 0, maxEvents: 0 });
        n = res.expired;
        for (const p of Object.keys(res.evicted)) n += res.evicted[Number(p)] ?? 0;
      }
      if (n > 0) this.health.drop('consent', n);
    } catch {
      this.health.sdkError();
    }
  }

  getIdentityEpoch(): number {
    return this.identityEpoch;
  }

  getSubjectId(): string | undefined {
    return this.subjectId;
  }

  /* --------------------------------------------------------------- session */

  getSessionId(): string | undefined {
    return this.session?.id;
  }

  private startSession(now: number): void {
    this.session = { id: this.ids.uuid(), startedAt: now, lastActivityAt: now };
    this.sessionSampled = this.sampleRate >= 1 || hashToUnit(this.session.id) < this.sampleRate;
    this.persistSession(now, true);
    this.flagExposures = 0;
    this.cancelFlagExposure(); // session.start carries the current set
    const ev = this.build({ kind: 'session', name: 'session.start', level: 'info' }, now);
    if (ev) this.route(ev);
  }

  private persistSession(now: number, force: boolean): void {
    if (!this.sessionStore || !this.session || this.consent === 'withheld') return;
    if (!force && now - this.sessionSavedAt < 5_000) return;
    this.sessionSavedAt = now;
    try {
      this.sessionStore.save(this.session);
    } catch {
      /* storage unavailable: the session simply does not survive a reload */
    }
  }

  /** Marks activity; rotates the session after the inactivity timeout. */
  private touchSession(now: number): void {
    if (!this.session && this.sessionStore && this.consent === 'granted') {
      let stored: PersistedSession | null | undefined;
      try {
        stored = this.sessionStore.load();
      } catch {
        stored = undefined;
      }
      if (stored && typeof stored.id === 'string' && now - stored.lastActivityAt < this.sessionTimeoutMs && stored.lastActivityAt <= now + 60_000) {
        this.session = { id: stored.id, startedAt: stored.startedAt, lastActivityAt: now };
        this.sessionSampled = this.sampleRate >= 1 || hashToUnit(stored.id) < this.sampleRate;
        this.persistSession(now, true);
        return;
      }
    }
    if (!this.session || now - this.session.lastActivityAt >= this.sessionTimeoutMs) {
      this.startSession(now);
      return;
    }
    this.session.lastActivityAt = now;
    this.persistSession(now, false);
  }

  /* ---------------------------------------------------------- event build */

  /** Builds a fully populated, scrubbed event. Consumes a sequence number. */
  private build(input: EventInput, now = this.clock.now()): ArgusEvent | null {
    return this.finish(this.stamp(input, now));
  }

  /**
   * Everything about an event that must be read at the moment it happens: ids, clocks, sequence,
   * session, ambient context. No hook and no pattern runs here — `finish` does that, either right
   * away (events that are sent) or when the flight recorder lets the entry out.
   */
  private stamp(input: EventInput, now: number, deferTime = false): ArgusEvent {
    const o = this.options;
    const ambient = this.guard(() => o.contextProvider?.(), undefined);
    const ev: ArgusEvent = {
      event_id: this.ids.uuid(),
      kind: input.kind,
      // Formatting a date is a visible part of recording an entry: `materialize` does it for held ones.
      occurred_at: deferTime ? '' : new Date(input.occurredAtMs ?? now).toISOString(),
      monotonic_ms: this.clock.monotonic(),
      sequence: ++this.sequence,
      runtime_id: this.runtimeId,
    };
    if (input.name !== undefined) ev.name = input.name;
    const set = <K extends keyof ArgusEvent>(k: K, v: ArgusEvent[K] | undefined): void => {
      if (v !== undefined && v !== null && v !== '') ev[k] = v;
    };
    set('session_id', input.session_id ?? ambient?.session_id ?? this.session?.id);
    set('process_run_id', o.processRunId);
    set('operation_id', input.operation_id ?? ambient?.operation_id);
    if (!input.omitSubject) set('subject_id', input.subject_id ?? ambient?.subject_id ?? this.subjectId);
    set('trace_id', input.trace_id ?? ambient?.trace_id);
    // A span id only makes sense with the trace it belongs to.
    if (input.trace_id !== undefined || input.span_id !== undefined) {
      set('span_id', input.span_id);
      set('parent_span_id', input.parent_span_id);
    } else {
      set('span_id', ambient?.span_id);
      set('parent_span_id', ambient?.parent_span_id);
    }
    set('request_id', input.request_id ?? ambient?.request_id);
    set('release', o.release);
    set('dist', o.dist);
    set('environment', o.environment);
    set('platform', o.platform);
    set('artifact_set_id', o.artifactSetId);
    set('level', input.level);
    if (typeof input.duration_ms === 'number' && Number.isFinite(input.duration_ms)) {
      ev.duration_ms = Math.max(0, Math.round(input.duration_ms));
    }
    set('outcome', input.outcome);
    set('error_code', input.error_code);
    if (Array.isArray(input.fingerprint)) {
      const parts = input.fingerprint.filter((p): p is string => typeof p === 'string' && p.trim() !== '').slice(0, 8).map((p) => p.slice(0, 128));
      if (parts.length > 0) ev.fingerprint = parts;
    }
    set('device', o.device);
    set('app', o.app);
    if (ambient?.attributes || input.attributes) {
      ev.attributes = { ...ambient?.attributes, ...input.attributes } as ArgusEvent['attributes'];
    }
    set('exception', input.exception);
    set('span', input.span);
    // The evaluations in effect now. Not on every event: errors (the question being asked) and
    // the session events that declare exposure.
    if (input.kind === 'error' || input.kind === 'crash' || (input.kind === 'session' && (input.name === 'session.start' || input.name === SESSION_FLAGS_EVENT))) {
      const flags = this.flagState.get();
      if (flags || ambient?.flags || input.flags) ev.flags = { ...flags, ...ambient?.flags, ...input.flags } as Flags;
    }
    return ev;
  }

  /** `beforeSend`, then the scrubber. Null when the hook dropped the event. */
  private finish(ev: ArgusEvent): ArgusEvent | null {
    const o = this.options;
    if (this.consent === 'withheld') {
      this.health.drop('consent');
      return null;
    }
    let out: ArgusEvent | null = ev;
    if (o.beforeSend) {
      try {
        out = o.beforeSend(ev);
      } catch {
        this.health.sdkError();
        out = ev;
      }
      if (!out) {
        this.health.drop('before_send');
        return null;
      }
    }
    // Scrub BEFORE the event can reach the spool, a recorder store or an emergency record.
    return scrubEvent(out, o.scrub);
  }

  /**
   * The only way an entry leaves the recorder: its scrubbed event. Runs `finish` once per entry
   * (a `beforeSend` drop is remembered) and tags the event with its record class.
   */
  private materialize(entry: RecorderEntry): ArgusEvent | null {
    if (entry.scrubbed) return entry.event;
    if (this.dropped.has(entry)) return null;
    if (entry.event.occurred_at === '') entry.event.occurred_at = new Date(entry.at).toISOString();
    // Recorded before the first event created the session (a breadcrumb does not start one): it
    // belongs to the session whose error flushes it, or it would be missing from that timeline.
    if (entry.event.session_id === undefined && this.sessionsEnabled && this.session) entry.event.session_id = this.session.id;
    const out = this.finish(entry.event);
    if (!out) {
      this.dropped.add(entry);
      return null;
    }
    // After scrubbing, so that neither an attribute allowlist nor the key limit removes the tag.
    out.attributes = { ...out.attributes, argus_recorder: entry.cls };
    entry.event = out;
    entry.scrubbed = true;
    return out;
  }

  private recorderHead(): RecorderHead {
    const head: RecorderHead = { updated_at: this.clock.now() };
    const flags = this.flagState.get();
    if (flags) head.flags = flags;
    const evicted = this.recorder.evictedCounts();
    if (Object.keys(evicted).length > 0) head.evicted = evicted;
    return head;
  }

  private isSampled(ev: ArgusEvent): boolean {
    if (this.sampleRate >= 1) return true;
    if (this.session && ev.session_id === this.session.id) return this.sessionSampled;
    return hashToUnit(ev.session_id ?? ev.trace_id ?? this.runtimeId) < this.sampleRate;
  }

  /** Sends an event that was already finished: an error takes the flight recorder with it. */
  private route(ev: ArgusEvent): void {
    const engine = this.engine;
    if (!engine) return;
    const error = ev.kind === 'error' || ev.kind === 'crash';
    if (error) this.flushRecorder(ev, engine);
    engine.enqueue(ev);
    // An error session that never reports is "unknown" to the server (ADR 0014): the first error
    // of a while takes the SDK's own account along.
    if (error && (this.options.healthIntervalMs ?? 1) > 0) {
      const now = this.clock.monotonic();
      if (now - this.healthWithErrorAt >= HEALTH_WITH_ERROR_MS) {
        this.healthWithErrorAt = now;
        void this.emitHealth();
      }
    }
  }

  /**
   * Flushes the recorder ahead of `error`, in creation order, and writes the account of it on the
   * error (`recorder`, wire-v1 §3.1). The entries are scrubbed here, on their way to the spool.
   */
  private flushRecorder(error: ArgusEvent, engine: DeliveryEngine): void {
    if (!this.recorder.enabled) return;
    const at = Date.parse(error.occurred_at);
    const { entries, meta } = this.recorder.take(error.trace_id, Number.isFinite(at) ? at : this.clock.now());
    for (const entry of entries) {
      const out = this.materialize(entry);
      if (out) engine.enqueue(out);
      else {
        // Dropped by the application's hook: not sent, so not counted as held either.
        const s = meta.classes[entry.cls];
        if (s) {
          s.count--;
          s.bytes -= entry.bytes;
        }
      }
    }
    error.recorder = meta;
    if (this.persister) {
      this.persister.remove(entries);
      // What was just handed to the spool must not be read back as pre-crash context of a later crash.
      void this.persister.flush();
    }
  }

  /**
   * Keeps a stamped, unscrubbed event in the flight recorder: it is sent only if an error follows
   * while it is still there. `telemetry` marks an event sampling held back, whose loss is a drop.
   */
  private hold(cls: RecorderClass, ev: ArgusEvent, telemetry: boolean, at: number): void {
    // Withheld: kept nowhere, or an error captured after consent is granted again would carry it.
    if (this.consent === 'withheld') return;
    const recorder = this.recorder;
    let attributeBytes = 0;
    if (ev.attributes !== undefined) {
      // A copy the application can no longer change, and its size, in one walk.
      const snap = snapshotAttributes(ev.attributes);
      ev.attributes = snap.value as ArgusEvent['attributes'];
      attributeBytes = snap.bytes;
    }
    const entry: RecorderEntry = { seq: recorder.nextSeq(), cls, bytes: estimateEntryBytes(ev, attributeBytes), at, telemetry, event: ev, scrubbed: false, stored: false };
    if (entry.bytes > RECORDER_EAGER_SCRUB_BYTES && recorder.accepts(cls, 0)) {
      // Too large to hold as given: the scrubber bounds every string, then the real size counts.
      const out = this.materialize(entry);
      if (!out) return;
      entry.bytes = utf8Length(JSON.stringify(out));
    }
    const evicted = recorder.add(entry);
    let held = true;
    for (const gone of evicted) {
      if (gone === entry) held = false;
      // A breadcrumb that ages out was never owed to the server: only sampled-out telemetry counts.
      if (gone.telemetry) this.health.drop('sampled_out');
    }
    if (this.persister) {
      if (held) this.persister.put(entry);
      this.persister.remove(evicted);
    }
  }

  /**
   * Records context for a possible later error WITHOUT sending anything now: the breadcrumb waits
   * in the flight recorder and is delivered (in order, with its own timestamp) only when an error
   * or crash is captured. Use `track` for events that matter on their own.
   */
  breadcrumb(name: string, attrs?: Record<string, unknown>, opts: Pick<TrackOptions, 'level' | 'operationId'> = {}): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => {
      if (!this.recorder.accepts('breadcrumb', 0)) return;
      const input: EventInput = { kind: 'domain', name: String(name), level: opts.level ?? 'info' };
      if (attrs) input.attributes = attrs;
      if (opts.operationId) input.operation_id = opts.operationId;
      const now = this.clock.now();
      this.hold('breadcrumb', this.stamp(input, now, true), false, now);
    }, undefined);
  }

  /**
   * Records a state change for a possible later error: connectivity, a memory warning, the app
   * or auth state — never who the user is. Like a breadcrumb it is sent only with an error, but
   * it has its own small budget that request and navigation noise cannot use up.
   */
  mark(name: string, attrs?: Record<string, unknown>, opts: Pick<TrackOptions, 'level'> = {}): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => {
      if (!this.recorder.accepts('state', 0)) return;
      const input: EventInput = { kind: 'lifecycle', name: String(name), level: opts.level ?? 'info' };
      if (attrs) input.attributes = attrs;
      const now = this.clock.now();
      this.hold('state', this.stamp(input, now, true), false, now);
    }, undefined);
  }

  /**
   * Records `console.error` / `console.warn` calls of `target` (class `console`). Platform
   * packages call this when `recorder.console` is set. Returns the uninstall function.
   */
  captureConsole(target: ConsoleLike, levels: readonly ('error' | 'warn')[] = ['error', 'warn']): Unsubscribe {
    if (!this.enabled || this.closed || this.recorder.budgets.console.maxEntries === 0) return () => {};
    const restore = captureConsole(target, levels, (level, message) => {
      if (this.closed) return;
      const now = this.clock.now();
      const input: EventInput = { kind: 'domain', name: `console.${level}`, level: level === 'error' ? 'error' : 'warning', attributes: { message } };
      this.hold('console', this.stamp(input, now, true), false, now);
    });
    this.unsubscribe.push(restore);
    return restore;
  }

  /** The recorder as it is now: per-class fill, budgets and evictions. For debugging. */
  getRecorder(): RecorderSnapshot {
    return this.recorder.snapshot();
  }

  /**
   * The entries the recorder holds, scrubbed, in creation order — what an error would flush now.
   * `newest` limits it to that many of the newest entries. This runs the scrubber over every
   * entry it returns, so it is for debugging and for the rare moments a tail is written.
   */
  getRecorderEntries(newest?: number): ArgusEvent[] {
    return this.guard(() => {
      const out: ArgusEvent[] = [];
      const all = this.recorder.entries();
      const from = typeof newest === 'number' && newest >= 0 ? Math.max(0, all.length - Math.floor(newest)) : 0;
      for (let i = from; i < all.length; i++) {
        const ev = this.materialize(all[i]!);
        if (ev) out.push(ev);
      }
      return out;
    }, []);
  }

  /**
   * Puts entries a previous document of the same session left behind (already scrubbed, tagged
   * with their class) back into the recorder, ahead of anything recorded since. They count
   * against the class budgets like any entry. Returns how many were taken.
   */
  seedRecorder(events: readonly ArgusEvent[]): number {
    if (!this.enabled || this.closed || !this.recorder.enabled) return 0;
    return this.guard(() => {
      let taken = 0;
      for (const given of events) {
        if (!given || typeof given !== 'object' || typeof given.event_id !== 'string' || typeof given.kind !== 'string') continue;
        const tag = given.attributes?.argus_recorder;
        const cls = RECORDER_CLASSES.find((c) => c === tag);
        if (!cls) continue;
        // Scrubbing is idempotent; a tail written by an older SDK is scrubbed by this one's rules.
        const event = scrubEvent(given, this.options.scrub);
        const at = Date.parse(event.occurred_at);
        const entry: RecorderEntry = {
          seq: this.recorder.nextSeq(),
          cls,
          bytes: utf8Length(JSON.stringify(event)),
          at: Number.isFinite(at) ? at : this.clock.now(),
          telemetry: false,
          event,
          scrubbed: true,
          stored: false,
        };
        const evicted = this.recorder.add(entry);
        if (!evicted.includes(entry)) taken++;
      }
      return taken;
    }, 0);
  }

  /* ------------------------------------------------- recorder persistence */

  /**
   * The key under which this run's recorder is stored (mobile: the native `process_run_id`).
   * Until it is set, entries wait in memory; without a store this is a no-op.
   */
  setRecorderRun(run: string): void {
    this.guard(() => this.persister?.setRun(run), undefined);
  }

  /** Writes what the recorder has not yet handed to its store. Never rejects. */
  persistRecorder(): Promise<void> {
    return this.persister ? this.persister.flush() : Promise.resolve();
  }

  /** Runs other than this one whose recorder is still in the store. */
  recorderRuns(): Promise<string[]> {
    return this.persister ? this.persister.otherRuns() : Promise.resolve([]);
  }

  /**
   * What a run that died left in the store: its recorder entries (scrubbed when they were
   * written), the account of them, and the flag evaluations it had. `crashAtMs` is the time of the
   * crash the context is for.
   */
  async recoverRecorder(run: string, crashAtMs: number): Promise<{ entries: ArgusEvent[]; recorder: RecorderMeta; flags?: Flags } | undefined> {
    const found = await this.persister?.read(run);
    if (!found) return undefined;
    const out: { entries: ArgusEvent[]; recorder: RecorderMeta; flags?: Flags } = { entries: found.entries.map((e) => e.event), recorder: recoveredMeta(found, crashAtMs) };
    const flags = found.head?.flags;
    if (flags && typeof flags === 'object') out.flags = flags;
    return out;
  }

  forgetRecorderRun(run: string): Promise<void> {
    return this.persister ? this.persister.forget(run) : Promise.resolve();
  }

  /* ----------------------------------------------------------------- flags */

  /**
   * Declares the flag / experiment evaluations the user currently has, replacing the previous
   * set: `{ checkout_v2: 'on', pricing: 'variant-b', new_nav: true }`. They are reported with
   * errors and crashes — the set in effect at that moment — and once per session for exposure.
   * At most 64 flags; keys up to 64 characters; variants a string (64 characters), boolean or number.
   */
  setFlags(flags: Record<string, unknown>): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => this.flagsChanged(this.flagState.replace(flags)), undefined);
  }

  /** Sets one flag; `null` / `undefined` removes it. */
  setFlag(key: string, variant: FlagVariant | null | undefined): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => this.flagsChanged(this.flagState.setOne(key, variant)), undefined);
  }

  clearFlags(): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => this.flagsChanged({ changed: this.flagState.clear(), dropped: 0 }), undefined);
  }

  /** The evaluations an error captured now would carry. */
  getFlags(): Flags {
    return this.flagState.get() ?? {};
  }

  /**
   * Follows a flag provider: reads `source.getAll()` now and after every `onChange`. Returns the
   * function that stops following. A provider without `onChange` is read once.
   */
  watchFlags(source: FlagSource): Unsubscribe {
    const read = (): void => {
      if (this.closed) return;
      this.guard(() => {
        const all = source.getAll();
        if (all && typeof all === 'object') this.flagsChanged(this.flagState.replace(all));
      }, undefined);
    };
    read();
    let stop: Unsubscribe = () => {};
    this.guard(() => {
      const sub = source.onChange?.(read);
      if (typeof sub === 'function') stop = sub;
      else if (sub && typeof sub === 'object') {
        const s = sub;
        stop = () => (typeof s.unsubscribe === 'function' ? s.unsubscribe() : s.remove?.());
      }
    }, undefined);
    const guarded: Unsubscribe = () => this.guard(stop, undefined);
    this.unsubscribe.push(guarded);
    return guarded;
  }

  private flagsChanged(change: { changed: boolean; dropped: number }): void {
    if (change.dropped > 0) this.health.setCapability('flags_dropped', change.dropped);
    if (!change.changed) return;
    // A native crash must find the set that was in effect: written now, not with the next batch.
    if (this.consent === 'granted') this.persister?.touchHead(true);
    if (!this.flagExposure || !this.sessionsEnabled || !this.session || !this.active) return;
    // Providers deliver flags one by one or in bursts: one event for the settled set.
    if (this.flagExposureTimer !== undefined || this.flagExposures >= MAX_FLAG_EXPOSURES_PER_SESSION) return;
    this.flagExposureTimer = this.timers.setTimeout(() => {
      this.flagExposureTimer = undefined;
      if (this.closed || !this.session) return;
      this.guard(() => {
        this.flagExposures++;
        const ev = this.build({ kind: 'session', name: SESSION_FLAGS_EVENT, level: 'info' });
        // An empty set is not reported: "no flags" and "an SDK that reports none" look the same.
        if (ev && ev.flags) this.route(ev);
      }, undefined);
    }, FLAG_EXPOSURE_DEBOUNCE_MS);
  }

  private cancelFlagExposure(): void {
    if (this.flagExposureTimer === undefined) return;
    this.timers.clearTimeout(this.flagExposureTimer);
    this.flagExposureTimer = undefined;
  }

  /** Generic event emission for collectors. Returns the event id, or undefined when dropped/disabled. */
  emit(input: EventInput): string | undefined {
    if (!this.enabled || this.closed) return undefined;
    return this.guard(() => {
      const now = this.clock.now();
      if (this.sessionsEnabled && input.kind !== 'health') this.touchSession(now);
      const stamped = this.stamp(input, now);
      const error = input.kind === 'error' || input.kind === 'crash';
      if (input.delivery === 'ring' && !error) {
        // The collector's decision, whatever the sample rate says: held in the recorder's
        // `dependency` class, sent only with an error. Never owed to the server, so not a drop.
        this.hold('dependency', stamped, false, input.occurredAtMs ?? now);
        return stamped.event_id;
      }
      // Decided before any hook or pattern runs: a sampled-out event costs a copy, not a scrub.
      // `always` skips the decision: the collector wants this one sent (a failed or slow call).
      if (!error && input.delivery !== 'always' && input.kind !== 'session' && input.kind !== 'health' && !this.isSampled(stamped)) {
        this.hold(classOfEvent(input.kind), stamped, true, input.occurredAtMs ?? now);
        return stamped.event_id;
      }
      const ev = this.finish(stamped);
      if (!ev) return undefined;
      this.route(ev);
      return ev.event_id;
    }, undefined);
  }

  /* ------------------------------------------------------------ public API */

  /** Typed domain event. */
  track(name: string, attrs?: Record<string, unknown>, opts: TrackOptions = {}): string | undefined {
    const input: EventInput = { kind: 'domain', name: String(name), level: opts.level ?? 'info' };
    if (attrs) input.attributes = attrs;
    if (opts.operationId) input.operation_id = opts.operationId;
    if (opts.outcome) input.outcome = opts.outcome;
    if (opts.errorCode) input.error_code = opts.errorCode;
    if (opts.durationMs !== undefined) input.duration_ms = opts.durationMs;
    return this.emit(input);
  }

  /**
   * Builds the error event for a throwable without spooling it. Returns `null` when the same
   * throwable (or one in its cause chain) was already captured — one Error instance yields ONE
   * event no matter how many paths see it. Synchronous and bounded: usable on a fatal path.
   */
  prepareException(thrown: unknown, opts: CaptureOptions = {}): { event: ArgusEvent | null; captureId: string | undefined } {
    if (!this.enabled || this.closed) return { event: null, captureId: undefined };
    return this.guard<{ event: ArgusEvent | null; captureId: string | undefined }>(
      () => {
        const chain = causeChain(thrown);
        let known: string | undefined;
        for (const link of chain) {
          const mark = getCaptureMark(link);
          if (mark) {
            for (const other of chain) markCaptured(other, mark);
            if (!opts.force) return { event: null, captureId: mark.captureId };
            known = mark.captureId;
            break;
          }
        }
        const captureId = known ?? opts.captureId ?? this.ids.uuid();
        const now = this.clock.now();
        if (this.sessionsEnabled) this.touchSession(now);
        const fatal = opts.fatal === true;
        const exception: NonNullable<ArgusEvent['exception']> = {
          handled: opts.handled ?? true,
          fatal,
          mechanism: opts.mechanism ?? 'explicit',
          capture_id: captureId,
          values: normalizeException(thrown, this.options.stack),
        };
        if (opts.componentStack) exception.component_stack = opts.componentStack;
        const input: EventInput = { kind: 'error', level: opts.level ?? (fatal ? 'fatal' : 'error'), exception };
        if (opts.name) input.name = opts.name;
        if (opts.attributes) input.attributes = opts.attributes;
        if (opts.operationId) input.operation_id = opts.operationId;
        if (opts.errorCode) input.error_code = opts.errorCode;
        if (opts.fingerprint) input.fingerprint = opts.fingerprint;
        if (opts.flags) input.flags = opts.flags;
        if (opts.traceId) input.trace_id = opts.traceId;
        if (opts.spanId) input.span_id = opts.spanId;
        if (opts.parentSpanId) input.parent_span_id = opts.parentSpanId;
        if (opts.requestId) input.request_id = opts.requestId;
        this.stampRequest(input, thrown, opts);
        // A tRPC client error: one issue per procedure and code, not one for every call (trpc-client.ts).
        const call = trpcClientCall(thrown);
        if (call) {
          input.fingerprint ??= ['trpc', call.path ?? 'unknown', call.code];
          input.error_code ??= call.code;
          input.attributes = { trpc_code: call.code, ...(call.path ? { procedure_path: call.path } : {}), ...input.attributes };
        }
        const event = this.build(input, now);
        // Mark even when beforeSend dropped it: the decision applies to every capture path.
        const mark = event ? { captureId, eventId: event.event_id } : { captureId };
        for (const link of chain) markCaptured(link, mark);
        return { event, captureId };
      },
      { event: null, captureId: undefined },
    );
  }

  /**
   * An error that provably came from one outgoing request (request-link.ts) is reported as
   * recorded in that request's span: its `trace_id` + `span_id`. Ids the caller passed win. The
   * ambient span does not: the request is the more exact place, and wherever both exist it is
   * itself a child of that span.
   */
  private stampRequest(input: EventInput, thrown: unknown, opts: Pick<CaptureOptions, 'traceId' | 'spanId' | 'response'>): void {
    if (opts.traceId || opts.spanId) return;
    const request = requestOf(thrown, opts.response);
    if (!request) return;
    input.trace_id = request.trace_id;
    input.span_id = request.span_id;
    // Without it the error would sit in a span with no parent: cut off from the span it was made in.
    if (request.parent_span_id) input.parent_span_id = request.parent_span_id;
    // Which call of a tRPC batch; the app's attribute wins.
    if (request.call) input.attributes = { procedure_path: request.call, ...input.attributes };
  }

  /** Captures a throwable. Returns its capture id (shared by every path that saw the same Error). */
  captureException(thrown: unknown, opts: CaptureOptions = {}): string | undefined {
    const { event, captureId } = this.prepareException(thrown, opts);
    if (event) this.guard(() => this.route(event), undefined);
    return captureId;
  }

  /**
   * Reports a condition that is not a thrown error (an alarm, an invariant that did not hold, a
   * rejected callback): an `error` event without a stack. It groups by `fingerprint` when given,
   * otherwise by error code / name / message template. Returns the capture id.
   */
  captureMessage(message: string, opts: Omit<CaptureOptions, 'componentStack' | 'force' | 'fatal'> = {}): string | undefined {
    if (!this.enabled || this.closed) return undefined;
    return this.guard((): string | undefined => {
      const captureId = opts.captureId ?? this.ids.uuid();
      const now = this.clock.now();
      if (this.sessionsEnabled) this.touchSession(now);
      const input: EventInput = {
        kind: 'error',
        level: opts.level ?? 'error',
        exception: { handled: opts.handled ?? true, fatal: false, mechanism: opts.mechanism ?? 'message', capture_id: captureId, values: [{ type: 'Message', message: String(message) }] },
      };
      if (opts.name) input.name = opts.name;
      if (opts.attributes) input.attributes = opts.attributes;
      if (opts.operationId) input.operation_id = opts.operationId;
      if (opts.errorCode) input.error_code = opts.errorCode;
      if (opts.fingerprint) input.fingerprint = opts.fingerprint;
      if (opts.flags) input.flags = opts.flags;
      if (opts.traceId) input.trace_id = opts.traceId;
      if (opts.spanId) input.span_id = opts.spanId;
      if (opts.parentSpanId) input.parent_span_id = opts.parentSpanId;
      if (opts.requestId) input.request_id = opts.requestId;
      this.stampRequest(input, undefined, opts);
      const event = this.build(input, now);
      if (event) this.route(event);
      return captureId;
    }, undefined);
  }

  /**
   * Spools an event that was built earlier by this SDK (e.g. a drained emergency record).
   *
   * A `crash` is the report of a run that is over: it does not take THIS run's flight recorder
   * with it. Its own pre-crash context, read back from the recorder store, is passed as
   * `context` and spooled ahead of it. An `error` prepared in this run (the fatal path) flushes
   * the recorder like any captured error.
   */
  ingestPrepared(event: ArgusEvent, context?: readonly ArgusEvent[]): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => {
      if (!event || typeof event.event_id !== 'string' || typeof event.kind !== 'string') return;
      const engine = this.engine;
      if (!engine) return;
      if (this.consent === 'withheld') {
        this.health.drop('consent', 1 + (context?.length ?? 0));
        return;
      }
      // Scrubbing is idempotent; re-apply in case the record was written by an older SDK.
      if (context) {
        for (const c of context) {
          if (c && typeof c.event_id === 'string' && typeof c.kind === 'string') engine.enqueue(scrubEvent(c, this.options.scrub));
        }
      }
      const scrubbed = scrubEvent(event, this.options.scrub);
      if (scrubbed.kind === 'crash') engine.enqueue(scrubbed);
      else this.route(scrubbed);
    }, undefined);
  }

  startOperation(name: string, attrs?: Record<string, unknown>, opts?: OperationOptions): OperationHandle {
    if (!this.enabled || this.closed) return NOOP_OPERATION(name);
    // The flag is set after the caller's attributes: an app attribute named `critical` cannot unset it.
    const marked = opts?.critical === true ? { critical: true } : undefined;
    return this.guard((): OperationHandle => {
      const operationId = this.ids.uuid();
      const startedMono = this.clock.monotonic();
      const startedAt = this.clock.now();
      // The run's own start time on its start and result (wire-v1 "Operations"): a run whose start
      // event was dropped or sampled out still has an exact window. The start event's own time.
      const startedAtIso = new Date(startedAt).toISOString();
      const epoch = this.identityEpoch;
      let done = false;
      // `operation_event` marks the run's own start and result (wire-v1 "Operations"), so the
      // server never takes a step named like a result (`op.track('payment.completed')`) for one.
      // Set last: an app attribute of that name cannot change it (nor `operation_started_at`).
      // Steps carry no marker.
      const start: EventInput = { kind: 'domain', name: `${name}.started`, level: 'info', operation_id: operationId, occurredAtMs: startedAt };
      start.attributes = { ...attrs, ...marked, operation_event: 'start', operation_started_at: startedAtIso };
      this.emit(start);
      const finish = (suffix: string, outcome: Outcome, level: Level, extra?: Record<string, unknown>, errorCode?: string): void => {
        if (done) return;
        done = true;
        const attributes: Record<string, unknown> = { ...attrs, ...extra, ...marked, operation_event: 'result', operation_started_at: startedAtIso };
        // The user changed mid-operation: the result must not be attributed to the new subject.

        const input: EventInput = {
          kind: 'domain',
          name: `${name}.${suffix}`,
          level,
          operation_id: operationId,
          outcome,
          duration_ms: this.clock.monotonic() - startedMono,
        };
        input.attributes = attributes;
        if (errorCode) input.error_code = errorCode;
        if (epoch !== this.identityEpoch) {
          input.omitSubject = true;
          input.attributes = { ...input.attributes, identity_changed: true };
        }
        this.emit(input);
      };
      return {
        operation_id: operationId,
        name,
        succeed: (extra) => finish('completed', 'ok', 'info', extra),
        fail: (errorCode, err, extra) => {
          if (done) return;
          if (err !== undefined) {
            const o: CaptureOptions = { operationId, handled: true };
            if (errorCode) o.errorCode = errorCode;
            this.captureException(err, o);
          }
          finish('failed', 'error', 'error', extra, errorCode);
        },
        cancel: (extra) => finish('cancelled', 'cancelled', 'info', extra),
        track: (n, a, o) => void this.track(n, a, { ...o, operationId }),
        captureException: (err, o) => this.captureException(err, { ...o, operationId }),
      };
    }, NOOP_OPERATION(name));
  }

  /**
   * Flushes the spool. Pass a number (ms) or `{ timeoutMs }` for a bounded awaited flush
   * (serverless). Resolves `false` on timeout; never rejects.
   */
  flush(opts: FlushOptions | number = {}): Promise<boolean> {
    // Not active: the spool is not opened for it (consent withheld, closed).
    if (!this.engine || !this.active) return Promise.resolve(true);
    const o = typeof opts === 'number' ? { timeoutMs: opts } : opts;
    try {
      return this.engine.flush(o);
    } catch {
      this.health.sdkError();
      return Promise.resolve(false);
    }
  }

  /** Resolves when every event accepted so far has been handed to the spool. */
  settled(): Promise<void> {
    return this.engine ? this.engine.settled() : Promise.resolve();
  }

  /* ---------------------------------------------------------------- health */

  setCapability(name: string, value: CapabilityValue): void {
    this.health.setCapability(name, value);
  }

  async getHealth(): Promise<HealthSnapshot> {
    let size = { count: 0, bytes: 0 };
    try {
      await this.settled();
      // Reading the size opens a durable spool: not for a client that must not touch storage.
      if (this.enabled && this.consent === 'granted') size = await this.spool.size();
    } catch {
      /* reported as spool_error elsewhere */
    }
    const h = this.health;
    const snap: HealthSnapshot = {
      queue_depth: size.count,
      queue_bytes: size.bytes,
      dropped: { ...h.dropped },
      delivered: h.delivered,
      consecutive_failures: h.consecutiveFailures,
      circuit: this.engine?.circuitOpen ? 'open' : 'closed',
      storage: this.spool.kind,
      sample_rate: this.sampleRate,
      sampled: this.sessionsEnabled ? this.sessionSampled : this.sampleRate >= 1,
      ring_depth: this.recorder.size,
      sdk_errors: h.sdkErrors,
      capabilities: { ...h.capabilities },
    };
    if (h.lastSuccessAt !== undefined) snap.last_success_at = new Date(h.lastSuccessAt).toISOString();
    if (h.lastFailure) snap.last_failure = h.lastFailure;
    if (h.lastFailureDetail) snap.last_failure_detail = h.lastFailureDetail;
    if (h.lastFailureAt !== undefined) snap.last_failure_at = new Date(h.lastFailureAt).toISOString();
    return snap;
  }

  /** Emits one `sdk.health` event now. */
  async emitHealth(): Promise<void> {
    // Consent withheld: the self-report is telemetry too and is not sent. It is skipped, not
    // dropped, so the periodic report does not keep counting `consent` drops of itself.
    if (!this.enabled || this.closed || this.consent === 'withheld') return;
    try {
      const snap = await this.getHealth();
      this.healthRevision = this.health.revision;
      const sdk = this.options.sdk ?? { name: 'argus-core', version: CORE_SDK_VERSION };
      // Which SDK reported: batches name it, stored events do not (G5 "did anything arrive from this SDK").
      this.emit({ kind: 'health', name: 'sdk.health', level: 'info', attributes: { ...healthAttributes(snap), sdk: `${sdk.name}@${sdk.version}`.slice(0, 80) } });
    } catch {
      this.health.sdkError();
    }
  }

  private scheduleHealth(): void {
    const interval = this.options.healthIntervalMs ?? 5 * 60 * 1000;
    if (interval <= 0 || !this.active) return;
    this.healthTimer = this.timers.setTimeout(() => {
      // Only when something changed: an idle app must not generate traffic forever.
      const tick = this.health.revision !== this.healthRevision ? this.emitHealth() : Promise.resolve();
      void tick.then(() => this.scheduleHealth());
    }, interval);
  }

  /* ----------------------------------------------------------------- trace */

  /** `traceparent` header for an outgoing request, or `{}` when the origin is not allowlisted. */
  traceHeaders(url: string, ctx: TraceContext, baseOrigin?: string): { traceparent?: string } {
    // Same-origin requests are first-party by definition (and cannot trigger a CORS preflight),
    // so they always carry the trace. Every other origin needs an explicit allowlist entry.
    const targets = [...(this.options.tracePropagationTargets ?? []), ...(baseOrigin ? [baseOrigin] : [])];
    if (targets.length === 0) return {};
    return shouldPropagate(url, targets, baseOrigin) ? { traceparent: formatTraceparent(ctx) } : {};
  }

  /** Stops timers and lifecycle hooks. Spooled events stay in the spool. */
  close(): void {
    const was = this.active;
    this.closed = true;
    if (was) for (const item of [...this.installs].reverse()) this.toggle(item, false);
    if (this.healthTimer !== undefined) this.timers.clearTimeout(this.healthTimer);
    this.cancelFlagExposure();
    this.persister?.close();
    this.engine?.close();
    for (const u of this.unsubscribe.splice(0)) {
      try {
        u();
      } catch {
        /* ignore */
      }
    }
  }
}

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
import { HealthState, healthAttributes, type CapabilityValue, type HealthSnapshot } from './health';
import { createIdGenerator } from './ids';
import { MemorySpool } from './memory-spool';
import { requestOf } from './request-link';
import { scrubEvent, type ScrubOptions } from './scrub';
import type { StackParseOptions } from './stack';
import { formatTraceparent, shouldPropagate, type PropagationTarget, type TraceContext } from './trace';
import { createFetchTransport, eventsEndpoint, parseDsn, type FetchLike } from './transport';
import { hashToUnit, type Unsubscribe } from './util';
import {
  LIMITS,
  type AppInfo,
  type ArgusEvent,
  type DeviceInfo,
  type EventKind,
  type Level,
  type Mechanism,
  type Outcome,
  type Platform,
  type SdkInfo,
  type Span,
} from './wire';

export const CORE_SDK_VERSION = '0.5.0';

export interface ArgusOptions {
  /** `https://<ingest key>@<host>[:port]`. Alternatively pass `endpoint` + `ingestKey`, or a custom `transport`. */
  dsn?: string;
  /** Base URL (`https://host`), used with `ingestKey`. */
  endpoint?: string;
  ingestKey?: string;
  /** Default true. When false every API is a no-op. */
  enabled?: boolean;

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
  /** Size of the in-memory ring that holds breadcrumbs and sampled-out events until an error needs them. Default 100. */
  ringSize?: number;
  /**
   * What an error takes out of the ring. `process` (default): everything — right for one user per
   * runtime (browser, mobile). `trace`: only entries of the error's own trace plus entries that
   * have no trace — right for servers, where many requests share the process.
   */
  ringScope?: 'process' | 'trace';
  scrub?: ScrubOptions;
  /** Last chance to drop (return null) or edit an event. Runs before scrubbing; must be fast and must not throw. */
  beforeSend?: (event: ArgusEvent) => ArgusEvent | null;
  stack?: StackParseOptions;
  /** First-party origins that receive `traceparent`. Default none. */
  tracePropagationTargets?: PropagationTarget[];
  /** Periodic `sdk.health` emission when counters changed. 0 disables. Default 5 min. */
  healthIntervalMs?: number;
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
  /** Override the event time (ms since epoch), e.g. for a span that started earlier. */
  occurredAtMs?: number;
  /** Do not attach any subject (used when the identity changed while the work was in flight). */
  omitSubject?: boolean;
  /**
   * Overrides sampling for this one event. `always`: sent whatever the sample rate says (a failed
   * or slow dependency call). `ring`: never sent by itself — it waits in the breadcrumb ring and
   * travels only with an error that follows (a successful dependency call: high volume, useful
   * only as context). Aging out of the ring is not counted as a drop.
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

  private readonly timers: Timers;
  private readonly spool: Spool;
  private readonly engine: DeliveryEngine | undefined;
  private readonly sessionStore: SessionStore | undefined;
  private readonly unsubscribe: Unsubscribe[] = [];
  private readonly ring: ArgusEvent[] = [];
  private readonly ringSize: number;
  private readonly sampleRate: number;
  private readonly sessionsEnabled: boolean;
  private readonly sessionTimeoutMs: number;

  private sequence = 0;
  private subjectId: string | undefined;
  private identityEpoch = 0;
  private session: PersistedSession | undefined;
  private sessionSampled = true;
  private sessionSavedAt = 0;
  private healthTimer: unknown;
  private healthRevision = -1;
  private closed = false;

  constructor(options: ArgusOptions) {
    this.options = options;
    this.clock = options.clock ?? createSystemClock();
    this.timers = options.timers ?? createSystemTimers();
    this.ids = options.ids ?? createIdGenerator({ now: () => this.clock.now() });
    this.runtimeId = this.ids.uuid();
    this.spool = options.spool ?? new MemorySpool();
    this.sessionStore = options.sessionStore;
    this.ringSize = Math.max(0, options.ringSize ?? LIMITS.BREADCRUMB_RING);
    this.sampleRate = Math.min(1, Math.max(0, options.sampleRate ?? 1));
    this.sessionsEnabled = options.sessions !== false;
    this.sessionTimeoutMs = options.sessionTimeoutMs ?? LIMITS.SESSION_TIMEOUT_MS;

    let transport = options.transport;
    let ingestUrl: string | undefined;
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
        }
      }
      const fetchImpl = options.fetch ?? (globalThis as { fetch?: FetchLike }).fetch;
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
      this.engine = new DeliveryEngine(options.flushLock ? { ...deps, flushLock: options.flushLock } : deps);
      const lc = options.lifecycle;
      if (lc) {
        this.sub(lc.onBackground?.(() => void this.flush({ keepalive: true })));
        this.sub(lc.onForeground?.(() => void this.flush()));
        this.sub(lc.onOnline?.(() => this.engine?.notifyOnline()));
      }
      // Leftovers from a previous run (durable spool) should not wait for the first new event.
      void this.spool.size().then(
        (s) => {
          if (s.count > 0) void this.flush();
        },
        () => this.health.drop('spool_error'),
      );
      this.scheduleHealth();
    }
  }

  private sub(u: Unsubscribe | undefined): void {
    if (typeof u === 'function') this.unsubscribe.push(u);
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
      this.ring.length = 0;
      if (this.sessionsEnabled && this.enabled) this.startSession(this.clock.now());
    }, undefined);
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
    const ev = this.build({ kind: 'session', name: 'session.start', level: 'info' }, now);
    if (ev) this.route(ev);
  }

  private persistSession(now: number, force: boolean): void {
    if (!this.sessionStore || !this.session) return;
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
    if (!this.session && this.sessionStore) {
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
    const o = this.options;
    const ambient = this.guard(() => o.contextProvider?.(), undefined);
    const ev: ArgusEvent = {
      event_id: this.ids.uuid(),
      kind: input.kind,
      occurred_at: new Date(input.occurredAtMs ?? now).toISOString(),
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
    // Scrub BEFORE the event can reach the spool (or an emergency record).
    return scrubEvent(out, o.scrub);
  }

  private isSampled(ev: ArgusEvent): boolean {
    if (this.sampleRate >= 1) return true;
    if (this.session && ev.session_id === this.session.id) return this.sessionSampled;
    return hashToUnit(ev.session_id ?? ev.trace_id ?? this.runtimeId) < this.sampleRate;
  }

  /** Applies session sampling: send, or hold in the breadcrumb ring until an error promotes it. */
  private route(ev: ArgusEvent): void {
    const engine = this.engine;
    if (!engine) return;
    if (ev.kind === 'error' || ev.kind === 'crash') {
      if (this.ring.length > 0) {
        if (this.options.ringScope === 'trace') {
          const keep: ArgusEvent[] = [];
          for (const crumb of this.ring) {
            if (crumb.trace_id === undefined || crumb.trace_id === ev.trace_id) engine.enqueue(crumb);
            else keep.push(crumb);
          }
          this.ring.length = 0;
          this.ring.push(...keep);
        } else {
          for (const crumb of this.ring) engine.enqueue(crumb);
          this.ring.length = 0;
        }
      }
      engine.enqueue(ev);
      return;
    }
    if (ev.kind === 'session' || ev.kind === 'health' || this.isSampled(ev)) {
      engine.enqueue(ev);
      return;
    }
    this.hold(ev, true);
  }

  /** Keeps an event in the ring: it is sent only if an error follows while it is still there. */
  private hold(ev: ArgusEvent, countAsDrop: boolean): void {
    // A breadcrumb that ages out was never owed to the server: only sampled-out telemetry counts.
    if (this.ringSize === 0) {
      if (countAsDrop) this.health.drop('sampled_out');
      return;
    }
    this.ring.push(ev);
    if (this.ring.length > this.ringSize) {
      this.ring.shift();
      if (countAsDrop) this.health.drop('sampled_out');
    }
  }

  /**
   * Records context for a possible later error WITHOUT sending anything now: the breadcrumb waits
   * in the ring and is delivered (in order, with its own timestamp) only when an error or crash
   * is captured. Use `track` for events that matter on their own.
   */
  breadcrumb(name: string, attrs?: Record<string, unknown>, opts: Pick<TrackOptions, 'level' | 'operationId'> = {}): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => {
      const input: EventInput = { kind: 'domain', name: String(name), level: opts.level ?? 'info' };
      if (attrs) input.attributes = attrs;
      if (opts.operationId) input.operation_id = opts.operationId;
      const ev = this.build(input, this.clock.now());
      if (ev) this.hold(ev, false);
    }, undefined);
  }

  /** Generic event emission for collectors. Returns the event id, or undefined when dropped/disabled. */
  emit(input: EventInput): string | undefined {
    if (!this.enabled || this.closed) return undefined;
    return this.guard(() => {
      const now = this.clock.now();
      if (this.sessionsEnabled && input.kind !== 'health') this.touchSession(now);
      const ev = this.build(input, now);
      if (!ev) return undefined;
      if (input.delivery === 'ring') this.hold(ev, false);
      else if (input.delivery === 'always') this.engine?.enqueue(ev);
      else this.route(ev);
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
        if (opts.traceId) input.trace_id = opts.traceId;
        if (opts.spanId) input.span_id = opts.spanId;
        if (opts.parentSpanId) input.parent_span_id = opts.parentSpanId;
        if (opts.requestId) input.request_id = opts.requestId;
        this.stampRequest(input, thrown, opts);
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

  /** Spools an event that was built earlier by this SDK (e.g. a drained emergency record). */
  ingestPrepared(event: ArgusEvent): void {
    if (!this.enabled || this.closed) return;
    this.guard(() => {
      if (!event || typeof event.event_id !== 'string' || typeof event.kind !== 'string') return;
      // Scrubbing is idempotent; re-apply in case the record was written by an older SDK.
      this.route(scrubEvent(event, this.options.scrub));
    }, undefined);
  }

  startOperation(name: string, attrs?: Record<string, unknown>, opts?: OperationOptions): OperationHandle {
    if (!this.enabled || this.closed) return NOOP_OPERATION(name);
    // The flag is set after the caller's attributes: an app attribute named `critical` cannot unset it.
    const marked = opts?.critical === true ? { critical: true } : undefined;
    return this.guard((): OperationHandle => {
      const operationId = this.ids.uuid();
      const startedMono = this.clock.monotonic();
      const epoch = this.identityEpoch;
      let done = false;
      const start: EventInput = { kind: 'domain', name: `${name}.started`, level: 'info', operation_id: operationId };
      if (attrs || marked) start.attributes = { ...attrs, ...marked };
      this.emit(start);
      const finish = (suffix: string, outcome: Outcome, level: Level, extra?: Record<string, unknown>, errorCode?: string): void => {
        if (done) return;
        done = true;
        const attributes: Record<string, unknown> = { ...attrs, ...extra, ...marked };
        // The user changed mid-operation: the result must not be attributed to the new subject.

        const input: EventInput = {
          kind: 'domain',
          name: `${name}.${suffix}`,
          level,
          operation_id: operationId,
          outcome,
          duration_ms: this.clock.monotonic() - startedMono,
        };
        if (Object.keys(attributes).length > 0) input.attributes = attributes;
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
    if (!this.engine) return Promise.resolve(true);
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
      size = await this.spool.size();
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
      ring_depth: this.ring.length,
      sdk_errors: h.sdkErrors,
      capabilities: { ...h.capabilities },
    };
    if (h.lastSuccessAt !== undefined) snap.last_success_at = new Date(h.lastSuccessAt).toISOString();
    if (h.lastFailure) snap.last_failure = h.lastFailure;
    return snap;
  }

  /** Emits one `sdk.health` event now. */
  async emitHealth(): Promise<void> {
    if (!this.enabled || this.closed) return;
    try {
      const snap = await this.getHealth();
      this.healthRevision = this.health.revision;
      this.emit({ kind: 'health', name: 'sdk.health', level: 'info', attributes: healthAttributes(snap) });
    } catch {
      this.health.sdkError();
    }
  }

  private scheduleHealth(): void {
    const interval = this.options.healthIntervalMs ?? 5 * 60 * 1000;
    if (interval <= 0 || this.closed) return;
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
    this.closed = true;
    if (this.healthTimer !== undefined) this.timers.clearTimeout(this.healthTimer);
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

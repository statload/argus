/**
 * What the dependency integrations (`/pg`, `/redis`, `/http`) share: one call → one event, the
 * sampling rule, and the per-fingerprint duration statistics (wire-v1 §3, ADR 0016).
 *
 * Sampling. A dependency call is the highest-volume thing a server does, so:
 *   - a FAILED or SLOW call (per-integration `slowMs`) is always sent — up to
 *     `maxSentPerMinute` per fingerprint; beyond that (a dependency that is down fails every
 *     call) it is treated like a successful one, and still counted;
 *   - a successful call inside a request / job waits in the flight recorder (class `dependency`) and is sent only
 *     with an error of the same trace (`ringScope: 'trace'`), unless its trace falls into
 *     `sampleRate` (deterministic by trace id, default 0);
 *   - a successful call outside any request / job context produces no event at all.
 * Because that makes the stored spans a biased sample (slow and failed calls, and the ones
 * around errors), the baseline cannot come from them: every call is also counted here, per
 * fingerprint, into a fixed histogram that is sent as ONE `argus.dependency.stats` event per
 * minute per process — numbers only.
 */
import { getClient, globalSingleton, hashToUnit, type ArgusClient, type EventInput, type Outcome } from '@getargus/core';
import { getContext, runInContext, type ArgusContext } from './context';

export interface DependencyOptions {
  /** A call at least this slow is always sent, whatever the sampling says. */
  slowMs?: number;
  /**
   * Share of traces (0..1, deterministic by trace id) whose successful calls are sent even
   * without an error. Default 0: successful calls travel only with an error of their trace.
   */
  sampleRate?: number;
  /**
   * Failed / slow calls of ONE fingerprint that are sent on their own per minute. Default 30.
   * The rest wait in the ring like successful calls (so the one that failed a request still
   * arrives with that request's error) and all of them stay in the statistics.
   */
  maxSentPerMinute?: number;
}

export type DependencySystem = 'postgresql' | 'redis' | 'http';

export const DEPENDENCY_STATS_EVENT = 'argus.dependency.stats';
/** Upper bounds (ms, inclusive) of the duration histogram; one more bucket holds everything above. */
export const DURATION_BUCKETS_MS = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000, 2000, 5000, 10000, 30000, 60000] as const;
const STATS_INTERVAL_MS = 60_000;
/** Fingerprints counted per interval; calls beyond that are counted in `overflow_calls` only. */
const MAX_TRACKED_FINGERPRINTS = 600;
/** Entries per stats event (attribute arrays hold at most 64 items). */
const MAX_ENTRIES_PER_EVENT = 60;

interface Counter {
  system: DependencySystem;
  calls: number;
  errors: number;
  buckets: number[];
  /** Failed / slow calls sent on their own in this interval. */
  sent: number;
}

interface StatsState {
  counters: Map<string, Counter>;
  overflow: number;
  since: number;
  timer: ReturnType<typeof setInterval> | undefined;
}

const stats = (): StatsState =>
  globalSingleton('node.dependencyStats', () => ({ counters: new Map<string, Counter>(), overflow: 0, since: Date.now(), timer: undefined }) as StatsState);

export function bucketOf(durationMs: number): number {
  for (let i = 0; i < DURATION_BUCKETS_MS.length; i++) if (durationMs <= DURATION_BUCKETS_MS[i]!) return i;
  return DURATION_BUCKETS_MS.length;
}

/** Counts the call; the counter is `undefined` for a fingerprint beyond what one interval tracks. */
function observe(system: DependencySystem, fingerprint: string, durationMs: number, failed: boolean): Counter | undefined {
  const s = stats();
  let c = s.counters.get(fingerprint);
  if (!c) {
    if (s.counters.size >= MAX_TRACKED_FINGERPRINTS) {
      s.overflow++;
      return undefined;
    }
    c = { system, calls: 0, errors: 0, buckets: new Array<number>(DURATION_BUCKETS_MS.length + 1).fill(0), sent: 0 };
    s.counters.set(fingerprint, c);
  }
  c.calls++;
  if (failed) c.errors++;
  c.buckets[bucketOf(durationMs)]!++;
  if (!s.timer) {
    s.timer = setInterval(flushDependencyStats, STATS_INTERVAL_MS);
    // Statistics never keep a process alive.
    (s.timer as { unref?: () => void }).unref?.();
  }
  return c;
}

/**
 * Sends the statistics collected so far (`argus.dependency.stats`) and starts a new interval.
 * Runs by itself once a minute; call it before `flush()` where the process does not live that
 * long (serverless).
 */
export function flushDependencyStats(): void {
  const s = stats();
  const client = getClient();
  const now = Date.now();
  const entries = [...s.counters.entries()].map(([f, c]) => ({ f, s: c.system, n: c.calls, e: c.errors, b: c.buckets }));
  const overflow = s.overflow;
  const interval = now - s.since;
  s.counters = new Map();
  s.overflow = 0;
  s.since = now;
  if (!client?.active) {
    // Disabled, closed or consent withheld: the interval stops; the next call starts it again.
    if (s.timer) clearInterval(s.timer);
    s.timer = undefined;
    return;
  }
  if (entries.length === 0 && overflow === 0) return;
  try {
    // Outside any request: the statistics belong to the process, not to whoever triggered the flush.
    runInContext(undefined, () => {
      for (let i = 0; i < Math.max(entries.length, 1); i += MAX_ENTRIES_PER_EVENT) {
        const attributes: Record<string, unknown> = { interval_ms: interval, entries: entries.slice(i, i + MAX_ENTRIES_PER_EVENT) };
        if (i === 0 && overflow > 0) attributes.overflow_calls = overflow;
        client.emit({ kind: 'health', name: DEPENDENCY_STATS_EVENT, level: 'info', attributes });
      }
    });
  } catch {
    client.health.sdkError();
  }
}

/** Test hook: forgets collected statistics and stops the timer. */
export function resetDependencyStats(): void {
  const s = stats();
  if (s.timer) clearInterval(s.timer);
  s.timer = undefined;
  s.counters = new Map();
  s.overflow = 0;
  s.since = Date.now();
}

/** One call in flight. Ids are made on first use: most calls end without an event. */
export class CallStart {
  readonly parentSpanId: string | undefined;
  readonly startWall: number;
  readonly startMono: number;
  private trace: string | undefined;
  private span: string | undefined;

  constructor(
    readonly client: ArgusClient,
    /** Context of the caller, kept for the emit: completion callbacks fire elsewhere. */
    readonly ctx: Readonly<ArgusContext> | undefined,
  ) {
    this.trace = ctx?.trace_id;
    this.parentSpanId = ctx?.trace_id !== undefined ? ctx.span_id : undefined;
    this.startWall = client.clock.now();
    this.startMono = client.clock.monotonic();
  }

  get traceId(): string {
    return (this.trace ??= this.client.ids.traceId());
  }

  get spanId(): string {
    return (this.span ??= this.client.ids.spanId());
  }

  /** What an error or response of this call is linked to (request-link.ts in the core). */
  get link(): { trace_id: string; span_id: string; parent_span_id?: string } {
    const out: { trace_id: string; span_id: string; parent_span_id?: string } = { trace_id: this.traceId, span_id: this.spanId };
    if (this.parentSpanId) out.parent_span_id = this.parentSpanId;
    return out;
  }
}

/** Start of a dependency call in the caller's context; `undefined` when the SDK is off. */
export function beginCall(): CallStart | undefined {
  const client = getClient();
  return client?.active ? new CallStart(client, getContext()) : undefined;
}

const PENDING = 'node.pendingPatches';

/**
 * For the instrument functions: `true` when `init` ran and the SDK is disabled — nothing would be
 * recorded, so nothing is patched.
 */
export function sdkOff(): boolean {
  const client = getClient();
  return client !== undefined && !client.enabled;
}

/**
 * A patch made before `init`: kept when `init` enables the SDK, undone when it does not
 * (`settlePatches`). Process-wide, so a bundle's own copy of this package is covered too.
 */
export function patched(undo: () => void): void {
  if (!getClient()) globalSingleton<(() => void)[]>(PENDING, () => []).push(undo);
}

/** Called by `init`: removes the patches made before it when the SDK turned out disabled. */
export function settlePatches(enabled: boolean): void {
  const list = globalSingleton<(() => void)[]>(PENDING, () => []);
  for (const undo of list.splice(0)) {
    if (enabled) continue;
    try {
      undo();
    } catch {
      /* a patch someone else wrapped again stays: it records nothing */
    }
  }
}

export interface CallEnd {
  system: DependencySystem;
  /** `span` for datastore calls, `network` for outgoing HTTP (`http.client`, as the other SDKs). */
  eventKind: 'span' | 'network';
  /** Never scrubbed by the server: must not hold a value. */
  name: string;
  fingerprint: string;
  attributes: Record<string, unknown>;
  failed: boolean;
  /** Left out when the call does not say (an HTTP 4xx). */
  outcome?: Outcome;
  /** A code, never a message: `[A-Za-z0-9_]{1,40}`. Anything else is dropped. */
  errorCode?: string | undefined;
  /** Blocking commands wait by design: never "slow". */
  neverSlow?: boolean;
}

const RE_CODE = /^[A-Za-z0-9_]{1,40}$/;
const DEFAULT_MAX_SENT_PER_MINUTE = 30;

/** Records the end of a call: statistics always, an event by the sampling rule above. */
export function endCall(start: CallStart, end: CallEnd, options: DependencyOptions, defaultSlowMs: number): void {
  const { client } = start;
  try {
    const durationMs = Math.max(0, client.clock.monotonic() - start.startMono);
    const counter = observe(end.system, end.fingerprint, durationMs, end.failed);
    const slowMs = options.slowMs ?? defaultSlowMs;
    const slow = !end.neverSlow && durationMs >= slowMs;
    let delivery: EventInput['delivery'];
    // An untracked fingerprint has no budget of its own: it goes the way of a successful call.
    if ((end.failed || slow) && counter && counter.sent < (options.maxSentPerMinute ?? DEFAULT_MAX_SENT_PER_MINUTE)) {
      counter.sent++;
      delivery = 'always';
    } else if (start.parentSpanId === undefined) return;
    else if (!(options.sampleRate && options.sampleRate > 0 && hashToUnit(start.traceId) < options.sampleRate)) delivery = 'ring';
    const attributes = slow ? { ...end.attributes, slow_threshold_ms: slowMs } : end.attributes;
    const input: EventInput = {
      kind: end.eventKind,
      name: end.name,
      level: end.failed ? 'warning' : 'info',
      trace_id: start.traceId,
      span_id: start.spanId,
      duration_ms: durationMs,
      occurredAtMs: start.startWall,
      attributes,
    };
    if (delivery) input.delivery = delivery;
    if (start.parentSpanId) input.parent_span_id = start.parentSpanId;
    if (end.outcome) input.outcome = end.outcome;
    if (end.errorCode && RE_CODE.test(end.errorCode)) input.error_code = end.errorCode;
    if (end.eventKind === 'span') {
      input.span = { kind: 'client', start: new Date(start.startWall).toISOString(), status: end.failed ? 'error' : end.outcome === 'ok' ? 'ok' : 'unset' };
    }
    runInContext(start.ctx, () => client.emit(input));
  } catch {
    client.health.sdkError();
  }
}

/** Node / undici error code of a failure, looking through `cause` (fetch wraps the socket error). */
export function errnoOf(err: unknown): string | undefined {
  let cur: unknown = err;
  for (let i = 0; i < 4 && cur && typeof cur === 'object'; i++) {
    const code = (cur as { code?: unknown }).code;
    if (typeof code === 'string' && RE_CODE.test(code)) return code;
    cur = (cur as { cause?: unknown }).cause;
  }
  return undefined;
}

const CONNECTION_CODES = new Set([
  'ECONNREFUSED',
  'ECONNRESET',
  'EPIPE',
  'ENOTFOUND',
  'EAI_AGAIN',
  'EHOSTUNREACH',
  'ENETUNREACH',
  'ECONNABORTED',
  'UND_ERR_SOCKET',
  'UND_ERR_CLOSED',
  'UND_ERR_DESTROYED',
  'ERR_SOCKET_CLOSED',
]);
const TIMEOUT_CODES = new Set(['ETIMEDOUT', 'ESOCKETTIMEDOUT', 'UND_ERR_CONNECT_TIMEOUT', 'UND_ERR_HEADERS_TIMEOUT', 'UND_ERR_BODY_TIMEOUT', 'ERR_HTTP_REQUEST_TIMEOUT']);

/** `timeout` / `connection` for a transport-level code, else `undefined`. */
export function transportClass(code: string | undefined): 'timeout' | 'connection' | undefined {
  if (!code) return undefined;
  if (TIMEOUT_CODES.has(code)) return 'timeout';
  if (CONNECTION_CODES.has(code)) return 'connection';
  return undefined;
}

import type { ArgusEvent, Batch, BatchResponse, EventKind } from './wire';
import type { Unsubscribe } from './util';

/* ------------------------------------------------------------------ Clock */

export interface Clock {
  /** Wall clock, ms since Unix epoch. */
  now(): number;
  /** Monotonic ms since runtime start. Must never go backwards. */
  monotonic(): number;
}

export function createSystemClock(): Clock {
  const g = globalThis as { performance?: { now(): number } };
  const perf = g.performance && typeof g.performance.now === 'function' ? g.performance : undefined;
  const wallStart = Date.now();
  const perfStart = perf ? perf.now() : 0;
  let last = 0;
  return {
    now: () => Date.now(),
    monotonic: () => {
      const v = perf ? perf.now() - perfStart : Date.now() - wallStart;
      if (v > last) last = v;
      return Math.round(last);
    },
  };
}

/* ----------------------------------------------------------------- Timers */

export interface Timers {
  setTimeout(fn: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

export function createSystemTimers(): Timers {
  const g = globalThis as unknown as {
    setTimeout(fn: () => void, ms: number): unknown;
    clearTimeout(h: unknown): void;
  };
  return {
    setTimeout: (fn, ms) => {
      const h = g.setTimeout(fn, ms);
      // Never keep a Node process alive just for telemetry.
      const u = h as { unref?: () => void };
      if (u && typeof u.unref === 'function') u.unref();
      return h;
    },
    clearTimeout: (h) => g.clearTimeout(h),
  };
}

/* ------------------------------------------------------------ IdGenerator */

export interface IdGenerator {
  /** UUID (v7 recommended) for event/batch/session/operation ids. */
  uuid(): string;
  /** 32 lowercase hex, not all zero. */
  traceId(): string;
  /** 16 lowercase hex, not all zero. */
  spanId(): string;
}

/* ------------------------------------------------------------------ Spool */

/** Drop class, lowest value is evicted first (wire-v1 §9 drop priority). */
export const PRIORITY = { LOW: 0, NORMAL: 1, ERROR: 2, CRASH: 3 } as const;
export type Priority = (typeof PRIORITY)[keyof typeof PRIORITY];

export interface SpoolRecord {
  /** = event.event_id. Primary key; putting the same id twice overwrites. */
  id: string;
  kind: EventKind;
  priority: Priority;
  /** Serialized size of `event` in UTF-8 bytes. */
  bytes: number;
  /** Wall-clock ms when the record was spooled. */
  createdAt: number;
  /** Wall-clock ms after which the record must be pruned (TTL). */
  expiresAt: number;
  /** Already scrubbed and size-limited. */
  event: ArgusEvent;
}

export interface SpoolSize {
  count: number;
  bytes: number;
}

export interface PruneOptions {
  now: number;
  maxBytes: number;
  maxEvents: number;
}

export interface PruneResult {
  /** Records removed because `expiresAt <= now`. */
  expired: number;
  /** Records evicted for capacity, per priority class. */
  evicted: { [priority: number]: number };
}

/**
 * Durable (or best-effort) queue. All methods are async and may reject; the delivery engine
 * catches every rejection and reports it through health — an adapter must never be required
 * to be infallible.
 */
export interface Spool {
  /** Identifier reported in health, e.g. `memory`, `indexeddb`, `file`, `sqlite`. */
  readonly kind: string;
  put(records: SpoolRecord[]): Promise<void>;
  /** Oldest-first, without removing. Stops before exceeding either bound (always returns >= 1 if non-empty). */
  peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]>;
  /** Remove records the server confirmed (`accepted` / `duplicate`). */
  ack(ids: string[]): Promise<void>;
  /** Remove records that are dropped (rejected, too large, bad request). */
  delete(ids: string[]): Promise<void>;
  size(): Promise<SpoolSize>;
  /** Remove expired records, then evict lowest priority / oldest first until within bounds. */
  prune(opts: PruneOptions): Promise<PruneResult>;
  /** Removes every record and, where it can, the storage itself (consent withheld). Resolves how many records it removed. */
  clear?(): Promise<number>;
  close?(): Promise<void>;
}

/* -------------------------------------------------------------- Transport */

export interface TransportRequest {
  batch: Batch;
  /** `JSON.stringify(batch)`, computed once by the engine. */
  body: string;
  /** Page is going away / app is backgrounding: use keepalive or beacon semantics. */
  keepalive?: boolean;
  /**
   * The capture-time send of an error: a transport with `sendBeacon` uses it first. The browser
   * hands a beacon over to be sent after the document is gone; a keepalive fetch issued just
   * before a navigation or a tab close is cancelled by some engines (WebKit). No response comes
   * back, so the event stays queued and the next delivery sends it again (deduplicated by id).
   */
  beacon?: boolean;
  timeoutMs: number;
}

export type TransportOutcome =
  /** The server answered. `response` is set only for a well-formed 200 body. */
  | { type: 'response'; status: number; response?: BatchResponse; retryAfterMs?: number }
  /** Network error or timeout: delivery state unknown, retry with the same event ids. */
  | { type: 'network_error'; timeout?: boolean; message?: string }
  /** Handed to a fire-and-forget channel (sendBeacon). NOT an ACK: records stay spooled. */
  | { type: 'unconfirmed' };

export interface Transport {
  send(request: TransportRequest): Promise<TransportOutcome>;
  /** Largest body the keepalive channel can carry; the engine sizes keepalive batches to fit. */
  readonly keepaliveMaxBytes?: number;
}

/* -------------------------------------------------------------- Lifecycle */

export interface Lifecycle {
  /** App/page is being hidden or backgrounded → best-effort keepalive flush. */
  onBackground?(cb: () => void): Unsubscribe;
  /** App/page is visible again → resume flushing. */
  onForeground?(cb: () => void): Unsubscribe;
  /** Connectivity regained → retry immediately, ignoring transient backoff. */
  onOnline?(cb: () => void): Unsubscribe;
}

/* ----------------------------------------------------------- SessionStore */

export interface PersistedSession {
  id: string;
  /** Wall-clock ms of the last activity. */
  lastActivityAt: number;
  startedAt: number;
}

/** Optional synchronous persistence so a session survives a reload / JS runtime restart. */
export interface SessionStore {
  load(): PersistedSession | null | undefined;
  save(session: PersistedSession): void;
}

/* -------------------------------------------------------- ContextProvider */

/** Ambient per-request/job context (e.g. AsyncLocalStorage in Node). Overrides global scope. */
export interface AmbientContext {
  subject_id?: string;
  session_id?: string;
  operation_id?: string;
  request_id?: string;
  trace_id?: string;
  span_id?: string;
  parent_span_id?: string;
  attributes?: Record<string, unknown>;
  /** Flag evaluations of this request / job, merged over the client's set on error events. */
  flags?: Record<string, unknown>;
}

export type ContextProvider = () => AmbientContext | undefined;

/** Serialises a flush cycle across tabs/processes. Return `false` when another owner holds it. */
export type FlushLock = (run: () => Promise<void>) => Promise<boolean>;

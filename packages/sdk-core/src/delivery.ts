/**
 * Delivery engine: spool → batch → transport → per-event ACK handling (wire-v1 §7–§9).
 *
 * Invariants:
 *  - a record is removed from the spool only after the server confirmed it (or it is terminally
 *    rejected / expired / evicted, each counted by reason);
 *  - an event id never changes across retries; a retried identical batch reuses its batch_id;
 *  - nothing in here throws into the host app.
 */
import type { Clock, FlushLock, IdGenerator, Spool, SpoolRecord, Timers, Transport, TransportOutcome } from './adapters';
import { fitEvent, priorityOf } from './fit';
import type { HealthState } from './health';
import { DEFAULTABLE_FIELDS, LIMITS, SCHEMA_VERSION, type ArgusEvent, type Batch, type BatchDefaults, type SdkInfo } from './wire';

export interface DeliveryConfig {
  flushIntervalMs: number;
  flushAt: number;
  batchBytes: number;
  maxBatchEvents: number;
  maxSpoolBytes: number;
  maxSpoolEvents: number;
  ttlNormalMs: number;
  ttlErrorMs: number;
  requestTimeoutMs: number;
  retryBaseMs: number;
  retryCapMs: number;
  circuitBaseMs: number;
  circuitCapMs: number;
}

export const DEFAULT_DELIVERY_CONFIG: DeliveryConfig = {
  flushIntervalMs: LIMITS.FLUSH_INTERVAL_MS,
  flushAt: LIMITS.FLUSH_AT_EVENTS,
  batchBytes: LIMITS.BATCH_TARGET_BYTES,
  maxBatchEvents: LIMITS.FLUSH_AT_EVENTS,
  maxSpoolBytes: LIMITS.SPOOL_MAX_BYTES,
  maxSpoolEvents: 10_000,
  ttlNormalMs: LIMITS.TTL_NORMAL_MS,
  ttlErrorMs: LIMITS.TTL_ERROR_MS,
  requestTimeoutMs: 15_000,
  retryBaseMs: LIMITS.RETRY_BASE_MS,
  retryCapMs: LIMITS.RETRY_CAP_MS,
  circuitBaseMs: LIMITS.CIRCUIT_BASE_MS,
  circuitCapMs: LIMITS.CIRCUIT_CAP_MS,
};

export interface DeliveryDeps {
  spool: Spool;
  transport: Transport;
  clock: Clock;
  timers: Timers;
  ids: IdGenerator;
  /** Uniform [0, 1) for full jitter. */
  random: () => number;
  sdk: SdkInfo;
  health: HealthState;
  config: DeliveryConfig;
  flushLock?: FlushLock;
}

export interface FlushOptions {
  /** Page/app is going away: use the transport's keepalive channel and size the batch to fit it. */
  keepalive?: boolean;
  /** Resolve after at most this long even if delivery is still in flight (serverless). */
  timeoutMs?: number;
  /** Ignore transient retry backoff (never the credential circuit breaker). */
  ignoreBackoff?: boolean;
}

const OVERFLOW_REASON = ['overflow_low', 'overflow_normal', 'overflow_error', 'overflow_crash'];
const MAX_ROUNDS_PER_CYCLE = 200;
const MIN_RETRY_MS = 50;
/** Events kept in RAM for the going-away send; older ones are durable in the spool by then. */
const TAIL_MAX_EVENTS = 100;
/** Accepted events waiting for the spool write, at most (then the lowest priority is dropped). */
const PENDING_MAX_EVENTS = 1000;
const PENDING_MAX_BYTES = 4 * 1024 * 1024;
/**
 * Errors sent the moment they are captured, on the keepalive channel (browser): a page that goes
 * away in the same task as the error leaves no time for the spool write or the batch timer.
 * A token bucket bounds it: a loop of a thousand errors makes `IMMEDIATE_BURST` requests and then
 * one per `IMMEDIATE_REFILL_MS`; the rest go with the next batch as before.
 */
const IMMEDIATE_BURST = 3;
const IMMEDIATE_REFILL_MS = 10_000;

/** Hoists fields that are identical in every event into `defaults` (keeps batches small). */
export function buildBatch(events: ArgusEvent[], batchId: string, sdk: SdkInfo, sentAt: string): Batch {
  const batch: Batch = { schema_version: SCHEMA_VERSION, batch_id: batchId, sent_at: sentAt, sdk, events };
  if (events.length < 2) return batch;
  const defaults: BatchDefaults = {};
  const hoisted: (keyof BatchDefaults)[] = [];
  for (const field of DEFAULTABLE_FIELDS) {
    const first = events[0]![field];
    if (first === undefined) continue;
    // Object fields (`device`, `app`) are usually the same object in every event: the same
    // reference is equal without serialising it (the comparison itself is unchanged).
    let ref: unknown;
    let same = true;
    for (let i = 1; i < events.length; i++) {
      const v = events[i]![field];
      if (v === first) continue;
      ref ??= typeof first === 'object' ? JSON.stringify(first) : first;
      if (v === undefined || (typeof v === 'object' ? JSON.stringify(v) : v) !== ref) {
        same = false;
        break;
      }
    }
    if (same) {
      (defaults as Record<string, unknown>)[field] = first;
      hoisted.push(field);
    }
  }
  if (hoisted.length === 0) return batch;
  batch.defaults = defaults;
  // Copies without the hoisted fields, built without `delete` (which turns an object into a slow,
  // several times larger dictionary): same keys in the same order.
  const skip = new Set<string>(hoisted);
  batch.events = events.map((ev) => {
    const copy = {} as Record<string, unknown>;
    for (const k in ev) if (!skip.has(k) && Object.prototype.hasOwnProperty.call(ev, k)) copy[k] = ev[k as keyof ArgusEvent];
    return copy as unknown as ArgusEvent;
  });
  return batch;
}

export class DeliveryEngine {
  private readonly d: DeliveryDeps;
  private writeChain: Promise<void> = Promise.resolve();
  /** Accepted, not yet handed to the spool (bounded, see `addPending`). */
  private pending: SpoolRecord[] = [];
  private pendingBytes = 0;
  private writing = false;
  private timer: unknown;
  private timerDue = Infinity;
  private cycle: Promise<void> | null = null;
  private backoffUntil = 0;
  private circuitUntil = 0;
  private failures = 0;
  private authFailures = 0;
  private batchLimit: number;
  private lastBatch: { key: string; batchId: string } | undefined;
  private closed = false;
  /** Consent withheld: no cycle is scheduled, also not by a write that was in flight (`stop` / `resume`). */
  private paused = false;
  private failedThisCycle = false;
  /** Enqueued in this run and not yet settled by the server, oldest first (see `sendTail`). */
  private readonly tail = new Map<string, SpoolRecord>();
  /** Ids inside a going-away request that has not answered; the normal cycle leaves them alone. */
  private readonly tailInFlight = new Set<string>();
  /** Of those, the ones sent at capture: a going-away send includes them again (same event id). */
  private readonly immediateInFlight = new Set<string>();
  private immediateTokens = IMMEDIATE_BURST;
  private immediateRefilledAt = -Infinity;

  constructor(deps: DeliveryDeps) {
    this.d = deps;
    this.batchLimit = Math.min(deps.config.maxBatchEvents, LIMITS.MAX_BATCH_EVENTS);
  }

  /**
   * Spools an already-scrubbed event. Fire-and-forget: acceptance into RAM happens now, the
   * durable write completes asynchronously (await `settled()` / `flush()` to observe it).
   */
  enqueue(event: ArgusEvent): void {
    try {
      const fitted = fitEvent(event);
      if (!fitted) {
        this.d.health.drop('too_large');
        return;
      }
      const now = this.d.clock.now();
      const occurred = Date.parse(fitted.event.occurred_at);
      const isError = fitted.event.kind === 'error' || fitted.event.kind === 'crash';
      const ttl = isError ? this.d.config.ttlErrorMs : this.d.config.ttlNormalMs;
      const record: SpoolRecord = {
        id: fitted.event.event_id,
        kind: fitted.event.kind,
        priority: priorityOf(fitted.event),
        bytes: fitted.bytes,
        createdAt: now,
        expiresAt: (Number.isFinite(occurred) && occurred <= now ? occurred : now) + ttl,
        event: fitted.event,
      };
      this.tail.set(record.id, record);
      if (this.tail.size > TAIL_MAX_EVENTS) this.tail.delete(this.tail.keys().next().value!);
      this.addPending(record);
      if (!this.writing) {
        this.writing = true;
        this.writeChain = this.writeChain.then(() => this.writePending());
      }
      // The pending write still lands (same record, same id): the capture-time send only adds an
      // early copy, which the server dedups; an ack waits for the write (see sendTail).
      if (isError && this.d.transport.keepaliveMaxBytes !== undefined && this.takeImmediate()) this.sendTail([record], true);
    } catch {
      this.d.health.sdkError();
    }
  }

  /**
   * Events accepted but not yet written are bounded: when the spool cannot keep up (a slow disk,
   * or a full spool whose every write prunes), the lowest-priority, oldest one is dropped — the
   * spool's own eviction rule, counted the same way — instead of the app's memory growing.
   */
  private addPending(record: SpoolRecord): void {
    this.pending.push(record);
    this.pendingBytes += record.bytes;
    while (this.pending.length > PENDING_MAX_EVENTS || (this.pendingBytes > PENDING_MAX_BYTES && this.pending.length > 1)) {
      let victim = 0;
      for (let i = 1; i < this.pending.length; i++) if (this.pending[i]!.priority < this.pending[victim]!.priority) victim = i;
      const [dropped] = this.pending.splice(victim, 1);
      this.pendingBytes -= dropped!.bytes;
      this.tail.delete(dropped!.id);
      this.d.health.drop(OVERFLOW_REASON[dropped!.priority] ?? 'overflow');
    }
  }

  /** Writes what is pending in batches: one spool write and at most one prune per batch. */
  private async writePending(): Promise<void> {
    while (this.pending.length > 0) {
      const batch = this.pending;
      this.pending = [];
      this.pendingBytes = 0;
      try {
        await this.d.spool.put(batch);
        const size = await this.d.spool.size();
        if (size.bytes > this.d.config.maxSpoolBytes || size.count > this.d.config.maxSpoolEvents) {
          await this.prune();
        }
        const urgent = size.count >= this.d.config.flushAt || size.bytes >= this.d.config.batchBytes;
        this.schedule(urgent ? 0 : this.d.config.flushIntervalMs);
      } catch {
        this.d.health.drop('spool_error', batch.length);
      }
    }
    this.writing = false;
  }

  /** Resolves when every event enqueued so far has been handed to the spool. */
  settled(): Promise<void> {
    return this.writeChain;
  }

  private async prune(): Promise<void> {
    const res = await this.d.spool.prune({
      now: this.d.clock.now(),
      maxBytes: this.d.config.maxSpoolBytes,
      maxEvents: this.d.config.maxSpoolEvents,
    });
    this.d.health.drop('ttl_expired', res.expired);
    for (const p of Object.keys(res.evicted)) {
      this.d.health.drop(OVERFLOW_REASON[Number(p)] ?? 'overflow', res.evicted[Number(p)]);
    }
  }

  /** Earliest monotonic time at which a send may be attempted. */
  private blockedUntil(ignoreBackoff: boolean): number {
    return Math.max(this.circuitUntil, ignoreBackoff ? 0 : this.backoffUntil);
  }

  private schedule(delayMs: number): void {
    if (this.closed || this.paused) return;
    const now = this.d.clock.monotonic();
    const due = Math.max(now + delayMs, this.blockedUntil(false));
    if (this.timer !== undefined && this.timerDue <= due) return;
    if (this.timer !== undefined) this.d.timers.clearTimeout(this.timer);
    this.timerDue = due;
    this.timer = this.d.timers.setTimeout(() => {
      this.timer = undefined;
      this.timerDue = Infinity;
      void this.flush();
    }, Math.max(0, due - now));
  }

  /**
   * Runs a delivery cycle (single-flight). Resolves `true` when the cycle finished, `false`
   * when `timeoutMs` elapsed first. Never rejects.
   */
  flush(opts: FlushOptions = {}): Promise<boolean> {
    const tail = opts.keepalive ? this.sendTail() : undefined;
    if (!this.cycle) {
      const run = this.runCycle(opts, tail)
        .catch(() => {
          this.d.health.sdkError();
        })
        .then(() => {
          if (this.cycle === run) this.cycle = null;
        });
      this.cycle = run;
    }
    const done = this.cycle.then(() => true);
    if (opts.timeoutMs === undefined) return done;
    return new Promise<boolean>((resolve) => {
      const t = this.d.timers.setTimeout(() => resolve(false), opts.timeoutMs!);
      void done.then(() => {
        this.d.timers.clearTimeout(t);
        resolve(true);
      });
    });
  }

  /** Connectivity regained: forget transient backoff and try now. */
  notifyOnline(): void {
    this.backoffUntil = 0;
    void this.flush({ ignoreBackoff: true });
  }

  close(): void {
    this.closed = true;
    this.stop();
  }

  /** Cancels the scheduled cycle (consent withheld); the next write schedules one again. */
  stop(): void {
    this.paused = true;
    if (this.timer !== undefined) this.d.timers.clearTimeout(this.timer);
    this.timer = undefined;
    this.timerDue = Infinity;
  }

  resume(): void {
    this.paused = false;
  }

  /**
   * Going-away send. A page that is being unloaded runs no further async work: the spool write of
   * an event emitted in the same `pagehide` / `visibilitychange` turn never completes, and the
   * normal cycle (await the write, take the lock, read the spool) never reaches the transport. So
   * the newest events are sent from RAM in the SAME turn, on the transport's keepalive channel.
   * The spool stays the source of truth: a confirmed event is acked there once its write landed,
   * anything unconfirmed is retried by the normal cycle with the same event id.
   * Returns nothing when there was nothing to send, else whether the server confirmed the request.
   */
  private takeImmediate(): boolean {
    const now = this.d.clock.monotonic();
    if (this.immediateRefilledAt === -Infinity) this.immediateRefilledAt = now;
    const refill = Math.floor((now - this.immediateRefilledAt) / IMMEDIATE_REFILL_MS);
    if (refill > 0) {
      this.immediateTokens = Math.min(IMMEDIATE_BURST, this.immediateTokens + refill);
      this.immediateRefilledAt += refill * IMMEDIATE_REFILL_MS;
    }
    if (this.immediateTokens <= 0) return false;
    this.immediateTokens--;
    return true;
  }

  /**
   * `only`: the records to send (the capture-time send of one error); otherwise the newest of the
   * tail. A going-away send takes records whose capture-time request has not answered again: that
   * request may be cancelled with the page (Firefox, WebKit), and the server dedups by event id.
   */
  private sendTail(only?: SpoolRecord[], immediate = false): Promise<boolean> | undefined {
    try {
      const { transport, clock } = this.d;
      // Only transports with a keepalive channel (browser); elsewhere async work survives.
      if (this.closed || transport.keepaliveMaxBytes === undefined) return undefined;
      if (clock.monotonic() < this.blockedUntil(false)) return undefined;
      const budget = Math.min(this.d.config.batchBytes, transport.keepaliveMaxBytes);
      // Newest first: those are the ones no earlier cycle can have delivered.
      const picked: SpoolRecord[] = [];
      let bytes = 0;
      for (const record of [...(only ?? this.tail.values())].reverse()) {
        if (this.tailInFlight.has(record.id) && (immediate || !this.immediateInFlight.has(record.id))) continue;
        if (picked.length >= this.batchLimit || (picked.length > 0 && bytes + record.bytes > budget)) break;
        picked.push(record);
        bytes += record.bytes;
      }
      if (picked.length === 0) return undefined;
      picked.reverse();
      const ids = picked.map((r) => r.id);
      const batch = buildBatch(
        picked.map((r) => r.event),
        this.d.ids.uuid(),
        this.d.sdk,
        new Date(clock.now()).toISOString(),
      );
      // No await before this call: the request must leave in the current turn.
      const sent = transport.send({ batch, body: JSON.stringify(batch), keepalive: true, ...(immediate ? { beacon: true } : {}), timeoutMs: this.d.config.requestTimeoutMs });
      for (const id of ids) this.tailInFlight.add(id);
      if (immediate) for (const id of ids) this.immediateInFlight.add(id);
      else for (const id of ids) this.immediateInFlight.delete(id);
      return sent
        .then(async (outcome) => {
          if (outcome.type !== 'response' || outcome.status !== 200 || !outcome.response) return false;
          const known = new Set(ids);
          const acked: string[] = [];
          for (const result of outcome.response.results) {
            const id = typeof result.event_id === 'string' ? result.event_id : typeof result.index === 'number' ? ids[result.index] : undefined;
            // Rejected / retryable results are left to the normal cycle, which owns that bookkeeping.
            if (id && known.delete(id) && (result.status === 'accepted' || result.status === 'duplicate')) acked.push(id);
          }
          if (acked.length === 0) return true;
          for (const id of acked) this.tail.delete(id);
          await this.writeChain; // an ack before the write landed would leave the record behind
          await this.d.spool.ack(acked);
          this.d.health.success(clock.now(), acked.length);
          return true;
        })
        .catch(() => false) // unknown delivery state: the records are still spooled
        .then((confirmed) => {
          for (const id of ids) {
            // A later going-away send of the same id still owns it.
            if (immediate && !this.immediateInFlight.has(id)) continue;
            this.tailInFlight.delete(id);
            this.immediateInFlight.delete(id);
          }
          return confirmed;
        });
    } catch {
      this.d.health.sdkError();
      return undefined;
    }
  }

  get circuitOpen(): boolean {
    return this.d.clock.monotonic() < this.circuitUntil;
  }

  private async runCycle(opts: FlushOptions, tail?: Promise<boolean>): Promise<void> {
    await this.writeChain;
    // The going-away request of this flush went first. Unconfirmed (beacon) or failed: the channel
    // is not delivering, so nothing more is pushed into it now — everything stays spooled.
    if (tail && !(await tail)) {
      this.schedule(this.d.config.flushIntervalMs);
      return;
    }
    if (this.d.flushLock) {
      const ran = await this.d.flushLock(() => this.drain(opts));
      // Another tab/process is flushing the shared spool; look again later.
      if (!ran) this.schedule(this.d.config.flushIntervalMs);
      return;
    }
    await this.drain(opts);
  }

  private async drain(opts: FlushOptions): Promise<void> {
    const { spool, config, clock } = this.d;
    this.failedThisCycle = false;
    try {
      await this.prune();
    } catch {
      this.d.health.drop('spool_error');
    }
    for (let round = 0; round < MAX_ROUNDS_PER_CYCLE; round++) {
      if (clock.monotonic() < this.blockedUntil(opts.ignoreBackoff === true)) break;
      let maxBytes = config.batchBytes;
      if (opts.keepalive && this.d.transport.keepaliveMaxBytes) {
        maxBytes = Math.min(maxBytes, this.d.transport.keepaliveMaxBytes);
      }
      let records: SpoolRecord[];
      try {
        records = await spool.peekBatch({ maxEvents: this.batchLimit, maxBytes });
      } catch {
        this.d.health.drop('spool_error');
        break;
      }
      if (records.length === 0) return;
      if (this.tailInFlight.size > 0) {
        // Already on the wire in a going-away request: a later cycle resends what stays unconfirmed.
        records = records.filter((r) => !this.tailInFlight.has(r.id));
        if (records.length === 0) break;
      }
      const proceed = await this.sendBatch(records, opts);
      if (!proceed) break;
    }
    // Something is left (blocked, retryable, or more than one cycle's worth): come back later.
    try {
      const size = await spool.size();
      if (size.count > 0) {
        // Blocked by backoff/circuit → wake exactly when it lifts; otherwise wait a normal interval.
        const blocked = this.failedThisCycle || clock.monotonic() < this.blockedUntil(false);
        this.schedule(blocked ? 0 : config.flushIntervalMs);
      }
    } catch {
      /* ignore */
    }
  }

  /** Returns true when the loop may continue with the next batch immediately. */
  private async sendBatch(records: SpoolRecord[], opts: FlushOptions): Promise<boolean> {
    const { spool, health, clock } = this.d;
    const key = records.map((r) => r.id).join(',');
    const batchId = this.lastBatch?.key === key ? this.lastBatch.batchId : this.d.ids.uuid();
    this.lastBatch = { key, batchId };
    const batch = buildBatch(
      records.map((r) => r.event),
      batchId,
      this.d.sdk,
      new Date(clock.now()).toISOString(),
    );
    let outcome: TransportOutcome;
    try {
      outcome = await this.d.transport.send({
        batch,
        body: JSON.stringify(batch),
        keepalive: opts.keepalive === true,
        timeoutMs: this.d.config.requestTimeoutMs,
      });
    } catch {
      outcome = { type: 'network_error' };
    }

    if (outcome.type === 'unconfirmed') return false; // beacon: not an ACK, keep everything
    if (outcome.type === 'network_error') {
      this.backoff(outcome.timeout ? 'timeout' : 'network', undefined, outcome.timeout ? 'timeout' : outcome.message);
      return false;
    }

    const status = outcome.status;
    if (status === 200) {
      if (!outcome.response) {
        // 200 with an unreadable body: delivery state unknown → retry the same ids.
        this.backoff('bad_response');
        return false;
      }
      this.lastBatch = undefined;
      const byId = new Map<string, SpoolRecord>(records.map((r) => [r.id, r]));
      const acked: string[] = [];
      const rejected: string[] = [];
      let kept = 0;
      const handled = new Set<string>();
      for (const result of outcome.response.results) {
        const id =
          typeof result.event_id === 'string'
            ? result.event_id
            : typeof result.index === 'number'
              ? records[result.index]?.id
              : undefined;
        if (!id || !byId.has(id) || handled.has(id)) continue;
        handled.add(id);
        if (result.status === 'accepted' || result.status === 'duplicate') acked.push(id);
        else if (result.status === 'rejected') {
          rejected.push(id);
          health.drop(`rejected:${result.reason ?? 'unknown'}`);
        } else kept++; // retryable (or an unknown future status): keep, same event_id
      }
      kept += records.length - handled.size; // events the server did not mention stay spooled
      for (const id of acked) this.tail.delete(id);
      for (const id of rejected) this.tail.delete(id);
      try {
        // A copy of a sent event may have been spooled again while the request was in flight (a
        // crash report drained a second time by the next launch): let that write land first, or
        // the ACK removes the old copy and the new one is sent once more.
        if (acked.length || rejected.length) await this.writeChain;
        if (acked.length) await spool.ack(acked);
        if (rejected.length) await spool.delete(rejected);
      } catch {
        health.drop('spool_error');
      }
      this.failures = 0;
      this.authFailures = 0;
      this.circuitUntil = 0;
      this.batchLimit = Math.min(Math.min(this.d.config.maxBatchEvents, LIMITS.MAX_BATCH_EVENTS), this.batchLimit * 2);
      health.success(clock.now(), acked.length);
      if (kept > 0) {
        this.backoff('retryable');
        return false;
      }
      return true;
    }

    if (status === 413) {
      this.lastBatch = undefined;
      if (records.length > 1) {
        this.batchLimit = Math.max(1, Math.floor(records.length / 2));
        return true;
      }
      await this.remove([records[0]!.id]);
      health.drop('too_large');
      return true;
    }
    if (status === 400) {
      // Envelope unparsable for the server: terminal for this batch, never retried forever.
      this.lastBatch = undefined;
      await this.remove(records.map((r) => r.id));
      health.drop('bad_request', records.length);
      return true;
    }
    if (status === 401 || status === 403) {
      this.authFailures++;
      const open = Math.min(this.d.config.circuitCapMs, this.d.config.circuitBaseMs * 2 ** (this.authFailures - 1));
      this.circuitUntil = clock.monotonic() + open;
      health.circuitOpen = true;
      health.failure('auth', `http_${status}`);
      return false;
    }
    // 429 / 503 and any other unexpected status: retry later with the same event ids.
    this.backoff(`http_${status}`, outcome.retryAfterMs);
    return false;
  }

  private async remove(ids: string[]): Promise<void> {
    for (const id of ids) this.tail.delete(id);
    try {
      await this.d.spool.delete(ids);
    } catch {
      this.d.health.drop('spool_error');
    }
  }

  private backoff(code: string, retryAfterMs?: number, detail?: string): void {
    this.failures++;
    const cfg = this.d.config;
    const ceiling = Math.min(cfg.retryCapMs, cfg.retryBaseMs * 2 ** Math.min(this.failures - 1, 30));
    // Full jitter; an explicit Retry-After from the server wins (bounded by the circuit cap).
    // The small floor only prevents a hot loop when the jitter draw is ~0.
    const delay =
      retryAfterMs !== undefined ? Math.min(retryAfterMs, cfg.circuitCapMs) : Math.max(MIN_RETRY_MS, this.d.random() * ceiling);
    this.backoffUntil = this.d.clock.monotonic() + delay;
    this.failedThisCycle = true;
    this.d.health.failure(code, detail ?? code);
  }
}

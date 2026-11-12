import type { PruneOptions, PruneResult, Spool, SpoolRecord, SpoolSize } from './adapters';

/**
 * Eviction plan shared by spool implementations: expired first, then lowest priority / oldest
 * first until both bounds hold. `records` must be in insertion (oldest-first) order.
 */
export function planPrune(
  records: Iterable<Pick<SpoolRecord, 'id' | 'priority' | 'bytes' | 'expiresAt'>>,
  opts: PruneOptions,
): { expired: string[]; evicted: { id: string; priority: number }[] } {
  const expired: string[] = [];
  const live: Pick<SpoolRecord, 'id' | 'priority' | 'bytes' | 'expiresAt'>[] = [];
  let bytes = 0;
  for (const r of records) {
    if (r.expiresAt <= opts.now) expired.push(r.id);
    else {
      live.push(r);
      bytes += r.bytes;
    }
  }
  const evicted: { id: string; priority: number }[] = [];
  let count = live.length;
  if (bytes > opts.maxBytes || count > opts.maxEvents) {
    // Stable sort keeps oldest-first inside a priority class.
    const order = live.map((r, i) => ({ r, i })).sort((a, b) => a.r.priority - b.r.priority || a.i - b.i);
    for (const { r } of order) {
      if (bytes <= opts.maxBytes && count <= opts.maxEvents) break;
      evicted.push({ id: r.id, priority: r.priority });
      bytes -= r.bytes;
      count--;
    }
  }
  return { expired, evicted };
}

export function summarizeEvictions(evicted: { priority: number }[]): { [priority: number]: number } {
  const out: { [priority: number]: number } = {};
  for (const e of evicted) out[e.priority] = (out[e.priority] ?? 0) + 1;
  return out;
}

/** Non-durable spool: tests, serverless, and the fallback when durable storage is unavailable. */
export class MemorySpool implements Spool {
  readonly kind: string;
  private readonly records = new Map<string, SpoolRecord>();
  private bytes = 0;

  constructor(kind = 'memory') {
    this.kind = kind;
  }

  async put(records: SpoolRecord[]): Promise<void> {
    for (const r of records) {
      const prev = this.records.get(r.id);
      if (prev) this.bytes -= prev.bytes;
      this.records.set(r.id, r);
      this.bytes += r.bytes;
    }
  }

  async peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    const out: SpoolRecord[] = [];
    let bytes = 0;
    for (const r of this.records.values()) {
      if (out.length >= opts.maxEvents) break;
      if (out.length > 0 && bytes + r.bytes > opts.maxBytes) break;
      out.push(r);
      bytes += r.bytes;
    }
    return out;
  }

  async ack(ids: string[]): Promise<void> {
    this.remove(ids);
  }

  async delete(ids: string[]): Promise<void> {
    this.remove(ids);
  }

  async size(): Promise<SpoolSize> {
    return { count: this.records.size, bytes: this.bytes };
  }

  async prune(opts: PruneOptions): Promise<PruneResult> {
    const plan = planPrune(this.records.values(), opts);
    this.remove(plan.expired);
    this.remove(plan.evicted.map((e) => e.id));
    return { expired: plan.expired.length, evicted: summarizeEvictions(plan.evicted) };
  }

  private remove(ids: string[]): void {
    for (const id of ids) {
      const r = this.records.get(id);
      if (r) {
        this.bytes -= r.bytes;
        this.records.delete(id);
      }
    }
  }
}

/**
 * Wraps a durable spool so that any failure (private mode, quota, eviction, corrupted store)
 * degrades to an in-memory spool instead of surfacing to the host app. Records already in the
 * primary stay there and are delivered on a later start.
 */
export class FallbackSpool implements Spool {
  private active: Spool;
  private degraded = false;
  private readonly fallback: Spool;
  private readonly onDegrade: ((error: unknown) => void) | undefined;

  constructor(primary: Spool | Promise<Spool>, opts: { fallback?: Spool; onDegrade?: (error: unknown) => void } = {}) {
    this.fallback = opts.fallback ?? new MemorySpool('memory_fallback');
    this.onDegrade = opts.onDegrade;
    if (typeof (primary as Promise<Spool>).then === 'function') {
      this.active = this.fallback;
      this.opening = (primary as Promise<Spool>).then(
        (s) => {
          this.active = s;
        },
        (e) => this.degrade(e),
      );
    } else {
      this.active = primary as Spool;
      this.opening = Promise.resolve();
    }
  }

  private opening: Promise<void>;

  get kind(): string {
    return this.active.kind;
  }

  get isDegraded(): boolean {
    return this.degraded;
  }

  private degrade(error: unknown): void {
    if (this.degraded) return;
    this.degraded = true;
    this.active = this.fallback;
    try {
      this.onDegrade?.(error);
    } catch {
      /* ignore */
    }
  }

  private async run<T>(op: (s: Spool) => Promise<T>): Promise<T> {
    await this.opening;
    if (this.degraded) return op(this.fallback);
    try {
      return await op(this.active);
    } catch (e) {
      this.degrade(e);
      return op(this.fallback);
    }
  }

  put(records: SpoolRecord[]): Promise<void> {
    return this.run((s) => s.put(records));
  }
  peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    return this.run((s) => s.peekBatch(opts));
  }
  ack(ids: string[]): Promise<void> {
    return this.run((s) => s.ack(ids));
  }
  delete(ids: string[]): Promise<void> {
    return this.run((s) => s.delete(ids));
  }
  size(): Promise<SpoolSize> {
    return this.run((s) => s.size());
  }
  prune(opts: PruneOptions): Promise<PruneResult> {
    return this.run((s) => s.prune(opts));
  }
  async close(): Promise<void> {
    await this.opening;
    await this.active.close?.();
  }
}

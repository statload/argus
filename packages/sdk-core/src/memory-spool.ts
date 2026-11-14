import type { PruneOptions, PruneResult, Spool, SpoolRecord, SpoolSize } from './adapters';

type PrunePick = Pick<SpoolRecord, 'id' | 'priority' | 'bytes' | 'expiresAt'>;

/**
 * Eviction plan shared by spool implementations: expired first, then lowest priority / oldest
 * first until both bounds hold. `records` must be in insertion (oldest-first) order; pass an
 * iterable that can be walked more than once (an array, or `{ [Symbol.iterator]: () => map.values() }`)
 * and nothing is copied — a one-shot iterator is copied into an array first.
 *
 * It runs on every write once a spool is full (ingest unreachable), so it allocates nothing per
 * record: one walk for the expired and the totals, then one walk per priority class present
 * (lowest first, insertion order inside a class — the order a stable sort by priority gives).
 */
export function planPrune(records: Iterable<PrunePick>, opts: PruneOptions): { expired: string[]; evicted: { id: string; priority: number }[] } {
  const list: Iterable<PrunePick> = records[Symbol.iterator]() === (records as unknown) ? Array.from(records) : records;
  const expired: string[] = [];
  const priorities: number[] = [];
  let bytes = 0;
  let count = 0;
  for (const r of list) {
    if (r.expiresAt <= opts.now) expired.push(r.id);
    else {
      bytes += r.bytes;
      count++;
      if (!priorities.includes(r.priority)) priorities.push(r.priority);
    }
  }
  const evicted: { id: string; priority: number }[] = [];
  if (bytes <= opts.maxBytes && count <= opts.maxEvents) return { expired, evicted };
  priorities.sort((a, b) => a - b);
  for (const p of priorities) {
    for (const r of list) {
      if (bytes <= opts.maxBytes && count <= opts.maxEvents) return { expired, evicted };
      if (r.priority !== p || r.expiresAt <= opts.now) continue;
      evicted.push({ id: r.id, priority: r.priority });
      bytes -= r.bytes;
      count--;
    }
  }
  return { expired, evicted };
}

/**
 * The live records of an in-memory spool index (MemorySpool, the Node FileSpool): insertion order
 * like a `Map`, plus the same records per priority class and the earliest expiry, so a prune of a
 * full spool costs what it evicts, not a walk of every record. A spool that is full because ingest
 * is unreachable prunes on every write; walking 10 000 records each time made it the largest
 * allocation and CPU cost of the SDK in that state.
 *
 * `plan()` returns exactly what `planPrune(values(), opts)` returns.
 */
export class SpoolIndex {
  private readonly all = new Map<string, SpoolRecord>();
  private readonly classes = new Map<number, Map<string, SpoolRecord>>();
  private liveBytes = 0;
  /** A lower bound of every live `expiresAt` (exact after a scan, may be lower after removals). */
  private earliestExpiry = Infinity;
  /** False once a record changed class in place: the class maps no longer give insertion order. */
  private ordered = true;

  get size(): number {
    return this.all.size;
  }

  get bytes(): number {
    return this.liveBytes;
  }

  get(id: string): SpoolRecord | undefined {
    return this.all.get(id);
  }

  has(id: string): boolean {
    return this.all.has(id);
  }

  values(): IterableIterator<SpoolRecord> {
    return this.all.values();
  }

  /** Like `Map.set`: a known id keeps its place. */
  set(r: SpoolRecord): void {
    const prev = this.all.get(r.id);
    if (prev) {
      this.liveBytes -= prev.bytes;
      if (prev.priority !== r.priority) {
        this.classes.get(prev.priority)?.delete(r.id);
        this.ordered = false;
      }
    }
    this.all.set(r.id, r);
    let cls = this.classes.get(r.priority);
    if (!cls) this.classes.set(r.priority, (cls = new Map()));
    cls.set(r.id, r);
    this.liveBytes += r.bytes;
    if (r.expiresAt < this.earliestExpiry) this.earliestExpiry = r.expiresAt;
  }

  delete(id: string): SpoolRecord | undefined {
    const r = this.all.get(id);
    if (!r) return undefined;
    this.all.delete(id);
    this.classes.get(r.priority)?.delete(id);
    this.liveBytes -= r.bytes;
    if (this.all.size === 0) {
      this.ordered = true;
      this.earliestExpiry = Infinity;
    }
    return r;
  }

  plan(opts: PruneOptions): { expired: string[]; evicted: { id: string; priority: number }[] } {
    if (!this.ordered) return planPrune({ [Symbol.iterator]: () => this.all.values() }, opts);
    const expired: string[] = [];
    let bytes = this.liveBytes;
    let count = this.all.size;
    let gone: Set<string> | undefined;
    if (this.earliestExpiry <= opts.now) {
      // Something may have expired (TTLs are hours to days, so this is rare): one walk.
      let earliest = Infinity;
      for (const r of this.all.values()) {
        if (r.expiresAt <= opts.now) {
          expired.push(r.id);
          bytes -= r.bytes;
          count--;
        } else if (r.expiresAt < earliest) earliest = r.expiresAt;
      }
      this.earliestExpiry = earliest;
      if (expired.length > 0) gone = new Set(expired);
    }
    const evicted: { id: string; priority: number }[] = [];
    if (bytes <= opts.maxBytes && count <= opts.maxEvents) return { expired, evicted };
    const priorities = [...this.classes.keys()].sort((a, b) => a - b);
    for (const p of priorities) {
      for (const r of this.classes.get(p)!.values()) {
        if (bytes <= opts.maxBytes && count <= opts.maxEvents) return { expired, evicted };
        if (gone?.has(r.id)) continue;
        evicted.push({ id: r.id, priority: r.priority });
        bytes -= r.bytes;
        count--;
      }
    }
    return { expired, evicted };
  }
}

export function summarizeEvictions(evicted: { priority: number }[]): { [priority: number]: number } {
  const out: { [priority: number]: number } = {};
  for (const e of evicted) out[e.priority] = (out[e.priority] ?? 0) + 1;
  return out;
}

/** Non-durable spool: tests, serverless, and the fallback when durable storage is unavailable. */
export class MemorySpool implements Spool {
  readonly kind: string;
  private readonly records = new SpoolIndex();

  constructor(kind = 'memory') {
    this.kind = kind;
  }

  async put(records: SpoolRecord[]): Promise<void> {
    for (const r of records) this.records.set(r);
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
    return { count: this.records.size, bytes: this.records.bytes };
  }

  async prune(opts: PruneOptions): Promise<PruneResult> {
    const plan = this.records.plan(opts);
    this.remove(plan.expired);
    for (const e of plan.evicted) this.records.delete(e.id);
    return { expired: plan.expired.length, evicted: summarizeEvictions(plan.evicted) };
  }

  private remove(ids: string[]): void {
    for (const id of ids) this.records.delete(id);
  }
}

/**
 * Wraps a durable spool so that any failure (private mode, quota, eviction, corrupted store)
 * degrades to an in-memory spool instead of surfacing to the host app. Records already in the
 * primary stay there and are delivered on a later start.
 *
 * `primary` as a function opens the storage on the first operation, not before: a client that is
 * disabled or whose consent is withheld never creates it. `discard` then removes the storage
 * itself (`clear`), without opening it when it was never opened.
 */
export class FallbackSpool implements Spool {
  private active: Spool;
  private degraded = false;
  private opening: Promise<void> | undefined;
  private readonly fallback: Spool;
  private readonly onDegrade: ((error: unknown) => void) | undefined;
  private readonly open: (() => Spool | Promise<Spool>) | undefined;
  private readonly discard: (() => Promise<unknown>) | undefined;

  constructor(primary: Spool | Promise<Spool> | (() => Spool | Promise<Spool>), opts: { fallback?: Spool; onDegrade?: (error: unknown) => void; discard?: () => Promise<unknown> } = {}) {
    this.fallback = opts.fallback ?? new MemorySpool('memory_fallback');
    this.onDegrade = opts.onDegrade;
    this.discard = opts.discard;
    this.active = this.fallback;
    if (typeof primary === 'function') this.open = primary;
    else this.opening = this.attach(primary);
  }

  private attach(primary: Spool | Promise<Spool>): Promise<void> {
    if (typeof (primary as Promise<Spool>).then !== 'function') {
      this.active = primary as Spool;
      return Promise.resolve();
    }
    return (primary as Promise<Spool>).then(
      (s) => {
        this.active = s;
      },
      (e) => this.degrade(e),
    );
  }

  /** `none` until a lazy primary was opened. */
  get kind(): string {
    return this.opening ? this.active.kind : 'none';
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
    await (this.opening ??= this.attach(new Promise<Spool>((resolve) => resolve(this.open!()))));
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
  /**
   * Removes every record (consent withheld). With `discard`, also the storage: deleted without
   * being opened when it never was, else closed, deleted and opened again only when needed.
   */
  async clear(): Promise<number> {
    if (!this.opening && this.discard) {
      await this.discard();
      return 0;
    }
    const res = await this.prune({ now: Date.now(), maxBytes: 0, maxEvents: 0 });
    let n = res.expired;
    for (const p of Object.keys(res.evicted)) n += res.evicted[Number(p)] ?? 0;
    if (this.open && this.discard && !this.degraded) {
      const s = this.active;
      this.opening = undefined;
      this.active = this.fallback;
      await s.close?.();
      await this.discard();
    }
    return n;
  }
  async close(): Promise<void> {
    if (!this.opening) return;
    await this.opening;
    await this.active.close?.();
  }
}

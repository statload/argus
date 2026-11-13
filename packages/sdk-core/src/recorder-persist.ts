/**
 * Mirrors the flight recorder into a `RecorderStore` so that it survives the process (ADR 0015).
 *
 * - Batched: entries wait at most `intervalMs` (or until `batch` of them are waiting) and go to
 *   the store in one `write`. Recording never touches the store.
 * - Scrubbed first: an entry is materialized — `beforeSend`, then the scrubber — in the batch
 *   step, immediately before it is handed to the store. Nothing unscrubbed is ever written.
 * - A mirror, not a log: what the recorder evicts or flushes is removed from the store in the next
 *   batch, so the store is bounded by the recorder's own budgets.
 * - The run key (mobile: the native `process_run_id`) may arrive after the first entries; they
 *   wait in memory until it does.
 * - Any store failure switches persistence off for this run. Recording in memory is unaffected.
 */
import type { Timers } from './adapters';
import type { PersistedRecorderEntry, PersistedRecorderRun, RecorderEntry, RecorderHead, RecorderStore } from './recorder';
import type { ArgusEvent } from './wire';

export interface PersisterDeps {
  store: RecorderStore;
  timers: Timers;
  intervalMs: number;
  batch: number;
  /** Scrubbed event of an entry, or null when the application's `beforeSend` dropped it. */
  materialize(entry: RecorderEntry): ArgusEvent | null;
  /** Current head (flags, evictions). */
  head(): RecorderHead;
  /** Called once, when the store failed and persistence was switched off. */
  onFailure(): void;
}

export class RecorderPersister {
  private run: string | undefined;
  private pendingPut: RecorderEntry[] = [];
  private pendingRemove: number[] = [];
  private headDirty = false;
  private timer: unknown;
  private chain: Promise<void> = Promise.resolve();
  private failed = false;
  private closed = false;

  constructor(private readonly deps: PersisterDeps) {}

  get active(): boolean {
    return !this.failed && !this.closed;
  }

  get kind(): string {
    return this.deps.store.kind;
  }

  /** The key of this run became known: what waited is written now. */
  setRun(run: string): void {
    if (!run || this.run === run) return;
    this.run = run;
    this.headDirty = true;
    this.schedule(0);
  }

  getRun(): string | undefined {
    return this.run;
  }

  put(entry: RecorderEntry): void {
    if (!this.active) return;
    this.pendingPut.push(entry);
    this.schedule(this.pendingPut.length >= this.deps.batch ? 0 : this.deps.intervalMs);
  }

  /** Entries that left the recorder (evicted, flushed, cleared). */
  remove(entries: readonly RecorderEntry[]): void {
    if (!this.active || entries.length === 0) return;
    for (const e of entries) {
      if (e.stored) this.pendingRemove.push(e.seq);
      else {
        const i = this.pendingPut.indexOf(e);
        if (i !== -1) this.pendingPut.splice(i, 1);
      }
    }
    this.headDirty = true;
    this.schedule(this.deps.intervalMs);
  }

  /** The head changed (flags). `now` writes without waiting for the interval. */
  touchHead(now: boolean): void {
    if (!this.active) return;
    this.headDirty = true;
    if (now) void this.flush();
    else this.schedule(this.deps.intervalMs);
  }

  private schedule(ms: number): void {
    if (!this.active) return;
    if (this.timer !== undefined) {
      if (ms > 0) return; // an earlier deadline is already set
      this.deps.timers.clearTimeout(this.timer);
    }
    this.timer = this.deps.timers.setTimeout(() => {
      this.timer = undefined;
      void this.flush();
    }, ms);
  }

  /** Writes what is waiting. Resolves when the store took it (or failed). Never rejects. */
  flush(): Promise<void> {
    if (this.failed || this.run === undefined) return this.chain;
    if (this.timer !== undefined) {
      this.deps.timers.clearTimeout(this.timer);
      this.timer = undefined;
    }
    if (this.pendingPut.length === 0 && this.pendingRemove.length === 0 && !this.headDirty) return this.chain;
    const run = this.run;
    const put: PersistedRecorderEntry[] = [];
    try {
      for (const entry of this.pendingPut) {
        const event = this.deps.materialize(entry);
        if (!event) continue; // dropped by beforeSend: it will not be flushed either
        entry.stored = true;
        put.push({ seq: entry.seq, cls: entry.cls, bytes: entry.bytes, event });
      }
    } catch {
      this.fail();
      return this.chain;
    }
    const remove = this.pendingRemove;
    this.pendingPut = [];
    this.pendingRemove = [];
    this.headDirty = false;
    const batch: { put?: PersistedRecorderEntry[]; remove?: number[]; head: RecorderHead } = { head: this.deps.head() };
    if (put.length > 0) batch.put = put;
    if (remove.length > 0) batch.remove = remove;
    // Writes reach the store in the order they were made, also when the store is asynchronous.
    this.chain = this.chain.then(async () => {
      if (this.failed) return;
      try {
        await this.deps.store.write(run, batch);
      } catch {
        this.fail();
      }
    });
    return this.chain;
  }

  private fail(): void {
    if (this.failed) return;
    this.failed = true;
    this.pendingPut = [];
    this.pendingRemove = [];
    if (this.timer !== undefined) this.deps.timers.clearTimeout(this.timer);
    this.timer = undefined;
    try {
      this.deps.onFailure();
    } catch {
      /* ignore */
    }
  }

  /** Runs in the store other than this one. Never rejects. */
  async otherRuns(): Promise<string[]> {
    try {
      const runs = await this.deps.store.list();
      return Array.isArray(runs) ? runs.filter((r) => typeof r === 'string' && r !== '' && r !== this.run) : [];
    } catch {
      return [];
    }
  }

  /** The recorder a previous run left behind, entries in creation order. Never rejects. */
  async read(run: string): Promise<PersistedRecorderRun | undefined> {
    try {
      const found = await this.deps.store.read(run);
      if (!found || !Array.isArray(found.entries)) return undefined;
      const entries = found.entries
        .filter((e) => e && typeof e === 'object' && e.event && typeof e.event === 'object' && typeof e.event.event_id === 'string')
        .sort((a, b) => a.seq - b.seq);
      const out: PersistedRecorderRun = { run, entries };
      if (found.head && typeof found.head === 'object') out.head = found.head;
      return out;
    } catch {
      return undefined;
    }
  }

  async forget(run: string): Promise<void> {
    if (run === this.run) return;
    try {
      await this.deps.store.delete(run);
    } catch {
      /* it is pruned by age on a later start */
    }
  }

  /** Writes what is waiting, then stops: nothing recorded later is persisted. */
  close(): void {
    void this.flush();
    this.closed = true;
    if (this.timer !== undefined) this.deps.timers.clearTimeout(this.timer);
    this.timer = undefined;
  }
}

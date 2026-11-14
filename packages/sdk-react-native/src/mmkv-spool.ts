/**
 * MMKV-backed spool, for apps that already ship `react-native-mmkv` and do not want `expo-sqlite`
 * for the offline queue. Structurally typed: the app passes its MMKV instance, this package never
 * imports the library.
 *
 * Layout — one MMKV entry per record, and everything the queue needs to know about a record is in
 * its KEY:
 *
 *   <prefix><seq, 12 digits>|<priority>|<bytes>|<createdAt>|<expiresAt>|<kind>|<event id>  →  event JSON
 *
 * So opening the spool is one `getAllKeys()` and no value is read until a batch is sent; size,
 * TTL pruning and eviction never touch an event body. And because a record is exactly one entry,
 * a record is either there or not: MMKV has no multi-key transaction, and this layout does not
 * need one.
 *
 * What is and is not promised, compared with the SQLite spool:
 *  - same: oldest-first order (also across restarts), overwrite-in-place for a repeated event id,
 *    size cap and TTL pruning with core's drop priority, corrupt entries dropped instead of
 *    blocking the queue head, every failure rejects (wrap in `FallbackSpool`; `init({ mmkv })` does);
 *  - weaker: a `put` of several records is NOT atomic — a process death in the middle keeps the
 *    records written so far (each complete and valid). Overwriting a repeated id writes the new
 *    entry before removing the old one; a death in between leaves both and the next open keeps one;
 *  - durability is MMKV's: an entry is in an mmap'ed file once `set` returns, which survives the
 *    process being killed. react-native-mmkv exposes no fsync, so power loss / a kernel panic can
 *    lose the newest entries, and what MMKV does with a file that fails its checksum is MMKV's
 *    policy. Not measured here;
 *  - one writer: the index lives in this object. Two JS runtimes writing the same instance and
 *    prefix at once would not see each other's records until the next open.
 */
import {
  planPrune,
  summarizeEvictions,
  type ArgusEvent,
  type EventKind,
  type Priority,
  type PruneOptions,
  type PruneResult,
  type Spool,
  type SpoolRecord,
  type SpoolSize,
} from '@getargus/core';

/**
 * The part of a `react-native-mmkv` instance that is used. Removing an entry is `delete` up to
 * version 3 and `remove` from version 4; either is enough.
 */
export interface MmkvLike {
  set(key: string, value: string): void;
  getString(key: string): string | undefined;
  getAllKeys(): string[];
  delete?(key: string): unknown;
  remove?(key: string): unknown;
}

export function isMmkvLike(v: unknown): v is MmkvLike {
  const m = v as Partial<MmkvLike> | null;
  return (
    !!m &&
    typeof m.set === 'function' &&
    typeof m.getString === 'function' &&
    typeof m.getAllKeys === 'function' &&
    (typeof m.delete === 'function' || typeof m.remove === 'function')
  );
}

export interface MmkvSpoolOptions {
  /**
   * Key prefix of the spool's entries. Default `argus.spool.v1/`. A dedicated instance
   * (`new MMKV({ id: 'argus-spool' })`) is still the better home: its file then holds nothing
   * else, and `getAllKeys()` at start lists only the queue.
   */
  prefix?: string;
  /** Told how many unreadable entries were removed (the SDK counts them as drop `spool_corrupt`). */
  onCorrupt?: (n: number) => void;
}

export const DEFAULT_MMKV_PREFIX = 'argus.spool.v1/';
const SEQ_DIGITS = 12;

interface Entry {
  key: string;
  seq: number;
  id: string;
  kind: EventKind;
  priority: Priority;
  bytes: number;
  createdAt: number;
  expiresAt: number;
}

const int = (s: string | undefined): number | undefined => (s !== undefined && /^\d{1,16}$/.test(s) ? Number(s) : undefined);

/** The count goes to health; a failing callback must never break the queue. */
function reportCorrupt(onCorrupt: ((n: number) => void) | undefined, n: number): void {
  if (!onCorrupt || n <= 0) return;
  try {
    onCorrupt(n);
  } catch {
    /* health accounting only */
  }
}

function parseKey(key: string, prefix: string): Entry | undefined {
  // The event id is last, so it may contain the separator; the six fields before it may not.
  const parts = key.slice(prefix.length).split('|');
  if (parts.length < 7) return undefined;
  const [seq, priority, bytes, createdAt, expiresAt] = parts.slice(0, 5).map(int);
  const kind = parts[5];
  const id = parts.slice(6).join('|');
  if (seq === undefined || priority === undefined || bytes === undefined || createdAt === undefined || expiresAt === undefined || !kind || !id) return undefined;
  return { key, seq, id, kind: kind as EventKind, priority: priority as Priority, bytes, createdAt, expiresAt };
}

export class MmkvSpool implements Spool {
  readonly kind = 'mmkv';
  /** Entries removed because their key or stored JSON was unreadable. */
  corruptDropped = 0;

  /** Oldest first. */
  private entries: Entry[] = [];
  private readonly byId = new Map<string, Entry>();
  private seq = 0;
  private bytes = 0;

  private constructor(
    private readonly storage: MmkvLike,
    private readonly prefix: string,
    private readonly onCorrupt?: (n: number) => void,
  ) {}

  /** Reads the index from the keys. Rejects when the instance is unusable. */
  static async open(storage: MmkvLike | Promise<MmkvLike>, opts: MmkvSpoolOptions = {}): Promise<MmkvSpool> {
    const s = await storage;
    if (!isMmkvLike(s)) throw new Error('Argus: `mmkv` is not an MMKV instance (set, getString, getAllKeys, delete/remove)');
    const spool = new MmkvSpool(s, opts.prefix ?? DEFAULT_MMKV_PREFIX, opts.onCorrupt);
    spool.load();
    return spool;
  }

  private drop(key: string): void {
    if (typeof this.storage.remove === 'function') this.storage.remove(key);
    else this.storage.delete!(key);
  }

  private load(): void {
    const before = this.corruptDropped;
    const found: Entry[] = [];
    for (const key of this.storage.getAllKeys()) {
      if (!key.startsWith(this.prefix)) continue; // someone else's entry in a shared instance
      const entry = parseKey(key, this.prefix);
      if (entry) found.push(entry);
      else {
        this.drop(key);
        this.corruptDropped++;
      }
    }
    found.sort((a, b) => a.seq - b.seq || a.createdAt - b.createdAt || (a.key < b.key ? -1 : 1));
    for (const entry of found) {
      const twin = this.byId.get(entry.id);
      if (twin) {
        // An overwrite that died between "write new" and "remove old": both are complete records
        // of the same event; the later one in this order replaces the earlier.
        this.drop(twin.key);
        this.entries.splice(this.entries.indexOf(twin), 1);
        this.bytes -= twin.bytes;
      }
      this.entries.push(entry);
      this.byId.set(entry.id, entry);
      this.bytes += entry.bytes;
      if (entry.seq > this.seq) this.seq = entry.seq;
    }
    reportCorrupt(this.onCorrupt, this.corruptDropped - before);
  }

  private keyFor(seq: number, r: SpoolRecord): string {
    const n = (v: number): string => String(Math.max(0, Math.floor(Number.isFinite(v) ? v : 0)));
    return `${this.prefix}${String(seq).padStart(SEQ_DIGITS, '0')}|${n(r.priority)}|${n(r.bytes)}|${n(r.createdAt)}|${n(r.expiresAt)}|${String(r.kind).replace(/\|/g, '')}|${r.id}`;
  }

  private forget(entry: Entry): void {
    this.byId.delete(entry.id);
    this.bytes -= entry.bytes;
  }

  async put(records: SpoolRecord[]): Promise<void> {
    if (records.length === 0) return;
    // Serialise everything first: a non-serialisable event must not leave half a batch behind.
    const bodies = records.map((r) => JSON.stringify(r.event));
    records.forEach((r, i) => {
      const existing = this.byId.get(r.id);
      // Same id again (a re-drained crash report) keeps its place in the queue.
      const seq = existing ? existing.seq : this.seq + 1;
      const key = this.keyFor(seq, r);
      this.storage.set(key, bodies[i]!); // throws → rejects; nothing about this record is indexed yet
      if (!existing) this.seq = seq;
      const entry: Entry = { key, seq, id: r.id, kind: r.kind, priority: r.priority, bytes: r.bytes, createdAt: r.createdAt, expiresAt: r.expiresAt };
      if (existing) {
        this.entries[this.entries.indexOf(existing)] = entry;
        this.bytes -= existing.bytes;
        if (existing.key !== key) this.drop(existing.key);
      } else this.entries.push(entry);
      this.byId.set(r.id, entry);
      this.bytes += r.bytes;
    });
  }

  async peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    const limit = Math.max(1, Math.floor(opts.maxEvents));
    const out: SpoolRecord[] = [];
    const corrupt: Entry[] = [];
    let bytes = 0;
    for (const e of this.entries) {
      if (out.length >= limit) break;
      if (out.length > 0 && bytes + e.bytes > opts.maxBytes) break;
      let event: ArgusEvent | undefined;
      try {
        const raw = this.storage.getString(e.key);
        const parsed = raw === undefined ? undefined : (JSON.parse(raw) as ArgusEvent);
        if (parsed && typeof parsed === 'object' && parsed.event_id === e.id) event = parsed;
      } catch {
        event = undefined;
      }
      if (!event) {
        // An unreadable entry can never be delivered; keeping it would block the queue head forever.
        corrupt.push(e);
        continue;
      }
      bytes += e.bytes;
      out.push({ id: e.id, kind: e.kind, priority: e.priority, bytes: e.bytes, createdAt: e.createdAt, expiresAt: e.expiresAt, event });
    }
    if (corrupt.length > 0) {
      this.removeEntries(corrupt);
      this.corruptDropped += corrupt.length;
      reportCorrupt(this.onCorrupt, corrupt.length);
    }
    return out;
  }

  private removeEntries(gone: Entry[]): void {
    if (gone.length === 0) return;
    const set = new Set(gone);
    // Index first: if the storage throws half-way, the entries still on disk are found again by
    // the next open instead of being served from a stale index.
    this.entries = this.entries.filter((e) => !set.has(e));
    for (const e of gone) this.forget(e);
    for (const e of gone) this.drop(e.key);
  }

  ack(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  delete(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  private async remove(ids: string[]): Promise<void> {
    const gone: Entry[] = [];
    for (const id of ids) {
      const e = this.byId.get(id);
      if (e) gone.push(e);
    }
    this.removeEntries(gone);
  }

  async size(): Promise<SpoolSize> {
    return { count: this.entries.length, bytes: this.bytes };
  }

  async prune(opts: PruneOptions): Promise<PruneResult> {
    // Metadata only: no event body is read to decide what goes.
    const plan = planPrune(this.entries, opts);
    const ids = new Set([...plan.expired, ...plan.evicted.map((e) => e.id)]);
    this.removeEntries(this.entries.filter((e) => ids.has(e.id)));
    return { expired: plan.expired.length, evicted: summarizeEvictions(plan.evicted) };
  }

  /** The MMKV instance belongs to the app: nothing to close. */
  async close(): Promise<void> {}
}

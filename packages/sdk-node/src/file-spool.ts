import { promises as fs } from 'node:fs';
import type { FileHandle } from 'node:fs/promises';
import path from 'node:path';
import { SpoolIndex, summarizeEvictions, type PruneOptions, type PruneResult, type Spool, type SpoolRecord, type SpoolSize } from '@getargus/core';

interface Segment {
  live: number;
  fileBytes: number;
}

/** Compaction writes in pieces of about this many characters. */
const COMPACT_CHUNK = 256 * 1024;
/** The segment open for appends is closed after this long without a write. */
const HANDLE_IDLE_MS = 1000;
const SEG_RE = /^seg-(\d{12})\.jsonl$/;
const segName = (n: number): string => `seg-${String(n).padStart(12, '0')}.jsonl`;
/** `JSON.stringify({ p: r }) + '\n'` without the wrapper object. */
const putLine = (r: SpoolRecord): string => '{"p":' + JSON.stringify(r) + '}\n';

/**
 * Durable spool for long-lived, self-hosted workers: append-only JSONL segments.
 *   {"p": <record>}   put
 *   {"d": [ids]}      delete tombstone
 * State is rebuilt by replaying segments in order. Segments are unlinked oldest-first once all
 * their records are gone, and the log is compacted when dead data dominates. A torn last line
 * (crash mid-append) is ignored. Single writer per directory: give each process its own dir.
 */
export class FileSpool implements Spool {
  readonly kind = 'file';
  /** Live records in insertion order (oldest first), and the segment each one was written to. */
  private readonly records = new SpoolIndex();
  private readonly segOf = new Map<string, number>();
  private readonly segments = new Map<number, Segment>();
  private current = 1;
  private chain: Promise<unknown> = Promise.resolve();

  private constructor(
    private readonly dir: string,
    private readonly segmentBytes: number,
  ) {}

  static async open(dir: string, opts: { segmentBytes?: number } = {}): Promise<FileSpool> {
    const spool = new FileSpool(dir, opts.segmentBytes ?? 1024 * 1024);
    await fs.mkdir(dir, { recursive: true });
    const names = (await fs.readdir(dir)).filter((n) => SEG_RE.test(n)).sort();
    for (const name of names) {
      const n = Number(SEG_RE.exec(name)![1]);
      const text = await fs.readFile(path.join(dir, name), 'utf8');
      const seg: Segment = { live: 0, fileBytes: Buffer.byteLength(text) };
      spool.segments.set(n, seg);
      for (const line of text.split('\n')) {
        if (!line) continue;
        let op: { p?: SpoolRecord; d?: string[] };
        try {
          op = JSON.parse(line) as { p?: SpoolRecord; d?: string[] };
        } catch {
          continue; // torn write
        }
        if (op.p && typeof op.p.id === 'string' && op.p.event) {
          spool.forget(op.p.id);
          spool.records.set(op.p);
          spool.segOf.set(op.p.id, n);
          seg.live++;
        } else if (Array.isArray(op.d)) {
          for (const id of op.d) spool.forget(id);
        }
      }
      spool.current = Math.max(spool.current, n);
    }
    // Always start a fresh segment so a torn tail of the previous run is never appended to.
    if (names.length > 0) spool.current++;
    await spool.gc();
    return spool;
  }

  private forget(id: string): void {
    if (!this.records.delete(id)) return;
    const seg = this.segments.get(this.segOf.get(id)!);
    this.segOf.delete(id);
    if (seg) seg.live--;
  }

  /** Serialises file operations; a failed op does not poison the chain. */
  private exclusive<T>(op: () => Promise<T>): Promise<T> {
    const run = this.chain.then(op, op);
    this.chain = run.catch(() => undefined);
    return run;
  }

  private async append(text: string): Promise<Segment> {
    let seg = this.segments.get(this.current);
    if (seg && seg.fileBytes >= this.segmentBytes) {
      this.current++;
      seg = undefined;
    }
    if (!seg) {
      seg = { live: 0, fileBytes: 0 };
      this.segments.set(this.current, seg);
    }
    const fh = await this.handleFor(this.current);
    const bytes = Buffer.byteLength(text);
    let { bytesWritten } = await fh.write(text);
    if (bytesWritten < bytes) {
      // A short write (rare on a regular file): the rest, as appendFile did.
      const rest = Buffer.from(text);
      while (bytesWritten < bytes) bytesWritten += (await fh.write(rest, bytesWritten, bytes - bytesWritten)).bytesWritten;
    }
    seg.fileBytes += bytes;
    return seg;
  }

  /*
   * The current segment stays open while writes keep coming: `appendFile` per write opened and
   * closed the file every time (≈ 100 times a second at 150 events/s, with its handle, promises and
   * buffer each time). An idle second closes it, so a spool that is no longer used (the app called
   * `init()` again) holds no descriptor. Every open / close runs on the op chain.
   */
  private fh: FileHandle | undefined;
  private fhSeg = 0;
  private idle: ReturnType<typeof setTimeout> | undefined;

  private async handleFor(seg: number): Promise<FileHandle> {
    if (!this.fh || this.fhSeg !== seg) {
      await this.closeHandle();
      this.fh = await fs.open(path.join(this.dir, segName(seg)), 'a');
      this.fhSeg = seg;
    }
    if (this.idle) this.idle.refresh();
    else {
      this.idle = setTimeout(() => {
        this.idle = undefined;
        void this.exclusive(() => this.closeHandle());
      }, HANDLE_IDLE_MS);
      this.idle.unref?.();
    }
    return this.fh;
  }

  private async closeHandle(): Promise<void> {
    const fh = this.fh;
    this.fh = undefined;
    if (fh) await fh.close().catch(() => undefined);
  }

  /** Removes a segment file, closing it first when it is the one open for appends. */
  private async unlinkSegment(n: number): Promise<void> {
    if (this.fh && this.fhSeg === n) await this.closeHandle();
    await fs.rm(path.join(this.dir, segName(n)), { force: true });
  }

  put(records: SpoolRecord[]): Promise<void> {
    return this.exclusive(async () => {
      if (records.length === 0) return;
      let text = '';
      for (const r of records) text += putLine(r);
      const seg = await this.append(text);
      const n = this.current;
      for (const r of records) {
        this.forget(r.id);
        this.records.set(r);
        this.segOf.set(r.id, n);
        seg.live++;
      }
    });
  }

  async peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    await this.chain;
    const out: SpoolRecord[] = [];
    let bytes = 0;
    for (const rec of this.records.values()) {
      if (out.length >= opts.maxEvents || (out.length > 0 && bytes + rec.bytes > opts.maxBytes)) break;
      out.push(rec);
      bytes += rec.bytes;
    }
    return out;
  }

  ack(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  delete(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  private remove(ids: string[]): Promise<void> {
    return this.exclusive(() => this.removeNow(ids));
  }

  private async removeNow(ids: string[]): Promise<void> {
    const present = ids.filter((id) => this.records.has(id));
    if (present.length === 0) return;
    await this.append(JSON.stringify({ d: present }) + '\n');
    for (const id of present) this.forget(id);
    await this.gc();
  }

  /** Unlink fully dead segments oldest-first; compact when dead bytes dominate. */
  private async gc(): Promise<void> {
    const order = [...this.segments.keys()].sort((a, b) => a - b);
    for (const n of order) {
      const seg = this.segments.get(n)!;
      // Oldest-first only: a tombstone in a newer segment may be the sole proof that a record
      // in an older, still existing segment is dead.
      if (seg.live > 0) break;
      if (n === this.current && this.records.size > 0) break;
      await this.unlinkSegment(n);
      this.segments.delete(n);
    }
    let fileBytes = 0;
    for (const s of this.segments.values()) fileBytes += s.fileBytes;
    if (fileBytes > 2 * this.records.bytes + this.segmentBytes) await this.compact();
  }

  /**
   * Rewrites the live records into one new segment, in pieces of about COMPACT_CHUNK characters:
   * a full spool (10 MiB) is never one transient string in the host's heap.
   */
  private async compact(): Promise<void> {
    const old = [...this.segments.keys()];
    const target = Math.max(this.current, ...old) + 1;
    const tmp = path.join(this.dir, `compact-${process.pid}.tmp`);
    let fileBytes = 0;
    const fh = await fs.open(tmp, 'w');
    try {
      let chunk = '';
      for (const rec of this.records.values()) {
        chunk += putLine(rec);
        if (chunk.length >= COMPACT_CHUNK) {
          fileBytes += (await fh.write(chunk)).bytesWritten;
          chunk = '';
        }
      }
      if (chunk) fileBytes += (await fh.write(chunk)).bytesWritten;
    } finally {
      await fh.close();
    }
    await fs.rename(tmp, path.join(this.dir, segName(target)));
    for (const id of this.segOf.keys()) this.segOf.set(id, target);
    this.segments.clear();
    this.segments.set(target, { live: this.records.size, fileBytes });
    this.current = target + 1;
    for (const n of old) await this.unlinkSegment(n);
  }

  async size(): Promise<SpoolSize> {
    await this.chain;
    return { count: this.records.size, bytes: this.records.bytes };
  }

  prune(opts: PruneOptions): Promise<PruneResult> {
    return this.exclusive(async () => {
      // Costs what it evicts (see SpoolIndex): this runs on every write while the spool is full.
      const plan = this.records.plan(opts);
      await this.removeNow([...plan.expired, ...plan.evicted.map((e) => e.id)]);
      return { expired: plan.expired.length, evicted: summarizeEvictions(plan.evicted) };
    });
  }

  async close(): Promise<void> {
    await this.exclusive(() => this.closeHandle());
    if (this.idle) clearTimeout(this.idle);
    this.idle = undefined;
  }
}

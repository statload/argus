import { promises as fs } from 'node:fs';
import path from 'node:path';
import { planPrune, summarizeEvictions, type PruneOptions, type PruneResult, type Spool, type SpoolRecord, type SpoolSize } from '@argus-sdk/core';

interface Entry {
  rec: SpoolRecord;
  seg: number;
}
interface Segment {
  live: number;
  fileBytes: number;
}

const SEG_RE = /^seg-(\d{12})\.jsonl$/;
const segName = (n: number): string => `seg-${String(n).padStart(12, '0')}.jsonl`;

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
  private readonly records = new Map<string, Entry>();
  private readonly segments = new Map<number, Segment>();
  private current = 1;
  private liveBytes = 0;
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
          spool.records.set(op.p.id, { rec: op.p, seg: n });
          seg.live++;
          spool.liveBytes += op.p.bytes;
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
    const e = this.records.get(id);
    if (!e) return;
    this.records.delete(id);
    this.liveBytes -= e.rec.bytes;
    const seg = this.segments.get(e.seg);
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
    await fs.appendFile(path.join(this.dir, segName(this.current)), text);
    seg.fileBytes += Buffer.byteLength(text);
    return seg;
  }

  put(records: SpoolRecord[]): Promise<void> {
    return this.exclusive(async () => {
      if (records.length === 0) return;
      const seg = await this.append(records.map((r) => JSON.stringify({ p: r }) + '\n').join(''));
      const n = this.current;
      for (const r of records) {
        this.forget(r.id);
        this.records.set(r.id, { rec: r, seg: n });
        seg.live++;
        this.liveBytes += r.bytes;
      }
    });
  }

  async peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    await this.chain;
    const out: SpoolRecord[] = [];
    let bytes = 0;
    for (const { rec } of this.records.values()) {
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
      await fs.rm(path.join(this.dir, segName(n)), { force: true });
      this.segments.delete(n);
    }
    let fileBytes = 0;
    for (const s of this.segments.values()) fileBytes += s.fileBytes;
    if (fileBytes > 2 * this.liveBytes + this.segmentBytes) await this.compact();
  }

  private async compact(): Promise<void> {
    const old = [...this.segments.keys()];
    const target = Math.max(this.current, ...old) + 1;
    const text = [...this.records.values()].map((e) => JSON.stringify({ p: e.rec }) + '\n').join('');
    const tmp = path.join(this.dir, `compact-${process.pid}.tmp`);
    await fs.writeFile(tmp, text);
    await fs.rename(tmp, path.join(this.dir, segName(target)));
    for (const e of this.records.values()) e.seg = target;
    this.segments.clear();
    this.segments.set(target, { live: this.records.size, fileBytes: Buffer.byteLength(text) });
    this.current = target + 1;
    for (const n of old) await fs.rm(path.join(this.dir, segName(n)), { force: true });
  }

  async size(): Promise<SpoolSize> {
    await this.chain;
    return { count: this.records.size, bytes: this.liveBytes };
  }

  prune(opts: PruneOptions): Promise<PruneResult> {
    return this.exclusive(async () => {
      const plan = planPrune(
        [...this.records.values()].map((e) => e.rec),
        opts,
      );
      await this.removeNow([...plan.expired, ...plan.evicted.map((e) => e.id)]);
      return { expired: plan.expired.length, evicted: summarizeEvictions(plan.evicted) };
    });
  }

  async close(): Promise<void> {
    await this.chain;
  }
}

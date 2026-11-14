/**
 * Where the flight recorder is mirrored so the next launch can attach it to a native crash report
 * (ADR 0015). A JS-only recorder dies with the process — exactly when it is needed.
 *
 * Two stores, over the storage an app already gives the SDK for its queue: SQLite and MMKV. Both
 * are keyed by the native `process_run_id`, hold scrubbed entries only, and are written in batches
 * by core's `RecorderPersister` (at most once a second, never on the recording path).
 *
 * What survives: everything written before the process died. An entry recorded in the last
 * batch interval may be lost — the price of not doing I/O per breadcrumb. With MMKV a batch is
 * in an mmap'ed file once `set` returns; with SQLite once the statement committed (WAL,
 * `synchronous = NORMAL`), which the driver does on its own thread: a crash of the JS thread does
 * not undo a statement that was already handed over.
 *
 * No explicit transaction is used on SQLite. The store may share one connection with the spool,
 * whose transactions must not be interleaved with another BEGIN; every write here is a single
 * statement, atomic by itself. A batch is therefore not atomic as a whole — a death in the middle
 * leaves a prefix of it, each entry complete — and nothing depends on it being so.
 */
import type { PersistedRecorderEntry, PersistedRecorderRun, RecorderClass, RecorderHead, RecorderStore } from '@getargus/core';
import type { MmkvLike } from './mmkv-spool';
import type { SqlDriver, SqlValue } from './sqlite-spool';

type Batch = { put?: PersistedRecorderEntry[]; remove?: number[]; head?: RecorderHead };

/* ----------------------------------------------------------------- SQLite */

const ENTRIES = 'argus_recorder_v1';
const HEADS = 'argus_recorder_head_v1';
/** Rows per INSERT (5 bound values each) and ids per DELETE: far below SQLite's 999 on old builds. */
const ROW_CHUNK = 100;
const ID_CHUNK = 400;

export const DEFAULT_RECORDER_DATABASE_NAME = 'argus-recorder.db';

export class SqliteRecorderStore implements RecorderStore {
  readonly kind = 'sqlite';
  /** Statements leave in call order, also when the driver is slower than the recorder. */
  private queue: Promise<unknown> = Promise.resolve();

  private constructor(private readonly db: SqlDriver) {}

  static async open(driver: SqlDriver | Promise<SqlDriver>): Promise<SqliteRecorderStore> {
    const db = await driver;
    await db.exec(
      `CREATE TABLE IF NOT EXISTS ${ENTRIES} (run TEXT NOT NULL, seq INTEGER NOT NULL, cls TEXT NOT NULL, bytes INTEGER NOT NULL, event TEXT NOT NULL, PRIMARY KEY (run, seq))`,
    );
    await db.exec(`CREATE TABLE IF NOT EXISTS ${HEADS} (run TEXT PRIMARY KEY, head TEXT NOT NULL, updated_at INTEGER NOT NULL)`);
    return new SqliteRecorderStore(db);
  }

  private serial<T>(fn: () => Promise<T>): Promise<T> {
    const next = this.queue.then(fn, fn);
    this.queue = next.catch(() => undefined);
    return next;
  }

  write(run: string, batch: Batch): Promise<void> {
    return this.serial(async () => {
      const remove = batch.remove ?? [];
      for (let i = 0; i < remove.length; i += ID_CHUNK) {
        const ids = remove.slice(i, i + ID_CHUNK);
        await this.db.exec(`DELETE FROM ${ENTRIES} WHERE run = ? AND seq IN (${ids.map(() => '?').join(',')})`, [run, ...ids]);
      }
      const put = batch.put ?? [];
      for (let i = 0; i < put.length; i += ROW_CHUNK) {
        const rows = put.slice(i, i + ROW_CHUNK);
        const params: SqlValue[] = [];
        for (const e of rows) params.push(run, e.seq, e.cls, Math.round(e.bytes), JSON.stringify(e.event));
        await this.db.exec(`INSERT OR REPLACE INTO ${ENTRIES} (run, seq, cls, bytes, event) VALUES ${rows.map(() => '(?,?,?,?,?)').join(',')}`, params);
      }
      if (batch.head) {
        await this.db.exec(`INSERT OR REPLACE INTO ${HEADS} (run, head, updated_at) VALUES (?,?,?)`, [run, JSON.stringify(batch.head), Math.round(batch.head.updated_at)]);
      }
    });
  }

  list(): Promise<string[]> {
    return this.serial(async () => {
      const rows = await this.db.query(`SELECT run FROM ${HEADS} UNION SELECT DISTINCT run FROM ${ENTRIES}`);
      return rows.map((r) => String(r.run));
    });
  }

  read(run: string): Promise<PersistedRecorderRun | undefined> {
    return this.serial(async () => {
      const heads = await this.db.query(`SELECT head FROM ${HEADS} WHERE run = ?`, [run]);
      const rows = await this.db.query(`SELECT seq, cls, bytes, event FROM ${ENTRIES} WHERE run = ? ORDER BY seq`, [run]);
      if (heads.length === 0 && rows.length === 0) return undefined;
      const out: PersistedRecorderRun = { run, entries: [] };
      for (const r of rows) {
        try {
          out.entries.push({ seq: Number(r.seq), cls: String(r.cls) as RecorderClass, bytes: Number(r.bytes), event: JSON.parse(String(r.event)) });
        } catch {
          /* one unreadable row must not cost the others */
        }
      }
      try {
        if (heads[0]) out.head = JSON.parse(String(heads[0].head)) as RecorderHead;
      } catch {
        /* entries without a head are still context */
      }
      return out;
    });
  }

  delete(run: string): Promise<void> {
    return this.serial(async () => {
      await this.db.exec(`DELETE FROM ${ENTRIES} WHERE run = ?`, [run]);
      await this.db.exec(`DELETE FROM ${HEADS} WHERE run = ?`, [run]);
    });
  }
}

/* ------------------------------------------------------------------- MMKV */

export const DEFAULT_MMKV_RECORDER_PREFIX = 'argus.recorder.v1/';
const SEQ_DIGITS = 12;

/**
 * One MMKV entry per recorder entry — `<prefix><run>/e/<seq>` — and one for the head
 * (`<prefix><run>/h`). Synchronous: a batch is on its way to disk when `write` returns.
 */
export class MmkvRecorderStore implements RecorderStore {
  readonly kind = 'mmkv';

  constructor(
    private readonly mmkv: MmkvLike,
    private readonly prefix: string = DEFAULT_MMKV_RECORDER_PREFIX,
  ) {}

  private drop(key: string): void {
    if (typeof this.mmkv.remove === 'function') this.mmkv.remove(key);
    else this.mmkv.delete?.(key);
  }

  private entryKey(run: string, seq: number): string {
    return `${this.prefix}${run}/e/${String(Math.max(0, Math.floor(seq))).padStart(SEQ_DIGITS, '0')}`;
  }

  write(run: string, batch: Batch): void {
    for (const seq of batch.remove ?? []) this.drop(this.entryKey(run, seq));
    for (const e of batch.put ?? []) this.mmkv.set(this.entryKey(run, e.seq), JSON.stringify({ cls: e.cls, bytes: e.bytes, event: e.event }));
    if (batch.head) this.mmkv.set(`${this.prefix}${run}/h`, JSON.stringify(batch.head));
  }

  private keysOf(run: string): string[] {
    const p = `${this.prefix}${run}/`;
    return this.mmkv.getAllKeys().filter((k) => k.startsWith(p));
  }

  list(): string[] {
    const runs = new Set<string>();
    for (const key of this.mmkv.getAllKeys()) {
      if (!key.startsWith(this.prefix)) continue;
      const rest = key.slice(this.prefix.length);
      const cut = rest.indexOf('/');
      if (cut > 0) runs.add(rest.slice(0, cut));
    }
    return [...runs];
  }

  read(run: string): PersistedRecorderRun | undefined {
    const keys = this.keysOf(run);
    if (keys.length === 0) return undefined;
    const out: PersistedRecorderRun = { run, entries: [] };
    const entryPrefix = `${this.prefix}${run}/e/`;
    for (const key of keys.sort()) {
      const raw = this.mmkv.getString(key);
      if (raw === undefined) continue;
      try {
        if (key.startsWith(entryPrefix)) {
          const v = JSON.parse(raw) as { cls: RecorderClass; bytes: number; event: PersistedRecorderEntry['event'] };
          out.entries.push({ seq: Number(key.slice(entryPrefix.length)), cls: v.cls, bytes: v.bytes, event: v.event });
        } else if (key === `${this.prefix}${run}/h`) out.head = JSON.parse(raw) as RecorderHead;
      } catch {
        /* a corrupt entry is skipped */
      }
    }
    return out;
  }

  delete(run: string): void {
    for (const key of this.keysOf(run)) this.drop(key);
  }
}

/* ------------------------------------------------------------------- lazy */

/**
 * A store that is still opening (the SQLite database). Core needs the store object when the
 * client is created; calls wait for the open and fail with it, which switches persistence off.
 */
export class LazyRecorderStore implements RecorderStore {
  private opened: Promise<RecorderStore> | undefined;

  /** `open` as a function runs on the first use: a client that never writes never creates the store. */
  constructor(
    readonly kind: string,
    private readonly open: Promise<RecorderStore> | (() => Promise<RecorderStore>),
  ) {
    if (typeof open !== 'function') this.store();
  }

  private store(): Promise<RecorderStore> {
    if (!this.opened) {
      const open = this.open;
      this.opened = typeof open === 'function' ? new Promise<RecorderStore>((resolve) => resolve(open())) : open;
      // An open that fails is reported by the first write; it must not be an unhandled rejection.
      this.opened.catch(() => undefined);
    }
    return this.opened;
  }

  async write(run: string, batch: Batch): Promise<void> {
    await (await this.store()).write(run, batch);
  }
  async list(): Promise<string[]> {
    return (await this.store()).list();
  }
  async read(run: string): Promise<PersistedRecorderRun | undefined> {
    return (await this.store()).read(run);
  }
  async delete(run: string): Promise<void> {
    await (await this.store()).delete(run);
  }
}

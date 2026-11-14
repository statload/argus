/**
 * SQLite-backed spool (RFC §8). The spool talks to SQLite through a two-method driver so the same
 * SQL runs on expo-sqlite in the app and on `node:sqlite` in the unit tests.
 *
 * Durability contract: `put` resolves after the transaction committed. With WAL and
 * `synchronous = NORMAL` a commit survives an app/process kill; surviving power loss is a
 * device-level property that is not claimed here.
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

export type SqlValue = string | number | null;
export type SqlRow = Record<string, unknown>;

/** The whole SQLite surface the spool needs. One connection, used only by the spool. */
export interface SqlDriver {
  /** Runs one statement that returns no rows. */
  exec(sql: string, params?: SqlValue[]): Promise<void>;
  /** Runs one statement and returns its rows as objects keyed by column name. */
  query(sql: string, params?: SqlValue[]): Promise<SqlRow[]>;
  close?(): Promise<void>;
}

/** The part of expo-sqlite's async `SQLiteDatabase` that is used (structural; no import). */
export interface ExpoSqliteDatabaseLike {
  runAsync(sql: string, params: SqlValue[]): Promise<unknown>;
  getAllAsync(sql: string, params: SqlValue[]): Promise<unknown[]>;
  closeAsync?(): Promise<void>;
}

/** The part of the `expo-sqlite` module that is used to open the spool database. */
export interface ExpoSqliteModuleLike {
  openDatabaseAsync(name: string): Promise<ExpoSqliteDatabaseLike>;
  /** Deletes a database file (expo-sqlite); rejects when it does not exist. */
  deleteDatabaseAsync?(name: string): Promise<void>;
}

/** The count goes to health; a failing callback must never break the queue. */
function reportCorrupt(onCorrupt: ((n: number) => void) | undefined, n: number): void {
  if (!onCorrupt || n <= 0) return;
  try {
    onCorrupt(n);
  } catch {
    /* health accounting only */
  }
}

/** Adapts an opened expo-sqlite database (async API). Give the spool its own database file. */
export function expoSqliteDriver(db: ExpoSqliteDatabaseLike): SqlDriver {
  const driver: SqlDriver = {
    async exec(sql, params = []) {
      await db.runAsync(sql, params);
    },
    async query(sql, params = []) {
      return (await db.getAllAsync(sql, params)) as SqlRow[];
    },
  };
  if (typeof db.closeAsync === 'function') driver.close = () => db.closeAsync!();
  return driver;
}

export function isSqlDriver(v: unknown): v is SqlDriver {
  const d = v as Partial<SqlDriver> | null;
  return !!d && typeof d.exec === 'function' && typeof d.query === 'function';
}

export function isExpoSqliteDatabase(v: unknown): v is ExpoSqliteDatabaseLike {
  const d = v as Partial<ExpoSqliteDatabaseLike> | null;
  return !!d && typeof d.runAsync === 'function' && typeof d.getAllAsync === 'function';
}

const TABLE = 'argus_spool_v1';
/** Stay far below SQLite's bound-variable limit (999 on old builds). */
const ID_CHUNK = 200;

export interface SqliteSpoolOptions {
  /** `PRAGMA journal_mode = WAL`. Default true. */
  wal?: boolean;
  /** Told how many unreadable rows were removed (the SDK counts them as drop `spool_corrupt`). */
  onCorrupt?: (n: number) => void;
}

/**
 * Every failure rejects; wrap the spool in core's `FallbackSpool` so the SDK degrades to memory.
 * All statements go through one in-process queue, so a transaction is never interleaved with
 * another statement on the shared connection.
 */
export class SqliteSpool implements Spool {
  readonly kind = 'sqlite';
  private queue: Promise<unknown> = Promise.resolve();
  private cache: SpoolSize | undefined;

  private constructor(
    private readonly db: SqlDriver,
    private readonly onCorrupt?: (n: number) => void,
  ) {}

  static async open(driver: SqlDriver | Promise<SqlDriver>, opts: SqliteSpoolOptions = {}): Promise<SqliteSpool> {
    const db = await driver;
    // `journal_mode` answers with a row, so it goes through `query`. In-memory databases keep
    // their own journal mode; that is fine.
    if (opts.wal !== false) await db.query('PRAGMA journal_mode = WAL');
    await db.exec('PRAGMA synchronous = NORMAL');
    await db.exec(
      `CREATE TABLE IF NOT EXISTS ${TABLE} (` +
        'seq INTEGER PRIMARY KEY AUTOINCREMENT, ' +
        'id TEXT NOT NULL UNIQUE, ' +
        'kind TEXT NOT NULL, ' +
        'priority INTEGER NOT NULL, ' +
        'bytes INTEGER NOT NULL, ' +
        'created_at INTEGER NOT NULL, ' +
        'expires_at INTEGER NOT NULL, ' +
        'event TEXT NOT NULL)',
    );
    await db.exec(`CREATE INDEX IF NOT EXISTS ${TABLE}_expires ON ${TABLE} (expires_at)`);
    return new SqliteSpool(db, opts.onCorrupt);
  }

  /** Serialises work on the connection. A failed job never poisons the queue. */
  private run<T>(job: () => Promise<T>): Promise<T> {
    const next = this.queue.then(job, job);
    this.queue = next.catch(() => undefined);
    return next;
  }

  private transaction<T>(job: () => Promise<T>): Promise<T> {
    return this.run(async () => {
      // Every transaction mutates: the cached size is recomputed by the next `size()`.
      this.cache = undefined;
      await this.db.exec('BEGIN IMMEDIATE');
      try {
        const out = await job();
        await this.db.exec('COMMIT');
        return out;
      } catch (e) {
        try {
          await this.db.exec('ROLLBACK');
        } catch {
          /* the original error is the one worth reporting */
        }
        throw e;
      }
    });
  }

  private async deleteIds(ids: string[]): Promise<void> {
    for (let i = 0; i < ids.length; i += ID_CHUNK) {
      const chunk = ids.slice(i, i + ID_CHUNK);
      await this.db.exec(`DELETE FROM ${TABLE} WHERE id IN (${chunk.map(() => '?').join(',')})`, chunk);
    }
  }

  async put(records: SpoolRecord[]): Promise<void> {
    if (records.length === 0) return;
    // Serialise before taking the lock: a non-serialisable event must not open a transaction.
    const rows = records.map((r): SqlValue[] => [r.id, r.kind, r.priority, r.bytes, r.createdAt, r.expiresAt, JSON.stringify(r.event)]);
    await this.transaction(async () => {
      for (const row of rows) {
        // Same id again (a re-drained crash report) overwrites in place and keeps its queue position.
        await this.db.exec(
          `INSERT INTO ${TABLE} (id, kind, priority, bytes, created_at, expires_at, event) VALUES (?, ?, ?, ?, ?, ?, ?) ` +
            'ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, priority = excluded.priority, bytes = excluded.bytes, ' +
            'created_at = excluded.created_at, expires_at = excluded.expires_at, event = excluded.event',
          row,
        );
      }
    });
  }

  peekBatch(opts: { maxEvents: number; maxBytes: number }): Promise<SpoolRecord[]> {
    return this.run(async () => {
      const limit = Math.max(1, Math.floor(opts.maxEvents));
      // Sizes first, so a batch of large crash events is not read into memory just to be cut.
      const heads = await this.db.query(`SELECT seq, bytes FROM ${TABLE} ORDER BY seq LIMIT ?`, [limit]);
      let bytes = 0;
      let lastSeq: number | undefined;
      for (const h of heads) {
        const b = Number(h.bytes);
        if (lastSeq !== undefined && bytes + b > opts.maxBytes) break;
        bytes += b;
        lastSeq = Number(h.seq);
      }
      if (lastSeq === undefined) return [];
      const rows = await this.db.query(
        `SELECT id, kind, priority, bytes, created_at, expires_at, event FROM ${TABLE} WHERE seq <= ? ORDER BY seq LIMIT ?`,
        [lastSeq, limit],
      );
      const out: SpoolRecord[] = [];
      const corrupt: string[] = [];
      for (const row of rows) {
        const id = String(row.id);
        try {
          const event = JSON.parse(String(row.event)) as ArgusEvent;
          if (!event || typeof event !== 'object' || event.event_id !== id) throw new Error('mismatch');
          out.push({
            id,
            kind: String(row.kind) as EventKind,
            priority: Number(row.priority) as Priority,
            bytes: Number(row.bytes),
            createdAt: Number(row.created_at),
            expiresAt: Number(row.expires_at),
            event,
          });
        } catch {
          corrupt.push(id);
        }
      }
      if (corrupt.length > 0) {
        // An unreadable row can never be delivered; keeping it would block the queue head forever.
        await this.deleteIds(corrupt);
        this.cache = undefined;
        this.corruptDropped += corrupt.length;
        reportCorrupt(this.onCorrupt, corrupt.length);
      }
      return out;
    });
  }

  /** Rows removed because their stored JSON was unreadable. */
  corruptDropped = 0;

  ack(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  delete(ids: string[]): Promise<void> {
    return this.remove(ids);
  }

  private async remove(ids: string[]): Promise<void> {
    if (ids.length === 0) return;
    await this.transaction(() => this.deleteIds(ids));
  }

  size(): Promise<SpoolSize> {
    return this.run(async () => {
      if (!this.cache) {
        const rows = await this.db.query(`SELECT COUNT(*) AS count, COALESCE(SUM(bytes), 0) AS bytes FROM ${TABLE}`);
        this.cache = { count: Number(rows[0]?.count ?? 0), bytes: Number(rows[0]?.bytes ?? 0) };
      }
      return { ...this.cache };
    });
  }

  prune(opts: PruneOptions): Promise<PruneResult> {
    return this.transaction(async (): Promise<PruneResult> => {
      const expiredRows = await this.db.query(`SELECT COUNT(*) AS n FROM ${TABLE} WHERE expires_at <= ?`, [opts.now]);
      const expired = Number(expiredRows[0]?.n ?? 0);
      if (expired > 0) await this.db.exec(`DELETE FROM ${TABLE} WHERE expires_at <= ?`, [opts.now]);
      const totals = await this.db.query(`SELECT COUNT(*) AS count, COALESCE(SUM(bytes), 0) AS bytes FROM ${TABLE}`);
      const count = Number(totals[0]?.count ?? 0);
      const bytes = Number(totals[0]?.bytes ?? 0);
      if (count <= opts.maxEvents && bytes <= opts.maxBytes) return { expired, evicted: {} };
      // Over capacity: metadata only (no event bodies), oldest first, then core's drop priority.
      const meta = await this.db.query(`SELECT id, priority, bytes, expires_at FROM ${TABLE} ORDER BY seq`);
      const plan = planPrune(
        meta.map((m) => ({ id: String(m.id), priority: Number(m.priority) as Priority, bytes: Number(m.bytes), expiresAt: Number(m.expires_at) })),
        opts,
      );
      await this.deleteIds(plan.evicted.map((e) => e.id));
      return { expired, evicted: summarizeEvictions(plan.evicted) };
    });
  }

  async close(): Promise<void> {
    await this.run(async () => {
      await this.db.close?.();
    });
  }
}

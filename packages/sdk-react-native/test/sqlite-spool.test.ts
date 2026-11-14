import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { FallbackSpool, PRIORITY, type ArgusEvent, type Priority, type SpoolRecord } from '@getargus/core';
import { SqliteSpool, expoSqliteDriver } from '../src/index';
import { nodeSqliteDriver } from './util';

let n = 0;
function rec(over: Partial<SpoolRecord> & { kind?: ArgusEvent['kind'] } = {}): SpoolRecord {
  const id = over.id ?? `id-${++n}`;
  const kind = over.kind ?? 'domain';
  const event: ArgusEvent = { event_id: id, kind, occurred_at: '2026-11-12T10:00:00.000Z', name: `e-${id}` };
  return { id, kind, priority: PRIORITY.NORMAL as Priority, bytes: 100, createdAt: 1000, expiresAt: 10_000, event, ...over };
}

const dirs: string[] = [];
afterEach(() => {
  for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
});

describe('SqliteSpool (node:sqlite through the driver interface)', () => {
  it('opens with WAL and creates its schema idempotently', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'argus-spool-'));
    dirs.push(dir);
    const driver = nodeSqliteDriver(join(dir, 'spool.db'));
    const spool = await SqliteSpool.open(driver);
    expect(spool.kind).toBe('sqlite');
    expect(await driver.query('PRAGMA journal_mode')).toEqual([{ journal_mode: 'wal' }]);
    await SqliteSpool.open(driver); // second open on the same file: no error
    expect(await spool.size()).toEqual({ count: 0, bytes: 0 });
    await spool.close();
  });

  it('put / peekBatch keep insertion order and honour both bounds', async () => {
    const spool = await SqliteSpool.open(nodeSqliteDriver());
    await spool.put([rec({ id: 'a', bytes: 100 }), rec({ id: 'b', bytes: 200 })]);
    await spool.put([rec({ id: 'c', bytes: 300 })]);
    expect(await spool.size()).toEqual({ count: 3, bytes: 600 });
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['a', 'b', 'c']);
    expect((await spool.peekBatch({ maxEvents: 2, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['a', 'b']);
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 350 })).map((r) => r.id)).toEqual(['a', 'b']);
    // Always at least one record, even when it alone exceeds the byte bound.
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 10 })).map((r) => r.id)).toEqual(['a']);
    const [first] = await spool.peekBatch({ maxEvents: 1, maxBytes: 1000 });
    expect(first).toEqual(rec({ id: 'a', bytes: 100 }));
  });

  it('putting the same id overwrites in place (same event_id never duplicates)', async () => {
    const spool = await SqliteSpool.open(nodeSqliteDriver());
    await spool.put([rec({ id: 'crash-1', bytes: 100 }), rec({ id: 'b', bytes: 50 })]);
    await spool.put([rec({ id: 'crash-1', bytes: 400, kind: 'crash', priority: PRIORITY.CRASH })]);
    expect(await spool.size()).toEqual({ count: 2, bytes: 450 });
    const all = await spool.peekBatch({ maxEvents: 10, maxBytes: 10_000 });
    expect(all.map((r) => [r.id, r.kind, r.priority])).toEqual([
      ['crash-1', 'crash', PRIORITY.CRASH],
      ['b', 'domain', PRIORITY.NORMAL],
    ]);
  });

  it('ack and delete remove records; unknown ids are ignored', async () => {
    const spool = await SqliteSpool.open(nodeSqliteDriver());
    await spool.put([rec({ id: 'a' }), rec({ id: 'b' }), rec({ id: 'c' })]);
    await spool.ack(['a', 'nope']);
    await spool.delete(['c']);
    await spool.ack([]);
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['b']);
    expect(await spool.size()).toEqual({ count: 1, bytes: 100 });
  });

  it('removes many ids in chunks', async () => {
    const spool = await SqliteSpool.open(nodeSqliteDriver());
    const records = Array.from({ length: 450 }, (_, i) => rec({ id: `m-${i}`, bytes: 1 }));
    await spool.put(records);
    await spool.ack(records.slice(0, 449).map((r) => r.id));
    expect(await spool.size()).toEqual({ count: 1, bytes: 1 });
  });

  it('prune: TTL first, then lowest priority / oldest until within the byte cap', async () => {
    const spool = await SqliteSpool.open(nodeSqliteDriver());
    await spool.put([
      rec({ id: 'expired', expiresAt: 500 }),
      rec({ id: 'net-old', kind: 'network', priority: PRIORITY.LOW }),
      rec({ id: 'dom-1' }),
      rec({ id: 'net-new', kind: 'network', priority: PRIORITY.LOW }),
      rec({ id: 'err', kind: 'error', priority: PRIORITY.ERROR }),
      rec({ id: 'crash', kind: 'crash', priority: PRIORITY.CRASH }),
    ]);
    // Nothing over capacity: only the expired record goes.
    expect(await spool.prune({ now: 1000, maxBytes: 10_000, maxEvents: 100 })).toEqual({ expired: 1, evicted: {} });
    // Cap at 250 bytes: both network records, then the domain record are evicted; error and crash stay.
    const res = await spool.prune({ now: 1000, maxBytes: 250, maxEvents: 100 });
    expect(res).toEqual({ expired: 0, evicted: { [PRIORITY.LOW]: 2, [PRIORITY.NORMAL]: 1 } });
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['err', 'crash']);
    // Event-count bound.
    expect(await spool.prune({ now: 1000, maxBytes: 10_000, maxEvents: 1 })).toEqual({ expired: 0, evicted: { [PRIORITY.ERROR]: 1 } });
    expect(await spool.size()).toEqual({ count: 1, bytes: 100 });
  });

  it('a failing statement rolls the transaction back and later work still runs', async () => {
    const driver = nodeSqliteDriver();
    const spool = await SqliteSpool.open(driver);
    await spool.put([rec({ id: 'kept' })]);
    driver.failNext = /^INSERT/;
    await expect(spool.put([rec({ id: 'x1' }), rec({ id: 'x2' })])).rejects.toThrow('disk I/O error');
    expect(driver.statements.at(-1)).toBe('ROLLBACK');
    expect(await spool.size()).toEqual({ count: 1, bytes: 100 });
    await spool.put([rec({ id: 'after' })]);
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['kept', 'after']);
  });

  it('writes are transactional and concurrent calls never interleave inside a transaction', async () => {
    const driver = nodeSqliteDriver();
    const spool = await SqliteSpool.open(driver);
    driver.statements.length = 0;
    await Promise.all([spool.put([rec({ id: 'p1' }), rec({ id: 'p2' })]), spool.size(), spool.ack(['p1']), spool.put([rec({ id: 'p3' })])]);
    let depth = 0;
    for (const sql of driver.statements) {
      if (sql.startsWith('BEGIN')) expect(depth++).toBe(0);
      else if (sql === 'COMMIT') expect(--depth).toBe(0);
      else if (/^(INSERT|DELETE)/.test(sql)) expect(depth).toBe(1);
      else expect(depth).toBe(0); // reads run between transactions, never inside someone else's
    }
    expect(depth).toBe(0);
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['p2', 'p3']);
  });

  it('survives a restart: committed records come back with the same ids', async () => {
    const dir = mkdtempSync(join(tmpdir(), 'argus-spool-'));
    dirs.push(dir);
    const file = join(dir, 'spool.db');
    const first = await SqliteSpool.open(nodeSqliteDriver(file));
    await first.put([rec({ id: 'offline-1' }), rec({ id: 'offline-2', kind: 'error', priority: PRIORITY.ERROR })]);
    await first.close();
    const second = await SqliteSpool.open(nodeSqliteDriver(file));
    expect((await second.peekBatch({ maxEvents: 10, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['offline-1', 'offline-2']);
    await second.close();
  });

  it('drops an unreadable row instead of blocking the queue head, and says so (spool_corrupt)', async () => {
    const driver = nodeSqliteDriver();
    const told: number[] = [];
    const spool = await SqliteSpool.open(driver, { onCorrupt: (n) => told.push(n) });
    await spool.put([rec({ id: 'bad' }), rec({ id: 'good' })]);
    await driver.exec("UPDATE argus_spool_v1 SET event = '{not json' WHERE id = 'bad'");
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 10_000 })).map((r) => r.id)).toEqual(['good']);
    expect(spool.corruptDropped).toBe(1);
    expect(told).toEqual([1]);
    expect(await spool.size()).toEqual({ count: 1, bytes: 100 });
  });

  it('works through the expo-sqlite async adapter', async () => {
    const inner = nodeSqliteDriver();
    const calls: string[] = [];
    const spool = await SqliteSpool.open(
      expoSqliteDriver({
        runAsync: async (sql, params) => (calls.push('run'), inner.exec(sql, params)),
        getAllAsync: async (sql, params) => (calls.push('all'), inner.query(sql, params)),
      }),
    );
    await spool.put([rec({ id: 'e1' })]);
    expect((await spool.peekBatch({ maxEvents: 5, maxBytes: 1000 })).map((r) => r.id)).toEqual(['e1']);
    expect(calls).toContain('run');
    expect(calls).toContain('all');
  });

  it('FallbackSpool degrades to memory when the database cannot be opened or breaks later', async () => {
    let degraded = 0;
    const unavailable = new FallbackSpool(SqliteSpool.open(Promise.reject(new Error('no expo-sqlite'))), { onDegrade: () => degraded++ });
    await unavailable.put([rec({ id: 'm1' })]);
    expect(unavailable.kind).toBe('memory_fallback');
    expect(await unavailable.size()).toEqual({ count: 1, bytes: 100 });
    expect(degraded).toBe(1);

    const driver = nodeSqliteDriver();
    const flaky = new FallbackSpool(SqliteSpool.open(driver), { onDegrade: () => degraded++ });
    await flaky.put([rec({ id: 'd1' })]);
    expect(flaky.kind).toBe('sqlite');
    driver.failNext = /^BEGIN/; // e.g. disk full
    await flaky.put([rec({ id: 'd2' })]);
    expect(flaky.kind).toBe('memory_fallback');
    expect(degraded).toBe(2);
  });
});

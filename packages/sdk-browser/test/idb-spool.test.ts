import 'fake-indexeddb/auto';
import { IDBFactory } from 'fake-indexeddb';
import { describe, expect, it } from 'vitest';
import { FallbackSpool, PRIORITY, type Priority, type SpoolRecord } from '@argus-sdk/core';
import { IndexedDbSpool } from '../src/index';

let n = 0;
const rec = (id: string, priority: Priority = PRIORITY.NORMAL, bytes = 100, expiresAt = Date.now() + 60_000): SpoolRecord => ({
  id,
  kind: priority === PRIORITY.ERROR ? 'error' : 'domain',
  priority,
  bytes,
  createdAt: Date.now(),
  expiresAt,
  event: { event_id: id, kind: 'domain', occurred_at: new Date().toISOString(), sequence: ++n },
});
const all = { maxEvents: 1000, maxBytes: 1e9 };

describe('IndexedDbSpool', () => {
  it('put / peek in insertion order / ack / size', async () => {
    const s = await IndexedDbSpool.open('t1', new IDBFactory());
    await s.put([rec('a'), rec('b')]);
    await s.put([rec('c')]);
    expect(await s.size()).toEqual({ count: 3, bytes: 300 });
    expect((await s.peekBatch(all)).map((r) => r.id)).toEqual(['a', 'b', 'c']);
    expect((await s.peekBatch({ maxEvents: 2, maxBytes: 1e9 })).map((r) => r.id)).toEqual(['a', 'b']);
    expect((await s.peekBatch({ maxEvents: 10, maxBytes: 150 })).map((r) => r.id)).toEqual(['a']);
    expect((await s.peekBatch(all))[0]).not.toHaveProperty('order');
    await s.ack(['a', 'missing']);
    await s.delete(['c']);
    expect(await s.size()).toEqual({ count: 1, bytes: 100 });
    expect((await s.peekBatch(all)).map((r) => r.id)).toEqual(['b']);
  });

  it('records survive a reload (reopen) — delete only after ACK', async () => {
    const factory = new IDBFactory();
    const first = await IndexedDbSpool.open('t2', factory);
    await first.put([rec('a'), rec('b')]);
    await first.close();
    const second = await IndexedDbSpool.open('t2', factory);
    expect((await second.peekBatch(all)).map((r) => r.id)).toEqual(['a', 'b']);
    expect(await second.size()).toEqual({ count: 2, bytes: 200 });
  });

  it('prune: TTL first, then lowest priority / oldest', async () => {
    const s = await IndexedDbSpool.open('t3', new IDBFactory());
    await s.put([rec('old', PRIORITY.ERROR, 100, Date.now() - 1), rec('low1', PRIORITY.LOW), rec('err', PRIORITY.ERROR), rec('norm', PRIORITY.NORMAL), rec('low2', PRIORITY.LOW)]);
    const res = await s.prune({ now: Date.now(), maxBytes: 200, maxEvents: 100 });
    expect(res).toEqual({ expired: 1, evicted: { [PRIORITY.LOW]: 2 } });
    expect((await s.peekBatch(all)).map((r) => r.id)).toEqual(['err', 'norm']);
    const res2 = await s.prune({ now: Date.now(), maxBytes: 1e9, maxEvents: 1 });
    expect(res2.evicted).toEqual({ [PRIORITY.NORMAL]: 1 });
    expect(await s.size()).toEqual({ count: 1, bytes: 100 });
    // cheap path: nothing to do
    expect(await s.prune({ now: Date.now(), maxBytes: 1e9, maxEvents: 100 })).toEqual({ expired: 0, evicted: {} });
  });

  it('sees writes from another tab (shared database)', async () => {
    const factory = new IDBFactory();
    const tabA = await IndexedDbSpool.open('t4', factory);
    const tabB = await IndexedDbSpool.open('t4', factory);
    await tabA.put([rec('a')]);
    expect(await tabB.size()).toEqual({ count: 1, bytes: 100 });
    await tabB.put([rec('b')]);
    await tabA.prune({ now: Date.now(), maxBytes: 1e9, maxEvents: 100 });
    expect((await tabA.size()).count).toBe(2);
  });

  it('private mode / missing IndexedDB / quota → memory fallback, never a throw', async () => {
    const throwing = { open: () => { throw new DOMException('denied', 'SecurityError'); } } as unknown as IDBFactory;
    const degraded: unknown[] = [];
    const s1 = new FallbackSpool(IndexedDbSpool.open('x', throwing), { onDegrade: (e) => degraded.push(e) });
    await s1.put([rec('a')]);
    expect(s1.kind).toBe('memory_fallback');
    expect((await s1.size()).count).toBe(1);
    expect(degraded).toHaveLength(1);

    const s2 = new FallbackSpool(IndexedDbSpool.open('y', undefined as never));
    // `undefined` falls back to globalThis.indexedDB (fake-indexeddb/auto) → durable
    await s2.put([rec('a')]);
    expect(s2.kind).toBe('indexeddb');

    // failing request (open error event)
    const failing = {
      open() {
        const req: any = {};
        queueMicrotask(() => req.onerror?.());
        return req;
      },
    } as unknown as IDBFactory;
    const s3 = new FallbackSpool(IndexedDbSpool.open('z', failing));
    await s3.put([rec('a')]);
    expect(s3.kind).toBe('memory_fallback');

    // quota: a later write aborts → degrade, the failing record lands in memory
    const real = await IndexedDbSpool.open('q', new IDBFactory());
    const s4 = new FallbackSpool(real);
    await s4.put([rec('a')]);
    (real as unknown as { db: IDBDatabase }).db.close(); // simulates eviction: transactions now throw
    await s4.put([rec('b')]);
    expect(s4.kind).toBe('memory_fallback');
    expect((await s4.peekBatch(all)).map((r) => r.id)).toEqual(['b']);
  });
});

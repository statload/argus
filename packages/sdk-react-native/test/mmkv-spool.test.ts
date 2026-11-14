import { afterEach, describe, expect, it } from 'vitest';
import { FallbackSpool, PRIORITY, type ArgusEvent, type Priority, type SpoolRecord } from '@getargus/core';
import { DEFAULT_MMKV_PREFIX, MmkvSpool, close, getHealth, isMmkvLike, type MmkvLike } from '../src/index';
import { start } from './util';

let n = 0;
function rec(over: Partial<SpoolRecord> & { kind?: ArgusEvent['kind'] } = {}): SpoolRecord {
  const id = over.id ?? `id-${++n}`;
  const kind = over.kind ?? 'domain';
  const event: ArgusEvent = { event_id: id, kind, occurred_at: '2026-11-12T10:00:00.000Z', name: `e-${id}` };
  return { id, kind, priority: PRIORITY.NORMAL as Priority, bytes: 100, createdAt: 1000, expiresAt: 10_000, event, ...over };
}

/**
 * react-native-mmkv as far as the spool uses it: a synchronous string map. The map IS the file:
 * a new spool over the same instance is "the app after a restart". `failOn` makes one call throw
 * (a full disk, a closed instance), `calls` counts what touched the storage.
 */
function fakeMmkv(api: 'delete' | 'remove' = 'delete') {
  const map = new Map<string, string>();
  const calls = { set: 0, getString: 0, getAllKeys: 0, remove: 0 };
  let failOn: { op: keyof typeof calls; after: number } | undefined;
  const hit = (op: keyof typeof calls): void => {
    calls[op]++;
    if (failOn?.op !== op) return;
    if (failOn.after-- <= 0) {
      failOn = undefined;
      throw new Error(`mmkv ${op} failed`);
    }
  };
  const removeKey = (key: string): void => {
    hit('remove');
    map.delete(key);
  };
  const storage: MmkvLike = {
    set: (key, value) => {
      hit('set');
      map.set(key, value);
    },
    getString: (key) => {
      hit('getString');
      return map.get(key);
    },
    getAllKeys: () => {
      hit('getAllKeys');
      return [...map.keys()];
    },
    ...(api === 'delete' ? { delete: removeKey } : { remove: removeKey }),
  };
  return { storage, map, calls, fail: (op: keyof typeof calls, after = 0) => (failOn = { op, after }) };
}

const ids = async (spool: MmkvSpool, maxEvents = 100, maxBytes = 1e9) => (await spool.peekBatch({ maxEvents, maxBytes })).map((r) => r.id);

afterEach(() => close());

describe('MmkvSpool (fake MMKV)', () => {
  it('put / peekBatch keep insertion order and honour both bounds', async () => {
    const spool = await MmkvSpool.open(fakeMmkv().storage);
    expect(spool.kind).toBe('mmkv');
    expect(await spool.size()).toEqual({ count: 0, bytes: 0 });
    expect(await spool.peekBatch({ maxEvents: 10, maxBytes: 10 })).toEqual([]);
    await spool.put([rec({ id: 'a', bytes: 100 }), rec({ id: 'b', bytes: 200 })]);
    await spool.put([rec({ id: 'c', bytes: 300 })]);
    expect(await spool.size()).toEqual({ count: 3, bytes: 600 });
    expect(await ids(spool)).toEqual(['a', 'b', 'c']);
    expect(await ids(spool, 2)).toEqual(['a', 'b']);
    expect(await ids(spool, 10, 300)).toEqual(['a', 'b']);
    expect(await ids(spool, 10, 1)).toEqual(['a']); // always at least one, or an oversized head would block the queue
    // Peeking removes nothing, and returns the full record.
    const [first] = await spool.peekBatch({ maxEvents: 1, maxBytes: 1e9 });
    expect(first).toEqual(rec({ id: 'a', bytes: 100 }));
    expect(await spool.size()).toEqual({ count: 3, bytes: 600 });
  });

  it('survives a restart: same records, same order, same sizes, and new records queue behind', async () => {
    const m = fakeMmkv();
    const before = await MmkvSpool.open(m.storage);
    await before.put([rec({ id: 'a', priority: PRIORITY.ERROR as Priority, kind: 'error', bytes: 700, createdAt: 5, expiresAt: 99 }), rec({ id: 'b' })]);
    await before.ack(['never-stored']);

    const after = await MmkvSpool.open(m.storage); // the next process
    expect(await after.size()).toEqual({ count: 2, bytes: 800 });
    const [a] = await after.peekBatch({ maxEvents: 1, maxBytes: 1e9 });
    expect(a).toMatchObject({ id: 'a', kind: 'error', priority: PRIORITY.ERROR, bytes: 700, createdAt: 5, expiresAt: 99, event: { event_id: 'a', name: 'e-a' } });
    await after.put([rec({ id: 'c' })]);
    expect(await ids(after)).toEqual(['a', 'b', 'c']);
    // Still in order after eleven more, i.e. the order is numeric, not alphabetical on short numbers.
    await after.put(Array.from({ length: 11 }, (_, i) => rec({ id: `n${i}` })));
    expect(await ids(await MmkvSpool.open(m.storage))).toEqual(['a', 'b', 'c', ...Array.from({ length: 11 }, (_, i) => `n${i}`)]);
  });

  it('opening reads keys only — no event body is read until a batch is sent, nor for size and pruning', async () => {
    const m = fakeMmkv();
    await (await MmkvSpool.open(m.storage)).put(Array.from({ length: 50 }, () => rec()));
    m.calls.getString = 0;
    m.calls.getAllKeys = 0;
    const spool = await MmkvSpool.open(m.storage);
    await spool.size();
    await spool.prune({ now: 0, maxBytes: 1000, maxEvents: 5 });
    expect(m.calls).toMatchObject({ getAllKeys: 1, getString: 0 });
    await spool.peekBatch({ maxEvents: 3, maxBytes: 1e9 });
    expect(m.calls.getString).toBe(3);
  });

  it('the same id again overwrites in place and keeps its queue position', async () => {
    const m = fakeMmkv();
    const spool = await MmkvSpool.open(m.storage);
    await spool.put([rec({ id: 'crash', bytes: 500 }), rec({ id: 'b' })]);
    const again = rec({ id: 'crash', bytes: 650, createdAt: 2000 });
    again.event.name = 'second drain';
    await spool.put([again]);
    expect(await ids(spool)).toEqual(['crash', 'b']);
    expect(await spool.size()).toEqual({ count: 2, bytes: 750 });
    expect((await spool.peekBatch({ maxEvents: 1, maxBytes: 1e9 }))[0]).toMatchObject({ bytes: 650, createdAt: 2000, event: { name: 'second drain' } });
    expect(m.map.size).toBe(2); // the old entry is gone from the storage, not only from the index
    expect(await ids(await MmkvSpool.open(m.storage))).toEqual(['crash', 'b']);
  });

  it('ack and delete remove from storage; unknown ids are ignored', async () => {
    const m = fakeMmkv();
    const spool = await MmkvSpool.open(m.storage);
    await spool.put([rec({ id: 'a' }), rec({ id: 'b' }), rec({ id: 'c' })]);
    await spool.ack(['a', 'zzz']);
    await spool.delete(['c']);
    await spool.ack([]);
    expect(await ids(spool)).toEqual(['b']);
    expect(await spool.size()).toEqual({ count: 1, bytes: 100 });
    expect(m.map.size).toBe(1);
    expect(await ids(await MmkvSpool.open(m.storage))).toEqual(['b']);
  });

  it('prune: expired first, then lowest priority / oldest until within both bounds', async () => {
    const m = fakeMmkv();
    const spool = await MmkvSpool.open(m.storage);
    await spool.put([
      rec({ id: 'old', expiresAt: 500 }),
      rec({ id: 'crash', priority: PRIORITY.CRASH as Priority, kind: 'crash', bytes: 400 }),
      rec({ id: 'low1', priority: PRIORITY.LOW as Priority, kind: 'network' }),
      rec({ id: 'norm1' }),
      rec({ id: 'err', priority: PRIORITY.ERROR as Priority, kind: 'error' }),
      rec({ id: 'low2', priority: PRIORITY.LOW as Priority, kind: 'network' }),
      rec({ id: 'norm2' }),
    ]);
    expect(await spool.prune({ now: 1000, maxBytes: 1e9, maxEvents: 100 })).toEqual({ expired: 1, evicted: {} });
    // 900 bytes left in 6 records; room for 700: both LOW go first (oldest first), nothing else.
    expect(await spool.prune({ now: 1000, maxBytes: 700, maxEvents: 100 })).toEqual({ expired: 0, evicted: { [PRIORITY.LOW]: 2 } });
    expect(await ids(spool)).toEqual(['crash', 'norm1', 'err', 'norm2']);
    // Count bound: the oldest NORMAL goes before any error, the crash stays to the end.
    expect(await spool.prune({ now: 1000, maxBytes: 1e9, maxEvents: 2 })).toEqual({ expired: 0, evicted: { [PRIORITY.NORMAL]: 2 } });
    expect(await ids(spool)).toEqual(['crash', 'err']);
    expect(await spool.size()).toEqual({ count: 2, bytes: 500 });
    expect(m.map.size).toBe(2);
    // TTL also applies after a restart: expiry is in the key.
    const later = await MmkvSpool.open(m.storage);
    expect(await later.prune({ now: 10_000, maxBytes: 1e9, maxEvents: 100 })).toEqual({ expired: 2, evicted: {} });
    expect(m.map.size).toBe(0);
  });

  it('an unreadable entry is dropped instead of blocking the queue head, and reported', async () => {
    const m = fakeMmkv();
    const told: number[] = [];
    const spool = await MmkvSpool.open(m.storage, { onCorrupt: (n) => told.push(n) });
    await spool.put([rec({ id: 'a' }), rec({ id: 'b' }), rec({ id: 'c' }), rec({ id: 'd' })]);
    const keyOf = (id: string) => [...m.map.keys()].find((k) => k.endsWith(`|${id}`))!;
    m.map.set(keyOf('a'), '{"event_id":"a","kind":'); // torn JSON
    m.map.set(keyOf('b'), JSON.stringify({ event_id: 'someone-else', kind: 'domain', occurred_at: 'x' })); // wrong body under the key
    m.map.delete(keyOf('c')); // value vanished
    expect(await ids(spool)).toEqual(['d']);
    expect(spool.corruptDropped).toBe(3);
    expect(told).toEqual([3]);
    expect(await spool.size()).toEqual({ count: 1, bytes: 100 });
    expect([...m.map.keys()]).toEqual([keyOf('d')]);
  });

  it('cleans up at open: malformed keys, and both halves of an overwrite that died in the middle', async () => {
    const m = fakeMmkv();
    const p = DEFAULT_MMKV_PREFIX;
    const body = (id: string, name: string) => JSON.stringify({ event_id: id, kind: 'crash', occurred_at: 'x', name });
    m.map.set(`${p}000000000001|3|500|1000|9000|crash|c1`, body('c1', 'first drain'));
    m.map.set(`${p}000000000001|3|650|2000|9500|crash|c1`, body('c1', 'second drain')); // written, old one not yet removed
    m.map.set(`${p}000000000002|1|100|1000|9000|domain|d1`, body('d1', 'x'));
    m.map.set(`${p}garbage`, 'x');
    m.map.set(`${p}00000000000x|1|100|1000|9000|domain|d2`, 'x');
    m.map.set(`${p}000000000009|1|-5|1000|9000|domain|d3`, 'x');
    m.map.set('app.theme', 'dark'); // the app's own entry in a shared instance
    const told: number[] = [];
    const spool = await MmkvSpool.open(m.storage, { onCorrupt: (n) => told.push(n) });
    expect(spool.corruptDropped).toBe(3);
    // Malformed keys are lost events; the overwrite twin is not (its newer half is kept).
    expect(told).toEqual([3]);
    expect(await spool.size()).toEqual({ count: 2, bytes: 750 });
    const batch = await spool.peekBatch({ maxEvents: 10, maxBytes: 1e9 });
    expect(batch.map((r) => [r.id, r.event.name])).toEqual([
      ['c1', 'second drain'],
      ['d1', 'x'],
    ]);
    expect(m.map.size).toBe(3);
    expect(m.map.get('app.theme')).toBe('dark');
  });

  it('never touches entries outside its prefix; two prefixes are two queues', async () => {
    const m = fakeMmkv();
    m.map.set('session', 'abc');
    const a = await MmkvSpool.open(m.storage);
    const b = await MmkvSpool.open(m.storage, { prefix: 'other/' });
    await a.put([rec({ id: 'a1' })]);
    await b.put([rec({ id: 'b1' }), rec({ id: 'b2' })]);
    expect(await ids(a)).toEqual(['a1']);
    expect(await ids(b)).toEqual(['b1', 'b2']);
    await a.prune({ now: 1e9, maxBytes: 0, maxEvents: 0 });
    expect(await ids(await MmkvSpool.open(m.storage, { prefix: 'other/' }))).toEqual(['b1', 'b2']);
    expect(m.map.get('session')).toBe('abc');
  });

  it('a put that fails half-way rejects, keeps what was written, and leaves the index true to the storage', async () => {
    const m = fakeMmkv();
    const spool = await MmkvSpool.open(m.storage);
    await spool.put([rec({ id: 'a' })]);
    m.fail('set', 1); // the second set of the next put throws
    await expect(spool.put([rec({ id: 'b' }), rec({ id: 'c' }), rec({ id: 'd' })])).rejects.toThrow('mmkv set failed');
    expect(await ids(spool)).toEqual(['a', 'b']);
    expect(await spool.size()).toEqual({ count: 2, bytes: 200 });
    expect(await ids(await MmkvSpool.open(m.storage))).toEqual(['a', 'b']); // what a restart finds is the same
    // And the spool keeps working.
    await spool.put([rec({ id: 'e' })]);
    expect(await ids(spool)).toEqual(['a', 'b', 'e']);
  });

  it('an event that cannot be serialised rejects before anything of the batch is written', async () => {
    const m = fakeMmkv();
    const spool = await MmkvSpool.open(m.storage);
    const cyclic = rec({ id: 'bad' });
    (cyclic.event as unknown as { self: unknown }).self = cyclic.event;
    await expect(spool.put([rec({ id: 'good' }), cyclic])).rejects.toThrow();
    expect(m.map.size).toBe(0);
    expect(await spool.size()).toEqual({ count: 0, bytes: 0 });
  });

  it('a failing remove rejects; the entry still on disk is served again after a restart, not from a stale index', async () => {
    const m = fakeMmkv();
    const spool = await MmkvSpool.open(m.storage);
    await spool.put([rec({ id: 'a' }), rec({ id: 'b' })]);
    m.fail('remove');
    await expect(spool.ack(['a', 'b'])).rejects.toThrow('mmkv remove failed');
    expect(await spool.size()).toEqual({ count: 0, bytes: 0 });
    // The server deduplicates by event id, so serving these again later costs nothing but a request.
    expect(await ids(await MmkvSpool.open(m.storage))).toEqual(['a', 'b']);
  });

  it('works with react-native-mmkv 4 (remove) as with ≤ 3 (delete), and refuses what is not an MMKV', async () => {
    const m = fakeMmkv('remove');
    const spool = await MmkvSpool.open(Promise.resolve(m.storage));
    await spool.put([rec({ id: 'a' })]);
    await spool.ack(['a']);
    expect(m.map.size).toBe(0);
    expect(m.calls.remove).toBe(1);
    expect(isMmkvLike(m.storage)).toBe(true);
    expect(isMmkvLike({ set() {}, getString() {}, getAllKeys: () => [] })).toBe(false); // cannot remove
    expect(isMmkvLike(null)).toBe(false);
    await expect(MmkvSpool.open({} as MmkvLike)).rejects.toThrow('not an MMKV instance');
  });

  it('an event id containing the separator round-trips', async () => {
    const m = fakeMmkv();
    await (await MmkvSpool.open(m.storage)).put([rec({ id: 'weird|id|1' })]);
    expect(await ids(await MmkvSpool.open(m.storage))).toEqual(['weird|id|1']);
  });

  it('wrapped in FallbackSpool, a broken instance degrades to memory instead of failing the app', async () => {
    const m = fakeMmkv();
    m.fail('getAllKeys');
    let degraded = 0;
    const spool = new FallbackSpool(MmkvSpool.open(m.storage), { onDegrade: () => degraded++ });
    await spool.put([rec({ id: 'a' })]);
    expect(spool.kind).toBe('memory_fallback');
    expect(degraded).toBe(1);
    expect(m.map.size).toBe(0);
  });
});

describe('init({ mmkv })', () => {
  it('queues durably in MMKV without ever opening SQLite, across a restart', async () => {
    const m = fakeMmkv();
    const sqlite = { openDatabaseAsync: () => Promise.reject(new Error('expo-sqlite must not be opened')) };
    const transport = { send: async () => ({ type: 'network_error' as const }) }; // offline
    const first = start({ persist: true, mmkv: m.storage, sqlite, transport: transport as never });
    first.client.track('checkout.started', { cart: 'C1' });
    await first.client.flush();
    const health = (await getHealth())!;
    expect(health.storage).toBe('mmkv');
    expect(health.capabilities.durable_spool).toBe(true);
    expect([...m.map.keys()].filter((k) => k.startsWith(DEFAULT_MMKV_PREFIX)).length).toBeGreaterThan(0);
    close();

    // Next start, online: the event of the previous run is delivered from MMKV.
    const second = start({ persist: true, mmkv: m.storage });
    const sent = await second.events();
    expect(sent.some((e) => e.name === 'checkout.started')).toBe(true);
    expect([...m.map.keys()].filter((k) => k.startsWith(DEFAULT_MMKV_PREFIX))).toEqual([]);
  });

  it('an unusable instance falls back to memory and says so', async () => {
    const broken = start({ persist: true, mmkv: { set() {}, getString: () => undefined, getAllKeys: () => [] } as never });
    broken.client.track('y');
    expect((await broken.events()).some((e) => e.name === 'y')).toBe(true);
    const health = (await getHealth())!;
    expect(health.storage).toBe('memory_fallback');
    expect(health.capabilities.durable_spool).toBe(false);
  });
});

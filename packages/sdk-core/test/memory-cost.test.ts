// The allocation fixes of G16 (SDK memory in a long-lived worker) must not change behaviour: the
// eviction plan, the scrubber's key verdicts, ids and batches are the same as before.
import { describe, expect, it } from 'vitest';
import { MemorySpool, PRIORITY, SpoolIndex, buildBatch, createIdGenerator, isSensitiveKey, planPrune, type ArgusEvent, type SpoolRecord } from '../src/index';

/** Small deterministic PRNG (mulberry32). */
function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const record = (id: string, priority: number, bytes: number, expiresAt: number): SpoolRecord => ({
  id,
  kind: 'domain',
  priority: priority as SpoolRecord['priority'],
  bytes,
  createdAt: 0,
  expiresAt,
  event: { event_id: id, kind: 'domain', occurred_at: '2026-11-14T10:00:00.000Z' },
});

describe('SpoolIndex.plan', () => {
  it('plans exactly what planPrune plans over the same records, through puts, re-puts, deletes and prunes', () => {
    for (let seed = 1; seed <= 60; seed++) {
      const r = rng(seed);
      const index = new SpoolIndex();
      let now = 1_000;
      let next = 0;
      for (let step = 0; step < 400; step++) {
        const op = r();
        if (op < 0.6) {
          // put; sometimes a known id again (same priority keeps its place, a new one falls back)
          const known = [...index.values()];
          const again = known.length > 0 && r() < 0.1 ? known[Math.floor(r() * known.length)]! : undefined;
          const priority = again && r() < 0.7 ? again.priority : Math.floor(r() * 4);
          index.set(record(again?.id ?? `e${next++}`, priority, 1 + Math.floor(r() * 500), now + Math.floor(r() * 400) - 50));
        } else if (op < 0.75) {
          const known = [...index.values()];
          if (known.length > 0) index.delete(known[Math.floor(r() * known.length)]!.id);
        } else {
          now += Math.floor(r() * 30);
          const opts = { now, maxBytes: Math.floor(r() * 20_000), maxEvents: Math.floor(r() * 60) };
          const want = planPrune([...index.values()], opts);
          const got = index.plan(opts);
          expect(got, `seed ${seed} step ${step}`).toEqual(want);
          for (const id of [...got.expired, ...got.evicted.map((e) => e.id)]) index.delete(id);
        }
        let bytes = 0;
        for (const v of index.values()) bytes += v.bytes;
        expect(index.bytes).toBe(bytes);
      }
    }
  });

  it('planPrune takes a one-shot iterator as well as an array', () => {
    const recs = [record('a', PRIORITY.LOW, 10, 5), record('b', PRIORITY.LOW, 10, 100), record('c', PRIORITY.ERROR, 10, 100), record('d', PRIORITY.NORMAL, 10, 100)];
    const opts = { now: 10, maxBytes: 15, maxEvents: 9 };
    const want = { expired: ['a'], evicted: [{ id: 'b', priority: PRIORITY.LOW }, { id: 'd', priority: PRIORITY.NORMAL }] };
    expect(planPrune(recs, opts)).toEqual(want);
    expect(planPrune(new Map(recs.map((x) => [x.id, x])).values(), opts)).toEqual(want);
    expect(planPrune({ [Symbol.iterator]: () => recs.values() }, opts)).toEqual(want);
  });

  it('MemorySpool keeps its order, totals and eviction rule', async () => {
    const s = new MemorySpool();
    await s.put([record('a', PRIORITY.ERROR, 100, 1e15), record('b', PRIORITY.LOW, 100, 1e15), record('c', PRIORITY.NORMAL, 100, 1e15)]);
    await s.put([record('a', PRIORITY.ERROR, 50, 1e15)]); // a re-put keeps its place
    expect((await s.peekBatch({ maxEvents: 9, maxBytes: 1e9 })).map((r) => r.id)).toEqual(['a', 'b', 'c']);
    expect(await s.size()).toEqual({ count: 3, bytes: 250 });
    expect(await s.prune({ now: 0, maxBytes: 100, maxEvents: 9 })).toEqual({ expired: 0, evicted: { [PRIORITY.LOW]: 1, [PRIORITY.NORMAL]: 1 } });
    expect((await s.peekBatch({ maxEvents: 9, maxBytes: 1e9 })).map((r) => r.id)).toEqual(['a']);
  });
});

describe('isSensitiveKey verdict cache', () => {
  it('gives the uncached verdict, including after an extra list is changed in place', () => {
    const extra = ['route'];
    expect(isSensitiveKey('userRoute', extra)).toBe(true);
    expect(isSensitiveKey('userRoute', extra)).toBe(true);
    extra[0] = 'other';
    expect(isSensitiveKey('userRoute', extra)).toBe(false);
    expect(isSensitiveKey('userRoute')).toBe(false);
    expect(isSensitiveKey('userPin')).toBe(true);
    expect(isSensitiveKey('userPin')).toBe(true);
    const long = 'x'.repeat(300) + 'Token';
    expect(isSensitiveKey(long)).toBe(true);
    // More distinct keys than the cache holds: verdicts stay right.
    for (let i = 0; i < 5000; i++) expect(isSensitiveKey(i % 2 ? `field${i}` : `field${i}Pin`)).toBe(i % 2 === 0);
  });
});

describe('ids without per-id buffers', () => {
  it('trace and span ids are never all zero, even from an all-zero source', () => {
    const ids = createIdGenerator({ randomFill: (b) => b.fill(0) });
    expect(ids.traceId()).toBe('0'.repeat(31) + '1');
    expect(ids.spanId()).toBe('0'.repeat(15) + '1');
    expect(ids.uuid()).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  });

  it('ids taken one after another are distinct (the scratch buffer is not shared state)', () => {
    const ids = createIdGenerator();
    const t = new Set(Array.from({ length: 500 }, () => ids.traceId()));
    const s = new Set(Array.from({ length: 500 }, () => ids.spanId()));
    expect(t.size).toBe(500);
    expect(s.size).toBe(500);
  });
});

describe('buildBatch hoisting', () => {
  const ev = (i: number, device: object): ArgusEvent => ({ event_id: `e${i}`, kind: 'domain', occurred_at: '2026-11-14T10:00:00.000Z', release: 'r1', device: device as ArgusEvent['device'] });

  it('hoists one shared object and equal distinct objects alike, and keeps key order', () => {
    const shared = { os: 'linux' };
    const sdk = { name: 't', version: '0' };
    const a = buildBatch([ev(1, shared), ev(2, shared)], 'b', sdk, 'now');
    const b = buildBatch([ev(1, { os: 'linux' }), ev(2, { os: 'linux' })], 'b', sdk, 'now');
    expect(a).toEqual(b);
    expect(a.defaults).toEqual({ release: 'r1', device: { os: 'linux' } });
    expect(JSON.stringify(a.events[0])).toBe('{"event_id":"e1","kind":"domain","occurred_at":"2026-11-14T10:00:00.000Z"}');
    const c = buildBatch([ev(1, shared), ev(2, { os: 'mac' })], 'b', sdk, 'now');
    expect(c.defaults).toEqual({ release: 'r1' });
    expect(Object.keys(c.events[1]!)).toEqual(['event_id', 'kind', 'occurred_at', 'device']);
  });
});

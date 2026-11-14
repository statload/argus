import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { PRIORITY, type Priority, type SpoolRecord } from '@getargus/core';
import { FileSpool } from '../src/index';

let dir: string;
beforeEach(() => {
  dir = fs.mkdtempSync(path.join(os.tmpdir(), 'argus-spool-'));
});
afterEach(() => fs.rmSync(dir, { recursive: true, force: true }));

const rec = (id: string, priority: Priority = PRIORITY.NORMAL, bytes = 100, expiresAt = Date.now() + 60_000): SpoolRecord => ({
  id,
  kind: 'domain',
  priority,
  bytes,
  createdAt: Date.now(),
  expiresAt,
  event: { event_id: id, kind: 'domain', occurred_at: '2026-11-12T10:00:00.000Z', attributes: { pad: 'x'.repeat(bytes) } },
});
const all = { maxEvents: 1e6, maxBytes: 1e12 };
const segs = () => fs.readdirSync(dir).filter((n) => n.endsWith('.jsonl')).sort();

describe('FileSpool', () => {
  it('put / peek / ack and durability across reopen (process restart)', async () => {
    const a = await FileSpool.open(dir);
    await a.put([rec('a'), rec('b')]);
    await a.put([rec('c')]);
    expect((await a.peekBatch(all)).map((r) => r.id)).toEqual(['a', 'b', 'c']);
    expect((await a.peekBatch({ maxEvents: 2, maxBytes: 1e9 })).map((r) => r.id)).toEqual(['a', 'b']);
    expect((await a.peekBatch({ maxEvents: 9, maxBytes: 150 })).map((r) => r.id)).toEqual(['a']);
    await a.ack(['b']);
    await a.close();
    const b = await FileSpool.open(dir);
    expect((await b.peekBatch(all)).map((r) => r.id)).toEqual(['a', 'c']); // the ACK was persisted too
    expect(await b.size()).toEqual({ count: 2, bytes: 200 });
    expect((await b.peekBatch(all))[0]!.event.attributes).toBeDefined();
  });

  it('ignores a torn last line', async () => {
    const a = await FileSpool.open(dir);
    await a.put([rec('a'), rec('b')]);
    await a.close();
    fs.appendFileSync(path.join(dir, segs()[0]!), '{"p":{"id":"torn","kind":"dom');
    const b = await FileSpool.open(dir);
    expect((await b.peekBatch(all)).map((r) => r.id)).toEqual(['a', 'b']);
    await b.put([rec('c')]);
    await b.close();
    const c = await FileSpool.open(dir);
    expect((await c.peekBatch(all)).map((r) => r.id)).toEqual(['a', 'b', 'c']);
  });

  it('rotates segments, unlinks dead ones oldest-first, and stays bounded on disk', async () => {
    const s = await FileSpool.open(dir, { segmentBytes: 2_000 });
    for (let i = 0; i < 40; i++) await s.put([rec(`r${i}`, PRIORITY.NORMAL, 300)]);
    expect(segs().length).toBeGreaterThan(3);
    // acking everything but the very first record cannot free the first segment…
    await s.ack(Array.from({ length: 39 }, (_, i) => `r${i + 1}`));
    expect((await s.peekBatch(all)).map((r) => r.id)).toEqual(['r0']);
    // …so compaction rewrites the single live record and the log collapses
    const diskBytes = segs().reduce((n, f) => n + fs.statSync(path.join(dir, f)).size, 0);
    expect(diskBytes).toBeLessThan(6_000);
    const reopened = await FileSpool.open(dir, { segmentBytes: 2_000 });
    expect((await reopened.peekBatch(all)).map((r) => r.id)).toEqual(['r0']);
    await reopened.ack(['r0']);
    expect(await reopened.size()).toEqual({ count: 0, bytes: 0 });
    expect(segs()).toEqual([]);
    // deleted records never resurrect
    expect(await (await FileSpool.open(dir)).size()).toEqual({ count: 0, bytes: 0 });
  });

  it('prune: TTL then drop priority, persisted', async () => {
    const s = await FileSpool.open(dir);
    await s.put([rec('old', PRIORITY.ERROR, 100, Date.now() - 1), rec('low', PRIORITY.LOW), rec('err', PRIORITY.ERROR), rec('norm'), rec('low2', PRIORITY.LOW)]);
    expect(await s.prune({ now: Date.now(), maxBytes: 200, maxEvents: 99 })).toEqual({ expired: 1, evicted: { [PRIORITY.LOW]: 2 } });
    const again = await FileSpool.open(dir);
    expect((await again.peekBatch(all)).map((r) => r.id)).toEqual(['err', 'norm']);
  });

  it('keeps the segment open between writes, closes it when idle, and writes on after its file is gone', async () => {
    const s = await FileSpool.open(dir, { segmentBytes: 1_500 });
    const open = () => (s as unknown as { fh?: unknown }).fh !== undefined;
    await s.put([rec('a')]);
    expect(open()).toBe(true);
    await vi.waitFor(() => expect(open()).toBe(false), { timeout: 5_000, interval: 50 });
    // Everything acked: gc removes the segment that was open; the next write starts a new file.
    await s.put([rec('b')]);
    await s.ack(['a', 'b']);
    expect(segs()).toEqual([]);
    await s.put([rec('c')]);
    // Rotation and compaction with the handle open.
    for (let i = 0; i < 30; i++) await s.put([rec(`r${i}`, PRIORITY.NORMAL, 300)]);
    await s.ack(Array.from({ length: 29 }, (_, i) => `r${i}`));
    expect((await s.peekBatch(all)).map((r) => r.id)).toEqual(['c', 'r29']);
    await s.close();
    expect(open()).toBe(false);
    const again = await FileSpool.open(dir);
    expect((await again.peekBatch(all)).map((r) => r.id)).toEqual(['c', 'r29']);
    await again.close();
  });

  it('a full spool prunes by priority then age, the same as before, and the evictions persist', async () => {
    const s = await FileSpool.open(dir, { segmentBytes: 4_000 });
    for (let i = 0; i < 40; i++) await s.put([rec(`n${i}`, i % 4 === 0 ? PRIORITY.ERROR : i % 4 === 1 ? PRIORITY.LOW : PRIORITY.NORMAL, 100)]);
    const res = await s.prune({ now: Date.now(), maxBytes: 1e9, maxEvents: 15 });
    expect(res).toEqual({ expired: 0, evicted: { [PRIORITY.LOW]: 10, [PRIORITY.NORMAL]: 15 } });
    const left = (await s.peekBatch(all)).map((r) => r.id);
    // Every low first, then the 15 oldest normal; all errors and the 5 newest normal stay, in order.
    expect(left).toEqual(['n0', 'n4', 'n8', 'n12', 'n16', 'n20', 'n24', 'n28', 'n31', 'n32', 'n34', 'n35', 'n36', 'n38', 'n39']);
    await s.close();
    expect((await (await FileSpool.open(dir)).peekBatch(all)).map((r) => r.id)).toEqual(left);
  });

  it('concurrent operations are serialised', async () => {
    const s = await FileSpool.open(dir, { segmentBytes: 1_000 });
    await Promise.all(Array.from({ length: 50 }, (_, i) => (i % 3 === 2 ? s.ack([`r${i - 1}`]) : s.put([rec(`r${i}`)]))));
    const expected = Array.from({ length: 50 }, (_, i) => i).filter((i) => i % 3 === 0 || i === 49).map((i) => `r${i}`);
    expect((await s.peekBatch(all)).map((r) => r.id)).toEqual(expected);
    expect((await (await FileSpool.open(dir)).peekBatch(all)).map((r) => r.id)).toEqual(expected);
  });
});

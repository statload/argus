import { afterEach, describe, expect, it } from 'vitest';
import { MemorySpool, PRIORITY, type ArgusEvent, type NativeBridgeModule, type SpoolRecord } from '@getargus/core';
import { NativeQueueSpool, close, getHealth, nativeQueueOf, ready, track } from '../src/index';
import { FakeNative, FakeTransport, crashReport, start, tick } from './util';

/**
 * The native module of a binary built with the Rust core. The queue behind it is core's own
 * `MemorySpool`: the Rust core is proven equal to it by `fixtures/conformance`, so what is tested
 * here is the adapter and the wiring, not the queue rules.
 */
class NativeWithQueue extends FakeNative {
  queue = new MemorySpool();
  enabled = true;
  fail = false;
  puts: string[] = [];

  /** What the SDK told native code about crash reports when it claimed the queue. */
  crashReportsBeforeJs: boolean | undefined;

  isNativeQueueEnabled(options?: { crashReportsBeforeJs?: boolean }): boolean {
    this.calls.push('isNativeQueueEnabled');
    this.crashReportsBeforeJs = options?.crashReportsBeforeJs;
    return this.enabled;
  }
  private guard(): void {
    if (this.fail) throw new Error('ERR_ARGUS_CORE');
  }
  async nativeQueuePut(recordsJson: string): Promise<void> {
    this.guard();
    this.puts.push(recordsJson);
    await this.queue.put(JSON.parse(recordsJson) as SpoolRecord[]);
  }
  async nativeQueuePeek(maxEvents: number, maxBytes: number): Promise<string> {
    this.guard();
    return JSON.stringify(await this.queue.peekBatch({ maxEvents, maxBytes }));
  }
  async nativeQueueRemove(ids: string[]): Promise<void> {
    this.guard();
    await this.queue.ack(ids);
  }
  async nativeQueueSize(): Promise<{ count: number; bytes: number }> {
    this.guard();
    return this.queue.size();
  }
  async nativeQueuePrune(now: number, maxBytes: number, maxEvents: number): Promise<{ expired: number; evicted: Record<string, number> }> {
    this.guard();
    const res = await this.queue.prune({ now, maxBytes, maxEvents });
    // Across the bridge the priorities are string keys.
    return { expired: res.expired, evicted: Object.fromEntries(Object.entries(res.evicted)) };
  }
}

const ID = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a10';

function record(id: string, priority: number, bytes: number, expiresAt = 9e15): SpoolRecord {
  const event = { event_id: id, kind: 'domain', occurred_at: '2026-11-12T10:00:00.000Z' } as ArgusEvent;
  return { id, kind: 'domain', priority: priority as SpoolRecord['priority'], bytes, createdAt: 1, expiresAt, event };
}

afterEach(() => close());

describe('NativeQueueSpool', () => {
  it('is a Spool over the bridge: put, bounded peek, remove, size, prune', async () => {
    const native = new NativeWithQueue();
    const spool = new NativeQueueSpool(nativeQueueOf(native)!);
    expect(spool.kind).toBe('native_core');
    await spool.put([]);
    expect(native.puts).toHaveLength(0);
    await spool.put([record('a', PRIORITY.NORMAL, 10), record('b', PRIORITY.LOW, 20), record('c', PRIORITY.ERROR, 30, 5)]);
    expect(JSON.parse(native.puts[0]!)).toHaveLength(3);
    expect(await spool.size()).toEqual({ count: 3, bytes: 60 });
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: 25 })).map((r) => r.id)).toEqual(['a']);
    expect((await spool.peekBatch({ maxEvents: 10, maxBytes: Infinity })).map((r) => r.id)).toEqual(['a', 'b', 'c']);
    expect(await spool.prune({ now: 5, maxBytes: 15, maxEvents: Infinity })).toEqual({ expired: 1, evicted: { [PRIORITY.LOW]: 1 } });
    await spool.ack(['a']);
    await spool.delete([]);
    expect(await spool.size()).toEqual({ count: 0, bytes: 0 });
  });

  it('rejects what the native side rejects, and an answer that is not a record list', async () => {
    const native = new NativeWithQueue();
    const spool = new NativeQueueSpool(nativeQueueOf(native)!);
    native.nativeQueuePeek = async () => '{"records":[]}';
    await expect(spool.peekBatch({ maxEvents: 1, maxBytes: 1 })).rejects.toThrow(/record list/);
    native.fail = true;
    await expect(spool.put([record('a', 1, 1)])).rejects.toThrow('ERR_ARGUS_CORE');
    await expect(spool.size()).rejects.toThrow('ERR_ARGUS_CORE');
  });

  it('is offered only by a binary that has the queue switched on and complete', () => {
    const native = new NativeWithQueue();
    expect(nativeQueueOf(native)).toBe(native);
    native.enabled = false;
    expect(nativeQueueOf(native)).toBeUndefined();
    expect(nativeQueueOf(new FakeNative())).toBeUndefined(); // a module built before the core existed
    expect(nativeQueueOf(null)).toBeUndefined();
    const throwing = new NativeWithQueue();
    throwing.isNativeQueueEnabled = () => {
      throw new Error('native module gone');
    };
    expect(nativeQueueOf(throwing)).toBeUndefined();
    const partial = { isNativeQueueEnabled: () => true, nativeQueuePut: async () => undefined } as unknown as NativeBridgeModule;
    expect(nativeQueueOf(partial)).toBeUndefined();
  });
});

describe('init with a binary built with the Rust core', () => {
  it('uses the native queue for JS events and delivers what native code queued before JS started', async () => {
    const native = new NativeWithQueue();
    // What the native module did on this launch, before JavaScript existed: scrubbed crash event, already queued.
    const crash = { event_id: ID, kind: 'crash', occurred_at: '2026-11-12T09:59:59.000Z', platform: 'ios', report: { format: 'kscrash_json', version: '2.0.0', payload: {} } } as ArgusEvent;
    await native.queue.put([{ id: ID, kind: 'crash', priority: PRIORITY.CRASH, bytes: JSON.stringify(crash).length, createdAt: 1, expiresAt: 9e15, event: crash }]);

    const ignored = new MemorySpool();
    const { client, transport } = start({ native, spool: ignored, persist: true });
    expect(native.calls[0]).toBe('isNativeQueueEnabled');
    expect(native.crashReportsBeforeJs).toBe(true); // no hook that would have to see crash reports first
    track('offer.submit.failed', { step: 2 });
    await ready();
    await client.flush();
    await tick(5);

    const sent = transport.events.filter((e) => e.kind !== 'health');
    expect(sent.map((e) => e.kind)).toEqual(['crash', 'domain']);
    expect(sent[0]!.event_id).toBe(ID);
    expect(await ignored.size()).toEqual({ count: 0, bytes: 0 });
    expect((await native.queue.size()).count).toBe(0);
    const health = (await getHealth())!;
    expect(health.storage).toBe('native_core');
    expect(health.capabilities.native_queue).toBe(true);
    expect(health.capabilities.durable_spool).toBe(true);
  });

  it('with a beforeSend hook crash reports stay with JS: drained, passed through the hook, queued natively', async () => {
    const native = new NativeWithQueue([crashReport(ID)]);
    const seen: string[] = [];
    const { client, transport } = start({
      native,
      beforeSend: (event) => {
        if (event.kind === 'crash') seen.push(event.event_id);
        return event;
      },
    });
    expect(native.crashReportsBeforeJs).toBe(false);
    await ready();
    await client.flush();
    await tick(5);
    expect(seen).toEqual([ID]);
    expect(native.puts.some((p) => p.includes(ID))).toBe(true);
    expect(transport.events.filter((e) => e.kind === 'crash').map((e) => e.event_id)).toEqual([ID]);
    expect(native.acked).toEqual([[ID]]);
  });

  it("an app with its own scrub options keeps crash reports on the JavaScript path, where those options apply", async () => {
    const native = new NativeWithQueue([crashReport(ID)]);
    const { client } = start({ native, scrub: { extraSensitiveKeys: ['merchant'] } });
    expect(native.crashReportsBeforeJs).toBe(false);
    await ready();
    await client.flush();
    await tick(5);
    expect(native.puts.some((p) => p.includes(ID))).toBe(true);
    // An empty options object changes nothing: the core's default rules are the SDK's default rules.
    close();
    const plain = new NativeWithQueue();
    start({ native: plain, scrub: {} });
    expect(plain.crashReportsBeforeJs).toBe(true);
  });

  it('native code is not asked to send crash reports the app switched off', () => {
    const native = new NativeWithQueue();
    start({ native, collect: { nativeCrashes: false } });
    expect(native.crashReportsBeforeJs).toBe(false);
  });

  it('keeps the JS queue when the native queue is off in this binary', async () => {
    const native = new NativeWithQueue();
    native.enabled = false;
    const own = new MemorySpool();
    const { client } = start({ native, spool: own });
    track('e');
    await client.flush();
    expect(native.puts).toHaveLength(0);
    const health = (await getHealth())!;
    expect(health.storage).toBe('memory');
    expect(health.capabilities.native_queue).toBe(false);
  });

  it('degrades to memory when the native queue starts failing', async () => {
    const native = new NativeWithQueue();
    const transport = new FakeTransport();
    const { client } = start({ native, transport });
    native.fail = true;
    track('e');
    await client.flush();
    await tick(5);
    expect(transport.events.some((e) => e.name === 'e')).toBe(true);
    const health = (await getHealth())!;
    expect(health.storage).toBe('memory_fallback');
    expect(health.capabilities.durable_spool).toBe(false);
  });
});

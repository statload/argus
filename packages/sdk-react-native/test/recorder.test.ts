/**
 * The flight recorder across a native crash (ADR 0015): written to a store in scrubbed batches
 * while the app runs, read back on the next launch and sent with the crash report of the run that
 * died. The native module is the fake bridge of `util.ts`; SQLite is Node's own engine.
 */
import { afterEach, describe, expect, it } from 'vitest';
import type { ArgusEvent, NativeBridgeModule, PersistedRecorderEntry, RecorderStore, SpoolRecord } from '@getargus/core';
import { MmkvRecorderStore, SqliteRecorderStore, breadcrumb, close, getHealth, mark, ready, reset, setFlags, type MmkvLike, type SqlDriver } from '../src/index';
import { FakeNative, FakeTransport, crashReport, nodeSqliteDriver, start, tick } from './util';

const RUN_A = '0193b2c4-0000-7000-8000-00000000000a';
const RUN_B = '0193b2c4-0000-7000-8000-00000000000b';
const RUN_C = '0193b2c4-0000-7000-8000-00000000000c';
const CRASH = '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a10';

afterEach(() => close());

/** A connection to the same database that stops working when its process "dies". */
function connection(db: SqlDriver): SqlDriver & { dead: boolean } {
  const c = {
    dead: false,
    exec: (sql: string, params?: (string | number | null)[]) => (c.dead ? Promise.reject(new Error('process is gone')) : db.exec(sql, params)),
    query: (sql: string, params?: (string | number | null)[]) => (c.dead ? Promise.reject(new Error('process is gone')) : db.query(sql, params)),
  };
  return c;
}

function fakeMmkv(): MmkvLike & { map: Map<string, string> } {
  const map = new Map<string, string>();
  return { map, set: (k, v) => void map.set(k, v), getString: (k) => map.get(k), getAllKeys: () => [...map.keys()], delete: (k) => map.delete(k) };
}

const entry = (seq: number, name: string, cls: PersistedRecorderEntry['cls'] = 'breadcrumb'): PersistedRecorderEntry => ({
  seq,
  cls,
  bytes: 100 + seq,
  event: { event_id: `00000000-0000-7000-8000-${String(seq).padStart(12, '0')}`, kind: 'domain', name, occurred_at: '2026-11-12T10:00:00.000Z' },
});

async function settle(client: { flush(): Promise<boolean> }): Promise<void> {
  await ready();
  await client.flush();
  await tick(10);
}

const names = (events: ArgusEvent[]) => events.map((e) => e.name ?? e.kind);

describe.each([
  ['sqlite', async (): Promise<RecorderStore> => SqliteRecorderStore.open(nodeSqliteDriver())],
  ['mmkv', async (): Promise<RecorderStore> => new MmkvRecorderStore(fakeMmkv())],
])('recorder store contract: %s', (kind, open) => {
  it('mirrors batches per run: put, remove, head, read in order, list, delete', async () => {
    const store = await open();
    expect(store.kind).toBe(kind);
    expect(await store.list()).toEqual([]);
    expect(await store.read(RUN_A)).toBeUndefined();
    await store.write(RUN_A, { put: [entry(2, 'b'), entry(1, 'a'), entry(3, 'c', 'state')], head: { updated_at: 10, flags: { f: 'on' } } });
    await store.write(RUN_B, { put: [entry(1, 'other')], head: { updated_at: 20 } });
    await store.write(RUN_A, { remove: [1], put: [entry(4, 'd'), entry(2, 'b2')], head: { updated_at: 30, flags: { f: 'off' }, evicted: { breadcrumb: 1 } } });
    const a = (await store.read(RUN_A))!;
    expect(a.entries.map((e) => [e.seq, e.event.name, e.cls])).toEqual([
      [2, 'b2', 'breadcrumb'],
      [3, 'c', 'state'],
      [4, 'd', 'breadcrumb'],
    ]);
    expect(a.entries[0]!.bytes).toBe(102);
    expect(a.head).toEqual({ updated_at: 30, flags: { f: 'off' }, evicted: { breadcrumb: 1 } });
    expect((await store.list()).sort()).toEqual([RUN_A, RUN_B]);
    await store.delete(RUN_A);
    expect(await store.list()).toEqual([RUN_B]);
    expect(await store.read(RUN_A)).toBeUndefined();
    expect((await store.read(RUN_B))!.entries).toHaveLength(1);
    // a head alone is a run too (flags set before anything was recorded)
    await store.write(RUN_C, { head: { updated_at: 40, flags: { only: true } } });
    expect((await store.read(RUN_C))!).toMatchObject({ entries: [], head: { flags: { only: true } } });
    // a large batch (the first write after the run id arrived) is chunked
    await store.write(RUN_C, { put: Array.from({ length: 250 }, (_, i) => entry(i + 1, `n${i}`)), remove: Array.from({ length: 900 }, (_, i) => 5000 + i) });
    expect((await store.read(RUN_C))!.entries).toHaveLength(250);
  });
});

describe('flight recorder across a native crash', () => {
  it('the next launch sends the pre-crash context with the crash report: entries in order, flags, account', async () => {
    const db = nodeSqliteDriver();
    const native = new FakeNative();
    native.runInfo.process_run_id = RUN_A;

    // ---- run A: the user does things, then the process dies natively ----------------------
    const first = connection(db);
    const a = start({ native, persist: true, sqlite: first, sessions: true, recorder: { persistIntervalMs: 20, classes: { breadcrumb: { maxEntries: 3 } } } });
    await ready();
    setFlags({ checkout_v2: 'on', new_nav: true });
    mark('connectivity.offline');
    for (let i = 0; i < 5; i++) breadcrumb(`cart.step.${i}`, { email: 'ali@example.com', password: 'hunter2' });
    a.client.track('seen.by.server'); // sent normally: not part of the recorder
    await tick(60); // the batch interval passes: the recorder is on disk
    const sessionA = a.client.getSessionId()!;
    breadcrumb('lost.tail'); // recorded less than one interval before the crash
    first.dead = true; // SIGSEGV: nothing is flushed, nothing is closed
    expect((await getHealth())!.capabilities).toMatchObject({ recorder_store: 'sqlite', recorder_persist: true });

    // what is on disk is scrubbed
    const disk = JSON.stringify(await db.query('SELECT * FROM argus_recorder_v1'));
    expect(disk).toContain('cart.step.4');
    expect(disk).not.toContain('ali@example.com');
    expect(disk).not.toContain('hunter2');

    // ---- run B: the report of run A is drained --------------------------------------------
    native.reports = [crashReport(CRASH, { process_run_id: RUN_A, session_id: sessionA, occurred_at: new Date(Date.now() + 500).toISOString() })];
    native.runInfo.process_run_id = RUN_B;
    const transportB = new FakeTransport();
    const b = start({ native, transport: transportB, persist: true, sqlite: connection(db), sessions: true, environment: 'production', recorder: { persistIntervalMs: 20 } });
    breadcrumb('run.b.crumb'); // this run's recorder must not travel with the old crash
    await settle(b.client);
    const sent = transportB.events as ArgusEvent[];
    const crashAt = sent.findIndex((e) => e.kind === 'crash');
    const context = sent.filter((e) => e.attributes?.argus_recorder !== undefined);
    expect(names(context)).toEqual(['connectivity.offline', 'cart.step.2', 'cart.step.3', 'cart.step.4']);
    // context first, then the crash
    expect(sent.indexOf(context.at(-1)!)).toBeLessThan(crashAt);
    for (const e of context) expect(e).toMatchObject({ session_id: sessionA, process_run_id: RUN_A });
    expect(context[1]!.attributes).toEqual({ email: '[email]', password: '[redacted]', argus_recorder: 'breadcrumb' });
    const crash = sent[crashAt]!;
    expect(crash).toMatchObject({
      event_id: CRASH,
      process_run_id: RUN_A,
      session_id: sessionA,
      flags: { checkout_v2: 'on', new_nav: true },
      recorder: { recovered: true, scope: 'process', classes: { state: { count: 1, evicted: 0 }, breadcrumb: { count: 3, evicted: 2 } } },
    });
    expect(crash.recorder!.window_ms).toBeGreaterThan(0);
    expect(names(sent)).not.toContain('lost.tail');
    expect(names(sent)).not.toContain('run.b.crumb');
    expect(b.client.getRecorder().classes.breadcrumb.count).toBe(1);
    // server ACK → native ACK, and the stored copy of run A is gone; run B's is there
    expect(native.acked.flat()).toEqual([CRASH]);
    await tick(40);
    const runs = (await db.query('SELECT DISTINCT run FROM argus_recorder_v1')).map((r) => r.run);
    expect(runs).toEqual([RUN_B]);

    // ---- run C: nothing is sent twice -----------------------------------------------------
    native.runInfo.process_run_id = RUN_C;
    const transportC = new FakeTransport();
    const c = start({ native, transport: transportC, persist: true, sqlite: connection(db), sessions: true });
    await settle(c.client);
    expect(transportC.events.filter((e) => e.kind === 'crash' || e.attributes?.argus_recorder)).toEqual([]);
    await tick(20);
    // run B ended without a crash report: its recorder was dropped
    expect((await db.query('SELECT DISTINCT run FROM argus_recorder_v1 UNION SELECT run FROM argus_recorder_head_v1')).map((r) => r.run)).not.toContain(RUN_B);
  });

  it('a report that is drained again before its ACK carries the same context again', async () => {
    const mmkv = fakeMmkv();
    const native = new FakeNative();
    native.runInfo.process_run_id = RUN_A;
    start({ native, persist: true, mmkv, recorder: { persistIntervalMs: 5 } });
    await ready();
    setFlags({ exp: 'b' });
    breadcrumb('before.crash');
    await tick(30);
    expect([...mmkv.map.keys()].some((k) => k.startsWith(`argus.recorder.v1/${RUN_A}/e/`))).toBe(true);
    close();

    native.reports = [crashReport(CRASH, { process_run_id: RUN_A })];
    native.runInfo.process_run_id = RUN_B;
    const offline = new FakeTransport();
    offline.fallback = () => ({ type: 'network_error' });
    const b = start({ native, transport: offline, persist: true, mmkv });
    await settle(b.client);
    expect(native.acked).toEqual([]); // not confirmed: the report and its context stay
    expect([...mmkv.map.keys()].some((k) => k.startsWith(`argus.recorder.v1/${RUN_A}/`))).toBe(true);
    close();

    native.runInfo.process_run_id = RUN_C;
    const online = new FakeTransport();
    const c = start({ native, transport: online, persist: true, mmkv });
    await settle(c.client);
    const sent = online.events as ArgusEvent[];
    // The copy that waited in the queue and the one read back from the store are the same event:
    // whichever is delivered second is a `duplicate` for the server, never a second entry.
    expect(new Set(sent.filter((e) => e.name === 'before.crash').map((e) => e.event_id)).size).toBe(1);
    expect(sent.find((e) => e.kind === 'crash')).toMatchObject({ flags: { exp: 'b' }, recorder: { recovered: true, classes: { breadcrumb: { count: 1 } } } });
    await tick(10);
    expect([...mmkv.map.keys()].some((k) => k.startsWith(`argus.recorder.v1/${RUN_A}/`))).toBe(false);
  });

  it('two reports of one run: the entries travel once, with the crash; both get the flags', async () => {
    const mmkv = fakeMmkv();
    const native = new FakeNative();
    native.runInfo.process_run_id = RUN_A;
    start({ native, persist: true, mmkv, recorder: { persistIntervalMs: 5 } });
    await ready();
    setFlags({ exp: 'b' });
    breadcrumb('before.crash');
    await tick(30);
    close();
    native.reports = [
      crashReport('7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a12', { process_run_id: RUN_A, disposition: 'duplicate', report: { format: 'android_exit_info', version: '1', payload: { reason: 'CRASH' } } }),
      crashReport(CRASH, { process_run_id: RUN_A }),
    ];
    native.runInfo.process_run_id = RUN_B;
    const transport = new FakeTransport();
    const b = start({ native, transport, persist: true, mmkv });
    await settle(b.client);
    const sent = transport.events as ArgusEvent[];
    expect(sent.filter((e) => e.name === 'before.crash')).toHaveLength(1);
    const reports = sent.filter((e) => e.kind === 'crash');
    expect(reports.map((e) => [e.event_id === CRASH, e.flags, e.recorder?.recovered])).toEqual([
      [false, { exp: 'b' }, undefined],
      [true, { exp: 'b' }, true],
    ]);
  });

  it('logout empties the stored recorder and flags: a crash after it carries nothing of the previous user', async () => {
    const mmkv = fakeMmkv();
    const native = new FakeNative();
    native.runInfo.process_run_id = RUN_A;
    start({ native, persist: true, mmkv, recorder: { persistIntervalMs: 5 } });
    await ready();
    setFlags({ plan: 'pro' });
    breadcrumb('previous.user.action');
    await tick(30);
    await reset();
    await tick(30);
    close();
    native.reports = [crashReport(CRASH, { process_run_id: RUN_A })];
    native.runInfo.process_run_id = RUN_B;
    const transport = new FakeTransport();
    const b = start({ native, transport, persist: true, mmkv });
    await settle(b.client);
    const crash = (transport.events as ArgusEvent[]).find((e) => e.kind === 'crash')!;
    expect(crash.flags).toBeUndefined();
    expect(crash.recorder).toMatchObject({ recovered: true, classes: {} });
    expect(names(transport.events as ArgusEvent[])).not.toContain('previous.user.action');
  });

  it('is off without the native module, with persist: false, or when asked; health never claims more', async () => {
    const without = start({ persist: true, sqlite: nodeSqliteDriver() });
    expect((await without.client.getHealth()).capabilities.recorder_persist).toBeUndefined();
    close();
    for (const over of [{ persist: false }, { persist: true, persistRecorder: false }, { persist: true, recorder: { enabled: false } }, { persist: true, collect: { nativeCrashes: false } }]) {
      const native = new FakeNative();
      const c = start({ native, sqlite: nodeSqliteDriver(), ...over });
      await ready();
      expect((await c.client.getHealth()).capabilities.recorder_persist, JSON.stringify(over)).toBeUndefined();
      close();
    }
  });

  it('a store that cannot be opened or written switches persistence off; capture goes on', async () => {
    const native = new FakeNative();
    const broken: SqlDriver = { exec: () => Promise.reject(new Error('disk I/O error')), query: () => Promise.reject(new Error('disk I/O error')) };
    const { client, transport } = start({ native, persist: true, sqlite: broken, recorder: { persistIntervalMs: 5 } });
    await ready();
    breadcrumb('a');
    await tick(30);
    expect((await getHealth())!.capabilities.recorder_persist).toBe(false);
    client.captureException(new Error('boom'));
    await client.flush();
    expect(names(transport.events as ArgusEvent[])).toEqual(expect.arrayContaining(['a', 'error']));
  });

  it('with the Rust core queue the crash reports are left for JavaScript, which has the context', async () => {
    class QueueNative extends FakeNative {
      before: boolean | undefined;
      records: SpoolRecord[] = [];
      isNativeQueueEnabled(options?: { crashReportsBeforeJs?: boolean }): boolean {
        this.before = options?.crashReportsBeforeJs;
        return true;
      }
      async nativeQueuePut(json: string): Promise<void> {
        this.records.push(...(JSON.parse(json) as SpoolRecord[]));
      }
      async nativeQueuePeek(): Promise<string> {
        return JSON.stringify(this.records);
      }
      async nativeQueueRemove(ids: string[]): Promise<void> {
        this.records = this.records.filter((r) => !ids.includes(r.id));
      }
      async nativeQueueSize(): Promise<{ count: number; bytes: number }> {
        return { count: this.records.length, bytes: 0 };
      }
      async nativeQueuePrune(): Promise<{ expired: number; evicted: object }> {
        return { expired: 0, evicted: {} };
      }
    }
    const withStore = new QueueNative();
    start({ native: withStore as unknown as NativeBridgeModule, persist: true, mmkv: fakeMmkv() });
    expect(withStore.before).toBe(false);
    close();
    // no store to read the context from: native code may queue the reports itself, as before
    const noStore = new QueueNative();
    start({ native: noStore as unknown as NativeBridgeModule, persist: true, persistRecorder: false });
    expect(noStore.before).toBe(true);
  });
});

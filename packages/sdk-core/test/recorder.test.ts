import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  ArgusClient,
  DEFAULT_RECORDER_BUDGETS,
  MemorySpool,
  SERVER_RECORDER_BUDGETS,
  formatConsoleArgs,
  hashToUnit,
  snapshotAttributes,
  scrubAttributes,
  type ArgusEvent,
  type ArgusOptions,
  type PersistedRecorderEntry,
  type PersistedRecorderRun,
  type RecorderHead,
  type RecorderStore,
} from '../src/index';
import { FakeTransport, fakeClock } from './helpers';

function make(opts: Partial<ArgusOptions> = {}) {
  const transport = new FakeTransport();
  const spool = new MemorySpool();
  const client = new ArgusClient({ transport, spool, clock: fakeClock(), release: 'app@1.2.0+34', platform: 'web', healthIntervalMs: 0, sessions: false, ...opts });
  return { client, transport, spool };
}

/** A client whose session is outside the 50 % sample, so telemetry is held back. */
function unsampled(opts: Partial<ArgusOptions> = {}) {
  let n = 0;
  const base = make().client.ids;
  const ids = {
    ...base,
    uuid: () => {
      for (;;) {
        const id = base.uuid();
        if (++n !== 2 || hashToUnit(id) >= 0.5) return id; // call #2 is the session id
        n--;
      }
    },
  };
  return make({ sampleRate: 0.5, ids, sessions: true, ...opts });
}

/** In-memory `RecorderStore` that keeps what it was given as JSON text, like a real one. */
class FakeStore implements RecorderStore {
  readonly kind = 'fake';
  readonly runs = new Map<string, { head?: string; entries: Map<number, string> }>();
  writes = 0;
  fail = false;
  /** Everything ever handed to `write`, as text: what a disk would have seen. */
  written: string[] = [];

  write(run: string, batch: { put?: PersistedRecorderEntry[]; remove?: number[]; head?: RecorderHead }): void {
    if (this.fail) throw new Error('disk full');
    this.writes++;
    this.written.push(JSON.stringify(batch));
    let r = this.runs.get(run);
    if (!r) this.runs.set(run, (r = { entries: new Map() }));
    for (const seq of batch.remove ?? []) r.entries.delete(seq);
    for (const e of batch.put ?? []) r.entries.set(e.seq, JSON.stringify(e));
    if (batch.head) r.head = JSON.stringify(batch.head);
  }
  list(): string[] {
    return [...this.runs.keys()];
  }
  read(run: string): PersistedRecorderRun | undefined {
    const r = this.runs.get(run);
    if (!r) return undefined;
    const out: PersistedRecorderRun = { run, entries: [...r.entries.values()].map((t) => JSON.parse(t) as PersistedRecorderEntry) };
    if (r.head) out.head = JSON.parse(r.head) as RecorderHead;
    return out;
  }
  delete(run: string): void {
    this.runs.delete(run);
  }
}

const names = (events: ArgusEvent[]) => events.map((e) => e.name ?? e.kind);

describe('flight recorder', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-12T10:00:00.000Z'));
  });
  afterEach(() => vi.useRealTimers());

  it('holds every class within its own budget: a chatty class evicts only its own oldest entries', async () => {
    const { client, transport } = make({ recorder: { classes: { breadcrumb: { maxEntries: 3 }, state: { maxEntries: 2 } } } });
    client.mark('network.offline');
    client.mark('auth.signed_in');
    for (let i = 0; i < 10; i++) client.breadcrumb(`crumb.${i}`);
    expect(client.getRecorder().classes.breadcrumb).toMatchObject({ count: 3, evicted: 7, maxEntries: 3 });
    expect(client.getRecorder().classes.state).toMatchObject({ count: 2, evicted: 0 });
    await client.flush();
    expect(transport.events).toEqual([]); // nothing is sent without an error

    client.captureException(new Error('boom'));
    await client.flush();
    const events = transport.events;
    // creation order across classes, the error last
    expect(names(events)).toEqual(['network.offline', 'auth.signed_in', 'crumb.7', 'crumb.8', 'crumb.9', 'error']);
    expect(events.slice(0, 5).map((e) => e.attributes?.argus_recorder)).toEqual(['state', 'state', 'breadcrumb', 'breadcrumb', 'breadcrumb']);
    expect(events[0]).toMatchObject({ kind: 'lifecycle', level: 'info' });
    const seqs = events.map((e) => e.sequence!);
    expect([...seqs].sort((a, b) => a - b)).toEqual(seqs);
    const error = events[5]!;
    expect(error.recorder).toMatchObject({
      scope: 'process',
      classes: { breadcrumb: { count: 3, evicted: 7 }, state: { count: 2, evicted: 0 } },
    });
    expect(error.recorder!.classes.breadcrumb!.bytes).toBeGreaterThan(0);
    expect(Object.keys(error.recorder!.classes).sort()).toEqual(['breadcrumb', 'state']);
    // flushed: the next error starts a new account
    client.captureException(new Error('again'));
    await client.flush();
    expect(transport.events.at(-1)!.recorder).toEqual({ window_ms: 0, scope: 'process', classes: {} });
  });

  it('byte budget: entries of a class are evicted oldest first once their bytes exceed it', () => {
    const { client } = make({ recorder: { classes: { breadcrumb: { maxEntries: 100, maxBytes: 4096 } } } });
    for (let i = 0; i < 20; i++) client.breadcrumb('big', { text: 'x'.repeat(700) });
    const s = client.getRecorder().classes.breadcrumb;
    expect(s.bytes).toBeLessThanOrEqual(4096);
    expect(s.count).toBe(3); // 320 + 3 + ~715 bytes each
    expect(s.evicted).toBe(17);
    // an entry that alone exceeds the class budget is not held and is counted
    client.breadcrumb('huge', { text: 'y'.repeat(5000) });
    expect(client.getRecorder().classes.breadcrumb).toMatchObject({ count: 3, evicted: 18 });
  });

  it('window_ms is the time between the oldest flushed entry and the error', async () => {
    const { client, transport } = make();
    client.breadcrumb('first');
    vi.advanceTimersByTime(41_200);
    client.breadcrumb('second');
    vi.advanceTimersByTime(800);
    client.captureException(new Error('boom'));
    await client.flush();
    expect(transport.events.at(-1)!.recorder!.window_ms).toBe(42_000);
  });

  it('sampled-out telemetry goes to the class of its kind and counts as a drop when evicted', async () => {
    const { client, transport } = unsampled({ recorder: { classes: { network: { maxEntries: 2 }, navigation: { maxEntries: 1 } } } });
    for (let i = 0; i < 5; i++) client.emit({ kind: 'network', name: 'http.client', attributes: { status_code: i === 4 ? 500 : 200, i } });
    client.emit({ kind: 'navigation', name: 'navigation', attributes: { to: '/a' } });
    client.emit({ kind: 'navigation', name: 'navigation', attributes: { to: '/b' } });
    client.track('order.step');
    client.emit({ kind: 'span', name: 'render', trace_id: 'a'.repeat(32), span_id: 'b'.repeat(16) });
    const r = client.getRecorder();
    expect(r.classes.network).toMatchObject({ count: 2, evicted: 3 });
    expect(r.classes.navigation).toMatchObject({ count: 1, evicted: 1 });
    expect(r.classes.operation).toMatchObject({ count: 2, evicted: 0 });
    expect((await client.getHealth()).dropped).toEqual({ sampled_out: 4 });
    client.captureException(new Error('boom'));
    await client.flush();
    expect(names(transport.events)).toEqual(['session.start', 'http.client', 'http.client', 'navigation', 'order.step', 'render', 'error']);
    expect(transport.events[2]!.attributes).toMatchObject({ status_code: 500, argus_recorder: 'network' });
    expect(transport.events.at(-1)!.recorder!.classes).toMatchObject({ network: { count: 2, evicted: 3 }, navigation: { count: 1, evicted: 1 }, operation: { count: 2 } });
  });

  it('events a collector holds (`delivery: ring`) have their own class: dependency calls cannot evict breadcrumbs or operations', async () => {
    const T = 'c'.repeat(32);
    const call = (i: number, delivery: 'ring' | 'always') =>
      ({ kind: 'span', name: `db.query.${i}`, trace_id: T, span_id: 'd'.repeat(16), span: { kind: 'client', start: '2026-11-12T10:00:00.000Z', status: 'ok' }, attributes: { statement: 'select ali@example.com' }, delivery }) as const;
    const { client, transport } = make({ ringScope: 'trace', contextProvider: () => ({ trace_id: T }), recorder: { classes: { dependency: { maxEntries: 5 } } } });
    client.breadcrumb('request.accepted');
    client.track('order.validated'); // sampled in: sent, not held
    for (let i = 0; i < 500; i++) client.emit(call(i, 'ring'));
    const r = client.getRecorder();
    expect(r.classes.dependency).toMatchObject({ count: 5, evicted: 495 });
    expect(r.classes.breadcrumb).toMatchObject({ count: 1, evicted: 0 });
    expect(r.classes.operation.count).toBe(0);
    expect((await client.getHealth()).dropped).toEqual({}); // never owed to the server
    client.emit(call(900, 'always')); // a failed call: sent now, not held
    await client.flush();
    expect(names(transport.events)).toEqual(['order.validated', 'db.query.900']);
    client.captureException(new Error('boom'), { traceId: T });
    await client.flush();
    const sent = transport.events.slice(2);
    expect(names(sent)).toEqual(['request.accepted', 'db.query.495', 'db.query.496', 'db.query.497', 'db.query.498', 'db.query.499', 'error']);
    expect(sent[1]!.attributes).toEqual({ statement: 'select [email]', argus_recorder: 'dependency' });
    expect(sent.at(-1)!.recorder!.classes).toMatchObject({ dependency: { count: 5, evicted: 495 }, breadcrumb: { count: 1, evicted: 0 } });
    // defaults: the largest class on a server, a modest one in a browser
    expect(make({ ringScope: 'trace' }).client.getRecorder().classes.dependency.maxEntries).toBe(SERVER_RECORDER_BUDGETS.dependency.maxEntries);
    expect(make().client.getRecorder().classes.dependency.maxEntries).toBe(DEFAULT_RECORDER_BUDGETS.dependency.maxEntries);
  });

  it('legacy ringSize is one cap for everything; 0 switches the recorder off', async () => {
    const one = make({ ringSize: 2 });
    one.client.mark('a');
    one.client.breadcrumb('b');
    one.client.breadcrumb('c');
    expect(one.client.getRecorder()).toMatchObject({ entries: 2, maxEntries: 2 });
    one.client.captureException(new Error('boom'));
    await one.client.flush();
    // Over the shared cap the chattier class gives way: the state mark outlives a breadcrumb.
    expect(names(one.transport.events)).toEqual(['a', 'c', 'error']);
    expect(one.transport.events.at(-1)!.recorder!.classes).toMatchObject({ state: { count: 1, evicted: 0 }, breadcrumb: { count: 1, evicted: 1 } });

    const off = make({ ringSize: 0 });
    off.client.breadcrumb('x');
    off.client.captureException(new Error('boom'));
    await off.client.flush();
    expect(names(off.transport.events)).toEqual(['error']);
    expect(off.transport.events[0]!.recorder).toBeUndefined();
    const off2 = make({ recorder: { enabled: false } });
    off2.client.breadcrumb('x');
    expect(off2.client.getRecorder().enabled).toBe(false);
  });

  describe('key steps survive heavy console and network traffic', () => {
    const flood = (client: ArgusClient) => {
      const target = { error: (..._args: unknown[]) => {}, warn: (..._args: unknown[]) => {} };
      client.captureConsole(target);
      client.emit({ kind: 'navigation', name: 'navigation', attributes: { to: '/checkout' } });
      client.mark('network.offline');
      client.emit({ kind: 'network', name: 'http.client', outcome: 'error', attributes: { status_code: 503, path: '/pay' } });
      for (let i = 0; i < 500; i++) target.error(`noise ${i}`);
      for (let i = 0; i < 500; i++) client.emit({ kind: 'network', name: 'http.client', attributes: { status_code: 200, i } });
    };
    const kept = async (made: ReturnType<typeof make>) => {
      made.client.captureException(new Error('boom'));
      await made.client.flush();
      return made.transport.events.filter((e) => e.attributes?.argus_recorder !== undefined);
    };

    it('per-class budgets: the navigation, the state mark and the failed request are flushed', async () => {
      const made = unsampled();
      flood(made.client);
      const sent = await kept(made);
      expect(sent.find((e) => e.kind === 'navigation')).toMatchObject({ attributes: { to: '/checkout' } });
      expect(sent.find((e) => e.name === 'network.offline')).toBeDefined();
      expect(sent.find((e) => e.attributes?.status_code === 503)).toMatchObject({ outcome: 'error', attributes: { path: '/pay' } });
      const account = made.transport.events.at(-1)!.recorder!.classes;
      // Evictions are counted exactly as before: the failed request's class shed 461 successes.
      expect(account.network).toMatchObject({ count: DEFAULT_RECORDER_BUDGETS.network.maxEntries, evicted: 501 - DEFAULT_RECORDER_BUDGETS.network.maxEntries });
      expect(account.console).toMatchObject({ count: DEFAULT_RECORDER_BUDGETS.console.maxEntries, evicted: 500 - DEFAULT_RECORDER_BUDGETS.console.maxEntries });
      // In creation order still.
      const seqs = sent.map((e) => e.sequence!);
      expect([...seqs].sort((a, b) => a - b)).toEqual(seqs);
    });

    it('legacy ringSize (one shared cap): console and successful requests give way first', async () => {
      const made = unsampled({ ringSize: 50 });
      flood(made.client);
      const sent = await kept(made);
      expect(sent).toHaveLength(50);
      expect(sent.slice(0, 3).map((e) => e.name)).toEqual(['navigation', 'network.offline', 'http.client']);
      expect(sent[2]!.attributes).toMatchObject({ status_code: 503 });
      expect(sent.some((e) => e.attributes?.argus_recorder === 'console')).toBe(false);
    });

    it('a class of nothing but failures still evicts its oldest', () => {
      const { client } = unsampled({ recorder: { classes: { network: { maxEntries: 2 } } } });
      for (let i = 0; i < 4; i++) client.emit({ kind: 'network', name: 'http.client', outcome: 'error', attributes: { status_code: 500, i } });
      expect(client.getRecorderEntries().filter((e) => e.kind === 'network').map((e) => e.attributes?.i)).toEqual([2, 3]);
    });
  });

  it('server defaults are larger and only apply with ringScope trace', () => {
    expect(make({ ringScope: 'trace' }).client.getRecorder().classes.network.maxEntries).toBe(SERVER_RECORDER_BUDGETS.network.maxEntries);
    expect(make().client.getRecorder().classes.network.maxEntries).toBe(DEFAULT_RECORDER_BUDGETS.network.maxEntries);
    const total = Object.values(DEFAULT_RECORDER_BUDGETS).reduce((n, b) => n + b.maxEntries, 0);
    expect(make().client.getRecorder().maxEntries).toBe(total);
  });

  it('ringScope trace: an error takes its own trace and the traceless entries; other requests keep theirs', async () => {
    let ambient: { trace_id?: string } | undefined;
    const A = 'a'.repeat(32);
    const B = 'b'.repeat(32);
    const { client, transport } = make({ ringScope: 'trace', contextProvider: () => ambient, recorder: { classes: { breadcrumb: { maxEntries: 4 } } } });
    client.breadcrumb('boot'); // no trace
    ambient = { trace_id: A };
    client.breadcrumb('a.1');
    client.breadcrumb('a.2');
    ambient = { trace_id: B };
    client.breadcrumb('b.1');
    client.breadcrumb('b.2'); // evicts `boot`
    client.breadcrumb('b.3'); // evicts `a.1`
    ambient = { trace_id: A };
    client.captureException(new Error('in A'));
    await client.flush();
    expect(names(transport.events)).toEqual(['a.2', 'error']);
    // the eviction of this trace and of the traceless entry are its own; B's are not
    expect(transport.events[1]!.recorder).toMatchObject({ scope: 'trace', classes: { breadcrumb: { count: 1, evicted: 2 } } });
    expect(transport.events[1]!.recorder!.evicted_exact).toBeUndefined();
    expect(client.getRecorder().entries).toBe(3);
    ambient = { trace_id: B };
    client.captureException(new Error('in B'));
    await client.flush();
    expect(names(transport.events).slice(2)).toEqual(['b.1', 'b.2', 'b.3', 'error']);
    expect(transport.events.at(-1)!.recorder!.classes.breadcrumb).toMatchObject({ count: 3, evicted: 0 });
  });

  it('scrubbing is deferred but happens before anything leaves memory; the copy is taken when recorded', async () => {
    const seen: string[] = [];
    const { client, transport, spool } = make({ beforeSend: (e) => (seen.push(e.name ?? e.kind), e.name === 'secret.drop' ? null : e) });
    const attrs = { email: 'ali@example.com', password: 'hunter2', nested: { card: '4111 1111 1111 1111', list: ['x'] } };
    client.breadcrumb('login', attrs);
    client.breadcrumb('secret.drop', { a: 1 });
    // recording ran neither the hook nor the scrubber
    expect(seen).toEqual([]);
    // later mutation by the application does not change what was recorded
    attrs.email = 'changed@example.com';
    attrs.nested.list.push('later');
    (attrs as Record<string, unknown>).added = true;
    client.captureException(new Error('boom'));
    await client.settled();
    const raw = JSON.stringify(await spool.peekBatch({ maxEvents: 10, maxBytes: 1e9 }));
    expect(raw).not.toContain('ali@example.com');
    expect(raw).not.toContain('hunter2');
    expect(raw).not.toContain('4111');
    expect(raw).not.toContain('changed@');
    await client.flush();
    expect(names(transport.events)).toEqual(['login', 'error']);
    expect(transport.events[0]!.attributes).toEqual({ email: '[email]', password: '[redacted]', nested: { card: '[redacted]', list: ['x'] }, argus_recorder: 'breadcrumb' });
    expect(seen).toEqual(['error', 'login', 'secret.drop']);
    // the dropped breadcrumb is not counted as held
    expect(transport.events[1]!.recorder!.classes.breadcrumb).toMatchObject({ count: 1 });
    expect((await client.getHealth()).dropped.before_send).toBe(1);
  });

  it('snapshot + scrub equals scrub of the original, for hostile input too', () => {
    const cyclic: Record<string, unknown> = { a: 1 };
    cyclic.self = cyclic;
    const inputs: unknown[] = [
      { s: 'mail a@b.co', n: 1, b: true, z: null, u: undefined, f: () => 1, big: 10n, d: new Date(0), e: new TypeError('bad a@b.co') },
      { deep: { 1: { 2: { 3: { 4: { 5: { 6: 'x' } } } } } } },
      { list: Array.from({ length: 100 }, (_, i) => i), holes: [undefined, () => 1, 'x'] },
      cyclic,
      {
        get boom(): never {
          throw new Error('getter');
        },
        ok: '/users/42?token=abc',
      },
      { ['k'.repeat(65)]: 'too long a key', token: { nested: 'secret' } },
      Object.fromEntries(Array.from({ length: 80 }, (_, i) => [`k${i}`, i])),
    ];
    for (const input of inputs) expect(scrubAttributes(snapshotAttributes(input).value)).toEqual(scrubAttributes(input));
    expect(snapshotAttributes('text')).toEqual({ value: {}, bytes: 2 });
    expect(snapshotAttributes({ a: 'xyz' }).bytes).toBe(2 + 5 + 5);
  });

  it('an oversized entry is scrubbed (and so bounded) before it is held', () => {
    const { client } = make();
    client.breadcrumb('big', { a: 'x'.repeat(20_000), email: 'ali@example.com' });
    const s = client.getRecorder().classes.breadcrumb;
    expect(s.count).toBe(1);
    expect(s.bytes).toBeLessThan(4096); // strings are cut to 2048 bytes by the scrubber
    expect(client.getRecorderEntries()[0]!.attributes).toMatchObject({ email: '[email]' });
  });

  it('getRecorderEntries returns scrubbed copies without flushing', () => {
    const { client } = make();
    client.breadcrumb('a', { email: 'ali@example.com' });
    expect(client.getRecorderEntries().map((e) => e.attributes)).toEqual([{ email: '[email]', argus_recorder: 'breadcrumb' }]);
    expect(client.getRecorder().entries).toBe(1);
  });

  it('reset() empties the recorder: nothing of the previous user is flushed later', async () => {
    const { client, transport } = make();
    client.breadcrumb('before.logout');
    client.reset();
    client.captureException(new Error('boom'));
    await client.flush();
    expect(names(transport.events)).toEqual(['error']);
  });

  it('console capture is opt-in, bounded, and never breaks logging', async () => {
    const { client, transport } = make({ recorder: { classes: { console: { maxEntries: 2 } } } });
    const logged: unknown[][] = [];
    const target = { error: (...a: unknown[]) => void logged.push(a), warn: (...a: unknown[]) => void logged.push(a) };
    const original = target.error;
    const uninstall = client.captureConsole(target);
    const obj = { secret: 'x' };
    target.error('failed for ali@example.com', new RangeError('bad'), obj, 5);
    target.warn('careful');
    target.warn('again');
    expect(logged[0]).toEqual(['failed for ali@example.com', expect.any(RangeError), obj, 5]); // untouched
    expect(client.getRecorder().classes.console).toMatchObject({ count: 2, evicted: 1 });
    uninstall();
    expect(target.error).toBe(original);
    target.error('after uninstall');
    client.captureException(new Error('boom'));
    await client.flush();
    expect(transport.events.slice(0, 2)).toMatchObject([
      { kind: 'domain', name: 'console.warn', level: 'warning', attributes: { message: 'careful', argus_recorder: 'console' } },
      { name: 'console.warn', attributes: { message: 'again' } },
    ]);
    expect(formatConsoleArgs(['failed for ali@example.com', new RangeError('bad'), obj, 5, [1, 2], null, undefined])).toBe(
      'failed for ali@example.com RangeError: bad [object] 5 [array(2)] null undefined',
    );
    expect(formatConsoleArgs(['x'.repeat(5000)]).length).toBe(1024);
  });

  describe('store (crash survival)', () => {
    it('writes scrubbed entries in batches, never per entry, and mirrors evictions', async () => {
      const store = new FakeStore();
      const { client } = make({ recorder: { store, classes: { breadcrumb: { maxEntries: 3 } } } });
      client.setRecorderRun('run-1');
      await vi.advanceTimersByTimeAsync(0);
      const before = store.writes;
      for (let i = 0; i < 5; i++) client.breadcrumb(`c${i}`, { email: 'ali@example.com', password: 'hunter2' });
      expect(store.writes).toBe(before); // nothing on the recording path
      await vi.advanceTimersByTimeAsync(999);
      expect(store.writes).toBe(before);
      await vi.advanceTimersByTimeAsync(1);
      expect(store.writes).toBe(before + 1); // one write for the batch
      const run = store.read('run-1')!;
      expect(run.entries.map((e) => e.event.name)).toEqual(['c2', 'c3', 'c4']); // evicted ones were never written
      expect(run.entries[0]).toMatchObject({ cls: 'breadcrumb', event: { attributes: { email: '[email]', password: '[redacted]', argus_recorder: 'breadcrumb' } } });
      expect(run.head).toMatchObject({ evicted: { breadcrumb: 2 } });
      const disk = store.written.join('\n');
      expect(disk).not.toContain('ali@example.com');
      expect(disk).not.toContain('hunter2');

      // a later eviction removes the stored entry
      client.breadcrumb('c5');
      await vi.advanceTimersByTimeAsync(1000);
      expect(store.read('run-1')!.entries.map((e) => e.event.name)).toEqual(['c3', 'c4', 'c5']);
      expect(store.read('run-1')!.head).toMatchObject({ evicted: { breadcrumb: 3 } });
    });

    it('a full batch is written without waiting for the interval', async () => {
      const store = new FakeStore();
      const { client } = make({ recorder: { store, persistBatch: 4 } });
      client.setRecorderRun('run-1');
      await vi.advanceTimersByTimeAsync(0);
      for (let i = 0; i < 4; i++) client.breadcrumb(`c${i}`);
      await vi.advanceTimersByTimeAsync(0);
      expect(store.read('run-1')!.entries).toHaveLength(4);
    });

    it('entries recorded before the run key is known wait in memory and are written once it is', async () => {
      const store = new FakeStore();
      const { client } = make({ recorder: { store } });
      client.breadcrumb('early');
      await vi.advanceTimersByTimeAsync(5000);
      expect(store.writes).toBe(0);
      client.setRecorderRun('run-9');
      await vi.advanceTimersByTimeAsync(0);
      expect(store.read('run-9')!.entries.map((e) => e.event.name)).toEqual(['early']);
    });

    it('an error flush empties the store: what was sent is not read back as pre-crash context', async () => {
      const store = new FakeStore();
      const { client } = make({ recorder: { store } });
      client.setRecorderRun('run-1');
      client.breadcrumb('a');
      await vi.advanceTimersByTimeAsync(1000);
      expect(store.read('run-1')!.entries).toHaveLength(1);
      client.captureException(new Error('boom'));
      await vi.advanceTimersByTimeAsync(0);
      expect(store.read('run-1')!.entries).toHaveLength(0);
    });

    it('the next run reads the dead run back: entries in order, account, flags', async () => {
      const store = new FakeStore();
      const first = make({ recorder: { store, classes: { network: { maxEntries: 2 } } }, sampleRate: 0 });
      first.client.setRecorderRun('run-crashed');
      first.client.setFlags({ checkout_v2: 'on', dark_mode: true });
      first.client.mark('network.offline');
      for (let i = 0; i < 4; i++) first.client.emit({ kind: 'network', name: 'http.client', attributes: { i } });
      first.client.breadcrumb('cart.opened', { email: 'ali@example.com' });
      await vi.advanceTimersByTimeAsync(1000);
      // the process dies here: nothing is closed or flushed

      vi.advanceTimersByTime(60_000);
      const second = make({ recorder: { store } });
      second.client.setRecorderRun('run-next');
      expect(await second.client.recorderRuns()).toEqual(['run-crashed']);
      const crashAt = Date.parse('2026-11-12T10:00:02.000Z');
      const back = (await second.client.recoverRecorder('run-crashed', crashAt))!;
      expect(names(back.entries)).toEqual(['network.offline', 'http.client', 'http.client', 'cart.opened']);
      expect(back.entries[3]!.attributes).toEqual({ email: '[email]', argus_recorder: 'breadcrumb' });
      expect(back.flags).toEqual({ checkout_v2: 'on', dark_mode: true });
      expect(back.recorder).toMatchObject({
        recovered: true,
        scope: 'process',
        window_ms: 2000,
        classes: { state: { count: 1, evicted: 0 }, network: { count: 2, evicted: 2 }, breadcrumb: { count: 1, evicted: 0 } },
      });

      // a crash event with that context: context first, then the crash; this run's recorder is untouched
      second.client.breadcrumb('this.run');
      second.client.ingestPrepared(
        { event_id: '7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a10', kind: 'crash', occurred_at: new Date(crashAt).toISOString(), report: { format: 'kscrash_json', payload: {} }, flags: back.flags, recorder: back.recorder } as ArgusEvent,
        back.entries,
      );
      await second.client.flush();
      expect(names(second.transport.events)).toEqual(['network.offline', 'http.client', 'http.client', 'cart.opened', 'crash']);
      expect(second.transport.events.at(-1)).toMatchObject({ flags: { checkout_v2: 'on', dark_mode: true }, recorder: { recovered: true } });
      expect(second.client.getRecorder().entries).toBe(1);
      await second.client.forgetRecorderRun('run-crashed');
      expect(await second.client.recorderRuns()).toEqual([]);
      expect(await second.client.recoverRecorder('run-crashed', crashAt)).toBeUndefined();
    });

    it('a failing store switches persistence off and says so; recording continues', async () => {
      const store = new FakeStore();
      const { client, transport } = make({ recorder: { store } });
      client.setRecorderRun('run-1');
      expect((await client.getHealth()).capabilities).toMatchObject({ recorder_store: 'fake', recorder_persist: true });
      store.fail = true;
      client.breadcrumb('a');
      await vi.advanceTimersByTimeAsync(1000);
      expect((await client.getHealth()).capabilities.recorder_persist).toBe(false);
      client.breadcrumb('b');
      client.captureException(new Error('boom'));
      await client.flush();
      expect(names(transport.events)).toEqual(['a', 'b', 'error']);
    });

    it('logout clears the stored recorder and flags as well', async () => {
      const store = new FakeStore();
      const { client } = make({ recorder: { store } });
      client.setRecorderRun('run-1');
      client.setFlags({ a: 'x' });
      client.breadcrumb('before');
      await vi.advanceTimersByTimeAsync(1000);
      client.reset();
      await vi.advanceTimersByTimeAsync(0);
      const run = store.read('run-1')!;
      expect(run.entries).toEqual([]);
      expect(run.head!.flags).toBeUndefined();
    });
  });
});

describe('flight recorder overhead', () => {
  // Wall-clock numbers are printed for the record (ADR 0015); the assertions are deliberately
  // loose so a loaded CI machine does not fail them.
  it('recording an entry costs less than scrubbing it, and nothing when the recorder is off', () => {
    const N = 20_000;
    const attrs = { route: '/checkout/payment', method: 'POST', status_code: 502, order: 'ord_8231', note: 'user tapped pay while offline', retry: 2, flags: { fast: true } };
    const run = (fn: (i: number) => void): number => {
      for (let i = 0; i < 2000; i++) fn(i); // warm up
      const t0 = performance.now();
      for (let i = 0; i < N; i++) fn(i);
      return ((performance.now() - t0) * 1000) / N; // µs per call
    };
    const recorded = make();
    const perRecord = run(() => recorded.client.breadcrumb('checkout.step', attrs));
    const off = make({ recorder: { enabled: false } });
    const perOff = run(() => off.client.breadcrumb('checkout.step', attrs));
    const flushClient = make();
    for (let i = 0; i < 250; i++) flushClient.client.breadcrumb('checkout.step', attrs);
    const t0 = performance.now();
    flushClient.client.getRecorderEntries();
    const perFlushEntry = ((performance.now() - t0) * 1000) / 100;
    // What the ring did before the recorder: build + scrub on the recording path.
    const perEager = perRecord + perFlushEntry;
    console.info(
      `[recorder overhead under vitest, node ${process.version}] record: ${perRecord.toFixed(2)} µs/entry · scrub (now at flush): ${perFlushEntry.toFixed(2)} µs/entry · ` +
        `recorder off: ${perOff.toFixed(2)} µs/call — scripts/recorder-bench.mjs gives the numbers without the test runner`,
    );
    expect(perRecord).toBeLessThan(100);
    expect(perRecord).toBeLessThan(perEager);
    expect(perOff).toBeLessThan(perRecord);
  });
});

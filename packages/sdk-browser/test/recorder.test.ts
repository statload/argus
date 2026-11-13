import 'fake-indexeddb/auto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  RECORDER_TAIL_KEY,
  RECORDER_TAIL_MAX_BYTES,
  RECORDER_TAIL_MAX_ENTRIES,
  breadcrumb,
  captureException,
  close,
  flush,
  init,
  mark,
  saveRecorderTail,
  setFlags,
  track,
} from '../src/index';
import { FakeTransport } from '../../sdk-core/test/helpers';

function start(over: Record<string, unknown> = {}) {
  const transport = new FakeTransport();
  const client = init({
    transport,
    endpoint: 'https://ingest.argus.test',
    release: 'web@1.0.0',
    healthIntervalMs: 0,
    persist: false,
    webVitals: false,
    collect: { errors: false, fetch: false, xhr: false, navigation: false, lifecycle: false },
    ...over,
  });
  const events = async () => {
    await flush();
    return transport.events;
  };
  return { client, transport, events };
}

const names = (events: { name?: string; kind: string }[]) => events.map((e) => e.name ?? e.kind);

describe('browser flight recorder', () => {
  beforeEach(() => window.sessionStorage.clear());
  afterEach(() => {
    close();
    vi.restoreAllMocks();
  });

  it('connectivity changes are state marks: nothing is sent until an error needs them', async () => {
    const { client, events } = start();
    window.dispatchEvent(new Event('offline'));
    window.dispatchEvent(new Event('online'));
    breadcrumb('cart.opened');
    expect(names(await events())).toEqual([]);
    expect(client.getRecorder().classes.state.count).toBe(2);
    captureException(new Error('boom'));
    const all = await events();
    expect(names(all)).toEqual(['session.start', 'connectivity.offline', 'connectivity.online', 'cart.opened', 'error']);
    expect(all[1]).toMatchObject({ kind: 'lifecycle', attributes: { argus_recorder: 'state' } });
    expect(all.at(-1)!.recorder).toMatchObject({ scope: 'process', classes: { state: { count: 2, evicted: 0 }, breadcrumb: { count: 1, evicted: 0 } } });
    expect((await client.getHealth()).capabilities).toMatchObject({ connectivity: true, recorder_tail: true, recorder_console: false });
  });

  it('console capture is off unless asked for', async () => {
    const original = console.error;
    const silent = vi.spyOn(console, 'error').mockImplementation(() => {});
    const off = start();
    console.error('not recorded');
    expect(off.client.getRecorder().classes.console.count).toBe(0);
    close();

    const on = start({ recorder: { console: ['error'] } });
    console.error('payment failed for ali@example.com', new Error('502'));
    console.warn('not asked for');
    expect(on.client.getRecorder().classes.console.count).toBe(1);
    expect(silent).toHaveBeenCalledWith('payment failed for ali@example.com', expect.any(Error)); // the app's logging is untouched
    captureException(new Error('boom'));
    const all = await on.events();
    expect(all.find((e) => e.name === 'console.error')).toMatchObject({ level: 'error', attributes: { message: 'payment failed for [email] Error: 502', argus_recorder: 'console' } });
    close();
    silent.mockRestore();
    expect(console.error).toBe(original); // unwrapped on close
  });

  it('the tail survives a full page load of the same session: written once on pagehide, scrubbed, bounded', async () => {
    const first = start();
    track('page.ready'); // a real page has a session from its first lifecycle event
    setFlags({ checkout_v2: 'on' });
    mark('auth.signed_in');
    for (let i = 0; i < 80; i++) breadcrumb(`step.${i}`, { email: 'ali@example.com', i });
    await first.events(); // session.start
    expect(window.sessionStorage.getItem(RECORDER_TAIL_KEY)).toBeNull(); // nothing while the page lives
    window.dispatchEvent(new Event('pagehide'));
    const raw = window.sessionStorage.getItem(RECORDER_TAIL_KEY)!;
    expect(raw).not.toContain('ali@example.com');
    expect(raw.length).toBeLessThanOrEqual(RECORDER_TAIL_MAX_BYTES + 200);
    const stored = JSON.parse(raw);
    expect(stored.entries).toHaveLength(RECORDER_TAIL_MAX_ENTRIES);
    expect(stored.entries.at(-1).name).toBe('step.79');
    expect(stored.session).toBe(first.client.getSessionId());
    close(); // the document is gone

    // the next document of the same tab: same sessionStorage, same session
    const second = start();
    expect(window.sessionStorage.getItem(RECORDER_TAIL_KEY)).toBeNull(); // consumed
    expect(second.client.getRecorder().classes.breadcrumb.count).toBe(50);
    expect((await second.client.getHealth()).capabilities.recorder_restored).toBe(50);
    breadcrumb('after.reload');
    captureException(new Error('boom'));
    const all = await second.events();
    expect(second.client.getSessionId()).toBe(stored.session);
    const sent = names(all);
    expect(sent.slice(0, 2)).toEqual(['step.30', 'step.31']);
    expect(sent.slice(-3)).toEqual(['step.79', 'after.reload', 'error']);
    expect(all.at(-1)!.recorder!.classes.breadcrumb).toMatchObject({ count: 51 });
    // the restored entries keep their own ids and times: a retry would be a duplicate, not a second event
    expect(all[0]!.event_id).toBe(stored.entries[0].event_id);
  });

  it('a tail of another session, an expired one, or garbage is dropped', async () => {
    const first = start();
    track('page.ready');
    breadcrumb('old');
    await first.events();
    window.dispatchEvent(new Event('pagehide'));
    close();
    const tail = JSON.parse(window.sessionStorage.getItem(RECORDER_TAIL_KEY)!);
    const session = JSON.parse(window.sessionStorage.getItem('argus.session.v1')!);

    // another session
    window.sessionStorage.setItem(RECORDER_TAIL_KEY, JSON.stringify({ ...tail, session: '00000000-0000-7000-8000-000000000000' }));
    expect(start().client.getRecorder().entries).toBe(0);
    expect(window.sessionStorage.getItem(RECORDER_TAIL_KEY)).toBeNull();
    close();
    // the session timed out
    window.sessionStorage.setItem(RECORDER_TAIL_KEY, JSON.stringify(tail));
    window.sessionStorage.setItem('argus.session.v1', JSON.stringify({ ...session, lastActivityAt: Date.now() - 31 * 60 * 1000 }));
    expect(start().client.getRecorder().entries).toBe(0);
    close();
    // garbage
    window.sessionStorage.setItem('argus.session.v1', JSON.stringify({ ...session, lastActivityAt: Date.now() }));
    for (const bad of ['not json', '[]', '{"session":5}', JSON.stringify({ session: session.id, entries: [{ nope: true }, null, { event_id: 'x', kind: 'domain', occurred_at: 't' }] })]) {
      window.sessionStorage.setItem(RECORDER_TAIL_KEY, bad);
      expect(start().client.getRecorder().entries).toBe(0);
      close();
    }
    // switched off: nothing is written
    const off = start({ recorderTail: false });
    track('page.ready');
    breadcrumb('x');
    await off.events();
    window.dispatchEvent(new Event('pagehide'));
    expect(window.sessionStorage.getItem(RECORDER_TAIL_KEY)).toBeNull();
  });

  it('a page restored from the back/forward cache still has its recorder: the stored copy is dropped', async () => {
    const { events } = start();
    track('page.ready');
    breadcrumb('a');
    await events();
    window.dispatchEvent(new Event('pagehide'));
    expect(window.sessionStorage.getItem(RECORDER_TAIL_KEY)).not.toBeNull();
    const show = new Event('pageshow');
    Object.defineProperty(show, 'persisted', { value: true });
    window.dispatchEvent(show);
    expect(window.sessionStorage.getItem(RECORDER_TAIL_KEY)).toBeNull();
  });

  it('blocked storage costs nothing but the tail', async () => {
    const { client, events } = start();
    breadcrumb('a');
    await events();
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new DOMException('quota', 'QuotaExceededError');
    });
    expect(saveRecorderTail(client)).toEqual({ entries: 0, bytes: 0 });
    expect(() => window.dispatchEvent(new Event('pagehide'))).not.toThrow();
  });

  it('cost of the pagehide write for a full recorder (printed; bounded by the tail limits)', async () => {
    const { client, events } = start();
    track('page.ready');
    for (let i = 0; i < 100; i++) breadcrumb('checkout.step', { route: '/checkout/payment', method: 'POST', status_code: 502, note: 'user tapped pay while offline', i });
    await events();
    const t0 = performance.now();
    const saved = saveRecorderTail(client);
    const first = performance.now() - t0;
    const t1 = performance.now();
    saveRecorderTail(client); // entries are already scrubbed: what a second hide costs
    const again = performance.now() - t1;
    console.info(`[recorder tail under happy-dom] ${saved.entries} entries, ${saved.bytes} bytes: ${first.toFixed(2)} ms (first, includes scrubbing the 50 entries written), ${again.toFixed(2)} ms (again)`);
    expect(saved.entries).toBe(RECORDER_TAIL_MAX_ENTRIES);
    expect(saved.bytes).toBeLessThanOrEqual(RECORDER_TAIL_MAX_BYTES);
    expect(first).toBeLessThan(250);
  });
});

import { describe, expect, it, vi } from 'vitest';
import { ArgusClient, FallbackSpool, MemorySpool, type ArgusOptions, type Lifecycle, type SessionStore, type Spool, type Timers } from '../src/index';
import { FakeTransport, networkError } from './helpers';

/**
 * The core's share of "a disabled SDK, or one whose consent is withheld, is inert": no spool
 * operation (a durable spool is opened by its first one), no session storage, no lifecycle hook,
 * no timer; and nothing recorded while consent is withheld travels later.
 */
function adapters() {
  const opened: string[] = [];
  const inner = new MemorySpool();
  const discarded: string[] = [];
  // As the browser's: the database is deleted (`discard`) without being opened when it never was.
  const spool = new FallbackSpool(
    () => {
      opened.push('open');
      return inner;
    },
    { discard: async () => void discarded.push('discard') },
  );
  const timers = { set: 0, cleared: 0, live: new Set<unknown>() };
  const t: Timers = {
    setTimeout: (fn, ms) => {
      timers.set++;
      const h = setTimeout(() => {
        timers.live.delete(h);
        fn();
      }, ms);
      timers.live.add(h);
      return h;
    },
    clearTimeout: (h) => {
      timers.cleared++;
      timers.live.delete(h);
      clearTimeout(h as ReturnType<typeof setTimeout>);
    },
  };
  const subs = { background: 0, foreground: 0, online: 0 };
  const sub = (k: keyof typeof subs) => () => {
    subs[k]++;
    return () => void subs[k]--;
  };
  const lifecycle: Lifecycle = { onBackground: sub('background'), onForeground: sub('foreground'), onOnline: sub('online') };
  const store: string[] = [];
  const sessionStore: SessionStore = {
    load: () => (store.push('load'), null),
    save: () => void store.push('save'),
  };
  return { opened, discarded, inner, spool, timers, t, subs, lifecycle, store, sessionStore };
}

describe('core: disabled and consent withheld', () => {
  for (const [name, over] of [
    ['no DSN', { transport: undefined }],
    ['enabled: false', { enabled: false }],
    ['consent withheld', { consent: 'withheld' as const }],
  ] as const) {
    it(`${name}: the spool is never opened, no session storage, no lifecycle hook, no timer`, async () => {
      const a = adapters();
      const options: ArgusOptions = { transport: new FakeTransport(), spool: a.spool, timers: a.t, lifecycle: a.lifecycle, sessionStore: a.sessionStore, healthIntervalMs: 1000 };
      const client = new ArgusClient({ ...options, ...over });
      client.captureException(new Error('x'));
      client.track('t');
      client.breadcrumb('b');
      client.setFlags({ f: 'on' });
      await client.flush();
      await client.getHealth();
      await client.settled();
      expect(a.opened).toEqual([]);
      // Withheld: the queue a previous run may have left is removed without opening it.
      expect(a.discarded).toEqual(name === 'consent withheld' ? ['discard'] : []);
      expect(a.store).toEqual([]);
      expect(a.subs).toEqual({ background: 0, foreground: 0, online: 0 });
      expect(a.timers.live.size).toBe(0);
      client.close();
    });
  }

  it('withheld at init: what an earlier run left in the queue is removed, not sent', async () => {
    const a = adapters();
    const transport = new FakeTransport();
    transport.fallback = networkError;
    const first = new ArgusClient({ transport, spool: a.inner, healthIntervalMs: 0 });
    first.captureException(new Error('queued while offline'));
    await first.flush();
    first.close();
    expect((await a.inner.size()).count).toBeGreaterThan(0);
    const sent = new FakeTransport();
    const client = new ArgusClient({ transport: sent, spool: a.inner, healthIntervalMs: 0, consent: 'withheld' });
    await client.flush();
    await new Promise((r) => setTimeout(r, 10));
    expect(sent.requests).toEqual([]);
    expect((await a.inner.size()).count).toBe(0);
    client.close();
  });

  it('a breadcrumb recorded while consent was withheld does not travel with an error after it is granted', async () => {
    const transport = new FakeTransport();
    const client = new ArgusClient({ transport, healthIntervalMs: 0, consent: 'withheld', sessions: false });
    client.breadcrumb('while withheld');
    client.setConsent('granted');
    client.breadcrumb('after grant');
    client.captureException(new Error('boom'));
    await client.flush();
    const names = transport.events.map((e) => e.name);
    expect(names).toContain('after grant');
    expect(names).not.toContain('while withheld');
    client.close();
  });

  it('withdrawn: lifecycle hooks and timers go, the recorder is emptied, the queue is cleared through the spool; granted again they come back', async () => {
    const a = adapters();
    const clear = vi.spyOn(a.spool, 'clear');
    const transport = new FakeTransport();
    transport.fallback = networkError;
    const client = new ArgusClient({ transport, spool: a.spool, timers: a.t, lifecycle: a.lifecycle, healthIntervalMs: 1000, sessions: false });
    expect(a.subs).toEqual({ background: 1, foreground: 1, online: 1 });
    client.breadcrumb('granted');
    client.captureException(new Error('queued'));
    await client.flush();
    expect(a.timers.live.size).toBeGreaterThan(0);
    client.setConsent('withheld');
    await client.settled();
    expect(a.subs).toEqual({ background: 0, foreground: 0, online: 0 });
    expect(a.timers.live.size).toBe(0);
    expect(client.getRecorder().entries).toBe(0);
    expect(clear).toHaveBeenCalled();
    client.setConsent('granted');
    expect(a.subs).toEqual({ background: 1, foreground: 1, online: 1 });
    client.close();
    expect(a.subs).toEqual({ background: 0, foreground: 0, online: 0 });
    expect(a.timers.live.size).toBe(0);
  });

  it('withdrawn while a spool write is in flight: the write does not arm a delivery timer, and the queue is cleared after it', async () => {
    const a = adapters();
    let release: () => void = () => {};
    const put = a.inner.put.bind(a.inner);
    vi.spyOn(a.inner, 'put').mockImplementation(async (r) => {
      await new Promise<void>((resolve) => (release = resolve));
      return put(r);
    });
    const client = new ArgusClient({ transport: new FakeTransport(), spool: a.spool, timers: a.t, healthIntervalMs: 0, sessions: false });
    client.captureException(new Error('in flight'));
    await new Promise((r) => setTimeout(r, 5));
    client.setConsent('withheld');
    release();
    await client.settled();
    await new Promise((r) => setTimeout(r, 10));
    expect(a.timers.live.size).toBe(0);
    expect((await a.inner.size()).count).toBe(0);
    client.close();
  });

  it('FallbackSpool: a lazy primary is opened by the first operation; clear() of one never opened uses discard instead', async () => {
    const opened: string[] = [];
    const discard = vi.fn(async () => undefined);
    const lazy = new FallbackSpool(() => (opened.push('open'), new MemorySpool()), { discard });
    expect(lazy.kind).toBe('none');
    expect(await lazy.clear()).toBe(0);
    expect(opened).toEqual([]);
    expect(discard).toHaveBeenCalledTimes(1);
    await lazy.size();
    expect(opened).toEqual(['open']);
    expect(lazy.kind).toBe('memory');
    // Opened: cleared, closed and discarded; the next operation opens it again.
    expect(await lazy.clear()).toBe(0);
    expect(discard).toHaveBeenCalledTimes(2);
    await lazy.size();
    expect(opened).toEqual(['open', 'open']);
    const eager: Spool = new FallbackSpool(new MemorySpool());
    expect(await eager.clear!()).toBe(0);
  });
});

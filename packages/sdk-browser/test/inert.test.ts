import 'fake-indexeddb/auto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { breadcrumb, captureException, close, flush, getClient, getHealth, init, setConsent } from '../src/index';
import { initClient } from '../src/next';
import { IndexedDbSpool } from '../src/idb-spool';

// Captured before any spy: the tests' own waiting is not a timer of the SDK.
const realSetTimeout = globalThis.setTimeout;
const tick = (ms = 0) => new Promise((r) => realSetTimeout(r, ms));
/** Waits (real time, bounded) until the spool databases are `n`: IndexedDB work is asynchronous and the machine may be loaded. */
async function databasesAre(n: number): Promise<string[]> {
  let names = await databases();
  for (let i = 0; i < 200 && names.length !== n; i++) {
    await tick(10);
    names = await databases();
  }
  return names;
}

/**
 * A disabled SDK (no DSN, `enabled: false`) and one whose consent is withheld must be inert: no
 * storage opened, created or written, no listener, no timer, no patched global, no observer, no
 * request. Each probe below watches one of those through the globals themselves.
 */
const DSN = 'https://argus_pk_test@ingest.argus.test';
const SESSION_KEY = 'argus.session.v1';
const TAIL_KEY = 'argus.recorder.v1';

interface Listener {
  target: EventTarget;
  type: string;
  fn: unknown;
  capture: boolean;
}

function probe() {
  const listeners: Listener[] = [];
  const capture = (o: unknown): boolean => (typeof o === 'boolean' ? o : !!(o as { capture?: boolean } | undefined)?.capture);
  // On the two global targets themselves: per-request XHR listeners are not global.
  for (const target of [window, document] as EventTarget[]) {
    const add = target.addEventListener;
    const remove = target.removeEventListener;
    vi.spyOn(target, 'addEventListener').mockImplementation(function (this: EventTarget, type, fn, o) {
      listeners.push({ target, type, fn, capture: capture(o) });
      return add.call(this, type, fn, o);
    });
    vi.spyOn(target, 'removeEventListener').mockImplementation(function (this: EventTarget, type, fn, o) {
      const i = listeners.findIndex((l) => l.target === target && l.type === type && l.fn === fn && l.capture === capture(o));
      if (i !== -1) listeners.splice(i, 1);
      return remove.call(this, type, fn, o);
    });
  }
  const storage = {
    get: vi.spyOn(Storage.prototype, 'getItem'),
    set: vi.spyOn(Storage.prototype, 'setItem'),
    remove: vi.spyOn(Storage.prototype, 'removeItem'),
  };
  const idb = { open: vi.spyOn(indexedDB, 'open'), deleteDatabase: vi.spyOn(indexedDB, 'deleteDatabase') };
  const cookie = vi.fn();
  let desc: PropertyDescriptor | undefined;
  for (let o: object | null = document; o && !desc; o = Object.getPrototypeOf(o)) desc = Object.getOwnPropertyDescriptor(o, 'cookie');
  if (desc?.set) {
    Object.defineProperty(document, 'cookie', {
      configurable: true,
      get: () => desc.get!.call(document),
      set: (v: string) => {
        cookie(v);
        desc.set!.call(document, v);
      },
    });
  }
  const timers = { timeout: vi.spyOn(globalThis, 'setTimeout'), interval: vi.spyOn(globalThis, 'setInterval') };
  const observers: string[] = [];
  const realPO = (globalThis as { PerformanceObserver?: unknown }).PerformanceObserver;
  class SpyPO {
    static supportedEntryTypes = ['largest-contentful-paint', 'layout-shift', 'event', 'paint', 'navigation'];
    constructor() {
      observers.push('PerformanceObserver');
    }
    observe() {}
    disconnect() {}
    takeRecords() {
      return [];
    }
  }
  (globalThis as { PerformanceObserver?: unknown }).PerformanceObserver = SpyPO;
  const realMO = globalThis.MutationObserver;
  globalThis.MutationObserver = class extends realMO {
    constructor(cb: MutationCallback) {
      super(cb);
      observers.push('MutationObserver');
    }
  };
  const fetchSpy = vi.fn(async () => new Response('{}'));
  window.fetch = fetchSpy as unknown as typeof fetch;
  const beacon = vi.fn(() => true);
  Object.defineProperty(navigator, 'sendBeacon', { configurable: true, value: beacon });
  const globals = () => ({
    fetch: window.fetch,
    xhrOpen: XMLHttpRequest.prototype.open,
    xhrSend: XMLHttpRequest.prototype.send,
    pushState: history.pushState,
    replaceState: history.replaceState,
    consoleError: console.error,
    consoleWarn: console.warn,
    onerror: window.onerror,
    onunhandledrejection: window.onunhandledrejection,
  });
  const before = globals();
  const restore = () => {
    (globalThis as { PerformanceObserver?: unknown }).PerformanceObserver = realPO;
    globalThis.MutationObserver = realMO;
    delete (document as { cookie?: unknown }).cookie;
  };
  const sdkTimers = () =>
    [...timers.timeout.mock.calls, ...timers.interval.mock.calls].filter(
      // fake-indexeddb schedules its own work with setTimeout(fn, 0) / setImmediate: not the SDK's.
      (c) => typeof c[1] === 'number' && c[1] > 0,
    ).length;
  /** Everything the SDK did to the page so far, empty when it did nothing. */
  const touched = () => {
    const out: string[] = [];
    if (idb.open.mock.calls.length) out.push(`indexedDB.open(${idb.open.mock.calls.map((c) => c[0]).join(', ')})`);
    if (storage.get.mock.calls.length) out.push(`storage.getItem(${storage.get.mock.calls.map((c) => c[0]).join(', ')})`);
    if (storage.set.mock.calls.length) out.push(`storage.setItem(${storage.set.mock.calls.map((c) => c[0]).join(', ')})`);
    if (cookie.mock.calls.length) out.push('document.cookie set');
    for (const l of listeners) out.push(`listener ${l.target === window ? 'window' : 'document'}.${l.type}`);
    const now = globals();
    for (const k of Object.keys(before) as (keyof typeof before)[]) if (now[k] !== before[k]) out.push(`patched ${k}`);
    if (observers.length) out.push(...observers);
    if (sdkTimers()) out.push(`${sdkTimers()} timer(s)`);
    if (fetchSpy.mock.calls.length) out.push(`fetch ${fetchSpy.mock.calls.length}x`);
    if (beacon.mock.calls.length) out.push(`sendBeacon ${beacon.mock.calls.length}x`);
    return out;
  };
  const reset = () => {
    for (const s of [storage.get, storage.set, storage.remove, idb.open, idb.deleteDatabase, timers.timeout, timers.interval]) s.mockClear();
    cookie.mockClear();
    fetchSpy.mockClear();
    beacon.mockClear();
    observers.length = 0;
  };
  return { touched, listeners, storage, idb, fetchSpy, restore, reset, globals, before };
}

async function databases(): Promise<string[]> {
  return (await indexedDB.databases()).map((d) => d.name!).filter((n) => n.startsWith('argus-'));
}

let p: ReturnType<typeof probe> | undefined;
const realFetch = window.fetch;
beforeEach(async () => {
  sessionStorage.clear();
  localStorage.clear();
  for (const n of await databases()) await new Promise((r) => (indexedDB.deleteDatabase(n).onsuccess = r));
});
afterEach(() => {
  close();
  p?.restore();
  p = undefined;
  vi.restoreAllMocks();
  window.fetch = realFetch;
});

describe('a disabled SDK is inert', () => {
  for (const [name, options] of [
    ['no DSN', {}],
    ['enabled: false', { dsn: DSN, enabled: false }],
    ['a DSN that does not parse', { dsn: 'not a dsn' }],
  ] as const) {
    it(`${name}: no storage, listener, timer, patch, observer or request`, async () => {
      p = probe();
      const client = init(options);
      expect(client.enabled).toBe(false);
      // The public API keeps working and stays inert.
      captureException(new Error('x'));
      breadcrumb('b');
      await flush();
      await getHealth();
      await tick(20);
      expect(p.touched()).toEqual([]);
      expect(await databasesAre(0)).toEqual([]);
    });
  }

  it('an empty spool database an older SDK left behind is deleted; one with events is kept', async () => {
    // What the SDK before this fix created on every page without a DSN.
    await (await IndexedDbSpool.open('argus-spool-default')).close();
    expect(await databases()).toEqual(['argus-spool-default']);
    init({});
    await tick(30);
    expect(await databasesAre(0)).toEqual([]);
    // With an event in it, it stays: a page with `enabled: false` must not lose another's queue.
    const kept = await IndexedDbSpool.open('argus-spool-default');
    await kept.put([{ id: 'e', kind: 'error', priority: 3, bytes: 2, createdAt: 0, expiresAt: Date.now() + 1e6, event: { event_id: 'e' } as never }]);
    await kept.close();
    init({ enabled: false });
    await tick(30);
    expect(await databases()).toEqual(['argus-spool-default']);
  });

  it('Next initClient while the document is loading: one DOMContentLoaded retry, nothing else', async () => {
    p = probe();
    Object.defineProperty(document, 'readyState', { configurable: true, get: () => 'loading' });
    try {
      const client = initClient();
      expect(client.enabled).toBe(false);
      expect(p.listeners.map((l) => l.type)).toEqual(['DOMContentLoaded']);
      document.dispatchEvent(new Event('DOMContentLoaded'));
      await tick(20);
      // `{ once: true }`: gone after it ran; still no DSN, so nothing was started.
      expect(getClient()?.enabled).toBe(false);
      const left = p.touched().filter((t) => t !== 'listener document.DOMContentLoaded');
      expect(left).toEqual([]);
    } finally {
      delete (document as { readyState?: unknown }).readyState;
    }
  });
});

describe('consent withheld', () => {
  it('at init: nothing is installed and nothing is stored; an existing queue and session are removed', async () => {
    sessionStorage.setItem(SESSION_KEY, JSON.stringify({ id: 's', startedAt: Date.now(), lastActivityAt: Date.now() }));
    sessionStorage.setItem(TAIL_KEY, '{"session":"s","saved_at":0,"entries":[]}');
    // A queue from an earlier page view with consent granted (offline: it stays queued).
    window.fetch = (async () => {
      throw new TypeError('Failed to fetch');
    }) as unknown as typeof fetch;
    const first = init({ dsn: DSN, healthIntervalMs: 0 });
    captureException(new Error('queued earlier'));
    await flush();
    const spool = (await databases())[0];
    expect(spool).toMatch(/^argus-spool-/);
    close();
    sessionStorage.setItem(SESSION_KEY, JSON.stringify({ id: 's', startedAt: Date.now(), lastActivityAt: Date.now() }));
    sessionStorage.setItem(TAIL_KEY, '{"session":"s","saved_at":0,"entries":[]}');
    expect(first.enabled).toBe(true);

    p = probe();
    const client = init({ dsn: DSN, consent: 'withheld' });
    expect(client.enabled).toBe(true);
    captureException(new Error('while withheld'));
    breadcrumb('while withheld');
    window.dispatchEvent(new Event('pagehide'));
    await flush();
    const health = (await getHealth())!;
    await tick(30);
    expect(p.touched()).toEqual([]);
    expect(p.idb.deleteDatabase).toHaveBeenCalledWith(spool);
    expect(await databasesAre(0)).toEqual([]);
    expect(sessionStorage.getItem(SESSION_KEY)).toBeNull();
    expect(sessionStorage.getItem(TAIL_KEY)).toBeNull();
    expect(health.capabilities.consent).toBe('withheld');
    expect(health.dropped.consent).toBeGreaterThanOrEqual(1);
  });

  it('withdrawn after it was granted: every listener, patch and timer goes, the queue database is deleted; granted again, it all comes back', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
    try {
      p = probe();
      const client = init({ dsn: DSN, healthIntervalMs: 60_000, recorder: { console: true } });
      expect(client.active).toBe(true);
      captureException(new Error('granted'));
      await vi.advanceTimersByTimeAsync(10);
      await tick(30);
      expect(p.listeners.length).toBeGreaterThan(5);
      expect(p.globals().fetch).not.toBe(p.before.fetch);
      expect(vi.getTimerCount()).toBeGreaterThan(0);
      expect((await databasesAre(1)).length).toBe(1);

      setConsent('withheld');
      await vi.advanceTimersByTimeAsync(10);
      await tick(30);
      expect(p.listeners.map((l) => l.type)).toEqual([]);
      expect(p.globals()).toEqual(p.before);
      expect(vi.getTimerCount()).toBe(0);
      expect(await databasesAre(0)).toEqual([]);
      expect(sessionStorage.getItem(SESSION_KEY)).toBeNull();

      // Withheld: what is recorded now must not travel with a later error.
      breadcrumb('while withheld');
      p.reset();
      setConsent('granted');
      expect(p.globals().fetch).not.toBe(p.before.fetch);
      expect(p.listeners.length).toBeGreaterThan(5);
      captureException(new Error('granted again'));
      await vi.advanceTimersByTimeAsync(10);
      await tick(30);
      await flush();
      const sent = p.fetchSpy.mock.calls.map((c) => String((c as unknown[])[1] && ((c as unknown[])[1] as RequestInit).body));
      expect(sent.join('')).not.toContain('while withheld');
      expect((await databasesAre(1)).length).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('close(): every listener, patch and timer goes', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] });
    try {
      p = probe();
      init({ dsn: DSN, healthIntervalMs: 60_000, recorder: { console: true } });
      await vi.advanceTimersByTimeAsync(10);
      await tick(30);
      expect(p.listeners.length).toBeGreaterThan(5);
      close();
      expect(p.listeners).toEqual([]);
      expect(p.globals()).toEqual(p.before);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });
});

import { ArgusClient } from '@getargus/core';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { MmkvLike } from '../src/mmkv-spool';
import { breadcrumb, captureException, close, flush, getHealth, init, ready, setConsent, type ErrorUtilsLike, type GlobalErrorHandler, type ReactNativeOptions } from '../src/index';
import { FakeNative, FakeTransport, crashReport, fakeNetworkHost } from './util';

/**
 * A disabled SDK (no DSN, `enabled: false`) and one whose consent is withheld must be inert: no
 * SQLite / MMKV store opened or written, no native call but the consent decision, no AppState
 * listener, no global handler, no patched network or console, no timer, no request.
 */
const realSetTimeout = globalThis.setTimeout;
const tick = (ms = 0) => new Promise((r) => realSetTimeout(r, ms));

/** The native module as `@getargus/expo` with the Rust core: asking for its queue starts native capture. */
class QueueNative extends FakeNative {
  consent: boolean[] = [];
  isNativeQueueEnabled() {
    this.calls.push('isNativeQueueEnabled');
    return false;
  }
  async setConsent(granted: boolean) {
    this.calls.push('setConsent');
    this.consent.push(granted);
    return { consent: granted ? 'granted' : 'withheld', durable: true } as const;
  }
}

function probe() {
  const native = new QueueNative([crashReport('7b0c1c1e-6f0a-5c1e-9a55-0d5a3c1f2a20')]);
  const appStateListeners: unknown[] = [];
  const appState = {
    currentState: 'active',
    addEventListener: vi.fn((_type: string, l: unknown) => {
      appStateListeners.push(l);
      return { remove: () => void appStateListeners.splice(appStateListeners.indexOf(l), 1) };
    }),
  };
  let handler: GlobalErrorHandler = () => {};
  const original = handler;
  const errorUtils: ErrorUtilsLike = { getGlobalHandler: () => handler, setGlobalHandler: vi.fn((h: GlobalErrorHandler) => void (handler = h)) };
  const hermes = { enablePromiseRejectionTracker: vi.fn(), hasPromise: () => true };
  const net = fakeNetworkHost();
  const host = net.host as { fetch?: unknown; XMLHttpRequest?: { prototype: { open: unknown; send: unknown } } };
  const network = () => ({ fetch: host.fetch, open: host.XMLHttpRequest?.prototype.open, send: host.XMLHttpRequest?.prototype.send });
  const before = network();
  const consoleBefore = { error: console.error, warn: console.warn };
  const sqlite = { openDatabaseAsync: vi.fn(async () => ({}) as never), deleteDatabaseAsync: vi.fn(async () => undefined) };
  const map = new Map<string, string>();
  const mmkvCalls: string[] = [];
  const mmkv: MmkvLike = {
    set: (k, v) => void (mmkvCalls.push(`set ${k}`), map.set(k, v)),
    getString: (k) => (mmkvCalls.push(`getString ${k}`), map.get(k)),
    getAllKeys: () => (mmkvCalls.push('getAllKeys'), [...map.keys()]),
    delete: (k) => void (mmkvCalls.push(`delete ${k}`), map.delete(k)),
  };
  const timers = vi.spyOn(globalThis, 'setTimeout');
  const transport = new FakeTransport();
  const options = (over: Partial<ReactNativeOptions>): ReactNativeOptions => ({
    native,
    transport,
    endpoint: 'https://ingest.argus.test',
    healthIntervalMs: 60_000,
    recorder: { console: true },
    mobileVitals: true,
    runtime: { errorUtils, hermesInternal: hermes, appState, networkHost: net.host },
    collect: { lifecycle: true },
    ...over,
  });
  const touched = (): string[] => {
    const out: string[] = [];
    if (native.calls.length) out.push(`native ${native.calls.join(',')}`);
    if (appStateListeners.length) out.push(`${appStateListeners.length} AppState listener(s)`);
    if (handler !== original) out.push('ErrorUtils handler replaced');
    // Hermes has no way to disable its tracker: once registered, its callbacks must be no-ops.
    const tracker = hermes.enablePromiseRejectionTracker.mock.calls.at(-1)?.[0] as { onUnhandled(id: number, e: unknown): void } | undefined;
    if (tracker) {
      const capture = vi.spyOn(ArgusClient.prototype, 'captureException');
      tracker.onUnhandled(1, new Error('probe'));
      if (capture.mock.calls.length) out.push('rejection tracker live');
      capture.mockRestore();
    }
    const now = network();
    for (const k of Object.keys(before) as (keyof typeof before)[]) if (now[k] !== before[k]) out.push(`patched ${k}`);
    if (console.error !== consoleBefore.error || console.warn !== consoleBefore.warn) out.push('console patched');
    if (sqlite.openDatabaseAsync.mock.calls.length) out.push(`sqlite open ${sqlite.openDatabaseAsync.mock.calls.map((c) => (c as unknown[])[0]).join(',')}`);
    const writes = mmkvCalls.filter((c) => !c.startsWith('delete'));
    if (writes.length) out.push(`mmkv ${writes.join(',')}`);
    const t = timers.mock.calls.filter((c) => typeof c[1] === 'number' && c[1] > 0).length;
    if (t) out.push(`${t} timer(s)`);
    if (transport.requests.length) out.push(`${transport.requests.length} request(s)`);
    return out;
  };
  return { native, appStateListeners, errorUtils, sqlite, mmkv, mmkvCalls, map, transport, options, touched, network, before, timers };
}

afterEach(() => {
  close();
  vi.restoreAllMocks();
});

describe('a disabled React Native SDK is inert', () => {
  for (const [name, over] of [
    ['no DSN', { transport: undefined, endpoint: undefined }],
    ['enabled: false', { enabled: false }],
  ] as const) {
    for (const store of ['sqlite', 'mmkv'] as const) {
      it(`${name} (${store}): no store, native call, listener, handler, patch, timer or request`, async () => {
        const p = probe();
        const client = init(p.options({ ...over, ...(store === 'sqlite' ? { sqlite: p.sqlite } : { mmkv: p.mmkv }) }));
        expect(client.enabled).toBe(false);
        captureException(new Error('x'));
        breadcrumb('b');
        await flush();
        await getHealth();
        await ready();
        await tick(20);
        expect(p.touched()).toEqual([]);
      });
    }
  }
});

describe('React Native with consent withheld', () => {
  it('at init: only the consent decision reaches native code; the SDK-owned queue file is deleted without being opened', async () => {
    const p = probe();
    const client = init(p.options({ consent: 'withheld', sqlite: p.sqlite }));
    expect(client.enabled).toBe(true);
    captureException(new Error('while withheld'));
    breadcrumb('while withheld');
    await flush();
    await ready();
    await tick(20);
    expect(p.touched()).toEqual(['native setConsent']);
    expect(p.native.consent).toEqual([false]);
    expect(p.sqlite.deleteDatabaseAsync).toHaveBeenCalledWith('argus-spool.db');
    expect((await getHealth())!.capabilities.consent).toBe('withheld');
  });

  it('at init with MMKV: leftover queue records are removed, nothing is written', async () => {
    const p = probe();
    p.map.set('argus.spool.v1/e1', JSON.stringify({ id: 'e1', kind: 'error', priority: 3, bytes: 2, createdAt: 0, expiresAt: Date.now() + 1e6, event: { event_id: 'e1' } }));
    init(p.options({ consent: 'withheld', mmkv: p.mmkv }));
    await flush();
    await ready();
    await tick(20);
    // Read to find the records, deleted; never written.
    expect(p.touched().filter((t) => !t.startsWith('mmkv getAllKeys') && !t.startsWith('mmkv getString'))).toEqual(['native setConsent']);
    expect(p.mmkvCalls.filter((c) => c.startsWith('set'))).toEqual([]);
    expect([...p.map.keys()]).toEqual([]);
    expect(p.transport.events).toEqual([]);
  });

  it('withdrawn after it was granted: hooks, AppState listener, patches, bridge and timers go; granted again, they come back', async () => {
    const p = probe();
    const client = init(p.options({ consent: 'granted', persist: false }));
    await ready();
    expect(client.active).toBe(true);
    expect(p.touched()).toEqual(expect.arrayContaining(['ErrorUtils handler replaced', 'patched fetch', 'console patched']));
    expect(p.appStateListeners.length).toBeGreaterThan(0);

    expect(await setConsent('withheld')).toBe(true);
    await tick(10);
    const calls = p.native.calls.length;
    p.timers.mockClear();
    const left = p.touched().filter((t) => !t.startsWith('native') && !t.includes('request'));
    expect(left).toEqual([]);
    // No bridge any more: identify and breadcrumbs reach native code no longer.
    breadcrumb('while withheld');
    await tick(10);
    expect(p.native.calls.slice(calls)).toEqual([]);

    expect(await setConsent('granted')).toBe(true);
    expect(p.network().fetch).not.toBe(p.before.fetch);
    expect(p.appStateListeners.length).toBeGreaterThan(0);
    await ready();
    const after = p.native.calls.slice(calls);
    expect(after.indexOf('setConsent')).toBeGreaterThan(-1);
    expect(after.indexOf('setConsent')).toBeLessThan(after.indexOf('drainReports'));
    expect(p.native.consent).toEqual([true, false, true]);
    captureException(new Error('granted again'));
    await flush();
    const names = p.transport.events.map((e) => e.name);
    expect(names).not.toContain('while withheld');
  });

  it('close(): hooks, AppState listener and patches go', async () => {
    const p = probe();
    init(p.options({ persist: false }));
    await ready();
    expect(p.appStateListeners.length).toBeGreaterThan(0);
    close();
    expect(p.touched().filter((t) => !t.startsWith('native') && !t.includes('request') && !t.includes('timer'))).toEqual([]);
  });
});

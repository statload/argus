import { afterEach, describe, expect, it, vi } from 'vitest';
import { getClient } from '@getargus/core';
import { SDK_VERSION, close, createNavigationTracker, focusedRoute, getHealth, init, trackRoute, type AppStateLike } from '../src/index';
import { nodeSqliteDriver, start, tick } from './util';

function fakeAppState(initial = 'active') {
  const listeners = new Set<(s: string) => void>();
  let removed = 0;
  const appState: AppStateLike = {
    currentState: initial,
    addEventListener: (_type, l) => {
      listeners.add(l);
      return { remove: () => (listeners.delete(l), void removed++) };
    },
  };
  return { appState, change: (s: string) => listeners.forEach((l) => l(s)), removed: () => removed, count: () => listeners.size };
}

afterEach(() => close());

describe('init', () => {
  it('never throws and returns a disabled client on misconfiguration', () => {
    const client = init({ dsn: 'not a dsn', native: null, persist: false, runtime: { errorUtils: null, hermesInternal: null, appState: null, networkHost: {} } });
    expect(client.enabled).toBe(false);
    expect(() => client.track('x')).not.toThrow();
  });

  it('uses the SQLite spool by default and reports a memory fallback when no driver exists', async () => {
    const durable = start({ persist: true, sqlite: nodeSqliteDriver() });
    durable.client.track('x');
    let health = (await getHealth())!;
    expect(health.storage).toBe('sqlite');
    expect(health.capabilities.durable_spool).toBe(true);
    close();
    const broken = start({ persist: true, sqlite: Promise.reject(new Error('cannot open')) as never });
    broken.client.track('y');
    expect((await broken.events()).some((e) => e.name === 'y')).toBe(true); // still delivered, from memory
    health = (await getHealth())!;
    expect(health.storage).toBe('memory_fallback');
    expect(health.capabilities.durable_spool).toBe(false);
  });

  it('queue entries found unreadable are reported as dropped spool_corrupt (also those found while opening)', async () => {
    const map = new Map<string, string>([['argus.spool.v1/garbage', 'x']]);
    const mmkv = { set: (k: string, v: string) => void map.set(k, v), getString: (k: string) => map.get(k), getAllKeys: () => [...map.keys()], delete: (k: string) => map.delete(k) };
    const { client } = start({ persist: true, mmkv });
    client.track('x');
    await client.flush();
    expect((await getHealth())!.dropped.spool_corrupt).toBe(1);
  });

  it('accepts an opened expo-sqlite database', async () => {
    const d = nodeSqliteDriver();
    const { client } = start({ persist: true, sqlite: { runAsync: (sql, p) => d.exec(sql, p), getAllAsync: (sql, p) => d.query(sql, p) } });
    client.track('x');
    expect((await getHealth())!.storage).toBe('sqlite');
  });

  it('identifies itself as the RN SDK and exposes the client process-wide', async () => {
    const { client, transport, events } = start();
    client.track('x');
    await events();
    expect(transport.batches[0]!.sdk).toEqual({ name: 'argus-rn', version: SDK_VERSION });
    expect(getClient()).toBe(client);
  });
});

describe('lifecycle', () => {
  it('cold start, background (flushed with the event in it) and foreground; inactive is ignored', async () => {
    const a = fakeAppState();
    const { client, transport, events } = start({ runtime: { appState: a.appState }, collect: { lifecycle: true } });
    const names = async () => (await events()).filter((e) => e.kind === 'lifecycle').map((e) => e.name);
    expect(await names()).toEqual(['app.cold_start']);
    const flush = vi.spyOn(client, 'flush');
    a.change('inactive');
    expect(flush).not.toHaveBeenCalled();
    a.change('background');
    expect(flush).toHaveBeenCalledWith({ keepalive: true });
    await tick();
    // The background event went out with the flush it triggered (no later flush needed).
    expect(transport.events.filter((e) => e.kind === 'lifecycle').map((e) => e.name)).toEqual(['app.cold_start', 'app.background']);
    a.change('background'); // duplicate signal
    a.change('active');
    expect(await names()).toEqual(['app.cold_start', 'app.background', 'app.foreground']);
    expect((await getHealth())!.capabilities.lifecycle).toBe(true);
    close();
    expect(a.count()).toBe(0);
  });

  it('reports lifecycle as unavailable without AppState, still emitting the cold start', async () => {
    const { events } = start({ collect: { lifecycle: true } });
    expect((await events()).map((e) => e.name)).toContain('app.cold_start');
    expect((await getHealth())!.capabilities.lifecycle).toBe(false);
  });
});

describe('navigation', () => {
  const nav = (events: { kind: string }[]) => events.filter((e) => e.kind === 'navigation') as unknown as { attributes: Record<string, unknown>; duration_ms?: number }[];

  it('React Navigation: initial route, from/to, time on the previous route; params off by default', async () => {
    const { events } = start();
    let currentRoute = { name: 'Home', params: { token: 'abc' } as unknown };
    const tracker = createNavigationTracker({ getCurrentRoute: () => currentRoute });
    tracker.onReady();
    await tick(15);
    tracker.onStateChange({ index: 1, routes: [{ name: 'Home' }, { name: 'Offers', state: { index: 0, routes: [{ name: 'OfferDetail', params: { id: '42' } }] } }] });
    tracker.onStateChange({ index: 1, routes: [{ name: 'Home' }, { name: 'Offers', state: { index: 0, routes: [{ name: 'OfferDetail', params: { id: '43' } }] } }] }); // same route: no event
    currentRoute = { name: 'Settings', params: undefined };
    tracker.onStateChange(); // no state argument → falls back to the ref
    const records = nav(await events());
    expect(records.map((r) => r.attributes)).toEqual([{ to: 'Home', initial: true }, { from: 'Home', to: 'OfferDetail' }, { from: 'OfferDetail', to: 'Settings' }]);
    expect(records[1]!.duration_ms).toBeGreaterThanOrEqual(10);
    expect(tracker.current()).toBe('Settings');
  });

  it('includeParams attaches scrubbed params; routeName can rename or skip', async () => {
    const { events } = start();
    const tracker = createNavigationTracker(null, { includeParams: true, routeName: (r) => (r.name === 'Modal' ? undefined : r.name) });
    tracker.track({ name: 'Offer', params: { id: '42', authToken: 'secret-value' } });
    tracker.track('Modal');
    const records = nav(await events());
    expect(records).toHaveLength(1);
    expect(records[0]!.attributes).toEqual({ to: 'Offer', initial: true, params: { id: '42', authToken: '[redacted]' } });
  });

  it('focusedRoute follows nested navigators', () => {
    expect(focusedRoute({ routes: [{ name: 'A' }, { name: 'B' }] })).toEqual({ name: 'B' });
    expect(focusedRoute({ index: 0, routes: [{ name: 'Tabs', state: { index: 1, routes: [{ name: 'One' }, { name: 'Two', params: { x: 1 } }] } }] })).toEqual({ name: 'Two', params: { x: 1 } });
    expect(focusedRoute(undefined)).toBeUndefined();
  });

  it('expo-router: trackRoute normalises ids, or uses the segment template', async () => {
    const { events } = start();
    trackRoute('/');
    trackRoute('/offers/123?tab=bids');
    trackRoute('/offers/456'); // same normalised route
    trackRoute('/users/9f1c2d3e-0000-4000-8000-000000000001/profile', { segments: ['users', '[id]', 'profile'] });
    expect(nav(await events()).map((r) => r.attributes)).toEqual([
      { to: '/', initial: true },
      { from: '/', to: '/offers/:id' },
      { from: '/offers/:id', to: '/users/[id]/profile' },
    ]);
  });
});

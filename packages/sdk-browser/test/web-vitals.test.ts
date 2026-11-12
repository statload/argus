import 'fake-indexeddb/auto';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { hashToUnit, type Unsubscribe } from '@getargus/core';
import { close, getHealth, init, installNavigationCollector, installWebVitalsCollector, rateVital, webVitalsSupported } from '../src/index';
import { ROUTE_CHANGE_SETTLE_MS } from '../src/collectors/web-vitals';
import { makeClient } from './util';

type Entry = Record<string, unknown> & { startTime: number };

/** Minimal PerformanceObserver: entries are pushed by the test, either delivered or left pending. */
class FakeObserver {
  static supportedEntryTypes: string[] | undefined;
  static instances: FakeObserver[] = [];
  static throwOnObserve = false;
  type = '';
  options: Record<string, unknown> = {};
  pending: Entry[] = [];
  disconnected = false;
  constructor(private readonly cb: (list: { getEntries(): Entry[] }) => void) {}
  observe(o: Record<string, unknown>): void {
    if (FakeObserver.throwOnObserve) throw new TypeError('unsupported');
    this.type = String(o.type);
    this.options = o;
    FakeObserver.instances.push(this);
  }
  takeRecords(): Entry[] {
    return this.pending.splice(0);
  }
  disconnect(): void {
    this.disconnected = true;
  }
  deliver(entries: Entry[]): void {
    this.cb({ getEntries: () => entries });
  }
}

const ALL_TYPES = ['largest-contentful-paint', 'paint', 'layout-shift', 'event', 'first-input', 'navigation'];
const of = (type: string): FakeObserver => FakeObserver.instances.find((o) => o.type === type && !o.disconnected)!;
const deliver = (type: string, ...entries: Entry[]): void => of(type).deliver(entries);
const entry = (startTime: number, extra: Record<string, unknown> = {}): Entry => ({ name: '', duration: 0, startTime, ...extra });
const shift = (startTime: number, value: number, hadRecentInput = false): Entry => entry(startTime, { value, hadRecentInput });
const interaction = (startTime: number, interactionId: number, duration: number): Entry => entry(startTime, { interactionId, duration });

const win = window as unknown as Record<string, unknown>;
const perf = window.performance as unknown as Record<string, unknown>;
const saved = { PO: win.PerformanceObserver, now: perf.now, getEntriesByType: perf.getEntriesByType };
let now = 0;
let navTiming: Record<string, unknown> | undefined;

function setVisibility(state: 'hidden' | 'visible'): void {
  Object.defineProperty(document, 'visibilityState', { value: state, configurable: true });
  document.dispatchEvent(new Event('visibilitychange'));
}
function userEvent(type: string, trusted = true): void {
  const ev = new Event(type);
  Object.defineProperty(ev, 'isTrusted', { value: trusted });
  window.dispatchEvent(ev);
}

let uninstall: Unsubscribe[] = [];
beforeEach(() => {
  FakeObserver.instances = [];
  FakeObserver.supportedEntryTypes = [...ALL_TYPES];
  FakeObserver.throwOnObserve = false;
  now = 0;
  navTiming = { type: 'navigate', activationStart: 0, responseStart: 120, domInteractive: 300, domContentLoadedEventEnd: 350.4, loadEventEnd: 900 };
  win.PerformanceObserver = FakeObserver;
  perf.now = () => now;
  perf.getEntriesByType = (t: string) => (t === 'navigation' && navTiming ? [navTiming] : []);
  delete perf.interactionCount;
  Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
  window.happyDOM?.setURL?.('https://app.example.com/home');
});
afterEach(() => {
  for (const u of uninstall.splice(0)) u();
  close();
  win.PerformanceObserver = saved.PO;
  perf.now = saved.now;
  perf.getEntriesByType = saved.getEntriesByType;
  delete perf.interactionCount;
});

function setup(options: Parameters<typeof installWebVitalsCollector>[1] = {}) {
  const ctx = makeClient();
  uninstall.push(installWebVitalsCollector(ctx.client, options));
  const vitals = async () => (await ctx.events()).filter((e) => e.name === 'web_vitals');
  return { ...ctx, vitals };
}

describe('web vitals: metric computation', () => {
  it('rates by the standard thresholds', () => {
    expect([rateVital('lcp', 2500), rateVital('lcp', 2501), rateVital('lcp', 4001)]).toEqual(['good', 'needs-improvement', 'poor']);
    expect([rateVital('cls', 0.1), rateVital('cls', 0.25), rateVital('cls', 0.26)]).toEqual(['good', 'needs-improvement', 'poor']);
    expect([rateVital('inp', 200), rateVital('inp', 500), rateVital('inp', 501)]).toEqual(['good', 'needs-improvement', 'poor']);
    expect([rateVital('ttfb', 800), rateVital('ttfb', 1800), rateVital('ttfb', 1801)]).toEqual(['good', 'needs-improvement', 'poor']);
    expect([rateVital('fcp', 1800), rateVital('fcp', 3000), rateVital('fcp', 3001)]).toEqual(['good', 'needs-improvement', 'poor']);
  });

  it('LCP is the last candidate before the first trusted input; TTFB / FCP / load timing ride along', async () => {
    const { vitals } = setup();
    expect(of('event').options).toMatchObject({ durationThreshold: 40, buffered: true });
    deliver('paint', entry(380, { name: 'first-paint' }), entry(400.4, { name: 'first-contentful-paint' }));
    deliver('largest-contentful-paint', entry(800));
    userEvent('click', false); // synthetic `.click()` does not end LCP
    deliver('largest-contentful-paint', entry(2600.2));
    userEvent('keydown');
    deliver('largest-contentful-paint', entry(9000)); // after input: ignored
    now = 10_000;
    setVisibility('hidden');
    const [ev, ...rest] = await vitals();
    expect(rest).toHaveLength(0);
    expect(ev).toMatchObject({ kind: 'navigation', name: 'web_vitals', duration_ms: 900 });
    expect(ev!.attributes).toEqual({
      route: '/home',
      navigation_type: 'navigate',
      reported_on: 'hidden',
      lcp: { value: 2600, rating: 'needs-improvement' },
      fcp: { value: 400, rating: 'good' },
      ttfb: { value: 120, rating: 'good' },
      cls: { value: 0, rating: 'good' },
      timing: { dom_interactive: 300, dom_content_loaded: 350, load: 900 },
    });
  });

  it('LCP: a candidate still queued in the observer counts when the page is hidden', async () => {
    const { vitals } = setup();
    deliver('largest-contentful-paint', entry(500));
    of('largest-contentful-paint').pending.push(entry(1200));
    now = 3000;
    setVisibility('hidden');
    expect((await vitals())[0]!.attributes!.lcp).toEqual({ value: 1200, rating: 'good' });
  });

  it('a page that loads in the background reports no LCP / FCP (TTFB is still valid)', async () => {
    Object.defineProperty(document, 'visibilityState', { value: 'hidden', configurable: true });
    const { vitals } = setup();
    deliver('paint', entry(400, { name: 'first-contentful-paint' }));
    deliver('largest-contentful-paint', entry(800));
    now = 1000;
    window.dispatchEvent(new Event('pagehide'));
    const a = (await vitals())[0]!.attributes!;
    expect(a.lcp).toBeUndefined();
    expect(a.fcp).toBeUndefined();
    expect(a.ttfb).toEqual({ value: 120, rating: 'good' });
  });

  it('prerendered pages are measured from activationStart', async () => {
    navTiming = { type: 'navigate', activationStart: 1000, responseStart: 200, loadEventEnd: 0 };
    const { vitals } = setup();
    deliver('largest-contentful-paint', entry(1800));
    now = 5000;
    setVisibility('hidden');
    const ev = (await vitals())[0]!;
    expect(ev.attributes).toMatchObject({ navigation_type: 'prerender', lcp: { value: 800 }, ttfb: { value: 0 } });
    expect(ev.duration_ms).toBeUndefined(); // load event had not finished
  });

  it('CLS is the worst session window: 1 s gap and 5 s cap split windows, recent-input shifts are ignored', async () => {
    const { vitals } = setup();
    // window A (0.10): two shifts 500 ms apart
    deliver('layout-shift', shift(1000, 0.05), shift(1500, 0.05));
    deliver('layout-shift', shift(1600, 0.9, true)); // caused by input
    // window B starts after a > 1 s gap; shifts 900 ms apart until the 5 s cap closes it at 0.12
    deliver('layout-shift', ...[4000, 4900, 5800, 6700, 7600, 8500].map((t) => shift(t, 0.02)));
    // 9400 is within 1 s of the last shift but 5.4 s after the window began → new window C
    deliver('layout-shift', shift(9400, 0.11));
    of('layout-shift').pending.push(shift(9900, 0.02)); // not yet delivered: C = 0.13
    now = 12_000;
    setVisibility('hidden');
    expect((await vitals())[0]!.attributes!.cls).toEqual({ value: 0.13, rating: 'needs-improvement' });
  });

  it('INP: longest part per interaction, worst interaction under 50, one outlier skipped per 50', async () => {
    const a = setup();
    deliver('event', interaction(100, 7, 48), interaction(100, 7, 120)); // one interaction: 120
    deliver('event', interaction(900, 14, 304), interaction(1500, 21, 80));
    deliver('event', interaction(1600, 0, 5000)); // no interactionId: not an interaction
    deliver('first-input', interaction(100, 7, 48)); // same interaction seen through first-input
    now = 3000;
    setVisibility('hidden');
    const first = (await a.vitals())[0]!.attributes!;
    expect(first.inp).toEqual({ value: 304, rating: 'needs-improvement' });
    expect(first.interactions).toBe(3); // estimated from the id range (7, 14, 21)

    // ≥ 50 interactions (browser counter): the single worst one is treated as an outlier.
    for (const u of uninstall.splice(0)) u();
    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
    FakeObserver.instances = [];
    const b = setup();
    // 12 slow interactions; only the 10 longest are kept (durations 100..1200).
    deliver('event', ...Array.from({ length: 12 }, (_, i) => interaction(100 + i, 7 * (i + 1), 100 * (i + 1))));
    perf.interactionCount = 60;
    setVisibility('hidden');
    const second = (await b.vitals())[0]!.attributes!;
    expect(second.inp).toEqual({ value: 1100, rating: 'poor' });
    expect(second.interactions).toBe(60);
  });

  it('INP comes from first-input when no interaction crossed the 40 ms threshold; none without interactions', async () => {
    const a = setup();
    setVisibility('hidden');
    expect((await a.vitals())[0]!.attributes!.inp).toBeUndefined();

    for (const u of uninstall.splice(0)) u();
    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
    FakeObserver.instances = [];
    const b = setup();
    deliver('first-input', interaction(500, 7, 16));
    setVisibility('hidden');
    expect((await b.vitals())[0]!.attributes!.inp).toEqual({ value: 16, rating: 'good' });
  });
});

describe('web vitals: reporting', () => {
  it('reports once per page view however often the page is hidden', async () => {
    const { vitals } = setup();
    deliver('layout-shift', shift(100, 0.05));
    now = 1000;
    setVisibility('hidden');
    window.dispatchEvent(new Event('pagehide'));
    setVisibility('visible');
    deliver('layout-shift', shift(2000, 0.5)); // after the report: not sent again
    setVisibility('hidden');
    window.dispatchEvent(new Event('pagehide'));
    const all = await vitals();
    expect(all).toHaveLength(1);
    expect(all[0]!.attributes!.cls).toEqual({ value: 0.05, rating: 'good' });
  });

  it('SPA route change reports the previous route, then the soft view with its own CLS / INP', async () => {
    const originalPush = history.pushState;
    const { client, vitals } = setup();
    uninstall.push(installNavigationCollector(client)); // shares the single history patch
    deliver('largest-contentful-paint', entry(700));
    deliver('layout-shift', shift(300, 0.2));
    deliver('event', interaction(1000, 7, 96));
    history.replaceState({}, '', '/home?tab=2'); // same route: no report
    now = 5000;
    history.pushState({}, '', '/listings/42?token=abc');
    // delivered late but started on the previous route: counted there, never in the new view
    deliver('layout-shift', shift(4900, 0.4));
    deliver('event', interaction(4950, 14, 800));
    deliver('largest-contentful-paint', entry(5100)); // LCP is final after a navigation
    deliver('layout-shift', shift(5200, 0.03));
    deliver('event', interaction(5300, 21, 56), interaction(5400, 28, 240));
    now = 8000;
    history.pushState({}, '', '/listings/42?token=def'); // same normalised route
    setVisibility('hidden');
    const all = await vitals();
    expect(all.map((e) => e.attributes)).toEqual([
      {
        route: '/home',
        navigation_type: 'navigate',
        reported_on: 'route_change',
        lcp: { value: 700, rating: 'good' },
        ttfb: { value: 120, rating: 'good' },
        cls: { value: 0.4, rating: 'poor' },
        inp: { value: 800, rating: 'poor' },
        interactions: 2,
        timing: { dom_interactive: 300, dom_content_loaded: 350, load: 900 },
      },
      {
        route: '/listings/:id',
        navigation_type: 'soft',
        reported_on: 'hidden',
        cls: { value: 0.03, rating: 'good' },
        inp: { value: 240, rating: 'needs-improvement' },
        interactions: 2,
      },
    ]);
    expect(all[1]!.duration_ms).toBeUndefined();
    expect(JSON.stringify(all.map((e) => e.attributes))).not.toMatch(/42|token|abc|def/); // ids in the envelope are random hex

    for (const u of uninstall.splice(0)) u();
    expect(history.pushState).toBe(originalPush);
    expect(FakeObserver.instances.every((o) => o.disconnected)).toBe(true);
  });

  // Real Chrome delivers the Event Timing entry of a click only after the next paint — after the
  // pushState that click caused. Reporting at pushState lost that interaction (or not, by timing).
  it('route change: the click that caused it arrives late and still counts for the view it started in', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const { vitals } = setup();
      perf.interactionCount = 0;
      deliver('largest-contentful-paint', entry(700));
      now = 5000;
      history.pushState({}, '', '/listings/42');
      expect(await vitals()).toHaveLength(0); // the ending view is still open
      perf.interactionCount = 1;
      deliver('first-input', interaction(4990, 7, 24)); // the navigating click, started on /home
      deliver('event', interaction(5600, 14, 120)); // a click on the new route
      perf.interactionCount = 2;
      vi.advanceTimersByTime(ROUTE_CHANGE_SETTLE_MS);
      const [home, ...rest] = await vitals();
      expect(rest).toHaveLength(0);
      expect(home!.attributes).toMatchObject({ route: '/home', reported_on: 'route_change', lcp: { value: 700 }, inp: { value: 24, rating: 'good' } });
      deliver('event', interaction(4995, 21, 900)); // after the settle time: nobody's
      now = 9000;
      setVisibility('hidden');
      const soft = (await vitals())[1]!;
      expect(soft.attributes).toMatchObject({ route: '/listings/:id', navigation_type: 'soft', reported_on: 'hidden', inp: { value: 120, rating: 'good' }, interactions: 2 });
    } finally {
      vi.useRealTimers();
    }
  });

  it('route change: the open view is reported at once when the page goes away or the route changes again', async () => {
    const a = setup();
    now = 1000;
    history.pushState({}, '', '/offers');
    deliver('event', interaction(900, 7, 64));
    window.dispatchEvent(new Event('pagehide')); // within the settle time
    expect((await a.vitals()).map((e) => [e.attributes!.route, e.attributes!.reported_on, (e.attributes!.inp as { value: number } | undefined)?.value])).toEqual([
      ['/home', 'route_change', 64],
      ['/offers', 'hidden', undefined],
    ]);

    for (const u of uninstall.splice(0)) u();
    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
    FakeObserver.instances = [];
    const b = setup(); // starts on /offers
    now = 2000;
    history.pushState({}, '', '/a');
    now = 2100;
    history.pushState({}, '', '/b');
    expect((await b.vitals()).map((e) => [e.attributes!.route, e.attributes!.reported_on])).toEqual([['/offers', 'route_change']]);
    for (const u of uninstall.splice(0)) u(); // uninstall with a view still open: its timer is cancelled
    expect(await b.vitals()).toHaveLength(1);
  });

  it('a view hidden and then navigated away is not reported twice; the next route is', async () => {
    const { vitals } = setup();
    setVisibility('hidden');
    setVisibility('visible');
    now = 2000;
    history.pushState({}, '', '/offers');
    deliver('layout-shift', shift(2100, 0.3));
    window.dispatchEvent(new Event('pagehide'));
    expect((await vitals()).map((e) => [e.attributes!.route, e.attributes!.reported_on])).toEqual([
      ['/home', 'hidden'],
      ['/offers', 'hidden'],
    ]);
  });
});

describe('web vitals: sampling and support', () => {
  it('sampleRate 0 installs nothing; a fractional rate follows the deterministic session hash', async () => {
    const off = setup({ sampleRate: 0 });
    expect(FakeObserver.instances).toHaveLength(0);
    setVisibility('hidden');
    expect(await off.vitals()).toHaveLength(0);

    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
    const half = setup({ sampleRate: 0.5 });
    const key = half.client.getSessionId() ?? half.client.runtimeId;
    const expected = hashToUnit(key) < 0.5;
    expect(FakeObserver.instances.length > 0).toBe(expected);
    setVisibility('hidden');
    expect(await half.vitals()).toHaveLength(expected ? 1 : 0);
  });

  it('init: on by default, `webVitals: false` turns it off, both visible as a capability', async () => {
    const transport = { send: async () => ({ type: 'network_error' as const }) };
    init({ transport: transport as never, persist: false, healthIntervalMs: 0 });
    expect((await getHealth())!.capabilities).toMatchObject({ web_vitals: true });
    expect(FakeObserver.instances.length).toBeGreaterThan(0);
    const before = FakeObserver.instances.length;
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, webVitals: false });
    expect((await getHealth())!.capabilities).toMatchObject({ web_vitals: false });
    expect(FakeObserver.instances).toHaveLength(before);
    init({ transport: transport as never, persist: false, healthIntervalMs: 0, webVitals: { sampleRate: 0 } });
    expect(FakeObserver.instances).toHaveLength(before);
  });

  it('no PerformanceObserver: no-op, nothing thrown, nothing sent', async () => {
    delete win.PerformanceObserver;
    expect(webVitalsSupported()).toBe(false);
    const { vitals } = setup();
    history.pushState({}, '', '/elsewhere');
    setVisibility('hidden');
    window.dispatchEvent(new Event('pagehide'));
    expect(await vitals()).toHaveLength(0);
    const transport = { send: async () => ({ type: 'network_error' as const }) };
    expect(() => init({ transport: transport as never, persist: false, healthIntervalMs: 0 })).not.toThrow();
    expect((await getHealth())!.capabilities).toMatchObject({ web_vitals: false });
  });

  it('partially supported engines: missing entry types are skipped, a throwing observe() is survived', async () => {
    // Engine without layout-shift and event timing → only the paint/navigation metrics are sent.
    FakeObserver.supportedEntryTypes = ['paint', 'largest-contentful-paint', 'navigation'];
    const a = setup();
    expect(FakeObserver.instances.map((o) => o.type).sort()).toEqual(['largest-contentful-paint', 'paint']);
    deliver('largest-contentful-paint', entry(4500));
    setVisibility('hidden');
    const attrs = (await a.vitals())[0]!.attributes!;
    expect(attrs.lcp).toEqual({ value: 4500, rating: 'poor' });
    expect(attrs.cls).toBeUndefined();
    expect(attrs.inp).toBeUndefined();

    for (const u of uninstall.splice(0)) u();
    Object.defineProperty(document, 'visibilityState', { value: 'visible', configurable: true });
    FakeObserver.supportedEntryTypes = undefined; // old engine: no feature list, observe() throws
    FakeObserver.throwOnObserve = true;
    const b = setup();
    now = 2000;
    expect(() => setVisibility('hidden')).not.toThrow();
    expect((await b.vitals()).map((e) => Object.keys(e.attributes!).sort())).toEqual([['navigation_type', 'reported_on', 'route', 'timing', 'ttfb']]);
  });
});

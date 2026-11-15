import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { hashToUnit, type ArgusEvent, type Clock } from '@getargus/core';
import {
  close,
  createNavigationTracker,
  getHealth,
  getMobileVitals,
  markFirstScreenReady,
  markNavigationStart,
  rateMobileVital,
  trackRoute,
  type AppStateLike,
  type NativeAppStartTiming,
  type NativePerformanceSample,
  type ReactNativeOptions,
} from '../src/index';
import { FakeNative, start } from './util';

/** A clock the test moves by hand: moving it WITHOUT running timers is a blocked JS thread. */
function fakeClock(): Clock & { advance(ms: number): void } {
  let wall = Date.UTC(2026, 10, 12, 10, 0, 0);
  let mono = 0;
  return { now: () => wall, monotonic: () => mono, advance: (ms) => ((wall += ms), void (mono += ms)) };
}

function fakeAppState(initial = 'active') {
  const listeners = new Set<(s: string) => void>();
  const appState: AppStateLike = {
    currentState: initial,
    addEventListener: (_type, l) => (listeners.add(l), { remove: () => void listeners.delete(l) }),
  };
  return { appState, change: (s: string) => listeners.forEach((l) => l(s)) };
}

/** `@getargus/expo` with its performance functions, scripted by the test. */
class PerfNative extends FakeNative {
  timing: NativeAppStartTiming | null = { consumed: false, since_process_start_ms: 812, since_native_init_ms: 700, launch_hook: true, prewarmed: false, launched_in_background: false, background_count: 0, foreground: true, first_frame_ms: 300 };
  samples: NativePerformanceSample[] = [];
  monitor: { thresholdMs?: number; severeMs?: number } | undefined;
  stopped = 0;
  throwing = false;

  getAppStartTiming() {
    if (this.throwing) throw new Error('native');
    const t = this.timing;
    if (t) this.timing = { ...t, consumed: true };
    return t;
  }
  startHangMonitor(options?: { thresholdMs?: number; severeMs?: number }) {
    if (this.throwing) throw new Error('native');
    this.monitor = options ?? {};
    return true;
  }
  stopHangMonitor() {
    this.stopped++;
  }
  takePerformanceSample() {
    if (this.throwing) throw new Error('native');
    return this.samples.shift() ?? { warm_starts: [] };
  }
  hang(...ms: number[]) {
    this.samples.push({ hangs: { count: ms.length, severe_count: ms.filter((m) => m >= 2000).length, total_ms: ms.reduce((a, b) => a + b, 0), max_ms: Math.max(...ms) }, warm_starts: [] });
  }
}

type Attrs = Record<string, any>;

function setup(over: Partial<ReactNativeOptions> = {}, native: PerfNative | null = new PerfNative()) {
  const clock = fakeClock();
  const app = fakeAppState();
  const seen: ArgusEvent[] = [];
  const { client } = start({
    clock,
    native,
    mobileVitals: true,
    beforeSend: (e) => (seen.push(e), e),
    ...over,
    runtime: { appState: app.appState, ...over.runtime },
  });
  /** Time passes normally: the clock and the timers move together. */
  const pass = (ms: number) => {
    for (let left = ms; left > 0; left -= 50) {
      clock.advance(Math.min(50, left));
      vi.advanceTimersByTime(Math.min(50, left));
    }
  };
  /** The JS thread is busy for `ms`: the clock moves, no timer runs until it is free again. */
  const block = (ms: number) => {
    clock.advance(ms);
    vi.advanceTimersByTime(ms); // due timers run only now, with the clock already at the end
  };
  const named = (name: string) => seen.filter((e) => e.kind === 'navigation' && e.name === name);
  const starts = (): Attrs[] => named('app_start').map((e) => ({ duration_ms: e.duration_ms, ...(e.attributes as Attrs) }));
  const views = (): Attrs[] => named('screen_vitals').map((e) => ({ duration_ms: e.duration_ms, ...(e.attributes as Attrs) }));
  return { client, clock, app, native, seen, pass, block, starts, views, named };
}

/** A React Navigation container ref that lets the test dispatch actions. */
function fakeContainer() {
  const listeners: ((e: { data?: { action?: { type?: string }; noop?: boolean } }) => void)[] = [];
  let route = 'Home';
  const ref = {
    getCurrentRoute: () => ({ name: route }),
    addListener: (type: string, l: (typeof listeners)[number]) => (type === '__unsafe_action__' ? void listeners.push(l) : undefined),
  };
  return {
    ref,
    listeners,
    dispatch: (type = 'NAVIGATE', noop = false) => listeners.forEach((l) => l({ data: { action: { type }, noop } })),
    commit: (tracker: { onStateChange(): void }, to: string) => ((route = to), tracker.onStateChange()),
  };
}

beforeEach(() => void vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] }));
afterEach(() => {
  close();
  vi.useRealTimers();
});

describe('ratings', () => {
  it('durations: good up to the first threshold, poor above the second', () => {
    expect([2000, 2001, 5000, 5001].map((v) => rateMobileVital('cold_start', v))).toEqual(['good', 'needs-improvement', 'needs-improvement', 'poor']);
    expect([1000, 1500, 2001].map((v) => rateMobileVital('warm_start', v))).toEqual(['good', 'needs-improvement', 'poor']);
    expect([250, 251, 1000, 1001].map((v) => rateMobileVital('transition', v))).toEqual(['good', 'needs-improvement', 'needs-improvement', 'poor']);
  });

  it('stalls: good means none, poor means a severe one', () => {
    for (const name of ['js_stall', 'hang'] as const) {
      expect([0, 249, 250, 1999, 2000].map((v) => rateMobileVital(name, v))).toEqual(['good', 'good', 'needs-improvement', 'needs-improvement', 'poor']);
    }
  });
});

describe('app start', () => {
  it('cold start: process start (native) to the first tracked route, with milestones', () => {
    const t = setup();
    t.pass(400); // JS boots and renders
    trackRoute('/');
    expect(t.starts()).toEqual([
      {
        duration_ms: 812,
        start_type: 'cold',
        source: 'native',
        route: '/',
        cold_start: { value: 812, rating: 'good' },
        js_boot: { value: 400 },
        timing: { first_screen: 812, native_init: 112, js_init: 412, first_native_frame: 300 },
      },
    ]);
    // Once per process: later routes and explicit marks do not report another start.
    trackRoute('/offers/1');
    markFirstScreenReady();
    expect(t.starts()).toHaveLength(1);
  });

  it('rates a slow start and says when the launch hook did not run', () => {
    const native = new PerfNative();
    native.timing = { consumed: false, since_process_start_ms: 5200, launch_hook: false, prewarmed: false, background_count: 0 };
    const t = setup({}, native);
    t.pass(900);
    markFirstScreenReady();
    expect(t.starts()).toEqual([
      { duration_ms: 5200, start_type: 'cold', source: 'native', cold_start: { value: 5200, rating: 'poor' }, js_boot: { value: 900 }, timing: { first_screen: 5200, js_init: 4300 }, launch_hook: false },
    ]);
  });

  const excluded = (timing: Partial<NativeAppStartTiming>) => {
    const native = new PerfNative();
    native.timing = { ...native.timing, ...timing };
    const t = setup({}, native);
    t.pass(300);
    trackRoute('/');
    return t.starts();
  };

  it('a pre-warmed process (iOS 15+) reports no cold start, only the JS part', () => {
    expect(excluded({ prewarmed: true, since_process_start_ms: 14 * 60_000 })).toEqual([{ duration_ms: undefined, start_type: 'cold', source: 'native', route: '/', excluded: 'prewarmed', js_boot: { value: 300 } }]);
  });

  it('a process launched in the background reports no value at all', () => {
    expect(excluded({ launched_in_background: true, since_process_start_ms: 90_000 })).toEqual([{ duration_ms: undefined, start_type: 'cold', source: 'native', route: '/', excluded: 'background_launch' }]);
  });

  it('a start that visited the background natively before the first screen is excluded', () => {
    expect(excluded({ background_count: 1 })[0]).toMatchObject({ excluded: 'backgrounded' });
    expect(excluded({ foreground: false })[0]).toMatchObject({ excluded: 'backgrounded' });
    expect(excluded({ foreground: false })[0]).not.toHaveProperty('cold_start');
  });

  it('a start longer than a minute is implausible, not slow', () => {
    const [start] = excluded({ since_process_start_ms: 61_000 });
    expect(start).toMatchObject({ excluded: 'implausible' });
    expect(start).not.toHaveProperty('cold_start');
    expect(start!.duration_ms).toBeUndefined();
  });

  it('backgrounded (AppState) before the first screen: excluded even without native help', () => {
    const t = setup({}, null);
    t.pass(100);
    t.app.change('background');
    t.pass(5000);
    t.app.change('active');
    trackRoute('/');
    expect(t.starts()).toEqual([{ duration_ms: undefined, start_type: 'cold', source: 'js', route: '/', excluded: 'backgrounded' }]);
  });

  it('a JS reload in a live process is not a start', () => {
    const native = new PerfNative();
    native.timing = { ...native.timing, consumed: true, since_process_start_ms: 3_600_000 };
    const t = setup({}, native);
    trackRoute('/');
    expect(t.starts()).toEqual([]);
  });

  it('without the native module: only js_boot, never a made-up cold start', () => {
    const t = setup({}, null);
    t.pass(250);
    markFirstScreenReady();
    expect(t.starts()).toEqual([{ duration_ms: undefined, start_type: 'cold', source: 'js', js_boot: { value: 250 } }]);
  });

  it('warm start: measured natively, collected a moment after the return, stamped with its own time', () => {
    const t = setup();
    trackRoute('/offers/1');
    t.pass(3000);
    t.app.change('background');
    t.pass(60_000);
    const at = t.clock.now() + 180;
    t.native!.samples.push({ warm_starts: [{ at_unix_ms: at, duration_ms: 180.4, activity_recreated: false }] });
    t.app.change('active');
    expect(t.starts()).toHaveLength(1); // not yet: the native frame callback may still be pending
    t.pass(1000);
    const warm = t.named('app_start')[1]!;
    expect(warm.duration_ms).toBe(180);
    expect(warm.occurred_at).toBe(new Date(at).toISOString());
    expect(warm.attributes).toEqual({ start_type: 'warm', source: 'native', route: '/offers/:id', activity_recreated: false, warm_start: { value: 180, rating: 'good' } });
  });

  it('a warm start longer than a minute is marked, not reported as a value', () => {
    const t = setup();
    trackRoute('/');
    t.app.change('background');
    t.native!.samples.push({ warm_starts: [{ at_unix_ms: 1, duration_ms: 75_000 }] });
    t.app.change('active');
    t.pass(1000);
    expect(t.starts()[1]).toEqual({ duration_ms: undefined, start_type: 'warm', source: 'native', route: '/', excluded: 'implausible' });
  });
});

describe('screen transitions', () => {
  it('React Navigation: dispatch to the commit of the destination, per route; the first screen has none', () => {
    const t = setup();
    const nav = fakeContainer();
    const tracker = createNavigationTracker(nav.ref);
    tracker.onReady();
    t.pass(2000);
    nav.dispatch('NAVIGATE');
    t.pass(180); // the destination renders
    nav.commit(tracker, 'OfferDetail');
    t.pass(5000);
    nav.dispatch('GO_BACK');
    t.pass(40);
    nav.commit(tracker, 'Home');
    t.app.change('background');
    expect(t.views()).toEqual([
      { duration_ms: 2180, route: 'Home', view_type: 'initial', reported_on: 'route_change', js_stall: { value: 0, rating: 'good', count: 0, severe: 0, total: 0 }, hang: { value: 0, rating: 'good', count: 0, severe: 0, total: 0 } },
      expect.objectContaining({ duration_ms: 5040, route: 'OfferDetail', from: 'Home', view_type: 'navigation', reported_on: 'route_change', transition: { value: 180, rating: 'good' } }),
      expect.objectContaining({ duration_ms: 0, route: 'Home', from: 'OfferDetail', reported_on: 'background', transition: { value: 40, rating: 'good' } }),
    ]);
    expect(nav.listeners).toHaveLength(1); // hooked once, however often the tracker is used
  });

  it('dispatches that show no other screen do not start the timer', () => {
    const t = setup();
    const nav = fakeContainer();
    const tracker = createNavigationTracker(nav.ref);
    tracker.onReady();
    nav.dispatch('SET_PARAMS');
    nav.dispatch('GO_BACK', true); // not handled by any navigator
    t.pass(300);
    nav.commit(tracker, 'Settings');
    t.app.change('background');
    expect(t.views()[1]).not.toHaveProperty('transition');
  });

  it('a start mark older than 10 s did not cause the route change that follows', () => {
    const t = setup();
    const nav = fakeContainer();
    const tracker = createNavigationTracker(nav.ref);
    tracker.onReady();
    nav.dispatch();
    t.pass(10_001);
    nav.commit(tracker, 'Settings');
    t.app.change('background');
    expect(t.views()[1]).not.toHaveProperty('transition');
  });

  it('the newest dispatch wins and a slow transition is rated', () => {
    const t = setup();
    const nav = fakeContainer();
    const tracker = createNavigationTracker(nav.ref);
    tracker.onReady();
    nav.dispatch();
    t.pass(3000);
    nav.dispatch();
    t.pass(1200);
    nav.commit(tracker, 'Report');
    t.app.change('background');
    expect(t.views()[1]!.transition).toEqual({ value: 1200, rating: 'poor' });
  });

  it('expo-router: markNavigationStart, or a container ref passed to trackRoute; ids never leave', () => {
    const t = setup();
    const nav = fakeContainer();
    trackRoute('/', { navigationRef: nav.ref });
    markNavigationStart();
    t.pass(120);
    trackRoute('/offers/123?tab=bids', { navigationRef: nav.ref });
    nav.dispatch('NAVIGATE');
    t.pass(300);
    trackRoute('/users/9f1c2d3e-0000-4000-8000-000000000001/profile', { segments: ['users', '[id]', 'profile'], navigationRef: nav.ref });
    t.app.change('background');
    expect(t.views().map((v) => [v.route, v.from, v.transition?.value, v.transition?.rating])).toEqual([
      ['/', undefined, undefined, undefined],
      ['/offers/:id', '/', 120, 'good'],
      ['/users/[id]/profile', '/offers/:id', 300, 'needs-improvement'],
    ]);
    expect(nav.listeners).toHaveLength(1);
  });

  it('a ref that is not attached yet is hooked once it is', () => {
    const t = setup();
    const nav = fakeContainer();
    const late: { current: typeof nav.ref | null } = { current: null };
    const tracker = createNavigationTracker(late);
    tracker.track('Home');
    late.current = nav.ref;
    tracker.track('Home'); // any later use picks the ref up
    nav.dispatch();
    t.pass(90);
    tracker.track('Next');
    t.app.change('background');
    expect(t.views()[1]!.transition).toEqual({ value: 90, rating: 'good' });
  });
});

describe('JS-thread stalls', () => {
  it('counts lateness of the 100 ms timer from 250 ms; reports longest, count and total per view', () => {
    const t = setup({}, null);
    trackRoute('/list');
    t.pass(1000);
    t.block(200); // late by 200: below the threshold
    t.pass(1000);
    t.block(700); // armed just before the block: late by 700 − 100
    t.pass(1000);
    t.block(2500); // severe
    t.pass(500);
    t.app.change('background');
    expect(t.views()).toEqual([
      { duration_ms: 6900, route: '/list', view_type: 'initial', reported_on: 'background', js_stall: { value: 2400, rating: 'poor', count: 2, severe: 1, total: 3000 } },
    ]);
  });

  it('a stall between the navigation start and its commit belongs to the destination', () => {
    const t = setup({}, null);
    const nav = fakeContainer();
    const tracker = createNavigationTracker(nav.ref);
    tracker.onReady();
    t.pass(1000);
    nav.dispatch();
    t.block(900); // rendering the heavy screen
    nav.commit(tracker, 'Heavy');
    t.pass(1000);
    t.app.change('background');
    const [home, heavy] = t.views();
    expect(home!.js_stall).toMatchObject({ value: 0, count: 0, rating: 'good' });
    expect(heavy!.js_stall).toMatchObject({ value: 800, count: 1, rating: 'needs-improvement' });
    expect(heavy!.transition).toEqual({ value: 900, rating: 'needs-improvement' });
  });

  it('a stall after a start that led nowhere stays with the screen on display', () => {
    const t = setup({}, null);
    const nav = fakeContainer();
    const tracker = createNavigationTracker(nav.ref);
    tracker.onReady();
    nav.dispatch(); // e.g. a guard cancelled it
    t.block(500);
    t.pass(11_000);
    nav.commit(tracker, 'Other');
    t.app.change('background');
    expect(t.views()[0]!.js_stall).toMatchObject({ value: 400, count: 1 });
    expect(t.views()[1]!.js_stall).toMatchObject({ count: 0 });
  });

  it('time in the background is neither a stall nor screen time', () => {
    const t = setup({}, null);
    trackRoute('/list');
    t.pass(1000);
    t.app.change('background');
    t.block(30_000); // suspended: timers did not run
    t.app.change('active');
    t.pass(2000);
    t.app.change('background');
    expect(t.views()).toEqual([
      expect.objectContaining({ duration_ms: 1000, view_type: 'initial', js_stall: expect.objectContaining({ count: 0 }) }),
      expect.objectContaining({ duration_ms: 2000, route: '/list', view_type: 'resume', js_stall: expect.objectContaining({ count: 0 }) }),
    ]);
    expect(t.views()[1]).not.toHaveProperty('transition');
  });

  it('a gap of a minute or more is a process that did not run, not a stall', () => {
    const t = setup({}, null);
    trackRoute('/list');
    t.block(60_100);
    t.pass(200);
    t.app.change('background');
    expect(t.views()[0]!.js_stall).toMatchObject({ count: 0, value: 0 });
  });
});

describe('main-thread hangs (native)', () => {
  it('starts the native monitor with the thresholds and reports its numbers per view', () => {
    const t = setup();
    trackRoute('/home');
    expect(t.native!.monitor).toEqual({ thresholdMs: 250, severeMs: 2000 });
    t.pass(1000);
    t.native!.hang(1012, 300); // pulled when the view ends
    t.app.change('background');
    expect(t.views()[0]!.hang).toEqual({ value: 1012, rating: 'needs-improvement', count: 2, severe: 0, total: 1312 });
  });

  it('hangs before the navigation start stay on the old screen, hangs after it go to the new one', () => {
    const t = setup();
    const nav = fakeContainer();
    const tracker = createNavigationTracker(nav.ref);
    tracker.onReady();
    t.native!.hang(400); // pulled at the dispatch
    nav.dispatch();
    t.native!.hang(2600); // pulled at the commit
    nav.commit(tracker, 'Heavy');
    t.app.change('background');
    const [home, heavy] = t.views();
    expect(home!.hang).toMatchObject({ value: 400, count: 1, severe: 0, rating: 'needs-improvement' });
    expect(heavy!.hang).toMatchObject({ value: 2600, count: 1, severe: 1, rating: 'poor' });
  });

  it('without a start mark the hangs since the last pull belong to the screen that was showing', () => {
    const t = setup();
    trackRoute('/a');
    t.native!.hang(500);
    trackRoute('/b');
    t.app.change('background');
    expect(t.views().map((v) => v.hang.count)).toEqual([1, 0]);
  });

  it('no native module: the hang metric is absent, not zero', () => {
    const t = setup({}, null);
    trackRoute('/a');
    t.app.change('background');
    expect(t.views()[0]).not.toHaveProperty('hang');
    expect(t.views()[0]).toHaveProperty('js_stall');
  });

  it('an older native binary without the performance functions degrades to JS-only', async () => {
    const t = setup({}, new FakeNative() as PerfNative);
    t.pass(200);
    trackRoute('/a');
    t.app.change('background');
    expect(t.starts()).toEqual([{ duration_ms: undefined, start_type: 'cold', source: 'js', route: '/a', js_boot: { value: 200 } }]);
    expect(t.views()[0]).not.toHaveProperty('hang');
    expect((await getHealth())!.capabilities.mobile_vitals_native_hangs).toBe(false);
  });

  it('a native module that throws never reaches the app', () => {
    const native = new PerfNative();
    native.throwing = true;
    const t = setup({}, native);
    expect(() => {
      trackRoute('/a');
      markNavigationStart();
      trackRoute('/b');
      t.app.change('background');
      t.app.change('active');
      t.pass(1500);
    }).not.toThrow();
    expect(t.starts()).toEqual([expect.objectContaining({ source: 'js', js_boot: { value: 0 } })]);
    expect(t.views()).toHaveLength(2);
    expect(t.views()[0]).not.toHaveProperty('hang');
  });
});

describe('reporting and sampling', () => {
  it('the view report is part of the flush that backgrounding triggers', () => {
    const t = setup({ collect: { lifecycle: true } });
    trackRoute('/a');
    const flush = vi.spyOn(t.client, 'flush').mockImplementation(async () => {
      expect(t.views()).toHaveLength(1); // already queued when the flush starts
      return true as never;
    });
    t.app.change('background');
    expect(flush).toHaveBeenCalled();
  });

  it.each([['false', { mobileVitals: false }], ['left out (the default: opt-in until its device cost is measured)', { mobileVitals: undefined }]])('mobileVitals %s installs nothing and says so', async (_, over) => {
    const t = setup(over as Partial<ReactNativeOptions>);
    trackRoute('/a');
    markNavigationStart();
    trackRoute('/b');
    t.app.change('background');
    expect(t.starts()).toEqual([]);
    expect(t.views()).toEqual([]);
    expect(t.native!.monitor).toBeUndefined();
    expect(getMobileVitals(t.client)).toBeUndefined();
    expect((await getHealth())!.capabilities.mobile_vitals).toBe(false);
  });

  it('sampleRate 0 is off; a fractional rate keeps or drops the whole session by its hash', async () => {
    const off = setup({ mobileVitals: { sampleRate: 0 } });
    trackRoute('/a');
    off.app.change('background');
    expect([off.starts(), off.views(), off.native!.monitor]).toEqual([[], [], undefined]);
    close();

    // A runtime whose hash leaves room on both sides: with a hash under 0.01 the "dropped" rate
    // below would be 0, which is the "off" case above and reports no capability (1 run in 100).
    let probe = setup();
    let unit = hashToUnit(probe.client.runtimeId); // sessions are off in these tests: the runtime is the key
    close();
    while (unit < 0.02 || unit > 0.98) {
      probe = setup();
      unit = hashToUnit(probe.client.runtimeId);
      close();
    }
    const ids = { uuid: () => probe.client.runtimeId, traceId: () => '0'.repeat(32), spanId: () => '0'.repeat(16) };

    const kept = setup({ mobileVitals: { sampleRate: Math.min(1, unit + 0.01) }, ids } as never);
    expect(kept.client.runtimeId).toBe(probe.client.runtimeId);
    trackRoute('/a');
    kept.app.change('background');
    expect(kept.starts()).toHaveLength(1);
    expect(kept.views()).toHaveLength(1);
    expect((await getHealth())!.capabilities.mobile_vitals).toBe(true);
    close();

    const dropped = setup({ mobileVitals: { sampleRate: Math.max(0, unit - 0.01) }, ids } as never);
    trackRoute('/a');
    markNavigationStart();
    trackRoute('/b');
    dropped.pass(500);
    dropped.app.change('background');
    expect([dropped.starts(), dropped.views()]).toEqual([[], []]);
    expect(dropped.native!.monitor).toBeUndefined(); // the native monitor never started
    expect((await getHealth())!.capabilities.mobile_vitals).toBe(false);
  });

  it('close() stops the native monitor and the timer', () => {
    const t = setup();
    trackRoute('/a');
    expect(vi.getTimerCount()).toBeGreaterThan(0);
    close();
    expect(t.native!.stopped).toBe(1);
    expect(vi.getTimerCount()).toBe(0);
    expect(getMobileVitals(t.client)).toBeUndefined();
  });

  it('nothing ticks before the first screen or while in the background', () => {
    const t = setup({}, null);
    expect(vi.getTimerCount()).toBe(0);
    trackRoute('/a');
    expect(vi.getTimerCount()).toBe(1);
    t.app.change('background');
    expect(vi.getTimerCount()).toBe(0);
    t.app.change('active');
    expect(vi.getTimerCount()).toBe(1);
  });
});

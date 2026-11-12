/**
 * Mobile vitals: app start, screen transitions and stalls — the mobile counterpart of the browser
 * SDK's Web Vitals. Two `navigation` events, everything in `attributes` (no wire field of its own):
 *
 *  - `app_start`     one per cold start, one per return to the foreground (warm start);
 *  - `screen_vitals` one per screen view, sent when the route changes or the app is backgrounded.
 *
 * Definitions (keep this list honest):
 *  - cold_start: kernel process start (native: iOS `kinfo_proc.p_starttime`, Android
 *    `Process.getStartElapsedRealtime()`) → "first screen ready", which is the first route the app
 *    reports (`createNavigationTracker().onReady`, `trackRoute`) or `markFirstScreenReady()`. That
 *    mark is a React passive effect: the first screen's commit, usually one frame before its pixels.
 *    Needs the native module; without it only `js_boot` exists.
 *  - js_boot: SDK `init` → first screen ready. Always measured for a cold start. It starts when
 *    the entry file calls `init`, not when the bundle starts loading.
 *  - A cold start the user did not watch is not a cold start: a pre-warmed process (iOS 15+), a
 *    process created in the background (push, background fetch, receiver, job), a start that went
 *    to the background before the first screen, or one longer than a minute is reported with
 *    `excluded: <reason>` and NO value. A JS reload in a live process reports nothing.
 *  - warm_start: the process was alive and the app came back to the foreground. Measured natively
 *    (iOS `willEnterForeground`, Android activity `onCreate` / `onStart` → first frame drawn after
 *    it). That frame is the native window's; React may still be re-rendering. Native module only.
 *  - transition: navigation start → the commit that shows the destination route. Start is React
 *    Navigation's `__unsafe_action__` (the dispatch) or `markNavigationStart()`; the end is the
 *    container's `onStateChange` / the effect that calls `trackRoute`. Not included: the native
 *    push animation, data the screen loads afterwards. Absent when no start was marked, when the
 *    start is older than 10 s, for the first screen and for a view that begins on resume. A
 *    back-swipe dispatches only after its gesture finished, so it reads close to zero.
 *  - js_stall: the JS thread did not run a 100 ms timer on time. `value` is the longest stall in
 *    the view; a stall is counted from 250 ms of lateness. Lateness under-reads the real block by
 *    up to 100 ms (the timer may have been armed just before the block), never over-reads.
 *  - hang: the same for the native main thread, counted by the native module (iOS: time between
 *    two main run-loop activities, exact; Android: lateness of a 100 ms main-looper message, same
 *    under-read as above). ANRs proper are reported separately through ApplicationExitInfo.
 *  - Stalls and hangs between a navigation start and its commit belong to the DESTINATION view
 *    (rendering the new screen is what blocked), the rest to the view on screen.
 *  - Nothing is measured in the background; a view ends when the app is backgrounded and a new
 *    one (`view_type: "resume"`) starts on return.
 *
 * Cost: one 100 ms JS timer while in the foreground (a clock read and a compare per tick), one
 * synchronous native call per screen view, no per-frame work, no stacks.
 */
import { hashToUnit, type ArgusClient, type Unsubscribe } from '@getargus/core';
import type { AppStateTracker } from './lifecycle';

export const APP_START_EVENT = 'app_start';
export const SCREEN_VITALS_EVENT = 'screen_vitals';

export type MobileVitalName = 'cold_start' | 'warm_start' | 'transition' | 'js_stall' | 'hang';
export type MobileVitalRating = 'good' | 'needs-improvement' | 'poor';

/** A thread that does not respond for this long is a stall / hang; from `SEVERE_STALL_MS` a severe one. */
export const STALL_THRESHOLD_MS = 250;
export const SEVERE_STALL_MS = 2000;

/**
 * [good ≤, poor >] in ms. None of these is a published standard the way Web Vitals are:
 *  - cold_start 2 s / 5 s — 5 s is where Android vitals calls a cold start excessive; 2 s is the
 *    usual "feels fast" bar and leaves room above Apple's 400 ms first-frame advice, which is
 *    about the first frame, not a rendered React screen.
 *  - warm_start 1 s / 2 s — Android vitals: a warm start of 2 s or more is excessive.
 *  - transition 250 ms / 1 s — below the hang threshold the wait is not noticed as one; 1 s is the
 *    classic limit for keeping the user's flow of thought.
 *  - js_stall / hang 250 ms / 2 s on the LONGEST stall of the view, compared differently: good
 *    means no stall at all (value below 250), poor means a severe one (2 s or more). 250 ms is
 *    where Apple starts calling a delay a hang; 2 s is its bar for a severe one.
 */
export const MOBILE_VITAL_THRESHOLDS: Record<MobileVitalName, readonly [number, number]> = {
  cold_start: [2000, 5000],
  warm_start: [1000, 2000],
  transition: [250, 1000],
  js_stall: [STALL_THRESHOLD_MS, SEVERE_STALL_MS],
  hang: [STALL_THRESHOLD_MS, SEVERE_STALL_MS],
};

export function rateMobileVital(name: MobileVitalName, value: number): MobileVitalRating {
  const [good, poor] = MOBILE_VITAL_THRESHOLDS[name];
  if (name === 'js_stall' || name === 'hang') return value < good ? 'good' : value < poor ? 'needs-improvement' : 'poor';
  return value <= good ? 'good' : value <= poor ? 'needs-improvement' : 'poor';
}

export interface MobileVitalsOptions {
  /**
   * Share of sessions that report vitals, 0..1 (default 1). Uses the same deterministic session
   * hash as the client's `sampleRate`, so the two nest: the effective rate is the smaller one.
   */
  sampleRate?: number;
}

/** How often the JS thread is asked whether it is on time. */
export const JS_STALL_INTERVAL_MS = 100;
/** A navigation start older than this did not lead to the route change that follows. */
export const TRANSITION_MAX_MS = 10_000;
/** Longer than this is not slowness but a process that was not running (suspended, debugger, clock). */
export const IMPLAUSIBLE_MS = 60_000;
/** After a return to the foreground: when the natively measured warm start is collected. */
export const WARM_START_COLLECT_MS = 1000;

/* ------------------------------------------------------- structural native API */

export interface NativeAppStartTiming {
  consumed?: boolean;
  since_process_start_ms?: number;
  since_native_init_ms?: number;
  process_start_source?: string;
  launch_hook?: boolean;
  prewarmed?: boolean;
  launched_in_background?: boolean;
  background_count?: number;
  foreground?: boolean;
  first_frame_ms?: number;
}

export interface NativePerformanceSample {
  hangs?: { count?: number; severe_count?: number; total_ms?: number; max_ms?: number };
  warm_starts?: { at_unix_ms?: number; duration_ms?: number; activity_recreated?: boolean }[];
}

/** The performance part of `@getargus/expo`. Every function is optional: older binaries lack them. */
export interface NativePerformanceLike {
  getAppStartTiming?(): NativeAppStartTiming | null | undefined;
  startHangMonitor?(options?: { thresholdMs?: number; severeMs?: number }): boolean;
  stopHangMonitor?(): void;
  takePerformanceSample?(): NativePerformanceSample | null | undefined;
}

export interface MobileVitalsDeps {
  native?: NativePerformanceLike | null | undefined;
  appState?: AppStateTracker | undefined;
  /** `client.clock.monotonic()` when `init` ran. */
  initMonotonic?: number;
  timers?: { setTimeout(fn: () => void, ms: number): unknown; clearTimeout(handle: unknown): void };
}

interface Stalls {
  count: number;
  severe: number;
  total: number;
  max: number;
}
const noStalls = (): Stalls => ({ count: 0, severe: 0, total: 0, max: 0 });
const addStalls = (into: Stalls, from: Stalls): void => {
  into.count += from.count;
  into.severe += from.severe;
  into.total += from.total;
  into.max = Math.max(into.max, from.max);
};

interface View {
  route: string;
  type: 'initial' | 'navigation' | 'resume';
  from: string | undefined;
  startedAt: number;
  transition: number | undefined;
  js: Stalls;
  hangs: Stalls;
}

const finite = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v >= 0;

const registry = new WeakMap<ArgusClient, MobileVitals>();

/** The collector `init` installed for this client, if any. */
export function getMobileVitals(client: ArgusClient | undefined): MobileVitals | undefined {
  return client ? registry.get(client) : undefined;
}

export class MobileVitals {
  private readonly rate: number;
  private readonly native: NativePerformanceLike | undefined;
  private readonly timers: NonNullable<MobileVitalsDeps['timers']>;
  private readonly initMonotonic: number;
  /** undefined until the first report needs to know (the session may not exist at `init`). */
  private sampled: boolean | undefined;
  private disposed = false;
  private cleanup: Unsubscribe[] = [];

  private foreground: boolean;
  private sawBackground = false;
  private appStartDone = false;
  private view: View | undefined;
  /** Route to resume on when the app comes back. */
  private parkedRoute: string | undefined;
  private navStart: number | undefined;
  /** Stalls since `navStart`: they belong to the screen being navigated to. */
  private pending = { js: noStalls(), hangs: noStalls() };
  private nativeHangs = false;

  private tickTimer: unknown;
  private tickExpected = 0;
  private warmTimer: unknown;

  constructor(
    private readonly client: ArgusClient,
    options: MobileVitalsOptions = {},
    deps: MobileVitalsDeps = {},
  ) {
    this.rate = Math.min(1, Math.max(0, options.sampleRate ?? 1));
    this.native = deps.native ?? undefined;
    this.initMonotonic = deps.initMonotonic ?? client.clock.monotonic();
    const g = globalThis as unknown as { setTimeout(fn: () => void, ms: number): unknown; clearTimeout(h: unknown): void };
    this.timers = deps.timers ?? { setTimeout: (fn, ms) => g.setTimeout(fn, ms), clearTimeout: (h) => g.clearTimeout(h) };
    this.foreground = deps.appState ? deps.appState.current() === 'foreground' : true;
    if (!this.foreground) this.sawBackground = true;
    if (!(this.rate > 0)) {
      this.sampled = false;
      return;
    }
    registry.set(client, this);
    if (deps.appState) {
      // Early: the view's report must already be queued when the background flush reads the queue.
      this.cleanup.push(deps.appState.early(this.guard((state) => (state === 'background' ? this.onBackground() : this.onForeground()))));
    }
  }

  /** False once the session turned out to be sampled out, or `sampleRate` is 0. */
  get active(): boolean {
    return !this.disposed && this.sampled !== false;
  }

  private guard<A extends unknown[]>(fn: (...args: A) => void): (...args: A) => void {
    return (...args: A): void => {
      try {
        fn(...args);
      } catch {
        this.client.health.sdkError();
      }
    };
  }

  /** Decides sampling on first use and starts the samplers for a sampled session. */
  private ready(): boolean {
    if (this.disposed) return false;
    if (this.sampled === undefined) {
      this.sampled = this.rate >= 1 || hashToUnit(this.client.getSessionId() ?? this.client.runtimeId) < this.rate;
      this.client.setCapability('mobile_vitals', this.sampled);
      if (this.sampled) this.startSamplers();
      else this.stopSamplers();
    }
    return this.sampled;
  }

  /* ------------------------------------------------------------------ samplers */

  private startSamplers(): void {
    try {
      this.nativeHangs = this.native?.startHangMonitor?.({ thresholdMs: STALL_THRESHOLD_MS, severeMs: SEVERE_STALL_MS }) === true;
    } catch {
      this.nativeHangs = false;
    }
    this.client.setCapability('mobile_vitals_native_hangs', this.nativeHangs);
    if (this.foreground) this.armTick();
  }

  private stopSamplers(): void {
    this.timers.clearTimeout(this.tickTimer);
    this.timers.clearTimeout(this.warmTimer);
    this.tickTimer = this.warmTimer = undefined;
    if (!this.nativeHangs) return;
    this.nativeHangs = false;
    try {
      this.native?.stopHangMonitor?.();
    } catch {
      /* nothing to stop */
    }
  }

  private armTick(): void {
    this.timers.clearTimeout(this.tickTimer);
    this.tickExpected = this.client.clock.monotonic() + JS_STALL_INTERVAL_MS;
    const handle = this.timers.setTimeout(this.tick, JS_STALL_INTERVAL_MS);
    (handle as { unref?: () => void } | undefined)?.unref?.(); // never keep a Node process alive
    this.tickTimer = handle;
  }

  private readonly tick = this.guard(() => {
    this.tickTimer = undefined;
    if (this.disposed || !this.foreground) return;
    const late = this.client.clock.monotonic() - this.tickExpected;
    if (late >= STALL_THRESHOLD_MS && late < IMPLAUSIBLE_MS) {
      const into = this.transitionOpen() ? this.pending.js : this.view?.js;
      if (into) addStalls(into, { count: 1, severe: late >= SEVERE_STALL_MS ? 1 : 0, total: late, max: late });
    }
    this.armTick();
  });

  /** Native hangs (and warm starts) since the last pull. */
  private pull(into: Stalls | undefined): void {
    if (!this.native?.takePerformanceSample) return;
    let sample: NativePerformanceSample | null | undefined;
    try {
      sample = this.native.takePerformanceSample();
    } catch {
      return;
    }
    const h = sample?.hangs;
    if (into && h && finite(h.count) && h.count > 0 && finite(h.total_ms) && finite(h.max_ms)) {
      addStalls(into, { count: h.count, severe: finite(h.severe_count) ? h.severe_count : 0, total: h.total_ms, max: h.max_ms });
    }
    for (const w of sample?.warm_starts ?? []) this.reportWarmStart(w);
  }

  /* ---------------------------------------------------------------- app start */

  /**
   * The first screen is on its way to the display. Called for the first recorded route; apps
   * without route tracking call `markFirstScreenReady()` from the root component's effect.
   */
  firstScreenReady = this.guard((route?: string) => {
    if (this.appStartDone || !this.ready()) return;
    this.appStartDone = true;
    const jsBoot = Math.max(0, this.client.clock.monotonic() - this.initMonotonic);
    let timing: NativeAppStartTiming | null | undefined;
    try {
      timing = this.native?.getAppStartTiming?.();
    } catch {
      timing = undefined;
    }
    // The process already reported its cold start: this JS runtime is a reload, not a start.
    if (timing?.consumed === true) return;
    const total = timing && finite(timing.since_process_start_ms) ? timing.since_process_start_ms : undefined;
    const attributes: Record<string, unknown> = { start_type: 'cold', source: total !== undefined ? 'native' : 'js' };
    if (route) attributes.route = route;

    const excluded =
      timing?.prewarmed === true
        ? 'prewarmed'
        : timing?.launched_in_background === true
          ? 'background_launch'
          : this.sawBackground || !this.foreground || (timing?.background_count ?? 0) > 0 || timing?.foreground === false
            ? 'backgrounded'
            : (total ?? jsBoot) >= IMPLAUSIBLE_MS
              ? 'implausible'
              : undefined;
    let duration: number | undefined;
    if (excluded) {
      attributes.excluded = excluded;
      // Pre-warming happens before `main`: everything from JS start on was a normal, watched start.
      if (excluded === 'prewarmed') attributes.js_boot = { value: Math.round(jsBoot) };
    } else {
      attributes.js_boot = { value: Math.round(jsBoot) };
      if (total !== undefined) {
        duration = Math.round(total);
        attributes.cold_start = { value: duration, rating: rateMobileVital('cold_start', total) };
        // Milestones in ms since process start, like `timing` of web_vitals.
        const marks: Record<string, number> = { first_screen: duration };
        if (finite(timing?.since_native_init_ms)) marks.native_init = Math.max(0, Math.round(total - timing.since_native_init_ms));
        marks.js_init = Math.max(0, Math.round(total - jsBoot));
        if (finite(timing?.first_frame_ms)) marks.first_native_frame = Math.round(timing.first_frame_ms);
        attributes.timing = marks;
        if (timing?.launch_hook === false) attributes.launch_hook = false; // how the process was launched is unknown
      }
    }
    this.client.emit({
      kind: 'navigation',
      name: APP_START_EVENT,
      level: 'info',
      attributes,
      ...(duration !== undefined ? { duration_ms: duration } : {}),
    });
  });

  private reportWarmStart(w: { at_unix_ms?: number; duration_ms?: number; activity_recreated?: boolean }): void {
    if (!finite(w.duration_ms)) return;
    const attributes: Record<string, unknown> = { start_type: 'warm', source: 'native' };
    const route = this.view?.route ?? this.parkedRoute;
    if (route) attributes.route = route;
    if (typeof w.activity_recreated === 'boolean') attributes.activity_recreated = w.activity_recreated;
    const plausible = w.duration_ms < IMPLAUSIBLE_MS;
    const value = Math.round(w.duration_ms);
    if (plausible) attributes.warm_start = { value, rating: rateMobileVital('warm_start', w.duration_ms) };
    else attributes.excluded = 'implausible';
    this.client.emit({
      kind: 'navigation',
      name: APP_START_EVENT,
      level: 'info',
      attributes,
      ...(plausible ? { duration_ms: value } : {}),
      ...(finite(w.at_unix_ms) && w.at_unix_ms > 0 ? { occurredAtMs: w.at_unix_ms } : {}),
    });
  }

  /* -------------------------------------------------------------------- views */

  private transitionOpen(): boolean {
    return this.navStart !== undefined && this.client.clock.monotonic() - this.navStart <= TRANSITION_MAX_MS;
  }

  /** A navigation was requested (React Navigation `__unsafe_action__`, or the app's own mark). */
  navigationStarted = this.guard(() => {
    if (this.disposed || this.sampled === false) return;
    // What was pending for an earlier start that led nowhere stays with the screen it happened on.
    this.settlePending();
    // Hangs up to this point happened on the current screen, not on the way to the next one.
    if (this.sampled) this.pull(this.view?.hangs);
    this.navStart = this.client.clock.monotonic();
  });

  private settlePending(): void {
    if (this.view) {
      addStalls(this.view.js, this.pending.js);
      addStalls(this.view.hangs, this.pending.hangs);
    }
    this.pending = { js: noStalls(), hangs: noStalls() };
    this.navStart = undefined;
  }

  /** The route on screen changed; called by the navigation tracker after its own event. */
  routeChanged = this.guard((route: string) => {
    if (!route) return;
    this.firstScreenReady(route);
    if (!this.ready()) return;
    const now = this.client.clock.monotonic();
    if (!this.foreground) {
      // Navigation while in the background (deep link being processed): nothing was watched.
      this.parkedRoute = route;
      this.settlePending();
      return;
    }
    const previous = this.view;
    if (previous?.route === route) return;
    const open = this.transitionOpen();
    const transition = previous && open ? now - this.navStart! : undefined;
    if (previous) {
      if (!open) this.settlePending();
      // With a start mark the hangs since then are the destination's; without one, the old view's.
      this.pull(open ? this.pending.hangs : previous.hangs);
      this.report(previous, 'route_change', now);
    }
    const next: View = {
      route,
      type: previous ? 'navigation' : 'initial',
      from: previous?.route,
      startedAt: now,
      transition,
      js: this.pending.js,
      hangs: this.pending.hangs,
    };
    this.pending = { js: noStalls(), hangs: noStalls() };
    this.navStart = undefined;
    this.view = next;
  });

  private onBackground(): void {
    this.foreground = false;
    this.sawBackground = true;
    this.timers.clearTimeout(this.tickTimer);
    this.timers.clearTimeout(this.warmTimer);
    this.tickTimer = this.warmTimer = undefined;
    if (this.sampled !== true) return;
    const view = this.view;
    this.settlePending();
    this.pull(view?.hangs);
    if (!view) return;
    this.view = undefined;
    this.parkedRoute = view.route;
    this.report(view, 'background', this.client.clock.monotonic());
  }

  private onForeground(): void {
    this.foreground = true;
    if (this.sampled !== true) return;
    this.armTick();
    if (this.parkedRoute && !this.view) {
      this.view = { route: this.parkedRoute, type: 'resume', from: undefined, startedAt: this.client.clock.monotonic(), transition: undefined, js: noStalls(), hangs: noStalls() };
    }
    // The native side stamps the warm start on the first frame after the return, which is about
    // now; collect it a moment later instead of making native call into JS.
    if (this.native?.takePerformanceSample) {
      this.timers.clearTimeout(this.warmTimer);
      const handle = this.timers.setTimeout(
        this.guard(() => {
          this.warmTimer = undefined;
          if (!this.disposed && this.foreground) this.pull(this.transitionOpen() ? this.pending.hangs : this.view?.hangs);
        }),
        WARM_START_COLLECT_MS,
      );
      (handle as { unref?: () => void } | undefined)?.unref?.();
      this.warmTimer = handle;
    }
  }

  private report(view: View, reason: 'route_change' | 'background', now: number): void {
    const attributes: Record<string, unknown> = { route: view.route, view_type: view.type, reported_on: reason };
    if (view.from) attributes.from = view.from;
    if (view.transition !== undefined && view.transition >= 0) {
      attributes.transition = { value: Math.round(view.transition), rating: rateMobileVital('transition', view.transition) };
    }
    const stalls = (name: 'js_stall' | 'hang', s: Stalls): void => {
      attributes[name] = {
        value: Math.round(s.max),
        rating: rateMobileVital(name, s.max),
        count: s.count,
        severe: s.severe,
        total: Math.round(s.total),
      };
    };
    stalls('js_stall', view.js);
    // Absent, never 0, where the main thread is not watched (no native module).
    if (this.nativeHangs) stalls('hang', view.hangs);
    this.client.emit({
      kind: 'navigation',
      name: SCREEN_VITALS_EVENT,
      level: 'info',
      duration_ms: Math.max(0, Math.round(now - view.startedAt)),
      attributes,
    });
  }

  dispose(): void {
    if (this.disposed) return;
    this.stopSamplers();
    this.disposed = true;
    if (registry.get(this.client) === this) registry.delete(this.client);
    for (const c of this.cleanup.splice(0)) {
      try {
        c();
      } catch {
        /* ignore */
      }
    }
  }
}

/** Installs the collector for `client`. Never throws; `sampleRate: 0` yields an inert collector. */
export function installMobileVitals(client: ArgusClient, options: MobileVitalsOptions = {}, deps: MobileVitalsDeps = {}): MobileVitals {
  return new MobileVitals(client, options, deps);
}

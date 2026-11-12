/**
 * Web Vitals (LCP, CLS, INP, TTFB, FCP) and page-load timing, read straight from
 * `PerformanceObserver` — no third-party package.
 *
 * One `navigation` / `web_vitals` event per page view, emitted when the page is first hidden
 * (visibilitychange → hidden, pagehide) or when an SPA route change ends the view.
 *
 * Deliberate simplifications versus the reference definitions (keep this list honest):
 *  - One report per page view. A view is final the first time the page is hidden; shifts and
 *    interactions after the tab becomes visible again on the same route are not reported.
 *  - Soft (SPA) navigations carry CLS and INP only. Browsers emit LCP / FCP / TTFB once per
 *    document, so those belong to the hard navigation's view. No soft-navigation LCP heuristic.
 *  - `firstHiddenTime` is known only from the moment this collector is installed (the
 *    `visibility-state` entries are not consulted). A page that was hidden and shown again before
 *    the SDK loaded can therefore report a background-inflated LCP / FCP.
 *  - INP: interactions are grouped by `interactionId` only (no merging of entries that share a
 *    rendering frame), the 10 longest are kept and the reported value is the
 *    `floor(interactions / 50)`-th longest. Where `performance.interactionCount` is missing, the
 *    interaction count is estimated from the interactionId range of the entries seen (ids grow by
 *    7 per interaction in Chromium). With `durationThreshold: 40`, a soft view whose interactions
 *    were all faster than 40 ms reports no INP (hard views still get one via `first-input`), which
 *    biases the INP of soft views slightly upwards.
 *  - LCP is finalised on the first trusted keydown / click or when the view ends; scroll is left
 *    to the browser (it stops emitting LCP candidates itself).
 *  - A route change does not report the ending view at once: Chrome delivers an Event Timing entry
 *    only after the next paint, so the click that caused the navigation is not known yet (seen in
 *    real Chrome: the same click was reported as INP in one run and missing in the next). The view
 *    stays open for late entries that STARTED in it for up to 1 s, or until the page is hidden or
 *    the route changes again. An interaction whose next paint takes longer than that is lost.
 *  - bfcache restores start a new view (`back_forward_cache`) with CLS / INP only.
 *  - iframes are not covered: only entries visible to the top-level observer are counted.
 */
import { hashToUnit, type ArgusClient, type Unsubscribe } from '@getargus/core';
import { currentRoute, watchRoute } from './navigation';

export const WEB_VITALS_EVENT = 'web_vitals';

export type VitalName = 'lcp' | 'cls' | 'inp' | 'ttfb' | 'fcp';
export type VitalRating = 'good' | 'needs-improvement' | 'poor';

/** [good ≤, poor >] — the published Web Vitals thresholds (ms, CLS unitless). */
export const VITAL_THRESHOLDS: Record<VitalName, readonly [number, number]> = {
  lcp: [2500, 4000],
  cls: [0.1, 0.25],
  inp: [200, 500],
  ttfb: [800, 1800],
  fcp: [1800, 3000],
};

export function rateVital(name: VitalName, value: number): VitalRating {
  const [good, poor] = VITAL_THRESHOLDS[name];
  return value <= good ? 'good' : value <= poor ? 'needs-improvement' : 'poor';
}

export interface WebVitalsOptions {
  /**
   * Share of sessions that report vitals, 0..1 (default 1). Uses the same deterministic session
   * hash as the client's `sampleRate`, so the two nest: the effective rate is the smaller one.
   */
  sampleRate?: number;
}

const CLS_WINDOW_MS = 5000;
const CLS_GAP_MS = 1000;
const INP_DURATION_THRESHOLD_MS = 40;
const INP_KEPT = 10;
/** How long a view ended by a route change waits for entries that started in it. */
export const ROUTE_CHANGE_SETTLE_MS = 1000;

interface Entry {
  name: string;
  startTime: number;
  duration: number;
  value?: number; // layout-shift
  hadRecentInput?: boolean; // layout-shift
  interactionId?: number; // event / first-input
}
interface ObserverLike {
  observe(init: Record<string, unknown>): void;
  takeRecords?(): Entry[];
  disconnect(): void;
}
interface ObserverCtor {
  new (cb: (list: { getEntries(): Entry[] }) => void): ObserverLike;
  supportedEntryTypes?: readonly string[];
}
interface NavTiming {
  type?: string;
  activationStart?: number;
  responseStart?: number;
  domInteractive?: number;
  domContentLoadedEventEnd?: number;
  loadEventEnd?: number;
}

function observerCtor(win: Window): ObserverCtor | undefined {
  const ctor = (win as unknown as { PerformanceObserver?: ObserverCtor }).PerformanceObserver;
  return typeof ctor === 'function' ? ctor : undefined;
}

/** False where there is nothing to observe; `init` then reports the capability as off. */
export function webVitalsSupported(win: Window = window): boolean {
  try {
    return observerCtor(win) !== undefined && typeof win.performance?.now === 'function';
  } catch {
    return false;
  }
}

interface Interaction {
  id: number;
  duration: number;
}

/** State of one page view (a document load or one SPA route). */
interface View {
  route: string;
  navigationType: string;
  /** Hard views own the once-per-document metrics (LCP, FCP, TTFB, load timing). */
  hard: boolean;
  /** `performance.now()` at view start; entries that started earlier belong to the previous view. */
  start: number;
  reported: boolean;
  cls: number;
  clsWindow: number;
  clsWindowStart: number;
  clsLast: number;
  longest: Interaction[];
  byId: Map<number, Interaction>;
  minId: number;
  maxId: number;
  /** `performance.interactionCount` at view start, where the browser has it. */
  baseCount: number | undefined;
  /** The same counter when a route change ended the view (its report is built later). */
  endCount: number | undefined;
}

const round = (v: number, digits = 0): number => {
  const f = 10 ** digits;
  return Math.round(v * f) / f;
};

/**
 * Installs the observers. No-op (returns a no-op teardown) without `PerformanceObserver`, when
 * the session is sampled out, or when `sampleRate` is 0. Never throws into the page.
 */
export function installWebVitalsCollector(client: ArgusClient, options: WebVitalsOptions = {}, win: Window = window): Unsubscribe {
  const noop: Unsubscribe = () => {};
  const Ctor = webVitalsSupported(win) ? observerCtor(win) : undefined;
  if (!Ctor) return noop;
  const rate = Math.min(1, Math.max(0, options.sampleRate ?? 1));
  if (!(rate > 0)) return noop;
  if (rate < 1 && hashToUnit(client.getSessionId() ?? client.runtimeId) >= rate) return noop;

  const perf = win.performance;
  const doc = win.document;
  const cleanup: Unsubscribe[] = [];
  const guard = <A extends unknown[]>(fn: (...args: A) => void) => (...args: A): void => {
    try {
      fn(...args);
    } catch {
      client.health.sdkError();
    }
  };

  const navEntry = (): NavTiming | undefined => {
    try {
      return perf.getEntriesByType?.('navigation')[0] as NavTiming | undefined;
    } catch {
      return undefined;
    }
  };
  const interactionCount = (): number | undefined => {
    const n = (perf as Performance & { interactionCount?: number }).interactionCount;
    return typeof n === 'number' ? n : undefined;
  };

  const nav0 = navEntry();
  // Prerendered pages are measured from activation, like every user-centric metric.
  const activationStart = Math.max(0, nav0?.activationStart ?? 0);
  const prerendered = activationStart > 0 || (doc as Document & { prerendering?: boolean }).prerendering === true;
  const hardType = prerendered ? 'prerender' : (nav0?.type ?? 'navigate');

  const newView = (hard: boolean, navigationType: string): View => ({
    route: currentRoute(win),
    navigationType,
    hard,
    start: hard ? 0 : perf.now(),
    reported: false,
    cls: 0,
    clsWindow: 0,
    clsWindowStart: 0,
    clsLast: -Infinity,
    longest: [],
    byId: new Map(),
    minId: Infinity,
    maxId: -Infinity,
    baseCount: hard ? 0 : interactionCount(),
    endCount: undefined,
  });
  let view = newView(true, hardType);
  /** The view a route change just ended, still collecting entries that started in it. */
  let closing: { view: View; timer: unknown } | undefined;
  /** An entry belongs to the view it started in, as long as that view's report is still open. */
  const viewAt = (startTime: number): View | undefined =>
    startTime >= view.start ? view : closing && startTime >= closing.view.start ? closing.view : undefined;

  // LCP / FCP candidates painted after the page was first hidden say nothing about loading.
  let firstHidden = doc.visibilityState === 'hidden' && !prerendered ? 0 : Infinity;
  let lcp: number | undefined;
  let lcpFinal = false;
  let fcp: number | undefined;
  const supported = { cls: false, inp: false };

  const onLcp = (e: Entry): void => {
    if (lcpFinal || e.startTime >= firstHidden) return;
    lcp = Math.max(0, e.startTime - activationStart); // the last candidate wins
  };
  const onPaint = (e: Entry): void => {
    if (e.name !== 'first-contentful-paint' || fcp !== undefined || e.startTime >= firstHidden) return;
    fcp = Math.max(0, e.startTime - activationStart);
  };
  const onShift = (e: Entry): void => {
    if (e.hadRecentInput || typeof e.value !== 'number') return;
    const view = viewAt(e.startTime); // shadows the current view on purpose: may be the closing one
    if (!view) return;
    // Session window: shifts less than 1 s apart, the window at most 5 s long. CLS = worst window.
    if (e.startTime - view.clsLast < CLS_GAP_MS && e.startTime - view.clsWindowStart < CLS_WINDOW_MS) {
      view.clsWindow += e.value;
    } else {
      view.clsWindow = e.value;
      view.clsWindowStart = e.startTime;
    }
    view.clsLast = e.startTime;
    if (view.clsWindow > view.cls) view.cls = view.clsWindow;
  };
  const onInteraction = (e: Entry): void => {
    const id = e.interactionId;
    const view = id ? viewAt(e.startTime) : undefined; // 0 / undefined: not a discrete interaction
    if (!id || !view) return;
    view.minId = Math.min(view.minId, id);
    view.maxId = Math.max(view.maxId, id);
    const known = view.byId.get(id);
    if (known) {
      // keydown/keyup or pointerdown/up/click of one interaction: its latency is the longest part.
      known.duration = Math.max(known.duration, e.duration);
    } else {
      const last = view.longest[view.longest.length - 1];
      if (view.longest.length >= INP_KEPT && last && e.duration <= last.duration) return;
      const entry = { id, duration: e.duration };
      view.byId.set(id, entry);
      view.longest.push(entry);
    }
    view.longest.sort((a, b) => b.duration - a.duration);
    for (const dropped of view.longest.splice(INP_KEPT)) view.byId.delete(dropped.id);
  };

  const observers: { o: ObserverLike; handle: (e: Entry) => void }[] = [];
  const observe = (type: string, handle: (e: Entry) => void, extra: Record<string, unknown> = {}): boolean => {
    try {
      const types = Ctor.supportedEntryTypes;
      if (types && !types.includes(type)) return false;
      const each = guard((entries: Entry[]) => entries.forEach(handle));
      const o = new Ctor((list) => each(list.getEntries()));
      o.observe({ type, buffered: true, ...extra });
      observers.push({ o, handle: guard(handle) });
      return true;
    } catch {
      return false; // unknown entry type on an old engine
    }
  };
  /** Entries queued but not yet delivered must count for the view that is ending. */
  const drain = (): void => {
    for (const { o, handle } of observers) {
      try {
        o.takeRecords?.().forEach(handle);
      } catch {
        /* ignore */
      }
    }
  };

  observe('largest-contentful-paint', onLcp);
  observe('paint', onPaint);
  supported.cls = observe('layout-shift', onShift);
  supported.inp = observe('event', onInteraction, { durationThreshold: INP_DURATION_THRESHOLD_MS });
  // The first interaction is reported whatever its duration, so a fast page still gets an INP.
  observe('first-input', onInteraction);

  const inpOf = (v: View): { value: number; interactions: number } | undefined => {
    if (v.longest.length === 0) return undefined;
    const native = v.endCount ?? interactionCount();
    const estimated = Number.isFinite(v.minId) ? Math.round((v.maxId - v.minId) / 7) + 1 : 0;
    const count = Math.max(native !== undefined && v.baseCount !== undefined ? native - v.baseCount : estimated, v.longest.length);
    // One outlier is ignored per 50 interactions (≈ p98), as in the reference definition.
    const picked = v.longest[Math.min(v.longest.length - 1, Math.floor(count / 50))]!;
    return { value: picked.duration, interactions: count };
  };

  const report = (v: View, reason: 'hidden' | 'route_change'): void => {
    if (v.reported) return;
    v.reported = true;
    drain();
    const attributes: Record<string, unknown> = { route: v.route, navigation_type: v.navigationType, reported_on: reason };
    let any = false;
    const put = (name: VitalName, value: number | undefined, digits = 0): void => {
      if (value === undefined || !Number.isFinite(value) || value < 0) return;
      attributes[name] = { value: round(value, digits), rating: rateVital(name, value) };
      any = true;
    };
    let durationMs: number | undefined;
    if (v.hard) {
      put('lcp', lcp);
      put('fcp', fcp);
      const nav = navEntry();
      const responseStart = nav?.responseStart ?? 0;
      if (responseStart > 0 && responseStart <= perf.now()) put('ttfb', Math.max(0, responseStart - activationStart));
      const timing: Record<string, number> = {};
      const mark = (key: string, at: number | undefined): void => {
        if (typeof at === 'number' && at > 0) timing[key] = round(Math.max(0, at - activationStart));
      };
      mark('dom_interactive', nav?.domInteractive);
      mark('dom_content_loaded', nav?.domContentLoadedEventEnd);
      mark('load', nav?.loadEventEnd);
      if (Object.keys(timing).length > 0) attributes.timing = timing;
      durationMs = timing.load;
    }
    if (supported.cls) put('cls', v.cls, 4);
    const inp = supported.inp ? inpOf(v) : undefined;
    if (inp) {
      put('inp', inp.value);
      attributes.interactions = inp.interactions;
    }
    if (!any) return; // nothing measurable for this view (soft view on an engine without layout-shift / event timing)
    client.emit({
      kind: 'navigation',
      name: WEB_VITALS_EVENT,
      level: 'info',
      attributes,
      ...(durationMs !== undefined ? { duration_ms: durationMs } : {}),
    });
  };

  const finalizeLcp = (): void => {
    if (lcpFinal) return;
    drain();
    lcpFinal = true;
  };
  const listen = (target: EventTarget, type: string, fn: (ev: Event) => void): void => {
    // Capture: run before the client's own background flush registered on the same target, so
    // the report is already queued when that flush reads the queue.
    const wrapped = guard(fn);
    target.addEventListener(type, wrapped, true);
    cleanup.push(() => target.removeEventListener(type, wrapped, true));
  };

  /** Sends the report of the view a route change ended (its settle time is over, or cut short). */
  const settle = (): void => {
    const c = closing;
    if (!c) return;
    win.clearTimeout(c.timer as number);
    drain(); // while `closing` is still set: queued entries that started in it must reach it
    closing = undefined;
    report(c.view, 'route_change');
  };
  const onHidden = (): void => {
    drain(); // before firstHidden moves: pending paint entries predate the hide
    if (firstHidden === Infinity) firstHidden = perf.now();
    lcpFinal = true;
    settle(); // same turn as the current view: one going-away request carries both
    report(view, 'hidden');
  };
  listen(doc, 'visibilitychange', () => {
    if (doc.visibilityState === 'hidden') onHidden();
  });
  listen(win, 'pagehide', onHidden);
  listen(win, 'pageshow', (ev) => {
    if (!(ev as PageTransitionEvent).persisted) return;
    settle();
    report(view, 'hidden'); // normally already sent by the pagehide that froze the page
    view = newView(false, 'back_forward_cache');
  });
  // Synthetic events (app code calling `.click()`) do not stop the browser's LCP reporting.
  const onInput = (ev: Event): void => {
    if (ev.isTrusted) finalizeLcp();
  };
  listen(win, 'keydown', onInput);
  listen(win, 'click', onInput);

  cleanup.push(
    watchRoute(
      win,
      guard(() => {
        if (currentRoute(win) === view.route) return;
        // watchRoute fires after the URL changed: the ending view keeps the route it started on.
        finalizeLcp(); // drains: everything already queued counts for the ending view
        settle(); // a route change during the previous one's settle time
        const ended = view;
        ended.endCount = interactionCount();
        view = newView(false, 'soft');
        if (ended.reported) return; // hidden earlier: that report was final
        closing = { view: ended, timer: win.setTimeout(guard(settle), ROUTE_CHANGE_SETTLE_MS) };
      }),
    ),
  );

  return () => {
    if (closing) win.clearTimeout(closing.timer as number);
    closing = undefined;
    for (const c of cleanup.splice(0)) {
      try {
        c();
      } catch {
        /* ignore */
      }
    }
    for (const { o } of observers.splice(0)) {
      try {
        o.disconnect();
      } catch {
        /* ignore */
      }
    }
  };
}

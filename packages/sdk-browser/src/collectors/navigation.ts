import { normalizePath, type ArgusClient, type Unsubscribe } from '@argus-sdk/core';

/** Current route as a normalised path (ids → `:id`, no query). Hash routers keep their hash path. */
export function currentRoute(win: Window = window): string {
  const loc = win.location;
  const hash = loc.hash && loc.hash.startsWith('#/') ? `#${normalizePath(loc.hash.slice(1))}` : '';
  return normalizePath(loc.pathname || '/') + hash;
}

interface RouteWatch {
  listeners: Set<() => void>;
  dispose: () => void;
}
const watches = new WeakMap<Window, RouteWatch>();

/**
 * Calls `cb` after every History API call / popstate / hashchange (the route may be unchanged:
 * subscribers compare `currentRoute` themselves). One patch per window shared by all subscribers,
 * so collectors never stack wrappers that could not be unwound in any order.
 */
export function watchRoute(win: Window, cb: () => void): Unsubscribe {
  let watch = watches.get(win);
  if (!watch) {
    const listeners = new Set<() => void>();
    const notify = (): void => {
      for (const fn of [...listeners]) {
        try {
          fn();
        } catch {
          /* a subscriber must never break the host's navigation */
        }
      }
    };
    const history = win.history;
    const originals: Partial<Record<'pushState' | 'replaceState', History['pushState']>> = {};
    const wrappers: Partial<Record<'pushState' | 'replaceState', History['pushState']>> = {};
    for (const method of ['pushState', 'replaceState'] as const) {
      const original = history[method];
      if (typeof original !== 'function') continue;
      originals[method] = original;
      const wrapper = function (this: History, ...args: Parameters<History['pushState']>): void {
        const result = original.apply(this, args);
        notify();
        return result;
      };
      wrappers[method] = wrapper;
      history[method] = wrapper;
    }
    win.addEventListener('popstate', notify);
    win.addEventListener('hashchange', notify);
    watch = {
      listeners,
      dispose: () => {
        for (const method of ['pushState', 'replaceState'] as const) {
          if (wrappers[method] && history[method] === wrappers[method]) history[method] = originals[method]!;
        }
        win.removeEventListener('popstate', notify);
        win.removeEventListener('hashchange', notify);
      },
    };
    watches.set(win, watch);
  }
  const w = watch;
  w.listeners.add(cb);
  return () => {
    w.listeners.delete(cb);
    if (w.listeners.size === 0 && watches.get(win) === w) {
      watches.delete(win);
      w.dispose();
    }
  };
}

/** History API + popstate/hashchange navigation events (`from` → `to`, route params normalised). */
export function installNavigationCollector(client: ArgusClient, win: Window = window): Unsubscribe {
  let last = currentRoute(win);
  let lastAt = client.clock.monotonic();
  client.emit({ kind: 'navigation', name: 'navigation', level: 'info', attributes: { to: last, initial: true } });

  return watchRoute(win, (): void => {
    try {
      const to = currentRoute(win);
      if (to === last) return;
      const now = client.clock.monotonic();
      client.emit({ kind: 'navigation', name: 'navigation', level: 'info', duration_ms: now - lastAt, attributes: { from: last, to } });
      last = to;
      lastAt = now;
    } catch {
      client.health.sdkError();
    }
  });
}

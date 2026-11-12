import { normalizePath, type ArgusClient, type Unsubscribe } from '@argus-sdk/core';

/** Current route as a normalised path (ids → `:id`, no query). Hash routers keep their hash path. */
export function currentRoute(win: Window = window): string {
  const loc = win.location;
  const hash = loc.hash && loc.hash.startsWith('#/') ? `#${normalizePath(loc.hash.slice(1))}` : '';
  return normalizePath(loc.pathname || '/') + hash;
}

/** History API + popstate/hashchange navigation events (`from` → `to`, route params normalised). */
export function installNavigationCollector(client: ArgusClient, win: Window = window): Unsubscribe {
  let last = currentRoute(win);
  let lastAt = client.clock.monotonic();
  client.emit({ kind: 'navigation', name: 'navigation', level: 'info', attributes: { to: last, initial: true } });

  const check = (): void => {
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
      check();
      return result;
    };
    wrappers[method] = wrapper;
    history[method] = wrapper;
  }
  win.addEventListener('popstate', check);
  win.addEventListener('hashchange', check);
  return () => {
    for (const method of ['pushState', 'replaceState'] as const) {
      if (wrappers[method] && history[method] === wrappers[method]) history[method] = originals[method]!;
    }
    win.removeEventListener('popstate', check);
    win.removeEventListener('hashchange', check);
  };
}

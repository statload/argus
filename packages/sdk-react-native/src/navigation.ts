/**
 * Navigation helpers (RFC §7): route name, previous route and time spent on the previous route.
 * Route params are OFF by default; when enabled they are scrubbed like any attribute.
 */
import { getClient, normalizePath, type ArgusClient } from '@argus-sdk/core';

export interface RouteLike {
  name: string;
  params?: unknown;
}

/** React Navigation state (structural): `routes[index]` is the focused route, possibly with nested state. */
export interface NavigationStateLike {
  index?: number;
  routes?: readonly { name?: string; params?: unknown; state?: NavigationStateLike | undefined }[];
}

/** A React Navigation container ref (`createNavigationContainerRef()` or `useNavigationContainerRef()`). */
export interface NavigationRefLike {
  getCurrentRoute?(): RouteLike | undefined;
  current?: { getCurrentRoute?(): RouteLike | undefined } | null;
}

export interface NavigationTrackerOptions {
  /** Attach the focused route's params as `attributes.params`. Default false. */
  includeParams?: boolean;
  /** Maps a route to the recorded name (e.g. to merge variants). Return undefined to skip the transition. */
  routeName?: (route: RouteLike) => string | undefined;
  /** Client to report to. Default: the client created by `init`. */
  client?: ArgusClient;
}

export interface NavigationTracker {
  /** Pass to `<NavigationContainer onReady>`: records the initial route. */
  onReady(): void;
  /** Pass to `<NavigationContainer onStateChange>`. */
  onStateChange(state?: NavigationStateLike): void;
  /** Records a route by name; for routers without a React Navigation state. */
  track(route: RouteLike | string): void;
  /** Name of the route recorded last. */
  current(): string | undefined;
}

/** Follows `routes[index]` down nested navigators to the focused leaf route. */
export function focusedRoute(state: NavigationStateLike | undefined): RouteLike | undefined {
  let current = state;
  let leaf: RouteLike | undefined;
  for (let depth = 0; current && depth < 32; depth++) {
    const routes = current.routes;
    if (!routes || routes.length === 0) break;
    const route = routes[typeof current.index === 'number' ? current.index : routes.length - 1];
    if (!route || typeof route.name !== 'string') break;
    leaf = route.params === undefined ? { name: route.name } : { name: route.name, params: route.params };
    current = route.state;
  }
  return leaf;
}

export function createNavigationTracker(ref?: NavigationRefLike | null, options: NavigationTrackerOptions = {}): NavigationTracker {
  let last: string | undefined;
  let lastAt = 0;

  const fromRef = (): RouteLike | undefined => {
    try {
      return ref?.getCurrentRoute?.() ?? ref?.current?.getCurrentRoute?.() ?? undefined;
    } catch {
      return undefined;
    }
  };

  const record = (route: RouteLike | undefined): void => {
    const client = options.client ?? getClient();
    if (!client || !route) return;
    try {
      const to = options.routeName ? options.routeName(route) : route.name;
      if (!to || to === last) return;
      const now = client.clock.monotonic();
      const attributes: Record<string, unknown> = last === undefined ? { to, initial: true } : { from: last, to };
      if (options.includeParams && route.params !== undefined) attributes.params = route.params;
      if (last === undefined) client.emit({ kind: 'navigation', name: 'navigation', level: 'info', attributes });
      else client.emit({ kind: 'navigation', name: 'navigation', level: 'info', duration_ms: now - lastAt, attributes });
      last = to;
      lastAt = now;
    } catch {
      client.health.sdkError();
    }
  };

  return {
    onReady: () => record(fromRef()),
    onStateChange: (state) => record(focusedRoute(state) ?? fromRef()),
    track: (route) => record(typeof route === 'string' ? { name: route } : route),
    current: () => last,
  };
}

let routeTracker: { client: ArgusClient; tracker: NavigationTracker } | undefined;

/**
 * expo-router friendly: call with `usePathname()` from an effect in the root layout. The path is
 * normalised (`/offers/123` → `/offers/:id`, no query). Pass `useSegments()` as `segments` to
 * record the route template (`/offers/[id]`) instead.
 */
export function trackRoute(pathname: string, opts: { segments?: readonly string[] } = {}): void {
  const client = getClient();
  if (!client || typeof pathname !== 'string') return;
  if (!routeTracker || routeTracker.client !== client) routeTracker = { client, tracker: createNavigationTracker(null, { client }) };
  const name = opts.segments && opts.segments.length > 0 ? `/${opts.segments.join('/')}` : normalizePath(pathname || '/');
  routeTracker.tracker.track(name);
}

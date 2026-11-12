# @argus-sdk/browser

Argus for the browser: early error / promise-rejection capture, fetch + XHR + navigation +
visibility collectors, Web Vitals, IndexedDB offline queue with memory fallback, gzip transport and a
best-effort keepalive/beacon flush on `pagehide`.

```ts
import { init, track, captureException } from '@argus-sdk/browser';

init({
  dsn: 'https://<ingest key>@ingest.example.com',
  release: 'web@1.2.0',
  artifactSetId: process.env.ARGUS_ARTIFACT_SET_ID,
  tracePropagationTargets: ['https://api.example.com'], // only these origins get `traceparent`
});
```

Call `init` before the framework boots so the global listeners are in place.

* **Errors** — `error` listener in the capture phase (script exceptions become error events,
  failed resource loads become low-priority `resource.error` network events),
  `unhandledrejection` + `rejectionhandled` (late-handled is recorded). Default browser behaviour
  is never prevented.
* **Network** — one owner per request (a fetch built on XHR is reported once), the SDK's own
  ingest calls are never instrumented. Recorded: method, allowlisted host, normalised route,
  status, duration, trace/request id. Never: bodies, query strings, headers.
* **Offline queue** — IndexedDB; private mode / quota / eviction errors fall back to memory and
  show up in `getHealth()` (`storage`, `capabilities.durable_spool`). `sendBeacon` success is not
  an ACK: the record stays queued and the server deduplicates by `event_id`.

## Web Vitals

On by default: LCP, CLS, INP, TTFB and FCP plus page-load timing, read from `PerformanceObserver`
directly (no extra dependency). One `navigation` / `web_vitals` event per page view, sent when the
page is first hidden or when an SPA route change ends the view; each metric carries its value and
its `good | needs-improvement | poor` rating, tagged with the normalised route (`/offers/:id`,
never ids or query strings) and the navigation type.

```ts
init({ dsn, webVitals: { sampleRate: 0.25 } }); // a quarter of sessions; `webVitals: false` turns it off
```

`webVitals.sampleRate` uses the same deterministic session hash as `sampleRate`, so the two nest
(the effective rate is the smaller one). Without `PerformanceObserver` the collector is a no-op
and `getHealth().capabilities.web_vitals` is `false`.
Query: `GET /api/v1/projects/{project}/stats/web-vitals?hours=24` → p75 per metric per route.

Limits worth knowing:

* SPA route changes report CLS and INP only — browsers emit LCP / FCP / TTFB once per document.
  Route changes are detected through the History API; `duration_ms` (page load) exists only for
  full page loads.
* A view is final the first time the page is hidden; what happens after the tab returns on the
  same route is not reported.
* Each metric needs its entry type in the browser (`layout-shift`, `event`,
  `largest-contentful-paint`); engines that lack one (CLS is Chromium-only today) simply omit that
  metric. Missing metrics are absent, not zero.
* INP is the reference definition minus frame-level grouping of entries; a route-change view whose
  interactions all took < 40 ms reports no INP.

## React — `@argus-sdk/browser/react`

```tsx
import { ArgusErrorBoundary } from '@argus-sdk/browser/react';
<ArgusErrorBoundary fallback={({ reset }) => <Retry onClick={reset} />}><App /></ArgusErrorBoundary>
```

## Next.js client — `@argus-sdk/browser/next`

```ts
// instrumentation-client.ts (Next >= 15.3; on older versions import from the earliest client entry)
import { initClient } from '@argus-sdk/browser/next';
initClient({ dsn: process.env.NEXT_PUBLIC_ARGUS_DSN! });
export { onRouterTransitionStart } from '@argus-sdk/browser/next';

// app/error.tsx and app/global-error.tsx
useEffect(() => { captureNextError(error, 'error'); }, [error]);
```

An error carrying a server `digest` is the reflection of an error the server SDK already
reported; it is recorded as `next.server_error.observed` (correlated by digest), not as a second
occurrence.

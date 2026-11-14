# @getargus/browser

Argus for the browser: early error / promise-rejection capture, fetch + XHR + navigation +
visibility collectors, Web Vitals, IndexedDB offline queue with memory fallback, gzip transport and a
best-effort keepalive/beacon flush on `pagehide`.

```ts
import { init, track, captureException } from '@getargus/browser';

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
* **Errors of a failed request** — an error is reported with the trace and span id of the request it
  came from, so Argus can prove the link through to the backend failure instead of showing two things
  that happened around the same time. Nothing to set up for: the error a `fetch` rejects with
  (also when wrapped: `new Error('…', { cause })`), tRPC client errors (which also name their call of
  an HTTP batch, `procedure_path`, so the link goes to that call's backend failure), errors that hold the
  `Response` or XHR (`error.response`, axios' `error.request`, `{ cause: response }`). For an error
  you build from a response yourself:

  ```ts
  const res = await fetch('/api/pay', { method: 'POST', body });
  if (!res.ok) {
    const err = new PaymentError(res.status);
    linkErrorToResponse(err, res);            // or: captureException(err, { response: res })
    throw err;
  }
  ```

  The link is made from the objects only, never from timing: an error thrown right after a failed
  request, a `response.clone()`, or a request you cancelled are not linked. A request to a host
  outside `tracePropagationTargets` is linked to its error too; no backend can be joined to it.
* **Offline queue** — IndexedDB; private mode / quota / eviction errors fall back to memory and
  show up in `getHealth()` (`storage`, `capabilities.durable_spool`). `sendBeacon` success is not
  an ACK: the record stays queued and the server deduplicates by `event_id`.

* **Flight recorder** — `breadcrumb()`, `mark()` and sampled-out telemetry wait in memory, per record class, and
  are sent only with an error, which then says what was kept and what had been evicted (`@getargus/core` README).
  The browser adds `network.offline` / `network.online` state marks (`collect.connectivity`) and carries
  the newest 50 entries over a full page load of the same tab and session: one scrubbed `sessionStorage` write on
  `pagehide` (0.5–0.6 ms in Chrome), nothing while the page lives (`recorderTail: false` switches it off).
  `recorder: { console: true }` also records `console.error` / `console.warn` — off by default.
* **Feature flags** — `setFlags`, `setFlag`, `watchFlags`, `openFeatureHook`: reported with errors and once per
  session.
* **Reproduction context** — `device.locale`, `timezone`, `browser` + major `browser_version`, `connection`
  (effective type at start) on every event, for the reproduction recipe; your own `device` wins,
  `collect: { deviceContext: false }` turns it off.

Scrubbing: what is masked by default (credentials, secrets after their name, e-mail, cards, phones, identity numbers,
IBANs, IP addresses, URL queries) and how to add your own rules (`scrub`, `beforeSend`) — see `@getargus/core`'s
README, "Scrubbing". The same rules run in this SDK before anything is stored and again in the server.

## What the SDK stores on the device and when

For the app's privacy text. Everything is per origin; nothing is stored in `localStorage`, and the SDK sets no
cookie. Without a DSN, with `enabled: false` or with consent withheld, **nothing at all is stored** (and no listener,
patch, timer or request exists either); `argus-build doctor --app-url` checks this in a real browser.

| What | Where | Content | Created | Removed |
|---|---|---|---|---|
| Event queue | IndexedDB database `argus-spool-<id>` (`<id>`: a hash of the DSN's host and key; `argus-spool-default` with a custom `transport`), object store `events` | events waiting to be sent, already scrubbed: errors, telemetry and their flight-recorder context; at most 10 000 events / 10 MiB | by the first delivery after `init` with a DSN and consent granted; not with `persist: false` (memory queue) | each event once the server confirmed it, after 72 h (errors 7 days), or over capacity; the whole database on `setConsent('withheld')` or `init({ consent: 'withheld' })`; an empty one an older SDK version created while disabled is deleted by a disabled `init` (where the browser can list databases) |
| Session | `sessionStorage` `argus.session.v1` | `{ id, startedAt, lastActivityAt }`: a random session id and two times, nothing about the user | with the first event of a session; updated at most every 5 s of activity | when the tab closes; on consent withheld |
| Recorder tail | `sessionStorage` `argus.recorder.v1` | the newest ≤ 50 flight-recorder entries (≤ 32 KiB, scrubbed) and the session id | once, on `pagehide`, so the next page of the same tab has the context (`recorderTail: false`: never) | read and removed by the next page load; on a back/forward-cache restore; on consent withheld |

### User interactions (on by default)

The SDK records what the user pressed, never what they typed or saw: clicks / taps, form submits, committed field
changes and the keys Enter, Escape, Tab and the arrows. Each is described by its element: tag, role, test id
(`testIdAttribute`, default `data-testid`), a short selector, the route shape of a same-origin link, and a name only
from wording the app's own code wrote (`data-argus-name`, `aria-label`, the field's `<label>`, button / tab / menu
item / checkbox text; never link, cell or other page text, nothing with a run of three digits). A field change carries
its input type and a length class (`empty`, `1-8`, `9-32`, `33-256`, `257+`) — a password or file input only its type;
the value itself is never read. They are held in memory (the flight recorder, at most 30 / 16 KiB) and **sent only
when something fails**: with an error, or with a request that got no answer or a 5xx (once; what was sent is not sent
again). Nothing inside an element with `data-argus-ignore` is recorded; `init({ collect: { interactions: false } })`
turns it off for the app; disabled or with consent withheld nothing is recorded. Reproductions use them (ADR 0040).

`setConsent('granted' | 'withheld')` (or `init({ consent })`) applies at run time: withheld removes the queue
database, both `sessionStorage` keys and every listener, patch and timer; events captured while it is withheld are
never sent, also not after consent is granted again.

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
  interactions all took < 40 ms reports no INP. A view without any interaction has no INP at all.
* A view ended by a route change is reported up to 1 s later (at once if the page goes away
  first): Chrome delivers the timing of the click that caused the navigation only after the next
  paint, and that click belongs to the view it started in.

An error is sent the moment it is captured: `sendBeacon` in the same task, before the batch timer
and the IndexedDB write, so an error thrown just before a navigation, a tab close or the browser
quitting still leaves. The event also stays queued and goes again with the next send under the same
`event_id` (the server keeps one occurrence). At most 3 such sends at once, then 1 per 10 s: an error
loop costs a few requests, the rest go with the batch.

Delivery when the page goes away: the report is emitted in `visibilitychange` / `pagehide` and
sent in that same turn with `fetch(..., { keepalive: true })`, straight from memory — an unloading
document does not finish IndexedDB writes or any other async work. The record is still spooled; if
the request is not confirmed it is sent again on the next page load with the same `event_id`.

Verified in headless Chrome (`scripts/p1-real-e2e.sh`): values equal Chrome's own LCP / FCP /
TTFB / layout-shift entries, INP after real pointer and key input, tab close, tab switch,
navigating away, a 1.5 s bounce, and a client-side route change. `scripts/next-matrix.sh` (G8) runs
real production builds in Chromium, Firefox and WebKit (Playwright, headless): errors to the source
line, delivery when the page navigates away, the tab closes or the whole browser quits in the
same task as the error (100 repetitions per engine, none lost), `sendBeacon` when the keepalive fetch
is refused, offline then the next visit (sent from IndexedDB), IndexedDB and Web Storage blocked
(sent from memory, reported as `queue_not_durable`), offline (nothing lost, sent once when back
online), a CSP that leaves Argus out (`csp_blocked`), and the app's own observers, `onerror`,
rejection events, fetch results and navigation timing compared with the SDK on and off. Not verified: Safari itself (WebKit is not Safari), bfcache restores (headless browsers
restored the page neither with nor without the SDK), prerendered pages, background tabs, and
mobile browsers killing a backgrounded tab.

## React — `@getargus/browser/react`

```tsx
import { ArgusErrorBoundary } from '@getargus/browser/react';
<ArgusErrorBoundary fallback={({ reset }) => <Retry onClick={reset} />}><App /></ArgusErrorBoundary>
```

## Next.js client — `@getargus/browser/next`

```ts
// instrumentation-client.ts (Next >= 15.3; on older versions import from the earliest client entry)
import { initClient } from '@getargus/browser/next';
initClient({ release: 'web@1.2.0' });
export { onRouterTransitionStart } from '@getargus/browser/next';

// app/error.tsx and app/global-error.tsx
useEffect(() => { captureNextError(error, 'error'); }, [error]);
```

`initClient()` takes the DSN from, in this order: the `dsn` option → the runtime
`<meta name="argus-dsn">` tag → `NEXT_PUBLIC_ARGUS_DSN`. With none of them the client is disabled;
it never throws. `getHealth().capabilities.dsn_source` says which one won (`option | meta | build`).
`artifactSetId` defaults to the id `withArgus` (`@getargus/build-tools/next`) compiled into the
build (`NEXT_PUBLIC_ARGUS_ARTIFACT_SET_ID`), so uploaded source maps match without any wiring.

### One build, several environments (runtime DSN)

`NEXT_PUBLIC_ARGUS_DSN` is inlined by `next build`: an image built once carries one DSN to every
environment. To decide per deployment, let the server render the value at request time:

```tsx
// app/layout.tsx — reads ARGUS_BROWSER_DSN (and ARGUS_ENVIRONMENT, ARGUS_RELEASE) when rendering
import { argusMetaTags } from '@getargus/node/next';

export const dynamic = 'force-dynamic'; // see "Static pages" below

export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <head>
        {argusMetaTags().map((m) => <meta key={m.name} name={m.name} content={m.content} />)}
      </head>
      <body>{children}</body>
    </html>
  );
}
```

```bash
ARGUS_BROWSER_DSN=https://<staging ingest key>@argus.example.com   # staging
ARGUS_BROWSER_DSN=https://<prod ingest key>@argus.example.com      # production; unset = browser SDK off
```

* Only `ARGUS_BROWSER_DSN` is published. The server's `ARGUS_DSN` is not sent to browsers unless
  you ask for it: `argusMetaTags({ fallbackToServerDsn: true })`.
* `argus-environment` / `argus-release` tags are used when `initClient` is not given
  `environment` / `release`.
* The tags are plain HTML in the server response, so reading them in `instrumentation-client`
  (which runs before hydration) is valid. Should the script run before the tag was parsed and no
  other DSN exists, `initClient` looks once more at `DOMContentLoaded`; errors thrown before that
  moment are not captured.
* **Static pages:** a statically prerendered page is rendered at build time, so its tags hold the
  build machine's values, exactly like `NEXT_PUBLIC_*`. Either render the root layout per request
  (`export const dynamic = 'force-dynamic'`, or `await connection()` from `next/server` in the
  layout) and give up static prerendering, or keep static pages and accept one DSN per build.
* Pages Router or a non-React template: `argusMetaHtml()` returns the same tags as an escaped
  HTML string.

Strict CSP: the browser posts to the Argus origin, which must be in `connect-src`. Take it from the
same runtime config (also exported from `@getargus/node/next-edge` for middleware):

```ts
import { argusConnectSrc } from '@getargus/node/next-edge';
const argus = argusConnectSrc(); // 'https://argus.example.com', or undefined when not configured
const csp = `default-src 'self'; connect-src 'self'${argus ? ` ${argus}` : ''}`;
```

An error carrying a server `digest` is the reflection of an error the server SDK already
reported; it is recorded as `next.server_error.observed` (correlated by digest), not as a second
occurrence.

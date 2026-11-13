# next-trpc — P1 acceptance fixture with real libraries

A real Next.js 15 (App Router) + tRPC 11 + BullMQ 6 app that fails on purpose in every way the
RFC lists for P1, so the capture paths can be verified against the real frameworks instead of fakes.

| Failure | Where | Capture path |
|---|---|---|
| Uncaught error, unhandled rejection | `app/client-lib.ts` | browser `error` / `unhandledrejection` |
| Render error | `app/page.tsx` → `app/error.tsx` | `captureNextError` (boundary) |
| Server component render | `server/listing.ts` via `app/rsc-boom` | `onRequestError` (render) + digest |
| Route handler | `server/fees.ts` via `app/api/boom` | `onRequestError` (route) |
| Server action | `app/action/actions.ts` | `onRequestError` (action) |
| tRPC mutation, tRPC queries in one HTTP batch, expected `FORBIDDEN` | `server/offer.ts`, `server/trpc.ts` | `createTrpcOnError` + middleware, request span via `wrapFetchHandler` |
| tRPC mutation whose PostgreSQL statement runs into `statement_timeout` (57014) | `server/reserve.ts` | `instrumentPg` (`instrumentation.ts`): the query span is the proven cause of the procedure's error; shape and fingerprint only |
| BullMQ job failing on both attempts | `worker/mail.ts` | `wrapProcessor` + `instrumentWorker` |
| Node uncaught exception | `worker/fatal.ts` | `uncaughtExceptionMonitor`, emergency record, next-start drain |

Run everything and assert the result (needs a running Argus, Redis and Chrome):

```bash
scripts/dev-pg.sh start && ARGUS_BIND=127.0.0.1:8790 argus all &   # Argus on $ARGUS_URL
redis-server --port 6390 --save "" &
ARGUS_URL=http://127.0.0.1:8790 ARGUS_DATABASE_URL=… scripts/p1-real-e2e.sh
```

The script does a real `next build`, uploads the build's own browser/server/worker source maps
with `argus-build upload next`, starts `next start`, clicks through the page in headless Chrome,
runs the worker and the fatal process, then `scripts/p1-real-e2e-check.py` asserts for each path:
one issue, the expected occurrence count, mechanism, level, the exact TS file + line + function,
route/procedure/job context, a browser→server trace for tRPC, and that no inputs or job data
were captured.

## Runtime browser DSN

The build contains no DSN (the script greps the client bundle for the ingest key). `app/layout.tsx`
renders `argusMetaTags()` per request (`dynamic = 'force-dynamic'`), `next start` is given
`ARGUS_BROWSER_DSN` and `ARGUS_ENVIRONMENT`, and `instrumentation-client.ts` calls `initClient()`
without a DSN. The checker asserts that browser sessions carry the environment that exists only
in the server's runtime environment.

## Artifact set id without wiring

Neither `instrumentation.ts` nor `instrumentation-client.ts` passes an `artifactSetId`: `withArgus`
puts the build's ids into Next's `env`, and `register()` / `initClient()` read them from literals
Next replaces inside the SDK. The script checks the ids are in the browser chunks, the Node server
chunks and the Edge instrumentation bundle (`app/api/edge-ping` exists to have one), starts the
server without any id in its environment, and the frame-level assertions above prove browser and
server errors still symbolicate.

## Web Vitals in real Chrome

`scripts/p1-drive-vitals.mjs` runs four page views, each in its own Chrome process and profile
(killed afterwards, so nothing can be replayed from IndexedDB by a later load):

| Scenario | Page view ends by | Asserted from what the server stored |
|---|---|---|
| `/`, real click (`#work`, blocks 80 ms) + key press | closing the tab | LCP / FCP / TTFB equal to Chrome's own entries, CLS > 0 (the late banner), INP ≥ 80 ms, 3 interactions |
| `/` → client-side navigation to `/listings/42` → click | route change, then navigating away | `/` with `reported_on: route_change` and the INP of the link click; `/listings/:id` as a `soft` view with CLS + INP only |
| `/listings/7`, real click | another tab in front (`visibilityState: hidden`) | full report, route normalised to `/listings/:id` |
| `/listings/9`, no input, 1.5 s | navigating away before the first timed flush | full report without INP (nothing to measure) |

plus `GET …/stats/web-vitals` returning both routes with a p75 for every metric.

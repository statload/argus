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
| BullMQ job failing on both attempts | `worker/mail.ts` | `wrapProcessor` + `instrumentWorker` |
| Node uncaught exception | `worker/fatal.ts` | `uncaughtExceptionMonitor`, emergency record, next-start drain |

Run everything and assert the result (needs a running Argus, Redis and Chrome):

```bash
scripts/dev-pg.sh start && argus all &            # Argus on $ARGUS_URL
redis-server --port 6390 --save "" &
ARGUS_URL=http://127.0.0.1:8787 ARGUS_DATABASE_URL=… scripts/p1-real-e2e.sh
```

The script does a real `next build`, uploads the build's own browser/server/worker source maps
with `argus-build upload next`, starts `next start`, clicks through the page in headless Chrome,
runs the worker and the fatal process, then `scripts/p1-real-e2e-check.py` asserts for each path:
one issue, the expected occurrence count, mechanism, level, the exact TS file + line + function,
route/procedure/job context, a browser→server trace for tRPC, and that no inputs or job data
were captured.

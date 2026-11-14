# @getargus/node

Argus for Node.js servers and workers.

```ts
import { init, runWithContext, captureException, flush } from '@getargus/node';

init({
  dsn: process.env.ARGUS_DSN,
  release: 'api@1.2.0',
  spoolDir: '/var/lib/argus',   // persistent mount on self-hosted workers; omit on serverless
});
```

## Quick start

```ts
import { init } from '@getargus/node';
init(); // reads ARGUS_DSN, ARGUS_ENVIRONMENT (else NODE_ENV) and ARGUS_RELEASE
```

With no DSN anywhere the client is disabled and every call is a no-op.

## Moving call sites from a Sentry-style SDK

```ts
import * as Sentry from '@getargus/node/compat'; // was: '@sentry/node'

Sentry.init({});
Sentry.captureMessage('bank.key_unstable', { level: 'warning', tags: { provider }, fingerprint: ['bank', 'key'], extra: { ref } });
Sentry.addBreadcrumb({ category: 'http', message: 'GET /x', data: { status_code: 200 } });
Sentry.withScope((scope) => { scope.setTag('queue', name); Sentry.captureException(err); });
```

This is a call-shape shim, not protocol compatibility: `extra` becomes event attributes, `tags` and
`contexts` sub-objects of them, `setUser` keeps only the id, and breadcrumbs wait in memory and are
sent only together with an error (`breadcrumb()` in the main API; use `track()` for events that
matter on their own). On servers an error takes the breadcrumbs of its own trace, not other
requests'. The same module exists as `@getargus/browser/compat` and `@getargus/react-native/compat`.

## Fatal policy

* Only `uncaughtExceptionMonitor` is installed. No `uncaughtException` listener, the exit code
  and Node's default crash output are unchanged, nothing asynchronous is awaited while crashing.
* A bounded, already-scrubbed emergency record is written synchronously
  (`<spoolDir>/emergency`, or a temp dir) and drained on the next start with the same
  `event_id`. If the disk write fails the record is printed to stderr (`argus-emergency {...}`).
* Unhandled rejections: by default they are observed when they are fatal (monitor origin
  `unhandledRejection`). The SDK does not add an `unhandledRejection` listener because that would
  stop Node from terminating. `unhandledRejections: 'track'` is an explicit opt-in for
  non-fatal tracking (with late-handled records) and has exactly that side effect.
* `getHealth().capabilities` states what is covered: `unhandled_rejection` is
  `fatal_via_monitor`, `tracked_nonfatal` or `not_covered` (e.g. `--unhandled-rejections=warn`
  or an application listener), `fatal_delivery` is `next_start` or `best_effort`.

* Signals: the SDK adds no `SIGTERM` / `SIGINT` / `SIGHUP` / `exit` / `beforeExit` listener. Without an
  application handler the process is terminated by the signal exactly as without Argus; with one, the
  application decides the exit code.

Serverless / ephemeral disks: there is no durable queue; `await flush(2000)` before the
invocation ends. Fatal delivery there is best effort. Limits, measured (`test/process.test.ts`):
`flush(ms)` resolves within `ms` — `false` when the delivery cycle did not finish in time, `true` when it
ended, **also when it failed** (refused connection): `getHealth().queue_depth` says what is still queued.
An ingest that accepts the connection and never answers keeps a short-lived process alive until the request
times out (`delivery: { requestTimeoutMs }`, default 15 000 ms); lower it to fit the invocation's budget. A
`spoolDir` that cannot be written (read-only or full ephemeral disk) falls back to memory and reports
`durable_spool: false`.

## Memory

What the SDK holds is bounded: the spool (10 000 events / 10 MiB, kept in RAM too by the file spool), the
flight recorder and at most 1 000 events waiting for the spool. What the host sees as RSS also depends on V8:
a Node process that allocates more than about 1 MB/s grows its young generation up to 128 MiB (Node 24),
and the SDK's allocation (about 2.2 MiB/s at 150 events/s, 1.5 MiB/s with ingest unreachable) is enough to
do that in an otherwise idle worker. Measured on a dev machine (`scripts/sdk-cost/node-memory-growth.mjs`,
150 events/s, against the same worker without the SDK): +38 MiB RSS with ingest reachable, +66 MiB with it
unreachable. On a memory-tight host you can cap the young generation yourself — the SDK sets no V8 flags:

```sh
node --max-semi-space-size=8 server.js     # or NODE_OPTIONS=--max-semi-space-size=8
```

With it the same worker measured +24 MiB (ingest reachable) and +36 MiB (unreachable, most of it the full
spool). A smaller young generation means more frequent scavenges for the whole app; measure your own app
before and after.

### Cost per call (dependency integrations)

`scripts/sdk-cost/dependencies.mjs`, 2026-11-14, dev machine, loaded by parallel work (Apple M2, 8 cores,
macOS 26.6.2, Node 24.22.2, load average 60–300 during the run — wall times are unreliable, CPU time and
allocation are the figures to read). Local PostgreSQL 18 / Redis 8.10 over TCP, trivial statements; extra
process CPU µs and allocated bytes per call over the plain driver, median of 7 interleaved rounds (range):

| Call (plain round trip, wall) | in a request | outside a request | installed, no `init` |
|---|---|---|---|
| `pg` `Client.query` PK lookup (≈ 425 µs) | +49 µs (38–88), +4.7 KB | +8 µs (2–21), +1.4 KB | +3 µs (−9–15), +0 KB |
| `pg` `Pool.query` PK lookup (≈ 300 µs) | +61 µs (47–89), +5.8 KB | +15 µs (5–26), +2.3 KB | +2 µs, +0.1 KB |
| postgres.js `` sql`… where id = ${id}` `` (≈ 160 µs) | +47 µs (22–65), +4.9 KB | +16 µs (6–25), +1.2 KB | −0 µs, +0.1 KB |
| ioredis `GET` (≈ 280 µs) | +39 µs (23–83), +5.2 KB | +15 µs (−3–47), +1.6 KB | +9 µs, +0.2 KB |
| ioredis pipeline of 10 `GET`, per command (≈ 28 µs) | +17 µs (6–39), +4.8 KB | +6 µs (4–11), +1.5 KB | +1 µs, +0.2 KB |
| BullMQ trivial job, add + process (≈ 360 µs) | +365 µs (28–567), +41 KB (one span sent per job) | — | +26 µs, +0.7 KB |

CPU times on this machine run about 2–3× above an idle one (ADR 0016 measured +14–24 µs in a request and
+1–3 µs outside one on the same chip at low load). Inside a request most of the cost is building the
flight-recorder event of each successful call; per BullMQ job it is delivering that job's span. Heap kept
after `gc()`: 5–37 B per call over 8 000 calls (bounded flight recorder filling); whether a small residue
persists over very long runs is not settled yet (docs/STATUS.md "G16: bağımlılık çağrısı başına maliyet").

Scrubbing (credentials, secrets, e-mail, cards, phones, IBANs, IP addresses; your own rules with `scrub` and
`beforeSend`): `@getargus/core` README, "Scrubbing".

## Context

`runWithContext({ subject_id, request_id, … }, fn)` uses `AsyncLocalStorage`; there is no
process-global user or session. `setContext()` updates the current request only.

`withOperation(name, fn, options)` (`@getargus/core` README, "Operations") runs `fn` in
`runWithContext({ operation_id })`, so errors and spans inside carry the id. A worker job that is a business step:
`wrapProcessor((job) => withOperation('offer.notify', () => notify(job.data)))` — one run per attempt, the error
re-thrown, BullMQ's retries unchanged.

## Outcome expectations: work that breaks without an exception

A job can complete and have done nothing; a callback can succeed and never start the next step. Say what must
follow, where something happened, and say when it is durably done; Argus reports the expectation that was not
fulfilled in time (`unmet`), or fulfilled with a wrong value or state (`wrong`), as an issue of its own
(docs/adr/0039). Payment → order → worker, with one constant both sides import:

```ts
// outcomes.ts — shared by the API and the workers
import { defineOutcome } from '@getargus/node';
export const orderPaid = defineOutcome<{ amount: string; currency: string }, 'paid'>('order.paid', { within: '2m', states: ['paid'], critical: true });

// payment callback (HTTP handler or tRPC procedure), AFTER the capture is committed
await db.transaction(async (tx) => markCaptured(tx, payment));
orderPaid.expect(payment.orderId, { amount: payment.amount.toString(), currency: payment.currency });
await orderQueue.add('settle', { orderId: payment.orderId });

// the BullMQ job, AFTER the order row is paid (not when the job merely returns)
const order = await settleOrder(job.data.orderId);
if (order.state === 'paid') orderPaid.fulfil(order.id, { amount: order.total.toString(), currency: order.currency }, 'paid');
```

* **Where the calls go.** `expect` after the fact is durable (an expectation of something rolled back cannot be
  met); `fulfil` where the consequence is durable, inside every path that can produce it (the job, the
  reconciliation cron, an admin action) — not after "job completed". A job that completes without calling
  `fulfil` is exactly what this catches ("the worker ran, completed, wrote nothing").
* **The key** names ONE occurrence (an order id, an invoice id, a refund id): a second `expect` with the same
  key is a duplicate, never a second expectation. Never personal data: it is digested on the server (keyed
  HMAC) before storage; `showKey: true` keeps it as scrubbed text to see in examples. A key the SDK's scrubber
  rewrites (an e-mail, a phone number with `+`) is refused by the server.
* **Values** are compared, never stored: numbers and decimal text are one value (`'120.50'` = `120.5`); pass
  a decimal as its string. `states` lists the correct results; `fulfil(key, values, state)` reports one.
* **Retries, re-deliveries, order:** a fulfilment that arrives first waits for its expectation; the first
  fulfilment decides and later ones are counted; one that arrives after the deadline turns `unmet` into
  `late`. Lost telemetry on the fulfilling side (SDK drops in its health report) makes it `unknown`, never
  `unmet`. Use the file spool (default) on workers so a restart does not lose a `fulfil`.
* **Without app code:** a rule over events the app already sends (an operation's result, a job's span) —
  `PUT /api/v1/projects/{project}/outcomes/{name}` with `{ "rule": { "trigger": …, "fulfil": …, "within_seconds": n } }`.
* Without the constant: `expectOutcome(name, { key, within, values, states, critical })` and
  `fulfilOutcome(name, { key, values, state })`. Each returns whether it was sent; neither throws, waits or
  changes anything; a disabled SDK sends nothing.

## Release check without Next.js

`argus-build verify --release <r> --platform node --app-url <url>` calls `/api/argus-verify?nonce=<token>`:

```ts
if (handleVerifyRequest(req, res)) return; // first in an http handler; Express: app.use(handleVerifyRequest)
```

It reports one error carrying the token and answers 500, only while `ARGUS_VERIFY=1` and the SDK is enabled;
otherwise it does nothing.

## Integrations (no dependency on the libraries; structurally typed)

```ts
// Next.js — instrumentation.ts (Node runtime; use '@getargus/node/next-edge' on Edge)
import { register, onRequestError } from '@getargus/node/next';
// Next.js — browser DSN per deployment instead of per build (also in '@getargus/node/next-edge')
import { argusMetaTags, argusConnectSrc } from '@getargus/node/next';

// tRPC — one options object for both; the request span comes from wrapFetchHandler
import { createTrpcOnError, createTrpcMiddleware, type TrpcOptions } from '@getargus/node/trpc';
const argusTrpc: TrpcOptions<Context> = {
  subject: (ctx) => ctx.userId,                                        // the call's user, from tRPC's context
  classify: (err) => (err.cause instanceof DomainError ? 'expected' : undefined), // 'error' | 'expected' | 'ignore'
  attributes: ({ error }) => (error?.cause instanceof DomainError ? { reason: error.cause.reason } : undefined),
  expectedPerMinute: 60,                                               // per tRPC code; the rest counted as `throttled`
};
const procedure = t.procedure.use(createTrpcMiddleware(argusTrpc));   // first, before auth / input
export const POST = wrapFetchHandler((req) => fetchRequestHandler({ …, req, onError: createTrpcOnError(argusTrpc) }));

// BullMQ — every worker and producer of the process, once at startup (after init)
import * as bullmq from 'bullmq';
import { instrumentBullmq } from '@getargus/node/bullmq';
instrumentBullmq(bullmq);                                   // { monitor: true } for repeatable jobs
// …or per worker: new Worker('mail', wrapProcessor(processor), opts) + instrumentWorker(worker),
// and per job: queue.add('send', data, withJobTrace({ attempts: 3 }))

// Scheduled jobs: alert when a run is missing, late, failing or stuck
import { monitor, checkIn } from '@getargus/node';
await monitor('nightly-report', { cron: '0 3 * * *', timezone: 'Europe/Istanbul' }, () => buildReport());
new Worker('mail', wrapProcessor(processor, { monitor: true }), opts); // repeatable BullMQ jobs report themselves

// Spans (kind: "span" events with W3C context)
import { wrapHttpHandler, withSpan, startSpan } from '@getargus/node';

// Dependencies: PostgreSQL (pg or postgres.js), Redis (ioredis), outgoing HTTP — each opt-in
import { instrumentPg, traceQuery } from '@getargus/node/pg';
import { instrumentPostgres } from '@getargus/node/postgres';
import { instrumentRedis } from '@getargus/node/redis';
import { instrumentHttp } from '@getargus/node/http';
instrumentPg(pg);          // or a Pool / Client; { slowMs: 500, sampleRate: 0, maxSentPerMinute: 30 }
instrumentPostgres(sql);   // where the client is created: covers every module that imports it; Drizzle included
instrumentRedis(redis);    // the connection, where it is created (or the class outside Next); { slowMs, keyPattern }
instrumentHttp();          // global fetch + http(s).request; { slowMs, ignoreUrls, host: (h) => …, route: (url, r) => … }
```

* Disabled (no DSN, `enabled: false`): `init` creates no directory and adds no `process` listener, the
  instrument functions above (and `/bullmq`'s) patch nothing after it, and it removes what they patched before it.
  With consent withheld the process listeners and the spool directory wait for `setConsent('granted')`.

* Next.js artifact set id: `register()` (`/next` and `/next-edge`) defaults `artifactSetId` to
  `ARGUS_SERVER_ARTIFACT_SET_ID`, which `withArgus` from `@getargus/build-tools/next` compiles
  into the server bundle — no `artifactSetId: process.env.…` in `instrumentation.ts`. With
  `@getargus/node` in `serverExternalPackages`, Next 15.5.29 still compiles the instrumentation's
  `@getargus/node/next`, so the id is inlined (verified, `scripts/next-matrix.sh` build `external`);
  a setup that loads the SDK uncompiled must pass the option or set the variable in the server's
  environment (the build prints a note).
* Next.js Edge runtime: `@getargus/node/next` resolves to the Edge entry (`/next-edge`) under
  Next's `edge-light` condition, so a root layout that imports `argusMetaTags` from it still builds
  when a page below it sets `runtime = 'edge'`. `onRequestError` in `instrumentation.ts` must
  forward on both runtimes (`NEXT_RUNTIME === 'edge'` → `/next-edge`), as the file `argus-build
  setup` writes does; otherwise render errors of Edge pages are dropped (`argus-build doctor` shows
  the gap `next:edge-errors`). On Edge there is no process or file system: no uncaught-exception /
  unhandled-rejection capture, no durable spool, no fatal delivery — reported in `sdk.health`
  capabilities. Self-hosted (`next start`, `standalone`), Next reports an Edge **route handler's**
  error to the Node runtime's hook (attribute `runtime: nodejs`, route `/api/x/route`); Edge pages
  report from Edge. Verified per build by `scripts/next-matrix.sh` (docs/VERIFICATION.md G8-MATRIX).
* Next.js runtime browser config: `argusMetaTags()` returns `{ name, content }[]` for
  `<meta name="argus-dsn | argus-environment | argus-release">` in the root layout, read from
  `ARGUS_BROWSER_DSN`, `ARGUS_ENVIRONMENT` and `ARGUS_RELEASE` each time it is called;
  `initClient()` from `@getargus/browser/next` picks them up. `ARGUS_DSN` is published only with
  `{ fallbackToServerDsn: true }`; a malformed DSN publishes nothing. `argusMetaHtml()` is the
  escaped string form, `argusBrowserConfig()` the plain object, `argusConnectSrc()` the Argus
  origin for a CSP `connect-src`. Pure functions, no React. On a statically prerendered page the
  values are those of the build — see the `@getargus/browser` README for the trade-off.
* Next.js: where to instrument dependencies. A package that is not external is bundled twice, once into
  `instrumentation.ts` and once into the route handlers. Next's built-in `serverExternalPackages` list has
  `pg`, not `ioredis`, `bullmq` or `postgres`. Measured with Next 15.5.29, `next build` + `next start`,
  webpack and `--turbopack` alike: `instrumentRedis(Redis)`, `instrumentBullmq(bullmq)` and
  `instrumentPostgres(sql)` in `register()` patched only the instrumentation copy. The routes'
  `Redis.prototype`, `Worker.prototype` and postgres.js `Query` were other, unpatched objects, and no route
  command or statement was recorded; clients and workers created inside `register()` were. What reached
  the routes:
  - instrument where the client is created, in the module the routes import:
    `export const sql = instrumentPostgres(postgres(url))` (patches that bundle's `Query` class: a second
    route's own `postgres()` instance was covered too) and `export const redis = instrumentRedis(new Redis(url))`
    (that connection only; instrument each connection you create);
  - BullMQ: `instrumentWorker(worker)` / `wrapProcessor` where the worker is created, or
    `instrumentBullmq(bullmq)` in the module that creates the workers (a worker created in `register()` was
    patched by the call in `register()`);
  - or put `ioredis`, `bullmq`, `postgres` in `serverExternalPackages`: one copy, and the class-level calls
    in `register()` reached the routes (same prototypes, route commands and statements recorded).
    `instrumentPg(pg)` in `register()` patched the routes' `pg` with the default list.
* Dependencies: one span per PostgreSQL statement / Redis command, one `http.client` event per outgoing
  request, each a child of the request or job span it ran in — so a failed call is, to the server, the proven
  cause of the error that surfaced there. **Statements are sent as a literal-free shape and a fingerprint**
  (`SELECT … FROM offers WHERE id = ?`): the shape is assembled from keywords, identifiers and operators only,
  the lexer stops wherever it cannot tell where a literal ends, and non-DML statements are reduced to their
  first keyword. Bind parameters, rows, Redis values and arguments (a key is reduced to a pattern: `cart:*`),
  HTTP query strings, headers, bodies and every error *message* stay in the process. A failed or slow call is
  sent (30 a minute per statement at most); a successful one waits in the ring and is sent only with an error
  of its trace, or when its trace falls into `sampleRate`; outside a request it produces no event. Every call
  is counted into a histogram per statement and sent once a minute (`argus.dependency.stats`) — call
  `flushDependencyStats()` before `flush()` in a process that does not live that long. Known gaps: an
  identifier that application code builds from a value (a per-tenant table name) is part of the shape; a name
  in the *middle* of a Redis key survives the default pattern (`user:alice:profile` → `user:alice:*`; use
  `keyPattern: 'hash'`); `pg-cursor` / `pg-query-stream`, and postgres.js `.cursor()` / `.forEach()` /
  `.readable()` / `.writable()` / `.describe()` are not recorded (their duration is the consumer's); postgres.js
  reports no pool wait and no "in a transaction" (`traceQuery(text, run)` records one call of any driver). A
  tagged template's interpolations become placeholders in the shape (`sql(identifier)` included). Redis `QUIT` is
  connection teardown and not recorded. Call `instrument*` before the modules that keep their own reference to
  `fetch` / `http.request` are loaded.
* Database error messages: Drizzle's `Failed query: <statement>\nparams: <values>` is captured as the
  statement's literal-free shape and the number of parameters; a PostgreSQL data exception (SQLSTATE class
  22, `invalid input syntax for type uuid: "…"`) has its quoted input replaced by `"?"`. Both hold along the
  whole cause chain: a wrapper that copies the message (tRPC's `TRPCError` for a failing procedure, your own
  `new Error(\`save failed: ${err.message}\`)`) gets the rewritten text, and the `Failed query … params:` /
  class-22 text is rewritten wherever it appears, with or without the driver's error. Other messages are left
  to the scrubber.
* Validation errors: a ZodError (Zod 3 or 4, or any error with Standard Schema `issues`; zod is not imported),
  and a message that is its issues JSON, is sent as `Invalid input` plus one `path: code` line per issue — no
  submitted value, no unrecognised key, no custom message text (an application code such as `PHONE_INVALID`
  is kept). A tRPC input error groups per procedure (`TRPCError: Invalid input`, one issue whatever was sent).
* Outgoing HTTP routes: ids become `:id` and opaque tokens `:token` (`/fcm/send/<token>`, a signed key:
  16+ characters of the token alphabet that change character class often or hold three runs of digits; see
  `isOpaqueSegment`); `route: (url, route) => string | undefined` sets the reported route yourself.
* Routes: every `server` / `consumer` span carries `attributes.route` (the key of latency regressions): the path
  with ids → `:id` and no query, or the template you pass (`{ route: '/api/listings/[id]' }`); a tRPC call its
  procedure path, and it is the `server` span when no `wrapFetchHandler` request span encloses it; a BullMQ
  attempt `<queue>/<job name>`.
* tRPC: every call gets its own span (`trpc.<path>`, `procedure_path`, `batch_index`, `route`) under the request
  span, its own context (its `subject`) and its error reported in it; the input, the output and the
  context are never read (`subject` reads the one id you return). `classify(error, { path, type, code })`
  returns `error` (unhandled, level error), `expected` (handled warning, span not failed), `ignore`
  (nothing recorded) or `undefined` for the default: the 4xx-like codes in `TRPC_EXPECTED_CODES` are
  `expected`. `attributes` is asked again when a call fails, with `error` and `classification`: attach your
  reason code there. `expectedPerMinute` caps `expected` events per code and minute (UNAUTHORIZED from expired
  tokens); the rest stay on their spans and are counted in health as `throttled`. One thrown error is one
  event whichever layer sees it (middleware, `onError`, Next's hook,
  your own `captureException`). The client error of a call names the call (`procedure_path`), so the
  server links it to that call of the batch, not to the others. Subscriptions (SSE, WebSocket) get no
  span; their errors reach `onError` and are captured (docs/adr/0025).
* BullMQ: an execution is identified by `execution_id` (`ex1…`, a hash of queue namespace, job id and the
  job's creation time: letters only, so no scrub rule can mistake it for a number) plus `attempt`.
  `job_id` and the queue name are your text and are scrubbed like any attribute. The processor wrapper
  re-throws the original error; `failed` does not count the attempt twice and emits
  `bullmq.job.retries_exhausted` at the terminal state; worker `error` is an infrastructure
  signal (one report per distinct message and minute); `stalled` is a domain event. `DelayedError`,
  `WaitingError`, `WaitingChildrenError` and the manual rate limit are control flow, not failures. Worker
  events are observed through `emit`: no listener is added, so a worker without an `error` listener still
  prints its errors the way BullMQ does. `instrumentBullmq(bullmq)` patches the classes your code imports:
  `Worker` (`emit` and the processor boundary `callProcessJob`, sandboxed processors included) and the
  producers (`Queue.add` / `addBulk`, `FlowProducer.add` / `addBulk`): a job queued inside a request span
  gets its trace in `opts.telemetry.metadata` of a copy of your options, so its attempts are linked to that
  request — not for repeatable jobs, jobs that carry a trace or `omitContext`, or with BullMQ's own
  telemetry. Pass the module the application itself imports (ESM and CJS copies of bullmq are different classes). A BullMQ
  without `callProcessJob` reports events only (capability `bullmq_processor_boundary: false`). Verified with
  BullMQ 5.76.9 and 6.7.5 under injected faults (`scripts/bullmq-matrix`). Job data is never read.
* Monitors: `monitor(slug, schedule, fn)` sends `in_progress`, then `ok` or `error` with the duration, and
  re-throws. `checkIn(slug, status, { checkInId, durationMs, schedule })` is the manual form. A schedule
  (`'*/5 * * * *'`, `{ cron, timezone, graceSeconds, maxRuntimeSeconds }` or `{ everySeconds }`) creates the monitor
  on first use; alerts go through the project's alert rules (`trigger: "monitor"`). Check-ins are never sampled
  out. With BullMQ, `wrapProcessor(fn, { monitor: true })` monitors every job that has repeat options as
  `<queue>-<job name>` on the job's own `pattern`/`tz`/`every`; a failed attempt that will be retried is not
  reported as a failure. In a short-lived script call `await flush()` before exit.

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

Serverless / ephemeral disks: there is no durable queue; `await flush(2000)` before the
invocation ends. Fatal delivery there is best effort.

## Context

`runWithContext({ subject_id, request_id, … }, fn)` uses `AsyncLocalStorage`; there is no
process-global user or session. `setContext()` updates the current request only.

## Integrations (no dependency on the libraries; structurally typed)

```ts
// Next.js — instrumentation.ts (Node runtime; use '@getargus/node/next-edge' on Edge)
import { register, onRequestError } from '@getargus/node/next';
// Next.js — browser DSN per deployment instead of per build (also in '@getargus/node/next-edge')
import { argusMetaTags, argusConnectSrc } from '@getargus/node/next';

// tRPC
import { createTrpcOnError, createTrpcMiddleware } from '@getargus/node/trpc';
fetchRequestHandler({ …, onError: createTrpcOnError() });
const procedure = t.procedure.use(createTrpcMiddleware());

// BullMQ
import { wrapProcessor, instrumentWorker, withJobTrace } from '@getargus/node/bullmq';
const worker = new Worker('mail', wrapProcessor(processor), opts);
instrumentWorker(worker);
await queue.add('send', data, withJobTrace({ attempts: 3 }));

// Scheduled jobs: alert when a run is missing, late, failing or stuck
import { monitor, checkIn } from '@getargus/node';
await monitor('nightly-report', { cron: '0 3 * * *', timezone: 'Europe/Istanbul' }, () => buildReport());
new Worker('mail', wrapProcessor(processor, { monitor: true }), opts); // repeatable BullMQ jobs report themselves

// Spans (kind: "span" events with W3C context)
import { wrapHttpHandler, withSpan, startSpan } from '@getargus/node';

// Dependencies: PostgreSQL (pg), Redis (ioredis), outgoing HTTP — each opt-in
import { instrumentPg, traceQuery } from '@getargus/node/pg';
import { instrumentRedis } from '@getargus/node/redis';
import { instrumentHttp } from '@getargus/node/http';
instrumentPg(pg);          // or a Pool / Client; { slowMs: 500, sampleRate: 0, maxSentPerMinute: 30 }
instrumentRedis(Redis);    // or one connection; { slowMs: 100, keyPattern: 'prefix' | 'hash' | (key) => string }
instrumentHttp();          // global fetch + http(s).request; { slowMs: 1000, ignoreUrls, host: (h) => string }
```

* Next.js artifact set id: `register()` (`/next` and `/next-edge`) defaults `artifactSetId` to
  `ARGUS_SERVER_ARTIFACT_SET_ID`, which `withArgus` from `@getargus/build-tools/next` compiles
  into the server bundle — no `artifactSetId: process.env.…` in `instrumentation.ts`. If you list
  `@getargus/node` in `serverExternalPackages`, Next does not compile the SDK: pass the option
  yourself or set the variable in the server's environment (the build warns about it).
* Next.js runtime browser config: `argusMetaTags()` returns `{ name, content }[]` for
  `<meta name="argus-dsn | argus-environment | argus-release">` in the root layout, read from
  `ARGUS_BROWSER_DSN`, `ARGUS_ENVIRONMENT` and `ARGUS_RELEASE` each time it is called;
  `initClient()` from `@getargus/browser/next` picks them up. `ARGUS_DSN` is published only with
  `{ fallbackToServerDsn: true }`; a malformed DSN publishes nothing. `argusMetaHtml()` is the
  escaped string form, `argusBrowserConfig()` the plain object, `argusConnectSrc()` the Argus
  origin for a CSP `connect-src`. Pure functions, no React. On a statically prerendered page the
  values are those of the build — see the `@getargus/browser` README for the trade-off.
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
  `keyPattern: 'hash'`); `pg-cursor` / `pg-query-stream` and the `postgres` (porsager) client are not patched
  (`traceQuery(text, run)` records one call of any driver). Call `instrument*` before the modules that keep
  their own reference to `fetch` / `http.request` are loaded.
* tRPC: procedure path/type and code are recorded, never the input. Expected 4xx-style codes are
  downgraded (`warning`, handled) or ignored by policy. In an HTTP batch each procedure is one
  capture in its own span; adapter, middleware and Next hook share one capture id.
* BullMQ: an execution is identified by `execution_id` (`ex1…`, a hash of queue namespace, job id and the
  job's creation time: letters only, so no scrub rule can mistake it for a number) plus `attempt`.
  `job_id` and the queue name are your text and are scrubbed like any attribute. The processor wrapper
  re-throws the original error; `failed` does not count the attempt twice and emits
  `bullmq.job.retries_exhausted` at the terminal state; worker `error` is an infrastructure
  signal; `stalled` is a domain event. Job data is never read.
* Monitors: `monitor(slug, schedule, fn)` sends `in_progress`, then `ok` or `error` with the duration, and
  re-throws. `checkIn(slug, status, { checkInId, durationMs, schedule })` is the manual form. A schedule
  (`'*/5 * * * *'`, `{ cron, timezone, graceSeconds, maxRuntimeSeconds }` or `{ everySeconds }`) creates the monitor
  on first use; alerts go through the project's alert rules (`trigger: "monitor"`). Check-ins are never sampled
  out. With BullMQ, `wrapProcessor(fn, { monitor: true })` monitors every job that has repeat options as
  `<queue>-<job name>` on the job's own `pattern`/`tz`/`every`; a failed attempt that will be retried is not
  reported as a failure. In a short-lived script call `await flush()` before exit.

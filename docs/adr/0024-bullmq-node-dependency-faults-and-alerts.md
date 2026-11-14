# ADR 0024 — BullMQ, Node and dependency monitoring under injected faults; every worker in one line; postgres.js; dependency alerts

Status: accepted · 2026-11-14 · Scope: G10 · Builds on ADR 0006 (scheduled-job monitors), 0011 (causal graph), 0016
(dependency context)
Code: `packages/sdk-node/src/{bullmq,postgres,driver-errors,redis}.ts`, `packages/sdk-core/src/exception.ts`
(`addMessageRewriter`), `packages/build-tools/src/setup/bullmq.ts`; `scripts/bullmq-matrix/{matrix.json,run.mjs}`,
`examples/node-jobs/app.mjs`; `crates/storage-postgres/migrations/0022_dependency_alerts.sql`,
`crates/storage-postgres/src/{dependency_alerts,dependencies,alerts}.rs`, `crates/analysis/src/dependencies/{alert,examine,model}.rs`,
`crates/worker/src/process.rs` (`evaluate_dependencies`), `crates/server/src/{query,dependencies/api}.rs`,
`apps/dashboard/src/pages/{DependenciesPage,AlertRulesPage}.tsx`
Proof: `scripts/bullmq-matrix` runs (VERIFICATION key G10-MATRIX, `docs/evidence/g10-bullmq-matrix-2026-11-14/`),
`packages/sdk-node/test/{integrations,process,driver-errors,dependencies.real}.test.ts`,
`packages/build-tools/test/setup.test.ts`, §6 tests

## The question

Does a job's story — enqueue, each attempt, its retries, the stall, the outage, the final failure, the query that
timed out inside it — reach Argus as one chain when real faults happen, and does instrumenting the workers change
nothing about how the application behaves? And SNK in particular: 46 BullMQ workers, none of which reports a job
failure unless the code captures it, on Drizzle over `postgres` (porsager), a driver Argus did not instrument.

## 1. The fault matrix is data, the application is compared with itself

`scripts/bullmq-matrix/matrix.json` lists the scenarios; `run.mjs` starts its own `redis-server` (port 56310 by
default, refusing a port in use), a recording ingest, and runs `examples/node-jobs/app.mjs` — a real BullMQ worker
and producer — on **BullMQ 5.76.9 (SNK's version) and 6.7.5**. Each scenario runs once **without Argus** (baseline)
and once per instrumentation mode with it (`instrumentBullmq(bullmq)`, or `wrapProcessor` + `instrumentWorker`). The
driver injects the scenario's faults (SIGKILL / SIGTERM of a worker process, Redis killed and restarted under a
running worker, signals) and checks two things:

* **the application did the same**: every job event the application's own listeners saw (`active` with
  `attemptsMade` / `attemptsStarted` / `stalledCounter`, `failed` with its reason and terminal flag, `completed`), the
  worker's listener counts, the exit status of every process and, where BullMQ prints to stderr, that output;
* **the chain arrived**: errors per attempt, each inside its attempt span, one `execution_id` across attempts, the
  terminal `retries_exhausted` naming the last attempt's capture, the stalled signal and the re-run's
  `stalled_count`, monitor check-ins per run, dependency calls as children of the attempt span, no needle value.

With `ARGUS_URL` + keys the ingest forwards every batch to a real Argus and, after the matrix, every error event is
read back through the API: stored, grouped, examined with its queue attempt (`will_retry` / `exhausted`) and the
failing call on its causal path. A server-only scenario follows the scheduled job's monitor to `missed` when the
worker stops and back to `ok` when it returns.

## 2. Every worker in one line, without changing it

`instrumentBullmq(bullmq)` patches the `Worker` class the application imports: `emit` (to observe `failed`,
`error`, `stalled`) and `callProcessJob`, the processor boundary every BullMQ 5 / 6 attempt goes through, sandboxed
processors included. A worker created before or after the call, through any factory, is covered; a processor
already wrapped by `wrapProcessor` and a worker already passed to `instrumentWorker` are not reported twice. If a
BullMQ version has no `callProcessJob`, only the events are reported and the capability
`bullmq_processor_boundary: false` says so (the coverage model names it).

SNK (read-only survey, 2026-11-14): `apps/workers` builds all 46 of its workers through one factory
(`src/lib/create-worker.ts`, 46 `createWorker(…)` call sites), on `bullmq` 5.76.9, `ioredis` 5.10.1, and its data
layer is `drizzle-orm` 0.45.2 over `postgres` 3.4.9 (`packages/db`); no file calls `instrumentWorker`,
`wrapProcessor`, `instrumentPg` or `instrumentRedis`, and it pins `@getargus/node` 0.3.0. With this release the
integration is `instrumentBullmq(bullmq)` next to `init` in `apps/workers/src/instrument.ts` and
`instrumentPostgres(client)` where `packages/db` creates its clients — no change to the factory or any worker.
`argus-build discover` counts the workers as reporting when the call is there.

What the matrix found and what changed:

* **`instrumentWorker` changed the application's behaviour.** It added an `error` listener. Without one, BullMQ's
  `emit` falls back to `console.error` for every worker error (measured: 16 lines in 1.5 s against a refused
  connection); with it, they disappeared. Events are now observed by wrapping `emit` (on the instance, or on the
  class for `instrumentBullmq`); no listener is added, and the outage scenario compares stderr with the baseline.
* **Control flow was reported as failure.** `DelayedError` (after `job.moveToDelayed`), `WaitingError`,
  `WaitingChildrenError` and the manual rate limit are thrown by design; BullMQ moves the job and emits no `failed`.
  The boundary now ends the attempt span `ok` and captures nothing.
* **A stall over the limit is decided outside the processor.** With `maxStalledCount` exceeded the next worker
  takes the job, BullMQ fails it before the processor runs (`job stalled more than allowable limit`) and emits
  `failed` — on both majors. The failure is captured from that event, attributed to the start that made it
  (`attempt = max(attemptsMade, attemptsStarted)`), and has no attempt span.
* **Redis `QUIT` counted as an error.** BullMQ 6 closes its connections with `QUIT`, which rejects
  (`Connection is closed`) when the connection is already gone: every graceful shutdown added a Redis "error" to
  the dependency statistics — and would have tripped the alert of §6. `QUIT` is connection teardown and is no longer
  recorded.

Identifiers, as observed: `job_id` is the application's, `execution_id` is one per (queue, job id, creation time) and
stays across retries, stalls and a manual `job.retry()`; `attempt` is BullMQ's `attemptsStarted` — so a delayed
re-run, a stall re-run and a manual retry each get the next number (`1, 2, 3` for two failures and a manual retry),
never a repeated one; each attempt is its own span, whose id is the attempt's identity in the trace. A job
scheduler's runs are separate executions with their own monitor check-in id; overlapping runs keep theirs.

## 3. postgres.js and the messages drivers build from data

`instrumentPostgres(sql)` patches `Query.prototype.handle` of postgres.js, reached through one `sql` instance (the
`Query` class is shared by all; creating a statement runs nothing). `handle` is where every statement starts
executing exactly once — tagged templates, `unsafe` (Drizzle's postgres-js driver), `file`, inside `begin` /
savepoints and on reserved connections — and the statement settles through its own `resolve` / `reject`, which the
patch wraps; nothing is attached to the promise, so an unhandled statement rejection stays unhandled (tested). The
statement text is the template with `$n` for every interpolation, normalised like `pg` statements (ADR 0016 §2).
`.cursor()`, `.forEach()`, streams and `.describe()` are not recorded; pool wait and "in a transaction" are not
known for this driver. The driver's own type lookup on a new connection is a real round trip and is recorded.

Drizzle wraps every failed statement in `DrizzleQueryError` whose **message** is
`Failed query: <statement>\nparams: <every bind parameter>` — the parameters reached Argus in every captured database
error of a Drizzle application (SNK's). PostgreSQL data exceptions (SQLSTATE class 22) quote the offending input in
the message. `@getargus/core` gains `addMessageRewriter`; `@getargus/node`'s `init` registers one that turns the
Drizzle message into `Failed query: <shape>\nparams: [n withheld]` and replaces double-quoted segments of class-22
messages with `"?"` — in the message and in the raw stack's first line, for the error and its cause chain. Other
messages are left to the scrubber (other classes quote identifiers: constraint, table, column).

## 4. Node fatal path and signals

Unchanged code, more proof (child processes, the built package, each compared with a run without the SDK):
`--unhandled-rejections=none` and `warn-with-error-code` keep their exit codes (0 and 1) and are reported as
`not_covered`; `SIGTERM`, `SIGINT`, `SIGHUP` terminate the process by the signal exactly as without the SDK, which
adds no signal, `exit` or `beforeExit` listener; an application handler keeps deciding the exit code. In the matrix:
a worker killed by `SIGKILL` and a worker terminated by `SIGTERM` (with and without a graceful handler) end as in the
baseline.

## 5. Serverless and ephemeral disks: what bounds the end of an invocation

Measured, not changed: `flush(ms)` resolves within `ms`; `false` when the delivery cycle did not finish, `true` when
it ended — **also when it failed** (a refused connection), the event still queued. An ingest that accepts and never
answers keeps a short-lived process alive until the request times out (`delivery.requestTimeoutMs`, default 15 s).
An unwritable `spoolDir` falls back to memory and says `durable_spool: false`. Whether a pending ingest request
should hold the process open at all (it is also what delivers a script's last events without an explicit `flush`) is
left to the owner (§Open).

## 6. Dependency error rate and latency: alert and inspection view

ADR 0016 left "no alert rule on a dependency's error rate, no dashboard screen". Daily rollups cannot answer "the
error rate of the last ten minutes", and the stored spans are a biased sample (ADR 0016 §3), so the alert reads the
statistics, not the spans.

* **Windows.** The SDK's per-minute `argus.dependency.stats` is also folded, in the same transaction and under the
  same exactly-once ledger mark and entry validation as the daily rollup, into `dependency_windows` (project ×
  fingerprint × environment × 5-minute bucket of `min(occurred_at, received_at)`, 16 duration buckets), kept 48 h
  (migration 0022). Statistics older than the retention go to the daily rollup only.
* **Rule.** `alert_rules.trigger = 'dependency'` with `dep_error_rate` (0 < x ≤ 1), `dep_p95_ms` (≤ 60 000: the
  histogram ends at 60 s), `dep_min_calls` (default 20), `dep_window_secs` (300 … 3600, multiple of 300, default
  600), optional `dep_system`. At least one threshold; other triggers carry none (route validation, CHECK as
  backstop). `notify_recovery` is allowed for monitor and dependency rules.
* **Evaluation.** A per-tenant singleton job `evaluate_dependencies` (background lane) every 60 s, re-queued in the
  transaction that completes it under the lease CAS, armed when a rule is created or re-enabled and re-armed at
  worker start. Per enabled rule × fingerprint over the newest `window_secs / 300` buckets (the current one partial),
  with the rule's environment and system filters: calls ≥ min_calls and (errors / calls ≥ rate, or interpolated
  p95 ≥ threshold) fires; back below, or below min_calls over the window, recovers.
* **Incident.** ok → firing opens (or regresses) one issue per (project, fingerprint) — level error, its own
  grouping version, title from the literal-free catalog only (`Dependency postgresql <shape>: error rate 40.9% ≥ 10%
  over 10 min`; the shape is checked again, else operation + target, else `dep:<fingerprint>`) — and sends to **that
  rule only** (`trigger: dependency`) a payload of numbers: fingerprint, system, operation, target, calls, errors,
  error rate, p95, window, thresholds, which one breached; no shape. Firing → ok resolves the issue once no rule fires
  for the fingerprint; with `notify_recovery`, one `dependency_recovery` per announced incident. A disabled or deleted
  rule ends its incidents silently.
* **Inspection.** `GET /api/v1/projects/{project}/dependencies?window=1h|24h|7d&environment=` (per fingerprint:
  system, operation, target, shape, calls, errors, error rate, p50 / p95, firing state, issues with it on the causal
  path) and `…/dependencies/{fingerprint}` (plus the series, the per-release baseline, alert states and issues).
  Windows up to 24 h, daily rollups for 7 d (not split by environment: the answer says so). Fingerprint grammar is
  checked before any query; FORCE row level security; both routes and the three tables are in the isolation
  inventory. Dashboard: a Dependencies page with the list and a detail view; the alert rules page creates
  dependency rules.
* **Redis key patterns are checked on the server.** A hostile or custom client could send a whole key where the
  pattern belongs (`sess:zqrkSecret`); the pattern is now validated against the SDK's reduction grammar, otherwise
  withheld (target null, shape just the command). The scrub corpus gained SQL literal, bind parameter and Redis key
  classes in every position: none of them reaches a `dep:` output, the inspection routes or the alert payload
  (asserted); they remain in raw event / trace views, one stored row, MCP and triage outputs when a client puts them
  into free attributes (measured, wire-v1 §10 does not promise these classes).

Proof: `crates/analysis/src/dependencies/alert.rs` (thresholds, min_calls, p95 interpolation incl. the overflow
bucket, transitions, titles), `crates/e2e/tests/dependency_alerts.rs` (statistics through HTTP ingest and the real
worker: nothing below min_calls, exactly one delivery, nothing on further runs, the routes' numbers, another tenant
sees nothing, exactly one recovery, PATCH validation, retention), `security_isolation.rs`, `security_scrub.rs`,
`apps/dashboard/src/test/dependencies.test.tsx`.

## What it refuses to conclude

* That a worker with no failure events had none: an application that catches inside the processor reports nothing,
  by design.
* That a job failed by the stall limit was killed by the process that held it: Argus sees the stall and the
  failure, not why the first process stopped (a SIGKILL'd process sends nothing).
* Anything about parameter values: a withheld Drizzle parameter list says how many there were, nothing else.

## Limits (deliberately open)

* BullMQ's `callProcessJob` is not public API; a version without it falls back to events (capability says so).
  Verified: 5.76.9 and 6.7.5 only.
* `instrumentBullmq` patches the class it is given: an application that loads bullmq both as ESM and as CJS has two
  classes and must pass the one its workers use.
* postgres.js cursors and streams; `pg-native`; Prisma; Redis Cluster — not instrumented.
* A Drizzle error captured by an SDK older than this one, or by another client, is stored as sent: the server does
  not rewrite messages (its scrubber is the wire-v1 §10 rule set; a server rule would need the same rule in every
  SDK and the conformance corpus).
* The matrix runs locally (needs `redis-server`; CI-js does not start one).
* Dependency alerts: statistics exist only from the Node SDK; 5-minute granularity; a process that exits before
  flushing its statistics adds nothing; no hysteresis beyond the cooldown; dependency issues do not also fire
  `new_issue` / `regression` rules (monitor issues do — owner's decision); the dashboard cannot edit an existing
  rule; no MCP tool or CLI; write cost of the windows under production volume not measured; the alert was exercised
  with statistics shaped like the SDK's in e2e, not from a live SDK run.

## Open (owner's decisions)

* Whether a pending ingest request should keep a one-shot Node process alive (today: up to `requestTimeoutMs`), or
  the socket be unref'd (exits at once, an unflushed batch is lost).
* Whether dependency issues should also go through `new_issue` / `regression` rules.
* `flush()` resolving `true` after a failed cycle is the core's documented contract; a `delivered` result would be
  a core API change.

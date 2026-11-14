# ADR 0016 — Dependency context: the failing query, cache command or outgoing request in the same investigation

Status: accepted · 2026-11-13 · Scope: P3 F11 · Builds on ADR 0004 (tenant isolation), ADR 0008 (triage, untrusted
evidence), ADR 0010 (handoff), ADR 0011 (causal graph)
Code: `packages/sdk-node/src/` (`sql-normalize.ts`, `dependency.ts`, `pg.ts`, `redis.ts`, `http-client.ts`; subpaths
`@getargus/node/pg`, `/redis`, `/http`), `crates/server/src/dependencies/` (`model`, `examine`, `api`),
`crates/storage-postgres/src/dependencies.rs`, migration `0017`, `crates/mcp` (`get_dependency_context`),
`crates/server/src/triage/` (tool, `dep:` references)
Contract: `docs/protocol/wire-v1.md` §3 "Dependency calls", §10.1 · Proof: `packages/sdk-node/test/sql-normalize.test.ts`,
`dependencies.test.ts`, `dependencies.real.test.ts` (real PostgreSQL, real `redis-server`, a local HTTP server),
`crates/e2e/tests/dependencies.rs` (5 tests, one of them with the coverage model and the reproduction recipe of ADR 0014), unit tests in `crates/server/src/dependencies/`, and the real run
(`scripts/p1-real-e2e.sh`)

## The question

An error surfaces in a request or a job. Was it a slow or failed PostgreSQL statement, a Redis timeout, a retried
queue job, an external service answering 500 — and is that the usual story of this issue or a one-off? Answer it
**without collecting SQL parameters, rows, cache values, request bodies or query strings**.

## Decision

### 1. A dependency call is a span the SDK builds from what cannot hold a value

Three opt-in integrations for Node, each structurally typed (no dependency on the client library) and each a patch
at the lowest shared point of the driver, so every ORM above it is covered:

| | Patch point | Sent | Never read, never sent |
|---|---|---|---|
| `instrumentPg(pg \| pool \| client)` | `Client.prototype.query` (a pool's queries run through its clients: one span each), `Pool.connect` | statement **shape** and **fingerprint**, verb, tables, row count, "in a transaction" (from `BEGIN` / `COMMIT` / `ROLLBACK` seen on the connection), pool wait of the checkout, SQLSTATE, name of the violated constraint; a failed checkout as `CONNECT` | bind parameters (the `values` argument is passed through untouched), result rows, the error's message / detail / hint (`Key (email)=(…) already exists` is data) |
| `instrumentRedis(Redis \| connection)` | `sendCommand` (pipelines, MULTI and BullMQ's duplicated connections go through it) | command name, **key pattern** of the first key, an error class | values, every other argument, the key itself, the reply, the error text (`ERR value is not an integer` quotes data) |
| `instrumentHttp()` | global `fetch` (undici), `http(s).request` / `.get` | method, host, normalised route, status, duration to the response headers, error class, `x-retry-count` if a retrying wrapper sets it; `traceparent` only to `tracePropagationTargets` | query string, headers, bodies |

Things that had to be right for a wrapper to be invisible to the application:

* **A rejection nobody handles stays unhandled.** The wrappers return a new promise that settles exactly like the
  driver's (`pg`, `fetch`), or observe through the command's own settle functions (ioredis) or through `emit`
  (`http.ClientRequest`) — never through a handler or an `error` listener of their own, which would silently turn a
  fatal error into a handled one. Tested with real unhandled rejections and `listenerCount('error')`.
* **Completion callbacks fire in somebody else's context.** A driver calls back from a socket handler; a saturated
  pool hands a connection over from inside the request that released it. The call's context is captured when it
  starts and the event is emitted in exactly that context (`runInContext`), and `Pool.connect`'s callback is run in
  the caller's context — otherwise `pool.query()` under load is attributed to the wrong request. Tested against a real
  one-connection pool.
* **Once per command.** ioredis sends a command object again from its offline queue and after a redirect; a reply
  still arrives for a command that already timed out. First settle wins, one span.
* **A dependency call is a leaf.** It never becomes the ambient span of what runs after it.

`postgres` (porsager) has no hook that sees both the start and the outcome of every query, so it is not patched;
`traceQuery(text, run)` records one call of any driver with the same normaliser.

### 2. The statement shape is built, not filtered

`normalizeSql` lexes PostgreSQL (plain, `E''`, `B''`, `X''`, `N''`, `U&''` and dollar-quoted strings, quoted
identifiers, nested block comments, every numeric form, multi-character operators with the server's own rule for a
trailing sign) and assembles the output **only from token classes that cannot hold a value**: keywords, identifiers,
operators, punctuation, and `?` where a literal or a placeholder stood. Lists collapse (`IN (?)`, `VALUES (?)`,
`ARRAY[?]`), so a statement has one fingerprint whatever the number of rows. "No literal leaves the process" therefore
does not rest on recognising what a secret looks like.

**It fails closed.** Where the lexer cannot be sure a literal has ended it stops and drops the rest: an unterminated
string / dollar quote / identifier / comment, a character outside the grammar — and a backslash inside a plain
`'…'` string, because whether it escapes the next quote depends on `standard_conforming_strings`, which the SDK
cannot know. Statements that are not SELECT / INSERT / UPDATE / DELETE / MERGE are reduced to their first keyword:
outside DML an identifier can be a value (`SET search_path TO tenant_acme`, `CREATE USER … PASSWORD …`).

*Guarantees, and how they are tested.* (a) No character of a string constant, number or comment is in the shape,
tables or verb — adversarial cases plus a property test: 4,000 generated statements with quotes, backslashes, dollar
tags, comment markers and unicode inside the literals, 20,000+ literals checked. (b) Bind parameters are not read at
all. (c) Cost is bounded: 16 KiB lexed at most, normalisations cached per statement text.
*Known gaps, deliberate.* Identifiers are kept as written: a value that application code concatenates into a
statement **as an identifier** (a per-tenant table name, a column alias built from user input) is part of the shape.
`TRUE` / `FALSE` / `NULL` are kept. MySQL / SQL Server quoting is not implemented (PostgreSQL only).

**The Redis key pattern** keeps the leading `:`-separated word segments and never the last one
(`cart:8812:items` → `cart:*`, `user:alice` → `user:*`). What it cannot know is a name in the middle of a key
(`user:alice:profile` → `user:alice:*`); `keyPattern: 'hash'` or a function is the answer for such key spaces.

### 3. Sampling: failures always, successes only as context — and why the baseline cannot come from spans

Dependency calls are the highest-volume telemetry a server has. So:

| Call | What happens to its event |
|---|---|
| failed, or at least `slowMs` (pg 500 ms, Redis 100 ms, HTTP 1 s; blocking Redis commands never) | sent — up to 30 per fingerprint per minute and process (`maxSentPerMinute`); a dependency that is down fails every call, and the rest then go the way of successes |
| successful, inside a request / job | held in the SDK's ring (100 events) and sent only with an error of the same trace; or sent when its trace falls into `sampleRate` (per integration, default 0, deterministic by trace id) |
| successful, outside any request / job | no event is built |

*Volume.* A healthy service sends nothing per call. A failing request sends its error plus the calls of that trace
still in the ring. A dependency outage sends at most 30 events a minute per statement per process. With a ring of
100 shared by all requests of a process, a busy server can push a request's successful calls out before its error
arrives: the failed call is unaffected (sent on its own), the successful ones around it are then simply missing —
raise `ringSize` or set a `sampleRate` where that context matters.

*Consequence.* What the server stores is a biased sample — slow and failed calls, and the ones around errors.
Percentiles over it would compare a slow query with other slow queries. So **every** call is also counted in the SDK
into a fixed 16-bucket histogram per fingerprint, sent once a minute per process as one `argus.dependency.stats`
event: fingerprints and numbers, nothing else. The worker folds it, exactly once per event, into
`dependency_rollups (project × fingerprint × release × day)`; p50 / p95 are interpolated from the merged buckets over
the timeline retention (14 days), with the split per release. An entry that is not exactly what the protocol
describes (`sum(buckets) = calls`, well-formed fingerprint) is ignored: a baseline is only worth having if a
malformed client cannot skew it.

This needed one additive field in `@getargus/core`: `EventInput.delivery` (`'always'` | `'ring'`), read by
`ArgusClient.emit`. Nothing else in the core changed.

### 4. No new causal rule

A dependency call is a `client` span (or an `http.client` network event) whose parent is the request / job span.
"A failed span is the direct child of the span in which the other failure surfaced" is the existing rule
`span_parentage`: the edge *query → error* is `caused_failure`, **proven**, with nothing added to `causal/rules.rs`
but one exemption — a datastore call (`db.system`) that failed and has no child is not reported as
`no_backend_handling`: nothing on the other side of a database connection reports to Argus by design.

An error that **is** the rejection of an outgoing `fetch` is stamped with that request's ids (ADR 0011, addendum 1,
now also in Node): it is recorded in the request's span, and the call is on the causal path at distance 0.

### 5. Server: recognise, validate, count

* **Recognise** (`dependencies::model`, pure): a `span` with `db.system` ∈ {`postgresql`, `redis`}, or an
  `http.client` network event of platform `node`. Every field is validated by grammar and bounded; what does not
  pass is left out. A statement shape is **checked again** (`literal_free`: no quote, no dollar quote, no number
  outside an identifier) and withheld when it fails — a client that sends raw SQL where the shape belongs gets no
  shape shown and none stored in the catalog. A Redis shape is rebuilt from the validated command and pattern. A
  missing or malformed fingerprint is derived from system, operation and target. SQLSTATEs are named
  (`57014 query_canceled`); transport codes of the same length (`EPIPE`) are not mistaken for one.
* **Examine** (`dependencies::examine`, inside the existing `link_causal` job, on the graph that job has just
  built): the calls on the causal path of the occurrence — the units the causal engine places upstream of the
  error, with the strength of that path — and separately the failed or slow calls that merely share its trace.
  Stored: `dependency_occurrences` (≤ 20 per occurrence), `dependency_examinations` (the occurrence was looked at:
  the "m" of "n of m"; and the queue attempt it was reported in), `dependency_calls` (what a fingerprint is). Idempotent;
  rows live as long as the error events and go with a subject deletion.
* **Queue attempts.** The BullMQ integration already reports attempts; it now also sends the retry policy
  (`backoff_delay_ms`, `backoff_type`) and `stalled_count`. An occurrence reported inside an attempt is stored with
  its attempt number and whether it was final: proven when the integration's `retries_exhausted` event names the
  error's capture id, otherwise the attempt counter's word, labelled `attempts_estimate`.
* **Count at read** (`dependencies::api`): per fingerprint × relation × error class, the number of occurrences that
  share it — "9 of 10 examined occurrences follow a failed postgresql call (`57014 query_canceled`) on
  `SELECT … FROM offers …`" — its duration next to the baseline, and the attempts split. No raw event is read.

### 6. Scrubbing: value formats that need no scrubber change

Statement shapes and key patterns travel in `attributes` and pass both scrubbers like any string. Rather than add
positions to the identifier list (wire-v1 §10) — and mirror them in the Rust mobile core and the conformance corpus —
the values are made so that no rule can match them:

* fingerprints are `dp1` + 32 letters `a`–`p` (the encoding of BullMQ's `execution_id`): no digit rule applies to a
  value without digits;
* a shape holds no string quote, no number outside an identifier, no URL and no `@`-joined words; a key pattern
  holds no digit. Tests run generated shapes, patterns and 2,000 fingerprints through `scrubAttributes` and require them
  unchanged.

**No scrubbing behaviour changed; `crates/mobile-core` and `fixtures/conformance` are untouched.** The remaining
effect is cosmetic and documented: a shape that happens to read like a rule's input (an identifier followed by
`bearer` and a long word) would be rewritten in the displayed text — never in the fingerprint.

### 7. Surfaces

| Surface | What |
|---|---|
| `GET /api/v1/projects/{project}/issues/{issue}/dependencies` | `data.status` (`on_causal_path` \| `same_trace_only` \| `none_found` \| `not_examined`), `summary`, `occurrences`, `on_causal_path[]`, `in_same_trace[]` (each: `ref`, `system`, `operation`, `target`, `shape`, `error_class`, `occurrences` of `of_examined`, `strength`, `duration_ms`, `baseline` with `by_release`, `vs_baseline`, `statement`, `sample`), `queue.attempts[]`, `cannot_conclude` |
| `GET …/events/{event_id}` | `data.dependencies` for an error: the calls stored for that occurrence with strength, rule and baseline, and its `job_attempt` |
| bundle `data.dependencies` | the strongest five + three, counts, `full`; one word under byte pressure |
| handoff `evidence.dependencies` | the same, labelled (additive in v1; schema and Markdown updated) |
| MCP `get_dependency_context { issue_id }` | the issue GET |
| reproduction recipe `failure.dependency_calls[]` (ADR 0014) | the failed calls on the causal path of the recipe's failing event, by shape and error class (additive in `argus.repro` v1; a comment line in the Playwright skeleton) |
| triage tool `get_dependency_context {}` | the same function through `ReadCtx`; the ninth tool, prompt version 5 (6 with `get_issue_flags`, ADR 0015) |

A call is citable as `dep:<fingerprint>`. Like every reference it resolves only if an answer of the run listed it
(`evidence_refs`); a fingerprint that merely appears in captured text is not one.

**What a `dep:` reference rests on (ADR 0014).** In the coverage model's reference map `dep:` rests on
`backend_linkage`, like `edge:` and `trace:`: a dependency call is known to an issue only through the trace that joins
it to the failing work. Where that dimension is `missing` for the issue — its failed requests cannot be followed into
the backend — a hypothesis supported by a `dep:` reference is capped at `medium`. Not `instrumentation`: that
dimension is about what the reporting SDK could capture at all, and an uninstrumented driver produces no call to cite.
Coverage itself agrees with the causal layer by construction: its linkage facts are the causal graph's own gaps, so a
failed datastore call is not a missing backend handling there either (e2e).

### 8. Hostile and broken input

Dependency spans are client input. The read model takes a fixed set of attributes, each `left(…, n)` in SQL and
grammar-checked in Rust; labels in the causal graph come from the event `name`, which the SDK builds from the verb
and the first table only. Shapes and targets are captured text: the answers carry the untrusted notice and the
handoff lists the fields. Everything runs in `Db::tenant_tx` under FORCE row level security — another tenant's
statistics for the *same fingerprint* (a hash of a statement shape is not a secret) are not in a baseline (e2e).

## What it refuses to conclude

* That a call on the causal path is the root cause. It is where the stored evidence starts; why the statement was
  cancelled, the lock was held or the service answered 500 is not captured.
* That an occurrence without a listed call had no failing dependency (uninstrumented client, sampled-out context,
  telemetry that arrived after the examination).
* Anything about parameter values: every execution of a shape shares its fingerprint.
* That a slow call in the same trace slowed the request down, or caused the error: it is listed apart, without a
  strength.
* That the share is exact: `n of m` counts examined occurrences; both are lower bounds.
* That one job attempt's failure caused the next attempt's (ADR 0011: a queue is a boundary).

## Measured

Development machine (Apple silicon, Node 24.22, `pg` 8.23.1, local PostgreSQL 18 over TCP):
`scripts/bench-dependency-overhead.mjs`, 7 rounds × 4,000 sequential round trips, medians. The machine was shared
with other builds: four runs, the first at a moment of low load, the other three at a load average of 21–32.

| Variant | per query (4 runs) | over unwrapped |
|---|---|---|
| unwrapped `client.query` | 44.9 · 61.2 · 56.0 · 52.8 µs | — |
| instrumented, inside a request span (one event built and scrubbed for the ring per query) | 58.5 · 85.3 · 78.8 · 76.9 µs | **+13.6 · +24.1 · +22.8 · +24.0 µs** |
| instrumented, outside any request (statistics only) | 46.1 · 63.8 · 55.1 · 58.6 µs | +1.2 · +2.6 · −0.9 · +5.7 µs (within the noise of the runs) |

So: **about 14–24 µs of CPU per successful query inside a request, about 1–3 µs outside one**, on this machine.

Most of the in-request cost is the core's event build: scrubbing the attributes of one such event takes about 7 µs
by itself. Against a database that is a network hop away (≥ 300 µs a round trip) it is a few percent; building the
ring's events lazily would remove most of it and is noted below.

## Verified, and not

Verified: the normaliser (adversarial + property); nesting and context propagation, including parallel requests,
foreign-context callbacks and a saturated real pool; the sampling rules and the per-minute budget; real PostgreSQL —
unique violation `23505`, statement timeout `57014`, lock wait and `NOWAIT` `55P03`, a refused connection; real
Redis — a command timeout against a paused server, `WRONGTYPE`, a pipeline, a cut connection; real HTTP — 500,
timeout and refused through both `fetch` and `http.request`, propagation to targets only; through the server — proven
`caused_failure` from the query span, 9-of-10 counting, baseline per release, withheld shapes, queue attempts,
tenant isolation, retention, re-examination; and the real run: Next.js 15 + tRPC 11 + `pg` against a real
PostgreSQL statement timeout, the dump of everything stored for the project scanned for the statement's bind
parameter and inline literal (absent; the literal is visible only in the symbolicated **source context** of the
frame, which is the application's own code from the source map its build uploaded), and BullMQ's own Redis traffic
counted into the baseline.

Not verified: Drizzle / Prisma / Knex themselves (the driver below them is); `pg-cursor` / `pg-query-stream`
(event-driven submittables are deliberately not recorded); `pg-native`; Redis Cluster redirects (`MOVED` is classified
from the reply text, not exercised against a cluster); HTTP/2 and `undici` dispatchers used directly; axios / got
(they sit on `http.request`); serverless lifecycles (statistics need `flushDependencyStats()` before `flush()`);
production volume; the write cost of the four new tables under load.

## Limits (deliberately open)

* **Node only.** No browser or mobile counterpart (their `http.client` events exist and are not dependency calls).
* **The ring is small and shared.** See §3. Lazy event building for ring-held calls would also cut the per-query cost.
* **Baselines need the statistics.** A process that exits before its first minute without calling
  `flushDependencyStats()` contributes none; an answer then says `baseline: null`. Quantiles are bucket-interpolated.
* **Counts are from the examination** (30 s after grouping): late telemetry is not re-examined.
* **Timeline retention.** After 14 days the spans are gone; the stored rows (what, how often, how strongly) stay as
  long as the errors (30 days).
* **`57014` is every cancellation.** `outcome: timeout` is set when the server's (English) message says statement or
  lock timeout; with another `lc_messages` it is `error` with the same code.
* **Slow is a fixed threshold per integration**, not relative to the baseline.
* No CLI command. (Dashboard screen and an alert rule on a dependency's error rate / p95: ADR 0024 §6. `postgres` (porsager) is instrumented since ADR 0024 §3.)

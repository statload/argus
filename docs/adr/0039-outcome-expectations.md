# ADR 0039 — Outcome expectations: work that broke without an exception

Status: accepted · 2026-11-15 · Scope: owner request "payment → order → worker: check the result; catches jobs that break without an exception; the correct-result rules have to be defined" · Builds on ADR 0013 (flows, signal engine), ADR 0029 (`argus.limits`, drop classes), ADR 0030 (release health, repeated looks, relevant traffic), ADR 0034 (flood caps), ADR 0037 (priority)
Code: `crates/domain/src/outcome.rs` (sealing, rules, verdicts, loss, path — pure), `crates/domain/src/validate.rs` (`prepare_event_with`), `crates/domain/src/scrub.rs` (identifiers),
`crates/storage-postgres/src/outcomes.rs` + `outcomes/read.rs`, migrations `0032` and `0033`, `crates/storage-postgres/src/flows/evaluate.rs` (`Signal::OutcomeUnmet`),
`crates/worker/src/process.rs` (`outcome_sides`, `sweep_outcomes`), `crates/server/src/outcomes.rs` (API), `crates/server/src/ingest.rs` (sealing), `crates/server/src/quota.rs`,
`crates/mcp/src/lib.rs` (`list_outcomes`, `get_outcome`), `packages/sdk-node/src/outcome.ts`, `packages/sdk-core/src/scrub.ts`, `apps/dashboard/src/pages/OutcomesPage.tsx`, `apps/dashboard/src/components/OutcomePanel.tsx`
Proof: `crates/e2e/tests/outcomes.rs` (7 tests), `crates/domain/src/outcome.rs` + `validate.rs` unit tests, `packages/sdk-node/test/outcome.test.ts`, `apps/dashboard/src/test/outcomes.test.tsx`,
`crates/e2e/tests/security_isolation.rs` / `security_scrub.rs` (routes, tables, MCP tools, keys and values), `scripts/outcome-matrix` (real Argus, Redis, BullMQ, PostgreSQL; results below)

## Problem

Every verdict Argus had rests on something that failed loudly: an exception, a failed or abandoned operation, a
slower route, a missed check-in. The failures that cost money in a marketplace are quiet: a payment callback that
answers `OK` and never enqueues the order job, a job that completes after an early `return`, an e-invoice run that
"succeeds" while a gate is closed, a refund that waits for ops forever. Nothing throws; every flow completes.

## Decision

### 1. One model, two sources

An **expectation** is a name (`order.paid`); an **instance** is one (name, environment, key digest). Each instance
has two sides — the expecting one and the fulfilling one — and exactly one verdict. The two sides come from:

* **App code** (`@getargus/node`): `defineOutcome(name, { within, states, critical })` gives one typed constant whose
  `.expect(key, values)` goes where something happened and `.fulfil(key, values, state)` where the consequence is
  durably done; or `expectOutcome` / `fulfilOutcome` without the constant. Each call is one `health` event
  `argus.outcome` (wire-v1 "Outcomes").
* **Rules over existing events** (`PUT /api/v1/projects/{p}/outcomes/{name}`, admin): a trigger and a fulfil matcher
  (`kind` `domain` | `span`, `name`, the `key` attribute, optional `status`, `where` equalities), `within_seconds`,
  `compare` (trigger attribute = fulfil attribute), `state` (attribute + allowed states), `critical`. No app change:
  an operation result `payment.capture.completed` with `attributes.order_id` and a job span `bullmq.orders.process`
  with status `ok` are enough.

Both produce the same `Observed` side and go through the same `outcomes::apply`. Why both: the explicit signal is
the only way to say "the row is paid" (a job's `completed` is not a correct result — the case the owner named);
rules make the feature usable on day one for chains whose events already exist. One representation, so verdicts,
issues, rates, the dashboard and MCP do not care which one an expectation came from. A name has one source.

**Why the explicit signal is a new reserved `health` event and not a `domain` event:** `domain` events are sampled
per session (SDK and server) and refused by quotas; the two sides of one instance are in different processes,
sessions and traces, so independent sampling would make a sampled-out fulfilment look unmet. `health` events are
never sampled and never limited (§12, as check-ins for the same reason).

### 2. The join key

An explicit business key that names one occurrence (an order id, a refund id), scoped by name and environment.
Not the trace (a payment provider's callback arrives in a trace of its own), not the operation id (the job is in
another process). The trace and the operation id are kept on the instance for the path (§6).

### 3. Exactly one verdict

`argus_domain::outcome` decides; the instance row is locked (`FOR UPDATE`) for every side; the worker applies an
event once (processing ledger, processor `outcome`).

| Situation | Rule |
|---|---|
| expect, no fulfilment yet | `pending`, deadline = the event's own time (≤ its receipt) + `within` |
| fulfilment first (out of order) | `orphan`, waits 7 days for its expectation; judged the moment it arrives |
| fulfilment by the deadline | `met`, or `wrong` when a declared value differs / the state is not allowed |
| fulfilment after the deadline | `late` (or `wrong`) |
| deadline + settle time passed | `unknown` when telemetry that could carry the fulfilment was lost (§5), else `unmet` |
| fulfilment after `unmet` / `unknown` | revised to `late` / `wrong` (`first_verdict` keeps the first, `revised_at` says when); counters move |
| a side again (re-delivered callback, retry) | `duplicates` + 1; never a second verdict |
| another fulfilment after the verdict | counted; a different value or state is `conflicting` + 1. The first one applied decides |

Times are each side's own event time, so a delivery delay of telemetry (an offline spool) does not make an
outcome late; both sides are backends here, whose clocks are synchronised (a skew shows as early / late by it).
A key re-used for a second occurrence is a duplicate: a key must name one occurrence (documented in the recipe).

### 4. "Wrong" beyond missing

`values` on the expectation are what the fulfilment must report equal; `states` the correct results. Compared as
digests, so the field is named and the value is not: `check.mismatched`, `not_compared` (declared, not reported),
`state_not_allowed`, `state_missing`. Numbers and decimal text are one value (`"120.50"` = `120.5`: an ORM decimal
on one side, a number on the other), other strings exactly. An invariant needs both values at the server; an
invariant over other data (sum of lines = total) is the app's computation, reported as a value.

### 5. Lost telemetry is `unknown`, never `unmet`

The judgement waits the **settle time** after the deadline (default 360 s: one default SDK health interval of
5 minutes plus a minute; `ARGUS_OUTCOME_SETTLE_SECS`). Then, over [expected, judged]:

* drops the fulfilling side's SDKs reported: `sdk.health` reports of runtimes in the environment, of the platforms
  fulfilments of this name came from (learned; all platforms until one is), the increase of every counter whose
  class can lose a single event (`loses_outcome_events`: everything but sampling and suppressed repeats — consent,
  `before_send`, spool eviction, refusals, invalid, unknown reasons). The increase between two reports of a runtime
  counts for the interval between them; a restarted runtime's counters count whole;
* for rules: quota refusals and server sampling of the fulfil kind (`ingest_drops`) and SDK `sampled_out`;
* more than 5 000 health reports to read: `not_assessed`, which is loss.

Any of them → `unknown`, with `loss` naming what and a sentence ("Unknown, not broken: …"). `unknown` is in no rate
(`unmet` rates are lower bounds when any exist; the answer says so), opens no issue, holds fix verification back.
A process that died with events in memory reports nothing: the Node SDK's file spool (default on workers) delivers
them after the restart, which turns `unmet` into `late`.

### 6. The path that did happen

For an `unmet` instance, read once at judgement time (bounded: one indexed probe of the trace / operation, ≤ 500
events; one probe per route and minute): consumer spans (queue job attempts) of the expectation's trace after it,
errors in the trace, the route fulfilments of this name came from (learned from met ones: `queue/job` inside a
BullMQ job) and whether that route ran at all since. `outcome::explain_path`:

| Kind | Sentence |
|---|---|
| `completed_without_fulfilment` | The worker ran and completed (route), but wrote nothing … a job that completes is not a correct result |
| `worker_failed` | A job of this chain ran and failed — n failed attempts, none succeeded |
| `failed_in_request` | n errors were captured after the expectation in its own trace |
| `worker_silent` | No job of `orders/settle` ran anywhere since: the worker is down or its queue is stuck |
| `never_enqueued_likely` | `orders/settle` processed other jobs meanwhile, none in this chain's trace: most likely never enqueued |
| `no_follow_up` / `not_traced` | nothing followed in the trace / the expectation carried no trace |

The two "likely" kinds are read from what did not happen elsewhere and say so. The full causal graph of the
expecting event stays one click away (the issue's occurrence is that event).

### 7. Verdicts are first-class

* **Issue** — one per expectation × failure mode (`unmet` | `wrong`) × environment (`outcome_issues`), not per key;
  `error_type` `OutcomeUnmet` | `OutcomeWrong`, culprit = the name, grouping version −3. Every failure is an
  occurrence (`issue_occurrences`: the expecting event, its release, session, subject, operation), so people
  affected, releases and deletion work as for errors. An instance that was unmet and turns out wrong moves to the
  wrong issue; one that turns out late stays an occurrence (its deadline was missed) and the issue says how many
  arrived late after all.
* **Alerts** — `new_issue` on the first, `regression` when a resolved one fails again, and the new trigger
  **`outcome`**: the first failure of an incident (opened, reopened, or after an hour without a failure) — never
  per instance. All through `fan_out_for_event`, so the flood caps of ADR 0034 apply (subject and hour of the
  expecting event).
* **Priority** (ADR 0037) — an outcome issue ranks like a flow that did not finish: its expectation is a `FlowHit`
  (`critical` from the app / rule), so a critical expectation unmet for ≥ 5 people is `critical_flow_broken`
  (urgent), ≥ 1 `critical_flow_hit` (high). Users are subjects, else sessions, else instances.
* **Release health** — the signal `outcome_unmet` (key: the name) in ADR 0013's engine: rate = (unmet + wrong) ÷
  settled per release scope of the expecting side, from `outcome_buckets`, instances as runs; same baselines,
  Fisher test, floors, attribution and the ADR 0030 repeated-looks gate. A release that raises it is `regressed`;
  the verdict joins the outcome issue (no second issue; the rate never resolves it — a person does). Alert reason
  `outcome_unmet_rate`.
* **Fix verification** — an outcome issue is `verified` only when the fix-carrying releases settled
  `max(30, ⌈3 ÷ pre-fix failure rate⌉)` instances of the expectation since the fix without a failure (a failure
  reopens it: `recurred`), and none of them was `unknown` (`held_back_by: telemetry_loss`). Relevant traffic is
  the expectation itself (ADR 0030 §6 with instances as runs).

### 8. Privacy

* Ingest seals the explicit signal **before the scrubber and before storage**: `key` → `key_digest`, `values` →
  `value_digests` (`[field, digest]` pairs: a field called `card` must not have its digest redacted by the
  sensitive-key rule). HMAC-SHA256 under a random per-project key (`outcome_digest_keys`, migration 0033; created
  on first use, never returned by an API, never rotated — a new key would orphan every open expectation), 16 bytes
  as letters `a`–`p` so no scrubber number rule can touch it. Values are compared, never stored.
* Keys are stored as digests unless the app opts in (`show_key: true` per call, or `store_keys` on a rule), and
  then as scrubbed text. Lists show a 12-letter digest prefix otherwise.
* What this protects: the events table, instances, API, MCP, alerts, backups of them. What it does not: someone
  with the key table can try low-entropy values (amounts); the key table is per project and tenant-isolated (RLS).
* The SDK scrubber leaves an id-shaped key (`[\w.:-]{1,128}`) alone — a numeric order id passing the card checksum
  would otherwise become `[card]` and equal every other such key. Anything else in a key is scrubbed, and the
  server refuses a key that carries a scrubber mark (an e-mail or a phone number with `+` is not a key).
* Instances carry session / subject ids: kept 30 days, deleted with the subject; buckets carry none (90 days).

### 9. SDK surface

`@getargus/node` only (server-side helpers; `@getargus/core` gains one scrubber table entry, 105 bytes). Each call
emits one event through `emit`; nothing is awaited, nothing thrown (unusable arguments → `false`), the app's code
and timing are unchanged, a disabled SDK sends nothing. Works anywhere in a BullMQ job or a tRPC procedure (it
takes the ambient trace and job attributes). Names: `expectOutcome` / `fulfilOutcome` / `defineOutcome` rather than
a bare `expect`, which test frameworks own.

## API / MCP

| | |
|---|---|
| `GET …/outcomes[?hours=&environment=]` | every expectation: counts by verdict, rates, pending, mean / max fulfilment delay, `health`, issues |
| `GET …/outcomes/{name}[?hours=&environment=&limit=]` | + series, per release with release-health verdicts, slowest against the deadline, recent failures with path / check / loss, paths by kind |
| `PUT …/outcomes/{name}` (admin) | `{rule?, enabled?, critical?, store_keys?}`; a rule for a name the SDK declares is refused |
| `GET …/issues/{issue}/outcome` | the outcome of an outcome issue: summary, totals (instances, people, late after all), paths, examples |
| MCP | `list_outcomes`, `get_outcome` (name \| issue) — 25 read-only tools |

## Measured cost

Measured: "Scenario matrix" below (`burst_1000`): ≈ 5.8 ms of job time and ≈ 2.5 KB stored per expectation. Per event: an outcome side costs the expectation row read
(written at most once a minute or when something new is learned), one locked instance read, one insert or update,
one bucket upsert; the sweep one update per instance plus the loss read (once per batch and fulfilling side) and,
for an unmet one, the path probes and the issue rows.

## Scenario matrix (`scripts/outcome-matrix`, 2026-11-15)

`node scripts/outcome-matrix/run.mjs` (data `scripts/outcome-matrix/matrix.json`): own PostgreSQL 18 (54503), own
`redis-server` (58010), BullMQ 5.76.9 + postgres.js 3.4.9 + ioredis 5.11.1 (`examples/node-jobs/outcome-chain.mjs`: an
HTTP API process and a BullMQ worker process, `@getargus/node` of this workspace), a real local Argus server + worker
of this commit (debug build, `within` 5 s, settle 12 s), one project per scenario, verdicts read back through the
API. **9 of 9 passed** (`docs/evidence/outcome-matrix-2026-11-15/results.json`):

| Scenario | Verdicts read back | Path / detail |
|---|---|---|
| healthy chain (20) | 20 met | no issue |
| payment captured, job never enqueued (3 of 10) | 7 met, 3 unmet | `never_enqueued_likely` × 3, one issue |
| job enqueued, worker down (4), then recovers | 4 unmet → **4 late** after the restart, 3 met | `worker_silent` × 4; the issue says 4 arrived late after all |
| job completed, did nothing (3 of 7) | 4 met, 3 unmet | `completed_without_fulfilment` × 3 |
| wrong amount (3 of 7) | 4 met, 3 wrong | `check.mismatched = ["amount"]`, one issue |
| duplicate callback (5 × 2) | 5 met, 5 duplicates | expected 5, no issue |
| fulfilment before the expectation (5) | 5 met | orphans joined, delay 0 |
| telemetry lost on the fulfilling side (4) | 4 **unknown**, 0 unmet, 3 met | `loss.sdk_dropped.bad_request` (9 events the lossy path refused; the SDK's next health report said so) |
| burst of 1 000 | 1 000 met | sent in 1.2 s (50 at a time), all judged 2.1 s after the last callback |

**Cost** (burst, Apple M2, debug build, shared machine): the 2 000 outcome events took **2.9 ms of job run time
each** (2 001 `process_event:health` jobs, 5 765 ms of run time, 4 jobs at a time — wall time of the job, database
round trips included), i.e. ≈ 5.8 ms per expectation; the Argus worker process used 1.52 s of CPU for the whole
scenario, which also processed the API's and the worker's spans (≤ 1.5 ms CPU per expectation). Storage per
expectation: **544 bytes** of instance row (909 bytes of `outcome_instances` with its indexes), the two stored events
**1 908 bytes** of payload (timeline retention, 14 days), the hour bucket a constant (32 KiB of `outcome_buckets` for
the whole run). The sweeper ran 14 times in the project's tenant during the run, 170 ms in all.
Release-health and priority under traffic are not in the matrix (e2e `a_release_that_raises_the_unmet_rate…`).

## Known limits

* **Judgement latency** is deadline + settle time (default 6 min) + up to one sweep interval (15 s): the price of
  never calling lost telemetry broken. A fulfilling worker that reports health every minute could use a shorter
  settle time; the server cannot know per runtime, so it is one setting per worker.
* **A drop reported after the judgement does not revise `unmet`** to `unknown` (the issue and alert are out). A
  fulfilment that arrives later still revises it to `late`.
* **The first fulfilment decides.** Two workers fulfilling one key with different values: the first applied wins,
  the other is `conflicting`.
* **Rule matching is cached per worker process for 30 s**; a rule counts from then on (no backfill).
* **The path** reads one trace and the learned route; a chain that hops through an outbox table (a poller that
  starts a new trace) shows `no_follow_up` / `never_enqueued_likely` even when the outbox row exists.
* **Release attribution** is the expecting side's release; a broken worker release that the API does not share is
  seen through the issue's examples (`fulfil_release`), not as that release's regression.
* **Clock skew** between the two sides shifts met / late by the skew.
* No staging run; the triage agent does not call the new tools yet (not in its tool set).

## Migrations 0032, 0033

`outcome_expectations`, `outcome_instances`, `outcome_buckets`, `outcome_issues` (all tenant-scoped, FORCE RLS), the
sweeper's singleton index, the `outcome` alert trigger; `outcome_digest_keys` (select / insert only for the app role).

# ADR 0030 — Release health: regression, incident, low traffic, telemetry loss; repeated looks; relevant traffic

Status: accepted · 2026-11-14 · Scope: P4 G13 · Extends ADR 0007 (error verdicts, fix verification), ADR 0013 (flows, signals, timeouts), ADR 0015 (flag correlation)
Code: `crates/domain/src/health.rs` (attribution, health), `crates/domain/src/signal.rs` (`confirms_*`, `decide_code`), `crates/domain/src/regression.rs` (`confirms_escalation`), `crates/domain/src/flags.rs` (`stratified`), `crates/domain/src/flow.rs` (`explain_timeout`), migration `0026`, `crates/storage-postgres/src/candidates.rs`, `…/flows/evaluate.rs`, `…/regressions.rs`, `crates/server/src/flows/api.rs` (`scope_health`)
Proof: `crates/domain/tests/repeated_looks.rs` (simulation), `crates/e2e/tests/release_health.rs`, `crates/e2e/tests/insight.rs`, `crates/e2e/tests/flows.rs`, `scripts/release-scenarios.sh` (real server + worker + SDK)

## Problem

"Done when" of G13: a real regression, a general backend outage, low traffic and telemetry loss can be told apart.
Before this ADR four of the five looked alike:

| Situation | What the engine said before |
|---|---|
| Outage hitting every release | the old release `regressed` against its own earlier days, the new one `regressed` too ("worse than the last good baseline", evidence: not specific) and the new release's network error `escalated` against the previous release's whole life |
| Results dropped by the SDK | runs look abandoned; SDK drops labelled the read answers but did not stop a verdict |
| Exposure refused by ingest (quota) | error rates per stored event rise with nothing broken |
| Fix with traffic that never ran the broken code | `verified` after enough sessions of anything |

And independently: every verdict is re-tested after every burst of events for weeks; a performance regression is a
`warning` issue that the default regression rule (`min_level: error`) never announces; a new critical error code
inside a flow whose total failure rate stays low is no verdict at all.

## Decision

### 1. Attribution: release-aligned or time-aligned

Every `worse` signal finding carries `evidence.attribution` (`argus_domain::health::attribute`):

* `release` — decided against a like-with-like yardstick: an earlier release **in the same hours** (concurrent), a
  regressed release in the same hours that the target is still worse than, or the previous release while the target
  was worse from its start.
* `not_release_specific` — `own_earlier_traffic_was_healthy` (decided against the release's own earlier traffic, or
  against the previous release while the release's own traffic before the recent window was no worse than that same
  baseline: the rise began while the same code kept running) or `concurrent_releases_as_bad` (no worse than a release
  running in the same hours).

The issue and the alert stay — an outage must reach someone — but the alert payload carries `attribution`, and
release health calls it an `incident`. A release that is no worse than a regressed release in the same hours, with no
healthy yardstick, counts as `shared_incident`.

Error verdicts get the same question (`in_same_period` in the evidence): an `escalated` or `introduced` issue that the
other releases of the scope show **in the period the target has existed** — at least 3 affected units and at least half
the target's rate — becomes `not_release_specific` (new verdict value, migration 0026). Without another release with
enough traffic in that period the evidence says the question could not be answered.

### 2. Release health

One word per release scope (`health` on `GET …/releases/{release}/regressions` scopes and per scope on `GET …/releases`),
`argus_domain::health::health`, in this precedence:

| State | When |
|---|---|
| `regressed` | an attributed signal regression, an error `escalated`, a fixed issue `regressed` in this release, or an `introduced` issue with ≥ 5 affected units and p < 0.01 |
| `incident` | a not-release-specific signal regression, a shared incident, a `not_release_specific` error verdict |
| `telemetry_loss` | a verdict withheld for lost telemetry (`unreliable_coverage`), or ≥ 1 % of the recent window's telemetry lost (SDK-reported drops + ingest refusals) |
| `low_traffic` | nothing judged, for lack of units (`insufficient_data`, `awaiting_adoption`) |
| `no_baseline` | nothing judged, nothing to compare with |
| `healthy` | judged, nothing worse |
| `pending` | not evaluated yet |

With `reasons`, a sentence, the counts and the telemetry numbers.

### 3. Telemetry loss withholds what rests on it

* Abandonment is not judged when quota-refused `domain` events **plus the drops the release's SDKs reported**
  (`sessions.sdk_dropped` of the scope's sessions in the window) could be more than 1 % of the settled runs.
* `sessions.sdk_dropped` counts only drop reasons that can bias counts (`argus_domain::drops::biases_counts`, on the
  classes of ADR 0029, which moved to the domain crate so coverage and verdicts share one rule): SDK or server
  sampling and withheld consent drop a session whole, suppressed repeats are copies; every other reason, unknown ones
  included, is loss.
* Error verdicts on the event basis are not made (`status: unreliable_coverage`) when non-error events refused by a
  quota since the release appeared reach 1 % of what was stored.
* Fix verification is not `verified` while errors were refused by a quota since the fix, or SDKs of the fix scopes
  reported drops of ≥ 1 % of the events stored since then (`held_back_by: telemetry_loss`).

### 4. Repeated looks: confirm on later data

**Measured problem.** A scope is evaluated after every burst for weeks, on windows that overlap almost completely. The
simulation (`crates/domain/tests/repeated_looks.rs`: the worker's windows and state machine, null traffic where target
and concurrent baseline share one rate, 4 looks per hour for 14 days, rates 1–30 %, 3–100 sessions an hour, 1:1 and
1:5 staged) found **118 of 4 800 unchanged keys (2.5 %, up to 7 % in some cells) opening a false incident** at a
per-look level of 0.1 %; error escalations (ADR 0007, 1 % per look on cumulative counts) **66 of 2 700 (2.4 %)**.

**Method: a two-stage test — an overwhelming boundary for one look, else replication on independent data.**

* A look opens a verdict at once only when its p-value is below **1e-6** (rates, error codes, escalations) or
  **1e-7** (durations, two tests). A broken checkout passes that on the first look.
* Otherwise the first `worse` look makes the key a **candidate** (`verdict_candidates`, migration 0026) with the
  cumulative counts of that moment (target since it appeared; the concurrent yardstick release, when that decided).
  The first evaluation in which the data counted **after** the candidate look reaches its size decides **once**: the
  target side needs `max(30, ⌈5 ÷ the candidate's rate⌉)` units (≤ 20 000; a sample that expects fewer than five
  affected units cannot confirm a rare outcome, and the size depends only on the candidate look, so the level holds),
  the baseline side its minimum; rate still above the recovery bar (1.5× or +5 points), ≥ 3 affected, Fisher (or the split test)
  below **0.05** on those units alone → open; else `rejected`, and the key stays quiet for 24 hours (one recent
  window), so a window that stays significant on the same data cannot ask again.

Why this and not the alternatives:

* *Bonferroni / alpha-spending over looks* needs a known number of looks or a monotonically growing sample; looks are
  unbounded (signals are watched past 14 days) and the target window slides (last 24 hours), so the information does
  not grow. Spending α over an open-ended schedule makes the level per look vanish and the delay grow without bound.
* *Always-valid p-values (mSPRT)* hold for one growing sample with a fixed allocation; a sliding window with a
  baseline chosen anew at each look is neither.
* *Persistence over consecutive looks* does not help: consecutive looks share almost all their data.
* The candidate's confirmation uses only data the first look never saw, so under the null it passes with probability
  ≤ 0.05 whatever happened before: the false-incident rate per candidate is bounded by the product of the two levels.
  The cost is delay for mild regressions only.

**Measured result** (same seeds): **3 of 4 800 keys (0.06 %)** with a false incident in 14 days; error escalations
**6 of 2 700 (0.22 %)**. Every real break of the power grid is still found (100 of 100 each); median delay after the
break, per look → confirmed: 3 % → 30 % at 20 sessions/h 1.5 h → 1.75 h, at 3/h 10.5 h → 14.5 h, the same break on day
3 2.5 h → 4.25 h, 3 % → 8 % at 20/h 10.75 h → 22.75 h, 1 % → 3 % at 100/h 5 h → 9.5 h, 20 % → 40 % at 20/h
2.75 h → 4.75 h, 20 % → 32 % at 100/h 19.75 h → 19.75 h. Durations go through the same gate; their
null rate under repeated looks was **not simulated**.

### 5. New critical error code (`flow_error_code`)

One signal per flow and error code of its failures, key `<flow>#<code>` (the code is after the last `#`):
share of settled runs failing with that code against the baseline's, Fisher at 0.001, ≥ 5 affected runs, ≥ 2× the
baseline rate (any rate when the baseline never had the code) — **no absolute floor**: 9 debit failures in 500 offers
(1.8 %) are a verdict while the flow's total failure rate (3.4 % against 2 %) is not. Not judged while the flow's own
failure rate is worse (`covered_by_flow_failure`: one incident, the codes are its evidence). Level `error`; confirmed
like every other verdict; ≤ 20 codes per flow (the bucket's limit).

### 6. Fix verification on relevant traffic

When at least half of an issue's occurrences happened inside runs of one flow (operation id → `flow_runs`), the fix
baseline records that flow and its pre-fix rate per run; `verified` then also needs `max(30, ⌈3 ÷ rate⌉)` settled runs
(completed, failed, cancelled — abandoned runs never reached the code) of that flow in the fix-carrying releases
(`held_back_by: relevant_traffic`). Sessions that never ran the flow verify nothing.

### 7. Staged rollout, time zones, sampling (checked)

* Population: a staged release is compared with the earlier release **in the same hours** first (ADR 0013); that
  removes time of day and incidents, not a rollout that targets other users (stated in every answer).
* Time zones: buckets are server-receive hours; the concurrent baseline shares them. A `previous_release` baseline
  covers 14 whole days, so a target younger than a day is compared against all hours (known limit below).
* Sampling: the SDK holds a sampled-out session's events whole and sends none of its operation events, so flow
  rates stay unbiased (counts are a sample); session counts include every session (session events are never
  sampled). Event-basis error rates move with sample rates; that is why sessions are preferred and the answer warns.

### 8. Flag comparisons: time and exposure coverage

The flag test is stratified by UTC day (`flags::stratified`): an affected session of day `d` has the variant with the
probability of that day's exposure share; the tail is Poisson-binomial (exact up to 4 000 sessions, normal beyond), the
rate ratio Mantel–Haenszel. A rollout from 10 % to 90 % over two days with an outage on day two no longer names the
flag (test `a_rollout_that_changed_inside_the_window_is_compared_day_by_day`). Affected sessions on days without any
declared exposure are left out and counted in a warning.

### 9. Timeouts say why

Every flow answer's `timeout` carries `explanation` (`flow::explain_timeout`): setting (and what the history would
give), `3 × p99` within 60 s – 60 min (why the factor, the floor and the ceiling), or the 30-minute default (fewer than
30 completed runs). The constants are those of ADR 0013; the text is built from them.

### 10. Performance regressions are heard

A `regression` rule created without `min_level` now defaults to `warning` (performance regressions are `warning`
issues and already passed a statistical gate); rules narrowed to `error` or `fatal` say in the create answer and in the
rule list (`notifies_performance_regressions: false`, one warning) that they will not announce them. Existing rules are
not changed.

### 11. Surfaces

API as above; MCP `get_release_regressions` returns it (description names the states). Dashboard: the release page
shows each scope's health with its sentence and reasons, the release list the worst scope's word, the flow page why a
run counts as abandoned and — for an admin — a form to set the timeout or return to the derived value
(`apps/dashboard/src/test/g15.test.tsx`).

### 12. SDK

`withOperation(name, fn, { critical, attributes, errorCode, expected })` (all SDKs), `attributes.operation_started_at`
on start and result events (wire-v1 "Operations"; the server places a run whose start never arrived at that time), and
`attributes.route` on every server and consumer span of `@getargus/node`. Change records:
`docs/releases/changes/operations-with-operation-and-start-time.md`, `…/node-route-on-server-and-consumer-spans.md`.

## Known limits

* Attribution needs a yardstick: an outage that starts within the first day of a release that took all traffic at
  once, with no other release running, is attributed to the release (no own earlier traffic, no concurrent traffic).
  Cross-platform alignment (web and iOS both worse in the same hours) is not used.
* The error-side concurrency check counts the other releases' sessions from the hour the target appeared (hour
  granularity) and their occurrences from the minute.
* Backends report no sessions, so their SDK drops are not known per release; ingest refusals are per project, not per
  release, and are attributed to every scope of the project (worst case).
* Confirmation delays mild regressions (above). A candidate whose counts no longer belong together (another basis,
  retention moved the window) starts over.
* `previous_release` baselines are not matched by hour of day.
* The relevant-flow rule needs operation ids on the errors (captured inside `withOperation` / `startOperation`) and
  the runs' 30-day retention.

## Migration 0026

`verdict_candidates` (tenant-scoped, RLS, retention with the signal aggregates) and the check constraints of
`release_issues.verdict` (+ `not_release_specific`) and `release_scopes.status` (+ `unreliable_coverage`).

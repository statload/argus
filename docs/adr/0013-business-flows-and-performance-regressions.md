# ADR 0013 — Business flows and regressions beyond error counts

Status: accepted · 2026-11-13 · Scope: P3 F4 / F5 · Extends ADR 0007 (release order, `evaluate_release`, once-only alerts), ADR 0006 (one issue per signal), ADR 0011 (proven links)
Code: `crates/domain/src/flow.rs` (run state machine, timeout, histogram), `crates/domain/src/signal.rs` (tests, thresholds, adoption, baseline choice),
`crates/storage-postgres/src/flows.rs` (write path, sweeper), `…/flows/evaluate.rs` (verdicts), `…/flows/read.rs`, migration `0014`,
`crates/server/src/flows/` (API, labels, before/after), `crates/worker/src/process.rs` (hook, `sweep_flows`)
Proof: `crates/e2e/tests/flows.rs` (12 tests + 1 measurement; real ingest, worker, Postgres under RLS), unit tests next to each module, `crates/e2e/tests/flows_cost.rs` (measurement)

## What existed before

- Operations (`startOperation`) were `domain` events on the timeline. ADR 0007's impact listed the operations *an error
  happened in*, read from the timeline by id. Nothing counted runs, so there was no completion rate, no "who is stuck",
  and a flow that fails **without throwing** ("payment declined for everyone") left no trace in any verdict.
- Regression verdicts were about error issues only. A release that made checkout twice as slow, or abandoned twice as
  often, was a clean release.
- A release was compared with the previous release's whole life, whatever share of users had the new one.

## Decision

### 1. A flow is an operation name; a run is one `operation_id` on one platform

- Run events (wire-v1 "Operations"): `<flow>.started`, then one of `<flow>.completed | failed | cancelled`. Any other
  `domain` event carrying the `operation_id` is a **step** (`op.track`): the run remembers the last one (`stopped_at`),
  ordered by `(occurred_at, sequence)` — one runtime, so the pair is exact.
- Platform is part of the key: a backend that echoes the client's operation id reports a run of its own.
- `argus_domain::flow::transition` is the whole rule set; events arrive in any order, any number of times:

  | Situation | Rule |
  |---|---|
  | result before start | the start is **implied**: `completed ≤ started` always holds; the bucket counts `implied_starts` until the start arrives |
  | second, different result | ignored — one run has one outcome, the first one applied |
  | deadline passed | `abandoned` (below) |
  | result after `abandoned` | the abandonment is taken back (`late_results` + 1): the run was late, not abandoned |
  | step named like a result (`payment.completed` inside `checkout`) processed before the run's start | first counted as a run of `payment`; when `checkout.started` arrives that run is **taken back** out of every rollup and becomes the step. A result-shaped event of another flow name seen in between is set aside on the run (`pending_results`, ≤ 4) until the start says which one was the result |

- Exactly-once: the hook runs only when the timeline ledger mark (`processing_ledger`, processor `timeline`) was new —
  the guard of the session rollup, in the same transaction. No extra ledger row.
- At most 200 flows per project. Events of flows beyond it are counted (`untracked.events`) and not tracked: an
  operation name with an id in it must not grow the rollups without bound.

### 2. Abandonment: started, and no result within the flow's timeout

- **Timeout** of a flow, in this order: the project's setting (`PUT …/flows/{name}/settings {"timeout_seconds": n}`,
  1 s – 24 h) → **3 × p99** of the flow's completed runs over 14 days, never below 60 s or above 60 min, once 30 runs
  completed (refreshed hourly by the sweeper) → **30 min**, the session inactivity timeout of wire-v1: past it the user
  is not coming back to that run. The answer names the source (`setting | derived_from_p99 | default`).
- The deadline is set when the server first knows of the start (server clock: `received_at + timeout`) and is not moved
  by a later settings change.
- **Only the deadline abandons.** `session.end`, `app.background` or a crashed process do not: an operation still open
  then is abandoned when its timeout passes, like any other. (Offline devices deliver the result later; a background
  transition is not a decision of the user.)
- A per-tenant singleton job `sweep_flows` (the `evaluate_monitors` pattern: partial unique index on `jobs`, re-queues
  itself every 30 s while any run is open, armed by the worker loop) marks overdue runs in batches of 200 and asks for
  the release's evaluation — an abandonment changes a rate without any event arriving. A run is marked ≤ 30 s after its
  deadline (+ ≤ 15 s to arm the first sweeper after an idle period); the verdict follows with the evaluation interval.
- Open runs are in **no** rate. Rates are shares of *settled* runs (completed + failed + cancelled + abandoned).

### 3. Rollups (migration 0014) — constant work per event, no scan of `events`

| Table | Row | Why |
|---|---|---|
| `flows` | project × flow | timeout setting, derived timeout, `critical` (the SDK said so on some run) |
| `flow_runs` | project × operation × platform | the run's state, scope, session, subject, last step, deadline. The only table that grows with traffic; kept 30 days (as long as the occurrence ledger it is joined with) |
| `flow_actors` | release scope × flow × (session \| subject) | runs per outcome of ONE actor. A counter going 0 → 1 is a new distinct session; 1 → 0 (late result) takes it back. Exact distinct counts for O(1) per event |
| `flow_buckets` | release scope × flow × hour | runs per outcome, distinct sessions / subjects per outcome, error-code split of failures (≤ 20 codes), duration histogram of completed runs |
| `perf_buckets` | signal × release scope × hour × key | duration histogram of backend routes (`server` / `consumer` spans, key = `attributes.route` else the span name), web vitals (LCP, INP, CLS ×1000) and mobile vitals (cold start, screen transition); ≤ 100 keys per scope and hour, the rest under `(other)` |
| `release_traffic` | release scope × hour | new sessions (worker, where the session is counted) and stored events (ingest, with the `release_scopes` write, ≤ once per second): adoption over time |
| `release_signals` | release scope × signal × key | the verdict row (as `release_issues` for errors): evidence, `alerted_at` guard |
| `signal_issues` | environment + platform × signal × key | the ONE issue of the signal |
| `release_signal_scopes` | release scope | summary of the last evaluation (adoption, counts per status) |

- A run is counted in the hour (server receive time) of its first event; every later transition goes to the same
  bucket, so a bucket is always "the runs that started here and how they ended so far".
- Sessions and subjects are counted in the hour they *first* reached an outcome in a release: sums over a release are
  distinct; sums over a slice of its hours are "new in that slice".
- **Durations: fixed log-spaced buckets** (8 per doubling, edges 2^(i/8) ms, 193 buckets up to 4.6 h), stored sparse as
  a JSON object. Chosen over a t-digest / DDSketch library because merging is integer addition per key — one SQL upsert,
  one `GROUP BY`, exact under any merge order, no dependency — and the error is fixed: a value is within ±4.4 % of its
  bucket's centre. The price is resolution: a shift below one bucket (9 %) cannot be seen. The effect floor (§5) is 25 %.
- Statements per event: start or result of a run **3** (lock the run; both actors; the run and its bucket together);
  a step **1**; a span **1**; a page view with three vitals **3**; every other kind **0**. No extra read: for `domain` /
  `span` / `navigation` events the one read of the stored event serves the session rollup too. Rare extras: the first
  run of a flow in an hour (+2, creating the bucket), a flow's first sight (+2), a new route in an hour (+2), a
  take-back. One more per **new session** of any kind: the hourly adoption counter.
- **Lock order**, the same in every transaction: release row (read without a lock; written about once a minute) →
  run → actors (session before subject) → session row → release-scope row → hour buckets. For an operation, span or
  navigation event the reads and the job's completion come first and the rows are taken in one stretch at the end
  (`rollup_signal_event`): the events of one run arrive together and take the same run and session rows, so they are
  processed one after another whatever the concurrency, and what each holds those rows for is the cost of a run. The
  release-scope row is hot (every new session counts there) and is taken after the run's own rows, so nothing that can
  be done before it is done under it. The bucket rows are the **last** write, after the job's completion too, and only
  when due (below). The sweeper handles many runs per transaction: all actor rows in key order before any bucket row,
  and it asks for the release's evaluation (a release-scope row) only after it committed. The signal evaluation runs in
  a transaction of its own *before* the error evaluation: it opens issues (project + issue rows) and must not hold the
  release-scope row while doing so. (Found the hard way: `deadlock detected` in the e2e tests, twice, before the order
  was fixed.)
- **The release row is not locked by an event that does not change it.** `INSERT … ON CONFLICT DO UPDATE … WHERE`
  locks the conflicting row even when the WHERE is false; every event of a release took that lock and held it to its
  commit, so all workers queued on one row per release (found while measuring this ADR's cost; it predates it and hit
  every kind, operations most because their transactions are longest). `errors::touch_release` reads first and
  writes only when the row is missing or moves.
- **Bucket deltas are folded in memory per worker process** (`flows::fold`, the pattern of `server::traffic`). A
  bucket row is written from an event's transaction at most once per `rollup_flush_interval` (1 s) per process: the
  first change of a bucket at once (the flow is visible from its first commit), the changes in between kept in memory
  and carried by the next event that finds the bucket due, or by the worker loop's flush once the bucket goes quiet,
  on shutdown, and before the process evaluates a release. Deltas are signed sums and the merge is plain addition
  (`argus_counter_merge`, never clamped), so a take-back that reaches the row before the addition it takes back (two
  workers) still leaves the exact count. A transaction that fails gives its claim back: nothing durable is lost,
  nothing that was rolled back is counted. The run, its state machine and its actor counters stay in the event's
  transaction and exact.
- **A hard kill** (no shutdown flush) loses the bucket deltas of that process since its last write of each bucket —
  at most one interval of them; never a run, never an actor counter. The maintenance job **heals** it: for hours two
  to four hours old whose runs have been quiet for ten minutes it recomputes the run counters, error codes, duration
  histogram and sum of every bucket that disagrees with `flow_runs` (`flows::upkeep::heal`). The distinct session /
  subject counts of the lost interval are not recoverable from the runs (they record the order in which actors
  crossed zero) and stay low by what was lost; performance buckets (`perf_buckets`) have no per-sample rows and are
  not healed either.
- **Closed days are compacted.** The maintenance job merges the hour rows of days older than three whole days into
  one row per day (`hours` = 24), split at every hour in which a release of the scope appeared (`flows::upkeep::compact`).
  Every window an evaluation reads begins on a release's first hour, a day boundary (the 14-day horizons are whole days
  now) or inside the last three days, so it begins and ends on a row boundary: verdicts are identical before and after
  (tested on the same data). Counters and histograms merge by integer addition; nothing is approximated. A late write
  into a compacted day creates an hour row that the next run merges. Read surfaces that start mid-day inside the
  compacted range (an issue's before/after window) count a stored day by its start and say so in a warning.
- Retention: runs and nothing else carry identities → 30 days and removed with the subject (`delete_subject`); the
  aggregates live as long as the release rollups (90 days). No backfill: flows are counted from the migration on.

### 4. Numbers that are not exact say so

`coverage` of every flow answer (pure rule `signal::flow_coverage`, drops from `ingest_drops` and `sdk.health`):

| What was shed in the window | Counts | Completion | Failure | Abandonment |
|---|---|---|---|---|
| nothing | `exact` | `exact` | `exact` | `exact` |
| server-side sampling (configured, or drops seen) | `lower_bound` | `estimate` | `estimate` | `estimate` |
| a quota rejected `domain` events, or SDKs reported drops | `lower_bound` | `lower_bound` | `estimate` | `upper_bound` |

- Sampling keeps or drops a **session** whole (wire-v1 §12), so the kept runs are an unbiased sample.
- A quota drops single events: a run whose result was dropped looks abandoned. Therefore **abandonment is not judged**
  (`unreliable_coverage`) when quota-dropped `domain` events could be more than 1 % of the flow's settled runs (worst
  case: every drop was a result of this flow). Failure is still judged: a dropped result is no more often a failure.

### 5. Signals, tests, thresholds

One engine (ADR 0007's): same release order, same `evaluate_release` job, rollups only. New per release scope:

| Signal | Key | Unit | Verdict when |
|---|---|---|---|
| `flow_failure`, `flow_abandonment` | flow | sessions with a settled run when both sides have ≥ 30, else settled runs | both sides ≥ 30 units · ≥ 5 affected · rate rose by ≥ 1 point AND (at least doubled OR rose by ≥ 10 points) · Fisher's exact test, one-sided, p < 0.001 |
| `flow_duration` | flow | completed runs | both sides ≥ 200 samples, and either **shift**: Mann–Whitney (one-sided, tie-corrected, on the histograms) p < 0.0005 AND p50 ≥ 1.25 × baseline AND p50 grew by the absolute floor; or **tail**: share of samples above the baseline's p95, Fisher p < 0.0005 AND p95 ≥ 1.25 × AND p95 grew by the floor |
| `span_duration` | route | spans | same; floor 50 ms |
| `web_lcp`, `web_inp`, `web_cls` | route | page views | same; floors 200 ms, 50 ms, 0.05 |
| `mobile_cold_start`, `mobile_transition` | `(app)`, screen | starts, views | same; floors 200 ms, 50 ms (`flow_duration`: 100 ms) |

- **Why Fisher and not ADR 0007's binomial split:** the split assumes a rare event. An abandonment rate of 40 % is
  not rare, and the split loses its power there (40 % → 55 % on 200 units a side: split p = 0.018, Fisher p = 0.0018).
  For rare events the two agree (unit test). The second branch of "material" exists for the same reason: a rate of
  40 % cannot double.
- **Why two duration tests:** a regression of the tail (one request in ten takes 4 s longer) does not move the median
  and barely moves a rank sum. Each test at 0.0005, together ≤ 0.1 % before the floors.
- **Why the levels are 10× stricter than ADR 0007's 1 %:** a project has many flows and routes, each a comparison of
  its own, and every verdict opens an issue. A real break passes easily (3 % → 30 % on 100 sessions a side: found in
  > 97 % of simulated cases; on 60 a side > 75 %).
- **False-positive bound** = the test level, by construction (Fisher is exact; Mann–Whitney is the normal approximation
  with tie correction). Simulation with a fixed seed, both sides drawn from one distribution
  (`rate_false_positives_stay_below_alpha`, `duration_false_positives_stay_below_the_documented_bound`):
  **rates 55 of 80 000 pairs (0.07 %)** over rates 0.5 %…70 % and sizes 30…1000; **durations 3 of 10 000 pairs
  (0.03 %)** over lognormal σ 0.5…1.2 and sizes 200…5000. A 3 ms shift over 300 000 samples a side is significant
  (p < 1e-9) and not a verdict (`a_three_millisecond_shift_on_huge_volume_is_not_a_regression`).
- Not bounded: the same key is judged again on every evaluation (repeated looks), and samples of one session are not
  independent for durations. The hysteresis (below) and the effect floors are the guard; there is no sequential correction.
- A flow whose runs mostly lack a start event (`implied_starts` > half) is not judged (`no_start_events`): those are
  result events of something that is not an SDK operation.

### 6. What is compared with what — adoption

- **Adoption** = the release's share of the scope's new sessions in the last 24 hours (stored events when the scope has
  no sessions): `staged` < 50 % ≤ `majority` < 95 % ≤ `full`. Stored per evaluation and **in the evidence of every
  verdict**.
- **Target window**: the release's last 24 hours when they hold enough units, otherwise everything since it appeared
  (≤ 14 days). A signal therefore opens when the release breaks and closes when it stops, instead of being diluted by —
  or stuck on — the days before.
- **Baseline**, first that has the minimum (`signal::pick_baseline`, ≤ 4 releases back — an evaluation reads the
  buckets of every candidate):
  1. `concurrent` — an earlier release's traffic **in the same hours** as the target window (a staged rollout: same
     time of day, same incident, same week);
  2. `previous_release` — its 14 days before the target release appeared;
  3. `same_release_earlier` — the release's own days before its last 24 hours (the first release of a scope, or a flow
     that breaks with no release in sight).
- A release that is itself regressed for the key is **not a yardstick for health**: its history is skipped. Its
  *concurrent* traffic is still the like-with-like comparison, read together with the healthy baseline
  (`signal::combine`): worse than even the broken release in the same hours → the new release's own regression;
  no worse than it but worse than the last good baseline → regressed, and the evidence says it is not specific to the
  release; no worse than it and no healthy baseline → reported as exactly that, changes nothing.
- **No verdict** is an answer per key: `awaiting_adoption` (too few units and the release is `staged`),
  `insufficient_data`, `no_baseline`, `no_start_events`, `unreliable_coverage`. Counted per signal in the scope summary.
- Releases stay evaluated after ADR 0007's 14-day window for signals only (`signals_only` jobs): a flow can break on
  day 20. Error verdicts stay frozen.

### 7. State, issue, alert

- Per release × signal × key: `regressed` on a `worse` finding; stays through `elevated` (above the recovery bar:
  ratio 1.5 or +5 points; durations 1.1× and half the floor) and through silence; `recovered` only on `not_worse`
  against a healthy baseline. Opening needs more than staying: no flapping around one threshold.
- **One issue per signal key and environment + platform** (`signal_issues`), through the issue machinery as monitors
  do: created on the first regression (`error_type` `FlowFailureRate | FlowAbandonmentRate | FlowDurationRegression |
  RouteDurationRegression | WebVitalRegression | MobileVitalRegression`, `culprit` = the key, title with both rates
  and the dominant error code), updated to the newest regressed release, resolved by the data when no release of the
  scope is regressed for the key any more, reopened (`regressed`) by the next incident. Level `error` for flow rates,
  `warning` for durations (alert rules default to `min_level: error`).
- A later release that is back at a healthy baseline ends an earlier release's incident: those rows become
  `superseded` (`superseded_by`), the issue is resolved in that release.
- **Alert**: the `regression` rules, once per (signal, key, release) and incident — `release_signals.alerted_at`,
  compare-and-set before `fan_out`, cleared on recovery. Payload: `reason` (`flow_failure_rate | flow_abandonment_rate |
  latency_regressed`), `release`, `baseline_release`, `signal`, `key`, `continues_from` when an earlier release's
  incident was already open. No `new_issue` alert and no automatic triage run: the issue is the regression.
- A person resolving such an issue does not stop the signal; the issue is reopened by the next incident, not by the
  next evaluation of the same one.

### 8. Stuck users, before / after

- **Stuck** (`GET …/flows/{name}`): the newest failed / abandoned runs with session, subject, `stopped_at` (last step),
  the errors captured inside the run (`issue_occurrences.operation_id`, new partial index) and what those errors were
  **proven** to follow from (`causal_links.strength = 'proven'`). Other errors of the same session are a count
  (`session_errors_not_attributed`), never a list: same time is not same cause.
- **Issue** (`GET …/issues/{issue}/flow-impact`): the flow runs its errors happened in (operation id, or proven causal
  link to an error that did), and each such flow in whole hours before vs after the issue was first received:
  failure, abandonment, non-completion (the completion rate from the other side) and duration, each with the test and
  floors of a verdict and `insufficient_data` as an answer. With it the release mix of both windows and, when the
  issue's first release ran next to others, that release against the others in the same hours.
- **Release** (`GET …/releases/{release}/flow-impact`): every flow of the release against its baseline, computed at
  read time by the function the worker stores verdicts from (`evaluate::compute`), plus the latency comparisons.

## API / MCP

| | |
|---|---|
| `GET /api/v1/projects/{p}/flows[?hours=&environment=&platform=&release=]` | flows with runs, rates, sessions / subjects, p50 / p95, timeout and its source, `health` (`regressed | ok | no_data`), open signals |
| `GET …/flows/{name}[?from=&to=&hours=&…&stuck=failed,abandoned&limit=]` | totals, series (hourly ≤ 72 h, else daily), per release, per scope, `stuck` |
| `PUT …/flows/{name}/settings` (admin) | `{"timeout_seconds": n \| null}` |
| `GET …/issues/{issue}/flow-impact[?window_hours=]`, `GET …/releases/{release}/flow-impact[?environment=&platform=]` | §8 |
| `GET …/releases/{release}/regressions` | each scope gains `adoption` and `signals` (`flow_failure`, `flow_abandonment`, `latency`, `recovered`, `superseded`, `counts`); `coverage.signal_thresholds` |
| `GET …/releases` | each release gains `signals` (per scope: adoption, regressed count, counts) |
| `GET …/issues/{issue}/bundle`, `…/handoff` | `flow_impact` / `evidence.flow_impact` summary (additive; handoff schema v1) |
| MCP | `list_flows`, `get_flow_impact` (flow \| issue \| release) — 21 read-only tools |
| Reproduction recipe | `expected` derives from the flow when the session did not complete the operation earlier: ≥ 20 completed runs and ≥ half of the settled ones in the failing event's environment + platform over 7 whole days (`source: flow_statistics`, `evidence_ref: flow:<name>`; repro-v1) |
| Bundle | `flow_impact` takes part in the byte-budget ladder: names at step 7, status at step 9, `status` + `omitted` at step 12, `status` at the floor |
| Triage agent | eleventh tool `get_flow_impact`; `flow:<name>` is citable only when an answer lists it in `evidence_refs` (an attribute named `flow` is captured text) and rests on `telemetry_loss` in the coverage map. Prompt version 7 |

## Measured cost

`cargo test --release -p argus-e2e --test flows_cost -- --ignored --nocapture`, development machine shared with other
builds (load average 8–38), Postgres `fsync=off`, 4 jobs at a time, release evaluation debounced as in production; the
same file built on the `main` this branch sits on for "before", both binaries run alternately. Wall time of draining
4 000 events ÷ events, best of two runs:

| Traffic | Before | After | After, bucket written with every event |
|---|---|---|---|
| kinds the rollups do not read (session, network, lifecycle) | 0.39 ms | 0.34 ms | 0.35 ms |
| operations: start + result, one flow | 0.40 ms | 0.46 ms (+16 %) | 0.52 ms |
| operations: start + 2 steps + result | 0.38 ms | 0.50 ms (+32 %) | 0.60 ms |
| backend spans, 20 routes | 0.26 ms | 0.21 ms | 0.24 ms |
| web vitals, 3 metrics per view, 20 routes | 0.43 ms | 0.41 ms | 0.62 ms |

- The first version of this ADR measured 0.48 → 0.92 ms for operations: every run of a flow queued on its hour
  bucket. Three changes took it back: bucket deltas folded per process (§3); the release row no longer locked by every
  event (a lock that predates this ADR and slowed every kind — hence "after" below "before" for kinds without flow
  work); and an operation event's rows taken in one stretch at the end of its transaction. The remainder is work —
  three statements per start or result, one per step — in the worst case where all events of a run are processed at
  the same moment and wait on the run's row in turn. Steps stay above the 15 % aimed at.
- One signal evaluation over 100 500 hour rows (2 releases, 14 days, 50 flows + 100 routes, 250 keys): 0.41 s to
  compute; after daily compaction 27 900 rows and 0.11 s, with identical verdicts. Hence **a scope's signals are
  evaluated at most once per two debounces** (1 minute in production, was 5); events in between queue ONE deferred
  evaluation for the end of the interval. Detection latency ≤ ≈ 1.5 minutes. Error verdicts keep their 30 s.
- Caveats, and the same tables in Turkish with more detail: `docs/STATUS.md` ("Worker: akış ve performans rollup maliyeti").

## Known limits

- **Statistics, not causality.** A verdict says the release is materially worse than its baseline at the stated level.
  A concurrent baseline removes time-of-day and incident effects; it does not remove a rollout that targets different
  users (beta testers, one country).
- **One class per flow and cause, not per error code.** `flow_failure` judges the total failure rate; the codes are
  evidence (the dominant one is in the title). A new code that appears while the total stays within the floors is not
  a verdict.
- **Events without `release`** are counted and readable, never judged: the engine is per release scope.
- **Rollup counters can lag by one flush interval** (1 s) per worker process, and a hard kill loses that interval of
  bucket deltas: run counters are healed by maintenance within hours, distinct session / subject counts and route
  latency samples of that interval are not (§3).
- **Hour buckets.** "Concurrent" and "before the release" are whole hours of the server's receive time; a release that
  replaces another within the hour is compared with traffic that partly preceded it. Offline devices land in the hour
  their events arrive.
- **Sessions per slice.** In a slice of a release's hours a session is counted where it first reached an outcome; the
  rate of a slice is "new affected sessions ÷ new settled sessions" (clamped to stay a proportion).
- **Session and subject of a run** are those of its first counted event. A run counted by a result that carried no
  subject (identity changed mid-run) shows the start's subject but is in no subject count.
- **Drops are per project.** The quota guard cannot know which flow lost events; it assumes the worst for each. Drop
  counters are written every 10 s per server process: an evaluation sooner than that after a drop does not see it
  (production debounce is 30 s).
- **SDK-side drops** (`sdk.health`) label the read answers; they do not stop a verdict.
- **Alert rule cooldown applies**: a second message about the same issue within a rule's cooldown is not sent.
- **Per-route cardinality**: 100 keys per signal, scope and hour; beyond it `(other)`, which is never judged. 200 keys
  per signal are judged per evaluation, largest first (the summary says when more exist).
- **Latency of a route is one distribution.** No split by status code, method or region; `client` and `internal` spans
  are not measured.
- **Timeout changes are not retroactive**, and the derived timeout uses all release scopes of a flow together.
- No backfill, no dashboard screens (API and MCP only), no load test: the cost numbers are from one development
  machine. The triage tool and prompt were not run against a real model (no provider key; ADR 0008's limit).

## SDK notes

- `@getargus/core` marks an operation's own start and result with `attributes.operation_event: "start" | "result"`
  (wire-v1 "Operations"); steps (`op.track`) carry no marker. Once a run has a marked event, every unmarked event of
  it is a step whatever its name, and what unmarked result-shaped events counted before is taken back; a marker that
  contradicts the name is ignored. Older SDKs keep the naming rule (a step named `x.completed` before the start is
  counted under `x` until the start arrives).
- Would still help: (1) the operation's own start time on the result event, so a run whose start was dropped has an
  exact duration window; (2) `route` on `server` spans from every backend integration (today the span name is the
  fallback key).

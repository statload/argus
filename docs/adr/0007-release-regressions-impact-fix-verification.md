# ADR 0007 — Release regression verdicts, impact and fix verification

Status: accepted · 2026-11-13 · Scope: P3 D1 / D2 / D5 · Extends ADR 0005 (issue lifecycle) · Extended by ADR 0013 (flow and latency signals, adoption, on the same engine)
Code: `crates/domain/src/regression.rs` (pure rules + thresholds), `crates/storage-postgres/src/regressions.rs`,
`…/impact.rs`, migration `0007`, `crates/server/src/insight.rs` · Proof: `crates/e2e/tests/insight.rs`

## What existed before

- `resolved → regressed` per issue, with the release-order guard (ADR 0005, `errors::maybe_regress`) and one
  `regression` alert at the transition.
- `GET …/releases/compare?base=&target=`: an on-demand diff of two releases somebody picks. Raw counts, no verdict.
- `sessions_affected` / `subjects_affected` on an issue: two distinct counts, no window, no statement about what is missing.

Nothing decided on its own what a release broke, nothing counted affected business operations, nothing tracked a fix.

## Decision

### Release order

- A release is ordered **per environment + platform** ("scope") by the server receive time of its first event
  (`release_scopes.first_seen_at`, written by ingest; ties broken by name).
- **Not semver.** `release` is a free-form client string (`app@1.2.0+34`, `api@2026.11.12`, a git sha); "previous"
  has to mean "what users ran before", and a hotfix `1.1.1` shipped after `1.2.0`, a rollback or a date-named backend
  build all break version order. First-seen is also immune to late uploads: an old offline build keeps its old place.
- Per scope because `web` and `ios` (or `staging` and `production`) release independently; comparing across them
  compares different code and different users.

### Rollups (migration 0007) — no scans per event

| Table | Row | Written by |
|---|---|---|
| `release_scopes` | release × environment × platform: first/last seen, `sessions`, `events` (stored non-error telemetry), persisted summary | ingest: **at most one upsert per scope and second** (see below); worker: one per new session |
| `release_issues` | issue × release scope: `occurrences`, distinct `sessions`, verdict, evidence, regression facts, `alerted_at` | worker, with the occurrence ledger (same idempotency: moves and re-classification are followed) |

`issue_occurrences` gains `platform` and `operation_id`; `issues` gains `fix_baseline`.

### Ingest and the scope row

Every batch of a release adds to the same `release_scopes` row. Written from each ingest transaction, the row lock is
held until that commit and concurrent batches of one release wait for each other: measured on a dev machine with
`fsync=off`, accept p95 on one release rose by 57 % at 8 clients and about doubled at 32 (+93…124 %), throughput fell
by 3–18 % (`docs/STATUS.md`, "Ingest: release-scope yazması"). With `fsync` on the lock is held across the WAL flush
of every batch; that was not measured.

So ingest writes a scope row **at most once per `ARGUS_RELEASE_TRAFFIC_INTERVAL_SECS` (default 1 s)**:

- The first batch of a scope seen by a server process always writes, in its own transaction: the row exists and the
  release is ordered (`first_seen_at`) from the first commit on, exactly as before.
- Later batches inside the interval only add to an in-process counter (`crates/server/src/traffic.rs`). The next batch
  after the interval writes its own traffic plus everything pending, in its transaction; a background flush (every
  interval) and the shutdown path write what no batch carried.
- A failed transaction puts back what it had taken over; its own events were not stored, so they are not counted.
  Duplicates are counted once, when first accepted.
- Deferred is a counter and `last_seen_at`, never an event. A hard kill loses at most one interval of `events` per
  scope and process; `sessions`, occurrences and verdict inputs from the ledger are written by the worker and are not
  affected. Evaluation runs 30 s after the events, so it reads settled numbers.
- `0` restores "one upsert per batch" (exact at every commit; what the e2e harness uses so tests read counts right
  after an ingest).

Considered and rejected: counting in the worker (one write per event instead of per batch, same row); a separate
transaction after the commit (same lock, one more round trip per batch); dropping the counter (the `events` basis is
what gives verdicts to releases without session tracking).

### Evaluation

- Every processed event of a release marks `release_scopes.eval_queued_at` (a read that matches nothing while a job
  is queued) and queues one `evaluate_release` job, delayed by `release_eval_delay_secs` (30 s). A busy release is
  re-evaluated at most once per delay; an idle one never. A job that never starts (dead-lettered) is replaced after
  15 minutes by the next event.
- The job reads the two rollups only — at most 1000 issue rows of the release, joined to the baseline's — and stores
  verdicts + summary. Nobody has to run a query for a verdict to exist.
- A release is evaluated for 14 days after it is first seen, then frozen. An older release that shows an issue for
  the first time (late upload) re-queues the newer releases that had called that issue new.

### Verdicts and thresholds

Unit = **session** when both releases have ≥ 30 sessions, otherwise **stored non-error telemetry event** (≥ 300 on
both sides; backends). An issue counts once per affected session, so one looping client is one unit.

Every statistical claim is one test: with `k_t` affected units in the target, `k_b` in the baseline and exposures
`n_t`, `n_b`, under an unchanged rate each affected unit falls in the target with probability `n_t / (n_t + n_b)`;
`p` = P(≥ `k_t` of `k_t + k_b`) (exact binomial tail).

| Verdict | Rule | Why this bounds false positives |
|---|---|---|
| `regressed` | The issue went `resolved → regressed` on an occurrence of this release (ADR 0005 rule) | A fact about a human-declared fix: no volume threshold; late uploads from older builds are excluded by release order |
| `introduced` | Never seen in **any** earlier release of the scope, and `p < 0.05` against the exposure of all of them | Excludes "the old releases just had too little traffic to show it": 1 sighting needs 19× the exposure behind it, 5 need only equal exposure |
| `escalated` | Seen before; ≥ 5 affected units; rate ≥ 2× the baseline's; `p < 0.01` | At most 1 % of unchanged issues pass the test (checked exhaustively in `false_positive_rate_is_bounded_by_alpha`); the ratio and unit floors drop significant-but-small rises |
| `first_seen_unconfirmed` | First seen here, `p ≥ 0.05` | Listed as a candidate, never as a verdict |
| `present_before` | Everything else | — |

- **Baseline** = the nearest earlier release of the scope (≤ 10 back) that reaches the minimum in a common unit; a
  hotfix that lived for an hour is skipped.
- **No verdict** (`status`): `insufficient_data` (target below 30 sessions and 300 events), `no_baseline` (no earlier
  release with enough traffic — always true for a scope's first release), `pending`. Regressions are listed regardless.
- Thresholds are constants in `regression.rs`, returned in `coverage.thresholds` of every answer. Not configurable
  per project yet.

### Alerts

- A `regression` rule fires for a `regressed` issue exactly where it always did (the state transition in
  `process.rs`); `mark_regressed` stamps `release_issues.alerted_at` in the same transaction, so the evaluation never
  announces it again.
- An `escalated` verdict fires the same `regression` rules **once per issue and release**: `alerted_at` is set by a
  compare-and-set before `fan_out`, so retries, repeated evaluations and a verdict that flaps cannot repeat it. The
  payload carries `reason` (`recurred_after_fix` | `rate_escalated`) and `release`.
- `introduced` does not alert: an issue that is new to the project already fired `new_issue`.

### Impact (D2)

- From the occurrence ledger, bounded by issue + window (≤ 30 days): occurrences, distinct sessions, distinct
  subjects, first/last seen, split per release; what cannot be attributed is returned next to it (`anonymous_sessions`,
  `occurrences_without_subject`, `occurrences_without_session`).
- **Operations**: the ledger stores the `operation_id` of each occurrence. Name, outcome and the `critical` flag are
  read from the operation's own `domain` events by id (`<name>.started|completed|failed|cancelled`, wire-v1). SDKs now
  send `attributes.critical: true` for `startOperation(name, attrs, { critical: true })` — before this ADR the flag
  never left the device.
- `coverage` labels `occurrences`, `sessions`, `subjects`, `operations` as `exact` or `lower_bound`; `warnings` say why:
  errors rejected by the error quota, SDK-reported drops in affected sessions, occurrences without session or subject,
  operations whose events were sampled out / over quota / expired, the lookup cap (2000 operations).

### Fix verification (D5)

- Resolving an issue snapshots `issues.fix_baseline`: the scopes it was seen in, its pre-fix rate there (affected ÷
  exposure over the releases that showed it) and the traffic the fix-carrying releases already had.
- Fix-carrying = the named `resolved_in_release` and every release first seen after it — the order `maybe_regress`
  uses. Without a named release every release counts, as any release can regress the issue.
- **Enough traffic** = `required_exposure = max(minimum, ⌈3 ÷ pre-fix rate⌉)`: the traffic in which the old rate would
  have produced three occurrences; seeing none then has probability e⁻³ ≈ 5 %. Minimum = 30 sessions / 300 events.

| State | Meaning |
|---|---|
| `awaiting_traffic` | fewer than `required_exposure` sessions/events since the fix — also when the fix release has not reported yet, or no pre-fix rate is known (then "enough" is undefined and it never verifies) |
| `verified` | `required_exposure` reached, no recurrence |
| `recurred` | the issue is `regressed`; links the release and event of D1's `regressed` verdict |
| `not_tracked` | resolved without a baseline (before this migration, or by a monitor's recovery) |

Computed at read time from the rollups; `verified` is never stored, so a later recurrence always wins.

## API / MCP

| | |
|---|---|
| `GET /api/v1/projects/{p}/releases/{release}/regressions[?environment=&platform=]` | per scope: status, basis, baseline, volumes, `introduced` / `regressed` / `escalated` / `first_seen_unconfirmed` with evidence; `impact` of those issues in the release |
| `GET …/releases` | each release gains `regressions` (per-scope status + counts) |
| `GET …/issues/{issue}/impact[?from=&to=&release=]` | D2 |
| `GET …/issues/{issue}/fix-verification`, `GET …/fix-verifications[?state=]` | D5 |
| `GET …/issues/{issue}`, `…/bundle` | gain `impact`, `release_verdicts`, `fix_verification` |
| MCP | `get_release_regressions`, `get_issue_impact`, `get_fix_verification` (read-only, 11 tools in total) |

## Known limits

- **Statistics, not causality.** `introduced` = first observed under enough prior exposure, not where the defect was
  written. Staged rollouts reach different users than the previous release did; the thresholds do not correct for that.
- **Denominators are stored telemetry.** Session counts miss sessions whose events never arrived; the event basis moves
  with server-side sampling and quotas, so a settings change between two releases can fake or hide an escalation (the
  answer warns when the basis is events). Sessions are counted where their first release-bearing event was processed.
- Verdicts lag by the debounce (30 s) plus queue time. Frozen 14 days after first sight: a rollback to an old release
  gets no new verdicts.
- Rollups live 90 days. An issue silent for longer looks new to its scope; `known_before_in_project` exposes that.
- Backfill (migration 0007) orders pre-existing releases by their project-wide first sighting, not per scope.
- One issue with several fingerprints processed concurrently can count an affected session twice (the lock is per
  fingerprint). Not observed; bounded by the issue's occurrences.
- Fix verification measures traffic, not the code path: a fix for a rare condition can be `verified` and still wrong.
  A recurrence reported without `release` reopens the issue but has no release to link to.
- Operation names/outcomes exist only while their timeline events do (14 days) and only if they were not sampled out.
- Release traffic (`events`, `last_seen_at`) reaches `release_scopes` up to one interval late and is per server
  process until then; a hard kill loses what was counted since the last write (see "Ingest and the scope row").
- No dashboard screens yet (API and MCP only).

# ADR 0037 — Issue priority: which failures matter most, and why, in one sentence

Status: accepted · 2026-11-14 · Asked by the owner's operator: the owner (a non-developer running a marketplace app,
SNK) opens the dashboard and sees, without picking a user first, which failures matter most and what to do about each
· Builds on ADR 0007 (verdicts, fix verification), ADR 0013 (flows), ADR 0028 (investigation screen), ADR 0029
(`argus.limits`), ADR 0030 (release health, the repeated-looks gate), ADR 0034 (flood caps), ADR 0035 (grouping is
versioned) · Migration 0030 · Code: `crates/domain/src/priority.rs` (the rule), `crates/storage-postgres/src/priority.rs`
(facts, queue, store), `crates/server/src/priority.rs` (job body, gate, alert), `crates/worker/src/process.rs`
(`assess_priorities`, `group`, `note_run`), `crates/storage-postgres/src/query.rs` (`list_issues`),
`crates/server/src/query.rs` (`list_issues`, `priorities`, alert rules), `crates/storage-postgres/src/alerts.rs`
(`min_priority`, trigger `priority`), `crates/mcp/src/lib.rs` (`search_issues`), `apps/dashboard/src/pages/IssuesPage.tsx`,
`apps/dashboard/src/components/NextSteps.tsx`, `apps/dashboard/src/pages/AlertRulesPage.tsx` · Tests:
`crates/domain/src/priority.rs` (unit), `crates/domain/tests/priority_scenarios.rs` (recorded scenarios),
`crates/server/src/priority.rs` (unit), `crates/e2e/tests/priority.rs` (real ingest + worker + API + MCP + alerts),
`crates/e2e/tests/security_isolation.rs` (route, table), `apps/dashboard/src/test/priority.test.tsx`,
`scripts/dashboard-check/shots.mjs` (real browser) · Protocol: `docs/protocol/priority-v1.md` · Evidence:
`docs/evidence/priority-dashboard-2026-11-14/`

## The problem

The issue list was ordered by last activity. Each row showed level, state, occurrences, sessions, first / last seen
and a release; nothing said which of them matters. The facts that decide it existed — who was hit and what share of
the active users, which critical flow broke, whether the app died, what each release did to the issue, whether a fix
held, the trend, how complete the evidence is — but on other pages, after picking an issue or a user.

## Decision

Every open issue has a **priority**: `urgent`, `high`, `medium` or `low`, computed **by the worker from stored facts**,
with the reasons as data (`[{code, text, value}]`), the first one deciding, and one sentence (`summary`) that says
why. Resolved and merged issues have none. The rule is a table, versioned like grouping (`priority_rule` on the issue
row names the version that made it; `RULE_VERSION` 1).

### 1. Inputs, and why these

| Input | Used for | From the recorded data |
|---|---|---|
| Distinct **users** affected in 7 days (subjects; sessions when no subject id; occurrences only when neither — a backend) | the size of every rule | full-stack matrix `argus_down`: 80 errors of **one** phone; occurrence counts would make it the top issue. G13 sends one session per user. So people first; occurrences never count as people (`People(n)` conditions). |
| **Share** of the platform's active users (7 days, `sessions`) | `widespread` (≥ 25 % and ≥ 20 people), `many_users` (≥ 1 % and ≥ 5), `crash_widespread` (≥ 1 % and ≥ 5) | G13 "regression": 36 of 210 users (17 %); dashboard-check shop: 22 of 108 (20.4 %) and 16 of 108 (14.8 %) for errors that break nothing tracked (→ high, not urgent). A backend has no sessions: the share is unknown and said (`share_unknown`). |
| Runs of a **flow** that did not finish (failed or abandoned) with the issue's error in them; **critical** flows | `critical_flow_broken` (≥ 5 users → urgent), `critical_flow_hit` (≥ 1 → high), `flow_broken` (≥ 5 → high), `flow_hit` (≥ 1 → medium) | G13 and the shop seed both model "submit an offer" as the critical `offer.submit`. 5 is the floor ADR 0030 §5 gives a flow error-code verdict and §2 a new issue before it makes a release `regressed`. |
| A confirmed **flow regression** (signal issue) | `critical_flow_regressed` (urgent), `flow_regressed` (high), `performance_regressed` (medium) | G13 "regression" opens the `offer.submit` failure-rate signal; it passed the ADR 0030 gate already. |
| **Crash / fatal / ANR** | `crash` (high from the first user), `crash_after_release` / `crash_after_fix` (≥ 3 people → urgent), `crash_widespread` | G6 matrix: every crash cell is one device; a crash ends the user's session, so one is already worth a look today, with `little_data` said. |
| **New in the newest release** (verdict `introduced` / `escalated` in the newest release of its scope) | `new_in_release` (≥ 5 affected → high), `new_in_release_few` (medium) | The bulk seed: 300 single-session issues are `introduced` in the newest of 40 releases; at one session they are medium, not 300 "high". |
| **Regressed** after a fix (state `regressed`, the fix attempt's PR number, the fixed release) | `regressed_after_fix` (high), `crash_after_fix` | G13 "regression": PRICE_STALE was resolved in app@1.1.0 and came back. |
| **Trend** (last 24 h against the days before) | lifts an error or crash **one** level, only once confirmed | ADR 0030's simulation: 2.4 % of unchanged keys open a false escalation under repeated looks without the gate. The trend uses that gate (§3). |
| **Expected / handled** (level warning / info / debug) | caps at medium (`expected`) | G13 `capture: false` failures and the full-stack `trpc_validation` / `trpc_auth` / `trpc_business` warnings: the app said these are expected. |
| **Quiet** (no occurrence for 3 / 7 days) | caps at medium / low | Grow only with time, reset by the next occurrence: cannot flap. Not for signal, monitor and dependency issues (open = ongoing). |
| **Evidence limit** (`argus.limits`, ADR 0029), **lost telemetry** (release scope `unreliable_coverage`, ADR 0030), **flood caps** (gap `flood_cap_held`, ADR 0034), provisional grouping | reasons only — never a lower level | G12 calibration; the shop seed's quota drops (`server_quota_drops_in_window`) mark every shop issue. |
| Monitors, dependency alerts | `monitor_failing`, `dependency_failing` (high) | full-stack `job_monitor_missed`. |

Not used: triage hypotheses, suspect commits and fix attempts do not change the level (they say what to do, not how
much it matters); they are stored with the priority for the filters and the "What to do next" block.

### 2. The rule (v1)

The first rule whose conditions all hold decides (`argus_domain::priority::RULES`, highest level first); then a
confirmed rise lifts one level; then the caps; never a sum of points.

| Level | Rule | Conditions |
|---|---|---|
| urgent | `critical_flow_broken` | unexpected, a critical flow's runs did not finish for ≥ 5 users |
| urgent | `critical_flow_regressed` | a confirmed regression of a critical flow |
| urgent | `crash_after_release` | crash, new in the newest release, ≥ 3 people |
| urgent | `crash_after_fix` | crash, came back after a fix, ≥ 3 people |
| urgent | `crash_widespread` | crash, ≥ 1 % of active users and ≥ 5 |
| urgent | `widespread` | unexpected, ≥ 25 % of active users and ≥ 20 people |
| high | `critical_flow_hit` | unexpected, a critical flow did not finish for ≥ 1 user |
| high | `flow_broken` | unexpected, a flow did not finish for ≥ 5 users |
| high | `flow_regressed` | a confirmed regression of a flow |
| high | `crash` | crash |
| high | `regressed_after_fix` | unexpected, came back after a fix |
| high | `new_in_release` | unexpected, new in the newest release, ≥ 5 affected |
| high | `many_users` | unexpected, ≥ 1 % of active users and ≥ 5 |
| high | `many_users_no_share` | unexpected, ≥ 50 people (the share unknown or small) |
| high | `monitor_failing`, `dependency_failing` | an open monitor / dependency incident |
| medium | `flow_hit` | unexpected, a flow did not finish for ≥ 1 user |
| medium | `new_in_release_few` | unexpected, new in the newest release |
| medium | `recurring` | unexpected, ≥ 2 affected (any basis) |
| medium | `performance_regressed` | a confirmed duration regression |
| medium | `expected_widespread` | ≥ 10 people (expected conditions included) |
| low | `default` | everything else |

Caps: `expected` → at most medium; `quiet_3_days` → at most medium; `quiet_7_days` → low. Lift: a confirmed rise →
one level up (expected conditions excluded).

### 3. Stable, and honest about uncertainty

* **Keep thresholds.** A rule at or below the issue's previous level is checked with every number at 60 %
  (`KEEP_FACTOR`, rounded up, at least 1): reached at 5 users, kept down to 3. 4 → 5 → 4 → 5 users stays urgent from the
  first 5 on (`levels_are_kept_until_the_facts_fall_clearly_below_them`); a kept level says so (`held`).
* **The trend goes through ADR 0030's gate, not a new one.** Material rise: ≥ 5 affected units in the last 24 hours
  and ≥ 2× the daily rate of the days before (per the platform's active sessions when the issue counts sessions, else
  per hour). A p-value below 1e-6 (the split test of ADR 0007) confirms at once; otherwise the issue becomes a
  `verdict_candidates` row (kind `priority_growth`, no release scope) and the first assessment 24 hours later — whose
  last-24-hours window lies wholly after the candidate look — decides once with `confirms_escalation` (≥ 3 affected,
  ≥ 1.5×, α 0.05) against the baseline recorded at the candidate look; a rejection keeps it quiet for 24 hours. A
  confirmed rise stays "growing" while the last 24 hours keep the recovery bar (1.5×). `growth_unconfirmed` says
  "may be growing" without ranking up (`growth_counts_only_after_later_data_confirms_it`).
* **Uncertainty never lowers a level.** `impact_may_be_larger` ("Impact may be larger than shown: …") when telemetry
  was lost under the evidence (gaps of the `telemetry_loss` dimension, a flood cap's hour, a release scope whose
  verdicts were withheld for lost telemetry). The evidence limit itself is stated as `evidence_limit` when low or
  medium ("where in the code this fails is not known…; the level above does not depend on it"): a missing source map
  does not hide users, so it is not called a larger impact. `share_unknown`, `provisional` and `little_data` (first
  seen < 1 day, one user) are said too.

### 4. Where it is computed (cheap reads)

Priority is written where its facts change, never on a read:

* An occurrence marks its issue `priority_dirty` (the row the occurrence already locks) and queues one
  `assess_priorities` job per project, debounced like a release evaluation (`priority_assessments.queued_at`, cleared
  when the job starts; 10 s by default). A new or returning issue is assessed in the event's own transaction first
  (cheap facts only), so a `new_issue` rule with `min_priority` hears the right level.
* A release evaluation that changed verdicts, a signal opened or recovered, a state change, a triage result and a fix
  attempt mark their issues (`priority_marked_at`, so an assessment that read older facts leaves them dirty); a flow
  run of an operation an issue's error was in queues the job without touching issue rows (that path holds run and
  session rows); the job then takes the issues of runs that finished since its last run.
* The worker's housekeeping (every 15 s) queues projects with dirty issues no event queued, and once an hour every open
  issue is assessed again (fading, the 7-day window, the newest release change with time alone).
* A run reads the facts of ≤ 1 000 issues in a few set-based queries, writes the results in transactions of 50, and
  reads the expensive facts (the evidence limit and suspect commits, through the same functions the issue page uses)
  for at most 100 due + 200 changed issues, most important first.

The list reads `issues.priority*`: an index (`issues_priority`) serves the priority order; filters read the stored
facts. Measured on the 12 000-issue bulk project (debug build): first page 2.1 → 3.9 ms p50, 40th page 2.0 → 3.7 ms,
`order=last_seen` 3.8 ms, the plan an index scan (0.12 ms for 26 rows); the extra time is the larger answer (a page is
47.7 KB instead of 19.0 KB, the reasons). All 12 000 had a priority 38.9 s after their events, in 22 logged runs of at
most 3.8 s (`docs/evidence/priority-dashboard-2026-11-14/`).

### 5. Surfaces

* **API.** Every issue (list and detail) carries `priority: {level, summary, reasons, since, assessed_at, rule_version,
  pending, facts: {kind, users, basis, breaks_flow, breaks_critical_flow, new_in_release, regressed, has_suspect,
  suspect_owner, evidence_limit, has_triage, fix_attempts, growth, uncertain}}`. `GET …/issues`: `order=priority`
  (default) or `last_seen`; filters `priority` (comma list), `new_in_release`, `regressed`, `breaks_flow`, `platform`,
  `has_suspect`, `has_triage`, `no_fix_attempt`; the cursor names its order. `GET …/priorities?since=`: counts per
  level, urgent and regressed since, the assessment's state, the rule table. There is no assignee in Argus: "unassigned"
  is `no_fix_attempt`.
* **MCP.** `search_issues` takes the same filters and `order`; its description tells an agent to ask
  `priority=urgent,high` for "which problems should I fix first"; `get_issue` returns the same block
  (`the_issue_list_starts_with_what_matters_most_and_says_why` compares MCP and API).
* **Dashboard.** The issue list is the start page: priority order, a badge and the sentence per row, the "impact may
  be larger" line, filters as chips; a Today header (new urgent issues since the viewer's last visit — kept in the
  browser — counts per level, regressions, releases whose health is regressed / incident / telemetry loss, processing
  alarms for admins); a fresh project says "No priorities yet" calmly. The investigation screen shows the priority with
  its reasons and **What to do next**, in order: read the cause and the evidence limit; the suspect change and owner;
  download the handoff; triage (the stored result with its confidence and evidence limit, or what is missing: no
  provider, triage off); record the fix attempt; what Argus checks after the fix ships.
* **Alerts.** A rule may set `min_priority`; trigger `priority` announces an issue's rise to urgent **once**
  (`priority_alerted_at`, cleared when the issue is resolved), through `fan_out_with`, so the project's flood alert cap
  applies (ADR 0034). The rise of a trend went through the gate above; a count crossing is a fact, not a test, and the
  keep thresholds plus "once" stop it from repeating. The sweep that first assesses an existing installation does not
  announce issues first seen more than a day before (not news). Payloads carry `priority` (level, from, summary, rule,
  reasons) and the issue summary's `priority`.

### 6. Recorded scenarios

`crates/domain/tests/priority_scenarios.rs` reads `scripts/release-scenarios/scenarios.json` and ranks the G13
situations, the G6 crash matrix and the full-stack matrix classes; the dashboard-check shop seed is ranked by the real
server (evidence README).

| Source | Case | Level | Rule — sentence |
|---|---|---|---|
| G13 | healthy, low_traffic, ingest_loss, sdk_loss | — | no open error issue: the failures are expected (`capture: false`), the fixed issue verified or awaiting traffic |
| G13 | regression: PRICE_STALE in 36 failed runs of 210 users | urgent | critical_flow_broken — 36 users could not finish offer.submit (a critical flow) since release app@1.1.0. |
| G13 | regression: the offer.submit failure-rate signal | urgent | critical_flow_regressed — offer.submit (a critical flow) fails or is abandoned more often than before … |
| G13 | outage: UPSTREAM_UNAVAILABLE in 117 failed runs of 390 users | urgent | critical_flow_broken — 117 users could not finish offer.submit (a critical flow) in the last 7 days; reason "Not specific to release app@1.1.0 … (an outage, not a code change)" |
| G6 | native / prejs / signal / oom crash | high | crash — Crash on Android for 1 user in the last 7 days. (+ little data) |
| G6 | anr | high | crash — Freeze (ANR) on Android for 1 user in the last 7 days. |
| G6 | js_fatal | high | crash — Crash on iOS for 1 user in the last 7 days. |
| G6 | handled / rejection / render error | low | default — 1 user affected in the last 7 days. |
| full-stack | net_* (TRPCClientError on the phone) | low | default — 1 user affected in the last 7 days. |
| full-stack | trpc_validation / auth / business (backend warnings) | low | default (+ expected) — 1 occurrence … (no user or session ids are reported). |
| full-stack | dep_pg_* / dep_http (one backend error) | low | default — 1 occurrence … |
| full-stack | argus_down: 80 phone errors of one user | low | default — 1 user affected in the last 7 days. |
| full-stack | argus_down: 80 backend errors, no sessions | medium | recurring — 80 occurrences in the last 7 days (no user or session ids are reported). |
| full-stack | job_monitor_missed | high | monitor_failing — A scheduled job missed or failed its check-in. |
| dashboard-check shop | 8 issues | 2 urgent, 3 high, 1 medium, 1 low, 1 resolved | `docs/evidence/priority-dashboard-2026-11-14/README.md` |

## Known limits

* Thresholds are judgement anchored on the recorded data above, not learned; they are one table and a version away from
  change (owner decisions below).
* A run's facts are read before its writes: an occurrence in between is caught by `occurrence_count` and leaves the
  issue dirty; a non-occurrence change whose transaction started before the read and committed after it can wait for
  the hourly sweep.
* The flow facts of a backend error need the operation id (`withOperation`); errors without it never "break a flow".
* Shares use the platform's sessions of 7 days; a backend has none (share unknown, said).
* The trend's exposure is the platform's sessions only when both windows have sessions, else hours; time of day is not
  modelled (the 24-hour windows cover whole days).
* Errors held by a flood cap have no issue and so no priority; the Today header shows the `flood` alarm to admins, the
  Data intake page lists them.
* The list answer grew (reasons per row); the dashboard shows the sentence and the evidence line only.

## Owner decisions

1. The four levels and their meaning (urgent: people cannot do what the app is for, or it dies for many; high: look
   today; medium: this week; low: rare, fading or expected).
2. The thresholds: 5 users for a broken critical flow, a crash high from the first user, 25 % / 20 people for
   `widespread`, 1 % / 5 for `many_users`, 50 people without a share, 5 affected for new-in-release.
3. Whether a confirmed performance regression of a critical flow should be more than medium.
4. Whether the urgent alert should also fire on a rise to high (today: urgent only; a rule's `min_priority` filters
   the other triggers).

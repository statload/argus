# ADR 0041 — Noise and budget controls: turn noise and cost down without losing anything silently

Status: accepted · 2026-11-15 · Asked by the owner: reduce cost and alert fatigue (feature D "Noise and budget
management") · Builds on ADR 0008 / 0036 (triage), ADR 0019 (ingest accounting), ADR 0029 (`argus.limits`, settings
history), ADR 0034 (flood caps), ADR 0035 (grouping v2: predecessor / successor issues), ADR 0037 (priority,
`min_priority`), ADR 0038 (canaries) · Migration 0034 · Code: `crates/domain/src/noise.rs` (bodies, rules, SDK drop
classes), `crates/storage-postgres/src/noise.rs` (mutes, sampling, held alerts and digests, budget usage, history),
`crates/storage-postgres/src/alerts.rs` (`fan_out_inner`: mute filter, hold), `crates/server/src/noise.rs` (routes),
`crates/server/src/quota.rs` (event budget), `crates/server/src/ingest.rs`, `crates/server/src/diagnose/mod.rs`,
`crates/server/src/coverage/{model,load}.rs` (`server_issue_sampled`), `crates/worker/src/process.rs` (`group`,
`noise_sweep`), `crates/worker/src/alert.rs` (digest message), `crates/server/src/triage/{mod,api,anthropic}.rs`,
`crates/storage-postgres/src/triage.rs`, `crates/server/src/noise_view/` and `crates/storage-postgres/src/noise_view.rs` (the view) · Tests: `crates/e2e/tests/noise_controls.rs` (8 tests), `crates/e2e/tests/noise_view.rs` (3 tests), unit tests in
`crates/domain/src/noise.rs`, `crates/server/src/quota.rs`, `crates/server/src/triage/{mod,anthropic}.rs`,
`crates/e2e/tests/security_isolation.rs` (routes, tables), `crates/e2e/tests/security_scrub.rs` (mute reason) ·
Protocol: `docs/protocol/noise-controls-v1.md`, `docs/protocol/noise-view-v1.md`

## The problem

Argus already sheds load at the edges — SDK sampling, ingest quotas and sample rates with history (G12), flood caps,
`min_priority` on alert rules, a triage budget. What the owner could not do: say "this issue is known, stop telling me"
for a while; keep one noisy issue from filling the database while still knowing how many people it hits; get one
message per hour instead of forty, or none at night; cap what a project stores per day or month; trust that triage is
not paid twice for the same problem. And every one of these must leave a trace: nothing is lost without a count, and
every change can be undone with one call.

## Decision

### 1. Mute / snooze an issue

`PUT …/issues/{issue}/mute` with at least one end: a date, "until it comes back" (`until_regression`), or "until N
more people are affected". The first condition met ends it. A mute without an end is not offered: a forgotten mute
would hide a real problem forever.

A muted issue **only stops alerting**. The alert path (`fan_out_inner`, every issue trigger) leaves it out before the
flood caps are asked, so a muted issue does not use up the alert cap either. It still stores every event, counts for
release health (`release_issues`), regression verdicts, priority inputs and people affected — the test
`a_muted_issue_stores_and_counts_everything_and_alerts_nobody_until_its_condition_is_met` checks each.

The worker ends a mute on the occurrence that meets its condition, **before** that occurrence's alert is decided, so
the regression that lifts an `until_regression` mute is announced. A date passes without events too: the job
`noise_sweep` runs at the earliest mute date and held digest, lifts what is due and re-queues itself. A date already
passed stops holding alerts even before the sweep runs (`NOT_MUTED` compares with `now()`). Each automatic end is a
history row (`cause: automatic`, `actor: system`, the reason in `note`).

The mute reason is free text a person typed and may name a customer: it is scrubbed like event text, stripped of
control characters and cut to 200 characters before it is stored (`security_scrub.rs` puts the corpus in one).

Lists: `GET …/issues?muted=include|exclude|only`, default `include` — the dashboard decides what its default list
shows; the API never hides an issue on its own.

### 2. Per-issue sampling after the first N per hour

`PUT …/issues/{issue}/sampling { keep_per_hour }`. Per issue and UTC hour of receipt, the first N error events are kept
whole. Every further one **keeps its occurrence row** (time, release, environment, session, subject) and loses its full
copy (`error_events`: payload, symbolicated frames), its causal examination and its flag analysis.

Why the occurrence and not only a count in an hourly bucket: every number Argus shows about an issue — occurrences,
people, sessions, release health, regressions, priority — is computed from the occurrence rows. Keeping them makes all
of them exact without a second code path per number; the per-hour bucket (`issue_sampled_hours`: kept, sampled) and
`people_sampled` are the evidence. The cost saving is the full event copy (the largest row) and the downstream work.
The event's timeline row stays (it is part of a session's history and of its crash rollup); the SDK already chose to
send it.

Never sampled: the event that opens the issue, regresses it, moves it to another issue or continues a v1 issue under
v2, a fatal crash, a canary (canaries never reach grouping). The decision takes the hour row's lock, so parallel worker
slots never keep more than N.

The limit of any inference says so: gap `server_issue_sampled` (telemetry loss, caps at `high`, listed in
`evidence_gone`) with the number of sampled occurrences — the same `argus.limits` block on every surface (ADR 0029).

### 3. Alert digest and quiet hours per rule

`PUT …/alert-rules/{rule}/delivery { digest_minutes, quiet_hours }`. A delivery the rule would send is still created
(dedup key, cooldown and flood caps unchanged), but with `state: held` and `held_until`:

* digest: the end of the current window, `floor(now / window) + 1`, aligned to the epoch so every server agrees;
* quiet hours: the end of the local quiet window in the rule's time zone, computed in the database
  (`argus_quiet_until`, PostgreSQL's time zone rules, wraps midnight; tested across midnight and a DST night);
* both: the later end. `urgent_bypass: true` lets an issue of priority `urgent` (ADR 0037) through quiet hours; a
  digest window still applies — the owner asked for a quiet night, not for a different digest.

`noise_sweep` turns every rule's held deliveries with the same end into **one** `digest` delivery (dedup key
`rule:digest:<end>`, so a second sweep cannot send twice), with the count per trigger and the first 20 issues, and marks
them `digested`. Test, flood, recovery and `monitoring_unproven` messages are never held: they are rare and their
point is to arrive now. A rule switched back to "send at once" still sends what it held, at the window's end.

### 4. A project event budget

`PUT …/settings/event-budget { period: day | month, max_events }`, stored as `event_budget` in the ingest settings so
`ingest_settings_history` (ADR 0029) keeps every version. Stored events count; canaries never do.

What happens as it fills follows the SDK's own drop classes (`packages/sdk-core/src/adapters.ts` `PRIORITY`,
`fit.ts` `priorityOf`, wire-v1 §9): **low** (network, navigation, lifecycle, plain health, any `debug` event) is dropped
from 80 %; **normal** (domain, span) from 100 %; **error** and **crash** are never dropped. Sessions are kept too,
although the SDK classes them normal: release health counts sessions, and a budget that removed them would turn a
cost limit into a wrong crash-free rate. SDK health reports and monitor check-ins stay exempt as they are from the
quota (dropping them raises false alarms).

A dropped event is answered `rejected` / `quota_exceeded` with a detail that names the budget — no new wire reason, so
no SDK change — and counted with reason **`budget`** in `ingest_drops`, shown by `stats/ingest-drops` and the diagnosis
(`ingest_drops` check names the budget and the fix).

Enforcement is the quota's: per server process, the stored usage re-read with the settings every 30 s, this
process's counts written every flush (10 s). With N processes the budget can be passed by what the others admitted in
the last flush interval; it is never under-counted on one process. A refund (failed transaction, concurrent duplicate)
gives units back; one written already is not taken back from the stored count (a budget errs on the safe side).

### 5. Triage budget hygiene and the price check

**One automatic run per fingerprint group, ever.** A group is an issue and the grouping-v2 issues split from it:
`COALESCE(predecessor_id, id)`. The run row carries `automatic_group`, and the unique index
`triage_runs_automatic_once` makes a second automatic run of a group impossible — also for two worker slots racing on
an issue and its successor. `triggers` keeps accepting `regression` (old settings stay readable and mean what they
said for groups never triaged, e.g. issues older than the setting): a regression of a group that had its run costs
nothing. Manual runs are not limited (one live run per issue, as before) and are labelled `run_kind: manual`;
`data.automatic_run` names the group's run. Runs from before the migration: the first automatic run of each group
holds the place, later ones stay readable.

**The model must have a price.** `PUT …/settings/triage` refuses a model id without a price, whether triage is on or
off — an unknown id can never be switched on later and charged at a guess. The built-in table now knows every current
model the API offers for this use: `claude-opus-5-5`, `claude-opus-5`, `claude-sonnet-5-5`, `claude-sonnet-5`,
`claude-haiku-5-5`, `claude-fable-5-2`, `claude-fable-5-1`, `claude-fable-5`; an operator adds others with
`ARGUS_TRIAGE_PRICES`. The owner's configuration (`claude-opus-5-5`, 15000 cents a month) is accepted and enforced: a
call whose worst case does not fit in what is left is not made (`the_model_must_have_a_price_and_opus_5_5_with_a_150_usd_cap_is_enforced`).

**Price check of 2026-11-14** (platform.claude.com/docs/en/about-claude/pricing, fetched by the coordinator; excerpt
kept with the work). Base input, 5-minute cache write, cache read and output matched for all four models already in
the table. Gaps found and what was done, for how Argus calls the API (no caching, no `inference_geo`, no
`speed`):

| Gap | Applies? | Fix |
|---|---|---|
| 1-hour cache writes cost 2 × base input, the table had one cache-write rate | not requested, but a response could report them | `cache_write_1h` per model; `usage.cache_creation.ephemeral_1h_input_tokens` priced at it |
| US-only inference (`inference_geo`) 1.1 × every rate | Argus never sends it, but a workspace can default to it | `usage.inference_geo == "us"` priced 1.1 ×; every reservation assumes 1.1 × |
| fast mode premium prices | never requested | fast prices for Opus 5.5 (8 / 40), Opus 5 (10 / 50), Fable 5.2 (16 / 80); a fast answer of any other model is charged 2 × |
| models the setting could accept but the table lacked | yes | the setting refuses them; the table adds Opus 5 and Fable 5 / 5.1 / 5.2 |

`PRICES_AS_OF` names the 2026-11-14 check. **The "suspiciously low" Claude Haiku 5.5 price** is correct: the list
price is 0.10 USD in / 0.50 USD out per million tokens up to 100,000 prompt tokens (0.50 / 2.50 above). No evaluation
recorded in the repository ran on Haiku 5.5 (`G14-EVAL` ran the stub only, `G14-REAL-CALL` was refused before any
token); the stub provider reports estimated usage (a quarter of the request's byte bound in, a token per four bytes
out), so a stub run priced at Haiku rates costs fractions of a cent — e.g. three rounds of 40,000 tokens in and 1,000
out cost 0.0135 USD. Low, but what the provider charges.

### 6. History and undo

Every write answers `previous` (the body that restores it, or `null`) and `undo` (`{method, path, body}`), and is a row
of `noise_settings_history` (control, target, actor, cause, previous, value, note) plus the audit log. The budget also
lands in `ingest_settings_history`; triage settings changes are recorded under control `triage`. The "Noise and
budget" view's one-click suggestions apply a body and keep the `undo` the answer returns.

## The Noise and budget view

`GET …/noise?days=7|30` (protocol `docs/protocol/noise-view-v1.md`; code `crates/server/src/noise_view/{mod,suggest}.rs`,
`crates/storage-postgres/src/noise_view.rs`; tests `crates/e2e/tests/noise_view.rs`, unit tests in `suggest.rs` and
`mod.rs`; MCP `get_noise_budget`). One answer that says, for one project: what it stored, what was dropped or sampled
and where, what storage, triage and alerts cost, which issues and rules make the noise, and what to change.

**What it reads, and its bounds.** Nothing new is stored for the view; every number comes from a table that already
exists, and every query is bounded by the window, a retention or a row limit (the bounds are in `coverage`):

| Section | Source | Bound |
|---|---|---|
| events per day / kind / app / release, against the ingest limits and the budget | `events` (receive time), `event_budget_usage` | window ∩ timeline retention (14 d); 20 releases named, the rest summed |
| dropped by the SDK | newest `sdk.health` of each runtime, `attributes.dropped` summed per reason (the counters are cumulative per runtime) | window ∩ 14 d |
| refused or limited at ingest; dropped by the budget | `ingest_drops` (reasons `quota_exceeded`, `sampled`, `budget`), `ingest_rejections` | window ∩ 14 d |
| held by the flood caps | `flood_windows`, `error_events.flood_window` | window (30 d retention) |
| counted without details (server sampling) | `issue_sampled_hours` | window; 10 issues listed |
| storage | `blobs` against the artifact quota; `error_events` count; retention days | now |
| triage | `triage_budget`, reservations, `triage_runs` | this month; runs in the window |
| alerts | `alert_deliveries` (not test, not digest), `audit_log` `issue.state`, `fix_attempts` | window; at most 20 000 deliveries (`truncated` otherwise) |
| noisiest issues | `issue_occurrences` (sampled ones included) | window; 10 issues |

Database size is not shown per project: the database is shared by every project of the installation; `argus capacity`
(ADR 0027) reports it per server. Canary issues and events (ADR 0038) are left out of every number: `issues.canary`,
`canary_arrivals`, `error_events.canary_id`.

**Acted on.** An alert that names an issue is *acted on* when, within **24 hours** after it was created, a person set
the issue acknowledged or resolved (the audit row `issue.state` the route writes) or a fix attempt was reported for it
(ADR 0010). It is *ignored* when that window passed without either, and *pending* until then — a fresh alert is never
called ignored. A mute is not counted as acting: it says the alert was noise. Flood, monitoring and digest messages name
no issue and are not judged. 24 hours because an owner who reads an alert in the morning should not be counted as
ignoring last night's; a later fix still counts as a fix, just not as a reaction to that alert.

**Suggestions and their thresholds** (constants in `suggest.rs`; each text is one plain sentence with the numbers):

| Kind | Threshold | Action (one call) | Undo |
|---|---|---|---|
| `sample_noisy_issue` | ≥ 20 % of the project's error events, ≥ 100 events, ≤ 3 people; not muted, sampled or resolved | `PUT issues/{id}/sampling {keep_per_hour: 10}` | `DELETE` |
| `mute_ignored_issue` | ≥ 3 ignored alerts of the issue, none acted on; not muted | `PUT issues/{id}/mute {until: +14 d, until_regression, until_more_people: 5, reason}` | `DELETE` |
| `lower_issue_sampling` | sampled, `keep_per_hour` > 1, ≥ 1 000 sampled and ≥ 10 × kept | `PUT …/sampling {keep_per_hour: max(1, keep / 10)}` | `PUT` current |
| `raise_rule_min_priority` | `new_issue` / `regression` rule, ≥ 10 judged alerts, none acted on | `PATCH alert-rules/{id} {min_priority: next level}` | `PATCH` current |
| `digest_busy_rule` | no digest; ≥ 20 messages sent at once, ≥ 4 a day | `PUT …/delivery {digest_minutes: 60, quiet_hours: current}` | `PUT` current |
| `raise_event_budget` | ≥ 80 % used, or on pace for ≥ 100 % (after 10 % of the period) | `PUT settings/event-budget {max_events: pace × 1.25}` | `PUT` current |
| `raise_error_quota` | the error limit dropped errors since it got its current value | `PUT settings/ingest {…, max_errors_per_minute: 2 ×}` | `PUT` current |
| `raise_artifact_quota` | artifacts ≥ 80 % of their quota (the quota's own warning) | `PUT settings/ingest {…, artifact_storage.quota_bytes: 2 ×}` | `PUT` current |
| `raise_triage_budget` | triage on, ≥ 80 % of the month's cap, or on pace to pass it (after 10 % of the month) | `PUT settings/triage {…, monthly_budget_usd_cents: pace × 1.25, up to 10 USD}` | `PUT` current |

Why these: 20 % of all errors from at most three people is one device or one test account in a loop, not a widespread
problem — sampling keeps its counts and people exact (§2), so nothing is hidden. Ten alerts with not one reaction is
the alert fatigue the owner described; a stricter minimum priority still lets the urgent ones through, and the sentence
says how many of the ignored alerts would still have been sent with today's priorities. Four messages a day and twenty
in the span is where one hourly digest replaces many interruptions without delaying any by more than an hour. 80 % is
the point where the event budget starts shedding (§4) and where the artifact quota already warns (ADR 0034 §3); a pace
check over at least 10 % of the period catches a limit that will be passed before it is.

**One call, no server-side apply.** Every action is one call to an existing route, with that route's own
authorization (admin key or project admin), validation, history and audit — a second write path for the same settings
would have to repeat all of it and could apply a suggestion computed from stale numbers. The controls answer their own
`undo` (§6); the alert rule `PATCH` and `PUT …/settings/ingest` answer none, so the suggestion carries the call that puts
today's value back. Three suggestions rewrite the whole ingest settings (the error limit, the budget, the artifact
quota): two bodies taken from the same snapshot would undo each other, so at most one of them is offered at a time
(lost errors first, then the budget, then artifacts); the next view offers the next from the new settings.

**Not shown again unchanged — without a new table.** An issue or rule suggestion counts its evidence only from the
target's last change: a mute or sampling change of the issue (`noise_settings_history`), a delivery change or any edit
of the rule (`noise_settings_history`, audit `alert_rule.update`). Applying a suggestion is such a change, so is its
undo: the suggestion comes back only when the new evidence alone meets the threshold. The error limit counts from the
moment it got its current value (`ingest_settings_history`; drops are counted per minute, so when the value before also
limited errors the minute of the change is left out). Dismissing (`POST …/noise/suggestions/{id}/dismiss`, admin) is
recorded in the audit log (`noise.suggestion.dismiss`, with the evidence) and is a decision of the same kind; a
dismissed budget suggestion stays away until the next period (triage: month), the artifact one until the share grew 5
points. `DELETE` on the same path restores it. The audit log already exists, is tenant-isolated and keeps who and when,
so no migration was needed; dismissals are read back 90 days.

**MCP.** `get_noise_budget { project?, days? }` returns the same answer. It is read-only like every tool: a model can
read the suggestions and their numbers but never applies or dismisses one.

## Known limits

* Sampling decides after symbolication and grouping (the fingerprint needs the frames): it saves storage and
  downstream work, not the symbolication of the sampled events.
* Flag analysis and the causal graph see only the kept events of a sampled issue.
* The budget is enforced per server process (§4); with several processes it may be passed by one flush interval.
* `urgent_bypass` is checked against the issue's stored priority when the alert is created; the e2e suite covers the
  quiet window and the digest, not a real urgent issue during quiet hours (the SQL is one `CASE`).
* Recovery messages of a muted monitor / dependency issue are still sent (they end an incident that was announced).
* The view: `raise_rule_min_priority` says how many alerts would still have been sent using the issues' priorities
  now, not at the time of each alert; acted on is read from the audit log and fix attempts; a project with more than
  20 000 alerts in the window is answered `truncated`; SDK drop counters count since each runtime started.

## Owner decisions

* Sessions are kept by the budget although the SDK classes them `normal` (§4).
* A mute always has an end; "forever" is not offered (§1).
* `triggers: ["regression"]` now starts a run only for a group never triaged (§5).
* The view: an alert counts as acted on within 24 hours, and a mute does not count as acting on it.
* The view's thresholds (20 % / 100 events / 3 people, 3 and 10 ignored alerts, 4 messages a day, 80 %) are starting
  points; they are constants in `suggest.rs`, not settings.

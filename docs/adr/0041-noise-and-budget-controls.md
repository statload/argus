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
`crates/storage-postgres/src/triage.rs` · Tests: `crates/e2e/tests/noise_controls.rs` (8 tests), unit tests in
`crates/domain/src/noise.rs`, `crates/server/src/quota.rs`, `crates/server/src/triage/{mod,anthropic}.rs`,
`crates/e2e/tests/security_isolation.rs` (routes, tables), `crates/e2e/tests/security_scrub.rs` (mute reason) ·
Protocol: `docs/protocol/noise-controls-v1.md`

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

See below — written with the view.

## Known limits

* Sampling decides after symbolication and grouping (the fingerprint needs the frames): it saves storage and
  downstream work, not the symbolication of the sampled events.
* Flag analysis and the causal graph see only the kept events of a sampled issue.
* The budget is enforced per server process (§4); with several processes it may be passed by one flush interval.
* `urgent_bypass` is checked against the issue's stored priority when the alert is created; the e2e suite covers the
  quiet window and the digest, not a real urgent issue during quiet hours (the SQL is one `CASE`).
* Recovery messages of a muted monitor / dependency issue are still sent (they end an incident that was announced).

## Owner decisions

* Sessions are kept by the budget although the SDK classes them `normal` (§4).
* A mute always has an end; "forever" is not offered (§1).
* `triggers: ["regression"]` now starts a run only for a group never triaged (§5).

# Noise and budget controls v1

The routes that turn noise down without losing anything silently (docs/adr/0041). All under `/api/v1/projects/{p}`, in
the usual envelope (`schema_version, data, evidence_refs, coverage, truncated, next_cursor, warnings`). Reads: a read
key or a dashboard session. Writes: an admin key or a project admin session.

## Common to every write

* `data.previous` — the value before the change, in the shape of the body that restores it; `null` = the control was
  off.
* `data.undo` — `{ "method": "PUT" | "DELETE", "path": "projects/{p}/…", "body": {…} | null }`: one call that
  restores `previous` (the path is below `/api/v1`).
* The change is stored in `noise_settings_history` and in the audit log. Reads return `history`, newest first, at most
  20 rows: `{ "at", "actor", "cause": "user" | "automatic", "previous", "value", "note" }`. An automatic change (a mute
  that ended) has `actor: "system"` and the reason in `note`.

## Issue mute / snooze

| Route | Body | Answer `data` |
|---|---|---|
| `GET /issues/{issue}/mute` | | `{ issue_id, muted, mute: Mute \| null, history }` |
| `PUT /issues/{issue}/mute` | `{ until: RFC 3339 \| null, until_regression: bool, until_more_people: 1..10^7 \| null, reason: string \| null }` | `{ issue_id, mute: Mute, previous, undo }` |
| `DELETE /issues/{issue}/mute` | | `{ issue_id, mute: null, previous, undo }` |

`Mute = { until, until_regression, until_more_people, people_at_mute, reason, muted_by, muted_at, lifts_when }`.

* At least one condition is required; the first one met ends the mute. `until` must be in the future.
* `reason` is scrubbed like event text, stripped of control characters and cut to 200 characters before it is stored.
* A muted issue sends no alert of any issue trigger (`new_issue`, `regression`, `priority`, `monitor`, `dependency`).
  It still stores every event and counts for release health, regression verdicts, priority and people affected.
* The worker ends a mute when its date passes (also without new events), when the issue regresses (before the
  regression's alert is decided, so it is sent), or when `people_at_mute + until_more_people` people are affected.
* `GET /issues?muted=include|exclude|only` (default `include`); every issue row and `GET /issues/{issue}` carry
  `mute` (`null` when not muted) and `sampling`.

## Per-issue sampling

| Route | Body | Answer `data` |
|---|---|---|
| `GET /issues/{issue}/sampling` | | `{ issue_id, sampling: { keep_per_hour, set_by, set_at } \| null, counts: { sampled_events, hours: [{ hour, kept, sampled, people_sampled }] }, history }` |
| `PUT /issues/{issue}/sampling` | `{ keep_per_hour: 1..100000 }` | `{ issue_id, sampling, previous, undo }` |
| `DELETE /issues/{issue}/sampling` | | `{ issue_id, sampling: null, previous, undo }` |

* Per issue and UTC hour of receipt, the first `keep_per_hour` error events are kept whole. Every further one keeps
  its occurrence (time, release, environment, session, subject — `sampled: true` in `GET …/issues/{issue}/events`)
  and loses its full copy (payload, symbolicated frames, causal examination, flag analysis).
* Never sampled: the event that opens the issue, regresses it or moves it, a fatal crash, a canary.
* Occurrence counts, people counts, release health, regressions and priority include the sampled occurrences.
* The issue's coverage names gap `server_issue_sampled` (telemetry loss, evidence gone): `data.limits.evidence_gone`.

## Alert digest / quiet hours

| Route | Body | Answer `data` |
|---|---|---|
| `GET /alert-rules/{rule_id}/delivery` | | `{ rule_id, delivery, held: { count, next_send_at }, history }` |
| `PUT /alert-rules/{rule_id}/delivery` | `{ digest_minutes: 5..1440 \| null, quiet_hours: { start: "HH:MM", end: "HH:MM", timezone: IANA, urgent_bypass: bool } \| null }` | `{ rule_id, delivery, held, previous, undo }` |

* A digest holds the rule's alerts until the end of the window `floor(now / window) + 1` (aligned to the epoch).
* Quiet hours hold alerts raised inside the local window (the rule's time zone; `start > end` wraps midnight) until it
  ends. `urgent_bypass: true` lets an issue of priority `urgent` through quiet hours at once (a digest still applies).
* When both apply, the later end wins. Held deliveries have `state: "held"`; the worker job `noise_sweep` sends one
  delivery with trigger `digest` per rule and window end, and marks the held ones `digested`.
* Digest payload: `{ type: "argus.alert", version: 1, trigger: "digest", rule, project, issue: null,
  digest: { reason: "digest" | "quiet_hours", window_start, window_end, count, by_trigger: { <trigger>: n },
  issues: [issue summary + trigger + held_at, ≤ 20], issues_listed }, text }`.
* Not held: test, flood, recovery and `monitoring_unproven` messages.

## Project event budget

| Route | Body | Answer `data` |
|---|---|---|
| `GET /settings/event-budget` | | `{ budget: { period, max_events } \| null, usage: { period_start, period_end, events, fraction, stage } \| null, classes, dropped_in_period, history }` |
| `PUT /settings/event-budget` | `{ period: "day" \| "month", max_events: 1..10^12 }` or `null` | the same plus `previous`, `undo` |

* Periods are UTC calendar days / months. Stored events count; canary events never do.
* `stage`: `normal` below 80 %; `shedding_low` from 80 % (the SDK's lowest class: network, navigation, lifecycle,
  plain health, any `debug` event, is dropped); `timeline_off` from 100 % (also domain events and spans). Errors,
  crashes, sessions, `sdk.health` reports and monitor check-ins are always kept and still count.
* A dropped event is answered `rejected` with reason `quota_exceeded` and a `detail` naming the budget, and counted
  with reason `budget` in `GET …/stats/ingest-drops` (`by_reason.budget`) and `GET …/diagnose` (`ingest_drops`).
* The budget is the field `event_budget` of the ingest settings (`PUT …/settings/ingest` accepts it too), so
  `ingest_settings_history` keeps every version.

## Triage (existing routes, v1 additions)

* `PUT /settings/triage` refuses a model without a price (`400 unknown_model_price`) whether or not triage is on, and
  answers `previous` and `undo`; `GET` lists `priced_models` and `prices_as_of`.
* `GET /issues/{issue}/triage`: every run carries `run_kind: "automatic" | "manual"`; `data.automatic_run` is the one
  automatic run of the issue's fingerprint group (`{ run_id, issue_id, at, trigger }`) or `null`.

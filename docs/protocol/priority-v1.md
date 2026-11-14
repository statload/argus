# Issue priority, rule version 1

What `priority` on an issue means and how to read it. Decision, inputs and measurements: `docs/adr/0037`. Code:
`crates/domain/src/priority.rs` (the rule), `crates/server/src/priority.rs` (facts → inputs, the trend's gate).
Nothing here is sent by an SDK: priority is derived on the server from what the SDKs already send.

## The block

Every issue of `GET /api/v1/projects/{project}/issues` and `GET …/issues/{issue}` (and the MCP tools `search_issues`
and `get_issue`, which return those answers) carries:

| Field | Meaning |
|---|---|
| `priority.level` | `urgent` · `high` · `medium` · `low`; `null` for a resolved issue, or one the worker has not assessed yet |
| `priority.summary` | one sentence: the deciding reason (and the cap or lift that changed the level, if any) |
| `priority.reasons` | `[{code, text, value}]`, the deciding reason first; `value` holds the numbers behind `text` |
| `priority.since` | when the issue reached this level |
| `priority.assessed_at` | when the worker last assessed it |
| `priority.rule_version` | the rule version that made it (1) |
| `priority.pending` | newer facts wait for the next assessment (seconds, normally) |
| `priority.facts` | what the filters read: `kind` (`error`, `crash`, `anr`, `flow_signal`, `performance_signal`, `monitor`, `dependency`), `users`, `basis` (`subjects`, `sessions`, `occurrences`), `breaks_flow`, `breaks_critical_flow`, `new_in_release` (the release or `null`), `regressed`, `has_suspect`, `suspect_owner`, `evidence_limit`, `has_triage`, `fix_attempts`, `growth` (`not_judged`, `flat`, `candidate`, `confirmed`), `uncertain` |

Levels: **urgent** — people cannot do what the app is for, or it dies for many: look now. **high** — someone should
look today. **medium** — real and recurring: worth a slot this week. **low** — seen rarely, fading, or expected by
the app.

## Reason codes

Deciding rules (the first `reasons` entry): `critical_flow_broken`, `critical_flow_regressed`, `crash_after_release`,
`crash_after_fix`, `crash_widespread`, `widespread`, `critical_flow_hit`, `flow_broken`, `flow_regressed`, `crash`,
`regressed_after_fix`, `new_in_release`, `many_users`, `many_users_no_share`, `monitor_failing`, `dependency_failing`,
`flow_hit`, `new_in_release_few`, `recurring`, `performance_regressed`, `expected_widespread`, `default`. Their
conditions: ADR 0037 §2; `GET …/priorities` returns the table as data (`rules`).

Supporting and uncertainty codes:

| Code | Says |
|---|---|
| `users` | affected users, sessions and occurrences in 7 days, the active users and the share |
| `crash` | the app crashed / froze (when another rule decided) |
| `breaks_flow` | the flow whose runs did not finish (when another rule decided) |
| `release` | the newest release verdict: new, much more frequent, came back, not specific to the release (an outage), first seen unconfirmed |
| `regressed_after_fix` | came back after fix #N / the fix in release R |
| `held` | kept at its level although the numbers dropped a little (keep thresholds) |
| `growing` | a rise confirmed by the gate of ADR 0030; lifted one level |
| `growth_unconfirmed` | may be growing; not ranked up until later data confirms it |
| `expected` | warning / info level: at most medium |
| `quiet` | not seen for 3 days (at most medium) or 7 days (low) |
| `impact_may_be_larger` | telemetry was lost under the evidence (SDK drops, sampling, quota, a flood cap's hour, a release whose verdicts were withheld): counts may be too low. Never lowers the level |
| `evidence_limit` | the evidence limit (`argus.limits`) is low or medium, with its gaps; the level does not depend on it |
| `share_unknown` | no sessions for the platform: no share of active users can be stated |
| `provisional` | grouped from unsymbolicated frames |
| `little_data` | first seen less than a day ago, for one user |

Codes are stable within a rule version; texts may be reworded.

## List order and filters

`GET …/issues`: `order=priority` (default: urgent first, then newest activity; issues without a priority last) or
`order=last_seen`. A cursor belongs to its order. Filters: `priority=urgent,high` (any of the listed levels),
`new_in_release=true`, `regressed=true`, `breaks_flow=true`, `platform=<tag>`, `has_suspect=true`, `has_triage=true`,
`no_fix_attempt=true`, with the existing `state`, `release`, `from`, `to`, `q`, `limit`.

`GET …/priorities?since=<RFC 3339>` (default 24 hours ago, at most 30 days): `counts` per level and `not_assessed`,
`urgent_since` (issues that reached urgent since then), `new_high_since`, `regressed`, `regressed_since`,
`assessment` (`last_assessed_at`, `ran_at`, `swept_at`, `queued_at`, `last_run`), `rules`.

## Alerts

An alert rule may set `min_priority` (`urgent|high|medium|low`): issues below it send nothing through the rule. The
trigger `priority` announces an issue's rise to urgent, once per issue until it is resolved; the payload has
`trigger: "priority"`, `priority: {level, from, summary, rule, reasons, uncertain, rule_version}` and the usual issue
summary, which now also carries `priority` and `priority_summary`. The project's alert flood cap applies.

# Noise and budget view v1

One answer per project that says what it stored, what was dropped or sampled and where, what its storage, triage and
alerts cost, which issues and rules make the noise, and what to change — each suggestion one call to an existing control
route, with the call that reverts it (docs/adr/0041 "The Noise and budget view"; the controls are
docs/protocol/noise-controls-v1.md). Canary test errors (docs/adr/0038) are left out of every number.

## `GET /api/v1/projects/{p}/noise?days=7|30`

Read key or dashboard session. `days` defaults to 7; any other value is `400 invalid_days`. The usual envelope
(`schema_version, data, evidence_refs, coverage, truncated, next_cursor, warnings`); `evidence_refs` names the issues
listed; `truncated` is true when the window held more than 20 000 alerts (only the oldest were read).

```
data = {
  schema: "argus.noise_view", schema_version: 1,
  window: { from, to, days },
  can_apply: bool,                       // the credential may call the actions (admin key / project admin)
  events: {
    total, counted_from,                 // stored events; counted from max(from, now − 14 days): timeline retention
    per_day: [{ day: "YYYY-MM-DD", events, by_kind: { <kind>: n } }],
    by_kind: [{ kind, events }], by_app: [{ platform | null, events }],
    by_release: [{ release | null, events }],   // the 20 largest
    other_releases,                       // events of the releases not listed
    limits: { event_budget: { period, max_events } | null,
              budget_usage: { period_start, period_end, events, fraction, stage } | null,
              max_events_per_minute, max_errors_per_minute, max_per_kind_per_minute, sample_rates } },
  dropped: {
    total,                                // sdk + ingest (limits, sampling, refusals) + budget
    sdk: { total, by_reason: { <reason>: n }, runtimes_reporting },
    ingest: { total, by_reason: { quota_exceeded, sampled }, by_kind: [{ kind, reason, count }],
              rejected: { total, by_reason: [{ class, reason, count }] } },
    flood: { events_held, alerts_held, hours_tripped },              // stored, listed apart
    server_sampling: { sampled_events, kept_events,                  // stored as occurrences, listed apart
                       issues: [{ issue_id, short_id, title, keep_per_hour | null, kept, sampled }] },   // ≤ 10
    budget: { total, by_kind: [{ kind, count }] } },
  storage: {
    events: { stored_in_window, timeline_retention_days: 14, error_retention_days: 30 },
    errors_stored,                        // full error copies the project keeps now
    database: { bytes: null, reason },    // shared by every project: `argus capacity` reports it per installation
    artifacts: { used_bytes, files, quota_bytes, used_share, protect_active_days } },
  triage: { enabled, model, budget: <as GET /settings/triage data.budget>,
            month_elapsed_share,                  // in whole UTC days, today included (stable all day)
            projected_month_micro_usd | null,     // spent ÷ month_elapsed_share, from 10 % of the month on
            runs_in_window: { automatic, manual } },
  alerts: {
    acted_window_hours: 24,
    totals: { alerts, acted_on, ignored, pending },
    rules: [{ rule_id, name, trigger, enabled, min_priority, delivery,
              alerts,                     // raised by the rule (test and digest messages not counted)
              messages,                   // sent at once + digest messages
              held_in_digest,
              per_day: [{ day, alerts }],
              judged, acted_on, ignored, pending, acted_share | null,
              acted_by: { acknowledged, resolved, fix_attempt },
              busiest_hour }] },
  noisiest_issues: [{ issue_id, short_id, title, state, level, platform, events, share, people, alerts,
                      muted, sampling: { keep_per_hour } | null }],   // the 10 with the most error events
  noisiest_rules: [{ rule_id, name, alerts, ignored, acted_share }],  // the 5 with the most alerts, lowest acted share first
  suggestions: [Suggestion],
  dismissed: [{ id, at, actor }],
  history: [{ control, target, at, actor, cause, previous, value, note }]   // newest control changes in the window, ≤ 20
}
```

* **Acted on**: an alert that names an issue counts as acted on when, within 24 hours after it was created, a person set
  the issue `acknowledged` or `resolved` (audit `issue.state`) or a fix attempt was reported for it. An alert younger
  than 24 hours that nobody acted on yet is `pending`, not ignored. Flood, monitoring and digest messages name no issue
  and are not judged.
* **People** are distinct subject ids of the issue's occurrences; occurrences without one are not people.
* **SDK drops** are the newest `sdk.health` report of each runtime in the window; the counters count since that runtime
  started.
* **Error events** of an issue are its occurrences, so events kept only as a count (server sampling) are included.

### Suggestion

```
{ id: "<kind>:<issue or rule id | project>", kind,
  target: { type: "issue" | "rule" | "project", id | null, label },
  text,                                   // one plain sentence with the numbers and what applying does
  evidence: { … }, threshold: { … },      // the numbers and the thresholds they were compared with
  evidence_since,                         // window start, or the target's last change / dismissal
  action: { method, path, body },         // one call to an existing route; path below /api/v1
  undo:   { method, path, body },         // restores today's value
  reversible,                             // one sentence: what undo does
  dismiss: { method: "POST", path: "projects/{p}/noise/suggestions/{id}/dismiss", body: null } }
```

The controls answer their own `undo` too (noise-controls-v1); after applying, prefer that one — it reflects the value
the server actually replaced. The alert rule `PATCH` and `PUT /settings/ingest` answer none: the suggestion's `undo` is
the call.

| kind | target | when | action | undo |
|---|---|---|---|---|
| `sample_noisy_issue` | issue | ≥ 20 % of the project's error events, ≥ 100 events, ≤ 3 people; not muted, not sampled, not resolved | `PUT issues/{id}/sampling { keep_per_hour: 10 }` | `DELETE issues/{id}/sampling` |
| `mute_ignored_issue` | issue | ≥ 3 judged alerts of the issue, none acted on; not muted | `PUT issues/{id}/mute { until: now + 14 d, until_regression: true, until_more_people: 5, reason }` | `DELETE issues/{id}/mute` |
| `lower_issue_sampling` | issue | sampled, `keep_per_hour` > 1, sampled ≥ 1 000 and ≥ 10 × kept | `PUT issues/{id}/sampling { keep_per_hour: max(1, keep / 10) }` | `PUT … { keep_per_hour: current }` |
| `raise_rule_min_priority` | rule | `new_issue` / `regression` rule, ≥ 10 judged alerts, none acted on, minimum priority below `urgent` | `PATCH alert-rules/{id} { min_priority: next level }` (none / low → medium → high → urgent) | `PATCH … { min_priority: current }` |
| `digest_busy_rule` | rule | no digest; ≥ 20 messages sent at once and ≥ 4 a day on average | `PUT alert-rules/{id}/delivery { digest_minutes: 60, quiet_hours: current }` | `PUT … current delivery` |
| `raise_event_budget` | project | budget ≥ 80 % used, or (after 10 % of the period) on pace for ≥ 100 % | `PUT settings/event-budget { period, max_events: pace × 1.25, two significant digits }` | `PUT … current budget` |
| `raise_error_quota` | project | `max_errors_per_minute` dropped errors since it got its current value | `PUT settings/ingest { …current, max_errors_per_minute: 2 × }` | `PUT settings/ingest current` |
| `raise_artifact_quota` | project | artifacts ≥ 80 % of their quota | `PUT settings/ingest { …current, artifact_storage.quota_bytes: 2 × }` | `PUT settings/ingest current` |
| `raise_triage_budget` | project | triage on, ≥ 80 % of the month's cap used, or (after 10 % of the month) on pace to pass it | `PUT settings/triage { …current, monthly_budget_usd_cents: pace × 1.25, rounded up to 10 USD }` | `PUT settings/triage current` |

At most one of `raise_error_quota`, `raise_event_budget`, `raise_artifact_quota` is offered at a time (in that order):
all three write the ingest settings, and two bodies taken from the same snapshot would overwrite each other.

**Not shown again unchanged.** An issue or rule suggestion counts its evidence only from the target's last change
(a mute or sampling change of the issue; a delivery change or any edit of the rule) or its own dismissal, so an applied
suggestion, or one applied and undone, comes back only when new evidence alone meets the threshold. The error limit
counts from the moment it got its current value. A dismissed budget suggestion stays away until the next period (day or
month; the triage budget: month), the artifact one until the share grew 5 points.

## `POST /api/v1/projects/{p}/noise/suggestions/{id}/dismiss` and `DELETE` (its undo)

Admin key or project admin session. `POST` dismisses a suggestion the view makes now (`404` otherwise, also for another
project's id); `DELETE` restores it. Both are kept in the audit log (`noise.suggestion.dismiss` /
`noise.suggestion.restore`, with the evidence at dismissal) and remembered 90 days.

```
data = { id, dismissed: bool, at, undo: { method: "DELETE" | "POST", path, body: null } }
```

There is no server-side "apply" route: each action is one call to an existing control route, which has its own
validation, settings history and audit.

## MCP

`get_noise_budget { project?, days? }` returns the same envelope. Read-only: it never applies or dismisses a suggestion.

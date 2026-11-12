# ADR 0006 — Scheduled-job monitors

Status: accepted · 2026-11-12 · Scope: P2.5 C2 · Wire: `docs/protocol/wire-v1.md` §11
Code: `crates/domain/src/monitor.rs` (pure rules), `crates/storage-postgres/src/monitors.rs`, migration `0005`

## Decision

- **A monitor is one row** per `(project, slug)`: a schedule (`cron` + IANA `timezone`, or `every_seconds`),
  `grace_seconds`, `max_runtime_seconds`, and ONE expectation — `next_expected_at`, the earliest scheduled run not yet
  accounted for. No table of expected runs and no table of check-ins: the history is the `events` table.
- **Check-ins are ordinary events** (`health` / `argus.monitor.checkin`), so SDKs need no new endpoint and inherit
  spool, retries and dedup. `health` because SDKs never sample it out; a sampled-out check-in is a false "missed".
  They are applied by the existing `process_event` job, once per event (`processing_ledger`, processor `monitor`).
- **Upsert by check-in.** A check-in carrying a schedule creates or updates the monitor; the explicit API
  (`GET/POST /projects/{project}/monitors`, `DELETE …/{slug}`) exists to declare a job before its first run, to tune
  and to disable. Last writer wins between the two.
- **Evaluation is a job**, `evaluate_monitors`, one per tenant (partial unique index on `jobs`), which re-queues
  itself every 30 s in the transaction that completes it. Due rows are taken with `FOR UPDATE SKIP LOCKED` and every
  evaluation moves `next_expected_at` past "now", so neither two workers nor a retried job can report a run twice.
  The worker loop re-arms the job if it was dead-lettered.
- **One signal per monitor, through the existing alert path.** The first incident creates an issue owned by the
  monitor (`monitors.issue_id`); further failures of the same incident only raise its `occurrence_count`; recovery
  resolves it; the next incident regresses the same issue. Alerts are ordinary `alert_deliveries`: `new_issue` and
  `regression` rules fire as for any issue, and the new trigger `monitor` fires on every incident. No second
  notification system, and monitors appear in the issue list, the MCP tools and every alert channel for free.
- **Time.** Check-in times are the client's `occurred_at` capped at receive time (a late-delivered check-in still
  counts for the run it belongs to); evaluation uses the server clock. A small early tolerance absorbs clock skew.
  A run that is `in_progress` within its budget is never "missed", and the ticks it overlapped are not demanded
  afterwards.

## Cron library

`croner` `=4.0.3` (MIT) with `chrono-tz` `=0.10.4` (MIT OR Apache-2.0), both exact pins.

| Considered | Why / why not |
|---|---|
| **`croner`** | Standard 5-field cron (optional seconds), works on any `chrono::TimeZone`, and documents its DST rules (a fixed-time job in a spring-forward gap runs at the first valid instant after it; in a fall-back overlap it runs once). Maintained, MIT. Cost: with `chrono-tz` it adds 13 crates to the lock file, most of them build-time derive macros (`derive_builder`, `darling`, `strum`); all MIT / Apache-2.0. Our DST expectations are pinned by tests (`monitor::tests::cron_follows_dst_transitions_of_its_zone`). |
| `cron` | Quartz-style 6/7 fields only; plain `0 3 * * *` does not parse without rewriting the expression. |
| own parser | Cron + DST is exactly the kind of code not to write here (cf. ADR 0003: no home-made retrace). |
| `chrono-tz` for zones | Embeds the IANA database, so results do not depend on the host's zoneinfo; the price is that zone rule changes arrive with a dependency bump. |

Upgrade procedure: bump the pin, run the domain tests (DST cases), `scripts/third-party.py > THIRD_PARTY.md`.

## Known limits

- Detection latency is up to 30 s (evaluation interval) after `schedule + grace`.
- One monitor per `(project, slug)` across environments; the last check-in's `environment` is what alert rules match.
- One run in flight is tracked. Overlapping runs of the same monitor (two workers) are handled by `check_in_id`
  pairing, but only the most recent `in_progress` has a runtime budget.
- The job's cron dialect may differ from `croner` in exotic syntax (BullMQ uses `cron-parser`); an expression the
  server cannot parse rejects the check-in (`invalid_schema`), it is not silently reinterpreted.
- Alert rule cooldown applies: a second incident of the same monitor inside the rule's cooldown window is not
  re-announced on a `monitor` rule (it is on a `regression` rule, the first time).
- Recovery resolves the issue and is announced only to `monitor` rules that opted in (`notify_recovery`, migration
  `0008`): one `alert_deliveries` row with trigger `monitor_recovery` per rule, keyed on the rule's last incident
  delivery — so an incident the rule did not announce (cooldown, rule created later) gets no "recovered" either, and
  a replay cannot send two. A schedule change or a delete also resolves the issue but is not a recovery.
- No dashboard page yet (API and issue list only).
- Re-arming iterates tenants (the table is FORCE-RLS'd): fine for self-hosted tenant counts, to revisit for hosted.

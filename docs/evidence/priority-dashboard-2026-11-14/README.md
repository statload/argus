# Issue priority in the dashboard and the list's cost, 2026-11-14

ADR 0037. VERIFICATION key PRIORITY, STATUS "Öncelik".

* **Real-browser pass**: `scripts/dashboard-check/server.sh` (own Postgres 18 cluster, debug `argus server` + `argus
  worker` serving the built dashboard) + `seed.py` (shop, bulk with 12 000 issues, empty) + `shots.mjs` (headless
  Chromium 1248, 1280 and 390 px): **208 of 208 checks** (`checks.json`), the G15 screens and the priority ones. Kept
  here: the screens this change made or changed — the issue list with priorities and the Today header
  (`issues-priority-*`), its "Urgent and high" quick filter (`issues-urgent-high-*`), a viewer's list (no alarms line,
  `issues-priority-viewer-*`), the empty project (`issues-empty-*`: "No priorities yet"), the investigation screen with
  Priority and What to do next (`issue-next-steps-*`), the alert form with "An issue becomes urgent" and "Only for
  priority at least" (`alerts-priority-*`), the bulk list (`issues-bulk*`) and the keyboard start
  (`keyboard-1-issue-list-focus-1280.jpg`). The other G15 screens were checked by the same run and look as in
  `docs/evidence/g15-dashboard-2026-11-14/`; their screenshots are not kept twice.
* **List latency** (`list-latency-before.json`, `list-latency-after.json`, `scripts/dashboard-check/list-latency.py`):
  the same seed against the binary of `main` 1b6b61e (before) and of this branch (after), 30 timed requests per case
  after 3 warm-ups, on the server's own machine (Apple M2, debug build, Postgres 18 with fsync off).

| Case (bulk, 12 000 issues) | before p50 / p95 ms | after p50 / p95 ms |
|---|---|---|
| first page, default order (before: last seen; after: priority) | 2.1 / 2.2 | 3.9 / 4.5 |
| first page, `order=last_seen` | 1.9 / 2.0 | 3.8 / 4.0 |
| 40th page by cursor (default order) | 2.0 / 2.1 | 3.7 / 3.7 |
| first page, `limit=50` | 2.9 / 3.0 | 7.4 / 7.6 |
| search `q=job 42` | 6.5 / 8.1 | 9.1 / 9.8 |
| `priority=urgent,high,medium` | — | 3.6 / 3.7 |
| `breaks_flow=true` | — | 3.8 / 4.2 |
| `GET …/priorities` | — | 5.5 / 6.1 |

The priority order is an index scan of `issues_priority` (40 buffers, 0.12 ms for 26 rows in `EXPLAIN ANALYZE`); no
query per issue was added. What grew is the answer: a page of 25 bulk issues is 47.7 KB instead of 19.0 KB, the
`priority` block with its reasons. The order costs the same as the old one (`order=last_seen` after ≈ default after).

* **Assessment cost**: after the 12 000 bulk events were processed, every bulk issue had a priority 38.9 s later
  (`waited.priorities_done_after_s`). The worker logged 22 runs that changed something: 19 759 issue assessments
  (re-assessments included), at most 1 097 per run, 18.3 s of run time in total, the longest run 3.8 s, 5 519 evidence
  limit reads (coverage + suspect commits, as the issue page reads them). Bulk ends 11 700 low, 300 medium (new in the
  newest of 40 releases, one session each: below the five affected units `high` needs).
* **Shop ranking** (the seeded marketplace, read back from the API):

| # | Level | Rule | Sentence |
|---|---|---|---|
| 8 | urgent | critical_flow_regressed | offer.submit (a critical flow) fails or is abandoned more often than before in the last 7 days. |
| 5 | urgent | critical_flow_broken | 30 users could not finish offer.submit (a critical flow) since release web@3.1.0. |
| 7 | high | monitor_failing | A scheduled job missed or failed its check-in. |
| 3 | high | many_users | This error hits 16 users (14.8 % of active users) in the last 7 days. |
| 2 | high | many_users | This error hits 22 users (20.4 % of active users) in the last 7 days. |
| 4 | medium | recurring | 30 occurrences in the last 7 days (no user or session ids are reported). |
| 1 | low | default (+ expected) | 18 occurrences in the last 7 days (no user or session ids are reported). |
| 6 | — | resolved | no priority |

Every shop issue but the monitor carries "Impact may be larger than shown: telemetry was lost
(server_quota_drops_in_window)": the seed sets a network quota that drops events, and the evidence limit says so.

Not run: a real screen reader, Firefox / Safari, a production deployment, a release build's latency.

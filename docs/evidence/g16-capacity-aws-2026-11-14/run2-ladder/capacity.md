# Argus capacity report — 2026-11-14 12:55 UTC

Retention: timeline 14 d, errors 30 d. Profile: profile:argus-g16-11141152.

| Topic | Verdict | Statement |
|---|---|---|
| traffic | info | 637600 events in the last 24 h (7.38/s on average); busiest full day of the last 7: 0. By kind: span 186088 (29 %), network 123807 (19 %), domain 110466 (17 %), session 62082 (10 %), navigation 61689 (10 %), lifecycle 49705 (8 %), error 37531 (6 %), crash 6232 (1 %). |
| storage | info | 2439 bytes per retained event (database, indexes included); at the last 24 h's traffic the database grows 1.45 GiB/day until retention removes as much as arrives. Steady state with timeline 14 d / errors 30 d: 22.2 GiB. |
| retention | info | Each day of timeline retention (ARGUS_RETENTION_TIMELINE_DAYS) costs 1.45 GiB at this traffic; each day of error retention beyond it (ARGUS_RETENTION_ERROR_DAYS) 0.121 GiB. |
| disk | **act** | At this traffic the disk reaches the 85 % alarm in 12 days (2026-11-26), before retention balances: grow the volume by at least 3.5 GiB, or lower timeline retention to 11 days. |
| sampling | not measured | What sampling a kind saves needs bytes per event by kind: give a load profile (--profile) that measured them. |
| wal | info | WAL: 6849 bytes per event measured → 4.07 GiB/day of WAL at this traffic (recycled after checkpoints; what an off-site WAL archive would ship). |
| worker.event | watch | event lane: in its busiest minute of the last 7 days (2026-11-14 12:29) it kept 1.28 of 2 slots busy (64 %), 16753 jobs. Room for about 1.1× that peak before 70 %. |
| worker.symbolication | **act** | symbolication lane: in its busiest minute of the last 7 days (2026-11-14 12:04) it kept 1.71 of 2 slots busy (85 %), 3281 jobs. Above 70 %: queueing delay rises steeply from here; add slots (if CPU is idle) or CPU. |
| worker.triage | **act** | triage lane: in its busiest minute of the last 7 days (2026-11-14 12:53) it kept 1.06 of 1 slots busy (106 %), 10 jobs. Above 70 %: queueing delay rises steeply from here; add slots (if CPU is idle) or CPU. |
| worker.background | watch | background lane: in its busiest minute of the last 7 days (2026-11-14 12:05) it kept 1.39 of 2 slots busy (69 %), 3614 jobs. Room for about 1.0× that peak before 70 %. |
| throughput | **act** | Busiest minute of the last 7 days: about 333.9 events/s processed (upper bound: the lanes' busiest minutes may differ); measured sustained on this machine shape: 167 events/s with the profile's traffic mix (200 %). Grow (CPU, then a separate worker) before peaks reach 117 events/s. |

## Basis

| Topic | Source | Name | Value | Unit |
|---|---|---|---:|---|
| traffic | instance | events_24h | 637600 | events |
| traffic | instance | busiest_day_7d | 0 | events |
| traffic | instance | events_24h.span | 186088 | events |
| traffic | instance | events_24h.network | 123807 | events |
| traffic | instance | events_24h.domain | 110466 | events |
| traffic | instance | events_24h.session | 62082 | events |
| traffic | instance | events_24h.navigation | 61689 | events |
| traffic | instance | events_24h.lifecycle | 49705 | events |
| traffic | instance | events_24h.error | 37531 | events |
| traffic | instance | events_24h.crash | 6232 | events |
| storage | instance | database_bytes | 1412519615 | bytes |
| storage | instance | events_retained | 579129 | events |
| storage | instance | bytes_per_event_all_in | 2439.041 | bytes |
| storage | instance | events_24h | 637600 | events |
| storage | instance | timeline_days | 14 | days |
| storage | instance | error_days | 30 | days |
| storage | instance | error_event_bytes | 2957.234 | bytes |
| storage | instance | errors_retained | 42364 | events |
| storage | instance | errors_24h | 43763 | events |
| retention | instance | database_bytes | 1412519615 | bytes |
| retention | instance | events_retained | 579129 | events |
| retention | instance | bytes_per_event_all_in | 2439.041 | bytes |
| retention | instance | events_24h | 637600 | events |
| retention | instance | timeline_days | 14 | days |
| retention | instance | error_days | 30 | days |
| retention | instance | error_event_bytes | 2957.234 | bytes |
| retention | instance | errors_retained | 42364 | events |
| retention | instance | errors_24h | 43763 | events |
| disk | instance | database_bytes | 1412519615 | bytes |
| disk | instance | events_retained | 579129 | events |
| disk | instance | bytes_per_event_all_in | 2439.041 | bytes |
| disk | instance | events_24h | 637600 | events |
| disk | instance | timeline_days | 14 | days |
| disk | instance | error_days | 30 | days |
| disk | instance | error_event_bytes | 2957.234 | bytes |
| disk | instance | errors_retained | 42364 | events |
| disk | instance | errors_24h | 43763 | events |
| disk | instance | disk_total_bytes | 30083776512 | bytes |
| disk | instance | disk_free_bytes | 23723352064 | bytes |
| disk | instance | artifact_bytes | 36729752 | bytes |
| disk | instance | disk_alarm_pct | 85 | % |
| wal | profile:argus-g16-11141152 | bytes_per_event.wal | 6849.400 | bytes |
| wal | instance | events_24h | 637600 | events |
| worker.event | instance | peak_minute_busy_slots.event | 1.279 | slots |
| worker.event | instance | slots.event | 2 | slots |
| worker.event | instance | peak_minute_completed.event | 16753 | jobs/min |
| worker.symbolication | instance | peak_minute_busy_slots.symbolication | 1.705 | slots |
| worker.symbolication | instance | slots.symbolication | 2 | slots |
| worker.symbolication | instance | peak_minute_completed.symbolication | 3281 | jobs/min |
| worker.triage | instance | peak_minute_busy_slots.triage | 1.057 | slots |
| worker.triage | instance | slots.triage | 1 | slots |
| worker.triage | instance | peak_minute_completed.triage | 10 | jobs/min |
| worker.background | instance | peak_minute_busy_slots.background | 1.389 | slots |
| worker.background | instance | slots.background | 2 | slots |
| worker.background | instance | peak_minute_completed.background | 3614 | jobs/min |
| throughput | instance | peak_minute_events_per_sec | 333.900 | events/s |
| throughput | profile:argus-g16-11141152 | sustained_events_per_sec | 167 | events/s |

## Largest tables

| Table | Total | Indexes | Rows (estimate) |
|---|---:|---:|---:|
| events | 645.8 MiB | 188.1 MiB | 579129 |
| jobs | 194.5 MiB | 69.2 MiB | 386 |
| processing_ledger | 145.5 MiB | 83.9 MiB | 629545 |
| event_dedup | 130.4 MiB | 73.7 MiB | 580001 |
| error_events | 119.5 MiB | 12.4 MiB | 42364 |
| flow_runs | 37.4 MiB | 16.8 MiB | 107278 |
| issue_occurrences | 19.0 MiB | 11.9 MiB | 43763 |
| dependency_examinations | 9.7 MiB | 4.6 MiB | 42908 |
| causal_occurrences | 9.2 MiB | 4.6 MiB | 43763 |
| flow_actors | 7.2 MiB | 4.7 MiB | 13580 |
| sessions | 5.7 MiB | 2.9 MiB | 16000 |
| issues | 3.3 MiB | 3.0 MiB | 889 |

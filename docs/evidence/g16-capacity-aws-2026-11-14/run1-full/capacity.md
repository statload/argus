# Argus capacity report — 2026-11-14 11:49 UTC

Retention: timeline 14 d, errors 30 d. Profile: profile:argus-g16-11140850.

| Topic | Verdict | Statement |
|---|---|---|
| traffic | info | 777000 events in the last 24 h (8.99/s on average); busiest full day of the last 7: 0. By kind: span 222200 (29 %), network 150154 (19 %), domain 130409 (17 %), session 77496 (10 %), navigation 77191 (10 %), lifecycle 63545 (8 %), error 48792 (6 %), crash 7213 (1 %). |
| storage | info | 1996 bytes per retained event (database, indexes included); at the last 24 h's traffic the database grows 1.44 GiB/day until retention removes as much as arrives. Steady state with timeline 14 d / errors 30 d: 22.5 GiB. |
| retention | info | Each day of timeline retention (ARGUS_RETENTION_TIMELINE_DAYS) costs 1.44 GiB at this traffic; each day of error retention beyond it (ARGUS_RETENTION_ERROR_DAYS) 0.144 GiB. |
| disk | **act** | At this traffic the disk reaches the 85 % alarm in 12 days (2026-11-26), before retention balances: grow the volume by at least 4.9 GiB, or lower timeline retention to 11 days. |
| sampling | info | Sampling (project ingest settings, sample_rates): domain at 0.5 saves 0.12 GiB/day (1.6 GiB at steady state); lifecycle at 0.5 saves 0.03 GiB/day (0.5 GiB at steady state); navigation at 0.5 saves 0.04 GiB/day (0.6 GiB at steady state); network at 0.5 saves -0.33 GiB/day (-4.6 GiB at steady state); span at 0.5 saves 0.17 GiB/day (2.3 GiB at steady state). |
| wal | info | WAL: 8921 bytes per event measured → 6.46 GiB/day of WAL at this traffic (recycled after checkpoints; what an off-site WAL archive would ship). |
| backup | info | Backup: 1016 bytes per retained event measured (compressed dump) → about 10.3 GiB per nightly backup at steady state, plus the artifacts (0.6 GiB now); KEEP_DAYS copies of it on the backup disk. |
| worker.event | watch | event lane: in its busiest minute of the last 7 days (2026-11-14 09:35) it kept 1.28 of 2 slots busy (64 %), 16806 jobs. Room for about 1.1× that peak before 70 %. |
| worker.symbolication | **act** | symbolication lane: in its busiest minute of the last 7 days (2026-11-14 09:09) it kept 1.71 of 2 slots busy (86 %), 3280 jobs. Above 70 %: queueing delay rises steeply from here; add slots (if CPU is idle) or CPU. |
| worker.triage | **act** | triage lane: in its busiest minute of the last 7 days (2026-11-14 10:43) it kept 1.04 of 1 slots busy (104 %), 10 jobs. Above 70 %: queueing delay rises steeply from here; add slots (if CPU is idle) or CPU. |
| worker.background | watch | background lane: in its busiest minute of the last 7 days (2026-11-14 09:41) it kept 1.23 of 2 slots busy (61 %), 5107 jobs. Room for about 1.1× that peak before 70 %. |
| throughput | not measured | Busiest minute of the last 7 days: about 334.8 events/s processed. How much this machine sustains is not measured here: run scripts/capacity-load on this machine shape (or a copy of it) and pass --profile. |

## Basis

| Topic | Source | Name | Value | Unit |
|---|---|---|---:|---|
| traffic | instance | events_24h | 777000 | events |
| traffic | instance | busiest_day_7d | 0 | events |
| traffic | instance | events_24h.span | 222200 | events |
| traffic | instance | events_24h.network | 150154 | events |
| traffic | instance | events_24h.domain | 130409 | events |
| traffic | instance | events_24h.session | 77496 | events |
| traffic | instance | events_24h.navigation | 77191 | events |
| traffic | instance | events_24h.lifecycle | 63545 | events |
| traffic | instance | events_24h.error | 48792 | events |
| traffic | instance | events_24h.crash | 7213 | events |
| storage | instance | database_bytes | 1551439551 | bytes |
| storage | instance | events_retained | 777462 | events |
| storage | instance | bytes_per_event_all_in | 1995.518 | bytes |
| storage | instance | events_24h | 777000 | events |
| storage | instance | timeline_days | 14 | days |
| storage | instance | error_days | 30 | days |
| storage | instance | error_event_bytes | 2767.539 | bytes |
| storage | instance | errors_retained | 55172 | events |
| storage | instance | errors_24h | 56005 | events |
| retention | instance | database_bytes | 1551439551 | bytes |
| retention | instance | events_retained | 777462 | events |
| retention | instance | bytes_per_event_all_in | 1995.518 | bytes |
| retention | instance | events_24h | 777000 | events |
| retention | instance | timeline_days | 14 | days |
| retention | instance | error_days | 30 | days |
| retention | instance | error_event_bytes | 2767.539 | bytes |
| retention | instance | errors_retained | 55172 | events |
| retention | instance | errors_24h | 56005 | events |
| disk | instance | database_bytes | 1551439551 | bytes |
| disk | instance | events_retained | 777462 | events |
| disk | instance | bytes_per_event_all_in | 1995.518 | bytes |
| disk | instance | events_24h | 777000 | events |
| disk | instance | timeline_days | 14 | days |
| disk | instance | error_days | 30 | days |
| disk | instance | error_event_bytes | 2767.539 | bytes |
| disk | instance | errors_retained | 55172 | events |
| disk | instance | errors_24h | 56005 | events |
| disk | instance | disk_total_bytes | 30083776512 | bytes |
| disk | instance | disk_free_bytes | 22643245056 | bytes |
| disk | instance | artifact_bytes | 639663652 | bytes |
| disk | instance | disk_alarm_pct | 85 | % |
| sampling | instance | events_24h.domain | 130409 | events |
| sampling | profile:argus-g16-11140850 | bytes_per_event.by_kind.domain | 1908.700 | bytes |
| sampling | instance | events_24h.lifecycle | 63545 | events |
| sampling | profile:argus-g16-11140850 | bytes_per_event.by_kind.lifecycle | 1117.400 | bytes |
| sampling | instance | events_24h.navigation | 77191 | events |
| sampling | profile:argus-g16-11140850 | bytes_per_event.by_kind.navigation | 1243.500 | bytes |
| sampling | instance | events_24h.network | 150154 | events |
| sampling | profile:argus-g16-11140850 | bytes_per_event.by_kind.network | -4667.800 | bytes |
| sampling | instance | events_24h.span | 222200 | events |
| sampling | profile:argus-g16-11140850 | bytes_per_event.by_kind.span | 1620.400 | bytes |
| wal | profile:argus-g16-11140850 | bytes_per_event.wal | 8921.100 | bytes |
| wal | instance | events_24h | 777000 | events |
| backup | profile:argus-g16-11140850 | bytes_per_event.backup | 1016.100 | bytes |
| backup | instance | events_24h | 777000 | events |
| backup | instance | artifact_bytes | 639663652 | bytes |
| worker.event | instance | peak_minute_busy_slots.event | 1.279 | slots |
| worker.event | instance | slots.event | 2 | slots |
| worker.event | instance | peak_minute_completed.event | 16806 | jobs/min |
| worker.symbolication | instance | peak_minute_busy_slots.symbolication | 1.711 | slots |
| worker.symbolication | instance | slots.symbolication | 2 | slots |
| worker.symbolication | instance | peak_minute_completed.symbolication | 3280 | jobs/min |
| worker.triage | instance | peak_minute_busy_slots.triage | 1.036 | slots |
| worker.triage | instance | slots.triage | 1 | slots |
| worker.triage | instance | peak_minute_completed.triage | 10 | jobs/min |
| worker.background | instance | peak_minute_busy_slots.background | 1.227 | slots |
| worker.background | instance | slots.background | 2 | slots |
| worker.background | instance | peak_minute_completed.background | 5107 | jobs/min |
| throughput | instance | peak_minute_events_per_sec | 334.767 | events/s |

## Largest tables

| Table | Total | Indexes | Rows (estimate) |
|---|---:|---:|---:|
| events | 784.8 MiB | 229.3 MiB | 777462 |
| processing_ledger | 177.1 MiB | 101.9 MiB | 751402 |
| event_dedup | 158.8 MiB | 89.6 MiB | 707402 |
| error_events | 145.6 MiB | 14.4 MiB | 55172 |
| jobs | 73.7 MiB | 73.6 MiB | 1 |
| flow_runs | 44.0 MiB | 19.9 MiB | 127463 |
| issue_occurrences | 24.1 MiB | 15.0 MiB | 56005 |
| dependency_examinations | 12.3 MiB | 5.8 MiB | 52172 |
| causal_occurrences | 11.9 MiB | 5.8 MiB | 52172 |
| job_metrics | 9.2 MiB | 2.0 MiB | 12395 |
| flow_actors | 7.6 MiB | 5.1 MiB | 14497 |
| sessions | 5.6 MiB | 2.7 MiB | 16000 |

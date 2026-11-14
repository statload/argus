# Capacity load run argus-g16-11140850

**AWS t4g.small (unlimited CPU credits), Lite compose stack (install.sh, release bundle), fsync on, 30 GB gp3; load from a t4g.medium in the same subnet**

Server https://172-31-20-199.sslip.io · Postgres 18.7 (Debian 18.7-1.pgdg12+2) · fsync **on** · synchronous_commit on · 8 project(s) · client ip-172-31-20-50 · 2026-11-14T08:58:33.718Z → 2026-11-14T11:45:41.704Z

## Seed (tables filled first)

| Accepted | Ingest | Accepted/s | Drained after | ACK p50 / p95 | DB before → after | Events after |
|---:|---:|---:|---:|---|---|---:|
| 535,600 | 391.4 s | 1,368.6 | 2,005.8 s | 42.8 / 91.9 ms | 13 → 1,211 MiB | 552,400 |

## Bytes per event by kind (one kind at a time, drained)

| Kind | Events | Database | of which indexes | WAL |
|---|---:|---:|---:|---:|
| span | 5,000 | 1,620.4 | 594.7 | 12,664.5 |
| network | 5,000 | -4,667.8 | 639.0 | 14,668.8 |
| navigation | 5,000 | 1,243.5 | 473.5 | 5,529.8 |
| domain | 5,000 | 1,908.7 | 789.7 | 7,026.5 |
| lifecycle | 5,000 | 1,117.4 | 485.0 | 4,913.2 |
| session | 5,000 | 1,146.9 | 462.0 | 4,016.0 |
| error_node | 5,000 | 4,830.0 | 1,120.7 | 20,550.8 |

## Rate steps (full mix: reads, artifact uploads, crashes with symbolication, triage at the same time)

| Target/s | Accepted/s | Processed/s | ACK p50 / p95 / p99 ms | 429 | 5xx | Queue growth | Lag at end s | Issue list p95 ms | Timeline p95 ms | Uploads ok | Sustained |
|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| 50 | 49.4 | 49.4 | 114.5 / 227.8 / 306.5 | 0 | 0 | 0 | 0.0 | 25.8 | 57.3 | 25/25 | **no** |

## Soak: 120.0 min at 25.0/s

ACK p95 154.7 ms; worst lag 3.0 s.

| Process | First | Last | Max | Slope, second half |
|---|---:|---:|---:|---:|
| argus-caddy-1 | 31.6 MiB | 36.5 MiB | 41.2 MiB | +0.20 MiB/h |
| argus-fake-model-1 | 14.2 MiB | 14.2 MiB | 14.8 MiB | -0.03 MiB/h |
| argus-g16-pgfwd | 1.6 MiB | 1.6 MiB | 2.0 MiB | +0.00 MiB/h |
| argus-postgres-1 | 513.6 MiB | 444.5 MiB | 597.3 MiB | -42.83 MiB/h |
| argus-server-1 | 19.4 MiB | 26.3 MiB | 76.5 MiB | -0.64 MiB/h |
| argus-worker-1 | 63.4 MiB | 64.5 MiB | 65.8 MiB | +1.32 MiB/h |

## Capacity profile (input of `argus capacity --profile`)

| Measure | Value |
|---|---:|
| Sustained ingest (highest step that kept up) | — events/s |
| Database, all-in per retained event | 1,997.1 bytes |
| Database growth per stored event (this run) | 1,980.0 bytes |
| Index growth per stored event | 768.0 bytes |
| WAL per stored event | 8,921.1 bytes |
| Backup per retained event | 1,016.1 bytes |
| Artifacts uploaded | 610.0 MiB |


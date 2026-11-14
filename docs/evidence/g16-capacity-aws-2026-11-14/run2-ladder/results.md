# Capacity load run argus-g16-11141152

**AWS t4g.small (unlimited CPU credits), Lite compose stack (install.sh, release bundle), fsync on, 30 GB gp3; load from a t4g.medium in the same subnet**

Server https://172-31-30-150.sslip.io · Postgres 18.7 (Debian 18.7-1.pgdg12+2) · fsync **on** · synchronous_commit on · 8 project(s) · client ip-172-31-19-74 · 2026-11-14T11:57:35.391Z → 2026-11-14T12:51:15.541Z

## Seed (tables filled first)

| Accepted | Ingest | Accepted/s | Drained after | ACK p50 / p95 | DB before → after | Events after |
|---:|---:|---:|---:|---|---|---:|
| 500,800 | 338.7 s | 1,478.6 | 1,918.1 s | 41.6 / 90.1 ms | 13 → 1,139 MiB | 517,600 |

## Rate steps (full mix: reads, artifact uploads, crashes with symbolication, triage at the same time)

| Target/s | Accepted/s | Processed/s | ACK p50 / p95 / p99 ms | 429 | 5xx | Queue growth | Lag at end s | Issue list p95 ms | Timeline p95 ms | Uploads ok | Sustained |
|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| 50 | 49.5 | 49.5 | 121.0 / 384.3 / 423.3 | 0 | 0 | 0 | 0.0 | 29.7 | 54.0 | 25/25 | yes |
| 75 | 74.7 | 74.7 | 99.2 / 172.9 / 239.1 | 0 | 0 | 0 | 0.0 | 25.6 | 53.6 | 25/25 | yes |
| 112 | 107.2 | 107.2 | 98.7 / 158.2 / 271.9 | 0 | 0 | 0 | 0.0 | 28.1 | 59.5 | 25/25 | yes |
| 169 | 167.0 | 167.0 | 103.3 / 151.2 / 182.5 | 0 | 0 | 0 | 0.0 | 33.7 | 55.8 | 25/25 | yes |
| 253 | 250.1 | 235.9 | 94.2 / 145.1 / 193.1 | 0 | 0 | 2,584 | 14.9 | 43.0 | 61.1 | 25/25 | **no** |

## Capacity profile (input of `argus capacity --profile`)

| Measure | Value |
|---|---:|
| Sustained ingest (highest step that kept up) | 167.0 events/s |
| Database, all-in per retained event | 2,215.1 bytes |
| Database growth per stored event (this run) | 2,194.2 bytes |
| Index growth per stored event | 783.6 bytes |
| WAL per stored event | 6,849.4 bytes |
| Backup per retained event | — bytes |
| Artifacts uploaded | 35.0 MiB |


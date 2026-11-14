# G16 production-shape capacity measurement, AWS, 2026-11-14

`scripts/capacity-load/aws.sh` (ADR 0027) on two short-lived machines in eu-central-1, both deleted afterwards
(`aws.sh leftovers`: none; see the end of each `aws-driver.log`). Machine under test: **t4g.small** (2 vCPU Graviton2,
2 GiB, no swap), CPU credits **unlimited** (staging's mode), 30 GB gp3, Ubuntu 24.04 arm64, the release bundle
`argus-0.0.0-dev.1354eba-linux-arm64` installed with `deploy/install.sh --install-docker` (Lite compose stack: Caddy
with `tls internal`, server, worker with `ARGUS_WORKER_CONCURRENCY=2`, Postgres 18.7 with **fsync on**, nightly backups
and alarms enabled), plus the stand-in triage model (`fake_model.py`, 3 s per call) in the worker's network namespace.
Load generator: a t4g.medium in the same subnet (`run.py`, 16 clients, 8 projects, `mix.json`). Staging itself runs
Amazon Linux 2023 on the same instance type; it was not touched.

No keys, DSNs or passwords are in these files. `aws-driver.log` has the account id replaced by `<account>`; the
private addresses and `*.sslip.io` names belonged to the deleted machines.

| Directory | What ran | Result |
|---|---|---|
| `run1-full/` | the defined run: seed 535,600 events (tables filled first), per-kind sizing, rate ladder from 50/s with ADR 0027's criterion (ACK p95 < 200 ms), 120 min soak at half the start rate, backup, `argus capacity --profile` | ladder stopped at the first step: 50/s was **processed in full** (49.4/s, queue +0, lag 0 s) but ACK p95 was 228 ms → no sustained step, report says throughput *not measured*. Soak, sizes, backup: see `results.md` |
| `run2-ladder/` | a fresh pair of machines, the same install; seed 500,800 events, then the ladder only, with ACK latency recorded but not gating (`--ack-p95-limit 1000`) | **169/s target sustained: 167.0 events/s accepted and processed, queue +0, lag 0 s, ACK p95 151 ms** (inside even the 200 ms limit); 253/s: 250.1 accepted, 235.9 processed, queue +2,584, lag 14.9 s → not sustained |

Each directory: `results.json` / `results.md` (`run.py`), `run.log` (the load run's journal), `capacity.md` /
`capacity.json` (`argus capacity --profile results.json` on the machine under test, after the run), `job-metrics.jsonl`
(`argus jobs metrics --minutes 1440`), `alarms.txt` (`install.sh alarm-check`), `host.txt` (disk, backups, containers),
`aws-driver.log` (what `aws.sh` did, including the teardown).

Read with care:

* `run1-full` per-kind sizing for `network` is **−4,668 bytes/event**: the database shrank during that window
  (autovacuum / free-space reuse after the 535 k-event drain). It is not a size; the report's sampling line for
  `network` (a negative saving) rests on it and is wrong for the same reason.
* `run1-full` backup bytes per retained event (1,016) include the artifact blobs: the backup was 789.5 MB, of which
  639.7 MB is the size of the artifact blobs it archives (`blobs.tar`); the rest — the compressed database dump and the
configuration — is ≈ 150 MB ≈ 193 bytes per event (derived by subtraction, the files were not listed). The
  report's wording "compressed dump" for that number is therefore too narrow.
* The seed was meant to be 2 M events; `run.py` stopped at 2 M *sent* (429-refused batches counted), so run 1
  seeded 535,600 and run 2 (after the fix) 500,800 accepted. Neither is 2 M.
* The per-project ingest limit (200/s × 8 projects) capped the seed at ≈ 1,370–1,480 accepted/s; 23,697 / 22,114
  requests were answered 429 and, in run 1, 5,818 with 503 (the server shedding load).

# ADR 0027 — Job metrics, operator alarms and a capacity report that rests on measurement

Status: accepted · 2026-11-14 · Scope: G16 (`docs/scope/p4-saglamlastirma-kapsam.md`) · Builds on ADR 0019 (job lanes)
· Migration 0023 · Code: `crates/storage-postgres/src/{job_metrics,ops,capacity}.rs`, `crates/worker/src/lib.rs`,
`crates/server/src/{jobs,metrics}.rs`, `crates/cli/src/main.rs` (`argus jobs metrics`, `argus alarms`,
`argus capacity`), `deploy/install.sh` (`alarm-check`), `deploy/backup.sh`, `scripts/capacity-load/`,
`scripts/sdk-cost/` · Tests: `crates/e2e/tests/operations.rs`, unit tests in the three storage modules,
`deploy/test/install_test.sh` (alarm section)

## The question

"How much traffic does this server carry, and when must I grow it?" Before this change the answer was a single
smoke number from a development machine with `fsync=off` and an empty database, and one staging measurement of
6 200 events (2026-11-12). Nothing on a running installation said how long jobs waited or ran, a dead-lettered job
or a stalled worker was noticed only by someone running `argus doctor`, the only alarm was the disk, and nobody could
say what a day of retention cost.

## Facts before the change

| Part | State | Where |
|---|---|---|
| Job timings | none: a completed job's row is deleted with its effects (ADR 0019), so its wait and run time leave with it | `jobs::complete_in_tx` |
| Job outcomes | counts of the current queue only (queued / due / running / dead per lane) | `lane_stats`, `/metrics` |
| Lease loss | logged (`lease lost before completion`, `recovered jobs with expired leases`), not counted | worker |
| Alarms | disk only: `install.sh disk-check` on a 10-minute timer (Docker root, `/opt/argus`, backup dir ≥ 85 %), journal + webhook | `deploy/install.sh` |
| Backup failure | a failed systemd unit (`systemctl --failed`), visible only to someone who looks | `argus-backup.service` |
| Worker lag, artifact / symbolication errors | nowhere but the diagnosis of one project (`/diagnose`, ADR 0022) | — |
| Capacity | `docs/STATUS.md` "Ölçümler": dev machine, fsync off, empty tables; staging, 6 200 events | — |

## Decision

### 1. Job metrics per lane and kind (migration 0023)

Every attempt a worker runs is folded in memory (`JobMetricsFold`): **wait** (from `run_at`, when the job was due, to
the claim — read from the claim's own `RETURNING`), **run** (claim to outcome), and the outcome: completed, failed
(of which timed out, panicked), lease lost (the completion CAS was refused), dead-lettered. A job found with an
expired lease by lease recovery counts as `lease_expired` (and `dead` when it had no attempt left); it is not an
attempt of the recovering worker, so it has no durations. A job given back at shutdown is not counted at all (its
attempt is not counted either, ADR 0019 §1).

The fold is written every 10 s (`WorkerConfig::metrics_flush_interval`) and at shutdown, one upsert per
(minute, tenant, project, lane, kind) that saw jobs, adding deltas: the write volume is independent of the job rate,
and the per-job cost is a hash-map update. A hard kill loses at most 10 s of these counters, never a job (same
trade as the rollups, ADR 0019 §8). `kind` is the job kind, and for `process_event` also the event kind
(`process_event:span`), so the cost of each kind of traffic is visible. Durations are kept as sums, maxima and a
fixed 16-bucket histogram (5 ms … 15 min, open last bucket); percentiles are reported as **the bucket's upper bound,
capped at the largest value seen** — never interpolated. Rows are kept as long as the timeline (14 days).

No foreign keys: a flush must not fail forever because a project was deleted while its jobs ran; the rows hold only
counts and leave with retention. No row level security, like `jobs` (workers write for every tenant, the operator
reads across the installation); isolation inventory entry in `security_isolation.rs`.

### 2. Where they are read, and by whom (G17)

| Surface | Scope | Who |
|---|---|---|
| `argus jobs metrics [--minutes] [--tenant [--project]]` | installation, tenant or project | operator (database access) |
| `/metrics` `argus_job_*_5m{lane,kind}` (counts, p50 / p95 / max of wait and run, busy slots) | installation | internal network only (Caddy answers 404) |
| `GET /api/v1/projects/{p}/jobs/metrics?minutes=` | **that project's jobs only** — not the tenant-wide jobs, not other tenants | admin key or dashboard writer; a read key is refused (403) |
| `argus capacity`, `argus alarms` | installation | operator |

A project's read key sees none of it: queue numbers of the deployment would tell one tenant how busy the others are —
the leak G17 closed twice (diagnose, `/health/sdk`). The project endpoint is in the route inventory, the key matrix
and the scrub corpus. A dashboard view is not added: the dashboard has no operator page yet (backlog D / G15).

### 3. Operator alarms without an extra service

`argus alarms` (database + data directory; exit 1 on an alarm, warnings exit 0) evaluates, over a 15-minute window:

| Check | Fires when | Level |
|---|---|---|
| `worker_lag.<lane>` | the lane's oldest due job is older than its limit: event 60 s, symbolication 300 s, alert 120 s, triage 30 min, background 15 min; the fix says whether anything of the lane runs at all (worker down vs. too slow) | alarm |
| `job_failures.<lane>` | > 10 % of ≥ 20 attempts failed (timeouts and panics named) | alarm |
| `lease_loss.<lane>` | any expired or lost lease (a worker died, was killed or stalled) | warn |
| `dead_letters` / `dead_letters.waiting` | a job dead-lettered in the window / dead jobs waiting | alarm / warn |
| `symbolication.<project>` | > 5 % of ≥ 20 errors `failed` or `invalid_artifact` | alarm |
| `missing_artifacts.<project>` | > 50 % of ≥ 20 errors wait for an artifact never uploaded | warn |
| `artifact_uploads.<project>` | an artifact file refused at upload in the window | alarm |
| `disk` | the data directory's file system ≥ 85 % (`ARGUS_DISK_ALARM_PCT`) | alarm |

The evaluation is a pure function of what the database says (`ops::evaluate`), so every alarm is tested with exact
inputs (unit tests) and against real Postgres with the condition actually produced (`operations.rs`: a lagging lane,
a job that runs out of attempts, errors pointing at a never-uploaded set, a corrupt map refused at upload).

The host side is `install.sh alarm-check`, run by `argus-alarm-check.timer` every 10 minutes (installed by
`enable-backups`, which replaces the old disk-only timer): the host's disks (as before), the **backup** (`backup.sh`
now writes `.last-success` / `.last-failure`; alarm when the last run failed, none ever succeeded, or the newest
success is older than 26 h, `ARGUS_BACKUP_MAX_AGE_HOURS`), the worker container not running, and `argus alarms`
inside the worker container. Delivery: journal (`journalctl -t argus`), the webhook when set, and a failed unit. The
webhook is sent when the set of firing checks changes, again every 6 h while it persists
(`ARGUS_ALARM_REPEAT_HOURS`), and once when everything clears — not every 10 minutes.

### 4. The capacity report

`argus capacity [--profile results.json]` reads the instance's own numbers (database and table sizes, WAL position,
events per kind in the last 24 h and per day for 7 days, artifact bytes, job metrics, each lane's busiest minute in 7
days, projects' ingest limits) and states, per topic, a verdict (`info`, `watch`, `act`, `not_measured`) and **the
numbers it rests on**, each named with its source (`instance` or `profile:<run id>`):

* traffic: events/day and by kind;
* storage: all-in database bytes per retained event (from the instance when ≥ 10 000 events are retained, otherwise
  from the profile, otherwise *not measured*), daily growth, the steady state at the configured retention, the
  cost of each retention day (timeline and errors separately);
* disk: whether the steady state fits under the alarm threshold, or the date the threshold is reached at today's
  traffic and how much to grow or how many days of retention fit;
* sampling: what sampling each sampleable kind at 0.5 saves per day — only with bytes per event **by kind** from a
  profile (the instance cannot attribute its size to kinds), otherwise *not measured*;
* worker lanes: the busiest minute's busy slots against the lane's slots; above 70 % "act" (queueing delay rises
  steeply past ~70 % utilisation);
* throughput: the busiest minute against the profile's sustained rate on this machine shape; without a profile *not
  measured* — it never extrapolates a capacity from a different machine.

### 5. The load harness (data + driver)

`scripts/capacity-load/`: `mix.json` (the traffic mix and its rates: spans, network, navigation, domain, lifecycle,
session, errors with and without source maps, Hermes errors, iOS crashes symbolicated against the fixture dSYM, new
issues per minute; read queries; artifact uploads incl. a 25 MiB source map every 5 min; per-kind sizing) and
`run.py` (standard library). One command against any Argus URL + database: refuses `fsync=off`; seeds the tables
first (events spread over 7 days, long sessions for the timeline query), then per-kind sizing, a ladder of ingest
rates with reads, uploads, crash symbolication and triage (a stand-in model, `fake_model.py`, answering after 3 s)
running at the same time, a soak with memory sampling, a backup; writes `results.json` (with `capacity_profile`,
the input of `argus capacity --profile`) and `results.md`. `local.sh` runs it on one machine with a fresh fsync-on
cluster and server and worker as two processes; `aws.sh` runs it on a fresh t4g.small with the load from a second
machine (`plan` prints what it creates and costs; nothing is created without `CONFIRM=yes`).

A step is **sustained** when processing kept up (processed ≥ 95 % of accepted, queue growth < 5 %, oldest due event
job < 10 s at the end), ACK p95 < 200 ms and no 5xx. The sustained rate is the highest such step: a lower bound at
step granularity.

### 6. SDK cost

`scripts/sdk-cost/` measures the Node and browser SDKs with the existing examples (cold start, memory, bytes on the
wire per event) and a long-lived Node process's memory under steady activity, with the ingest up and down. Mobile
frame time, battery and memory need a device: not run.

## Measurements

See `docs/STATUS.md` "Ölçümler" (G16). The local run is a development machine shared with other work: it shows that
the harness and the report work end to end with fsync on and full tables, **not** what a server carries. The
production-shape figure is `scripts/capacity-load/aws.sh run`, not run (it needs the owner's go-ahead).

## Open

- The production-shape measurement itself (`aws.sh run`, ≈ 7 h, ≈ $1).
- Per-tenant fairness within a lane is still open (ADR 0019 §10); the metrics now show it (per project wait).
- `/metrics` exposes windowed gauges, not monotonic counters: a Prometheus `rate()` does not apply.
- An operator page in the dashboard (job metrics, alarms, capacity) belongs to backlog D / G15.

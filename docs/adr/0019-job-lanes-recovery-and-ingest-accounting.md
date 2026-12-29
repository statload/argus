# ADR 0019 — Worker reliability: job lanes, immediate pickup, bounded recovery, dead letters, honest ingest accounting

Status: accepted · 2026-11-14 · Scope: G11 (`docs/scope/p4-saglamlastirma-kapsam.md`) · Migration 0019 ·
Tests: `crates/e2e/tests/reliability.rs` (fault injection against real Postgres, real worker processes)

## The question

Does the worker lose or double anything when it is killed, restarted, stopped, slow, or cut off from the database;
does one kind of job starve the others; and are the ingest counters honest when a client retries after a lost ACK?
Each claim below was first checked with a test **against the code as it was** (commit `fa3c4e6`, the scheduler
unchanged); only what failed was changed.

## Facts: the job model before this change

| Part | How it worked | Where |
|---|---|---|
| Table | `jobs` (one row per job, not tenant-RLS'd), states `queued / running / dead`, `attempts`, `max_attempts` (8), `lease_owner`, `lease_expires_at`, `lease_version`, `last_error` | migration 0001 |
| Claim | `UPDATE … FROM (SELECT … WHERE state='queued' AND run_at<=now() ORDER BY run_at, id LIMIT n FOR UPDATE SKIP LOCKED)`, short transaction, `attempts+1`, `lease_version+1` | `jobs::claim_jobs` |
| Completion | `DELETE … WHERE id AND state='running' AND lease_owner AND lease_version` **inside the job's effect transaction** (compare-and-swap); failure = `fail_job` with the same CAS | `jobs::complete_in_tx`, `fail_job` |
| Heartbeat | every `lease/3` (lease 120 s), CAS on the lease; stops when the CAS fails | `Worker::run_job` |
| Retry | `5 s × 2^(attempt−1)`, capped at 1 h; dead after `max_attempts` (≈ 10.6 min of retries) | `run_job`, `fail_job` |
| Dead letter | `state='dead'`, `last_error`; visible only as a count (`doctor`, `/metrics`); no inspection, no re-run; deleted after 30 days | `queue_stats`, `retention_global` |
| Recovery | `recover_stale_jobs` every **15 s (hard-coded)**: expired leases → queued (or dead) | `Worker::run` |
| Concurrency | one pool of `ARGUS_WORKER_CONCURRENCY` (4): `run_batch` claims up to 4 jobs of **any** kind and **waits for all of them** before claiming again | `Worker::run_batch` |
| Polling | idle: sleep `poll_interval` (500 ms); no wake-up | `Worker::run` |
| Maintenance | inline in the same loop, hourly, **before** the next claim | `Worker::run` |
| Shutdown | stop after the current batch, however long it takes; no grace, no give-back | `Worker::run` |
| Idempotence | effects keyed by event id, `processing_ledger` per processor, alerts once per transition | ADR 0002, `process.rs` |

What a job costs (lanes below): non-error event processing is a handful of row writes (sub-millisecond in the
`flows_cost` measurements, ADR 0013); errors and crashes add symbolication (CPU in `spawn_blocking`, seconds for a large
dSYM or source map) and grouping; alert delivery is a network call (timeouts in seconds); a triage run is several
model calls (minutes); release evaluation reads two weeks of rollups; subject deletion and retention scan.

## Facts: each G11 bullet, proven before changing anything

| Bullet | Before | Proof (test, against `fa3c4e6`) | Now |
|---|---|---|---|
| Migration check: set + checksum | **Already sound.** `SchemaStatus` compares the applied set with the embedded set (pending / unknown / modified); a changed file (checksum differs) is `modified`: server, worker, `doctor` and `/ready` refuse to run, `migrate` refuses to touch the database. Policy: a modified migration is never "re-applied" or ignored; the binary that embeds a different text for an applied version is the wrong binary, or the file was edited after release — both are fixed by deploying the right binary (forward-only, ADR 0017). | `migrate::tests::a_changed_file_is_reported_and_blocks_migration`, `e2e migrate.rs` | unchanged |
| Next job immediately when one finishes | **Failed.** Batch barrier: one slow job held the other three slots idle; idle pickup waited for the 500 ms poll. | `one_slow_job_does_not_hold_back_the_rest_of_its_kind` timed out (0 of 30 events in 5 s); `pickup_latency` p50 394 ms, p95 502 ms | fixed (§1, §2): 30 events in 24–100 ms; p50 13 ms, p95 27–40 ms |
| Separate limits, fair sharing | **Failed.** One pool for every kind. | `stuck_error_processing_does_not_starve_event_processing`: 0 of 20 events in 5 s while 12 error jobs were stuck | fixed (§3): 20 events 12–31 ms after the last ingest; triage flood test added (13 events in 34–125 ms) |
| Maintenance does not stop processing | **Failed.** Maintenance ran in front of the claim. | `slow_maintenance_does_not_stop_event_processing`: 0 of 10 events in 5 s | fixed (§4): 10 events in 13–30 ms |
| Lease loss, heartbeat, retry | **Already sound.** A late worker's completion is refused by the CAS and its effects roll back. | `a_lost_lease_is_taken_over_and_the_late_worker_applies_nothing` passed; `sigkill_mid_job…` passed (recovery 2.2 s with a 2 s lease) | recovery interval configurable |
| Poison jobs | **Partly.** Dead-lettered after 8 attempts, but a panicking job was not recorded (its lease expired, `last_error` said `lease expired`), and a job that hangs kept its slot forever (the heartbeat kept its lease alive). | code reading; `a_hanging_job_is_abandoned…` added | fixed (§1): panics and timeouts are recorded attempts |
| Shutdown | **Partly.** In-flight jobs finished (passed), but a job outlasting the stop timeout kept the process alive and, after the SIGKILL, its lease for 120 s. | `sigterm_lets_the_job_in_flight_finish…` passed; `sigterm_past_the_grace_gives_the_job_back_and_exits` failed (no exit in 5 s) | fixed (§1): exit within the grace, job queued at once, attempt not counted |
| Dead-letter inspection, reason, re-run | **Failed.** A count only. | — | fixed (§5): API, CLI, idempotent re-run, `dead_at`, `reruns` |
| Dedup before quota; lost-ACK retry | **Failed.** The quota ran before dedup: a retry of stored events used the budget, was answered `rejected: quota_exceeded` and counted as dropped although stored — and pushed *new* events of the retry over the limit (real loss). | `lost_ack_duplicates_at_the_quota_boundary…`: `["duplicate", "rejected:quota_exceeded", "rejected:quota_exceeded"]` for (stored, stored, new) | fixed (§6) |
| DB outage during ingest | **Failed at the quota boundary.** A batch whose commit failed (503) had used its budget; the retry was dropped as over quota: the events were lost. Without a quota: sound (503, retry accepted). | `connection_lost_during_ingest…`: retry answered `rejected:quota_exceeded` ×3 | fixed (§6) |
| DB outage during processing | **Already sound.** Attempt rolled back, lease expired, applied once after the outage. | `a_database_outage_during_processing_and_ingest…` passed (2.1 s after restore) | unchanged |
| Restart / kill under load | **Already sound.** | `restarts_and_a_kill_under_continuous_ingest…` passed (120 events, 2 restarts + 1 SIGKILL) | unchanged |
| Hard kill and in-memory counters | Bounded, partly repaired (§8). | `flows::bucket_deltas_folded_in_memory_are_exact_across…a_hard_kill` | limit recorded precisely |
| Worker logic in the HTTP crate | The worker depends on `argus-server` for triage, causal linking and dependency statistics. | `crates/worker/Cargo.toml` | §9 |
| Multi-process quota | Per process, stated in a warning only. | — | made machine-readable; global design §7 |

## Decision

### 1. Every job runs under its lane's limits; failures are recorded attempts

A job's body runs in a task of its own under a per-lane time limit (`JobTimeouts`: event 5 min, symbolication 10 min,
alert 2 min, triage 30 min, background 15 min). A panic becomes a failed attempt with `job panicked: <message>`; a
timeout one with `timed out after N s (the <lane> lane's limit)`; both are retried with backoff and dead-lettered after
`max_attempts`. The abandoned attempt's transaction rolls back (its connection is pinged before it returns to the pool,
which flushes the rollback), and the lease CAS refuses it anyway. Limit: a symbolication running in `spawn_blocking`
cannot be interrupted; its thread runs to its end, the slot is free at once.

Shutdown: lanes stop claiming, jobs in flight get `shutdown_grace` (8 s, below Docker's 10 s stop timeout); what still
runs then is **given back** (`release_jobs`: queued now, attempt not counted, `FOR UPDATE SKIP LOCKED` so a job whose
own open transaction already wrote its completion is left to commit or to its lease) and the process exits.

### 2. Immediate pickup: a lane claims when a slot frees; `NOTIFY` wakes an idle lane

No batch barrier: each lane claims for its free slots whenever a job finishes, after a wake-up and after the poll
interval (kept as the fallback for delayed jobs and lost notifications). Ingest wakes the workers with
`pg_notify('argus_jobs', 'ingest')` **after** its commit, from a background task that coalesces bursts — not from a
trigger in the ingest transaction: a transaction that issued `NOTIFY` takes a cluster-wide lock during commit, which
would serialize every ingest commit. A lost notification (listener reconnecting, another writer) costs at most the
poll interval. The listener holds one pooled connection and reconnects by itself; after reconnecting it wakes every
lane once. A completed error job wakes the alert, triage and background lanes of its own process (it may have queued
work for them); other follow-up work (debounced evaluations, 30 s in production) is found by polling.

### 3. Lanes: reserved slots per kind of work

| Lane | Jobs | Slots (default, env) |
|---|---|---|
| `event` | `process_event` of every non-error kind | 4 (`ARGUS_WORKER_CONCURRENCY`) |
| `symbolication` | `process_event` of `error` / `crash` | 2 (`ARGUS_WORKER_SYMBOLICATION_CONCURRENCY`) |
| `alert` | `deliver_alert` | 2 (`ARGUS_WORKER_ALERT_CONCURRENCY`) |
| `triage` | `triage_issue` | 1 (`ARGUS_WORKER_TRIAGE_CONCURRENCY`) |
| `background` | everything else (release evaluation, monitors, causal links, flow sweeps, subject deletion) | 2 (`ARGUS_WORKER_BACKGROUND_CONCURRENCY`) |

The lane is a pure function of `(kind, payload.kind)`: SQL `argus_job_lane` (immutable) and `Lane::of` (Rust), kept
equal by `the_sql_and_rust_lane_mappings_agree`. The claim of one lane uses the expression index `jobs_claim_lane`, so
migration 0019 neither rewrites the table nor changes any insert site.

Fair sharing is **reservation, not borrowing**: a lane never uses another lane's idle slots. Borrowing would let a
slow lane occupy a slot exactly when its owner needs it — the starvation this exists to prevent. The cost is idle slots
when a lane has nothing to do (they cost nothing but a connection in the pool). Within a lane jobs run oldest-due first
across tenants; one tenant's flood delays other tenants' jobs **of the same lane** (open, §10). Slots of 0 leave a
lane to other worker processes (e.g. a dedicated symbolication worker). The pool must hold the slots plus three
connections (listener, heartbeats, housekeeping); the worker warns at start when it does not.

Bound (measured over 10 repetitions, §Measurements): with every symbolication slot stuck, 20 events were processed
12–31 ms after the last ingest; with six triage runs stuck in their model call, 10 events + 3 errors in 34–125 ms. The bound for
event processing is therefore independent of the other lanes: it is the event lane's own backlog.

A debounced evaluation (`evaluate_release`, `evaluate_release_monitoring`, `assess_priorities`) is queued again when
its queue flag looks lost, so a lane slower than that collects copies of one job. The first copy that runs removes
the others that are due (`jobs::absorb_copies`): one run answers all of them.

### 4. Maintenance beside the lanes, in bounded steps

Maintenance (partitions, retention, flow upkeep, temp files) and the housekeeping timers (lease recovery every
`recover_interval`, singleton re-arming, rollup flush) run as tasks of their own beside the lanes. Retention of the two
tables that grow with every event (`processing_ledger`, `sessions`) now deletes in steps of 5 000 rows per
transaction, like `event_dedup` and `error_events` before; the remaining per-tenant deletes are over small aggregate
tables. So a long maintenance neither stops processing nor holds a long transaction.

### 5. Dead letters: reason, inspection, safe re-run

`dead_at` and `reruns` (migration 0019) beside `last_error`. A project admin lists the project's dead jobs
(`GET /api/v1/projects/{p}/jobs/dead`) and re-runs one (`POST …/jobs/{id}/rerun`: 200, 409 `not_dead`, 404); an
operator uses `argus jobs stats | dead [--kind --tenant] | rerun <ids> | rerun --kind K` across the installation
(including tenant-wide jobs without a project). A re-run queues the job with a fresh attempt budget; it is idempotent
(only a job that is still dead changes) and safe (job effects are applied at most once: ledger, lease CAS). Audited as
`job.rerun`. Alert deliveries that ran out of attempts are terminal on the delivery row (ADR, `alert_deliveries`),
not in the dead letters; a re-send of those is not part of this change. Dashboard: a dead-letter view on the project
settings page reads the same two endpoints (backlog D / G15).

### 6. Ingest accounting: dedup before quota; a failed commit gives its budget back

When a project has a quota, ingest first looks up which event ids are already durable (`event_dedup`, one indexed
query per batch, only for projects with limits): those are answered `duplicate`, use no quota and are never counted
as dropped. Events the quota kept but that stored nothing new are refunded: all of them when the transaction failed
(503: the client retries), and the duplicates a concurrent request stored first. So a lost ACK and a database hiccup
cost no budget, and every `rejected: quota_exceeded` is an event that was not stored. Remaining imprecision: two
concurrent requests carrying the same new event may both be charged before either commits; the loser is refunded after
its commit, so the window is one request long and never drops an event that was stored.

### 7. Quota across processes

The limit is **per server process** (unchanged), now stated machine-readably in `GET …/settings/ingest`
(`data.enforcement`) and in the coverage of `GET …/stats/ingest-drops`: `scope: per_server_process`,
`window: wall_clock_minute`, `duplicates_use_quota: false`, `failed_commits_use_quota: false`. The Lite profile runs
one server, so the configured number is the real limit.

A global limit, designed but not built (it is only needed with several server processes, which no supported profile
runs): **leased budget chunks in Postgres.** A table `quota_windows (project_id, bucket, minute, granted)`; a process
that runs out of local budget takes a chunk (`UPDATE … SET granted = granted + c WHERE granted + c <= limit RETURNING`,
one row lock per chunk, not per event; `c` = max(1, limit / (4 × processes))), and spends it locally. At most
`processes × c` budget is stranded per minute in processes that stop receiving traffic, so the effective limit is
between `limit − stranded` and `limit`; a database outage falls back to the per-process limit (fail open, as the
settings cache does). No new infrastructure; cost one statement per chunk. Built when a multi-server profile is.

### 8. What a hard kill loses, and what is repaired

| Counter (in memory) | Lost on SIGKILL | Repaired | Not repaired |
|---|---|---|---|
| Events, jobs, effects | nothing (ACK after commit; effects with completion, CAS) | — | — |
| Worker: flow / performance bucket deltas (`flows::fold`) | ≤ `rollup_flush_interval` (1 s) per bucket of that process | run counters, error codes, duration histogram and sum of flow buckets two to four hours old: recomputed from `flow_runs` by maintenance (`flows::upkeep::heal`) | distinct session / subject counts of the lost interval (the runs do not record the crossing order); `perf_buckets` (no per-sample rows) |
| Server: drop counters (`quota`) | ≤ 10 s (`FLUSH_INTERVAL`) of `ingest_drops` | — (dropped events are by definition not stored; each was answered `rejected` to its client) | the count of drops of that interval |
| Server: release traffic (`traffic`) | ≤ `release_traffic_interval` per scope of `release_scopes` traffic counters | — | that interval's traffic (a denominator; verdicts are statistical over hours) |
| Worker: jobs in flight | nothing; leased until `lease` + `recover_interval` | re-run by another worker | — |

No write-ahead is added: each would put back the per-event write the folds exist to remove (ADR 0007, 0013). A sound
repair for `perf_buckets` would recompute an hour from the stored span / vital events (they are kept for the timeline
retention); it needs to know which hours a hard kill touched (a clean-stop marker per worker run). Sized below.

### 9. Application logic out of the HTTP crate

The worker imported three pieces of application logic from `argus-server`: causal linking
(`causal::link::examine` with the graph, rules and loader under it), the dependency context
(`dependencies::examine::fold_stats`, `examine::examine`, `model`) and the triage job
(`triage::{TriageRuntime, run_job, request_automatic}`). The first two moved, unchanged, into a crate of their own,
`argus-analysis` (no HTTP; `argus-server` re-exports the modules under their old paths, so no caller changed);
the worker imports them from there. **Triage did not move**: its evidence tools *are* the read API
(`triage::evidence` calls the query, insight, causal, commits, flags, flows and dependency envelopes of the HTTP
crate), so moving it means either moving that read layer or inverting it (an evidence-source trait the server
implements and the binary injects, `WorkerConfig::triage` changing type, six test call sites). Sized in §10. Until
then the worker crate still links `argus-server`, for those three triage calls only.

### 10. Open

- Tenant fairness inside a lane (one tenant's flood delays another's jobs of the same lane): round-robin by tenant
  in the claim (`DISTINCT ON (tenant_id)` first pass) — about a day with a starvation test per tenant.
- Hard-kill detection for repair: a `worker_runs` row per process (start, clean stop); maintenance recomputes
  `perf_buckets` of the hours of an unclean stop from the stored events — about two days.
- Global quota (§7) — about two days with a multi-process test, when a multi-server profile exists.
- Triage out of `argus-server` (§9): an `EvidenceSource` trait in a new `argus-triage` crate (engine, provider,
  Anthropic client, output checks, settings, job), implemented by the server's read layer and injected by `argus`
  and the e2e harness; `WorkerConfig::triage` becomes that crate's runtime; the doc-facts check reads the moved
  `tool_specs()` / `PROMPT_VERSION` paths — one to two days, behaviour-preserving, with the triage e2e suite as the
  guard.
- Infrastructure errors (lost connection) still count as attempts: a flapping database can use up a job's attempts
  (8, ≈ 10 min of backoff). During a full outage nothing is claimed, so nothing dies.

## Measurements

See `docs/STATUS.md` "G11" (Apple M2, 16 GB, Postgres 18.3 on loopback with `fsync=off`, debug build; ranges are the
minimum and maximum of 10 repetitions of the suite, which failed 0 times in 10). The waits poll every 10 ms, so every
latency carries up to 10 ms of measurement step.

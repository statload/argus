-- Job metrics per lane and kind (docs/adr/0027).
--
-- A job row is deleted when it completes, so what a job waited and how long it ran is gone with
-- it. Workers fold those numbers in memory and write one row per (minute, project, lane, kind)
-- they saw, adding their deltas (`n = n + excluded.n`): a few upserts per flush interval, never a
-- write per job. A hard kill loses at most one flush interval of these counters, never a job.
--
-- `kind` is the job kind; `process_event` jobs carry the event kind (`process_event:span`), so the
-- cost of each kind of traffic is visible. Durations are milliseconds; the histograms count jobs
-- per bucket of `argus_storage_postgres::job_metrics::BOUNDS_MS` (upper bounds, the last bucket is
-- open), so percentiles are read as "at most the bucket's bound".
--
-- Like `jobs`, an infrastructure table without row level security: workers write it for every
-- tenant and the operator reads it across the installation (`argus jobs metrics`, `/metrics`,
-- `argus capacity`). It holds counts and durations only. The API reads it only for one project,
-- with tenant and project in the WHERE clause, and only for an admin of that project.

CREATE TABLE job_metrics (
  bucket        timestamptz NOT NULL,          -- start of the minute (worker clock)
  tenant_id     uuid NOT NULL,
  project_id    uuid,                          -- NULL: a tenant-wide job (monitor evaluation, …)
  lane          text NOT NULL,
  kind          text NOT NULL,
  started       bigint NOT NULL DEFAULT 0,     -- attempts a worker ran to an outcome (a give-back at shutdown is none)
  completed     bigint NOT NULL DEFAULT 0,
  failed        bigint NOT NULL DEFAULT 0,     -- failed attempts, timeouts and panics included
  timed_out     bigint NOT NULL DEFAULT 0,
  panicked      bigint NOT NULL DEFAULT 0,
  lease_lost    bigint NOT NULL DEFAULT 0,     -- completion refused: the lease was no longer ours
  lease_expired bigint NOT NULL DEFAULT 0,     -- recovered after its worker died or hung
  dead          bigint NOT NULL DEFAULT 0,     -- dead-lettered
  wait_ms_sum   double precision NOT NULL DEFAULT 0,  -- due → claimed
  wait_ms_max   double precision NOT NULL DEFAULT 0,
  wait_hist     bigint[] NOT NULL,
  run_ms_sum    double precision NOT NULL DEFAULT 0,  -- claimed → finished (completed or failed)
  run_ms_max    double precision NOT NULL DEFAULT 0,
  run_hist      bigint[] NOT NULL
);
-- No foreign keys: a worker's flush must not fail because a project was deleted while its jobs
-- ran (the flush would be retried forever), and the rows hold no data of a project beyond counts.
-- They leave with the retention of the timeline (maintenance).
CREATE UNIQUE INDEX job_metrics_key ON job_metrics (bucket, tenant_id, COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid), lane, kind);
CREATE INDEX job_metrics_project ON job_metrics (project_id, bucket) WHERE project_id IS NOT NULL;

GRANT SELECT, INSERT, UPDATE, DELETE ON job_metrics TO argus_app;

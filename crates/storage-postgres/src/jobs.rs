//! Postgres lease queue (RFC §11).
//!
//! * claim: short transaction, `FOR UPDATE SKIP LOCKED`, writes lease owner/expiry, commits.
//!   No row lock is held while the job runs.
//! * completion / failure are compare-and-swap on `(lease_owner, lease_version)`: a worker whose
//!   lease expired and was re-claimed cannot complete someone else's attempt.
//! * the jobs table is deliberately not tenant-RLS'd: workers are trusted infrastructure and
//!   re-enter the job's tenant with `Db::tenant_tx` before touching tenant data.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Db, Result, Tx};

pub const KIND_PROCESS_EVENT: &str = "process_event";
pub const KIND_REPROCESS_ARTIFACTS: &str = "reprocess_artifacts";
pub const KIND_DELETE_SUBJECT: &str = "delete_subject";
pub const KIND_DELIVER_ALERT: &str = "deliver_alert";
/// Per-tenant singleton (unique index `jobs_monitor_evaluator`) that re-queues itself.
pub const KIND_EVALUATE_MONITORS: &str = "evaluate_monitors";
/// Debounced re-evaluation of one release's regression verdicts (docs/adr/0007).
pub const KIND_EVALUATE_RELEASE: &str = "evaluate_release";
/// One budgeted triage run for one issue (docs/adr/0008). Payload: `{ "run_id": … }`.
pub const KIND_TRIAGE_ISSUE: &str = "triage_issue";

/// `NOTIFY` channel workers listen on (docs/adr/0019 §2). The payload names a lane, or
/// [`WAKE_INGEST`] for "ingest committed events" (the event and symbolication lanes).
pub const WAKE_CHANNEL: &str = "argus_jobs";
pub const WAKE_INGEST: &str = "ingest";

/// The slots a job runs in (docs/adr/0019 §3). A pure function of the job; the SQL function
/// `argus_job_lane` (migration 0019) is the same mapping and the claim of one lane uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    /// Processing of every event that is not an error or crash.
    Event,
    /// Processing of errors and crashes: symbolication (CPU, artifacts) and grouping.
    Symbolication,
    /// Alert delivery: network calls to webhooks, Slack, SMTP.
    Alert,
    /// One budgeted triage run: model calls that take minutes.
    Triage,
    /// Release evaluation, monitors, causal links, flow sweeps, subject deletion, the rest.
    Background,
}

impl Lane {
    pub const ALL: [Lane; 5] = [Lane::Event, Lane::Symbolication, Lane::Alert, Lane::Triage, Lane::Background];

    pub fn as_str(self) -> &'static str {
        match self {
            Lane::Event => "event",
            Lane::Symbolication => "symbolication",
            Lane::Alert => "alert",
            Lane::Triage => "triage",
            Lane::Background => "background",
        }
    }

    pub fn parse(s: &str) -> Option<Lane> {
        Lane::ALL.into_iter().find(|l| l.as_str() == s)
    }

    pub fn of(kind: &str, payload: &Value) -> Lane {
        match kind {
            KIND_PROCESS_EVENT if matches!(payload.get("kind").and_then(Value::as_str), Some("error" | "crash")) => Lane::Symbolication,
            KIND_PROCESS_EVENT => Lane::Event,
            KIND_DELIVER_ALERT => Lane::Alert,
            KIND_TRIAGE_ISSUE => Lane::Triage,
            _ => Lane::Background,
        }
    }

    /// Lanes a `NOTIFY` payload wakes (an unknown or empty payload wakes every lane).
    pub fn woken_by(payload: &str) -> Vec<Lane> {
        match payload {
            WAKE_INGEST => vec![Lane::Event, Lane::Symbolication],
            other => Lane::parse(other).map(|l| vec![l]).unwrap_or_else(|| Lane::ALL.to_vec()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: i64,
    pub tenant_id: Uuid,
    pub project_id: Option<Uuid>,
    pub kind: String,
    pub payload: Value,
    pub attempts: i32,
    pub max_attempts: i32,
    pub lease_version: i64,
    /// Milliseconds from when the job was due (`run_at`) to this claim (docs/adr/0027).
    pub wait_ms: f64,
}

/// A job found with an expired lease and queued again (or dead-lettered).
#[derive(Debug, Clone)]
pub struct RecoveredJob {
    pub tenant_id: Uuid,
    pub project_id: Option<Uuid>,
    pub kind: String,
    pub payload: Value,
    pub dead: bool,
}

#[derive(Debug, Clone, Default)]
pub struct QueueStats {
    pub queued: i64,
    pub running: i64,
    pub dead: i64,
    pub oldest_queued_age_secs: Option<f64>,
}

/// [`QueueStats`] of one lane.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LaneStats {
    pub lane: Lane,
    pub queued: i64,
    /// Queued and due: waiting for a slot right now.
    pub due: i64,
    pub running: i64,
    pub dead: i64,
    pub oldest_due_age_secs: Option<f64>,
}

/// A dead-lettered job, as an operator or a project admin inspects it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeadJob {
    pub id: i64,
    pub tenant_id: Uuid,
    pub project_id: Option<Uuid>,
    pub kind: String,
    pub lane: Lane,
    /// Ids only (event, run, delivery, request): what the job was about.
    pub payload: Value,
    pub attempts: i32,
    pub max_attempts: i32,
    /// The error of the last attempt (`lease expired` when the worker died running it).
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    /// `None` for jobs dead-lettered before migration 0019.
    pub dead_at: Option<DateTime<Utc>>,
    pub reruns: i32,
}

/// What a re-run request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Rerun {
    /// Was dead; queued again now with a fresh attempt budget.
    Queued,
    /// Not dead (queued or running already: a second request, or someone else re-ran it).
    NotDead,
    /// No such job in this scope (never existed, completed, or removed by retention).
    Missing,
}

fn dead_job(r: &sqlx::postgres::PgRow) -> DeadJob {
    let kind: String = r.get("kind");
    let payload: Value = r.get("payload");
    DeadJob {
        id: r.get("id"),
        tenant_id: r.get("tenant_id"),
        project_id: r.get("project_id"),
        lane: Lane::of(&kind, &payload),
        kind,
        payload,
        attempts: r.get("attempts"),
        max_attempts: r.get("max_attempts"),
        last_error: r.get("last_error"),
        created_at: r.get("created_at"),
        dead_at: r.get("dead_at"),
        reruns: r.get("reruns"),
    }
}

fn job_of(r: &sqlx::postgres::PgRow) -> Job {
    Job {
        id: r.get("id"),
        tenant_id: r.get("tenant_id"),
        project_id: r.get("project_id"),
        kind: r.get("kind"),
        payload: r.get("payload"),
        attempts: r.get("attempts"),
        max_attempts: r.get("max_attempts"),
        lease_version: r.get("lease_version"),
        wait_ms: r.try_get::<Option<f64>, _>("wait_ms").ok().flatten().unwrap_or(0.0),
    }
}

pub async fn enqueue(tx: &mut Tx, tenant_id: Uuid, project_id: Option<Uuid>, kind: &str, payload: Value, run_at: Option<DateTime<Utc>>) -> Result<i64> {
    let row = sqlx::query("INSERT INTO jobs (tenant_id, project_id, kind, payload, run_at) VALUES ($1, $2, $3, $4, COALESCE($5, now())) RETURNING id")
        .bind(tenant_id)
        .bind(project_id)
        .bind(kind)
        .bind(payload)
        .bind(run_at)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row.get("id"))
}

impl Db {
    pub async fn claim_jobs(&self, owner: &str, limit: i64, lease_secs: f64) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"
            WITH picked AS (
              SELECT id FROM jobs
              WHERE state = 'queued' AND run_at <= now()
              ORDER BY run_at, id
              LIMIT $2
              FOR UPDATE SKIP LOCKED
            )
            UPDATE jobs j
            SET state = 'running', lease_owner = $1,
                lease_expires_at = now() + make_interval(secs => $3),
                lease_version = j.lease_version + 1, attempts = j.attempts + 1
            FROM picked WHERE j.id = picked.id
            RETURNING j.id, j.tenant_id, j.project_id, j.kind, j.payload, j.attempts, j.max_attempts, j.lease_version,
                      (extract(epoch FROM clock_timestamp() - j.run_at) * 1000)::float8 AS wait_ms
            "#,
        )
        .bind(owner)
        .bind(limit)
        .bind(lease_secs)
        .fetch_all(self.pool())
        .await?;
        let mut jobs: Vec<Job> = rows.iter().map(job_of).collect();
        jobs.sort_by_key(|j| j.id);
        Ok(jobs)
    }

    /// [`Db::claim_jobs`] for one lane (index `jobs_claim_lane`): oldest due first.
    pub async fn claim_lane(&self, owner: &str, lane: Lane, limit: i64, lease_secs: f64) -> Result<Vec<Job>> {
        let rows = sqlx::query(
            r#"
            WITH picked AS (
              SELECT id FROM jobs
              WHERE state = 'queued' AND argus_job_lane(kind, payload) = $4 AND run_at <= now()
              ORDER BY run_at, id
              LIMIT $2
              FOR UPDATE SKIP LOCKED
            )
            UPDATE jobs j
            SET state = 'running', lease_owner = $1,
                lease_expires_at = now() + make_interval(secs => $3),
                lease_version = j.lease_version + 1, attempts = j.attempts + 1
            FROM picked WHERE j.id = picked.id
            RETURNING j.id, j.tenant_id, j.project_id, j.kind, j.payload, j.attempts, j.max_attempts, j.lease_version,
                      (extract(epoch FROM clock_timestamp() - j.run_at) * 1000)::float8 AS wait_ms
            "#,
        )
        .bind(owner)
        .bind(limit)
        .bind(lease_secs)
        .bind(lane.as_str())
        .fetch_all(self.pool())
        .await?;
        let mut jobs: Vec<Job> = rows.iter().map(job_of).collect();
        jobs.sort_by_key(|j| j.id);
        Ok(jobs)
    }

    /// A stopping worker gives back the jobs it still holds: queued again at once, the
    /// interrupted attempt not counted, so another worker takes them without waiting for the
    /// lease to expire. A job whose row is locked is skipped: its own transaction has already
    /// written the completion and commits or rolls back with the process; after a rollback the
    /// lease expires as after a crash. Returns the jobs given back.
    pub async fn release_jobs(&self, owner: &str) -> Result<u64> {
        let n = sqlx::query(
            r#"
            UPDATE jobs SET state = 'queued', run_at = now(), lease_owner = NULL, lease_expires_at = NULL,
                            attempts = GREATEST(attempts - 1, 0)
            WHERE id IN (SELECT id FROM jobs WHERE state = 'running' AND lease_owner = $1 FOR UPDATE SKIP LOCKED)
            "#,
        )
        .bind(owner)
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(n)
    }

    /// `NOTIFY` the workers (outside any data transaction, see docs/adr/0019 §2).
    pub async fn wake_workers(&self, payload: &str) -> Result<()> {
        sqlx::query("SELECT pg_notify($1, $2)").bind(WAKE_CHANNEL).bind(payload).execute(self.pool()).await?;
        Ok(())
    }

    /// A listener on [`WAKE_CHANNEL`]. It holds one pooled connection and reconnects by itself.
    pub async fn job_listener(&self) -> Result<sqlx::postgres::PgListener> {
        let mut l = sqlx::postgres::PgListener::connect_with(self.pool()).await?;
        l.listen(WAKE_CHANNEL).await?;
        Ok(l)
    }

    /// Dead-lettered jobs, newest first. `tenant` / `project` narrow the scope (an API caller
    /// always passes both); `None` is the operator's view of the whole installation.
    pub async fn dead_jobs(&self, tenant: Option<Uuid>, project: Option<Uuid>, kind: Option<&str>, limit: i64) -> Result<Vec<DeadJob>> {
        let rows = sqlx::query(
            r#"
            SELECT id, tenant_id, project_id, kind, payload, attempts, max_attempts, last_error, created_at, dead_at, reruns
            FROM jobs
            WHERE state = 'dead' AND ($1::uuid IS NULL OR tenant_id = $1) AND ($2::uuid IS NULL OR project_id = $2)
              AND ($3::text IS NULL OR kind = $3)
            ORDER BY COALESCE(dead_at, created_at) DESC, id DESC
            LIMIT $4
            "#,
        )
        .bind(tenant)
        .bind(project)
        .bind(kind)
        .bind(limit)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.iter().map(dead_job).collect())
    }

    /// Re-runs one dead job: queued now with a fresh attempt budget. Safe to repeat: only a job
    /// that is still dead changes, so a double click or two operators queue it once; and every
    /// job's effects are idempotent (ledger, lease CAS), so a re-run applies nothing twice.
    /// `last_error` is kept until the next attempt replaces it.
    pub async fn rerun_dead_job(&self, id: i64, tenant: Option<Uuid>, project: Option<Uuid>) -> Result<Rerun> {
        let row = sqlx::query(
            r#"
            WITH target AS (
              SELECT id, state FROM jobs
              WHERE id = $1 AND ($2::uuid IS NULL OR tenant_id = $2) AND ($3::uuid IS NULL OR project_id = $3)
              FOR UPDATE
            ), queued AS (
              UPDATE jobs j SET state = 'queued', run_at = now(), attempts = 0, dead_at = NULL, reruns = j.reruns + 1
              FROM target t WHERE j.id = t.id AND t.state = 'dead'
              RETURNING j.kind, j.payload
            )
            SELECT (SELECT state FROM target) AS before, (SELECT argus_job_lane(kind, payload) FROM queued) AS lane
            "#,
        )
        .bind(id)
        .bind(tenant)
        .bind(project)
        .fetch_one(self.pool())
        .await?;
        let before: Option<String> = row.get("before");
        let lane: Option<String> = row.get("lane");
        Ok(match (before.as_deref(), lane) {
            (None, _) => Rerun::Missing,
            (Some("dead"), Some(lane)) => {
                // Best effort: without it the workers find the job by polling.
                let _ = self.wake_workers(&lane).await;
                Rerun::Queued
            }
            _ => Rerun::NotDead,
        })
    }

    /// Re-runs every dead job of `kind` in the scope (a kind is required: a blanket re-run of
    /// everything is not offered). Returns how many were queued.
    pub async fn rerun_dead_jobs_of_kind(&self, kind: &str, tenant: Option<Uuid>, project: Option<Uuid>) -> Result<u64> {
        let n = sqlx::query(
            r#"
            UPDATE jobs SET state = 'queued', run_at = now(), attempts = 0, dead_at = NULL, reruns = reruns + 1
            WHERE state = 'dead' AND kind = $1 AND ($2::uuid IS NULL OR tenant_id = $2) AND ($3::uuid IS NULL OR project_id = $3)
            "#,
        )
        .bind(kind)
        .bind(tenant)
        .bind(project)
        .execute(self.pool())
        .await?
        .rows_affected();
        if n > 0 {
            let _ = self.wake_workers("").await;
        }
        Ok(n)
    }

    /// Queue depth per lane (all five, zeros included).
    pub async fn lane_stats(&self) -> Result<Vec<LaneStats>> {
        self.lane_stats_of(None).await
    }

    /// [`Self::lane_stats`] of one project's jobs only (`(tenant, project)`), or of the installation.
    pub async fn lane_stats_of(&self, project: Option<(Uuid, Uuid)>) -> Result<Vec<LaneStats>> {
        let rows = sqlx::query(
            r#"
            SELECT argus_job_lane(kind, payload) AS lane,
                   count(*) FILTER (WHERE state = 'queued') AS queued,
                   count(*) FILTER (WHERE state = 'queued' AND run_at <= now()) AS due,
                   count(*) FILTER (WHERE state = 'running') AS running,
                   count(*) FILTER (WHERE state = 'dead') AS dead,
                   extract(epoch FROM now() - min(run_at) FILTER (WHERE state = 'queued' AND run_at <= now()))::float8 AS oldest
            FROM jobs WHERE ($1::uuid IS NULL OR (tenant_id = $1 AND project_id = $2)) GROUP BY 1
            "#,
        )
        .bind(project.map(|p| p.0))
        .bind(project.map(|p| p.1))
        .fetch_all(self.pool())
        .await?;
        Ok(Lane::ALL
            .into_iter()
            .map(|lane| match rows.iter().find(|r| r.get::<String, _>("lane") == lane.as_str()) {
                Some(r) => LaneStats {
                    lane,
                    queued: r.get("queued"),
                    due: r.get("due"),
                    running: r.get("running"),
                    dead: r.get("dead"),
                    oldest_due_age_secs: r.get("oldest"),
                },
                None => LaneStats { lane, queued: 0, due: 0, running: 0, dead: 0, oldest_due_age_secs: None },
            })
            .collect())
    }

    /// Extends the lease. Returns false when the lease was lost.
    pub async fn heartbeat_job(&self, job: &Job, owner: &str, lease_secs: f64) -> Result<bool> {
        let n = sqlx::query(
            "UPDATE jobs SET lease_expires_at = now() + make_interval(secs => $4)
             WHERE id = $1 AND state = 'running' AND lease_owner = $2 AND lease_version = $3",
        )
        .bind(job.id)
        .bind(owner)
        .bind(job.lease_version)
        .bind(lease_secs)
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    /// Records a failed attempt: re-queues with backoff, or dead-letters after `max_attempts`.
    /// Returns false when the lease was no longer ours (someone else owns the outcome).
    pub async fn fail_job(&self, job: &Job, owner: &str, error: &str, retry_in_secs: f64) -> Result<bool> {
        Ok(self.fail_job_state(job, owner, error, retry_in_secs).await?.is_some())
    }

    /// [`Db::fail_job`], telling what became of the job: `Some(true)` dead-lettered,
    /// `Some(false)` queued again, `None` the lease was no longer ours.
    pub async fn fail_job_state(&self, job: &Job, owner: &str, error: &str, retry_in_secs: f64) -> Result<Option<bool>> {
        let row = sqlx::query(
            r#"
            UPDATE jobs SET
              state = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'queued' END,
              dead_at = CASE WHEN attempts >= max_attempts THEN now() END,
              run_at = now() + make_interval(secs => $5),
              lease_owner = NULL, lease_expires_at = NULL, last_error = left($4, 2000)
            WHERE id = $1 AND state = 'running' AND lease_owner = $2 AND lease_version = $3
            RETURNING state = 'dead' AS dead
            "#,
        )
        .bind(job.id)
        .bind(owner)
        .bind(job.lease_version)
        .bind(error)
        .bind(retry_in_secs)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(|r| r.get("dead")))
    }

    /// Re-queues (or dead-letters) jobs whose worker died mid-flight. Returns how many.
    pub async fn recover_stale_jobs(&self) -> Result<u64> {
        Ok(self.recover_stale_jobs_detailed().await?.len() as u64)
    }

    /// [`Db::recover_stale_jobs`], returning each job recovered (for the job metrics).
    pub async fn recover_stale_jobs_detailed(&self) -> Result<Vec<RecoveredJob>> {
        let rows = sqlx::query(
            r#"
            UPDATE jobs SET
              state = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'queued' END,
              dead_at = CASE WHEN attempts >= max_attempts THEN now() END,
              run_at = now(), lease_owner = NULL, lease_expires_at = NULL,
              last_error = COALESCE(last_error, 'lease expired')
            WHERE state = 'running' AND lease_expires_at < now()
            RETURNING tenant_id, project_id, kind, payload, state = 'dead' AS dead
            "#,
        )
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .map(|r| RecoveredJob {
                tenant_id: r.get("tenant_id"),
                project_id: r.get("project_id"),
                kind: r.get("kind"),
                payload: r.get("payload"),
                dead: r.get("dead"),
            })
            .collect())
    }

    pub async fn queue_stats(&self) -> Result<QueueStats> {
        let r = sqlx::query(
            r#"
            SELECT count(*) FILTER (WHERE state = 'queued') AS queued,
                   count(*) FILTER (WHERE state = 'running') AS running,
                   count(*) FILTER (WHERE state = 'dead') AS dead,
                   extract(epoch FROM now() - min(run_at) FILTER (WHERE state = 'queued' AND run_at <= now()))::float8 AS oldest
            FROM jobs
            "#,
        )
        .fetch_one(self.pool())
        .await?;
        Ok(QueueStats { queued: r.get("queued"), running: r.get("running"), dead: r.get("dead"), oldest_queued_age_secs: r.get("oldest") })
    }

    /// [`QueueStats`] of one project's jobs. What a project's own credentials may see: the
    /// deployment-wide numbers would tell every tenant how busy the others are.
    pub async fn project_queue_stats(&self, tenant_id: Uuid, project_id: Uuid) -> Result<QueueStats> {
        let r = sqlx::query(
            r#"
            SELECT count(*) FILTER (WHERE state = 'queued') AS queued,
                   count(*) FILTER (WHERE state = 'running') AS running,
                   count(*) FILTER (WHERE state = 'dead') AS dead,
                   extract(epoch FROM now() - min(run_at) FILTER (WHERE state = 'queued' AND run_at <= now()))::float8 AS oldest
            FROM jobs WHERE tenant_id = $1 AND project_id = $2
            "#,
        )
        .bind(tenant_id)
        .bind(project_id)
        .fetch_one(self.pool())
        .await?;
        Ok(QueueStats { queued: r.get("queued"), running: r.get("running"), dead: r.get("dead"), oldest_queued_age_secs: r.get("oldest") })
    }
}

/// Removes the queued jobs that ask for exactly what `job` is about to do: same kind, project
/// and payload, already due. Returns how many.
///
/// The debounced evaluations are queued again when their queue flag looks lost
/// (`LOST_AFTER_SECS`), so a queue slower than that collects copies of one job, and each copy
/// would repeat the whole evaluation. Call it in the transaction that re-opens the flag, after
/// re-opening it and before the run reads anything: what queued these copies has committed and
/// is read by this run; what commits later queues a job of its own.
pub async fn absorb_copies(tx: &mut Tx, job: &Job) -> Result<u64> {
    let n = sqlx::query(
        "DELETE FROM jobs WHERE id IN (
           SELECT id FROM jobs
           WHERE state = 'queued' AND run_at <= now() AND tenant_id = $1 AND project_id = $2 AND kind = $3 AND payload = $4 AND id <> $5
           FOR UPDATE SKIP LOCKED)",
    )
    .bind(job.tenant_id)
    .bind(job.project_id)
    .bind(&job.kind)
    .bind(&job.payload)
    .bind(job.id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if n > 0 {
        tracing::info!(kind = %job.kind, copies = n, "queued copies of a job were absorbed by this run");
    }
    Ok(n)
}

/// Completes a job inside the same transaction as its effects, so "effects committed" and "job
/// gone" are atomic. Returns false (and the caller must roll back) if the lease was lost.
pub async fn complete_in_tx(tx: &mut Tx, job: &Job, owner: &str) -> Result<bool> {
    let n = sqlx::query("DELETE FROM jobs WHERE id = $1 AND state = 'running' AND lease_owner = $2 AND lease_version = $3")
        .bind(job.id)
        .bind(owner)
        .bind(job.lease_version)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    Ok(n == 1)
}

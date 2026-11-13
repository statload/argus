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
}

#[derive(Debug, Clone, Default)]
pub struct QueueStats {
    pub queued: i64,
    pub running: i64,
    pub dead: i64,
    pub oldest_queued_age_secs: Option<f64>,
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
            RETURNING j.id, j.tenant_id, j.project_id, j.kind, j.payload, j.attempts, j.max_attempts, j.lease_version
            "#,
        )
        .bind(owner)
        .bind(limit)
        .bind(lease_secs)
        .fetch_all(self.pool())
        .await?;
        let mut jobs: Vec<Job> = rows
            .iter()
            .map(|r| Job {
                id: r.get("id"),
                tenant_id: r.get("tenant_id"),
                project_id: r.get("project_id"),
                kind: r.get("kind"),
                payload: r.get("payload"),
                attempts: r.get("attempts"),
                max_attempts: r.get("max_attempts"),
                lease_version: r.get("lease_version"),
            })
            .collect();
        jobs.sort_by_key(|j| j.id);
        Ok(jobs)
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
        let n = sqlx::query(
            r#"
            UPDATE jobs SET
              state = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'queued' END,
              run_at = now() + make_interval(secs => $5),
              lease_owner = NULL, lease_expires_at = NULL, last_error = left($4, 2000)
            WHERE id = $1 AND state = 'running' AND lease_owner = $2 AND lease_version = $3
            "#,
        )
        .bind(job.id)
        .bind(owner)
        .bind(job.lease_version)
        .bind(error)
        .bind(retry_in_secs)
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(n == 1)
    }

    /// Re-queues (or dead-letters) jobs whose worker died mid-flight.
    pub async fn recover_stale_jobs(&self) -> Result<u64> {
        let n = sqlx::query(
            r#"
            UPDATE jobs SET
              state = CASE WHEN attempts >= max_attempts THEN 'dead' ELSE 'queued' END,
              run_at = now(), lease_owner = NULL, lease_expires_at = NULL,
              last_error = COALESCE(last_error, 'lease expired')
            WHERE state = 'running' AND lease_expires_at < now()
            "#,
        )
        .execute(self.pool())
        .await?
        .rows_affected();
        Ok(n)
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

//! Reproduction runs (docs/adr/0040, migration 0035): what a runner reported and the verdict.

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

/// Runs listed per issue.
pub const MAX_RUNS_LISTED: i64 = 50;
/// Queued "run again" requests a project may have at once.
pub const MAX_QUEUED: i64 = 10;

const RUN_JSON: &str = "jsonb_build_object(
    'id', r.id, 'issue_id', r.issue_id, 'state', r.state, 'purpose', r.purpose, 'status', r.status, 'base_url', r.base_url,
    'build', r.build, 'test_sha256', r.test_sha256, 'fix_attempt_id', r.fix_attempt_id, 'evidence', r.evidence, 'outcome', r.outcome,
    'requested_by', r.requested_by, 'reported_by', r.reported_by, 'created_at', r.created_at, 'finished_at', r.finished_at)";

pub struct NewRun<'a> {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub issue_id: Uuid,
    pub purpose: &'a str,
    pub base_url: Option<&'a str>,
    pub build: &'a Value,
    pub test_sha256: Option<&'a str>,
    pub fix_attempt_id: Option<Uuid>,
}

/// What a runner's report decided.
pub struct Verdict<'a> {
    pub status: &'a str,
    pub evidence: &'a Value,
    pub outcome: &'a Value,
    pub reported_by: &'a str,
}

/// A finished run: the verdict and what it rests on.
pub async fn insert_done(tx: &mut Tx, run: &NewRun<'_>, v: &Verdict<'_>) -> Result<Value> {
    let sql = format!(
        "WITH r AS (INSERT INTO repro_runs (id, tenant_id, project_id, issue_id, state, purpose, status, base_url, build, test_sha256, fix_attempt_id,
                                            evidence, outcome, reported_by, finished_at)
                    VALUES ($1, $2, $3, $4, 'done', $5, $6, $7, $8, $9, $10, $11, $12, $13, now()) RETURNING *)
         SELECT {RUN_JSON} FROM r"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run.id)
        .bind(run.tenant_id)
        .bind(run.project_id)
        .bind(run.issue_id)
        .bind(run.purpose)
        .bind(v.status)
        .bind(run.base_url)
        .bind(run.build)
        .bind(run.test_sha256)
        .bind(run.fix_attempt_id)
        .bind(v.evidence)
        .bind(v.outcome)
        .bind(v.reported_by)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row.get(0))
}

/// A "run again" request: queued until a runner reports it. `None` when the project already has
/// [`MAX_QUEUED`] waiting.
pub async fn insert_queued(tx: &mut Tx, run: &NewRun<'_>, requested_by: &str) -> Result<Option<Value>> {
    let waiting: i64 =
        sqlx::query_scalar("SELECT count(*) FROM repro_runs WHERE project_id = $1 AND state = 'queued'").bind(run.project_id).fetch_one(&mut **tx).await?;
    if waiting >= MAX_QUEUED {
        return Ok(None);
    }
    let sql = format!(
        "WITH r AS (INSERT INTO repro_runs (id, tenant_id, project_id, issue_id, state, purpose, base_url, build, requested_by)
                    VALUES ($1, $2, $3, $4, 'queued', $5, $6, $7, $8) RETURNING *)
         SELECT {RUN_JSON} FROM r"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run.id)
        .bind(run.tenant_id)
        .bind(run.project_id)
        .bind(run.issue_id)
        .bind(run.purpose)
        .bind(run.base_url)
        .bind(run.build)
        .bind(requested_by)
        .fetch_one(&mut **tx)
        .await?;
    Ok(Some(row.get(0)))
}

/// Completes a queued request of `issue_id` with a runner's report (its build and test digest:
/// `run`'s; the request keeps its id, purpose and base URL). `None` when it is not queued (any more).
pub async fn complete_queued(tx: &mut Tx, request_id: Uuid, run: &NewRun<'_>, v: &Verdict<'_>) -> Result<Option<Value>> {
    let sql = format!(
        "WITH r AS (UPDATE repro_runs SET state = 'done', status = $4, build = $5, test_sha256 = $6, evidence = $7, outcome = $8, reported_by = $9, finished_at = now()
                    WHERE project_id = $1 AND issue_id = $2 AND id = $3 AND state = 'queued' RETURNING *)
         SELECT {RUN_JSON} FROM r"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run.project_id)
        .bind(run.issue_id)
        .bind(request_id)
        .bind(v.status)
        .bind(run.build)
        .bind(run.test_sha256)
        .bind(v.evidence)
        .bind(v.outcome)
        .bind(v.reported_by)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// Runs of an issue (and of issues merged into it), newest first.
pub async fn list(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {RUN_JSON} FROM repro_runs r
         WHERE r.project_id = $1 AND r.issue_id IN (SELECT m.id FROM issues m WHERE m.project_id = $1 AND (m.id = $2 OR m.merged_into = $2))
         ORDER BY r.created_at DESC, r.id DESC LIMIT $3"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).bind(MAX_RUNS_LISTED).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Queued requests of a project, oldest first (what a runner picks up).
pub async fn queued(tx: &mut Tx, project_id: Uuid) -> Result<Vec<Value>> {
    let sql = format!("SELECT {RUN_JSON} FROM repro_runs r WHERE r.project_id = $1 AND r.state = 'queued' ORDER BY r.created_at, r.id LIMIT $2");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(MAX_QUEUED).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

pub async fn get(tx: &mut Tx, project_id: Uuid, id: Uuid) -> Result<Option<Value>> {
    let sql = format!("SELECT {RUN_JSON} FROM repro_runs r WHERE r.project_id = $1 AND r.id = $2");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(id).fetch_optional(&mut **tx).await?;
    Ok(row.map(|r| r.get(0)))
}

/// The fingerprints the issue (or an issue merged into it) is known by: `(hash, grouping version, components)`.
pub async fn issue_fingerprints(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Vec<(String, i32, Value)>> {
    let rows = sqlx::query(
        "SELECT f.fingerprint, f.grouping_version, f.components FROM issue_fingerprints f JOIN issues i ON i.id = f.issue_id
         WHERE f.project_id = $1 AND (i.id = $2 OR i.merged_into = $2) ORDER BY f.created_at",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
}

/// The issue a fingerprint belongs to (through merges), with its short id.
pub async fn issue_of_fingerprint(tx: &mut Tx, project_id: Uuid, hash: &str) -> Result<Option<(Uuid, i64)>> {
    let row = sqlx::query(
        "SELECT t.id, t.short_id FROM issue_fingerprints f JOIN issues i ON i.id = f.issue_id JOIN issues t ON t.id = COALESCE(i.merged_into, i.id)
         WHERE f.project_id = $1 AND f.fingerprint = $2",
    )
    .bind(project_id)
    .bind(hash)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

/// The grouping version the issue's events were grouped with (its newest fingerprint's).
pub async fn issue_grouping_version(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<i32>> {
    Ok(sqlx::query_scalar(
        "SELECT f.grouping_version FROM issue_fingerprints f JOIN issues i ON i.id = f.issue_id
         WHERE f.project_id = $1 AND (i.id = $2 OR i.merged_into = $2) ORDER BY f.grouping_version DESC, f.created_at DESC LIMIT 1",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Error and crash events of the project in these traces received since `since`, with the issue
/// each was grouped into (`None` while the worker has not grouped it yet): a backend failure a
/// reproduction run caused, as the backend's own SDK reported it.
pub async fn errors_in_traces(
    tx: &mut Tx,
    project_id: Uuid,
    traces: &[String],
    since: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<(Uuid, Option<(Uuid, i64)>)>> {
    if traces.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT e.event_id, t.id, t.short_id FROM events e
         LEFT JOIN issue_occurrences o ON o.project_id = e.project_id AND o.event_id = e.event_id
         LEFT JOIN issues i ON i.id = o.issue_id
         LEFT JOIN issues t ON t.id = COALESCE(i.merged_into, i.id)
         WHERE e.project_id = $1 AND e.trace_id = ANY($2) AND e.kind IN ('error', 'crash') AND e.received_at >= $3
         ORDER BY e.received_at LIMIT 20",
    )
    .bind(project_id)
    .bind(traces)
    .bind(since)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get::<Option<Uuid>, _>(1).zip(r.get::<Option<i64>, _>(2)))).collect())
}

/// Events a backend (any runtime but a browser or an app) reported in these traces since `since`:
/// whether the build under test reports to Argus at all.
pub async fn backend_events_in_traces(tx: &mut Tx, project_id: Uuid, traces: &[String], since: chrono::DateTime<chrono::Utc>) -> Result<i64> {
    if traces.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT 1 FROM events e WHERE e.project_id = $1 AND e.trace_id = ANY($2) AND e.received_at >= $3
                                AND COALESCE(e.platform, '') NOT IN ('web', 'ios', 'android') LIMIT 1000) x",
    )
    .bind(project_id)
    .bind(traces)
    .bind(since)
    .fetch_one(&mut **tx)
    .await?)
}

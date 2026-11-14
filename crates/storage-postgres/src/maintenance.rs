//! Retention, partition management and subject deletion.

use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use crate::{Db, Result, Tx};

#[derive(Debug, Clone, Copy)]
pub struct Retention {
    pub timeline_days: i64,
    pub error_days: i64,
    pub aggregate_days: i64,
    pub tombstone_days: i64,
}

impl Default for Retention {
    fn default() -> Self {
        // RFC §14 starting points. Tombstones outlive the dedup/retry window so a late offline
        // upload cannot re-create a deleted subject.
        Retention { timeline_days: 14, error_days: 30, aggregate_days: 90, tombstone_days: 30 }
    }
}

#[derive(Debug, Default, Clone)]
pub struct CleanupReport {
    pub dropped_partitions: Vec<String>,
    pub dedup_rows: u64,
    pub error_events: u64,
    pub sessions: u64,
    pub ledger_rows: u64,
    /// Canaries, their arrivals and stored release checks (docs/adr/0038 "Retention").
    pub monitoring: crate::monitoring::Removed,
}

impl Db {
    pub async fn ensure_event_partitions(&self) -> Result<i32> {
        let r = sqlx::query("SELECT argus_ensure_event_partitions(4) AS n").fetch_one(self.pool()).await?;
        Ok(r.get("n"))
    }

    /// Global (cross-tenant) part of retention: whole-partition drops and control tables.
    pub async fn retention_global(&self, retention: Retention, now: DateTime<Utc>) -> Result<Vec<String>> {
        let cutoff = now - Duration::days(retention.timeline_days);
        let r = sqlx::query("SELECT argus_drop_event_partitions($1) AS dropped").bind(cutoff).fetch_one(self.pool()).await?;
        sqlx::query("DELETE FROM user_sessions WHERE expires_at < now()").execute(self.pool()).await?;
        sqlx::query("DELETE FROM jobs WHERE state = 'dead' AND created_at < now() - interval '30 days'").execute(self.pool()).await?;
        Ok(r.get("dropped"))
    }

    /// Tenant-scoped retention in bounded batches (keeps vacuum and lock pressure small).
    pub async fn retention_tenant(&self, tenant_id: Uuid, retention: Retention, now: DateTime<Utc>) -> Result<CleanupReport> {
        let mut report = CleanupReport::default();
        const BATCH: i64 = 5000;
        loop {
            let mut tx = self.tenant_tx(tenant_id).await?;
            let n = sqlx::query("DELETE FROM event_dedup WHERE ctid IN (SELECT ctid FROM event_dedup WHERE expires_at < $1 LIMIT $2)")
                .bind(now)
                .bind(BATCH)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            tx.commit().await?;
            report.dedup_rows += n;
            if n < BATCH as u64 {
                break;
            }
        }
        let error_cutoff = now - Duration::days(retention.error_days);
        loop {
            let mut tx = self.tenant_tx(tenant_id).await?;
            let n = sqlx::query("DELETE FROM error_events WHERE ctid IN (SELECT ctid FROM error_events WHERE received_at < $1 LIMIT $2)")
                .bind(error_cutoff)
                .bind(BATCH)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            sqlx::query("DELETE FROM issue_occurrences WHERE ctid IN (SELECT ctid FROM issue_occurrences WHERE received_at < $1 LIMIT $2)")
                .bind(error_cutoff)
                .bind(BATCH)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            report.error_events += n;
            if n < BATCH as u64 {
                break;
            }
        }
        // The two tables that grow with every event: deleted in bounded steps of their own, like
        // the ones above, so no step holds locks or a snapshot for long (docs/adr/0019 §4).
        // The ledger must outlive every retry/replay path of the events it guards.
        report.ledger_rows = self
            .delete_in_steps(
                tenant_id,
                "DELETE FROM processing_ledger WHERE ctid IN (SELECT ctid FROM processing_ledger WHERE completed_at < $1 LIMIT $2)",
                error_cutoff - Duration::days(1),
                BATCH,
            )
            .await?;
        report.sessions = self
            .delete_in_steps(
                tenant_id,
                "DELETE FROM sessions WHERE ctid IN (SELECT ctid FROM sessions WHERE last_seen_at < $1 LIMIT $2)",
                now - Duration::days(retention.aggregate_days),
                BATCH,
            )
            .await?;
        let mut tx = self.tenant_tx(tenant_id).await?;
        // Release rollups are aggregates without identities: kept as long as the session aggregate.
        for table in ["release_issues", "release_scopes"] {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE last_seen_at < $1")))
                .bind(now - Duration::days(retention.aggregate_days))
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM subject_tombstones WHERE expires_at < $1").bind(now).execute(&mut *tx).await?;
        // Drop counters describe the timeline's gaps; they are kept exactly as long as the timeline.
        crate::quota::delete_drops_before(&mut tx, now - Duration::days(retention.timeline_days)).await?;
        crate::diagnosis::delete_rejections_before(&mut tx, now - Duration::days(retention.timeline_days)).await?;
        // The sample rates an error's coverage is judged with: kept as long as the errors.
        crate::quota::delete_settings_history_before(&mut tx, error_cutoff).await?;
        // Per-issue sampled counts and budget usage (docs/adr/0041): as long as the errors.
        crate::noise::delete_before(&mut tx, error_cutoff).await?;
        // Triage results quote evidence: gone with the errors. The cost rows stay as long as the aggregates.
        crate::triage::clear_results_before(&mut tx, error_cutoff).await?;
        crate::triage::delete_runs_before(&mut tx, now - Duration::days(retention.aggregate_days)).await?;
        // Flood counters name subjects and describe the errors they held: gone with the errors.
        crate::flood::delete_before(&mut tx, error_cutoff).await?;
        // Causal links name error events: gone with the errors.
        crate::causal::delete_before(&mut tx, error_cutoff).await?;
        // Dependency calls found for an error go with it; their baseline is kept as long as the timeline.
        crate::dependencies::delete_before(&mut tx, error_cutoff, now - Duration::days(retention.timeline_days)).await?;
        // The 5-minute windows of the dependency alerts and the inspection view: two days.
        crate::dependencies::delete_windows_before(&mut tx, now).await?;
        // Commit data of a release lives as long as the release's rollups (and at least as long
        // after its upload, for a build whose events have not arrived yet).
        crate::commits::delete_expired(&mut tx, now - Duration::days(retention.aggregate_days)).await?;
        // Flag exposure is an aggregate of sessions: kept as long as the session aggregate.
        crate::flags::delete_before(&mut tx, now - Duration::days(retention.aggregate_days)).await?;
        // Flow runs carry session and subject ids: gone with the errors they are joined with.
        // Flow, performance and traffic rollups are aggregates: kept as long as the release rollups.
        crate::flows::delete_expired(&mut tx, error_cutoff, now - Duration::days(retention.aggregate_days)).await?;
        // Outcome instances carry session and subject ids (30 days); their buckets are aggregates.
        crate::outcomes::retention(&mut tx, now).await?;
        // Canaries go with their error events; a release's stored check with the timeline it was
        // judged on, except each app's newest (the next release's baseline) (docs/adr/0038).
        report.monitoring = crate::monitoring::retention(&mut tx, error_cutoff, now - Duration::days(retention.timeline_days)).await?;
        tx.commit().await?;
        Ok(report)
    }
}

impl Db {
    /// Runs `sql` (`$1` the cutoff, `$2` the step size) in its own transaction until a step
    /// deletes fewer rows than the step size. Returns the rows deleted.
    async fn delete_in_steps(&self, tenant_id: Uuid, sql: &'static str, cutoff: DateTime<Utc>, step: i64) -> Result<u64> {
        let mut total = 0;
        loop {
            let mut tx = self.tenant_tx(tenant_id).await?;
            let n = sqlx::query(sql).bind(cutoff).bind(step).execute(&mut *tx).await?.rows_affected();
            tx.commit().await?;
            total += n;
            if n < step as u64 {
                return Ok(total);
            }
        }
    }
}

/// Seed of the per-subject deletion lock (`pg_advisory_xact_lock(hashtextextended(key, seed))`),
/// distinct from the other advisory locks so their keys never meet.
pub const SUBJECT_LOCK_SEED: i64 = 0x5d17;

/// Key of a subject's deletion lock: ingest holds it shared from its tombstone check to its
/// commit, a deletion request takes it exclusive while it writes the tombstone.
pub fn subject_lock_key(project_id: Uuid, subject_id: &str) -> String {
    format!("{project_id}:{subject_id}")
}

/// Registers a deletion request + tombstone. The heavy delete runs in the worker.
///
/// Waits for every ingest transaction that is storing events of this subject: otherwise a
/// batch that checked before the tombstone existed could commit after the deletion job ran, and
/// the person's events would stay.
pub async fn request_subject_deletion(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    subject_id: &str,
    requested_by: &str,
    tombstone_days: i64,
) -> Result<Uuid> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, $2))")
        .bind(subject_lock_key(project_id, subject_id))
        .bind(SUBJECT_LOCK_SEED)
        .execute(&mut **tx)
        .await?;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO subject_tombstones (tenant_id, project_id, subject_id, expires_at)
         VALUES ($1, $2, $3, now() + make_interval(days => $4))
         ON CONFLICT (project_id, subject_id) DO UPDATE SET expires_at = EXCLUDED.expires_at",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(subject_id)
    .bind(tombstone_days as i32)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO deletion_requests (id, tenant_id, project_id, subject_id, requested_by) VALUES ($1, $2, $3, $4, $5)")
        .bind(id)
        .bind(tenant_id)
        .bind(project_id)
        .bind(subject_id)
        .bind(requested_by)
        .execute(&mut **tx)
        .await?;
    Ok(id)
}

/// What a deletion cannot undo, stated in its request's answer and its recorded detail.
pub const ALREADY_SENT: &str = "Alert messages already delivered (Slack, e-mail, webhooks) cannot be recalled: they may name the subject or quote an issue title of theirs. The copies Argus stores are cleaned.";

/// Deletes everything attributable to a subject: its events, the full timeline of its sessions
/// (events in those sessions without a subject id are still that person's activity), error
/// projections and occurrences. Issue counters are reconciled from the ledger afterwards.
pub async fn delete_subject(tx: &mut Tx, project_id: Uuid, request_id: Uuid, subject_id: &str) -> Result<serde_json::Value> {
    let sessions: Vec<Uuid> = sqlx::query("SELECT session_id FROM sessions WHERE project_id = $1 AND subject_id = $2")
        .bind(project_id)
        .bind(subject_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|r| r.get("session_id"))
        .collect();

    // Error projections first: processing holds an error event's row lock from its re-read to
    // its commit, so this waits for an event being processed right now, and every statement
    // below (a new snapshot each) then sees the occurrence that processing committed. A
    // processing job that starts later finds its error event gone and changes nothing.
    sqlx::query("SELECT 1 FROM error_events WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3)) FOR UPDATE")
        .bind(project_id)
        .bind(subject_id)
        .bind(&sessions)
        .execute(&mut **tx)
        .await?;
    // What the subject's events gave their issues (titles, culprits, fingerprints): read before
    // they go, cleaned from the issue-level text below (docs/adr/0034 §2).
    let texts = crate::subject_text::collect(tx, project_id, subject_id, &sessions).await?;
    let errors = sqlx::query("DELETE FROM error_events WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3))")
        .bind(project_id)
        .bind(subject_id)
        .bind(&sessions)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    let events = sqlx::query("DELETE FROM events WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3))")
        .bind(project_id)
        .bind(subject_id)
        .bind(&sessions)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    // The per-release rollups lose exactly what the ledger loses, in the same statement.
    let affected: Vec<Uuid> = sqlx::query(
        r#"
        WITH gone AS (
          DELETE FROM issue_occurrences WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3))
          RETURNING issue_id, release, environment, platform, session_id
        ), per_release AS (
          SELECT issue_id, release, COALESCE(environment, '') AS environment, COALESCE(platform, '') AS platform,
                 count(*) AS occurrences, count(DISTINCT session_id) AS sessions
          FROM gone WHERE release IS NOT NULL GROUP BY 1, 2, 3, 4
        ), rolled AS (
          UPDATE release_issues ri SET
            occurrences = GREATEST(ri.occurrences - p.occurrences, 0),
            sessions = GREATEST(ri.sessions - p.sessions, 0)
          FROM per_release p
          WHERE ri.project_id = $1 AND ri.environment = p.environment AND ri.platform = p.platform
            AND ri.release = p.release AND ri.issue_id = p.issue_id
        )
        SELECT issue_id FROM gone
        "#,
    )
    .bind(project_id)
    .bind(subject_id)
    .bind(&sessions)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| r.get("issue_id"))
    .collect();
    let forgotten: Vec<(Option<String>, Option<String>, Option<String>)> =
        sqlx::query("DELETE FROM sessions WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3)) RETURNING release, environment, platform")
            .bind(project_id)
            .bind(subject_id)
            .bind(&sessions)
            .fetch_all(&mut **tx)
            .await?
            .iter()
            .map(|r| (r.get("release"), r.get("environment"), r.get("platform")))
            .collect();
    crate::regressions::forget_sessions(tx, project_id, &forgotten).await?;
    // Flow runs and per-actor flow counters name the subject and its sessions. After the session
    // and release-scope rows: that is the order event processing takes them in (see `flows.rs`).
    crate::flows::forget_subject(tx, project_id, subject_id, &sessions).await?;
    // Outcome instances name the subject and its sessions too (docs/adr/0039).
    crate::outcomes::forget_subject(tx, project_id, subject_id, &sessions).await?;
    // A triage result may quote this subject's events.
    let triage_results = crate::triage::clear_results_for_issues(tx, project_id, &affected).await?;
    crate::causal::forget_deleted_occurrences(tx, project_id, &affected).await?;
    crate::dependencies::forget_deleted_occurrences(tx, project_id, &affected).await?;
    if !affected.is_empty() {
        sqlx::query(
            "UPDATE issues i SET occurrence_count = (SELECT count(*) FROM issue_occurrences o WHERE o.project_id = i.project_id AND o.issue_id = i.id)
             WHERE i.id = ANY($1)",
        )
        .bind(&affected)
        .execute(&mut **tx)
        .await?;
    }
    // The subject's own flood counters; its id in stored flood alerts goes with the text below.
    let flood_rows = crate::flood::forget_subject(tx, project_id, subject_id).await?;
    let cleaned = crate::subject_text::clean(tx, project_id, &texts, &affected).await?;
    let detail = json!({ "events": events, "error_events": errors, "sessions": sessions.len(), "issues_touched": affected.len(),
                         "triage_results_removed": triage_results, "flood_rows_removed": flood_rows, "issue_text": cleaned,
                         "already_sent": ALREADY_SENT });
    sqlx::query("UPDATE deletion_requests SET state = 'completed', completed_at = now(), detail = $2 WHERE id = $1")
        .bind(request_id)
        .bind(&detail)
        .execute(&mut **tx)
        .await?;
    Ok(detail)
}

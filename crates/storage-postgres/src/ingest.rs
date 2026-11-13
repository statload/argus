//! Durable ingest: event + dedup + (error projection) + processing job in ONE transaction.
//! The caller ACKs only after `commit` returns.
//!
//! Release traffic (`release_scopes`) is a separate statement, [`add_scope_traffic`]: every
//! batch of a release updates the same row, so the caller decides how often to write it
//! (docs/adr/0007, "Ingest and the scope row").

use argus_domain::limits::DEDUP_RETENTION_DAYS;
use argus_domain::validate::Prepared;
use argus_domain::wire::EventKind;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

use crate::{Result, Tx};

/// Subjects in `candidates` that have an active deletion tombstone for the project.
///
/// Takes the subjects' deletion locks (shared) for the rest of the ingest transaction first: a
/// deletion request for one of them waits until this batch is committed, so the deletion job
/// that follows the request sees, and deletes, what this batch stores; and a batch that comes
/// after a request sees its tombstone (see `maintenance::request_subject_deletion`).
pub async fn tombstoned_subjects(tx: &mut Tx, project_id: Uuid, candidates: &[String]) -> Result<HashSet<String>> {
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    let mut sorted: Vec<&String> = candidates.iter().collect();
    sorted.sort();
    sorted.dedup();
    for subject in sorted {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, $2))")
            .bind(crate::maintenance::subject_lock_key(project_id, subject))
            .bind(crate::maintenance::SUBJECT_LOCK_SEED)
            .execute(&mut **tx)
            .await?;
    }
    let rows = sqlx::query("SELECT subject_id FROM subject_tombstones WHERE project_id = $1 AND subject_id = ANY($2) AND expires_at > now()")
        .bind(project_id)
        .bind(candidates)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| r.get("subject_id")).collect())
}

/// Event ids among `candidates` that are already durable for the project (`event_dedup`): a
/// retry after a lost ACK. Looked up before the quota, so such a retry is answered `duplicate`
/// and uses none of the budget (docs/adr/0019 §6).
pub async fn already_stored(tx: &mut Tx, project_id: Uuid, candidates: &[Uuid]) -> Result<HashSet<Uuid>> {
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    let rows = sqlx::query("SELECT event_id FROM event_dedup WHERE project_id = $1 AND event_id = ANY($2)")
        .bind(project_id)
        .bind(candidates)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| r.get("event_id")).collect())
}

fn row_of(p: &Prepared) -> Value {
    let e = &p.event;
    json!({
        "event_id": e.event_id,
        "occurred_at": p.occurred_at,
        "kind": e.kind.as_str(),
        "name": e.name,
        "level": e.level,
        "session_id": e.session_id,
        "runtime_id": e.runtime_id,
        "sequence": e.sequence,
        "process_run_id": e.process_run_id,
        "operation_id": e.operation_id,
        "subject_id": e.subject_id,
        "trace_id": e.trace_id,
        "span_id": e.span_id,
        "parent_span_id": e.parent_span_id,
        "request_id": e.request_id,
        "release": e.release,
        "environment": e.environment,
        "platform": e.platform,
        "artifact_set_id": e.artifact_set_id,
        "duration_ms": e.duration_ms,
        "outcome": e.outcome,
        "error_code": e.error_code,
        "payload": p.payload,
    })
}

/// Inserts the batch. Returns the ids that were newly accepted; every other id in `events` was
/// already durable (duplicate). `events` must not contain the same `event_id` twice.
///
/// A retry after a lost ACK hits `event_dedup` and creates no second event, error row or job:
/// the unique conflict keeps the first received/routing information.
pub async fn insert_batch(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, received_at: DateTime<Utc>, events: &[Prepared]) -> Result<HashSet<Uuid>> {
    if events.is_empty() {
        return Ok(HashSet::new());
    }
    let rows = Value::Array(events.iter().map(row_of).collect());
    let accepted = sqlx::query(
        r#"
        WITH input AS (
          SELECT * FROM jsonb_to_recordset($3::jsonb) AS x(
            event_id uuid, occurred_at timestamptz, kind text, name text, level text,
            session_id uuid, runtime_id uuid, sequence bigint, process_run_id uuid, operation_id uuid,
            subject_id text, trace_id text, span_id text, parent_span_id text, request_id text,
            release text, environment text, platform text, artifact_set_id text,
            duration_ms double precision, outcome text, error_code text, payload jsonb)
        ), fresh AS (
          INSERT INTO event_dedup (tenant_id, project_id, event_id, first_received_at, expires_at)
          SELECT $1, $2, event_id, $4, $4 + make_interval(days => $5) FROM input
          ON CONFLICT DO NOTHING
          RETURNING event_id
        ), ins_events AS (
          INSERT INTO events (
            tenant_id, project_id, event_id, received_at, occurred_at, kind, name, level,
            session_id, runtime_id, sequence, process_run_id, operation_id, subject_id,
            trace_id, span_id, parent_span_id, request_id, release, environment, platform,
            artifact_set_id, duration_ms, outcome, error_code, payload)
          SELECT $1, $2, i.event_id, $4, i.occurred_at, i.kind, i.name, i.level,
            i.session_id, i.runtime_id, i.sequence, i.process_run_id, i.operation_id, i.subject_id,
            i.trace_id, i.span_id, i.parent_span_id, i.request_id, i.release, i.environment, i.platform,
            i.artifact_set_id, i.duration_ms, i.outcome, i.error_code, i.payload
          FROM input i JOIN fresh f USING (event_id)
        ), ins_errors AS (
          INSERT INTO error_events (
            tenant_id, project_id, event_id, received_at, occurred_at, kind, session_id, subject_id,
            trace_id, release, environment, platform, artifact_set_id, payload)
          SELECT $1, $2, i.event_id, $4, i.occurred_at, i.kind, i.session_id, i.subject_id,
            i.trace_id, i.release, i.environment, i.platform, i.artifact_set_id, i.payload
          FROM input i JOIN fresh f USING (event_id)
          WHERE i.kind IN ('error', 'crash')
        ), ins_jobs AS (
          INSERT INTO jobs (tenant_id, project_id, kind, payload)
          SELECT $1, $2, 'process_event',
                 jsonb_build_object('event_id', i.event_id, 'received_at', $4::timestamptz, 'kind', i.kind)
          FROM input i JOIN fresh f USING (event_id)
        )
        SELECT event_id FROM fresh
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(rows)
    .bind(received_at)
    .bind(DEDUP_RETENTION_DAYS as i32)
    .fetch_all(&mut **tx)
    .await?;
    Ok(accepted.iter().map(|r| r.get("event_id")).collect())
}

/// What ingest adds to one `release_scopes` row: release order (`first_seen_at`) and traffic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeTraffic {
    /// `""` when the events name none, like the table.
    pub environment: String,
    pub platform: String,
    pub release: String,
    /// Stored non-error telemetry. Errors, crashes and health reports are not traffic.
    pub events: i64,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

impl ScopeTraffic {
    /// Folds a later observation of the same scope into this one.
    pub fn merge(&mut self, other: &ScopeTraffic) {
        self.events += other.events;
        self.first_seen_at = self.first_seen_at.min(other.first_seen_at);
        self.last_seen_at = self.last_seen_at.max(other.last_seen_at);
    }
}

/// Release traffic of the newly accepted events of a batch (duplicates were counted when they
/// were first accepted), one entry per scope, in the order the rows are locked.
/// A scope whose events are all errors still gets an entry: it must exist and be ordered.
pub fn scope_traffic(events: &[Prepared], accepted: &HashSet<Uuid>, received_at: DateTime<Utc>) -> Vec<ScopeTraffic> {
    let mut scopes: BTreeMap<(&str, &str, &str), i64> = BTreeMap::new();
    for p in events {
        let e = &p.event;
        let Some(release) = e.release.as_deref() else { continue };
        if !accepted.contains(&e.event_id) {
            continue;
        }
        let traffic = !matches!(e.kind, EventKind::Error | EventKind::Crash | EventKind::Health);
        *scopes.entry((e.environment.as_deref().unwrap_or(""), e.platform.as_deref().unwrap_or(""), release)).or_insert(0) += i64::from(traffic);
    }
    scopes
        .into_iter()
        .map(|((environment, platform, release), events)| ScopeTraffic {
            environment: environment.into(),
            platform: platform.into(),
            release: release.into(),
            events,
            first_seen_at: received_at,
            last_seen_at: received_at,
        })
        .collect()
}

/// Adds traffic to the project's scope rows, creating them on first sight: one statement,
/// never one per event. Rows are taken in key order, so two writers that touch the same rows
/// lock them in the same order.
///
/// The row lock is held until the caller commits; concurrent writers of the same scope wait
/// for that commit. Callers on the ingest path therefore do not call this for every batch.
pub async fn add_scope_traffic(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, traffic: &[ScopeTraffic]) -> Result<()> {
    if traffic.is_empty() {
        return Ok(());
    }
    let mut sorted: Vec<&ScopeTraffic> = traffic.iter().collect();
    sorted.sort_by(|a, b| (&a.environment, &a.platform, &a.release).cmp(&(&b.environment, &b.platform, &b.release)));
    let column = |f: fn(&ScopeTraffic) -> &str| sorted.iter().map(|t| f(t).to_string()).collect::<Vec<_>>();
    sqlx::query(
        r#"
        INSERT INTO release_scopes AS rs (tenant_id, project_id, environment, platform, release, first_seen_at, last_seen_at, events)
        SELECT $1, $2, t.environment, t.platform, t.release, t.first_seen_at, t.last_seen_at, t.events
        FROM unnest($3::text[], $4::text[], $5::text[], $6::timestamptz[], $7::timestamptz[], $8::bigint[])
             WITH ORDINALITY AS t(environment, platform, release, first_seen_at, last_seen_at, events, n)
        ORDER BY t.n
        ON CONFLICT (project_id, environment, platform, release) DO UPDATE SET
          events = rs.events + EXCLUDED.events,
          first_seen_at = LEAST(rs.first_seen_at, EXCLUDED.first_seen_at),
          last_seen_at = GREATEST(rs.last_seen_at, EXCLUDED.last_seen_at)
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(column(|t| &t.environment))
    .bind(column(|t| &t.platform))
    .bind(column(|t| &t.release))
    .bind(sorted.iter().map(|t| t.first_seen_at).collect::<Vec<_>>())
    .bind(sorted.iter().map(|t| t.last_seen_at).collect::<Vec<_>>())
    .bind(sorted.iter().map(|t| t.events).collect::<Vec<_>>())
    .execute(&mut **tx)
    .await?;
    // The same traffic per hour, written exactly as often: a release's adoption over time
    // (docs/adr/0013). Same rows in the same order, so no new lock order.
    crate::flows::add_event_traffic(tx, tenant_id, project_id, &sorted).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(kind: &str, release: Option<&str>, environment: Option<&str>) -> Prepared {
        let event = serde_json::from_value(json!({ "event_id": Uuid::now_v7(), "kind": kind, "occurred_at": "2026-11-12T10:00:00Z",
                                                   "release": release, "environment": environment, "platform": "ios" }))
        .unwrap();
        Prepared { event, payload: Value::Null, occurred_at: Utc::now(), stats: Default::default() }
    }

    #[test]
    fn scope_traffic_counts_accepted_telemetry_per_scope_in_lock_order() {
        let events = vec![
            prepared("domain", Some("app@2"), Some("production")),
            prepared("network", Some("app@1"), Some("production")),
            prepared("session", Some("app@1"), Some("production")),
            // Not traffic, but the release was seen: the scope still gets its row.
            prepared("error", Some("app@1"), Some("production")),
            prepared("crash", Some("app@3"), None),
            prepared("health", Some("app@3"), None),
            // No release: belongs to no scope.
            prepared("domain", None, Some("production")),
            // A duplicate (not in `accepted`) was counted when it was first stored.
            prepared("domain", Some("app@1"), Some("production")),
        ];
        let accepted: HashSet<Uuid> = events[..7].iter().map(|p| p.event.event_id).collect();
        let at = Utc::now();
        let got: Vec<(String, String, String, i64)> =
            scope_traffic(&events, &accepted, at).into_iter().map(|t| (t.environment, t.platform, t.release, t.events)).collect();
        let row = |env: &str, release: &str, n| (env.to_string(), "ios".to_string(), release.to_string(), n);
        assert_eq!(got, [row("", "app@3", 0), row("production", "app@1", 2), row("production", "app@2", 1)]);
        assert!(scope_traffic(&events, &accepted, at).iter().all(|t| t.first_seen_at == at && t.last_seen_at == at));
        assert!(scope_traffic(&events, &HashSet::new(), at).is_empty());
    }
}

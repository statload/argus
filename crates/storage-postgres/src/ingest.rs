//! Durable ingest: event + dedup + (error projection) + processing job + release traffic in ONE
//! transaction.
//! The caller ACKs only after `commit` returns.

use argus_domain::limits::DEDUP_RETENTION_DAYS;
use argus_domain::validate::Prepared;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashSet;
use uuid::Uuid;

use crate::{Result, Tx};

/// Subjects in `candidates` that have an active deletion tombstone for the project.
pub async fn tombstoned_subjects(tx: &mut Tx, project_id: Uuid, candidates: &[String]) -> Result<HashSet<String>> {
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    let rows = sqlx::query("SELECT subject_id FROM subject_tombstones WHERE project_id = $1 AND subject_id = ANY($2) AND expires_at > now()")
        .bind(project_id)
        .bind(candidates)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| r.get("subject_id")).collect())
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
        ), ins_scopes AS (
          -- Release order and traffic per environment + platform (docs/adr/0007): one upsert per
          -- batch and scope, never one per event. Ordered, so two batches that touch the same
          -- rows lock them in the same order.
          INSERT INTO release_scopes AS rs (tenant_id, project_id, environment, platform, release, first_seen_at, last_seen_at, events)
          SELECT $1, $2, g.environment, g.platform, g.release, $4, $4, g.events
          FROM (SELECT COALESCE(i.environment, '') AS environment, COALESCE(i.platform, '') AS platform, i.release,
                       count(*) FILTER (WHERE i.kind NOT IN ('error', 'crash', 'health')) AS events
                FROM input i JOIN fresh f USING (event_id)
                WHERE i.release IS NOT NULL
                GROUP BY 1, 2, 3 ORDER BY 1, 2, 3) g
          ON CONFLICT (project_id, environment, platform, release) DO UPDATE SET
            events = rs.events + EXCLUDED.events,
            first_seen_at = LEAST(rs.first_seen_at, EXCLUDED.first_seen_at),
            last_seen_at = GREATEST(rs.last_seen_at, EXCLUDED.last_seen_at)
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

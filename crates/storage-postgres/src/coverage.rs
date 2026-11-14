//! Reads behind the coverage model and the reproduction recipe (docs/adr/0014).
//!
//! Same rules as `query`: tenant-scoped by RLS, project predicate on every statement, bounded
//! by time or key, hard row limits. Rows are shaped as JSON in SQL.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::query::TIMELINE_EVENT_JSON;
use crate::{Result, Tx};

/// Most events of one session a coverage assessment or a recipe looks at.
pub const MAX_TAIL: i64 = 300;
const MAX_HEALTH_RUNTIMES: i64 = 5;
const MAX_ERROR_FACTS: i64 = 64;
/// Newest occurrences of an issue searched for distinct sessions.
const SESSION_SEARCH_OCCURRENCES: i64 = 200;

/// The NEWEST `limit` events of a session at or before `upto`, returned oldest first, and
/// whether older ones exist. `query::session_timeline` pages forward from the start of a
/// session; what leads to a failure is the end of it.
pub async fn session_tail(
    tx: &mut Tx,
    project_id: Uuid,
    session_id: Uuid,
    since: DateTime<Utc>,
    upto: Option<DateTime<Utc>>,
    limit: i64,
) -> Result<(Vec<Value>, bool)> {
    let limit = limit.clamp(1, MAX_TAIL);
    let sql = format!(
        r#"
        SELECT {TIMELINE_EVENT_JSON} || jsonb_build_object('identified', e.subject_id IS NOT NULL)
        FROM events e
        WHERE e.project_id = $1 AND e.session_id = $2 AND e.received_at >= $3
          AND ($4::timestamptz IS NULL OR e.occurred_at <= $4)
        ORDER BY e.occurred_at DESC, e.event_id DESC
        LIMIT $5
        "#
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(session_id).bind(since).bind(upto).bind(limit + 1).fetch_all(&mut **tx).await?;
    let more = rows.len() as i64 > limit;
    let mut events: Vec<Value> = rows.iter().take(limit as usize).map(|r| r.get(0)).collect();
    events.reverse();
    Ok((events, more))
}

/// The project's reproduction map (`projects.settings.repro`, docs/adr/0036), if one was set.
pub async fn repro_map(tx: &mut Tx, project_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query("SELECT settings -> 'repro' AS s FROM projects WHERE id = $1").bind(project_id).fetch_optional(&mut **tx).await?;
    Ok(row.and_then(|r| r.get::<Option<Value>, _>("s")).filter(|v| !v.is_null()))
}

pub async fn set_repro_map(tx: &mut Tx, project_id: Uuid, map: &Value) -> Result<()> {
    sqlx::query("UPDATE projects SET settings = jsonb_set(settings, '{repro}', $2, true) WHERE id = $1").bind(project_id).bind(map).execute(&mut **tx).await?;
    Ok(())
}

/// Events of a session the timeline still holds, counted up to `cap` (the session summary's
/// `event_count` minus this is what retention has taken).
pub async fn session_stored_events(tx: &mut Tx, project_id: Uuid, session_id: Uuid, cap: i64) -> Result<i64> {
    let row = sqlx::query("SELECT count(*) FROM (SELECT 1 FROM events e WHERE e.project_id = $1 AND e.session_id = $2 LIMIT $3) x")
        .bind(project_id)
        .bind(session_id)
        .bind(cap)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row.get(0))
}

/// The newest `sdk.health` report of each runtime that is the given runtime or reported inside
/// the given session, with how many reports that runtime sent. Drop counters in a report are
/// cumulative since the runtime started, so the newest report is the runtime's total.
pub async fn health_reports(tx: &mut Tx, project_id: Uuid, runtime_id: Option<Uuid>, session_id: Option<Uuid>, since: DateTime<Utc>) -> Result<Vec<Value>> {
    if runtime_id.is_none() && session_id.is_none() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        r#"
        SELECT x.v FROM (
          SELECT DISTINCT ON (e.runtime_id)
                 jsonb_build_object('runtime_id', e.runtime_id, 'occurred_at', e.occurred_at, 'received_at', e.received_at,
                                    'platform', e.platform, 'release', e.release, 'event_id', e.event_id,
                                    'attributes', CASE WHEN jsonb_typeof(e.payload -> 'attributes') = 'object' THEN e.payload -> 'attributes' ELSE '{}'::jsonb END,
                                    'reports', count(*) OVER (PARTITION BY e.runtime_id)) AS v,
                 e.occurred_at
          FROM events e
          WHERE e.project_id = $1 AND e.kind = 'health' AND e.received_at >= $2
            -- monitor check-ins share the kind but are not SDK health reports
            AND e.name IS DISTINCT FROM 'argus.monitor.checkin'
            AND (($3::uuid IS NOT NULL AND e.runtime_id = $3) OR ($4::uuid IS NOT NULL AND e.session_id = $4))
          ORDER BY e.runtime_id, e.occurred_at DESC
        ) x ORDER BY x.occurred_at DESC LIMIT $5
        "#,
    )
    .bind(project_id)
    .bind(since)
    .bind(runtime_id)
    .bind(session_id)
    .bind(MAX_HEALTH_RUNTIMES)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// What the coverage model and a recipe read of error / crash events: delivery times (the
/// clamped `occurred_at` column and the time the client reported), symbolication state with
/// the derived frames, crash context, build and runtime identity. Never the subject id — only
/// whether one was sent.
pub async fn error_facts(tx: &mut Tx, project_id: Uuid, event_ids: &[Uuid]) -> Result<Vec<Value>> {
    if event_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'event_id', e.event_id, 'kind', e.kind, 'platform', e.platform, 'release', e.release, 'environment', e.environment,
          'occurred_at', e.occurred_at, 'received_at', e.received_at, 'reported_occurred_at', left(e.payload ->> 'occurred_at', 40),
          'session_id', e.session_id, 'trace_id', e.trace_id, 'artifact_set_id', e.artifact_set_id, 'issue_id', e.issue_id,
          'runtime_id', left(e.payload ->> 'runtime_id', 36),
          'operation_id', left(e.payload ->> 'operation_id', 36), 'request_id', left(e.payload ->> 'request_id', 128),
          'span_id', left(e.payload ->> 'span_id', 32),
          'symbolication_status', e.symbolication_status, 'derived', e.derived,
          'crash_context', e.payload -> 'crash_context',
          'report_format', left(e.payload #>> '{report,format}', 64),
          'exception_meta', jsonb_build_object('handled', e.payload #> '{exception,handled}', 'fatal', e.payload #> '{exception,fatal}',
                                               'mechanism', left(e.payload #>> '{exception,mechanism}', 64)),
          'error_code', left(e.payload ->> 'error_code', 100), 'dist', left(e.payload ->> 'dist', 64),
          'device', e.payload -> 'device', 'app', e.payload -> 'app',
          'recorder', e.payload -> 'recorder', 'flags', e.payload -> 'flags',
          'identified', e.subject_id IS NOT NULL)
        FROM error_events e
        WHERE e.project_id = $1 AND e.event_id = ANY($2)
        LIMIT $3
        "#,
    )
    .bind(project_id)
    .bind(event_ids)
    .bind(MAX_ERROR_FACTS)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// One failing occurrence of an issue in a session.
#[derive(Debug, Clone, PartialEq)]
pub struct FailingSession {
    pub session_id: Uuid,
    /// The newest occurrence of the issue in that session.
    pub event_id: Uuid,
    pub occurred_at: DateTime<Utc>,
}

/// For an issue whose occurrences carry no session (a backend failure): the client sessions whose
/// requests share a trace with one of its newest occurrences, newest first — the browser or app
/// session that sent the request the backend failed on (docs/adr/0040). The failing event stays
/// the occurrence itself.
pub async fn trace_sessions(
    tx: &mut Tx,
    project_id: Uuid,
    issue_id: Uuid,
    timeline_since: DateTime<Utc>,
    session: Option<Uuid>,
    limit: i64,
) -> Result<Vec<FailingSession>> {
    let rows = sqlx::query(
        r#"
        SELECT DISTINCT ON (c.session_id) c.session_id, o.event_id, o.occurred_at
        FROM (SELECT event_id, occurred_at, received_at FROM issue_occurrences
              WHERE project_id = $1 AND issue_id = $2 AND session_id IS NULL AND received_at >= $3
              ORDER BY occurred_at DESC, event_id DESC LIMIT $5) o
        JOIN events f ON f.project_id = $1 AND f.event_id = o.event_id AND f.received_at = o.received_at AND f.trace_id IS NOT NULL
        JOIN events c ON c.tenant_id = f.tenant_id AND c.project_id = $1 AND c.trace_id = f.trace_id AND c.kind = 'network'
                     AND c.session_id IS NOT NULL AND c.platform IN ('web', 'ios', 'android') AND c.received_at >= $3
                     AND ($4::uuid IS NULL OR c.session_id = $4)
        ORDER BY c.session_id, o.occurred_at DESC, o.event_id DESC
        LIMIT $6
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(timeline_since)
    .bind(session)
    .bind(SESSION_SEARCH_OCCURRENCES)
    .bind(limit.clamp(1, 10))
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| FailingSession { session_id: r.get(0), event_id: r.get(1), occurred_at: r.get(2) }).collect())
}

/// Distinct sessions among the newest occurrences of an issue that the timeline still holds,
/// newest first. `session`: only that session.
pub async fn issue_sessions(
    tx: &mut Tx,
    project_id: Uuid,
    issue_id: Uuid,
    timeline_since: DateTime<Utc>,
    session: Option<Uuid>,
    limit: i64,
) -> Result<Vec<FailingSession>> {
    let rows = sqlx::query(
        r#"
        SELECT s.session_id, s.event_id, s.occurred_at FROM (
          SELECT DISTINCT ON (o.session_id) o.session_id, o.event_id, o.occurred_at
          FROM (SELECT session_id, event_id, occurred_at FROM issue_occurrences
                WHERE project_id = $1 AND issue_id = $2 AND session_id IS NOT NULL AND received_at >= $3
                  AND ($4::uuid IS NULL OR session_id = $4)
                ORDER BY occurred_at DESC, event_id DESC LIMIT $5) o
          ORDER BY o.session_id, o.occurred_at DESC, o.event_id DESC
        ) s ORDER BY s.occurred_at DESC, s.event_id DESC LIMIT $6
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(timeline_since)
    .bind(session)
    .bind(SESSION_SEARCH_OCCURRENCES)
    .bind(limit.clamp(1, 10))
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| FailingSession { session_id: r.get(0), event_id: r.get(1), occurred_at: r.get(2) }).collect())
}

/// The newest error or crash stored for a session.
pub async fn session_last_error(tx: &mut Tx, project_id: Uuid, session_id: Uuid) -> Result<Option<Uuid>> {
    let row = sqlx::query("SELECT event_id FROM error_events WHERE project_id = $1 AND session_id = $2 ORDER BY occurred_at DESC, event_id DESC LIMIT 1")
        .bind(project_id)
        .bind(session_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// Subject deletions completed for the project since `since`: their events, sessions and
/// occurrences are gone, so counts over that time are lower bounds.
pub async fn completed_deletions_since(tx: &mut Tx, project_id: Uuid, since: DateTime<Utc>) -> Result<i64> {
    let row = sqlx::query("SELECT count(*) FROM deletion_requests WHERE project_id = $1 AND state = 'completed' AND completed_at >= $2")
        .bind(project_id)
        .bind(since)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row.get(0))
}

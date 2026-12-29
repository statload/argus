//! Storage side of the causal graph (docs/adr/0011).
//!
//! * Reads: the events around one event, by the identifiers that can prove a link (trace,
//!   request id, capture id, digest, operation, session). Every query is keyed, bounded by a
//!   row limit and by the timeline retention, and returns one compact JSON row per event — the
//!   fields the edge rules read and nothing else of the payload.
//! * Writes: what the worker found for one error occurrence (`causal_occurrences`,
//!   `causal_links`), and the per-issue counts over those rows.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

use crate::{Result, Tx, jobs};

/// Link rows read per side when counting an issue's cross-issue links (newest first).
pub const MAX_ROLLUP_ROWS: i64 = 50_000;
pub const MAX_LINKED_ISSUES: i64 = 20;
/// Rows one children lookup returns; a full page means "there may be more".
pub const MAX_TRACE_CHILDREN: i64 = 100;

/// One event as the rules see it. `attrs` is a fixed whitelist of small attributes.
const EV_JSON: &str = r#"
  jsonb_strip_nulls(jsonb_build_object(
    'event_id', e.event_id, 'kind', e.kind, 'name', left(e.name, 200),
    'occurred_at', e.occurred_at, 'received_at', e.received_at, 'duration_ms', e.duration_ms,
    'runtime_id', e.runtime_id, 'sequence', e.sequence, 'session_id', e.session_id, 'operation_id', e.operation_id,
    'trace_id', e.trace_id, 'span_id', e.span_id, 'parent_span_id', e.parent_span_id, 'request_id', e.request_id,
    'outcome', e.outcome, 'platform', e.platform, 'release', e.release,
    'span_kind', e.payload #>> '{span,kind}', 'span_status', e.payload #>> '{span,status}',
    'capture_id', left(e.payload #>> '{exception,capture_id}', 128),
    'ref_capture_id', left(e.payload #>> '{attributes,capture_id}', 128),
    'digest', left(e.payload #>> '{attributes,digest}', 128),
    'mechanism', left(e.payload #>> '{exception,mechanism}', 64),
    'handled', CASE WHEN jsonb_typeof(e.payload #> '{exception,handled}') = 'boolean' THEN e.payload #> '{exception,handled}' END,
    'exceptions', CASE WHEN jsonb_typeof(e.payload #> '{exception,values}') = 'array' THEN (
        SELECT jsonb_agg(jsonb_build_object('type', left(v.x ->> 'type', 200), 'message', left(v.x ->> 'message', 300)) ORDER BY v.n)
        FROM jsonb_array_elements(e.payload #> '{exception,values}') WITH ORDINALITY AS v(x, n) WHERE v.n <= 8) END,
    'attrs', CASE WHEN jsonb_typeof(e.payload -> 'attributes') = 'object' THEN jsonb_strip_nulls(jsonb_build_object(
        'method', left(e.payload #>> '{attributes,method}', 16),
        'host', left(e.payload #>> '{attributes,host}', 200),
        'route', left(e.payload #>> '{attributes,route}', 200),
        'status_code', CASE WHEN jsonb_typeof(e.payload #> '{attributes,status_code}') = 'number' THEN e.payload #> '{attributes,status_code}' END,
        'trace_propagated', CASE WHEN jsonb_typeof(e.payload #> '{attributes,trace_propagated}') = 'boolean' THEN e.payload #> '{attributes,trace_propagated}' END,
        'db_system', left(e.payload #>> '{attributes,db.system}', 32),
        'procedure_path', left(e.payload #>> '{attributes,procedure_path}', 200),
        'queue_namespace', left(e.payload #>> '{attributes,queue_namespace}', 200),
        'job_id', left(e.payload #>> '{attributes,job_id}', 200),
        'job_name', left(e.payload #>> '{attributes,job_name}', 200),
        'execution_id', left(e.payload #>> '{attributes,execution_id}', 200),
        'attempt', CASE WHEN jsonb_typeof(e.payload #> '{attributes,attempt}') = 'number' THEN e.payload #> '{attributes,attempt}' END,
        'max_attempts', CASE WHEN jsonb_typeof(e.payload #> '{attributes,max_attempts}') = 'number' THEN e.payload #> '{attributes,max_attempts}' END)) END,
    'issue_id', o.issue_id))"#;

/// The occurrence ledger knows which issue an error event counts towards.
const EV_FROM: &str = "FROM events e LEFT JOIN issue_occurrences o ON e.kind IN ('error', 'crash') AND o.project_id = e.project_id AND o.event_id = e.event_id";

/// Failures first: when a limit cuts a trace or an operation, it cuts what did not fail.
const FAILURES_FIRST: &str =
    "(e.kind IN ('error', 'crash') OR e.outcome IN ('error', 'timeout') OR e.payload #>> '{span,status}' = 'error') DESC, e.occurred_at, e.event_id";

/// Runs a bound query whose single column is one JSON row per event.
macro_rules! rows {
    ($tx:expr, $query:expr) => {
        Ok($query.fetch_all(&mut **$tx).await?.iter().map(|r| r.get(0)).collect())
    };
}

/// An event to read by id, with its receive time where the caller already has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventRef {
    pub event_id: Uuid,
    pub received_at: Option<DateTime<Utc>>,
}

impl From<Uuid> for EventRef {
    fn from(event_id: Uuid) -> EventRef {
        EventRef { event_id, received_at: None }
    }
}

/// Events by id, as far as the timeline still holds them.
pub async fn events_by_ids(tx: &mut Tx, project_id: Uuid, events: &[EventRef], since: DateTime<Utc>) -> Result<Vec<Value>> {
    read_by_ids(tx, project_id, events, since, &format!("SELECT {EV_JSON} {EV_FROM}"), "", 64).await
}

/// Runs `select` (one JSON column over `events e`) for the named events, `and` its extra condition.
///
/// `events` is partitioned by receive time and no index leads with the event id: an id alone
/// reads the primary key of the whole retention, whatever it returns. So the receive time comes
/// first — from the caller, else from the tables that are keyed by event id: every error is in
/// `error_events`, every event of the last days in `event_dedup`. Only an id that none of them
/// knows (an old event that is not an error) is still searched for in the whole retention.
pub(crate) async fn read_by_ids(
    tx: &mut Tx,
    project_id: Uuid,
    events: &[EventRef],
    since: DateTime<Utc>,
    select: &str,
    and: &str,
    limit: i64,
) -> Result<Vec<Value>> {
    let mut received: HashMap<Uuid, Option<DateTime<Utc>>> = events.iter().map(|e| (e.event_id, e.received_at)).collect();
    let untimed =
        |received: &HashMap<Uuid, Option<DateTime<Utc>>>| -> Vec<Uuid> { received.iter().filter(|(_, at)| at.is_none()).map(|(id, _)| *id).collect() };
    let ids = untimed(&received);
    if !ids.is_empty() {
        let rows = sqlx::query(
            "SELECT event_id, received_at FROM error_events WHERE project_id = $1 AND event_id = ANY($2)
             UNION ALL
             SELECT event_id, first_received_at FROM event_dedup WHERE project_id = $1 AND event_id = ANY($2)",
        )
        .bind(project_id)
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await?;
        received.extend(rows.iter().map(|r| (r.get(0), Some(r.get(1)))));
    }
    let mut found: Vec<Value> = Vec::new();
    let (ids, times): (Vec<Uuid>, Vec<DateTime<Utc>>) = received.iter().filter_map(|(id, at)| Some((*id, (*at)?))).unzip();
    if !ids.is_empty() {
        // One primary key lookup per event, whatever the planner believes about the table: the
        // LIMIT keeps the subquery from being joined the other way round (all events first).
        let sql = format!(
            "SELECT found.v FROM unnest($2::uuid[], $3::timestamptz[]) AS k(event_id, received_at)
             CROSS JOIN LATERAL (
               {select} WHERE e.received_at = k.received_at AND e.project_id = $1 AND e.event_id = k.event_id AND e.received_at >= $4 {and} LIMIT 1
             ) AS found(v) LIMIT $5"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(&ids).bind(&times).bind(since).bind(limit).fetch_all(&mut **tx).await?;
        found.extend(rows.iter().map(|r| r.get::<Value, _>(0)));
    }
    let ids = untimed(&received);
    let left = limit - found.len() as i64;
    if !ids.is_empty() && left > 0 {
        let sql = format!("{select} WHERE e.project_id = $1 AND e.event_id = ANY($2) AND e.received_at >= $3 {and} LIMIT $4");
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(&ids).bind(since).bind(left).fetch_all(&mut **tx).await?;
        found.extend(rows.iter().map(|r| r.get::<Value, _>(0)));
    }
    Ok(found)
}

/// The same shape from the error projection, for an error whose timeline row has expired: its
/// own identifiers survive, the events around it do not.
pub async fn error_projection(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<Value>> {
    let uuid_or_null = |path: &str| {
        format!(
            "CASE WHEN e.payload ->> '{path}' ~* '^[0-9a-f]{{8}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{4}}-[0-9a-f]{{12}}$' THEN e.payload ->> '{path}' END"
        )
    };
    let sql = format!(
        r#"
        SELECT jsonb_strip_nulls(jsonb_build_object(
          'event_id', e.event_id, 'kind', e.kind, 'name', left(e.payload ->> 'name', 200),
          'occurred_at', e.occurred_at, 'received_at', e.received_at,
          'runtime_id', {runtime}, 'session_id', e.session_id, 'operation_id', {operation},
          'trace_id', e.trace_id, 'span_id', left(e.payload ->> 'span_id', 32), 'parent_span_id', left(e.payload ->> 'parent_span_id', 32),
          'request_id', left(e.payload ->> 'request_id', 128), 'platform', e.platform, 'release', e.release,
          'capture_id', left(e.payload #>> '{{exception,capture_id}}', 128),
          'digest', left(e.payload #>> '{{attributes,digest}}', 128),
          'mechanism', left(e.payload #>> '{{exception,mechanism}}', 64),
          'exceptions', CASE WHEN jsonb_typeof(e.payload #> '{{exception,values}}') = 'array' THEN (
              SELECT jsonb_agg(jsonb_build_object('type', left(v.x ->> 'type', 200), 'message', left(v.x ->> 'message', 300)) ORDER BY v.n)
              FROM jsonb_array_elements(e.payload #> '{{exception,values}}') WITH ORDINALITY AS v(x, n) WHERE v.n <= 8) END,
          'issue_id', e.issue_id, 'in_timeline', false))
        FROM error_events e WHERE e.project_id = $1 AND e.event_id = $2
        "#,
        runtime = uuid_or_null("runtime_id"),
        operation = uuid_or_null("operation_id"),
    );
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(event_id).fetch_optional(&mut **tx).await?.map(|r| r.get(0)))
}

/// Events of a trace, failures first. Fetch `limit + 1` to learn whether the trace was cut.
pub async fn trace_events(tx: &mut Tx, project_id: Uuid, trace_id: &str, since: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let sql = format!("SELECT {EV_JSON} {EV_FROM} WHERE e.project_id = $1 AND e.trace_id = $2 AND e.received_at >= $3 ORDER BY {FAILURES_FIRST} LIMIT $4");
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(trace_id).bind(since).bind(limit))
}

/// Named spans of a trace and the events recorded in them: the ancestors a cut trace still owes.
pub async fn trace_spans(tx: &mut Tx, project_id: Uuid, trace_id: &str, span_ids: &[String], since: DateTime<Utc>) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {EV_JSON} {EV_FROM} WHERE e.project_id = $1 AND e.trace_id = $2 AND e.span_id = ANY($3) AND e.received_at >= $4 ORDER BY {FAILURES_FIRST} LIMIT 400"
    );
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(trace_id).bind(span_ids).bind(since))
}

/// What named spans of a trace called: the question a cut trace leaves open about a failed
/// request ("did anything answer for it?"). No index on the parent id; the trace index bounds it.
pub async fn trace_children(tx: &mut Tx, project_id: Uuid, trace_id: &str, parent_span_ids: &[String], since: DateTime<Utc>) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {EV_JSON} {EV_FROM} WHERE e.project_id = $1 AND e.trace_id = $2 AND e.parent_span_id = ANY($3) AND e.received_at >= $4 ORDER BY {FAILURES_FIRST} LIMIT $5"
    );
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(trace_id).bind(parent_span_ids).bind(since).bind(MAX_TRACE_CHILDREN))
}

pub async fn request_events(tx: &mut Tx, project_id: Uuid, request_id: &str, since: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let sql = format!("SELECT {EV_JSON} {EV_FROM} WHERE e.project_id = $1 AND e.request_id = $2 AND e.received_at >= $3 ORDER BY {FAILURES_FIRST} LIMIT $4");
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(request_id).bind(since).bind(limit))
}

pub async fn operation_events(tx: &mut Tx, project_id: Uuid, operation_id: Uuid, since: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let sql = format!("SELECT {EV_JSON} {EV_FROM} WHERE e.project_id = $1 AND e.operation_id = $2 AND e.received_at >= $3 ORDER BY {FAILURES_FIRST} LIMIT $4");
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(operation_id).bind(since).bind(limit))
}

/// Reports of one thrown error, and events that point at it, within an hour of `around` on the
/// SERVER's receive clock. All of them come from the process that threw the error, close together.
///
/// The window is what bounds the read. Under row level security Postgres evaluates the policy
/// before any function that is not leakproof, and `#>>` and `left` are not: the expression in
/// `events_capture` (and in `events_digest`) is a filter there, never an index condition. Without
/// the window this read every event of the retention.
pub async fn capture_events(tx: &mut Tx, project_id: Uuid, capture_id: &str, around: DateTime<Utc>, since: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        r#"SELECT {EV_JSON} {EV_FROM}
           WHERE e.project_id = $1
             AND e.received_at >= GREATEST($3, $4::timestamptz - interval '1 hour') AND e.received_at <= $4::timestamptz + interval '1 hour'
             AND COALESCE(e.payload #>> '{{exception,capture_id}}', e.payload #>> '{{attributes,capture_id}}') IS NOT NULL
             AND left(COALESCE(e.payload #>> '{{exception,capture_id}}', e.payload #>> '{{attributes,capture_id}}'), 128) = $2
           ORDER BY e.occurred_at, e.event_id LIMIT $5"#
    );
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(capture_id).bind(since).bind(around).bind(limit))
}

/// Events carrying a digest (index `events_digest`), within an hour of `around` on the SERVER's
/// receive clock. A digest names an error, not an occurrence: without the window a frequent
/// error would return every occurrence in retention.
pub async fn digest_events(tx: &mut Tx, project_id: Uuid, digest: &str, around: DateTime<Utc>, since: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        r#"SELECT {EV_JSON} {EV_FROM}
           WHERE e.project_id = $1 AND e.payload #>> '{{attributes,digest}}' IS NOT NULL AND left(e.payload #>> '{{attributes,digest}}', 128) = $2
             AND e.received_at >= GREATEST($3, $4::timestamptz - interval '1 hour') AND e.received_at <= $4::timestamptz + interval '1 hour'
           ORDER BY abs(extract(epoch FROM e.received_at - $4::timestamptz)), e.event_id LIMIT $5"#
    );
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(digest).bind(since).bind(around).bind(limit))
}

/// Failures of a session around a moment of the session's own clock: the newest `limit` up to
/// two minutes after `around`. Context for "what else failed", never proof of anything.
pub async fn session_failures(tx: &mut Tx, project_id: Uuid, session_id: Uuid, around: DateTime<Utc>, since: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        r#"SELECT {EV_JSON} {EV_FROM}
           WHERE e.project_id = $1 AND e.session_id = $2 AND e.received_at >= $3
             AND e.occurred_at >= $4::timestamptz - interval '10 minutes' AND e.occurred_at <= $4::timestamptz + interval '2 minutes'
             AND (e.kind IN ('error', 'crash') OR e.outcome IN ('error', 'timeout') OR e.payload #>> '{{span,status}}' = 'error')
           ORDER BY e.occurred_at DESC, e.event_id DESC LIMIT $5"#
    );
    rows!(tx, sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(session_id).bind(since).bind(around).bind(limit))
}

/// Newest occurrences of an issue that the timeline still holds, then older ones.
pub async fn issue_focus_events(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, timeline_since: DateTime<Utc>, limit: i64) -> Result<Vec<Uuid>> {
    let rows = sqlx::query(
        "SELECT o.event_id FROM issue_occurrences o WHERE o.project_id = $1 AND o.issue_id = $2
         ORDER BY (o.received_at >= $3) DESC, o.occurred_at DESC, o.event_id DESC LIMIT $4",
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(timeline_since)
    .bind(limit.clamp(1, 10))
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Short identity of issues named in a graph. Follows merge aliases.
pub async fn issues_brief(tx: &mut Tx, project_id: Uuid, ids: &[Uuid]) -> Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT jsonb_build_object('id', a.id, 'current_id', i.id, 'short_id', i.short_id, 'title', left(i.title, 300), 'state', i.state,
                                   'level', i.level, 'platform', i.platform, 'occurrence_count', i.occurrence_count)
         FROM issues a JOIN issues i ON i.id = COALESCE(a.merged_into, a.id)
         WHERE a.project_id = $1 AND a.id = ANY($2) LIMIT 200",
    )
    .bind(project_id)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

// ---------------------------------------------------------------------------------------------
// What the worker stores
// ---------------------------------------------------------------------------------------------

/// Examine one error occurrence. Payload: `{ "event_id": … }`.
pub const KIND_LINK_CAUSAL: &str = "link_causal";

/// Queues the examination of an error occurrence, after `delay_secs`: the spans and the errors
/// of other runtimes that prove a link arrive in other batches, usually seconds later.
pub async fn request_link(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, delay_secs: f64) -> Result<()> {
    let run_at = Utc::now() + Duration::milliseconds((delay_secs.clamp(0.0, 86_400.0) * 1000.0) as i64);
    jobs::enqueue(tx, tenant_id, Some(project_id), KIND_LINK_CAUSAL, serde_json::json!({ "event_id": event_id }), Some(run_at)).await?;
    Ok(())
}

/// How often one occurrence is examined again because evidence of its trace arrived late.
pub const MAX_REEXAMINATIONS: i32 = 3;
/// Occurrences one late event can queue (a trace with more examined errors than this keeps the
/// rest as they are; the next late event of the trace queues them).
pub const MAX_REQUEUE_PER_EVENT: i64 = 20;

/// The event `event_id` (received at `received_at`) carries a trace id, and some error
/// occurrences of that trace had already been examined when it arrived: they are queued again,
/// so links that only this evidence proves are stored (docs/adr/0029). Bounded and idempotent:
/// * only occurrences examined before `received_at` (they could not have seen it);
/// * one pending re-examination per occurrence (`reexamine_queued`, cleared by the examination),
///   so a burst of late spans costs one job;
/// * at most [`MAX_REEXAMINATIONS`] per occurrence and [`MAX_REQUEUE_PER_EVENT`] per event;
/// * the examination rewrites its own rows ([`store_examination`]): running it again never
///   counts anything twice.
///
/// Returns how many occurrences were queued.
pub async fn requeue_for_late_evidence(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    event_id: Uuid,
    received_at: DateTime<Utc>,
    delay_secs: f64,
) -> Result<u64> {
    let rows = sqlx::query(
        "WITH ev AS (
           SELECT trace_id FROM events WHERE received_at = $3 AND project_id = $1 AND event_id = $2 AND trace_id IS NOT NULL
         ), due AS (
           SELECT c.event_id FROM causal_occurrences c, ev
           -- Two seconds of slack: an examination that started while this event's ingest was
           -- committing did not see it either (the two times come from two clocks of the server).
           WHERE c.project_id = $1 AND c.trace_id = ev.trace_id AND c.event_id <> $2
             AND c.examined_at < $3::timestamptz + interval '2 seconds'
             AND NOT c.reexamine_queued AND c.reexaminations < $4
           ORDER BY c.examined_at LIMIT $5 FOR UPDATE OF c SKIP LOCKED)
         UPDATE causal_occurrences c SET reexamine_queued = true, reexaminations = c.reexaminations + 1
         FROM due WHERE c.project_id = $1 AND c.event_id = due.event_id
         RETURNING c.event_id",
    )
    .bind(project_id)
    .bind(event_id)
    .bind(received_at)
    .bind(MAX_REEXAMINATIONS)
    .bind(MAX_REQUEUE_PER_EVENT)
    .fetch_all(&mut **tx)
    .await?;
    for r in &rows {
        request_link(tx, tenant_id, project_id, r.get(0), delay_secs).await?;
    }
    Ok(rows.len() as u64)
}

/// `(issue, receive time)` of an error occurrence, from the ledger.
pub async fn occurrence(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<(Uuid, DateTime<Utc>)>> {
    // FOR SHARE: a subject deletion deleting this occurrence waits for the examination to commit
    // (and then removes what it stored), or the examination waits for the deletion and finds no
    // occurrence. Without it, rows written for a just-deleted occurrence would stay.
    let row = sqlx::query("SELECT issue_id, received_at FROM issue_occurrences WHERE project_id = $1 AND event_id = $2 FOR SHARE")
        .bind(project_id)
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkRow {
    pub cause_event_id: Uuid,
    pub effect_event_id: Uuid,
    pub cause_issue_id: Uuid,
    pub effect_issue_id: Uuid,
    /// `proven` or `inferred`.
    pub strength: &'static str,
    pub rule: &'static str,
    pub distance: i32,
    pub received_at: DateTime<Utc>,
}

async fn insert_links(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, links: &[LinkRow]) -> Result<u64> {
    if links.is_empty() {
        return Ok(0);
    }
    let n = sqlx::query(
        r#"
        INSERT INTO causal_links AS l (tenant_id, project_id, cause_event_id, effect_event_id, cause_issue_id, effect_issue_id, strength, rule, distance, received_at)
        SELECT $1, $2, t.cause_event_id, t.effect_event_id, t.cause_issue_id, t.effect_issue_id, t.strength, t.rule, t.distance, t.received_at
        FROM unnest($3::uuid[], $4::uuid[], $5::uuid[], $6::uuid[], $7::text[], $8::text[], $9::int[], $10::timestamptz[])
             AS t(cause_event_id, effect_event_id, cause_issue_id, effect_issue_id, strength, rule, distance, received_at)
        ORDER BY t.effect_event_id, t.cause_event_id
        ON CONFLICT (project_id, effect_event_id, cause_event_id) DO UPDATE SET
          cause_issue_id = EXCLUDED.cause_issue_id, effect_issue_id = EXCLUDED.effect_issue_id,
          -- A link found again from the other side keeps the stronger of the two readings.
          strength = CASE WHEN l.strength = 'proven' THEN l.strength ELSE EXCLUDED.strength END,
          rule = CASE WHEN l.strength = 'proven' THEN l.rule ELSE EXCLUDED.rule END,
          distance = LEAST(l.distance, EXCLUDED.distance)
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(links.iter().map(|l| l.cause_event_id).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.effect_event_id).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.cause_issue_id).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.effect_issue_id).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.strength.to_string()).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.rule.to_string()).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.distance).collect::<Vec<_>>())
    .bind(links.iter().map(|l| l.received_at).collect::<Vec<_>>())
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n)
}

/// One examined error occurrence.
#[derive(Debug, Clone, Copy)]
pub struct Examined<'a> {
    pub event_id: Uuid,
    pub issue_id: Uuid,
    pub received_at: DateTime<Utc>,
    /// The occurrence's own trace: a span of it that arrives after this examination queues the
    /// occurrence again ([`requeue_for_late_evidence`]).
    pub trace_id: Option<&'a str>,
    /// Every event the examination loaded. A stored link to one of these that the examination
    /// did not find again is withdrawn; a link to an event it never saw is left alone.
    pub seen: &'a [Uuid],
}

/// Stores the result of examining an occurrence:
/// * it counts as examined (once, whatever number of times the job runs);
/// * `causes` (links in which the event is the effect) and `effects` (it is the cause) are
///   added or refreshed;
/// * stored links between the event and an event in `seen` that are in neither list are
///   removed — the two became one issue, or a newer binary no longer draws the edge;
/// * rows that name the event under an issue it no longer belongs to (regrouping after
///   symbolication) follow it to its issue.
pub async fn store_examination(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, x: &Examined<'_>, causes: &[LinkRow], effects: &[LinkRow]) -> Result<()> {
    let Examined { event_id, issue_id, received_at, trace_id, seen } = *x;
    // `examined_at` is the transaction's start: evidence received after it was not visible to
    // this examination (an event's row is readable once its ingest committed).
    sqlx::query(
        "INSERT INTO causal_occurrences (tenant_id, project_id, event_id, issue_id, received_at, trace_id) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (project_id, event_id) DO UPDATE SET issue_id = EXCLUDED.issue_id, examined_at = now(), trace_id = EXCLUDED.trace_id,
           reexamine_queued = false",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(event_id)
    .bind(issue_id)
    .bind(received_at)
    .bind(trace_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM causal_links WHERE project_id = $1
           AND ((effect_event_id = $2 AND cause_event_id = ANY($3)) OR (cause_event_id = $2 AND effect_event_id = ANY($3)))",
    )
    .bind(project_id)
    .bind(event_id)
    .bind(seen)
    .execute(&mut **tx)
    .await?;
    for (event, issue) in [("cause_event_id", "cause_issue_id"), ("effect_event_id", "effect_issue_id")] {
        sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE causal_links SET {issue} = $3 WHERE project_id = $1 AND {event} = $2 AND {issue} <> $3")))
            .bind(project_id)
            .bind(event_id)
            .bind(issue_id)
            .execute(&mut **tx)
            .await?;
    }
    // A link to an event that was not seen this time may now join two occurrences of one issue.
    sqlx::query("DELETE FROM causal_links WHERE project_id = $1 AND (effect_event_id = $2 OR cause_event_id = $2) AND cause_issue_id = effect_issue_id")
        .bind(project_id)
        .bind(event_id)
        .execute(&mut **tx)
        .await?;
    insert_links(tx, tenant_id, project_id, causes).await?;
    insert_links(tx, tenant_id, project_id, effects).await?;
    Ok(())
}

/// An event that stopped being an occurrence (reclassified as an observation, deleted).
pub async fn forget_event(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<()> {
    sqlx::query("DELETE FROM causal_occurrences WHERE project_id = $1 AND event_id = $2").bind(project_id).bind(event_id).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM causal_links WHERE project_id = $1 AND (effect_event_id = $2 OR cause_event_id = $2)")
        .bind(project_id)
        .bind(event_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// After occurrences of `issue_ids` were deleted (subject deletion): rows about events that
/// are no longer in the ledger go with them.
pub async fn forget_deleted_occurrences(tx: &mut Tx, project_id: Uuid, issue_ids: &[Uuid]) -> Result<u64> {
    if issue_ids.is_empty() {
        return Ok(0);
    }
    let gone = "NOT EXISTS (SELECT 1 FROM issue_occurrences o WHERE o.project_id = c.project_id AND o.event_id = ";
    let mut n =
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM causal_occurrences c WHERE c.project_id = $1 AND c.issue_id = ANY($2) AND {gone} c.event_id)")))
            .bind(project_id)
            .bind(issue_ids)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    for (issue, event) in [("effect_issue_id", "effect_event_id"), ("cause_issue_id", "cause_event_id")] {
        n += sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM causal_links c WHERE c.project_id = $1 AND c.{issue} = ANY($2) AND {gone} c.{event})")))
            .bind(project_id)
            .bind(issue_ids)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    }
    Ok(n)
}

/// Retention: these rows describe error events and go when the errors go.
pub async fn delete_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    let a = sqlx::query("DELETE FROM causal_links WHERE received_at < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected();
    let b = sqlx::query("DELETE FROM causal_occurrences WHERE received_at < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected();
    Ok(a + b)
}

/// Cross-issue links of one issue, counted from the stored rows: which issues its occurrences
/// were found to be consequences of, and which issues they were found to cause. `examined` is
/// the number of its occurrences the worker has examined — the "m" of "n of m".
pub async fn issue_links(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Value> {
    let side = |own: &str, other: &str, own_event: &str| {
        format!(
            r#"
            COALESCE((SELECT jsonb_agg(x.j ORDER BY x.n DESC, x.id) FROM (
              SELECT jsonb_build_object(
                       'issue_id', i.id, 'short_id', i.short_id, 'title', left(i.title, 300), 'state', i.state, 'platform', i.platform,
                       'occurrences', count(DISTINCT l.{own_event}),
                       'proven', count(DISTINCT l.{own_event}) FILTER (WHERE l.strength = 'proven'),
                       'inferred_only', count(DISTINCT l.{own_event}) - count(DISTINCT l.{own_event}) FILTER (WHERE l.strength = 'proven'),
                       'rules', jsonb_agg(DISTINCT l.rule),
                       'first_observed_at', min(l.observed_at), 'last_observed_at', max(l.observed_at),
                       'sample', (array_agg(jsonb_build_object('cause_event_id', l.cause_event_id, 'effect_event_id', l.effect_event_id, 'strength', l.strength, 'rule', l.rule)
                                            ORDER BY (l.strength = 'proven') DESC, l.observed_at DESC))[1]) AS j,
                     count(DISTINCT l.{own_event}) AS n, i.id
              FROM (SELECT * FROM causal_links c WHERE c.project_id = $1 AND c.{own} = $2 AND c.{other} <> $2
                    ORDER BY c.observed_at DESC LIMIT $3) l
              JOIN issues a ON a.id = l.{other}
              JOIN issues i ON i.id = COALESCE(a.merged_into, a.id)
              WHERE i.id <> $2
              GROUP BY i.id ORDER BY count(DISTINCT l.{own_event}) DESC, i.id LIMIT $4) x), '[]'::jsonb)"#
        )
    };
    let sql = format!(
        r#"
        SELECT jsonb_build_object(
          'examined', (SELECT count(*) FROM causal_occurrences c WHERE c.project_id = $1 AND c.issue_id = $2),
          'first_examined_at', (SELECT min(c.examined_at) FROM causal_occurrences c WHERE c.project_id = $1 AND c.issue_id = $2),
          'consequence_of', {causes},
          'cause_of', {effects},
          'link_rows', jsonb_build_object(
            'as_effect', (SELECT count(*) FROM (SELECT 1 FROM causal_links c WHERE c.project_id = $1 AND c.effect_issue_id = $2 LIMIT $3 + 1) s),
            'as_cause', (SELECT count(*) FROM (SELECT 1 FROM causal_links c WHERE c.project_id = $1 AND c.cause_issue_id = $2 LIMIT $3 + 1) s),
            'limit', $3::bigint))
        "#,
        causes = side("effect_issue_id", "cause_issue_id", "effect_event_id"),
        effects = side("cause_issue_id", "effect_issue_id", "cause_event_id"),
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).bind(MAX_ROLLUP_ROWS).bind(MAX_LINKED_ISSUES).fetch_one(&mut **tx).await?;
    Ok(row.get(0))
}

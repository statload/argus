//! Storage side of the dependency context (P3 F11; docs/adr/0016, migration 0017).
//!
//! * Reads of `events`: the dependency calls among a set of events (the fields the server's
//!   model validates, and nothing else of the payload), and the queue attempt an error was
//!   reported in.
//! * Baseline: `argus.dependency.stats` events folded into `dependency_rollups`.
//! * What the worker found for one error occurrence (`dependency_examinations`,
//!   `dependency_occurrences`, the `dependency_calls` catalog), and the per-issue counts.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

/// The reserved `health` event SDKs send once a minute with per-fingerprint call statistics.
pub const STATS_EVENT: &str = "argus.dependency.stats";
/// Counters per histogram (`argus_server::dependencies::model::BUCKET_BOUNDS_MS` + overflow).
pub const BUCKETS: usize = 16;
/// Rows read when counting one issue's dependency calls (newest first).
pub const MAX_ROLLUP_ROWS: i64 = 50_000;
pub const MAX_GROUPS: i64 = 40;
/// Daily baseline rows read for one answer.
const MAX_BASELINE_ROWS: i64 = 5_000;

/// The attributes of a dependency call, each bounded: what `model::recognise` reads.
const CALL_JSON: &str = r#"
  jsonb_strip_nulls(jsonb_build_object(
    'event_id', e.event_id, 'kind', e.kind, 'name', left(e.name, 200), 'platform', e.platform, 'release', left(e.release, 200),
    'occurred_at', e.occurred_at, 'duration_ms', e.duration_ms, 'outcome', e.outcome, 'error_code', left(e.error_code, 100),
    'trace_id', e.trace_id, 'span_id', e.span_id, 'parent_span_id', e.parent_span_id,
    'span_status', e.payload #>> '{span,status}',
    'attrs', jsonb_strip_nulls(jsonb_build_object(
        'db.system', left(e.payload #>> '{attributes,db.system}', 32),
        'db.operation', left(e.payload #>> '{attributes,db.operation}', 64),
        'db.statement_shape', left(e.payload #>> '{attributes,db.statement_shape}', 600),
        'db.statement_fingerprint', left(e.payload #>> '{attributes,db.statement_fingerprint}', 64),
        'db.tables', CASE WHEN jsonb_typeof(e.payload #> '{attributes,db.tables}') = 'array' AND jsonb_array_length(e.payload #> '{attributes,db.tables}') <= 16
                          THEN e.payload #> '{attributes,db.tables}' END,
        'db.key_pattern', left(e.payload #>> '{attributes,db.key_pattern}', 200),
        'db.constraint', left(e.payload #>> '{attributes,db.constraint}', 100),
        'db.rows', CASE WHEN jsonb_typeof(e.payload #> '{attributes,db.rows}') = 'number' THEN e.payload #> '{attributes,db.rows}' END,
        'db.in_transaction', CASE WHEN jsonb_typeof(e.payload #> '{attributes,db.in_transaction}') = 'boolean' THEN e.payload #> '{attributes,db.in_transaction}' END,
        'db.pool_wait_ms', CASE WHEN jsonb_typeof(e.payload #> '{attributes,db.pool_wait_ms}') = 'number' THEN e.payload #> '{attributes,db.pool_wait_ms}' END,
        'error.type', left(e.payload #>> '{attributes,error.type}', 64),
        'slow_threshold_ms', CASE WHEN jsonb_typeof(e.payload #> '{attributes,slow_threshold_ms}') = 'number' THEN e.payload #> '{attributes,slow_threshold_ms}' END,
        'method', left(e.payload #>> '{attributes,method}', 16),
        'host', left(e.payload #>> '{attributes,host}', 200),
        'route', left(e.payload #>> '{attributes,route}', 300),
        'status_code', CASE WHEN jsonb_typeof(e.payload #> '{attributes,status_code}') = 'number' THEN e.payload #> '{attributes,status_code}' END,
        'http.fingerprint', left(e.payload #>> '{attributes,http.fingerprint}', 64),
        'retry_count', CASE WHEN jsonb_typeof(e.payload #> '{attributes,retry_count}') = 'number' THEN e.payload #> '{attributes,retry_count}' END))))"#;

/// A datastore span, or an outgoing HTTP request of a server runtime.
const IS_CALL: &str = "((e.kind = 'span' AND e.payload #>> '{attributes,db.system}' IS NOT NULL) OR (e.kind = 'network' AND e.platform = 'node'))";

/// The dependency calls among `ids`, as far as the timeline still holds them.
pub async fn calls_by_ids(tx: &mut Tx, project_id: Uuid, ids: &[Uuid], since: DateTime<Utc>) -> Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT {CALL_JSON} FROM events e WHERE e.project_id = $1 AND e.event_id = ANY($2) AND e.received_at >= $3 AND {IS_CALL} LIMIT 1000");
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(ids).bind(since).fetch_all(&mut **tx).await?.iter().map(|r| r.get(0)).collect())
}

/// The queue attempt an error occurrence was reported in (BullMQ attributes, wire-v1 §3), from
/// the error projection — so it is there for as long as the error is.
pub async fn occurrence_attempt(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<Value>> {
    let number = |key: &str| format!("CASE WHEN jsonb_typeof(e.payload #> '{{attributes,{key}}}') = 'number' THEN e.payload #> '{{attributes,{key}}}' END");
    let sql = format!(
        r#"SELECT jsonb_strip_nulls(jsonb_build_object(
             'queue_namespace', left(e.payload #>> '{{attributes,queue_namespace}}', 200),
             'execution_id', left(e.payload #>> '{{attributes,execution_id}}', 200),
             'attempt', {attempt}, 'max_attempts', {max_attempts}, 'stalled_count', {stalled}, 'backoff_delay_ms', {backoff},
             'backoff_type', left(e.payload #>> '{{attributes,backoff_type}}', 24),
             'capture_id', left(e.payload #>> '{{exception,capture_id}}', 128),
             'release', left(e.release, 200)))
           FROM error_events e WHERE e.project_id = $1 AND e.event_id = $2"#,
        attempt = number("attempt"),
        max_attempts = number("max_attempts"),
        stalled = number("stalled_count"),
        backoff = number("backoff_delay_ms"),
    );
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(event_id).fetch_optional(&mut **tx).await?.map(|r| r.get(0)))
}

// ---------------------------------------------------------------------------------------------
// Baseline
// ---------------------------------------------------------------------------------------------

/// A stats event as the worker reads it once: the reporting runtime's release and environment,
/// the event's time and its attributes.
#[derive(Debug, Clone)]
pub struct StatsEvent {
    pub release: Option<String>,
    pub environment: Option<String>,
    pub occurred_at: DateTime<Utc>,
    pub attributes: Value,
}

/// The attributes of a stats event, read once by the worker.
pub async fn load_stats(tx: &mut Tx, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> Result<Option<StatsEvent>> {
    let row = sqlx::query(
        "SELECT release, environment, occurred_at, payload -> 'attributes' FROM events
         WHERE received_at = $3 AND project_id = $1 AND event_id = $2 AND kind = 'health' AND name = $4",
    )
    .bind(project_id)
    .bind(event_id)
    .bind(received_at)
    .bind(STATS_EVENT)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| StatsEvent { release: r.get(0), environment: r.get(1), occurred_at: r.get(2), attributes: r.get(3) }))
}

/// One validated histogram of a stats event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatEntry {
    pub fingerprint: String,
    pub system: String,
    pub calls: i64,
    pub errors: i64,
    pub buckets: [i64; BUCKETS],
}

/// Adds `entries` to the day's rollup rows. The caller made sure the event is folded once.
pub async fn fold_stats(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, release: &str, day: NaiveDate, entries: &[StatEntry]) -> Result<()> {
    for e in entries {
        sqlx::query(
            r#"INSERT INTO dependency_rollups (tenant_id, project_id, fingerprint, release, day, system, calls, errors, buckets)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               ON CONFLICT (project_id, fingerprint, release, day) DO UPDATE SET
                 calls = dependency_rollups.calls + EXCLUDED.calls,
                 errors = dependency_rollups.errors + EXCLUDED.errors,
                 buckets = (SELECT array_agg(u.a + u.b ORDER BY u.i) FROM unnest(dependency_rollups.buckets, EXCLUDED.buckets) WITH ORDINALITY AS u(a, b, i)),
                 updated_at = now()"#,
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(&e.fingerprint)
        .bind(release)
        .bind(day)
        .bind(&e.system)
        .bind(e.calls)
        .bind(e.errors)
        .bind(&e.buckets[..])
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Short-term windows (migration 0022): alerts and the inspection view
// ---------------------------------------------------------------------------------------------

/// Width of one short-term window bucket (`dependency_windows`).
pub const WINDOW_BUCKET_SECS: i64 = 300;
/// How long the short-term windows are kept: the 24-hour view and the longest alert window, with
/// room for a late batch.
pub const WINDOW_RETENTION_HOURS: i64 = 48;
/// Fingerprints one aggregation returns at most (the most called first).
pub const MAX_FINGERPRINTS: i64 = 500;

/// The 5-minute bucket that contains `at`.
pub fn window_bucket(at: DateTime<Utc>) -> DateTime<Utc> {
    let secs = at.timestamp().div_euclid(WINDOW_BUCKET_SECS) * WINDOW_BUCKET_SECS;
    DateTime::from_timestamp(secs, 0).unwrap_or(at)
}

/// Adds `entries` to the bucket `bucket_start` of `environment` (`''`: none sent). The caller
/// made sure the event is folded once: the same ledger mark as the daily rollup.
pub async fn fold_windows(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, environment: &str, bucket_start: DateTime<Utc>, entries: &[StatEntry]) -> Result<()> {
    for e in entries {
        sqlx::query(
            r#"INSERT INTO dependency_windows (tenant_id, project_id, fingerprint, environment, bucket_start, system, calls, errors, buckets)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
               ON CONFLICT (project_id, fingerprint, environment, bucket_start) DO UPDATE SET
                 calls = dependency_windows.calls + EXCLUDED.calls,
                 errors = dependency_windows.errors + EXCLUDED.errors,
                 buckets = (SELECT array_agg(u.a + u.b ORDER BY u.i) FROM unnest(dependency_windows.buckets, EXCLUDED.buckets) WITH ORDINALITY AS u(a, b, i)),
                 updated_at = now()"#,
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(&e.fingerprint)
        .bind(environment)
        .bind(bucket_start)
        .bind(&e.system)
        .bind(e.calls)
        .bind(e.errors)
        .bind(&e.buckets[..])
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Numbers of one group (a fingerprint, a bucket or a day): calls, failed calls, histogram.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Totals {
    /// The fingerprint, or the start of the bucket / day as RFC 3339.
    pub key: String,
    pub system: String,
    pub calls: i64,
    pub errors: i64,
    pub buckets: Vec<i64>,
}

/// Where an aggregation reads from, and how it filters.
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    /// `dependency_windows` buckets starting at or after `since`, of one environment (`None`: all).
    Windows { since: DateTime<Utc>, environment: Option<&'a str> },
    /// `dependency_rollups` days from `since` on, all releases.
    Days { since: NaiveDate },
}

/// Sums rows of `source` per fingerprint (`by_time: false`) or per bucket / day of ONE
/// fingerprint (`by_time: true`, oldest first). `system` and `fingerprints` filter.
pub async fn totals(
    tx: &mut Tx,
    project_id: Uuid,
    source: Source<'_>,
    system: Option<&str>,
    fingerprints: Option<&[String]>,
    by_time: bool,
) -> Result<Vec<Totals>> {
    let (table, time, filter) = match source {
        Source::Windows { .. } => {
            ("dependency_windows", "bucket_start AT TIME ZONE 'UTC'", "bucket_start >= $2::timestamptz AND ($3::text IS NULL OR environment = $3)")
        }
        Source::Days { .. } => ("dependency_rollups", "day::timestamp", "day >= $2::date AND $3::text IS NULL"),
    };
    let key = if by_time { format!("to_char({time}, 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')") } else { "fingerprint".to_string() };
    let order = if by_time { "t.key" } else { "t.calls DESC, t.key" };
    let sql = format!(
        r#"WITH w AS (
             SELECT {key} AS key, system, calls, errors, buckets FROM {table}
             WHERE project_id = $1 AND {filter} AND ($4::text IS NULL OR system = $4) AND ($5::text[] IS NULL OR fingerprint = ANY($5))
           ), t AS (
             SELECT key, max(system) AS system, sum(calls)::bigint AS calls, sum(errors)::bigint AS errors FROM w GROUP BY key
           ), h AS (
             SELECT w.key, u.i, sum(u.b)::bigint AS s FROM w, unnest(w.buckets) WITH ORDINALITY AS u(b, i) GROUP BY w.key, u.i
           )
           SELECT t.key, t.system, t.calls, t.errors, (SELECT array_agg(h.s ORDER BY h.i) FROM h WHERE h.key = t.key)
           FROM t ORDER BY {order} LIMIT $6"#
    );
    let q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id);
    let q = match source {
        Source::Windows { since, environment } => q.bind(since).bind(environment),
        Source::Days { since } => q.bind(since).bind(None::<&str>),
    };
    let rows = q.bind(system).bind(fingerprints).bind(if by_time { 10_000 } else { MAX_FINGERPRINTS }).fetch_all(&mut **tx).await?;
    Ok(rows
        .iter()
        .map(|r| Totals { key: r.get(0), system: r.get(1), calls: r.get(2), errors: r.get(3), buckets: r.get::<Option<Vec<i64>>, _>(4).unwrap_or_default() })
        .collect())
}

/// One catalog entry: what a fingerprint is, as last seen on a stored call.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CatalogEntry {
    pub fingerprint: String,
    pub system: String,
    pub operation: Option<String>,
    pub target: Option<String>,
    pub shape: Option<String>,
}

pub async fn catalog(tx: &mut Tx, project_id: Uuid, fingerprints: &[String]) -> Result<Vec<CatalogEntry>> {
    if fingerprints.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query("SELECT fingerprint, system, operation, target, shape FROM dependency_calls WHERE project_id = $1 AND fingerprint = ANY($2)")
        .bind(project_id)
        .bind(fingerprints)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| CatalogEntry { fingerprint: r.get(0), system: r.get(1), operation: r.get(2), target: r.get(3), shape: r.get(4) }).collect())
}

/// Per fingerprint: how many issues had an occurrence with a call of it on the causal path.
pub async fn issue_counts_by_fingerprint(tx: &mut Tx, project_id: Uuid, fingerprints: &[String]) -> Result<Vec<(String, i64)>> {
    if fingerprints.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT fingerprint, count(DISTINCT issue_id) FROM dependency_occurrences
         WHERE project_id = $1 AND fingerprint = ANY($2) AND relation = 'causal_path' GROUP BY fingerprint",
    )
    .bind(project_id)
    .bind(fingerprints)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// The issues with occurrences that had a call of `fingerprint` on the causal path, the most such
/// occurrences first: `{id, short_id, title, state, occurrences}`.
pub async fn issues_of_fingerprint(tx: &mut Tx, project_id: Uuid, fingerprint: &str, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"SELECT jsonb_build_object('id', i.id, 'short_id', i.short_id, 'title', i.title, 'state', i.state, 'occurrences', d.n)
           FROM (SELECT issue_id, count(DISTINCT event_id) AS n FROM dependency_occurrences
                 WHERE project_id = $1 AND fingerprint = $2 AND relation = 'causal_path' GROUP BY issue_id) d
           JOIN issues i ON i.id = d.issue_id AND i.project_id = $1
           ORDER BY d.n DESC, i.short_id LIMIT $3"#,
    )
    .bind(project_id)
    .bind(fingerprint)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Does the project know `fingerprint` at all: a stored call, a window or a daily rollup?
pub async fn known(tx: &mut Tx, project_id: Uuid, fingerprint: &str) -> Result<bool> {
    Ok(sqlx::query(
        "SELECT EXISTS (SELECT 1 FROM dependency_calls WHERE project_id = $1 AND fingerprint = $2)
             OR EXISTS (SELECT 1 FROM dependency_windows WHERE project_id = $1 AND fingerprint = $2)
             OR EXISTS (SELECT 1 FROM dependency_rollups WHERE project_id = $1 AND fingerprint = $2)",
    )
    .bind(project_id)
    .bind(fingerprint)
    .fetch_one(&mut **tx)
    .await?
    .get(0))
}

/// One daily rollup row.
#[derive(Debug, Clone)]
pub struct RollupRow {
    pub fingerprint: String,
    pub release: String,
    pub day: NaiveDate,
    pub calls: i64,
    pub errors: i64,
    pub buckets: Vec<i64>,
}

/// Daily rows of `fingerprints` since `since`, newest day first.
pub async fn rollups(tx: &mut Tx, project_id: Uuid, fingerprints: &[String], since: NaiveDate) -> Result<(Vec<RollupRow>, bool)> {
    if fingerprints.is_empty() {
        return Ok((Vec::new(), false));
    }
    let rows = sqlx::query(
        "SELECT fingerprint, release, day, calls, errors, buckets FROM dependency_rollups
         WHERE project_id = $1 AND fingerprint = ANY($2) AND day >= $3 ORDER BY day DESC, fingerprint, release LIMIT $4",
    )
    .bind(project_id)
    .bind(fingerprints)
    .bind(since)
    .bind(MAX_BASELINE_ROWS + 1)
    .fetch_all(&mut **tx)
    .await?;
    let capped = rows.len() as i64 > MAX_BASELINE_ROWS;
    let out = rows
        .iter()
        .take(MAX_BASELINE_ROWS as usize)
        .map(|r| RollupRow { fingerprint: r.get(0), release: r.get(1), day: r.get(2), calls: r.get(3), errors: r.get(4), buckets: r.get(5) })
        .collect();
    Ok((out, capped))
}

// ---------------------------------------------------------------------------------------------
// Examination of one error occurrence
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct JobAttempt {
    pub queue: String,
    pub attempt: i32,
    pub max_attempts: Option<i32>,
    /// `exhausted` | `will_retry`.
    pub outcome: Option<&'static str>,
    pub basis: Option<&'static str>,
    pub stalled_count: Option<i32>,
    pub backoff_delay_ms: Option<i64>,
    pub backoff_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallRow {
    pub span_event_id: Uuid,
    pub fingerprint: String,
    pub system: String,
    pub operation: Option<String>,
    pub target: Option<String>,
    pub shape: Option<String>,
    /// `causal_path` | `same_trace`.
    pub relation: &'static str,
    pub strength: Option<&'static str>,
    pub rule: Option<&'static str>,
    pub failed: bool,
    pub slow: bool,
    pub error_class: Option<String>,
    pub duration_ms: Option<f64>,
    pub release: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct Examined<'a> {
    pub event_id: Uuid,
    pub issue_id: Uuid,
    pub received_at: DateTime<Utc>,
    pub job: Option<&'a JobAttempt>,
}

/// Stores what examining an occurrence found. Idempotent: a re-examination (job retry,
/// regrouping) refreshes the rows it finds again — they keep the time they were first observed —
/// and removes the ones it no longer finds, so nothing counts twice and nothing withdrawn stays.
pub async fn store_examination(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, x: &Examined<'_>, calls: &[CallRow]) -> Result<()> {
    let job = x.job;
    sqlx::query(
        r#"INSERT INTO dependency_examinations (tenant_id, project_id, event_id, issue_id, received_at, queue, attempt, max_attempts,
                                               attempt_outcome, attempt_basis, stalled_count, backoff_delay_ms, backoff_type)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
           ON CONFLICT (project_id, event_id) DO UPDATE SET
             issue_id = EXCLUDED.issue_id, examined_at = now(), queue = EXCLUDED.queue, attempt = EXCLUDED.attempt,
             max_attempts = EXCLUDED.max_attempts, attempt_outcome = EXCLUDED.attempt_outcome, attempt_basis = EXCLUDED.attempt_basis,
             stalled_count = EXCLUDED.stalled_count, backoff_delay_ms = EXCLUDED.backoff_delay_ms, backoff_type = EXCLUDED.backoff_type"#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(x.event_id)
    .bind(x.issue_id)
    .bind(x.received_at)
    .bind(job.map(|j| j.queue.as_str()))
    .bind(job.map(|j| j.attempt))
    .bind(job.and_then(|j| j.max_attempts))
    .bind(job.and_then(|j| j.outcome))
    .bind(job.and_then(|j| j.basis))
    .bind(job.and_then(|j| j.stalled_count))
    .bind(job.and_then(|j| j.backoff_delay_ms))
    .bind(job.and_then(|j| j.backoff_type.as_deref()))
    .execute(&mut **tx)
    .await?;
    let found: Vec<Uuid> = calls.iter().map(|c| c.span_event_id).collect();
    sqlx::query("DELETE FROM dependency_occurrences WHERE project_id = $1 AND event_id = $2 AND span_event_id <> ALL($3)")
        .bind(project_id)
        .bind(x.event_id)
        .bind(&found)
        .execute(&mut **tx)
        .await?;
    for c in calls {
        sqlx::query(
            r#"INSERT INTO dependency_occurrences (tenant_id, project_id, event_id, span_event_id, issue_id, fingerprint, relation, strength, rule,
                                                  failed, slow, error_class, duration_ms, release, received_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
               ON CONFLICT (project_id, event_id, span_event_id) DO UPDATE SET
                 issue_id = EXCLUDED.issue_id, fingerprint = EXCLUDED.fingerprint, relation = EXCLUDED.relation, strength = EXCLUDED.strength,
                 rule = EXCLUDED.rule, failed = EXCLUDED.failed, slow = EXCLUDED.slow, error_class = EXCLUDED.error_class,
                 duration_ms = EXCLUDED.duration_ms, release = EXCLUDED.release"#,
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(x.event_id)
        .bind(c.span_event_id)
        .bind(x.issue_id)
        .bind(&c.fingerprint)
        .bind(c.relation)
        .bind(c.strength)
        .bind(c.rule)
        .bind(c.failed)
        .bind(c.slow)
        .bind(c.error_class.as_deref())
        .bind(c.duration_ms)
        .bind(c.release.as_deref())
        .bind(x.received_at)
        .execute(&mut **tx)
        .await?;
        // The newest description wins: a shape that was withheld once is filled in later.
        sqlx::query(
            r#"INSERT INTO dependency_calls (tenant_id, project_id, fingerprint, system, operation, target, shape)
               VALUES ($1, $2, $3, $4, $5, $6, $7)
               ON CONFLICT (project_id, fingerprint) DO UPDATE SET
                 system = EXCLUDED.system, operation = COALESCE(EXCLUDED.operation, dependency_calls.operation),
                 target = COALESCE(EXCLUDED.target, dependency_calls.target), shape = COALESCE(EXCLUDED.shape, dependency_calls.shape),
                 last_seen_at = now()"#,
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(&c.fingerprint)
        .bind(&c.system)
        .bind(c.operation.as_deref())
        .bind(c.target.as_deref())
        .bind(c.shape.as_deref())
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// An event that stopped being an occurrence (reclassified, deleted).
pub async fn forget_event(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<()> {
    for table in ["dependency_occurrences", "dependency_examinations"] {
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE project_id = $1 AND event_id = $2")))
            .bind(project_id)
            .bind(event_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// After occurrences of `issue_ids` were deleted (subject deletion): rows about events that
/// are no longer in the ledger go with them.
pub async fn forget_deleted_occurrences(tx: &mut Tx, project_id: Uuid, issue_ids: &[Uuid]) -> Result<u64> {
    if issue_ids.is_empty() {
        return Ok(0);
    }
    let mut n = 0;
    for table in ["dependency_occurrences", "dependency_examinations"] {
        n += sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM {table} c WHERE c.project_id = $1 AND c.issue_id = ANY($2)
               AND NOT EXISTS (SELECT 1 FROM issue_occurrences o WHERE o.project_id = c.project_id AND o.event_id = c.event_id)"
        )))
        .bind(project_id)
        .bind(issue_ids)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    }
    Ok(n)
}

/// Retention. Examination rows describe error events and go when the errors go; the baseline is
/// kept as long as the timeline it is compared with; a catalog entry nothing refers to any more
/// goes with the errors.
pub async fn delete_before(tx: &mut Tx, error_cutoff: DateTime<Utc>, timeline_cutoff: DateTime<Utc>) -> Result<u64> {
    let mut n = 0;
    for table in ["dependency_occurrences", "dependency_examinations"] {
        n += sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE received_at < $1")))
            .bind(error_cutoff)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    }
    n += sqlx::query("DELETE FROM dependency_rollups WHERE day < $1").bind(timeline_cutoff.date_naive()).execute(&mut **tx).await?.rows_affected();
    n += sqlx::query("DELETE FROM dependency_calls WHERE last_seen_at < $1").bind(error_cutoff).execute(&mut **tx).await?.rows_affected();
    Ok(n)
}

/// Retention of the short-term windows: buckets that started [`WINDOW_RETENTION_HOURS`] before `now`.
pub async fn delete_windows_before(tx: &mut Tx, now: DateTime<Utc>) -> Result<u64> {
    let cutoff = now - chrono::Duration::hours(WINDOW_RETENTION_HOURS);
    Ok(sqlx::query("DELETE FROM dependency_windows WHERE bucket_start < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected())
}

// ---------------------------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------------------------

/// Counts over the stored rows of one issue: how many of its occurrences were examined, the
/// queue attempts they were reported in, and per dependency call (fingerprint x relation x
/// error class) how many occurrences share it. No raw event is read.
pub async fn issue_counts(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH x AS (
          SELECT * FROM dependency_examinations WHERE project_id = $1 AND issue_id = $2 ORDER BY examined_at DESC LIMIT $3
        ), d AS (
          SELECT * FROM dependency_occurrences WHERE project_id = $1 AND issue_id = $2 ORDER BY observed_at DESC LIMIT $3
        ), g AS (
          SELECT d.fingerprint, d.relation, COALESCE(d.error_class, '') AS error_class,
                 count(DISTINCT d.event_id) AS occurrences,
                 count(DISTINCT d.event_id) FILTER (WHERE d.strength = 'proven') AS proven,
                 count(*) AS calls,
                 count(*) FILTER (WHERE d.failed) AS failed,
                 count(*) FILTER (WHERE d.slow) AS slow,
                 jsonb_agg(DISTINCT d.rule) FILTER (WHERE d.rule IS NOT NULL) AS rules,
                 percentile_cont(0.5) WITHIN GROUP (ORDER BY d.duration_ms) AS p50,
                 max(d.duration_ms) AS max_ms,
                 min(d.observed_at) AS first_observed_at, max(d.observed_at) AS last_observed_at,
                 (array_agg(d.event_id ORDER BY d.observed_at DESC, d.event_id))[1] AS sample_event,
                 (array_agg(d.span_event_id ORDER BY d.observed_at DESC, d.event_id))[1] AS sample_call,
                 (array_agg(d.release ORDER BY d.observed_at DESC, d.event_id))[1] AS sample_release
          FROM d GROUP BY d.fingerprint, d.relation, COALESCE(d.error_class, '')
        )
        SELECT jsonb_build_object(
          'examined', (SELECT count(*) FROM x),
          'capped', (SELECT count(*) FROM x) >= $3 OR (SELECT count(*) FROM d) >= $3,
          'with_causal_dependency', (SELECT count(DISTINCT event_id) FROM d WHERE relation = 'causal_path'),
          'with_any_dependency', (SELECT count(DISTINCT event_id) FROM d),
          'attempts', COALESCE((SELECT jsonb_agg(a.j ORDER BY a.n DESC, a.queue) FROM (
              SELECT x.queue, count(*) AS n, jsonb_build_object(
                       'queue_namespace', left(x.queue, 200), 'occurrences', count(*),
                       'first_attempts', count(*) FILTER (WHERE x.attempt <= 1),
                       'retry_attempts', count(*) FILTER (WHERE x.attempt > 1),
                       'exhausted', count(*) FILTER (WHERE x.attempt_outcome = 'exhausted'),
                       'will_retry', count(*) FILTER (WHERE x.attempt_outcome = 'will_retry'),
                       'outcome_basis', jsonb_agg(DISTINCT x.attempt_basis) FILTER (WHERE x.attempt_basis IS NOT NULL),
                       'max_attempt_seen', max(x.attempt), 'max_attempts', max(x.max_attempts),
                       'after_a_stall', count(*) FILTER (WHERE x.stalled_count > 0),
                       'backoff', jsonb_strip_nulls(jsonb_build_object('type', max(x.backoff_type), 'delay_ms', max(x.backoff_delay_ms)))) AS j
              FROM x WHERE x.queue IS NOT NULL GROUP BY x.queue ORDER BY n DESC LIMIT 10) a), '[]'::jsonb),
          'groups', COALESCE((SELECT jsonb_agg(t.j ORDER BY t.rank, t.occurrences DESC, t.fingerprint) FROM (
              SELECT g.fingerprint, g.occurrences, CASE g.relation WHEN 'causal_path' THEN 0 ELSE 1 END AS rank,
                     jsonb_build_object(
                       'fingerprint', g.fingerprint, 'relation', g.relation, 'error_class', NULLIF(g.error_class, ''),
                       'system', c.system, 'operation', c.operation, 'target', c.target, 'shape', c.shape,
                       'occurrences', g.occurrences, 'proven', g.proven, 'inferred_only', CASE g.relation WHEN 'causal_path' THEN g.occurrences - g.proven END,
                       'calls', g.calls, 'failed', g.failed, 'slow', g.slow, 'rules', COALESCE(g.rules, '[]'::jsonb),
                       'duration_ms', jsonb_build_object('p50', g.p50, 'max', g.max_ms),
                       'first_observed_at', g.first_observed_at, 'last_observed_at', g.last_observed_at,
                       'sample', jsonb_build_object('event_id', g.sample_event, 'call_event_id', g.sample_call, 'release', g.sample_release)) AS j
              FROM g LEFT JOIN dependency_calls c ON c.project_id = $1 AND c.fingerprint = g.fingerprint
              ORDER BY rank, g.occurrences DESC, g.fingerprint LIMIT $4) t), '[]'::jsonb))
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(MAX_ROLLUP_ROWS)
    .bind(MAX_GROUPS)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// What the examination of ONE occurrence stored: `None` when it was not examined (yet).
pub async fn event_calls(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'examined_at', x.examined_at, 'issue_id', x.issue_id,
          'attempt', CASE WHEN x.queue IS NOT NULL THEN jsonb_strip_nulls(jsonb_build_object(
              'queue_namespace', left(x.queue, 200), 'attempt', x.attempt, 'max_attempts', x.max_attempts, 'outcome', x.attempt_outcome,
              'outcome_basis', x.attempt_basis, 'stalled_count', x.stalled_count, 'backoff_delay_ms', x.backoff_delay_ms, 'backoff_type', x.backoff_type)) END,
          'calls', COALESCE((SELECT jsonb_agg(jsonb_build_object(
              'fingerprint', d.fingerprint, 'relation', d.relation, 'strength', d.strength, 'rule', d.rule, 'failed', d.failed, 'slow', d.slow,
              'error_class', d.error_class, 'duration_ms', d.duration_ms, 'call_event_id', d.span_event_id, 'release', d.release,
              'system', c.system, 'operation', c.operation, 'target', c.target, 'shape', c.shape)
              ORDER BY CASE d.relation WHEN 'causal_path' THEN 0 ELSE 1 END, d.failed DESC, d.duration_ms DESC NULLS LAST, d.span_event_id)
            FROM dependency_occurrences d LEFT JOIN dependency_calls c ON c.project_id = d.project_id AND c.fingerprint = d.fingerprint
            WHERE d.project_id = x.project_id AND d.event_id = x.event_id), '[]'::jsonb))
        FROM dependency_examinations x WHERE x.project_id = $1 AND x.event_id = $2
        "#,
    )
    .bind(project_id)
    .bind(event_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| r.get(0)))
}

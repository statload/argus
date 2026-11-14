//! Read queries behind the query API, the dashboard and MCP (one shared layer).
//!
//! Rules (RFC §12, §17): every query is tenant-scoped by RLS and carries the project predicate,
//! is time or key bounded, uses keyset pagination, and has a hard row limit. Rows are shaped as
//! JSON in SQL so API responses stay close to the stored facts.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

pub const MAX_ISSUES: i64 = 50;
pub const MAX_TIMELINE: i64 = 200;
pub const MAX_TRACE_EVENTS: i64 = 500;
pub const MAX_OCCURRENCES: i64 = 100;

fn col<T>(row: Option<sqlx::postgres::PgRow>) -> Option<T>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.map(|r| r.get::<T, _>(0))
}

/// Full detail of one event: raw payload, derived frames, artifact resolution, processing state.
pub async fn get_event(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'event_id', k.event_id,
          'kind', COALESCE(ev.kind, ee.kind),
          'name', ev.name,
          'received_at', COALESCE(ee.received_at, d.first_received_at),
          'occurred_at', COALESCE(ev.occurred_at, ee.occurred_at),
          'session_id', COALESCE(ev.session_id, ee.session_id),
          'trace_id', COALESCE(ev.trace_id, ee.trace_id),
          'release', COALESCE(ev.release, ee.release),
          'environment', COALESCE(ev.environment, ee.environment),
          'platform', COALESCE(ev.platform, ee.platform),
          'artifact_set_id', COALESCE(ev.artifact_set_id, ee.artifact_set_id),
          'raw', COALESCE(ee.payload, ev.payload),
          'raw_state', CASE WHEN ev.event_id IS NULL AND ee.event_id IS NOT NULL THEN 'timeline_expired' ELSE 'stored' END,
          'derived', ee.derived,
          'derived_version', ee.derived_version,
          'symbolication_status', CASE WHEN ee.event_id IS NULL THEN 'not_applicable' ELSE ee.symbolication_status END,
          'issue_id', ee.issue_id,
          'fingerprint', ee.fingerprint,
          'provisional', ee.provisional,
          'processed', EXISTS (SELECT 1 FROM processing_ledger l WHERE l.project_id = k.project_id AND l.event_id = k.event_id)
        )
        FROM (SELECT $1::uuid AS project_id, $2::uuid AS event_id) k
        LEFT JOIN error_events ee ON ee.project_id = k.project_id AND ee.event_id = k.event_id
        LEFT JOIN event_dedup d ON d.project_id = k.project_id AND d.event_id = k.event_id
        LEFT JOIN events ev ON ev.received_at = COALESCE(ee.received_at, d.first_received_at)
                           AND ev.project_id = k.project_id AND ev.event_id = k.event_id
        WHERE ee.event_id IS NOT NULL OR ev.event_id IS NOT NULL
        "#,
    )
    .bind(project_id)
    .bind(event_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(col(row))
}

/// Order of the issue list.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum IssueOrder {
    /// Priority (urgent first), then newest activity (docs/adr/0037). Issues without a priority
    /// (resolved, not assessed yet) come last, newest activity first.
    #[default]
    Priority,
    /// Newest activity first.
    LastSeen,
}

#[derive(Debug, Default, Clone)]
pub struct IssueFilter {
    pub state: Option<String>,
    pub release: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub query: Option<String>,
    pub order: IssueOrder,
    /// Keyset position: `(priority rank, last seen, id)`; the rank is ignored in `LastSeen` order.
    pub cursor: Option<(i16, DateTime<Utc>, Uuid)>,
    pub limit: i64,
    /// Only these priorities (`urgent`, `high`, `medium`, `low`).
    pub priorities: Option<Vec<String>>,
    /// Only issues new (introduced / escalated) in the newest release of their scope.
    pub new_in_release: bool,
    /// Only regressed issues (resolved and back).
    pub regressed: bool,
    /// Only issues whose errors made runs of a flow fail or be abandoned (or a flow regression).
    pub breaks_flow: bool,
    pub platform: Option<String>,
    /// Only issues with a suspect commit (as of the last priority assessment).
    pub has_suspect: bool,
    /// Only issues with a stored triage result (hypotheses).
    pub has_triage: bool,
    /// Only issues without a fix attempt (opened or merged).
    pub no_fix_attempt: bool,
    /// Muted issues (docs/adr/0041): `include` (default), `exclude` or `only`.
    pub muted: MutedFilter,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MutedFilter {
    #[default]
    Include,
    Exclude,
    Only,
}

impl MutedFilter {
    fn as_str(self) -> &'static str {
        match self {
            MutedFilter::Include => "include",
            MutedFilter::Exclude => "exclude",
            MutedFilter::Only => "only",
        }
    }
}

const ISSUE_JSON: &str = r#"
  jsonb_build_object(
    'id', i.id, 'short_id', i.short_id, 'title', i.title, 'culprit', i.culprit, 'error_type', i.error_type,
    'level', i.level, 'platform', i.platform, 'state', i.state, 'provisional', i.provisional, 'canary', i.canary,
    'occurrence_count', i.occurrence_count,
    'first_seen_at', i.first_seen_at, 'last_seen_at', i.last_seen_at,
    'first_occurred_at', i.first_occurred_at, 'last_occurred_at', i.last_occurred_at,
    'first_release', i.first_release, 'last_release', i.last_release,
    'resolved_at', i.resolved_at, 'resolved_in_release', i.resolved_in_release, 'merged_into', i.merged_into,
    'sessions_affected', (SELECT count(DISTINCT o.session_id) FROM issue_occurrences o WHERE o.project_id = i.project_id AND o.issue_id = i.id),
    'subjects_affected', (SELECT count(DISTINCT o.subject_id) FROM issue_occurrences o WHERE o.project_id = i.project_id AND o.issue_id = i.id),
    'priority', jsonb_build_object(
      'level', i.priority, 'summary', i.priority_summary, 'reasons', i.priority_reasons, 'since', i.priority_since,
      'assessed_at', i.priority_assessed_at, 'rule_version', i.priority_rule, 'pending', i.priority_dirty,
      'facts', jsonb_build_object(
        'kind', i.priority_facts->'kind', 'users', i.priority_facts->'users', 'basis', i.priority_facts->'basis',
        'breaks_flow', COALESCE(i.priority_facts->'breaks_flow', 'false'), 'breaks_critical_flow', COALESCE(i.priority_facts->'breaks_critical_flow', 'false'),
        'new_in_release', i.priority_facts->'new_in_release', 'regressed', i.state = 'regressed',
        'has_suspect', COALESCE(i.priority_facts->'has_suspect', 'false'), 'suspect_owner', i.priority_facts #> '{expensive,suspect_owner}',
        'evidence_limit', i.priority_facts #> '{expensive,evidence_limit}',
        'has_triage', COALESCE(i.priority_facts->'has_triage', 'false'), 'fix_attempts', COALESCE(i.priority_facts->'fix_attempts', '0'),
        'growth', i.priority_facts->'growth', 'uncertain', COALESCE(i.priority_facts->'uncertain', 'false'))),
    'mute', (SELECT jsonb_build_object('until', m.until, 'until_regression', m.until_regression, 'until_more_people', m.until_more_people,
                                       'people_at_mute', m.people_at_mute, 'reason', m.reason, 'muted_by', m.muted_by, 'muted_at', m.muted_at)
             FROM issue_mutes m WHERE m.issue_id = i.id AND (m.until IS NULL OR m.until > now())),
    'sampling', (SELECT jsonb_build_object('keep_per_hour', s.keep_per_hour) FROM issue_sampling s WHERE s.issue_id = i.id)
  )"#;

/// Issue list, by priority (default) or newest activity. Returns up to `limit + 1` rows (the
/// extra row tells the caller there is a next page), each with its sort key `(rank, last seen, id)`.
/// The priority is read from the issue row (written by the worker, docs/adr/0037): ordering and
/// filtering by it cost one index, no per-issue query.
pub async fn list_issues(tx: &mut Tx, project_id: Uuid, f: &IssueFilter) -> Result<Vec<(Value, i16, DateTime<Utc>, Uuid)>> {
    let limit = f.limit.clamp(1, MAX_ISSUES);
    let (keyset, order) = match f.order {
        IssueOrder::Priority => {
            ("($7::timestamptz IS NULL OR (i.priority_rank, i.last_seen_at, i.id) < ($10, $7, $8))", "i.priority_rank DESC, i.last_seen_at DESC, i.id DESC")
        }
        IssueOrder::LastSeen => ("($7::timestamptz IS NULL OR (i.last_seen_at, i.id) < ($7, $8))", "i.last_seen_at DESC, i.id DESC"),
    };
    let sql = format!(
        r#"
        SELECT {ISSUE_JSON}, i.priority_rank, i.last_seen_at, i.id
        FROM issues i
        WHERE i.project_id = $1 AND i.merged_into IS NULL AND i.occurrence_count > 0
          AND ($2::text IS NULL OR i.state = $2)
          AND ($3::timestamptz IS NULL OR i.last_seen_at >= $3)
          AND ($4::timestamptz IS NULL OR i.first_seen_at <= $4)
          AND ($5::text IS NULL OR EXISTS (
                SELECT 1 FROM issue_occurrences o WHERE o.project_id = i.project_id AND o.issue_id = i.id AND o.release = $5))
          AND ($6::text IS NULL OR i.title ILIKE '%' || $6 || '%' OR i.culprit ILIKE '%' || $6 || '%')
          AND {keyset}
          AND ($11::text[] IS NULL OR i.priority = ANY($11))
          AND (NOT $12 OR i.priority_facts->>'new_in_release' IS NOT NULL)
          AND (NOT $13 OR i.state = 'regressed')
          AND (NOT $14 OR i.priority_facts->>'breaks_flow' = 'true')
          AND ($15::text IS NULL OR i.platform = $15)
          AND (NOT $16 OR i.priority_facts->>'has_suspect' = 'true')
          AND (NOT $17 OR EXISTS (SELECT 1 FROM triage_runs t WHERE t.project_id = i.project_id AND t.issue_id = i.id AND t.outcome = 'hypotheses'))
          AND (NOT $18 OR NOT EXISTS (SELECT 1 FROM fix_attempts fa WHERE fa.project_id = i.project_id AND fa.issue_id = i.id AND fa.state <> 'abandoned'))
          AND ($19 = 'include' OR ($19 = 'only') = EXISTS (SELECT 1 FROM issue_mutes m WHERE m.issue_id = i.id AND (m.until IS NULL OR m.until > now())))
        ORDER BY {order}
        LIMIT $9
        "#
    );
    let like = f.query.as_ref().map(|q| q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(&f.state)
        .bind(f.from)
        .bind(f.to)
        .bind(&f.release)
        .bind(like)
        .bind(f.cursor.map(|c| c.1))
        .bind(f.cursor.map(|c| c.2))
        .bind(limit + 1)
        .bind(f.cursor.map_or(0, |c| c.0))
        .bind(&f.priorities)
        .bind(f.new_in_release)
        .bind(f.regressed)
        .bind(f.breaks_flow)
        .bind(&f.platform)
        .bind(f.has_suspect)
        .bind(f.has_triage)
        .bind(f.no_fix_attempt)
        .bind(f.muted.as_str())
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3))).collect())
}

/// Issue detail with fingerprints, release distribution and sample event ids. Follows merge
/// aliases, so an old issue URL resolves to where its events went.
pub async fn get_issue(tx: &mut Tx, project_id: Uuid, issue_ref: &str) -> Result<Option<Value>> {
    let id: Option<Uuid> = match Uuid::parse_str(issue_ref) {
        Ok(id) => sqlx::query("SELECT COALESCE(merged_into, id) FROM issues WHERE project_id = $1 AND id = $2")
            .bind(project_id)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .map(|r| r.get(0)),
        Err(_) => match issue_ref.trim_start_matches('#').parse::<i64>() {
            Ok(short) => sqlx::query("SELECT COALESCE(merged_into, id) FROM issues WHERE project_id = $1 AND short_id = $2")
                .bind(project_id)
                .bind(short)
                .fetch_optional(&mut **tx)
                .await?
                .map(|r| r.get(0)),
            Err(_) => None,
        },
    };
    let Some(id) = id else { return Ok(None) };
    let sql = format!(
        r#"
        SELECT {ISSUE_JSON} || jsonb_build_object(
          'fingerprints', COALESCE((SELECT jsonb_agg(jsonb_build_object(
                'fingerprint', f.fingerprint, 'grouping_version', f.grouping_version, 'provisional', f.provisional, 'components', f.components)
                ORDER BY f.created_at) FROM issue_fingerprints f WHERE f.issue_id = i.id), '[]'::jsonb),
          -- Grouping lineage (docs/adr/0035): the older-version issue this one was split from, and
          -- the issues split from this one.
          'grouping_version', i.grouping_version,
          'predecessor', (SELECT jsonb_build_object('id', p.id, 'short_id', p.short_id, 'title', p.title, 'state', p.state,
                                                    'grouping_version', p.grouping_version)
                          FROM issues p WHERE p.id = i.predecessor_id),
          'successors', COALESCE((SELECT jsonb_agg(x ORDER BY (x->>'short_id')::bigint) FROM (
                SELECT jsonb_build_object('id', s.id, 'short_id', s.short_id, 'title', s.title, 'state', s.state,
                                          'grouping_version', s.grouping_version) AS x
                FROM issues s WHERE s.project_id = i.project_id AND s.predecessor_id = i.id ORDER BY s.short_id LIMIT 50) l), '[]'::jsonb),
          'releases', COALESCE((SELECT jsonb_agg(x ORDER BY (x->>'count')::bigint DESC) FROM (
                SELECT jsonb_build_object('release', o.release, 'count', count(*), 'first', min(o.occurred_at), 'last', max(o.occurred_at)) AS x
                FROM issue_occurrences o WHERE o.project_id = i.project_id AND o.issue_id = i.id
                GROUP BY o.release ORDER BY count(*) DESC LIMIT 10) s), '[]'::jsonb),
          'environments', COALESCE((SELECT jsonb_agg(DISTINCT o.environment) FROM issue_occurrences o
                WHERE o.project_id = i.project_id AND o.issue_id = i.id AND o.environment IS NOT NULL), '[]'::jsonb),
          'sample_event_ids', COALESCE((SELECT jsonb_agg(s.event_id) FROM (
                SELECT o.event_id FROM issue_occurrences o WHERE o.project_id = i.project_id AND o.issue_id = i.id
                ORDER BY o.occurred_at DESC LIMIT 5) s), '[]'::jsonb),
          'symbolication', COALESCE((SELECT jsonb_object_agg(s.symbolication_status, s.n) FROM (
                SELECT e.symbolication_status, count(*) AS n FROM error_events e
                WHERE e.project_id = i.project_id AND e.issue_id = i.id GROUP BY 1) s), '{{}}'::jsonb)
        )
        FROM issues i WHERE i.project_id = $1 AND i.id = $2
        "#
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(id).fetch_optional(&mut **tx).await?;
    Ok(col(row))
}

/// Occurrences of an issue, newest first, keyset paginated on (occurred_at, event_id).
pub async fn issue_events(
    tx: &mut Tx,
    project_id: Uuid,
    issue_id: Uuid,
    cursor: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<Vec<(Value, DateTime<Utc>, Uuid)>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
                 'event_id', o.event_id, 'occurred_at', o.occurred_at, 'received_at', o.received_at, 'release', o.release,
                 'environment', o.environment, 'session_id', o.session_id, 'subject_id', o.subject_id,
                 'symbolication_status', e.symbolication_status, 'sampled', o.sampled,
                 'title', concat_ws(': ', e.derived #>> '{exceptions,0,type}', e.derived #>> '{exceptions,0,message}')),
               o.occurred_at, o.event_id
        FROM issue_occurrences o
        LEFT JOIN error_events e ON e.project_id = o.project_id AND e.event_id = o.event_id
        WHERE o.project_id = $1 AND o.issue_id = $2
          AND ($3::timestamptz IS NULL OR (o.occurred_at, o.event_id) < ($3, $4))
        ORDER BY o.occurred_at DESC, o.event_id DESC
        LIMIT $5
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(cursor.map(|c| c.0))
    .bind(cursor.map(|c| c.1))
    .bind(limit.clamp(1, MAX_OCCURRENCES) + 1)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
}

/// Sets an issue's lifecycle state. Returns the previous state, or None if not found.
///
/// Resolving takes the fix-verification snapshot (pre-fix rate, traffic of the fixed release so
/// far) in the same statement's transaction; any other state drops it.
pub async fn set_issue_state(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, state: &str, resolved_in_release: Option<&str>) -> Result<Option<String>> {
    let baseline = match state {
        "resolved" => Some(crate::regressions::fix_baseline(tx, project_id, issue_id, resolved_in_release).await?),
        _ => None,
    };
    let row = sqlx::query(
        r#"
        UPDATE issues i SET
          state = $3,
          resolved_at = CASE WHEN $3 = 'resolved' THEN now() ELSE NULL END,
          resolved_in_release = CASE WHEN $3 = 'resolved' THEN $4 ELSE NULL END,
          fix_baseline = $5
        FROM (SELECT id, state AS previous FROM issues WHERE project_id = $1 AND id = $2 FOR UPDATE) old
        WHERE i.id = old.id
        RETURNING old.previous
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(state)
    .bind(resolved_in_release)
    .bind(baseline)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(col(row))
}

pub(crate) const TIMELINE_EVENT_JSON: &str = r#"
  jsonb_strip_nulls(jsonb_build_object(
    'event_id', e.event_id, 'kind', e.kind, 'name', e.name, 'level', e.level,
    'occurred_at', e.occurred_at, 'received_at', e.received_at, 'sequence', e.sequence,
    'runtime_id', e.runtime_id, 'operation_id', e.operation_id,
    'trace_id', e.trace_id, 'span_id', e.span_id, 'parent_span_id', e.parent_span_id, 'request_id', e.request_id,
    'duration_ms', e.duration_ms, 'outcome', e.outcome, 'error_code', e.error_code,
    'release', e.release, 'platform', e.platform,
    'attributes', NULLIF(e.payload -> 'attributes', '{}'::jsonb),
    'span', e.payload -> 'span',
    'flags', e.payload -> 'flags', 'recorder', e.payload -> 'recorder',
    'exception', CASE WHEN e.payload ? 'exception' THEN jsonb_build_object(
        'type', e.payload #>> '{exception,values,0,type}',
        'message', e.payload #>> '{exception,values,0,message}',
        'handled', e.payload #> '{exception,handled}',
        'mechanism', e.payload #>> '{exception,mechanism}') END
  ))"#;

/// Session summary row (coverage facts for the timeline).
pub async fn get_session(tx: &mut Tx, project_id: Uuid, session_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query("SELECT to_jsonb(s) - 'tenant_id' - 'project_id' FROM sessions s WHERE s.project_id = $1 AND s.session_id = $2")
        .bind(project_id)
        .bind(session_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(col(row))
}

/// Timeline of a session in causal-ish order: (occurred_at, sequence, event_id).
/// `window` restricts to occurred_at in [from, to]. `since` bounds the partition scan.
pub async fn session_timeline(
    tx: &mut Tx,
    project_id: Uuid,
    session_id: Uuid,
    since: DateTime<Utc>,
    window: (Option<DateTime<Utc>>, Option<DateTime<Utc>>),
    cursor: Option<(DateTime<Utc>, Uuid)>,
    limit: i64,
) -> Result<Vec<(Value, DateTime<Utc>, Uuid)>> {
    let sql = format!(
        r#"
        SELECT {TIMELINE_EVENT_JSON}, e.occurred_at, e.event_id
        FROM events e
        WHERE e.project_id = $1 AND e.session_id = $2 AND e.received_at >= $3
          AND ($4::timestamptz IS NULL OR e.occurred_at >= $4)
          AND ($5::timestamptz IS NULL OR e.occurred_at <= $5)
          AND ($6::timestamptz IS NULL OR (e.occurred_at, e.event_id) > ($6, $7))
        ORDER BY e.occurred_at, e.event_id
        LIMIT $8
        "#
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(session_id)
        .bind(since)
        .bind(window.0)
        .bind(window.1)
        .bind(cursor.map(|c| c.0))
        .bind(cursor.map(|c| c.1))
        .bind(limit.clamp(1, MAX_TIMELINE) + 1)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
}

/// Every stored event of a trace (client spans, server spans, errors), oldest first.
pub async fn trace_events(tx: &mut Tx, project_id: Uuid, trace_id: &str, since: DateTime<Utc>) -> Result<Vec<Value>> {
    let sql = format!(
        r#"
        SELECT {TIMELINE_EVENT_JSON} || jsonb_build_object('session_id', e.session_id)
        FROM events e
        WHERE e.project_id = $1 AND e.trace_id = $2 AND e.received_at >= $3
        ORDER BY e.occurred_at, e.event_id
        LIMIT $4
        "#
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(trace_id).bind(since).bind(MAX_TRACE_EVENTS + 1).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Events sharing an operation id (client domain event ↔ server procedure), oldest first.
pub async fn operation_events(tx: &mut Tx, project_id: Uuid, operation_id: Uuid, since: DateTime<Utc>) -> Result<Vec<Value>> {
    let sql = format!(
        r#"
        SELECT {TIMELINE_EVENT_JSON} || jsonb_build_object('session_id', e.session_id)
        FROM events e
        WHERE e.project_id = $1 AND e.operation_id = $2 AND e.received_at >= $3
        ORDER BY e.occurred_at, e.event_id LIMIT 200
        "#
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(operation_id).bind(since).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Issue-level comparison of two releases inside a time window.
pub async fn compare_releases(tx: &mut Tx, project_id: Uuid, base: &str, target: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH occ AS (
          SELECT o.issue_id,
                 count(*) FILTER (WHERE o.release = $2) AS base_count,
                 count(*) FILTER (WHERE o.release = $3) AS target_count,
                 count(DISTINCT o.session_id) FILTER (WHERE o.release = $2) AS base_sessions,
                 count(DISTINCT o.session_id) FILTER (WHERE o.release = $3) AS target_sessions
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.release IN ($2, $3) AND o.occurred_at >= $4 AND o.occurred_at <= $5
          GROUP BY o.issue_id
        ), rel AS (
          SELECT
            (SELECT count(*) FROM sessions s WHERE s.project_id = $1 AND s.release = $2 AND s.last_seen_at >= $4 AND s.started_at <= $5) AS base_total,
            (SELECT count(*) FROM sessions s WHERE s.project_id = $1 AND s.release = $3 AND s.last_seen_at >= $4 AND s.started_at <= $5) AS target_total,
            (SELECT count(*) FROM sessions s WHERE s.project_id = $1 AND s.release = $2 AND s.crashed AND s.last_seen_at >= $4 AND s.started_at <= $5) AS base_crashed,
            (SELECT count(*) FROM sessions s WHERE s.project_id = $1 AND s.release = $3 AND s.crashed AND s.last_seen_at >= $4 AND s.started_at <= $5) AS target_crashed
        )
        SELECT jsonb_build_object(
          'base', jsonb_build_object('release', $2::text, 'sessions', rel.base_total, 'crashed_sessions', rel.base_crashed,
                                     'first_seen_at', (SELECT first_seen_at FROM releases WHERE project_id = $1 AND release = $2)),
          'target', jsonb_build_object('release', $3::text, 'sessions', rel.target_total, 'crashed_sessions', rel.target_crashed,
                                       'first_seen_at', (SELECT first_seen_at FROM releases WHERE project_id = $1 AND release = $3)),
          'issues', COALESCE((
            SELECT jsonb_agg(x ORDER BY (x->>'target_count')::bigint DESC, (x->>'base_count')::bigint DESC) FROM (
              SELECT jsonb_build_object(
                'issue_id', i.id, 'short_id', i.short_id, 'title', i.title, 'culprit', i.culprit, 'state', i.state,
                'provisional', i.provisional,
                'base_count', occ.base_count, 'target_count', occ.target_count,
                'base_sessions', occ.base_sessions, 'target_sessions', occ.target_sessions,
                'classification', CASE
                    WHEN occ.base_count = 0 AND i.first_release = $3 THEN 'new_in_target'
                    WHEN occ.base_count = 0 THEN 'only_in_target'
                    WHEN occ.target_count = 0 THEN 'only_in_base'
                    WHEN i.state = 'regressed' THEN 'regressed'
                    ELSE 'in_both' END) AS x
              FROM occ JOIN issues i ON i.id = occ.issue_id
              ORDER BY occ.target_count DESC, occ.base_count DESC
              LIMIT 50) s), '[]'::jsonb),
          'issue_groups_total', (SELECT count(*) FROM occ)
        )
        FROM rel
        "#,
    )
    .bind(project_id)
    .bind(base)
    .bind(target)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

pub async fn list_releases(tx: &mut Tx, project_id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object('release', r.release, 'first_seen_at', r.first_seen_at, 'last_seen_at', r.last_seen_at,
          'sessions', (SELECT count(*) FROM sessions s WHERE s.project_id = r.project_id AND s.release = r.release),
          'crashed_sessions', (SELECT count(*) FROM sessions s WHERE s.project_id = r.project_id AND s.release = r.release AND s.crashed),
          'error_occurrences', (SELECT count(*) FROM issue_occurrences o WHERE o.project_id = r.project_id AND o.release = r.release))
        FROM releases r WHERE r.project_id = $1 ORDER BY r.first_seen_at DESC LIMIT 100
        "#,
    )
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

pub async fn list_sessions(tx: &mut Tx, project_id: Uuid, subject_id: Option<&str>, only_errors: bool, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT to_jsonb(s) - 'tenant_id' - 'project_id' FROM sessions s
        WHERE s.project_id = $1 AND ($2::text IS NULL OR s.subject_id = $2) AND (NOT $3 OR s.error_count > 0)
        ORDER BY s.last_seen_at DESC LIMIT $4
        "#,
    )
    .bind(project_id)
    .bind(subject_id)
    .bind(only_errors)
    .bind(limit.clamp(1, 100))
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Hourly error occurrence counts (dashboard chart), bounded to 14 days.
pub async fn error_series(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object('hour', h, 'count', COALESCE(c.n, 0))
        FROM generate_series(date_trunc('hour', $2::timestamptz), date_trunc('hour', $3::timestamptz), interval '1 hour') h
        LEFT JOIN (
          SELECT date_trunc('hour', o.received_at) AS hr, count(*) AS n FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.received_at >= $2 AND o.received_at <= $3 GROUP BY 1
        ) c ON c.hr = h
        ORDER BY h
        "#,
    )
    .bind(project_id)
    .bind(from.max(to - chrono::Duration::days(14)))
    .bind(to)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

pub const MAX_VITALS_ROUTES: i64 = 100;

/// p75 of each Web Vital per route, from the browser SDK's `navigation` / `web_vitals` events
/// (one per page view). Busiest routes first; fetches `limit + 1` rows so the caller can tell
/// whether routes were cut off.
///
/// Values are client-reported JSON: only non-negative numbers below 1e9 are aggregated, so one
/// hostile event can neither break the cast nor drag a percentile to infinity.
pub async fn web_vitals_by_route(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        WITH pv AS (
          SELECT COALESCE(NULLIF(left(e.payload #>> '{attributes,route}', 512), ''), '(unknown)') AS route,
                 e.payload -> 'attributes' AS a
          FROM events e
          WHERE e.project_id = $1 AND e.kind = 'navigation' AND e.name = 'web_vitals'
            AND e.received_at >= $2 AND e.received_at <= $3
        ), top AS (
          SELECT route, count(*) AS page_views FROM pv GROUP BY route ORDER BY page_views DESC, route LIMIT $4
        ), m AS (
          SELECT pv.route, k.name AS metric,
                 CASE WHEN jsonb_typeof(pv.a #> ARRAY[k.name, 'value']) = 'number'
                      THEN (pv.a #>> ARRAY[k.name, 'value'])::numeric END AS value
          FROM pv JOIN top USING (route)
          CROSS JOIN (VALUES ('lcp'), ('cls'), ('inp'), ('ttfb'), ('fcp')) AS k(name)
        ), ok AS (
          SELECT route, metric, value FROM m WHERE value >= 0 AND value < 1e9
        ), agg AS (
          SELECT route, metric, count(*) AS samples,
                 percentile_cont(0.75) WITHIN GROUP (ORDER BY value::double precision) AS p75
          FROM ok GROUP BY route, metric
        )
        SELECT jsonb_build_object(
          'route', t.route,
          'page_views', t.page_views,
          'metrics', COALESCE((SELECT jsonb_object_agg(a.metric, jsonb_build_object('p75', a.p75, 'samples', a.samples))
                               FROM agg a WHERE a.route = t.route), '{}'::jsonb))
        FROM top t ORDER BY t.page_views DESC, t.route
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(limit.clamp(1, MAX_VITALS_ROUTES) + 1)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// p75 of each mobile screen metric per (platform, route), from the React Native SDK's
/// `navigation` / `screen_vitals` events (one per screen view). Busiest screens first; fetches
/// `limit + 1` rows so the caller can tell whether screens were cut off.
///
/// For the stall metrics `value` is the longest stall of a view and is 0 for most views, so the
/// row also says how many views had one at all (`affected`). Values are client-reported JSON and
/// filtered exactly as in [`web_vitals_by_route`].
pub async fn mobile_screen_vitals(
    tx: &mut Tx,
    project_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
    platform: Option<&str>,
) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        WITH sv AS (
          SELECT e.platform,
                 COALESCE(NULLIF(left(e.payload #>> '{attributes,route}', 512), ''), '(unknown)') AS route,
                 e.payload -> 'attributes' AS a
          FROM events e
          WHERE e.project_id = $1 AND e.kind = 'navigation' AND e.name = 'screen_vitals'
            AND e.received_at >= $2 AND e.received_at <= $3
            AND e.platform IN ('ios', 'android') AND ($5::text IS NULL OR e.platform = $5)
        ), top AS (
          SELECT platform, route, count(*) AS views FROM sv GROUP BY platform, route
          ORDER BY views DESC, route, platform LIMIT $4
        ), m AS (
          SELECT sv.platform, sv.route, k.name AS metric,
                 CASE WHEN jsonb_typeof(sv.a #> ARRAY[k.name, 'value']) = 'number'
                      THEN (sv.a #>> ARRAY[k.name, 'value'])::numeric END AS value
          FROM sv JOIN top USING (platform, route)
          CROSS JOIN (VALUES ('transition'), ('js_stall'), ('hang')) AS k(name)
        ), ok AS (
          SELECT platform, route, metric, value FROM m WHERE value >= 0 AND value < 1e9
        ), agg AS (
          SELECT platform, route, metric, count(*) AS samples, count(*) FILTER (WHERE value > 0) AS affected,
                 percentile_cont(0.75) WITHIN GROUP (ORDER BY value::double precision) AS p75
          FROM ok GROUP BY platform, route, metric
        )
        SELECT jsonb_build_object(
          'platform', t.platform,
          'route', t.route,
          'views', t.views,
          'metrics', COALESCE((SELECT jsonb_object_agg(a.metric,
                                 jsonb_build_object('p75', a.p75, 'samples', a.samples)
                                 || CASE WHEN a.metric IN ('js_stall', 'hang') THEN jsonb_build_object('affected', a.affected) ELSE '{}'::jsonb END)
                               FROM agg a WHERE a.platform = t.platform AND a.route = t.route), '{}'::jsonb))
        FROM top t ORDER BY t.views DESC, t.route, t.platform
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(limit.clamp(1, MAX_VITALS_ROUTES) + 1)
    .bind(platform)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// App starts per platform, from the React Native SDK's `navigation` / `app_start` events: how
/// many, how many of each type, how many the SDK excluded and why, and the p75 of each metric
/// (`cold_start`, `warm_start`, `js_boot`). An excluded start carries no value, so it is counted
/// but never part of a percentile.
pub async fn mobile_app_starts(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, platform: Option<&str>) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        WITH st AS (
          SELECT e.platform, e.payload -> 'attributes' AS a
          FROM events e
          WHERE e.project_id = $1 AND e.kind = 'navigation' AND e.name = 'app_start'
            AND e.received_at >= $2 AND e.received_at <= $3
            AND e.platform IN ('ios', 'android') AND ($4::text IS NULL OR e.platform = $4)
        ), totals AS (
          SELECT platform, count(*) AS starts,
                 count(*) FILTER (WHERE a ->> 'start_type' = 'cold') AS cold,
                 count(*) FILTER (WHERE a ->> 'start_type' = 'warm') AS warm
          FROM st GROUP BY platform
        ), ex AS (
          SELECT platform, left(a ->> 'excluded', 64) AS reason, count(*) AS n
          FROM st WHERE jsonb_typeof(a -> 'excluded') = 'string' GROUP BY 1, 2
        ), m AS (
          SELECT st.platform, k.name AS metric,
                 CASE WHEN jsonb_typeof(st.a #> ARRAY[k.name, 'value']) = 'number'
                      THEN (st.a #>> ARRAY[k.name, 'value'])::numeric END AS value
          FROM st CROSS JOIN (VALUES ('cold_start'), ('warm_start'), ('js_boot')) AS k(name)
        ), agg AS (
          SELECT platform, metric, count(*) AS samples,
                 percentile_cont(0.75) WITHIN GROUP (ORDER BY value::double precision) AS p75
          FROM m WHERE value >= 0 AND value < 1e9 GROUP BY platform, metric
        )
        SELECT jsonb_build_object(
          'platform', t.platform,
          'starts', t.starts,
          'cold', t.cold,
          'warm', t.warm,
          'excluded', COALESCE((SELECT jsonb_object_agg(ex.reason, ex.n) FROM ex WHERE ex.platform = t.platform), '{}'::jsonb),
          'metrics', COALESCE((SELECT jsonb_object_agg(a.metric, jsonb_build_object('p75', a.p75, 'samples', a.samples))
                               FROM agg a WHERE a.platform = t.platform), '{}'::jsonb))
        FROM totals t ORDER BY t.platform
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(platform)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// SDK/collector health: what clients report about their own queues, drops and capabilities.
pub async fn sdk_health(tx: &mut Tx, project_id: Uuid, since: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH h AS (
          SELECT e.platform, e.release, e.payload, e.occurred_at, e.runtime_id,
                 row_number() OVER (PARTITION BY e.runtime_id ORDER BY e.occurred_at DESC) AS rn
          FROM events e
          WHERE e.project_id = $1 AND e.kind = 'health' AND e.received_at >= $2
            -- monitor check-ins share the kind (never sampled) but are not SDK health reports
            AND e.name IS DISTINCT FROM 'argus.monitor.checkin'
        ), latest AS (SELECT * FROM h WHERE rn = 1 ORDER BY occurred_at DESC LIMIT 200)
        SELECT jsonb_build_object(
          'since', $2::timestamptz,
          'runtimes_reporting', (SELECT count(*) FROM latest),
          'by_platform', COALESCE((SELECT jsonb_agg(x) FROM (
              SELECT jsonb_build_object('platform', platform, 'runtimes', count(*),
                       'queue_depth_max', max(NULLIF(payload #>> '{attributes,queue_depth}', '')::numeric),
                       'last_report_at', max(occurred_at)) AS x
              FROM latest GROUP BY platform) s), '[]'::jsonb),
          'drops_by_reason', COALESCE((SELECT jsonb_object_agg(k, total) FROM (
              SELECT d.k, sum(d.v::numeric) AS total
              FROM h, jsonb_each_text(CASE WHEN jsonb_typeof(h.payload #> '{attributes,dropped}') = 'object'
                                           THEN h.payload #> '{attributes,dropped}' ELSE '{}'::jsonb END) AS d(k, v)
              WHERE d.v ~ '^[0-9]{1,12}$' GROUP BY d.k) s), '{}'::jsonb),
          'sessions', (SELECT jsonb_build_object('total', count(*), 'with_drops', count(*) FILTER (WHERE sdk_dropped > 0),
                                                 'crashed', count(*) FILTER (WHERE crashed), 'sdk_dropped', COALESCE(sum(sdk_dropped), 0))
                       FROM sessions s WHERE s.project_id = $1 AND s.last_seen_at >= $2),
          'symbolication', COALESCE((SELECT jsonb_object_agg(symbolication_status, n) FROM (
              SELECT symbolication_status, count(*) AS n FROM error_events
              WHERE project_id = $1 AND received_at >= $2 GROUP BY 1) s), '{}'::jsonb),
          'recent_reports', COALESCE((SELECT jsonb_agg(jsonb_build_object(
              'platform', platform, 'release', release, 'occurred_at', occurred_at, 'runtime_id', runtime_id,
              'attributes', payload -> 'attributes') ORDER BY occurred_at DESC)
              FROM (SELECT * FROM latest LIMIT 20) l), '[]'::jsonb)
        )
        "#,
    )
    .bind(project_id)
    .bind(since)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// Latest error events of an issue with their derived frames (for investigation bundles).
pub async fn issue_samples(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'event_id', e.event_id, 'occurred_at', e.occurred_at, 'received_at', e.received_at, 'kind', e.kind,
          'release', e.release, 'environment', e.environment, 'platform', e.platform,
          'artifact_set_id', e.artifact_set_id, 'session_id', e.session_id, 'trace_id', e.trace_id,
          'operation_id', e.payload ->> 'operation_id', 'request_id', e.payload ->> 'request_id',
          'symbolication_status', e.symbolication_status, 'derived', e.derived,
          'exception_meta', jsonb_build_object('handled', e.payload #> '{exception,handled}', 'fatal', e.payload #> '{exception,fatal}',
                                               'mechanism', e.payload #>> '{exception,mechanism}'),
          'crash_context', e.payload -> 'crash_context',
          'device', e.payload -> 'device', 'app', e.payload -> 'app',
          'attributes', e.payload -> 'attributes',
          'flags', e.payload -> 'flags', 'recorder', e.payload -> 'recorder')
        FROM error_events e
        WHERE e.project_id = $1 AND e.issue_id = $2
        ORDER BY (e.symbolication_status = 'symbolicated') DESC, e.occurred_at DESC
        LIMIT $3
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(limit.clamp(1, 10))
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

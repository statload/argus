//! Reads behind the flow API (docs/adr/0013). Rates, series and comparisons come from the hour
//! buckets; only "which runs are stuck and what else happened to them" reads `flow_runs`, and
//! that by flow + time with a limit. Errors are attached to a run by its `operation_id` and by
//! proven causal links (docs/adr/0011) — never by having happened around the same time.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

use super::evaluate::FlowStats;
use super::histogram_from;
use crate::{Result, Tx};

pub const MAX_STUCK_RUNS: i64 = 50;
/// Newest stuck runs examined for "where did they stop".
pub const MAX_STOPPED_AT_RUNS: i64 = 5000;
/// Operations of an issue's occurrences looked up as flow runs.
pub const MAX_ISSUE_OPERATIONS: i64 = 5000;
pub const MAX_LISTED_SIGNALS: i64 = 200;

/// Which buckets a read covers. `None` = every value.
#[derive(Debug, Clone, Copy)]
pub struct Filter<'a> {
    pub environment: Option<&'a str>,
    pub platform: Option<&'a str>,
    pub release: Option<&'a str>,
    /// `[from, to)` on the bucket hour (server receive time of a run's first event).
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    Flow,
    Release,
    /// Environment + platform, as `environment|platform`.
    Scope,
    /// Time buckets of this many hours; the key is the bucket start (RFC 3339, UTC).
    Hours(i32),
}

const FILTER_SQL: &str = "b.project_id = $1 AND b.bucket_at >= $2 AND b.bucket_at < $3
                          AND ($4::text IS NULL OR b.environment = $4) AND ($5::text IS NULL OR b.platform = $5)
                          AND ($6::text IS NULL OR b.release = $6) AND ($7::text IS NULL OR b.flow = $7)";

fn group_sql(group: GroupBy) -> String {
    match group {
        GroupBy::Flow => "b.flow".into(),
        GroupBy::Release => "b.release".into(),
        GroupBy::Scope => "b.environment || '|' || b.platform".into(),
        GroupBy::Hours(h) => format!(
            "to_char(date_bin(make_interval(hours => {}), b.bucket_at, '2000-01-01T00:00:00Z'::timestamptz) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
            h.clamp(1, 24 * 31)
        ),
    }
}

/// Flow counters over the filtered buckets, grouped. Three grouped queries (counters, duration
/// histograms, error codes), each bounded by the buckets in the window.
pub async fn stats(tx: &mut Tx, project_id: Uuid, f: &Filter<'_>, flow: Option<&str>, group: GroupBy) -> Result<BTreeMap<String, FlowStats>> {
    let g = group_sql(group);
    let mut out: BTreeMap<String, FlowStats> = BTreeMap::new();
    macro_rules! bind_filter {
        ($q:expr) => {
            $q.bind(project_id).bind(f.from).bind(f.to).bind(f.environment).bind(f.platform).bind(f.release).bind(flow)
        };
    }
    let sql = format!(
        "SELECT {g} AS g,
                sum(b.started)::bigint AS started, sum(b.completed)::bigint AS completed, sum(b.failed)::bigint AS failed,
                sum(b.cancelled)::bigint AS cancelled, sum(b.abandoned)::bigint AS abandoned,
                sum(b.implied_starts)::bigint AS implied_starts, sum(b.late_results)::bigint AS late_results,
                sum(b.sessions_started)::bigint AS s0, sum(b.sessions_settled)::bigint AS s1, sum(b.sessions_completed)::bigint AS s2,
                sum(b.sessions_failed)::bigint AS s3, sum(b.sessions_cancelled)::bigint AS s4, sum(b.sessions_abandoned)::bigint AS s5,
                sum(b.subjects_started)::bigint AS u0, sum(b.subjects_settled)::bigint AS u1, sum(b.subjects_completed)::bigint AS u2,
                sum(b.subjects_failed)::bigint AS u3, sum(b.subjects_cancelled)::bigint AS u4, sum(b.subjects_abandoned)::bigint AS u5,
                sum(b.duration_sum_ms)::double precision AS duration_sum_ms
         FROM flow_buckets b WHERE {FILTER_SQL} GROUP BY 1"
    );
    for r in bind_filter!(sqlx::query(sqlx::AssertSqlSafe(sql))).fetch_all(&mut **tx).await? {
        let s = out.entry(r.get("g")).or_default();
        s.started = r.get("started");
        s.completed = r.get("completed");
        s.failed = r.get("failed");
        s.cancelled = r.get("cancelled");
        s.abandoned = r.get("abandoned");
        s.implied_starts = r.get("implied_starts");
        s.late_results = r.get("late_results");
        s.sessions = ["s0", "s1", "s2", "s3", "s4", "s5"].map(|c| r.get(c));
        s.subjects = ["u0", "u1", "u2", "u3", "u4", "u5"].map(|c| r.get(c));
        s.duration_sum_ms = r.get("duration_sum_ms");
    }
    for (column, is_hist) in [("duration_hist", true), ("failed_codes", false)] {
        let sql = format!(
            "SELECT {g} AS g, h.key, sum(h.value::bigint)::bigint AS n FROM flow_buckets b, jsonb_each_text(b.{column}) h WHERE {FILTER_SQL} GROUP BY 1, 2"
        );
        for r in bind_filter!(sqlx::query(sqlx::AssertSqlSafe(sql))).fetch_all(&mut **tx).await? {
            let s = out.entry(r.get("g")).or_default();
            let (key, n): (String, i64) = (r.get("key"), r.get("n"));
            if is_hist {
                s.duration.merge(&histogram_from(std::iter::once((key.as_str(), n))));
            } else if n > 0 {
                *s.failed_codes.entry(key).or_insert(0) += n;
            }
        }
    }
    Ok(out)
}

/// The project's flows as registered: name, critical flag, timeout setting and derived value.
/// The second value is the number of events of flows that were NOT tracked (over the limit).
pub async fn registry(tx: &mut Tx, project_id: Uuid) -> Result<(HashMap<String, Value>, i64)> {
    let rows = sqlx::query(
        "SELECT name, overflow_events,
                jsonb_build_object('critical', critical, 'timeout_secs', timeout_secs, 'derived_timeout_secs', derived_timeout_secs,
                                   'derived_at', derived_at, 'first_seen_at', first_seen_at, 'last_seen_at', last_seen_at) AS j
         FROM flows WHERE project_id = $1",
    )
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut overflow = 0;
    let mut out = HashMap::new();
    for r in &rows {
        let name: String = r.get("name");
        if name.is_empty() {
            overflow = r.get("overflow_events");
        } else {
            out.insert(name, r.get("j"));
        }
    }
    Ok((out, overflow))
}

const SIGNAL_ISSUE_JSON: &str = "jsonb_build_object(
    'signal', si.signal, 'key', si.key, 'environment', NULLIF(si.environment, ''), 'platform', NULLIF(si.platform, ''),
    'state', si.state, 'release', si.release, 'incidents', si.incidents, 'opened_at', si.opened_at, 'recovered_at', si.recovered_at,
    'issue_id', i.id, 'short_id', i.short_id, 'title', i.title, 'issue_state', i.state, 'level', i.level)";

/// Signals with an incident that is still open, newest first. `flow`: only this flow's.
pub async fn open_signals(tx: &mut Tx, project_id: Uuid, flow: Option<&str>) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {SIGNAL_ISSUE_JSON} FROM signal_issues si JOIN issues i ON i.id = si.issue_id
         WHERE si.project_id = $1 AND si.state = 'open'
           AND ($2::text IS NULL OR (si.key = $2 AND si.signal IN ('flow_failure', 'flow_abandonment', 'flow_duration')))
         ORDER BY si.opened_at DESC LIMIT $3"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(flow).bind(MAX_LISTED_SIGNALS).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// The signal(s) an issue stands for, with the verdict each release got. Empty for an ordinary
/// (fingerprint) issue.
pub async fn issue_signals(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {SIGNAL_ISSUE_JSON} || jsonb_build_object('releases', COALESCE((
             SELECT jsonb_agg(jsonb_build_object('release', s.release, 'verdict', s.verdict, 'verdict_at', s.verdict_at, 'regressed_at', s.regressed_at,
                                                 'recovered_at', s.recovered_at, 'superseded_by', s.superseded_by, 'alerted_at', s.alerted_at,
                                                 'evidence', s.evidence) ORDER BY s.regressed_at DESC)
             FROM (SELECT * FROM release_signals s
                   WHERE s.project_id = si.project_id AND s.environment = si.environment AND s.platform = si.platform
                     AND s.signal = si.signal AND s.key = si.key
                   ORDER BY s.regressed_at DESC LIMIT 10) s), '[]'::jsonb))
         FROM signal_issues si JOIN issues i ON i.id = si.issue_id
         WHERE si.project_id = $1 AND si.issue_id = $2"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Stored signal rows of a release (regressed, recovered, superseded), per scope, with the
/// persisted summary of the last evaluation. One entry per environment + platform that has
/// either.
pub async fn release_signals(tx: &mut Tx, project_id: Uuid, release: &str, environment: Option<&str>, platform: Option<&str>) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        WITH scopes AS (
          SELECT environment, platform FROM release_signal_scopes WHERE project_id = $1 AND release = $2
          UNION
          SELECT environment, platform FROM release_signals WHERE project_id = $1 AND release = $2
        )
        SELECT jsonb_build_object(
          'environment', NULLIF(sc.environment, ''), 'platform', NULLIF(sc.platform, ''),
          'evaluated_at', (SELECT e.evaluated_at FROM release_signal_scopes e
                           WHERE e.project_id = $1 AND e.release = $2 AND e.environment = sc.environment AND e.platform = sc.platform),
          'summary', (SELECT e.summary FROM release_signal_scopes e
                      WHERE e.project_id = $1 AND e.release = $2 AND e.environment = sc.environment AND e.platform = sc.platform),
          'signals', COALESCE((SELECT jsonb_agg(x.j ORDER BY x.regressed_at DESC, x.signal, x.key) FROM (
              SELECT jsonb_build_object(
                       'signal', s.signal, 'key', s.key, 'verdict', s.verdict, 'verdict_at', s.verdict_at, 'regressed_at', s.regressed_at,
                       'recovered_at', s.recovered_at, 'superseded_by', s.superseded_by, 'alerted_at', s.alerted_at, 'alerts', s.alerts,
                       'evidence', s.evidence,
                       'issue', (SELECT jsonb_build_object('id', i.id, 'short_id', i.short_id, 'title', i.title, 'state', i.state, 'level', i.level)
                                 FROM issues i WHERE i.id = s.issue_id)) AS j,
                     s.regressed_at, s.signal, s.key
              FROM release_signals s
              WHERE s.project_id = $1 AND s.release = $2 AND s.environment = sc.environment AND s.platform = sc.platform
              ORDER BY s.regressed_at DESC, s.signal, s.key LIMIT $5) x), '[]'::jsonb))
        FROM scopes sc
        WHERE ($3::text IS NULL OR sc.environment = $3) AND ($4::text IS NULL OR sc.platform = $4)
        ORDER BY sc.environment, sc.platform
        "#,
    )
    .bind(project_id)
    .bind(release)
    .bind(environment)
    .bind(platform)
    .bind(MAX_LISTED_SIGNALS)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Per release and scope: adoption and how many signal keys are regressed (release list badges).
pub async fn release_signal_summaries(tx: &mut Tx, project_id: Uuid) -> Result<Value> {
    let row = sqlx::query(
        r#"
        SELECT COALESCE(jsonb_object_agg(s.release, s.j), '{}'::jsonb) FROM (
          SELECT e.release, jsonb_agg(jsonb_build_object(
                   'environment', NULLIF(e.environment, ''), 'platform', NULLIF(e.platform, ''), 'evaluated_at', e.evaluated_at,
                   'adoption', e.summary -> 'adoption', 'counts', e.summary -> 'counts', 'summary', e.summary,
                   -- From the rows, not the summary: a later release can end this one's regressions without re-evaluating it.
                   'regressed', (SELECT count(*) FROM release_signals v
                                 WHERE v.project_id = e.project_id AND v.environment = e.environment AND v.platform = e.platform
                                   AND v.release = e.release AND v.verdict = 'regressed'))
                   ORDER BY e.environment, e.platform) AS j
          FROM release_signal_scopes e WHERE e.project_id = $1 GROUP BY e.release) s
        "#,
    )
    .bind(project_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// Release scopes (environment, platform) that reported a release.
pub async fn release_scopes(tx: &mut Tx, project_id: Uuid, release: &str, environment: Option<&str>, platform: Option<&str>) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query(
        "SELECT environment, platform FROM release_scopes
         WHERE project_id = $1 AND release = $2 AND ($3::text IS NULL OR environment = $3) AND ($4::text IS NULL OR platform = $4)
         ORDER BY environment, platform",
    )
    .bind(project_id)
    .bind(release)
    .bind(environment)
    .bind(platform)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get("environment"), r.get("platform"))).collect())
}

/// New sessions and stored events per day and release in one environment + platform: how a
/// rollout progressed. At most 14 days × 20 releases.
pub async fn adoption_series(tx: &mut Tx, project_id: Uuid, environment: &str, platform: &str, from: DateTime<Utc>) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object('day', d.day, 'sessions', d.sessions, 'events', d.events, 'releases', d.releases) FROM (
          SELECT day, sum(sessions)::bigint AS sessions, sum(events)::bigint AS events,
                 (jsonb_agg(jsonb_build_object('release', release, 'sessions', sessions, 'events', events) ORDER BY sessions DESC, events DESC, release))
                   AS releases
          FROM (SELECT (date_trunc('day', bucket_at AT TIME ZONE 'UTC'))::date AS day, release, sum(sessions)::bigint AS sessions, sum(events)::bigint AS events
                FROM release_traffic
                WHERE project_id = $1 AND environment = $2 AND platform = $3 AND bucket_at >= $4
                GROUP BY 1, 2) t
          GROUP BY day ORDER BY day DESC LIMIT 15) d
        ORDER BY d.day
        "#,
    )
    .bind(project_id)
    .bind(environment)
    .bind(platform)
    .bind(from)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Sum of the drops SDKs reported in sessions active in the window (`sdk.health`).
pub async fn sdk_dropped(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<i64> {
    let row = sqlx::query("SELECT COALESCE(sum(sdk_dropped), 0)::bigint FROM sessions WHERE project_id = $1 AND last_seen_at >= $2 AND started_at < $3")
        .bind(project_id)
        .bind(from)
        .bind(to)
        .fetch_one(&mut **tx)
        .await?;
    Ok(row.get(0))
}

const RUN_FILTER_SQL: &str = "r.project_id = $1 AND r.flow = $2 AND r.received_at >= $3 AND r.received_at < $4 AND r.outcome = ANY($5)
                              AND ($6::text IS NULL OR r.environment = $6) AND ($7::text IS NULL OR r.platform = $7)
                              AND ($8::text IS NULL OR r.release = $8)";

/// The newest runs of a flow with one of the given outcomes, each with the errors proven to
/// belong to it. `received_at` (server clock) is the window, as for the buckets.
pub async fn stuck_runs(tx: &mut Tx, project_id: Uuid, flow: &str, f: &Filter<'_>, outcomes: &[String], limit: i64) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT r.operation_id, r.platform, r.session_id, jsonb_build_object(
           'operation_id', r.operation_id, 'outcome', r.outcome, 'platform', NULLIF(r.platform, ''), 'environment', NULLIF(r.environment, ''),
           'release', NULLIF(r.release, ''), 'session_id', r.session_id, 'subject_id', r.subject_id, 'critical', r.critical,
           'started_at', r.started_at, 'received_at', r.received_at, 'finished_at', r.finished_at, 'deadline_at', r.deadline_at,
           'error_code', r.error_code, 'duration_ms', r.duration_ms, 'start_event_seen', r.start_seen, 'late_result', r.late,
           'start_event_id', r.start_event_id, 'result_event_id', r.result_event_id, 'steps', r.steps,
           'stopped_at', CASE WHEN r.last_step IS NOT NULL THEN jsonb_build_object('step', r.last_step, 'at', r.last_step_at) END) AS j
         FROM flow_runs r WHERE {RUN_FILTER_SQL}
         ORDER BY r.received_at DESC LIMIT $9"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(flow)
        .bind(f.from)
        .bind(f.to)
        .bind(outcomes)
        .bind(f.environment)
        .bind(f.platform)
        .bind(f.release)
        .bind(limit.clamp(1, MAX_STUCK_RUNS))
        .fetch_all(&mut **tx)
        .await?;
    let operations: Vec<Uuid> = rows.iter().map(|r| r.get("operation_id")).collect();
    let sessions: Vec<Uuid> = rows.iter().filter_map(|r| r.get("session_id")).collect();

    // Errors captured inside the operation: the SDK stamped them with its id.
    let linked = sqlx::query(
        "SELECT o.operation_id, COALESCE(o.platform, '') AS platform, o.event_id, o.session_id, i.id AS issue_id, i.short_id, i.title, i.state
         FROM issue_occurrences o JOIN issues i ON i.id = o.issue_id
         WHERE o.project_id = $1 AND o.operation_id = ANY($2)
         ORDER BY o.occurred_at LIMIT 500",
    )
    .bind(project_id)
    .bind(&operations)
    .fetch_all(&mut **tx)
    .await?;
    let events: Vec<Uuid> = linked.iter().map(|r| r.get("event_id")).collect();
    // What those errors were proven to follow from (docs/adr/0011). Inferred links are not attributed.
    let causes = sqlx::query(
        "SELECT l.effect_event_id, l.cause_event_id, l.rule, i.id AS issue_id, i.short_id, i.title
         FROM causal_links l JOIN issues i ON i.id = l.cause_issue_id
         WHERE l.project_id = $1 AND l.effect_event_id = ANY($2) AND l.strength = 'proven' LIMIT 500",
    )
    .bind(project_id)
    .bind(&events)
    .fetch_all(&mut **tx)
    .await?;
    let mut caused_by: HashMap<Uuid, Vec<Value>> = HashMap::new();
    for c in &causes {
        caused_by.entry(c.get("effect_event_id")).or_default().push(json!({
            "issue_id": c.get::<Uuid, _>("issue_id"), "short_id": c.get::<i64, _>("short_id"), "title": c.get::<String, _>("title"),
            "event_id": c.get::<Uuid, _>("cause_event_id"), "rule": c.get::<String, _>("rule"), "strength": "proven",
        }));
    }
    let mut errors: HashMap<(Uuid, String), Vec<Value>> = HashMap::new();
    let mut linked_per_session: HashMap<Uuid, i64> = HashMap::new();
    for e in &linked {
        let event_id: Uuid = e.get("event_id");
        if let Some(s) = e.get::<Option<Uuid>, _>("session_id") {
            *linked_per_session.entry(s).or_insert(0) += 1;
        }
        errors.entry((e.get("operation_id"), e.get("platform"))).or_default().push(json!({
            "issue_id": e.get::<Uuid, _>("issue_id"), "short_id": e.get::<i64, _>("short_id"), "title": e.get::<String, _>("title"),
            "issue_state": e.get::<String, _>("state"), "event_id": event_id, "link": "operation_id",
            "caused_by": caused_by.remove(&event_id).unwrap_or_default(),
        }));
    }
    // Other errors of the same session are counted, not attributed: same time is not same cause.
    let session_errors: HashMap<Uuid, i64> =
        sqlx::query("SELECT session_id, count(*) AS n FROM error_events WHERE project_id = $1 AND session_id = ANY($2) GROUP BY session_id")
            .bind(project_id)
            .bind(&sessions)
            .fetch_all(&mut **tx)
            .await?
            .iter()
            .map(|r| (r.get("session_id"), r.get("n")))
            .collect();

    Ok(rows
        .iter()
        .map(|r| {
            let mut run: Value = r.get("j");
            let key: (Uuid, String) = (r.get("operation_id"), r.get("platform"));
            run["linked_errors"] = json!(errors.remove(&key).unwrap_or_default());
            let session: Option<Uuid> = r.get("session_id");
            let in_session = session.and_then(|s| session_errors.get(&s).copied()).unwrap_or(0);
            let attributed = session.and_then(|s| linked_per_session.get(&s).copied()).unwrap_or(0);
            run["session_errors_not_attributed"] = json!((in_session - attributed).max(0));
            run
        })
        .collect())
}

/// Where the newest stuck runs of a flow stopped: the last step each reported. Returns the
/// groups and how many runs were examined.
pub async fn stopped_at(tx: &mut Tx, project_id: Uuid, flow: &str, f: &Filter<'_>, outcomes: &[String]) -> Result<(Vec<Value>, i64)> {
    let sql = format!(
        "WITH newest AS (SELECT r.last_step, r.outcome, r.session_id, r.subject_id FROM flow_runs r WHERE {RUN_FILTER_SQL}
                         ORDER BY r.received_at DESC LIMIT $9)
         SELECT (SELECT count(*) FROM newest) AS examined,
                COALESCE((SELECT jsonb_agg(g.j ORDER BY g.runs DESC, g.step) FROM (
                   SELECT jsonb_build_object('step', last_step, 'outcome', outcome, 'runs', count(*), 'sessions', count(DISTINCT session_id),
                                             'subjects', count(DISTINCT subject_id)) AS j,
                          count(*) AS runs, COALESCE(last_step, '') AS step
                   FROM newest GROUP BY last_step, outcome ORDER BY count(*) DESC LIMIT 20) g), '[]'::jsonb) AS groups"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(flow)
        .bind(f.from)
        .bind(f.to)
        .bind(outcomes)
        .bind(f.environment)
        .bind(f.platform)
        .bind(f.release)
        .bind(MAX_STOPPED_AT_RUNS)
        .fetch_one(&mut **tx)
        .await?;
    let groups: Value = row.get("groups");
    Ok((groups.as_array().cloned().unwrap_or_default(), row.get("examined")))
}

/// Flow runs an issue's errors happened in, by flow, scope and outcome.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueFlows {
    /// One row per flow × environment × platform × link × outcome.
    pub rows: Vec<Value>,
    /// Distinct operations of the issue's occurrences (direct) / of errors it provably caused.
    pub operations_direct: i64,
    pub operations_caused: i64,
    /// Of those, operations that are a tracked flow run.
    pub operations_matched: i64,
    pub truncated: bool,
}

pub async fn issue_flows(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, since: DateTime<Utc>) -> Result<IssueFlows> {
    let row = sqlx::query(
        r#"
        WITH direct AS (
          SELECT DISTINCT o.operation_id, COALESCE(o.platform, '') AS platform
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.issue_id = $2 AND o.operation_id IS NOT NULL AND o.received_at >= $3
          LIMIT $4
        ), caused AS (
          -- Errors of other issues that this issue's errors were proven to cause.
          SELECT DISTINCT o.operation_id, COALESCE(o.platform, '') AS platform
          FROM causal_links l
          JOIN issue_occurrences o ON o.project_id = l.project_id AND o.event_id = l.effect_event_id
          WHERE l.project_id = $1 AND l.cause_issue_id = $2 AND l.strength = 'proven' AND o.operation_id IS NOT NULL AND o.received_at >= $3
          LIMIT $4
        ), ops AS (
          SELECT operation_id, platform, 'operation_id' AS link FROM direct
          UNION ALL
          SELECT c.operation_id, c.platform, 'proven_causal_link' FROM caused c
          WHERE NOT EXISTS (SELECT 1 FROM direct d WHERE d.operation_id = c.operation_id AND d.platform = c.platform)
        ), runs AS (
          SELECT r.flow, r.environment, r.platform, ops.link, r.outcome, r.session_id, r.subject_id, r.critical, r.received_at
          FROM ops JOIN flow_runs r ON r.project_id = $1 AND r.operation_id = ops.operation_id AND r.platform = ops.platform
          WHERE r.flow IS NOT NULL AND r.counted
        )
        SELECT (SELECT count(*) FROM direct) AS direct, (SELECT count(*) FROM caused) AS caused, (SELECT count(*) FROM runs) AS matched,
               COALESCE((SELECT jsonb_agg(g.j) FROM (
                  SELECT jsonb_build_object('flow', flow, 'environment', environment, 'platform', platform, 'link', link, 'outcome', outcome,
                                            'runs', count(*), 'sessions', count(DISTINCT session_id), 'subjects', count(DISTINCT subject_id),
                                            'critical', bool_or(critical), 'first_at', min(received_at), 'last_at', max(received_at)) AS j
                  FROM runs GROUP BY flow, environment, platform, link, outcome) g), '[]'::jsonb) AS rows
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(since)
    .bind(MAX_ISSUE_OPERATIONS)
    .fetch_one(&mut **tx)
    .await?;
    let rows: Value = row.get("rows");
    let (direct, caused): (i64, i64) = (row.get("direct"), row.get("caused"));
    Ok(IssueFlows {
        rows: rows.as_array().cloned().unwrap_or_default(),
        operations_direct: direct,
        operations_caused: caused,
        operations_matched: row.get("matched"),
        truncated: direct >= MAX_ISSUE_OPERATIONS || caused >= MAX_ISSUE_OPERATIONS,
    })
}

/// The flow an operation was counted under and the environment of its run, by operation id: a
/// reproduction recipe states what the operation is expected to do from how that flow usually
/// ends (docs/protocol/repro-v1.md).
pub async fn run_flow(tx: &mut Tx, project_id: Uuid, operation_id: Uuid, platform: &str) -> Result<Option<(String, String)>> {
    let row =
        sqlx::query("SELECT flow, environment FROM flow_runs WHERE project_id = $1 AND operation_id = $2 AND platform = $3 AND counted AND flow IS NOT NULL")
            .bind(project_id)
            .bind(operation_id)
            .bind(platform)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(row.map(|r| (r.get("flow"), r.get("environment"))))
}

/// When the issue was first seen (server clock) and in which releases it was reported first and last.
pub async fn issue_anchor(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<(DateTime<Utc>, Option<String>)>> {
    let row = sqlx::query("SELECT first_seen_at, first_release FROM issues WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.map(|r| (r.get("first_seen_at"), r.get("first_release"))))
}

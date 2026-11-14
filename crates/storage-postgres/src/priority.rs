//! Issue priority storage (docs/adr/0037, migration 0030): the debounced assessment job, the
//! facts the rule reads — gathered for a batch of issues in a few set-based queries — and the
//! stored result that the issue list orders and filters by.
//!
//! Priority is written where its facts change (the worker), never on a read: an event marks
//! its issue dirty and queues one job per project; the job assesses the dirty issues, and once
//! an hour every open issue (the facts that change with time alone: fading, the 7-day window,
//! the newest release).

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

use crate::{Result, Tx, jobs};

pub const KIND_ASSESS_PRIORITIES: &str = "assess_priorities";
/// Issues one run assesses; more are left dirty and the run queues the next.
pub const BATCH: i64 = 1000;
/// Every open issue is assessed again at least this often.
pub const SWEEP_SECS: i64 = 3600;
/// Issues per run whose evidence limit and suspect commits are read again (each is several queries).
pub const EXPENSIVE_BATCH: i64 = 100;
/// The evidence limit and suspect commits of an issue are read again after this long, or with a
/// new occurrence once this much has passed.
pub const EXPENSIVE_MAX_AGE_SECS: i64 = 6 * 3600;
pub const EXPENSIVE_REFRESH_SECS: i64 = 900;
/// A queued job that never started is replaced after this long.
const LOST_AFTER_SECS: f64 = 600.0;

/// Marks an issue's priority as out of date and queues the project's assessment. Cheap on the
/// event path: the issue row is already locked by the occurrence, and the project row is read
/// before it is written (a burst of events writes it once).
pub async fn mark_dirty(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, delay_secs: f64) -> Result<bool> {
    let flipped = sqlx::query("UPDATE issues SET priority_dirty = true WHERE project_id = $1 AND id = $2 AND NOT priority_dirty")
        .bind(project_id)
        .bind(issue_id)
        .execute(&mut **tx)
        .await?
        .rows_affected()
        > 0;
    request(tx, tenant_id, project_id, delay_secs).await?;
    Ok(flipped)
}

/// [`mark_dirty`] for every issue of a release scope that carries a verdict (an evaluation
/// changed what the rule reads about them).
pub async fn mark_scope_dirty(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    environment: &str,
    platform: &str,
    release: &str,
    delay_secs: f64,
) -> Result<u64> {
    let n = sqlx::query(
        "UPDATE issues i SET priority_dirty = true, priority_marked_at = clock_timestamp()
         FROM release_issues ri
         WHERE ri.project_id = $1 AND ri.environment = $2 AND ri.platform = $3 AND ri.release = $4 AND ri.verdict IS NOT NULL
           AND i.project_id = ri.project_id AND i.id = ri.issue_id",
    )
    .bind(project_id)
    .bind(environment)
    .bind(platform)
    .bind(release)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    request(tx, tenant_id, project_id, delay_secs).await?;
    Ok(n)
}

/// [`mark_dirty`] for every open signal issue of the project (a release evaluation opened or
/// recovered one).
pub async fn mark_signals_dirty(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, delay_secs: f64) -> Result<u64> {
    let n = sqlx::query(
        "UPDATE issues i SET priority_dirty = true, priority_marked_at = clock_timestamp() FROM signal_issues si
         WHERE si.project_id = $1 AND i.project_id = si.project_id AND i.id = si.issue_id",
    )
    .bind(project_id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    request(tx, tenant_id, project_id, delay_secs).await?;
    Ok(n)
}

/// [`mark_dirty`] for the issue of a triage run that finished.
pub async fn mark_triaged(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, run_id: Uuid, delay_secs: f64) -> Result<()> {
    let issue: Option<Option<Uuid>> = sqlx::query_scalar("SELECT issue_id FROM triage_runs WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some(Some(issue_id)) = issue {
        mark_changed(tx, tenant_id, project_id, issue_id, delay_secs).await?;
    }
    Ok(())
}

/// [`mark_dirty`] for a change that is not an occurrence (a state, a fix attempt, a triage
/// result): also stamps `priority_marked_at`, so an assessment that read the facts before it
/// leaves the issue dirty.
pub async fn mark_changed(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, delay_secs: f64) -> Result<()> {
    sqlx::query("UPDATE issues SET priority_dirty = true, priority_marked_at = clock_timestamp() WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(issue_id)
        .execute(&mut **tx)
        .await?;
    request(tx, tenant_id, project_id, delay_secs).await?;
    Ok(())
}

/// A flow run event of `operation_id` was recorded: if an error of an issue happened in that
/// run, its outcome is a fact of the issue's priority (a failed or abandoned run is a broken
/// flow). Only queues the project's job — the issue rows are not touched on this path (it holds
/// run and session rows; the event path takes issue rows first) — and the job finds the issues
/// by the runs that finished since it last ran ([`batch`]).
pub async fn note_run(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, operation_id: Uuid, delay_secs: f64) -> Result<bool> {
    let linked: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM issue_occurrences WHERE project_id = $1 AND operation_id = $2)")
        .bind(project_id)
        .bind(operation_id)
        .fetch_one(&mut **tx)
        .await?;
    if linked {
        request(tx, tenant_id, project_id, delay_secs).await?;
    }
    Ok(linked)
}

/// Runs that were abandoned by the tenant's sweep in the last minutes and had an error of an
/// issue in them: their projects' jobs are queued.
pub async fn note_abandoned(tx: &mut Tx, tenant_id: Uuid, delay_secs: f64) -> Result<u64> {
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT r.project_id FROM flow_runs r
         WHERE r.tenant_id = $1 AND r.received_at >= now() - interval '2 days' AND r.outcome = 'abandoned'
           AND r.updated_at >= now() - interval '10 minutes'
           AND EXISTS (SELECT 1 FROM issue_occurrences o WHERE o.project_id = r.project_id AND o.operation_id = r.operation_id)",
    )
    .bind(tenant_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut n = 0;
    for p in projects {
        n += u64::from(request(tx, tenant_id, p, delay_secs).await?);
    }
    Ok(n)
}

/// Queues the project's assessment unless one is queued already. Returns whether it queued one.
pub async fn request(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, delay_secs: f64) -> Result<bool> {
    // A plain read first: a queued job is the common case and takes no row lock.
    let queued: Option<Option<DateTime<Utc>>> =
        sqlx::query_scalar("SELECT queued_at FROM priority_assessments WHERE project_id = $1").bind(project_id).fetch_optional(&mut **tx).await?;
    let now = Utc::now();
    if let Some(Some(at)) = queued
        && (now - at).num_milliseconds() as f64 / 1000.0 < LOST_AFTER_SECS + delay_secs.max(0.0)
    {
        return Ok(false);
    }
    if queued.is_none() {
        sqlx::query("INSERT INTO priority_assessments (tenant_id, project_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
            .bind(tenant_id)
            .bind(project_id)
            .execute(&mut **tx)
            .await?;
    }
    let n = sqlx::query(
        "UPDATE priority_assessments SET queued_at = now()
         WHERE project_id = $1 AND (queued_at IS NULL OR queued_at < now() - make_interval(secs => $2))",
    )
    .bind(project_id)
    .bind(LOST_AFTER_SECS + delay_secs.max(0.0))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(false);
    }
    let run_at = now + chrono::Duration::milliseconds((delay_secs.max(0.0) * 1000.0) as i64);
    jobs::enqueue(tx, tenant_id, Some(project_id), KIND_ASSESS_PRIORITIES, json!({}), Some(run_at)).await?;
    Ok(true)
}

/// The job started: what changes from now on queues the next one. Returns whether the hourly
/// sweep of every open issue is due.
pub async fn begin(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid) -> Result<Begun> {
    let row = sqlx::query(
        "INSERT INTO priority_assessments (tenant_id, project_id) VALUES ($1, $2)
         ON CONFLICT (project_id) DO UPDATE SET queued_at = NULL
         RETURNING swept_at, ran_at",
    )
    .bind(tenant_id)
    .bind(project_id)
    .fetch_one(&mut **tx)
    .await?;
    let swept: Option<DateTime<Utc>> = row.get(0);
    Ok(Begun { sweep: swept.is_none_or(|s| (Utc::now() - s).num_seconds() >= SWEEP_SECS), last_ran_at: row.get(1) })
}

/// What a run starts from.
#[derive(Debug, Clone, Copy)]
pub struct Begun {
    /// Every open issue is due (hourly).
    pub sweep: bool,
    /// When the previous run ended: runs that finished since then are looked at.
    pub last_ran_at: Option<DateTime<Utc>>,
}

/// The issues this run assesses: dirty ones first, then (when the sweep is due) every issue
/// that has or should have a priority and was not assessed within the sweep interval, or was
/// assessed by another rule version. At most [`BATCH`]; the bool says whether more are left.
pub async fn batch(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, begun: &Begun) -> Result<(Vec<Uuid>, bool)> {
    let sweep = begun.sweep;
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM (
           SELECT i.id, 0 AS ord FROM issues i
           WHERE i.project_id = $1 AND i.priority_dirty AND i.merged_into IS NULL AND NOT i.canary
           UNION ALL
           -- Issues whose errors were in a run that failed or was abandoned since the last run.
           SELECT DISTINCT o.issue_id, 0 FROM flow_runs r
           JOIN issue_occurrences o ON o.project_id = r.project_id AND o.operation_id = r.operation_id
           WHERE r.tenant_id = $6 AND r.project_id = $1 AND $7::timestamptz IS NOT NULL
             AND r.received_at >= $7::timestamptz - interval '2 days' AND r.updated_at >= $7::timestamptz - interval '1 minute'
             AND r.outcome IN ('failed', 'abandoned')
           UNION ALL
           SELECT i.id, 1 FROM issues i
           WHERE $2 AND i.project_id = $1 AND i.merged_into IS NULL AND NOT i.priority_dirty AND NOT i.canary
             AND (i.state <> 'resolved' OR i.priority IS NOT NULL)
             AND (i.priority_assessed_at IS NULL OR i.priority_assessed_at < now() - make_interval(secs => $3) OR i.priority_rule IS DISTINCT FROM $4)
         ) b GROUP BY id ORDER BY min(ord) LIMIT $5",
    )
    .bind(project_id)
    .bind(sweep)
    .bind(SWEEP_SECS as f64 - 60.0)
    .bind(argus_domain::priority::RULE_VERSION)
    .bind(BATCH + 1)
    .bind(tenant_id)
    .bind(begun.last_ran_at)
    .fetch_all(&mut **tx)
    .await?;
    let more = rows.len() as i64 > BATCH;
    Ok((rows.into_iter().take(BATCH as usize).collect(), more))
}

/// Open issues whose expensive facts (evidence limit, suspect commits) were never read or are
/// older than [`EXPENSIVE_MAX_AGE_SECS`], most important first, at most `limit`; the bool says
/// whether more are waiting.
pub async fn expensive_due(tx: &mut Tx, project_id: Uuid, limit: i64) -> Result<(Vec<Uuid>, bool)> {
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM issues
         WHERE project_id = $1 AND merged_into IS NULL AND priority IS NOT NULL AND grouping_version > 0
           AND (priority_facts #>> '{expensive,at}' IS NULL
                OR (priority_facts #>> '{expensive,at}')::timestamptz < now() - make_interval(secs => $2))
         ORDER BY priority_rank DESC, last_seen_at DESC LIMIT $3",
    )
    .bind(project_id)
    .bind(EXPENSIVE_MAX_AGE_SECS as f64)
    .bind(limit + 1)
    .fetch_all(&mut **tx)
    .await?;
    let more = rows.len() as i64 > limit;
    Ok((rows.into_iter().take(limit as usize).collect(), more))
}

/// The end of a run: its counts, and the sweep's time when it finished one.
pub async fn finish(tx: &mut Tx, project_id: Uuid, swept: bool, counts: &Value) -> Result<()> {
    sqlx::query("UPDATE priority_assessments SET ran_at = now(), swept_at = CASE WHEN $2 THEN now() ELSE swept_at END, last_run = $3 WHERE project_id = $1")
        .bind(project_id)
        .bind(swept)
        .bind(counts)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Projects whose sweep is due (or that have dirty issues and no queued job): the hourly
/// housekeeping queues their assessment. FORCE RLS: per tenant.
pub async fn due_projects(tx: &mut Tx) -> Result<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT p.id FROM projects p
         LEFT JOIN priority_assessments a ON a.project_id = p.id
         WHERE (a.queued_at IS NULL OR a.queued_at < now() - make_interval(secs => $1))
           AND (a.swept_at IS NULL OR a.swept_at < now() - make_interval(secs => $2)
                OR EXISTS (SELECT 1 FROM issues i WHERE i.project_id = p.id AND i.priority_dirty AND i.merged_into IS NULL))
           AND EXISTS (SELECT 1 FROM issues i WHERE i.project_id = p.id AND NOT i.canary AND (i.state <> 'resolved' OR i.priority IS NOT NULL OR i.priority_dirty))",
    )
    .bind(LOST_AFTER_SECS)
    .bind(SWEEP_SECS as f64)
    .fetch_all(&mut **tx)
    .await?)
}

/// What the store knows about one issue for its priority, read in one pass for a batch.
#[derive(Debug, Clone)]
pub struct Facts {
    pub id: Uuid,
    pub short_id: i64,
    pub state: String,
    pub level: String,
    pub error_type: Option<String>,
    pub title: String,
    pub platform: Option<String>,
    pub provisional: bool,
    pub grouping_version: i32,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub occurrence_count: i64,
    /// When these facts were read (the reading transaction's start).
    pub read_at: DateTime<Utc>,
    pub previous: Option<String>,
    pub previous_rule: Option<i32>,
    pub previous_facts: Value,
    pub alerted_at: Option<DateTime<Utc>>,
    pub priority_since: Option<DateTime<Utc>>,
    /// Window counts (7 days): distinct subjects, sessions, occurrences; and the trend windows.
    pub subjects: i64,
    pub sessions: i64,
    pub occurrences: i64,
    pub sessions_24h: i64,
    pub occurrences_24h: i64,
    pub sessions_before: i64,
    pub occurrences_before: i64,
    /// `[{flow, critical, users, runs}]`: runs the issue's errors were in that did not finish.
    pub flows: Value,
    /// Newest release verdict `{release, environment, platform, verdict, latest, scope_status}`.
    pub release: Value,
    /// Newest fix attempt `{pr_number, state, release}` and the release the issue was fixed in.
    pub fix: Value,
    /// `{signal, key, state, critical}` of a signal issue.
    pub signal: Value,
    /// A finished triage run with hypotheses.
    pub has_triage: bool,
    pub fix_attempts: i64,
}

/// The facts of `ids`, one query. Counts are bounded to the 7-day window; occurrences are read
/// through their (issue, occurred_at) index — events older than 8 days by client clock are
/// refused at ingest, so `occurred_at` ≥ received − 8 days.
pub async fn facts(tx: &mut Tx, project_id: Uuid, ids: &[Uuid]) -> Result<Vec<Facts>> {
    let days = argus_domain::priority::WINDOW_DAYS as i32;
    let rows = sqlx::query(
        r#"
        WITH ids AS (SELECT unnest($2::uuid[]) AS id),
        occ AS (
          SELECT o.issue_id,
                 count(DISTINCT o.subject_id) AS subjects, count(DISTINCT o.session_id) AS sessions, count(*) AS occurrences,
                 count(DISTINCT o.session_id) FILTER (WHERE o.received_at >= now() - interval '24 hours') AS sessions_24h,
                 count(*) FILTER (WHERE o.received_at >= now() - interval '24 hours') AS occurrences_24h,
                 count(DISTINCT o.session_id) FILTER (WHERE o.received_at < now() - interval '24 hours') AS sessions_before,
                 count(*) FILTER (WHERE o.received_at < now() - interval '24 hours') AS occurrences_before
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.issue_id IN (SELECT id FROM ids)
            AND o.occurred_at >= now() - make_interval(days => $3 + 8) AND o.received_at >= now() - make_interval(days => $3)
          GROUP BY o.issue_id
        ),
        runs AS (
          SELECT o.issue_id, r.flow, bool_or(r.critical OR COALESCE(f.critical, false)) AS critical,
                 count(DISTINCT COALESCE(r.subject_id, r.session_id::text, r.operation_id::text)) AS users, count(DISTINCT r.operation_id) AS runs
          FROM issue_occurrences o
          JOIN flow_runs r ON r.project_id = o.project_id AND r.operation_id = o.operation_id AND r.platform = COALESCE(o.platform, '')
          LEFT JOIN flows f ON f.project_id = r.project_id AND f.name = r.flow
          WHERE o.project_id = $1 AND o.issue_id IN (SELECT id FROM ids) AND o.operation_id IS NOT NULL
            AND o.occurred_at >= now() - make_interval(days => $3 + 8) AND o.received_at >= now() - make_interval(days => $3)
            AND r.flow IS NOT NULL AND r.counted AND r.outcome IN ('failed', 'abandoned')
          GROUP BY o.issue_id, r.flow
        ),
        latest AS (
          SELECT DISTINCT ON (environment, platform) environment, platform, release, status
          FROM release_scopes WHERE project_id = $1
          ORDER BY environment, platform, first_seen_at DESC, release DESC
        )
        SELECT i.id, i.short_id, i.state, i.level, i.error_type, i.title, i.platform, i.provisional, i.grouping_version,
               i.occurrence_count, now() AS read_at,
               i.first_seen_at, i.last_seen_at, i.priority, i.priority_rule, i.priority_facts, i.priority_alerted_at, i.priority_since,
               COALESCE(c.subjects, 0) AS subjects, COALESCE(c.sessions, 0) AS sessions, COALESCE(c.occurrences, 0) AS occurrences,
               COALESCE(c.sessions_24h, 0) AS sessions_24h, COALESCE(c.occurrences_24h, 0) AS occurrences_24h,
               COALESCE(c.sessions_before, 0) AS sessions_before, COALESCE(c.occurrences_before, 0) AS occurrences_before,
               COALESCE((SELECT jsonb_agg(jsonb_build_object('flow', r.flow, 'critical', r.critical, 'users', r.users, 'runs', r.runs)
                                          ORDER BY r.critical DESC, r.users DESC)
                         FROM runs r WHERE r.issue_id = i.id), '[]'::jsonb)
               -- An outcome issue (docs/adr/0039) is a chain that did not finish: its expectation
               -- ranks like a flow, critical when the app or the rule said so.
               || COALESCE((SELECT jsonb_build_array(jsonb_build_object('flow', o.name, 'critical', COALESCE(e.critical, false), 'outcome', true,
                                     'users', CASE WHEN COALESCE(c.subjects, 0) > 0 THEN c.subjects WHEN COALESCE(c.sessions, 0) > 0 THEN c.sessions
                                                   ELSE COALESCE(c.occurrences, 0) END,
                                     'runs', COALESCE(c.occurrences, 0)))
                            FROM outcome_issues o LEFT JOIN outcome_expectations e ON e.project_id = o.project_id AND e.name = o.name
                            WHERE o.project_id = i.project_id AND o.issue_id = i.id), '[]'::jsonb) AS flows,
               (SELECT jsonb_build_object('release', ri.release, 'environment', NULLIF(ri.environment, ''), 'platform', NULLIF(ri.platform, ''),
                                          'verdict', ri.verdict, 'fixed_in_release', ri.fixed_in_release,
                                          'latest', l.release IS NOT NULL, 'scope_status', ls.status, 'latest_release', ls.release)
                FROM release_issues ri
                LEFT JOIN latest l ON l.environment = ri.environment AND l.platform = ri.platform AND l.release = ri.release
                LEFT JOIN latest ls ON ls.environment = ri.environment AND ls.platform = ri.platform
                WHERE ri.project_id = i.project_id AND ri.issue_id = i.id
                  AND ri.verdict IN ('introduced', 'escalated', 'regressed', 'not_release_specific', 'first_seen_unconfirmed')
                ORDER BY ri.verdict_at DESC NULLS LAST, ri.last_seen_at DESC LIMIT 1) AS release,
               (SELECT jsonb_build_object('pr_number', fa.pr_number, 'state', fa.state, 'release', fa.release)
                FROM fix_attempts fa WHERE fa.project_id = i.project_id AND fa.issue_id = i.id AND fa.state <> 'abandoned'
                ORDER BY fa.created_at DESC LIMIT 1) AS fix,
               (SELECT count(*) FROM fix_attempts fa WHERE fa.project_id = i.project_id AND fa.issue_id = i.id AND fa.state <> 'abandoned') AS fix_attempts,
               (SELECT jsonb_build_object('signal', si.signal, 'key', si.key, 'state', si.state, 'release', si.release,
                                          'critical', COALESCE((SELECT f.critical FROM flows f WHERE f.project_id = si.project_id
                                                                AND f.name = split_part(si.key, '#', 1)), false))
                FROM signal_issues si WHERE si.project_id = i.project_id AND si.issue_id = i.id LIMIT 1) AS signal,
               EXISTS (SELECT 1 FROM triage_runs t WHERE t.project_id = i.project_id AND t.issue_id = i.id AND t.outcome = 'hypotheses') AS has_triage
        FROM issues i
        LEFT JOIN occ c ON c.issue_id = i.id
        WHERE i.project_id = $1 AND i.id IN (SELECT id FROM ids) AND i.merged_into IS NULL
        "#,
    )
    .bind(project_id)
    .bind(ids)
    .bind(days)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Facts {
            id: r.get("id"),
            short_id: r.get("short_id"),
            state: r.get("state"),
            level: r.get("level"),
            error_type: r.get("error_type"),
            title: r.get("title"),
            platform: r.get("platform"),
            provisional: r.get("provisional"),
            grouping_version: r.get("grouping_version"),
            first_seen_at: r.get("first_seen_at"),
            last_seen_at: r.get("last_seen_at"),
            occurrence_count: r.get("occurrence_count"),
            read_at: r.get("read_at"),
            previous: r.get("priority"),
            previous_rule: r.get("priority_rule"),
            previous_facts: r.get("priority_facts"),
            alerted_at: r.get("priority_alerted_at"),
            priority_since: r.get("priority_since"),
            subjects: r.get("subjects"),
            sessions: r.get("sessions"),
            occurrences: r.get("occurrences"),
            sessions_24h: r.get("sessions_24h"),
            occurrences_24h: r.get("occurrences_24h"),
            sessions_before: r.get("sessions_before"),
            occurrences_before: r.get("occurrences_before"),
            flows: r.get("flows"),
            release: r.get::<Option<Value>, _>("release").unwrap_or(Value::Null),
            fix: r.get::<Option<Value>, _>("fix").unwrap_or(Value::Null),
            signal: r.get::<Option<Value>, _>("signal").unwrap_or(Value::Null),
            has_triage: r.get("has_triage"),
            fix_attempts: r.get("fix_attempts"),
        })
        .collect())
}

/// Active users per platform (`''` = every platform) in the window, for shares and the trend's
/// exposure: distinct subjects, sessions, and sessions of the last 24 hours and before.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Active {
    pub subjects: i64,
    pub sessions: i64,
    pub sessions_24h: i64,
    pub sessions_before: i64,
}

pub async fn active(tx: &mut Tx, project_id: Uuid) -> Result<HashMap<String, Active>> {
    let rows = sqlx::query(
        "SELECT COALESCE(platform, '') AS platform, count(DISTINCT subject_id) AS subjects, count(*) AS sessions,
                count(*) FILTER (WHERE last_seen_at >= now() - interval '24 hours') AS sessions_24h,
                count(*) FILTER (WHERE started_at < now() - interval '24 hours') AS sessions_before
         FROM sessions WHERE project_id = $1 AND last_seen_at >= now() - make_interval(days => $2)
         GROUP BY ROLLUP (COALESCE(platform, ''))",
    )
    .bind(project_id)
    .bind(argus_domain::priority::WINDOW_DAYS as i32)
    .fetch_all(&mut **tx)
    .await?;
    let mut out = HashMap::new();
    for r in rows {
        let platform: Option<String> = r.get("platform");
        // The ROLLUP total has a NULL platform: every platform together.
        out.insert(
            platform.unwrap_or_else(|| "*".to_string()),
            Active { subjects: r.get("subjects"), sessions: r.get("sessions"), sessions_24h: r.get("sessions_24h"), sessions_before: r.get("sessions_before") },
        );
    }
    Ok(out)
}

/// What one assessment decided, as stored. `occurrence_count`, `state` and `read_at` are what
/// the facts were read at: if the issue moved on since, it stays dirty.
#[derive(Debug, Clone)]
pub struct Stored<'a> {
    pub occurrence_count: i64,
    pub state: &'a str,
    pub read_at: DateTime<Utc>,
    pub level: Option<&'a str>,
    pub rank: i16,
    pub reasons: &'a Value,
    pub summary: Option<&'a str>,
    pub facts: &'a Value,
}

/// Writes one issue's priority. `priority_since` moves only when the level changes. Returns
/// whether the level changed.
pub async fn store(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, s: &Stored<'_>) -> Result<bool> {
    let row = sqlx::query(
        "UPDATE issues i SET priority = $3, priority_rank = $4, priority_rule = $5, priority_reasons = $6, priority_summary = $7,
                            priority_facts = $8, priority_assessed_at = now(),
                            priority_dirty = (i.occurrence_count <> $9 OR i.state <> $10 OR COALESCE(i.priority_marked_at > $11, false)),
                            priority_since = CASE WHEN i.priority IS DISTINCT FROM $3 THEN now() ELSE i.priority_since END,
                            priority_alerted_at = CASE WHEN $3 IS NULL THEN NULL ELSE i.priority_alerted_at END
         FROM (SELECT priority AS before FROM issues WHERE project_id = $1 AND id = $2) b
         WHERE i.project_id = $1 AND i.id = $2
         RETURNING b.before IS DISTINCT FROM $3 AS changed",
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(s.level)
    .bind(s.rank)
    .bind(argus_domain::priority::RULE_VERSION)
    .bind(s.reasons)
    .bind(s.summary)
    .bind(s.facts)
    .bind(s.occurrence_count)
    .bind(s.state)
    .bind(s.read_at)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some_and(|r| r.get::<bool, _>(0)))
}

/// The rise to urgent went through the alert rules: never again until the issue is resolved.
pub async fn mark_alerted(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE issues SET priority_alerted_at = now() WHERE project_id = $1 AND id = $2").bind(project_id).bind(issue_id).execute(&mut **tx).await?;
    Ok(())
}

/// Counts of the project's priorities and what changed since `since`: the "today" header.
pub async fn summary(tx: &mut Tx, project_id: Uuid, since: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        SELECT
          count(*) FILTER (WHERE priority = 'urgent') AS urgent,
          count(*) FILTER (WHERE priority = 'high') AS high,
          count(*) FILTER (WHERE priority = 'medium') AS medium,
          count(*) FILTER (WHERE priority = 'low') AS low,
          count(*) FILTER (WHERE priority IS NULL AND state <> 'resolved' AND occurrence_count > 0) AS not_assessed,
          count(*) FILTER (WHERE priority = 'urgent' AND priority_since >= $2) AS urgent_since,
          count(*) FILTER (WHERE priority IN ('urgent', 'high') AND first_seen_at >= $2) AS new_high_since,
          count(*) FILTER (WHERE state = 'regressed') AS regressed,
          count(*) FILTER (WHERE state = 'regressed' AND priority_since >= $2) AS regressed_since,
          max(priority_assessed_at) AS assessed_at
        FROM issues
        WHERE project_id = $1 AND merged_into IS NULL AND occurrence_count > 0 AND NOT canary
        "#,
    )
    .bind(project_id)
    .bind(since)
    .fetch_one(&mut **tx)
    .await?;
    let run = sqlx::query("SELECT ran_at, swept_at, queued_at, last_run FROM priority_assessments WHERE project_id = $1")
        .bind(project_id)
        .fetch_optional(&mut **tx)
        .await?;
    let i = |k: &str| row.get::<i64, _>(k);
    Ok(json!({
        "counts": { "urgent": i("urgent"), "high": i("high"), "medium": i("medium"), "low": i("low"), "not_assessed": i("not_assessed") },
        "since": since,
        "urgent_since": i("urgent_since"),
        "new_high_since": i("new_high_since"),
        "regressed": i("regressed"),
        "regressed_since": i("regressed_since"),
        "assessment": {
            "last_assessed_at": row.get::<Option<DateTime<Utc>>, _>("assessed_at"),
            "ran_at": run.as_ref().and_then(|r| r.get::<Option<DateTime<Utc>>, _>("ran_at")),
            "swept_at": run.as_ref().and_then(|r| r.get::<Option<DateTime<Utc>>, _>("swept_at")),
            "queued_at": run.as_ref().and_then(|r| r.get::<Option<DateTime<Utc>>, _>("queued_at")),
            "last_run": run.as_ref().map_or(Value::Null, |r| r.get::<Value, _>("last_run")),
        },
    }))
}

impl crate::Db {
    /// Queues the assessment of every project that has dirty issues without a queued job, or
    /// whose hourly sweep is due. Run by the worker's housekeeping; FORCE RLS: per tenant.
    pub async fn ensure_priority_assessments(&self, delay_secs: f64) -> Result<u64> {
        let mut queued = 0;
        for tenant_id in self.list_tenant_ids().await? {
            let mut tx = self.tenant_tx(tenant_id).await?;
            for project_id in due_projects(&mut tx).await? {
                queued += u64::from(request(&mut tx, tenant_id, project_id, delay_secs).await?);
            }
            tx.commit().await?;
        }
        Ok(queued)
    }
}

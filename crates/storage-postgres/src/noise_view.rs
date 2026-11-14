//! The "Noise and budget" view (docs/adr/0041, docs/protocol/noise-view-v1.md): what a project
//! stored, what was dropped or sampled and where, which issues and alert rules make the noise.
//! Read-only; every query is bounded by the window, a retention or a row limit, and canary
//! issues and events (docs/adr/0038) are left out of every number.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

use crate::{Result, Tx};

/// Releases listed by name in the event counts; the rest are summed.
pub const RELEASES_LISTED: i64 = 20;
/// Alert deliveries read for one view; a project with more in the window is reported truncated.
pub const MAX_DELIVERIES: i64 = 20_000;
/// Issues ranked in the noisiest list.
pub const ISSUES_RANKED: i64 = 10;
/// Issues listed under server sampling.
pub const SAMPLED_ISSUES_LISTED: i64 = 10;
/// A dismissal is remembered this long.
pub const DISMISSAL_DAYS: i64 = 90;

/// The SQL condition "event `e` (alias) is not a canary" for the `events` table.
const NOT_CANARY_EVENT: &str = "NOT EXISTS (SELECT 1 FROM canary_arrivals ca WHERE ca.project_id = e.project_id AND ca.event_id = e.event_id)";

/// Stored events of `[from, to)` (receive time): per UTC day and kind, per platform, per release
/// (the first [`RELEASES_LISTED`], the rest summed). Canary events are not counted.
pub async fn events(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Value> {
    let sql = format!(
        r#"
        WITH g AS (
          SELECT (e.received_at AT TIME ZONE 'UTC')::date AS day, e.kind, e.platform, e.release, count(*) AS n
          FROM events e
          WHERE e.project_id = $1 AND e.received_at >= $2 AND e.received_at < $3 AND {NOT_CANARY_EVENT}
          GROUP BY 1, 2, 3, 4
        ), rel AS (SELECT release, sum(n) AS n FROM g GROUP BY release ORDER BY sum(n) DESC, release NULLS LAST LIMIT $4)
        SELECT jsonb_build_object(
          'total', COALESCE((SELECT sum(n) FROM g), 0),
          'per_day', COALESCE((SELECT jsonb_agg(jsonb_build_object('day', day, 'events', n, 'by_kind', k) ORDER BY day)
                               FROM (SELECT day, sum(n) AS n, jsonb_object_agg(kind, kn) AS k
                                     FROM (SELECT day, kind, sum(n) AS n, sum(n) AS kn FROM g GROUP BY day, kind) x GROUP BY day) d), '[]'::jsonb),
          'by_kind', COALESCE((SELECT jsonb_agg(jsonb_build_object('kind', kind, 'events', n) ORDER BY n DESC, kind)
                               FROM (SELECT kind, sum(n) AS n FROM g GROUP BY kind) k), '[]'::jsonb),
          'by_app', COALESCE((SELECT jsonb_agg(jsonb_build_object('platform', platform, 'events', n) ORDER BY n DESC, platform NULLS LAST)
                              FROM (SELECT platform, sum(n) AS n FROM g GROUP BY platform) p), '[]'::jsonb),
          'by_release', COALESCE((SELECT jsonb_agg(jsonb_build_object('release', release, 'events', n) ORDER BY n DESC, release NULLS LAST) FROM rel), '[]'::jsonb),
          'other_releases', COALESCE((SELECT sum(n) FROM g), 0) - COALESCE((SELECT sum(n) FROM rel), 0)
        )
        "#
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(from).bind(to).bind(RELEASES_LISTED).fetch_one(&mut **tx).await?;
    Ok(row.get(0))
}

/// What the SDKs say they dropped: per runtime its newest `sdk.health` report of the window
/// (the counters are cumulative per runtime), summed per reason. Only plausible non-negative
/// integers are read (client data).
pub async fn sdk_drops(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH latest AS (
          SELECT DISTINCT ON (runtime_id) runtime_id, payload
          FROM events
          WHERE project_id = $1 AND kind = 'health' AND name = 'sdk.health' AND received_at >= $2 AND received_at < $3 AND runtime_id IS NOT NULL
          ORDER BY runtime_id, received_at DESC
        ), d AS (
          SELECT left(k, 64) AS reason, sum(v::numeric)::bigint AS n
          FROM latest, jsonb_each_text(CASE WHEN jsonb_typeof(payload #> '{attributes,dropped}') = 'object' THEN payload #> '{attributes,dropped}' ELSE '{}'::jsonb END) AS x(k, v)
          WHERE v ~ '^[0-9]{1,12}$' GROUP BY 1
        )
        SELECT jsonb_build_object('total', COALESCE((SELECT sum(n) FROM d), 0)::bigint,
                                  'by_reason', COALESCE((SELECT jsonb_object_agg(reason, n) FROM d WHERE n > 0), '{}'::jsonb),
                                  'runtimes_reporting', (SELECT count(*) FROM latest))
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// What the flood caps held in `[from, to)` (docs/adr/0034): errors still held (stored, no issue
/// yet), alerts held, hours in which a cap tripped.
pub async fn flood(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'events_held', (SELECT count(*) FROM error_events e WHERE e.project_id = $1 AND e.flood_window >= date_trunc('hour', $2::timestamptz) AND e.flood_window < $3),
          'alerts_held', COALESCE((SELECT sum(alerts_held) FROM flood_windows w WHERE w.project_id = $1 AND w.subject_id = ''
                                    AND w.window_start >= date_trunc('hour', $2::timestamptz) AND w.window_start < $3), 0)::bigint,
          'hours_tripped', (SELECT count(DISTINCT window_start) FROM flood_windows w WHERE w.project_id = $1
                              AND w.window_start >= date_trunc('hour', $2::timestamptz) AND w.window_start < $3
                              AND (w.issues_tripped_at IS NOT NULL OR w.alerts_tripped_at IS NOT NULL)))
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// Server-side per-issue sampling (docs/adr/0041 §2) in `[from, to)`: totals and the issues with
/// the most sampled events.
pub async fn server_sampling(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH h AS (
          SELECT s.issue_id, sum(s.kept)::bigint AS kept, sum(s.sampled)::bigint AS sampled
          FROM issue_sampled_hours s JOIN issues i ON i.id = s.issue_id AND NOT i.canary
          WHERE s.project_id = $1 AND s.hour >= date_trunc('hour', $2::timestamptz) AND s.hour < $3
          GROUP BY s.issue_id
        )
        SELECT jsonb_build_object(
          'sampled_events', COALESCE((SELECT sum(sampled) FROM h), 0)::bigint,
          'kept_events', COALESCE((SELECT sum(kept) FROM h), 0)::bigint,
          'issues', COALESCE((SELECT jsonb_agg(jsonb_build_object('issue_id', i.id, 'short_id', i.short_id, 'title', i.title,
                                                                 'keep_per_hour', sp.keep_per_hour, 'kept', h.kept, 'sampled', h.sampled)
                                               ORDER BY h.sampled DESC, i.short_id)
                              FROM (SELECT * FROM h WHERE sampled > 0 ORDER BY sampled DESC LIMIT $4) h
                              JOIN issues i ON i.id = h.issue_id LEFT JOIN issue_sampling sp ON sp.issue_id = h.issue_id), '[]'::jsonb))
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(SAMPLED_ISSUES_LISTED)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// Full error copies the project keeps now (canaries left out).
pub async fn errors_stored(tx: &mut Tx, project_id: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM error_events WHERE project_id = $1 AND canary_id IS NULL").bind(project_id).fetch_one(&mut **tx).await?)
}

/// Triage runs requested in `[from, to)`: automatic and manual.
pub async fn triage_runs(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<(i64, i64)> {
    let r = sqlx::query(
        "SELECT count(*) FILTER (WHERE trigger <> 'manual') AS automatic, count(*) FILTER (WHERE trigger = 'manual') AS manual
         FROM triage_runs WHERE project_id = $1 AND created_at >= $2 AND created_at < $3",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?;
    Ok((r.get("automatic"), r.get("manual")))
}

/// One issue of the noisiest list.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueNoise {
    pub issue_id: Uuid,
    pub short_id: i64,
    pub title: String,
    pub state: String,
    pub level: String,
    pub platform: Option<String>,
    pub events: i64,
    pub people: i64,
    pub muted: bool,
    pub keep_per_hour: Option<i32>,
}

/// Error events (occurrences, so sampled ones count) of the project in `[from, to)` and the
/// [`ISSUES_RANKED`] issues with the most of them. Canary issues are left out of both.
pub async fn noisiest_issues(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<(i64, Vec<IssueNoise>)> {
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM issue_occurrences o JOIN issues i ON i.id = o.issue_id AND NOT i.canary
         WHERE o.project_id = $1 AND o.received_at >= $2 AND o.received_at < $3",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?;
    let rows = sqlx::query(
        r#"
        WITH top AS (
          SELECT o.issue_id, count(*) AS events, count(DISTINCT o.subject_id) AS people
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.received_at >= $2 AND o.received_at < $3
          GROUP BY o.issue_id
        )
        SELECT i.id, i.short_id, i.title, i.state, i.level, i.platform, t.events, t.people,
               EXISTS (SELECT 1 FROM issue_mutes m WHERE m.issue_id = i.id AND (m.until IS NULL OR m.until > now())) AS muted,
               sp.keep_per_hour
        FROM top t JOIN issues i ON i.id = t.issue_id AND NOT i.canary
        LEFT JOIN issue_sampling sp ON sp.issue_id = i.id
        ORDER BY t.events DESC, t.people, i.short_id
        LIMIT $4
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(ISSUES_RANKED)
    .fetch_all(&mut **tx)
    .await?;
    Ok((total, rows.iter().map(issue_noise).collect()))
}

fn issue_noise(r: &sqlx::postgres::PgRow) -> IssueNoise {
    IssueNoise {
        issue_id: r.get("id"),
        short_id: r.get("short_id"),
        title: r.get("title"),
        state: r.get("state"),
        level: r.get("level"),
        platform: r.get("platform"),
        events: r.get("events"),
        people: r.get("people"),
        muted: r.get("muted"),
        keep_per_hour: r.get("keep_per_hour"),
    }
}

/// One issue's error events and people in `[from, to)`, with the project's error events of the
/// same span: what a suggestion recounts from the issue's last change.
pub async fn issue_counts(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<(i64, i64, i64)> {
    let r = sqlx::query(
        "SELECT count(*) FILTER (WHERE o.issue_id = $4) AS events, count(DISTINCT o.subject_id) FILTER (WHERE o.issue_id = $4) AS people, count(*) AS total
         FROM issue_occurrences o JOIN issues i ON i.id = o.issue_id AND NOT i.canary
         WHERE o.project_id = $1 AND o.received_at >= $2 AND o.received_at < $3",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(issue_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok((r.get("events"), r.get("people"), r.get("total")))
}

/// Kept and sampled events of one issue in `[from, to)`.
pub async fn issue_sampled(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<(i64, i64)> {
    let r = sqlx::query(
        "SELECT COALESCE(sum(kept), 0)::bigint AS kept, COALESCE(sum(sampled), 0)::bigint AS sampled FROM issue_sampled_hours
         WHERE project_id = $1 AND issue_id = $2 AND hour >= date_trunc('hour', $3::timestamptz) AND hour < $4",
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?;
    Ok((r.get("kept"), r.get("sampled")))
}

/// One alert delivery of the window, with whether a person acted on its issue in time.
#[derive(Debug, Clone, PartialEq)]
pub struct AlertRow {
    pub rule_id: Uuid,
    pub issue_id: Option<Uuid>,
    pub trigger: String,
    pub state: String,
    pub created_at: DateTime<Utc>,
    /// `acknowledged`, `resolved` or `fix_attempt`: the first action within the acted-on window.
    pub acted: Option<String>,
    /// The issue's priority now (`low` … `urgent`, `None` when not assessed).
    pub priority: Option<String>,
}

/// The alert deliveries of `[from, to)` that a rule raised (not test messages, not the digest
/// messages that bundle held ones), oldest first, at most [`MAX_DELIVERIES`]; and whether there
/// were more. For each one that names an issue: did, within `act_window` after it, a person set
/// the issue acknowledged or resolved (audit `issue.state`) or report a fix attempt for it.
pub async fn alerts(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, act_window: chrono::Duration) -> Result<(Vec<AlertRow>, bool)> {
    let rows = sqlx::query(
        r#"
        SELECT d.rule_id, d.issue_id, d.trigger, d.state, d.created_at, i.priority,
               CASE WHEN d.issue_id IS NULL THEN NULL ELSE (
                 SELECT x.what FROM (
                   SELECT a.detail ->> 'to' AS what, a.at FROM audit_log a
                   WHERE a.project_id = $1 AND a.action = 'issue.state' AND a.target = d.issue_id::text
                     AND a.detail ->> 'to' IN ('acknowledged', 'resolved') AND a.at >= d.created_at AND a.at < d.created_at + $4
                   UNION ALL
                   SELECT 'fix_attempt', f.created_at FROM fix_attempts f
                   WHERE f.project_id = $1 AND f.issue_id = d.issue_id AND f.created_at >= d.created_at AND f.created_at < d.created_at + $4
                 ) x ORDER BY x.at LIMIT 1) END AS acted
        FROM alert_deliveries d LEFT JOIN issues i ON i.id = d.issue_id
        WHERE d.project_id = $1 AND d.created_at >= $2 AND d.created_at < $3 AND d.trigger NOT IN ('test', 'digest')
          AND NOT COALESCE(i.canary, false)
        ORDER BY d.created_at
        LIMIT $5
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(act_window)
    .bind(MAX_DELIVERIES + 1)
    .fetch_all(&mut **tx)
    .await?;
    let more = rows.len() as i64 > MAX_DELIVERIES;
    let out = rows
        .iter()
        .take(MAX_DELIVERIES as usize)
        .map(|r| AlertRow {
            rule_id: r.get("rule_id"),
            issue_id: r.get("issue_id"),
            trigger: r.get("trigger"),
            state: r.get("state"),
            created_at: r.get("created_at"),
            acted: r.get("acted"),
            priority: r.get("priority"),
        })
        .collect();
    Ok((out, more))
}

/// Digest messages sent per rule in `[from, to)` (one message for many held alerts).
pub async fn digests(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<HashMap<Uuid, i64>> {
    let rows = sqlx::query(
        "SELECT rule_id, count(*) AS n FROM alert_deliveries WHERE project_id = $1 AND trigger = 'digest' AND created_at >= $2 AND created_at < $3 GROUP BY rule_id",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get("rule_id"), r.get("n"))).collect())
}

/// When each target last changed after `since`: the noise controls' history (`issue:<id>` for a
/// mute or sampling change, `rule:<id>` for a delivery change) and alert rule edits (`rule:<id>`,
/// audit `alert_rule.update`).
pub async fn last_changes(tx: &mut Tx, project_id: Uuid, since: DateTime<Utc>) -> Result<HashMap<String, DateTime<Utc>>> {
    let rows = sqlx::query(
        r#"
        SELECT k, max(at) AS at FROM (
          SELECT CASE WHEN control IN ('issue_mute', 'issue_sampling') THEN 'issue:' || target
                      WHEN control = 'rule_delivery' THEN 'rule:' || target ELSE control END AS k, at
          FROM noise_settings_history WHERE project_id = $1 AND at >= $2
          UNION ALL
          SELECT 'rule:' || target, at FROM audit_log WHERE project_id = $1 AND action = 'alert_rule.update' AND at >= $2 AND target IS NOT NULL
        ) c GROUP BY k
        "#,
    )
    .bind(project_id)
    .bind(since)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get("k"), r.get("at"))).collect())
}

/// The project's newest ingest settings versions, newest first (at most 200): a suggestion about
/// one limit counts from the moment that limit got its current value.
pub async fn ingest_versions(tx: &mut Tx, project_id: Uuid) -> Result<Vec<(DateTime<Utc>, Value)>> {
    let rows = sqlx::query("SELECT valid_from, settings FROM ingest_settings_history WHERE project_id = $1 ORDER BY valid_from DESC LIMIT 200")
        .bind(project_id)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| (r.get("valid_from"), r.get("settings"))).collect())
}

pub const ACTION_DISMISS: &str = "noise.suggestion.dismiss";
pub const ACTION_RESTORE: &str = "noise.suggestion.restore";

/// A suggestion somebody dismissed (its newest dismiss / restore row is a dismiss).
#[derive(Debug, Clone, PartialEq)]
pub struct Dismissal {
    pub id: String,
    pub at: DateTime<Utc>,
    pub actor: String,
    /// The suggestion's evidence when it was dismissed.
    pub evidence: Value,
}

/// The suggestions dismissed in the last [`DISMISSAL_DAYS`] and not restored since.
pub async fn dismissals(tx: &mut Tx, project_id: Uuid) -> Result<Vec<Dismissal>> {
    let rows = sqlx::query(
        r#"
        SELECT target, at, actor, detail FROM (
          SELECT DISTINCT ON (target) target, at, actor, action, detail FROM audit_log
          WHERE project_id = $1 AND action IN ($2, $3) AND at >= now() - make_interval(days => $4::int) AND target IS NOT NULL
          ORDER BY target, at DESC, id DESC) d
        WHERE action = $2 ORDER BY at DESC LIMIT 200
        "#,
    )
    .bind(project_id)
    .bind(ACTION_DISMISS)
    .bind(ACTION_RESTORE)
    .bind(DISMISSAL_DAYS as i32)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Dismissal {
            id: r.get("target"),
            at: r.get("at"),
            actor: r.get("actor"),
            evidence: r.get::<Value, _>("detail").get("evidence").cloned().unwrap_or(Value::Null),
        })
        .collect())
}

/// Records a dismissal or its undo in the audit log (the view reads the newest per suggestion).
pub async fn record_dismissal(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, actor: &str, id: &str, dismiss: bool, evidence: &Value) -> Result<DateTime<Utc>> {
    Ok(sqlx::query_scalar("INSERT INTO audit_log (tenant_id, project_id, actor, action, target, detail) VALUES ($1, $2, $3, $4, $5, $6) RETURNING at")
        .bind(tenant_id)
        .bind(project_id)
        .bind(actor)
        .bind(if dismiss { ACTION_DISMISS } else { ACTION_RESTORE })
        .bind(id)
        .bind(json!({ "evidence": evidence }))
        .fetch_one(&mut **tx)
        .await?)
}

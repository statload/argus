//! Flood caps in the worker path (G17, docs/adr/0034 §1, migration 0027).
//!
//! Each project has, per UTC hour, a row for the whole project (`subject_id = ''`) and one per
//! subject whose events opened an issue or caused an alert. A new issue or an alert takes one unit
//! of the subject's row (when the event names a subject) and of the project's row with a
//! conditional increment — `INSERT … ON CONFLICT DO UPDATE SET n = n + 1 WHERE n < cap` — so
//! concurrent worker slots serialize on the row and never pass a cap together. A full row is
//! recognised by a plain read first: within an hour the counters only grow, so "full" stays true,
//! and a flood takes no row lock per held event. Rows are always taken subject first, project
//! second (the same order in every transaction).
//!
//! Over a cap the event is still stored and counted: an error is kept with its fingerprint and the
//! hour that held it (`error_events.flood_window`) instead of opening an issue; an alert is not
//! queued and is counted as held. The first time anything is held in an hour, one `flood` alert
//! says which cap, at which value, and the subject with the most new issues.

use argus_domain::fingerprint::Fingerprint;
use argus_domain::flood::{Cap, FloodCaps, caps_of_ingest_settings};
use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx, alerts};

/// Start of the UTC hour `at` falls in: the window of the caps.
pub fn window_of(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(TimeDelta::hours(1)).unwrap_or(at)
}

/// The caps in force for the project now (its stored ingest settings over the defaults).
pub async fn caps(tx: &mut Tx, project_id: Uuid) -> Result<FloodCaps> {
    let stored = crate::quota::get_ingest_settings(tx, project_id).await?;
    Ok(caps_of_ingest_settings(stored.as_ref()))
}

/// What a cap decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Open,
    Held(Cap),
}

#[derive(Debug, Clone, Copy)]
enum Counter {
    NewIssues,
    Alerts,
}

impl Counter {
    fn column(self) -> &'static str {
        match self {
            Counter::NewIssues => "new_issues",
            Counter::Alerts => "alerts",
        }
    }
    fn caps(self) -> (Cap, Cap) {
        match self {
            Counter::NewIssues => (Cap::SubjectNewIssues, Cap::ProjectNewIssues),
            Counter::Alerts => (Cap::SubjectAlerts, Cap::ProjectAlerts),
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct RowState {
    new_issues: i32,
    alerts: i32,
    issues_tripped: bool,
    alerts_tripped: bool,
    alerted: bool,
}

impl RowState {
    fn count(&self, c: Counter) -> i32 {
        match c {
            Counter::NewIssues => self.new_issues,
            Counter::Alerts => self.alerts,
        }
    }
    fn tripped(&self, c: Counter) -> bool {
        match c {
            Counter::NewIssues => self.issues_tripped,
            Counter::Alerts => self.alerts_tripped,
        }
    }
}

/// The project row and the subject row of the window, read without a lock.
async fn read(tx: &mut Tx, project_id: Uuid, window: DateTime<Utc>, subject: Option<&str>) -> Result<(RowState, RowState)> {
    let rows = sqlx::query(
        "SELECT subject_id, new_issues, alerts, issues_tripped_at IS NOT NULL AS it, alerts_tripped_at IS NOT NULL AS at, alerted_at IS NOT NULL AS al
         FROM flood_windows WHERE project_id = $1 AND window_start = $2 AND subject_id IN ('', COALESCE($3, ''))",
    )
    .bind(project_id)
    .bind(window)
    .bind(subject)
    .fetch_all(&mut **tx)
    .await?;
    let (mut project, mut subj) = (RowState::default(), RowState::default());
    for r in rows {
        let s = RowState {
            new_issues: r.get("new_issues"),
            alerts: r.get("alerts"),
            issues_tripped: r.get("it"),
            alerts_tripped: r.get("at"),
            alerted: r.get("al"),
        };
        if r.get::<String, _>("subject_id").is_empty() {
            project = s;
        } else {
            subj = s;
        }
    }
    Ok((project, subj))
}

/// Takes one unit of `counter` on the row unless it reached `cap`. Locks the row.
async fn take(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, window: DateTime<Utc>, subject: &str, counter: Counter, cap: u32) -> Result<bool> {
    let col = counter.column();
    let sql = format!(
        "INSERT INTO flood_windows AS w (tenant_id, project_id, window_start, subject_id, {col}) VALUES ($1, $2, $3, $4, 1)
         ON CONFLICT (project_id, window_start, subject_id) DO UPDATE SET {col} = w.{col} + 1 WHERE w.{col} < $5
         RETURNING w.{col}"
    );
    let taken = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(window)
        .bind(subject)
        .bind(i32::try_from(cap).unwrap_or(i32::MAX))
        .fetch_optional(&mut **tx)
        .await?;
    Ok(taken.is_some())
}

async fn give_back(tx: &mut Tx, project_id: Uuid, window: DateTime<Utc>, subject: &str, counter: Counter) -> Result<()> {
    let col = counter.column();
    let sql = format!("UPDATE flood_windows SET {col} = GREATEST({col} - 1, 0) WHERE project_id = $1 AND window_start = $2 AND subject_id = $3");
    sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(window).bind(subject).execute(&mut **tx).await?;
    Ok(())
}

/// Admits one new issue caused by an event received at `at` (of `subject`, if it names one).
/// Called inside the fingerprint's advisory lock, right before the issue would be created, so a
/// unit taken is a unit used.
pub async fn admit_new_issue(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, at: DateTime<Utc>, subject: Option<&str>) -> Result<Gate> {
    admit(tx, tenant_id, project_id, at, subject, Counter::NewIssues, true).await
}

/// [`admit_new_issue`] for an issue split out of an older grouping version's issue (docs/adr/0035):
/// it takes a unit like any new issue and is held like one, but holding it never sends the hour's
/// `flood` alert — under the old version the same event would have joined an existing issue and
/// opened nothing, so a version switch alone is not a flood. A new issue of the same hour that is
/// held still sends it (the hour is recorded as tripped, not as alerted).
pub async fn admit_split(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, at: DateTime<Utc>, subject: Option<&str>) -> Result<Gate> {
    admit(tx, tenant_id, project_id, at, subject, Counter::NewIssues, false).await
}

/// Admits one alert (an issue moment delivered to every matching rule). `subject` is the subject
/// of the event that caused it, when one did.
pub async fn admit_alert(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, at: DateTime<Utc>, subject: Option<&str>) -> Result<Gate> {
    admit(tx, tenant_id, project_id, at, subject, Counter::Alerts, true).await
}

async fn admit(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, at: DateTime<Utc>, subject: Option<&str>, counter: Counter, may_alert: bool) -> Result<Gate> {
    let subject = subject.filter(|s| !s.is_empty());
    let caps = caps(tx, project_id).await?;
    let window = window_of(at);
    let (subject_cap, project_cap) = counter.caps();
    let (project, subj) = read(tx, project_id, window, subject).await?;
    let held = if subject.is_some() && subj.count(counter) >= subject_cap.limit(&caps) as i32 {
        Some(subject_cap)
    } else if project.count(counter) >= project_cap.limit(&caps) as i32 {
        Some(project_cap)
    } else {
        None
    };
    let held = match held {
        Some(cap) => Some(cap),
        None => {
            let subject_ok = match subject {
                Some(s) => take(tx, tenant_id, project_id, window, s, counter, subject_cap.limit(&caps)).await?,
                None => true,
            };
            if !subject_ok {
                Some(subject_cap)
            } else if take(tx, tenant_id, project_id, window, "", counter, project_cap.limit(&caps)).await? {
                None
            } else {
                if let Some(s) = subject {
                    give_back(tx, project_id, window, s, counter).await?;
                }
                Some(project_cap)
            }
        }
    };
    let Some(cap) = held else { return Ok(Gate::Open) };
    if let Counter::Alerts = counter {
        count_held_alert(tx, tenant_id, project_id, window, subject).await?;
    }
    let row = if cap.is_subject() { subj } else { project };
    if !row.tripped(counter) || (may_alert && !project.alerted) {
        trip(tx, tenant_id, project_id, window, cap, &caps, subject, counter, may_alert).await?;
    }
    Ok(Gate::Held(cap))
}

async fn count_held_alert(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, window: DateTime<Utc>, subject: Option<&str>) -> Result<()> {
    for s in subject.into_iter().chain([""]) {
        sqlx::query(
            "INSERT INTO flood_windows AS w (tenant_id, project_id, window_start, subject_id, alerts_held) VALUES ($1, $2, $3, $4, 1)
             ON CONFLICT (project_id, window_start, subject_id) DO UPDATE SET alerts_held = w.alerts_held + 1",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(window)
        .bind(s)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Records that `cap` held something back in the window (once per row and counter, with the
/// cap's value then), and sends the hour's one `flood` alert if none went out yet.
#[allow(clippy::too_many_arguments)]
async fn trip(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    window: DateTime<Utc>,
    cap: Cap,
    caps: &FloodCaps,
    subject: Option<&str>,
    counter: Counter,
    may_alert: bool,
) -> Result<()> {
    let (at_col, cap_col) = match counter {
        Counter::NewIssues => ("issues_tripped_at", "issue_cap"),
        Counter::Alerts => ("alerts_tripped_at", "alert_cap"),
    };
    let row_subject = if cap.is_subject() { subject.unwrap_or("") } else { "" };
    let sql = format!(
        "INSERT INTO flood_windows AS w (tenant_id, project_id, window_start, subject_id, {at_col}, {cap_col}) VALUES ($1, $2, $3, $4, now(), $5)
         ON CONFLICT (project_id, window_start, subject_id) DO UPDATE SET {at_col} = now(), {cap_col} = $5 WHERE w.{at_col} IS NULL"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(window)
        .bind(row_subject)
        .bind(cap.limit(caps) as i32)
        .execute(&mut **tx)
        .await?;
    if !may_alert {
        return Ok(());
    }

    // The subject with the most new issues in the hour: the one an operator would block.
    let top: Option<(String, i32)> = sqlx::query(
        "SELECT subject_id, new_issues FROM flood_windows WHERE project_id = $1 AND window_start = $2 AND subject_id <> ''
         ORDER BY new_issues DESC, alerts DESC, subject_id LIMIT 1",
    )
    .bind(project_id)
    .bind(window)
    .fetch_optional(&mut **tx)
    .await?
    .map(|r| (r.get("subject_id"), r.get("new_issues")));
    let top_subject = match (cap.is_subject(), subject, &top) {
        (true, Some(s), _) => Some(s.to_string()),
        (_, _, Some((s, _))) => Some(s.clone()),
        _ => None,
    };
    let detail = json!({
        "window_start": window,
        "window_end": window + TimeDelta::hours(1),
        "cap": cap.as_str(),
        "what": cap.what(),
        "limit": cap.limit(caps),
        "subject": if cap.is_subject() { subject } else { None },
        "top_subject": top_subject,
        "top_subject_new_issues": top.as_ref().map(|(_, n)| *n),
        "caps": caps,
    });
    let first = sqlx::query(
        "INSERT INTO flood_windows AS w (tenant_id, project_id, window_start, subject_id, alerted_at, alert_detail) VALUES ($1, $2, $3, '', now(), $4)
         ON CONFLICT (project_id, window_start, subject_id) DO UPDATE SET alerted_at = now(), alert_detail = $4 WHERE w.alerted_at IS NULL
         RETURNING 1",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(window)
    .bind(&detail)
    .fetch_optional(&mut **tx)
    .await?;
    if first.is_some() {
        let n = alerts::fan_out_flood(tx, tenant_id, project_id, window, &detail).await?;
        tracing::warn!(%project_id, cap = cap.as_str(), limit = cap.limit(caps), window = %window, deliveries = n, "flood cap reached; further new issues / alerts of this hour are held");
    }
    Ok(())
}

/// Keeps an error whose new fingerprint a cap held: stored, counted, inspectable, no issue.
/// It keeps the grouping version it was held with (docs/adr/0035): released later, it joins the
/// issue of the same fingerprint.
pub async fn hold_event(tx: &mut Tx, project_id: Uuid, event_id: Uuid, fingerprint: &Fingerprint, provisional: bool, at: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "UPDATE error_events SET issue_id = NULL, fingerprint = $3, provisional = $4, flood_window = $5, grouping_version = $6
         WHERE project_id = $1 AND event_id = $2",
    )
    .bind(project_id)
    .bind(event_id)
    .bind(&fingerprint.hash)
    .bind(provisional)
    .bind(window_of(at))
    .bind(fingerprint.grouping_version)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The event got its issue (it was held before): it is no longer held.
pub async fn clear_hold(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE error_events SET flood_window = NULL WHERE project_id = $1 AND event_id = $2 AND flood_window IS NOT NULL")
        .bind(project_id)
        .bind(event_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The fingerprint opened its issue: the errors a cap held with it are processed again and join
/// it (no second alert: they are not new). One queued job per event, like every reprocess.
pub async fn release_held(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, fingerprint: &str) -> Result<u64> {
    Ok(sqlx::query(
        r#"
        INSERT INTO jobs (tenant_id, project_id, kind, payload)
        SELECT $1, $2, 'process_event', jsonb_build_object('event_id', e.event_id, 'received_at', e.received_at, 'kind', e.kind, 'reprocess', true)
        FROM error_events e
        WHERE e.project_id = $2 AND e.flood_window IS NOT NULL AND e.fingerprint = $3
          AND NOT EXISTS (SELECT 1 FROM jobs j WHERE j.project_id = $2 AND j.kind = 'process_event' AND j.state = 'queued'
                            AND j.payload ->> 'event_id' = e.event_id::text)
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(fingerprint)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

/// Whether the event is held by a flood cap, and in which hour.
pub async fn held_window(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<Option<DateTime<Utc>>> {
    Ok(sqlx::query_scalar("SELECT flood_window FROM error_events WHERE project_id = $1 AND event_id = $2")
        .bind(project_id)
        .bind(event_id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten())
}

/// The project's hours in `[from, to)` that counted anything, newest first: counters, what
/// tripped, the held errors by fingerprint (with a sample event each) and the top subjects.
pub async fn windows(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, only_tripped: bool) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'window_start', w.window_start, 'window_end', w.window_start + interval '1 hour',
          'new_issues', w.new_issues, 'alerts', w.alerts, 'alerts_held', w.alerts_held,
          'issues_tripped_at', w.issues_tripped_at, 'issue_cap', w.issue_cap,
          'alerts_tripped_at', w.alerts_tripped_at, 'alert_cap', w.alert_cap,
          'flood_alert_at', w.alerted_at, 'flood_alert', w.alert_detail,
          'events_held', (SELECT count(*) FROM error_events e WHERE e.project_id = w.project_id AND e.flood_window = w.window_start),
          'held_fingerprints', COALESCE((
             SELECT jsonb_agg(jsonb_build_object('fingerprint', h.fingerprint, 'events', h.n, 'sample_event_id', h.sample) ORDER BY h.n DESC, h.fingerprint)
             FROM (SELECT e.fingerprint, count(*) AS n, min(e.event_id::text) AS sample FROM error_events e
                   WHERE e.project_id = w.project_id AND e.flood_window = w.window_start GROUP BY e.fingerprint
                   ORDER BY count(*) DESC, e.fingerprint LIMIT 20) h), '[]'::jsonb),
          'subjects', COALESCE((
             SELECT jsonb_agg(jsonb_build_object('subject_id', s.subject_id, 'new_issues', s.new_issues, 'alerts', s.alerts, 'alerts_held', s.alerts_held,
                                                 'issues_tripped_at', s.issues_tripped_at, 'alerts_tripped_at', s.alerts_tripped_at,
                                                 'events_held', (SELECT count(*) FROM error_events e WHERE e.project_id = s.project_id
                                                                   AND e.flood_window = s.window_start AND e.subject_id = s.subject_id))
                              ORDER BY s.new_issues DESC, s.subject_id)
             FROM (SELECT * FROM flood_windows s WHERE s.project_id = w.project_id AND s.window_start = w.window_start AND s.subject_id <> ''
                   ORDER BY s.new_issues DESC, s.subject_id LIMIT 10) s), '[]'::jsonb)
        )
        FROM flood_windows w
        WHERE w.project_id = $1 AND w.subject_id = '' AND w.window_start >= $2 AND w.window_start < $3
          AND (NOT $4 OR w.issues_tripped_at IS NOT NULL OR w.alerts_tripped_at IS NOT NULL
               OR EXISTS (SELECT 1 FROM flood_windows s WHERE s.project_id = w.project_id AND s.window_start = w.window_start
                            AND (s.issues_tripped_at IS NOT NULL OR s.alerts_tripped_at IS NOT NULL)))
        ORDER BY w.window_start DESC
        LIMIT 200
        "#,
    )
    .bind(project_id)
    .bind(window_of(from))
    .bind(to)
    .bind(only_tripped)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// One hour in which a cap held something back, as the evidence model and the alarms read it.
#[derive(Debug, Clone, PartialEq)]
pub struct Trip {
    pub window_start: DateTime<Utc>,
    pub caps: Vec<String>,
    pub events_held: i64,
    pub alerts_held: i64,
    pub top_subject: Option<String>,
}

/// The hours of `[from, to]` in which a cap of the project held new issues or alerts.
pub async fn trips(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Trip>> {
    let rows = sqlx::query(
        r#"
        SELECT w.window_start,
               ARRAY(SELECT DISTINCT c FROM flood_windows s,
                       LATERAL (VALUES (CASE WHEN s.issues_tripped_at IS NOT NULL THEN CASE WHEN s.subject_id = '' THEN 'project_new_issues' ELSE 'subject_new_issues' END END),
                                       (CASE WHEN s.alerts_tripped_at IS NOT NULL THEN CASE WHEN s.subject_id = '' THEN 'project_alerts' ELSE 'subject_alerts' END END)) v(c)
                     WHERE s.project_id = w.project_id AND s.window_start = w.window_start AND c IS NOT NULL ORDER BY c) AS caps,
               (SELECT count(*) FROM error_events e WHERE e.project_id = w.project_id AND e.flood_window = w.window_start) AS events_held,
               w.alerts_held::bigint AS alerts_held,
               w.alert_detail ->> 'top_subject' AS top_subject
        FROM flood_windows w
        WHERE w.project_id = $1 AND w.subject_id = '' AND w.window_start >= $2 AND w.window_start <= $3 AND w.alerted_at IS NOT NULL
        ORDER BY w.window_start
        "#,
    )
    .bind(project_id)
    .bind(window_of(from))
    .bind(to)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Trip {
            window_start: r.get("window_start"),
            caps: r.get("caps"),
            events_held: r.get("events_held"),
            alerts_held: r.get("alerts_held"),
            top_subject: r.get("top_subject"),
        })
        .collect())
}

/// Retention: the hours older than the errors they describe.
pub async fn delete_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    Ok(sqlx::query("DELETE FROM flood_windows WHERE window_start < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected())
}

/// Subject deletion: the subject's own rows go; the project rows keep their counts (they are
/// the project's), the subject's id in a stored flood alert is cleaned with the other issue-level
/// text (`maintenance::delete_subject`).
pub async fn forget_subject(tx: &mut Tx, project_id: Uuid, subject_id: &str) -> Result<u64> {
    Ok(sqlx::query("DELETE FROM flood_windows WHERE project_id = $1 AND subject_id = $2")
        .bind(project_id)
        .bind(subject_id)
        .execute(&mut **tx)
        .await?
        .rows_affected())
}

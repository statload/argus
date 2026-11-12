//! Scheduled-job monitors (docs/adr/0006): rows, check-in application and periodic evaluation.
//!
//! The decisions live in `argus_domain::monitor` (pure). This module only moves state between
//! that state machine and the row, under a row lock, and turns transitions into the monitor's
//! issue + alert deliveries — all in the caller's transaction, so a transition and its alert
//! commit together or not at all.

use argus_domain::monitor::{self, CheckIn, CheckInStatus, Config, ConfigInput, Schedule, ScheduleSpec, State, Status, Transition};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::{Db, Result, StorageError, Tx, alerts, jobs};

/// How often a tenant's monitors are evaluated. Detection latency is at most this + grace.
pub const EVALUATE_INTERVAL_SECS: i64 = 30;
/// Monitors handled per evaluation run; the rest is picked up by the next run.
const EVALUATE_BATCH: i64 = 500;
/// Marks issues that belong to a monitor rather than to a fingerprint.
const MONITOR_GROUPING_VERSION: i32 = 0;

const COLUMNS: &str = "id, slug, cron, timezone, every_seconds, grace_seconds, max_runtime_seconds, enabled, status, next_expected_at,
                       in_progress_since, in_progress_id, last_checkin_at, last_completed_id, issue_id, environment";

struct MonitorRow {
    id: Uuid,
    project_id: Uuid,
    slug: String,
    cfg: Config,
    state: State,
    enabled: bool,
    issue_id: Option<Uuid>,
    environment: Option<String>,
}

fn read(r: &PgRow, project_id: Uuid) -> Result<MonitorRow> {
    let slug: String = r.get("slug");
    let spec = match r.get::<Option<String>, _>("cron") {
        Some(expr) => ScheduleSpec::Cron { expr, timezone: r.get::<Option<String>, _>("timezone").unwrap_or_else(|| "UTC".into()) },
        None => ScheduleSpec::Every { seconds: i64::from(r.get::<Option<i32>, _>("every_seconds").unwrap_or(0)) },
    };
    // Validated on the way in; can only fail if the time-zone database lost a zone.
    let schedule = Schedule::parse(spec).map_err(|e| StorageError::Other(format!("monitor {slug:?} has an unusable schedule: {e}")))?;
    let status: String = r.get("status");
    Ok(MonitorRow {
        id: r.get("id"),
        project_id,
        slug,
        cfg: Config {
            schedule,
            grace_seconds: i64::from(r.get::<i32, _>("grace_seconds")),
            max_runtime_seconds: i64::from(r.get::<i32, _>("max_runtime_seconds")),
        },
        state: State {
            status: Status::parse(&status).unwrap_or(Status::Pending),
            next_expected_at: r.get("next_expected_at"),
            in_progress_since: r.get("in_progress_since"),
            in_progress_id: r.get("in_progress_id"),
            last_checkin_at: r.get("last_checkin_at"),
            last_completed_id: r.get("last_completed_id"),
        },
        enabled: r.get("enabled"),
        issue_id: r.get("issue_id"),
        environment: r.get("environment"),
    })
}

fn spec_columns(spec: &ScheduleSpec) -> (Option<&str>, Option<&str>, Option<i32>) {
    match spec {
        ScheduleSpec::Cron { expr, timezone } => (Some(expr.as_str()), Some(timezone.as_str()), None),
        ScheduleSpec::Every { seconds } => (None, None, Some(*seconds as i32)),
    }
}

async fn lock(tx: &mut Tx, project_id: Uuid, slug: &str) -> Result<Option<MonitorRow>> {
    let sql = format!("SELECT {COLUMNS} FROM monitors WHERE project_id = $1 AND slug = $2 FOR UPDATE");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(slug).fetch_optional(&mut **tx).await?;
    row.as_ref().map(|r| read(r, project_id)).transpose()
}

async fn save_state(tx: &mut Tx, m: &MonitorRow, now: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "UPDATE monitors SET status_changed_at = CASE WHEN status <> $2 THEN $9 ELSE status_changed_at END, status = $2, next_expected_at = $3,
                in_progress_since = $4, in_progress_id = $5, last_checkin_at = $6, last_completed_id = $7, issue_id = $8, updated_at = $9
         WHERE id = $1",
    )
    .bind(m.id)
    .bind(m.state.status.as_str())
    .bind(m.state.next_expected_at)
    .bind(m.state.in_progress_since)
    .bind(&m.state.in_progress_id)
    .bind(m.state.last_checkin_at)
    .bind(&m.state.last_completed_id)
    .bind(m.issue_id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Arms the tenant's evaluation job unless one is already queued or running.
pub async fn ensure_evaluator(tx: &mut Tx, tenant_id: Uuid) -> Result<()> {
    sqlx::query("INSERT INTO jobs (tenant_id, kind) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(tenant_id)
        .bind(jobs::KIND_EVALUATE_MONITORS)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn any_enabled(tx: &mut Tx) -> Result<bool> {
    Ok(sqlx::query("SELECT EXISTS (SELECT 1 FROM monitors WHERE enabled)").fetch_one(&mut **tx).await?.get(0))
}

impl Db {
    /// Re-arms the evaluation job of every tenant that has monitors. Normally the job re-queues
    /// itself; this covers a job that was dead-lettered, which would otherwise silence exactly
    /// the alerts that fire when nothing else happens. Returns the number of jobs created.
    pub async fn ensure_monitor_evaluators(&self) -> Result<u64> {
        let mut created = 0;
        // `monitors` is FORCE-RLS'd, so there is no cross-tenant query to ask this in one go.
        for tenant_id in self.list_tenant_ids().await? {
            let mut tx = self.tenant_tx(tenant_id).await?;
            created +=
                sqlx::query("INSERT INTO jobs (tenant_id, kind) SELECT $1, $2 WHERE EXISTS (SELECT 1 FROM monitors WHERE enabled) ON CONFLICT DO NOTHING")
                    .bind(tenant_id)
                    .bind(jobs::KIND_EVALUATE_MONITORS)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
            tx.commit().await?;
        }
        Ok(created)
    }
}

// ---------------------------------------------------------------------------------------------
// Create / update / list / delete
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upsert {
    Created,
    /// Schedule or enabled flag changed: state was reset.
    Restarted,
    /// Only grace / max runtime changed.
    Updated,
    Unchanged,
}

/// Creates the monitor or updates its settings. `enabled: None` keeps the current value.
/// A changed schedule or a toggled monitor starts over: pending, expecting the next run from
/// `now`, so expectations from the old settings cannot fire.
#[allow(clippy::too_many_arguments)]
pub async fn upsert(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    slug: &str,
    input: &ConfigInput,
    enabled: Option<bool>,
    actor: &str,
    now: DateTime<Utc>,
) -> Result<Upsert> {
    let schedule = Schedule::parse(input.schedule.clone()).map_err(StorageError::Other)?;
    let (cron, timezone, every) = spec_columns(&input.schedule);
    let grace = input.grace_seconds.unwrap_or(monitor::DEFAULT_GRACE_SECONDS);
    let max_runtime = input.max_runtime_seconds.unwrap_or(monitor::DEFAULT_MAX_RUNTIME_SECONDS);
    let created = sqlx::query(
        "INSERT INTO monitors (id, tenant_id, project_id, slug, cron, timezone, every_seconds, grace_seconds, max_runtime_seconds, enabled, next_expected_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) ON CONFLICT (project_id, slug) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(project_id)
    .bind(slug)
    .bind(cron)
    .bind(timezone)
    .bind(every)
    .bind(grace as i32)
    .bind(max_runtime as i32)
    .bind(enabled.unwrap_or(true))
    .bind(schedule.next_after(now))
    .bind(actor)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1;
    if created {
        ensure_evaluator(tx, tenant_id).await?;
        return Ok(Upsert::Created);
    }
    // Deleted between the insert attempt and the lock: nothing to update.
    let Some(mut m) = lock(tx, project_id, slug).await? else { return Ok(Upsert::Unchanged) };
    let enabled = enabled.unwrap_or(m.enabled);
    let grace = input.grace_seconds.unwrap_or(m.cfg.grace_seconds);
    let max_runtime = input.max_runtime_seconds.unwrap_or(m.cfg.max_runtime_seconds);
    let restart = *m.cfg.schedule.spec() != input.schedule || enabled != m.enabled;
    // SDKs repeat the schedule on every check-in; the common case must cost one locked read.
    if !restart && grace == m.cfg.grace_seconds && max_runtime == m.cfg.max_runtime_seconds {
        return Ok(Upsert::Unchanged);
    }
    sqlx::query(
        "UPDATE monitors SET cron = $2, timezone = $3, every_seconds = $4, grace_seconds = $5, max_runtime_seconds = $6, enabled = $7, updated_at = $8 WHERE id = $1",
    )
    .bind(m.id)
    .bind(cron)
    .bind(timezone)
    .bind(every)
    .bind(grace as i32)
    .bind(max_runtime as i32)
    .bind(enabled)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    if restart {
        // An incident judged against the old settings says nothing about the new ones.
        resolve_issue(tx, &m, now).await?;
        let cfg = Config { schedule, grace_seconds: grace, max_runtime_seconds: max_runtime };
        m.state = State { last_checkin_at: m.state.last_checkin_at, last_completed_id: m.state.last_completed_id.take(), ..State::new(&cfg, now) };
        save_state(tx, &m, now).await?;
    }
    ensure_evaluator(tx, tenant_id).await?;
    Ok(if restart { Upsert::Restarted } else { Upsert::Updated })
}

pub async fn list(tx: &mut Tx, project_id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'id', m.id, 'slug', m.slug,
          'schedule', CASE WHEN m.cron IS NOT NULL THEN jsonb_build_object('cron', m.cron, 'timezone', m.timezone)
                           ELSE jsonb_build_object('every_seconds', m.every_seconds) END
                      || jsonb_build_object('grace_seconds', m.grace_seconds, 'max_runtime_seconds', m.max_runtime_seconds),
          'enabled', m.enabled,
          'state', CASE WHEN m.enabled THEN m.status ELSE 'disabled' END, 'state_changed_at', m.status_changed_at,
          'next_expected_at', CASE WHEN m.enabled THEN m.next_expected_at END,
          'in_progress_since', m.in_progress_since,
          'last_check_in', CASE WHEN m.last_checkin_at IS NOT NULL THEN jsonb_build_object(
              'at', m.last_checkin_at, 'status', m.last_checkin_status, 'duration_ms', m.last_duration_ms, 'environment', m.environment) END,
          'issue_id', m.issue_id, 'created_by', m.created_by, 'created_at', m.created_at)
        FROM monitors m WHERE m.project_id = $1 ORDER BY m.slug
        "#,
    )
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Deletes the monitor. Its issue stays (history), resolved so it does not look open.
pub async fn delete(tx: &mut Tx, project_id: Uuid, slug: &str, now: DateTime<Utc>) -> Result<bool> {
    let Some(m) = lock(tx, project_id, slug).await? else { return Ok(false) };
    resolve_issue(tx, &m, now).await?;
    sqlx::query("DELETE FROM monitors WHERE id = $1").bind(m.id).execute(&mut **tx).await?;
    Ok(true)
}

// ---------------------------------------------------------------------------------------------
// Transitions → issue + alerts
// ---------------------------------------------------------------------------------------------

fn incident_title(m: &MonitorRow, kind: Status) -> (String, &'static str) {
    match kind {
        Status::TimedOut => (format!("Monitor {}: run exceeded {} s", m.slug, m.cfg.max_runtime_seconds), "MonitorTimedOut"),
        Status::Failed => (format!("Monitor {}: run failed", m.slug), "MonitorFailed"),
        _ => (format!("Monitor {}: missed check-in", m.slug), "MonitorMissed"),
    }
}

fn schedule_text(spec: &ScheduleSpec) -> String {
    match spec {
        ScheduleSpec::Cron { expr, timezone } => format!("cron {expr} ({timezone})"),
        ScheduleSpec::Every { seconds } => format!("every {seconds} s"),
    }
}

/// Opens or updates the monitor's issue and queues alerts when this starts an incident.
/// The issue is the monitor's ONE signal: it is created once, counts failures in
/// `occurrence_count`, is resolved on recovery and regresses on the next incident — so the
/// existing `new_issue` / `regression` rules cover monitors without knowing about them.
async fn raise(tx: &mut Tx, tenant_id: Uuid, m: &mut MonitorRow, kind: Status, incident: bool, now: DateTime<Utc>) -> Result<()> {
    let (title, error_type) = incident_title(m, kind);
    let previous: Option<String> = match m.issue_id {
        Some(id) => sqlx::query("SELECT state FROM issues WHERE id = $1 AND project_id = $2 FOR UPDATE")
            .bind(id)
            .bind(m.project_id)
            .fetch_optional(&mut **tx)
            .await?
            .map(|r| r.get(0)),
        None => None,
    };
    let (issue_id, lifecycle) = match (m.issue_id, previous.as_deref()) {
        (Some(id), Some(state)) => {
            let reopened = state == "resolved";
            sqlx::query(
                "UPDATE issues SET title = $2, error_type = $3, occurrence_count = occurrence_count + 1, last_seen_at = $4, last_occurred_at = $4,
                        state = CASE WHEN state = 'resolved' THEN 'regressed' ELSE state END,
                        resolved_at = CASE WHEN state = 'resolved' THEN NULL ELSE resolved_at END
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&title)
            .bind(error_type)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            (id, reopened.then_some("regression"))
        }
        _ => {
            let short_id: i64 = sqlx::query("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING issue_counter")
                .bind(m.project_id)
                .fetch_one(&mut **tx)
                .await?
                .get(0);
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO issues (id, tenant_id, project_id, short_id, title, culprit, error_type, level, grouping_version, occurrence_count,
                                     first_seen_at, last_seen_at, first_occurred_at, last_occurred_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 'error', $8, 1, $9, $9, $9, $9)",
            )
            .bind(id)
            .bind(tenant_id)
            .bind(m.project_id)
            .bind(short_id)
            .bind(&title)
            .bind(schedule_text(m.cfg.schedule.spec()))
            .bind(error_type)
            .bind(MONITOR_GROUPING_VERSION)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            m.issue_id = Some(id);
            (id, Some("new_issue"))
        }
    };
    let environment = m.environment.as_deref();
    if let Some(trigger) = lifecycle {
        alerts::fan_out(tx, tenant_id, m.project_id, issue_id, trigger, environment).await?;
    }
    // A further failure of an incident that is already open is counted above, not announced again.
    if incident || lifecycle.is_some() {
        alerts::fan_out(tx, tenant_id, m.project_id, issue_id, "monitor", environment).await?;
    }
    Ok(())
}

async fn resolve_issue(tx: &mut Tx, m: &MonitorRow, now: DateTime<Utc>) -> Result<()> {
    if let Some(id) = m.issue_id {
        sqlx::query("UPDATE issues SET state = 'resolved', resolved_at = $2, resolved_in_release = NULL WHERE id = $1 AND state <> 'resolved'")
            .bind(id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn act(tx: &mut Tx, tenant_id: Uuid, m: &mut MonitorRow, transition: Transition, now: DateTime<Utc>) -> Result<()> {
    match transition {
        Transition::None | Transition::Stale => Ok(()),
        Transition::Incident(kind) => raise(tx, tenant_id, m, kind, true, now).await,
        Transition::StillBad(kind) => raise(tx, tenant_id, m, kind, false, now).await,
        Transition::Recovered => {
            resolve_issue(tx, m, now).await?;
            // Only a real recovery is announced: a restart or a delete also resolves the issue,
            // but says nothing about the job's health.
            if let Some(issue_id) = m.issue_id {
                alerts::fan_out_recovery(tx, tenant_id, m.project_id, issue_id, m.environment.as_deref()).await?;
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Check-ins
// ---------------------------------------------------------------------------------------------

pub struct CheckInEvent {
    pub check_in: CheckIn,
    /// When the check-in happened: the client's clock, never later than our receive time.
    pub at: DateTime<Utc>,
    pub duration_ms: Option<f64>,
    pub environment: Option<String>,
}

/// Loads a stored event as a check-in; `None` when it is not one. `received_at` routes to the partition.
pub async fn load_check_in(tx: &mut Tx, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> Result<Option<CheckInEvent>> {
    let row = sqlx::query(
        "SELECT occurred_at, duration_ms, environment, payload -> 'attributes' AS attributes
         FROM events WHERE received_at = $3 AND project_id = $1 AND event_id = $2 AND kind = 'health' AND name = $4",
    )
    .bind(project_id)
    .bind(event_id)
    .bind(received_at)
    .bind(monitor::CHECKIN_EVENT_NAME)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let attributes: Option<Value> = row.get("attributes");
    // Ingest validated the shape; an event that no longer parses is skipped, not retried forever.
    let Ok(check_in) = CheckIn::from_attributes(attributes.as_ref().and_then(Value::as_object)) else { return Ok(None) };
    let occurred_at: DateTime<Utc> = row.get("occurred_at");
    Ok(Some(CheckInEvent { check_in, at: occurred_at.min(received_at), duration_ms: row.get("duration_ms"), environment: row.get("environment") }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckInOutcome {
    /// No such monitor and the check-in carries no schedule to create it from.
    UnknownMonitor,
    /// Older than what the monitor already knows.
    Stale,
    Applied(Transition),
}

/// Applies one check-in: creates/updates the monitor when the check-in declares a schedule
/// (the SDK is the source of truth for it), then advances the state machine.
pub async fn record_check_in(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, ev: &CheckInEvent, now: DateTime<Utc>) -> Result<CheckInOutcome> {
    let c = &ev.check_in;
    let mut reschedule = false;
    if let Some(input) = &c.config {
        // Create at the check-in's time, not ours: a check-in that arrives late must not start
        // its monitor already overdue.
        reschedule = upsert(tx, tenant_id, project_id, &c.slug, input, None, "sdk", ev.at).await? == Upsert::Restarted;
    }
    let Some(mut m) = lock(tx, project_id, &c.slug).await? else { return Ok(CheckInOutcome::UnknownMonitor) };
    if !m.enabled {
        // Kept visible in the list, but a disabled monitor neither changes state nor alerts.
        sqlx::query("UPDATE monitors SET last_checkin_at = GREATEST(last_checkin_at, $2), last_checkin_status = $3, last_duration_ms = $4, environment = $5 WHERE id = $1")
            .bind(m.id)
            .bind(ev.at)
            .bind(c.status.as_str())
            .bind(ev.duration_ms)
            .bind(&ev.environment)
            .execute(&mut **tx)
            .await?;
        return Ok(CheckInOutcome::Applied(Transition::None));
    }
    let transition = monitor::apply_check_in(&m.cfg, &mut m.state, c.status, c.check_in_id.as_deref(), ev.at, reschedule);
    if transition == Transition::Stale {
        return Ok(CheckInOutcome::Stale);
    }
    m.environment = ev.environment.clone();
    act(tx, tenant_id, &mut m, transition, now).await?;
    save_state(tx, &m, now).await?;
    sqlx::query(
        "UPDATE monitors SET last_checkin_status = $2, environment = $3,
                last_duration_ms = CASE WHEN $4 THEN last_duration_ms ELSE $5 END
         WHERE id = $1",
    )
    .bind(m.id)
    .bind(c.status.as_str())
    .bind(&ev.environment)
    // The start of a run has no duration; keep the previous run's until this one ends.
    .bind(c.status == CheckInStatus::InProgress)
    .bind(ev.duration_ms)
    .execute(&mut **tx)
    .await?;
    Ok(CheckInOutcome::Applied(transition))
}

// ---------------------------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------------------------

/// Marks monitors of the transaction's tenant that are overdue (`missed`) or whose run exceeded
/// its budget (`timed_out`) at `now`. Returns how many changed.
///
/// Safe to run from several workers at once: due rows are claimed with `FOR UPDATE SKIP LOCKED`
/// and each evaluation pushes `next_expected_at` past `now`, so a second evaluator either skips
/// the locked row or, after the commit, no longer finds it due. The alert rides in the same
/// transaction as the state change.
pub async fn evaluate_due(tx: &mut Tx, tenant_id: Uuid, now: DateTime<Utc>) -> Result<usize> {
    let sql = format!(
        "SELECT project_id, {COLUMNS} FROM monitors
         WHERE enabled AND CASE WHEN in_progress_since IS NOT NULL THEN in_progress_since + make_interval(secs => max_runtime_seconds) < $1
                                ELSE next_expected_at + make_interval(secs => grace_seconds) < $1 END
         ORDER BY next_expected_at LIMIT $2 FOR UPDATE SKIP LOCKED"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(now).bind(EVALUATE_BATCH).fetch_all(&mut **tx).await?;
    let mut changed = 0;
    for r in &rows {
        let mut m = match read(r, r.get("project_id")) {
            Ok(m) => m,
            Err(e) => {
                // One unusable row must not stop every other monitor of the tenant.
                tracing::warn!(error = %e, "skipping monitor");
                continue;
            }
        };
        let transition = monitor::evaluate(&m.cfg, &mut m.state, now);
        if transition == Transition::None {
            continue;
        }
        act(tx, tenant_id, &mut m, transition, now).await?;
        save_state(tx, &m, now).await?;
        changed += 1;
    }
    Ok(changed)
}

/// When the tenant's next evaluation should run.
pub fn next_evaluation(now: DateTime<Utc>) -> DateTime<Utc> {
    now + Duration::seconds(EVALUATE_INTERVAL_SECS)
}

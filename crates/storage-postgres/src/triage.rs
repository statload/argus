//! Triage agent storage (docs/adr/0008): per-project settings, the run audit trail, and the
//! monthly budget with reservations.
//!
//! Budget invariant, per project and calendar month (UTC):
//! `spent + open reservations <= cap` holds at every commit. A model call may only be made
//! while it holds a reservation of at least its worst-case cost, so the settled spend can never
//! pass the cap however many workers run in parallel. Every reserver locks the month's budget
//! row first; that row lock is the only serialization point.

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Db, Result, Tx, jobs};

pub const MAX_LISTED_RUNS: i64 = 20;

/// First day of the calendar month `at` falls in (UTC): the budget period key.
pub fn month_of(at: DateTime<Utc>) -> NaiveDate {
    NaiveDate::from_ymd_opt(at.year(), at.month(), 1).unwrap_or_else(|| at.date_naive())
}

/// The stored settings object, `None` when the project never configured triage (= off).
pub async fn get_settings(tx: &mut Tx, project_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query("SELECT settings -> 'triage' AS s FROM projects WHERE id = $1").bind(project_id).fetch_optional(&mut **tx).await?;
    Ok(row.and_then(|r| r.get::<Option<Value>, _>("s")).filter(|v| !v.is_null()))
}

pub async fn set_settings(tx: &mut Tx, project_id: Uuid, settings: &Value) -> Result<()> {
    sqlx::query("UPDATE projects SET settings = jsonb_set(settings, '{triage}', $2, true) WHERE id = $1")
        .bind(project_id)
        .bind(settings)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Level of an issue (`debug` … `fatal`), `None` when the issue does not exist in the project.
pub async fn issue_level(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<String>> {
    let row = sqlx::query("SELECT level FROM issues WHERE project_id = $1 AND id = $2").bind(project_id).bind(issue_id).fetch_optional(&mut **tx).await?;
    Ok(row.map(|r| r.get("level")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requested {
    Queued(Uuid),
    /// The issue already has a queued or running run; nothing was added.
    AlreadyActive(Uuid),
    /// The issue's fingerprint group already had its one automatic run (docs/adr/0041 §5).
    GroupHadRun(Uuid),
}

impl Requested {
    pub fn run_id(self) -> Uuid {
        match self {
            Requested::Queued(id) | Requested::AlreadyActive(id) | Requested::GroupHadRun(id) => id,
        }
    }
}

/// Records a run request and queues its job in the caller's transaction. At most one live run
/// per issue (unique index `triage_runs_active`).
pub async fn request_run(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    trigger: &str,
    requested_by: &str,
    run_at: Option<DateTime<Utc>>,
) -> Result<Requested> {
    let id = Uuid::now_v7();
    let inserted = sqlx::query(
        "INSERT INTO triage_runs (id, tenant_id, project_id, issue_id, trigger, requested_by) VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (issue_id) WHERE state IN ('queued', 'running') DO NOTHING",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(issue_id)
    .bind(trigger)
    .bind(requested_by)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        let active =
            sqlx::query("SELECT id FROM triage_runs WHERE issue_id = $1 AND state IN ('queued', 'running')").bind(issue_id).fetch_optional(&mut **tx).await?;
        if let Some(row) = active {
            return Ok(Requested::AlreadyActive(row.get("id")));
        }
        // The live run finished between the two statements: nothing blocks a new one now.
        sqlx::query("INSERT INTO triage_runs (id, tenant_id, project_id, issue_id, trigger, requested_by) VALUES ($1, $2, $3, $4, $5, $6)")
            .bind(id)
            .bind(tenant_id)
            .bind(project_id)
            .bind(issue_id)
            .bind(trigger)
            .bind(requested_by)
            .execute(&mut **tx)
            .await?;
    }
    jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_TRIAGE_ISSUE, serde_json::json!({ "run_id": id }), run_at).await?;
    Ok(Requested::Queued(id))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    Started {
        issue_id: Option<Uuid>,
        trigger: String,
    },
    /// A previous attempt of the job already started this run (worker died or lost its lease).
    /// The caller must not spend again; it closes the run as `interrupted`.
    AlreadyRunning,
    Finished,
    Missing,
}

/// Moves a queued run to `running`. Committed on its own before any model call, so a retried
/// job can tell "never started" from "started and possibly paid for".
pub async fn start_run(tx: &mut Tx, run_id: Uuid) -> Result<Start> {
    let started = sqlx::query("UPDATE triage_runs SET state = 'running', started_at = now() WHERE id = $1 AND state = 'queued' RETURNING issue_id, trigger")
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some(row) = started {
        return Ok(Start::Started { issue_id: row.get("issue_id"), trigger: row.get("trigger") });
    }
    let state: Option<String> =
        sqlx::query("SELECT state FROM triage_runs WHERE id = $1").bind(run_id).fetch_optional(&mut **tx).await?.map(|r| r.get("state"));
    Ok(match state.as_deref() {
        Some("running") => Start::AlreadyRunning,
        Some(_) => Start::Finished,
        None => Start::Missing,
    })
}

pub async fn set_run_model(tx: &mut Tx, run_id: Uuid, provider: &str, model: &str, prompt_version: i32) -> Result<()> {
    sqlx::query("UPDATE triage_runs SET provider = $2, model = $3, prompt_version = $4 WHERE id = $1")
        .bind(run_id)
        .bind(provider)
        .bind(model)
        .bind(prompt_version)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Closes a run. Token and cost counters were already written call by call (`settle`).
pub async fn finish_run(tx: &mut Tx, run_id: Uuid, outcome: &str, reason: Option<&str>, result: Option<&Value>, tool_calls: i32) -> Result<()> {
    sqlx::query(
        "UPDATE triage_runs SET state = 'finished', outcome = $2, reason = left($3, 1000), result = $4, tool_calls = $5, finished_at = now(),
                duration_ms = (extract(epoch FROM now() - COALESCE(started_at, created_at)) * 1000)::bigint
         WHERE id = $1 AND state <> 'finished'",
    )
    .bind(run_id)
    .bind(outcome)
    .bind(reason)
    .bind(result)
    .bind(tool_calls)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Budget
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reservation {
    pub id: Uuid,
    pub project_id: Uuid,
    pub month: NaiveDate,
    pub amount_micro_usd: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetStatus {
    pub month: NaiveDate,
    pub spent_micro_usd: i64,
    /// Reserved by calls in flight (unexpired reservations).
    pub reserved_micro_usd: i64,
    pub model_calls: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reserve {
    Granted(Reservation),
    /// `spent + reserved + amount` would pass the cap. Nothing was reserved.
    Refused(BudgetStatus),
}

async fn open_reservations(tx: &mut Tx, project_id: Uuid, month: NaiveDate) -> Result<i64> {
    let row = sqlx::query(
        "SELECT COALESCE(sum(amount_micro_usd), 0)::bigint AS reserved FROM triage_reservations WHERE project_id = $1 AND month = $2 AND expires_at > now()",
    )
    .bind(project_id)
    .bind(month)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get("reserved"))
}

/// Month-to-date spend and open reservations of a project. Read-only (no lock).
pub async fn budget_status(tx: &mut Tx, project_id: Uuid, month: NaiveDate) -> Result<BudgetStatus> {
    let row = sqlx::query("SELECT spent_micro_usd, model_calls FROM triage_budget WHERE project_id = $1 AND month = $2")
        .bind(project_id)
        .bind(month)
        .fetch_optional(&mut **tx)
        .await?;
    let (spent, calls) = row.map(|r| (r.get("spent_micro_usd"), r.get("model_calls"))).unwrap_or((0, 0));
    Ok(BudgetStatus { month, spent_micro_usd: spent, reserved_micro_usd: open_reservations(tx, project_id, month).await?, model_calls: calls })
}

/// Reserves `amount` against the month's cap, or refuses. One short transaction: the budget row
/// is locked, so two workers can never both see room for the last cent.
#[allow(clippy::too_many_arguments)]
pub async fn reserve(
    db: &Db,
    tenant_id: Uuid,
    project_id: Uuid,
    run_id: Uuid,
    month: NaiveDate,
    cap_micro_usd: i64,
    amount_micro_usd: i64,
    ttl_secs: f64,
) -> Result<Reserve> {
    let amount = amount_micro_usd.max(1);
    let mut tx = db.tenant_tx(tenant_id).await?;
    sqlx::query("INSERT INTO triage_budget (tenant_id, project_id, month) VALUES ($1, $2, $3) ON CONFLICT (project_id, month) DO NOTHING")
        .bind(tenant_id)
        .bind(project_id)
        .bind(month)
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query("SELECT spent_micro_usd, model_calls FROM triage_budget WHERE project_id = $1 AND month = $2 FOR UPDATE")
        .bind(project_id)
        .bind(month)
        .fetch_one(&mut *tx)
        .await?;
    let (spent, calls): (i64, i64) = (row.get("spent_micro_usd"), row.get("model_calls"));
    // A reservation whose worker died stops counting at its expiry and is removed here.
    sqlx::query("DELETE FROM triage_reservations WHERE project_id = $1 AND expires_at <= now()").bind(project_id).execute(&mut *tx).await?;
    let reserved = open_reservations(&mut tx, project_id, month).await?;
    if spent.saturating_add(reserved).saturating_add(amount) > cap_micro_usd {
        tx.commit().await?;
        return Ok(Reserve::Refused(BudgetStatus { month, spent_micro_usd: spent, reserved_micro_usd: reserved, model_calls: calls }));
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO triage_reservations (id, tenant_id, project_id, month, run_id, amount_micro_usd, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(secs => $7))",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(month)
    .bind(run_id)
    .bind(amount)
    .bind(ttl_secs)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Reserve::Granted(Reservation { id, project_id, month, amount_micro_usd: amount }))
}

/// What one model call used, as reported by the provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_creation_tokens: i64,
    pub cache_read_tokens: i64,
}

/// Replaces a reservation by the actual cost of its call: the spend lands in the month the
/// reservation was taken in, and the run's counters grow in the same transaction, so a run that
/// dies later still shows what it cost.
pub async fn settle(db: &Db, tenant_id: Uuid, reservation: &Reservation, run_id: Uuid, actual_micro_usd: i64, usage: &CallUsage) -> Result<()> {
    let actual = actual_micro_usd.max(0);
    let mut tx = db.tenant_tx(tenant_id).await?;
    sqlx::query("DELETE FROM triage_reservations WHERE id = $1").bind(reservation.id).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO triage_budget (tenant_id, project_id, month, spent_micro_usd, model_calls) VALUES ($1, $2, $3, $4, 1)
         ON CONFLICT (project_id, month) DO UPDATE SET spent_micro_usd = triage_budget.spent_micro_usd + EXCLUDED.spent_micro_usd,
                                                       model_calls = triage_budget.model_calls + 1",
    )
    .bind(tenant_id)
    .bind(reservation.project_id)
    .bind(reservation.month)
    .bind(actual)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE triage_runs SET rounds = rounds + 1, cost_micro_usd = cost_micro_usd + $2, input_tokens = input_tokens + $3,
                output_tokens = output_tokens + $4, cache_creation_tokens = cache_creation_tokens + $5, cache_read_tokens = cache_read_tokens + $6
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(actual)
    .bind(usage.input_tokens)
    .bind(usage.output_tokens)
    .bind(usage.cache_creation_tokens)
    .bind(usage.cache_read_tokens)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Gives a reservation back unspent (the call was rejected before it could be billed).
pub async fn release(db: &Db, tenant_id: Uuid, reservation: &Reservation) -> Result<()> {
    let mut tx = db.tenant_tx(tenant_id).await?;
    sqlx::query("DELETE FROM triage_reservations WHERE id = $1").bind(reservation.id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------------------------

const RUN_SUMMARY: &str = r#"
  jsonb_build_object(
    'run_id', r.id, 'trigger', r.trigger, 'requested_by', r.requested_by, 'state', r.state, 'outcome', r.outcome, 'reason', r.reason,
    'provider', r.provider, 'model', r.model, 'prompt_version', r.prompt_version, 'rounds', r.rounds, 'tool_calls', r.tool_calls,
    'tokens', jsonb_build_object('input', r.input_tokens, 'output', r.output_tokens,
                                 'cache_creation', r.cache_creation_tokens, 'cache_read', r.cache_read_tokens),
    'cost_micro_usd', r.cost_micro_usd, 'created_at', r.created_at, 'started_at', r.started_at, 'finished_at', r.finished_at,
    'duration_ms', r.duration_ms, 'has_result', r.result IS NOT NULL,
    'run_kind', CASE WHEN r.trigger = 'manual' THEN 'manual' ELSE 'automatic' END)"#;

/// The fingerprint group of an issue (docs/adr/0041 §5): a grouping-v2 issue split from a v1 issue
/// belongs to that issue's group, so the two share one automatic run.
const GROUP_OF: &str = "(SELECT COALESCE(predecessor_id, id) FROM issues WHERE project_id = $1 AND id = $2)";

/// The automatic run of the issue's fingerprint group, if one was ever started.
pub async fn automatic_run_of_group(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<Value>> {
    let sql = format!(
        "SELECT jsonb_build_object('run_id', r.id, 'issue_id', r.issue_id, 'at', r.created_at, 'trigger', r.trigger)
         FROM triage_runs r WHERE r.project_id = $1 AND r.automatic_group = {GROUP_OF}"
    );
    Ok(sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).fetch_optional(&mut **tx).await?.map(|r| r.get(0)))
}

/// An automatic run (new issue, regression): at most one per fingerprint group, ever — the unique
/// index `triage_runs_automatic_once` decides, so two worker slots for an issue and its
/// successor cannot both start one. Returns `GroupHadRun` when the group already had its run.
pub async fn request_automatic_run(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    trigger: &str,
    requested_by: &str,
    run_at: Option<DateTime<Utc>>,
) -> Result<Requested> {
    let id = Uuid::now_v7();
    let sql = format!(
        "INSERT INTO triage_runs (id, tenant_id, project_id, issue_id, trigger, requested_by, automatic_group)
         VALUES ($3, $4, $1, $2, $5, $6, {GROUP_OF})
         ON CONFLICT DO NOTHING"
    );
    let inserted = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(issue_id)
        .bind(id)
        .bind(tenant_id)
        .bind(trigger)
        .bind(requested_by)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if inserted == 0 {
        if let Some(run) = automatic_run_of_group(tx, project_id, issue_id).await? {
            let run_id = run["run_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()).unwrap_or(id);
            return Ok(Requested::GroupHadRun(run_id));
        }
        // A manual run is live for this issue: the automatic one is not added next to it.
        let active =
            sqlx::query("SELECT id FROM triage_runs WHERE issue_id = $1 AND state IN ('queued', 'running')").bind(issue_id).fetch_optional(&mut **tx).await?;
        return Ok(Requested::AlreadyActive(active.map_or(id, |r| r.get("id"))));
    }
    jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_TRIAGE_ISSUE, serde_json::json!({ "run_id": id }), run_at).await?;
    Ok(Requested::Queued(id))
}

/// Newest runs of an issue (summaries, no result documents).
pub async fn list_runs(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, limit: i64) -> Result<Vec<Value>> {
    let sql = format!("SELECT {RUN_SUMMARY} FROM triage_runs r WHERE r.project_id = $1 AND r.issue_id = $2 ORDER BY r.created_at DESC, r.id DESC LIMIT $3");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).bind(limit.clamp(1, MAX_LISTED_RUNS + 1)).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// The newest run that produced a result document: `(summary, result)`.
pub async fn latest_result(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<(Value, Value)>> {
    let sql = format!(
        "SELECT {RUN_SUMMARY}, r.result FROM triage_runs r
         WHERE r.project_id = $1 AND r.issue_id = $2 AND r.result IS NOT NULL ORDER BY r.created_at DESC, r.id DESC LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).fetch_optional(&mut **tx).await?;
    Ok(row.map(|r| (r.get(0), r.get(1))))
}

pub async fn get_run(tx: &mut Tx, project_id: Uuid, run_id: Uuid) -> Result<Option<Value>> {
    let sql = format!("SELECT {RUN_SUMMARY} || jsonb_build_object('issue_id', r.issue_id) FROM triage_runs r WHERE r.project_id = $1 AND r.id = $2");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(run_id).fetch_optional(&mut **tx).await?;
    Ok(row.map(|r| r.get(0)))
}

// ---------------------------------------------------------------------------------------------
// Retention and deletion
// ---------------------------------------------------------------------------------------------

/// Result documents quote evidence, so they live no longer than the errors they are about.
/// The cost row itself stays until `delete_runs_before`.
pub async fn clear_results_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    Ok(sqlx::query("UPDATE triage_runs SET result = NULL WHERE result IS NOT NULL AND created_at < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected())
}

pub async fn delete_runs_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    let n = sqlx::query("DELETE FROM triage_runs WHERE created_at < $1 AND state = 'finished'").bind(cutoff).execute(&mut **tx).await?.rows_affected();
    sqlx::query("DELETE FROM triage_budget WHERE month < ($1::timestamptz AT TIME ZONE 'UTC')::date - interval '1 month'")
        .bind(cutoff)
        .execute(&mut **tx)
        .await?;
    Ok(n)
}

/// A deleted subject's data may be quoted in the results of the issues it touched: those
/// documents are removed (the runs stay as cost records).
pub async fn clear_results_for_issues(tx: &mut Tx, project_id: Uuid, issue_ids: &[Uuid]) -> Result<u64> {
    if issue_ids.is_empty() {
        return Ok(0);
    }
    let n = sqlx::query(
        "UPDATE triage_runs SET result = NULL, reason = COALESCE(reason, 'result removed by a subject deletion request')
         WHERE project_id = $1 AND issue_id = ANY($2) AND result IS NOT NULL",
    )
    .bind(project_id)
    .bind(issue_ids)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_period_is_the_utc_calendar_month() {
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        assert_eq!(month_of(at("2026-11-13T10:00:00Z")).to_string(), "2026-11-01");
        assert_eq!(month_of(at("2026-11-30T23:59:59.999Z")).to_string(), "2026-11-01");
        assert_eq!(month_of(at("2026-12-01T00:00:00Z")).to_string(), "2026-12-01");
        // A local-time month boundary does not move the period.
        assert_eq!(month_of(at("2026-12-01T01:30:00+03:00")).to_string(), "2026-11-01");
    }
}

//! Dead letters of one project (docs/adr/0019 §5): what failed, why, and a safe re-run.
//!
//! `GET  /api/v1/projects/{p}/jobs/dead[?kind=&limit=]` — dead-lettered jobs, newest first.
//! `POST /api/v1/projects/{p}/jobs/{id}/rerun` — queue one again with a fresh attempt budget.
//! `GET  /api/v1/projects/{p}/jobs/metrics[?minutes=]` — wait, run time and outcomes of this
//! project's jobs per lane and kind (docs/adr/0027).
//! `GET  /api/v1/projects/{p}/alarms[?minutes=]` — the checks of `argus alarms` that are about this
//! project alone: its lanes' lag, failures, lost leases, dead letters and symbolication (G15).
//!
//! Admin keys or sessions only. The operator's view across projects is `argus jobs` (CLI) and
//! `/metrics` (internal network only): how busy the installation is, or any other tenant, is
//! never part of a project's answer.
//! A re-run is idempotent: only a job that is still dead changes (a second request answers 409
//! `not_dead`), and a job's effects are applied at most once whatever runs it (ledger, lease CAS).

use argus_storage_postgres::job_metrics::MetricsScope;
use argus_storage_postgres::jobs::Rerun;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::Envelope;

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/jobs/dead", get(list_dead))
        .route("/projects/{project}/jobs/metrics", get(metrics))
        .route("/projects/{project}/alarms", get(alarms))
        .route("/projects/{project}/jobs/{id}/rerun", post(rerun))
}

#[derive(Deserialize, Default)]
struct MetricsParams {
    minutes: Option<i64>,
}

/// Longest window of `jobs/metrics`: the metrics are kept as long as the timeline (14 days).
const MAX_METRICS_MINUTES: i64 = 14 * 24 * 60;

async fn metrics(State(state): State<SharedState>, Path(project): Path<String>, Query(p): Query<MetricsParams>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let minutes = p.minutes.unwrap_or(60).clamp(1, MAX_METRICS_MINUTES);
    let scope = MetricsScope::Project { tenant_id: access.project.tenant_id, project_id: access.project.id };
    let report = state.db.job_metrics(scope, minutes * 60).await?;
    let mut env = Envelope::new(json!({ "from": report.from, "to": report.to, "lanes": report.lanes(), "kinds": report.kinds }));
    env.coverage = json!({
        "minutes": minutes,
        "scope": "jobs of this project (tenant-wide jobs and the installation: the operator's `argus jobs metrics`)",
        "bucket": "minute",
        "flush_interval_secs": 10,
        "percentiles": "histogram bucket upper bounds (at most), capped at the largest value seen",
    });
    env.warnings.push(
        "wait = from when a job was due to when a worker claimed it; run = claimed to finished. Counts written every 10 s by each worker: the newest seconds may be missing, and a worker killed hard loses its last 10 s of counts (never a job)."
            .into(),
    );
    Ok(env.into_json())
}

#[derive(Deserialize, Default)]
struct AlarmParams {
    minutes: Option<i64>,
}

/// The project's share of `argus alarms` (ADR 0027 §3): the same rules (`ops::evaluate`) over this
/// project's jobs, job metrics and errors. The disk, the backup, the worker container and every
/// other project stay with the operator (`argus alarms`, the host's alarm check): how busy or how
/// full the installation is is not part of a project's answer.
async fn alarms(State(state): State<SharedState>, Path(project): Path<String>, Query(p): Query<AlarmParams>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    use argus_storage_postgres::ops::{AlarmThresholds, Level, evaluate};
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let minutes = p.minutes.unwrap_or(15).clamp(1, 24 * 60);
    let thresholds = AlarmThresholds { window_secs: minutes * 60, ..Default::default() };
    let inputs = state.db.project_alarm_inputs(access.project.tenant_id, access.project.id, thresholds.window_secs).await?;
    // `disk` is the installation's; evaluate() always reports it, so it is left out here.
    let alarms: Vec<_> = evaluate(&inputs, None, &thresholds).into_iter().filter(|a| a.check != "disk").collect();
    let worst = alarms.iter().map(|a| a.level).max().unwrap_or(Level::Ok);
    let mut env = Envelope::new(json!({ "at": inputs.at, "status": worst, "window_minutes": minutes, "alarms": alarms }));
    env.coverage = json!({
        "minutes": minutes,
        "scope": "this project's jobs, job metrics and errors",
        "not_included": ["disk", "backup", "worker container", "other projects and tenants"],
        "operator": "`argus alarms` and the host's alarm check (deploy/install.sh) evaluate the installation",
    });
    env.warnings.push(
        "These are the checks of `argus alarms` that concern this project only. The disk, the backups and the worker process are checked by the server's operator on the host; a quiet page here does not mean the installation is healthy."
            .into(),
    );
    Ok(env.into_json())
}

#[derive(Deserialize, Default)]
struct DeadParams {
    kind: Option<String>,
    limit: Option<i64>,
}

async fn list_dead(State(state): State<SharedState>, Path(project): Path<String>, Query(p): Query<DeadParams>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let limit = p.limit.unwrap_or(50).clamp(1, 500);
    let jobs = state.db.dead_jobs(Some(access.project.tenant_id), Some(access.project.id), p.kind.as_deref(), limit).await?;
    let mut env = Envelope::new(json!({ "jobs": jobs }));
    env.coverage =
        json!({ "limit": limit, "retention_days": 30, "scope": "jobs of this project (tenant-wide jobs such as monitor evaluation: `argus jobs dead`)" });
    env.warnings.push(
        "A job is dead after its last attempt failed; `last_error` is that attempt's reason. Re-running is safe: effects are applied at most once. Alert deliveries that ran out of attempts are on the rule's deliveries, not here."
            .into(),
    );
    Ok(env.into_json())
}

async fn rerun(State(state): State<SharedState>, Path((project, id)): Path<(String, i64)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    match state.db.rerun_dead_job(id, Some(access.project.tenant_id), Some(access.project.id)).await? {
        Rerun::Queued => {
            state.db.audit(access.project.tenant_id, Some(access.project.id), &access.actor, "job.rerun", Some(&id.to_string()), json!({})).await?;
            Ok(Envelope::new(json!({ "id": id, "result": Rerun::Queued })).into_json())
        }
        Rerun::NotDead => Err(ApiError::new(StatusCode::CONFLICT, "not_dead", "the job is not dead (already queued or running again)")),
        Rerun::Missing => Err(ApiError::not_found("job")),
    }
}

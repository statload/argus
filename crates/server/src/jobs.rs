//! Dead letters of one project (docs/adr/0019 §5): what failed, why, and a safe re-run.
//!
//! `GET  /api/v1/projects/{p}/jobs/dead[?kind=&limit=]` — dead-lettered jobs, newest first.
//! `POST /api/v1/projects/{p}/jobs/{id}/rerun` — queue one again with a fresh attempt budget.
//!
//! Admin keys or sessions only. The operator's view across projects is `argus jobs` (CLI).
//! A re-run is idempotent: only a job that is still dead changes (a second request answers 409
//! `not_dead`), and a job's effects are applied at most once whatever runs it (ledger, lease CAS).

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
    Router::new().route("/projects/{project}/jobs/dead", get(list_dead)).route("/projects/{project}/jobs/{id}/rerun", post(rerun))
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

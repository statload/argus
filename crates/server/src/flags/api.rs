//! `GET /api/v1/projects/{project}/issues/{issue}/flags` — MCP `get_issue_flags` and the triage
//! agent's tool of the same name are this function behind a GET and a `ReadCtx`.

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::SharedState;
use crate::auth;
use crate::error::ApiResult;
use crate::query::{Envelope, ReadCtx, UNTRUSTED_NOTICE, load_issue};

pub fn router() -> Router<SharedState> {
    Router::new().route("/projects/{project}/issues/{issue}/flags", get(issue_flags))
}

#[derive(Deserialize, Default)]
pub(crate) struct FlagParams {
    /// Window on the occurrence time. Default: the last 14 days.
    pub(crate) from: Option<DateTime<Utc>>,
    pub(crate) to: Option<DateTime<Utc>>,
    /// Only occurrences (and exposure) of this release.
    pub(crate) release: Option<String>,
}

async fn issue_flags(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    Query(p): Query<FlagParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(issue_flags_envelope(&ReadCtx::new(&state.db, &access.project), &issue, &p).await?.into_json())
}

pub(crate) async fn issue_flags_envelope(ctx: &ReadCtx<'_>, issue: &str, p: &FlagParams) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let release = p.release.as_deref().filter(|r| !r.is_empty());
    let analysis = super::analyze(&mut tx, ctx.project.id, issue_id, release, (p.from, p.to)).await?;
    let mut env = Envelope::new(analysis.data);
    env.evidence_refs.push(format!("issue:{issue_id}"));
    env.coverage = analysis.coverage;
    env.warnings = analysis.warnings;
    // Flag keys and variants are text an application sent.
    if env.data["flags"].as_array().is_some_and(|f| !f.is_empty()) {
        env.warnings.push(UNTRUSTED_NOTICE.into());
    }
    env.truncated = env.coverage["occurrences_aggregated"].as_i64().is_some_and(|n| n < env.data["affected"]["occurrences"].as_i64().unwrap_or(0));
    Ok(env)
}

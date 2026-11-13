//! HTTP side of the recipe: for an issue (its richest recent failing session, or one that is
//! named) and for a session. MCP `get_repro_recipe` and `argus repro` are GETs on these.

use argus_storage_postgres::Tx;
use argus_storage_postgres::auth::Project;
use argus_storage_postgres::coverage as store;
use argus_storage_postgres::query as q;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

use super::build::{self, Inputs};
use super::{REPRO_SCHEMA_VERSION, distill, markdown};
use crate::SharedState;
use crate::auth;
use crate::coverage::load::{self, Assessment, Request, TAIL_EVENTS};
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, TIMELINE_RETENTION_DAYS, load_issue};

/// Failing sessions of an issue that are compared.
const MAX_SESSIONS: i64 = 3;

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/issues/{issue}/repro", get(issue_repro))
        .route("/projects/{project}/sessions/{session_id}/repro", get(session_repro))
}

#[derive(Deserialize, Default)]
struct ReproParams {
    /// Issue recipe only: distil from this failing session instead of the one Argus picks.
    session: Option<String>,
    format: Option<String>,
}

fn respond(env: Envelope, format: Option<&str>) -> ApiResult<Response> {
    match format {
        None | Some("json") => Ok(env.into_json().into_response()),
        Some("markdown") => Ok(([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], markdown::render(&env.data)).into_response()),
        Some(_) => Err(ApiError::bad_request("invalid_format", "format must be json or markdown")),
    }
}

async fn issue_repro(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    Query(p): Query<ReproParams>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    if !matches!(p.format.as_deref(), None | Some("json" | "markdown")) {
        return Err(ApiError::bad_request("invalid_format", "format must be json or markdown"));
    }
    let env = issue_envelope(&ReadCtx::of(&state, &access).await, &issue, p.session.as_deref()).await?;
    respond(env, p.format.as_deref())
}

async fn session_repro(
    State(state): State<SharedState>,
    Path((project, session_id)): Path<(String, String)>,
    Query(p): Query<ReproParams>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    if !matches!(p.format.as_deref(), None | Some("json" | "markdown")) {
        return Err(ApiError::bad_request("invalid_format", "format must be json or markdown"));
    }
    let env = session_envelope(&ReadCtx::of(&state, &access).await, &session_id).await?;
    respond(env, p.format.as_deref())
}

fn envelope(doc: Value) -> Envelope {
    let mut env = Envelope::new(Value::Null);
    env.evidence_refs = doc["evidence_refs"].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(str::to_string)).collect();
    env.warnings = doc["warnings"].as_array().into_iter().flatten().filter_map(|w| w.as_str().map(str::to_string)).collect();
    env.coverage = json!({ "repro_schema_version": REPRO_SCHEMA_VERSION, "status": doc["status"], "confidence": doc["confidence"]["level"],
                           "steps": doc["steps"].as_array().map_or(0, Vec::len), "sessions_compared": doc["variation"]["sessions_compared"],
                           "coverage_score": doc["confidence"]["coverage"]["score"]["level"] });
    env.data = doc;
    env
}

fn event_coverage_path(slug: &str, event: &Value) -> String {
    format!("/api/v1/projects/{slug}/events/{}/coverage", event.as_str().unwrap_or_default())
}

/// The document for one failing event in one session.
fn document(
    project: &Project,
    a: &Assessment,
    issue: Option<(&str, Value)>,
    selected_by: &str,
    others: &[(String, BTreeSet<String>)],
    dependency_calls: &[Value],
    unusable: Option<String>,
) -> Value {
    let session = a.session_id.map(|s| s.to_string());
    let coverage_ref = a.primary.as_ref().map(|p| event_coverage_path(&project.slug, &p["event_id"])).unwrap_or_default();
    let identified = a.coverage.dimension(crate::coverage::model::IDENTITY).and_then(|d| d.evidence["identified"].as_bool());
    build::build(&Inputs {
        project_id: &project.id.to_string(),
        project_slug: &project.slug,
        issue,
        selected_by,
        session_id: session.as_deref(),
        failure: a.primary.as_ref(),
        tail: &a.tail,
        links: &a.requests,
        coverage: a.primary.as_ref().map(|_| (&a.coverage, coverage_ref)),
        artifact: a.artifact.as_ref(),
        identified,
        others,
        dependency_calls,
        unusable,
        generated_at: Utc::now(),
    })
}

/// The dependency calls the worker stored for the failing event (docs/adr/0016): a statement
/// timeout or a cache failure behind the error is part of what has to be reproduced.
async fn dependency_calls(tx: &mut Tx, project: &Project, a: &Assessment) -> ApiResult<Vec<Value>> {
    let Some(event) = a.primary.as_ref().and_then(|p| p["event_id"].as_str()).and_then(|s| Uuid::parse_str(s).ok()) else { return Ok(Vec::new()) };
    let stored = argus_storage_postgres::dependencies::event_calls(tx, project.id, event).await?;
    Ok(stored.and_then(|s| s["calls"].as_array().cloned()).unwrap_or_default())
}

fn request(scope: Value, focus: Vec<Value>, session: Option<Uuid>) -> Request {
    let expects_error = !focus.is_empty();
    Request { scope, focus, session, expects_error, commit_data: None, deletions_since: None }
}

/// The recipe of an issue. `session`: distil from that failing session; otherwise from the one
/// of the newest failing sessions whose timeline yields the most steps.
pub(crate) async fn issue_recipe(tx: &mut Tx, project: &Project, issue_data: &Value, issue_id: Uuid, session: Option<Uuid>) -> ApiResult<Value> {
    let since = Utc::now() - Duration::days(TIMELINE_RETENTION_DAYS);
    let issue = issue_id.to_string();
    let issue_ref = || Some((issue.as_str(), issue_data["short_id"].clone()));
    let candidates = store::issue_sessions(tx, project.id, issue_id, since, session, MAX_SESSIONS).await?;
    if session.is_some() && candidates.is_empty() {
        // The session exists for this issue or it does not: nothing about other sessions leaks.
        return Err(ApiError::not_found("session"));
    }
    if candidates.is_empty() {
        // No occurrence with a session inside the timeline retention: describe the failure, say why.
        let sample = q::issue_samples(tx, project.id, issue_id, 1).await?;
        let ids: Vec<Uuid> = sample.iter().filter_map(|s| s["event_id"].as_str().and_then(|s| Uuid::parse_str(s).ok())).collect();
        let focus = store::error_facts(tx, project.id, &ids).await?;
        let reason = match focus.first() {
            None => "No sample event of this issue is retained any more.",
            Some(f) if f["session_id"].is_null() && f["platform"] == "node" => {
                "The failing events were reported by a server runtime outside any session: there is no user path to distil. The causal graph of the issue shows which request or job the failing work served."
            }
            Some(f) if f["session_id"].is_null() => "The failing events carry no session id: what happened in the app before them was not recorded.",
            Some(_) => "No occurrence of this issue with a session is inside the timeline retention any more: the events before the failure are gone.",
        };
        let scope = json!({ "kind": "event", "event_id": ids.first() });
        let a = load::assess(tx, project, request(scope, focus, None)).await?;
        let calls = dependency_calls(tx, project, &a).await?;
        return Ok(document(project, &a, issue_ref(), "no_failing_session_available", &[], &calls, Some(reason.to_string())));
    }

    // What each candidate session did before its failure, as step keys.
    let mut keyed: Vec<(Uuid, Uuid, BTreeSet<String>)> = Vec::new();
    for c in &candidates {
        let (tail, _) = store::session_tail(tx, project.id, c.session_id, since, Some(c.occurred_at + Duration::seconds(5)), TAIL_EVENTS).await?;
        keyed.push((c.session_id, c.event_id, distill::keys(&tail, &c.event_id.to_string())));
    }
    // The richest timeline tells the most; the newest wins a tie (candidates are newest first).
    let best = keyed.iter().enumerate().max_by_key(|(n, k)| (k.2.len(), std::cmp::Reverse(*n))).map(|(n, _)| n).unwrap_or(0);
    let (session_id, event_id, _) = keyed.remove(best);
    let others: Vec<(String, BTreeSet<String>)> = keyed.into_iter().map(|(s, _, keys)| (s.to_string(), keys)).collect();

    let focus = store::error_facts(tx, project.id, &[event_id]).await?;
    let scope = json!({ "kind": "session", "session_id": session_id, "failure_event": event_id });
    let a = load::assess(tx, project, request(scope, focus, Some(session_id))).await?;
    let selected_by = if session.is_some() { "requested_session" } else { "richest_of_newest_failing_sessions" };
    let calls = dependency_calls(tx, project, &a).await?;
    Ok(document(project, &a, issue_ref(), selected_by, &others, &calls, None))
}

pub(crate) fn issue_path(project_slug: &str, issue_id: Uuid) -> String {
    format!("/api/v1/projects/{project_slug}/issues/{issue_id}/repro")
}

pub(crate) async fn issue_envelope(ctx: &ReadCtx<'_>, issue: &str, session: Option<&str>) -> ApiResult<Envelope> {
    let session = match session.filter(|s| !s.is_empty()) {
        Some(s) => Some(Uuid::parse_str(s).map_err(|_| ApiError::not_found("session"))?),
        None => None,
    };
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (issue_data, issue_id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let mut env = envelope(issue_recipe(&mut tx, ctx.project, &issue_data, issue_id, session).await?);
    env.warnings.extend(ctx.flush_warning.clone());
    Ok(env)
}

/// The recipe of a session: the path to its newest error or crash.
pub(crate) async fn session_envelope(ctx: &ReadCtx<'_>, session_id: &str) -> ApiResult<Envelope> {
    let id = Uuid::parse_str(session_id).map_err(|_| ApiError::not_found("session"))?;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let failure = store::session_last_error(&mut tx, ctx.project.id, id).await?;
    let focus = match failure {
        Some(event) => store::error_facts(&mut tx, ctx.project.id, &[event]).await?,
        None => Vec::new(),
    };
    let unusable = focus.is_empty().then(|| "No error or crash is stored for this session: there is no failure to lead up to.".to_string());
    let scope = json!({ "kind": "session", "session_id": id, "failure_event": failure });
    let a = load::assess(&mut tx, ctx.project, request(scope, focus, Some(id))).await?;
    if a.primary.is_none() && a.tail.is_empty() && q::get_session(&mut tx, ctx.project.id, id).await?.is_none() {
        return Err(ApiError::not_found("session"));
    }
    let calls = dependency_calls(&mut tx, ctx.project, &a).await?;
    let mut env = envelope(document(ctx.project, &a, None, "session", &[], &calls, unusable));
    env.warnings.extend(ctx.flush_warning.clone());
    Ok(env)
}

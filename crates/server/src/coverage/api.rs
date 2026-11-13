//! The three coverage endpoints, and the entry point the bundle, the handoff and the recipe use
//! for an issue. MCP `get_coverage` is a GET on one of the three.

use argus_storage_postgres::Tx;
use argus_storage_postgres::auth::Project;
use argus_storage_postgres::coverage as store;
use argus_storage_postgres::query as q;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use super::load::{self, Assessment, Request};
use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, UNTRUSTED_NOTICE, load_issue};

/// Sample events an issue's assessment looks at: the ones the investigation bundle shows.
pub(crate) const ISSUE_SAMPLES: i64 = 3;

const NOT_A_PROBABILITY: &str = "The score is an ordinal derived by fixed rules from the listed gaps (`data.rules`), not a probability. \
`high` means no known gap limits conclusions; it does not mean the picture is complete — loss nobody reported cannot be seen.";

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/issues/{issue}/coverage", get(issue_coverage))
        .route("/projects/{project}/events/{event_id}/coverage", get(event_coverage))
        .route("/projects/{project}/sessions/{session_id}/coverage", get(session_coverage))
}

async fn issue_coverage(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(issue_envelope(&ReadCtx::of(&state, &access).await, &issue).await?.into_json())
}

async fn event_coverage(State(state): State<SharedState>, Path((project, event_id)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(event_envelope(&ReadCtx::of(&state, &access).await, &event_id).await?.into_json())
}

async fn session_coverage(State(state): State<SharedState>, Path((project, session_id)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(session_envelope(&ReadCtx::of(&state, &access).await, &session_id).await?.into_json())
}

/// `(present, range complete)` from a suspect-commit answer; `None` when the issue names no
/// release, so commit data does not apply.
pub(crate) fn commit_data_of(suspects: &Value) -> Option<(bool, bool)> {
    match suspects["status"].as_str() {
        Some("no_release") | None => None,
        Some("no_commit_data") => Some((false, false)),
        Some(_) => Some((true, suspects["range"]["complete"] == true)),
    }
}

pub(crate) fn issue_path(project_slug: &str, issue_id: Uuid) -> String {
    format!("/api/v1/projects/{project_slug}/issues/{issue_id}/coverage")
}

/// The assessment of an issue from the sample events the bundle shows. `suspects`: the `data`
/// of the suspect-commit answer when the caller has it; read here otherwise.
pub(crate) async fn issue_assessment(
    tx: &mut Tx,
    project: &Project,
    issue_data: &Value,
    issue_id: Uuid,
    sample_ids: &[Uuid],
    suspects: Option<&Value>,
) -> ApiResult<Assessment> {
    let rows = store::error_facts(tx, project.id, sample_ids).await?;
    // In the order asked for: the first sample is the primary everywhere.
    let focus: Vec<Value> = sample_ids.iter().filter_map(|id| rows.iter().find(|r| r["event_id"].as_str() == Some(id.to_string().as_str())).cloned()).collect();
    let commit_data = match suspects {
        Some(data) => commit_data_of(data),
        None => commit_data_of(&crate::commits::suspects::analyze(tx, project.id, issue_data, issue_id, None).await?.data),
    };
    let request = Request {
        scope: json!({ "kind": "issue", "issue_id": issue_id, "sample_events": sample_ids,
                       "note": "Assessed on the sample events an investigation shows (at most three, symbolicated ones first); other occurrences can differ." }),
        focus,
        session: None,
        expects_error: true,
        commit_data: Some(commit_data),
        deletions_since: issue_data["first_seen_at"].as_str().and_then(|s| s.parse().ok()),
    };
    load::assess(tx, project, request).await
}

fn compact(dimensions: &[super::model::Dimension]) -> Value {
    let map: serde_json::Map<String, Value> = dimensions
        .iter()
        .map(|d| {
            (d.id.to_string(), json!({ "status": d.status.as_str(), "summary": d.summary, "gaps": d.gaps.iter().map(|g| g.to_json()).collect::<Vec<_>>() }))
        })
        .collect();
    Value::Object(map)
}

fn messages(dimension: &super::model::Dimension) -> Vec<String> {
    dimension.gaps.iter().map(|g| format!("coverage ({}): {}", g.rule.dimension, g.message)).collect()
}

/// The dimensions one event row decides on its own — symbolication and delivery — for the
/// `coverage` of `get_event`, and what delivery has to say as warnings. `data`: `get_event`.
pub(crate) fn event_dimensions(data: &Value) -> (Value, Vec<String>) {
    let facts = [super::model::ErrorFacts::from_row(data, true)];
    let delivery = super::model::delivery(&facts, super::model::TimelineDelivery::default(), argus_domain::limits::MAX_FUTURE_SKEW_HOURS);
    let notes = messages(&delivery);
    (compact(&[super::model::symbolication(&facts), delivery]), notes)
}

/// The dimensions one page of a session timeline decides on its own — delivery of the listed
/// events and identity — for the `coverage` of the timeline answer.
pub(crate) fn timeline_dimensions(session: &Option<Value>, events: &[Value]) -> (Value, Vec<String>) {
    let delivery = super::model::delivery(&[], super::model::TimelineDelivery::of(events), argus_domain::limits::MAX_FUTURE_SKEW_HOURS);
    let identity = super::model::identity(&super::model::IdentityFacts {
        server_focus: false,
        has_session: true,
        identified: session.as_ref().map(|s| s["subject_id"].is_string()),
        deletions: None,
    });
    let notes = messages(&delivery);
    (compact(&[delivery, identity]), notes)
}

fn envelope(a: Assessment, extra_ref: String, flush_warning: Option<String>) -> Envelope {
    let mut env = Envelope::new(a.coverage.to_json());
    env.evidence_refs = a.refs;
    env.evidence_refs.push(extra_ref);
    let statuses: serde_json::Map<String, Value> = a.coverage.dimensions.iter().map(|d| (d.id.to_string(), json!(d.status.as_str()))).collect();
    env.coverage = json!({ "score": a.coverage.level().as_str(), "dimensions": statuses, "events_examined": a.tail.len() });
    env.warnings = a.coverage.warnings();
    env.warnings.extend(flush_warning);
    env.warnings.push(NOT_A_PROBABILITY.into());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    env
}

pub(crate) async fn issue_envelope(ctx: &ReadCtx<'_>, issue: &str) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (issue_data, issue_id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let samples = q::issue_samples(&mut tx, ctx.project.id, issue_id, ISSUE_SAMPLES).await?;
    let ids: Vec<Uuid> = samples.iter().filter_map(|s| s["event_id"].as_str().and_then(|s| Uuid::parse_str(s).ok())).collect();
    let a = issue_assessment(&mut tx, ctx.project, &issue_data, issue_id, &ids, None).await?;
    Ok(envelope(a, format!("issue:{issue_id}"), ctx.flush_warning.clone()))
}

pub(crate) async fn event_envelope(ctx: &ReadCtx<'_>, event_id: &str) -> ApiResult<Envelope> {
    // An unparsable id cannot exist: answer exactly like a missing row.
    let id = Uuid::parse_str(event_id).map_err(|_| ApiError::not_found("event"))?;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let row = q::get_event(&mut tx, ctx.project.id, id).await?.ok_or_else(|| ApiError::not_found("event"))?;
    let request = Request {
        scope: json!({ "kind": "event", "event_id": id }),
        focus: vec![row],
        session: None,
        expects_error: true,
        commit_data: None,
        deletions_since: None,
    };
    let a = load::assess(&mut tx, ctx.project, request).await?;
    Ok(envelope(a, format!("event:{id}"), ctx.flush_warning.clone()))
}

/// The assessment of a session: of its newest error if it has one, of its timeline otherwise.
pub(crate) async fn session_envelope(ctx: &ReadCtx<'_>, session_id: &str) -> ApiResult<Envelope> {
    let id = Uuid::parse_str(session_id).map_err(|_| ApiError::not_found("session"))?;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let failure = store::session_last_error(&mut tx, ctx.project.id, id).await?;
    let focus = match failure {
        Some(event) => store::error_facts(&mut tx, ctx.project.id, &[event]).await?,
        None => Vec::new(),
    };
    let expects_error = !focus.is_empty();
    let request = Request {
        scope: json!({ "kind": "session", "session_id": id, "failure_event": failure,
                       "note": "Assessed up to the newest error or crash of the session; without one, over the newest events of the session." }),
        focus,
        session: Some(id),
        expects_error,
        commit_data: None,
        deletions_since: None,
    };
    let a = load::assess(&mut tx, ctx.project, request).await?;
    if a.primary.is_none() && a.tail.is_empty() && q::get_session(&mut tx, ctx.project.id, id).await?.is_none() {
        return Err(ApiError::not_found("session"));
    }
    Ok(envelope(a, format!("session:{id}"), ctx.flush_warning.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_data_is_read_from_the_suspect_commit_answer() {
        assert_eq!(commit_data_of(&json!({ "status": "no_release" })), None);
        assert_eq!(commit_data_of(&Value::Null), None);
        assert_eq!(commit_data_of(&json!({ "status": "no_commit_data", "range": { "complete": false } })), Some((false, false)));
        assert_eq!(commit_data_of(&json!({ "status": "suspects", "range": { "complete": true } })), Some((true, true)));
        assert_eq!(commit_data_of(&json!({ "status": "no_overlap", "range": { "complete": false } })), Some((true, false)));
        assert_eq!(commit_data_of(&json!({ "status": "unresolved_frames" })), Some((true, false)));
    }

    #[test]
    fn an_event_row_decides_its_symbolication_and_its_delivery() {
        // `get_event` data of a crash that arrived two hours late, unsymbolicated, with an uncertain context.
        let event = json!({
            "event_id": "e1", "kind": "crash", "platform": "ios", "symbolication_status": "missing_artifact",
            "occurred_at": "2026-11-13T08:00:00Z", "received_at": "2026-11-13T10:00:00Z",
            "derived": { "exceptions": [{ "frames": [{ "in_app": true, "status": "missing_artifact" }] }] },
            "raw": { "occurred_at": "2026-11-13T08:00:00Z", "crash_context": { "uncertain": true }, "report": { "format": "kscrash_json" } },
        });
        let (dimensions, notes) = event_dimensions(&event);
        assert_eq!((dimensions["symbolication"]["status"].as_str(), dimensions["delivery"]["status"].as_str()), (Some("missing"), Some("partial")));
        assert_eq!(dimensions["symbolication"]["gaps"][0]["code"], "artifact_missing");
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(notes.iter().all(|n| n.starts_with("coverage (delivery): ")));
        // An event that is not an error has no stack; a prompt one has nothing to say.
        let request = json!({ "event_id": "e2", "kind": "network", "platform": "web", "symbolication_status": "not_applicable",
                              "occurred_at": "2026-11-13T10:00:00Z", "received_at": "2026-11-13T10:00:01Z", "raw": {} });
        let (dimensions, notes) = event_dimensions(&request);
        assert_eq!((dimensions["symbolication"]["status"].as_str(), dimensions["delivery"]["status"].as_str()), (Some("not_applicable"), Some("complete")));
        assert!(notes.is_empty());
    }

    #[test]
    fn a_timeline_page_decides_delivery_and_identity_without_naming_anyone() {
        let events = [
            json!({ "occurred_at": "2026-11-13T08:00:00Z", "received_at": "2026-11-13T10:00:00Z" }),
            json!({ "occurred_at": "2026-11-13T09:59:59Z", "received_at": "2026-11-13T10:00:00Z" }),
        ];
        let (dimensions, notes) = timeline_dimensions(&Some(json!({ "subject_id": "user-42" })), &events);
        assert_eq!((dimensions["delivery"]["status"].as_str(), dimensions["identity"]["status"].as_str()), (Some("partial"), Some("complete")));
        assert!(notes[0].contains("1 of 2 timeline event(s)"));
        assert!(!dimensions.to_string().contains("user-42"));
        let (dimensions, notes) = timeline_dimensions(&Some(json!({ "subject_id": null })), &events[1..]);
        assert_eq!((dimensions["delivery"]["status"].as_str(), dimensions["identity"]["status"].as_str()), (Some("complete"), Some("partial")));
        assert!(notes.is_empty());
        assert_eq!(issue_path("app", Uuid::nil()), "/api/v1/projects/app/issues/00000000-0000-0000-0000-000000000000/coverage");
    }
}

//! HTTP side of commit data.
//!
//! * `POST /v1/releases/{release}/commits`, `GET` of the same — the build pipeline, with an
//!   upload key (like artifact uploads; never the public ingest key).
//! * `GET /api/v1/projects/{project}/releases/{release}/commits` and
//!   `…/issues/{issue}/suspect-commits` — the query API: dashboard, MCP, triage agent.

use argus_storage_postgres::auth::KeyKind;
use argus_storage_postgres::commits::{self as store, CommitSet, NewSet, Recorded};
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, body::Bytes};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::suspects::{self, Analysis};
use super::wire::{self, Upload};
use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, load_issue};

/// How many earlier builds a build is offered as a possible start of its range.
const MAX_PREVIOUS: i64 = 10;
/// Commits listed by `GET …/releases/{release}/commits`.
const MAX_LISTED_COMMITS: usize = 200;

/// Routes outside `/api/v1`, next to the artifact upload API.
pub fn upload_router() -> Router<SharedState> {
    Router::new().route("/v1/releases/{release}/commits", get(upload_status).post(upload).layer(DefaultBodyLimit::max(wire::MAX_UPLOAD_BYTES)))
}

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/releases/{release}/commits", get(release_commits))
        .route("/projects/{project}/issues/{issue}/suspect-commits", get(suspect_commits))
}

async fn upload_key(state: &SharedState, headers: &HeaderMap) -> ApiResult<(Uuid, Uuid, String)> {
    let key = auth::require_key(state, auth::bearer(headers), &[KeyKind::Upload, KeyKind::Admin]).await?;
    let project_id = key.project_id.ok_or_else(|| ApiError::forbidden("key is not bound to a project"))?;
    Ok((key.tenant_id, project_id, format!("key:{}", key.key_id)))
}

fn release_name(release: &str) -> ApiResult<&str> {
    if wire::release_ok(release) {
        Ok(release)
    } else {
        Err(ApiError::bad_request("invalid_release", "release must be 1 to 200 characters without control characters"))
    }
}

fn set_json(set: &CommitSet) -> Value {
    json!({
        "release": set.release, "head_sha": set.head_sha, "base_sha": set.base_sha,
        "range": { "complete": set.range_complete, "reason": set.range_reason },
        "platform": set.platform, "environment": set.environment, "path_prefix": set.path_prefix, "identity": set.identity,
        "commits": set.commit_count,
        "owners": { "source": set.owners_source, "rules": set.owner_rules, "truncated": set.owners_truncated },
        "uploaded_at": set.created_at, "updated_at": set.updated_at,
    })
}

async fn upload(State(state): State<SharedState>, Path(release): Path<String>, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let (tenant_id, project_id, actor) = upload_key(&state, &headers).await?;
    let release = release_name(&release)?;
    let invalid = |e: String| ApiError::bad_request("invalid_commits", e);
    let checked = serde_json::from_slice::<Upload>(&body).map_err(|e| invalid(e.to_string()))?.checked().map_err(invalid)?;
    let new = NewSet {
        release,
        head_sha: &checked.head_sha,
        base_sha: checked.base_sha.as_deref(),
        range_complete: checked.range_complete,
        range_reason: checked.range_reason.as_deref(),
        platform: checked.platform.as_deref(),
        environment: checked.environment.as_deref(),
        path_prefix: &checked.path_prefix,
        identity: &checked.identity,
        owners_source: checked.owners_source.as_deref(),
        owners_truncated: checked.owners_truncated,
        created_by: &actor,
    };
    let mut tx = state.db.tenant_tx(tenant_id).await?;
    let (recorded, added) = store::record(&mut tx, tenant_id, project_id, &new, &checked.commits, &checked.rules).await?;
    let (status, outcome, set) = match recorded {
        Recorded::Created(set) => (StatusCode::CREATED, "recorded", set),
        Recorded::Replaced(set) => (StatusCode::OK, "replaced_incomplete_range", set),
        Recorded::Existing(set) => (StatusCode::OK, "already_recorded", set),
        Recorded::Conflict { head_sha } => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "release_commits_conflict",
                format!(
                    "release {release} is already recorded as built from commit {head_sha}; one release name identifies one commit (give each build its own release name)"
                ),
            ));
        }
    };
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    if outcome != "already_recorded" {
        // Suspect commits and owners are derived from this: who uploaded it is on record.
        let detail = json!({ "outcome": outcome, "head_sha": set.head_sha, "commits": checked.commits.len() });
        state.db.audit(tenant_id, Some(project_id), &actor, "release_commits.upload", Some(release), detail).await?;
    }
    state.metrics.inc(&format!("argus_commit_uploads_total{{result=\"{outcome}\"}}"));
    state.metrics.add("argus_commits_stored_total", added);
    let mut out = set_json(&set);
    out["status"] = json!(outcome);
    out["received"] = json!({ "commits": checked.commits.len(), "new_to_project": added, "owner_rules": checked.rules.len() });
    Ok((status, Json(out)).into_response())
}

#[derive(Deserialize, Default)]
struct StatusParams {
    platform: Option<String>,
    environment: Option<String>,
}

/// What a build asks before it lists commits: is this release recorded already, and which
/// commits did earlier builds come from (so it can send exactly the commits since one of them).
async fn upload_status(
    State(state): State<SharedState>,
    Path(release): Path<String>,
    Query(p): Query<StatusParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let (tenant_id, project_id, _) = upload_key(&state, &headers).await?;
    let release = release_name(&release)?;
    let mut tx = state.db.tenant_tx(tenant_id).await?;
    let recorded = store::get_set(&mut tx, project_id, release).await?;
    let filter = |v: &Option<String>| v.as_deref().filter(|s| !s.is_empty()).map(str::to_string);
    let previous = store::recent_sets(&mut tx, project_id, release, filter(&p.platform).as_deref(), filter(&p.environment).as_deref(), MAX_PREVIOUS).await?;
    Ok(Json(json!({
        "release": release,
        "recorded": recorded.as_ref().map(set_json),
        // Newest upload first. A build takes the first one that is an ancestor of its commit.
        "previous": previous.iter().map(|s| json!({ "release": s.release, "head_sha": s.head_sha, "uploaded_at": s.created_at,
                                                    "platform": s.platform, "environment": s.environment })).collect::<Vec<_>>(),
        "limits": wire::limits(),
    })))
}

#[derive(Deserialize, Default)]
struct ListParams {
    /// `true`: include each commit's changed files and line ranges.
    files: Option<bool>,
}

async fn release_commits(
    State(state): State<SharedState>,
    Path((project, release)): Path<(String, String)>,
    Query(p): Query<ListParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let with_files = p.files.unwrap_or(false);
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let mut env = Envelope::new(Value::Null);
    env.evidence_refs.push(format!("release:{release}"));
    env.coverage = json!({ "commit_data": "uploaded by the release's build; Argus reads no repository", "limits": wire::limits(), "max_listed_commits": MAX_LISTED_COMMITS });
    let Some(set) = store::get_set(&mut tx, access.project.id, &release).await? else {
        // "Nothing was uploaded" is an answer, like a missing artifact set.
        env.data = json!({ "release": release, "recorded": false, "commits": [], "owner_rules": [] });
        env.warnings.push(format!("No commit data was uploaded for release {release}: its build did not run `argus-build commits` (or `withArgus` with upload credentials and a release)."));
        return Ok(env.into_json());
    };
    let shas = store::release_shas(&mut tx, access.project.id, &release).await?;
    let listed: Vec<String> = shas.iter().take(MAX_LISTED_COMMITS).cloned().collect();
    let mut stored = store::commits_by_sha(&mut tx, access.project.id, &listed, with_files).await?;
    let commits: Vec<Value> = listed
        .iter()
        .filter_map(|sha| stored.iter().position(|c| &c.sha == sha).map(|n| stored.swap_remove(n)))
        .map(|c| {
            let author =
                if c.author_name.is_none() && c.author_email.is_none() { Value::Null } else { json!({ "name": c.author_name, "email": c.author_email }) };
            let mut out = json!({ "sha": c.sha, "ref": format!("commit:{}", c.sha), "parents": c.parents, "merge": c.parents.len() > 1, "author": author,
                                  "committed_at": c.committed_at, "subject": c.subject, "body": c.body,
                                  "files_truncated": c.files_truncated, "diff_unavailable": c.diff_unavailable });
            if with_files {
                out["files"] = c.files;
                out["parent_diffs"] = c.parent_diffs.unwrap_or(Value::Null);
            } else {
                out["files_changed"] = c.files[0].clone();
            }
            out
        })
        .collect();
    env.evidence_refs.extend(commits.iter().filter_map(|c| c["ref"].as_str().map(str::to_string)));
    let rules = store::owner_rules(&mut tx, access.project.id, &release).await?;
    env.truncated = shas.len() > commits.len();
    if !set.range_complete {
        env.warnings.push(format!(
            "The build listed an incomplete range ({}): these are the commits it had, not everything since the previous build.",
            set.range_reason.as_deref().unwrap_or("no reason given")
        ));
    }
    if env.truncated {
        env.warnings.push(format!("Only the newest {MAX_LISTED_COMMITS} of {} commits are listed.", shas.len()));
    }
    env.warnings.push(suspects::UNTRUSTED_NOTICE.into());
    let mut data = set_json(&set);
    data["recorded"] = json!(true);
    data["commit_list"] = json!(commits);
    data["owner_rules"] = json!(rules);
    env.data = data;
    Ok(env.into_json())
}

#[derive(Deserialize, Default)]
struct SuspectParams {
    /// Look at this release instead of the one Argus picks from the verdicts.
    release: Option<String>,
}

async fn suspect_commits(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    Query(p): Query<SuspectParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let release = p.release.as_deref().filter(|r| !r.is_empty());
    Ok(suspects_envelope(&ReadCtx::new(&state.db, &access.project), &issue, release).await?.into_json())
}

fn envelope_of(a: Analysis) -> Envelope {
    let mut env = Envelope::new(a.data);
    env.evidence_refs = a.refs;
    env.coverage = a.coverage;
    env.warnings = a.warnings;
    env.truncated = a.truncated;
    env
}

/// The suspect-commit answer of an issue: HTTP, MCP and the triage agent all read this.
pub(crate) async fn suspects_envelope(ctx: &ReadCtx<'_>, issue: &str, release: Option<&str>) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (issue_data, issue_id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    Ok(envelope_of(suspects::analyze(&mut tx, ctx.project.id, &issue_data, issue_id, release).await?))
}

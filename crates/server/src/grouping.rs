//! The project's grouping version (docs/adr/0035): read it with its history, switch it (admin,
//! audited). A switch applies to events grouped from then on; events keep the version they were
//! grouped with, and a newer version's issue that splits off an older one is linked to it.

use argus_domain::fingerprint::{GROUPING_VERSION, SUPPORTED_GROUPING_VERSIONS};
use argus_storage_postgres::grouping as store;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::Envelope;

pub fn router() -> Router<SharedState> {
    Router::new().route("/projects/{project}/settings/grouping", get(get_grouping).put(put_grouping))
}

async fn view(tx: &mut argus_storage_postgres::Tx, project_id: uuid::Uuid) -> ApiResult<Envelope> {
    let version = store::current_version(tx, project_id).await?;
    let history = store::history(tx, project_id).await?;
    let mut env = Envelope::new(json!({
        "version": version,
        "default_version": GROUPING_VERSION,
        "supported_versions": SUPPORTED_GROUPING_VERSIONS,
        "history": history,
        "transition": "Events keep the version they were grouped with. Under v2, an event whose v1 issue exists continues that issue when the issue was about the same failure, otherwise it opens an issue linked to it (`predecessor`) that inherits its state: no second new-issue alert, a recurrence after a fix is a regression.",
    }));
    if version < GROUPING_VERSION {
        env.warnings.push(format!(
            "This project groups with version {version}: errors of the same type thrown at the same place are one issue whatever their message or error code. Version {GROUPING_VERSION} tells them apart (docs/adr/0035)."
        ));
    }
    Ok(env)
}

async fn get_grouping(State(state): State<SharedState>, Path(project): Path<String>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    Ok(view(&mut tx, access.project.id).await?.into_json())
}

/// `{"version": 2, "reason": "…"}`. Switching back is allowed (staging): events grouped in
/// between keep the version they got.
async fn put_grouping(State(state): State<SharedState>, Path(project): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let version = body["version"]
        .as_i64()
        .and_then(|v| i32::try_from(v).ok())
        .filter(|v| SUPPORTED_GROUPING_VERSIONS.contains(v))
        .ok_or_else(|| ApiError::bad_request("invalid_grouping_version", format!("`version` must be one of {SUPPORTED_GROUPING_VERSIONS:?}")))?;
    let reason = body["reason"].as_str().unwrap_or("").trim();
    if reason.chars().count() > 500 {
        return Err(ApiError::bad_request("invalid_reason", "`reason` is at most 500 characters"));
    }
    let tenant = access.project.tenant_id;
    let mut tx = state.db.tenant_tx(tenant).await?;
    let changed = store::set_version(&mut tx, tenant, access.project.id, version, &access.actor, reason).await?;
    let env = view(&mut tx, access.project.id).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    if changed {
        state
            .db
            .audit(tenant, Some(access.project.id), &access.actor, "project.grouping_version.update", None, json!({ "version": version, "reason": reason }))
            .await?;
    }
    Ok(env.into_json())
}

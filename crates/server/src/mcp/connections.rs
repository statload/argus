//! Who connected a remote MCP client to a project, and revoking it (docs/adr/0017).
//!
//! `GET    /api/v1/projects/{project}/mcp/connections`        read access
//! `DELETE /api/v1/projects/{project}/mcp/connections/{id}`   write access (admin key, or a
//!                                                            dashboard member with CSRF)

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{delete, get};
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::SharedState;
use crate::auth::authorize_project;
use crate::error::{ApiError, ApiResult};

pub fn router() -> Router<SharedState> {
    Router::new().route("/projects/{project}/mcp/connections", get(list)).route("/projects/{project}/mcp/connections/{id}", delete(revoke))
}

async fn list(State(state): State<SharedState>, headers: HeaderMap, Path(project): Path<String>) -> ApiResult<Json<Value>> {
    let access = authorize_project(&state, &headers, &project, false).await?;
    let rows = state.db.list_mcp_grants(access.project.tenant_id, access.project.id).await?;
    let data: Vec<Value> = rows
        .iter()
        .map(|g| {
            json!({
                "id": g.id,
                "user": g.user_email,
                "client_id": g.client_id,
                "client_name": g.client_name,
                "redirect_uri": g.redirect_uri,
                "scope": g.scope,
                "created_at": g.created_at,
                "last_used_at": g.last_used_at,
                "revoked_at": g.revoked_at,
                "revoked_by": g.revoked_by,
                "state": if g.revoked_at.is_some() { "revoked" } else { "active" },
            })
        })
        .collect();
    let mut env = crate::query::Envelope::new(json!({ "connections": data }));
    env.warnings.push("client_name is what the client registered itself as: shown, never verified.".into());
    env.warnings.push("Tool calls of a connection are in the audit log as action mcp.tool_call, actor mcp:<id>.".into());
    Ok(Json(env.into_value()))
}

async fn revoke(State(state): State<SharedState>, headers: HeaderMap, Path((project, id)): Path<(String, Uuid)>) -> ApiResult<Json<Value>> {
    let access = authorize_project(&state, &headers, &project, true).await?;
    if !state.db.revoke_mcp_grant(access.project.tenant_id, access.project.id, id, &access.actor).await? {
        return Err(ApiError::not_found("connection"));
    }
    if let Some(remote) = state.mcp.as_ref() {
        remote.forget_cached_tokens();
    }
    state.db.audit(access.project.tenant_id, Some(access.project.id), &access.actor, "mcp.revoke", Some(&id.to_string()), json!({ "grant_id": id })).await?;
    Ok(Json(json!({ "id": id, "state": "revoked" })))
}

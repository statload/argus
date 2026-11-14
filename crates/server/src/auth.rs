//! Credential resolution and authorization.
//!
//! * ingest key  — public, selects project + quota, nothing else.
//! * upload key  — artifact upload for one project, and the few other routes a build pipeline calls
//!   (deploy/routes.tsv class `pipeline`: canary, release monitoring state, resolve-check, fix-attempt
//!   report; [`authorize_pipeline`], docs/adr/0038), so CI holds one secret. Never a read of issues
//!   or events.
//! * read/admin  — query API and MCP (PAT). `admin` may change issue state / request deletions.
//! * fix         — reads like a read key and may report fix attempts (docs/adr/0010): the key a
//!   fix runner holds next to a coding agent, so it can do nothing an admin key can.
//! * dashboard   — HttpOnly session cookie + CSRF header for mutations.
//! * MCP access token — OAuth token of one remote MCP connection: reads one project, and only
//!   through `/mcp` (docs/adr/0018).
//!
//! The tenant always comes from the credential. A project reference in a URL is only ever looked
//! up *inside* that tenant, so another tenant's project is indistinguishable from a missing one.

use argus_storage_postgres::auth::{KeyKind, Project, ResolvedKey, UserSession, resolve_key};
use axum::http::{HeaderMap, header};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::AppState;
use crate::error::{ApiError, ApiResult};

pub const SESSION_COOKIE: &str = "argus_session";
pub const CSRF_HEADER: &str = "x-argus-csrf";
const KEY_CACHE_TTL: Duration = Duration::from_secs(30);

/// Short-lived cache so the hot ingest path does not hit Postgres for every request. Only ingest
/// keys (and unknown tokens) are answered from it: revoking or expiring an ingest key takes
/// effect within `KEY_CACHE_TTL`, every other kind on the next request, in every server process.
type CachedKey = (Option<ResolvedKey>, Instant);

#[derive(Default)]
pub struct KeyCache {
    entries: Mutex<HashMap<Vec<u8>, CachedKey>>,
}

impl KeyCache {
    pub async fn resolve(&self, state: &AppState, token: &str) -> ApiResult<Option<ResolvedKey>> {
        // Cheap shape check keeps garbage out of the cache and the database.
        if !token.starts_with("argus_") || token.len() > 128 {
            return Ok(None);
        }
        let hash = argus_storage_postgres::auth::hash_token(token);
        {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((key, at)) = entries.get(&hash)
                && at.elapsed() < KEY_CACHE_TTL
                && key.as_ref().is_none_or(|k| k.kind == KeyKind::Ingest)
            {
                return Ok(key.clone());
            }
        }
        let resolved = resolve_key(state.db.pool(), token).await?;
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() > 10_000 {
            entries.retain(|_, (_, at)| at.elapsed() < KEY_CACHE_TTL);
        }
        entries.insert(hash, (resolved.clone(), Instant::now()));
        Ok(resolved)
    }
}

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ").map(str::trim).filter(|t| !t.is_empty())
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// Resolves an API key of one of the allowed kinds.
pub async fn require_key(state: &AppState, token: Option<&str>, kinds: &[KeyKind]) -> ApiResult<ResolvedKey> {
    let token = token.ok_or_else(ApiError::unauthorized)?;
    let key = state.keys.resolve(state, token).await?.ok_or_else(ApiError::unauthorized)?;
    if !kinds.contains(&key.kind) {
        return Err(ApiError::forbidden(format!("this endpoint does not accept {} keys", key.kind.as_str())));
    }
    Ok(key)
}

#[derive(Debug, Clone)]
pub struct Access {
    pub project: Project,
    pub actor: String,
    pub can_write: bool,
    /// May register and update fix attempts: writers, and `fix` keys.
    pub can_report_fix: bool,
    /// An upload key on a build pipeline's route ([`authorize_pipeline`]): the answer carries what
    /// the pipeline itself sent or asked for, no issue data beyond ids.
    pub pipeline_key: bool,
}

/// What a request needs from its credential.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Read,
    Write,
    /// Report a fix attempt. Its strongest effect is naming the release that carries a fix,
    /// which resolves the issue; a wrong report is undone by the next occurrence.
    ReportFix,
}

pub enum Principal {
    Key(ResolvedKey),
    User(UserSession),
}

pub async fn principal(state: &AppState, headers: &HeaderMap) -> ApiResult<Principal> {
    if let Some(token) = bearer(headers) {
        if token.starts_with(crate::mcp::ACCESS_TOKEN_PREFIX) {
            // An MCP access token is for the `/mcp` resource only (its RFC 8707 audience): the
            // query API honours it only on the in-process requests the MCP endpoint makes.
            return crate::mcp::internal_principal(state, headers, token).await.map(Principal::Key);
        }
        let key = require_key(state, Some(token), &[KeyKind::Read, KeyKind::Admin, KeyKind::Fix]).await?;
        return Ok(Principal::Key(key));
    }
    if let Some(token) = cookie(headers, SESSION_COOKIE)
        && let Some(session) = state.db.resolve_user_session(token).await?
    {
        return Ok(Principal::User(session));
    }
    Err(ApiError::unauthorized())
}

/// Authorizes access to one project for the query API / dashboard.
pub async fn authorize_project(state: &AppState, headers: &HeaderMap, project_ref: &str, write: bool) -> ApiResult<Access> {
    authorize(state, headers, project_ref, if write { Need::Write } else { Need::Read }).await
}

/// What one of a build pipeline's routes does (deploy/routes.tsv class `pipeline`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pipeline {
    /// Register / read back a canary, read a release's monitoring state, resolve a frame of a build:
    /// on these routes a read key could always do it.
    Proof,
    /// Report a fix attempt's pull request / merge / release: a fix or admin key before.
    ReportFix,
}

/// Authorizes one of a build pipeline's routes: the project's upload key (the one secret CI already
/// holds for symbol upload, docs/adr/0038), or whatever the route accepted before (`Proof`: a read,
/// fix or admin key or a dashboard session; `ReportFix`: a fix or admin key or a dashboard writer).
/// An upload key reaches exactly these routes; every other route refuses it ([`principal`]).
pub async fn authorize_pipeline(state: &AppState, headers: &HeaderMap, project_ref: &str, what: Pipeline) -> ApiResult<Access> {
    let need = match what {
        Pipeline::Proof => Need::Read,
        Pipeline::ReportFix => Need::ReportFix,
    };
    let principal = match bearer(headers) {
        Some(token) if !token.starts_with(crate::mcp::ACCESS_TOKEN_PREFIX) => {
            let key = require_key(state, Some(token), &[KeyKind::Upload, KeyKind::Read, KeyKind::Admin, KeyKind::Fix]).await?;
            if key.kind == KeyKind::Upload {
                // Upload keys are bound to one project (`argus key --kind upload --project …`).
                let bound = key.project_id.ok_or_else(|| ApiError::forbidden("key is not bound to a project"))?;
                let project =
                    state.db.find_project(key.tenant_id, project_ref).await?.filter(|p| p.id == bound).ok_or_else(|| ApiError::not_found("project"))?;
                return Ok(Access {
                    project,
                    actor: format!("key:{}", key.key_id),
                    can_write: false,
                    can_report_fix: what == Pipeline::ReportFix,
                    pipeline_key: true,
                });
            }
            Principal::Key(key)
        }
        _ => principal(state, headers).await?,
    };
    access_for(state, headers, principal, project_ref, need).await
}

/// Authorizes reporting a fix attempt: an admin key, a `fix` key, or a dashboard writer.
pub async fn authorize_fix_report(state: &AppState, headers: &HeaderMap, project_ref: &str) -> ApiResult<Access> {
    authorize(state, headers, project_ref, Need::ReportFix).await
}

async fn authorize(state: &AppState, headers: &HeaderMap, project_ref: &str, need: Need) -> ApiResult<Access> {
    let principal = principal(state, headers).await?;
    access_for(state, headers, principal, project_ref, need).await
}

async fn access_for(state: &AppState, headers: &HeaderMap, principal: Principal, project_ref: &str, need: Need) -> ApiResult<Access> {
    match principal {
        Principal::Key(key) => {
            let project = state.db.find_project(key.tenant_id, project_ref).await?.ok_or_else(|| ApiError::not_found("project"))?;
            if key.project_id.is_some_and(|p| p != project.id) {
                return Err(ApiError::not_found("project"));
            }
            let can_write = key.kind == KeyKind::Admin;
            let can_report_fix = can_write || key.kind == KeyKind::Fix;
            if need == Need::Write && !can_write {
                return Err(ApiError::forbidden(format!("a {} key cannot modify data", key.kind.as_str())));
            }
            if need == Need::ReportFix && !can_report_fix {
                return Err(ApiError::forbidden("reporting a fix attempt needs a fix or admin key"));
            }
            Ok(Access { project, actor: format!("key:{}", key.key_id), can_write, can_report_fix, pipeline_key: false })
        }
        Principal::User(session) => {
            for (tenant_id, role) in &session.memberships {
                if let Some(project) = state.db.find_project(*tenant_id, project_ref).await? {
                    let can_write = role != "viewer";
                    if need != Need::Read {
                        if !can_write {
                            return Err(ApiError::forbidden("viewer role cannot modify data"));
                        }
                        let sent = headers.get(CSRF_HEADER).and_then(|v| v.to_str().ok());
                        if sent != Some(session.csrf_token.as_str()) {
                            return Err(ApiError::forbidden("missing or wrong CSRF token"));
                        }
                    }
                    return Ok(Access { project, actor: format!("user:{}", session.email), can_write, can_report_fix: can_write, pipeline_key: false });
                }
            }
            Err(ApiError::not_found("project"))
        }
    }
}

/// Projects visible to the caller.
pub async fn visible_projects(state: &AppState, headers: &HeaderMap) -> ApiResult<Vec<Project>> {
    match principal(state, headers).await? {
        Principal::Key(key) => {
            let all = state.db.list_projects(key.tenant_id).await?;
            Ok(all.into_iter().filter(|p| key.project_id.is_none_or(|id| id == p.id)).collect())
        }
        Principal::User(session) => {
            let mut out = Vec::new();
            for (tenant_id, _) in &session.memberships {
                out.extend(state.db.list_projects(*tenant_id).await?);
            }
            Ok(out)
        }
    }
}

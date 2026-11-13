//! Remote MCP endpoint (`/mcp`, Streamable HTTP) and the OAuth 2.1 authorization server that
//! issues its tokens (docs/adr/0018).
//!
//! The tools are the ones `argus mcp` serves over stdio (`argus_mcp`), run by the same code; only
//! the backend differs: here every tool's GET is an in-process request to the query router,
//! carrying the caller's own credential, so authorization and tenant scoping are the query
//! API's, unchanged.
//!
//! Who may call `/mcp`, each mapped to exactly one project, read-only:
//! * an OAuth access token (`argus_mt_…`) of a connection a dashboard user approved;
//! * a `read` API key bound to one project (for clients that send a static header).
//!
//! Every request is authenticated on its own (the transport is stateless: no session id to fix
//! or steal), rate- and concurrency-limited per credential, bounded in body size and time, and
//! every tool call is written to the audit log.

pub mod connections;
pub mod oauth;
mod page;

use argus_storage_postgres::auth::{KeyKind, ResolvedKey, hash_token};
use argus_storage_postgres::mcp::McpAccess;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};
use crate::ratelimit::Limiter;
use crate::{AppState, SharedState};

pub const ACCESS_TOKEN_PREFIX: &str = "argus_mt_";
pub const REFRESH_TOKEN_PREFIX: &str = "argus_mr_";
/// The one scope there is: read one project's evidence.
pub const SCOPE: &str = "argus:read";
/// Proves that a request to the query API was made by this process's MCP endpoint.
const INTERNAL_HEADER: &str = "x-argus-mcp-internal";

/// Largest JSON-RPC request body. Tool arguments are a few ids and filters.
const MAX_BODY_BYTES: usize = 64 * 1024;
/// Requests per credential: sustained per second, and burst.
const RATE_PER_SEC: f64 = 2.0;
const RATE_BURST: f64 = 60.0;
/// Requests in flight per credential, and for the whole endpoint.
const PER_CALLER_IN_FLIGHT: usize = 4;
const TOTAL_IN_FLIGHT: usize = 32;
/// One tool's query, and one whole HTTP request.
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const ACCESS_CACHE_TTL: Duration = Duration::from_secs(30);

/// A resolved (or unknown) access token and when it was looked up.
type CachedAccess = (Option<McpAccess>, Instant);

/// Public URLs of this deployment and the endpoint's in-memory state.
pub struct Remote {
    /// Issuer of the authorization server = the public base URL, no trailing slash.
    pub issuer: String,
    /// The protected resource (RFC 8707 / 9728): `{issuer}/mcp`.
    pub resource: String,
    /// `scheme://host:port` of the public URL: the only browser Origin `/mcp` accepts.
    origin: String,
    /// `host` and `host:port` of the public URL: the only Host headers `/mcp` accepts.
    hosts: Vec<String>,
    secret: String,
    access_cache: Mutex<HashMap<Vec<u8>, CachedAccess>>,
    limiter: Limiter,
    in_flight: Mutex<HashMap<Vec<u8>, usize>>,
    total: Arc<tokio::sync::Semaphore>,
    pub(crate) oauth: oauth::Store,
}

/// Checks the public URL the remote endpoint is served under: https, or http on a loopback host
/// (local development and tests), without path, query or credentials.
pub fn parse_public_url(url: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(url.trim()).map_err(|e| format!("not a URL: {e}"))?;
    let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && loopback) {
        return Err("must be https (http only on localhost / 127.0.0.1)".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("must not carry credentials, a query or a fragment".into());
    }
    if parsed.path() != "/" {
        return Err("must be the server's root URL, without a path".into());
    }
    Ok(parsed)
}

impl Remote {
    pub fn new(public_url: &str) -> Result<Remote, String> {
        let url = parse_public_url(public_url)?;
        let host = url.host_str().ok_or("public URL has no host")?.to_string();
        let port = url.port_or_known_default().ok_or("public URL has no port")?;
        let issuer = url.as_str().trim_end_matches('/').to_string();
        Ok(Remote {
            resource: format!("{issuer}/mcp"),
            origin: format!("{}://{host}:{port}", url.scheme()),
            hosts: vec![host.clone(), format!("{host}:{port}")],
            issuer,
            secret: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
            access_cache: Mutex::default(),
            limiter: Limiter::new(RATE_PER_SEC, RATE_BURST),
            in_flight: Mutex::default(),
            total: Arc::new(tokio::sync::Semaphore::new(TOTAL_IN_FLIGHT)),
            oauth: oauth::Store::default(),
        })
    }

    pub fn resource_metadata_url(&self) -> String {
        format!("{}/.well-known/oauth-protected-resource/mcp", self.issuer)
    }

    /// Resolves an access token. Only unknown tokens are answered from the cache (a flood of
    /// made-up tokens costs no query); a live token is looked up on every request, so revoking
    /// a connection, or removing its user from the tenant, takes effect on the next request in
    /// every server process.
    async fn access(&self, state: &AppState, token: &str) -> ApiResult<Option<McpAccess>> {
        if token.len() > 128 {
            return Ok(None);
        }
        let hash = hash_token(token);
        {
            let cache = self.access_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((hit, at)) = cache.get(&hash)
                && at.elapsed() < ACCESS_CACHE_TTL
                && hit.is_none()
            {
                return Ok(hit.clone());
            }
        }
        let found = state.db.resolve_mcp_access(token).await?;
        // A token is only good for this resource and scope.
        let found = found.filter(|a| a.resource == self.resource && a.scope.split(' ').any(|s| s == SCOPE));
        let mut cache = self.access_cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 10_000 {
            cache.retain(|_, (_, at)| at.elapsed() < ACCESS_CACHE_TTL);
        }
        cache.insert(hash, (found.clone(), Instant::now()));
        Ok(found)
    }

    /// Forgets cached access tokens (after a revocation through this process).
    pub(crate) fn forget_cached_tokens(&self) {
        self.access_cache.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// The caller of one `/mcp` request, as the authentication layer established it.
#[derive(Clone, Debug)]
pub struct McpCaller {
    credential: String,
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    /// `mcp:<grant id>` or `key:<key id>`, as the audit log names it.
    pub actor: String,
    pub grant_id: Option<Uuid>,
}

/// The query API's view of an MCP access token: a `read` principal bound to the grant's project,
/// on requests that carry this process's internal header only.
pub(crate) async fn internal_principal(state: &AppState, headers: &HeaderMap, token: &str) -> ApiResult<ResolvedKey> {
    let remote = state.mcp.as_ref().ok_or_else(ApiError::unauthorized)?;
    let sent = headers.get(INTERNAL_HEADER).map(HeaderValue::as_bytes).unwrap_or_default();
    if !constant_time_eq(sent, remote.secret.as_bytes()) {
        return Err(ApiError::unauthorized());
    }
    let access = remote.access(state, token).await?.ok_or_else(ApiError::unauthorized)?;
    Ok(ResolvedKey { key_id: access.grant_id, tenant_id: access.tenant_id, project_id: Some(access.project_id), kind: KeyKind::Read })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `401` with the RFC 9728 pointer a client starts discovery from.
fn challenge(remote: &Remote, error: Option<(&str, &str)>) -> Response {
    let mut value = format!("Bearer resource_metadata=\"{}\", scope=\"{SCOPE}\"", remote.resource_metadata_url());
    if let Some((code, description)) = error {
        value.push_str(&format!(", error=\"{code}\", error_description=\"{description}\""));
    }
    let body = json!({ "error": { "code": "unauthorized", "message": error.map_or("authentication required", |e| e.1) } });
    let mut res = (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
    if let Ok(v) = HeaderValue::from_str(&value) {
        res.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    res
}

fn insufficient(remote: &Remote, description: &str) -> Response {
    let value = format!(
        "Bearer error=\"insufficient_scope\", scope=\"{SCOPE}\", resource_metadata=\"{}\", error_description=\"{description}\"",
        remote.resource_metadata_url()
    );
    let mut res = (StatusCode::FORBIDDEN, axum::Json(json!({ "error": { "code": "forbidden", "message": description } }))).into_response();
    if let Ok(v) = HeaderValue::from_str(&value) {
        res.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    res
}

/// Releases a caller's in-flight slot when the request ends, however it ends.
struct InFlight {
    state: SharedState,
    key: Vec<u8>,
    _total: tokio::sync::OwnedSemaphorePermit,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        if let Some(remote) = self.state.mcp.as_ref() {
            let mut map = remote.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(n) = map.get_mut(&self.key) {
                *n -= 1;
                if *n == 0 {
                    map.remove(&self.key);
                }
            }
        }
    }
}

/// Authentication and limits in front of the MCP transport.
async fn guard(State(state): State<SharedState>, mut req: Request, next: Next) -> Response {
    let Some(remote) = state.mcp.as_ref() else { return StatusCode::NOT_FOUND.into_response() };
    // DNS rebinding: a browser page may only reach `/mcp` from this server's own origin. Checked
    // before authentication so that a foreign page learns nothing, not even "401".
    if let Some(origin) = req.headers().get(header::ORIGIN) {
        let normalized = origin
            .to_str()
            .ok()
            .and_then(|o| reqwest::Url::parse(o).ok())
            .and_then(|u| Some(format!("{}://{}:{}", u.scheme(), u.host_str()?, u.port_or_known_default()?)));
        if normalized.as_deref() != Some(remote.origin.as_str()) {
            return ApiError::forbidden("Origin not allowed").into_response();
        }
    }
    // A credential is never accepted in the URL (it would end up in access logs and history).
    if let Some(q) = req.uri().query()
        && q.split('&').any(|kv| matches!(kv.split('=').next().unwrap_or("").to_ascii_lowercase().as_str(), "access_token" | "token" | "api_key" | "key"))
    {
        return ApiError::bad_request("credential_in_url", "send the credential in the Authorization header, never in the URL").into_response();
    }
    let Some(token) = crate::auth::bearer(req.headers()).map(str::to_string) else {
        return challenge(remote, None);
    };
    let caller = if token.starts_with(ACCESS_TOKEN_PREFIX) {
        match remote.access(&state, &token).await {
            Err(e) => return e.into_response(),
            Ok(None) => return challenge(remote, Some(("invalid_token", "the access token is invalid, expired or revoked"))),
            Ok(Some(a)) => McpCaller {
                credential: token,
                tenant_id: a.tenant_id,
                project_id: a.project_id,
                actor: format!("mcp:{}", a.grant_id),
                grant_id: Some(a.grant_id),
            },
        }
    } else {
        match state.keys.resolve(&state, &token).await {
            Err(e) => return e.into_response(),
            Ok(None) => return challenge(remote, Some(("invalid_token", "unknown or revoked credential"))),
            Ok(Some(key)) => {
                if key.kind != KeyKind::Read {
                    return insufficient(remote, "MCP accepts only a read key bound to one project, or an OAuth token");
                }
                let Some(project_id) = key.project_id else {
                    return insufficient(remote, "this read key is not bound to one project");
                };
                McpCaller { credential: token, tenant_id: key.tenant_id, project_id, actor: format!("key:{}", key.key_id), grant_id: None }
            }
        }
    };

    let key = hash_token(&caller.credential);
    let limiter_key = hex::encode(&key);
    if let Err(wait) = remote.limiter.take(&limiter_key, 1.0) {
        return ApiError::throttled(wait).into_response();
    }
    let Ok(total) = remote.total.clone().try_acquire_owned() else {
        return ApiError::unavailable("mcp_busy", 1).into_response();
    };
    {
        let mut map = remote.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        let n = map.entry(key.clone()).or_insert(0);
        if *n >= PER_CALLER_IN_FLIGHT {
            return ApiError::throttled(1).into_response();
        }
        *n += 1;
    }
    let _slot = InFlight { state: state.clone(), key, _total: total };

    req.extensions_mut().insert(caller);
    match tokio::time::timeout(REQUEST_TIMEOUT, next.run(req)).await {
        Ok(res) => res,
        Err(_) => ApiError::new(StatusCode::GATEWAY_TIMEOUT, "timeout", "the request took too long").into_response(),
    }
}

/// Answers tool GETs with in-process requests to the query router.
struct InProcess {
    state: SharedState,
    api: Router,
}

impl argus_mcp::Backend for InProcess {
    fn get<'a>(&'a self, call: &'a argus_mcp::Call, project: Option<&'a str>, path: &'a str, query: Vec<(&'a str, String)>) -> argus_mcp::BoxFuture<'a, Value> {
        Box::pin(async move {
            let Some(caller) = call.extensions.get::<McpCaller>() else {
                return json!({ "error": { "code": "unauthorized", "message": "no authenticated caller" } });
            };
            let Some(remote) = self.state.mcp.as_ref() else {
                return json!({ "error": { "code": "unavailable", "message": "remote MCP is not enabled" } });
            };
            // The connection's project unless the model named one; another project is looked up
            // inside the credential's scope like any API request, so it reads as not found.
            let project = project.map_or_else(|| caller.project_id.to_string(), str::to_string);
            let mut uri = format!("/api/v1/projects/{}{}", argus_mcp::enc(&project), path);
            for (i, (k, v)) in query.iter().enumerate() {
                uri.push(if i == 0 { '?' } else { '&' });
                uri.push_str(&format!("{}={}", argus_mcp::enc(k), argus_mcp::enc(v)));
            }
            let request = axum::http::Request::get(uri)
                .header(header::AUTHORIZATION, format!("Bearer {}", caller.credential))
                .header(INTERNAL_HEADER, remote.secret.as_str())
                .body(Body::empty());
            let Ok(request) = request else {
                return json!({ "error": { "code": "invalid_input", "message": "the arguments do not form a valid request" } });
            };
            let response = match tokio::time::timeout(TOOL_TIMEOUT, self.api.clone().oneshot(request)).await {
                Err(_) => return json!({ "error": { "code": "timeout", "message": "the query took too long" } }),
                Ok(Err(never)) => match never {},
                Ok(Ok(r)) => r,
            };
            let status = response.status();
            match axum::body::to_bytes(response.into_body(), 16 * 1024 * 1024).await.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
                Some(v) => v,
                None => json!({ "error": { "code": "bad_response", "message": format!("unexpected response (HTTP {})", status.as_u16()) } }),
            }
        })
    }

    fn finished(&self, call: &argus_mcp::Call, outcome: &str) {
        let Some(caller) = call.extensions.get::<McpCaller>().cloned() else { return };
        let state = self.state.clone();
        let tool = call.tool.clone();
        let outcome = outcome.to_string();
        state.metrics.inc(if outcome == "ok" {
            "argus_mcp_tool_calls_total{transport=\"http\",result=\"ok\"}"
        } else {
            "argus_mcp_tool_calls_total{transport=\"http\",result=\"error\"}"
        });
        // Off the request path; a lost audit row is logged, never silent.
        tokio::spawn(async move {
            let detail = json!({ "outcome": outcome, "transport": "streamable_http" });
            if let Err(e) = state.db.audit(caller.tenant_id, Some(caller.project_id), &caller.actor, "mcp.tool_call", Some(&tool), detail).await {
                tracing::warn!(error = %e, tool = %tool, "writing the MCP audit row failed");
            }
            if let Some(grant) = caller.grant_id
                && let Err(e) = state.db.touch_mcp_grant(caller.tenant_id, grant).await
            {
                tracing::warn!(error = %e, "recording MCP grant use failed");
            }
        });
    }
}

/// `/mcp`, the discovery documents and the OAuth endpoints. Empty when remote MCP is off.
pub fn router(state: &SharedState) -> Router<SharedState> {
    let Some(remote) = state.mcp.as_ref() else { return Router::new() };
    let backend = InProcess { state: state.clone(), api: Router::new().nest("/api/v1", crate::query::router()).with_state(state.clone()) };
    let transport = argus_mcp::StreamableHttpServerConfig::default()
        .with_allowed_hosts(remote.hosts.clone())
        .with_allowed_origins([remote.origin.clone()])
        .enforce_origin_validation()
        .with_max_request_body_bytes(MAX_BODY_BYTES);
    let service = argus_mcp::streamable_http_service(Arc::new(backend), transport);
    Router::new().route_service("/mcp", service).route_layer(axum::middleware::from_fn_with_state(state.clone(), guard)).merge(oauth::router())
}

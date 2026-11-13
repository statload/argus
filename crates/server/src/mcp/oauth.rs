//! The OAuth 2.1 authorization server for `/mcp` (docs/adr/0018): discovery (RFC 9728 protected
//! resource metadata, RFC 8414 server metadata), dynamic client registration (RFC 7591, public
//! clients only), the authorization code flow with PKCE S256 and a consent page behind the
//! dashboard login, refresh token rotation, and revocation (RFC 7009).
//!
//! Lifetimes: authorization request 10 min, code 60 s (single use), access token 1 h, refresh
//! token 30 days from its last use (rotated on every use; a replayed old one revokes the grant).
//! A pending authorization request lives in the browser, not on the server: it is carried
//! between the pages as a value signed with a per-process key, so that anonymous requests to
//! `/oauth/authorize` cannot fill any server-side table and lock real sign-ins out. Codes live in
//! memory (they exist only after a signed-in user approved). A restart means signing in again.

use argus_storage_postgres::auth::hash_token;
use argus_storage_postgres::mcp::{IssuedTokens, NewGrant, Refreshed};
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

use super::page;
use super::{ACCESS_TOKEN_PREFIX, REFRESH_TOKEN_PREFIX, Remote, SCOPE};
use crate::SharedState;
use crate::auth::{self, SESSION_COOKIE};
use crate::ratelimit::Limiter;

const PENDING_TTL: Duration = Duration::from_secs(600);
const CODE_TTL: Duration = Duration::from_secs(60);
const ACCESS_TTL_SECS: i64 = 3600;
const REFRESH_TTL_DAYS: i64 = 30;
/// Registered clients kept at most (never-used ones are dropped after a day).
const MAX_CLIENTS: i64 = 5_000;
const MAX_IN_MEMORY: usize = 10_000;
/// Large enough for a signed request (redirect URI, client name and `state` at their limits).
const MAX_FORM_BYTES: usize = 32 * 1024;
const MAX_REQUEST_CHARS: usize = 16 * 1024;

/// An authorization request that passed validation, waiting for sign-in and consent.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Pending {
    client_id: String,
    client_name: String,
    redirect_uri: String,
    state: Option<String>,
    code_challenge: String,
    scope: String,
    /// Unix seconds when it was issued.
    issued: i64,
}

struct Code {
    request: Pending,
    user_id: Uuid,
    email: String,
    tenant_id: Uuid,
    project_id: Uuid,
    at: Instant,
}

pub(crate) struct Store {
    /// HMAC-SHA256 key for pending requests (random per process).
    key: [u8; 32],
    codes: Mutex<HashMap<Vec<u8>, Code>>,
    /// Registrations per client address (see `ratelimit::client_key`): 20, then one every 6 s.
    registrations: Limiter,
    /// Token and revocation requests per client id: one client's traffic, or garbage sent in its
    /// name, never throttles another client.
    limiter: Limiter,
    /// Approvals per signed-in user (each one is a code held in memory until redeemed).
    approvals: Limiter,
}

impl Default for Store {
    fn default() -> Self {
        let mut key = [0u8; 32];
        key[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        key[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Store {
            key,
            codes: Mutex::default(),
            registrations: Limiter::new(1.0 / 6.0, 20.0),
            limiter: Limiter::new(2.0, 60.0),
            approvals: Limiter::new(1.0 / 3.0, 20.0),
        }
    }
}

fn hmac_sha256(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for (i, k) in key.iter().enumerate() {
        ipad[i] ^= k;
        opad[i] ^= k;
    }
    let inner = Sha256::new().chain_update(ipad).chain_update(msg).finalize();
    Sha256::new().chain_update(opad).chain_update(inner).finalize().into()
}

impl Store {
    /// The request as the value the pages carry: `base64url(json).base64url(hmac)`.
    fn seal(&self, p: &Pending) -> String {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let body = b64.encode(serde_json::to_vec(p).unwrap_or_default());
        let mac = b64.encode(hmac_sha256(&self.key, body.as_bytes()));
        format!("{body}.{mac}")
    }
    /// The request a value names, if this process signed it and it has not expired.
    fn pending(&self, sealed: &str) -> Option<Pending> {
        use base64::Engine;
        if sealed.len() > MAX_REQUEST_CHARS {
            return None;
        }
        let (body, mac) = sealed.split_once('.')?;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let mac = b64.decode(mac).ok()?;
        if !super::constant_time_eq(&mac, &hmac_sha256(&self.key, body.as_bytes())) {
            return None;
        }
        let p: Pending = serde_json::from_slice(&b64.decode(body).ok()?).ok()?;
        let age = Utc::now().timestamp() - p.issued;
        ((0..PENDING_TTL.as_secs() as i64).contains(&age)).then_some(p)
    }
    fn put_code(&self, code: &str, c: Code) -> bool {
        let mut map = self.codes.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, v| v.at.elapsed() < CODE_TTL);
        if map.len() >= MAX_IN_MEMORY {
            return false;
        }
        map.insert(hash_token(code), c);
        true
    }
    fn take_code(&self, code: &str) -> Option<Code> {
        self.codes.lock().unwrap_or_else(|e| e.into_inner()).remove(&hash_token(code)).filter(|c| c.at.elapsed() < CODE_TTL)
    }
}

/// 244 random bits (two v4 UUIDs, OS CSPRNG), as API keys are made.
fn random_token(prefix: &str) -> String {
    format!("{prefix}{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/.well-known/oauth-protected-resource", get(protected_resource))
        .route("/.well-known/oauth-protected-resource/mcp", get(protected_resource))
        .route("/.well-known/oauth-authorization-server", get(authorization_server))
        .route("/oauth/register", post(register))
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/consent", get(consent_page).post(consent))
        .route("/oauth/login", post(login))
        .route("/oauth/token", post(token))
        .route("/oauth/revoke", post(revoke))
}

fn remote(state: &SharedState) -> &Remote {
    state.mcp.as_ref().expect("oauth routes are mounted only with remote MCP enabled")
}

fn client_ip(state: &SharedState, req: &Request) -> String {
    crate::ratelimit::client_key(state.config.trust_forwarded_for, req.headers(), req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0))
}

/// A client name as shown on the consent page: no control characters and no invisible
/// formatting or bidirectional overrides (which could reorder the warning next to it), at most
/// 100 characters.
fn display_name(raw: &str) -> String {
    let invisible = |c: char| {
        c.is_control()
            || matches!(c, '\u{00AD}' | '\u{061C}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}')
    };
    let name: String = raw.chars().filter(|c| !invisible(*c)).take(100).collect();
    if name.trim().is_empty() { "Unnamed client".to_string() } else { name.trim().to_string() }
}

// --- discovery -------------------------------------------------------------------------------

async fn protected_resource(State(state): State<SharedState>) -> Response {
    let r = remote(&state);
    no_store(Json(json!({
        "resource": r.resource,
        "authorization_servers": [r.issuer],
        "scopes_supported": [SCOPE],
        "bearer_methods_supported": ["header"],
        "resource_name": "Argus",
    })))
}

async fn authorization_server(State(state): State<SharedState>) -> Response {
    let r = remote(&state);
    let i = &r.issuer;
    no_store(Json(json!({
        "issuer": i,
        "authorization_endpoint": format!("{i}/oauth/authorize"),
        "token_endpoint": format!("{i}/oauth/token"),
        "registration_endpoint": format!("{i}/oauth/register"),
        "revocation_endpoint": format!("{i}/oauth/revoke"),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": [SCOPE, "offline_access"],
        "authorization_response_iss_parameter_supported": true,
    })))
}

fn no_store(body: impl IntoResponse) -> Response {
    let mut res = body.into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

// --- registration ----------------------------------------------------------------------------

#[derive(Deserialize)]
struct Registration {
    #[serde(default)]
    redirect_uris: Vec<String>,
    client_name: Option<String>,
    token_endpoint_auth_method: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
}

fn registration_error(code: &str, description: &str) -> Response {
    (StatusCode::BAD_REQUEST, no_store(Json(json!({ "error": code, "error_description": description })))).into_response()
}

/// A redirect URI Argus will send codes to: https anywhere, or http on a loopback host (a
/// native client such as Claude Code). No fragment, no credentials, at most 512 characters.
fn acceptable_redirect(uri: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(uri) else { return false };
    if uri.len() > 512 || url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => is_loopback(&url),
        _ => false,
    }
}

fn is_loopback(url: &reqwest::Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Exact match, except that a loopback redirect may name any port (RFC 8252 §7.3; Claude Code
/// picks a free port per sign-in).
fn redirect_matches(registered: &str, presented: &str) -> bool {
    if registered == presented {
        return true;
    }
    let (Ok(mut a), Ok(mut b)) = (reqwest::Url::parse(registered), reqwest::Url::parse(presented)) else { return false };
    if a.scheme() != "http" || !is_loopback(&a) || !is_loopback(&b) || a.host_str() != b.host_str() {
        return false;
    }
    let _ = a.set_port(None);
    let _ = b.set_port(None);
    a == b
}

async fn register(State(state): State<SharedState>, req: Request) -> Response {
    let ip = client_ip(&state, &req);
    let r = remote(&state);
    if let Err(wait) = r.oauth.registrations.take(&ip, 1.0) {
        return crate::error::ApiError::throttled(wait).into_response();
    }
    let Ok(body) = axum::body::to_bytes(req.into_body(), 16 * 1024).await else {
        return registration_error("invalid_client_metadata", "registration body too large");
    };
    let reg: Registration = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return registration_error("invalid_client_metadata", &e.to_string()),
    };
    if reg.redirect_uris.is_empty() || reg.redirect_uris.len() > 5 || !reg.redirect_uris.iter().all(|u| acceptable_redirect(u)) {
        return registration_error("invalid_redirect_uri", "1-5 redirect URIs, each https or http on localhost / 127.0.0.1, without a fragment");
    }
    if reg.token_endpoint_auth_method.as_deref().is_some_and(|m| m != "none") {
        return registration_error("invalid_client_metadata", "only public clients (token_endpoint_auth_method \"none\", with PKCE) are supported");
    }
    if reg.grant_types.as_ref().is_some_and(|g| g.iter().any(|t| t != "authorization_code" && t != "refresh_token")) {
        return registration_error("invalid_client_metadata", "supported grant types: authorization_code, refresh_token");
    }
    if reg.response_types.as_ref().is_some_and(|t| t.iter().any(|t| t != "code")) {
        return registration_error("invalid_client_metadata", "supported response type: code");
    }
    let name = display_name(reg.client_name.as_deref().unwrap_or(""));
    let client_id = random_token("argus_cl_");
    match state.db.register_oauth_client(&client_id, &name, &reg.redirect_uris, MAX_CLIENTS).await {
        Err(e) => crate::error::ApiError::from(e).into_response(),
        Ok(false) => {
            (StatusCode::SERVICE_UNAVAILABLE, no_store(Json(json!({ "error": "temporarily_unavailable", "error_description": "too many registered clients" }))))
                .into_response()
        }
        Ok(true) => (
            StatusCode::CREATED,
            no_store(Json(json!({
                "client_id": client_id,
                "client_id_issued_at": Utc::now().timestamp(),
                "client_name": name,
                "redirect_uris": reg.redirect_uris,
                "token_endpoint_auth_method": "none",
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "scope": SCOPE,
            }))),
        )
            .into_response(),
    }
}

// --- authorization ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct AuthorizeParams {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    state: Option<String>,
    scope: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    resource: Option<String>,
}

/// The requested scope, normalized: `argus:read` (asked for, or by default); `offline_access`
/// is accepted and implied (a refresh token is always issued). Anything else is refused.
fn normalize_scope(requested: Option<&str>) -> Option<String> {
    let mut ok = true;
    for s in requested.unwrap_or("").split_ascii_whitespace() {
        ok &= s == SCOPE || s == "offline_access";
    }
    ok.then(|| SCOPE.to_string())
}

/// RFC 8707: the `resource` a client names must be this server's MCP endpoint.
fn resource_ok(r: &Remote, resource: Option<&str>) -> bool {
    resource.is_none_or(|x| x.trim_end_matches('/') == r.resource)
}

fn redirect_with(redirect_uri: &str, params: &[(&str, &str)]) -> Response {
    match reqwest::Url::parse(redirect_uri) {
        Ok(mut url) => {
            {
                let mut q = url.query_pairs_mut();
                for (k, v) in params {
                    q.append_pair(k, v);
                }
            }
            let mut res = Redirect::to(url.as_str()).into_response();
            res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            res
        }
        Err(_) => page::message("Invalid redirect", "The client's redirect address is not valid.", StatusCode::BAD_REQUEST),
    }
}

/// An error in an authorization request whose client and redirect URI are valid. It is shown,
/// not sent back to the client: the redirect URI of a dynamically registered client is whatever
/// an anonymous registrant chose, and redirecting there before anyone signed in would make this
/// server an open redirector (RFC 9700 §4.11.2: redirect only to a trusted URI, after
/// authenticating the user). Errors after consent (`access_denied`) do go back to the client.
fn request_error(error: &str, description: &str) -> Response {
    page::message(
        "Invalid request",
        &format!("The client sent an invalid request ({error}: {description}). Start connecting again from your client."),
        StatusCode::BAD_REQUEST,
    )
}

fn redirect_error(r: &Remote, redirect_uri: &str, state: Option<&str>, error: &str, description: &str) -> Response {
    let mut params = vec![("error", error), ("error_description", description), ("iss", r.issuer.as_str())];
    if let Some(s) = state {
        params.push(("state", s));
    }
    redirect_with(redirect_uri, &params)
}

fn redirect_host(uri: &str) -> String {
    reqwest::Url::parse(uri).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default()
}

async fn authorize(State(state): State<SharedState>, headers: HeaderMap, Query(p): Query<AuthorizeParams>) -> Response {
    let r = remote(&state);
    // Until client and redirect URI are known good, errors are shown here and never redirected.
    let Some(client_id) = p.client_id.as_deref() else {
        return page::message("Invalid request", "The request names no client.", StatusCode::BAD_REQUEST);
    };
    let client = match state.db.find_oauth_client(client_id).await {
        Err(e) => return crate::error::ApiError::from(e).into_response(),
        Ok(None) => {
            return page::message(
                "Unknown client",
                "This client is not registered with this Argus server. Remove the connector and add it again.",
                StatusCode::BAD_REQUEST,
            );
        }
        Ok(Some(c)) => c,
    };
    let redirect_uri = match p.redirect_uri.as_deref() {
        Some(u) if client.redirect_uris.iter().any(|reg| redirect_matches(reg, u)) => u.to_string(),
        None if client.redirect_uris.len() == 1 => client.redirect_uris[0].clone(),
        _ => return page::message("Invalid redirect", "The redirect address is not one this client registered.", StatusCode::BAD_REQUEST),
    };
    if p.response_type.as_deref() != Some("code") {
        return request_error("unsupported_response_type", "only response_type=code is supported");
    }
    let Some(challenge) = p.code_challenge.filter(|c| (43..=128).contains(&c.len())) else {
        return request_error("invalid_request", "PKCE code_challenge is required");
    };
    if p.code_challenge_method.as_deref() != Some("S256") {
        return request_error("invalid_request", "code_challenge_method must be S256");
    }
    let Some(scope) = normalize_scope(p.scope.as_deref()) else {
        return request_error("invalid_scope", "the only scope is argus:read");
    };
    if !resource_ok(r, p.resource.as_deref()) {
        return request_error("invalid_target", "resource must be this server's /mcp endpoint");
    }
    if p.state.as_ref().is_some_and(|s| s.len() > 1024) {
        return request_error("invalid_request", "state too long");
    }
    let pending = Pending {
        client_id: client.client_id,
        client_name: display_name(&client.client_name),
        redirect_uri,
        state: p.state,
        code_challenge: challenge,
        scope,
        issued: Utc::now().timestamp(),
    };
    let id = r.oauth.seal(&pending);
    match user_session(&state, &headers).await {
        Ok(Some(session)) => consent_for(&state, &id, &pending, &session, None).await,
        // The session cookie is SameSite=Strict, so it is not sent on the cross-site navigation
        // that brought the user here. Continue with a same-site navigation that carries it.
        Ok(None) => page::continue_to(&format!("/oauth/consent?{}", serde_urlencoded::to_string([("request", id.as_str())]).unwrap_or_default())),
        Err(e) => e.into_response(),
    }
}

async fn user_session(state: &SharedState, headers: &HeaderMap) -> crate::error::ApiResult<Option<argus_storage_postgres::auth::UserSession>> {
    match auth::cookie(headers, SESSION_COOKIE) {
        Some(token) => Ok(state.db.resolve_user_session(token).await?),
        None => Ok(None),
    }
}

/// Projects the signed-in user can grant: every project of every tenant they belong to.
async fn user_projects(
    state: &SharedState,
    session: &argus_storage_postgres::auth::UserSession,
) -> crate::error::ApiResult<Vec<argus_storage_postgres::auth::Project>> {
    let mut out = Vec::new();
    for (tenant_id, _) in &session.memberships {
        out.extend(state.db.list_projects(*tenant_id).await?);
    }
    Ok(out)
}

async fn consent_for(state: &SharedState, id: &str, p: &Pending, session: &argus_storage_postgres::auth::UserSession, cookie: Option<HeaderValue>) -> Response {
    let projects = match user_projects(state, session).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let mut res = page::consent(&page::ConsentView {
        request: id,
        csrf: &session.csrf_token,
        email: &session.email,
        client_name: &p.client_name,
        redirect_host: &redirect_host(&p.redirect_uri),
        loopback: reqwest::Url::parse(&p.redirect_uri).is_ok_and(|u| is_loopback(&u)),
        projects: &projects.iter().map(|p| (p.id.to_string(), format!("{} ({})", p.name, p.slug))).collect::<Vec<_>>(),
    });
    if let Some(c) = cookie {
        res.headers_mut().insert(header::SET_COOKIE, c);
    }
    res
}

#[derive(Deserialize)]
struct RequestRef {
    request: String,
}

async fn consent_page(State(state): State<SharedState>, headers: HeaderMap, Query(q): Query<RequestRef>) -> Response {
    let r = remote(&state);
    let Some(p) = r.oauth.pending(&q.request) else {
        return page::message(
            "Expired",
            "This sign-in request has expired or was already used. Start connecting again from your client.",
            StatusCode::BAD_REQUEST,
        );
    };
    match user_session(&state, &headers).await {
        Ok(Some(session)) => consent_for(&state, &q.request, &p, &session, None).await,
        Ok(None) => page::sign_in(&q.request, &p.client_name, &redirect_host(&p.redirect_uri), None),
        Err(e) => e.into_response(),
    }
}

/// Forms on these pages are only ever posted by the pages themselves. Proof is either the
/// `Origin` of this server, or, where a browser sends `Origin: null` (a page under a
/// `no-referrer` policy, e.g. one a proxy set) or none, `Sec-Fetch-Site: same-origin`, which a
/// browser always computes itself. A request with neither is refused: no browser posts the form
/// that way, and accepting it would leave sign-in open to login CSRF from old browsers.
fn same_origin(r: &Remote, headers: &HeaderMap) -> bool {
    let fetch_site = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok());
    if fetch_site.is_some_and(|s| s != "same-origin") {
        return false;
    }
    match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        None | Some("null") => fetch_site == Some("same-origin"),
        Some(o) => {
            let normalized = reqwest::Url::parse(o).ok().and_then(|u| Some(format!("{}://{}:{}", u.scheme(), u.host_str()?, u.port_or_known_default()?)));
            normalized.as_deref() == Some(r.origin.as_str())
        }
    }
}

#[derive(Deserialize)]
struct LoginForm {
    request: String,
    email: String,
    password: String,
}

async fn login(State(state): State<SharedState>, req: Request) -> Response {
    let r = remote(&state);
    let ip = client_ip(&state, &req);
    if !same_origin(r, req.headers()) {
        return page::message("Forbidden", "Cross-site form submission refused.", StatusCode::FORBIDDEN);
    }
    let form: LoginForm = match read_form(req).await {
        Some(f) => f,
        None => return page::message("Invalid request", "The form could not be read.", StatusCode::BAD_REQUEST),
    };
    let Some(p) = r.oauth.pending(&form.request) else {
        return page::message("Expired", "This sign-in request has expired. Start connecting again from your client.", StatusCode::BAD_REQUEST);
    };
    let email = form.email.trim().to_ascii_lowercase();
    let user_id = match crate::session::check_credentials(&state, &ip, &email, form.password).await {
        Ok(id) => id,
        Err(e) if e.status == StatusCode::TOO_MANY_REQUESTS => {
            return page::sign_in(&form.request, &p.client_name, &redirect_host(&p.redirect_uri), Some("Too many attempts. Wait a minute and try again."));
        }
        Err(e) if e.status == StatusCode::UNAUTHORIZED => {
            let mut res = page::sign_in(&form.request, &p.client_name, &redirect_host(&p.redirect_uri), Some("Wrong e-mail or password."));
            *res.status_mut() = StatusCode::UNAUTHORIZED;
            return res;
        }
        Err(e) => return e.into_response(),
    };
    let (cookie, _, token) = match crate::session::start_session(&state, user_id).await {
        Ok(s) => s,
        Err(e) => return e.into_response(),
    };
    match state.db.resolve_user_session(&token).await {
        Ok(Some(session)) => consent_for(&state, &form.request, &p, &session, Some(cookie)).await,
        Ok(None) => page::message("Sign-in failed", "The session could not be opened.", StatusCode::INTERNAL_SERVER_ERROR),
        Err(e) => crate::error::ApiError::from(e).into_response(),
    }
}

async fn read_form<T: serde::de::DeserializeOwned>(req: Request) -> Option<T> {
    let is_form = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    if !is_form {
        return None;
    }
    let body = axum::body::to_bytes(req.into_body(), MAX_FORM_BYTES).await.ok()?;
    serde_urlencoded::from_bytes(&body).ok()
}

#[derive(Deserialize)]
struct ConsentForm {
    request: String,
    csrf: String,
    project: Option<String>,
    decision: String,
}

async fn consent(State(state): State<SharedState>, req: Request) -> Response {
    let r = remote(&state);
    if !same_origin(r, req.headers()) {
        return page::message("Forbidden", "Cross-site form submission refused.", StatusCode::FORBIDDEN);
    }
    let headers = req.headers().clone();
    let Some(form) = read_form::<ConsentForm>(req).await else {
        return page::message("Invalid request", "The form could not be read.", StatusCode::BAD_REQUEST);
    };
    let session = match user_session(&state, &headers).await {
        Err(e) => return e.into_response(),
        Ok(None) => {
            return match r.oauth.pending(&form.request) {
                Some(p) => page::sign_in(&form.request, &p.client_name, &redirect_host(&p.redirect_uri), Some("Your session ended. Sign in again.")),
                None => page::message("Expired", "This sign-in request has expired.", StatusCode::BAD_REQUEST),
            };
        }
        Ok(Some(s)) => s,
    };
    if !super::constant_time_eq(form.csrf.as_bytes(), session.csrf_token.as_bytes()) {
        return page::message("Forbidden", "Missing or wrong form token. Reload the page from your client.", StatusCode::FORBIDDEN);
    }
    let Some(p) = r.oauth.pending(&form.request) else {
        return page::message("Expired", "This sign-in request has expired. Start connecting again from your client.", StatusCode::BAD_REQUEST);
    };
    if let Err(wait) = r.oauth.approvals.take(&session.user_id.to_string(), 1.0) {
        let mut res =
            page::message("Too many requests", &format!("Too many approvals in a short time. Wait {wait} s and try again."), StatusCode::TOO_MANY_REQUESTS);
        if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
            res.headers_mut().insert(header::RETRY_AFTER, v);
        }
        return res;
    }
    if form.decision != "approve" {
        return redirect_error(r, &p.redirect_uri, p.state.as_deref(), "access_denied", "the user denied the request");
    }
    // The project must be one the signed-in user belongs to; another tenant's id is not found.
    let mut chosen = None;
    if let Some(project) = form.project.as_deref() {
        for (tenant_id, _) in &session.memberships {
            match state.db.find_project(*tenant_id, project).await {
                Err(e) => return crate::error::ApiError::from(e).into_response(),
                Ok(Some(found)) => {
                    chosen = Some(found);
                    break;
                }
                Ok(None) => {}
            }
        }
    }
    let Some(project) = chosen else {
        return page::message("No project", "Pick one of your projects. Start connecting again from your client.", StatusCode::BAD_REQUEST);
    };
    let code = random_token("");
    let stored = r.oauth.put_code(
        &code,
        Code {
            request: p.clone(),
            user_id: session.user_id,
            email: session.email.clone(),
            tenant_id: project.tenant_id,
            project_id: project.id,
            at: Instant::now(),
        },
    );
    if !stored {
        return page::message("Busy", "Too many sign-ins in progress. Try again in a few minutes.", StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut params = vec![("code", code.as_str()), ("iss", r.issuer.as_str())];
    if let Some(s) = p.state.as_deref() {
        params.push(("state", s));
    }
    redirect_with(&p.redirect_uri, &params)
}

// --- token -----------------------------------------------------------------------------------

#[derive(Deserialize)]
struct TokenForm {
    grant_type: String,
    code: Option<String>,
    redirect_uri: Option<String>,
    client_id: Option<String>,
    code_verifier: Option<String>,
    refresh_token: Option<String>,
    resource: Option<String>,
    scope: Option<String>,
}

fn token_error(status: StatusCode, error: &str, description: &str) -> Response {
    let mut res = (status, Json(json!({ "error": error, "error_description": description }))).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.headers_mut().insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    res
}

/// PKCE S256: BASE64URL(SHA256(verifier)) == challenge, verifier 43-128 unreserved characters.
fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    use base64::Engine;
    let well_formed = (43..=128).contains(&verifier.len()) && verifier.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'));
    let computed = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    well_formed && super::constant_time_eq(computed.as_bytes(), challenge.as_bytes())
}

fn new_tokens() -> (String, String) {
    (random_token(ACCESS_TOKEN_PREFIX), random_token(REFRESH_TOKEN_PREFIX))
}

fn token_response(access: &str, refresh: &str, scope: &str) -> Response {
    let mut res = Json(json!({ "access_token": access, "token_type": "Bearer", "expires_in": ACCESS_TTL_SECS, "refresh_token": refresh, "scope": scope }))
        .into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.headers_mut().insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    res
}

async fn token(State(state): State<SharedState>, req: Request) -> Response {
    let r = remote(&state);
    let Some(form) = read_form::<TokenForm>(req).await else {
        return token_error(StatusCode::BAD_REQUEST, "invalid_request", "send application/x-www-form-urlencoded parameters");
    };
    let Some(client_id) = form.client_id.as_deref().filter(|c| c.len() <= 128) else {
        return token_error(StatusCode::UNAUTHORIZED, "invalid_client", "client_id is required");
    };
    // Per client, not per address: behind the proxy every caller has one address, and a
    // per-address bucket would let anybody stop every connection's refresh.
    if let Err(wait) = r.oauth.limiter.take(&format!("token:{client_id}"), 1.0) {
        return crate::error::ApiError::throttled(wait).into_response();
    }
    match state.db.find_oauth_client(client_id).await {
        Err(e) => return crate::error::ApiError::from(e).into_response(),
        Ok(None) => return token_error(StatusCode::UNAUTHORIZED, "invalid_client", "unknown client"),
        Ok(Some(_)) => {}
    }
    if !resource_ok(r, form.resource.as_deref()) {
        return token_error(StatusCode::BAD_REQUEST, "invalid_target", "resource must be this server's /mcp endpoint");
    }
    let now = Utc::now();
    let (access, refresh) = new_tokens();
    let tokens = IssuedTokens {
        access_token: &access,
        access_expires_at: now + ChronoDuration::seconds(ACCESS_TTL_SECS),
        refresh_token: &refresh,
        refresh_expires_at: now + ChronoDuration::days(REFRESH_TTL_DAYS),
    };
    match form.grant_type.as_str() {
        "authorization_code" => {
            let (Some(code), Some(verifier)) = (form.code.as_deref(), form.code_verifier.as_deref()) else {
                return token_error(StatusCode::BAD_REQUEST, "invalid_request", "code and code_verifier are required");
            };
            // Taken out first: a code is good for one attempt, right or wrong.
            let Some(c) = r.oauth.take_code(code) else {
                return token_error(StatusCode::BAD_REQUEST, "invalid_grant", "the code is invalid, expired or already used");
            };
            if c.request.client_id != client_id
                || form.redirect_uri.as_deref().is_some_and(|u| u != c.request.redirect_uri)
                || !pkce_ok(verifier, &c.request.code_challenge)
            {
                return token_error(StatusCode::BAD_REQUEST, "invalid_grant", "client, redirect_uri or code_verifier do not match the authorization request");
            }
            let grant = NewGrant {
                tenant_id: c.tenant_id,
                project_id: c.project_id,
                user_id: c.user_id,
                client_id,
                client_name: &c.request.client_name,
                redirect_uri: &c.request.redirect_uri,
                scope: &c.request.scope,
                resource: &r.resource,
            };
            let grant_id = match state.db.create_mcp_grant(&grant, &tokens).await {
                Ok(id) => id,
                Err(e) => return crate::error::ApiError::from(e).into_response(),
            };
            let detail =
                json!({ "grant_id": grant_id, "client_name": c.request.client_name, "redirect_uri": c.request.redirect_uri, "scope": c.request.scope });
            if let Err(e) = state.db.audit(c.tenant_id, Some(c.project_id), &format!("user:{}", c.email), "mcp.connect", Some(client_id), detail).await {
                tracing::warn!(error = %e, "writing the MCP connect audit row failed");
            }
            token_response(&access, &refresh, &c.request.scope)
        }
        "refresh_token" => {
            let Some(old) = form.refresh_token.as_deref().filter(|t| t.starts_with(REFRESH_TOKEN_PREFIX) && t.len() <= 128) else {
                return token_error(StatusCode::BAD_REQUEST, "invalid_grant", "invalid refresh token");
            };
            if normalize_scope(form.scope.as_deref()).is_none() {
                return token_error(StatusCode::BAD_REQUEST, "invalid_scope", "the only scope is argus:read");
            }
            match state.db.refresh_mcp_grant(old, client_id, &tokens).await {
                Err(e) => crate::error::ApiError::from(e).into_response(),
                Ok(Refreshed::Rotated { scope, .. }) => token_response(&access, &refresh, &scope),
                Ok(Refreshed::Reused { grant_id, tenant_id, project_id }) => {
                    r.forget_cached_tokens();
                    let detail = json!({ "grant_id": grant_id, "reason": "a replaced refresh token was presented again" });
                    if let Err(e) = state.db.audit(tenant_id, Some(project_id), "system", "mcp.revoke", Some(client_id), detail).await {
                        tracing::warn!(error = %e, "writing the MCP revoke audit row failed");
                    }
                    token_error(StatusCode::BAD_REQUEST, "invalid_grant", "refresh token reuse: the connection was revoked")
                }
                Ok(Refreshed::Invalid) => token_error(StatusCode::BAD_REQUEST, "invalid_grant", "the refresh token is invalid, expired or revoked"),
            }
        }
        _ => token_error(StatusCode::BAD_REQUEST, "unsupported_grant_type", "supported: authorization_code, refresh_token"),
    }
}

#[derive(Deserialize)]
struct RevokeForm {
    token: String,
    client_id: Option<String>,
}

/// RFC 7009: always `200`, whether or not the token was known.
async fn revoke(State(state): State<SharedState>, req: Request) -> Response {
    let r = remote(&state);
    let Some(form) = read_form::<RevokeForm>(req).await else {
        return token_error(StatusCode::BAD_REQUEST, "invalid_request", "send application/x-www-form-urlencoded parameters");
    };
    let Some(client_id) = form.client_id.as_deref().filter(|c| c.len() <= 128) else {
        return token_error(StatusCode::UNAUTHORIZED, "invalid_client", "client_id is required");
    };
    if let Err(wait) = r.oauth.limiter.take(&format!("token:{client_id}"), 1.0) {
        return crate::error::ApiError::throttled(wait).into_response();
    }
    if form.token.len() <= 128 {
        match state.db.revoke_mcp_token(&form.token, client_id).await {
            Err(e) => return crate::error::ApiError::from(e).into_response(),
            Ok(Some((grant_id, tenant_id, project_id))) => {
                r.forget_cached_tokens();
                let detail = json!({ "grant_id": grant_id, "reason": "revoked by the client" });
                if let Err(e) = state.db.audit(tenant_id, Some(project_id), &format!("client:{client_id}"), "mcp.revoke", Some(client_id), detail).await {
                    tracing::warn!(error = %e, "writing the MCP revoke audit row failed");
                }
            }
            Ok(None) => {}
        }
    }
    no_store(StatusCode::OK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_uris_are_https_or_loopback() {
        assert!(acceptable_redirect("https://claude.ai/api/mcp/auth_callback"));
        assert!(acceptable_redirect("http://localhost:3118/callback"));
        assert!(acceptable_redirect("http://127.0.0.1/callback"));
        assert!(!acceptable_redirect("http://evil.example.com/callback"));
        assert!(!acceptable_redirect("https://claude.ai/cb#frag"));
        assert!(!acceptable_redirect("https://user:pw@claude.ai/cb"));
        assert!(!acceptable_redirect("javascript:alert(1)"));
        assert!(!acceptable_redirect("myapp://callback"));
    }

    #[test]
    fn loopback_redirects_match_any_port_others_exactly() {
        assert!(redirect_matches("http://localhost/callback", "http://localhost:51234/callback"));
        assert!(redirect_matches("http://127.0.0.1:1/callback", "http://127.0.0.1:2/callback"));
        assert!(!redirect_matches("http://127.0.0.1/callback", "http://localhost:2/callback"));
        assert!(!redirect_matches("http://localhost/callback", "http://localhost:2/other"));
        assert!(redirect_matches("https://claude.ai/api/mcp/auth_callback", "https://claude.ai/api/mcp/auth_callback"));
        assert!(!redirect_matches("https://claude.ai/api/mcp/auth_callback", "https://claude.ai:8443/api/mcp/auth_callback"));
        assert!(!redirect_matches("https://claude.ai/api/mcp/auth_callback", "https://claude.ai/api/mcp/auth_callback?x=1"));
    }

    #[test]
    fn pkce_s256_matches_rfc7636_appendix_b() {
        assert!(pkce_ok("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!pkce_ok("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
        assert!(!pkce_ok("short", "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"));
    }

    #[test]
    fn client_names_lose_invisible_and_reordering_characters() {
        // U+202E (right-to-left override) would flip the "not verified" note that follows it.
        assert_eq!(display_name("Clau\u{200B}de\u{202E} (official)\u{2066}"), "Claude (official)");
        assert_eq!(display_name("\u{202E}\u{200F} "), "Unnamed client");
        assert_eq!(display_name(&"x".repeat(300)).len(), 100);
    }

    #[test]
    fn a_sealed_request_is_tamper_proof_and_expires() {
        let store = Store::default();
        let mut p = Pending {
            client_id: "c".into(),
            client_name: "n".into(),
            redirect_uri: "https://c.example/cb".into(),
            state: Some("s".into()),
            code_challenge: "x".repeat(43),
            scope: SCOPE.into(),
            issued: Utc::now().timestamp(),
        };
        let sealed = store.seal(&p);
        assert_eq!(store.pending(&sealed).map(|q| q.redirect_uri).as_deref(), Some("https://c.example/cb"));
        let (body, mac) = sealed.split_once('.').unwrap();
        let other = Store::default().seal(&p);
        assert!(store.pending(&other).is_none(), "another process's key");
        assert!(store.pending(&format!("{body}x.{mac}")).is_none());
        let mut evil = p.clone();
        evil.redirect_uri = "https://evil.example/cb".into();
        let evil_body = store.seal(&evil).split_once('.').unwrap().0.to_string();
        assert!(store.pending(&format!("{evil_body}.{mac}")).is_none(), "a changed request with the old signature");
        p.issued -= PENDING_TTL.as_secs() as i64 + 1;
        assert!(store.pending(&store.seal(&p)).is_none(), "expired");
    }

    #[test]
    fn scope_is_read_only() {
        assert_eq!(normalize_scope(None).as_deref(), Some(SCOPE));
        assert_eq!(normalize_scope(Some("argus:read offline_access")).as_deref(), Some(SCOPE));
        assert_eq!(normalize_scope(Some("argus:write")), None);
    }
}

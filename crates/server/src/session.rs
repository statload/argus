//! Dashboard login: argon2id password hashes, HttpOnly SameSite=Strict session cookie, a CSRF
//! token that mutations must echo in `X-Argus-CSRF`, and login rate limiting.

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;
use uuid::Uuid;

use crate::SharedState;
use crate::auth::{self, Principal, SESSION_COOKIE};
use crate::error::{ApiError, ApiResult};

const SESSION_HOURS: i64 = 12;

pub fn router() -> Router<SharedState> {
    Router::new().route("/auth/login", post(login)).route("/auth/logout", post(logout)).route("/auth/me", get(me))
}

pub fn hash_password(password: &str) -> Result<String, String> {
    if password.len() < 12 {
        return Err("password must be at least 12 characters".into());
    }
    // 16 random bytes (v4 UUID, OS CSPRNG) as salt.
    let salt = SaltString::encode_b64(Uuid::new_v4().as_bytes()).map_err(|e| e.to_string())?;
    Argon2::default().hash_password(password.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| e.to_string())
}

fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

/// A valid argon2id hash of a random value: verified against when the user does not exist so
/// both branches cost the same and login does not reveal which e-mails have accounts.
fn decoy_hash() -> &'static str {
    static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HASH.get_or_init(|| hash_password(&Uuid::new_v4().to_string()).unwrap_or_default())
}

#[derive(Deserialize)]
struct Login {
    email: String,
    password: String,
}

fn session_cookie(state: &SharedState, value: &str, max_age: i64) -> HeaderValue {
    let secure = if state.config.secure_cookies { "; Secure" } else { "" };
    HeaderValue::from_str(&format!("{SESSION_COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}"))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
}

async fn login(State(state): State<SharedState>, req: Request) -> ApiResult<Response> {
    let ip = crate::ratelimit::client_key(state.config.trust_forwarded_for, req.headers(), req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0));
    let is_json = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with("application/json"));
    if !is_json {
        // Requiring JSON forces a CORS preflight for cross-site attempts (login CSRF).
        return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type", "content-type must be application/json"));
    }
    let body = axum::body::to_bytes(req.into_body(), 4096).await.map_err(|_| ApiError::too_large("login body too large"))?;
    let login: Login = serde_json::from_slice(&body).map_err(|e| ApiError::bad_request("invalid_body", e.to_string()))?;
    let email = login.email.trim().to_ascii_lowercase();
    let user_id = check_credentials(&state, &ip, &email, login.password).await?;
    let (cookie, csrf, _) = start_session(&state, user_id).await?;
    let mut res = Json(json!({ "email": email, "csrf_token": csrf })).into_response();
    res.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(res)
}

/// Checks an e-mail + password under the login rate limits. The MCP consent page signs in
/// through this too (docs/adr/0018), so there is exactly one way to prove a dashboard login.
pub(crate) async fn check_credentials(state: &SharedState, ip: &str, email: &str, password: String) -> ApiResult<Uuid> {
    state.login_limiter.take(&format!("ip:{ip}"), 1.0).map_err(ApiError::throttled)?;
    state.login_limiter.take(&format!("email:{email}"), 1.0).map_err(ApiError::throttled)?;

    let user = state.db.find_user_by_email(email).await?;
    let (user_id, hash) = match user {
        Some((id, hash)) => (Some(id), hash),
        None => (None, decoy_hash().to_string()),
    };
    let ok = tokio::task::spawn_blocking(move || verify_password(&hash, &password)).await.unwrap_or(false);
    let Some(user_id) = user_id.filter(|_| ok) else {
        state.metrics.inc("argus_logins_total{result=\"failed\"}");
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid_credentials", "wrong e-mail or password"));
    };
    state.metrics.inc("argus_logins_total{result=\"ok\"}");
    Ok(user_id)
}

/// Opens a dashboard session: the `Set-Cookie` value, the CSRF token and the session token.
pub(crate) async fn start_session(state: &SharedState, user_id: Uuid) -> ApiResult<(HeaderValue, String, String)> {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let csrf = Uuid::new_v4().simple().to_string();
    state.db.create_user_session(user_id, &token, &csrf, Utc::now() + Duration::hours(SESSION_HOURS)).await?;
    Ok((session_cookie(state, &token, SESSION_HOURS * 3600), csrf, token))
}

async fn logout(State(state): State<SharedState>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(token) = auth::cookie(&headers, SESSION_COOKIE) {
        state.db.delete_user_session(token).await?;
    }
    let mut res = Json(json!({ "ok": true })).into_response();
    res.headers_mut().insert(header::SET_COOKIE, session_cookie(&state, "", 0));
    Ok(res)
}

async fn me(State(state): State<SharedState>, headers: HeaderMap) -> ApiResult<Json<serde_json::Value>> {
    let projects = auth::visible_projects(&state, &headers).await?;
    let projects: Vec<_> = projects.iter().map(|p| json!({ "id": p.id, "slug": p.slug, "name": p.name })).collect();
    Ok(Json(match auth::principal(&state, &headers).await? {
        Principal::User(s) => {
            let can_write = s.memberships.iter().any(|(_, role)| role != "viewer");
            json!({ "kind": "user", "email": s.email, "csrf_token": s.csrf_token, "can_write": can_write, "projects": projects })
        }
        Principal::Key(k) => {
            json!({ "kind": "key", "key_kind": k.kind.as_str(), "can_write": k.kind == argus_storage_postgres::auth::KeyKind::Admin, "projects": projects })
        }
    }))
}

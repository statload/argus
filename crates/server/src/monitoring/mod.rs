//! "Every release proves that monitoring works" (docs/adr/0038, protocol
//! docs/protocol/release-monitoring-v1.md).
//!
//! * `POST /api/v1/projects/{p}/canaries` — register a test error for a release (upload key, read
//!   key or dashboard session): `{token, expires_at}`; the app's real build throws an error whose
//!   message carries the token.
//! * `GET  /api/v1/projects/{p}/canaries/{id}` — waiting / arrived / expired, with each arrival.
//! * `GET  /api/v1/projects/{p}/releases/{release}/monitoring[?platform=]` and
//!   `GET /api/v1/projects/{p}/monitoring` — the stored check per release × app.
//! * `POST /api/v1/projects/{p}/artifact-sets/{set_id}/resolve-check` — do this build's symbols
//!   resolve these frames? The same lookups and symbolication the worker uses.
//!
//! The canary routes, the release's monitoring state and resolve-check are a build pipeline's routes
//! (deploy/routes.tsv class `pipeline`, [`auth::authorize_pipeline`]): the project's upload key may
//! call them, and in the split deployment they are served on the ingest hostname with
//! ARGUS_INGEST_PIPELINE=on. The canary limits hold for every credential: at most `MAX_TTL_SECS`,
//! `store::MAX_LIVE_CANARIES` live per project, `store::MAX_ARRIVALS` relabelled events each.
//!
//! The check itself ([`evaluate_project`]) runs in the worker.

pub mod check;

use argus_storage_postgres::auth::Project;
use argus_storage_postgres::diagnosis::{self, Scope};
use argus_storage_postgres::monitoring::{self as store, AppKey};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::Envelope;

pub const SCHEMA: &str = "argus.release_monitoring";
pub const SCHEMA_VERSION: u32 = 1;
const DEFAULT_TTL_SECS: i64 = 900;
const MAX_TTL_SECS: i64 = 3600;
/// How far back the check looks for live releases and their evidence.
const LOOK_BACK_HOURS: i64 = 24;
/// Release × apps checked per project and run.
const MAX_APPS: usize = 50;

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/canaries", post(register_canary))
        .route("/projects/{project}/canaries/{id}", get(get_canary))
        .route("/projects/{project}/releases/{release}/monitoring", get(release_monitoring))
        .route("/projects/{project}/monitoring", get(project_monitoring))
        .route("/projects/{project}/artifact-sets/{set_id}/resolve-check", post(resolve_check))
}

/// Worker settings of the check.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Debounce of one project's evaluation after something changed (0 in tests).
    pub delay_secs: f64,
    /// How often a project with live releases is checked again.
    pub interval_secs: f64,
    /// How long a release may show no event before "no events" counts as missing.
    pub grace_secs: i64,
    /// How long a release must have been live with traffic before `not_proven` alarms.
    pub alarm_after_secs: i64,
}

impl Default for Config {
    fn default() -> Self {
        Config { delay_secs: 15.0, interval_secs: 60.0, grace_secs: 900, alarm_after_secs: 1800 }
    }
}

/* ------------------------------------------------------------------------------ canaries */

#[derive(Deserialize)]
struct NewCanary {
    release: String,
    platform: Option<String>,
    environment: Option<String>,
    ttl_seconds: Option<i64>,
}

fn clean(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

pub fn token_sha256(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

async fn register_canary(
    State(state): State<SharedState>,
    Path(project): Path<String>,
    headers: HeaderMap,
    Json(body): Json<NewCanary>,
) -> ApiResult<Response> {
    let access = auth::authorize_pipeline(&state, &headers, &project, auth::Pipeline::Proof).await?;
    let bad = |m: &str| ApiError::bad_request("invalid_canary", m.to_string());
    let release = body.release.trim();
    if release.is_empty() || release.len() > 200 {
        return Err(bad("release: 1..200 characters, exactly as the app reports it"));
    }
    let platform = clean(body.platform.as_deref());
    if platform.as_deref().is_some_and(|p| !matches!(p, "web" | "node" | "ios" | "android")) {
        return Err(bad("platform must be web|node|ios|android or null"));
    }
    let environment = clean(body.environment.as_deref());
    if environment.as_deref().is_some_and(|e| e.len() > 100) {
        return Err(bad("environment: at most 100 characters"));
    }
    let ttl = body.ttl_seconds.unwrap_or(DEFAULT_TTL_SECS);
    if !(60..=MAX_TTL_SECS).contains(&ttl) {
        return Err(bad("ttl_seconds must be between 60 and 3600"));
    }
    let token = format!("{}{}", argus_domain::canary::TOKEN_PREFIX, Uuid::new_v4().simple());
    let expires_at = Utc::now() + Duration::seconds(ttl);
    let p = &access.project;
    let mut tx = state.db.tenant_tx(p.tenant_id).await?;
    if store::live_canaries(&mut tx, p.id).await? >= store::MAX_LIVE_CANARIES {
        return Err(ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_canaries",
            format!("at most {} live canaries per project", store::MAX_LIVE_CANARIES),
        ));
    }
    let sha = token_sha256(&token);
    let id = store::create_canary(
        &mut tx,
        p.tenant_id,
        p.id,
        &store::NewCanary {
            token_sha256: &sha,
            release,
            platform: platform.as_deref(),
            environment: environment.as_deref(),
            expires_at,
            created_by: &access.actor,
        },
    )
    .await?;
    // The release shows up in the check right away (as waiting for its canary).
    store::request(&mut tx, p.tenant_id, p.id, 0.0).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    let mut env =
        Envelope::new(json!({ "id": id, "token": token, "release": release, "platform": platform, "environment": environment, "expires_at": expires_at }));
    env.evidence_refs.push(format!("canary:{id}"));
    env.warnings.push(format!(
        "Throw an error whose message contains the token from the app's real build of release {release} before {}; a canary relabels at most {} events.",
        expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        store::MAX_ARRIVALS
    ));
    Ok((StatusCode::CREATED, env.into_json()).into_response())
}

/// `waiting`, `arrived` (an event with the token was stored AND grouped) or `expired`.
pub fn canary_state(c: &Value) -> &'static str {
    let grouped = c["arrivals"].as_array().is_some_and(|a| a.iter().any(|x| x["grouped"] == true));
    match (grouped, c["expired"] == true) {
        (true, _) => "arrived",
        (false, true) => "expired",
        _ => "waiting",
    }
}

async fn get_canary(State(state): State<SharedState>, Path((project, id)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_pipeline(&state, &headers, &project, auth::Pipeline::Proof).await?;
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::not_found("canary"))?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let mut c = store::get_canary(&mut tx, access.project.id, id).await?.ok_or_else(|| ApiError::not_found("canary"))?;
    c["state"] = json!(canary_state(&c));
    let mut env = Envelope::new(c);
    env.evidence_refs.push(format!("canary:{id}"));
    env.coverage = json!({ "arrivals": format!("at most {} events per canary are recognised; later ones are ordinary errors", store::MAX_ARRIVALS) });
    Ok(env.into_json())
}

/* ------------------------------------------------------------------------- read routes */

#[derive(Deserialize, Default)]
struct MonitoringParams {
    platform: Option<String>,
}

fn app_json(row: &Value) -> Value {
    json!({ "platform": row["platform"], "environment": row["environment"], "state": row["state"], "since": row["since"], "live_since": row["live_since"],
            "summary": row["summary"], "parts": row["parts"], "evaluated_at": row["evaluated_at"], "alerted_at": row["alerted_at"] })
}

fn coverage() -> Value {
    json!({ "evaluated_by": "the worker, about once a minute while a release has events, a canary or a new build in the last hour",
            "look_back_hours": LOOK_BACK_HOURS,
            "never_proven_by_default": "a part is proven only by evidence; unknown parts are no proof",
            "not_visible_from_the_server": ["a build that never sends anything because its DSN or release is wrong: only a canary or `argus-build verify` proves that side"] })
}

async fn release_monitoring(
    State(state): State<SharedState>,
    Path((project, release)): Path<(String, String)>,
    Query(p): Query<MonitoringParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_pipeline(&state, &headers, &project, auth::Pipeline::Proof).await?;
    let platform = clean(p.platform.as_deref());
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let rows = store::list(&mut tx, access.project.id, Some(&release), platform.as_deref(), Utc::now() - Duration::days(30), 50).await?;
    let mut env =
        Envelope::new(json!({ "schema": SCHEMA, "schema_version": SCHEMA_VERSION, "release": release, "apps": rows.iter().map(app_json).collect::<Vec<_>>() }));
    env.coverage = coverage();
    if rows.is_empty() {
        env.warnings.push("This release has not been checked yet. The worker checks a release within about a minute of its first event, canary or uploaded build; nothing is proven until then.".into());
    }
    Ok(env.into_json())
}

async fn project_monitoring(
    State(state): State<SharedState>,
    Path(project): Path<String>,
    Query(p): Query<MonitoringParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let platform = clean(p.platform.as_deref());
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let rows = store::list(&mut tx, access.project.id, None, platform.as_deref(), Utc::now() - Duration::hours(LOOK_BACK_HOURS), 100).await?;
    let apps: Vec<Value> = rows
        .iter()
        .map(|r| {
            let mut a = app_json(r);
            a["release"] = r["release"].clone();
            a
        })
        .collect();
    let mut env = Envelope::new(json!({ "schema": SCHEMA, "schema_version": SCHEMA_VERSION, "apps": apps }));
    env.coverage = coverage();
    env.truncated = rows.len() >= 100;
    Ok(env.into_json())
}

/* ------------------------------------------------------------------------- resolve-check */

#[derive(Deserialize)]
struct ResolveCheck {
    frames: Vec<Value>,
}

/// Resolves frames against one artifact set exactly as the worker would resolve an error event
/// that names the set: the same lookups (`symbolicate`) and the same symbolication.
async fn resolve_check(
    State(state): State<SharedState>,
    Path((project, set_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<ResolveCheck>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_pipeline(&state, &headers, &project, auth::Pipeline::Proof).await?;
    let p = &access.project;
    if body.frames.is_empty() || body.frames.len() > 20 {
        return Err(ApiError::bad_request("invalid_frames", "frames: 1..20"));
    }
    let mut tx = state.db.tenant_tx(p.tenant_id).await?;
    let set = argus_storage_postgres::artifacts::set_platform(&mut tx, p.id, &set_id).await?;
    drop(tx);
    let Some(platform) = set else { return Err(ApiError::not_found("artifact set")) };
    let mut out = Vec::with_capacity(body.frames.len());
    for f in &body.frames {
        out.push(resolve_one(&state, p, &set_id, &platform, f).await?);
    }
    let mut env = Envelope::new(json!({ "artifact_set_id": set_id, "platform": platform, "frames": out }));
    env.evidence_refs.push(format!("artifact_set:{set_id}"));
    env.coverage = json!({ "supported": ["js (browser and Node bundles with source maps)", "hermes (React Native bundles with Hermes maps)"],
                           "not_supported_yet": ["native (dSYM / ELF): check with a crash of that build", "java (R8 mapping): check with an error of that build"] });
    Ok(env.into_json())
}

async fn resolve_one(state: &SharedState, p: &Project, set_id: &str, platform: &str, f: &Value) -> ApiResult<Value> {
    let kind = f["kind"].as_str().unwrap_or("js");
    let file = f["file"].as_str().unwrap_or("");
    let (line, column) = (f["line"].as_u64(), f["column"].as_u64());
    let no = |reason: &str| json!({ "input": f, "resolved": null, "reason": reason });
    if !matches!(kind, "js" | "hermes") {
        return Ok(no(&format!("{kind} frames are not supported yet: check native and Java symbols with a crash or error of that build")));
    }
    if file.is_empty() || file.len() > 2000 || line.is_none() {
        return Ok(no("a frame needs `file` and `line` (and `column` for minified code)"));
    }
    // A synthetic error event of this build: the same planning, lookups and symbolication as the
    // worker's, so a frame that resolves here resolves in a real error of the build.
    let event: argus_domain::wire::Event = serde_json::from_value(json!({
        "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": Utc::now(), "platform": platform, "artifact_set_id": set_id,
        "exception": { "values": [{ "type": "ResolveCheck", "message": "resolve-check",
            "stack": { "format": kind, "frames": [{ "file": file, "line": line, "column": column, "function": f["function"] }] } }] }
    }))
    .map_err(|e| ApiError::bad_request("invalid_frames", format!("frame not understood: {e}")))?;
    let normalized = argus_symbolication::normalize(&event);
    let requests = argus_symbolication::plan(&event, &normalized);
    let resolved = crate::symbolicate::resolve(&state.db, &state.blobs, p.tenant_id, p.id, &requests, Some(platform))
        .await
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "resolve_failed", e.to_string()))?;
    let derived =
        tokio::task::spawn_blocking(move || argus_symbolication::symbolicate(&event, normalized, &resolved, &argus_symbolication::Config::default(), 1))
            .await
            .map_err(|_| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "resolve_failed", "symbolication task failed"))?;
    let frame = derived.exceptions.first().and_then(|e| e.frames.first());
    Ok(match frame {
        Some(fr) if fr.status == argus_domain::derived::FrameStatus::Symbolicated => {
            json!({ "input": f, "resolved": { "file": fr.file, "line": fr.line, "column": fr.column, "function": fr.function }, "reason": null })
        }
        Some(fr) => {
            let why = derived.artifacts.first().map(|a| format!("{}: {}", a.resolution, a.detail.clone().unwrap_or_else(|| a.request.clone())));
            no(&format!(
                "{}{}",
                match fr.status {
                    argus_domain::derived::FrameStatus::MissingArtifact => "no source map of this build for this file",
                    argus_domain::derived::FrameStatus::InvalidArtifact => "the source map of this file could not be used",
                    argus_domain::derived::FrameStatus::Unmapped => "the source map has no mapping for this line and column",
                    _ => "nothing to resolve for this frame",
                },
                why.map(|w| format!(" ({w})")).unwrap_or_default()
            ))
        }
        None => no("the frame could not be read"),
    })
}

/* ----------------------------------------------------------------------- the evaluation */

/// What one run did.
#[derive(Debug, Default, Clone, Copy)]
pub struct Counts {
    pub apps: usize,
    pub changed: usize,
    pub alerts: usize,
}

fn non_empty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

/// Checks every live release × app of the project and stores the result; sends the
/// `monitoring_unproven` alert once per release × app that has been live with traffic for
/// `alarm_after_secs` without proof. Short transactions, one per app.
pub async fn evaluate_project(db: &argus_storage_postgres::Db, project: &Project, cfg: &Config) -> anyhow::Result<Counts> {
    let now = Utc::now();
    let since = now - Duration::hours(LOOK_BACK_HOURS);
    let mut tx = db.tenant_tx(project.tenant_id).await?;
    let apps = store::live_apps(&mut tx, project.id, since, MAX_APPS).await?;
    let server_side = store::has_server_side(&mut tx, project.id, now - Duration::days(7)).await?;
    // Health reports and trace evidence need every event of the window: read once for the run, not
    // once per app.
    let window = match apps.is_empty() {
        true => diagnosis::Window::default(),
        false => diagnosis::read_window(&mut tx, project.id, since, now, None).await?,
    };
    tx.commit().await?;
    let mut counts = Counts { apps: apps.len(), ..Default::default() };
    for app in &apps {
        let key = &app.key;
        let mut tx = db.tenant_tx(project.tenant_id).await?;
        let stored = store::load(&mut tx, project.id, key).await?;
        let live_since = stored.as_ref().map_or(app.live_since, |s| s.live_since.min(app.live_since));
        let from = stored.as_ref().and_then(|s| s.counted_until).unwrap_or_else(|| live_since.max(since) - Duration::seconds(1));
        let mut kinds = stored.as_ref().map(|s| s.kind_counts.clone()).unwrap_or_default();
        for (k, n) in store::count_kinds(&mut tx, project.id, key, from, now).await? {
            *kinds.entry(k).or_insert(0) += n;
        }
        let scope =
            Scope { release: Some(key.release.clone()), platform: non_empty(&key.platform), environment: non_empty(&key.environment), session_id: None };
        let health = diagnosis::health_reports(&mut tx, project.id, &scope, &window).await?;
        let symbols = store::symbol_facts(&mut tx, project.id, key, since, now).await?;
        let client = matches!(key.platform.as_str(), "web" | "ios" | "android");
        let trace = match client && server_side {
            true => Some(diagnosis::trace_links(&mut tx, project.id, since, now, &scope, &window).await?),
            false => None,
        };
        let previous = store::previous_profile(&mut tx, project.id, key, live_since).await?;
        let canary = store::latest_canary(&mut tx, project.id, &key.release, &key.platform, &key.environment).await?;
        let empty_gate = json!({});
        let outcome = check::evaluate(&check::Inputs {
            now,
            release: &key.release,
            platform: &key.platform,
            environment: &key.environment,
            live_since,
            seen_by: &app.seen_by,
            kinds: &kinds,
            health: &health,
            symbols: &symbols,
            trace: trace.as_ref(),
            previous: previous.as_ref().map(|(r, k)| (r.as_str(), k)),
            gate: stored.as_ref().map_or(&empty_gate, |s| &s.gate),
            canary: canary.as_ref(),
            timing: check::Timing { grace_secs: cfg.grace_secs },
        });
        let parts = with_since(&outcome.parts, stored.as_ref().map(|s| &s.parts), now);
        let state = outcome.state.as_str();
        let state_since = match &stored {
            Some(s) if s.state == state => s.since,
            _ => now,
        };
        if stored.as_ref().is_none_or(|s| s.state != state) {
            counts.changed += 1;
        }
        store::save(
            &mut tx,
            project.tenant_id,
            project.id,
            key,
            &store::Evaluated {
                state,
                since: state_since,
                live_since,
                summary: &outcome.summary,
                parts: &parts,
                kind_counts: &kinds,
                counted_until: now,
                gate: &outcome.gate,
                at: now,
            },
        )
        .await?;
        let has_traffic = kinds.values().sum::<i64>() > 0;
        let live_for = (now - live_since).num_seconds();
        if outcome.state == check::State::NotProven
            && has_traffic
            && live_for >= cfg.alarm_after_secs
            && stored.as_ref().is_none_or(|s| s.alerted_at.is_none())
            && store::mark_alerted(&mut tx, project.id, key).await?
        {
            counts.alerts += alert(&mut tx, project, key, &outcome, live_for, state_since).await?;
        }
        tx.commit().await?;
    }
    // An environment-less placeholder that an app of its release now absorbs (docs/adr/0038 §3a)
    // was not evaluated above; its stored row goes, so that nothing lists or alarms it.
    let mut tx = db.tenant_tx(project.tenant_id).await?;
    store::drop_absorbed(&mut tx, project.id).await?;
    tx.commit().await?;
    Ok(counts)
}

/// Each part's `since`: kept while its status stays, else now.
fn with_since(parts: &[check::Part], before: Option<&Value>, now: DateTime<Utc>) -> Value {
    Value::Array(
        parts
            .iter()
            .map(|p| {
                let prev = before.and_then(|b| b.as_array()).and_then(|a| a.iter().find(|x| x["id"] == p.id));
                let since = match prev {
                    Some(x) if x["status"] == p.status.as_str() => x["since"].clone(),
                    _ => json!(now),
                };
                json!({ "id": p.id, "status": p.status, "since": since, "reason": p.reason, "fix": p.fix, "evidence": p.evidence })
            })
            .collect(),
    )
}

async fn alert(
    tx: &mut argus_storage_postgres::Tx,
    project: &Project,
    key: &AppKey,
    o: &check::Outcome,
    live_for: i64,
    since: DateTime<Utc>,
) -> anyhow::Result<usize> {
    let app = if key.platform.is_empty() { "an app".to_string() } else { format!("the {} app", key.platform) };
    let first = o.parts.iter().find(|p| p.status == check::Status::Missing).and_then(|p| p.reason.clone()).unwrap_or_default();
    let text =
        format!("release {} ({app}) has been live for {} minutes with traffic, but Argus cannot prove it sees its errors. {first}", key.release, live_for / 60);
    let missing: Vec<&str> = o.parts.iter().filter(|p| p.status == check::Status::Missing).map(|p| p.id).collect();
    let detail = json!({ "release": key.release, "platform": non_empty(&key.platform), "environment": non_empty(&key.environment), "state": o.state,
                         "since": since, "missing": missing, "summary": o.summary });
    let app_key = format!("{}:{}:{}", key.release, key.platform, key.environment);
    Ok(argus_storage_postgres::alerts::fan_out_monitoring(tx, project.tenant_id, project.id, non_empty(&key.environment).as_deref(), &app_key, &text, &detail)
        .await?)
}

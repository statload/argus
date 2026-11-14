//! Outcome expectations (docs/adr/0039): the outcomes page, one expectation, rules over
//! existing events, and the outcome of an issue. MCP `list_outcomes` / `get_outcome` are these
//! GETs. Everything is read from what the worker judged; nothing is re-judged here.

use argus_domain::outcome::{self, Rule};
use argus_storage_postgres::outcomes::{self as store, read};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, DurationRound, Utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, load_issue};

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/outcomes", get(list))
        .route("/projects/{project}/outcomes/{name}", get(detail).put(put))
        .route("/projects/{project}/issues/{issue}/outcome", get(issue_outcome))
}

#[derive(Deserialize, Default)]
pub(crate) struct Params {
    pub(crate) from: Option<DateTime<Utc>>,
    pub(crate) to: Option<DateTime<Utc>>,
    /// Window length when `from` is absent, 1..=2160 (default 24).
    pub(crate) hours: Option<i64>,
    pub(crate) environment: Option<String>,
    /// Recent failures returned, 1..=100 (default 20).
    pub(crate) limit: Option<i64>,
}

fn window(p: &Params, now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    let floor = |t: DateTime<Utc>| t.duration_trunc(Duration::hours(1)).unwrap_or(t);
    let to = p.to.unwrap_or(now).min(now);
    let to = if floor(to) == to { to } else { floor(to) + Duration::hours(1) };
    let from = p.from.map(floor).unwrap_or(to - Duration::hours(p.hours.unwrap_or(24).clamp(1, 24 * 90)));
    (from.max(to - Duration::days(90)).min(to - Duration::hours(1)), to)
}

/// What every answer says about how to read it.
const MEANING: &str = "`met`: fulfilled by the deadline with every declared value and state as expected. `late`: fulfilled correctly after the deadline. `unmet`: no fulfilment by the deadline (plus the settle time), and nothing says one could have been lost. `wrong`: fulfilled with a value or state the expectation does not allow. `unknown`: no fulfilment, but telemetry that could have carried it was lost (SDK drops on the fulfilling side, quota or sampling of a rule's events) — not a judgement. Rates are shares of settled instances (met + late + unmet + wrong); `unknown` is a share of everything judged.";

fn coverage(items: &[&Value]) -> (Value, Vec<String>) {
    let unknown: i64 = items.iter().map(|e| e["counts"]["unknown"].as_i64().unwrap_or(0)).sum();
    let untracked: i64 = items.iter().map(|e| e["untracked_events"].as_i64().unwrap_or(0)).sum();
    let mut warnings = Vec::new();
    if unknown > 0 {
        warnings.push(format!(
            "{unknown} expectation(s) in the window are `unknown`: their fulfilment may have been lost with telemetry the fulfilling side dropped. They are in no rate; unmet rates are therefore lower bounds of what actually failed."
        ));
    }
    if untracked > 0 {
        warnings.push(format!(
            "{untracked} event(s) matched a rule but carried no usable key (missing, or rewritten by the scrubber) and are not tracked: keep personal data out of business keys."
        ));
    }
    (
        json!({ "meaning": MEANING, "unmet_rate": if unknown > 0 { "lower_bound" } else { "exact" }, "settle_seconds_default": outcome::DEFAULT_SETTLE_SECS }),
        warnings,
    )
}

async fn list(State(state): State<SharedState>, Path(project): Path<String>, Query(p): Query<Params>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(list_envelope(&ReadCtx::of(&state, &access).await, &p).await?.into_json())
}

pub(crate) async fn list_envelope(ctx: &ReadCtx<'_>, p: &Params) -> ApiResult<Envelope> {
    let (from, to) = window(p, Utc::now());
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let mut items = read::list(&mut tx, ctx.project.id, from, to, p.environment.as_deref().filter(|e| !e.is_empty())).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    // Failing first, then critical, then busy.
    items.sort_by_key(|e| {
        (
            e["health"] != "failing",
            e["critical"] != true,
            std::cmp::Reverse(e["counts"]["expected"].as_i64().unwrap_or(0)),
            e["name"].as_str().unwrap_or("").to_string(),
        )
    });
    let (cov, warnings) = coverage(&items.iter().collect::<Vec<_>>());
    let mut env = Envelope::new(json!({ "window": { "from": from, "to": to }, "expectations": items }));
    env.evidence_refs.extend(items.iter().filter_map(|e| e["name"].as_str().map(|n| format!("outcome:{n}"))));
    env.coverage = cov;
    env.warnings = warnings;
    env.warnings.extend(ctx.flush_warning.clone());
    Ok(env)
}

async fn detail(
    State(state): State<SharedState>,
    Path((project, name)): Path<(String, String)>,
    Query(p): Query<Params>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(detail_envelope(&ReadCtx::of(&state, &access).await, &name, &p).await?.into_json())
}

pub(crate) async fn detail_envelope(ctx: &ReadCtx<'_>, name: &str, p: &Params) -> ApiResult<Envelope> {
    let (from, to) = window(p, Utc::now());
    let limit = p.limit.unwrap_or(20).clamp(1, 100);
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let data = read::detail(&mut tx, ctx.project.id, name, from, to, p.environment.as_deref().filter(|e| !e.is_empty()), limit)
        .await?
        .ok_or_else(|| ApiError::not_found("outcome"))?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    let (cov, warnings) = coverage(&[&data]);
    let mut env = Envelope::new(json!({ "window": { "from": from, "to": to }, "expectation": data }));
    env.evidence_refs.push(format!("outcome:{name}"));
    for f in data["recent_failures"].as_array().into_iter().flatten() {
        env.evidence_refs.extend(f["issue_id"].as_str().map(|i| format!("issue:{i}")));
        env.evidence_refs.extend(f["trace_id"].as_str().map(|t| format!("trace:{t}")));
        env.evidence_refs.extend(f["expect_event_id"].as_str().map(|e| format!("event:{e}")));
    }
    env.coverage = cov;
    env.warnings = warnings;
    env.warnings.push(
        "A path that says `likely` is read from what did NOT happen elsewhere (no job of the fulfilling route ran / it ran for others): a strong hint, not proof."
            .into(),
    );
    Ok(env)
}

async fn issue_outcome(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    Query(p): Query<Params>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(issue_envelope(&ReadCtx::of(&state, &access).await, &issue, &p).await?.into_json())
}

pub(crate) async fn issue_envelope(ctx: &ReadCtx<'_>, issue: &str, p: &Params) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let data = read::of_issue(&mut tx, ctx.project.id, issue_id, p.limit.unwrap_or(20).clamp(1, 100)).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    let mut env = Envelope::new(data.clone().unwrap_or(json!({ "status": "not_an_outcome_issue" })));
    env.evidence_refs.push(format!("issue:{issue_id}"));
    if let Some(d) = &data {
        env.evidence_refs.extend(d["name"].as_str().map(|n| format!("outcome:{n}")));
        for e in d["examples"].as_array().into_iter().flatten() {
            env.evidence_refs.extend(e["trace_id"].as_str().map(|t| format!("trace:{t}")));
            env.evidence_refs.extend(e["expect_event_id"].as_str().map(|e| format!("event:{e}")));
        }
    }
    env.coverage = json!({ "meaning": MEANING });
    Ok(env)
}

async fn put(
    State(state): State<SharedState>,
    Path((project, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    if !outcome::name_ok(&name) {
        return Err(ApiError::bad_request("invalid_outcome", "an expectation name matches [A-Za-z0-9][A-Za-z0-9._:-]{0,99}"));
    }
    let obj = body.as_object().ok_or_else(|| ApiError::bad_request("invalid_settings", "body must be a JSON object"))?;
    if let Some(unknown) = obj.keys().find(|k| !matches!(k.as_str(), "rule" | "enabled" | "critical" | "store_keys")) {
        return Err(ApiError::bad_request("invalid_settings", format!("unknown field {unknown:?} (allowed: rule, enabled, critical, store_keys)")));
    }
    let flag = |k: &str| -> ApiResult<Option<bool>> {
        match obj.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(ApiError::bad_request("invalid_settings", format!("{k} must be a boolean"))),
        }
    };
    let rule = match obj.get("rule") {
        None | Some(Value::Null) => None,
        Some(r) => Some(Rule::from_json(r).map_err(|e| ApiError::bad_request("invalid_rule", e))?),
    };
    let settings = store::Settings { rule, enabled: flag("enabled")?, critical: flag("critical")?, store_keys: flag("store_keys")? };
    let tenant = access.project.tenant_id;
    let mut tx = state.db.tenant_tx(tenant).await?;
    let result = store::put(&mut tx, tenant, access.project.id, &name, &settings, Utc::now()).await?;
    match result {
        store::Put::NotFound => return Err(ApiError::not_found("outcome")),
        store::Put::TooMany => {
            return Err(ApiError::bad_request(
                "too_many_outcomes",
                format!("a project has at most {} rules and {} expectations", outcome::MAX_RULES_PER_PROJECT, outcome::MAX_EXPECTATIONS_PER_PROJECT),
            ));
        }
        store::Put::DeclaredBySdk => {
            return Err(ApiError::bad_request("declared_by_sdk", "the app declares this expectation with expect(); a rule needs a name of its own"));
        }
        store::Put::Created | store::Put::Updated => {}
    }
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    state.db.audit(tenant, Some(access.project.id), &access.actor, "project.outcome.update", None, json!({ "outcome": name, "body": body })).await?;
    let ctx = ReadCtx::new(&state.db, &access.project);
    let mut env = detail_envelope(&ctx, &name, &Params::default()).await?;
    env.data["result"] = json!(if result == store::Put::Created { "created" } else { "updated" });
    env.warnings
        .push("Workers pick a rule change up within 30 s. Events already processed are not matched again: a rule counts from now on (no backfill).".into());
    Ok(env.into_json())
}

//! Noise and budget controls (docs/adr/0041): mute an issue, sample an issue, digest / quiet
//! hours per alert rule, the project event budget. Every write answers the value it replaced and
//! the one call that restores it (`previous`, `undo`), and is kept in `noise_settings_history`.
//! The contract is `docs/protocol/noise-controls-v1.md`.

use argus_domain::noise::{BudgetPeriod, DeliverySpec, EventBudget, MuteSpec, SamplingSpec, class_table};
use argus_storage_postgres::noise::{self as store, Change};
use argus_storage_postgres::quota as quota_store;
use argus_storage_postgres::{StorageError, Tx};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::SharedState;
use crate::auth::{self, Access};
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, load_issue};
use crate::quota::IngestSettings;

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/issues/{issue}/mute", get(get_mute).put(put_mute).delete(delete_mute))
        .route("/projects/{project}/issues/{issue}/sampling", get(get_sampling).put(put_sampling).delete(delete_sampling))
        .route("/projects/{project}/alert-rules/{rule_id}/delivery", get(get_delivery).put(put_delivery))
        .route("/projects/{project}/settings/event-budget", get(get_budget).put(put_budget))
}

fn commit_error(e: argus_storage_postgres::sqlx::Error) -> ApiError {
    StorageError::from(e).into()
}

/// The one call that restores `previous` on `path` (below `/api/v1`).
fn undo(path: &str, previous: &Value) -> Value {
    if previous.is_null() { json!({ "method": "DELETE", "path": path, "body": null }) } else { json!({ "method": "PUT", "path": path, "body": previous }) }
}

/// For a setting that always has a value (a rule's delivery, the budget): `PUT` with `previous`.
fn undo_put(path: &str, previous: &Value) -> Value {
    json!({ "method": "PUT", "path": path, "body": previous })
}

struct Write<'a> {
    access: &'a Access,
    control: &'a str,
    target: String,
    previous: Value,
    value: Value,
}

/// History row + audit entry of one change, in the change's transaction (history) and after it
/// (audit, like every settings route).
async fn record(tx: &mut Tx, w: &Write<'_>) -> ApiResult<()> {
    let p = &w.access.project;
    store::record(
        tx,
        p.tenant_id,
        p.id,
        &Change {
            control: w.control,
            target: &w.target,
            actor: &w.access.actor,
            cause: "user",
            previous: (!w.previous.is_null()).then_some(&w.previous),
            value: (!w.value.is_null()).then_some(&w.value),
            note: None,
        },
    )
    .await?;
    Ok(())
}

async fn audit(state: &SharedState, w: &Write<'_>) -> ApiResult<()> {
    let p = &w.access.project;
    state
        .db
        .audit(
            p.tenant_id,
            Some(p.id),
            &w.access.actor,
            &format!("noise.{}.update", w.control),
            Some(&w.target),
            json!({ "previous": w.previous, "value": w.value }),
        )
        .await?;
    Ok(())
}

fn issue_path(slug: &str, issue: Uuid, what: &str) -> String {
    format!("projects/{slug}/issues/{issue}/{what}")
}

// ---------------------------------------------------------------------------------------------
// Mute
// ---------------------------------------------------------------------------------------------

async fn get_mute(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let mute = store::get_mute(&mut tx, access.project.id, issue_id).await?;
    let history = store::history(&mut tx, access.project.id, "issue_mute", &issue_id.to_string()).await?;
    let mut env =
        Envelope::new(json!({ "issue_id": issue_id, "muted": mute.is_some(), "mute": mute.as_ref().map(store::StoredMute::to_json), "history": history }));
    env.evidence_refs.push(format!("issue:{issue_id}"));
    if mute.is_some() {
        env.warnings.push(
            "A muted issue only stops alerting: its events are stored and it still counts for release health, regressions, priority and people affected."
                .into(),
        );
    }
    Ok(env.into_json())
}

async fn put_mute(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let spec = MuteSpec::from_body(&body, Utc::now()).map_err(|e| ApiError::bad_request("invalid_mute", e))?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let (stored, previous) = store::set_mute(&mut tx, access.project.tenant_id, access.project.id, issue_id, &spec, &access.actor).await?;
    let previous = previous.as_ref().map_or(Value::Null, store::StoredMute::body);
    let w = Write { access: &access, control: "issue_mute", target: issue_id.to_string(), previous: previous.clone(), value: stored.body() };
    record(&mut tx, &w).await?;
    tx.commit().await.map_err(commit_error)?;
    audit(&state, &w).await?;
    let path = issue_path(&access.project.slug, issue_id, "mute");
    let mut env = Envelope::new(json!({ "issue_id": issue_id, "mute": stored.to_json(), "previous": previous, "undo": undo(&path, &previous) }));
    env.evidence_refs.push(format!("issue:{issue_id}"));
    env.warnings.push(stored.spec.lifts_when(stored.people_at_mute));
    Ok(env.into_json())
}

async fn delete_mute(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let previous = store::delete_mute(&mut tx, access.project.id, issue_id).await?.as_ref().map_or(Value::Null, store::StoredMute::body);
    let w = Write { access: &access, control: "issue_mute", target: issue_id.to_string(), previous: previous.clone(), value: Value::Null };
    if !previous.is_null() {
        record(&mut tx, &w).await?;
    }
    tx.commit().await.map_err(commit_error)?;
    if !previous.is_null() {
        audit(&state, &w).await?;
    }
    let path = issue_path(&access.project.slug, issue_id, "mute");
    Ok(Envelope::new(json!({ "issue_id": issue_id, "mute": null, "previous": previous, "undo": undo(&path, &previous) })).into_json())
}

// ---------------------------------------------------------------------------------------------
// Per-issue sampling
// ---------------------------------------------------------------------------------------------

async fn get_sampling(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let sampling = store::get_sampling(&mut tx, access.project.id, issue_id).await?;
    let counts = store::sampled_counts(&mut tx, access.project.id, issue_id, 48).await?;
    let history = store::history(&mut tx, access.project.id, "issue_sampling", &issue_id.to_string()).await?;
    let mut env =
        Envelope::new(json!({ "issue_id": issue_id, "sampling": sampling.as_ref().map(store::StoredSampling::to_json), "counts": counts, "history": history }));
    env.evidence_refs.push(format!("issue:{issue_id}"));
    env.coverage = json!({ "hours": "the newest 48 UTC hours of receipt with a count", "people_sampled": "distinct subjects of the occurrences whose full event was not kept; they are included in the issue's people count" });
    Ok(env.into_json())
}

async fn put_sampling(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let spec = SamplingSpec::from_body(&body).map_err(|e| ApiError::bad_request("invalid_sampling", e))?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let (stored, previous) = store::set_sampling(&mut tx, access.project.tenant_id, access.project.id, issue_id, &spec, &access.actor).await?;
    let previous = previous.as_ref().map_or(Value::Null, store::StoredSampling::body);
    let w = Write { access: &access, control: "issue_sampling", target: issue_id.to_string(), previous: previous.clone(), value: stored.body() };
    record(&mut tx, &w).await?;
    tx.commit().await.map_err(commit_error)?;
    audit(&state, &w).await?;
    let path = issue_path(&access.project.slug, issue_id, "sampling");
    let mut env = Envelope::new(json!({ "issue_id": issue_id, "sampling": stored.to_json(), "previous": previous, "undo": undo(&path, &previous) }));
    env.warnings.push(format!(
        "From now on the first {} events of this issue per hour are kept whole; the others are counted with their time, release and person, so counts stay exact, but their details are not stored. The event that opens or brings back the issue is always kept.",
        spec.keep_per_hour
    ));
    Ok(env.into_json())
}

async fn delete_sampling(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let previous = store::delete_sampling(&mut tx, access.project.id, issue_id).await?.as_ref().map_or(Value::Null, store::StoredSampling::body);
    let w = Write { access: &access, control: "issue_sampling", target: issue_id.to_string(), previous: previous.clone(), value: Value::Null };
    if !previous.is_null() {
        record(&mut tx, &w).await?;
    }
    tx.commit().await.map_err(commit_error)?;
    if !previous.is_null() {
        audit(&state, &w).await?;
    }
    let path = issue_path(&access.project.slug, issue_id, "sampling");
    Ok(Envelope::new(json!({ "issue_id": issue_id, "sampling": null, "previous": previous, "undo": undo(&path, &previous) })).into_json())
}

// ---------------------------------------------------------------------------------------------
// Alert rule delivery: digest / quiet hours
// ---------------------------------------------------------------------------------------------

fn rule_id_of(raw: &str) -> ApiResult<Uuid> {
    Uuid::parse_str(raw).map_err(|_| ApiError::not_found("alert rule"))
}

async fn get_delivery(State(state): State<SharedState>, Path((project, rule)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let rule_id = rule_id_of(&rule)?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let spec = store::get_delivery(&mut tx, access.project.id, rule_id).await?.ok_or_else(|| ApiError::not_found("alert rule"))?;
    let held = store::held_summary(&mut tx, access.project.id, rule_id).await?;
    let history = store::history(&mut tx, access.project.id, "rule_delivery", &rule_id.to_string()).await?;
    Ok(Envelope::new(json!({ "rule_id": rule_id, "delivery": spec, "held": held, "history": history })).into_json())
}

async fn put_delivery(
    State(state): State<SharedState>,
    Path((project, rule)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let rule_id = rule_id_of(&rule)?;
    let spec = DeliverySpec::from_body(&body).map_err(|e| ApiError::bad_request("invalid_delivery", e))?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    if let Some(q) = &spec.quiet_hours
        && !store::timezone_known(&mut tx, &q.timezone).await?
    {
        return Err(ApiError::bad_request("invalid_delivery", format!("quiet_hours.timezone {:?} is not known to the database", q.timezone)));
    }
    let previous = store::set_delivery(&mut tx, access.project.id, rule_id, &spec).await?.ok_or_else(|| ApiError::not_found("alert rule"))?;
    let previous = serde_json::to_value(&previous).map_err(StorageError::from)?;
    let value = serde_json::to_value(&spec).map_err(StorageError::from)?;
    let w = Write { access: &access, control: "rule_delivery", target: rule_id.to_string(), previous: previous.clone(), value };
    record(&mut tx, &w).await?;
    let held = store::held_summary(&mut tx, access.project.id, rule_id).await?;
    tx.commit().await.map_err(commit_error)?;
    audit(&state, &w).await?;
    let path = format!("projects/{}/alert-rules/{rule_id}/delivery", access.project.slug);
    let mut env = Envelope::new(json!({ "rule_id": rule_id, "delivery": spec, "held": held, "previous": previous, "undo": undo_put(&path, &previous) }));
    if spec.is_off() && held["count"].as_i64().unwrap_or(0) > 0 {
        env.warnings.push("Alerts already held still go out as one digest when their window ends.".into());
    }
    Ok(env.into_json())
}

// ---------------------------------------------------------------------------------------------
// Event budget
// ---------------------------------------------------------------------------------------------

async fn stored_ingest(tx: &mut Tx, project_id: Uuid) -> ApiResult<IngestSettings> {
    let stored = quota_store::get_ingest_settings(tx, project_id).await?;
    Ok(match stored {
        None => IngestSettings::default(),
        Some(v) => serde_json::from_value::<IngestSettings>(v).map_err(|e| {
            ApiError::new(
                axum::http::StatusCode::CONFLICT,
                "unreadable_settings",
                format!("the stored ingest settings are unreadable ({e}); replace them with PUT …/settings/ingest first"),
            )
        })?,
    })
}

async fn budget_answer(state: &SharedState, tx: &mut Tx, project_id: Uuid, budget: Option<&EventBudget>) -> ApiResult<Value> {
    let now = Utc::now();
    let usage = match budget {
        Some(b) => {
            let (start, end) = b.period.bounds(now);
            let events = store::usage(tx, project_id, b.period.as_str(), start).await?;
            let fraction = events as f64 / b.max_events as f64;
            json!({ "period_start": start, "period_end": end, "events": events, "fraction": (fraction * 1000.0).round() / 1000.0,
                    "stage": b.stage(events.max(0) as u64).as_str() })
        }
        None => Value::Null,
    };
    let since = budget.map_or_else(|| BudgetPeriod::Day.bounds(now).0, |b| b.period.bounds(now).0);
    let dropped = store::budget_drops_since(tx, project_id, since).await?;
    let history = store::history(tx, project_id, "event_budget", "").await?;
    let _ = state;
    Ok(json!({ "budget": budget, "usage": usage, "classes": class_table(), "dropped_in_period": dropped, "history": history }))
}

async fn get_budget(State(state): State<SharedState>, Path(project): Path<String>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let flush_warning = crate::query::flush_drop_counters(&state).await;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let settings = stored_ingest(&mut tx, access.project.id).await?;
    let data = budget_answer(&state, &mut tx, access.project.id, settings.event_budget.as_ref()).await?;
    let mut env = Envelope::new(data);
    env.coverage = json!({ "period": "UTC calendar day or month", "counted": "events stored (canary events never count)",
                           "enforcement": "per server process with the stored usage re-read every 30 s; other processes' newest counts lag by up to 10 s" });
    env.warnings.extend(flush_warning);
    Ok(env.into_json())
}

async fn put_budget(State(state): State<SharedState>, Path(project): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let budget = EventBudget::from_body(&body).map_err(|e| ApiError::bad_request("invalid_budget", e))?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let mut settings = stored_ingest(&mut tx, access.project.id).await?;
    let previous = serde_json::to_value(settings.event_budget).map_err(StorageError::from)?;
    settings.event_budget = budget;
    settings.validate().map_err(|e| ApiError::bad_request("invalid_budget", e))?;
    let stored = serde_json::to_value(&settings).map_err(StorageError::from)?;
    // Through the ingest settings, so their history (docs/adr/0029) has every version too.
    quota_store::set_ingest_settings(&mut tx, access.project.id, &stored).await?;
    let value = serde_json::to_value(budget).map_err(StorageError::from)?;
    let w = Write { access: &access, control: "event_budget", target: String::new(), previous: previous.clone(), value };
    record(&mut tx, &w).await?;
    let mut data = budget_answer(&state, &mut tx, access.project.id, budget.as_ref()).await?;
    tx.commit().await.map_err(commit_error)?;
    state.quota.invalidate(access.project.id);
    audit(&state, &w).await?;
    let path = format!("projects/{}/settings/event-budget", access.project.slug);
    data["previous"] = previous.clone();
    data["undo"] = undo_put(&path, &previous);
    let mut env = Envelope::new(data);
    if budget.is_some() {
        env.warnings.push("From 80 % of the budget network, navigation, lifecycle and debug events are dropped; at 100 % also domain events and spans. Errors, crashes and sessions are always kept. Every drop is counted.".into());
    }
    Ok(env.into_json())
}

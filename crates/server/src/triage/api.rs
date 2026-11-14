//! HTTP side of the triage agent: project settings, the result of an issue, a manual run.
//! The MCP tool `get_issue_triage` is a GET on the result endpoint, like every other MCP tool.

use argus_storage_postgres::Tx;
use argus_storage_postgres::triage::{self as store, BudgetStatus, Requested};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{DEFAULT_MODEL, MAX_ROUNDS, PRICES_AS_OF, TRIGGERS, TriageSettings, output};
use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, UNTRUSTED_NOTICE, load_issue};

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/settings/triage", get(get_settings).put(put_settings))
        .route("/projects/{project}/issues/{issue}/triage", get(get_triage).post(request_triage))
}

const HYPOTHESIS_NOTICE: &str = "Hypotheses are model output. Argus checked only that every cited reference was returned to the model during the run; it did not check that a reference supports the claim. Nothing here is an established root cause: that needs a reproduction, a failing test, or data that excludes the alternatives.";

fn commit_error(e: argus_storage_postgres::sqlx::Error) -> ApiError {
    argus_storage_postgres::StorageError::from(e).into()
}

/// Month-to-date spend against the cap. Money in micro-USD (1e-6 USD) and, for people, USD.
pub fn budget_view(settings: &TriageSettings, status: &BudgetStatus) -> Value {
    let cap = settings.budget_micro_usd();
    let remaining = (cap - status.spent_micro_usd - status.reserved_micro_usd).max(0);
    let usd = |micro: i64| (micro as f64 / 10_000.0).round() / 100.0;
    json!({
        "month": status.month,
        "period": "calendar month, UTC",
        "cap_usd_cents": settings.monthly_budget_usd_cents,
        "cap_micro_usd": cap,
        "spent_micro_usd": status.spent_micro_usd,
        "reserved_micro_usd": status.reserved_micro_usd,
        "remaining_micro_usd": remaining,
        "spent_usd": usd(status.spent_micro_usd),
        "remaining_usd": usd(remaining),
        "model_calls": status.model_calls,
        "exhausted": remaining == 0,
    })
}

async fn load_settings(tx: &mut Tx, project_id: Uuid) -> ApiResult<(TriageSettings, Option<String>)> {
    Ok(match TriageSettings::from_stored(store::get_settings(tx, project_id).await?) {
        Ok(s) => (s, None),
        Err(e) => (TriageSettings::default(), Some(e)),
    })
}

async fn settings_envelope(state: &SharedState, tx: &mut Tx, project_id: Uuid, settings: &TriageSettings) -> ApiResult<Envelope> {
    let available = &state.config.triage;
    let status = store::budget_status(tx, project_id, store::month_of(chrono::Utc::now())).await?;
    let mut env = Envelope::new(json!({
        "settings": settings,
        "available": available.provider_configured,
        "provider": "anthropic",
        "default_model": DEFAULT_MODEL,
        "priced_models": available.prices.models(),
        "prices_as_of": PRICES_AS_OF,
        "limits": { "max_rounds": MAX_ROUNDS, "triggers": TRIGGERS, "max_monthly_budget_usd_cents": super::MAX_BUDGET_USD_CENTS },
        "budget": budget_view(settings, &status),
    }));
    if !available.provider_configured {
        env.warnings.push("Triage is unavailable on this server: no provider key is configured (ARGUS_TRIAGE_ANTHROPIC_API_KEY). It cannot be enabled.".into());
    }
    if settings.enabled {
        env.warnings.push("When enabled, evidence of this project (scrubbed events, stack frames, timelines, release and impact data of the issue under triage) is sent to the model provider.".into());
    }
    Ok(env)
}

async fn get_settings(State(state): State<SharedState>, Path(project): Path<String>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (settings, unreadable) = load_settings(&mut tx, access.project.id).await?;
    let mut env = settings_envelope(&state, &mut tx, access.project.id, &settings).await?;
    if let Some(e) = unreadable {
        env.warnings.push(format!("Stored settings are unreadable ({e}); triage is treated as disabled until they are replaced."));
    }
    Ok(env.into_json())
}

/// Replaces the project's triage settings as a whole (`{}` = off, defaults).
async fn put_settings(State(state): State<SharedState>, Path(project): Path<String>, headers: HeaderMap, Json(body): Json<Value>) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let settings = TriageSettings::from_body(&body).map_err(|e| ApiError::bad_request("invalid_settings", e))?;
    let available = &state.config.triage;
    if settings.enabled && !available.provider_configured {
        return Err(ApiError::bad_request(
            "triage_not_configured",
            "triage cannot be enabled: no model provider key is configured on this server (set ARGUS_TRIAGE_ANTHROPIC_API_KEY for server and worker)",
        ));
    }
    // Every model the setting accepts has a price (docs/adr/0041 §5): an unknown id is refused
    // whether triage is on or off, so it can never be switched on later with a wrong price.
    if available.prices.get(&settings.model).is_none() {
        return Err(ApiError::bad_request(
            "unknown_model_price",
            format!(
                "model {:?} has no price on this server, so its monthly budget could not be enforced. Priced models: {}. Add a price with ARGUS_TRIAGE_PRICES.",
                settings.model,
                available.prices.models().join(", ")
            ),
        ));
    }
    let stored = serde_json::to_value(&settings).map_err(argus_storage_postgres::StorageError::from)?;
    let tenant = access.project.tenant_id;
    let mut tx = state.db.tenant_tx(tenant).await?;
    let previous = store::get_settings(&mut tx, access.project.id).await?.unwrap_or(Value::Null);
    store::set_settings(&mut tx, access.project.id, &stored).await?;
    argus_storage_postgres::noise::record(
        &mut tx,
        tenant,
        access.project.id,
        &argus_storage_postgres::noise::Change {
            control: "triage",
            target: "",
            actor: &access.actor,
            cause: "user",
            previous: (!previous.is_null()).then_some(&previous),
            value: Some(&stored),
            note: None,
        },
    )
    .await?;
    let mut env = settings_envelope(&state, &mut tx, access.project.id, &settings).await?;
    tx.commit().await.map_err(commit_error)?;
    state.db.audit(tenant, Some(access.project.id), &access.actor, "project.triage_settings.update", None, json!({ "settings": stored })).await?;
    // `{}` restores the defaults (off) when nothing was stored before.
    let restore = if previous.is_null() { json!({}) } else { previous.clone() };
    env.data["previous"] = previous;
    env.data["undo"] = json!({ "method": "PUT", "path": format!("projects/{}/settings/triage", access.project.slug), "body": restore });
    Ok(env.into_json())
}

/// The short form embedded in the issue detail and the investigation bundle.
pub(crate) async fn issue_summary(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> ApiResult<Value> {
    let Some((run, result)) = store::latest_result(tx, project_id, issue_id).await? else { return Ok(Value::Null) };
    let Ok(doc) = output::read_document(&result) else { return Ok(Value::Null) };
    let top = &doc["hypotheses"][0];
    Ok(json!({
        "run_id": run["run_id"],
        "outcome": doc["outcome"],
        "status": doc["status"],
        "generated_at": doc["generated_at"],
        "model": run["model"],
        "hypotheses": doc["hypotheses"].as_array().map(Vec::len).unwrap_or(0),
        "top_hypothesis": if top.is_object() {
            json!({ "statement": top["statement"], "confidence": top["confidence"], "supporting_evidence": top["supporting_evidence"] })
        } else {
            Value::Null
        },
        "no_hypothesis_reason": doc["no_hypothesis_reason"],
        "detail": format!("issues/{issue_id}/triage"),
        "note": "Model-generated hypotheses, not an established root cause.",
    }))
}

fn cited_refs(doc: &Value, refs: &mut Vec<String>) {
    for h in doc["hypotheses"].as_array().into_iter().flatten() {
        for key in ["supporting_evidence", "contradicting_evidence"] {
            refs.extend(h[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string));
        }
    }
}

async fn get_triage(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let project_id = access.project.id;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, project_id, &issue).await?;
    let (settings, unreadable) = load_settings(&mut tx, project_id).await?;
    let mut runs = store::list_runs(&mut tx, project_id, issue_id, store::MAX_LISTED_RUNS + 1).await?;
    let truncated = runs.len() as i64 > store::MAX_LISTED_RUNS;
    runs.truncate(store::MAX_LISTED_RUNS as usize);
    let latest = store::latest_result(&mut tx, project_id, issue_id).await?;
    let status = store::budget_status(&mut tx, project_id, store::month_of(chrono::Utc::now())).await?;

    let mut env = Envelope::new(Value::Null);
    env.evidence_refs.push(format!("issue:{issue_id}"));
    let (mut result, mut result_run) = (Value::Null, Value::Null);
    if let Some((run, stored)) = latest {
        match output::read_document(&stored) {
            Ok(doc) => {
                cited_refs(&doc, &mut env.evidence_refs);
                result = doc;
                result_run = run;
            }
            Err(e) => env.warnings.push(format!("The stored result cannot be shown: {e}.")),
        }
    }
    let newest = runs.first().cloned().unwrap_or(Value::Null);
    match newest["state"].as_str() {
        Some("queued") | Some("running") => {
            env.warnings.push("A triage run for this issue is in progress; the result shown (if any) is from an earlier run.".into())
        }
        Some("finished") if newest["run_id"] != result_run["run_id"] => env.warnings.push(format!(
            "The newest run did not produce a result ({}): {}",
            newest["outcome"].as_str().unwrap_or("unknown"),
            newest["reason"].as_str().unwrap_or("no reason recorded")
        )),
        _ => {}
    }
    if runs.is_empty() {
        env.warnings.push(
            if settings.enabled {
                "No triage run exists for this issue yet."
            } else {
                "Triage is disabled for this project; nothing runs until a project admin enables it."
            }
            .into(),
        );
    }
    if let Some(e) = unreadable {
        env.warnings.push(format!("Stored triage settings are unreadable ({e}); triage is treated as disabled."));
    }
    if !result.is_null() {
        env.warnings.push(HYPOTHESIS_NOTICE.into());
        env.warnings.push(UNTRUSTED_NOTICE.into());
    }
    let automatic_run = store::automatic_run_of_group(&mut tx, project_id, issue_id).await?;
    env.data = json!({
        "issue_id": issue_id,
        "automatic_run": automatic_run,
        "enabled": settings.enabled,
        "available": state.config.triage.provider_configured,
        "result": result,
        "result_run": result_run,
        "latest_run": newest,
        "runs": runs,
        "budget": budget_view(&settings, &status),
    });
    env.truncated = truncated;
    env.coverage = json!({
        "result_schema_version": output::RESULT_SCHEMA_VERSION,
        "runs_listed": env.data["runs"].as_array().map(Vec::len).unwrap_or(0),
        "evidence_refs": "the issue and every reference the stored hypotheses cite; each was returned to the model during the run",
        "cost_unit": "micro-USD (1e-6 USD), priced from the provider's reported token usage",
    });
    Ok(env.into_json())
}

/// Requests a run by hand. The budget is not checked here: the worker reserves before every
/// model call, and a run that does not fit ends as `budget_exhausted` with the numbers.
async fn request_triage(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let (tenant, project_id) = (access.project.tenant_id, access.project.id);
    let mut tx = state.db.tenant_tx(tenant).await?;
    let (_, issue_id) = load_issue(&mut tx, project_id, &issue).await?;
    let (settings, _) = load_settings(&mut tx, project_id).await?;
    if !settings.enabled {
        return Err(ApiError::new(StatusCode::CONFLICT, "triage_disabled", "triage is disabled for this project; enable it in settings/triage first"));
    }
    if !state.config.triage.provider_configured {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "triage_not_configured",
            "no model provider key is configured on this server (ARGUS_TRIAGE_ANTHROPIC_API_KEY)",
        ));
    }
    let requested = store::request_run(&mut tx, tenant, project_id, issue_id, "manual", &access.actor, None).await?;
    let status = store::budget_status(&mut tx, project_id, store::month_of(chrono::Utc::now())).await?;
    tx.commit().await.map_err(commit_error)?;
    let already_active = matches!(requested, Requested::AlreadyActive(_));
    if !already_active {
        state
            .db
            .audit(tenant, Some(project_id), &access.actor, "triage.run_requested", Some(&issue_id.to_string()), json!({ "run_id": requested.run_id() }))
            .await?;
    }
    let budget = budget_view(&settings, &status);
    let mut env =
        Envelope::new(json!({ "run_id": requested.run_id(), "issue_id": issue_id, "state": "queued", "already_active": already_active, "budget": budget }));
    env.evidence_refs.push(format!("issue:{issue_id}"));
    if already_active {
        env.warnings.push("A run for this issue is already queued or running; no second run was started.".into());
    }
    if env.data["budget"]["exhausted"] == true {
        env.warnings.push("The monthly budget is used up: the run will end as budget_exhausted without calling the model.".into());
    }
    env.warnings.push("The run is asynchronous: read the result from GET …/issues/{issue}/triage.".into());
    Ok((StatusCode::ACCEPTED, env.into_json()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_view_never_reports_negative_room() {
        let settings = TriageSettings { enabled: true, monthly_budget_usd_cents: 500, ..Default::default() };
        let month = chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        let v = budget_view(&settings, &BudgetStatus { month, spent_micro_usd: 1_234_567, reserved_micro_usd: 260_000, model_calls: 7 });
        assert_eq!(v["cap_micro_usd"], 5_000_000);
        assert_eq!(v["remaining_micro_usd"], 3_505_433);
        assert_eq!(v["spent_usd"], 1.23);
        assert_eq!(v["exhausted"], false);
        let over = budget_view(&settings, &BudgetStatus { month, spent_micro_usd: 5_000_001, reserved_micro_usd: 0, model_calls: 9 });
        assert_eq!((over["remaining_micro_usd"].as_i64(), over["exhausted"].as_bool()), (Some(0), Some(true)));
    }
}

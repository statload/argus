//! A project's reproduction map (`PUT …/settings/repro`, docs/adr/0036): what Argus cannot
//! record and a test needs — the base URL, and for each step key of a recipe (`navigate:/listings/:id`,
//! `request:GET /api/listings/:id`, `action:example.loaded`, `operation:offer.submit`, …) the
//! line of Playwright code that performs it in this app, plus how the failure is asserted. With
//! it, a recipe's test skeleton becomes a runnable test; without it, it stays pseudocode with TODOs.
//!
//! The code lines are the project admin's own text, inserted verbatim into generated code that the
//! project runs against its own app. They are bounded (one line each) and never executed by Argus.

use argus_storage_postgres::Tx;
use axum::extract::{Path, State};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::Envelope;

pub const MAX_ACTIONS: usize = 200;
const MAX_KEY: usize = 200;
const MAX_CODE: usize = 500;
const FIELDS: &[&str] = &["base_url", "actions", "failure_assertion"];

pub fn router() -> Router<SharedState> {
    Router::new().route("/projects/{project}/settings/repro", get(get_map).put(put_map))
}

fn one_line(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.chars().any(|c| c.is_control())
}

/// Checks a body and returns the stored form. Unknown fields are refused.
pub fn validate(body: &Value) -> Result<Value, String> {
    let obj = body.as_object().ok_or("body must be a JSON object")?;
    if let Some(unknown) = obj.keys().find(|k| !FIELDS.contains(&k.as_str())) {
        return Err(format!("unknown field {unknown:?} (allowed: {})", FIELDS.join(", ")));
    }
    let base_url = match obj.get("base_url") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(u)) if (u.starts_with("https://") || u.starts_with("http://")) && one_line(u, 300) && !u.contains(['\'', '"', '`', '\\', ' ']) => {
            json!(u.trim_end_matches('/'))
        }
        Some(_) => return Err("base_url must be an http(s) URL of at most 300 characters without quotes or spaces".into()),
    };
    let mut actions = Map::new();
    match obj.get("actions") {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            if m.len() > MAX_ACTIONS {
                return Err(format!("at most {MAX_ACTIONS} actions"));
            }
            for (key, code) in m {
                if key.is_empty() || !one_line(key, MAX_KEY) || !key.contains(':') {
                    return Err(format!(
                        "action key {key:?} must be a recipe step key such as \"navigate:/listings/:id\" (one line, at most {MAX_KEY} characters)"
                    ));
                }
                match code {
                    // Empty: the step happens by itself (an event the app records on load).
                    Value::String(c) if one_line(c, MAX_CODE) => {
                        actions.insert(key.clone(), json!(c.trim()));
                    }
                    _ => return Err(format!("the code of {key:?} must be one line of at most {MAX_CODE} characters (\"\" for a step that happens by itself)")),
                }
            }
        }
        Some(_) => return Err("actions must be an object { step key: code line }".into()),
    }
    let failure_assertion = match obj.get("failure_assertion") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(c)) if !c.trim().is_empty() && one_line(c, MAX_CODE) => json!(c.trim()),
        Some(_) => return Err(format!("failure_assertion must be one line of at most {MAX_CODE} characters")),
    };
    Ok(json!({ "base_url": base_url, "actions": actions, "failure_assertion": failure_assertion }))
}

pub async fn load(tx: &mut Tx, project_id: Uuid) -> ApiResult<Option<Value>> {
    Ok(argus_storage_postgres::coverage::repro_map(tx, project_id).await?)
}

fn envelope(map: Value) -> Envelope {
    let mut env = Envelope::new(map);
    env.warnings.push(
        "The code lines are inserted verbatim into the test skeleton of every recipe of this project; Argus never runs them. A generated test proves a reproduction only when it passes against your app.".into(),
    );
    env.coverage = json!({ "max_actions": MAX_ACTIONS, "max_code_chars": MAX_CODE,
                           "keys": "recipe step keys: steps[].key of GET …/issues/{issue}/repro (navigate:<route>, request:<METHOD> <route>, action:<event name>, operation:<name>, network:offline|online)" });
    env
}

async fn get_map(State(state): State<SharedState>, Path(project): Path<String>, headers: axum::http::HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let map = load(&mut tx, access.project.id).await?.unwrap_or_else(|| json!({ "base_url": null, "actions": {}, "failure_assertion": null }));
    Ok(envelope(map).into_json())
}

async fn put_map(
    State(state): State<SharedState>,
    Path(project): Path<String>,
    headers: axum::http::HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let stored = validate(&body).map_err(|e| ApiError::bad_request("invalid_settings", e))?;
    let tenant = access.project.tenant_id;
    let mut tx = state.db.tenant_tx(tenant).await?;
    argus_storage_postgres::coverage::set_repro_map(&mut tx, access.project.id, &stored).await?;
    tx.commit().await.map_err(|e| ApiError::from(argus_storage_postgres::StorageError::from(e)))?;
    let keys: Vec<&String> = stored["actions"].as_object().map(|m| m.keys().collect()).unwrap_or_default();
    state
        .db
        .audit(
            tenant,
            Some(access.project.id),
            &access.actor,
            "project.repro_settings.update",
            None,
            json!({ "base_url": stored["base_url"], "action_keys": keys }),
        )
        .await?;
    Ok(envelope(stored).into_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_map_is_one_line_per_step_key_and_nothing_else() {
        let ok = validate(&json!({ "base_url": "http://127.0.0.1:5173/", "actions": { "navigate:/listings/:id": "await page.click('#navigate');", "action:example.loaded": "" },
                                   "failure_assertion": "assert.ok(true)" }))
        .unwrap();
        assert_eq!(ok["base_url"], "http://127.0.0.1:5173");
        assert_eq!(ok["actions"]["action:example.loaded"], "");
        for bad in [
            json!({ "base_url": "javascript:alert(1)" }),
            json!({ "base_url": "http://x/'+process.exit()+'" }),
            json!({ "actions": { "no-colon": "x" } }),
            json!({ "actions": { "navigate:/": "line one\nline two" } }),
            json!({ "actions": { "navigate:/": 7 } }),
            json!({ "failure_assertion": "" }),
            json!({ "steps": {} }),
        ] {
            assert!(validate(&bad).is_err(), "{bad}");
        }
    }
}

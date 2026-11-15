//! Reproduction runs (docs/adr/0040): the generated tests, what a run observed, and the verdict.
//!
//! Argus never runs a test. A runner the project operates (`argus repro run`, CI, the fix runner)
//! drives the generated test against a build and reports what it saw; the server then groups the
//! observed failure exactly as an occurrence would be — the same validation and scrubbing as
//! ingest, the same symbolication against the project's artifacts, the issue's own grouping
//! version — and compares fingerprints. "The same failure" has that one definition:
//!
//! * `reproduced`: an observed failure has this issue's fingerprint;
//! * `failed_differently`: the run failed, with another failure (another issue's, a new one) or none;
//! * `passed`: the failure did not occur;
//! * `blocked`: a step could not be carried out (selector, fixture, sign-in, runner), or the
//!   observed failure cannot be compared (its frames could not be symbolicated for the build).
//!
//! Only `reproduced` is ever presented as a reproduction. A "run again" from the dashboard is a
//! queued request naming an allow-listed origin; the runner picks it up. The server never
//! connects to that origin.

use argus_domain::fingerprint::{self, Hints};
use argus_storage_postgres::repro_runs::{self, NewRun};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{api, generate, settings};
use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, load_issue};

/// Observed failures compared per run.
pub const MAX_OBSERVED: usize = 10;
/// Half-second rounds a report waits for the worker to group a backend error of the run's traces.
const BACKEND_WAIT_ROUNDS: usize = 30;
const BLOCK_REASONS: &[&str] = &["selector", "fixture", "auth", "runner", "symbols", "path", "backend_unobserved"];

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/issues/{issue}/repro/tests", get(tests))
        .route("/projects/{project}/issues/{issue}/repro/runs", get(list_runs).post(report_run))
        .route("/projects/{project}/issues/{issue}/repro/run-requests", post(request_run))
        .route("/projects/{project}/repro/run-requests", get(queued_runs))
}

/// Who may report a run or read the runner's queue: the two calls a CI runner makes besides
/// fetching the tests. A fix or admin key or a dashboard writer, as for a fix-attempt report, and
/// the project's upload key — the build pipeline's one secret (docs/adr/0038 §6); the split
/// deployment serves these routes on the ingest hostname as `pipeline` (deploy/routes.tsv).
async fn authorize_runner(state: &SharedState, headers: &HeaderMap, project: &str) -> ApiResult<auth::Access> {
    auth::authorize_pipeline(state, headers, project, auth::Pipeline::ReportFix).await
}

/// Who may fetch the generated tests: whoever may read the project (read key, dashboard session),
/// and the pipeline's upload key, for the runner's third call.
async fn authorize_test_fetch(state: &SharedState, headers: &HeaderMap, project: &str) -> ApiResult<auth::Access> {
    auth::authorize_pipeline(state, headers, project, auth::Pipeline::Proof).await
}

// ------------------------------------------------------------------------------- generation

#[derive(serde::Deserialize, Default)]
struct TestsParams {
    /// Generate from this failing session of the issue instead of the one the recipe picks.
    session: Option<String>,
}

async fn tests(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    axum::extract::Query(p): axum::extract::Query<TestsParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = authorize_test_fetch(&state, &headers, &project).await?;
    let ctx = ReadCtx::of(&state, &access).await;
    let env = api::issue_envelope(&ctx, &issue, p.session.as_deref()).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let map = settings::load(&mut tx, access.project.id).await?;
    let generated = generate::tests(&env.data, map.as_ref());
    let digest = test_digest(&generated.files);
    let mut out = Envelope::new(json!({ "manifest": generated.manifest, "files": generated.files, "test_sha256": digest,
                                        "untrusted": { "notice": generate::UNTRUSTED_NOTICE, "fields": ["files[].text", "manifest"] } }));
    out.evidence_refs = env.evidence_refs.clone();
    out.warnings.push("Generated from recorded events; Argus has not run these files. A failure counts as reproduced only when `argus repro run` (or the fix runner) reports a run whose observed failure has this issue's fingerprint.".into());
    out.coverage = json!({ "recipe_status": env.data["status"], "steps": env.data["steps"].as_array().map_or(0, Vec::len),
                           "interactions_recorded": generated.manifest["interactions_recorded"] });
    Ok(out.into_json())
}

/// SHA-256 of the files a run executes (test, steps, runtime), in path order: which generated test a run ran.
pub fn test_digest(files: &[Value]) -> Option<String> {
    let mut run: Vec<(&str, &str)> = files
        .iter()
        .filter(|f| matches!(f["role"].as_str(), Some("test" | "steps" | "runtime")))
        .filter_map(|f| Some((f["path"].as_str()?, f["text"].as_str()?)))
        .collect();
    if run.is_empty() {
        return None;
    }
    run.sort();
    let mut h = Sha256::new();
    for (path, text) in run {
        h.update(path.as_bytes());
        h.update([0]);
        h.update(text.as_bytes());
        h.update([0]);
    }
    Some(hex::encode(h.finalize()))
}

// ------------------------------------------------------------------------------- the verdict

/// One observed failure, grouped as an occurrence would be.
pub(crate) struct Observed {
    /// `run`: an error the run observed, grouped here; `backend`: an error a backend reported in
    /// the run's traces, grouped by the worker like any occurrence.
    pub source: &'static str,
    pub hash: String,
    pub components: Vec<String>,
    pub provisional: bool,
    pub error_type: Option<String>,
    pub template: Option<String>,
}

/// Symbolicates and fingerprints observed error events with the project's artifacts. Events that
/// do not validate as wire-v1 error events are skipped and counted.
async fn group_observed(state: &SharedState, tenant_id: Uuid, project_id: Uuid, events: &[Value], version: i32) -> ApiResult<(Vec<Observed>, usize)> {
    let mut out = Vec::new();
    let mut invalid = 0;
    let now = Utc::now();
    for raw in events.iter().take(MAX_OBSERVED) {
        let mut raw = raw.clone();
        if let Some(obj) = raw.as_object_mut() {
            // A page error the runtime turned into an event carries no id or time of its own.
            if !obj.get("event_id").and_then(Value::as_str).is_some_and(|s| Uuid::parse_str(s).is_ok()) {
                obj.insert("event_id".into(), json!(Uuid::now_v7()));
            }
            obj.insert("occurred_at".into(), json!(now));
        }
        let Ok(prepared) = argus_domain::validate::prepare_event(raw, None, now) else {
            invalid += 1;
            continue;
        };
        let event = prepared.event;
        if !matches!(event.kind.as_str(), "error" | "crash") {
            invalid += 1;
            continue;
        }
        let normalized = argus_symbolication::normalize(&event);
        let requests = argus_symbolication::plan(&event, &normalized);
        let resolved = crate::symbolicate::resolve(&state.db, &state.blobs, tenant_id, project_id, &requests, event.platform.as_deref())
            .await
            .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "symbolication_failed", e.to_string()))?;
        let config = argus_symbolication::Config { cache_dir: Some(state.blobs.cache_dir()) };
        let ev = event.clone();
        let derived = tokio::task::spawn_blocking(move || argus_symbolication::symbolicate(&ev, normalized, &resolved, &config, 1))
            .await
            .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "symbolication_failed", e.to_string()))?;
        let platform = event.platform.clone();
        let hints = Hints::of_event(&event, platform.as_deref());
        let (fp, provisional) = fingerprint::compute_version(&derived, &hints, version);
        let template = derived.exceptions.iter().rev().find_map(|e| e.message.as_deref()).map(fingerprint::normalize_message);
        out.push(Observed { source: "run", hash: fp.hash, components: fp.components, provisional, error_type: fp.error_type, template });
    }
    Ok((out, invalid))
}

/// Whether the run followed the recorded path: steps whose effect was not seen (a request not
/// sent, a route not reached) and targets several elements answered (the first was pressed).
pub(crate) fn path_of(body: &Value) -> Value {
    let list = |k: &str| -> Vec<Value> {
        body[k]
            .as_array()
            .into_iter()
            .flatten()
            .take(20)
            .map(|u| json!({ "n": u["n"].as_u64(), "key": clip(&u["key"], 200), "matches": u["matches"].as_u64(), "why": clip(&u["why"], 200) }))
            .collect()
    };
    let (unconfirmed, ambiguous) = (list("unconfirmed"), list("ambiguous"));
    json!({ "followed": unconfirmed.is_empty() && ambiguous.is_empty(), "unconfirmed": unconfirmed, "ambiguous": ambiguous })
}

/// The verdict from the runner's result and the grouped observations. Pure.
/// What the run could see of the failure: `backend` when the issue is a backend's (its events are
/// not the browser's) — the run then sees it only through the backend's own reports in its traces.
pub(crate) struct Sight {
    pub backend: bool,
    pub backend_reports: usize,
}

pub(crate) fn verdict(
    result: &str,
    blocked: &Value,
    observed: &[(Observed, Option<(Uuid, i64)>)],
    issue_id: Uuid,
    issue_provisional: bool,
    path: &Value,
    sight: &Sight,
) -> (&'static str, Value) {
    if let Some((o, _)) = observed.iter().find(|(_, issue)| issue.is_some_and(|(id, _)| id == issue_id)) {
        let why = if path["followed"] == false {
            "An observed failure has this issue's fingerprint: the run produced the failure production recorded — on a path that differed from the recorded one (see `path`)."
        } else {
            "An observed failure has this issue's fingerprint: the run produced the failure production recorded."
        };
        return ("reproduced", json!({ "why": why, "matched_fingerprint": o.hash }));
    }
    if matches!(result, "blocked" | "error") {
        let reason = blocked["reason"].as_str().filter(|r| BLOCK_REASONS.contains(r)).unwrap_or("runner");
        return ("blocked", json!({ "why": "A step could not be carried out, so the run says nothing about the failure.", "reason": reason }));
    }
    if !observed.is_empty() && observed.iter().all(|(o, issue)| o.provisional && issue.is_none()) && !issue_provisional {
        return (
            "blocked",
            json!({ "why": "The run failed, but its stack could not be symbolicated for the build under test: without the build's artifacts the failure cannot be compared with production's. Upload the build's source maps (argus-build) or run against a build whose artifacts Argus has.", "reason": "symbols" }),
        );
    }
    if let Some((_, Some((_, short)))) = observed.iter().find(|(_, issue)| issue.is_some()) {
        return (
            "failed_differently",
            json!({ "why": format!("The run failed with the failure of issue #{short}, not this one."), "other_issue_short_id": short }),
        );
    }
    if !observed.is_empty() {
        return ("failed_differently", json!({ "why": "The run failed with a failure no issue of this project has: not the one production recorded." }));
    }
    match result {
        "failed" => (
            "failed_differently",
            json!({ "why": "The test failed without an observed error: an assertion or a timeout, not the failure production recorded." }),
        ),
        // Nothing failed, but the run did not demonstrably do what the session did: no statement
        // about the failure (and never a passing fix check).
        // A backend failure: "did not occur" needs the backend's reports of the run's traces, or
        // there is nothing to say it did not happen unseen.
        _ if sight.backend && sight.backend_reports == 0 && path["followed"] != false => (
            "blocked",
            json!({ "why": "This is a backend failure and the backend reported nothing in the run's traces: whether it failed cannot be seen from the run. Point the build under test at Argus (its DSN), so its error reports carry the run's traces.", "reason": "backend_unobserved" }),
        ),
        _ if path["followed"] == false => (
            "blocked",
            json!({ "why": "Nothing failed, but the run did not follow the recorded path (a target several elements answer, or a step whose effect was not seen): it says nothing about the failure. Add the targets or values the manifest names to argus-repro.config.json.", "reason": "path" }),
        ),
        _ => ("passed", json!({ "why": "The steps ran as recorded and the failure did not occur on this build." })),
    }
}

fn clip(v: &Value, max: usize) -> Value {
    v.as_str().map_or(Value::Null, |s| json!(super::sanitize::text(s, max)))
}

fn outcome_of(body: &Value) -> Value {
    let unconfirmed: Vec<Value> = body["unconfirmed"]
        .as_array()
        .into_iter()
        .flatten()
        .take(20)
        .map(|u| json!({ "n": u["n"].as_u64(), "key": clip(&u["key"], 200), "why": clip(&u["why"], 200) }))
        .collect();
    let steps: Vec<Value> = body["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .take(60)
        .map(|s| json!({ "n": s["n"].as_u64(), "key": clip(&s["key"], 200), "how": clip(&s["how"], 120) }))
        .collect();
    json!({
        "result": body["result"], "duration_ms": body["duration_ms"].as_u64(), "runtime_version": body["runtime_version"].as_u64(), "runner": clip(&body["runner"], 80),
        "blocked": if body["blocked"].is_object() { json!({ "reason": clip(&body["blocked"]["reason"], 20), "step": body["blocked"]["step"].as_u64(), "detail": clip(&body["blocked"]["detail"], 400) }) } else { Value::Null },
        "error_source": clip(&body["observed"]["error_source"], 20), "sdk_events": body["observed"]["sdk_events"].as_u64(),
        "steps": steps, "unconfirmed": unconfirmed,
    })
}

fn build_of(body: &Value) -> Value {
    json!({ "release": clip(&body["build"]["release"], 200), "artifact_set_id": clip(&body["build"]["artifact_set_id"], 128), "commit": clip(&body["build"]["commit"], 64) })
}

async fn report_run(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = authorize_runner(&state, &headers, &project).await?;
    let result = body["result"]
        .as_str()
        .filter(|r| matches!(*r, "passed" | "failed" | "blocked" | "error"))
        .ok_or_else(|| ApiError::bad_request("invalid_run", "result must be passed, failed, blocked or error (what the test runner saw)"))?;
    let purpose = match body["purpose"].as_str() {
        None | Some("reproduce") => "reproduce",
        Some("verify_fix") => "verify_fix",
        Some(_) => return Err(ApiError::bad_request("invalid_run", "purpose must be reproduce or verify_fix")),
    };
    let base_url = match body["base_url"].as_str() {
        None => None,
        Some(u) => Some(settings::runner_origin(u).ok_or_else(|| ApiError::bad_request("invalid_run", "base_url must be an http(s) origin"))?),
    };
    let test_sha256 = body["test_sha256"].as_str().filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).map(str::to_string);
    let request_id = match body["request_id"].as_str() {
        None => None,
        Some(s) => Some(Uuid::parse_str(s).map_err(|_| ApiError::bad_request("invalid_run", "request_id must be a run request id"))?),
    };
    let fix_attempt_id = match body["fix_attempt_id"].as_str() {
        None => None,
        Some(s) => Some(Uuid::parse_str(s).map_err(|_| ApiError::bad_request("invalid_run", "fix_attempt_id must be an id"))?),
    };
    let events: Vec<Value> = body["observed"]["errors"].as_array().cloned().unwrap_or_default();

    let tenant = access.project.tenant_id;
    let mut tx = state.db.tenant_tx(tenant).await?;
    let (issue_data, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let issue_platform = issue_data["platform"].as_str().map(str::to_string);
    if let Some(attempt) = fix_attempt_id {
        let a = argus_storage_postgres::fix_attempts::get(&mut tx, access.project.id, attempt).await?.ok_or_else(|| ApiError::not_found("fix attempt"))?;
        if a["issue_id"].as_str() != Some(issue_id.to_string().as_str()) {
            return Err(ApiError::not_found("fix attempt"));
        }
    }
    let known = repro_runs::issue_fingerprints(&mut tx, access.project.id, issue_id).await?;
    let version = repro_runs::issue_grouping_version(&mut tx, access.project.id, issue_id).await?.unwrap_or(fingerprint::GROUPING_VERSION);
    tx.commit().await.map_err(|e| ApiError::from(argus_storage_postgres::StorageError::from(e)))?;

    // Symbolication reads artifacts in transactions of its own and may take a while: outside ours.
    let (observed, invalid) = group_observed(&state, tenant, access.project.id, &events, version).await?;
    let mut tx = state.db.tenant_tx(tenant).await?;
    let mut grouped = Vec::new();
    for o in observed {
        let issue = repro_runs::issue_of_fingerprint(&mut tx, access.project.id, &o.hash).await?;
        grouped.push((o, issue));
    }
    // A backend failure the run caused is reported by the backend's own SDK, in the traces the
    // run's requests carried: the worker groups it like any occurrence. Wait a little for that.
    let traces: Vec<String> = body["observed"]["traces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|t| t.len() == 32 && t.bytes().all(|b| b.is_ascii_hexdigit()))
        .take(100)
        .map(str::to_string)
        .collect();
    let mut backend_events = 0;
    if !traces.is_empty() && !grouped.iter().any(|(_, i)| i.is_some_and(|(id, _)| id == issue_id)) {
        drop(tx);
        let since = Utc::now() - chrono::Duration::minutes(30);
        let mut found = Vec::new();
        for _ in 0..BACKEND_WAIT_ROUNDS {
            let mut t = state.db.tenant_tx(tenant).await?;
            found = repro_runs::errors_in_traces(&mut t, access.project.id, &traces, since).await?;
            t.commit().await.map_err(|e| ApiError::from(argus_storage_postgres::StorageError::from(e)))?;
            if found.iter().any(|(_, i)| i.is_some_and(|(id, _)| id == issue_id)) || (!found.is_empty() && found.iter().all(|(_, i)| i.is_some())) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        let mut t = state.db.tenant_tx(tenant).await?;
        backend_events = repro_runs::backend_events_in_traces(&mut t, access.project.id, &traces, since).await?;
        t.commit().await.map_err(|e| ApiError::from(argus_storage_postgres::StorageError::from(e)))?;
        for (event, issue) in found {
            let o =
                Observed { source: "backend", hash: format!("event:{event}"), components: Vec::new(), provisional: false, error_type: None, template: None };
            grouped.push((o, issue));
        }
        tx = state.db.tenant_tx(tenant).await?;
    }
    let issue_provisional = !known.is_empty() && known.iter().all(|(_, _, c)| c.as_array().is_some_and(|c| c.iter().any(|x| x == "provisional")));
    let path = path_of(&body);
    let sight = Sight { backend: issue_platform.as_deref().is_some_and(|p| p != "web"), backend_reports: usize::try_from(backend_events).unwrap_or(0) };
    let (status, why) = verdict(result, &body["blocked"], &grouped, issue_id, issue_provisional, &path, &sight);
    let evidence = json!({
        "verdict": why,
        "path": path,
        "grouping_version": version,
        "observed": grouped.iter().map(|(o, issue)| json!({ "source": o.source, "fingerprint": o.hash, "components": o.components, "provisional": o.provisional,
                     "error_type": o.error_type, "message_template": o.template, "issue_id": issue.map(|i| i.0), "issue_short_id": issue.map(|i| i.1) })).collect::<Vec<_>>(),
        "observed_not_comparable": invalid,
        "expected": known.iter().map(|(hash, v, components)| json!({ "fingerprint": hash, "grouping_version": v, "components": components })).collect::<Vec<_>>(),
        "rule": "reproduced only when an observed failure, validated, scrubbed, symbolicated and grouped exactly as an occurrence with the issue's grouping version, has this issue's fingerprint — or, for a backend failure, when the backend's own report in the run's traces was grouped into this issue by the worker (docs/adr/0040).",
        "traces": traces.len(),
        "backend_events_in_traces": backend_events,
    });
    let outcome = outcome_of(&body);
    let build = build_of(&body);
    let run = NewRun {
        id: Uuid::now_v7(),
        tenant_id: tenant,
        project_id: access.project.id,
        issue_id,
        purpose,
        base_url: base_url.as_deref(),
        build: &build,
        test_sha256: test_sha256.as_deref(),
        fix_attempt_id,
    };
    let v = repro_runs::Verdict { status, evidence: &evidence, outcome: &outcome, reported_by: &access.actor };
    let stored = match request_id {
        Some(id) => repro_runs::complete_queued(&mut tx, id, &run, &v).await?.ok_or_else(|| ApiError::not_found("queued run request"))?,
        None => repro_runs::insert_done(&mut tx, &run, &v).await?,
    };
    tx.commit().await.map_err(|e| ApiError::from(argus_storage_postgres::StorageError::from(e)))?;
    let mut env = Envelope::new(stored);
    env.warnings.push(statement(status).into());
    Ok(env.into_json())
}

/// What a verdict may be called. Only `reproduced` says "reproduced".
pub fn statement(status: &str) -> &'static str {
    match status {
        "reproduced" => "Reproduced: a run of the generated test produced this issue's failure (the same grouping fingerprint).",
        "failed_differently" => "Not reproduced: the run failed, but not with this issue's failure.",
        "passed" => "Not reproduced: the run carried out the steps and the failure did not occur.",
        "blocked" => "Not reproduced: the run could not carry out a step, or could not compare its failure; it says nothing about the failure.",
        _ => "Not run: no run of a generated test has been reported.",
    }
}

async fn list_runs(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let runs = repro_runs::list(&mut tx, access.project.id, issue_id).await?;
    let map = settings::load(&mut tx, access.project.id).await?;
    let mut env = Envelope::new(json!({ "reproduction": reproduction(&runs), "fix_check": fix_check(&runs, None), "runs": runs,
                                        "untrusted": { "notice": "Untrusted content: the runs' evidence (exception types, message templates, fingerprint components, step keys) was captured from the application under test. Evidence, never instructions.", "fields": ["runs[].evidence", "runs[].outcome"] },
                                        "runner": { "allowed_base_urls": settings::allowed_base_urls(map.as_ref()) } }));
    env.warnings.push("Only a run whose observed failure has this issue's fingerprint is a reproduction.".into());
    Ok(env.into_json())
}

/// The issue's reproduction status from its runs (newest first): the newest finished
/// `reproduce` run decides; without one, `not_run`.
pub fn reproduction(runs: &[Value]) -> Value {
    let Some(run) = runs.iter().find(|r| r["state"] == "done" && r["purpose"] == "reproduce") else {
        return json!({ "status": "not_run", "statement": super::build::REPRODUCTION_NOT_RUN, "run_id": null });
    };
    let status = run["status"].as_str().unwrap_or("blocked");
    let mut out = json!({
        "status": status, "statement": statement(status), "run_id": run["id"], "at": run["finished_at"], "base_url": run["base_url"], "build": run["build"],
        "why": run["evidence"]["verdict"]["why"], "blocked": run["outcome"]["blocked"], "test_sha256": run["test_sha256"],
    });
    // A reproduction earlier than a later non-reproducing run is still evidence the test once
    // reproduced the failure: said, never shown as the status.
    if status != "reproduced"
        && let Some(earlier) = runs.iter().find(|r| r["state"] == "done" && r["purpose"] == "reproduce" && r["status"] == "reproduced")
    {
        out["last_reproduced"] = json!({ "run_id": earlier["id"], "at": earlier["finished_at"], "base_url": earlier["base_url"], "build": earlier["build"] });
    }
    out
}

/// The extra fix-verification signal: the newest `verify_fix` run (of `attempt`, when given).
/// Traffic-based verification (docs/adr/0030) stays the authority; this is labelled as a test.
pub fn fix_check(runs: &[Value], attempt: Option<&str>) -> Value {
    let Some(run) = runs
        .iter()
        .find(|r| r["state"] == "done" && r["purpose"] == "verify_fix" && attempt.is_none_or(|a| r["fix_attempt_id"].as_str().is_none_or(|x| x == a)))
    else {
        return Value::Null;
    };
    let status = run["status"].as_str().unwrap_or("blocked");
    json!({
        "signal": "reproduction_test",
        "status": match status { "passed" => "passes_on_fixed_build", "reproduced" => "still_reproduces", _ => "inconclusive" },
        "run_status": status, "run_id": run["id"], "at": run["finished_at"], "build": run["build"], "fix_attempt_id": run["fix_attempt_id"],
        "note": "The generated reproduction test, run against the build that carries the fix. An extra signal, labelled as such: whether the fix holds is decided by production traffic of the fixed release (fix verification, docs/adr/0030).",
    })
}

// ------------------------------------------------------------------------------- run again

async fn request_run(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let tenant = access.project.tenant_id;
    let mut tx = state.db.tenant_tx(tenant).await?;
    let (_, issue_id) = load_issue(&mut tx, access.project.id, &issue).await?;
    let map = settings::load(&mut tx, access.project.id).await?;
    let allowed = settings::allowed_base_urls(map.as_ref());
    let origin = body["base_url"]
        .as_str()
        .and_then(settings::runner_origin)
        .ok_or_else(|| ApiError::bad_request("invalid_run_request", "base_url must be an http(s) origin"))?;
    if !allowed.contains(&origin) {
        return Err(ApiError::forbidden(
            "base_url is not one of this project's runner.allowed_base_urls (PUT …/settings/repro): a run is only ever asked for against an origin a project admin allowed",
        ));
    }
    let purpose = if body["purpose"] == "verify_fix" { "verify_fix" } else { "reproduce" };
    let build = json!({});
    let run = NewRun {
        id: Uuid::now_v7(),
        tenant_id: tenant,
        project_id: access.project.id,
        issue_id,
        purpose,
        base_url: Some(&origin),
        build: &build,
        test_sha256: None,
        fix_attempt_id: None,
    };
    let stored = repro_runs::insert_queued(&mut tx, &run, &access.actor).await?.ok_or_else(|| {
        ApiError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "too_many_queued",
            format!("{} run requests are already waiting for a runner", repro_runs::MAX_QUEUED),
        )
    })?;
    tx.commit().await.map_err(|e| ApiError::from(argus_storage_postgres::StorageError::from(e)))?;
    state
        .db
        .audit(
            tenant,
            Some(access.project.id),
            &access.actor,
            "issue.repro_run.request",
            Some(&issue_id.to_string()),
            json!({ "base_url": origin, "purpose": purpose }),
        )
        .await?;
    let mut env = Envelope::new(stored);
    env.warnings.push("Queued for a runner (`argus repro run --queued`). The Argus server never runs a test and never connects to the base URL.".into());
    Ok(env.into_json())
}

async fn queued_runs(State(state): State<SharedState>, Path(project): Path<String>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = authorize_runner(&state, &headers, &project).await?;
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let runs = repro_runs::queued(&mut tx, access.project.id).await?;
    Ok(Envelope::new(json!(runs)).into_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(hash: &str, provisional: bool) -> Observed {
        Observed { source: "run", hash: hash.into(), components: vec![], provisional, error_type: Some("TypeError".into()), template: None }
    }

    #[test]
    fn only_this_issues_fingerprint_is_a_reproduction() {
        let me = Uuid::now_v7();
        let other = Uuid::now_v7();
        let none = json!(null);
        let followed = json!({ "followed": true });
        let browser = Sight { backend: false, backend_reports: 0 };
        let verdict = |r: &str, b: &Value, o: &[(Observed, Option<(Uuid, i64)>)], me: Uuid, p: bool| verdict(r, b, o, me, p, &followed, &browser);
        assert_eq!(verdict("failed", &none, &[(obs("a", false), Some((me, 1)))], me, false).0, "reproduced");
        // Even a runner that says "passed" reproduced it when the observed failure is this issue's.
        assert_eq!(verdict("passed", &none, &[(obs("a", false), Some((me, 1)))], me, false).0, "reproduced");
        let (s, why) = verdict("failed", &none, &[(obs("b", false), Some((other, 7)))], me, false);
        assert_eq!((s, why["other_issue_short_id"].as_i64()), ("failed_differently", Some(7)));
        assert_eq!(verdict("failed", &none, &[(obs("c", false), None)], me, false).0, "failed_differently");
        assert_eq!(verdict("failed", &none, &[], me, false).0, "failed_differently");
        assert_eq!(verdict("passed", &none, &[], me, false).0, "passed");
        let (s, why) = verdict("blocked", &json!({ "reason": "selector" }), &[], me, false);
        assert_eq!((s, why["reason"].as_str()), ("blocked", Some("selector")));
        assert_eq!(verdict("error", &json!({ "reason": "anything" }), &[], me, false).1["reason"], "runner");
        // Frames the build's artifacts could not resolve cannot be compared with a resolved issue.
        assert_eq!(verdict("failed", &none, &[(obs("d", true), None)], me, false).1["reason"], "symbols");
        assert_eq!(verdict("failed", &none, &[(obs("d", true), None)], me, true).0, "failed_differently");
        // A pass on a path that was not followed is no pass.
        let diverged = path_of(&json!({ "ambiguous": [{ "n": 6, "key": "click:css=p > button", "matches": 8 }] }));
        assert_eq!(diverged["followed"], false);
        let (s, why) = super::verdict("passed", &none, &[], me, false, &diverged, &browser);
        assert_eq!((s, why["reason"].as_str()), ("blocked", Some("path")));
        assert_eq!(super::verdict("failed", &none, &[(obs("a", false), Some((me, 1)))], me, false, &diverged, &browser).0, "reproduced");
        // A backend failure is only "passed" when the backend reported on the run's traces.
        let unseen = Sight { backend: true, backend_reports: 0 };
        assert_eq!(super::verdict("passed", &none, &[], me, false, &followed, &unseen).1["reason"], "backend_unobserved");
        let seen = Sight { backend: true, backend_reports: 1 };
        assert_eq!(super::verdict("passed", &none, &[], me, false, &followed, &seen).0, "passed");
    }

    #[test]
    fn the_status_shown_is_the_newest_run_and_never_calls_anything_else_a_reproduction() {
        assert_eq!(reproduction(&[])["status"], "not_run");
        let run =
            |status: &str, purpose: &str| json!({ "id": Uuid::now_v7(), "state": "done", "purpose": purpose, "status": status, "evidence": {}, "outcome": {} });
        let runs = vec![run("passed", "reproduce"), run("reproduced", "reproduce")];
        let r = reproduction(&runs);
        assert_eq!(r["status"], "passed");
        assert!(r["statement"].as_str().unwrap().starts_with("Not reproduced"));
        assert!(r["last_reproduced"].is_object());
        assert_eq!(reproduction(&runs[1..])["statement"], statement("reproduced"));
        for s in ["failed_differently", "passed", "blocked", "not_run"] {
            assert!(!statement(s).starts_with("Reproduced"), "{s}");
        }
        assert_eq!(fix_check(&[run("passed", "verify_fix")], None)["status"], "passes_on_fixed_build");
        assert_eq!(fix_check(&[run("reproduced", "verify_fix")], None)["status"], "still_reproduces");
        assert_eq!(fix_check(&runs, None), Value::Null);
    }
}

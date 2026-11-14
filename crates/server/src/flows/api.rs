//! Flow endpoints, and the flow parts of other answers (release regressions, release list,
//! investigation bundle). MCP `list_flows` / `get_flow_impact` and the triage agent's
//! `get_flow_impact` are these functions behind a GET and a `ReadCtx`.

use argus_domain::flow;
use argus_domain::signal::Signal;
use argus_storage_postgres::flows::evaluate::{self, FlowStats};
use argus_storage_postgres::flows::read::{self, Filter, GroupBy};
use argus_storage_postgres::flows::{self as store, hour_floor};
use argus_storage_postgres::regressions::Scope;
use argus_storage_postgres::{Tx, maintenance, quota as quota_store};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

use super::{Shed, compare, flow_coverage, merge, thresholds, worse_in};
use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, UNTRUSTED_NOTICE, load_issue, minute_floor};

const DEFAULT_WINDOW_HOURS: i64 = 24;
/// Flows × scopes compared before/after for one issue.
const MAX_BEFORE_AFTER: usize = 5;
const BUNDLE_BEFORE_AFTER: usize = 3;
const BUNDLE_FLOWS: usize = 5;
/// Environment + platform scopes of one release compared at read time.
const MAX_RELEASE_SCOPES: usize = 6;
const MAX_ISSUE_WINDOW_HOURS: i64 = 7 * 24;

const NOT_ATTRIBUTED_BY_TIME: &str = "Errors are attached to a run only through its operation_id or a proven causal link (docs/adr/0011). `session_errors_not_attributed` counts other errors of the same session: they happened near the run, which is not evidence that they belong to it.";
const STATISTICS_NOTICE: &str = "`worse` is a statistical statement about observed runs at the stated thresholds (coverage.thresholds), not proof of what caused the change. `insufficient_data` means the comparison could not be made, not that nothing changed.";

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/flows", get(list_flows))
        .route("/projects/{project}/flows/{name}", get(get_flow))
        .route("/projects/{project}/flows/{name}/settings", axum::routing::put(put_flow_settings))
        .route("/projects/{project}/issues/{issue}/flow-impact", get(issue_flow_impact))
        .route("/projects/{project}/releases/{release}/flow-impact", get(release_flow_impact))
}

#[derive(Deserialize, Default)]
pub(crate) struct FlowParams {
    pub(crate) from: Option<DateTime<Utc>>,
    pub(crate) to: Option<DateTime<Utc>>,
    /// Window length when `from` is absent, 1..=2160 (default 24).
    pub(crate) hours: Option<i64>,
    pub(crate) environment: Option<String>,
    pub(crate) platform: Option<String>,
    pub(crate) release: Option<String>,
    /// Flow detail: outcomes that count as stuck, comma separated (default `failed,abandoned`).
    pub(crate) stuck: Option<String>,
    /// Flow detail: stuck runs returned, 1..=50 (default 20).
    pub(crate) limit: Option<i64>,
}

struct Window {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    clipped: bool,
}

/// Whole hours (the buckets' resolution), within the rollup retention.
fn window(p: &FlowParams, now: DateTime<Utc>) -> Window {
    let retention = Duration::days(maintenance::Retention::default().aggregate_days);
    let to = p.to.unwrap_or(now).min(now);
    let to = if hour_floor(to) == to { to } else { hour_floor(to) + Duration::hours(1) };
    let wanted = p.from.map(hour_floor).unwrap_or(to - Duration::hours(p.hours.unwrap_or(DEFAULT_WINDOW_HOURS).clamp(1, 24 * 90)));
    let from = wanted.max(to - retention).min(to - Duration::hours(1));
    Window { from, to, clipped: wanted < from }
}

fn opt(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// What the server knows it did not store in the window.
async fn shed(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> ApiResult<Shed> {
    let drops = quota_store::drop_summary(tx, project_id, minute_floor(from), to).await?;
    let of = |reason: &str| {
        drops["by_kind"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|d| d["kind"] == "domain" && d["reason"] == reason)
            .map(|d| d["count"].as_i64().unwrap_or(0))
            .sum::<i64>()
    };
    let settings = quota_store::get_ingest_settings(tx, project_id).await?;
    let sample_rate = settings.as_ref().and_then(|s| s["sample_rates"]["domain"].as_f64()).filter(|r| *r < 1.0);
    Ok(Shed { sampled: of("sampled"), quota: of("quota_exceeded"), sdk: read::sdk_dropped(tx, project_id, from, to).await?, sample_rate })
}

fn timeout_json(registry: Option<&Value>) -> Value {
    let (setting, derived) = registry.map_or((None, None), |r| (r["timeout_secs"].as_i64(), r["derived_timeout_secs"].as_i64()));
    let (seconds, source) = flow::effective_timeout(setting, derived);
    json!({ "seconds": seconds, "source": source.as_str(), "setting_seconds": setting, "derived_seconds": derived,
            "explanation": flow::explain_timeout(seconds, source, derived) })
}

fn signal_refs(signals: &[Value], refs: &mut Vec<String>) {
    for s in signals {
        refs.extend(s["issue_id"].as_str().map(|id| format!("issue:{id}")));
        refs.extend(s["issue"]["id"].as_str().map(|id| format!("issue:{id}")));
    }
}

// ---------------------------------------------------------------------------------------------
// GET /flows
// ---------------------------------------------------------------------------------------------

async fn list_flows(State(state): State<SharedState>, Path(project): Path<String>, Query(p): Query<FlowParams>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(list_envelope(&ReadCtx::of(&state, &access).await, &p).await?.into_json())
}

pub(crate) async fn list_envelope(ctx: &ReadCtx<'_>, p: &FlowParams) -> ApiResult<Envelope> {
    let project_id = ctx.project.id;
    let w = window(p, Utc::now());
    let filter = Filter { environment: opt(&p.environment), platform: opt(&p.platform), release: opt(&p.release), from: w.from, to: w.to };
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let stats = read::stats(&mut tx, project_id, &filter, None, GroupBy::Flow).await?;
    let (registry, untracked) = read::registry(&mut tx, project_id).await?;
    let open = read::open_signals(&mut tx, project_id, None).await?;
    let (coverage, mut warnings) = flow_coverage(&shed(&mut tx, project_id, w.from, w.to).await?);

    let mut env = Envelope::new(Value::Null);
    // Every registered flow is listed, also one without runs in the window: "no data" is an answer.
    let mut names: Vec<&String> = registry.keys().chain(stats.keys()).collect();
    names.sort();
    names.dedup();
    let empty = FlowStats::default();
    let mut flows: Vec<Value> = names
        .into_iter()
        .map(|name| {
            let s = stats.get(name).unwrap_or(&empty);
            let reg = registry.get(name);
            let signals: Vec<&Value> =
                open.iter().filter(|o| o["key"] == name.as_str() && o["signal"].as_str().and_then(Signal::parse).is_some_and(Signal::is_flow)).collect();
            let health = if !signals.is_empty() {
                "regressed"
            } else if s.settled() > 0 {
                "ok"
            } else {
                "no_data"
            };
            env.evidence_refs.push(format!("flow:{name}"));
            merge(
                json!({ "flow": name, "critical": reg.is_some_and(|r| r["critical"] == true), "health": health, "open_signals": signals,
                        "timeout": timeout_json(reg), "first_seen_at": reg.map(|r| r["first_seen_at"].clone()), "last_seen_at": reg.map(|r| r["last_seen_at"].clone()) }),
                s.to_json(),
            )
        })
        .collect();
    // What matters first: broken, then critical, then busy.
    flows.sort_by_key(|f| (f["health"] != "regressed", f["critical"] != true, std::cmp::Reverse(f["runs"]["started"].as_i64().unwrap_or(0))));
    signal_refs(&open, &mut env.evidence_refs);
    if untracked > 0 {
        warnings.push(format!(
            "{untracked} operation event(s) belong to flows that are not tracked: the project already has {} flows. An operation name that contains an id creates one flow per id.",
            store::MAX_FLOWS_PER_PROJECT
        ));
    }
    if w.clipped {
        warnings
            .push(format!("The window was clipped to the last {} days: older rollups are no longer stored.", maintenance::Retention::default().aggregate_days));
    }
    env.data = json!({
        "window": { "from": w.from, "to": w.to },
        "filter": { "environment": opt(&p.environment), "platform": opt(&p.platform), "release": opt(&p.release) },
        "flows": flows,
        "open_signals": open,
        "untracked": { "events": untracked, "flow_limit": store::MAX_FLOWS_PER_PROJECT },
    });
    env.coverage = merge(
        coverage,
        json!({ "thresholds": thresholds(), "health": "`regressed` = a failure, abandonment or duration signal of the flow has an open incident (computed by the worker per release)" }),
    );
    env.warnings = warnings;
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env)
}

// ---------------------------------------------------------------------------------------------
// GET /flows/{name}
// ---------------------------------------------------------------------------------------------

async fn get_flow(
    State(state): State<SharedState>,
    Path((project, name)): Path<(String, String)>,
    Query(p): Query<FlowParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(flow_envelope(&ReadCtx::of(&state, &access).await, &name, &p).await?.into_json())
}

fn stuck_outcomes(p: &FlowParams) -> ApiResult<Vec<String>> {
    let raw = p.stuck.as_deref().filter(|s| !s.is_empty()).unwrap_or("failed,abandoned");
    let outcomes: Vec<String> = raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if outcomes.is_empty() || outcomes.iter().any(|o| !matches!(o.as_str(), "failed" | "abandoned" | "cancelled" | "open")) {
        return Err(ApiError::bad_request("invalid_stuck", "stuck must be a comma separated list of failed, abandoned, cancelled, open"));
    }
    Ok(outcomes)
}

pub(crate) async fn flow_envelope(ctx: &ReadCtx<'_>, name: &str, p: &FlowParams) -> ApiResult<Envelope> {
    let project_id = ctx.project.id;
    let outcomes = stuck_outcomes(p)?;
    let w = window(p, Utc::now());
    let filter = Filter { environment: opt(&p.environment), platform: opt(&p.platform), release: opt(&p.release), from: w.from, to: w.to };
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (registry, _) = read::registry(&mut tx, project_id).await?;
    let by_release = read::stats(&mut tx, project_id, &filter, Some(name), GroupBy::Release).await?;
    if !registry.contains_key(name) && by_release.is_empty() {
        return Err(ApiError::not_found("flow"));
    }
    let bucket_hours = if w.to - w.from <= Duration::hours(72) { 1 } else { 24 };
    let series = read::stats(&mut tx, project_id, &filter, Some(name), GroupBy::Hours(bucket_hours)).await?;
    let by_scope = read::stats(&mut tx, project_id, &filter, Some(name), GroupBy::Scope).await?;
    let mut totals = FlowStats::default();
    by_release.values().for_each(|s| totals.add(s));
    let limit = p.limit.unwrap_or(20).clamp(1, read::MAX_STUCK_RUNS);
    let sample = read::stuck_runs(&mut tx, project_id, name, &filter, &outcomes, limit).await?;
    let (stopped_at, examined) = read::stopped_at(&mut tx, project_id, name, &filter, &outcomes).await?;
    let open = read::open_signals(&mut tx, project_id, Some(name)).await?;
    let (coverage, mut warnings) = flow_coverage(&shed(&mut tx, project_id, w.from, w.to).await?);

    let mut env = Envelope::new(Value::Null);
    env.evidence_refs.push(format!("flow:{name}"));
    signal_refs(&open, &mut env.evidence_refs);
    for run in &sample {
        env.evidence_refs.extend(run["operation_id"].as_str().map(|id| format!("operation:{id}")));
        env.evidence_refs.extend(run["session_id"].as_str().map(|id| format!("session:{id}")));
        for e in run["linked_errors"].as_array().into_iter().flatten() {
            env.evidence_refs.extend(e["event_id"].as_str().map(|id| format!("event:{id}")));
            env.evidence_refs.extend(e["issue_id"].as_str().map(|id| format!("issue:{id}")));
            for c in e["caused_by"].as_array().into_iter().flatten() {
                env.evidence_refs.extend(c["issue_id"].as_str().map(|id| format!("issue:{id}")));
            }
        }
    }
    let compact = |s: &FlowStats| {
        let v = s.to_json();
        json!({ "runs": v["runs"], "rates": v["rates"], "duration_ms": v["duration_ms"], "sessions": { "started": s.sessions[0], "settled": s.sessions[1],
                "completed": s.sessions[2], "failed": s.sessions[3], "abandoned": s.sessions[5] } })
    };
    let run_retention = maintenance::Retention::default().error_days;
    if w.from < Utc::now() - Duration::days(run_retention) {
        warnings.push(format!("Runs are kept {run_retention} days: `stuck` covers only that part of the window; rates and series cover all of it."));
    }
    if examined >= read::MAX_STOPPED_AT_RUNS {
        warnings.push(format!("`stuck.stopped_at` was computed from the newest {} stuck runs of the window.", read::MAX_STOPPED_AT_RUNS));
    }
    if totals.implied_starts * 2 > totals.started && totals.started > 0 {
        warnings.push(
            "Most runs of this flow were counted without a `.started` event: these look like result events of something that is not an SDK operation. Rates are not judged for regressions."
                .into(),
        );
    }
    if totals.late_results > 0 {
        warnings.push(format!(
            "{} result(s) arrived after their run had been counted abandoned and were corrected. Raise the flow's timeout if this is common.",
            totals.late_results
        ));
    }
    if w.clipped {
        warnings
            .push(format!("The window was clipped to the last {} days: older rollups are no longer stored.", maintenance::Retention::default().aggregate_days));
    }
    let reg = registry.get(name);
    env.data = json!({
        "flow": name,
        "critical": reg.is_some_and(|r| r["critical"] == true),
        "timeout": timeout_json(reg),
        "window": { "from": w.from, "to": w.to },
        "filter": { "environment": opt(&p.environment), "platform": opt(&p.platform), "release": opt(&p.release) },
        "totals": totals.to_json(),
        "series": { "bucket_hours": bucket_hours, "points": series.iter().map(|(at, s)| merge(json!({ "at": at }), compact(s))).collect::<Vec<_>>() },
        "by_release": by_release.iter().map(|(release, s)| merge(json!({ "release": Some(release).filter(|r| !r.is_empty()) }), s.to_json())).collect::<Vec<_>>(),
        "by_scope": by_scope.iter().map(|(scope, s)| {
            let (environment, platform) = scope.split_once('|').unwrap_or((scope.as_str(), ""));
            merge(json!({ "environment": Some(environment).filter(|e| !e.is_empty()), "platform": Some(platform).filter(|p| !p.is_empty()) }), compact(s))
        }).collect::<Vec<_>>(),
        "stuck": {
            "outcomes": outcomes,
            "sessions_not_completed": (totals.sessions[1] - totals.sessions[2]).max(0),
            "subjects_not_completed": (totals.subjects[1] - totals.subjects[2]).max(0),
            "stopped_at": stopped_at,
            "runs_examined": examined,
            "sample": sample,
        },
        "open_signals": open,
    });
    env.truncated = examined >= read::MAX_STOPPED_AT_RUNS;
    env.coverage = merge(
        coverage,
        json!({ "thresholds": thresholds(), "run_retention_days": run_retention,
        "stuck": "the newest runs with a stuck outcome; `stopped_at.step` is the last step event the app tracked inside the operation (op.track), null when it tracked none" }),
    );
    warnings.push(NOT_ATTRIBUTED_BY_TIME.into());
    env.warnings = warnings;
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env)
}

// ---------------------------------------------------------------------------------------------
// PUT /flows/{name}/settings
// ---------------------------------------------------------------------------------------------

/// Sets a flow's abandonment timeout (`{"timeout_seconds": 900}`) or clears it (`null`), which
/// returns the flow to the timeout derived from its own durations.
async fn put_flow_settings(
    State(state): State<SharedState>,
    Path((project, name)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    let obj = body.as_object().ok_or_else(|| ApiError::bad_request("invalid_settings", "body must be a JSON object"))?;
    if let Some(unknown) = obj.keys().find(|k| k.as_str() != "timeout_seconds") {
        return Err(ApiError::bad_request("invalid_settings", format!("unknown field {unknown:?} (allowed: timeout_seconds)")));
    }
    let timeout = match obj.get("timeout_seconds") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64().filter(|s| (flow::MIN_EXPLICIT_TIMEOUT_SECS..=flow::MAX_EXPLICIT_TIMEOUT_SECS).contains(s)) {
            Some(s) => Some(s as i32),
            None => {
                return Err(ApiError::bad_request(
                    "invalid_settings",
                    format!("timeout_seconds must be an integer in {}..={} or null", flow::MIN_EXPLICIT_TIMEOUT_SECS, flow::MAX_EXPLICIT_TIMEOUT_SECS),
                ));
            }
        },
    };
    if name.is_empty() || name.len() > flow::MAX_FLOW_NAME {
        return Err(ApiError::bad_request("invalid_flow", format!("a flow name has 1..={} characters", flow::MAX_FLOW_NAME)));
    }
    let tenant = access.project.tenant_id;
    let mut tx = state.db.tenant_tx(tenant).await?;
    if store::set_timeout(&mut tx, tenant, access.project.id, &name, timeout).await? == store::SetTimeout::TooManyFlows {
        return Err(ApiError::bad_request("too_many_flows", format!("the project already tracks {} flows", store::MAX_FLOWS_PER_PROJECT)));
    }
    let (registry, _) = read::registry(&mut tx, access.project.id).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    state
        .db
        .audit(tenant, Some(access.project.id), &access.actor, "project.flow_settings.update", None, json!({ "flow": name, "timeout_seconds": timeout }))
        .await?;
    let mut env = Envelope::new(json!({ "flow": name, "timeout": timeout_json(registry.get(&name)) }));
    env.warnings.push("Runs that are already open keep the deadline they were given; the new timeout applies to runs that start from now on.".into());
    Ok(env.into_json())
}

// ---------------------------------------------------------------------------------------------
// GET /issues/{issue}/flow-impact
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
pub(crate) struct IssueImpactParams {
    /// Hours before and after the issue was first seen that are compared, 1..=168 (default 24).
    pub(crate) window_hours: Option<i64>,
}

async fn issue_flow_impact(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    Query(p): Query<IssueImpactParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(issue_impact_envelope(&ReadCtx::of(&state, &access).await, &issue, p.window_hours).await?.into_json())
}

struct IssueImpact {
    data: Value,
    refs: Vec<String>,
    warnings: Vec<String>,
    coverage: Value,
    truncated: bool,
}

fn mix(by_release: &BTreeMap<String, FlowStats>) -> (Vec<Value>, Option<String>) {
    let total: i64 = by_release.values().map(|s| s.started).sum();
    let mut rows: Vec<(&String, i64)> = by_release.iter().map(|(r, s)| (r, s.started)).filter(|(_, n)| *n > 0).collect();
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let dominant = rows.first().map(|(r, _)| (*r).clone());
    let list = rows
        .into_iter()
        .take(5)
        .map(|(release, started)| json!({ "release": Some(release).filter(|r| !r.is_empty()), "runs_started": started, "share": started as f64 / total.max(1) as f64 }))
        .collect();
    (list, dominant)
}

/// Which flows an issue's errors happened in, and each of those flows before and after the
/// issue appeared.
async fn issue_impact(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, window_hours: Option<i64>, max_pairs: usize) -> ApiResult<IssueImpact> {
    let now = Utc::now();
    let hours = window_hours.unwrap_or(DEFAULT_WINDOW_HOURS).clamp(1, MAX_ISSUE_WINDOW_HOURS);
    let run_retention = maintenance::Retention::default().error_days;
    let linked = read::issue_flows(tx, project_id, issue_id, now - Duration::days(run_retention)).await?;
    let signals = read::issue_signals(tx, project_id, issue_id).await?;
    let (registry, _) = read::registry(tx, project_id).await?;
    let Some((first_seen_at, first_release)) = read::issue_anchor(tx, project_id, issue_id).await? else { return Err(ApiError::not_found("issue")) };
    let mut refs = vec![format!("issue:{issue_id}")];
    let mut warnings = Vec::new();

    // Linked runs per flow, and per flow × scope for the before/after choice.
    #[derive(Default)]
    struct PerFlow {
        runs: i64,
        outcomes: BTreeMap<String, i64>,
        links: BTreeMap<String, i64>,
        by_outcome: Vec<Value>,
    }
    let mut per_flow: BTreeMap<String, PerFlow> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String, String), i64> = BTreeMap::new();
    for row in &linked.rows {
        let (Some(name), Some(outcome), Some(link)) = (row["flow"].as_str(), row["outcome"].as_str(), row["link"].as_str()) else { continue };
        let runs = row["runs"].as_i64().unwrap_or(0);
        let f = per_flow.entry(name.to_string()).or_default();
        f.runs += runs;
        *f.outcomes.entry(outcome.to_string()).or_insert(0) += runs;
        *f.links.entry(link.to_string()).or_insert(0) += runs;
        f.by_outcome.push(
            json!({ "environment": row["environment"].as_str().filter(|e| !e.is_empty()), "platform": row["platform"].as_str().filter(|p| !p.is_empty()),
                                  "link": link, "outcome": outcome, "runs": runs, "sessions": row["sessions"], "subjects": row["subjects"],
                                  "first_at": row["first_at"], "last_at": row["last_at"] }),
        );
        let scope = (name.to_string(), row["environment"].as_str().unwrap_or("").to_string(), row["platform"].as_str().unwrap_or("").to_string());
        *pairs.entry(scope).or_insert(0) += runs;
    }
    // An issue that IS a flow signal has no occurrences: its own flow is what to look at.
    for s in &signals {
        if let (Some(key), Some(true)) = (s["key"].as_str(), s["signal"].as_str().and_then(Signal::parse).map(Signal::is_flow)) {
            pairs.entry((key.to_string(), s["environment"].as_str().unwrap_or("").to_string(), s["platform"].as_str().unwrap_or("").to_string())).or_insert(0);
        }
    }
    let mut flows: Vec<Value> = per_flow
        .iter()
        .map(|(name, f)| {
            refs.push(format!("flow:{name}"));
            json!({ "flow": name, "critical": registry.get(name).is_some_and(|r| r["critical"] == true), "runs": f.runs, "outcomes": f.outcomes, "links": f.links,
                    "by_outcome": f.by_outcome })
        })
        .collect();
    flows.sort_by_key(|f| (f["critical"] != true, std::cmp::Reverse(f["runs"].as_i64().unwrap_or(0))));

    // Before / after: whole hours around the hour the issue was first received in.
    let anchor = hour_floor(first_seen_at);
    let before = (anchor - Duration::hours(hours), anchor);
    let after_end = (anchor + Duration::hours(hours)).min(hour_floor(now) + Duration::hours(1));
    let mut ranked: Vec<(&(String, String, String), &i64)> = pairs.iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let considered = ranked.len();
    let mut before_after = Vec::new();
    for ((name, environment, platform), _) in ranked.into_iter().take(max_pairs) {
        let scoped = |from, to| Filter { environment: Some(environment.as_str()), platform: Some(platform.as_str()), release: None, from, to };
        let b = read::stats(tx, project_id, &scoped(before.0, before.1), Some(name), GroupBy::Release).await?;
        let a = read::stats(tx, project_id, &scoped(anchor, after_end), Some(name), GroupBy::Release).await?;
        let sum = |m: &BTreeMap<String, FlowStats>, keep: &dyn Fn(&str) -> bool| {
            let mut total = FlowStats::default();
            m.iter().filter(|(r, _)| keep(r)).for_each(|(_, s)| total.add(s));
            total
        };
        let (b_all, a_all) = (sum(&b, &|_| true), sum(&a, &|_| true));
        let ((b_mix, b_dominant), (a_mix, a_dominant)) = (mix(&b), mix(&a));
        let comparisons = compare(&b_all, &a_all);
        let mix_changed = b_dominant.is_some() && a_dominant.is_some() && b_dominant != a_dominant;
        if mix_changed && !worse_in(&comparisons).is_empty() {
            warnings.push(format!(
                "{name}: most runs before the issue came from release {} and most runs after it from {}. The difference may be the release, not this issue — see `first_release_vs_others` and GET …/releases/{{release}}/flow-impact.",
                b_dominant.as_deref().filter(|r| !r.is_empty()).unwrap_or("(none)"),
                a_dominant.as_deref().filter(|r| !r.is_empty()).unwrap_or("(none)")
            ));
        }
        // Like with like: the release the issue first appeared in against every other release
        // in the same hours after it appeared — the split a staged rollout allows.
        let like = first_release.as_deref().filter(|r| a.contains_key(*r) && a.len() > 1).map(|r| {
            let (inside, others) = (sum(&a, &|x| x == r), sum(&a, &|x| x != r));
            json!({ "release": r, "window": { "from": anchor, "to": after_end },
                    "in_release": inside.to_json(), "other_releases": others.to_json(), "comparisons": compare(&others, &inside),
                    "note": "`before` is every other release and `after` the issue's first release, both in the hours after the issue appeared" })
        });
        refs.push(format!("flow:{name}"));
        before_after.push(json!({
            "flow": name, "environment": Some(environment).filter(|e| !e.is_empty()), "platform": Some(platform).filter(|p| !p.is_empty()),
            "critical": registry.get(name).is_some_and(|r| r["critical"] == true),
            "before": merge(json!({ "from": before.0, "to": before.1 }), b_all.to_json()),
            "after": merge(json!({ "from": anchor, "to": after_end }), a_all.to_json()),
            "comparisons": comparisons,
            "worse": worse_in(&comparisons),
            "release_mix": { "before": b_mix, "after": a_mix, "dominant_release_changed": mix_changed },
            "first_release_vs_others": like,
        }));
    }
    for s in &signals {
        refs.extend(s["key"].as_str().filter(|_| s["signal"].as_str().and_then(Signal::parse).is_some_and(Signal::is_flow)).map(|k| format!("flow:{k}")));
    }

    let unmatched = (linked.operations_direct + linked.operations_caused - linked.operations_matched).max(0);
    if unmatched > 0 {
        warnings.push(format!(
            "{unmatched} operation(s) of this issue's errors are not tracked flow runs: their events were sampled out or over quota, they are older than the {run_retention}-day run retention, or the operation id was set without startOperation. The linked run counts are lower bounds."
        ));
    }
    if linked.truncated {
        warnings.push(format!("Only {} operations of the issue were looked up; the linked run counts are lower bounds.", read::MAX_ISSUE_OPERATIONS));
    }
    if considered > max_pairs {
        warnings.push(format!(
            "{considered} flow × scope combinations are linked to the issue; before/after was computed for the {max_pairs} with the most linked runs."
        ));
    }
    if before.0 < store::upkeep::compaction_cutoff(now) {
        warnings.push(format!(
            "Hours before {} are stored per day (split where a release appeared): a stored day that straddles the issue's first hour is counted wholly before or after it, by its start.",
            store::upkeep::compaction_cutoff(now).to_rfc3339()
        ));
    }
    if anchor < now - Duration::days(maintenance::Retention::default().aggregate_days) {
        warnings.push("The issue was first seen before the rollup retention: there is no `before` to compare with.".into());
    }
    let status = match (signals.is_empty(), flows.is_empty()) {
        (false, _) => "signal",
        (true, false) => "flows_affected",
        (true, true) => "no_flow_linked",
    };
    if status == "no_flow_linked" {
        warnings.push(
            "No error of this issue was captured inside a tracked operation (or proven to cause one that was). That is not evidence that no business flow was affected: only that the SDK did not link them."
                .into(),
        );
    }
    let data = json!({
        "issue_id": issue_id,
        "status": status,
        "anchor": { "first_seen_at": first_seen_at, "first_release": first_release, "window_hours": hours },
        "linked": { "flows": flows,
                    "operations": { "of_the_issue": linked.operations_direct, "of_errors_it_provably_caused": linked.operations_caused,
                                    "tracked_as_flow_runs": linked.operations_matched } },
        "before_after": before_after,
        "signals": signals,
    });
    let coverage = json!({
        "thresholds": thresholds(),
        "linked_runs": if unmatched > 0 || linked.truncated { "lower_bound" } else { "exact" },
        "links": "operation_id (the SDK stamped the error with the operation it was captured in) and proven causal links (docs/adr/0011); never time alone",
        "before_after": "whole hours; the hour the issue was first received in belongs to `after`. Server receive time, all releases of the scope",
        "run_retention_days": run_retention,
    });
    Ok(IssueImpact { data, refs, warnings, coverage, truncated: linked.truncated || considered > max_pairs })
}

pub(crate) async fn issue_impact_envelope(ctx: &ReadCtx<'_>, issue: &str, window_hours: Option<i64>) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (_, id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let impact = issue_impact(&mut tx, ctx.project.id, id, window_hours, MAX_BEFORE_AFTER).await?;
    // The comparisons cover the hours around the issue: label them by what was shed then.
    let anchor = impact.data["anchor"]["first_seen_at"].as_str().and_then(|s| s.parse::<DateTime<Utc>>().ok()).unwrap_or_else(Utc::now);
    let hours = impact.data["anchor"]["window_hours"].as_i64().unwrap_or(DEFAULT_WINDOW_HOURS);
    let (coverage, shed_warnings) =
        flow_coverage(&shed(&mut tx, ctx.project.id, anchor - Duration::hours(hours), (anchor + Duration::hours(hours)).min(Utc::now())).await?);
    let mut env = Envelope::new(impact.data);
    signal_refs(env.data["signals"].as_array().map(Vec::as_slice).unwrap_or_default(), &mut env.evidence_refs);
    env.evidence_refs.extend(impact.refs);
    env.coverage = merge(coverage, impact.coverage);
    env.truncated = impact.truncated;
    env.warnings = impact.warnings;
    env.warnings.extend(shed_warnings);
    env.warnings.push(STATISTICS_NOTICE.into());
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env)
}

/// The flow part of the investigation bundle (and through it of the handoff): which flows the
/// issue's errors happened in and whether those flows got worse when it appeared. Small on
/// purpose; the full answer is one call away.
pub(crate) async fn bundle_summary(tx: &mut Tx, project_slug: &str, project_id: Uuid, issue_id: Uuid) -> ApiResult<(Value, Vec<String>)> {
    let impact = issue_impact(tx, project_id, issue_id, None, BUNDLE_BEFORE_AFTER).await?;
    let d = &impact.data;
    let flows: Vec<Value> = d["linked"]["flows"]
        .as_array()
        .into_iter()
        .flatten()
        .take(BUNDLE_FLOWS)
        .map(|f| {
            json!({ "flow": f["flow"], "ref": format!("flow:{}", f["flow"].as_str().unwrap_or_default()), "critical": f["critical"], "runs": f["runs"],
                         "outcomes": f["outcomes"], "links": f["links"] })
        })
        .collect();
    let rates = |side: &Value| {
        json!({ "settled_runs": side["runs"]["settled"], "completion": side["rates"]["completion"], "failure": side["rates"]["failure"],
                                       "abandonment": side["rates"]["abandonment"], "p50_ms": side["duration_ms"]["p50"], "p95_ms": side["duration_ms"]["p95"] })
    };
    let before_after: Vec<Value> = d["before_after"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|b| {
            json!({ "flow": b["flow"], "environment": b["environment"], "platform": b["platform"], "before": rates(&b["before"]), "after": rates(&b["after"]),
                    "findings": { "failure": b["comparisons"]["failure"]["finding"], "abandonment": b["comparisons"]["abandonment"]["finding"],
                                  "completion": b["comparisons"]["completion"]["finding"], "duration": b["comparisons"]["duration"]["finding"] },
                    "worse": b["worse"], "dominant_release_changed": b["release_mix"]["dominant_release_changed"] })
        })
        .collect();
    let signals: Vec<Value> = d["signals"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            json!({ "signal": s["signal"], "key": s["key"], "environment": s["environment"], "platform": s["platform"], "state": s["state"],
                         "release": s["release"], "incidents": s["incidents"],
                         "latest": s["releases"][0]["evidence"].as_object().map(|e| json!({ "target": e.get("target"), "baseline": e.get("baseline"),
                                   "delta": e.get("delta"), "ratio": e.get("ratio"), "p_value": e.get("p_value"), "adoption": e.get("adoption") })) })
        })
        .collect();
    let worse = before_after.iter().filter(|b| b["worse"].as_array().is_some_and(|w| !w.is_empty())).count();
    let summary = match d["status"].as_str() {
        Some("signal") => "This issue is a regression signal computed by Argus from flow or performance rollups; it has no error events.".to_string(),
        Some("flows_affected") => format!(
            "Errors of this issue were captured inside {} business flow(s); {worse} of the {} flow × scope comparison(s) around its first sighting are worse after it.",
            d["linked"]["flows"].as_array().map_or(0, Vec::len),
            before_after.len()
        ),
        _ => "No error of this issue was captured inside a tracked operation.".to_string(),
    };
    let data = json!({
        "status": d["status"], "summary": summary, "anchor": d["anchor"], "flows": flows, "before_after": before_after, "signals": signals,
        "operations": d["linked"]["operations"], "linked_runs": impact.coverage["linked_runs"], "warnings": impact.warnings,
        "full": format!("/api/v1/projects/{project_slug}/issues/{issue_id}/flow-impact"),
        "note": "Flows are linked through operation_id and proven causal links only. `worse` is a statistical finding at Argus' thresholds, not a cause.",
    });
    let mut refs = impact.refs;
    refs.retain(|r| r.starts_with("flow:"));
    Ok((data, refs))
}

/// The bundle summary when the byte budget is tight: which flows, and which of them got worse.
pub(crate) fn slim_summary(summary: &Value) -> Value {
    let names = |key: &str, keep: &dyn Fn(&Value) -> bool| {
        summary[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| keep(v))
            .filter_map(|v| v["flow"].as_str().or(v["key"].as_str()))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    json!({
        "status": summary["status"],
        "flows": names("flows", &|_| true),
        "worse_after_the_issue": names("before_after", &|b| b["worse"].as_array().is_some_and(|w| !w.is_empty())),
        "signals": names("signals", &|_| true),
        "omitted": "details over byte budget; use get_flow_impact",
    })
}

// ---------------------------------------------------------------------------------------------
// GET /releases/{release}/flow-impact
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct ScopeParams {
    environment: Option<String>,
    platform: Option<String>,
}

async fn release_flow_impact(
    State(state): State<SharedState>,
    Path((project, release)): Path<(String, String)>,
    Query(p): Query<ScopeParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(release_impact_envelope(&ReadCtx::of(&state, &access).await, &release, opt(&p.environment), opt(&p.platform)).await?.into_json())
}

fn adoption_warning(label: &str, adoption: &Value, warnings: &mut Vec<String>) {
    let (Some(share), Some(stage)) = (adoption["share"].as_f64(), adoption["stage"].as_str()) else {
        warnings.push(format!(
            "{label}: no traffic of the environment + platform in the last {} hours, so the release's adoption is unknown.",
            adoption["window_hours"]
        ));
        return;
    };
    if stage == "staged" {
        warnings.push(format!(
            "{label}: the release carries {:.1} % of the scope's {} in the last {} hours ({} of {}). Keys without enough data are `awaiting_adoption`; where the previous release still runs, the comparison is against its traffic in the same hours.",
            share * 100.0,
            adoption["basis"].as_str().unwrap_or("traffic"),
            adoption["window_hours"],
            adoption["release"],
            adoption["all_releases"]
        ));
    }
}

fn scope_label(environment: &str, platform: &str) -> String {
    format!("{} / {}", if environment.is_empty() { "(no environment)" } else { environment }, if platform.is_empty() { "(no platform)" } else { platform })
}

/// Every flow of a release next to its baseline, per environment + platform: the comparison
/// the worker stores verdicts from, computed now from the same rollups.
pub(crate) async fn release_impact_envelope(ctx: &ReadCtx<'_>, release: &str, environment: Option<&str>, platform: Option<&str>) -> ApiResult<Envelope> {
    let project_id = ctx.project.id;
    let now = Utc::now();
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let scopes = read::release_scopes(&mut tx, project_id, release, environment, platform).await?;
    if scopes.is_empty() {
        return Err(ApiError::not_found("release"));
    }
    let mut env = Envelope::new(Value::Null);
    env.truncated = scopes.len() > MAX_RELEASE_SCOPES;
    let mut out = Vec::new();
    let mut earliest: Option<DateTime<Utc>> = None;
    for (environment, platform) in scopes.iter().take(MAX_RELEASE_SCOPES) {
        let scope = Scope { environment, platform, release };
        let Some(view) = evaluate::compute(&mut tx, project_id, &scope, now).await? else { continue };
        let label = scope_label(environment, platform);
        earliest = Some(earliest.map_or(view.windows.horizon.max(view.windows.release_first), |e| e.min(view.windows.horizon.max(view.windows.release_first))));
        let adoption = view.adoption_json();
        adoption_warning(&label, &adoption, &mut env.warnings);
        let evidence_of = |sig: Signal, key: &str| {
            view.comparisons.iter().find(|c| c.signal == sig && c.key == key).map(|c| merge(c.evidence.clone(), json!({ "regressed": c.regressed })))
        };
        let flows: Vec<Value> = view
            .flows
            .iter()
            .map(|f| {
                env.evidence_refs.push(format!("flow:{}", f.flow));
                let baseline = f.baseline.as_ref().map(|(kind, rel, stats)| {
                    merge(json!({ "kind": kind.as_str(), "release": rel.as_deref().unwrap_or(release), "degraded": f.baseline_degraded }), stats.to_json())
                });
                json!({
                    "flow": f.flow, "critical": f.critical,
                    "after": merge(json!({ "release": release, "window": f.window.as_str() }), f.target.to_json()),
                    "before": baseline,
                    "comparisons": { "failure": evidence_of(Signal::FlowFailure, &f.flow), "abandonment": evidence_of(Signal::FlowAbandonment, &f.flow),
                                     "duration": evidence_of(Signal::FlowDuration, &f.flow),
                                     "before_after": f.baseline.as_ref().map(|(_, _, stats)| compare(stats, &f.target)) },
                    "regressed": view.comparisons.iter().filter(|c| c.key == f.flow && c.signal.is_flow() && c.regressed).map(|c| c.signal.as_str()).collect::<Vec<_>>(),
                })
            })
            .collect();
        let latency: Vec<Value> =
            view.comparisons.iter().filter(|c| !c.signal.is_flow()).map(|c| merge(c.evidence.clone(), json!({ "regressed": c.regressed }))).collect();
        if view.truncated {
            env.warnings.push(format!("{label}: more than {} keys for a signal; the smallest were not compared.", evaluate::MAX_EVALUATED_KEYS));
        }
        if view.flows.is_empty() {
            env.warnings.push(format!("{label}: the release reported no operation (startOperation) in its observation window."));
        }
        let from = view.windows.horizon.max(view.windows.release_first);
        out.push(json!({
            "environment": Some(environment).filter(|e| !e.is_empty()), "platform": Some(platform).filter(|p| !p.is_empty()),
            "first_seen_at": view.first_seen_at,
            "adoption": adoption,
            "adoption_by_day": read::adoption_series(&mut tx, project_id, environment, platform, from - Duration::days(1)).await?,
            "baseline_candidates": view.earlier_releases,
            "windows": { "recent_from": view.windows.concurrent_recent_start(), "observation_from": from, "to": view.windows.now_hour + Duration::hours(1),
                         "previous_release_from": view.windows.historical_start, "previous_release_to": view.windows.release_first },
            "flows": flows,
            "latency": latency,
            "quota_dropped_domain_events": { "recent": view.quota_dropped.0, "observation": view.quota_dropped.1 },
        }));
    }
    let (coverage, shed_warnings) = flow_coverage(&shed(&mut tx, project_id, earliest.unwrap_or(now - Duration::hours(24)), now).await?);
    env.data = json!({ "release": release, "scopes": out });
    env.coverage = merge(
        coverage,
        json!({ "thresholds": thresholds(),
                "computed": "now, from the hour rollups; the verdicts the worker stored from the same comparison are in GET …/releases/{release}/regressions",
                "before": "`concurrent`: an earlier release in the same hours; `previous_release`: its 14 days before this release appeared; `same_release_earlier`: this release before its last 24 hours",
                "release_order": "first time the server saw the release in the environment + platform (not semver)" }),
    );
    if env.truncated {
        env.warnings
            .push(format!("The release reported in more than {MAX_RELEASE_SCOPES} environment + platform scopes; pass environment / platform for the others."));
    }
    env.warnings.extend(shed_warnings);
    env.warnings.push(STATISTICS_NOTICE.into());
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env)
}

// ---------------------------------------------------------------------------------------------
// Parts of other answers
// ---------------------------------------------------------------------------------------------

/// Adds the stored signal verdicts to the scopes of `GET …/releases/{release}/regressions`
/// (same envelope, new keys): `adoption`, and `signals` with the regressed, recovered and
/// superseded keys of the scope.
pub(crate) async fn attach_release_signals(
    tx: &mut Tx,
    project_id: Uuid,
    release: &str,
    environment: Option<&str>,
    platform: Option<&str>,
    scopes: &mut [Value],
    env: &mut Envelope,
) -> ApiResult<()> {
    let stored = read::release_signals(tx, project_id, release, environment, platform).await?;
    for scope in scopes.iter_mut() {
        let label = scope_label(scope["environment"].as_str().unwrap_or(""), scope["platform"].as_str().unwrap_or(""));
        let found = stored.iter().find(|s| s["environment"] == scope["environment"] && s["platform"] == scope["platform"]);
        let rows = found.and_then(|s| s["signals"].as_array()).map(Vec::as_slice).unwrap_or_default();
        let summary = found.map(|s| &s["summary"]).filter(|s| s.is_object());
        let of = |verdict: &str| rows.iter().filter(|r| r["verdict"] == verdict).cloned().collect::<Vec<Value>>();
        let class = |r: &&Value| match r["signal"].as_str().and_then(Signal::parse) {
            Some(Signal::FlowFailure) => "flow_failure",
            Some(Signal::FlowAbandonment) => "flow_abandonment",
            Some(Signal::FlowErrorCode) => "flow_error_code",
            _ => "latency",
        };
        let regressed = of("regressed");
        let mut signals = json!({
            "status": if summary.is_some() { "evaluated" } else { "pending" },
            "evaluated_at": found.map(|s| s["evaluated_at"].clone()),
            "counts": summary.map(|s| s["counts"].clone()),
            "regressed": regressed.len(),
            "recovered": of("recovered"),
            "superseded": of("superseded"),
            "keys_not_compared_over_limit": summary.is_some_and(|s| s["keys_not_compared_over_limit"] == true),
        });
        for name in ["flow_failure", "flow_abandonment", "flow_error_code", "latency"] {
            signals[name] = json!(regressed.iter().filter(|r| class(r) == name).collect::<Vec<_>>());
        }
        for r in rows {
            env.evidence_refs.extend(r["issue"]["id"].as_str().map(|id| format!("issue:{id}")));
            if r["signal"].as_str().and_then(Signal::parse).is_some_and(Signal::is_flow) {
                env.evidence_refs.extend(r["key"].as_str().map(|k| format!("flow:{k}")));
            }
        }
        match summary {
            Some(s) => {
                scope["adoption"] = s["adoption"].clone();
                adoption_warning(&label, &s["adoption"], &mut env.warnings);
                if s["keys_not_compared_over_limit"] == true {
                    env.warnings.push(format!("{label}: more than {} keys for a signal; the smallest were not compared.", evaluate::MAX_EVALUATED_KEYS));
                }
                let unreliable = s["counts"]["flow_abandonment"]["unreliable_coverage"].as_i64().unwrap_or(0);
                if unreliable > 0 {
                    warnings_unreliable(&label, unreliable, &mut env.warnings);
                }
            }
            None => {
                scope["adoption"] = Value::Null;
                env.warnings.push(format!("{label}: flow and latency signals have not been evaluated yet."));
            }
        }
        scope["health"] = scope_health(Some(scope), summary, Some(regressed.len() as i64));
        scope["signals"] = signals;
    }
    Ok(())
}

/// Release health of one scope (docs/adr/0030) from its two persisted evaluations: the error
/// verdicts (`status`, `summary`) and the signal summary. `regressed` / `not_release_specific`
/// signal counts come from the rows (`signals_regressed`), split as the summary attributes them.
pub(crate) fn scope_health(errors: Option<&Value>, signals: Option<&Value>, signals_regressed: Option<i64>) -> Value {
    let n = |v: Option<&Value>| v.and_then(Value::as_i64).unwrap_or(0);
    let counts = signals.map(|s| &s["counts"]);
    let sum_of = |label: &str| -> i64 { counts.and_then(Value::as_object).map_or(0, |o| o.values().map(|c| n(c.get(label))).sum()) };
    let judged = ["worse", "elevated", "not_worse"].iter().map(|l| sum_of(l)).sum::<i64>();
    let incident = signals.map_or(0, |s| n(s.pointer("/attribution/not_release_specific")));
    let regressed_rows = signals_regressed.unwrap_or_else(|| signals.map_or(0, |s| n(s.get("regressed"))));
    let telemetry = signals.map(|s| &s["telemetry"]);
    let error_counts = errors.map(|e| &e["summary"]["counts"]);
    let inputs = argus_domain::health::HealthInputs {
        signals_evaluated: signals.is_some(),
        signals_regressed: (regressed_rows - incident).max(0),
        signals_incident: incident.min(regressed_rows),
        signals_shared_incident: signals.map_or(0, |s| n(s.get("shared_incident"))),
        signals_judged: judged,
        signals_low_traffic: sum_of("insufficient_data") + sum_of("awaiting_adoption"),
        signals_unreliable: sum_of("unreliable_coverage"),
        signals_no_baseline: sum_of("no_baseline"),
        errors_status: errors.and_then(|e| e["status"].as_str()).unwrap_or("pending").to_string(),
        errors_regressed: n(error_counts.and_then(|c| c.get("regressed"))),
        errors_escalated: n(error_counts.and_then(|c| c.get("escalated"))),
        errors_introduced: errors.map_or(0, |e| n(e["summary"].get("introduced_material"))),
        errors_not_release_specific: n(error_counts.and_then(|c| c.get("not_release_specific"))),
        sdk_dropped: telemetry.map_or(0, |t| n(t.get("sdk_dropped"))),
        ingest_refused: telemetry.map_or(0, |t| n(t.get("ingest_refused"))),
        lost_share: telemetry.and_then(|t| t["lost_share"].as_f64()),
    };
    let h = argus_domain::health::health(&inputs);
    json!({
        "state": h.state.as_str(), "reasons": h.reasons, "summary": h.summary,
        "counts": {
            "signals_regressed": inputs.signals_regressed, "signals_not_release_specific": inputs.signals_incident,
            "signals_shared_incident": inputs.signals_shared_incident, "signals_awaiting_confirmation": signals.map_or(0, |s| n(s.get("awaiting_confirmation"))),
            "errors_regressed": inputs.errors_regressed, "errors_escalated": inputs.errors_escalated, "errors_introduced": inputs.errors_introduced,
            "errors_not_release_specific": inputs.errors_not_release_specific,
        },
        "telemetry": { "sdk_dropped": inputs.sdk_dropped, "ingest_refused": inputs.ingest_refused, "lost_share": inputs.lost_share },
    })
}

fn warnings_unreliable(label: &str, flows: i64, warnings: &mut Vec<String>) {
    warnings.push(format!(
        "{label}: abandonment was not judged for {flows} flow(s): `domain` events were rejected by a quota in the window, and a run whose result was dropped looks abandoned."
    ));
}

/// Per release: adoption and the number of regressed signal keys per scope (release list badges).
pub(crate) async fn release_badges(tx: &mut Tx, project_id: Uuid) -> ApiResult<Value> {
    Ok(read::release_signal_summaries(tx, project_id).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_are_whole_hours_within_retention() {
        let now: DateTime<Utc> = "2026-11-13T10:30:00Z".parse().unwrap();
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        let w = window(&FlowParams::default(), now);
        // The running hour is included; the default is the last 24 hours before its end.
        assert_eq!((w.from, w.to, w.clipped), (at("2026-11-12T11:00:00Z"), at("2026-11-13T11:00:00Z"), false));
        let w = window(&FlowParams { hours: Some(2), to: Some(at("2026-11-13T08:00:00Z")), ..Default::default() }, now);
        assert_eq!((w.from, w.to), (at("2026-11-13T06:00:00Z"), at("2026-11-13T08:00:00Z")));
        // A window older than the rollups is clipped and says so; a future end is the present.
        let w = window(&FlowParams { from: Some(at("2025-01-01T00:00:00Z")), to: Some(at("2027-01-01T00:00:00Z")), ..Default::default() }, now);
        assert!(w.clipped);
        assert_eq!((w.to, w.to - w.from), (at("2026-11-13T11:00:00Z"), Duration::days(90)));
        // Never empty.
        let w = window(&FlowParams { from: Some(at("2026-11-13T10:10:00Z")), to: Some(at("2026-11-13T10:20:00Z")), ..Default::default() }, now);
        assert_eq!(w.to - w.from, Duration::hours(1));
    }

    #[test]
    fn stuck_outcomes_are_validated() {
        let p = |s: &str| FlowParams { stuck: Some(s.into()), ..Default::default() };
        assert_eq!(stuck_outcomes(&FlowParams::default()).unwrap(), ["failed", "abandoned"]);
        assert_eq!(stuck_outcomes(&p("abandoned, open")).unwrap(), ["abandoned", "open"]);
        assert!(stuck_outcomes(&p("completed")).is_err());
        assert!(stuck_outcomes(&p("failed;drop table")).is_err());
    }

    #[test]
    fn release_mix_names_the_dominant_release() {
        let runs = |n: i64| FlowStats { started: n, ..Default::default() };
        let m = BTreeMap::from([("app@1".to_string(), runs(30)), ("app@2".to_string(), runs(70)), ("app@0".to_string(), runs(0))]);
        let (list, dominant) = mix(&m);
        assert_eq!(dominant.as_deref(), Some("app@2"));
        assert_eq!(list.len(), 2);
        assert_eq!((list[0]["release"].as_str(), list[0]["share"].as_f64()), (Some("app@2"), Some(0.7)));
        assert_eq!(mix(&BTreeMap::new()), (Vec::new(), None));
    }

    #[test]
    fn a_staged_release_says_so() {
        let mut w = Vec::new();
        adoption_warning(
            "production / ios",
            &json!({ "share": 0.1, "stage": "staged", "basis": "sessions", "release": 12, "all_releases": 120, "window_hours": 24 }),
            &mut w,
        );
        assert!(w[0].starts_with("production / ios: the release carries 10.0 % of the scope's sessions in the last 24 hours (12 of 120)"), "{}", w[0]);
        let mut w = Vec::new();
        adoption_warning("production / ios", &json!({ "share": 0.97, "stage": "full", "basis": "sessions", "window_hours": 24 }), &mut w);
        assert!(w.is_empty());
        adoption_warning("production / ios", &json!({ "share": null, "stage": "unknown", "window_hours": 24 }), &mut w);
        assert!(w[0].contains("adoption is unknown"));
    }
}

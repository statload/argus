//! Read side of the dependency context: the issue endpoint, the per-event section of the event
//! detail, and the summary the investigation bundle and the handoff embed. MCP
//! `get_dependency_context` and the triage tool of the same name are these functions behind a
//! GET and a `ReadCtx`.
//!
//! Everything here is counted from what the worker stored (`dependency_*` tables) and from the
//! baseline rollup; no raw event is read. A dependency call is citable as `dep:<fingerprint>`.

use argus_storage_postgres::Tx;
use argus_storage_postgres::dependencies::{self as store, BUCKETS, RollupRow};
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{Duration, NaiveDate, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

use super::model;
use crate::SharedState;
use crate::auth;
use crate::error::ApiResult;
use crate::query::{Envelope, ReadCtx, TIMELINE_RETENTION_DAYS, UNTRUSTED_NOTICE, load_issue};

/// Calls of each kind the bundle carries; the endpoint has the rest.
const BUNDLE_CAUSAL: usize = 5;
const BUNDLE_NEARBY: usize = 3;
const MAX_RELEASES_PER_BASELINE: usize = 5;

const CANNOT_CONCLUDE: &[&str] = &[
    "That a dependency call on the causal path is the root cause. It is the earliest failure the stored spans link to the error; why the statement was cancelled, the lock was held or the service answered 500 is not in this evidence.",
    "That an occurrence without a listed call had no failing dependency. Only instrumented clients produce spans, successful calls are sent only around errors, and the examination reads what had arrived when it ran.",
    "Anything about parameter values. A fingerprint is the shape of a statement: every execution of that shape shares it, whatever its parameters were, and Argus never receives them.",
    "That the share is exact. `n of m` counts the occurrences the worker examined; both are lower bounds of the truth.",
];
const BASELINE_NOTE: &str = "The baseline is counted by the SDK over EVERY call of the fingerprint (one histogram a minute, numbers only), not over the stored spans, which are a biased sample. Percentiles are interpolated inside fixed histogram buckets (1, 2, 5, 10, 20, 50, 100, 200, 500 ms, 1, 2, 5, 10, 30, 60 s).";

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/issues/{issue}/dependencies", get(issue_dependencies))
        .route("/projects/{project}/dependencies", get(list_dependencies))
        .route("/projects/{project}/dependencies/{fingerprint}", get(get_dependency))
}

// ---------------------------------------------------------------------------------------------
// Inspection view (P4 G10): every dependency of the project with its error rate and latency over
// a window, firing alert rules, and the issues it was on the causal path of.
// ---------------------------------------------------------------------------------------------

#[derive(serde::Deserialize, Default)]
struct WindowQuery {
    window: Option<String>,
    environment: Option<String>,
}

/// The window a request asked for.
struct Window {
    name: &'static str,
    from: chrono::DateTime<Utc>,
    to: chrono::DateTime<Utc>,
    daily: bool,
}

impl Window {
    fn parse(q: &WindowQuery, now: chrono::DateTime<Utc>) -> ApiResult<Window> {
        let bucket = store::window_bucket(now);
        let step = Duration::seconds(store::WINDOW_BUCKET_SECS);
        let to = bucket + step;
        Ok(match q.window.as_deref().unwrap_or("24h") {
            "1h" => Window { name: "1h", from: to - Duration::hours(1), to, daily: false },
            "24h" => Window { name: "24h", from: to - Duration::hours(24), to, daily: false },
            "7d" => {
                let today = now.date_naive();
                let from = (today - Duration::days(6)).and_hms_opt(0, 0, 0).unwrap_or_default().and_utc();
                Window { name: "7d", from, to: (today + Duration::days(1)).and_hms_opt(0, 0, 0).unwrap_or_default().and_utc(), daily: true }
            }
            _ => return Err(crate::error::ApiError::bad_request("invalid_window", "window must be 1h|24h|7d")),
        })
    }

    fn source<'a>(&self, environment: Option<&'a str>) -> store::Source<'a> {
        if self.daily { store::Source::Days { since: self.from.date_naive() } } else { store::Source::Windows { since: self.from, environment } }
    }

    fn json(&self) -> Value {
        json!({
            "name": self.name, "from": self.from, "to": self.to,
            "source": if self.daily { "daily_rollups" } else { "five_minute_windows" },
            "bucket_secs": if self.daily { 86_400 } else { store::WINDOW_BUCKET_SECS },
        })
    }
}

fn environment_of(q: &WindowQuery) -> ApiResult<Option<String>> {
    match q.environment.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) if e.chars().count() > 200 || e.chars().any(char::is_control) => {
            Err(crate::error::ApiError::bad_request("invalid_environment", "environment: up to 200 characters"))
        }
        other => Ok(other.map(str::to_string)),
    }
}

fn numbers(calls: i64, errors: i64, buckets: &[i64]) -> Value {
    let round = |v: Option<f64>, k: f64| v.map(|x| (x * k).round() / k);
    let n = argus_analysis::dependencies::alert::observe(calls, errors, buckets);
    let p50 = if n.calls > 0 { model::quantile(buckets, 0.5) } else { None };
    json!({ "calls": n.calls, "errors": n.errors, "error_rate": round(n.error_rate, 10_000.0), "p50_ms": round(p50, 10.0), "p95_ms": round(n.p95_ms, 10.0) })
}

const INSPECTION_NOTE: &str = "Counted by the SDKs over EVERY call (one histogram per fingerprint a minute, numbers only), not from the stored spans. Windows up to 24 h come from 5-minute buckets (kept two days), 7 days from the daily baseline. Percentiles are interpolated inside fixed histogram buckets; the overflow bucket reads as 60 s (at least).";
const INSPECTION_CANNOT_CONCLUDE: &[&str] = &[
    "Why the calls failed or were slow. The numbers count outcomes; the statement's parameters, the lock holder or the remote service's state are not captured.",
    "That calls without statistics did not happen: a process that exits before its first minute without flushing, or an SDK without the statistics, contributes nothing.",
    "That the listed issues were caused by this call: they had it on the causal path of examined occurrences, which is where the stored evidence starts (docs/adr/0016).",
];

fn not_applied_warning(window: &Window, environment: &Option<String>) -> Option<String> {
    (window.daily && environment.is_some()).then(|| {
        "The 7-day view is counted from the daily baseline, which is not split by environment: the environment filter does not apply to it.".to_string()
    })
}

async fn list_dependencies(
    State(state): State<SharedState>,
    Path(project): Path<String>,
    axum::extract::Query(q): axum::extract::Query<WindowQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let window = Window::parse(&q, Utc::now())?;
    let environment = environment_of(&q)?;
    let ctx = ReadCtx::of(&state, &access).await;
    let project_id = ctx.project.id;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let totals = store::totals(&mut tx, project_id, window.source(environment.as_deref()), None, None, false).await?;
    let fingerprints: Vec<String> = totals.iter().map(|t| t.key.clone()).collect();
    let catalog: HashMap<String, store::CatalogEntry> =
        store::catalog(&mut tx, project_id, &fingerprints).await?.into_iter().map(|c| (c.fingerprint.clone(), c)).collect();
    let issue_counts: HashMap<String, i64> = store::issue_counts_by_fingerprint(&mut tx, project_id, &fingerprints).await?.into_iter().collect();
    let firing = argus_storage_postgres::dependency_alerts::firing_by_fingerprint(&mut tx, project_id, &fingerprints).await?;
    let alert_issues = argus_storage_postgres::dependency_alerts::issues_by_fingerprint(&mut tx, project_id, &fingerprints).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;

    let mut rows: Vec<Value> = totals
        .iter()
        .map(|t| {
            let c = catalog.get(&t.key);
            let rules = firing.get(&t.key).cloned().unwrap_or_default();
            let mut v = numbers(t.calls, t.errors, &t.buckets);
            v["ref"] = json!(model::reference(&t.key));
            v["fingerprint"] = json!(t.key);
            v["system"] = json!(c.map(|c| c.system.clone()).unwrap_or_else(|| t.system.clone()));
            v["operation"] = json!(c.and_then(|c| c.operation.clone()));
            v["target"] = json!(c.and_then(|c| c.target.clone()));
            v["shape"] = json!(c.and_then(|c| c.shape.clone()).filter(|s| model::literal_free(s)));
            v["firing"] = json!(!rules.is_empty());
            v["firing_rules"] = json!(rules);
            v["alert_issue"] =
                alert_issues.get(&t.key).map(|i| json!({ "id": i["id"], "short_id": i["short_id"], "state": i["state"] })).unwrap_or(Value::Null);
            v["issues"] = json!(issue_counts.get(&t.key).copied().unwrap_or(0));
            v
        })
        .collect();
    rows.sort_by(|a, b| {
        b["firing"]
            .as_bool()
            .cmp(&a["firing"].as_bool())
            .then(b["errors"].as_i64().cmp(&a["errors"].as_i64()))
            .then(b["calls"].as_i64().cmp(&a["calls"].as_i64()))
            .then(a["fingerprint"].as_str().cmp(&b["fingerprint"].as_str()))
    });
    let capped = rows.len() as i64 >= store::MAX_FINGERPRINTS;
    let mut env = Envelope::new(json!({
        "window": window.json(), "environment": environment, "environment_applied": !window.daily,
        "dependencies": rows, "note": INSPECTION_NOTE,
    }));
    env.evidence_refs = fingerprints.iter().map(|f| model::reference(f)).collect();
    env.coverage = json!({ "fingerprints": fingerprints.len(), "capped": capped });
    env.truncated = capped;
    env.warnings.extend(not_applied_warning(&window, &environment));
    if capped {
        env.warnings.push(format!("Only the {} most called dependencies are listed.", store::MAX_FINGERPRINTS));
    }
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env.into_json())
}

async fn get_dependency(
    State(state): State<SharedState>,
    Path((project, fingerprint)): Path<(String, String)>,
    axum::extract::Query(q): axum::extract::Query<WindowQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    if !model::fingerprint_ok(&fingerprint) {
        return Err(crate::error::ApiError::bad_request("invalid_fingerprint", "fingerprint must be dp1 followed by 32 letters a-p"));
    }
    let window = Window::parse(&q, Utc::now())?;
    let environment = environment_of(&q)?;
    let ctx = ReadCtx::of(&state, &access).await;
    let project_id = ctx.project.id;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    if !store::known(&mut tx, project_id, &fingerprint).await? {
        return Err(crate::error::ApiError::not_found("dependency"));
    }
    let only = [fingerprint.clone()];
    let source = window.source(environment.as_deref());
    let total = store::totals(&mut tx, project_id, source, None, Some(&only), false).await?.pop().unwrap_or_default();
    let series = store::totals(&mut tx, project_id, source, None, Some(&only), true).await?;
    let catalog = store::catalog(&mut tx, project_id, &only).await?.pop();
    let baselines = Baselines::load(&mut tx, project_id, &only.iter().cloned().collect()).await?;
    let alerts = argus_storage_postgres::dependency_alerts::states_of(&mut tx, project_id, &fingerprint).await?;
    let alert_issue = argus_storage_postgres::dependency_alerts::issues_by_fingerprint(&mut tx, project_id, &only).await?.remove(&fingerprint);
    let issues = store::issues_of_fingerprint(&mut tx, project_id, &fingerprint, 50).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;

    let system = catalog.as_ref().map(|c| c.system.clone()).filter(|s| !s.is_empty()).or_else(|| Some(total.system.clone()).filter(|s| !s.is_empty()));
    let points: Vec<Value> = series
        .iter()
        .map(|p| {
            let n = numbers(p.calls, p.errors, &p.buckets);
            json!({ "at": p.key, "calls": n["calls"], "errors": n["errors"], "error_rate": n["error_rate"], "p95_ms": n["p95_ms"] })
        })
        .collect();
    let mut refs = vec![model::reference(&fingerprint)];
    refs.extend(issues.iter().filter_map(|i| i["id"].as_str().map(|id| format!("issue:{id}"))));
    refs.extend(alert_issue.as_ref().and_then(|i| i["id"].as_str()).map(|id| format!("issue:{id}")));
    let mut env = Envelope::new(json!({
        "ref": model::reference(&fingerprint), "fingerprint": fingerprint, "system": system,
        "operation": catalog.as_ref().and_then(|c| c.operation.clone()), "target": catalog.as_ref().and_then(|c| c.target.clone()),
        "shape": catalog.as_ref().and_then(|c| c.shape.clone()).filter(|s| model::literal_free(s)),
        "window": window.json(), "environment": environment, "environment_applied": !window.daily,
        "totals": numbers(total.calls, total.errors, &total.buckets),
        "series": points,
        "baseline": baselines.of(&fingerprint, None).0,
        "alerts": alerts,
        "alert_issue": alert_issue,
        "issues": issues,
        "note": INSPECTION_NOTE, "baseline_note": BASELINE_NOTE,
        "cannot_conclude": INSPECTION_CANNOT_CONCLUDE,
    }));
    env.evidence_refs = refs;
    env.coverage = json!({ "series_points": series.len(), "issues": env.data["issues"].as_array().map_or(0, Vec::len) });
    env.warnings.extend(not_applied_warning(&window, &environment));
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env.into_json())
}

async fn issue_dependencies(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(issue_envelope(&ReadCtx::of(&state, &access).await, &issue).await?.into_json())
}

#[derive(Debug, Clone, Default)]
struct Histogram {
    calls: i64,
    errors: i64,
    buckets: [i64; BUCKETS],
    last_day: Option<NaiveDate>,
}

impl Histogram {
    fn add(&mut self, row: &RollupRow) {
        self.calls += row.calls;
        self.errors += row.errors;
        for (slot, n) in self.buckets.iter_mut().zip(&row.buckets) {
            *slot += n.max(&0);
        }
        self.last_day = self.last_day.max(Some(row.day));
    }

    fn json(&self) -> Value {
        let round = |v: Option<f64>| v.map(|x| (x * 10.0).round() / 10.0);
        json!({
            "calls": self.calls, "errors": self.errors,
            "error_rate": if self.calls > 0 { Some(((self.errors as f64 / self.calls as f64) * 10_000.0).round() / 10_000.0) } else { None },
            "p50_ms": round(model::quantile(&self.buckets, 0.5)), "p95_ms": round(model::quantile(&self.buckets, 0.95)),
        })
    }
}

/// Baselines of a set of fingerprints over the retention window: all releases together, and
/// the releases that made the most calls.
struct Baselines {
    by_fingerprint: HashMap<String, (Histogram, BTreeMap<String, Histogram>)>,
    capped: bool,
}

impl Baselines {
    async fn load(tx: &mut Tx, project_id: Uuid, fingerprints: &BTreeSet<String>) -> ApiResult<Baselines> {
        let since = (Utc::now() - Duration::days(TIMELINE_RETENTION_DAYS)).date_naive();
        let list: Vec<String> = fingerprints.iter().cloned().collect();
        let (rows, capped) = store::rollups(tx, project_id, &list, since).await?;
        let mut by_fingerprint: HashMap<String, (Histogram, BTreeMap<String, Histogram>)> = HashMap::new();
        for row in &rows {
            let entry = by_fingerprint.entry(row.fingerprint.clone()).or_default();
            entry.0.add(row);
            entry.1.entry(row.release.clone()).or_default().add(row);
        }
        Ok(Baselines { by_fingerprint, capped })
    }

    /// `(baseline, comparison)` for a call of `fingerprint` that took `duration_ms`.
    fn of(&self, fingerprint: &str, duration_ms: Option<f64>) -> (Value, Value) {
        let Some((all, releases)) = self.by_fingerprint.get(fingerprint).filter(|(all, _)| all.calls > 0) else {
            return (Value::Null, Value::Null);
        };
        let mut by_release: Vec<(&String, &Histogram)> = releases.iter().collect();
        by_release.sort_by(|a, b| b.1.calls.cmp(&a.1.calls).then(a.0.cmp(b.0)));
        let mut baseline = all.json();
        baseline["window_days"] = json!(TIMELINE_RETENTION_DAYS);
        baseline["source"] = json!("sdk_call_statistics");
        baseline["by_release"] = json!(
            by_release
                .iter()
                .take(MAX_RELEASES_PER_BASELINE)
                .map(|(release, h)| {
                    let mut v = h.json();
                    v["release"] = if release.is_empty() { Value::Null } else { json!(release) };
                    v["last_day"] = json!(h.last_day);
                    v
                })
                .collect::<Vec<_>>()
        );
        let (p50, p95) = (model::quantile(&all.buckets, 0.5), model::quantile(&all.buckets, 0.95));
        let comparison = match (duration_ms, p50, p95) {
            (Some(d), Some(p50), Some(p95)) => json!({
                "times_p50": if p50 > 0.0 { Some(((d / p50) * 10.0).round() / 10.0) } else { None },
                "above_p95": d > p95,
            }),
            _ => Value::Null,
        };
        (baseline, comparison)
    }
}

fn what(system: &Value, error_class: &Value, failed: bool, slow: bool) -> String {
    let system = system.as_str().unwrap_or("dependency");
    match (failed, error_class.as_str(), slow) {
        (true, Some(class), _) => format!("a failed {system} call (`{class}`)"),
        (true, None, _) => format!("a failed {system} call"),
        (false, _, true) => format!("a slow {system} call"),
        (false, Some(class), false) => format!("a {system} call answered `{class}`"),
        (false, None, false) => format!("a {system} call"),
    }
}

fn on(shape: &Value, target: &Value) -> String {
    match (shape.as_str(), target.as_str()) {
        (Some(s), _) => format!(" on `{s}`"),
        (None, Some(t)) => format!(" on {t}"),
        (None, None) => String::new(),
    }
}

/// One group of the issue's stored rows as the answer shows it.
fn group_entry(g: &Value, examined: i64, baselines: &Baselines) -> Value {
    let fingerprint = g["fingerprint"].as_str().unwrap_or_default();
    let occurrences = g["occurrences"].as_i64().unwrap_or(0);
    let causal = g["relation"] == "causal_path";
    let (failed, slow) = (g["failed"].as_i64().unwrap_or(0) > 0, g["slow"].as_i64().unwrap_or(0) > 0);
    let (baseline, comparison) = baselines.of(fingerprint, g["duration_ms"]["p50"].as_f64());
    let verb = if causal { "follow" } else { "share a trace with" };
    let mut statement = format!(
        "{occurrences} of {examined} examined occurrence(s) {verb} {}{}",
        what(&g["system"], &g["error_class"], failed, slow),
        on(&g["shape"], &g["target"])
    );
    if causal {
        let proven = g["proven"].as_i64().unwrap_or(0);
        statement.push_str(&if proven == occurrences {
            " (proven by the causal graph)".to_string()
        } else {
            format!(" (proven in {proven}, inferred in {})", occurrences - proven)
        });
    } else {
        statement.push_str(" (same trace only: no identifier links the call to the error)");
    }
    let mut v = json!({
        "ref": model::reference(fingerprint), "fingerprint": fingerprint,
        "system": g["system"], "operation": g["operation"], "target": g["target"], "shape": g["shape"],
        "relation": g["relation"], "error_class": g["error_class"],
        "occurrences": occurrences, "of_examined": examined,
        "calls": g["calls"], "failed": g["failed"], "slow": g["slow"],
        "duration_ms": g["duration_ms"], "baseline": baseline, "vs_baseline": comparison,
        "statement": statement,
        "sample": g["sample"], "first_observed_at": g["first_observed_at"], "last_observed_at": g["last_observed_at"],
    });
    if causal {
        v["strength"] = json!({ "proven": g["proven"], "inferred_only": g["inferred_only"] });
        v["rules"] = g["rules"].clone();
    }
    v
}

/// The dependency context of one issue, shared by the endpoint and the bundle.
pub(crate) struct Context {
    pub(crate) data: Value,
    pub(crate) refs: Vec<String>,
    pub(crate) warnings: Vec<String>,
    pub(crate) coverage: Value,
}

pub(crate) async fn issue_context(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, total_occurrences: Option<i64>) -> ApiResult<Context> {
    let counts = store::issue_counts(tx, project_id, issue_id).await?;
    let examined = counts["examined"].as_i64().unwrap_or(0);
    let groups: Vec<&Value> = counts["groups"].as_array().into_iter().flatten().collect();
    let fingerprints: BTreeSet<String> = groups.iter().filter_map(|g| g["fingerprint"].as_str().map(str::to_string)).collect();
    let baselines = Baselines::load(tx, project_id, &fingerprints).await?;
    let entries: Vec<Value> = groups.iter().map(|g| group_entry(g, examined, &baselines)).collect();
    let (causal, nearby): (Vec<Value>, Vec<Value>) = entries.into_iter().partition(|e| e["relation"] == "causal_path");
    let with_causal = counts["with_causal_dependency"].as_i64().unwrap_or(0);

    let status = match (examined, causal.is_empty(), nearby.is_empty()) {
        (0, _, _) => "not_examined",
        (_, false, _) => "on_causal_path",
        (_, true, false) => "same_trace_only",
        (_, true, true) => "none_found",
    };
    let summary = match status {
        "not_examined" => {
            "No occurrence of this issue has been examined for dependency calls yet (the worker examines an occurrence some seconds after it is grouped)."
                .to_string()
        }
        "on_causal_path" => format!("{}.", causal[0]["statement"].as_str().unwrap_or_default()),
        "same_trace_only" => format!(
            "No failed or slow dependency call is on the causal path of the {examined} examined occurrence(s). {}.",
            nearby[0]["statement"].as_str().unwrap_or_default()
        ),
        _ => format!("No failed or slow dependency call was found around the {examined} examined occurrence(s)."),
    };

    let mut refs = Vec::new();
    for e in causal.iter().chain(&nearby) {
        refs.extend(e["ref"].as_str().map(str::to_string));
        refs.extend(e["sample"]["event_id"].as_str().map(|id| format!("event:{id}")));
    }
    let mut warnings = Vec::new();
    if counts["capped"] == true {
        warnings.push(format!("Counts cover the newest {} stored rows of this issue.", store::MAX_ROLLUP_ROWS));
    }
    if baselines.capped {
        warnings.push("The baseline was computed from a capped number of daily rows: some releases may be missing from it.".into());
    }
    let without_baseline = fingerprints.iter().filter(|f| baselines.of(f, None).0.is_null()).count();
    if without_baseline > 0 {
        warnings.push(format!(
            "{without_baseline} of {} call(s) have no baseline: no call statistics for that fingerprint were received in the last {TIMELINE_RETENTION_DAYS} days (an SDK without the statistics, or a process that exited before its first minute).",
            fingerprints.len()
        ));
    }
    let attempts = counts["attempts"].clone();
    let queue = if attempts.as_array().is_some_and(|a| !a.is_empty()) {
        json!({
            "attempts": attempts,
            "note": "The queue job attempts this issue's occurrences were reported in. `exhausted` is proven when the integration's retries_exhausted event names the error (`retries_exhausted_event`), otherwise it is the attempt counter's word (`attempts_estimate`). One attempt's failure is not the cause of the next attempt's (docs/adr/0011).",
        })
    } else {
        Value::Null
    };
    let data = json!({
        "status": status,
        "summary": summary,
        "occurrences": { "examined": examined, "total": total_occurrences, "with_causal_dependency": with_causal, "with_any_dependency": counts["with_any_dependency"] },
        "on_causal_path": causal,
        "in_same_trace": nearby,
        "queue": queue,
        "baseline_note": BASELINE_NOTE,
        "cannot_conclude": CANNOT_CONCLUDE,
    });
    let coverage = json!({
        "examined_occurrences": examined, "total_occurrences": total_occurrences, "capped": counts["capped"],
        "calls_with_baseline": fingerprints.len() - without_baseline, "calls_without_baseline": without_baseline,
        "baseline_window_days": TIMELINE_RETENTION_DAYS,
    });
    Ok(Context { data, refs, warnings, coverage })
}

pub(crate) async fn issue_envelope(ctx: &ReadCtx<'_>, issue: &str) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (issue_data, issue_id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let c = issue_context(&mut tx, ctx.project.id, issue_id, issue_data["occurrence_count"].as_i64()).await?;
    let mut env = Envelope::new(c.data);
    env.data["issue"] = json!({ "id": issue_id, "short_id": issue_data["short_id"], "title": issue_data["title"] });
    env.evidence_refs = c.refs;
    env.evidence_refs.push(format!("issue:{issue_id}"));
    env.coverage = c.coverage;
    env.warnings = c.warnings;
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env)
}

/// The dependency calls stored for ONE error occurrence (`data.dependencies` of the event
/// detail). `Null` for an event the examination does not apply to.
pub(crate) async fn event_section(tx: &mut Tx, project_id: Uuid, event_id: Uuid, kind: Option<&str>) -> ApiResult<Value> {
    if !matches!(kind, Some("error" | "crash")) {
        return Ok(Value::Null);
    }
    let Some(stored) = store::event_calls(tx, project_id, event_id).await? else {
        return Ok(json!({
            "status": "not_examined", "on_causal_path": [], "in_same_trace": [],
            "note": "This occurrence has not been examined for dependency calls (yet): the worker does so some seconds after grouping, and only for events that are an occurrence of an issue.",
        }));
    };
    let calls: Vec<&Value> = stored["calls"].as_array().into_iter().flatten().collect();
    let fingerprints: BTreeSet<String> = calls.iter().filter_map(|c| c["fingerprint"].as_str().map(str::to_string)).collect();
    let baselines = Baselines::load(tx, project_id, &fingerprints).await?;
    let entry = |c: &Value| {
        let fingerprint = c["fingerprint"].as_str().unwrap_or_default();
        let (baseline, comparison) = baselines.of(fingerprint, c["duration_ms"].as_f64());
        json!({
            "ref": model::reference(fingerprint), "fingerprint": fingerprint, "call_event_id": c["call_event_id"],
            "system": c["system"], "operation": c["operation"], "target": c["target"], "shape": c["shape"],
            "relation": c["relation"], "strength": c["strength"], "rule": c["rule"],
            "failed": c["failed"], "slow": c["slow"], "error_class": c["error_class"], "duration_ms": c["duration_ms"],
            "baseline": baseline, "vs_baseline": comparison,
        })
    };
    let (causal, nearby): (Vec<Value>, Vec<Value>) = calls.iter().map(|c| entry(c)).partition(|e| e["relation"] == "causal_path");
    let status = match (causal.is_empty(), nearby.is_empty()) {
        (false, _) => "on_causal_path",
        (true, false) => "same_trace_only",
        (true, true) => "none_found",
    };
    Ok(json!({
        "status": status, "examined_at": stored["examined_at"], "job_attempt": stored["attempt"],
        "on_causal_path": causal, "in_same_trace": nearby,
        "note": "`on_causal_path`: the causal graph links the call to this error (strength and rule given). `in_same_trace`: a failed or slow call of the same trace that nothing links to it.",
    }))
}

fn brief(e: &Value) -> Value {
    json!({
        "ref": e["ref"], "system": e["system"], "operation": e["operation"], "target": e["target"], "shape": e["shape"],
        "error_class": e["error_class"], "occurrences": e["occurrences"], "of_examined": e["of_examined"], "strength": e["strength"],
        "duration_ms": e["duration_ms"],
        "baseline": if e["baseline"].is_object() { json!({ "p50_ms": e["baseline"]["p50_ms"], "p95_ms": e["baseline"]["p95_ms"], "calls": e["baseline"]["calls"], "error_rate": e["baseline"]["error_rate"] }) } else { Value::Null },
        "vs_baseline": e["vs_baseline"], "statement": e["statement"], "sample": e["sample"],
    })
}

/// `data.dependencies` of the investigation bundle: the strongest entries of each kind.
pub(crate) fn bundle_summary(c: &Context, project_slug: &str, issue_id: Uuid) -> (Value, Vec<String>) {
    let list = |key: &str, max: usize| -> (Vec<Value>, usize) {
        let all = c.data[key].as_array().map(Vec::as_slice).unwrap_or_default();
        (all.iter().take(max).map(brief).collect(), all.len())
    };
    let (causal, causal_total) = list("on_causal_path", BUNDLE_CAUSAL);
    let (nearby, nearby_total) = list("in_same_trace", BUNDLE_NEARBY);
    let mut refs = Vec::new();
    for e in causal.iter().chain(&nearby) {
        refs.extend(e["ref"].as_str().map(str::to_string));
    }
    let v = json!({
        "status": c.data["status"], "summary": c.data["summary"], "occurrences": c.data["occurrences"],
        "on_causal_path": causal, "on_causal_path_total": causal_total,
        "in_same_trace": nearby, "in_same_trace_total": nearby_total,
        "queue": c.data["queue"],
        "full": format!("/api/v1/projects/{project_slug}/issues/{issue_id}/dependencies"),
    });
    (v, refs)
}

/// The summary under byte pressure: what was found and where the rest is.
pub(crate) fn slim_summary(summary: &Value) -> Value {
    json!({
        "status": summary["status"], "summary": summary["summary"], "occurrences": summary["occurrences"],
        "note": "omitted: over byte budget; use get_dependency_context",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rollup(release: &str, day: &str, bucket: usize, calls: i64, errors: i64) -> RollupRow {
        let mut buckets = vec![0; BUCKETS];
        buckets[bucket] = calls;
        RollupRow { fingerprint: "f".into(), release: release.into(), day: day.parse().unwrap(), calls, errors, buckets }
    }

    fn baselines(rows: &[RollupRow]) -> Baselines {
        let mut by_fingerprint: HashMap<String, (Histogram, BTreeMap<String, Histogram>)> = HashMap::new();
        for row in rows {
            let entry = by_fingerprint.entry(row.fingerprint.clone()).or_default();
            entry.0.add(row);
            entry.1.entry(row.release.clone()).or_default().add(row);
        }
        Baselines { by_fingerprint, capped: false }
    }

    #[test]
    fn a_call_is_compared_with_every_call_of_its_fingerprint_and_split_by_release() {
        // 1,000 calls in (2, 5] ms on the old release; 100 in (200, 500] ms on the new one.
        let b = baselines(&[
            rollup("api@1.0.0", "2026-11-10", 2, 600, 0),
            rollup("api@1.0.0", "2026-11-11", 2, 400, 1),
            rollup("api@2.0.0", "2026-11-12", 8, 100, 9),
        ]);
        let (baseline, comparison) = b.of("f", Some(5003.0));
        assert_eq!((baseline["calls"].as_i64(), baseline["errors"].as_i64(), baseline["error_rate"].as_f64()), (Some(1100), Some(10), Some(0.0091)));
        assert_eq!(baseline["p50_ms"], 3.7);
        assert!((200.0..=500.0).contains(&baseline["p95_ms"].as_f64().unwrap()), "{baseline}");
        assert_eq!((baseline["source"].as_str(), baseline["window_days"].as_i64()), (Some("sdk_call_statistics"), Some(TIMELINE_RETENTION_DAYS)));
        // Releases by volume, each with its own percentiles: the regression is visible per release.
        let releases = baseline["by_release"].as_array().unwrap();
        assert_eq!(
            (releases[0]["release"].as_str(), releases[0]["calls"].as_i64(), releases[0]["last_day"].as_str()),
            (Some("api@1.0.0"), Some(1000), Some("2026-11-11"))
        );
        assert_eq!((releases[1]["release"].as_str(), releases[1]["p50_ms"].as_f64()), (Some("api@2.0.0"), Some(350.0)));
        assert_eq!(comparison["above_p95"], true);
        assert!(comparison["times_p50"].as_f64().unwrap() > 1000.0);
        assert_eq!(b.of("f", Some(3.0)).1["above_p95"], false);
        // Nothing to compare with is said, not invented.
        assert_eq!(b.of("unknown", Some(5.0)), (Value::Null, Value::Null));
        assert_eq!(b.of("f", None).1, Value::Null);
    }

    #[test]
    fn statements_say_how_many_and_how_strongly() {
        let none = baselines(&[]);
        let group = json!({
            "fingerprint": "dp1abcdefghijklmnopabcdefghijklmnop", "relation": "causal_path", "error_class": "57014 query_canceled",
            "system": "postgresql", "operation": "SELECT", "target": "offers", "shape": "SELECT … FROM offers WHERE id = ?",
            "occurrences": 9, "proven": 9, "inferred_only": 0, "calls": 9, "failed": 9, "slow": 9, "rules": ["span_parentage"],
            "duration_ms": { "p50": 5003.0, "max": 5010.0 }, "sample": { "event_id": "e1" },
        });
        let e = group_entry(&group, 10, &none);
        assert_eq!(
            e["statement"],
            "9 of 10 examined occurrence(s) follow a failed postgresql call (`57014 query_canceled`) on `SELECT … FROM offers WHERE id = ?` (proven by the causal graph)"
        );
        assert_eq!((e["ref"].as_str(), e["of_examined"].as_i64()), (Some("dep:dp1abcdefghijklmnopabcdefghijklmnop"), Some(10)));
        assert_eq!(e["strength"], json!({ "proven": 9, "inferred_only": 0 }));
        assert_eq!((e["baseline"].clone(), e["vs_baseline"].clone()), (Value::Null, Value::Null));

        let mut partly = group.clone();
        partly["proven"] = json!(6);
        assert!(group_entry(&partly, 10, &none)["statement"].as_str().unwrap().ends_with("(proven in 6, inferred in 3)"));

        let nearby = json!({ "fingerprint": "f", "relation": "same_trace", "system": "redis", "shape": "GET cart:*", "occurrences": 2, "failed": 0, "slow": 2, "calls": 2 });
        let e = group_entry(&nearby, 10, &none);
        assert_eq!(
            e["statement"],
            "2 of 10 examined occurrence(s) share a trace with a slow redis call on `GET cart:*` (same trace only: no identifier links the call to the error)"
        );
        assert!(e.get("strength").is_none(), "a same-trace call has no strength: nothing links it");
        // A withheld shape falls back to the target; neither is invented.
        let no_shape = json!({ "fingerprint": "f", "relation": "same_trace", "system": "postgresql", "target": "users", "error_class": "23505 unique_violation", "occurrences": 1, "failed": 1, "slow": 0 });
        assert!(group_entry(&no_shape, 1, &none)["statement"].as_str().unwrap().contains("(`23505 unique_violation`) on users "));
    }

    #[test]
    fn the_bundle_keeps_the_strongest_entries_and_says_how_many_there_are() {
        let entry = |i: usize, relation: &str| json!({ "ref": format!("dep:{i}"), "relation": relation, "statement": format!("s{i}"), "baseline": null });
        let c = Context {
            data: json!({ "status": "on_causal_path", "summary": "s0.", "occurrences": { "examined": 10 },
                          "on_causal_path": (0..8).map(|i| entry(i, "causal_path")).collect::<Vec<_>>(),
                          "in_same_trace": (8..10).map(|i| entry(i, "same_trace")).collect::<Vec<_>>(), "queue": null }),
            refs: vec![],
            warnings: vec![],
            coverage: json!({}),
        };
        let issue = Uuid::nil();
        let (summary, refs) = bundle_summary(&c, "shop", issue);
        assert_eq!((summary["on_causal_path"].as_array().unwrap().len(), summary["on_causal_path_total"].as_u64()), (BUNDLE_CAUSAL, Some(8)));
        assert_eq!((summary["in_same_trace"].as_array().unwrap().len(), summary["in_same_trace_total"].as_u64()), (2, Some(2)));
        assert_eq!(refs.len(), BUNDLE_CAUSAL + 2);
        assert_eq!(summary["full"], format!("/api/v1/projects/shop/issues/{issue}/dependencies"));
        let slim = slim_summary(&summary);
        assert_eq!((slim["status"].as_str(), slim["summary"].as_str()), (Some("on_causal_path"), Some("s0.")));
        assert!(slim.get("on_causal_path").is_none());
    }
}

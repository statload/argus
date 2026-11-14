//! What a release broke, who an issue affected, and whether a fix held (P3 D1/D2/D5).
//!
//! Verdicts are computed by the worker and only read here; rules and thresholds are in
//! `argus_domain::regression` and docs/adr/0007. Every number that can be short of the truth is
//! labelled in `coverage` and explained in `warnings` — a count is never silently a lower bound.

use argus_domain::regression as rules;
use argus_storage_postgres::impact::{self as impact_store, ImpactFilter};
use argus_storage_postgres::{Tx, maintenance, quota as quota_store, regressions};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, TIMELINE_RETENTION_DAYS, UNTRUSTED_NOTICE, load_issue, minute_floor};

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/releases/{release}/regressions", get(release_regressions))
        .route("/projects/{project}/issues/{issue}/impact", get(issue_impact))
        .route("/projects/{project}/issues/{issue}/fix-verification", get(fix_verification))
        .route("/projects/{project}/fix-verifications", get(list_fix_verifications))
}

/// The documented thresholds, repeated in every answer that depends on them.
fn thresholds() -> Value {
    json!({
        "min_sessions": rules::MIN_SESSIONS,
        "min_events": rules::MIN_EVENTS,
        "introduced_alpha": rules::INTRODUCED_ALPHA,
        "escalated_alpha": rules::ESCALATED_ALPHA,
        "escalation_rate_ratio": rules::ESCALATION_RATIO,
        "min_escalation_units": rules::MIN_ESCALATION_UNITS,
        "observation_days": rules::OBSERVATION_DAYS,
        "baseline_lookback_releases": rules::BASELINE_LOOKBACK,
        "verify_expected_recurrences": rules::VERIFY_EXPECTED_RECURRENCES,
    })
}

// ---------------------------------------------------------------------------------------------
// Impact (D2)
// ---------------------------------------------------------------------------------------------

pub(crate) struct Impact {
    pub data: Value,
    pub coverage: Value,
    pub warnings: Vec<String>,
}

fn n(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}

/// Sum of server-side drops for the given event kinds (`drop_summary().by_kind`).
fn dropped(drops: &Value, kinds: &[&str]) -> i64 {
    drops["by_kind"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|d| d["kind"].as_str().is_some_and(|k| kinds.contains(&k)))
        .map(|d| n(&d["count"]))
        .sum()
}

/// Labels each impact number `exact` or `lower_bound` and says why. Pure: `totals` and `ops`
/// are the storage results, `drops` the server's drop counters for the same window.
fn impact_coverage(totals: &Value, ops: &Value, drops: &Value, operation_names_expired: bool) -> (Value, Vec<String>) {
    let mut warnings = Vec::new();
    let label = |lower: bool| if lower { "lower_bound" } else { "exact" };

    let errors_dropped = dropped(drops, &["error", "crash"]);
    let sdk_drop_sessions = n(&totals["sessions_with_sdk_drops"]);
    let occurrences_low = errors_dropped > 0 || sdk_drop_sessions > 0;
    if errors_dropped > 0 {
        warnings.push(format!(
            "{errors_dropped} error event(s) were rejected by the project's error quota in the window (all issues together): occurrences, sessions and subjects are lower bounds."
        ));
    }
    if sdk_drop_sessions > 0 {
        warnings.push(format!(
            "{sdk_drop_sessions} affected session(s) reported that their SDK dropped events before delivery; occurrences are a lower bound if errors were among them."
        ));
    }

    let no_session = n(&totals["occurrences_without_session"]);
    let sessions_low = occurrences_low || no_session > 0;
    if no_session > 0 {
        warnings.push(format!(
            "{no_session} occurrence(s) carry no session id (backend errors, crashes before the session started): they are in no session count, so `sessions` is a lower bound."
        ));
    }

    let anonymous = n(&totals["anonymous_sessions"]);
    let no_subject = n(&totals["occurrences_without_subject"]);
    let subjects_low = occurrences_low || no_subject > 0;
    if no_subject > 0 {
        warnings.push(format!(
            "{no_subject} occurrence(s) carry no subject id ({anonymous} anonymous session(s)): `subjects` counts identified users only and is a lower bound of the users affected."
        ));
    }
    if n(&totals["subjects"]) > 0 {
        warnings.push("subject_id is an opaque, unverified client claim: `subjects` counts distinct ids, not verified people.".into());
    }

    let operations = n(&totals["operations"]);
    let resolved = n(&ops["resolved"]);
    let unnamed = n(&ops["unnamed"]);
    let telemetry_dropped = dropped(drops, &["domain"]);
    let outside = n(&totals["occurrences"]) - n(&totals["occurrences_with_operation"]);
    let operations_low = occurrences_low || unnamed > 0 || resolved < operations;
    if unnamed > 0 {
        let why = if telemetry_dropped > 0 {
            format!(" ({telemetry_dropped} domain events were sampled out or over quota in the window)")
        } else if operation_names_expired {
            " (operation events older than the timeline retention are gone)".to_string()
        } else {
            String::new()
        };
        warnings.push(format!(
            "{unnamed} affected operation(s) have no stored start/result event{why}: their name and outcome are unknown, so the per-name counts are lower bounds."
        ));
    }
    if resolved < operations {
        warnings.push(format!("Only the newest {resolved} of {operations} affected operations were looked up by name; per-name counts are lower bounds."));
    }
    if operations > 0 {
        warnings.push(
            "`critical` is reported by the SDK (startOperation(..., {critical: true})); SDK versions that do not send it make an operation look non-critical. Outcome `unknown` means no result event was stored: still running, crashed before finishing, or dropped.".into(),
        );
    }

    let coverage = json!({
        "time_basis": "client occurred_at",
        "occurrences": label(occurrences_low),
        "sessions": label(sessions_low),
        "subjects": label(subjects_low),
        "operations": label(operations_low),
        "counted_from": "occurrence ledger: one row per stored error event, exact under retries and reprocessing",
        "server_dropped_in_window": { "errors": errors_dropped, "domain_events": telemetry_dropped },
        "occurrences_outside_any_operation": outside,
        "occurrence_retention_days": maintenance::Retention::default().error_days,
        "operation_event_retention_days": TIMELINE_RETENTION_DAYS,
        "drop_counter_retention_days": TIMELINE_RETENTION_DAYS,
    });
    (coverage, warnings)
}

/// Impact of `issue_ids` (optionally only in one release) over a window clipped to retention.
pub(crate) async fn impact(
    tx: &mut Tx,
    project_id: Uuid,
    issue_ids: &[Uuid],
    release: Option<&str>,
    window: (Option<DateTime<Utc>>, Option<DateTime<Utc>>),
) -> ApiResult<Impact> {
    let now = Utc::now();
    let to = window.1.unwrap_or(now);
    let retention = maintenance::Retention::default();
    let floor = to - Duration::days(retention.error_days);
    let from = window.0.unwrap_or(floor).max(floor);
    let filter = ImpactFilter { issue_ids, release, from, to };
    let totals = impact_store::affected(tx, project_id, &filter).await?;
    let ops = impact_store::affected_operations(tx, project_id, &filter, now - Duration::days(TIMELINE_RETENTION_DAYS + 1)).await?;
    let drops = quota_store::drop_summary(tx, project_id, minute_floor(from), to).await?;
    let names_expired = from < now - Duration::days(TIMELINE_RETENTION_DAYS);
    let (mut coverage, mut warnings) = impact_coverage(&totals, &ops, &drops, names_expired);
    coverage["from"] = json!(from);
    coverage["to"] = json!(to);
    if window.0.is_some_and(|f| f < floor) {
        warnings.push(format!("The window was clipped to the last {} days: older occurrences are no longer stored.", retention.error_days));
    }

    let by_name = ops["by_name"].as_array().cloned().unwrap_or_default();
    let (critical, other): (Vec<Value>, Vec<Value>) = by_name.into_iter().partition(|o| o["critical"] == true);
    let data = json!({
        "window": { "from": from, "to": to },
        "release": release,
        "occurrences": totals["occurrences"],
        "sessions": totals["sessions"],
        "subjects": totals["subjects"],
        "unattributed": {
            "anonymous_sessions": totals["anonymous_sessions"],
            "occurrences_without_subject": totals["occurrences_without_subject"],
            "occurrences_without_session": totals["occurrences_without_session"],
        },
        "first_seen_at": totals["first_seen_at"],
        "last_seen_at": totals["last_seen_at"],
        "releases": totals["releases"],
        "by_release": totals["by_release"],
        "by_issue": totals["by_issue"],
        "operations": {
            "distinct": totals["operations"],
            "occurrences_in_operations": totals["occurrences_with_operation"],
            "unnamed": ops["unnamed"],
            "critical": critical,
            "other": other,
        },
    });
    Ok(Impact { data, coverage, warnings })
}

#[derive(Deserialize, Default)]
struct ImpactParams {
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    release: Option<String>,
}

async fn issue_impact(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    Query(p): Query<ImpactParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let release = p.release.as_deref().filter(|r| !r.is_empty());
    Ok(impact_envelope(&ReadCtx::of(&state, &access).await, &issue, release, (p.from, p.to)).await?.into_json())
}

pub(crate) async fn impact_envelope(
    ctx: &ReadCtx<'_>,
    issue: &str,
    release: Option<&str>,
    window: (Option<DateTime<Utc>>, Option<DateTime<Utc>>),
) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (_, id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let impact = impact(&mut tx, ctx.project.id, &[id], release, window).await?;
    let mut env = Envelope::new(impact.data);
    env.data["issue_id"] = json!(id);
    env.evidence_refs.push(format!("issue:{id}"));
    env.coverage = impact.coverage;
    env.warnings = impact.warnings;
    env.warnings.extend(ctx.flush_warning.clone());
    Ok(env)
}

// ---------------------------------------------------------------------------------------------
// Release regressions (D1)
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize, Default)]
struct ScopeParams {
    environment: Option<String>,
    platform: Option<String>,
}

fn scope_label(scope: &Value) -> String {
    format!("{} / {}", scope["environment"].as_str().unwrap_or("(no environment)"), scope["platform"].as_str().unwrap_or("(no platform)"))
}

/// Explains, per scope, why verdicts are present, absent or frozen.
fn scope_warnings(scope: &Value, warnings: &mut Vec<String>) {
    let label = scope_label(scope);
    match scope["status"].as_str() {
        Some("pending") => warnings.push(format!("{label}: not evaluated yet; the worker evaluates a release shortly after its events are processed.")),
        Some("insufficient_data") => warnings.push(format!(
            "{label}: {} sessions and {} telemetry events so far, below the minimum ({} sessions or {} events): no introduced/escalated verdict is given yet. Regressions of resolved issues are listed regardless.",
            n(&scope["volume"]["sessions"]),
            n(&scope["volume"]["events"]),
            rules::MIN_SESSIONS,
            rules::MIN_EVENTS
        )),
        Some("no_baseline") => warnings.push(format!(
            "{label}: none of the {} earlier release(s) of this environment + platform has enough traffic to compare against, so nothing can be called introduced or escalated.",
            n(&scope["summary"]["earlier_releases"])
        )),
        _ => {}
    }
    if scope["basis"] == "events" {
        warnings.push(format!(
            "{label}: no usable session counts, so rates are per stored telemetry event. Server-side sampling or quota settings that changed between the releases distort that denominator."
        ));
    }
    if scope["observation_open"] == false {
        warnings.push(format!("{label}: the release left its {}-day observation window; verdicts are frozen as of `evaluated_at`.", rules::OBSERVATION_DAYS));
    }
    if scope["evaluation_pending"] == true && scope["status"] != "pending" {
        warnings.push(format!("{label}: newer events are waiting for the next evaluation; verdicts are as of `evaluated_at`."));
    }
    if n(&scope["summary"]["counts"]["first_seen_unconfirmed"]) > 0 {
        warnings.push(format!(
            "{label}: `first_seen_unconfirmed` issues were first seen in this release, but the earlier releases had too little traffic to rule out that they simply had not shown up yet."
        ));
    }
    if scope["summary"]["issues_not_evaluated_over_limit"] == true {
        warnings.push(format!("{label}: more than {} issues in this release; only the largest were evaluated.", regressions::MAX_EVALUATED_ISSUES));
    }
}

async fn release_regressions(
    State(state): State<SharedState>,
    Path((project, release)): Path<(String, String)>,
    Query(p): Query<ScopeParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let ctx = ReadCtx::of(&state, &access).await;
    Ok(release_regressions_envelope(&ctx, &release, p.environment.as_deref(), p.platform.as_deref()).await?.into_json())
}

pub(crate) async fn release_regressions_envelope(ctx: &ReadCtx<'_>, release: &str, environment: Option<&str>, platform: Option<&str>) -> ApiResult<Envelope> {
    let project_id = ctx.project.id;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let mut scopes = regressions::release_regressions(&mut tx, project_id, release, environment, platform).await?;
    if scopes.is_empty() {
        return Err(ApiError::not_found("release"));
    }

    let mut env = Envelope::new(Value::Null);
    let mut broke: Vec<Uuid> = Vec::new();
    let mut truncated = false;
    for scope in &mut scopes {
        scope_warnings(scope, &mut env.warnings);
        let issues = scope["issues"].take();
        let issues = issues.as_array().map(Vec::as_slice).unwrap_or_default();
        let counts = &scope["summary"]["counts"];
        let listed: i64 = ["introduced", "regressed", "escalated", "first_seen_unconfirmed"].iter().map(|k| n(&counts[*k])).sum();
        truncated |= listed > issues.len() as i64;
        for verdict in ["introduced", "regressed", "escalated", "first_seen_unconfirmed"] {
            scope[verdict] = json!(issues.iter().filter(|i| i["verdict"] == verdict).collect::<Vec<_>>());
        }
        for issue in issues {
            let Some(id) = issue["issue_id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) else { continue };
            env.evidence_refs.push(format!("issue:{id}"));
            if let Some(event) = issue["regression"]["event_id"].as_str() {
                env.evidence_refs.push(format!("event:{event}"));
            }
            if issue["verdict"] != "first_seen_unconfirmed" {
                broke.push(id);
            }
        }
        if let Some(o) = scope.as_object_mut() {
            o.remove("issues");
        }
    }
    broke.sort();
    broke.dedup();
    // The same release judged on what is not an error: flow failure and abandonment rates,
    // durations, and how far the release is rolled out (docs/adr/0013).
    crate::flows::api::attach_release_signals(&mut tx, project_id, release, environment, platform, &mut scopes, &mut env).await?;

    // Who the verdict issues affected in this release, and in which business operations.
    let mut impact_data = Value::Null;
    let mut impact_coverage = Value::Null;
    if !broke.is_empty() {
        let impact = impact(&mut tx, project_id, &broke, Some(release), (None, None)).await?;
        let mut per_issue: HashMap<String, Value> = HashMap::new();
        match impact.data["by_issue"].as_array() {
            Some(rows) => per_issue.extend(rows.iter().filter_map(|r| r["issue_id"].as_str().map(|id| (id.to_string(), r.clone())))),
            // A single issue: the totals are its numbers.
            None => {
                per_issue.insert(broke[0].to_string(), impact.data.clone());
            }
        }
        for scope in &mut scopes {
            for verdict in ["introduced", "regressed", "escalated"] {
                for issue in scope[verdict].as_array_mut().into_iter().flatten() {
                    if let Some(row) = issue["issue_id"].as_str().and_then(|id| per_issue.get(id)) {
                        // Across every environment + platform of the release, unlike `sessions_affected`.
                        issue["subjects_affected"] = row["subjects"].clone();
                    }
                }
            }
        }
        impact_data = impact.data;
        impact_coverage = impact.coverage;
        env.warnings.extend(impact.warnings);
    }

    let first_seen = scopes.iter().filter_map(|s| s["first_seen_at"].as_str()).min().map(str::to_string);
    env.data = json!({
        "release": release,
        "first_seen_at": first_seen,
        "scopes": scopes,
        "impact": impact_data,
    });
    env.truncated = truncated;
    env.coverage = json!({
        "thresholds": thresholds(),
        "release_order": "first time the server saw the release in the environment + platform (not semver)",
        "verdicts": "computed by the worker from incremental rollups and stored; this call only reads them",
        "rollup_retention_days": maintenance::Retention::default().aggregate_days,
        "impact": impact_coverage,
        "signal_thresholds": crate::flows::thresholds(),
    });
    if truncated {
        env.warnings.push(format!("More than {} issues carry a verdict in a scope; only the largest are listed.", regressions::MAX_LISTED_ISSUES));
    }
    env.warnings.push(
        "`introduced` and `escalated` are statistical statements about observed traffic at the stated thresholds, not proof of where a defect was written. A staged rollout reaches different users than the previous release did.".into(),
    );
    env.warnings.extend(ctx.flush_warning.clone());
    env.warnings.push(UNTRUSTED_NOTICE.into());
    Ok(env)
}

// ---------------------------------------------------------------------------------------------
// Fix verification (D5)
// ---------------------------------------------------------------------------------------------

const VERIFIED_NOTICE: &str = "`verified` means: no recurrence while the fixed release (and later ones) carried `required_exposure` sessions/events — the traffic in which the pre-fix rate would have produced about three occurrences. It is evidence, not proof: a defect that needs rarer conditions can still be there.";

fn fix_refs(v: &Value, refs: &mut Vec<String>) {
    if let Some(id) = v["issue_id"].as_str() {
        refs.push(format!("issue:{id}"));
    }
    if let Some(event) = v["recurrence"]["event_id"].as_str() {
        refs.push(format!("event:{event}"));
    }
}

/// Errors the server rejected since the fix could have been the recurrence nobody saw.
pub(crate) async fn fix_warnings(tx: &mut Tx, project_id: Uuid, v: &Value, warnings: &mut Vec<String>) -> ApiResult<()> {
    let state = v["state"].as_str().unwrap_or_default();
    if !matches!(state, "verified" | "awaiting_traffic") {
        return Ok(());
    }
    let Some(resolved_at) = v["resolved_at"].as_str().and_then(|s| s.parse::<DateTime<Utc>>().ok()) else { return Ok(()) };
    let now = Utc::now();
    let from = resolved_at.max(now - Duration::days(TIMELINE_RETENTION_DAYS));
    let drops = quota_store::drop_summary(tx, project_id, minute_floor(from), now).await?;
    let errors = dropped(&drops, &["error", "crash"]);
    if errors > 0 {
        warnings.push(format!(
            "{errors} error event(s) were rejected by the project's error quota since the fix (last {TIMELINE_RETENTION_DAYS} days at most): a recurrence could be among them."
        ));
    }
    if v["basis"] == "events" {
        warnings.push("Traffic is counted in stored telemetry events (the issue's releases report no sessions); sampling or quota changes since the fix shift that count.".into());
    }
    Ok(())
}

async fn fix_verification(State(state): State<SharedState>, Path((project, issue)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(fix_verification_envelope(&ReadCtx::of(&state, &access).await, &issue).await?.into_json())
}

pub(crate) async fn fix_verification_envelope(ctx: &ReadCtx<'_>, issue: &str) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (issue_data, id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let found = regressions::fix_verification(&mut tx, ctx.project.id, id).await?;
    let mut env = Envelope::new(Value::Null);
    env.evidence_refs.push(format!("issue:{id}"));
    match found {
        Some(mut v) => {
            fix_refs(&v, &mut env.evidence_refs);
            fix_warnings(&mut tx, ctx.project.id, &v, &mut env.warnings).await?;
            // Whether the measured release is known to carry the fix commit, or only said to.
            crate::commits::observe::observe_fix(&mut tx, ctx.project.id, &mut v).await?;
            env.evidence_refs.extend(v["fix_attempt"]["observed"]["ref"].as_str().map(str::to_string));
            env.data = v;
        }
        None => {
            env.data = json!({ "issue_id": id, "issue_state": issue_data["state"], "state": Value::Null });
            env.warnings
                .push("The issue is not resolved: there is no fix to verify. Mark it resolved (optionally with resolved_in_release) to start tracking.".into());
        }
    }
    // The generated reproduction test run against the fixed build (docs/adr/0040): an extra signal,
    // labelled as such. `state` above stays the production traffic's verdict.
    let runs = argus_storage_postgres::repro_runs::list(&mut tx, ctx.project.id, id).await?;
    let attempt = env.data["fix_attempt"]["id"].as_str().map(str::to_string);
    let check = crate::repro::runs::fix_check(&runs, attempt.as_deref());
    if let Some(data) = env.data.as_object_mut()
        && !check.is_null()
    {
        data.insert("reproduction_test".into(), check);
    }
    env.coverage = json!({ "thresholds": thresholds(), "evaluated": "at read time, from the release traffic rollups" });
    env.warnings.push(VERIFIED_NOTICE.into());
    env.warnings.extend(ctx.flush_warning.clone());
    Ok(env)
}

#[derive(Deserialize, Default)]
struct FixListParams {
    state: Option<String>,
    limit: Option<i64>,
}

async fn list_fix_verifications(
    State(state): State<SharedState>,
    Path(project): Path<String>,
    Query(p): Query<FixListParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    if let Some(s) = &p.state
        && !matches!(s.as_str(), "awaiting_traffic" | "verified" | "recurred" | "not_tracked")
    {
        return Err(ApiError::bad_request("invalid_state", "state must be awaiting_traffic|verified|recurred|not_tracked"));
    }
    let flush_warning = crate::query::flush_drop_counters(&state).await;
    let limit = p.limit.unwrap_or(regressions::MAX_FIX_VERIFICATIONS).clamp(1, regressions::MAX_FIX_VERIFICATIONS);
    let mut tx = state.db.tenant_tx(access.project.tenant_id).await?;
    let mut rows = regressions::list_fix_verifications(&mut tx, access.project.id, limit).await?;
    let considered = rows.len() as i64;
    if let Some(wanted) = &p.state {
        rows.retain(|r| r["state"] == wanted.as_str());
    }
    let mut env = Envelope::new(Value::Null);
    for row in &rows {
        fix_refs(row, &mut env.evidence_refs);
        fix_warnings(&mut tx, access.project.id, row, &mut env.warnings).await?;
    }
    env.warnings.sort();
    env.warnings.dedup();
    env.data = json!(rows);
    // The newest fixes are examined; an older one is reachable through its issue.
    env.truncated = considered >= limit;
    env.coverage = json!({ "thresholds": thresholds(), "evaluated": "at read time, from the release traffic rollups", "fixes_considered": considered });
    env.warnings.push(VERIFIED_NOTICE.into());
    env.warnings.extend(flush_warning);
    Ok(env.into_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(v: Value) -> Value {
        let mut base = json!({ "occurrences": 10, "sessions": 4, "subjects": 3, "anonymous_sessions": 0, "occurrences_without_subject": 0,
                               "occurrences_without_session": 0, "sessions_with_sdk_drops": 0, "operations": 0, "occurrences_with_operation": 0 });
        for (k, val) in v.as_object().unwrap() {
            base[k] = val.clone();
        }
        base
    }

    #[test]
    fn impact_numbers_are_exact_only_when_nothing_can_be_missing() {
        let no_drops = json!({ "by_kind": [] });
        let no_ops = json!({ "resolved": 0, "unnamed": 0 });
        let (c, w) = impact_coverage(&totals(json!({})), &no_ops, &no_drops, false);
        assert_eq!(
            (c["occurrences"].as_str(), c["sessions"].as_str(), c["subjects"].as_str(), c["operations"].as_str()),
            (Some("exact"), Some("exact"), Some("exact"), Some("exact"))
        );
        assert_eq!(w.len(), 1, "only the standing note that subject ids are unverified: {w:?}");

        // Anonymous sessions: users are a lower bound, sessions and occurrences stay exact.
        let (c, w) = impact_coverage(&totals(json!({ "anonymous_sessions": 2, "occurrences_without_subject": 5 })), &no_ops, &no_drops, false);
        assert_eq!((c["occurrences"].as_str(), c["sessions"].as_str(), c["subjects"].as_str()), (Some("exact"), Some("exact"), Some("lower_bound")));
        assert!(w.iter().any(|m| m.contains("5 occurrence(s) carry no subject id (2 anonymous session(s))")));

        // Backend errors without a session: sessions cannot be complete.
        let (c, _) = impact_coverage(&totals(json!({ "occurrences_without_session": 3, "occurrences_without_subject": 3 })), &no_ops, &no_drops, false);
        assert_eq!((c["occurrences"].as_str(), c["sessions"].as_str()), (Some("exact"), Some("lower_bound")));

        // The error quota rejected errors: nothing is exact any more. Telemetry drops alone do not touch error counts.
        let drops =
            json!({ "by_kind": [{ "kind": "error", "reason": "quota_exceeded", "count": 7 }, { "kind": "network", "reason": "sampled", "count": 900 }] });
        let (c, w) = impact_coverage(&totals(json!({})), &no_ops, &drops, false);
        assert_eq!(
            (c["occurrences"].as_str(), c["sessions"].as_str(), c["subjects"].as_str()),
            (Some("lower_bound"), Some("lower_bound"), Some("lower_bound"))
        );
        assert_eq!(c["server_dropped_in_window"]["errors"], 7);
        assert!(w.iter().any(|m| m.contains("7 error event(s) were rejected")));
        let telemetry_only = json!({ "by_kind": [{ "kind": "network", "reason": "sampled", "count": 900 }] });
        assert_eq!(impact_coverage(&totals(json!({})), &no_ops, &telemetry_only, false).0["occurrences"], "exact");

        // Operations whose events were sampled out are counted but cannot be named.
        let sampled = json!({ "by_kind": [{ "kind": "domain", "reason": "sampled", "count": 40 }] });
        let (c, w) =
            impact_coverage(&totals(json!({ "operations": 5, "occurrences_with_operation": 6 })), &json!({ "resolved": 5, "unnamed": 2 }), &sampled, false);
        assert_eq!((c["occurrences"].as_str(), c["operations"].as_str()), (Some("exact"), Some("lower_bound")));
        assert_eq!(c["occurrences_outside_any_operation"], 4);
        assert!(w.iter().any(|m| m.contains("2 affected operation(s)") && m.contains("40 domain events were sampled out")));
        // The lookup cap is a lower bound too.
        let (c, w) = impact_coverage(
            &totals(json!({ "operations": 5000, "occurrences_with_operation": 5000 })),
            &json!({ "resolved": 2000, "unnamed": 0 }),
            &no_drops,
            false,
        );
        assert_eq!(c["operations"], "lower_bound");
        assert!(w.iter().any(|m| m.contains("newest 2000 of 5000")));
    }

    #[test]
    fn scope_warnings_explain_missing_verdicts() {
        let mut w = Vec::new();
        scope_warnings(
            &json!({ "environment": "production", "platform": "ios", "status": "insufficient_data", "volume": { "sessions": 4, "events": 12 },
                     "observation_open": true, "summary": { "counts": {} } }),
            &mut w,
        );
        assert_eq!(w.len(), 1);
        assert!(w[0].starts_with("production / ios: 4 sessions and 12 telemetry events so far, below the minimum (30 sessions or 300 events)"));

        let mut w = Vec::new();
        scope_warnings(
            &json!({ "environment": null, "platform": "node", "status": "evaluated", "basis": "events", "observation_open": false, "evaluation_pending": true,
                     "summary": { "counts": { "first_seen_unconfirmed": 2 }, "issues_not_evaluated_over_limit": true } }),
            &mut w,
        );
        let text = w.join("\n");
        for needle in [
            "(no environment) / node",
            "per stored telemetry event",
            "observation window",
            "waiting for the next evaluation",
            "too little traffic",
            "only the largest were evaluated",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in {text}");
        }
    }
}

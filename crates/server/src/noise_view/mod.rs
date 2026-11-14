//! The "Noise and budget" view (docs/adr/0041, docs/protocol/noise-view-v1.md): one answer per
//! project with what was stored, what was dropped or sampled and where, storage against its
//! limits, triage spend against its budget, alerts sent and acted on, the noisiest issues and
//! rules, and suggestions that one call to an existing control route applies (and its `undo`
//! reverts). Read-only except for dismissing a suggestion, which the audit log remembers.

pub mod suggest;

use argus_storage_postgres::noise_view::{self as store, AlertRow};
use argus_storage_postgres::{Tx, alerts as alert_store, artifacts, diagnosis, noise as noise_store, quota as quota_store, triage as triage_store};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Datelike, Duration, Timelike, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

use crate::SharedState;
use crate::auth::{self, Access};
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, TIMELINE_RETENTION_DAYS, flush_drop_counters, minute_floor};
use crate::quota::IngestSettings;
use crate::triage::TriageSettings;
use suggest::{ACT_WINDOW_HOURS, IssueSpan, RuleSpan, Target};

pub const SCHEMA: &str = "argus.noise_view";
pub const SCHEMA_VERSION: u32 = 1;
/// Error copies are kept this long (`maintenance::Retention::default().error_days`).
const ERROR_RETENTION_DAYS: i64 = 30;
/// Per-minute limits the ingest settings accept.
const MAX_PER_MINUTE: u32 = 10_000_000;

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/noise", get(get_view))
        .route("/projects/{project}/noise/suggestions/{suggestion}/dismiss", post(dismiss).delete(restore))
}

#[derive(Deserialize, Default)]
struct ViewParams {
    days: Option<String>,
}

fn days_of(raw: Option<&str>) -> ApiResult<i64> {
    match raw {
        None | Some("7") => Ok(7),
        Some("30") => Ok(30),
        Some(_) => Err(ApiError::bad_request("invalid_days", "days must be 7 or 30")),
    }
}

async fn get_view(State(state): State<SharedState>, Path(project): Path<String>, Query(p): Query<ViewParams>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    let days = days_of(p.days.as_deref())?;
    let flush_warning = flush_drop_counters(&state).await;
    let mut env = build(&state, &access, days).await?;
    env.warnings.extend(flush_warning);
    Ok(env.into_json())
}

/// Ids and numbers are used, never the time of reading, so the same data gives the same answer.
fn evidence_refs(data: &Value) -> Vec<String> {
    let mut refs: Vec<String> =
        data["noisiest_issues"].as_array().into_iter().flatten().filter_map(|i| i["issue_id"].as_str()).map(|id| format!("issue:{id}")).collect();
    for s in data["suggestions"].as_array().into_iter().flatten() {
        if s["target"]["type"] == "issue"
            && let Some(id) = s["target"]["id"].as_str()
        {
            refs.push(format!("issue:{id}"));
        }
    }
    refs
}

/// When a suggestion's evidence starts: the window start, the target's last change, or the
/// suggestion's dismissal, whichever is latest.
fn since_of(from: DateTime<Utc>, change: Option<&DateTime<Utc>>, dismissed: Option<&store::Dismissal>) -> DateTime<Utc> {
    [Some(from), change.copied(), dismissed.map(|d| d.at)].into_iter().flatten().max().unwrap_or(from)
}

fn day_of(t: DateTime<Utc>) -> String {
    t.date_naive().to_string()
}

/// Per rule: the alerts of the window and what happened to them.
#[derive(Default)]
struct RuleTally {
    alerts: i64,
    held_in_digest: i64,
    sent_at_once: i64,
    per_day: BTreeMap<String, i64>,
    per_hour: HashMap<DateTime<Utc>, i64>,
    acted_on: i64,
    ignored: i64,
    pending: i64,
    acted_by: BTreeMap<&'static str, i64>,
}

fn is_held(a: &AlertRow) -> bool {
    matches!(a.state.as_str(), "held" | "digested")
}

fn tally<'a>(rows: impl Iterator<Item = &'a AlertRow>, now: DateTime<Utc>) -> RuleTally {
    let mut t = RuleTally::default();
    let judged_before = now - Duration::hours(ACT_WINDOW_HOURS);
    for a in rows {
        t.alerts += 1;
        *t.per_day.entry(day_of(a.created_at)).or_default() += 1;
        if is_held(a) {
            t.held_in_digest += 1;
        } else {
            t.sent_at_once += 1;
            let hour = a.created_at.with_minute(0).and_then(|h| h.with_second(0)).and_then(|h| h.with_nanosecond(0)).unwrap_or(a.created_at);
            *t.per_hour.entry(hour).or_default() += 1;
        }
        if a.issue_id.is_none() {
            continue;
        }
        match a.acted.as_deref() {
            Some(how) => {
                t.acted_on += 1;
                let key = match how {
                    "acknowledged" => "acknowledged",
                    "resolved" => "resolved",
                    _ => "fix_attempt",
                };
                *t.acted_by.entry(key).or_default() += 1;
            }
            None if a.created_at <= judged_before => t.ignored += 1,
            None => t.pending += 1,
        }
    }
    t
}

fn acted_share(t: &RuleTally) -> Option<f64> {
    let judged = t.acted_on + t.ignored;
    (judged > 0).then(|| (t.acted_on as f64 / judged as f64 * 1000.0).round() / 1000.0)
}

/// The stored ingest settings, and whether they could be read (a bad row: no ingest suggestion).
async fn ingest_settings(tx: &mut Tx, project_id: Uuid) -> ApiResult<(IngestSettings, bool)> {
    Ok(match quota_store::get_ingest_settings(tx, project_id).await? {
        None => (IngestSettings::default(), true),
        Some(v) => match serde_json::from_value::<IngestSettings>(v) {
            Ok(s) => (s, true),
            Err(_) => (IngestSettings::default(), false),
        },
    })
}

pub(crate) async fn build(state: &SharedState, access: &Access, days: i64) -> ApiResult<Envelope> {
    let project = &access.project;
    let pid = project.id;
    let now = Utc::now();
    let from = now - Duration::days(days);
    let timeline_from = from.max(now - Duration::days(TIMELINE_RETENTION_DAYS));
    let t = Target { slug: &project.slug };
    let mut warnings = Vec::new();
    let mut tx = state.db.tenant_tx(project.tenant_id).await?;

    // --- events against the quota and the budget --------------------------------------------
    let (settings, settings_ok) = ingest_settings(&mut tx, pid).await?;
    if !settings_ok {
        warnings.push("The stored ingest settings are unreadable; replace them with PUT …/settings/ingest. No ingest suggestion is made until then.".into());
    }
    let mut events = store::events(&mut tx, pid, timeline_from, now).await?;
    let budget_usage = match settings.event_budget {
        Some(b) => {
            let (start, end) = b.period.bounds(now);
            let used = noise_store::usage(&mut tx, pid, b.period.as_str(), start).await?;
            Some((b, start, end, used))
        }
        None => None,
    };
    events["counted_from"] = json!(timeline_from);
    events["limits"] = json!({
        "event_budget": settings.event_budget,
        "budget_usage": budget_usage.map(|(b, start, end, used)| json!({
            "period_start": start, "period_end": end, "events": used,
            "fraction": (used as f64 / b.max_events as f64 * 1000.0).round() / 1000.0, "stage": b.stage(used.max(0) as u64).as_str() })),
        "max_events_per_minute": settings.max_events_per_minute,
        "max_errors_per_minute": settings.max_errors_per_minute,
        "max_per_kind_per_minute": settings.max_per_kind_per_minute,
        "sample_rates": settings.sample_rates,
    });

    // --- dropped or sampled, and where ----------------------------------------------------------
    let sdk = store::sdk_drops(&mut tx, pid, timeline_from, now).await?;
    let drops = quota_store::drop_summary(&mut tx, pid, minute_floor(timeline_from), now).await?;
    let rejections = diagnosis::rejection_summary(&mut tx, pid, minute_floor(timeline_from), now).await?;
    let flood = store::flood(&mut tx, pid, from, now).await?;
    let sampling = store::server_sampling(&mut tx, pid, from, now).await?;
    let by_kind = drops["by_kind"].as_array().cloned().unwrap_or_default();
    let reason_total = |r: &str| drops["by_reason"][r].as_i64().unwrap_or(0);
    let ingest_dropped = reason_total("quota_exceeded") + reason_total("sampled");
    let budget_dropped = reason_total("budget");
    let rejected_total: i64 = rejections.iter().filter_map(|r| r["count"].as_i64()).sum();
    let sdk_total = sdk["total"].as_i64().unwrap_or(0);
    let dropped = json!({
        "total": sdk_total + ingest_dropped + rejected_total + budget_dropped,
        "sdk": sdk,
        "ingest": {
            "total": ingest_dropped + rejected_total,
            "by_reason": { "quota_exceeded": reason_total("quota_exceeded"), "sampled": reason_total("sampled") },
            "by_kind": by_kind.iter().filter(|k| k["reason"] != "budget").collect::<Vec<_>>(),
            "rejected": { "total": rejected_total, "by_reason": rejections.iter().map(|r| json!({ "class": r["class"], "reason": r["reason"], "count": r["count"] })).collect::<Vec<_>>() },
        },
        "flood": flood,
        "server_sampling": sampling,
        "budget": { "total": budget_dropped,
                    "by_kind": by_kind.iter().filter(|k| k["reason"] == "budget").map(|k| json!({ "kind": k["kind"], "count": k["count"] })).collect::<Vec<_>>() },
    });

    // --- storage ------------------------------------------------------------------------------
    let usage = artifacts::storage_usage(&mut tx, pid).await?;
    let quota = settings.artifact_quota();
    let used_share = usage.used_bytes as f64 / quota.quota_bytes.max(1) as f64;
    let storage = json!({
        "events": { "stored_in_window": events["total"], "timeline_retention_days": TIMELINE_RETENTION_DAYS, "error_retention_days": ERROR_RETENTION_DAYS },
        "errors_stored": store::errors_stored(&mut tx, pid).await?,
        "database": { "bytes": null, "reason": "The database is shared by every project of this installation, so its size is not shown per project; `argus capacity` reports it for the whole server." },
        "artifacts": { "used_bytes": usage.used_bytes, "files": usage.files, "quota_bytes": quota.quota_bytes,
                       "used_share": (used_share * 1000.0).round() / 1000.0, "protect_active_days": quota.protect_active_days },
    });

    // --- triage spend -------------------------------------------------------------------------
    let (triage, triage_ok) = match TriageSettings::from_stored(triage_store::get_settings(&mut tx, pid).await?) {
        Ok(s) => (s, true),
        Err(_) => (TriageSettings::default(), false),
    };
    let month = triage_store::month_of(now);
    let status = triage_store::budget_status(&mut tx, pid, month).await?;
    let month_start = month.and_hms_opt(0, 0, 0).map(|m| m.and_utc()).unwrap_or(now);
    let next_month = if month.month() == 12 { month.with_year(month.year() + 1).and_then(|m| m.with_month(1)) } else { month.with_month(month.month() + 1) };
    let month_end = next_month.and_then(|m| m.and_hms_opt(0, 0, 0)).map(|m| m.and_utc()).unwrap_or(now);
    // In whole UTC days, today included: the pace and its projection stay the same all day, so
    // two reads of the same data give the same answer.
    let month_days = (month_end - month_start).num_days().max(1) as f64;
    let month_elapsed = (f64::from(now.day()) / month_days).min(1.0);
    let triage_used = status.spent_micro_usd + status.reserved_micro_usd;
    let (auto_runs, manual_runs) = store::triage_runs(&mut tx, pid, from, now).await?;
    let triage_json = json!({
        "enabled": triage.enabled, "model": triage.model,
        "budget": crate::triage::api::budget_view(&triage, &status),
        "month_elapsed_share": (month_elapsed * 1000.0).round() / 1000.0,
        "projected_month_micro_usd": (month_elapsed >= suggest::PACE_MIN_ELAPSED).then(|| (status.spent_micro_usd as f64 / month_elapsed).round() as i64),
        "runs_in_window": { "automatic": auto_runs, "manual": manual_runs },
    });

    // --- alerts and what was done about them --------------------------------------------------
    let (alert_rows, alerts_truncated) = store::alerts(&mut tx, pid, from, now, Duration::hours(ACT_WINDOW_HOURS)).await?;
    let rules = alert_store::list_rules(&mut tx, pid).await?;
    let digests = store::digests(&mut tx, pid, from, now).await?;
    let mut rules_json = Vec::new();
    let mut totals = (0i64, 0i64, 0i64, 0i64);
    let mut tallies: Vec<(Uuid, RuleTally)> = Vec::new();
    for r in &rules {
        let Some(id) = r["id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) else { continue };
        let tl = tally(alert_rows.iter().filter(|a| a.rule_id == id), now);
        totals = (totals.0 + tl.alerts, totals.1 + tl.acted_on, totals.2 + tl.ignored, totals.3 + tl.pending);
        let digest_messages = digests.get(&id).copied().unwrap_or(0);
        rules_json.push(json!({
            "rule_id": id, "name": r["name"], "trigger": r["trigger"], "enabled": r["enabled"], "min_priority": r["min_priority"], "delivery": r["delivery"],
            "alerts": tl.alerts, "messages": tl.sent_at_once + digest_messages, "held_in_digest": tl.held_in_digest,
            "per_day": tl.per_day.iter().map(|(day, n)| json!({ "day": day, "alerts": n })).collect::<Vec<_>>(),
            "judged": tl.acted_on + tl.ignored, "acted_on": tl.acted_on, "ignored": tl.ignored, "pending": tl.pending, "acted_share": acted_share(&tl),
            "acted_by": { "acknowledged": tl.acted_by.get("acknowledged").copied().unwrap_or(0), "resolved": tl.acted_by.get("resolved").copied().unwrap_or(0),
                          "fix_attempt": tl.acted_by.get("fix_attempt").copied().unwrap_or(0) },
            "busiest_hour": tl.per_hour.values().copied().max().unwrap_or(0),
        }));
        tallies.push((id, tl));
    }
    let mut noisiest_rules: Vec<&Value> = rules_json.iter().filter(|r| r["alerts"].as_i64().unwrap_or(0) > 0).collect();
    noisiest_rules.sort_by(|a, b| {
        b["alerts"].as_i64().cmp(&a["alerts"].as_i64()).then(a["acted_share"].as_f64().unwrap_or(0.0).total_cmp(&b["acted_share"].as_f64().unwrap_or(0.0)))
    });
    let noisiest_rules: Vec<Value> = noisiest_rules
        .into_iter()
        .take(5)
        .map(|r| json!({ "rule_id": r["rule_id"], "name": r["name"], "alerts": r["alerts"], "ignored": r["ignored"], "acted_share": r["acted_share"] }))
        .collect();

    // --- the noisiest issues ------------------------------------------------------------------
    let (project_errors, top) = store::noisiest_issues(&mut tx, pid, from, now).await?;
    let alerts_of = |issue: Uuid| alert_rows.iter().filter(|a| a.issue_id == Some(issue)).count() as i64;
    let noisiest_issues: Vec<Value> = top
        .iter()
        .map(|i| {
            let share = if project_errors > 0 { i.events as f64 / project_errors as f64 } else { 0.0 };
            json!({ "issue_id": i.issue_id, "short_id": i.short_id, "title": i.title, "state": i.state, "level": i.level, "platform": i.platform,
                    "events": i.events, "share": (share * 1000.0).round() / 1000.0, "people": i.people, "alerts": alerts_of(i.issue_id),
                    "muted": i.muted, "sampling": i.keep_per_hour.map(|k| json!({ "keep_per_hour": k })) })
        })
        .collect();

    // --- suggestions --------------------------------------------------------------------------
    let changes = store::last_changes(&mut tx, pid, from).await?;
    let dismissals = store::dismissals(&mut tx, pid).await?;
    let dismissed: HashMap<&str, &store::Dismissal> = dismissals.iter().map(|d| (d.id.as_str(), d)).collect();
    let mut suggestions: Vec<Value> = Vec::new();

    for i in &top {
        let kind = "sample_noisy_issue";
        if i.muted || i.keep_per_hour.is_some() || i.state == "resolved" {
            continue;
        }
        let since = since_of(from, changes.get(&format!("issue:{}", i.issue_id)), dismissed.get(format!("{kind}:{}", i.issue_id).as_str()).copied());
        let (events_n, people, total) =
            if since > from { store::issue_counts(&mut tx, pid, i.issue_id, since, now).await? } else { (i.events, i.people, project_errors) };
        let s = IssueSpan { id: i.issue_id, short_id: i.short_id, title: &i.title, events: events_n, people, project_events: total, since };
        if let Some(v) = suggest::sample_noisy_issue(&t, &s, from, days) {
            suggestions.push(v);
        }
    }

    // Issues whose alerts nobody acted on.
    let alerted: BTreeMap<Uuid, ()> = alert_rows.iter().filter_map(|a| a.issue_id).map(|id| (id, ())).collect();
    if !alerted.is_empty() {
        let ids: Vec<Uuid> = alerted.keys().copied().collect();
        let briefs = issues_brief(&mut tx, pid, &ids).await?;
        for (id, short_id, title, muted) in briefs {
            let kind = "mute_ignored_issue";
            if muted {
                continue;
            }
            let since = since_of(from, changes.get(&format!("issue:{id}")), dismissed.get(format!("{kind}:{id}").as_str()).copied());
            let tl = tally(alert_rows.iter().filter(|a| a.issue_id == Some(id) && a.created_at >= since), now);
            if tl.acted_on > 0 {
                continue;
            }
            if let Some(v) = suggest::mute_ignored_issue(&t, id, short_id, &title, tl.ignored, since, from, days, now) {
                suggestions.push(v);
            }
        }
    }

    // Sampled issues far over their sampling.
    for s in sampling["issues"].as_array().into_iter().flatten() {
        let kind = "lower_issue_sampling";
        let (Some(id), Some(keep)) = (s["issue_id"].as_str().and_then(|v| Uuid::parse_str(v).ok()), s["keep_per_hour"].as_i64()) else { continue };
        let since = since_of(from, changes.get(&format!("issue:{id}")), dismissed.get(format!("{kind}:{id}").as_str()).copied());
        let (kept, sampled) = if since > from {
            store::issue_sampled(&mut tx, pid, id, since, now).await?
        } else {
            (s["kept"].as_i64().unwrap_or(0), s["sampled"].as_i64().unwrap_or(0))
        };
        let title = s["title"].as_str().unwrap_or("");
        if let Some(v) = suggest::lower_issue_sampling(&t, id, s["short_id"].as_i64().unwrap_or(0), title, keep as i32, kept, sampled, since, from, days) {
            suggestions.push(v);
        }
    }

    // Rules nobody acts on, rules that send too many single messages.
    for r in &rules {
        let Some(id) = r["id"].as_str().and_then(|s| Uuid::parse_str(s).ok()) else { continue };
        if r["enabled"] != true {
            continue;
        }
        let name = r["name"].as_str().unwrap_or("");
        let min_priority = r["min_priority"].as_str();
        let change = changes.get(&format!("rule:{id}"));
        if let Some(new_level) = suggest::next_level(min_priority) {
            let kind = "raise_rule_min_priority";
            let since = since_of(from, change, dismissed.get(format!("{kind}:{id}").as_str()).copied());
            let span_rows: Vec<&AlertRow> = alert_rows.iter().filter(|a| a.rule_id == id && a.created_at >= since).collect();
            let tl = tally(span_rows.iter().copied(), now);
            let new_rank = suggest::level_rank(Some(new_level));
            let would_pass = span_rows
                .iter()
                .filter(|a| a.issue_id.is_some() && (a.acted.is_some() || a.created_at <= now - Duration::hours(ACT_WINDOW_HOURS)))
                .filter(|a| suggest::level_rank(a.priority.as_deref()) >= new_rank)
                .count() as i64;
            let rs = RuleSpan {
                id,
                name,
                trigger: r["trigger"].as_str().unwrap_or(""),
                min_priority,
                judged: tl.acted_on + tl.ignored,
                acted_on: tl.acted_on,
                would_pass,
                since,
            };
            if let Some(v) = suggest::raise_rule_min_priority(&t, &rs, new_level, from, days) {
                suggestions.push(v);
            }
        }
        let kind = "digest_busy_rule";
        let since = since_of(from, change, dismissed.get(format!("{kind}:{id}").as_str()).copied());
        let tl = tally(alert_rows.iter().filter(|a| a.rule_id == id && a.created_at >= since), now);
        let busiest = tl.per_hour.values().copied().max().unwrap_or(0);
        if let Some(v) = suggest::digest_busy_rule(&t, id, name, &r["delivery"], tl.sent_at_once, busiest, since, now, from, days) {
            suggestions.push(v);
        }
    }

    // At most one suggestion that rewrites the ingest settings (the event budget is stored in
    // them too), so two bodies never overwrite each other: lost errors first, then the budget,
    // then the artifact quota.
    let mut ingest_suggested = false;
    if settings_ok && let Some(limit) = settings.max_errors_per_minute {
        let kind = "raise_error_quota:project";
        let versions = store::ingest_versions(&mut tx, pid).await?;
        let limit_of = |v: &Value| v.get("max_errors_per_minute").cloned().unwrap_or(Value::Null);
        let set_at = value_since(&versions, |v| limit_of(v) == json!(limit));
        // The version before the current value: did it limit errors too?
        let before_limited = versions.iter().find(|(_, v)| limit_of(v) != json!(limit)).is_some_and(|(_, v)| !limit_of(v).is_null());
        let since = since_of(timeline_from, set_at.as_ref(), dismissed.get(kind).copied());
        let lost = if since > timeline_from {
            // Drops are counted per minute. When the value before also dropped errors (or the
            // suggestion was dismissed), the minute of the change is left out, so drops of the old
            // value never count against the current one.
            let ambiguous = before_limited || dismissed.get(kind).is_some_and(|d| d.at >= since);
            let first = if ambiguous { minute_floor(since) + Duration::minutes(1) } else { minute_floor(since) };
            let d = quota_store::drop_summary(&mut tx, pid, first, now).await?;
            error_quota_drops(&d)
        } else {
            error_quota_drops(&drops)
        };
        let new_limit = (limit.saturating_mul(2)).clamp(10, MAX_PER_MINUTE);
        let current = serde_json::to_value(&settings).unwrap_or(Value::Null);
        let mut proposed = settings.clone();
        proposed.max_errors_per_minute = Some(new_limit);
        if proposed.validate().is_ok() {
            let proposed = serde_json::to_value(&proposed).unwrap_or(Value::Null);
            if let Some(v) =
                suggest::raise_error_quota(&t, limit, new_limit, lost, &current, &proposed, since, timeline_from, days.min(TIMELINE_RETENTION_DAYS))
            {
                suggestions.push(v);
                ingest_suggested = true;
            }
        }
    }
    // The event budget.
    if !ingest_suggested && let Some((b, start, end, used)) = budget_usage {
        let kind = "raise_event_budget:project";
        let hidden = dismissed.get(kind).is_some_and(|d| d.at >= start);
        let word = if b.period.as_str() == "day" { "day" } else { "month" };
        if !hidden && let Some(v) = suggest::raise_event_budget(&t, b.period.as_str(), b.max_events, used, suggest::elapsed_share(start, end, now), word) {
            suggestions.push(v);
            ingest_suggested = true;
        }
    }

    if settings_ok && !ingest_suggested {
        let kind = "raise_artifact_quota:project";
        let hidden = dismissed.get(kind).is_some_and(|d| used_share < d.evidence["used_share"].as_f64().unwrap_or(0.0) + suggest::ARTIFACT_REGROW);
        let new_quota = quota.quota_bytes.saturating_mul(2).min(argus_domain::artifact_quota::MAX_QUOTA_BYTES);
        let mut proposed = settings.clone();
        let mut storage_settings = proposed.artifact_storage.clone().unwrap_or_default();
        storage_settings.quota_bytes = Some(new_quota);
        proposed.artifact_storage = Some(storage_settings);
        if !hidden && proposed.validate().is_ok() {
            let current = serde_json::to_value(&settings).unwrap_or(Value::Null);
            let proposed = serde_json::to_value(&proposed).unwrap_or(Value::Null);
            if let Some(v) = suggest::raise_artifact_quota(&t, usage.used_bytes, quota.quota_bytes, new_quota, &current, &proposed) {
                suggestions.push(v);
            }
        }
    }

    // The triage budget.
    if triage_ok && triage.enabled {
        let kind = "raise_triage_budget:project";
        let hidden = dismissed.get(kind).is_some_and(|d| d.at >= month_start);
        let cap = triage.budget_micro_usd();
        let cents = suggest::triage_cents(cap, triage_used, month_elapsed, crate::triage::MAX_BUDGET_USD_CENTS);
        let current = serde_json::to_value(&triage).unwrap_or(Value::Null);
        if !hidden && let Some(v) = suggest::raise_triage_budget(&t, cap, triage_used, month_elapsed, &current, cents, triage.monthly_budget_usd_cents) {
            suggestions.push(v);
        }
    }

    let history = noise_store::project_history(&mut tx, pid, from, now, 20).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;

    let data = json!({
        "schema": SCHEMA, "schema_version": SCHEMA_VERSION,
        "window": { "from": from, "to": now, "days": days },
        "can_apply": access.can_write,
        "events": events,
        "dropped": dropped,
        "storage": storage,
        "triage": triage_json,
        "alerts": { "acted_window_hours": ACT_WINDOW_HOURS,
                    "totals": { "alerts": totals.0, "acted_on": totals.1, "ignored": totals.2, "pending": totals.3 },
                    "rules": rules_json },
        "noisiest_issues": noisiest_issues,
        "noisiest_rules": noisiest_rules,
        "suggestions": suggestions,
        "dismissed": dismissals.iter().map(|d| json!({ "id": d.id, "at": d.at, "actor": d.actor })).collect::<Vec<_>>(),
        "history": history,
    });
    let mut env = Envelope::new(data);
    env.evidence_refs = evidence_refs(&env.data);
    env.truncated = alerts_truncated;
    env.coverage = json!({
        "window": { "from": from, "to": now }, "time_basis": "server receive time; days are UTC calendar days",
        "events_counted_from": timeline_from, "timeline_retention_days": TIMELINE_RETENTION_DAYS, "error_retention_days": ERROR_RETENTION_DAYS,
        "events": "stored events of every kind; events dropped before storage are under `dropped`",
        "sdk_drops": "the newest sdk.health report of each runtime in the window; its counters count since that runtime started, so part of them may be older than the window",
        "people": "distinct subject ids of the issue's occurrences; occurrences without one are not people",
        "acted_on": format!("an alert naming an issue counts as acted on when, within {ACT_WINDOW_HOURS} hours after it, a person set the issue acknowledged or resolved or a fix attempt was reported for it; younger alerts not acted on yet are `pending`"),
        "deliveries_limit": store::MAX_DELIVERIES, "issues_ranked": store::ISSUES_RANKED, "releases_listed": store::RELEASES_LISTED,
        "dismissals_remembered_days": store::DISMISSAL_DAYS,
        "canaries": "canary issues and events (docs/adr/0038) are left out of every number",
    });
    if alerts_truncated {
        warnings.push(format!(
            "More than {} alerts in the window: only the oldest {} were read, so the alert numbers are partial.",
            store::MAX_DELIVERIES,
            store::MAX_DELIVERIES
        ));
    }
    if !access.can_write && !env.data["suggestions"].as_array().is_none_or(Vec::is_empty) {
        warnings.push("Applying a suggestion needs an admin key or a project admin; this credential can only read them.".into());
    }
    env.warnings = warnings;
    Ok(env)
}

/// When a setting got its current value: walking the versions newest first, the oldest of the
/// newest run that `same` accepts (`None`: the newest version does not have it).
fn value_since(versions: &[(DateTime<Utc>, Value)], same: impl Fn(&Value) -> bool) -> Option<DateTime<Utc>> {
    versions.iter().take_while(|(_, v)| same(v)).last().map(|(at, _)| *at)
}

/// Errors the per-minute error limit dropped, from a `drop_summary`.
fn error_quota_drops(d: &Value) -> i64 {
    d["by_kind"].as_array().into_iter().flatten().filter(|k| k["kind"] == "error" && k["reason"] == "quota_exceeded").filter_map(|k| k["count"].as_i64()).sum()
}

/// Short id, title and whether muted, for the issues alerts named (canaries left out).
async fn issues_brief(tx: &mut Tx, project_id: Uuid, ids: &[Uuid]) -> ApiResult<Vec<(Uuid, i64, String, bool)>> {
    use argus_storage_postgres::sqlx::{self, Row};
    let rows = sqlx::query(
        "SELECT i.id, i.short_id, i.title,
                EXISTS (SELECT 1 FROM issue_mutes m WHERE m.issue_id = i.id AND (m.until IS NULL OR m.until > now())) AS muted
         FROM issues i WHERE i.project_id = $1 AND i.id = ANY($2) AND NOT i.canary ORDER BY i.short_id",
    )
    .bind(project_id)
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(argus_storage_postgres::StorageError::from)?;
    Ok(rows.iter().map(|r| (r.get("id"), r.get("short_id"), r.get("title"), r.get("muted"))).collect())
}

// ---------------------------------------------------------------------------------------------
// Dismiss / restore a suggestion
// ---------------------------------------------------------------------------------------------

fn valid_id(id: &str) -> bool {
    id.len() <= 100 && id.contains(':') && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':'))
}

async fn dismiss(State(state): State<SharedState>, Path((project, id)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    if !valid_id(&id) {
        return Err(ApiError::not_found("suggestion"));
    }
    // Only a suggestion the view makes now can be dismissed; its evidence is kept with it.
    let mut found = None;
    for days in [7, 30] {
        let env = build(&state, &access, days).await?;
        if let Some(s) = env.data["suggestions"].as_array().into_iter().flatten().find(|s| s["id"] == id.as_str()) {
            found = Some(s["evidence"].clone());
            break;
        }
    }
    let evidence = found.ok_or_else(|| ApiError::not_found("suggestion"))?;
    write_dismissal(&state, &access, &id, true, &evidence).await
}

async fn restore(State(state): State<SharedState>, Path((project, id)): Path<(String, String)>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, true).await?;
    if !valid_id(&id) {
        return Err(ApiError::not_found("suggestion"));
    }
    write_dismissal(&state, &access, &id, false, &Value::Null).await
}

async fn write_dismissal(state: &SharedState, access: &Access, id: &str, dismiss: bool, evidence: &Value) -> ApiResult<Json<Value>> {
    let p = &access.project;
    let mut tx = state.db.tenant_tx(p.tenant_id).await?;
    let at = store::record_dismissal(&mut tx, p.tenant_id, p.id, &access.actor, id, dismiss, evidence).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    let path = format!("projects/{}/noise/suggestions/{id}/dismiss", p.slug);
    let undo = json!({ "method": if dismiss { "DELETE" } else { "POST" }, "path": path, "body": null });
    let mut env = Envelope::new(json!({ "id": id, "dismissed": dismiss, "at": at, "undo": undo }));
    if dismiss {
        env.warnings.push(
            "A dismissed suggestion comes back only with new evidence: an issue or rule suggestion counts again from now, a budget suggestion in the next period, the artifact one when the share grew 5 points."
                .into(),
        );
    }
    Ok(env.into_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_seven_or_thirty() {
        assert_eq!(days_of(None).unwrap(), 7);
        assert_eq!(days_of(Some("30")).unwrap(), 30);
        assert!(days_of(Some("14")).is_err());
    }

    #[test]
    fn suggestion_ids_are_path_safe() {
        assert!(valid_id("sample_noisy_issue:0193b2c4-7e1a-7000-8000-000000000000"));
        assert!(valid_id("raise_event_budget:project"));
        assert!(!valid_id("x/../y"));
        assert!(!valid_id("plain"));
    }

    fn row(created_at: DateTime<Utc>, acted: Option<&str>, state: &str) -> AlertRow {
        AlertRow {
            rule_id: Uuid::nil(),
            issue_id: Some(Uuid::nil()),
            trigger: "new_issue".into(),
            state: state.into(),
            created_at,
            acted: acted.map(str::to_string),
            priority: None,
        }
    }

    #[test]
    fn alerts_are_acted_on_ignored_or_still_pending() {
        let now: DateTime<Utc> = "2026-11-15T12:00:00Z".parse().unwrap();
        let rows = [
            row(now - Duration::hours(30), None, "sent"),
            row(now - Duration::hours(30), Some("resolved"), "sent"),
            row(now - Duration::hours(2), Some("fix_attempt"), "digested"),
            row(now - Duration::hours(2), None, "sent"),
        ];
        let t = tally(rows.iter(), now);
        assert_eq!((t.alerts, t.acted_on, t.ignored, t.pending, t.held_in_digest, t.sent_at_once), (4, 2, 1, 1, 1, 3));
        assert_eq!(acted_share(&t), Some(0.667));
        assert_eq!(t.acted_by.get("fix_attempt"), Some(&1));
    }
}

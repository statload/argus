//! Issue priority (docs/adr/0037): the body of the worker's `assess_priorities` job and the
//! read side (rule table, "today" summary).
//!
//! The rule is `argus_domain::priority`; this module turns stored facts into its inputs,
//! decides the trend with the two-stage gate of ADR 0030 (`verdict_candidates`, kind
//! [`GROWTH_KIND`]), stores the result and announces a rise to urgent once, through the alert
//! rules and the flood caps like every other alert.

use argus_domain::priority::{self as rule, FixRef, FlowHit, Growth, Inputs, Kind, Level, ReleaseFact, Trend, Uncertainty, UserBasis, Verdict};
use argus_domain::regression as stats;
use argus_domain::signal::Signal;
use argus_storage_postgres::auth::Project;
use argus_storage_postgres::candidates::{self, Candidate};
use argus_storage_postgres::priority::{self as store, Active, Facts, Stored};
use argus_storage_postgres::regressions::Scope;
use argus_storage_postgres::{Db, StorageError, Tx, alerts, query as q};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

/// `verdict_candidates.kind` of an issue's rise (key: the issue id; scope: none).
pub const GROWTH_KIND: &str = "priority_growth";
/// The pseudo-scope priority candidates live in: they belong to an issue, not a release.
const NO_SCOPE: Scope<'static> = Scope { environment: "", platform: "", release: "" };
/// A rise to urgent of an issue first seen longer ago than this, at its first assessment (the
/// sweep after the upgrade that introduced priority), is not announced: it is not news.
const FIRST_LOOK_NEWS_HOURS: i64 = 24;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RunCounts {
    pub assessed: usize,
    pub changed: usize,
    pub expensive: usize,
    pub urgent_alerts: usize,
    pub more: bool,
}

fn err(e: crate::error::ApiError) -> StorageError {
    StorageError::Other(format!("{}: {}", e.code, e.message))
}

/// Issues written per transaction: an assessment holds few issue rows at a time, so event
/// processing on the same issues waits for one chunk at most.
const CHUNK: usize = 50;

/// One run of a project's assessment: the dirty issues, the issues of runs that failed since the
/// last run, the sweep when due, and the expensive facts of up to [`store::EXPENSIVE_BATCH`]
/// issues. The facts are read in one transaction; the results are written in chunks of
/// [`CHUNK`] issues, each with its alert (an assessment is idempotent: a run that dies midway
/// leaves the rest dirty for the next one).
pub async fn assess_project(db: &Db, project: &Project, begun: &store::Begun) -> Result<RunCounts, StorageError> {
    let mut tx = db.tenant_tx(project.tenant_id).await?;
    let (ids, more) = store::batch(&mut tx, project.tenant_id, project.id, begun).await?;
    let (expensive_ids, more_expensive) = store::expensive_due(&mut tx, project.id, store::EXPENSIVE_BATCH).await?;
    let mut all: Vec<Uuid> = ids.clone();
    all.extend(expensive_ids.iter().filter(|id| !ids.contains(id)));
    let mut counts = RunCounts { more: more || more_expensive, ..RunCounts::default() };
    if all.is_empty() {
        tx.commit().await?;
        return Ok(counts);
    }
    all.sort();
    let mut facts = store::facts(&mut tx, project.id, &all).await?;
    facts.sort_by_key(|f| f.id);
    let active = store::active(&mut tx, project.id).await?;
    let growth_candidates = candidates::of_scope(&mut tx, project.id, &NO_SCOPE).await?;
    tx.commit().await?;
    let now = Utc::now();
    for chunk in facts.chunks(CHUNK) {
        let mut tx = db.tenant_tx(project.tenant_id).await?;
        for f in chunk {
            // Due ones always; stale ones after a new occurrence within a bound per run (the rest
            // keep their cached limit and are due later, most important first).
            let refresh = expensive_ids.contains(&f.id) || (expensive_stale_after_change(f, now) && counts.expensive < 2 * store::EXPENSIVE_BATCH as usize);
            let expensive = if refresh && f.grouping_version > 0 && f.state != "resolved" {
                counts.expensive += 1;
                match read_expensive(&mut tx, project, f.id).await {
                    Ok(v) => v,
                    // A database error fails the run (retried); an answer the investigation could
                    // not build for this issue is recorded and not retried before it is due again,
                    // so one issue cannot hold every other one's priority back.
                    Err(StorageError::Other(message)) => {
                        tracing::warn!(issue = %f.id, %message, "evidence limit of an issue could not be read for its priority");
                        json!({ "at": now, "unavailable": message })
                    }
                    Err(e) => return Err(e),
                }
            } else {
                f.previous_facts.get("expensive").cloned().unwrap_or(Value::Null)
            };
            let outcome = assess_one(&mut tx, project.tenant_id, project.id, f, &active, &growth_candidates, expensive, now, true).await?;
            counts.assessed += 1;
            counts.changed += usize::from(outcome.changed);
            counts.urgent_alerts += usize::from(outcome.alerted);
        }
        tx.commit().await?;
    }
    Ok(counts)
}

/// The priority of one issue right after an event created or regressed it, inside the event's
/// transaction: the cheap facts only (no trend, no evidence limit), so a `new_issue` alert rule
/// with `min_priority` hears the right level. The issue stays dirty: the project's job completes
/// the assessment moments later.
pub async fn assess_now(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, delay_secs: f64) -> Result<(), StorageError> {
    let facts = store::facts(tx, project_id, &[issue_id]).await?;
    let Some(f) = facts.first() else { return Ok(()) };
    let active = store::active(tx, project_id).await?;
    let expensive = f.previous_facts.get("expensive").cloned().unwrap_or(Value::Null);
    assess_one(tx, tenant_id, project_id, f, &active, &HashMap::new(), expensive, Utc::now(), false).await?;
    store::mark_dirty(tx, tenant_id, project_id, issue_id, delay_secs).await?;
    Ok(())
}

/// The evidence limit is read again with a new occurrence when the cached one is older than
/// [`store::EXPENSIVE_REFRESH_SECS`].
fn expensive_stale_after_change(f: &Facts, now: DateTime<Utc>) -> bool {
    let at = f.previous_facts.pointer("/expensive/at").and_then(Value::as_str).and_then(|s| s.parse::<DateTime<Utc>>().ok());
    at.is_none_or(|at| f.last_seen_at > at && (now - at).num_seconds() >= store::EXPENSIVE_REFRESH_SECS)
}

/// The evidence limit (`argus.limits`, ADR 0029) and the suspect commits (G9) of an issue, as an
/// investigation reads them: the same functions, so the priority never states a different limit
/// than the issue page.
async fn read_expensive(tx: &mut Tx, project: &Project, issue_id: Uuid) -> Result<Value, StorageError> {
    let Some(issue_data) = q::get_issue(tx, project.id, &issue_id.to_string()).await? else { return Ok(Value::Null) };
    let samples = q::issue_samples(tx, project.id, issue_id, 3).await?;
    let sample_ids: Vec<Uuid> = samples.iter().filter_map(|s| s["event_id"].as_str().and_then(|id| Uuid::parse_str(id).ok())).collect();
    let suspects = crate::commits::suspects::analyze(tx, project.id, &issue_data, issue_id, None).await.map_err(err)?;
    let assessment = crate::coverage::api::issue_assessment(tx, project, &issue_data, issue_id, &sample_ids, Some(&suspects.data)).await.map_err(err)?;
    let limits = assessment.coverage.limits();
    let lowered: Vec<&Value> = limits["lowered_by"].as_array().into_iter().flatten().collect();
    let gaps: Vec<Value> = lowered.iter().filter_map(|g| g["code"].as_str().map(|c| json!(c))).take(5).collect();
    // Gaps of lost telemetry: under these, counts of affected users can be too low.
    let loss: Vec<Value> = lowered.iter().filter(|g| g["dimension"] == "telemetry_loss").filter_map(|g| g["code"].as_str().map(|c| json!(c))).take(5).collect();
    let owner = suspects.data["owners"]["files"].as_array().and_then(|f| f.first()).map(|f| f["owners"].clone()).unwrap_or(Value::Null);
    Ok(json!({
        "at": Utc::now(),
        "evidence_limit": limits["level"],
        "evidence_gaps": gaps,
        "loss_gaps": loss,
        "suspect_status": suspects.data["status"],
        "has_suspect": suspects.data["status"] == "suspects",
        "suspect_owner": owner,
    }))
}

struct Outcome {
    changed: bool,
    alerted: bool,
}

#[allow(clippy::too_many_arguments)]
async fn assess_one(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    f: &Facts,
    active: &HashMap<String, Active>,
    growth_candidates: &HashMap<(String, String), Candidate>,
    expensive: Value,
    now: DateTime<Utc>,
    gate: bool,
) -> Result<Outcome, StorageError> {
    // Resolved issues (and recovered signals) have no priority.
    let closed = f.state == "resolved" || f.signal["state"] == "recovered";
    if closed {
        let facts = json!({ "expensive": expensive });
        let stored = Stored {
            occurrence_count: f.occurrence_count,
            state: &f.state,
            read_at: f.read_at,
            level: None,
            rank: -1,
            reasons: &json!([]),
            summary: None,
            facts: &facts,
        };
        let changed = store::store(tx, project_id, f.id, &stored).await?;
        if gate {
            candidates::clear(tx, project_id, &NO_SCOPE, GROWTH_KIND, &f.id.to_string()).await?;
        }
        return Ok(Outcome { changed, alerted: false });
    }
    let previous = f.previous.as_deref().and_then(Level::parse).filter(|_| f.previous_rule == Some(rule::RULE_VERSION));
    let mut inputs = inputs_of(f, active, &expensive, now);
    let (growth, growth_detail) =
        if gate { decide_growth(tx, tenant_id, project_id, f, active, growth_candidates, now).await? } else { (Growth::NotJudged, Value::Null) };
    inputs.trend.growth = growth;
    let a = rule::assess(&inputs, previous);
    let facts = facts_of(f, &inputs, &a, &expensive, growth, &growth_detail);
    let reasons = a.reasons_json();
    let changed = store::store(
        tx,
        project_id,
        f.id,
        &Stored {
            occurrence_count: f.occurrence_count,
            state: &f.state,
            read_at: f.read_at,
            level: Some(a.level.as_str()),
            rank: a.level.rank(),
            reasons: &reasons,
            summary: Some(&a.summary),
            facts: &facts,
        },
    )
    .await?;
    // A rise to urgent goes through the alert rules once (trigger `priority`), within the flood
    // caps (`fan_out_with` takes a unit of the project's alert cap). Not at the first look at an
    // old issue: the sweep after the upgrade must not announce every existing urgent issue.
    let rose = a.level == Level::Urgent && previous != Some(Level::Urgent) && f.alerted_at.is_none();
    let news = f.previous.is_some() || (now - f.first_seen_at) <= Duration::hours(FIRST_LOOK_NEWS_HOURS);
    let mut alerted = false;
    if gate && rose {
        if news {
            let detail = json!({ "priority": { "level": a.level.as_str(), "from": previous.map(Level::as_str), "summary": a.summary, "rule": a.rule,
                                               "reasons": reasons, "uncertain": a.uncertain, "rule_version": rule::RULE_VERSION } });
            alerted = alerts::fan_out_with(tx, tenant_id, project_id, f.id, "priority", None, Some(&detail)).await? > 0;
        }
        store::mark_alerted(tx, project_id, f.id).await?;
    }
    Ok(Outcome { changed, alerted })
}

fn kind_of(f: &Facts) -> Kind {
    match f.grouping_version {
        -1 => {
            let signal = f.signal["signal"].as_str().and_then(Signal::parse);
            let key = f.signal["key"].as_str().unwrap_or("");
            match signal {
                Some(s) if s.is_flow() => Kind::FlowSignal { flow: s.flow_of(key).unwrap_or(key).to_string(), critical: f.signal["critical"] == true },
                _ => Kind::PerformanceSignal,
            }
        }
        0 => Kind::Monitor,
        -2 => Kind::Dependency,
        _ if f.level == "fatal" => {
            Kind::Crash { anr: f.error_type.as_deref().is_some_and(|t| t.to_ascii_uppercase().contains("ANR")) || f.title.starts_with("ANR") }
        }
        _ => Kind::Error,
    }
}

fn active_of<'a>(f: &Facts, active: &'a HashMap<String, Active>) -> Option<&'a Active> {
    match f.platform.as_deref() {
        Some(p) => active.get(p),
        None => active.get("*"),
    }
}

fn inputs_of(f: &Facts, active: &HashMap<String, Active>, expensive: &Value, now: DateTime<Utc>) -> Inputs {
    let (users, basis) = if f.subjects > 0 {
        (f.subjects, UserBasis::Subjects)
    } else if f.sessions > 0 {
        (f.sessions, UserBasis::Sessions)
    } else {
        (f.occurrences, UserBasis::Occurrences)
    };
    let a = active_of(f, active);
    let active_users = match basis {
        UserBasis::Subjects => a.map(|a| a.subjects).filter(|n| *n > 0),
        UserBasis::Sessions => a.map(|a| a.sessions).filter(|n| *n > 0),
        UserBasis::Occurrences => None,
    };
    let flows: Vec<FlowHit> = f
        .flows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| {
            Some(FlowHit {
                flow: h["flow"].as_str()?.to_string(),
                critical: h["critical"] == true,
                users: h["users"].as_i64()?,
                runs: h["runs"].as_i64().unwrap_or(0),
            })
        })
        .collect();
    let release = f.release["verdict"].as_str().and_then(Verdict::parse).map(|verdict| ReleaseFact {
        release: f.release["release"].as_str().unwrap_or("").to_string(),
        platform: f.release["platform"].as_str().map(str::to_string),
        verdict,
        latest: f.release["latest"] == true,
    });
    let regressed = f.state == "regressed";
    let fix = regressed.then(|| FixRef {
        pr_number: f.fix["pr_number"].as_i64(),
        fixed_in_release: f.release["fixed_in_release"].as_str().or(f.fix["release"].as_str()).map(str::to_string),
    });
    let codes = |k: &str| -> Vec<String> { expensive[k].as_array().into_iter().flatten().filter_map(|g| g.as_str().map(str::to_string)).collect() };
    let gaps = codes("evidence_gaps");
    let loss_gaps = codes("loss_gaps");
    let telemetry_loss = (f.release["scope_status"] == "unreliable_coverage").then(|| f.release["latest_release"].as_str().unwrap_or("").to_string());
    let hours = |t: DateTime<Utc>| ((now - t).num_seconds().max(0) as f64) / 3600.0;
    Inputs {
        kind: kind_of(f),
        platform: f.platform.clone(),
        expected: matches!(f.level.as_str(), "warning" | "info" | "debug"),
        regressed,
        fix,
        users,
        basis,
        sessions: f.sessions,
        occurrences: f.occurrences,
        active_users,
        flows,
        release,
        hours_since_last_seen: hours(f.last_seen_at),
        hours_since_first_seen: hours(f.first_seen_at),
        trend: Trend { recent: trend_units(f).0, baseline_per_day: trend_units(f).1 as f64 / baseline_days(f, now), growth: Growth::NotJudged },
        uncertainty: Uncertainty {
            evidence_limit: expensive["evidence_limit"].as_str().map(str::to_string),
            flood_held: loss_gaps.iter().any(|g| g == "flood_cap_held"),
            evidence_gaps: gaps,
            loss_gaps,
            telemetry_loss,
            provisional: f.provisional,
        },
    }
}

/// `(last 24 hours, the days before)` in affected units: sessions when the issue's errors carry
/// sessions, else occurrences.
fn trend_units(f: &Facts) -> (i64, i64) {
    if f.sessions > 0 { (f.sessions_24h, f.sessions_before) } else { (f.occurrences_24h, f.occurrences_before) }
}

/// Whole days of baseline before the last 24 hours: the issue's age within the window.
fn baseline_days(f: &Facts, now: DateTime<Utc>) -> f64 {
    let age_h = ((now - f.first_seen_at).num_seconds().max(0) as f64 / 3600.0).min(rule::WINDOW_DAYS as f64 * 24.0);
    ((age_h - 24.0) / 24.0).max(1.0)
}

/// The trend through the gate of ADR 0030: overwhelming at once (p < 1e-6), otherwise a
/// candidate decided once on the 24 hours after it (data the first look never saw) against the
/// baseline it was found with; a rejected rise keeps the issue quiet for 24 hours. A confirmed
/// rise stays while the last 24 hours keep the recovery bar.
async fn decide_growth(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    f: &Facts,
    active: &HashMap<String, Active>,
    growth_candidates: &HashMap<(String, String), Candidate>,
    now: DateTime<Utc>,
) -> Result<(Growth, Value), StorageError> {
    let key = f.id.to_string();
    let age_h = (now - f.first_seen_at).num_seconds() as f64 / 3600.0;
    if age_h < rule::GROWTH_MIN_AGE_HOURS || !matches!(f.grouping_version, v if v > 0) {
        return Ok((Growth::NotJudged, Value::Null));
    }
    let (recent, before) = trend_units(f);
    // Exposure: the platform's sessions in each window when the issue counts sessions, else hours.
    let a = active_of(f, active).copied().unwrap_or_default();
    let (n_recent, n_before, basis) = if f.sessions > 0 && a.sessions_24h > 0 && a.sessions_before > 0 {
        (a.sessions_24h, a.sessions_before, "sessions")
    } else {
        (24, (baseline_days(f, now) * 24.0) as i64, "hours")
    };
    let was_growing = f.previous_facts["growth"] == "confirmed";
    let detail = |decided: &str| {
        json!({ "decided": decided, "basis": basis, "recent": { "affected": recent, "exposure": n_recent },
                                          "baseline": { "affected": before, "exposure": n_before } })
    };
    if was_growing {
        let keeps = rule::material_rise(recent, n_recent, before, n_before, true);
        return Ok((if keeps { Growth::Confirmed } else { Growth::Flat }, detail(if keeps { "still_growing" } else { "back_below_recovery_bar" })));
    }
    let candidate = growth_candidates.get(&(GROWTH_KIND.to_string(), key.clone()));
    if let Some(c) = candidate.filter(|c| c.waiting()) {
        if now - c.since < Duration::hours(24) {
            return Ok((Growth::Candidate, json!({ "decided": "awaiting_confirmation", "since": c.since })));
        }
        // The last 24 hours lie wholly after the candidate look: an independent sample.
        let (kb, nb) = (c.snapshot["baseline"].as_i64().unwrap_or(before), c.snapshot["baseline_exposure"].as_i64().unwrap_or(n_before));
        let confirmed = c.snapshot["basis"] == basis && stats::confirms_escalation(recent, n_recent, kb, nb);
        let result = json!({ "decided": if confirmed { "confirmed" } else { "not_confirmed" }, "since": c.since, "level": stats::CONFIRM_ALPHA,
                             "after_candidate": { "affected": recent, "exposure": n_recent }, "baseline": { "affected": kb, "exposure": nb } });
        if confirmed {
            candidates::clear(tx, project_id, &NO_SCOPE, GROWTH_KIND, &key).await?;
            return Ok((Growth::Confirmed, result));
        }
        candidates::reject(tx, project_id, &NO_SCOPE, GROWTH_KIND, &key, c.since, now, &result).await?;
        return Ok((Growth::Flat, result));
    }
    if candidate.is_some_and(|c| c.quiet_at(now)) {
        return Ok((Growth::Flat, json!({ "decided": "quiet_after_rejection", "quiet_until": candidate.and_then(|c| c.quiet_until) })));
    }
    if !rule::material_rise(recent, n_recent, before, n_before, false) {
        return Ok((if f.occurrences > 0 { Growth::Flat } else { Growth::NotJudged }, detail("no_material_rise")));
    }
    let p = stats::split_p_value(recent, before, n_recent, n_before);
    if p < stats::ESCALATED_IMMEDIATE_ALPHA {
        return Ok((Growth::Confirmed, json!({ "decided": "immediately", "p_value": p, "level": stats::ESCALATED_IMMEDIATE_ALPHA })));
    }
    let snapshot = json!({ "basis": basis, "baseline": before, "baseline_exposure": n_before, "recent": recent, "exposure": n_recent });
    candidates::start(tx, tenant_id, project_id, &NO_SCOPE, GROWTH_KIND, &key, now, &snapshot, &json!({ "p_value": p })).await?;
    Ok((Growth::Candidate, json!({ "decided": "awaiting_confirmation", "since": now, "p_value": p })))
}

/// What the filters read, and what the next assessment reuses.
fn facts_of(f: &Facts, i: &Inputs, a: &rule::Assessment, expensive: &Value, growth: Growth, growth_detail: &Value) -> Value {
    let new_in_release = i.release.as_ref().filter(|r| r.latest && matches!(r.verdict, Verdict::Introduced | Verdict::Escalated)).map(|r| r.release.clone());
    json!({
        "kind": match &i.kind {
            Kind::Error => "error", Kind::Crash { anr: true } => "anr", Kind::Crash { .. } => "crash", Kind::FlowSignal { .. } => "flow_signal",
            Kind::PerformanceSignal => "performance_signal", Kind::Monitor => "monitor", Kind::Dependency => "dependency",
        },
        "rule": a.rule,
        "users": i.users,
        "basis": i.basis.as_str(),
        "breaks_flow": !i.flows.is_empty() || matches!(i.kind, Kind::FlowSignal { .. }),
        "breaks_critical_flow": i.flows.iter().any(|h| h.critical) || matches!(i.kind, Kind::FlowSignal { critical: true, .. }),
        "flows": f.flows,
        "new_in_release": new_in_release,
        "release": f.release,
        "regressed": i.regressed,
        "has_triage": f.has_triage,
        "fix_attempts": f.fix_attempts,
        "has_suspect": expensive["has_suspect"] == true,
        "uncertain": a.uncertain,
        "growth": match growth { Growth::Confirmed => "confirmed", Growth::Candidate => "candidate", Growth::Flat => "flat", Growth::NotJudged => "not_judged" },
        "growth_detail": growth_detail,
        "expensive": expensive,
    })
}

/// `GET …/priorities`: counts per level, what changed since `since`, the assessment's state,
/// and the rule table (so a client can say what each level means without hard-coding it).
pub async fn summary(tx: &mut Tx, project_id: Uuid, since: DateTime<Utc>) -> Result<Value, StorageError> {
    let mut s = store::summary(tx, project_id, since).await?;
    s["rules"] = rule::rules_json();
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Facts {
        let now = Utc::now();
        Facts {
            id: Uuid::nil(),
            short_id: 1,
            state: "new".into(),
            level: "error".into(),
            error_type: Some("TypeError".into()),
            title: "TypeError: x".into(),
            platform: Some("ios".into()),
            provisional: false,
            grouping_version: 2,
            occurrence_count: 9,
            read_at: now,
            first_seen_at: now - Duration::days(3),
            last_seen_at: now,
            previous: None,
            previous_rule: None,
            previous_facts: json!({}),
            alerted_at: None,
            priority_since: None,
            subjects: 6,
            sessions: 7,
            occurrences: 9,
            sessions_24h: 4,
            occurrences_24h: 5,
            sessions_before: 3,
            occurrences_before: 4,
            flows: json!([{ "flow": "offer.submit", "critical": true, "users": 6, "runs": 6 }]),
            release: json!({ "release": "app@1.1.0", "platform": "ios", "verdict": "introduced", "latest": true, "scope_status": "unreliable_coverage",
                             "latest_release": "app@1.1.0" }),
            fix: Value::Null,
            signal: Value::Null,
            has_triage: false,
            fix_attempts: 0,
        }
    }

    #[test]
    fn stored_facts_become_the_rules_inputs() {
        let mut active = HashMap::new();
        active.insert("ios".to_string(), Active { subjects: 120, sessions: 130, sessions_24h: 60, sessions_before: 70 });
        let f = facts();
        let i =
            inputs_of(&f, &active, &json!({ "evidence_limit": "medium", "evidence_gaps": ["flood_cap_held"], "loss_gaps": ["flood_cap_held"] }), Utc::now());
        assert_eq!((i.users, i.basis, i.active_users), (6, UserBasis::Subjects, Some(120)));
        assert_eq!(i.flows[0].flow, "offer.submit");
        assert!(i.release.as_ref().is_some_and(|r| r.latest && r.verdict == Verdict::Introduced));
        assert!(i.uncertainty.flood_held);
        assert_eq!(i.uncertainty.telemetry_loss.as_deref(), Some("app@1.1.0"));
        let a = rule::assess(&i, None);
        assert_eq!(a.level, Level::Urgent);
        let stored = facts_of(&f, &i, &a, &Value::Null, Growth::NotJudged, &Value::Null);
        assert_eq!((stored["breaks_critical_flow"].clone(), stored["new_in_release"].clone()), (json!(true), json!("app@1.1.0")));
    }

    #[test]
    fn signal_monitor_and_crash_issues_are_recognised() {
        let mut f = facts();
        f.grouping_version = -1;
        f.signal = json!({ "signal": "flow_error_code", "key": "offer.submit#PRICE_STALE", "critical": true });
        assert_eq!(kind_of(&f), Kind::FlowSignal { flow: "offer.submit".into(), critical: true });
        f.grouping_version = 0;
        assert_eq!(kind_of(&f), Kind::Monitor);
        f.grouping_version = 2;
        f.level = "fatal".into();
        f.error_type = Some("ANR".into());
        assert_eq!(kind_of(&f), Kind::Crash { anr: true });
    }
}

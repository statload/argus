//! Feature flag / experiment correlation of an issue (P3 F10; docs/adr/0015).
//!
//! "Which flag variants is this issue over-represented in?" — answered from the occurrence
//! ledger and the exposure rollup (`argus_storage_postgres::flags`), decided by the pure rules in
//! `argus_domain::flags`. The answer is a statement about counts, with the counts: "occurs only /
//! mostly with `checkout_v2=on`". It never says cause, and when the denominator is not known it
//! says that instead of guessing.

pub mod api;

use argus_domain::flags::{self as rules, FlagCounts, FlagStatus, VariantCounts, Verdict};
use argus_storage_postgres::flags as store;
use argus_storage_postgres::{Tx, maintenance};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::error::ApiResult;

/// Flags listed in one answer (findings first, then by affected sessions).
pub const MAX_FLAGS_LISTED: usize = 50;
/// Default window: the observation window of a release (ADR 0007).
pub const DEFAULT_WINDOW_DAYS: i64 = argus_domain::regression::OBSERVATION_DAYS;

const NOT_A_CAUSE: &str = "That a flag causes the issue. A variant is rolled out to a population (a platform, a region, new accounts) and the population may be what differs; a finding says where the issue occurs, not why.";
const HOW_TO_DECLARE: &str = "To make exposure known, report flags for every session, not only with errors: call setFlags() / setFlag() (or watchFlags) on a client SDK with sessions — the set then travels on `session.start`, and a later change sends one `session.flags` event (flagExposure, on by default). Server-side SDKs have no sessions: flags passed per capture are reported with the error only.";

pub(crate) struct Analysis {
    pub data: Value,
    pub coverage: Value,
    pub warnings: Vec<String>,
}

fn pct(x: f64) -> String {
    if x >= 0.1 { format!("{:.0} %", x * 100.0) } else { format!("{:.1} %", x * 100.0) }
}

/// The sentence of a finding. Numbers first; "only" / "mostly" are the two claims ever made.
fn finding_summary(flag: &str, v: &rules::VariantResult) -> String {
    let total_affected = v.affected_sessions + v.other_affected_sessions;
    let label = format!("{flag}={}", v.variant);
    match v.verdict {
        Verdict::Only => format!(
            "Occurs only with `{label}`: all {total_affected} affected sessions that declared this flag had it ({} sessions had it in all), and none of the {} sessions with another variant was affected.",
            v.exposed_sessions, v.other_exposed_sessions
        ),
        _ => format!(
            "Occurs mostly with `{label}`: {} of {total_affected} affected sessions had it — {} of the {} sessions with it were affected, against {} of the {} with another variant{}.",
            v.affected_sessions,
            pct(v.rate.unwrap_or(0.0)),
            v.exposed_sessions,
            pct(v.other_rate.unwrap_or(0.0)),
            v.other_exposed_sessions,
            v.rate_ratio.map(|r| format!(" ({r:.1}×)")).unwrap_or_default()
        ),
    }
}

fn thresholds() -> Value {
    json!({
        "min_affected_sessions": rules::MIN_AFFECTED_SESSIONS,
        "min_exposed_sessions_per_side": rules::MIN_EXPOSED_SESSIONS,
        "family_wise_alpha": rules::ALPHA,
        "multiple_comparisons": "holm-bonferroni over every comparison of this answer",
        "min_rate_ratio": rules::MIN_RATE_RATIO,
        "max_variants_per_flag": rules::MAX_VARIANTS_PER_FLAG,
        "test": "one-sided, stratified by UTC day: affected sessions with the variant against the variant's share of the exposed sessions of the same day (Poisson-binomial tail; Mantel–Haenszel rate ratio; docs/adr/0030)",
    })
}

/// Flag correlation of one issue over a window clipped to retention, optionally in one release.
pub(crate) async fn analyze(
    tx: &mut Tx,
    project_id: Uuid,
    issue_id: Uuid,
    release: Option<&str>,
    window: (Option<DateTime<Utc>>, Option<DateTime<Utc>>),
) -> ApiResult<Analysis> {
    let now = Utc::now();
    let to = window.1.unwrap_or(now);
    let floor = to - Duration::days(maintenance::Retention::default().error_days);
    let from = window.0.unwrap_or(to - Duration::days(DEFAULT_WINDOW_DAYS)).max(floor);
    let mut warnings: Vec<String> = Vec::new();
    if window.0.is_some_and(|f| f < floor) {
        warnings
            .push(format!("The window was clipped to the last {} days: older occurrences are no longer stored.", maintenance::Retention::default().error_days));
    }

    let affected = store::issue_flags(tx, project_id, issue_id, release, from, to).await?;
    let keys: Vec<String> = {
        let mut k: Vec<String> = affected.pairs.iter().map(|p| p.key.clone()).collect();
        k.sort();
        k.dedup();
        k
    };
    // A session is counted on the day it was first seen with a pair, which can be the day
    // before the window opened for a session that failed just inside it.
    let exposure = store::exposure(tx, project_id, &affected.scopes, &keys, (from - Duration::days(1)).date_naive(), to.date_naive()).await?;

    // flag → variant → (affected declared, affected any, occurrences, exposed declared, exposed any)
    #[derive(Default, Clone, Copy)]
    struct Cell {
        affected: i64,
        affected_any: i64,
        occurrences: i64,
        exposed: i64,
        exposed_any: i64,
    }
    let mut table: BTreeMap<String, BTreeMap<String, Cell>> = BTreeMap::new();
    for p in &affected.pairs {
        let c = table.entry(p.key.clone()).or_default().entry(p.variant.clone()).or_default();
        c.affected = p.sessions_declared;
        c.affected_any = p.sessions;
        c.occurrences = p.occurrences;
    }
    for (key, variant, sessions, declared) in &exposure {
        let c = table.entry(key.clone()).or_default().entry(variant.clone()).or_default();
        c.exposed = *declared;
        c.exposed_any = *sessions;
    }
    // Day by day (docs/adr/0030): a rollout whose share changed inside the window is not mixed.
    // Exposure is counted on the day a session first reported a pair, affected sessions on the
    // day of the occurrence; an affected day without any exposure is left out and counted.
    let affected_days = store::affected_by_day(tx, project_id, issue_id, release, from, to).await?;
    let exposure_days = store::exposure_by_day(tx, project_id, &affected.scopes, &keys, (from - Duration::days(1)).date_naive(), to.date_naive()).await?;
    // flag → day → variant → (affected, exposed)
    type Days<'a> = BTreeMap<&'a str, BTreeMap<chrono::NaiveDate, BTreeMap<&'a str, (i64, i64)>>>;
    let mut days: Days<'_> = BTreeMap::new();
    for (key, variant, day, n) in &affected_days {
        days.entry(key).or_default().entry(*day).or_default().entry(variant).or_default().0 += n;
    }
    for (key, variant, day, n) in &exposure_days {
        if let Some(by_day) = days.get_mut(key.as_str()) {
            by_day.entry(*day).or_default().entry(variant).or_default().1 += n;
        }
    }
    let mut days_without_exposure: BTreeMap<String, i64> = BTreeMap::new();
    let counts: Vec<FlagCounts> = table
        .iter()
        .map(|(key, variants)| {
            let by_day: Vec<Vec<rules::VariantDay>> = days
                .get(key.as_str())
                .map(|d| {
                    d.values()
                        .map(|vs| vs.iter().map(|(v, (a, n))| rules::VariantDay { variant: (*v).to_string(), affected: *a, exposed: *n }).collect())
                        .collect()
                })
                .unwrap_or_default();
            let without: i64 =
                by_day.iter().filter(|d: &&Vec<rules::VariantDay>| d.iter().all(|v| v.exposed == 0)).flat_map(|d| d.iter().map(|v| v.affected)).sum();
            if without > 0 {
                days_without_exposure.insert(key.clone(), without);
            }
            FlagCounts {
                key: key.clone(),
                variants: variants
                    .iter()
                    .map(|(variant, c)| VariantCounts { variant: variant.clone(), affected: c.affected, exposed: c.exposed, affected_any: c.affected_any })
                    .collect(),
                by_day,
            }
        })
        .collect();
    for (key, n) in &days_without_exposure {
        warnings.push(format!(
            "Flag `{key}`: {n} affected session(s) fell on days without any declared exposure of the flag; they are left out of the day-by-day comparison."
        ));
    }
    let evaluation = rules::evaluate(&counts);

    let mut findings: Vec<Value> = Vec::new();
    let mut flags: Vec<(bool, i64, Value)> = Vec::new();
    let (mut tested, mut unknown_exposure, mut insufficient) = (0, 0, 0);
    for f in &evaluation.flags {
        match f.status {
            FlagStatus::Tested => tested += 1,
            FlagStatus::ExposureUnknown => unknown_exposure += 1,
            _ => insufficient += 1,
        }
        let mut has_finding = false;
        let mut variants: Vec<Value> = Vec::new();
        for v in &f.variants {
            let cell = table.get(&f.flag).and_then(|m| m.get(&v.variant)).copied().unwrap_or_default();
            let mut row = serde_json::to_value(v).unwrap_or(Value::Null);
            row["affected_occurrences"] = json!(cell.occurrences);
            // Sessions that reported the pair in any event; with flags sent on errors only this
            // is the affected sessions themselves, which is why it is not a denominator.
            row["sessions_reporting"] = json!(cell.exposed_any);
            if matches!(v.verdict, Verdict::Only | Verdict::Mostly) {
                has_finding = true;
                let summary = finding_summary(&f.flag, v);
                row["summary"] = json!(summary);
                let mut finding = row.clone();
                finding["flag"] = json!(f.flag);
                findings.push(finding);
            }
            variants.push(row);
        }
        variants.sort_by_key(|v| std::cmp::Reverse(v["affected_sessions_reported"].as_i64().unwrap_or(0)));
        variants.truncate(rules::MAX_VARIANTS_PER_FLAG);
        let listed = json!({
            "flag": f.flag, "status": f.status, "reason": f.reason,
            "affected_sessions": f.affected_sessions, "affected_sessions_reported": f.affected_sessions_reported,
            "exposed_sessions": f.exposed_sessions, "variants": variants,
        });
        flags.push((has_finding, f.affected_sessions_reported, listed));
    }
    findings.sort_by(|a, b| a["p_value"].as_f64().unwrap_or(1.0).total_cmp(&b["p_value"].as_f64().unwrap_or(1.0)));
    flags.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    let total_flags = flags.len();
    let truncated_flags = total_flags > MAX_FLAGS_LISTED;
    let flags: Vec<Value> = flags.into_iter().take(MAX_FLAGS_LISTED).map(|f| f.2).collect();

    let (status, summary) = if affected.occurrences == 0 {
        ("no_occurrences", "No occurrence of this issue in the window.".to_string())
    } else if affected.occurrences_with_flags == 0 {
        ("no_flags", format!("None of the {} occurrence(s) in the window reported feature flags.", affected.occurrences))
    } else if !findings.is_empty() {
        ("associated", findings.iter().filter_map(|f| f["summary"].as_str()).collect::<Vec<_>>().join(" "))
    } else if tested > 0 {
        (
            "no_association",
            format!(
                "No flag variant is over-represented: {} comparison(s) over {tested} flag(s), none significant at the family-wise level {} with a rate at least {}× higher.",
                evaluation.comparisons,
                rules::ALPHA,
                rules::MIN_RATE_RATIO
            ),
        )
    } else if unknown_exposure > 0 {
        (
            "exposure_unknown",
            if affected.sessions_with_flags > 0 {
                format!(
                    "{} affected session(s) reported flags, but only with the error: how many sessions WITHOUT the error had each variant is not known, so nothing can be called over-represented.",
                    affected.sessions_with_flags
                )
            } else {
                format!(
                    "{} occurrence(s) reported flags, but outside any session: exposure is counted per session, so how often each variant was in use without the error is not known.",
                    affected.occurrences_with_flags
                )
            },
        )
    } else {
        (
            "insufficient_data",
            format!("Too little data to compare any flag ({} affected session(s) with declared flags; see `thresholds`).", affected.sessions_declared),
        )
    };

    if unknown_exposure > 0 {
        warnings.push(format!(
            "{unknown_exposure} flag(s) have unknown exposure: they were reported with error events but not (or hardly) declared per session, so there is no denominator. {HOW_TO_DECLARE}"
        ));
    }
    if affected.occurrences_without_session > 0 {
        warnings.push(format!(
            "{} occurrence(s) carry no session id (backend errors, crashes before the session started): they are listed under `affected` but are in no comparison — exposure is counted per session.",
            affected.occurrences_without_session
        ));
    }
    let undeclared = affected.sessions_with_flags - affected.sessions_declared;
    if undeclared > 0 && affected.sessions_declared > 0 {
        warnings.push(format!(
            "{undeclared} of {} affected session(s) with flags never declared them in a session event (older SDK, or flags set per capture): they are left out of the comparison, which uses declared sessions on both sides.",
            affected.sessions_with_flags
        ));
    }
    if affected.truncated {
        warnings.push(format!("Only the newest {} occurrences in the window were aggregated.", store::MAX_OCCURRENCES));
    }
    if truncated_flags {
        warnings.push(format!(
            "{total_flags} flags were reported; the {MAX_FLAGS_LISTED} with findings or the most affected sessions are listed. All of them were compared."
        ));
    }
    if insufficient > 0 && findings.is_empty() {
        warnings.push(format!(
            "{insufficient} flag(s) could not be compared (too few sessions, a single variant, or too many variants); each says why under `flags[].reason`."
        ));
    }
    if !findings.is_empty() {
        warnings.push("A finding is where the issue occurs, not why: see `cannot_conclude`.".into());
    }
    if affected.scopes.len() > 1 {
        warnings.push(format!(
            "The issue occurred in {} environment + release scopes in the window; affected and exposed sessions are summed over them. Pass `release` to look at one.",
            affected.scopes.len()
        ));
    }

    let exposure_known = if tested > 0 && unknown_exposure == 0 {
        "declared"
    } else if tested > 0 {
        "partial"
    } else if unknown_exposure > 0 {
        "unknown"
    } else {
        "not_applicable"
    };
    let coverage = json!({
        "from": from, "to": to,
        "time_basis": "occurrences: client occurred_at; exposure: UTC day of server receive time, from one day before `from`",
        "exposure": exposure_known,
        "unit": "sessions that declared their flags in a session event (session.start / session.flags)",
        "counted_from": "occurrence ledger joined to per-occurrence flags; exposure rollup per environment + release + day + flag + variant",
        "occurrences_aggregated": affected.occurrences.min(store::MAX_OCCURRENCES),
        "flags_compared": tested, "flags_with_unknown_exposure": unknown_exposure, "flags_not_comparable": insufficient,
    });
    let data = json!({
        "issue_id": issue_id,
        "window": { "from": from, "to": to },
        "release": release,
        "scopes": affected.scopes.iter().map(|(e, r)| json!({ "environment": if e.is_empty() { Value::Null } else { json!(e) }, "release": if r.is_empty() { Value::Null } else { json!(r) } })).collect::<Vec<_>>(),
        "status": status,
        "summary": summary,
        "affected": {
            "occurrences": affected.occurrences,
            "occurrences_with_flags": affected.occurrences_with_flags,
            "occurrences_without_session": affected.occurrences_without_session,
            "sessions": affected.sessions,
            "sessions_with_flags": affected.sessions_with_flags,
            "sessions_with_declared_flags": affected.sessions_declared,
        },
        "findings": findings,
        "flags": flags,
        "comparisons": evaluation.comparisons,
        "thresholds": thresholds(),
        "cannot_conclude": [NOT_A_CAUSE],
    });
    Ok(Analysis { data, coverage, warnings })
}

/// What the investigation bundle and the handoff carry: the verdict and the findings, small
/// enough to stay when the bundle is cut. The full answer is `get_issue_flags`.
pub(crate) fn bundle_summary(a: &Analysis) -> Value {
    let findings: Vec<Value> = a.data["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .take(5)
        .map(|f| {
            json!({ "flag": f["flag"], "variant": f["variant"], "verdict": f["verdict"], "summary": f["summary"],
                    "affected_sessions": f["affected_sessions"], "exposed_sessions": f["exposed_sessions"],
                    "other_affected_sessions": f["other_affected_sessions"], "other_exposed_sessions": f["other_exposed_sessions"] })
        })
        .collect();
    json!({
        "status": a.data["status"],
        "summary": a.data["summary"],
        "exposure": a.coverage["exposure"],
        "findings": findings,
        "note": "Where the issue occurs, never why. Full answer with every flag and the thresholds: get_issue_flags.",
    })
}

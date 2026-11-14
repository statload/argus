//! Dependency alerts (P4 G10, migration 0022): a `dependency` rule fires when a dependency call's
//! error rate or p95 over the rule's window crosses its threshold with at least `min_calls`
//! calls in that window.
//!
//! * [`observe`], [`judge`], [`transition`] — the decision. Pure, tested here.
//! * [`evaluate`] — one run of the tenant's `evaluate_dependencies` job: every enabled rule ×
//!   every fingerprint with statistics in the rule's window (or still firing), the state change,
//!   the fingerprint's issue and the rule's alert — all in the job's transaction.
//!
//! The numbers are the SDKs' per-minute call statistics (every call counted, numbers only),
//! folded into 5-minute buckets: the window is the newest `window_secs / 300` buckets, the
//! current (still filling) one included. The p95 is interpolated inside the fixed histogram
//! buckets, as for the baseline (`model::quantile`).

use argus_storage_postgres::dependencies::{self as store, CatalogEntry, Source};
use argus_storage_postgres::dependency_alerts::{self as alerts_store, IssueText, Numbers, Rule};
use argus_storage_postgres::{Tx, alerts};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

use super::model;

/// What a rule fires on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Fraction of failed calls, `0 < x ≤ 1`.
    pub error_rate: Option<f64>,
    pub p95_ms: Option<f64>,
    pub min_calls: i64,
}

impl Thresholds {
    pub fn of(rule: &Rule) -> Thresholds {
        Thresholds { error_rate: rule.error_rate, p95_ms: rule.p95_ms, min_calls: rule.min_calls.max(1) }
    }
}

/// The numbers of one window: calls, failed calls, their rate and the interpolated p95.
pub fn observe(calls: i64, errors: i64, buckets: &[i64]) -> Numbers {
    let calls = calls.max(0);
    let errors = errors.clamp(0, calls);
    Numbers {
        calls,
        errors,
        error_rate: (calls > 0).then(|| errors as f64 / calls as f64),
        p95_ms: if calls > 0 { model::quantile(buckets, 0.95) } else { None },
    }
}

/// The judgement of one window against one rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// At least `min_calls` calls and a threshold reached: the names of the thresholds
    /// (`error_rate`, `p95`).
    Breach(Vec<&'static str>),
    /// At least `min_calls` calls, every threshold below.
    Healthy,
    /// Fewer than `min_calls` calls: nothing to judge (and so, for a firing rule, the end of
    /// the incident: the whole window went by without the evidence that started it).
    TooFewCalls,
}

pub fn judge(t: &Thresholds, n: &Numbers) -> Verdict {
    if n.calls < t.min_calls.max(1) {
        return Verdict::TooFewCalls;
    }
    let mut breached = Vec::new();
    if let (Some(limit), Some(rate)) = (t.error_rate, n.error_rate)
        && rate >= limit
    {
        breached.push("error_rate");
    }
    // A p95 in the overflow bucket is reported as 60 s ("at least"): a threshold up to 60 s is
    // reached by it, which is the most the histogram can say.
    if let (Some(limit), Some(p95)) = (t.p95_ms, n.p95_ms)
        && p95 >= limit
    {
        breached.push("p95");
    }
    if breached.is_empty() { Verdict::Healthy } else { Verdict::Breach(breached) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    /// ok (or never judged) → firing: open / regress the issue, alert.
    Opened,
    /// firing → firing: numbers refreshed, nothing announced.
    StillFiring,
    /// firing → ok: resolve the issue (when no other rule fires for it), the recovered message.
    Recovered,
    /// ok → ok.
    None,
}

pub fn transition(was_firing: bool, v: &Verdict) -> Transition {
    match (was_firing, v) {
        (false, Verdict::Breach(_)) => Transition::Opened,
        (true, Verdict::Breach(_)) => Transition::StillFiring,
        (true, _) => Transition::Recovered,
        (false, _) => Transition::None,
    }
}

/// The oldest bucket start inside a rule's window at `now`.
pub fn window_start(now: DateTime<Utc>, window_secs: i64) -> DateTime<Utc> {
    let buckets = (window_secs / store::WINDOW_BUCKET_SECS).max(1);
    store::window_bucket(now) - Duration::seconds((buckets - 1) * store::WINDOW_BUCKET_SECS)
}

fn percent(x: f64) -> String {
    let p = x * 100.0;
    if (p - p.round()).abs() < 0.05 { format!("{:.0}%", p) } else { format!("{p:.1}%") }
}

fn minutes(secs: i64) -> String {
    format!("{} min", secs / 60)
}

/// What the call is, in words, from the catalog's validated parts only: the shape when it is
/// literal-free, else operation and target, else the fingerprint reference.
pub fn what(fingerprint: &str, system: &str, c: Option<&CatalogEntry>) -> String {
    let shape = c.and_then(|c| c.shape.as_deref()).filter(|s| model::literal_free(s));
    let named = match (shape, c.and_then(|c| c.operation.as_deref()), c.and_then(|c| c.target.as_deref())) {
        (Some(s), _, _) => s.to_string(),
        (None, Some(op), Some(t)) => format!("{op} {t}"),
        (None, Some(op), None) => op.to_string(),
        (None, None, Some(t)) => t.to_string(),
        (None, None, None) => model::reference(fingerprint),
    };
    let named: String = named.chars().filter(|c| !c.is_control()).take(120).collect();
    format!("{system} {named}")
}

/// The issue title of an incident: `Dependency postgresql SELECT … FROM offers: error rate 35% ≥ 10% over 10 min`.
pub fn title(what: &str, t: &Thresholds, n: &Numbers, breached: &[&str], window_secs: i64) -> String {
    let mut parts = Vec::new();
    if breached.contains(&"error_rate")
        && let (Some(limit), Some(rate)) = (t.error_rate, n.error_rate)
    {
        parts.push(format!("error rate {} ≥ {}", percent(rate), percent(limit)));
    }
    if breached.contains(&"p95")
        && let (Some(limit), Some(p95)) = (t.p95_ms, n.p95_ms)
    {
        parts.push(format!("p95 {:.0} ms ≥ {:.0} ms", p95, limit));
    }
    let out = format!("Dependency {what}: {} over {}", parts.join(", "), minutes(window_secs));
    out.chars().take(250).collect()
}

/// The summary numbers an alert carries: no shape, no captured text beyond the validated
/// operation and target.
fn detail(fingerprint: &str, system: &str, c: Option<&CatalogEntry>, rule: &Rule, n: &Numbers, breached: &[&str]) -> Value {
    let round = |v: Option<f64>, k: f64| v.map(|x| (x * k).round() / k);
    json!({ "dependency": {
        "fingerprint": fingerprint, "ref": model::reference(fingerprint), "system": system,
        "operation": c.and_then(|c| c.operation.clone()), "target": c.and_then(|c| c.target.clone()),
        "calls": n.calls, "errors": n.errors, "error_rate": round(n.error_rate, 10_000.0), "p95_ms": round(n.p95_ms, 10.0),
        "window_secs": rule.window_secs,
        "thresholds": { "error_rate": rule.error_rate, "p95_ms": rule.p95_ms, "min_calls": rule.min_calls },
        "breached": breached,
    } })
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Evaluated {
    pub rules: usize,
    pub judged: usize,
    pub opened: usize,
    pub recovered: usize,
    pub alerts: usize,
}

/// One evaluation of the tenant's enabled dependency rules at `now`, in the caller's transaction.
/// Idempotent: a retried run finds the states it wrote (a firing rule is not opened twice), and
/// the deliveries are deduplicated per rule, issue and cooldown window.
pub async fn evaluate(tx: &mut Tx, tenant_id: Uuid, now: DateTime<Utc>) -> argus_storage_postgres::Result<Evaluated> {
    let mut out = Evaluated::default();
    // A disabled or deleted rule's incidents end silently; an issue no rule fires for is resolved.
    alerts_store::settle_orphans(tx, now).await?;
    for rule in alerts_store::enabled_rules(tx).await? {
        out.rules += 1;
        let t = Thresholds::of(&rule);
        let source = Source::Windows { since: window_start(now, rule.window_secs), environment: rule.environment.as_deref() };
        let totals = store::totals(tx, rule.project_id, source, rule.system.as_deref(), None, false).await?;
        let states = alerts_store::lock_states(tx, rule.id).await?;
        let mut by_fingerprint: HashMap<String, (String, Numbers)> =
            totals.iter().map(|w| (w.key.clone(), (w.system.clone(), observe(w.calls, w.errors, &w.buckets)))).collect();
        // A fingerprint that stopped reporting is judged on an empty window: it recovers.
        for (fp, s) in &states {
            if s.firing {
                by_fingerprint.entry(fp.clone()).or_insert_with(|| (String::new(), observe(0, 0, &[])));
            }
        }
        let fingerprints: BTreeSet<String> = by_fingerprint.keys().cloned().collect();
        let list: Vec<String> = fingerprints.iter().cloned().collect();
        let catalog: HashMap<String, CatalogEntry> =
            store::catalog(tx, rule.project_id, &list).await?.into_iter().map(|c| (c.fingerprint.clone(), c)).collect();
        for fp in &fingerprints {
            let (system, n) = &by_fingerprint[fp];
            let c = catalog.get(fp);
            let system = if system.is_empty() { c.map(|c| c.system.clone()).unwrap_or_else(|| "dependency".into()) } else { system.clone() };
            let verdict = judge(&t, n);
            let previous = states.get(fp);
            out.judged += 1;
            match transition(previous.is_some_and(|s| s.firing), &verdict) {
                Transition::Opened => {
                    let Verdict::Breach(breached) = &verdict else { continue };
                    let what = what(fp, &system, c);
                    let title = title(&what, &t, n, breached, rule.window_secs);
                    let culprit = model::reference(fp);
                    let error_type = if breached.contains(&"error_rate") { "DependencyErrorRate" } else { "DependencyLatency" };
                    let issue =
                        alerts_store::raise_issue(tx, tenant_id, rule.project_id, fp, &IssueText { title: &title, culprit: &culprit, error_type }, now).await?;
                    alerts_store::save_state(tx, tenant_id, rule.project_id, rule.id, fp, true, now, n, now).await?;
                    let d = detail(fp, &system, c, &rule, n, breached);
                    out.alerts +=
                        alerts::fan_out_rule(tx, tenant_id, rule.project_id, issue, rule.id, "dependency", rule.environment.as_deref(), Some(&d)).await?;
                    out.opened += 1;
                    tracing::info!(rule = %rule.id, fingerprint = %fp, calls = n.calls, errors = n.errors, "dependency alert rule started firing");
                }
                Transition::StillFiring => {
                    let since = previous.map(|s| s.since).unwrap_or(now);
                    alerts_store::save_state(tx, tenant_id, rule.project_id, rule.id, fp, true, since, n, now).await?;
                }
                Transition::Recovered => {
                    alerts_store::save_state(tx, tenant_id, rule.project_id, rule.id, fp, false, now, n, now).await?;
                    alerts_store::resolve_if_quiet(tx, rule.project_id, fp, now).await?;
                    if let Some(issue) = alerts_store::issue_of(tx, rule.project_id, fp).await? {
                        let reason = if verdict == Verdict::TooFewCalls { "below_min_calls" } else { "below_thresholds" };
                        let mut d = detail(fp, &system, c, &rule, n, &[]);
                        d["dependency"]["recovery"] = json!(reason);
                        out.alerts +=
                            alerts::fan_out_rule_recovery(tx, tenant_id, rule.project_id, issue, rule.id, rule.environment.as_deref(), Some(&d)).await?;
                    }
                    out.recovered += 1;
                    tracing::info!(rule = %rule.id, fingerprint = %fp, "dependency alert rule recovered");
                }
                Transition::None => {
                    // Numbers of a fingerprint the rule has judged before stay current for the view.
                    if previous.is_some() {
                        let since = previous.map(|s| s.since).unwrap_or(now);
                        alerts_store::save_state(tx, tenant_id, rule.project_id, rule.id, fp, false, since, n, now).await?;
                    }
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hist(bucket: usize, calls: i64) -> Vec<i64> {
        let mut b = vec![0; store::BUCKETS];
        b[bucket] = calls;
        b
    }

    const RATE: Thresholds = Thresholds { error_rate: Some(0.1), p95_ms: None, min_calls: 20 };

    #[test]
    fn an_error_rate_fires_only_with_enough_calls() {
        // 35 of 100 calls failed: 35 % ≥ 10 %.
        let n = observe(100, 35, &hist(2, 100));
        assert_eq!(n.error_rate, Some(0.35));
        assert_eq!(judge(&RATE, &n), Verdict::Breach(vec!["error_rate"]));
        // Exactly at the threshold fires; just below does not.
        assert_eq!(judge(&RATE, &observe(100, 10, &hist(2, 100))), Verdict::Breach(vec!["error_rate"]));
        assert_eq!(judge(&RATE, &observe(100, 9, &hist(2, 100))), Verdict::Healthy);
        // 19 calls, all failed: too few to say anything.
        assert_eq!(judge(&RATE, &observe(19, 19, &hist(2, 19))), Verdict::TooFewCalls);
        assert_eq!(judge(&RATE, &observe(20, 2, &hist(2, 20))), Verdict::Breach(vec!["error_rate"]));
        // Nothing at all.
        let empty = observe(0, 0, &[]);
        assert_eq!((empty.error_rate, empty.p95_ms), (None, None));
        assert_eq!(judge(&RATE, &empty), Verdict::TooFewCalls);
        // A min_calls of 0 is treated as 1: an empty window never fires.
        assert_eq!(judge(&Thresholds { min_calls: 0, ..RATE }, &empty), Verdict::TooFewCalls);
        // Counters that do not add up are clamped, never a rate above 1.
        assert_eq!(observe(10, 50, &hist(2, 10)).error_rate, Some(1.0));
    }

    #[test]
    fn a_p95_is_interpolated_inside_the_histogram_buckets() {
        let slow = Thresholds { error_rate: None, p95_ms: Some(1000.0), min_calls: 1 };
        // 95 calls in (2, 5] ms, 5 in (5000, 10000] ms: the 95th call is the last fast one.
        let mut b = hist(2, 95);
        b[12] = 5;
        let n = observe(100, 0, &b);
        assert_eq!(n.p95_ms, Some(5.0));
        assert_eq!(judge(&slow, &n), Verdict::Healthy);
        // 90 fast, 10 slow: the 95th call is in (5000, 10000], halfway through its bucket.
        let mut b = hist(2, 90);
        b[12] = 10;
        let n = observe(100, 0, &b);
        assert_eq!(n.p95_ms, Some(7500.0));
        assert_eq!(judge(&slow, &n), Verdict::Breach(vec!["p95"]));
        // Everything in the overflow bucket: "at least 60 s", which reaches a 60 s threshold.
        let n = observe(10, 0, &hist(15, 10));
        assert_eq!(n.p95_ms, Some(60_000.0));
        assert_eq!(judge(&Thresholds { p95_ms: Some(60_000.0), ..slow }, &n), Verdict::Breach(vec!["p95"]));
        // Both thresholds.
        let both = Thresholds { error_rate: Some(0.5), p95_ms: Some(1000.0), min_calls: 1 };
        assert_eq!(judge(&both, &observe(10, 10, &hist(15, 10))), Verdict::Breach(vec!["error_rate", "p95"]));
    }

    #[test]
    fn transitions_and_recovery() {
        let breach = Verdict::Breach(vec!["error_rate"]);
        assert_eq!(transition(false, &breach), Transition::Opened);
        assert_eq!(transition(true, &breach), Transition::StillFiring);
        assert_eq!(transition(true, &Verdict::Healthy), Transition::Recovered);
        // A whole window below min_calls ends the incident too.
        assert_eq!(transition(true, &Verdict::TooFewCalls), Transition::Recovered);
        assert_eq!(transition(false, &Verdict::Healthy), Transition::None);
        assert_eq!(transition(false, &Verdict::TooFewCalls), Transition::None);
    }

    #[test]
    fn the_window_is_the_newest_buckets_including_the_current_one() {
        let now: DateTime<Utc> = "2026-11-14T10:07:30Z".parse().unwrap();
        assert_eq!(window_start(now, 600), "2026-11-14T10:00:00Z".parse::<DateTime<Utc>>().unwrap());
        assert_eq!(window_start(now, 300), "2026-11-14T10:05:00Z".parse::<DateTime<Utc>>().unwrap());
        assert_eq!(window_start(now, 3600), "2026-11-14T09:10:00Z".parse::<DateTime<Utc>>().unwrap());
    }

    #[test]
    fn titles_name_the_call_from_validated_parts_only() {
        let fp = "dp1abcdefghijklmnopabcdefghijklmnop";
        let entry = |shape: Option<&str>| CatalogEntry {
            fingerprint: fp.into(),
            system: "postgresql".into(),
            operation: Some("SELECT".into()),
            target: Some("offers".into()),
            shape: shape.map(str::to_string),
        };
        let n = observe(100, 35, &hist(2, 100));
        let ok = entry(Some("SELECT … FROM offers WHERE id = ?"));
        assert_eq!(
            title(&what(fp, "postgresql", Some(&ok)), &RATE, &n, &["error_rate"], 600),
            "Dependency postgresql SELECT … FROM offers WHERE id = ?: error rate 35% ≥ 10% over 10 min"
        );
        // A shape that holds a literal is never used, even if it reached the catalog.
        let hostile = entry(Some("SELECT * FROM users WHERE email = 'zq@example.com'"));
        assert_eq!(what(fp, "postgresql", Some(&hostile)), "postgresql SELECT offers");
        assert_eq!(what(fp, "redis", None), format!("redis dep:{fp}"));
        let slow = Thresholds { error_rate: Some(0.1), p95_ms: Some(1000.0), min_calls: 1 };
        let mut b = hist(2, 90);
        b[12] = 10;
        assert_eq!(
            title("http GET api.example.com /x", &slow, &observe(100, 1, &b), &["p95"], 300),
            "Dependency http GET api.example.com /x: p95 7500 ms ≥ 1000 ms over 5 min"
        );
        assert_eq!(percent(0.125), "12.5%");
    }
}

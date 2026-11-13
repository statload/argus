//! Signal verdicts of one release scope (docs/adr/0013): flow failure and abandonment rates,
//! flow durations, backend route durations, web and mobile vitals.
//!
//! Runs in ADR 0007's `evaluate_release` job, after the error verdicts, and like them reads
//! only rollups — a handful of grouped queries over the hour buckets of the release and of the
//! four releases before it. The rules are pure (`argus_domain::signal`); this module supplies
//! the numbers, remembers the state and turns a new regression into the signal's one issue and
//! one alert.
//!
//! [`compute`] is the read-only half: the same comparison the worker stores, for the API to
//! show every flow of a release, not only the regressed ones.

use argus_domain::flow::Histogram;
use argus_domain::regression::{self as rules, Volume};
use argus_domain::signal::{self, Adoption, BaselineKind, BaselineOption, Finding, Proportion, Signal, TargetWindow};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;

use super::upkeep::day_floor;
use super::{histogram_from, hour_floor};
use crate::regressions::Scope;
use crate::{Result, Tx, alerts};

/// Keys judged per signal and evaluation, largest first. Beyond it the summary says so.
pub const MAX_EVALUATED_KEYS: usize = 200;
/// Marks issues that belong to a regression signal rather than to a fingerprint (monitors use 0).
pub const SIGNAL_GROUPING_VERSION: i32 = -1;
/// Error codes shown per side in the evidence of a failure-rate verdict.
const MAX_EVIDENCE_CODES: usize = 8;

/// Counters of one flow over some set of hour buckets.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FlowStats {
    pub started: i64,
    pub completed: i64,
    pub failed: i64,
    pub cancelled: i64,
    pub abandoned: i64,
    pub implied_starts: i64,
    pub late_results: i64,
    /// `[started, settled, completed, failed, cancelled, abandoned]`
    pub sessions: [i64; 6],
    pub subjects: [i64; 6],
    pub duration: Histogram,
    pub duration_sum_ms: f64,
    pub failed_codes: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateBasis {
    /// One session is one unit however often it retried: a looping client cannot fake a rate.
    Sessions,
    /// Scopes without sessions (backends): every run is a unit.
    Runs,
}

impl RateBasis {
    pub fn as_str(self) -> &'static str {
        match self {
            RateBasis::Sessions => "sessions",
            RateBasis::Runs => "runs",
        }
    }
}

impl FlowStats {
    pub fn add(&mut self, o: &FlowStats) {
        self.started += o.started;
        self.completed += o.completed;
        self.failed += o.failed;
        self.cancelled += o.cancelled;
        self.abandoned += o.abandoned;
        self.implied_starts += o.implied_starts;
        self.late_results += o.late_results;
        for i in 0..6 {
            self.sessions[i] += o.sessions[i];
            self.subjects[i] += o.subjects[i];
        }
        self.duration.merge(&o.duration);
        self.duration_sum_ms += o.duration_sum_ms;
        for (code, n) in &o.failed_codes {
            *self.failed_codes.entry(code.clone()).or_insert(0) += n;
        }
    }

    pub fn plus(&self, o: &FlowStats) -> FlowStats {
        let mut s = self.clone();
        s.add(o);
        s
    }

    /// Runs with a final outcome: the denominator of every rate.
    pub fn settled(&self) -> i64 {
        self.completed + self.failed + self.cancelled + self.abandoned
    }

    pub fn open(&self) -> i64 {
        (self.started - self.settled()).max(0)
    }

    /// Affected and settled units of a rate signal. Sessions are counted where they first
    /// reached the outcome, so in a slice of a release's hours a session can be affected
    /// without being new: the pair is clamped to stay a proportion.
    pub fn proportion(&self, signal: Signal, basis: RateBasis) -> Proportion {
        let (affected, units) = match (signal, basis) {
            (Signal::FlowAbandonment, RateBasis::Sessions) => (self.sessions[5], self.sessions[1]),
            (Signal::FlowAbandonment, RateBasis::Runs) => (self.abandoned, self.settled()),
            (_, RateBasis::Sessions) => (self.sessions[3], self.sessions[1]),
            (_, RateBasis::Runs) => (self.failed, self.settled()),
        };
        Proportion { affected: affected.clamp(0, units.max(0)), units: units.max(0) }
    }

    pub fn to_json(&self) -> Value {
        let settled = self.settled();
        let rate = |n: i64| (settled > 0).then(|| n as f64 / settled as f64);
        let actors = |a: &[i64; 6]| json!({ "started": a[0], "settled": a[1], "completed": a[2], "failed": a[3], "cancelled": a[4], "abandoned": a[5] });
        let p = signal::percentiles(&self.duration);
        json!({
            "runs": { "started": self.started, "settled": settled, "completed": self.completed, "failed": self.failed, "cancelled": self.cancelled,
                      "abandoned": self.abandoned, "open": self.open(), "implied_starts": self.implied_starts, "late_results": self.late_results },
            "rates": { "completion": rate(self.completed), "failure": rate(self.failed), "abandonment": rate(self.abandoned),
                       "cancellation": rate(self.cancelled) },
            "sessions": actors(&self.sessions),
            "subjects": actors(&self.subjects),
            "duration_ms": { "samples": p.samples, "p50": p.p50, "p75": p.p75, "p95": p.p95 },
            "failed_codes": self.failed_codes,
        })
    }
}

/// The time slices of one evaluation. Every boundary is the start of an hour; those older than
/// the last few days are the start of a day or the hour a release appeared, which is where the
/// stored rows of compacted days begin (`upkeep::compact`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Windows {
    /// Start of the current hour.
    pub now_hour: DateTime<Utc>,
    /// First bucket of the recent window (the last 24 hours, the current one included).
    pub recent_start: DateTime<Utc>,
    /// Hour in which the target release was first seen.
    pub release_first: DateTime<Utc>,
    /// Oldest bucket of the target release that is read: 14 whole days before today.
    pub horizon: DateTime<Utc>,
    /// Oldest bucket of an earlier release that is read: 14 whole days before the day the target appeared.
    pub historical_start: DateTime<Utc>,
}

impl Windows {
    pub fn new(now: DateTime<Utc>, release_first_seen: DateTime<Utc>) -> Windows {
        let now_hour = hour_floor(now);
        let release_first = hour_floor(release_first_seen);
        Windows {
            now_hour,
            recent_start: now_hour - Duration::hours(signal::RECENT_WINDOW_HOURS - 1),
            release_first,
            // Whole days: hours older than a few days are stored per day (`upkeep::compact`),
            // and a window must begin on a row boundary to read the same before and after.
            horizon: day_floor(now_hour) - Duration::days(rules::OBSERVATION_DAYS),
            historical_start: day_floor(release_first) - Duration::days(rules::OBSERVATION_DAYS),
        }
    }

    /// First bucket in which an earlier release runs concurrently with the recent window.
    pub fn concurrent_recent_start(&self) -> DateTime<Utc> {
        self.recent_start.max(self.release_first)
    }

    fn target_from(&self, window: TargetWindow) -> DateTime<Utc> {
        match window {
            TargetWindow::Recent => self.concurrent_recent_start(),
            TargetWindow::Observation => self.horizon.max(self.release_first),
        }
    }

    fn baseline_range(&self, kind: BaselineKind, window: TargetWindow) -> (DateTime<Utc>, DateTime<Utc>) {
        let end = self.now_hour + Duration::hours(1);
        match kind {
            BaselineKind::Concurrent => (self.target_from(window), end),
            BaselineKind::PreviousRelease => (self.historical_start, self.release_first),
            BaselineKind::SameReleaseEarlier => (self.horizon, self.recent_start),
        }
    }
}

/// Slices a bucket of some release falls into (SQL computes the index).
const RECENT: usize = 0; // target release, recent window
const EARLIER: usize = 1; // target release, before the recent window
const C_RECENT: usize = 2; // earlier release, concurrent with the recent window
const C_REST: usize = 3; // earlier release, since the target appeared but before the recent window
const HISTORICAL: usize = 4; // earlier release, the 14 days before the target appeared
const SLICES: usize = 5;

const SLICE_SQL: &str = "CASE WHEN b.release = $4 THEN CASE WHEN b.bucket_at >= $6 THEN 0 ELSE 1 END
                              ELSE CASE WHEN b.bucket_at >= $7 THEN 2 WHEN b.bucket_at >= $8 THEN 3 ELSE 4 END END";
const RANGE_SQL: &str = "b.project_id = $1 AND b.environment = $2 AND b.platform = $3 AND b.release = ANY($5)
                         AND b.bucket_at >= CASE WHEN b.release = $4 THEN $9 ELSE $10 END";

type Sliced<M> = HashMap<String, BTreeMap<String, [M; SLICES]>>;

fn slot<'a, M: Default>(map: &'a mut Sliced<M>, release: &str, key: &str, slice: i32) -> Option<&'a mut M> {
    let slices = map.entry(release.to_string()).or_default().entry(key.to_string()).or_insert_with(|| std::array::from_fn(|_| M::default()));
    slices.get_mut(usize::try_from(slice).ok()?)
}

trait Measure: Clone + Default {
    fn plus(&self, other: &Self) -> Self;
}

impl Measure for FlowStats {
    fn plus(&self, other: &Self) -> Self {
        FlowStats::plus(self, other)
    }
}

impl Measure for Histogram {
    fn plus(&self, other: &Self) -> Self {
        let mut h = self.clone();
        h.merge(other);
        h
    }
}

/// An earlier release as it is offered to the baseline choice for one key.
struct Earlier<'a, M> {
    release: &'a str,
    slices: Option<&'a [M; SLICES]>,
    regressed: bool,
}

struct Picked<M> {
    window: TargetWindow,
    target: M,
    /// A baseline that is not itself regressed.
    baseline: Option<(BaselineKind, Option<String>, M)>,
    /// The nearest earlier release running in the same hours, when that release is itself
    /// regressed: like with like, but a yardstick for "worse" only (`signal::combine`).
    degraded: Option<(String, M)>,
}

/// Chooses the target window and the baseline of one key in units of `units` (domain rules:
/// `pick_target_window`, `pick_baseline`).
fn pick<M: Measure>(target: &[M; SLICES], earlier: &[Earlier<'_, M>], units: impl Fn(&M) -> i64, minimum: i64) -> Picked<M> {
    let window = signal::pick_target_window(units(&target[RECENT]), minimum);
    let measured = match window {
        TargetWindow::Recent => target[RECENT].clone(),
        TargetWindow::Observation => target[RECENT].plus(&target[EARLIER]),
    };
    let empty = M::default();
    let concurrent = |e: &Earlier<'_, M>| match (e.slices, window) {
        (None, _) => empty.clone(),
        (Some(s), TargetWindow::Recent) => s[C_RECENT].clone(),
        (Some(s), TargetWindow::Observation) => s[C_RECENT].plus(&s[C_REST]),
    };
    let options: Vec<BaselineOption> = earlier
        .iter()
        .map(|e| BaselineOption { regressed: e.regressed, concurrent: units(&concurrent(e)), historical: e.slices.map_or(0, |s| units(&s[HISTORICAL])) })
        .collect();
    let own_earlier = (window == TargetWindow::Recent).then(|| units(&target[EARLIER]));
    let baseline = signal::pick_baseline(&options, own_earlier, minimum).map(|(kind, index)| match (kind, index) {
        (BaselineKind::Concurrent, Some(i)) => (kind, Some(earlier[i].release.to_string()), concurrent(&earlier[i])),
        (BaselineKind::PreviousRelease, Some(i)) => {
            (kind, Some(earlier[i].release.to_string()), earlier[i].slices.map(|s| s[HISTORICAL].clone()).unwrap_or_default())
        }
        _ => (BaselineKind::SameReleaseEarlier, None, target[EARLIER].clone()),
    });
    let degraded =
        signal::pick_concurrent(&options, minimum).filter(|i| options[*i].regressed).map(|i| (earlier[i].release.to_string(), concurrent(&earlier[i])));
    Picked { window, target: measured, baseline, degraded }
}

/// One signal key of the release, compared.
#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    pub signal: Signal,
    pub key: String,
    /// `judged`, or why there is no finding: `awaiting_adoption`, `insufficient_data`,
    /// `no_baseline`, `no_start_events`, `unreliable_coverage`.
    pub status: &'static str,
    pub finding: Option<Finding>,
    /// The signal was regressed in this release before this evaluation / is after it.
    pub was_regressed: bool,
    pub regressed: bool,
    /// Not worse than a baseline that is itself healthy: what ends an earlier release's incident.
    pub healthy: bool,
    pub baseline_release: Option<String>,
    /// Affected units (rates) or samples slower than the baseline's p95 (durations).
    pub affected: i64,
    pub critical: bool,
    pub title: String,
    pub evidence: Value,
}

/// A flow of the release next to its baseline, whatever the findings.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowView {
    pub flow: String,
    pub critical: bool,
    pub window: TargetWindow,
    pub target: FlowStats,
    pub baseline: Option<(BaselineKind, Option<String>, FlowStats)>,
    /// The baseline shown is an earlier release that is itself regressed for this flow (no
    /// healthy one exists): like with like, but not a picture of health.
    pub baseline_degraded: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScopeView {
    pub first_seen_at: DateTime<Utc>,
    pub windows: Windows,
    pub adoption: Adoption,
    /// Releases of the scope first seen before this one, newest first (at most the lookback).
    pub earlier_releases: Vec<String>,
    pub comparisons: Vec<Comparison>,
    pub flows: Vec<FlowView>,
    /// `domain` events a quota rejected in the recent window / the observation window.
    pub quota_dropped: (i64, i64),
    /// More keys than [`MAX_EVALUATED_KEYS`] for some signal; the smallest were not compared.
    pub truncated: bool,
}

impl ScopeView {
    pub fn adoption_json(&self) -> Value {
        adoption_json(&self.adoption)
    }
}

pub fn adoption_json(a: &Adoption) -> Value {
    json!({
        "share": a.share, "stage": a.stage.as_str(), "basis": a.basis.map(|b| b.as_str()),
        "release": a.release, "all_releases": a.all_releases, "window_hours": signal::RECENT_WINDOW_HOURS,
    })
}

fn percent(rate: Option<f64>) -> String {
    rate.map_or_else(|| "n/a".into(), |r| format!("{:.1} %", r * 100.0))
}

fn quantity(signal: Signal, value: Option<f64>) -> String {
    match (value, signal) {
        (None, _) => "n/a".into(),
        (Some(v), Signal::WebCls) => format!("{:.3}", v / 1000.0),
        (Some(v), _) => format!("{v:.0} ms"),
    }
}

fn subject_of(signal: Signal, key: &str) -> String {
    match signal.key_kind() {
        "flow" => format!("Flow {key}"),
        "app" => "App".to_string(),
        _ => format!("Route {key}"),
    }
}

fn top_codes(codes: &BTreeMap<String, i64>) -> Value {
    let mut sorted: Vec<(&String, &i64)> = codes.iter().filter(|(_, n)| **n > 0).collect();
    sorted.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    Value::Object(
        sorted.into_iter().take(MAX_EVIDENCE_CODES).map(|(code, n)| (if code.is_empty() { "(none)".to_string() } else { code.clone() }, json!(n))).collect(),
    )
}

struct Context<'a> {
    release: &'a str,
    windows: Windows,
    adoption: Adoption,
    quota_dropped: (i64, i64),
}

impl Context<'_> {
    fn no_verdict(&self) -> &'static str {
        signal::no_verdict_status(self.adoption.stage)
    }

    fn target_json(&self, window: TargetWindow) -> Value {
        json!({ "release": self.release, "window": window.as_str(), "from": self.windows.target_from(window), "to": self.windows.now_hour + Duration::hours(1) })
    }

    fn baseline_json(&self, kind: BaselineKind, release: &Option<String>, window: TargetWindow) -> Value {
        let (from, to) = self.windows.baseline_range(kind, window);
        json!({ "kind": kind.as_str(), "release": release.as_deref().unwrap_or(self.release), "from": from, "to": to })
    }
}

fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(b), Value::Object(e)) = (base.as_object_mut(), extra) {
        b.extend(e);
    }
    base
}

fn new_comparison(sig: Signal, key: &str, critical: bool, was: bool) -> Comparison {
    Comparison {
        signal: sig,
        key: key.to_string(),
        status: "judged",
        finding: None,
        was_regressed: was,
        regressed: was,
        healthy: false,
        baseline_release: None,
        affected: 0,
        critical,
        title: String::new(),
        evidence: Value::Null,
    }
}

const DEGRADED_NOTE: &str = "This earlier release is itself regressed for this key. Being worse than it in the same hours is the new release's own regression; being no worse than it says nothing about health.";

/// Reads the comparison with a regressed concurrent release (`degraded`) and the one with a
/// healthy baseline (`good`) together (`signal::combine`) and writes the result into `c` and
/// its evidence. Each side is `(finding, baseline description + numbers + test result)`.
fn conclude(
    c: &mut Comparison,
    evidence: &mut Value,
    was: bool,
    degraded: Option<(Finding, Value, String)>,
    good: Option<(Finding, Value, Option<String>)>,
) -> Option<signal::Decisive> {
    let combined = signal::combine(degraded.as_ref().map(|d| d.0), good.as_ref().map(|g| g.0))?;
    c.finding = Some(combined.finding);
    c.regressed = combined.state.map_or(was, |f| signal::next_regressed(was, f));
    c.healthy = combined.healthy;
    evidence["finding"] = json!(combined.finding.as_str());
    evidence["decided_by"] = json!(combined.decisive);
    match combined.decisive {
        signal::Decisive::DegradedConcurrent => {
            let (_, json, release) = degraded?;
            c.baseline_release = Some(release);
            *evidence = merge(evidence.take(), json);
            evidence["baseline"]["degraded"] = json!(true);
            evidence["baseline"]["note"] = json!(DEGRADED_NOTE);
            if let Some((finding, json, _)) = good {
                evidence["last_good_baseline"] = merge(json["baseline"].clone(), comparison_result(&json, finding));
            }
        }
        signal::Decisive::Baseline => {
            let (_, json, release) = good?;
            c.baseline_release = release;
            *evidence = merge(evidence.take(), json);
            if let Some((finding, json, _)) = degraded {
                evidence["concurrent_previous_release"] =
                    merge(merge(json["baseline"].clone(), comparison_result(&json, finding)), json!({ "degraded": true, "note": DEGRADED_NOTE }));
            }
        }
    }
    Some(combined.decisive)
}

/// The test result of one side, without its baseline description.
fn comparison_result(json: &Value, finding: Finding) -> Value {
    let mut out = json.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove("baseline");
        o.insert("finding".into(), json!(finding.as_str()));
    }
    out
}

/// A failure or abandonment rate of one flow.
fn judge_rate(
    ctx: &Context<'_>,
    sig: Signal,
    flow: &str,
    critical: bool,
    target: &[FlowStats; SLICES],
    earlier: &[Earlier<'_, FlowStats>],
    was: bool,
) -> Comparison {
    let mut c = new_comparison(sig, flow, critical, was);
    let base = json!({ "signal": sig.as_str(), "key": flow, "kind": "rate", "test": "fisher_exact_one_sided", "adoption": adoption_json(&ctx.adoption) });
    // Sessions when both sides have them, runs otherwise.
    let mut fallback: Option<(RateBasis, Picked<FlowStats>)> = None;
    let mut chosen: Option<(RateBasis, Picked<FlowStats>)> = None;
    for basis in [RateBasis::Sessions, RateBasis::Runs] {
        let units = |s: &FlowStats| s.proportion(sig, basis).units;
        let picked = pick(target, earlier, units, signal::MIN_RATE_UNITS);
        if units(&picked.target) >= signal::MIN_RATE_UNITS && (picked.baseline.is_some() || picked.degraded.is_some()) {
            chosen = Some((basis, picked));
            break;
        }
        // For the "no verdict" answer: the basis with enough target data, else sessions if any.
        let better = match &fallback {
            None => true,
            Some((b, p)) => p.target.proportion(sig, *b).units < signal::MIN_RATE_UNITS && units(&picked.target) >= signal::MIN_RATE_UNITS,
        };
        if better && (basis == RateBasis::Sessions || units(&picked.target) > 0) {
            fallback = Some((basis, picked));
        }
    }
    let Some((basis, picked)) = chosen.or(fallback) else {
        c.status = ctx.no_verdict();
        c.evidence = merge(base, json!({ "status": c.status }));
        return c;
    };
    let t = picked.target.proportion(sig, basis);
    let mut evidence = merge(
        base,
        json!({ "unit": basis.as_str(), "target": merge(ctx.target_json(picked.window), json!({ "affected": t.affected, "units": t.units, "rate": t.rate() })) }),
    );
    if sig == Signal::FlowFailure {
        evidence["error_codes"] = json!({ "target": top_codes(&picked.target.failed_codes) });
    }
    c.affected = t.affected;
    // A "flow" whose runs never report a start is result events of something else.
    if picked.target.implied_starts * 2 > picked.target.started {
        c.status = "no_start_events";
    } else if t.units < signal::MIN_RATE_UNITS {
        c.status = ctx.no_verdict();
    } else if picked.baseline.is_none() && picked.degraded.is_none() {
        c.status = "no_baseline";
    } else if sig == Signal::FlowAbandonment {
        let dropped = if picked.window == TargetWindow::Recent { ctx.quota_dropped.0 } else { ctx.quota_dropped.1 };
        if !signal::abandonment_is_judgeable(dropped, picked.target.settled()) {
            c.status = "unreliable_coverage";
            evidence["quota_dropped_domain_events"] = json!(dropped);
        }
    }
    // One side: the baseline with its numbers, and the test of the target against it.
    let side = |kind: BaselineKind, release: &Option<String>, stats: &FlowStats| {
        let b = stats.proportion(sig, basis);
        let d = signal::decide_rate(t, b);
        let mut baseline = merge(ctx.baseline_json(kind, release, picked.window), json!({ "affected": b.affected, "units": b.units, "rate": b.rate() }));
        if sig == Signal::FlowFailure {
            baseline["error_codes"] = top_codes(&stats.failed_codes);
        }
        (d, json!({ "baseline": baseline, "delta": d.delta, "ratio": d.ratio, "p_value": d.p_value }))
    };
    let good = picked.baseline.as_ref().map(|(kind, release, stats)| (side(*kind, release, stats), release.clone()));
    let degraded = picked.degraded.as_ref().map(|(release, stats)| (side(BaselineKind::Concurrent, &Some(release.clone()), stats), release.clone()));
    if c.status == "judged" {
        let decisive = conclude(
            &mut c,
            &mut evidence,
            was,
            degraded.as_ref().map(|((d, json), release)| (d.finding, json.clone(), release.clone())),
            good.as_ref().map(|((d, json), release)| (d.finding, json.clone(), release.clone())),
        );
        let decided = match decisive {
            Some(signal::Decisive::DegradedConcurrent) => degraded.as_ref().map(|((d, _), _)| *d),
            _ => good.as_ref().map(|((d, _), _)| *d),
        };
        if let Some(d) = decided {
            let mostly = (sig == Signal::FlowFailure)
                .then(|| picked.target.failed_codes.iter().filter(|(code, n)| !code.is_empty() && **n > 0).max_by_key(|(_, n)| **n))
                .flatten()
                .filter(|(_, n)| **n * 2 > picked.target.failed)
                .map(|(code, _)| format!(", mostly {code}"))
                .unwrap_or_default();
            c.title = format!("{}: {} {} (baseline {}){mostly}", subject_of(sig, flow), sig.metric(), percent(d.target_rate), percent(d.baseline_rate));
        }
    } else if let Some(json) = good.as_ref().map(|(side, _)| &side.1).or(degraded.as_ref().map(|(side, _)| &side.1)) {
        // No finding, but what there was to compare with is still shown.
        evidence["baseline"] = json["baseline"].clone();
    }
    evidence["status"] = json!(c.status);
    c.evidence = evidence;
    c
}

/// A duration distribution of one key (a flow's completed runs, a route, a vital).
fn judge_duration(
    ctx: &Context<'_>,
    sig: Signal,
    key: &str,
    critical: bool,
    target: &[Histogram; SLICES],
    earlier: &[Earlier<'_, Histogram>],
    was: bool,
) -> Comparison {
    let mut c = new_comparison(sig, key, critical, was);
    let minimum = signal::MIN_DURATION_SAMPLES as i64;
    let picked = pick(target, earlier, |h: &Histogram| h.total() as i64, minimum);
    let mut evidence = json!({
        "signal": sig.as_str(), "key": key, "kind": "duration", "unit": sig.unit(),
        "test": "mann_whitney_one_sided + share above the baseline p95 (fisher_exact_one_sided)",
        "absolute_floor": sig.absolute_floor(), "adoption": adoption_json(&ctx.adoption),
        "target": merge(ctx.target_json(picked.window), json!(signal::percentiles(&picked.target))),
    });
    if (picked.target.total() as i64) < minimum {
        c.status = ctx.no_verdict();
    } else if picked.baseline.is_none() && picked.degraded.is_none() {
        c.status = "no_baseline";
    }
    let side = |kind: BaselineKind, release: &Option<String>, hist: &Histogram| {
        let d = signal::decide_duration(&picked.target, hist, sig.absolute_floor());
        let baseline = merge(ctx.baseline_json(kind, release, picked.window), json!(signal::percentiles(hist)));
        (
            d,
            json!({ "baseline": baseline, "reason": d.reason, "p50_ratio": d.p50_ratio, "p95_ratio": d.p95_ratio, "shift": d.shift,
                    "tail_p_value": d.tail_p_value, "target_above_baseline_p95": d.target_above_baseline_p95 }),
        )
    };
    let good = picked.baseline.as_ref().map(|(kind, release, hist)| (side(*kind, release, hist), release.clone()));
    let degraded = picked.degraded.as_ref().map(|(release, hist)| (side(BaselineKind::Concurrent, &Some(release.clone()), hist), release.clone()));
    if c.status == "judged" {
        let decisive = conclude(
            &mut c,
            &mut evidence,
            was,
            degraded.as_ref().map(|((d, json), release)| (d.finding, json.clone(), release.clone())),
            good.as_ref().map(|((d, json), release)| (d.finding, json.clone(), release.clone())),
        );
        let decided = match decisive {
            Some(signal::Decisive::DegradedConcurrent) => degraded.as_ref().map(|((d, _), _)| *d),
            _ => good.as_ref().map(|((d, _), _)| *d),
        };
        if let Some(d) = decided {
            c.affected = d.target_above_baseline_p95.map_or(0, |share| (share * picked.target.total() as f64).round() as i64);
            let (name, t, b) = if d.reason == Some("slower_tail") { ("p95", d.target.p95, d.baseline.p95) } else { ("p50", d.target.p50, d.baseline.p50) };
            c.title = format!("{}: {} {name} {} (baseline {})", subject_of(sig, key), sig.metric(), quantity(sig, t), quantity(sig, b));
        }
    } else if let Some(json) = good.as_ref().map(|(side, _)| &side.1).or(degraded.as_ref().map(|(side, _)| &side.1)) {
        evidence["baseline"] = json["baseline"].clone();
    }
    evidence["status"] = json!(c.status);
    c.evidence = evidence;
    c
}

struct ScopeRow {
    first_seen_at: DateTime<Utc>,
    earlier: Vec<String>,
}

async fn scope_row(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>) -> Result<Option<ScopeRow>> {
    let Some(target) = sqlx::query("SELECT first_seen_at FROM release_scopes WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4")
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(scope.release)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    let first_seen_at: DateTime<Utc> = target.get("first_seen_at");
    // Release order = first seen by the server in this environment + platform (docs/adr/0007).
    let earlier = sqlx::query(
        "SELECT release FROM release_scopes
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND (first_seen_at, release) < ($4, $5)
         ORDER BY first_seen_at DESC, release DESC LIMIT $6",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(first_seen_at)
    .bind(scope.release)
    .bind(signal::BASELINE_LOOKBACK as i64)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| r.get("release"))
    .collect();
    Ok(Some(ScopeRow { first_seen_at, earlier }))
}

/// Compares every signal key of the release with its baseline. Reads rollups only.
pub async fn compute(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>, now: DateTime<Utc>) -> Result<Option<ScopeView>> {
    let Some(row) = scope_row(tx, project_id, scope).await? else { return Ok(None) };
    let w = Windows::new(now, row.first_seen_at);
    let mut releases: Vec<String> = vec![scope.release.to_string()];
    releases.extend(row.earlier.iter().cloned());

    // Adoption: the release's share of the scope's new sessions (or stored events) in the recent window.
    let traffic = sqlx::query(
        "SELECT COALESCE(sum(sessions) FILTER (WHERE release = $4), 0)::bigint AS s_release, COALESCE(sum(sessions), 0)::bigint AS s_all,
                COALESCE(sum(events) FILTER (WHERE release = $4), 0)::bigint AS e_release, COALESCE(sum(events), 0)::bigint AS e_all
         FROM release_traffic WHERE project_id = $1 AND environment = $2 AND platform = $3 AND bucket_at >= $5",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(w.recent_start)
    .fetch_one(&mut **tx)
    .await?;
    let adoption = signal::adoption(
        Volume { sessions: traffic.get("s_release"), events: traffic.get("e_release") },
        Volume { sessions: traffic.get("s_all"), events: traffic.get("e_all") },
    );
    let drops = sqlx::query(
        "SELECT COALESCE(sum(count) FILTER (WHERE bucket >= $2), 0)::bigint AS recent, COALESCE(sum(count), 0)::bigint AS observation
         FROM ingest_drops WHERE project_id = $1 AND kind = 'domain' AND reason = 'quota_exceeded' AND bucket >= $3",
    )
    .bind(project_id)
    .bind(w.concurrent_recent_start())
    .bind(w.horizon.max(w.release_first))
    .fetch_one(&mut **tx)
    .await?;
    let quota_dropped: (i64, i64) = (drops.get("recent"), drops.get("observation"));

    // Flow counters per release, flow and slice.
    let mut flows: Sliced<FlowStats> = HashMap::new();
    let sql = format!(
        "SELECT s.release, s.flow, s.slice,
                sum(s.started)::bigint AS started, sum(s.completed)::bigint AS completed, sum(s.failed)::bigint AS failed,
                sum(s.cancelled)::bigint AS cancelled, sum(s.abandoned)::bigint AS abandoned,
                sum(s.implied_starts)::bigint AS implied_starts, sum(s.late_results)::bigint AS late_results,
                sum(s.sessions_started)::bigint AS s0, sum(s.sessions_settled)::bigint AS s1, sum(s.sessions_completed)::bigint AS s2,
                sum(s.sessions_failed)::bigint AS s3, sum(s.sessions_cancelled)::bigint AS s4, sum(s.sessions_abandoned)::bigint AS s5,
                sum(s.subjects_started)::bigint AS u0, sum(s.subjects_settled)::bigint AS u1, sum(s.subjects_completed)::bigint AS u2,
                sum(s.subjects_failed)::bigint AS u3, sum(s.subjects_cancelled)::bigint AS u4, sum(s.subjects_abandoned)::bigint AS u5,
                sum(s.duration_sum_ms)::double precision AS duration_sum_ms
         FROM (SELECT b.*, {SLICE_SQL} AS slice FROM flow_buckets b WHERE {RANGE_SQL}) s
         GROUP BY s.release, s.flow, s.slice"
    );
    macro_rules! bind_range {
        ($q:expr) => {
            $q.bind(project_id)
                .bind(scope.environment)
                .bind(scope.platform)
                .bind(scope.release)
                .bind(&releases)
                .bind(w.recent_start)
                .bind(w.concurrent_recent_start())
                .bind(w.release_first)
                .bind(w.horizon)
                .bind(w.historical_start)
        };
    }
    for r in bind_range!(sqlx::query(sqlx::AssertSqlSafe(sql))).fetch_all(&mut **tx).await? {
        let Some(s) = slot(&mut flows, r.get("release"), r.get("flow"), r.get("slice")) else { continue };
        s.started = r.get("started");
        s.completed = r.get("completed");
        s.failed = r.get("failed");
        s.cancelled = r.get("cancelled");
        s.abandoned = r.get("abandoned");
        s.implied_starts = r.get("implied_starts");
        s.late_results = r.get("late_results");
        s.sessions = ["s0", "s1", "s2", "s3", "s4", "s5"].map(|c| r.get(c));
        s.subjects = ["u0", "u1", "u2", "u3", "u4", "u5"].map(|c| r.get(c));
        s.duration_sum_ms = r.get("duration_sum_ms");
    }
    // Their duration histograms and error-code splits: the stored counter objects, summed per key.
    for (column, is_hist) in [("duration_hist", true), ("failed_codes", false)] {
        let sql = format!(
            "SELECT s.release, s.flow, s.slice, h.key, sum(h.value::bigint)::bigint AS n
             FROM (SELECT b.release, b.flow, b.{column} AS counters, {SLICE_SQL} AS slice FROM flow_buckets b WHERE {RANGE_SQL}) s,
                  jsonb_each_text(s.counters) h
             GROUP BY s.release, s.flow, s.slice, h.key"
        );
        for r in bind_range!(sqlx::query(sqlx::AssertSqlSafe(sql))).fetch_all(&mut **tx).await? {
            let Some(s) = slot(&mut flows, r.get("release"), r.get("flow"), r.get("slice")) else { continue };
            let (key, n): (String, i64) = (r.get("key"), r.get("n"));
            if is_hist {
                s.duration.merge(&histogram_from(std::iter::once((key.as_str(), n))));
            } else if n > 0 {
                *s.failed_codes.entry(key).or_insert(0) += n;
            }
        }
    }
    // The other duration signals: one histogram per signal, release, key and slice.
    let mut perf: HashMap<Signal, Sliced<Histogram>> = HashMap::new();
    let sql = format!(
        "SELECT s.signal, s.release, s.key, s.slice, h.key AS bucket, sum(h.value::bigint)::bigint AS n
         FROM (SELECT b.signal, b.release, b.key, b.hist, {SLICE_SQL} AS slice FROM perf_buckets b WHERE {RANGE_SQL} AND b.signal = ANY($11)) s,
              jsonb_each_text(s.hist) h
         GROUP BY s.signal, s.release, s.key, s.slice, h.key"
    );
    let perf_signals: Vec<String> = Signal::PERF.iter().map(|s| s.as_str().to_string()).collect();
    for r in bind_range!(sqlx::query(sqlx::AssertSqlSafe(sql))).bind(&perf_signals).fetch_all(&mut **tx).await? {
        let Some(sig) = Signal::parse(r.get("signal")) else { continue };
        let Some(h) = slot(perf.entry(sig).or_default(), r.get("release"), r.get("key"), r.get("slice")) else { continue };
        let (bucket, n): (String, i64) = (r.get("bucket"), r.get("n"));
        h.merge(&histogram_from(std::iter::once((bucket.as_str(), n))));
    }

    // What is regressed right now in this release and the ones it can be compared with.
    // `superseded` = a later release ended the incident; this release's own numbers never got
    // better, so as a yardstick it is as regressed as before. (`recovered` rows are healthy again.)
    let stored = sqlx::query(
        "SELECT release, signal, key, verdict FROM release_signals
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = ANY($4) AND verdict IN ('regressed', 'superseded')",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(&releases)
    .fetch_all(&mut **tx)
    .await?;
    let regressed: std::collections::HashSet<(String, String, String)> = stored.iter().map(|r| (r.get("release"), r.get("signal"), r.get("key"))).collect();
    let open: std::collections::HashSet<(String, String)> = stored
        .iter()
        .filter(|r| r.get::<&str, _>("release") == scope.release && r.get::<&str, _>("verdict") == "regressed")
        .map(|r| (r.get("signal"), r.get("key")))
        .collect();
    // An earlier release as a yardstick / this release's own state.
    let is_regressed = |release: &str, sig: Signal, key: &str| {
        if release == scope.release {
            open.contains(&(sig.as_str().to_string(), key.to_string()))
        } else {
            regressed.contains(&(release.to_string(), sig.as_str().to_string(), key.to_string()))
        }
    };
    let critical: std::collections::HashSet<String> = sqlx::query("SELECT name FROM flows WHERE project_id = $1 AND critical")
        .bind(project_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|r| r.get("name"))
        .collect();

    let ctx = Context { release: scope.release, windows: w, adoption, quota_dropped };
    let mut comparisons = Vec::new();
    let mut views = Vec::new();
    let mut truncated = false;

    let empty_flows = BTreeMap::new();
    let target_flows = flows.get(scope.release).unwrap_or(&empty_flows);
    let mut names: Vec<&String> = target_flows.keys().collect();
    names.sort_by_key(|name| std::cmp::Reverse(target_flows[*name][RECENT].started + target_flows[*name][EARLIER].started));
    truncated |= names.len() > MAX_EVALUATED_KEYS;
    names.truncate(MAX_EVALUATED_KEYS);
    names.sort();
    for name in names {
        let slices = &target_flows[name];
        let is_critical = critical.contains(name);
        let earlier_for = |sig: Signal| -> Vec<Earlier<'_, FlowStats>> {
            row.earlier
                .iter()
                .map(|rel| Earlier { release: rel, slices: flows.get(rel).and_then(|m| m.get(name)), regressed: is_regressed(rel, sig, name) })
                .collect()
        };
        for sig in [Signal::FlowFailure, Signal::FlowAbandonment] {
            comparisons.push(judge_rate(&ctx, sig, name, is_critical, slices, &earlier_for(sig), is_regressed(scope.release, sig, name)));
        }
        let hist_slices: [Histogram; SLICES] = std::array::from_fn(|i| slices[i].duration.clone());
        let earlier_hists: Vec<Option<[Histogram; SLICES]>> =
            row.earlier.iter().map(|rel| flows.get(rel).and_then(|m| m.get(name)).map(|s| std::array::from_fn(|i| s[i].duration.clone()))).collect();
        let earlier: Vec<Earlier<'_, Histogram>> = row
            .earlier
            .iter()
            .zip(&earlier_hists)
            .map(|(rel, slices)| Earlier { release: rel, slices: slices.as_ref(), regressed: is_regressed(rel, Signal::FlowDuration, name) })
            .collect();
        comparisons.push(judge_duration(
            &ctx,
            Signal::FlowDuration,
            name,
            is_critical,
            &hist_slices,
            &earlier,
            is_regressed(scope.release, Signal::FlowDuration, name),
        ));

        // What the API shows next to the findings: the flow against the baseline its failure rate got.
        let basis_units = |s: &FlowStats| if s.sessions[1] >= signal::MIN_RATE_UNITS { s.sessions[1] } else { s.settled() };
        let picked = pick(slices, &earlier_for(Signal::FlowFailure), basis_units, signal::MIN_RATE_UNITS);
        let baseline_degraded = picked.baseline.is_none() && picked.degraded.is_some();
        let baseline = picked.baseline.or_else(|| picked.degraded.map(|(release, stats)| (BaselineKind::Concurrent, Some(release), stats)));
        views.push(FlowView { flow: name.clone(), critical: is_critical, window: picked.window, target: picked.target, baseline, baseline_degraded });
    }

    let empty_perf = BTreeMap::new();
    for sig in Signal::PERF {
        let by_release = perf.get(&sig);
        let target_keys = by_release.and_then(|m| m.get(scope.release)).unwrap_or(&empty_perf);
        let mut keys: Vec<&String> = target_keys.keys().filter(|k| k.as_str() != super::OTHER_KEY).collect();
        keys.sort_by_key(|k| std::cmp::Reverse(target_keys[*k][RECENT].total() + target_keys[*k][EARLIER].total()));
        truncated |= keys.len() > MAX_EVALUATED_KEYS;
        keys.truncate(MAX_EVALUATED_KEYS);
        keys.sort();
        for key in keys {
            let earlier: Vec<Earlier<'_, Histogram>> = row
                .earlier
                .iter()
                .map(|rel| Earlier {
                    release: rel,
                    slices: by_release.and_then(|m| m.get(rel)).and_then(|m| m.get(key)),
                    regressed: is_regressed(rel, sig, key),
                })
                .collect();
            comparisons.push(judge_duration(&ctx, sig, key, false, &target_keys[key], &earlier, is_regressed(scope.release, sig, key)));
        }
    }
    // A key that was regressed and has no data in range any more keeps its state (silence is not recovery).
    Ok(Some(ScopeView {
        first_seen_at: row.first_seen_at,
        windows: w,
        adoption,
        earlier_releases: row.earlier,
        comparisons,
        flows: views,
        quota_dropped,
        truncated,
    }))
}

/// A signal evaluation reads the buckets of the release and of its baseline candidates (two
/// weeks: three days of hours, the rest one row per day once compacted, `upkeep::compact`):
/// bounded by keys × rows, never by events, but more than the error verdicts read (measured
/// ≈ 0.12 s for 250 keys, docs/STATUS.md). So a scope is evaluated at most once per this many
/// release-evaluation debounces (30 s in production → 1 minute; 0 in tests → every time).
pub const INTERVAL_FACTOR: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Not evaluated within the interval: evaluate.
    Now,
    /// Evaluated too recently; a deferred evaluation was queued for when the interval ends.
    Deferred,
    /// Evaluated too recently, and the deferred evaluation is already queued.
    Queued,
}

/// Whether the scope's signals are due, queueing ONE deferred evaluation when they are not —
/// so the last events of a burst are still judged although nothing arrives after them.
pub async fn due(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, min_interval_secs: f64, now: DateTime<Utc>) -> Result<Due> {
    if min_interval_secs <= 0.0 {
        return Ok(Due::Now);
    }
    let row = sqlx::query(
        "SELECT evaluated_at, queued_at FROM release_signal_scopes
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 FOR UPDATE",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(Due::Now) };
    let interval = Duration::milliseconds((min_interval_secs * 1000.0) as i64);
    let next = row.get::<DateTime<Utc>, _>("evaluated_at") + interval;
    if next <= now {
        return Ok(Due::Now);
    }
    // A queued evaluation that is long overdue was lost (dead-lettered job): queue another.
    if row.get::<Option<DateTime<Utc>>, _>("queued_at").is_some_and(|q| q + interval + Duration::minutes(15) > now) {
        return Ok(Due::Queued);
    }
    sqlx::query("UPDATE release_signal_scopes SET queued_at = $5 WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4")
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(scope.release)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    let payload = json!({ "environment": scope.environment, "platform": scope.platform, "release": scope.release, "signals_only": true, "deferred": true });
    crate::jobs::enqueue(tx, tenant_id, Some(project_id), crate::jobs::KIND_EVALUATE_RELEASE, payload, Some(next)).await?;
    Ok(Due::Deferred)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Evaluation {
    pub judged: usize,
    /// Signal keys regressed in this release after the evaluation.
    pub regressed: usize,
    pub opened: usize,
    pub recovered: usize,
    pub alerts: usize,
}

struct Incident {
    issue_id: Uuid,
    release: String,
    /// The incident's release was first seen before the one being evaluated.
    earlier: bool,
}

fn alert_reason(sig: Signal) -> &'static str {
    match sig {
        Signal::FlowFailure => "flow_failure_rate",
        Signal::FlowAbandonment => "flow_abandonment_rate",
        _ => "latency_regressed",
    }
}

/// Opens the signal's issue, or brings it up to date. Returns the issue and whether this starts
/// a new incident (first ever, or the first after a recovery).
async fn raise(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    scope: &Scope<'_>,
    c: &Comparison,
    open: Option<&Incident>,
    now: DateTime<Utc>,
) -> Result<(Uuid, bool)> {
    let known = sqlx::query(
        "SELECT issue_id, state FROM signal_issues WHERE project_id = $1 AND environment = $2 AND platform = $3 AND signal = $4 AND key = $5 FOR UPDATE",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(c.signal.as_str())
    .bind(&c.key)
    .fetch_optional(&mut **tx)
    .await?;
    let occurrences = c.affected.max(1);
    let Some(known) = known else {
        let short_id: i64 = sqlx::query("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING issue_counter")
            .bind(project_id)
            .fetch_one(&mut **tx)
            .await?
            .get(0);
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO issues (id, tenant_id, project_id, short_id, title, culprit, error_type, level, platform, grouping_version, occurrence_count,
                                 first_seen_at, last_seen_at, first_occurred_at, last_occurred_at, first_release, last_release)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULLIF($9, ''), $10, $11, $12, $12, $12, $12, $13, $13)",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(project_id)
        .bind(short_id)
        .bind(&c.title)
        .bind(&c.key)
        .bind(c.signal.error_type())
        .bind(c.signal.issue_level())
        .bind(scope.platform)
        .bind(SIGNAL_GROUPING_VERSION)
        .bind(occurrences)
        .bind(now)
        .bind(scope.release)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "INSERT INTO signal_issues (tenant_id, project_id, environment, platform, signal, key, issue_id, state, release, opened_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'open', $8, $9, $9)",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(c.signal.as_str())
        .bind(&c.key)
        .bind(id)
        .bind(scope.release)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        return Ok((id, true));
    };
    let issue_id: Uuid = known.get("issue_id");
    let new_incident = known.get::<String, _>("state") == "recovered";
    // The numbers of the newest regressed release are what the issue shows. An incident that
    // is open for a LATER release is not overwritten by an older release that is also regressed.
    let owns = new_incident || open.is_none_or(|i| i.earlier || i.release == scope.release);
    if owns {
        sqlx::query(
            "UPDATE issues SET title = $2, occurrence_count = $3, last_seen_at = $4, last_occurred_at = $4, last_release = $5,
                    -- A new incident, or one more release that is regressed, reopens the issue; a
                    -- person's resolution of what this release already showed is left alone.
                    state = CASE WHEN $6 AND state = 'resolved' THEN 'regressed' ELSE state END,
                    resolved_at = CASE WHEN $6 AND state = 'resolved' THEN NULL ELSE resolved_at END,
                    resolved_in_release = CASE WHEN $6 AND state = 'resolved' THEN NULL ELSE resolved_in_release END
             WHERE id = $1",
        )
        .bind(issue_id)
        .bind(&c.title)
        .bind(occurrences)
        .bind(now)
        .bind(scope.release)
        .bind(new_incident || !c.was_regressed)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE signal_issues SET state = 'open', release = $6, updated_at = $7, recovered_at = NULL,
                    incidents = incidents + CASE WHEN $8 THEN 1 ELSE 0 END, opened_at = CASE WHEN $8 THEN $7 ELSE opened_at END
             WHERE project_id = $1 AND environment = $2 AND platform = $3 AND signal = $4 AND key = $5",
        )
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(c.signal.as_str())
        .bind(&c.key)
        .bind(scope.release)
        .bind(now)
        .bind(new_incident)
        .execute(&mut **tx)
        .await?;
    }
    Ok((issue_id, new_incident))
}

/// Ends the signal's incident — the issue is resolved by the data, not by a person — unless
/// another release of the scope is still regressed for the key: then the incident is that
/// release's now and stays open. Returns whether the issue was resolved.
async fn resolve(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>, c: &Comparison, issue_id: Uuid, now: DateTime<Utc>) -> Result<bool> {
    let still = sqlx::query(
        "SELECT s.release FROM release_signals s
         JOIN release_scopes rs ON rs.project_id = s.project_id AND rs.environment = s.environment AND rs.platform = s.platform AND rs.release = s.release
         WHERE s.project_id = $1 AND s.environment = $2 AND s.platform = $3 AND s.signal = $4 AND s.key = $5 AND s.verdict = 'regressed' AND s.release <> $6
         ORDER BY rs.first_seen_at DESC, rs.release DESC LIMIT 1",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(c.signal.as_str())
    .bind(&c.key)
    .bind(scope.release)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some(row) = still {
        sqlx::query(
            "UPDATE signal_issues SET release = $6, updated_at = $7
             WHERE project_id = $1 AND environment = $2 AND platform = $3 AND signal = $4 AND key = $5",
        )
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(c.signal.as_str())
        .bind(&c.key)
        .bind(row.get::<String, _>("release"))
        .bind(now)
        .execute(&mut **tx)
        .await?;
        return Ok(false);
    }
    sqlx::query("UPDATE issues SET state = 'resolved', resolved_at = $2, resolved_in_release = $3, fix_baseline = NULL WHERE id = $1 AND state <> 'resolved'")
        .bind(issue_id)
        .bind(now)
        .bind(scope.release)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE signal_issues SET state = 'recovered', recovered_at = $6, updated_at = $6
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND signal = $4 AND key = $5",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(c.signal.as_str())
    .bind(&c.key)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(true)
}

/// Recomputes the signal verdicts of one release scope and persists what changed. Idempotent:
/// a second run on the same data writes the same rows and alerts nobody.
pub async fn evaluate(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, now: DateTime<Utc>) -> Result<Option<Evaluation>> {
    // One signal key has ONE issue across the releases of an environment + platform, so the
    // evaluations of two releases of a scope must not interleave.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("signal-eval:{project_id}:{}:{}", scope.environment, scope.platform))
        .execute(&mut **tx)
        .await?;
    let Some(view) = compute(tx, project_id, scope, now).await? else { return Ok(None) };

    let incidents: HashMap<(String, String), Incident> = sqlx::query(
        "SELECT si.signal, si.key, si.issue_id, si.release,
                COALESCE((SELECT (rs.first_seen_at, rs.release) < ($4, $5) FROM release_scopes rs
                          WHERE rs.project_id = si.project_id AND rs.environment = si.environment AND rs.platform = si.platform
                            AND rs.release = si.release), false) AS earlier
         FROM signal_issues si WHERE si.project_id = $1 AND si.environment = $2 AND si.platform = $3 AND si.state = 'open'",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(view.first_seen_at)
    .bind(scope.release)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| ((r.get("signal"), r.get("key")), Incident { issue_id: r.get("issue_id"), release: r.get("release"), earlier: r.get("earlier") }))
    .collect();

    let mut out = Evaluation::default();
    let mut counts: BTreeMap<&'static str, BTreeMap<&'static str, i64>> = BTreeMap::new();
    let environment = Some(scope.environment).filter(|e| !e.is_empty());
    for c in &view.comparisons {
        let label = match (c.status, c.finding) {
            ("judged", Some(f)) => f.as_str(),
            (status, _) => status,
        };
        *counts.entry(c.signal.as_str()).or_default().entry(label).or_insert(0) += 1;
        out.judged += usize::from(c.finding.is_some());
        out.regressed += usize::from(c.regressed);
        let open = incidents.get(&(c.signal.as_str().to_string(), c.key.clone()));
        let key = |q: sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments>| {
            q.bind(project_id)
                .bind(scope.environment.to_string())
                .bind(scope.platform.to_string())
                .bind(scope.release.to_string())
                .bind(c.signal.as_str())
                .bind(c.key.clone())
        };
        const KEY: &str = "project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND signal = $5 AND key = $6";
        match (c.was_regressed, c.regressed) {
            (false, true) => {
                let (issue_id, new_incident) = raise(tx, tenant_id, project_id, scope, c, open, now).await?;
                let mut evidence = c.evidence.clone();
                if let (false, Some(i)) = (new_incident, open.filter(|i| i.release != scope.release)) {
                    // The same incident, now also in this release: still one issue.
                    evidence["continues_from"] = json!(i.release);
                }
                sqlx::query(
                    "INSERT INTO release_signals AS s (tenant_id, project_id, environment, platform, release, signal, key, verdict, verdict_at, regressed_at,
                                                       evidence, issue_id, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, 'regressed', $8, $8, $9, $10, $8)
                     ON CONFLICT (project_id, environment, platform, release, signal, key) DO UPDATE SET
                       verdict = 'regressed', verdict_at = $8, regressed_at = $8, recovered_at = NULL, superseded_by = NULL,
                       evidence = EXCLUDED.evidence, issue_id = EXCLUDED.issue_id, updated_at = $8",
                )
                .bind(tenant_id)
                .bind(project_id)
                .bind(scope.environment)
                .bind(scope.platform)
                .bind(scope.release)
                .bind(c.signal.as_str())
                .bind(&c.key)
                .bind(now)
                .bind(&evidence)
                .bind(issue_id)
                .execute(&mut **tx)
                .await?;
                out.opened += 1;
                // Once per (signal, key, release) and incident: `alerted_at` is the guard, as on
                // `release_issues` — a retried or repeated evaluation finds the row marked. A
                // release that is regressed while an earlier release's incident is still open
                // is announced too (once): the new release did not fix it, or made it worse.
                let sql = format!("UPDATE release_signals SET alerted_at = $7, alerts = alerts + 1 WHERE {KEY} AND alerted_at IS NULL");
                if key(sqlx::query(sqlx::AssertSqlSafe(sql))).bind(now).execute(&mut **tx).await?.rows_affected() == 1 {
                    let detail = json!({ "reason": alert_reason(c.signal), "release": scope.release, "baseline_release": c.baseline_release,
                                         "platform": Some(scope.platform).filter(|p| !p.is_empty()), "signal": c.signal.as_str(), "key": c.key,
                                         "continues_from": evidence["continues_from"] });
                    out.alerts += alerts::fan_out_with(tx, tenant_id, project_id, issue_id, "regression", environment, Some(&detail)).await?;
                }
            }
            (true, true) => {
                if c.finding.is_some() {
                    let sql = format!("UPDATE release_signals SET evidence = evidence || $7, updated_at = $8 WHERE {KEY}");
                    key(sqlx::query(sqlx::AssertSqlSafe(sql))).bind(&c.evidence).bind(now).execute(&mut **tx).await?;
                    if c.finding == Some(Finding::Worse) && open.is_some_and(|i| i.release == scope.release) {
                        raise(tx, tenant_id, project_id, scope, c, open, now).await?;
                    }
                }
            }
            (true, false) => {
                let sql = format!(
                    "UPDATE release_signals SET verdict = 'recovered', verdict_at = $7, recovered_at = $7, alerted_at = NULL, updated_at = $7,
                            evidence = evidence || jsonb_build_object('recovery', $8::jsonb)
                     WHERE {KEY}"
                );
                key(sqlx::query(sqlx::AssertSqlSafe(sql))).bind(now).bind(&c.evidence).execute(&mut **tx).await?;
                out.recovered += 1;
                // The incident ends with the last release that carried it.
                if let Some(i) = open {
                    resolve(tx, project_id, scope, c, i.issue_id, now).await?;
                }
            }
            (false, false) => {
                // A later release that is back at a healthy baseline ends what an earlier one
                // started. "No worse than the broken release" is not that.
                if let (true, Some(i)) = (c.healthy, open.filter(|i| i.earlier)) {
                    sqlx::query(
                        "UPDATE release_signals s SET verdict = 'superseded', superseded_by = $4, verdict_at = $7, recovered_at = $7, alerted_at = NULL, updated_at = $7
                         WHERE s.project_id = $1 AND s.environment = $2 AND s.platform = $3 AND s.signal = $5 AND s.key = $6 AND s.verdict = 'regressed'
                           AND s.release IN (SELECT rs.release FROM release_scopes rs
                                             WHERE rs.project_id = $1 AND rs.environment = $2 AND rs.platform = $3 AND (rs.first_seen_at, rs.release) < ($8, $4))",
                    )
                    .bind(project_id)
                    .bind(scope.environment)
                    .bind(scope.platform)
                    .bind(scope.release)
                    .bind(c.signal.as_str())
                    .bind(&c.key)
                    .bind(now)
                    .bind(view.first_seen_at)
                    .execute(&mut **tx)
                    .await?;
                    resolve(tx, project_id, scope, c, i.issue_id, now).await?;
                    out.recovered += 1;
                }
            }
        }
    }

    let regressed_now: i64 = sqlx::query(
        "SELECT count(*) FROM release_signals WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND verdict = 'regressed'",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .fetch_one(&mut **tx)
    .await?
    .get(0);
    let summary = json!({
        "adoption": view.adoption_json(),
        "counts": counts,
        "regressed": regressed_now,
        "flows": view.flows.len(),
        "keys_not_compared_over_limit": view.truncated,
        "quota_dropped_domain_events": { "recent": view.quota_dropped.0, "observation": view.quota_dropped.1 },
        "baseline_candidates": view.earlier_releases,
    });
    sqlx::query(
        "INSERT INTO release_signal_scopes AS s (tenant_id, project_id, environment, platform, release, evaluated_at, summary)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (project_id, environment, platform, release) DO UPDATE SET
           evaluated_at = EXCLUDED.evaluated_at, summary = EXCLUDED.summary, queued_at = NULL",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(now)
    .bind(&summary)
    .execute(&mut **tx)
    .await?;
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use argus_domain::signal::AdoptionStage;

    fn stats(settled_sessions: i64, failed_sessions: i64, abandoned_sessions: i64) -> FlowStats {
        let completed = settled_sessions - failed_sessions - abandoned_sessions;
        FlowStats {
            started: settled_sessions,
            completed,
            failed: failed_sessions,
            abandoned: abandoned_sessions,
            sessions: [settled_sessions, settled_sessions, completed, failed_sessions, 0, abandoned_sessions],
            ..Default::default()
        }
    }

    fn slices(recent: FlowStats, earlier: FlowStats, c_recent: FlowStats, c_rest: FlowStats, historical: FlowStats) -> [FlowStats; SLICES] {
        [recent, earlier, c_recent, c_rest, historical]
    }

    fn none() -> FlowStats {
        FlowStats::default()
    }

    fn context(adoption: Adoption, quota_dropped: (i64, i64)) -> Context<'static> {
        let now = "2026-11-13T10:30:00Z".parse().unwrap();
        Context { release: "app@2.0.0", windows: Windows::new(now, "2026-11-13T08:10:00Z".parse().unwrap()), adoption, quota_dropped }
    }

    fn full() -> Adoption {
        signal::adoption(Volume { sessions: 100, events: 0 }, Volume { sessions: 100, events: 0 })
    }

    #[test]
    fn windows_are_whole_hours_around_the_release() {
        let w = Windows::new("2026-11-13T10:30:00Z".parse().unwrap(), "2026-11-13T08:10:00Z".parse().unwrap());
        let at = |s: &str| s.parse::<DateTime<Utc>>().unwrap();
        assert_eq!(w.now_hour, at("2026-11-13T10:00:00Z"));
        assert_eq!(w.recent_start, at("2026-11-12T11:00:00Z"), "24 buckets, the current hour included");
        assert_eq!(w.release_first, at("2026-11-13T08:00:00Z"));
        // An earlier release is concurrent only from the hour the target appeared.
        assert_eq!(w.concurrent_recent_start(), at("2026-11-13T08:00:00Z"));
        // The far ends are whole days: older hours are stored per day.
        assert_eq!(w.historical_start, at("2026-10-30T00:00:00Z"));
        assert_eq!(w.horizon, at("2026-10-30T00:00:00Z"));
        assert_eq!(w.baseline_range(BaselineKind::PreviousRelease, TargetWindow::Recent), (at("2026-10-30T00:00:00Z"), at("2026-11-13T08:00:00Z")));
        // A release that has been out for a month: its recent window is the last 24 hours.
        let old = Windows::new(at("2026-11-13T10:30:00Z"), at("2026-10-01T00:00:00Z"));
        assert_eq!(old.concurrent_recent_start(), old.recent_start);
        assert_eq!(old.target_from(TargetWindow::Observation), at("2026-10-30T00:00:00Z"));
    }

    #[test]
    fn a_flow_that_fails_without_exceptions_is_judged_against_the_previous_release() {
        let ctx = context(full(), (0, 0));
        let target = slices(stats(100, 40, 0), none(), none(), none(), none());
        let previous = slices(none(), none(), none(), none(), stats(200, 6, 0));
        let earlier = [Earlier { release: "app@1.0.0", slices: Some(&previous), regressed: false }];
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", true, &target, &earlier, false);
        assert_eq!((c.status, c.finding, c.regressed, c.affected), ("judged", Some(Finding::Worse), true, 40));
        assert_eq!(c.baseline_release.as_deref(), Some("app@1.0.0"));
        assert_eq!(c.evidence["unit"], "sessions");
        assert_eq!(c.evidence["baseline"]["kind"], "previous_release");
        assert_eq!(c.evidence["target"]["window"], "recent");
        assert_eq!(c.evidence["adoption"]["stage"], "full");
        assert_eq!(c.title, "Flow checkout: failure rate 40.0 % (baseline 3.0 %)");
        // The same flow, abandonment: nothing changed there.
        let c = judge_rate(&ctx, Signal::FlowAbandonment, "checkout", true, &target, &earlier, false);
        assert_eq!((c.finding, c.regressed), (Some(Finding::NotWorse), false));
    }

    #[test]
    fn a_staged_release_is_compared_with_the_previous_release_in_the_same_hours() {
        let staged = signal::adoption(Volume { sessions: 10, events: 0 }, Volume { sessions: 100, events: 0 });
        assert_eq!(staged.stage, AdoptionStage::Staged);
        let ctx = context(staged, (0, 0));
        // Ten sessions so far: no verdict, and the reason is the rollout.
        let few = slices(stats(10, 4, 0), none(), none(), none(), none());
        let healthy_history = slices(none(), none(), none(), none(), stats(500, 10, 0));
        let earlier = [Earlier { release: "app@1.0.0", slices: Some(&healthy_history), regressed: false }];
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &few, &earlier, false);
        assert_eq!((c.status, c.finding, c.regressed), ("awaiting_adoption", None, false));
        assert_eq!(c.evidence["target"]["units"], 10);
        // The same numbers on a fully adopted release are simply too little data.
        let c = judge_rate(&context(full(), (0, 0)), Signal::FlowFailure, "checkout", false, &few, &earlier, false);
        assert_eq!(c.status, "insufficient_data");

        // Volume arrives while a payment provider is down for everybody: 30 % fail on both
        // releases in the same hours. Against last week that is a regression …
        let target = slices(stats(60, 18, 0), none(), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &target, &earlier, false);
        assert_eq!((c.finding, c.evidence["baseline"]["kind"].as_str()), (Some(Finding::Worse), Some("previous_release")));
        // … against the previous release's concurrent traffic it is not the release's doing.
        let concurrent = slices(none(), none(), stats(540, 162, 0), none(), stats(500, 10, 0));
        let earlier = [Earlier { release: "app@1.0.0", slices: Some(&concurrent), regressed: false }];
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &target, &earlier, false);
        assert_eq!((c.status, c.finding, c.regressed), ("judged", Some(Finding::NotWorse), false));
        assert_eq!(c.evidence["baseline"]["kind"], "concurrent");
        assert_eq!(c.evidence["adoption"]["share"], 0.1);
        // And when only the new release fails in those hours, it is.
        let healthy_now = slices(none(), none(), stats(540, 16, 0), none(), stats(500, 10, 0));
        let earlier = [Earlier { release: "app@1.0.0", slices: Some(&healthy_now), regressed: false }];
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &target, &earlier, false);
        assert_eq!((c.finding, c.evidence["baseline"]["kind"].as_str()), (Some(Finding::Worse), Some("concurrent")));
    }

    #[test]
    fn baselines_skip_broken_releases_and_fall_back_to_the_release_itself() {
        let ctx = context(full(), (0, 0));
        let target = slices(stats(100, 40, 0), none(), none(), none(), none());
        // The previous release was just as broken and is marked regressed: the one before it is the yardstick.
        let broken = slices(none(), none(), none(), none(), stats(300, 120, 0));
        let good = slices(none(), none(), none(), none(), stats(300, 9, 0));
        let earlier =
            [Earlier { release: "app@1.1.0", slices: Some(&broken), regressed: true }, Earlier { release: "app@1.0.0", slices: Some(&good), regressed: false }];
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &target, &earlier, false);
        assert_eq!((c.finding, c.baseline_release.as_deref()), (Some(Finding::Worse), Some("app@1.0.0")));
        // Without the marker the comparison would have said "no worse than before".
        let earlier = [Earlier { release: "app@1.1.0", slices: Some(&broken), regressed: false }];
        assert_eq!(judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &target, &earlier, false).finding, Some(Finding::NotWorse));

        // The first release of a scope: its own earlier days, once the newest day can stand alone.
        let own = slices(stats(100, 40, 0), stats(900, 27, 0), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &own, &[], false);
        assert_eq!(
            (c.finding, c.evidence["baseline"]["kind"].as_str(), c.evidence["baseline"]["release"].as_str()),
            (Some(Finding::Worse), Some("same_release_earlier"), Some("app@2.0.0"))
        );
        // Nothing to compare with at all.
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &target, &[], false);
        assert_eq!((c.status, c.finding), ("no_baseline", None));
    }

    #[test]
    fn a_broken_release_running_alongside_is_a_yardstick_for_worse_only() {
        let ctx = context(full(), (0, 0));
        // 1.0.0 is itself regressed (an outage) and fails 30 % in the same hours. Its history
        // is not trusted either. There is no other release.
        let outage = slices(none(), none(), stats(360, 108, 0), none(), stats(150, 5, 0));
        let only_broken = [Earlier { release: "app@1.0.0", slices: Some(&outage), regressed: true }];
        // The new release at the same 30 %: compared, not worse — and that changes nothing.
        let same = slices(stats(40, 12, 0), none(), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &same, &only_broken, false);
        assert_eq!((c.status, c.finding, c.regressed, c.healthy), ("judged", Some(Finding::NotWorse), false, false));
        assert_eq!((c.evidence["baseline"]["kind"].as_str(), c.evidence["baseline"]["degraded"].as_bool()), (Some("concurrent"), Some(true)));
        assert_eq!(c.evidence["decided_by"], "degraded_concurrent");
        // … also not for a release that was already regressed: "as bad as the broken one" is not a recovery.
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &same, &only_broken, true);
        assert_eq!((c.finding, c.regressed, c.healthy), (Some(Finding::NotWorse), true, false));
        // At 60 % it is worse than even the broken release: its own regression.
        let worse = slices(stats(100, 60, 0), none(), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &worse, &only_broken, false);
        assert_eq!((c.finding, c.regressed, c.baseline_release.as_deref()), (Some(Finding::Worse), true, Some("app@1.0.0")));
        assert_eq!(c.title, "Flow checkout: failure rate 60.0 % (baseline 30.0 %)");

        // With a healthy release before the broken one, that one decides what "healthy" is.
        let good = slices(none(), none(), none(), none(), stats(300, 9, 0));
        let both =
            [Earlier { release: "app@1.0.0", slices: Some(&outage), regressed: true }, Earlier { release: "app@0.9.0", slices: Some(&good), regressed: false }];
        // As bad as the broken release, worse than the last good one: regressed, and the evidence says it is not specific to this release.
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &same, &both, false);
        assert_eq!((c.finding, c.regressed, c.baseline_release.as_deref()), (Some(Finding::Worse), true, Some("app@0.9.0")));
        assert_eq!((c.evidence["decided_by"].as_str(), c.evidence["baseline"]["kind"].as_str()), (Some("baseline"), Some("previous_release")));
        let like = &c.evidence["concurrent_previous_release"];
        assert_eq!(
            (like["release"].as_str(), like["finding"].as_str(), like["degraded"].as_bool(), like["units"].as_i64()),
            (Some("app@1.0.0"), Some("not_worse"), Some(true), Some(360))
        );
        // Back at the last good release's rate while the broken one still runs: healthy, which is what ends an incident.
        let fixed = slices(stats(100, 3, 0), none(), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &fixed, &both, true);
        assert_eq!((c.finding, c.regressed, c.healthy, c.baseline_release.as_deref()), (Some(Finding::NotWorse), false, true, Some("app@0.9.0")));
        // Worse than both: the concurrent comparison leads, the last good baseline is in the evidence.
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &worse, &both, false);
        assert_eq!(
            (c.evidence["decided_by"].as_str(), c.evidence["last_good_baseline"]["release"].as_str(), c.evidence["last_good_baseline"]["finding"].as_str()),
            (Some("degraded_concurrent"), Some("app@0.9.0"), Some("worse"))
        );

        // Durations follow the same reading.
        let slow_before: [Histogram; SLICES] = [Histogram::new(), Histogram::new(), hist(1_000, 400.0), Histogram::new(), Histogram::new()];
        let broken = [Earlier { release: "api@1", slices: Some(&slow_before), regressed: true }];
        let as_slow: [Histogram; SLICES] = [hist(1_000, 400.0), Histogram::new(), Histogram::new(), Histogram::new(), Histogram::new()];
        let c = judge_duration(&ctx, Signal::SpanDuration, "/api/offers/:id", false, &as_slow, &broken, false);
        assert_eq!((c.status, c.finding, c.regressed, c.healthy), ("judged", Some(Finding::NotWorse), false, false));
        assert_eq!(c.evidence["baseline"]["degraded"], true);
    }

    #[test]
    fn an_open_signal_recovers_only_with_data_that_shows_it() {
        let ctx = context(full(), (0, 0));
        let good = slices(none(), none(), none(), none(), stats(300, 9, 0));
        let earlier = [Earlier { release: "app@1.0.0", slices: Some(&good), regressed: false }];
        // Back at the baseline in the newest 24 hours, although the days before were broken.
        let recovered = slices(stats(100, 3, 0), stats(400, 160, 0), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &recovered, &earlier, true);
        assert_eq!((c.finding, c.was_regressed, c.regressed), (Some(Finding::NotWorse), true, false));
        // Too little in the newest slice: the whole observation window is judged, and it is still bad.
        let quiet = slices(stats(5, 0, 0), stats(400, 160, 0), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &quiet, &earlier, true);
        assert_eq!((c.evidence["target"]["window"].as_str(), c.regressed), (Some("observation"), true));
        // Silence keeps the state.
        let silent = slices(stats(5, 0, 0), none(), none(), none(), none());
        let c = judge_rate(&ctx, Signal::FlowFailure, "checkout", false, &silent, &earlier, true);
        assert_eq!((c.status, c.regressed), ("insufficient_data", true));
    }

    #[test]
    fn abandonment_is_not_judged_on_dropped_results_and_fake_flows_are_skipped() {
        let target = slices(stats(100, 0, 40), none(), none(), none(), none());
        let good = slices(none(), none(), none(), none(), stats(300, 0, 9));
        let earlier = [Earlier { release: "app@1.0.0", slices: Some(&good), regressed: false }];
        let c = judge_rate(&context(full(), (0, 0)), Signal::FlowAbandonment, "checkout", false, &target, &earlier, false);
        assert_eq!((c.status, c.finding), ("judged", Some(Finding::Worse)));
        // A quota rejected domain events in the window: a missing result looks like an abandoned run.
        let c = judge_rate(&context(full(), (25, 25)), Signal::FlowAbandonment, "checkout", false, &target, &earlier, false);
        assert_eq!((c.status, c.finding, c.regressed), ("unreliable_coverage", None, false));
        assert_eq!(c.evidence["quota_dropped_domain_events"], 25);
        // The failure rate of the same flow is still judged: a dropped result is no more often a failure than a success.
        let failing = slices(stats(100, 40, 0), none(), none(), none(), none());
        let c = judge_rate(&context(full(), (25, 25)), Signal::FlowFailure, "checkout", false, &failing, &earlier, false);
        assert_eq!(c.status, "judged");

        // Result events without starts are not an operation.
        let mut only_results = stats(100, 100, 0);
        only_results.implied_starts = 100;
        let c = judge_rate(
            &context(full(), (0, 0)),
            Signal::FlowFailure,
            "offer.submit",
            false,
            &slices(only_results, none(), none(), none(), none()),
            &earlier,
            false,
        );
        assert_eq!((c.status, c.finding), ("no_start_events", None));
    }

    #[test]
    fn backends_without_sessions_are_judged_per_run() {
        let runs = |settled: i64, failed: i64| FlowStats { started: settled, completed: settled - failed, failed, ..Default::default() };
        let target = slices(runs(200, 80), none(), none(), none(), none());
        let good = slices(none(), none(), none(), none(), runs(900, 27));
        let earlier = [Earlier { release: "api@1", slices: Some(&good), regressed: false }];
        let c = judge_rate(&context(full(), (0, 0)), Signal::FlowFailure, "invoice.issue", false, &target, &earlier, false);
        assert_eq!((c.finding, c.evidence["unit"].as_str(), c.affected), (Some(Finding::Worse), Some("runs"), 80));
        // The dominant error code is named when it explains most failures.
        let mut declined = runs(200, 80);
        declined.failed_codes = BTreeMap::from([("DECLINED".to_string(), 70), (String::new(), 10)]);
        let c = judge_rate(
            &context(full(), (0, 0)),
            Signal::FlowFailure,
            "invoice.issue",
            false,
            &slices(declined, none(), none(), none(), none()),
            &earlier,
            false,
        );
        assert_eq!(c.title, "Flow invoice.issue: failure rate 40.0 % (baseline 3.0 %), mostly DECLINED");
        assert_eq!(c.evidence["error_codes"]["target"], json!({ "DECLINED": 70, "(none)": 10 }));
    }

    fn hist(n: u64, value: f64) -> Histogram {
        let mut h = Histogram::new();
        // A spread around `value` so the histogram is not one bucket.
        for i in 0..n {
            h.record(value * (0.8 + 0.4 * (i % 11) as f64 / 10.0));
        }
        h
    }

    #[test]
    fn a_slower_route_is_a_verdict_only_above_the_effect_floor() {
        let ctx = context(full(), (0, 0));
        let base: [Histogram; SLICES] = [Histogram::new(), Histogram::new(), Histogram::new(), Histogram::new(), hist(2_000, 200.0)];
        let earlier = [Earlier { release: "api@1", slices: Some(&base), regressed: false }];
        let slow: [Histogram; SLICES] = [hist(1_000, 400.0), Histogram::new(), Histogram::new(), Histogram::new(), Histogram::new()];
        let c = judge_duration(&ctx, Signal::SpanDuration, "/api/offers/:id", false, &slow, &earlier, false);
        assert_eq!((c.status, c.finding, c.regressed), ("judged", Some(Finding::Worse), true));
        assert_eq!(c.evidence["reason"], "distribution_shift");
        assert!(c.title.starts_with("Route /api/offers/:id: request duration p50 "), "{}", c.title);
        // 5 % slower: not a verdict however many samples.
        let slight: [Histogram; SLICES] = [hist(50_000, 210.0), Histogram::new(), Histogram::new(), Histogram::new(), Histogram::new()];
        assert_eq!(judge_duration(&ctx, Signal::SpanDuration, "/api/offers/:id", false, &slight, &earlier, false).finding, Some(Finding::NotWorse));
        // Too few samples, and no baseline.
        let few: [Histogram; SLICES] = [hist(50, 400.0), Histogram::new(), Histogram::new(), Histogram::new(), Histogram::new()];
        assert_eq!(judge_duration(&ctx, Signal::SpanDuration, "/x", false, &few, &earlier, false).status, "insufficient_data");
        assert_eq!(judge_duration(&ctx, Signal::SpanDuration, "/x", false, &slow, &[], false).status, "no_baseline");
        // CLS is shown as a score, not as milliseconds.
        let cls_base: [Histogram; SLICES] = [Histogram::new(), Histogram::new(), Histogram::new(), Histogram::new(), hist(2_000, 80.0)];
        let cls_slow: [Histogram; SLICES] = [hist(1_000, 300.0), Histogram::new(), Histogram::new(), Histogram::new(), Histogram::new()];
        let earlier = [Earlier { release: "web@1", slices: Some(&cls_base), regressed: false }];
        let c = judge_duration(&ctx, Signal::WebCls, "/offers/:id", false, &cls_slow, &earlier, false);
        assert_eq!(c.finding, Some(Finding::Worse));
        assert!(c.title.contains("CLS p50 0.") && !c.title.contains("ms"), "{}", c.title);
    }

    #[test]
    fn flow_numbers_serialise_with_rates_over_settled_runs() {
        let mut s = stats(10, 2, 3);
        s.started = 12;
        let v = s.to_json();
        assert_eq!(v["runs"]["open"], 2);
        assert_eq!(v["runs"]["settled"], 10);
        assert_eq!(v["rates"]["completion"], 0.5);
        assert_eq!(v["rates"]["failure"], 0.2);
        assert_eq!(v["rates"]["abandonment"], 0.3);
        assert_eq!(FlowStats::default().to_json()["rates"]["completion"], Value::Null, "no settled run: no rate, not 0 %");
        // Sessions counted where they first reached an outcome can exceed a slice's new sessions.
        let odd = FlowStats { sessions: [0, 3, 0, 5, 0, 0], ..Default::default() };
        assert_eq!(odd.proportion(Signal::FlowFailure, RateBasis::Sessions), Proportion { affected: 3, units: 3 });
    }
}

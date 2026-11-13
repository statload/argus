//! Business flow impact and regressions beyond error counts (P3 F4/F5, docs/adr/0013).
//!
//! Everything here reads rollups the worker maintains; verdicts are computed by the worker
//! (`argus_storage_postgres::flows::evaluate`) with the rules of `argus_domain::signal`. This
//! module labels the numbers — a rate from sampled or quota-limited telemetry is never shown
//! as exact — and compares "before" with "after" with the same tests the verdicts use.

pub mod api;

use argus_domain::signal::{self, Finding, Signal};
use argus_domain::{flow, regression as rules};
use argus_storage_postgres::flows::evaluate::{FlowStats, RateBasis};
use serde_json::{Value, json};

/// The documented thresholds, repeated in every answer that depends on them.
pub(crate) fn thresholds() -> Value {
    json!({
        "rate": {
            "test": "Fisher's exact test, one-sided",
            "alpha": signal::RATE_ALPHA,
            "min_settled_units": signal::MIN_RATE_UNITS,
            "min_affected_units": signal::MIN_RATE_AFFECTED,
            "material": { "min_delta": signal::RATE_MIN_DELTA, "ratio": signal::RATE_RATIO, "or_delta": signal::RATE_LARGE_DELTA },
            "recovery": { "ratio_below": signal::RATE_RECOVERY_RATIO, "delta_below": signal::RATE_RECOVERY_DELTA },
            "unit": "sessions with a settled run when both sides have enough, otherwise settled runs",
        },
        "duration": {
            "test": "Mann-Whitney U on histograms (shift) and Fisher's exact test on the share above the baseline p95 (tail), one-sided",
            "alpha_each": signal::DURATION_ALPHA,
            "min_samples": signal::MIN_DURATION_SAMPLES,
            "ratio": signal::DURATION_RATIO,
            "recovery_ratio_below": signal::DURATION_RECOVERY_RATIO,
            "absolute_floor": Signal::ALL.iter().filter(|s| !s.is_rate()).map(|s| (s.as_str().to_string(), json!({ "value": s.absolute_floor(), "unit": s.unit() })))
                .collect::<serde_json::Map<_, _>>(),
            "histogram_relative_error": 0.044,
        },
        "windows": {
            "recent_hours": signal::RECENT_WINDOW_HOURS,
            "observation_days": rules::OBSERVATION_DAYS,
            "baseline_lookback_releases": signal::BASELINE_LOOKBACK,
            "baseline_order": ["concurrent", "previous_release", "same_release_earlier"],
        },
        "adoption": { "staged_below_share": signal::STAGED_BELOW_SHARE, "full_from_share": signal::FULL_FROM_SHARE },
        "abandonment": {
            "default_timeout_seconds": flow::DEFAULT_TIMEOUT_SECS,
            "derived": { "p99_factor": flow::TIMEOUT_P99_FACTOR, "min_seconds": flow::MIN_DERIVED_TIMEOUT_SECS, "max_seconds": flow::MAX_DERIVED_TIMEOUT_SECS,
                         "min_completed_runs": flow::MIN_RUNS_FOR_DERIVED_TIMEOUT },
            "not_judged_above_quota_drop_share": signal::ABANDONMENT_MAX_DROP_SHARE,
        },
    })
}

/// Telemetry that was shed in a window, as far as the server knows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Shed {
    /// `domain` events dropped by server-side sampling.
    pub sampled: i64,
    /// `domain` events rejected by a quota.
    pub quota: i64,
    /// Events SDKs reported as dropped before delivery, in sessions of the window (any kind).
    pub sdk: i64,
    /// The project's sample rate for `domain` events when it is below 1.
    pub sample_rate: Option<f64>,
}

/// Labels flow numbers `exact`, `estimate` or a bound, and says why. Pure.
pub(crate) fn flow_coverage(shed: &Shed) -> (Value, Vec<String>) {
    let labels = signal::flow_coverage(shed.sampled, shed.quota, shed.sdk, shed.sample_rate.is_some());
    let mut warnings = Vec::new();
    if labels.reasons.contains(&"sampled") {
        let rate = shed.sample_rate.map(|r| format!(" at rate {r}")).unwrap_or_default();
        warnings.push(format!(
            "`domain` events are sampled server-side{rate} ({} sampled out in the window). A session is kept or dropped as a whole, so the kept runs are an unbiased sample: run, session and subject counts are lower bounds and every rate is an estimate.",
            shed.sampled
        ));
    }
    if labels.reasons.contains(&"quota_exceeded") {
        warnings.push(format!(
            "{} `domain` event(s) were rejected by a quota in the window (all flows of the project together). A run whose result event was dropped looks abandoned: the completion rate is a lower bound, the abandonment rate an upper bound, the failure rate an estimate.",
            shed.quota
        ));
    }
    if labels.reasons.contains(&"sdk_dropped") {
        warnings.push(format!(
            "SDKs reported {} dropped event(s) in sessions of the window (any kind). If operation events were among them, the same holds: completion is a lower bound and abandonment an upper bound.",
            shed.sdk
        ));
    }
    let coverage = json!({
        "counts": labels.counts,
        "completion_rate": labels.completion_rate,
        "failure_rate": labels.failure_rate,
        "abandonment_rate": labels.abandonment_rate,
        "reasons": labels.reasons,
        "server_dropped_in_window": { "domain_sampled": shed.sampled, "domain_quota_exceeded": shed.quota },
        "sdk_reported_drops_in_window": shed.sdk,
        "domain_sample_rate": shed.sample_rate,
        "rates": "share of settled runs (completed + failed + cancelled + abandoned); open runs are in no rate",
        "time_basis": "server receive time of a run's first event, in hour buckets",
        "sessions_and_subjects": "counted in the hour they first reached an outcome in a release: sums over a release are distinct, sums over a slice of its hours are \"new in that slice\"",
    });
    (coverage, warnings)
}

fn rate_comparison(sig: Signal, before: &FlowStats, after: &FlowStats, non_completion: bool) -> Value {
    let enough = |s: &FlowStats| s.sessions[1] >= signal::MIN_RATE_UNITS;
    let basis = if enough(before) && enough(after) { RateBasis::Sessions } else { RateBasis::Runs };
    let of = |s: &FlowStats| {
        if !non_completion {
            return s.proportion(sig, basis);
        }
        // Units that settled without completing: the mirror image of the completion rate.
        let (units, completed) = match basis {
            RateBasis::Sessions => (s.sessions[1], s.sessions[2]),
            RateBasis::Runs => (s.settled(), s.completed),
        };
        signal::Proportion { affected: (units - completed).clamp(0, units.max(0)), units: units.max(0) }
    };
    let (b, a) = (of(before), of(after));
    let d = signal::decide_rate(a, b);
    json!({
        "unit": basis.as_str(),
        "before": { "affected": b.affected, "units": b.units, "rate": b.rate() },
        "after": { "affected": a.affected, "units": a.units, "rate": a.rate() },
        "finding": d.finding.as_str(), "delta": d.delta, "ratio": d.ratio, "p_value": d.p_value,
    })
}

/// "Before" against "after" for one flow: failure, abandonment and non-completion rates and the
/// duration of completed runs, each with the test and floors a verdict uses. `finding` is
/// `worse`, `elevated`, `not_worse` or `insufficient_data`.
pub(crate) fn compare(before: &FlowStats, after: &FlowStats) -> Value {
    let d = signal::decide_duration(&after.duration, &before.duration, Signal::FlowDuration.absolute_floor());
    let rate = |s: &FlowStats, n: i64| (s.settled() > 0).then(|| n as f64 / s.settled() as f64);
    json!({
        "failure": rate_comparison(Signal::FlowFailure, before, after, false),
        "abandonment": rate_comparison(Signal::FlowAbandonment, before, after, false),
        "completion": merge(
            rate_comparison(Signal::FlowFailure, before, after, true),
            json!({ "completion_rate_before": rate(before, before.completed), "completion_rate_after": rate(after, after.completed),
                    "note": "tested as the share of settled units that did NOT complete" }),
        ),
        "duration": {
            "unit": "ms", "before": d.baseline, "after": d.target, "finding": d.finding.as_str(), "reason": d.reason,
            "p50_ratio": d.p50_ratio, "p95_ratio": d.p95_ratio, "shift": d.shift, "tail_p_value": d.tail_p_value,
        },
    })
}

pub(crate) fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(b), Value::Object(e)) = (base.as_object_mut(), extra) {
        b.extend(e);
    }
    base
}

/// The findings of a [`compare`] result that say "worse", by name.
pub(crate) fn worse_in(comparison: &Value) -> Vec<&'static str> {
    ["failure", "abandonment", "completion", "duration"].into_iter().filter(|k| comparison[*k]["finding"] == Finding::Worse.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(settled_sessions: i64, failed: i64, abandoned: i64) -> FlowStats {
        let completed = settled_sessions - failed - abandoned;
        let mut s = FlowStats {
            started: settled_sessions,
            completed,
            failed,
            abandoned,
            sessions: [settled_sessions, settled_sessions, completed, failed, 0, abandoned],
            ..Default::default()
        };
        for i in 0..completed {
            s.duration.record(300.0 + (i % 7) as f64 * 20.0);
        }
        s
    }

    #[test]
    fn labels_follow_what_was_shed() {
        let (c, w) = flow_coverage(&Shed::default());
        assert_eq!((c["counts"].as_str(), c["completion_rate"].as_str(), c["abandonment_rate"].as_str()), (Some("exact"), Some("exact"), Some("exact")));
        assert!(w.is_empty());

        // Sampling configured but nothing dropped yet in this window: still an estimate.
        let (c, w) = flow_coverage(&Shed { sample_rate: Some(0.25), ..Default::default() });
        assert_eq!((c["counts"].as_str(), c["failure_rate"].as_str(), c["reasons"].clone()), (Some("lower_bound"), Some("estimate"), json!(["sampled"])));
        assert!(w[0].contains("at rate 0.25") && w[0].contains("unbiased sample"));

        let (c, w) = flow_coverage(&Shed { quota: 12, ..Default::default() });
        assert_eq!(
            (c["completion_rate"].as_str(), c["abandonment_rate"].as_str(), c["failure_rate"].as_str()),
            (Some("lower_bound"), Some("upper_bound"), Some("estimate"))
        );
        assert!(w[0].starts_with("12 `domain` event(s) were rejected by a quota"));
        assert_eq!(c["server_dropped_in_window"]["domain_quota_exceeded"], 12);

        let (c, w) = flow_coverage(&Shed { sdk: 3, ..Default::default() });
        assert_eq!(c["reasons"], json!(["sdk_dropped"]));
        assert!(w[0].contains("SDKs reported 3 dropped event(s)"));
    }

    #[test]
    fn before_and_after_are_compared_with_the_verdict_rules() {
        // 3 % → 40 % failing on 100 sessions each.
        let c = compare(&stats(100, 3, 0), &stats(100, 40, 0));
        assert_eq!((c["failure"]["finding"].as_str(), c["failure"]["unit"].as_str()), (Some("worse"), Some("sessions")));
        assert_eq!(c["abandonment"]["finding"], "not_worse");
        // Completion fell from 97 % to 60 %: the same fact from the other side.
        assert_eq!(c["completion"]["finding"], "worse");
        assert_eq!((c["completion"]["completion_rate_before"].as_f64(), c["completion"]["completion_rate_after"].as_f64()), (Some(0.97), Some(0.6)));
        assert_eq!(worse_in(&c), ["failure", "completion"]);

        // Too little on one side is an answer of its own, never "not worse".
        let c = compare(&stats(100, 3, 0), &stats(12, 6, 0));
        assert_eq!(c["failure"]["finding"], "insufficient_data");
        assert_eq!(c["duration"]["finding"], "insufficient_data");
        assert!(worse_in(&c).is_empty());

        // A backend flow: no sessions, judged per run.
        let runs = |settled: i64, failed: i64| FlowStats { started: settled, completed: settled - failed, failed, ..Default::default() };
        let c = compare(&runs(400, 8), &runs(400, 120));
        assert_eq!((c["failure"]["finding"].as_str(), c["failure"]["unit"].as_str()), (Some("worse"), Some("runs")));
    }

    #[test]
    fn thresholds_name_every_duration_signal() {
        let t = thresholds();
        assert_eq!(t["rate"]["alpha"], 0.001);
        for s in Signal::ALL.iter().filter(|s| !s.is_rate()) {
            assert!(t["duration"]["absolute_floor"][s.as_str()]["value"].as_f64().unwrap() > 0.0, "{s:?}");
        }
        assert_eq!(t["duration"]["absolute_floor"]["web_cls"]["unit"], "score_x1000");
    }
}

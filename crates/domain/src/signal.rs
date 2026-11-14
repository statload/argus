//! Regression verdicts beyond error counts (docs/adr/0013): flow failure and abandonment
//! rates, and durations (flows, backend routes, web and mobile vitals). Pure rules: counts and
//! histograms in, finding out. The engine around them is ADR 0007's: the same release order,
//! the same `evaluate_release` job, the same once-only alert guard.
//!
//! Two kinds of claim, one test each:
//! * a **rate** (failed or abandoned units out of settled units) is compared with Fisher's
//!   exact test — the hypergeometric tail. It is ADR 0007's binomial split without the "rare
//!   event" assumption: an abandonment rate of 40 % is not rare, and the split test loses its
//!   power there. For rare events the two agree.
//! * a **duration** is compared on its histogram: Mann–Whitney for a shift of the whole
//!   distribution, and the share of samples slower than the baseline's p95 for a tail that
//!   grew while the median stayed. Each needs an effect size on top, so a 3 ms shift over a
//!   million samples is significant and still not a verdict.

use serde::Serialize;

use crate::flow::Histogram;
use crate::regression::{Basis, Volume, ln_gamma};

/// Settled units (sessions, or runs without sessions) a rate needs on both sides.
pub const MIN_RATE_UNITS: i64 = 30;
/// Fewer affected units than this never make a rate verdict.
pub const MIN_RATE_AFFECTED: i64 = 5;
/// Significance level of a rate verdict. Ten times stricter than ADR 0007's escalation level:
/// a project has many flows and routes, each is a comparison of its own, and every verdict
/// here opens an issue. A flow that really broke passes this easily (3 % → 30 % of 60 sessions
/// is p ≈ 1e-5; `rate_test_finds_real_regressions`).
pub const RATE_ALPHA: f64 = 0.001;
/// "Materially worse": the rate rose by at least [`RATE_MIN_DELTA`] AND either at least
/// doubled or rose by [`RATE_LARGE_DELTA`]. The second branch is for rates that are high to
/// begin with: 40 % → 55 % abandoned is material and can never double.
pub const RATE_RATIO: f64 = 2.0;
pub const RATE_MIN_DELTA: f64 = 0.01;
pub const RATE_LARGE_DELTA: f64 = 0.10;
/// An open rate signal recovers below these (hysteresis: opening needs more than staying).
pub const RATE_RECOVERY_RATIO: f64 = 1.5;
pub const RATE_RECOVERY_DELTA: f64 = 0.05;

/// Samples a duration needs on both sides: 10 of 200 are above a p95.
pub const MIN_DURATION_SAMPLES: u64 = 200;
/// Level of EACH of the two duration tests; together at most 0.1 % before the effect floors.
pub const DURATION_ALPHA: f64 = 0.0005;
/// Effect floor: the percentile (p50 for a shift, p95 for a tail) grew by at least this
/// factor and by the signal's absolute floor.
pub const DURATION_RATIO: f64 = 1.25;
pub const DURATION_RECOVERY_RATIO: f64 = 1.1;
pub const TAIL_QUANTILE: f64 = 0.95;

/// The newest slice of a release that is judged when it holds enough data.
pub const RECENT_WINDOW_HOURS: i64 = 24;
/// Earlier releases offered as a baseline. Fewer than ADR 0007's ten on purpose: an evaluation
/// reads the hour buckets of every candidate, and a baseline four releases back is old enough.
pub const BASELINE_LOOKBACK: usize = 4;
/// Below this share of the scope's traffic a release is still being rolled out.
pub const STAGED_BELOW_SHARE: f64 = 0.5;
pub const FULL_FROM_SHARE: f64 = 0.95;
/// Abandonment is not judged when quota-dropped `domain` events could be this share of the
/// flow's settled runs: a dropped result event looks exactly like an abandoned run.
pub const ABANDONMENT_MAX_DROP_SHARE: f64 = 0.01;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    FlowFailure,
    FlowAbandonment,
    /// One error code of a flow's failures (key `<flow>#<code>`): a new or multiplied code,
    /// judged even when the flow's total failure rate stays low (docs/adr/0030).
    FlowErrorCode,
    FlowDuration,
    SpanDuration,
    WebLcp,
    WebInp,
    WebCls,
    MobileColdStart,
    MobileTransition,
    /// Share of an outcome expectation's settled instances that were unmet or wrong (key: the
    /// expectation's name; docs/adr/0039). Judged per release scope of the expecting side.
    OutcomeUnmet,
}

impl Signal {
    pub const ALL: [Signal; 11] = [
        Signal::FlowFailure,
        Signal::FlowAbandonment,
        Signal::FlowErrorCode,
        Signal::FlowDuration,
        Signal::SpanDuration,
        Signal::WebLcp,
        Signal::WebInp,
        Signal::WebCls,
        Signal::MobileColdStart,
        Signal::MobileTransition,
        Signal::OutcomeUnmet,
    ];
    /// Duration signals with a histogram rollup of their own (flow durations ride with the flow).
    pub const PERF: [Signal; 6] = [Signal::SpanDuration, Signal::WebLcp, Signal::WebInp, Signal::WebCls, Signal::MobileColdStart, Signal::MobileTransition];

    pub fn as_str(self) -> &'static str {
        match self {
            Signal::FlowFailure => "flow_failure",
            Signal::FlowAbandonment => "flow_abandonment",
            Signal::FlowErrorCode => "flow_error_code",
            Signal::FlowDuration => "flow_duration",
            Signal::SpanDuration => "span_duration",
            Signal::WebLcp => "web_lcp",
            Signal::WebInp => "web_inp",
            Signal::WebCls => "web_cls",
            Signal::MobileColdStart => "mobile_cold_start",
            Signal::MobileTransition => "mobile_transition",
            Signal::OutcomeUnmet => "outcome_unmet",
        }
    }

    pub fn parse(s: &str) -> Option<Signal> {
        Signal::ALL.into_iter().find(|x| x.as_str() == s)
    }

    pub fn is_rate(self) -> bool {
        matches!(self, Signal::FlowFailure | Signal::FlowAbandonment | Signal::FlowErrorCode | Signal::OutcomeUnmet)
    }

    pub fn is_flow(self) -> bool {
        matches!(self, Signal::FlowFailure | Signal::FlowAbandonment | Signal::FlowErrorCode | Signal::FlowDuration)
    }

    /// The flow a key of this signal belongs to: the key itself, or the part before the last
    /// `#` of an error-code key.
    pub fn flow_of(self, key: &str) -> Option<&str> {
        match self {
            Signal::FlowErrorCode => key.rsplit_once('#').map(|(flow, _)| flow),
            s if s.is_flow() => Some(key),
            _ => None,
        }
    }

    /// What `key` names: a flow, a route, or the app as a whole.
    pub fn key_kind(self) -> &'static str {
        match self {
            Signal::FlowFailure | Signal::FlowAbandonment | Signal::FlowDuration => "flow",
            Signal::FlowErrorCode => "flow_error_code",
            Signal::OutcomeUnmet => "outcome",
            Signal::MobileColdStart => "app",
            _ => "route",
        }
    }

    /// Unit of the stored values. CLS is unitless and stored ×1000 so it fits the histogram.
    pub fn unit(self) -> &'static str {
        if self == Signal::WebCls { "score_x1000" } else { "ms" }
    }

    /// Smallest absolute growth of a percentile that can be a verdict, in [`Self::unit`].
    /// Half the distance between "good" and "needs improvement" for the vitals with a
    /// published bar would be far larger; these are deliberately small and only exclude
    /// shifts no user or SLO notices.
    pub fn absolute_floor(self) -> f64 {
        match self {
            Signal::FlowDuration => 100.0,
            Signal::WebLcp | Signal::MobileColdStart => 200.0,
            // 0.05 CLS, stored ×1000.
            Signal::SpanDuration | Signal::WebInp | Signal::WebCls | Signal::MobileTransition => 50.0,
            Signal::FlowFailure | Signal::FlowAbandonment | Signal::FlowErrorCode | Signal::OutcomeUnmet => 0.0,
        }
    }

    /// Level of the issue a regression opens. A flow that fails or is abandoned is a broken
    /// business flow; a slower percentile is a warning.
    pub fn issue_level(self) -> &'static str {
        if self.is_rate() { "error" } else { "warning" }
    }

    pub fn error_type(self) -> &'static str {
        match self {
            Signal::FlowFailure => "FlowFailureRate",
            Signal::FlowAbandonment => "FlowAbandonmentRate",
            Signal::FlowErrorCode => "FlowErrorCode",
            Signal::FlowDuration => "FlowDurationRegression",
            Signal::SpanDuration => "RouteDurationRegression",
            Signal::WebLcp | Signal::WebInp | Signal::WebCls => "WebVitalRegression",
            Signal::MobileColdStart | Signal::MobileTransition => "MobileVitalRegression",
            Signal::OutcomeUnmet => "OutcomeUnmetRate",
        }
    }

    /// Human name of the measured thing, for titles.
    pub fn metric(self) -> &'static str {
        match self {
            Signal::FlowFailure => "failure rate",
            Signal::FlowAbandonment => "abandonment rate",
            Signal::FlowErrorCode => "share of runs failing with this code",
            Signal::FlowDuration => "duration",
            Signal::SpanDuration => "request duration",
            Signal::WebLcp => "LCP",
            Signal::WebInp => "INP",
            Signal::WebCls => "CLS",
            Signal::MobileColdStart => "cold start",
            Signal::MobileTransition => "screen transition",
            Signal::OutcomeUnmet => "unmet rate",
        }
    }
}

/// What a comparison found. The caller turns it into a state: a signal opens on `Worse`, stays
/// open through `Elevated` and `InsufficientData`, and recovers on `NotWorse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Finding {
    /// Materially and significantly worse than the baseline.
    Worse,
    /// Not a verdict, but not back at the baseline either.
    Elevated,
    NotWorse,
    /// One side has too little data to say anything.
    InsufficientData,
}

impl Finding {
    pub fn as_str(self) -> &'static str {
        match self {
            Finding::Worse => "worse",
            Finding::Elevated => "elevated",
            Finding::NotWorse => "not_worse",
            Finding::InsufficientData => "insufficient_data",
        }
    }
}

/// Whether a signal is regressed after a comparison, given whether it was before.
pub fn next_regressed(was_regressed: bool, finding: Finding) -> bool {
    match finding {
        Finding::Worse => true,
        Finding::NotWorse => false,
        Finding::Elevated | Finding::InsufficientData => was_regressed,
    }
}

// ---------------------------------------------------------------------------------------------
// Rates
// ---------------------------------------------------------------------------------------------

/// `affected` of `units` settled units (sessions, or runs for scopes without sessions).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Proportion {
    pub affected: i64,
    pub units: i64,
}

impl Proportion {
    pub fn rate(self) -> Option<f64> {
        (self.units > 0).then(|| self.affected as f64 / self.units as f64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct RateDecision {
    pub finding: Finding,
    pub target_rate: Option<f64>,
    pub baseline_rate: Option<f64>,
    /// target − baseline, in rate points.
    pub delta: Option<f64>,
    /// target ÷ baseline. `None` when the baseline rate is zero.
    pub ratio: Option<f64>,
    /// Chance of at least this many affected units in the target if both sides had one rate.
    pub p_value: Option<f64>,
}

fn material_rate(delta: f64, ratio: Option<f64>, min_ratio: f64, large_delta: f64) -> bool {
    delta >= RATE_MIN_DELTA && (ratio.is_none_or(|r| r >= min_ratio) || delta >= large_delta)
}

pub fn decide_rate(target: Proportion, baseline: Proportion) -> RateDecision {
    let (target_rate, baseline_rate) = (target.rate(), baseline.rate());
    let mut d = RateDecision { finding: Finding::InsufficientData, target_rate, baseline_rate, delta: None, ratio: None, p_value: None };
    let (Some(rt), Some(rb)) = (target_rate, baseline_rate) else { return d };
    if target.units < MIN_RATE_UNITS || baseline.units < MIN_RATE_UNITS {
        return d;
    }
    let delta = rt - rb;
    let ratio = (rb > 0.0).then(|| rt / rb);
    let p = fisher_upper_p(target.affected, target.units, baseline.affected, baseline.units);
    d.delta = Some(delta);
    d.ratio = ratio;
    d.p_value = Some(p);
    d.finding = if target.affected >= MIN_RATE_AFFECTED && material_rate(delta, ratio, RATE_RATIO, RATE_LARGE_DELTA) && p < RATE_ALPHA {
        Finding::Worse
    } else if material_rate(delta, ratio, RATE_RECOVERY_RATIO, RATE_RECOVERY_DELTA) {
        Finding::Elevated
    } else {
        Finding::NotWorse
    };
    d
}

/// One error code of a flow (docs/adr/0030): the share of settled runs that failed with it.
/// A critical code can appear while the flow's total failure rate stays inside the floors of
/// [`decide_rate`] (1 point and a doubling): 8 debit failures in 2 000 offers is 0.4 %. So
/// there is no absolute floor here; what keeps it honest is the same level ([`RATE_ALPHA`]),
/// at least [`MIN_RATE_AFFECTED`] affected runs, a rate at least [`RATE_RATIO`] × the
/// baseline's (any rate when the baseline never had the code), and the confirmation of
/// repeated looks.
pub fn decide_code(target: Proportion, baseline: Proportion) -> RateDecision {
    let (target_rate, baseline_rate) = (target.rate(), baseline.rate());
    let mut d = RateDecision { finding: Finding::InsufficientData, target_rate, baseline_rate, delta: None, ratio: None, p_value: None };
    let (Some(rt), Some(rb)) = (target_rate, baseline_rate) else { return d };
    if target.units < MIN_RATE_UNITS || baseline.units < MIN_RATE_UNITS {
        return d;
    }
    let ratio = (rb > 0.0).then(|| rt / rb);
    let p = fisher_upper_p(target.affected, target.units, baseline.affected, baseline.units);
    (d.delta, d.ratio, d.p_value) = (Some(rt - rb), ratio, Some(p));
    let rose = |at_least: f64| rt > rb && ratio.is_none_or(|r| r >= at_least);
    d.finding = if target.affected >= MIN_RATE_AFFECTED && rose(RATE_RATIO) && p < RATE_ALPHA {
        Finding::Worse
    } else if target.affected > 0 && rose(RATE_RECOVERY_RATIO) {
        Finding::Elevated
    } else {
        Finding::NotWorse
    };
    d
}

/// The confirmation of [`decide_code`]: the runs after the candidate look show the code at
/// least 1.5 × as often as the baseline, with [`MIN_CONFIRM_AFFECTED`] runs, Fisher below
/// [`CONFIRM_ALPHA`].
pub fn confirms_code(target: Proportion, baseline: Proportion) -> bool {
    let (Some(rt), Some(rb)) = (target.rate(), baseline.rate()) else { return false };
    target.units >= MIN_RATE_UNITS
        && baseline.units >= MIN_RATE_UNITS
        && target.affected >= MIN_CONFIRM_AFFECTED
        && rt > rb
        && (rb == 0.0 || rt / rb >= RATE_RECOVERY_RATIO)
        && fisher_upper_p(target.affected, target.units, baseline.affected, baseline.units) < CONFIRM_ALPHA
}

/// Evidence strong enough to open a signal on one look (docs/adr/0030). Below it, a `worse`
/// look only makes the key a candidate that later data must confirm ([`confirms_rate`]).
pub const RATE_IMMEDIATE_ALPHA: f64 = 1e-6;
/// Level of the confirmation on the data that arrived after the candidate look: an independent
/// sample, so a false candidate passes it with at most this chance.
pub const CONFIRM_ALPHA: f64 = 0.05;
/// Affected units the confirmation needs on the target side.
pub const MIN_CONFIRM_AFFECTED: i64 = 3;
/// Affected units the confirmation sample is sized to expect at the candidate's own rate: a
/// sample of 30 sessions cannot confirm a 2 % rate (0.6 expected), so it would reject real
/// regressions of rare outcomes. The size depends only on the candidate look, never on the
/// data being confirmed, so the level of the confirmation is unchanged.
pub const CONFIRM_EXPECTED_AFFECTED: f64 = 5.0;
/// Upper bound of a confirmation sample (a rate so low the wait would be unbounded).
pub const MAX_CONFIRM_UNITS: i64 = 20_000;

/// Units the data after a candidate look must reach on the target side before the
/// confirmation is decided: `max(minimum, ⌈5 ÷ candidate rate⌉)`, at most [`MAX_CONFIRM_UNITS`].
pub fn confirmation_units(minimum: i64, candidate_rate: Option<f64>) -> i64 {
    let need = candidate_rate.filter(|r| *r > 0.0).map_or(minimum as f64, |r| (CONFIRM_EXPECTED_AFFECTED / r).ceil());
    (need.min(MAX_CONFIRM_UNITS as f64) as i64).max(minimum)
}

/// Whether the hours after a candidate look show the rise again (docs/adr/0030): both sides
/// have [`MIN_RATE_UNITS`], at least [`MIN_CONFIRM_AFFECTED`] are affected, the rate is still
/// above the recovery bar, and Fisher's test on these hours alone is below [`CONFIRM_ALPHA`].
pub fn confirms_rate(target: Proportion, baseline: Proportion) -> bool {
    let (Some(rt), Some(rb)) = (target.rate(), baseline.rate()) else { return false };
    if target.units < MIN_RATE_UNITS || baseline.units < MIN_RATE_UNITS || target.affected < MIN_CONFIRM_AFFECTED {
        return false;
    }
    let ratio = (rb > 0.0).then(|| rt / rb);
    material_rate(rt - rb, ratio, RATE_RECOVERY_RATIO, RATE_RECOVERY_DELTA)
        && fisher_upper_p(target.affected, target.units, baseline.affected, baseline.units) < CONFIRM_ALPHA
}

fn ln_choose(n: i64, k: i64) -> f64 {
    ln_gamma(n as f64 + 1.0) - ln_gamma(k as f64 + 1.0) - ln_gamma((n - k) as f64 + 1.0)
}

/// Fisher's exact test, one-sided: with `k_t + k_b` affected units among `n_t + n_b`, the
/// chance that `k_t` or more of them fall among the target's `n_t` when being affected has
/// nothing to do with the side. 1.0 when there is nothing to compare.
pub fn fisher_upper_p(k_t: i64, n_t: i64, k_b: i64, n_b: i64) -> f64 {
    if k_t <= 0 || n_t <= 0 || n_b <= 0 || k_b < 0 || k_t > n_t || k_b > n_b {
        return 1.0;
    }
    let (n, k) = (n_t + n_b, k_t + k_b);
    let lowest = (n_t - (n - k)).max(0);
    let highest = k.min(n_t);
    if k_t <= lowest {
        return 1.0;
    }
    let ln_pmf = |x: i64| ln_choose(k, x) + ln_choose(n - k, n_t - x) - ln_choose(n, n_t);
    let mean = n_t as f64 * k as f64 / n as f64;
    if k_t as f64 >= mean {
        // At or above the mode: terms shrink upwards.
        let (mut term, mut sum, mut x) = (ln_pmf(k_t).exp(), 0.0, k_t);
        loop {
            sum += term;
            if x >= highest || term < sum * 1e-15 {
                break;
            }
            term *= ((k - x) as f64 * (n_t - x) as f64) / ((x + 1) as f64 * (n - k - n_t + x + 1) as f64);
            x += 1;
        }
        sum.min(1.0)
    } else {
        // Below the mean the upper tail is most of the mass: 1 − P(X ≤ k_t − 1), summed downwards.
        let (mut term, mut sum, mut x) = (ln_pmf(k_t - 1).exp(), 0.0, k_t - 1);
        loop {
            sum += term;
            if x <= lowest || term < sum * 1e-15 {
                break;
            }
            term *= (x as f64 * (n - k - n_t + x) as f64) / ((k - x + 1) as f64 * (n_t - x + 1) as f64);
            x -= 1;
        }
        (1.0 - sum).clamp(0.0, 1.0)
    }
}

// ---------------------------------------------------------------------------------------------
// Durations
// ---------------------------------------------------------------------------------------------

/// Complementary error function (Chebyshev fit, relative error below 1.2e-7 everywhere).
fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let poly = -z * z - 1.265_512_23
        + t * (1.000_023_68
            + t * (0.374_091_96
                + t * (0.096_784_18
                    + t * (-0.186_288_06 + t * (0.278_868_07 + t * (-1.135_203_98 + t * (1.488_515_87 + t * (-0.822_152_23 + t * 0.170_872_77))))))));
    let ans = t * poly.exp();
    if x >= 0.0 { ans } else { 2.0 - ans }
}

/// P(Z ≥ z) for a standard normal.
fn normal_upper(z: f64) -> f64 {
    0.5 * erfc(z / std::f64::consts::SQRT_2)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MannWhitney {
    /// One-sided: chance of a rank sum this large if both sides had one distribution.
    pub p_value: f64,
    /// P(a target sample is larger than a baseline sample), ties counted half. 0.5 = no shift.
    pub superiority: f64,
}

/// Mann–Whitney U on two histograms with the same bucket edges (normal approximation with the
/// tie correction; every bucket is a tie group). `None` when a side is empty.
pub fn mann_whitney_greater(target: &Histogram, baseline: &Histogram) -> Option<MannWhitney> {
    let (n_t, n_b) = (target.total() as f64, baseline.total() as f64);
    if n_t == 0.0 || n_b == 0.0 {
        return None;
    }
    let mut t = target.buckets().peekable();
    let mut b = baseline.buckets().peekable();
    let (mut u, mut below, mut ties) = (0.0f64, 0.0f64, 0.0f64);
    loop {
        let bucket = match (t.peek(), b.peek()) {
            (Some((x, _)), Some((y, _))) => (*x).min(*y),
            (Some((x, _)), None) => *x,
            (None, Some((y, _))) => *y,
            (None, None) => break,
        };
        let tc = t.next_if(|(x, _)| *x == bucket).map_or(0.0, |(_, c)| c as f64);
        let bc = b.next_if(|(y, _)| *y == bucket).map_or(0.0, |(_, c)| c as f64);
        u += tc * (below + bc / 2.0);
        below += bc;
        let tie = tc + bc;
        ties += tie * tie * tie - tie;
    }
    let n = n_t + n_b;
    let variance = n_t * n_b / 12.0 * ((n + 1.0) - ties / (n * (n - 1.0)));
    let superiority = u / (n_t * n_b);
    if variance <= 0.0 {
        // Every sample in one bucket: no order to test.
        return Some(MannWhitney { p_value: 1.0, superiority });
    }
    let z = (u - n_t * n_b / 2.0 - 0.5) / variance.sqrt();
    Some(MannWhitney { p_value: normal_upper(z).clamp(0.0, 1.0), superiority })
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Percentiles {
    pub samples: u64,
    pub p50: Option<f64>,
    pub p75: Option<f64>,
    pub p95: Option<f64>,
}

pub fn percentiles(h: &Histogram) -> Percentiles {
    Percentiles { samples: h.total(), p50: h.quantile(0.5), p75: h.quantile(0.75), p95: h.quantile(TAIL_QUANTILE) }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DurationDecision {
    pub finding: Finding,
    pub target: Percentiles,
    pub baseline: Percentiles,
    /// Which rule made it `worse`: the whole distribution moved, or its tail grew.
    pub reason: Option<&'static str>,
    pub shift: Option<MannWhitney>,
    /// Fisher's test on the samples slower than the baseline's p95.
    pub tail_p_value: Option<f64>,
    pub target_above_baseline_p95: Option<f64>,
    pub p50_ratio: Option<f64>,
    pub p95_ratio: Option<f64>,
}

fn grew(target: Option<f64>, baseline: Option<f64>, ratio: f64, floor: f64) -> bool {
    matches!((target, baseline), (Some(t), Some(b)) if t >= b * ratio && t - b >= floor)
}

fn ratio_of(target: Option<f64>, baseline: Option<f64>) -> Option<f64> {
    match (target, baseline) {
        (Some(t), Some(b)) if b > 0.0 => Some(t / b),
        _ => None,
    }
}

/// Compares two duration histograms. `absolute_floor` is in the histogram's unit
/// ([`Signal::absolute_floor`]).
pub fn decide_duration(target: &Histogram, baseline: &Histogram, absolute_floor: f64) -> DurationDecision {
    let (pt, pb) = (percentiles(target), percentiles(baseline));
    let mut d = DurationDecision {
        finding: Finding::InsufficientData,
        target: pt,
        baseline: pb,
        reason: None,
        shift: None,
        tail_p_value: None,
        target_above_baseline_p95: None,
        p50_ratio: ratio_of(pt.p50, pb.p50),
        p95_ratio: ratio_of(pt.p95, pb.p95),
    };
    if target.total() < MIN_DURATION_SAMPLES || baseline.total() < MIN_DURATION_SAMPLES {
        return d;
    }
    let shift = mann_whitney_greater(target, baseline);
    let edge = baseline.quantile_bucket(TAIL_QUANTILE).unwrap_or(0);
    let (slow_t, slow_b) = (target.count_above(edge) as i64, baseline.count_above(edge) as i64);
    let tail_p = fisher_upper_p(slow_t, target.total() as i64, slow_b, baseline.total() as i64);
    d.shift = shift;
    d.tail_p_value = Some(tail_p);
    d.target_above_baseline_p95 = Some(slow_t as f64 / target.total() as f64);

    let shifted = shift.is_some_and(|m| m.p_value < DURATION_ALPHA) && grew(pt.p50, pb.p50, DURATION_RATIO, absolute_floor);
    let tail = tail_p < DURATION_ALPHA && grew(pt.p95, pb.p95, DURATION_RATIO, absolute_floor);
    let elevated = grew(pt.p50, pb.p50, DURATION_RECOVERY_RATIO, absolute_floor / 2.0) || grew(pt.p95, pb.p95, DURATION_RECOVERY_RATIO, absolute_floor / 2.0);
    (d.finding, d.reason) = match (shifted, tail) {
        (true, _) => (Finding::Worse, Some("distribution_shift")),
        (false, true) => (Finding::Worse, Some("slower_tail")),
        _ if elevated => (Finding::Elevated, None),
        _ => (Finding::NotWorse, None),
    };
    d
}

impl DurationDecision {
    /// The p-value of the test that made the finding (the smaller of the two otherwise).
    pub fn p_value(&self) -> Option<f64> {
        let shift = self.shift.map(|m| m.p_value);
        match self.reason {
            Some("distribution_shift") => shift,
            Some("slower_tail") => self.tail_p_value,
            _ => match (shift, self.tail_p_value) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }
    }
}

/// Evidence strong enough to open a duration signal on one look (docs/adr/0030).
pub const DURATION_IMMEDIATE_ALPHA: f64 = 1e-7;

/// Whether the samples counted after a candidate look show the slowdown again
/// (docs/adr/0030): both sides have [`MIN_DURATION_SAMPLES`], and either test is below
/// [`CONFIRM_ALPHA`] / 2 with its percentile above the recovery bar (1.1× and half the floor).
pub fn confirms_duration(target: &Histogram, baseline: &Histogram, absolute_floor: f64) -> bool {
    if target.total() < MIN_DURATION_SAMPLES || baseline.total() < MIN_DURATION_SAMPLES {
        return false;
    }
    let (pt, pb) = (percentiles(target), percentiles(baseline));
    let level = CONFIRM_ALPHA / 2.0;
    let shifted =
        mann_whitney_greater(target, baseline).is_some_and(|m| m.p_value < level) && grew(pt.p50, pb.p50, DURATION_RECOVERY_RATIO, absolute_floor / 2.0);
    let edge = baseline.quantile_bucket(TAIL_QUANTILE).unwrap_or(0);
    let tail = fisher_upper_p(target.count_above(edge) as i64, target.total() as i64, baseline.count_above(edge) as i64, baseline.total() as i64) < level
        && grew(pt.p95, pb.p95, DURATION_RECOVERY_RATIO, absolute_floor / 2.0);
    shifted || tail
}

// ---------------------------------------------------------------------------------------------
// Adoption, windows and baselines
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptionStage {
    /// No traffic in the window to measure a share against.
    Unknown,
    /// Under half of the scope's traffic: a rollout in progress (or a release on its way out).
    Staged,
    Majority,
    Full,
}

impl AdoptionStage {
    pub fn as_str(self) -> &'static str {
        match self {
            AdoptionStage::Unknown => "unknown",
            AdoptionStage::Staged => "staged",
            AdoptionStage::Majority => "majority",
            AdoptionStage::Full => "full",
        }
    }
}

/// Share of a scope's traffic that ran one release in a window.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Adoption {
    pub basis: Option<Basis>,
    /// New sessions (or stored telemetry events) of the release in the window.
    pub release: i64,
    /// The same for every release of the environment + platform.
    pub all_releases: i64,
    pub share: Option<f64>,
    pub stage: AdoptionStage,
}

/// Sessions when the scope reports any (one user is one unit), otherwise events.
pub fn adoption(release: Volume, all_releases: Volume) -> Adoption {
    let (basis, of, total) = if all_releases.sessions > 0 {
        (Some(Basis::Sessions), release.sessions, all_releases.sessions)
    } else if all_releases.events > 0 {
        (Some(Basis::Events), release.events, all_releases.events)
    } else {
        (None, 0, 0)
    };
    // Rollups written by different processes can disagree by an in-flight batch: a share is never above 1.
    let share = (total > 0).then(|| (of.max(0) as f64 / total as f64).min(1.0));
    let stage = match share {
        None => AdoptionStage::Unknown,
        Some(s) if s < STAGED_BELOW_SHARE => AdoptionStage::Staged,
        Some(s) if s < FULL_FROM_SHARE => AdoptionStage::Majority,
        Some(_) => AdoptionStage::Full,
    };
    Adoption { basis, release: of.max(0), all_releases: total, share, stage }
}

/// Why a release has no verdict for a signal yet: a rollout that has not reached enough users
/// is a different answer from a release that simply has little traffic.
pub fn no_verdict_status(stage: AdoptionStage) -> &'static str {
    if stage == AdoptionStage::Staged { "awaiting_adoption" } else { "insufficient_data" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetWindow {
    /// The last [`RECENT_WINDOW_HOURS`]: what the release does now.
    Recent,
    /// Everything the release reported in its observation window.
    Observation,
}

impl TargetWindow {
    pub fn as_str(self) -> &'static str {
        match self {
            TargetWindow::Recent => "recent",
            TargetWindow::Observation => "observation",
        }
    }
}

/// The newest slice when it can carry a verdict on its own, otherwise everything: a signal
/// then opens when the release breaks and closes when it stops, instead of being diluted by
/// (or stuck on) the days before.
pub fn pick_target_window(recent: i64, minimum: i64) -> TargetWindow {
    if recent >= minimum { TargetWindow::Recent } else { TargetWindow::Observation }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineKind {
    /// An earlier release's traffic in the same hours as the target window (staged rollout).
    Concurrent,
    /// An earlier release's traffic in the 14 days before the target release appeared.
    PreviousRelease,
    /// The same release, before the target window.
    SameReleaseEarlier,
}

impl BaselineKind {
    pub fn as_str(self) -> &'static str {
        match self {
            BaselineKind::Concurrent => "concurrent",
            BaselineKind::PreviousRelease => "previous_release",
            BaselineKind::SameReleaseEarlier => "same_release_earlier",
        }
    }
}

/// One earlier release as a baseline candidate for one signal key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaselineOption {
    /// The release is itself regressed for this key: comparing against it would call "as bad
    /// as the broken release" healthy.
    pub regressed: bool,
    /// Its units in the hours of the target window.
    pub concurrent: i64,
    /// Its units in the 14 days before the target release was first seen.
    pub historical: i64,
}

/// Picks what to compare against. `earlier` is newest first; the result names its index, or
/// `None` for the release's own past. Like with like first: an earlier release measured in the
/// same hours shares the time of day, the incident and the user mix of a staged rollout;
/// last week's numbers share none of them.
pub fn pick_baseline(earlier: &[BaselineOption], own_earlier: Option<i64>, minimum: i64) -> Option<(BaselineKind, Option<usize>)> {
    for (i, o) in earlier.iter().enumerate().filter(|(_, o)| !o.regressed) {
        if o.concurrent >= minimum {
            return Some((BaselineKind::Concurrent, Some(i)));
        }
        if o.historical >= minimum {
            return Some((BaselineKind::PreviousRelease, Some(i)));
        }
    }
    own_earlier.filter(|u| *u >= minimum).map(|_| (BaselineKind::SameReleaseEarlier, None))
}

/// The nearest earlier release that runs in the hours of the target window, whatever its own
/// state: the like-with-like yardstick of a staged rollout. When that release is itself
/// regressed the comparison still answers "is the new release worse than the old one under the
/// same conditions" — and nothing else; see [`combine`].
pub fn pick_concurrent(earlier: &[BaselineOption], minimum: i64) -> Option<usize> {
    earlier.iter().position(|o| o.concurrent >= minimum)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decisive {
    /// The comparison with a concurrently running, itself regressed, earlier release.
    DegradedConcurrent,
    /// The comparison with a baseline that is not regressed.
    Baseline,
}

/// Two comparisons of one key, read together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Combined {
    /// The finding the answer leads with.
    pub finding: Finding,
    /// What moves the state ([`next_regressed`]); `None` leaves it as it is.
    pub state: Option<Finding>,
    pub decisive: Decisive,
    /// Back at a baseline that is itself healthy: the only finding that ends an incident.
    pub healthy: bool,
}

/// Reads the comparison against a regressed release's concurrent traffic (`degraded`) together
/// with the one against a healthy baseline (`good`), either of which may be missing:
///
/// * worse than even the regressed previous release, in the same hours → worse, and it is the
///   release's doing;
/// * otherwise the healthy baseline decides: an outage that hits both releases alike makes
///   the new one "worse than last week" without being specific to it, and "no worse than the
///   broken release" is never "healthy";
/// * without a healthy baseline, "no worse than the broken release" is reported and changes
///   nothing.
pub fn combine(degraded: Option<Finding>, good: Option<Finding>) -> Option<Combined> {
    match (degraded, good) {
        (Some(Finding::Worse), _) => {
            Some(Combined { finding: Finding::Worse, state: Some(Finding::Worse), decisive: Decisive::DegradedConcurrent, healthy: false })
        }
        (_, Some(g)) => Some(Combined { finding: g, state: Some(g), decisive: Decisive::Baseline, healthy: g == Finding::NotWorse }),
        (Some(d), None) => Some(Combined { finding: d, state: None, decisive: Decisive::DegradedConcurrent, healthy: false }),
        (None, None) => None,
    }
}

/// Whether abandonment can be judged at all: `dropped` domain events were rejected by a quota
/// in the window, and in the worst case every one of them was a result of this flow.
pub fn abandonment_is_judgeable(quota_dropped_domain_events: i64, settled_runs: i64) -> bool {
    if quota_dropped_domain_events <= 0 {
        return true;
    }
    let total = quota_dropped_domain_events + settled_runs.max(0);
    (quota_dropped_domain_events as f64) / (total as f64) <= ABANDONMENT_MAX_DROP_SHARE
}

// ---------------------------------------------------------------------------------------------
// Coverage of flow numbers
// ---------------------------------------------------------------------------------------------

/// How a flow's numbers relate to the truth when telemetry was shed.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlowCoverage {
    /// `exact` | `lower_bound`
    pub counts: &'static str,
    /// `exact` | `estimate` | `lower_bound`
    pub completion_rate: &'static str,
    /// `exact` | `estimate`
    pub failure_rate: &'static str,
    /// `exact` | `estimate` | `upper_bound`
    pub abandonment_rate: &'static str,
    /// `sampled`, `quota_exceeded`, `sdk_dropped` — empty when everything is exact.
    pub reasons: Vec<&'static str>,
}

/// Labels flow numbers. Sampling keeps or drops a session whole (wire-v1 §12), so the kept
/// runs are an unbiased sample: counts are short, rates are estimates. A quota or an SDK
/// under pressure drops single events: a run whose result was dropped looks abandoned, so
/// completion can only be higher and abandonment only lower than shown.
pub fn flow_coverage(sampled_domain_events: i64, quota_dropped_domain_events: i64, sdk_dropped_events: i64, sampling_configured: bool) -> FlowCoverage {
    let sampled = sampled_domain_events > 0 || sampling_configured;
    let quota = quota_dropped_domain_events > 0;
    let sdk = sdk_dropped_events > 0;
    let mut reasons = Vec::new();
    if sampled {
        reasons.push("sampled");
    }
    if quota {
        reasons.push("quota_exceeded");
    }
    if sdk {
        reasons.push("sdk_dropped");
    }
    let lossy = quota || sdk;
    FlowCoverage {
        counts: if sampled || lossy { "lower_bound" } else { "exact" },
        completion_rate: if lossy {
            "lower_bound"
        } else if sampled {
            "estimate"
        } else {
            "exact"
        },
        failure_rate: if sampled || lossy { "estimate" } else { "exact" },
        abandonment_rate: if lossy {
            "upper_bound"
        } else if sampled {
            "estimate"
        } else {
            "exact"
        },
        reasons,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::regression::split_p_value;

    /// SplitMix64: a fixed-seed generator so the simulations below are the same on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn uniform(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
        fn normal(&mut self) -> f64 {
            let (u, v) = (self.uniform().max(1e-300), self.uniform());
            (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
        }
        fn binomial(&mut self, n: i64, p: f64) -> i64 {
            (0..n).filter(|_| self.uniform() < p).count() as i64
        }
        fn lognormal_histogram(&mut self, n: usize, median: f64, sigma: f64, add: f64) -> Histogram {
            let mut h = Histogram::new();
            for _ in 0..n {
                h.record(median * (sigma * self.normal()).exp() + add);
            }
            h
        }
    }

    /// Observed by the two fixed-seed simulations below; docs/adr/0013 quotes them.
    const RATE_FALSE_POSITIVES_IN_80K: u32 = 55;
    const DURATION_FALSE_POSITIVES_IN_10K: u32 = 3;

    fn close(a: f64, b: f64, tolerance: f64) -> bool {
        (a - b).abs() <= tolerance * b.abs().max(1e-300)
    }

    #[test]
    fn fisher_matches_hand_computed_tails() {
        // 2×2 table (3 of 4) vs (1 of 4): P(X ≥ 3) = (C(4,3)·C(4,1) + C(4,4)·C(4,0)) / C(8,4) = 17/70.
        assert!(close(fisher_upper_p(3, 4, 1, 4), 17.0 / 70.0, 1e-12));
        // All affected on one side: C(4,4)·C(4,0) / C(8,4).
        assert!(close(fisher_upper_p(4, 4, 0, 4), 1.0 / 70.0, 1e-12));
        // Below the mean the complement branch is used: P(X ≥ 1) = 1 − C(4,0)·C(4,4)/C(8,4).
        assert!(close(fisher_upper_p(1, 4, 3, 4), 1.0 - 1.0 / 70.0, 1e-12));
        // The lowest possible count is certain.
        assert_eq!(fisher_upper_p(3, 4, 4, 4), 1.0);
        // Nothing to compare.
        assert_eq!(fisher_upper_p(0, 100, 5, 100), 1.0);
        assert_eq!(fisher_upper_p(5, 0, 5, 100), 1.0);
        assert_eq!(fisher_upper_p(5, 100, 0, 0), 1.0);
        assert_eq!(fisher_upper_p(101, 100, 0, 100), 1.0);
        // The tail is a probability and falls as the split gets more lopsided.
        let mut last = 1.0;
        for k in 50..=100 {
            let p = fisher_upper_p(k, 1_000, 100 - k, 1_000);
            assert!((0.0..=last).contains(&p), "k = {k}: {p} after {last}");
            last = p;
        }
        // Large counts stay finite and cheap.
        let p = fisher_upper_p(60_000, 100_000, 40_000, 100_000);
        assert!((0.0..1e-300).contains(&p));
        // Symmetric table: P(X ≥ mean) = ½ + ½·P(X = mean), and P(X = mean) ≈ 1 / (σ√2π) with σ² = 12 500.
        assert!(close(fisher_upper_p(50_000, 100_000, 50_000, 100_000), 0.5 + 0.5 / (12_500f64 * 2.0 * std::f64::consts::PI).sqrt(), 1e-4));
        // For rare events it agrees with ADR 0007's binomial split.
        let (fisher, split) = (fisher_upper_p(12, 10_000, 20, 50_000), split_p_value(12, 20, 10_000, 50_000));
        assert!(close(fisher, split, 0.02), "{fisher} vs {split}");
        // For a rate that is not rare the split loses its power — which is why rates use this test:
        // 40 % → 55 % on 200 units a side is p = 0.0018 here and p = 0.018 there.
        let (fisher, split) = (fisher_upper_p(110, 200, 80, 200), split_p_value(110, 80, 200, 200));
        assert!(fisher < 0.003 && split > 0.012, "{fisher} vs {split}");
    }

    fn rate(affected_t: i64, units_t: i64, affected_b: i64, units_b: i64) -> Finding {
        decide_rate(Proportion { affected: affected_t, units: units_t }, Proportion { affected: affected_b, units: units_b }).finding
    }

    #[test]
    fn a_rate_verdict_needs_volume_a_material_rise_and_significance() {
        // 3 % → 40 % of 100 settled sessions each.
        assert_eq!(rate(40, 100, 3, 100), Finding::Worse);
        // The same rates on too little data, on either side.
        assert_eq!(rate(11, 29, 3, 100), Finding::InsufficientData);
        assert_eq!(rate(40, 100, 1, 29), Finding::InsufficientData);
        assert_eq!(rate(0, 0, 0, 100), Finding::InsufficientData);
        // Unchanged, and improved.
        assert_eq!(rate(30, 1_000, 300, 10_000), Finding::NotWorse);
        assert_eq!(rate(5, 1_000, 500, 10_000), Finding::NotWorse);
        // Tripled but tiny: 0.1 % → 0.3 % is under one point.
        assert_eq!(rate(300, 100_000, 100, 100_000), Finding::NotWorse);
        // Doubled and above one point, but four affected units.
        assert_eq!(rate(4, 40, 10, 1_000), Finding::Elevated);
        // A high rate cannot double: 40 % → 55 % passes on the absolute rise.
        assert_eq!(rate(550, 1_000, 400, 1_000), Finding::Worse);
        // 40 % → 46 %: significant on this volume, not material; above the recovery bar.
        let d = decide_rate(Proportion { affected: 4_600, units: 10_000 }, Proportion { affected: 4_000, units: 10_000 });
        assert_eq!(d.finding, Finding::Elevated);
        assert!(d.p_value.unwrap() < RATE_ALPHA && close(d.delta.unwrap(), 0.06, 1e-9) && close(d.ratio.unwrap(), 1.15, 1e-9));
        // 40 % → 43 %: back within the recovery bar.
        assert_eq!(rate(430, 1_000, 400, 1_000), Finding::NotWorse);
        // Material on tiny counts but not significant: 5 of 30 against 2 of 30 → p = 0.21.
        assert_eq!(rate(5, 30, 2, 30), Finding::Elevated);
        // A baseline without a single affected unit has no ratio; the rise decides.
        let d = decide_rate(Proportion { affected: 12, units: 100 }, Proportion { affected: 0, units: 100 });
        assert_eq!((d.finding, d.ratio), (Finding::Worse, None));
        assert_eq!(rate(1, 1_000, 0, 1_000), Finding::NotWorse);
    }

    #[test]
    fn a_signal_opens_on_worse_and_closes_only_on_not_worse() {
        assert!(next_regressed(false, Finding::Worse));
        assert!(!next_regressed(false, Finding::Elevated));
        assert!(!next_regressed(false, Finding::InsufficientData));
        assert!(!next_regressed(false, Finding::NotWorse));
        assert!(next_regressed(true, Finding::Worse));
        assert!(next_regressed(true, Finding::Elevated), "hovering between the two bars keeps the state");
        assert!(next_regressed(true, Finding::InsufficientData), "silence is not recovery");
        assert!(!next_regressed(true, Finding::NotWorse));
    }

    #[test]
    fn rate_false_positives_stay_below_alpha() {
        // Both sides draw from ONE rate. Rare, ordinary and high rates; small and unequal sizes.
        // Fisher's test is exact, so the bound holds by construction; the simulation checks the
        // implementation and shows how far below it the effect floors keep the rule.
        let mut rng = Rng(0xA26_0013);
        let (mut hits_total, mut trials_total) = (0u32, 0u32);
        for (p, n_t, n_b) in
            [(0.005, 1_000, 1_000), (0.02, 300, 1_000), (0.05, 30, 300), (0.05, 400, 400), (0.2, 100, 1_000), (0.4, 200, 200), (0.4, 1_000, 300), (0.7, 60, 60)]
        {
            let trials = 10_000;
            let mut hits = 0;
            for _ in 0..trials {
                let (k_t, k_b) = (rng.binomial(n_t, p), rng.binomial(n_b, p));
                if rate(k_t, n_t, k_b, n_b) == Finding::Worse {
                    hits += 1;
                }
            }
            hits_total += hits;
            trials_total += trials;
            assert!(f64::from(hits) / f64::from(trials) <= RATE_ALPHA, "rate {p}, {n_t} vs {n_b}: {hits} of {trials} unchanged pairs were called worse");
        }
        // The number docs/adr/0013 quotes: 80 000 unchanged pairs.
        assert_eq!((hits_total, trials_total), (RATE_FALSE_POSITIVES_IN_80K, 80_000));
    }

    #[test]
    fn rate_test_finds_real_regressions() {
        // The strict level must not cost the cases the feature exists for: 3 % → 30 % failing.
        let mut rng = Rng(7);
        let trials = 1_000;
        for (n, at_least) in [(60, 0.75), (100, 0.97)] {
            let found = (0..trials).filter(|_| rate(rng.binomial(n, 0.30), n, rng.binomial(n, 0.03), n) == Finding::Worse).count();
            assert!(found as f64 / f64::from(trials) > at_least, "{n} sessions a side: {found} of {trials}");
        }
    }

    #[test]
    fn mann_whitney_matches_a_hand_computed_case() {
        // Target {2, 2, 4}, baseline {1, 2}: of the 6 pairs, 2>1 ×2, 4>1, 4>2, and 2=2 ×2 (half each) → U = 5.
        let mut t = Histogram::new();
        t.add(2, 2);
        t.add(4, 1);
        let mut b = Histogram::new();
        b.add(1, 1);
        b.add(2, 1);
        let m = mann_whitney_greater(&t, &b).unwrap();
        assert!(close(m.superiority, 5.0 / 6.0, 1e-12));
        // σ² = (3·2/12)·(6 − (3³−3)/(5·4)) = 0.5 · 4.8 = 2.4; z = (5 − 3 − 0.5)/√2.4.
        assert!(close(m.p_value, normal_upper(1.5 / 2.4f64.sqrt()), 1e-9));
        assert!(mann_whitney_greater(&Histogram::new(), &b).is_none());
        // Everything in one bucket: nothing to order.
        let mut same = Histogram::new();
        same.add(7, 500);
        assert_eq!(mann_whitney_greater(&same, &same).unwrap().p_value, 1.0);
        // The normal tail itself.
        assert!(close(normal_upper(0.0), 0.5, 1e-7) && close(normal_upper(1.959_964), 0.025, 1e-5) && close(normal_upper(-1.0), 0.841_344_7, 1e-6));
    }

    const FLOOR: f64 = 50.0;

    #[test]
    fn a_duration_verdict_needs_samples_an_effect_and_significance() {
        let mut rng = Rng(42);
        let base = rng.lognormal_histogram(2_000, 300.0, 0.5, 0.0);
        // The whole distribution 60 % slower.
        let slower = rng.lognormal_histogram(2_000, 480.0, 0.5, 0.0);
        let d = decide_duration(&slower, &base, FLOOR);
        assert_eq!((d.finding, d.reason), (Finding::Worse, Some("distribution_shift")));
        assert!(d.p50_ratio.unwrap() > 1.4 && d.shift.unwrap().superiority > 0.6);
        // The same shift on 199 samples: no verdict, whatever the numbers look like.
        assert_eq!(decide_duration(&rng.lognormal_histogram(199, 480.0, 0.5, 0.0), &base, FLOOR).finding, Finding::InsufficientData);
        assert_eq!(decide_duration(&slower, &rng.lognormal_histogram(199, 300.0, 0.5, 0.0), FLOOR).finding, Finding::InsufficientData);
        // An improvement is never a verdict.
        assert_eq!(decide_duration(&base, &slower, FLOOR).finding, Finding::NotWorse);

        // Only the tail grew: one request in ten takes 4 s longer, the median barely moves.
        let mut tail = rng.lognormal_histogram(1_800, 300.0, 0.5, 0.0);
        tail.merge(&rng.lognormal_histogram(200, 300.0, 0.5, 4_000.0));
        let d = decide_duration(&tail, &base, FLOOR);
        assert_eq!((d.finding, d.reason), (Finding::Worse, Some("slower_tail")));
        assert!(d.p50_ratio.unwrap() < 1.15 && d.p95_ratio.unwrap() > 2.0 && d.target_above_baseline_p95.unwrap() > 0.1);

        // 12 % slower on plenty of data: significant, below the 25 % floor, above the recovery bar.
        let slightly = rng.lognormal_histogram(20_000, 336.0, 0.5, 0.0);
        let big_base = rng.lognormal_histogram(20_000, 300.0, 0.5, 0.0);
        let d = decide_duration(&slightly, &big_base, FLOOR);
        assert!(d.shift.unwrap().p_value < DURATION_ALPHA);
        assert_eq!(d.finding, Finding::Elevated);
    }

    #[test]
    fn a_three_millisecond_shift_on_huge_volume_is_not_a_regression() {
        // 40 ms → 43 ms over 300 000 samples each: wildly significant, and nobody's problem.
        let mut rng = Rng(3);
        let base = rng.lognormal_histogram(300_000, 40.0, 0.3, 0.0);
        let shifted = rng.lognormal_histogram(300_000, 43.0, 0.3, 0.0);
        let d = decide_duration(&shifted, &base, Signal::SpanDuration.absolute_floor());
        assert!(d.shift.unwrap().p_value < 1e-9, "the test itself must see the shift: {:?}", d.shift);
        assert_eq!(d.finding, Finding::NotWorse);
        // Fast endpoint that doubled but stays under the absolute floor: 8 ms → 16 ms.
        let fast = rng.lognormal_histogram(50_000, 8.0, 0.3, 0.0);
        let doubled = rng.lognormal_histogram(50_000, 16.0, 0.3, 0.0);
        assert_eq!(decide_duration(&doubled, &fast, Signal::SpanDuration.absolute_floor()).finding, Finding::NotWorse);
    }

    #[test]
    fn duration_false_positives_stay_below_the_documented_bound() {
        // Both sides draw from ONE distribution: narrow and wide, small and large samples.
        // Two tests at DURATION_ALPHA each: at most 2 × that, before the effect floors.
        let mut rng = Rng(0xA26_0013);
        let (mut hits_total, mut trials_total) = (0u32, 0u32);
        for (n_t, n_b, sigma, trials) in
            [(200, 200, 0.5, 4_000), (200, 2_000, 1.0, 3_000), (1_000, 1_000, 0.5, 2_000), (300, 5_000, 1.2, 800), (5_000, 5_000, 0.8, 200)]
        {
            let mut hits = 0;
            for _ in 0..trials {
                let (t, b) = (rng.lognormal_histogram(n_t, 400.0, sigma, 0.0), rng.lognormal_histogram(n_b, 400.0, sigma, 0.0));
                if decide_duration(&t, &b, FLOOR).finding == Finding::Worse {
                    hits += 1;
                }
            }
            hits_total += hits;
            trials_total += trials;
            assert!(
                f64::from(hits) / f64::from(trials) <= 2.0 * DURATION_ALPHA,
                "{n_t} vs {n_b}, σ {sigma}: {hits} of {trials} unchanged pairs were called worse"
            );
        }
        // The number docs/adr/0013 quotes: 10 000 unchanged pairs.
        assert_eq!((hits_total, trials_total), (DURATION_FALSE_POSITIVES_IN_10K, 10_000));
    }

    #[test]
    fn adoption_is_a_share_of_the_scopes_traffic() {
        let v = |sessions, events| Volume { sessions, events };
        let a = adoption(v(10, 900), v(100, 1_000));
        assert_eq!((a.basis, a.release, a.all_releases, a.stage), (Some(Basis::Sessions), 10, 100, AdoptionStage::Staged));
        assert!(close(a.share.unwrap(), 0.1, 1e-12));
        assert_eq!(adoption(v(49, 0), v(100, 0)).stage, AdoptionStage::Staged);
        assert_eq!(adoption(v(50, 0), v(100, 0)).stage, AdoptionStage::Majority);
        assert_eq!(adoption(v(95, 0), v(100, 0)).stage, AdoptionStage::Full);
        // A backend scope: no sessions, so events.
        let a = adoption(v(0, 300), v(0, 400));
        assert_eq!((a.basis, a.stage), (Some(Basis::Events), AdoptionStage::Majority));
        // Nothing in the window: unknown, never "0 %" or "100 %".
        let a = adoption(v(0, 0), v(0, 0));
        assert_eq!((a.basis, a.share, a.stage), (None, None, AdoptionStage::Unknown));
        // The release's own counter ahead of the scope total by an in-flight batch.
        assert_eq!(adoption(v(12, 0), v(10, 0)).share, Some(1.0));
        // The scope has sessions but this release reported none yet.
        let a = adoption(v(0, 50), v(200, 5_000));
        assert_eq!((a.share, a.stage), (Some(0.0), AdoptionStage::Staged));

        assert_eq!(no_verdict_status(AdoptionStage::Staged), "awaiting_adoption");
        assert_eq!(no_verdict_status(AdoptionStage::Full), "insufficient_data");
        assert_eq!(no_verdict_status(AdoptionStage::Unknown), "insufficient_data");
    }

    #[test]
    fn like_is_compared_with_like_when_both_exist() {
        let o = |regressed, concurrent, historical| BaselineOption { regressed, concurrent, historical };
        // Staged rollout: the previous release still runs next to the new one.
        assert_eq!(pick_baseline(&[o(false, 400, 9_000)], None, 30), Some((BaselineKind::Concurrent, Some(0))));
        // Fully rolled out: the previous release's last two weeks.
        assert_eq!(pick_baseline(&[o(false, 3, 9_000)], None, 30), Some((BaselineKind::PreviousRelease, Some(0))));
        // A hotfix that lived for an hour is skipped; the nearest usable release wins.
        assert_eq!(pick_baseline(&[o(false, 2, 10), o(false, 0, 500), o(false, 900, 900)], None, 30), Some((BaselineKind::PreviousRelease, Some(1))));
        // A release that is itself regressed is never the yardstick.
        assert_eq!(pick_baseline(&[o(true, 400, 9_000), o(false, 0, 700)], None, 30), Some((BaselineKind::PreviousRelease, Some(1))));
        // No earlier release at all: the release's own past, if the target is its newest slice.
        assert_eq!(pick_baseline(&[], Some(500), 30), Some((BaselineKind::SameReleaseEarlier, None)));
        assert_eq!(pick_baseline(&[o(true, 400, 9_000)], Some(29), 30), None);
        assert_eq!(pick_baseline(&[], None, 30), None);

        assert_eq!(pick_target_window(30, 30), TargetWindow::Recent);
        assert_eq!(pick_target_window(29, 30), TargetWindow::Observation);
    }

    #[test]
    fn a_regressed_previous_release_is_a_yardstick_for_worse_only() {
        let o = |regressed, concurrent, historical| BaselineOption { regressed, concurrent, historical };
        // The nearest release that runs in the same hours, whatever its state.
        assert_eq!(pick_concurrent(&[o(true, 400, 0), o(false, 0, 900)], 30), Some(0));
        assert_eq!(pick_concurrent(&[o(false, 3, 900), o(true, 80, 0)], 30), Some(1));
        assert_eq!(pick_concurrent(&[o(false, 3, 900)], 30), None);

        // Worse than even the broken previous release, in the same hours: the release's own regression.
        let c = combine(Some(Finding::Worse), Some(Finding::Worse)).unwrap();
        assert_eq!((c.finding, c.state, c.decisive, c.healthy), (Finding::Worse, Some(Finding::Worse), Decisive::DegradedConcurrent, false));
        assert_eq!(combine(Some(Finding::Worse), None).unwrap().state, Some(Finding::Worse));
        // As bad as the broken release, and worse than the last good one: regressed, but not specific to this release.
        let c = combine(Some(Finding::NotWorse), Some(Finding::Worse)).unwrap();
        assert_eq!((c.finding, c.state, c.decisive, c.healthy), (Finding::Worse, Some(Finding::Worse), Decisive::Baseline, false));
        // Better than the broken release and back at the last good one: healthy.
        let c = combine(Some(Finding::NotWorse), Some(Finding::NotWorse)).unwrap();
        assert_eq!((c.finding, c.decisive, c.healthy), (Finding::NotWorse, Decisive::Baseline, true));
        // "No worse than the broken release" alone is reported and changes nothing: it can neither open nor end an incident.
        let c = combine(Some(Finding::NotWorse), None).unwrap();
        assert_eq!((c.finding, c.state, c.healthy), (Finding::NotWorse, None, false));
        assert_eq!(combine(Some(Finding::Elevated), None).unwrap().state, None);
        // The ordinary case: one healthy baseline.
        let c = combine(None, Some(Finding::NotWorse)).unwrap();
        assert_eq!((c.state, c.decisive, c.healthy), (Some(Finding::NotWorse), Decisive::Baseline, true));
        assert!(!combine(None, Some(Finding::Elevated)).unwrap().healthy);
        assert_eq!(combine(None, None), None);
    }

    #[test]
    fn abandonment_is_not_judged_when_results_may_have_been_dropped() {
        assert!(abandonment_is_judgeable(0, 10));
        assert!(abandonment_is_judgeable(5, 1_000));
        assert!(!abandonment_is_judgeable(50, 1_000));
        assert!(!abandonment_is_judgeable(1, 0));
    }

    #[test]
    fn flow_numbers_are_exact_only_when_nothing_was_shed() {
        let c = flow_coverage(0, 0, 0, false);
        assert_eq!((c.counts, c.completion_rate, c.failure_rate, c.abandonment_rate), ("exact", "exact", "exact", "exact"));
        assert!(c.reasons.is_empty());
        // Sampling keeps whole sessions: fewer runs, unbiased rates.
        for c in [flow_coverage(900, 0, 0, false), flow_coverage(0, 0, 0, true)] {
            assert_eq!((c.counts, c.completion_rate, c.failure_rate, c.abandonment_rate), ("lower_bound", "estimate", "estimate", "estimate"));
            assert_eq!(c.reasons, ["sampled"]);
        }
        // A quota drops single events: a missing result looks like an abandoned run.
        let c = flow_coverage(0, 40, 0, false);
        assert_eq!((c.counts, c.completion_rate, c.failure_rate, c.abandonment_rate), ("lower_bound", "lower_bound", "estimate", "upper_bound"));
        assert_eq!(c.reasons, ["quota_exceeded"]);
        let c = flow_coverage(10, 40, 3, true);
        assert_eq!((c.completion_rate, c.abandonment_rate), ("lower_bound", "upper_bound"));
        assert_eq!(c.reasons, ["sampled", "quota_exceeded", "sdk_dropped"]);
    }

    #[test]
    fn every_signal_has_a_name_that_parses_back() {
        for s in Signal::ALL {
            assert_eq!(Signal::parse(s.as_str()), Some(s));
            assert!(s.is_rate() || s.absolute_floor() > 0.0, "{s:?} needs an effect floor");
        }
        assert_eq!(Signal::parse("error_rate"), None);
        assert_eq!((Signal::FlowFailure.issue_level(), Signal::WebLcp.issue_level()), ("error", "warning"));
        assert_eq!(Signal::parse("flow_error_code"), Some(Signal::FlowErrorCode));
        assert_eq!(Signal::FlowErrorCode.flow_of("offer#submit#DEBIT"), Some("offer#submit"));
        assert_eq!(Signal::FlowFailure.flow_of("checkout"), Some("checkout"));
        assert_eq!(Signal::SpanDuration.flow_of("/api"), None);
    }

    #[test]
    fn a_new_code_is_judged_without_an_absolute_floor() {
        let p = |affected, units| Proportion { affected, units };
        // 12 debit failures in 500 runs, none in 1 500: 2.4 %, not 10 points, and a verdict.
        let d = decide_code(p(12, 500), p(0, 1500));
        assert_eq!(d.finding, Finding::Worse);
        // The same share through the flow's total failure rule is not material enough there.
        assert_ne!(decide_rate(p(22, 500), p(30, 1500)).finding, Finding::Worse);
        // Four is below the affected floor; as often as the baseline is no news.
        assert_eq!(decide_code(p(4, 500), p(0, 1500)).finding, Finding::Elevated);
        assert_eq!(decide_code(p(10, 500), p(30, 1500)).finding, Finding::NotWorse);
    }

    #[test]
    fn a_confirmation_needs_the_rise_on_its_own_data() {
        let p = |affected, units| Proportion { affected, units };
        assert!(confirms_rate(p(12, 40), p(2, 60)));
        // Below the recovery bar, too few affected, or too few units: no.
        assert!(!confirms_rate(p(5, 100), p(4, 100)));
        assert!(!confirms_rate(p(2, 40), p(0, 60)));
        assert!(!confirms_rate(p(10, 20), p(0, 60)));
        assert!(confirms_code(p(6, 300), p(0, 300)));
        assert!(!confirms_code(p(3, 300), p(3, 300)));
        let mut slow = Histogram::new();
        let mut fast = Histogram::new();
        for i in 0..300 {
            fast.record(200.0 + f64::from(i % 50));
            slow.record(320.0 + f64::from(i % 50));
        }
        assert!(confirms_duration(&slow, &fast, 50.0));
        assert!(!confirms_duration(&fast, &fast, 50.0));
        // Cumulative histograms subtract; a smaller later count does not.
        let mut more = fast.clone();
        more.merge(&slow);
        assert_eq!(more.minus(&fast).map(|h| h.total()), Some(300));
        assert_eq!(fast.minus(&more), None);
    }
}

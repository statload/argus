//! Release regression verdicts and fix verification (docs/adr/0007). Pure rules: counts in,
//! verdict out. Storage supplies the counts; nothing here reads a clock or a database.
//!
//! Every statistical claim is the same one-sided test. Given an issue seen in `k_t` units of the
//! target and `k_b` units of the baseline, with exposures `n_t` and `n_b`: if the rate had not
//! changed, each of the `k_t + k_b` affected units would fall in the target with probability
//! `n_t / (n_t + n_b)`. The p-value is the chance of seeing `k_t` or more there (binomial tail).
//! A unit is a session when both sides report sessions, otherwise a stored telemetry event.

use serde::Serialize;

/// A release (and its baseline) must have this many sessions before any statistical verdict.
pub const MIN_SESSIONS: i64 = 30;
/// Same floor for scopes without sessions (backends): stored non-error telemetry events.
pub const MIN_EVENTS: i64 = 300;
/// "Introduced" is backed by a fact (never seen in an earlier release of the scope); the test
/// only has to exclude "the earlier releases had too little traffic to show it".
pub const INTRODUCED_ALPHA: f64 = 0.05;
/// "Escalated" is purely statistical, so it gets the stricter level.
pub const ESCALATED_ALPHA: f64 = 0.01;
/// A significant but small rise is not worth a verdict: the rate must at least double.
pub const ESCALATION_RATIO: f64 = 2.0;
/// Fewer affected units than this never escalate, whatever the ratio.
pub const MIN_ESCALATION_UNITS: i64 = 5;
/// Verdicts are re-evaluated for this long after a release is first seen, then frozen.
pub const OBSERVATION_DAYS: i64 = 14;
/// How many earlier releases are searched for one with enough traffic to compare against.
pub const BASELINE_LOOKBACK: usize = 10;
/// A fix is verified once the traffic since the fix would have produced this many recurrences
/// at the pre-fix rate and produced none: P(0 | λ = 3) = e⁻³ ≈ 5 %.
pub const VERIFY_EXPECTED_RECURRENCES: f64 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    Sessions,
    Events,
}

impl Basis {
    pub fn as_str(self) -> &'static str {
        match self {
            Basis::Sessions => "sessions",
            Basis::Events => "events",
        }
    }

    pub fn parse(s: &str) -> Option<Basis> {
        match s {
            "sessions" => Some(Basis::Sessions),
            "events" => Some(Basis::Events),
            _ => None,
        }
    }

    pub fn minimum(self) -> i64 {
        match self {
            Basis::Sessions => MIN_SESSIONS,
            Basis::Events => MIN_EVENTS,
        }
    }
}

/// Traffic of one release in one environment + platform.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Volume {
    pub sessions: i64,
    /// Stored telemetry events that are not errors, crashes or health reports.
    pub events: i64,
}

impl Volume {
    pub fn of(self, basis: Basis) -> i64 {
        match basis {
            Basis::Sessions => self.sessions,
            Basis::Events => self.events,
        }
    }

    pub fn meets_minimum(self) -> bool {
        self.sessions >= MIN_SESSIONS || self.events >= MIN_EVENTS
    }
}

/// The denominator both releases can be measured in, if any. Sessions win: one user looping an
/// error is one affected session, but many events.
pub fn common_basis(target: Volume, baseline: Volume) -> Option<Basis> {
    if target.sessions >= MIN_SESSIONS && baseline.sessions >= MIN_SESSIONS {
        Some(Basis::Sessions)
    } else if target.events >= MIN_EVENTS && baseline.events >= MIN_EVENTS {
        Some(Basis::Events)
    } else {
        None
    }
}

/// Index of the comparison baseline in `earlier` (newest first), with the basis it allows:
/// the nearest earlier release with enough traffic. A hotfix that lived for an hour is skipped.
pub fn pick_baseline(target: Volume, earlier: &[Volume]) -> Option<(usize, Basis)> {
    earlier.iter().take(BASELINE_LOOKBACK).enumerate().find_map(|(i, v)| common_basis(target, *v).map(|b| (i, b)))
}

/// Units of an issue in the chosen basis. An issue whose occurrences carry no session id still
/// counts as one affected unit on the session basis instead of vanishing.
pub fn issue_units(basis: Basis, occurrences: i64, sessions: i64) -> i64 {
    match basis {
        Basis::Sessions => sessions.max(occurrences.min(1)),
        Basis::Events => occurrences,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Resolved by a human, then seen again in this release (a fact, set when it happens).
    Regressed,
    /// Never seen in an earlier release of the scope, and those had enough traffic to show it.
    Introduced,
    /// Seen before; its rate at least doubled against the baseline release, significantly.
    Escalated,
    /// First seen here, but the earlier releases had too little traffic to call it new.
    FirstSeenUnconfirmed,
    /// Seen before without a material rise.
    PresentBefore,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Regressed => "regressed",
            Verdict::Introduced => "introduced",
            Verdict::Escalated => "escalated",
            Verdict::FirstSeenUnconfirmed => "first_seen_unconfirmed",
            Verdict::PresentBefore => "present_before",
        }
    }
}

/// One issue in the target release, in units of the evaluation's basis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssueCounts {
    pub target: i64,
    /// Units in the baseline release (0 when absent there).
    pub baseline: i64,
    /// Seen in ANY earlier release of the scope, not only the baseline.
    pub seen_before: bool,
    /// The issue went resolved → regressed on an occurrence of this release.
    pub regressed: bool,
}

/// Exposure in the same units as [`IssueCounts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exposure {
    pub target: i64,
    pub baseline: i64,
    /// All earlier releases of the scope together (≥ `baseline`).
    pub earlier_total: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decision {
    pub verdict: Verdict,
    /// Chance of this split under an unchanged rate. `None` for `Regressed`.
    pub p_value: Option<f64>,
    /// target rate / baseline rate. `None` when the baseline rate is zero.
    pub rate_ratio: Option<f64>,
}

pub fn decide(c: IssueCounts, e: Exposure) -> Decision {
    if c.regressed {
        return Decision { verdict: Verdict::Regressed, p_value: None, rate_ratio: None };
    }
    if !c.seen_before {
        let p = split_p_value(c.target, 0, e.target, e.earlier_total);
        let verdict = if c.target > 0 && p < INTRODUCED_ALPHA { Verdict::Introduced } else { Verdict::FirstSeenUnconfirmed };
        return Decision { verdict, p_value: Some(p), rate_ratio: None };
    }
    let p = split_p_value(c.target, c.baseline, e.target, e.baseline);
    let rate_ratio = (c.baseline > 0 && e.target > 0 && e.baseline > 0).then(|| (c.target as f64 / e.target as f64) / (c.baseline as f64 / e.baseline as f64));
    let material = rate_ratio.is_none_or(|r| r >= ESCALATION_RATIO);
    let verdict = if c.target >= MIN_ESCALATION_UNITS && material && p < ESCALATED_ALPHA { Verdict::Escalated } else { Verdict::PresentBefore };
    Decision { verdict, p_value: Some(p), rate_ratio }
}

/// An escalation this strong is announced on the look that finds it (docs/adr/0030). Below it the
/// first `escalated` look makes the issue a candidate, and the release's traffic after that look
/// must show the raised rate again ([`confirms_escalation`]).
pub const ESCALATED_IMMEDIATE_ALPHA: f64 = 1e-6;
/// Level of that confirmation: an independent sample of the target, so at most this share of
/// false candidates passes it.
pub const CONFIRM_ALPHA: f64 = 0.05;
/// Affected units the confirmation needs.
pub const MIN_CONFIRM_UNITS: i64 = 3;

/// Whether the target's units after a candidate look (`k_fresh` affected of `n_fresh`) are still
/// above the baseline's rate (`k_baseline` of `n_baseline`): at least [`MIN_CONFIRM_UNITS`]
/// affected, a rate ratio of at least 1.5 (the recovery bar of ADR 0013), and the split test of
/// ADR 0007 below [`CONFIRM_ALPHA`].
pub fn confirms_escalation(k_fresh: i64, n_fresh: i64, k_baseline: i64, n_baseline: i64) -> bool {
    if k_fresh < MIN_CONFIRM_UNITS || n_fresh <= 0 || n_baseline <= 0 {
        return false;
    }
    let material = k_baseline <= 0 || (k_fresh as f64 / n_fresh as f64) >= 1.5 * (k_baseline as f64 / n_baseline as f64);
    material && split_p_value(k_fresh, k_baseline, n_fresh, n_baseline) < CONFIRM_ALPHA
}

/// P(at least `k_target` of the `k_target + k_baseline` affected units fall in the target) when
/// the rate is the same on both sides. 1.0 when there is nothing to compare.
pub fn split_p_value(k_target: i64, k_baseline: i64, n_target: i64, n_baseline: i64) -> f64 {
    if k_target <= 0 || n_target <= 0 || n_baseline <= 0 {
        return 1.0;
    }
    let share = n_target as f64 / (n_target as f64 + n_baseline as f64);
    binomial_tail(k_target, k_target + k_baseline.max(0), share)
}

/// P(X ≥ k) for X ~ Binomial(n, p). Sums outwards from `k` with the term recurrence and stops
/// when terms no longer matter, so the cost does not grow with `n` for the tails we care about.
pub fn binomial_tail(k: i64, n: i64, p: f64) -> f64 {
    if k <= 0 {
        return 1.0;
    }
    if k > n || p <= 0.0 {
        return 0.0;
    }
    if p >= 1.0 {
        return 1.0;
    }
    let (kf, nf) = (k as f64, n as f64);
    let ln_term = ln_gamma(nf + 1.0) - ln_gamma(kf + 1.0) - ln_gamma(nf - kf + 1.0) + kf * p.ln() + (nf - kf) * (1.0 - p).ln();
    let odds = p / (1.0 - p);
    if kf >= nf * p {
        // Upper tail directly: terms shrink from the mode on.
        let (mut term, mut sum, mut i) = (ln_term.exp(), 0.0, k);
        while i <= n {
            sum += term;
            if term < sum * 1e-15 {
                break;
            }
            term *= (n - i) as f64 / (i + 1) as f64 * odds;
            i += 1;
        }
        sum.min(1.0)
    } else {
        // Below the mean the upper tail is large: 1 − P(X ≤ k − 1), summed downwards.
        let (mut term, mut sum, mut i) = (ln_term.exp() * kf / ((nf - kf + 1.0) * odds), 0.0, k - 1);
        loop {
            sum += term;
            if i == 0 || term < sum * 1e-15 {
                break;
            }
            term *= i as f64 / ((n - i + 1) as f64 * odds);
            i -= 1;
        }
        (1.0 - sum).clamp(0.0, 1.0)
    }
}

/// ln Γ(x) for x > 0 (Lanczos, g = 7). Accurate to ~1e-14, far below any threshold used here.
pub(crate) fn ln_gamma(x: f64) -> f64 {
    const G: f64 = 7.0;
    const C: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    let x = x - 1.0;
    let t = x + G + 0.5;
    let series = C.iter().enumerate().skip(1).fold(C[0], |acc, (i, c)| acc + c / (x + i as f64));
    0.5 * (2.0 * std::f64::consts::PI).ln() + (x + 0.5) * t.ln() - t + series.ln()
}

// ---------------------------------------------------------------------------------------------
// Fix verification
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixState {
    /// Resolved, but the fixed release (or later) has not carried enough traffic yet.
    AwaitingTraffic,
    /// Enough traffic since the fix without a single recurrence.
    Verified,
    /// Seen again after the fix: the issue is `regressed`.
    Recurred,
    /// Resolved without a recorded baseline (before this feature, or by a monitor's recovery).
    NotTracked,
}

impl FixState {
    pub fn as_str(self) -> &'static str {
        match self {
            FixState::AwaitingTraffic => "awaiting_traffic",
            FixState::Verified => "verified",
            FixState::Recurred => "recurred",
            FixState::NotTracked => "not_tracked",
        }
    }
}

/// Traffic the fixed release (and later ones) must carry without a recurrence before the fix
/// counts as verified: enough that the pre-fix rate would have produced
/// [`VERIFY_EXPECTED_RECURRENCES`], and never less than the release minimum. `None` when the
/// pre-fix rate is unknown — then "enough" cannot be defined and nothing is ever verified.
pub fn required_exposure(basis: Basis, units_before: i64, exposure_before: i64) -> Option<i64> {
    if units_before <= 0 || exposure_before <= 0 {
        return None;
    }
    // A rate above one per unit (more affected units than exposure) still needs the floor.
    let need = (VERIFY_EXPECTED_RECURRENCES * exposure_before as f64 / units_before as f64).ceil();
    Some((need.min(i64::MAX as f64) as i64).max(basis.minimum()))
}

pub fn fix_state(recurred: bool, required: Option<i64>, exposure_since_fix: i64) -> FixState {
    match (recurred, required) {
        (true, _) => FixState::Recurred,
        (false, Some(required)) if exposure_since_fix >= required => FixState::Verified,
        (false, _) => FixState::AwaitingTraffic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-9 * b.abs().max(1e-300) || (a - b).abs() < 1e-12
    }

    #[test]
    fn binomial_tail_matches_hand_computed_values() {
        // n = 10, p = 0.5: P(X ≥ 8) = (45 + 10 + 1) / 1024.
        assert!(close(binomial_tail(8, 10, 0.5), 56.0 / 1024.0));
        // Below the mean the complement branch is used: P(X ≥ 3) = 1 − (1 + 10 + 45) / 1024.
        assert!(close(binomial_tail(3, 10, 0.5), 1.0 - 56.0 / 1024.0));
        // All of them: pⁿ.
        assert!(close(binomial_tail(7, 7, 0.25), 0.25f64.powi(7)));
        // P(X ≥ 1) = 1 − (1 − p)ⁿ.
        assert!(close(binomial_tail(1, 20, 0.1), 1.0 - 0.9f64.powi(20)));
        assert_eq!(binomial_tail(0, 10, 0.3), 1.0);
        assert_eq!(binomial_tail(11, 10, 0.3), 0.0);
        assert_eq!(binomial_tail(3, 10, 0.0), 0.0);
        assert_eq!(binomial_tail(3, 10, 1.0), 1.0);
        // Large counts stay finite, ordered and cheap.
        let far = binomial_tail(60_000, 100_000, 0.5);
        assert!((0.0..1e-300).contains(&far));
        // Symmetric case: P(X ≥ n/2) = (1 + P(X = n/2)) / 2.
        assert!((binomial_tail(50_000, 100_000, 0.5) - (0.5 + 0.5 * binomial_pmf_center())).abs() < 1e-7);
    }

    /// P(X = 50 000) for Binomial(100 000, ½), by Stirling: 1 / sqrt(π · 50 000) to 6 digits.
    fn binomial_pmf_center() -> f64 {
        let exact = (ln_gamma(100_001.0) - 2.0 * ln_gamma(50_001.0) + 100_000.0 * 0.5f64.ln()).exp();
        assert!((exact - 1.0 / (std::f64::consts::PI * 50_000.0).sqrt()).abs() < 1e-8);
        exact
    }

    #[test]
    fn ln_gamma_is_ln_factorial() {
        let mut ln_fact = 0.0f64;
        for n in 1..=170u32 {
            ln_fact += f64::from(n).ln();
            assert!((ln_gamma(f64::from(n) + 1.0) - ln_fact).abs() < 1e-9 * ln_fact.max(1.0), "n = {n}");
        }
    }

    #[test]
    fn basis_prefers_sessions_and_needs_both_sides() {
        let v = |sessions, events| Volume { sessions, events };
        assert_eq!(common_basis(v(30, 0), v(30, 0)), Some(Basis::Sessions));
        assert_eq!(common_basis(v(30, 10_000), v(29, 300)), Some(Basis::Events), "one side short on sessions: fall back to events");
        assert_eq!(common_basis(v(29, 299), v(1_000, 10_000)), None);
        assert_eq!(common_basis(v(0, 300), v(0, 300)), Some(Basis::Events));
        assert!(!v(29, 299).meets_minimum());
        assert!(v(0, 300).meets_minimum());

        // The nearest earlier release with enough traffic is the baseline; a short-lived hotfix is skipped.
        let earlier = [v(3, 20), v(500, 9_000), v(900, 20_000)];
        assert_eq!(pick_baseline(v(40, 800), &earlier), Some((1, Basis::Sessions)));
        assert_eq!(pick_baseline(v(40, 800), &[v(3, 20)]), None);
        assert_eq!(pick_baseline(v(40, 800), &[]), None);
        // Only the lookback window is searched.
        let mut many = vec![v(1, 1); BASELINE_LOOKBACK];
        many.push(v(500, 9_000));
        assert_eq!(pick_baseline(v(40, 800), &many), None);

        assert_eq!(issue_units(Basis::Sessions, 50, 3), 3, "a looping session is one affected session");
        assert_eq!(issue_units(Basis::Sessions, 50, 0), 1, "occurrences without session ids still count once");
        assert_eq!(issue_units(Basis::Sessions, 0, 0), 0);
        assert_eq!(issue_units(Basis::Events, 50, 3), 50);
    }

    fn verdict(target: i64, baseline: i64, seen_before: bool, e: (i64, i64, i64)) -> Verdict {
        decide(IssueCounts { target, baseline, seen_before, regressed: false }, Exposure { target: e.0, baseline: e.1, earlier_total: e.2 }).verdict
    }

    #[test]
    fn introduced_needs_earlier_traffic_that_would_have_shown_it() {
        // 40 new sessions against 400 earlier ones: share = 1/11.
        // One affected session: p = 0.091 → not yet. Two: p = 0.0083 → introduced.
        assert_eq!(verdict(1, 0, false, (40, 400, 400)), Verdict::FirstSeenUnconfirmed);
        assert_eq!(verdict(2, 0, false, (40, 400, 400)), Verdict::Introduced);
        // Equal exposure: 0.5^k < 0.05 needs five affected sessions.
        assert_eq!(verdict(4, 0, false, (100, 100, 100)), Verdict::FirstSeenUnconfirmed);
        assert_eq!(verdict(5, 0, false, (100, 100, 100)), Verdict::Introduced);
        // A huge baseline makes a single occurrence meaningful: 1/21 < 0.05.
        assert_eq!(verdict(1, 0, false, (50, 1_000, 1_000)), Verdict::Introduced);
        // The older releases count as exposure too, not only the comparison baseline.
        assert_eq!(verdict(2, 0, false, (40, 40, 400)), Verdict::Introduced);
        assert_eq!(verdict(2, 0, false, (40, 40, 40)), Verdict::FirstSeenUnconfirmed);
    }

    #[test]
    fn escalated_needs_volume_a_doubled_rate_and_significance() {
        // Same rate on both sides: never.
        assert_eq!(verdict(10, 100, true, (100, 1_000, 1_000)), Verdict::PresentBefore);
        // 10 % → 30 %: ratio 3, p ≈ 1e-7.
        assert_eq!(verdict(30, 100, true, (100, 1_000, 1_000)), Verdict::Escalated);
        // Ratio 4 but only four affected sessions: below the unit floor.
        assert_eq!(verdict(4, 10, true, (100, 1_000, 1_000)), Verdict::PresentBefore);
        // Clearly significant, but only 1.5× the old rate: not material.
        let d = decide(
            IssueCounts { target: 300, baseline: 2_000, seen_before: true, regressed: false },
            Exposure { target: 1_000, baseline: 10_000, earlier_total: 10_000 },
        );
        assert_eq!(d.verdict, Verdict::PresentBefore);
        assert!(d.p_value.unwrap() < ESCALATED_ALPHA && close(d.rate_ratio.unwrap(), 1.5));
        // Ratio 2.5 on tiny counts is not significant: 5 of 7 with share ½ → p = 0.227.
        assert_eq!(verdict(5, 2, true, (100, 100, 100)), Verdict::PresentBefore);
        // Seen in an older release but absent from the baseline: judged against the baseline's exposure.
        let d =
            decide(IssueCounts { target: 8, baseline: 0, seen_before: true, regressed: false }, Exposure { target: 100, baseline: 100, earlier_total: 500 });
        assert_eq!((d.verdict, d.rate_ratio), (Verdict::Escalated, None));
        // An improvement is never a verdict.
        assert_eq!(verdict(5, 500, true, (1_000, 1_000, 1_000)), Verdict::PresentBefore);
    }

    #[test]
    fn regressed_is_a_fact_and_wins() {
        let d = decide(IssueCounts { target: 1, baseline: 0, seen_before: false, regressed: true }, Exposure { target: 1, baseline: 0, earlier_total: 0 });
        assert_eq!(d, Decision { verdict: Verdict::Regressed, p_value: None, rate_ratio: None });
    }

    #[test]
    fn nothing_to_compare_is_never_significant() {
        assert_eq!(split_p_value(5, 0, 100, 0), 1.0);
        assert_eq!(split_p_value(0, 5, 100, 100), 1.0);
        assert_eq!(verdict(0, 0, false, (100, 100, 100)), Verdict::FirstSeenUnconfirmed);
        assert_eq!(verdict(50, 0, false, (100, 0, 0)), Verdict::FirstSeenUnconfirmed);
    }

    #[test]
    fn false_positive_rate_is_bounded_by_alpha() {
        // Exhaustive check of the escalation rule under H0 (equal rates): for a fixed total of
        // affected units, the probability mass of every split that would be called "escalated"
        // must stay below alpha. Exposure 1:3, so share = 0.25.
        for total in [5i64, 12, 40, 150] {
            let (n_t, n_b) = (1_000i64, 3_000i64);
            let share = n_t as f64 / (n_t + n_b) as f64;
            let mut mass = 0.0;
            for k_t in 0..=total {
                if verdict(k_t, total - k_t, true, (n_t, n_b, n_b)) == Verdict::Escalated {
                    mass += binomial_tail(k_t, total, share) - binomial_tail(k_t + 1, total, share);
                }
            }
            assert!(mass < ESCALATED_ALPHA, "total {total}: false positive mass {mass}");
        }
    }

    #[test]
    fn fix_verification_needs_the_documented_traffic() {
        // 4 affected of 200 sessions before the fix: 2 % → 3 / 0.02 = 150 sessions.
        assert_eq!(required_exposure(Basis::Sessions, 4, 200), Some(150));
        // A very frequent issue still needs the release minimum.
        assert_eq!(required_exposure(Basis::Sessions, 90, 100), Some(MIN_SESSIONS));
        assert_eq!(required_exposure(Basis::Events, 500, 100), Some(MIN_EVENTS));
        // A rare issue needs a lot; rounding goes up.
        assert_eq!(required_exposure(Basis::Sessions, 3, 100_000), Some(100_000));
        assert_eq!(required_exposure(Basis::Sessions, 7, 1_000), Some(429));
        // No pre-fix rate: "enough" is undefined.
        assert_eq!(required_exposure(Basis::Sessions, 0, 200), None);
        assert_eq!(required_exposure(Basis::Sessions, 4, 0), None);

        assert_eq!(fix_state(false, Some(150), 149), FixState::AwaitingTraffic);
        assert_eq!(fix_state(false, Some(150), 150), FixState::Verified);
        assert_eq!(fix_state(false, None, 1_000_000), FixState::AwaitingTraffic, "never verified without a defined minimum");
        assert_eq!(fix_state(true, Some(150), 10_000), FixState::Recurred, "a recurrence beats any amount of traffic");
    }
}

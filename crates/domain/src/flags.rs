//! Feature flag / experiment correlation (docs/adr/0015). Pure rules: counts in, verdicts out.
//!
//! The question: among the sessions that had a flag, is this issue over-represented in the ones
//! with one particular variant? It is answered with the test of ADR 0007
//! ([`regression::split_p_value`]): if the variant made no difference, each affected session would
//! have that variant with probability `exposed(variant) / exposed(any variant of the flag)`.
//!
//! What keeps the answer honest:
//! * **exposure is required.** Only sessions that declared their flags in a session event are
//!   counted, on both sides. A session that reports flags only when it fails says nothing about
//!   the sessions that did not fail; without declared exposure the answer is `exposure_unknown`.
//! * **minimum volume**, the same floors as release verdicts: 30 sessions with the variant, 30
//!   with another variant, 5 affected sessions.
//! * **many flags are many tests.** All comparisons of one answer form one family, controlled
//!   with Holm–Bonferroni at [`ALPHA`]: the chance of naming *any* flag when none matters stays
//!   below that level however many flags an application has.
//! * **an effect worth naming**: the rate with the variant is at least twice the rate without.
//!
//! A finding is "occurs only / mostly with `flag=variant`", with the numbers. Never "caused by":
//! a flag is rolled out to a population (a platform, a country, new accounts), and the population
//! may be what differs.

use serde::Serialize;

use crate::regression::{ESCALATED_ALPHA, ESCALATION_RATIO, MIN_ESCALATION_UNITS, MIN_SESSIONS, split_p_value};

/// Family-wise error level of one answer (purely statistical claim: the stricter level of ADR 0007).
pub const ALPHA: f64 = ESCALATED_ALPHA;
/// Affected sessions (with declared exposure) a flag needs before any of its variants is tested.
pub const MIN_AFFECTED_SESSIONS: i64 = MIN_ESCALATION_UNITS;
/// Sessions a variant — and the other variants together — need before they are compared.
pub const MIN_EXPOSED_SESSIONS: i64 = MIN_SESSIONS;
/// The rate with the variant must be at least this many times the rate without it.
pub const MIN_RATE_RATIO: f64 = ESCALATION_RATIO;
/// A "flag" with more variants than this is a value, not a flag (a price, a user id): skipped.
pub const MAX_VARIANTS_PER_FLAG: usize = 20;

/// One variant of one flag. All three numbers count sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariantCounts {
    pub variant: String,
    /// Affected sessions that declared their flags in a session event.
    pub affected: i64,
    /// Sessions that declared this variant (affected or not).
    pub exposed: i64,
    /// Affected sessions that reported the variant in any way (also only on the error).
    pub affected_any: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagCounts {
    pub key: String,
    pub variants: Vec<VariantCounts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagStatus {
    /// At least one variant was compared.
    Tested,
    /// Too few affected or exposed sessions.
    InsufficientData,
    /// Every session that reports the flag has the same variant: nothing to compare with.
    SingleVariant,
    /// More variants than a flag has.
    HighCardinality,
    /// Flags were reported with errors only: how many unaffected sessions had them is not known.
    ExposureUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Significant, and no affected session had another variant.
    Only,
    /// Significant, and the rate with the variant is at least [`MIN_RATE_RATIO`] × the rate without.
    Mostly,
    /// Compared; no association at the family-wise level.
    NotAssociated,
    /// Not compared: see `reason`.
    NotTested,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VariantResult {
    pub variant: String,
    pub verdict: Verdict,
    /// Why the variant was not compared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    pub affected_sessions: i64,
    pub exposed_sessions: i64,
    /// The same two numbers for every other variant of the flag together.
    pub other_affected_sessions: i64,
    pub other_exposed_sessions: i64,
    /// Affected sessions that reported the variant at all, declared exposure or not.
    pub affected_sessions_reported: i64,
    /// `affected / exposed`, when exposed > 0.
    pub rate: Option<f64>,
    pub other_rate: Option<f64>,
    /// `rate / other_rate`; absent when no session with another variant was affected.
    pub rate_ratio: Option<f64>,
    pub p_value: Option<f64>,
    /// The level this p-value had to stay under (Holm–Bonferroni step).
    pub p_threshold: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlagResult {
    pub flag: String,
    pub status: FlagStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub affected_sessions: i64,
    pub exposed_sessions: i64,
    pub affected_sessions_reported: i64,
    pub variants: Vec<VariantResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Evaluation {
    pub flags: Vec<FlagResult>,
    /// Comparisons in the family (the `m` of Holm–Bonferroni).
    pub comparisons: usize,
}

fn rate(affected: i64, exposed: i64) -> Option<f64> {
    (exposed > 0).then(|| affected as f64 / exposed as f64)
}

/// Decides every flag of one issue. `flags` holds session counts for one scope and window.
pub fn evaluate(flags: &[FlagCounts]) -> Evaluation {
    let mut results: Vec<FlagResult> = Vec::with_capacity(flags.len());
    // (flag index, variant index, p) of every comparison that has the volume to be made.
    let mut family: Vec<(usize, usize, f64)> = Vec::new();

    for (fi, flag) in flags.iter().enumerate() {
        let affected: i64 = flag.variants.iter().map(|v| v.affected).sum();
        let affected_any: i64 = flag.variants.iter().map(|v| v.affected_any).sum();
        // A session can only have been exposed to a variant it was affected under.
        let exposed_of = |v: &VariantCounts| v.exposed.max(v.affected);
        let exposed: i64 = flag.variants.iter().map(exposed_of).sum();
        let with_exposure = flag.variants.iter().filter(|v| exposed_of(v) > 0).count();

        let (status, reason) = if flag.variants.len() > MAX_VARIANTS_PER_FLAG {
            (
                FlagStatus::HighCardinality,
                Some(format!("{} variants: more than a flag has ({MAX_VARIANTS_PER_FLAG}); it looks like a value and is not compared", flag.variants.len())),
            )
        } else if exposed == 0 || (affected < MIN_AFFECTED_SESSIONS && affected_any >= MIN_AFFECTED_SESSIONS) {
            (
                FlagStatus::ExposureUnknown,
                Some(format!(
                    "{affected_any} affected session(s) reported this flag, {affected} of them in a session event: how many sessions WITHOUT the error had each variant is not known"
                )),
            )
        } else if affected < MIN_AFFECTED_SESSIONS {
            (FlagStatus::InsufficientData, Some(format!("{affected} affected session(s) report this flag; at least {MIN_AFFECTED_SESSIONS} are needed")))
        } else if with_exposure < 2 {
            (FlagStatus::SingleVariant, Some("every session that reports this flag has the same variant: there is nothing to compare it with".to_string()))
        } else {
            (FlagStatus::Tested, None)
        };

        let mut variants = Vec::with_capacity(flag.variants.len());
        let mut any_tested = false;
        for (vi, v) in flag.variants.iter().enumerate() {
            let n = exposed_of(v);
            let (other_affected, other_exposed) = (affected - v.affected, exposed - n);
            let (r, other_r) = (rate(v.affected, n), rate(other_affected, other_exposed));
            let rate_ratio = match (r, other_r) {
                (Some(a), Some(b)) if b > 0.0 => Some(a / b),
                _ => None,
            };
            let mut out = VariantResult {
                variant: v.variant.clone(),
                verdict: Verdict::NotTested,
                reason: None,
                affected_sessions: v.affected,
                exposed_sessions: n,
                other_affected_sessions: other_affected,
                other_exposed_sessions: other_exposed,
                affected_sessions_reported: v.affected_any,
                rate: r,
                other_rate: other_r,
                rate_ratio,
                p_value: None,
                p_threshold: None,
            };
            if status != FlagStatus::Tested {
                out.reason = Some("flag not compared");
            } else if n < MIN_EXPOSED_SESSIONS {
                out.reason = Some("fewer than the minimum sessions had this variant");
            } else if other_exposed < MIN_EXPOSED_SESSIONS {
                out.reason = Some("fewer than the minimum sessions had another variant");
            } else {
                let p = split_p_value(v.affected, other_affected, n, other_exposed);
                out.p_value = Some(p);
                family.push((fi, vi, p));
                any_tested = true;
            }
            variants.push(out);
        }
        let (status, reason) = if status == FlagStatus::Tested && !any_tested {
            (FlagStatus::InsufficientData, Some(format!("no variant has {MIN_EXPOSED_SESSIONS} sessions on both sides of the comparison")))
        } else {
            (status, reason)
        };
        results.push(FlagResult {
            flag: flag.key.clone(),
            status,
            reason,
            affected_sessions: affected,
            exposed_sessions: exposed,
            affected_sessions_reported: affected_any,
            variants,
        });
    }

    // Holm–Bonferroni: smallest p against α/m, the next against α/(m−1), …; stop at the first
    // that fails. Everything after it is not significant, whatever its own p.
    let m = family.len();
    family.sort_by(|a, b| a.2.total_cmp(&b.2).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1)));
    let mut rejecting = true;
    for (rank, (fi, vi, p)) in family.iter().enumerate() {
        let threshold = ALPHA / (m - rank) as f64;
        let v = &mut results[*fi].variants[*vi];
        v.p_threshold = Some(threshold);
        rejecting = rejecting && *p <= threshold;
        v.verdict = if !rejecting || v.affected_sessions < MIN_AFFECTED_SESSIONS {
            Verdict::NotAssociated
        } else if v.other_affected_sessions == 0 {
            Verdict::Only
        } else if v.rate_ratio.is_some_and(|r| r >= MIN_RATE_RATIO) {
            Verdict::Mostly
        } else {
            Verdict::NotAssociated
        };
    }
    Evaluation { flags: results, comparisons: m }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag(key: &str, variants: &[(&str, i64, i64)]) -> FlagCounts {
        FlagCounts {
            key: key.into(),
            variants: variants.iter().map(|(v, a, n)| VariantCounts { variant: (*v).into(), affected: *a, exposed: *n, affected_any: *a }).collect(),
        }
    }

    fn verdicts(e: &Evaluation) -> Vec<(String, String, Verdict)> {
        e.flags.iter().flat_map(|f| f.variants.iter().map(move |v| (f.flag.clone(), v.variant.clone(), v.verdict))).collect()
    }

    #[test]
    fn only_and_mostly_need_volume_significance_and_effect() {
        // All 12 affected sessions had `on`; 60 sessions had `off` and none of them failed.
        let e = evaluate(&[flag("checkout_v2", &[("on", 12, 40), ("off", 0, 60)])]);
        assert_eq!(e.comparisons, 2);
        let on = &e.flags[0].variants[0];
        assert_eq!((on.verdict, on.other_affected_sessions, on.other_exposed_sessions), (Verdict::Only, 0, 60));
        assert!(on.p_value.unwrap() < 1e-4 && on.rate_ratio.is_none());
        assert_eq!(e.flags[0].variants[1].verdict, Verdict::NotAssociated);

        // 20 of 24 with `b`, at a quarter of the exposure: mostly.
        let e = evaluate(&[flag("pricing", &[("a", 4, 300), ("b", 20, 100)])]);
        let b = &e.flags[0].variants[1];
        assert_eq!(b.verdict, Verdict::Mostly);
        assert!((b.rate_ratio.unwrap() - 15.0).abs() < 1e-9);
        assert_eq!(e.flags[0].variants[0].verdict, Verdict::NotAssociated);

        // Proportional to exposure: nothing.
        let e = evaluate(&[flag("pricing", &[("a", 15, 300), ("b", 5, 100)])]);
        assert!(verdicts(&e).iter().all(|v| v.2 == Verdict::NotAssociated));

        // Significant but small (1.5×): not worth naming.
        let e = evaluate(&[flag("layout", &[("a", 600, 20_000), ("b", 900, 20_000)])]);
        let b = &e.flags[0].variants[1];
        assert!(b.p_value.unwrap() < 1e-6 && b.verdict == Verdict::NotAssociated);
    }

    #[test]
    fn insufficient_data_is_an_answer_not_a_guess() {
        // 4 affected sessions: below the floor, even though all of them had `on`.
        let e = evaluate(&[flag("f", &[("on", 4, 40), ("off", 0, 60)])]);
        assert_eq!((e.flags[0].status, e.comparisons), (FlagStatus::InsufficientData, 0));
        assert!(e.flags[0].variants.iter().all(|v| v.verdict == Verdict::NotTested && v.p_value.is_none()));

        // Enough affected, but only 12 sessions ever had the other variant.
        let e = evaluate(&[flag("f", &[("on", 9, 40), ("off", 0, 12)])]);
        assert_eq!(e.flags[0].status, FlagStatus::InsufficientData);
        assert_eq!(e.flags[0].variants[0].reason, Some("fewer than the minimum sessions had another variant"));
        assert_eq!(e.flags[0].variants[1].reason, Some("fewer than the minimum sessions had this variant"));

        // One variant only.
        let e = evaluate(&[flag("f", &[("on", 9, 400)])]);
        assert_eq!(e.flags[0].status, FlagStatus::SingleVariant);

        // A value, not a flag.
        let many: Vec<(String, i64, i64)> = (0..25).map(|i| (format!("v{i}"), 1, 40)).collect();
        let many: Vec<(&str, i64, i64)> = many.iter().map(|(v, a, n)| (v.as_str(), *a, *n)).collect();
        assert_eq!(evaluate(&[flag("price", &many)]).flags[0].status, FlagStatus::HighCardinality);
    }

    #[test]
    fn flags_reported_only_with_errors_have_unknown_exposure() {
        // 9 affected sessions reported `on` — on the error event only. No session declared anything.
        let undeclared = FlagCounts { key: "f".into(), variants: vec![VariantCounts { variant: "on".into(), affected: 0, exposed: 0, affected_any: 9 }] };
        let e = evaluate(&[undeclared]);
        assert_eq!((e.flags[0].status, e.comparisons), (FlagStatus::ExposureUnknown, 0));
        assert!(e.flags[0].reason.as_deref().unwrap().contains("not known"));
        assert_eq!(e.flags[0].variants[0].affected_sessions_reported, 9);

        // Mixed fleet: 2 affected sessions declared, 30 did not. The 2 are not a sample of the 32.
        let mixed = FlagCounts {
            key: "f".into(),
            variants: vec![
                VariantCounts { variant: "on".into(), affected: 2, exposed: 50, affected_any: 30 },
                VariantCounts { variant: "off".into(), affected: 0, exposed: 50, affected_any: 2 },
            ],
        };
        assert_eq!(evaluate(&[mixed]).flags[0].status, FlagStatus::ExposureUnknown);
    }

    #[test]
    fn exposure_is_never_below_the_affected_count() {
        // The exposure day of an affected session can fall outside the window that was summed.
        let e = evaluate(&[flag("f", &[("on", 12, 3), ("off", 0, 60)])]);
        assert_eq!(e.flags[0].variants[0].exposed_sessions, 12);
        assert_eq!(e.flags[0].variants[0].rate, Some(1.0));
    }

    #[test]
    fn holm_stops_at_the_first_comparison_that_fails() {
        // One real association among many flags keeps its verdict; a borderline one (p ≈ 0.004,
        // significant alone at 0.01) does not survive 41 other comparisons.
        let mut flags = vec![flag("real", &[("on", 30, 100), ("off", 2, 100)]), flag("borderline", &[("on", 15, 100), ("off", 3, 100)])];
        for i in 0..20 {
            flags.push(flag(&format!("noise_{i}"), &[("a", 10, 100), ("b", 10, 100)]));
        }
        let e = evaluate(&flags);
        assert_eq!(e.comparisons, 44);
        assert_eq!(e.flags[0].variants[0].verdict, Verdict::Mostly);
        let borderline = &e.flags[1].variants[0];
        assert!(borderline.p_value.unwrap() < ALPHA && borderline.p_value.unwrap() > borderline.p_threshold.unwrap());
        assert_eq!(borderline.verdict, Verdict::NotAssociated);
        // Alone, the same counts are named.
        assert_eq!(evaluate(&flags[1..2]).flags[0].variants[0].verdict, Verdict::Mostly);
    }

    /// xorshift64*: a fixed stream, so the test is the same on every machine.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn unit(&mut self) -> f64 {
            (self.next() >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    #[test]
    fn false_positive_control_with_many_unrelated_flags() {
        // 400 issues. Each: 600 sessions, 30 flags assigned independently of the error (2 or 3
        // variants, uneven splits), 5 % of sessions affected. No flag matters, so any finding is
        // a false positive; the family-wise level promises at most 1 % of issues with one.
        let mut rng = Rng(0x00C0_FFEE_D15E_A5E5);
        let (issues, sessions, flag_count) = (400, 600, 30);
        let mut issues_with_finding = 0;
        let mut comparisons = 0;
        for _ in 0..issues {
            let affected: Vec<bool> = (0..sessions).map(|_| rng.unit() < 0.05).collect();
            let mut flags = Vec::new();
            for f in 0..flag_count {
                let variants = 2 + (f % 2);
                let skew = 0.2 + 0.6 * rng.unit();
                let mut counts = vec![(0i64, 0i64); variants];
                for a in &affected {
                    let u = rng.unit();
                    let v = if u < skew { 0 } else { 1 + ((u - skew) / (1.0 - skew) * (variants - 1) as f64) as usize };
                    let v = v.min(variants - 1);
                    counts[v].1 += 1;
                    counts[v].0 += i64::from(*a);
                }
                flags.push(FlagCounts {
                    key: format!("flag_{f}"),
                    variants: counts
                        .iter()
                        .enumerate()
                        .map(|(i, (a, n))| VariantCounts { variant: format!("v{i}"), affected: *a, exposed: *n, affected_any: *a })
                        .collect(),
                });
            }
            let e = evaluate(&flags);
            comparisons += e.comparisons;
            if e.flags.iter().any(|f| f.variants.iter().any(|v| matches!(v.verdict, Verdict::Only | Verdict::Mostly))) {
                issues_with_finding += 1;
            }
        }
        assert!(comparisons > issues * flag_count, "the simulation must actually compare: {comparisons}");
        // Expected ≤ 4 of 400 at α = 0.01; the test is conservative and the effect floor removes more.
        assert!(issues_with_finding <= 4, "{issues_with_finding} of {issues} issues named an unrelated flag");

        // The same test is not blind: plant one real effect among the 30 flags and it is found.
        let mut found = 0;
        for _ in 0..50 {
            let mut flags = Vec::new();
            for f in 0..flag_count {
                let (mut on, mut off) = ((0i64, 0i64), (0i64, 0i64));
                for _ in 0..sessions {
                    let is_on = rng.unit() < 0.4;
                    // flag_0 = on fails 12 % of the time, everything else 1 %.
                    let p = if f == 0 && is_on { 0.12 } else { 0.01 };
                    let hit = i64::from(rng.unit() < p);
                    if is_on {
                        on = (on.0 + hit, on.1 + 1);
                    } else {
                        off = (off.0 + hit, off.1 + 1);
                    }
                }
                flags.push(flag(&format!("flag_{f}"), &[("on", on.0, on.1), ("off", off.0, off.1)]));
            }
            let e = evaluate(&flags);
            let named: Vec<_> = verdicts(&e).into_iter().filter(|v| matches!(v.2, Verdict::Only | Verdict::Mostly)).collect();
            assert!(named.iter().all(|v| v.0 == "flag_0" && v.1 == "on"), "{named:?}");
            found += usize::from(!named.is_empty());
        }
        assert!(found >= 45, "the planted association was found in only {found} of 50 runs");
    }
}

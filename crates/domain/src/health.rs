//! Release health in one word (docs/adr/0030): what a release scope's verdicts and coverage
//! say, with the reasons. Pure rules: counts in, state out.
//!
//! The question an owner asks of a release is "did THIS release break something?". Four other
//! situations look like a regression in raw numbers and must not be called one:
//!
//! * a **general incident** (a backend outage, a provider down): the numbers got worse in the
//!   same hours for every release, or while a release that had been healthy kept running —
//!   time-aligned, not release-aligned ([`Attribution::NotReleaseSpecific`]);
//! * **telemetry loss**: SDKs dropped events or ingest refused them, so a run looks abandoned
//!   or a rate's denominator is short — a verdict that rests on missing data is not judged;
//! * **low traffic**: too few sessions to say anything, or a rollout that has not reached
//!   enough users yet;
//! * **no baseline**: nothing earlier to compare with.

use serde::Serialize;

/// Whose doing a worse finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribution {
    /// Worse than a like-with-like yardstick (a release running in the same hours, or the
    /// previous release while this one was worse from its start): this release's change.
    Release,
    /// Worse than before, but not specific to this release: other releases in the same hours
    /// are as bad, or the release itself was healthy before the rise began.
    NotReleaseSpecific,
}

impl Attribution {
    pub fn as_str(self) -> &'static str {
        match self {
            Attribution::Release => "release",
            Attribution::NotReleaseSpecific => "not_release_specific",
        }
    }
}

/// Why a worse finding is not this release's, in the words of the evidence.
pub const REASON_OWN_EARLIER_HEALTHY: &str = "own_earlier_traffic_was_healthy";
pub const REASON_CONCURRENT_AS_BAD: &str = "concurrent_releases_as_bad";

/// Attributes a worse finding. `baseline_kind` is the yardstick that decided it
/// (`concurrent | previous_release | same_release_earlier`, or `degraded_concurrent` when the
/// decisive comparison was with a regressed release in the same hours); `own_earlier_not_worse`
/// says whether the release's own traffic before the recent window was no worse than that
/// yardstick (`None` when it had too little); `concurrent_not_worse` whether the target was no
/// worse than another release in the same hours (`None` when none ran).
pub fn attribute(baseline_kind: &str, own_earlier_not_worse: Option<bool>, concurrent_not_worse: Option<bool>) -> (Attribution, Option<&'static str>) {
    if concurrent_not_worse == Some(true) {
        return (Attribution::NotReleaseSpecific, Some(REASON_CONCURRENT_AS_BAD));
    }
    match baseline_kind {
        // Same release, same code: what changed is the world around it.
        "same_release_earlier" => (Attribution::NotReleaseSpecific, Some(REASON_OWN_EARLIER_HEALTHY)),
        // The release was fine for a while after it appeared, then got worse.
        "previous_release" if own_earlier_not_worse == Some(true) => (Attribution::NotReleaseSpecific, Some(REASON_OWN_EARLIER_HEALTHY)),
        _ => (Attribution::Release, None),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    /// The release made something materially worse (an attributed signal regression, an
    /// error escalation, a fixed issue that came back, or a new issue with enough evidence).
    Regressed,
    /// Something is worse, and it is not this release's doing (outage, dependency, provider).
    Incident,
    /// Verdicts could not be made because telemetry was lost (SDK drops, ingest refusals).
    TelemetryLoss,
    /// Too little traffic (or a rollout too small) to judge anything yet.
    LowTraffic,
    /// No earlier release with enough traffic to compare with.
    NoBaseline,
    /// Judged, and nothing is worse.
    Healthy,
    /// Not evaluated yet.
    Pending,
}

impl HealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            HealthState::Regressed => "regressed",
            HealthState::Incident => "incident",
            HealthState::TelemetryLoss => "telemetry_loss",
            HealthState::LowTraffic => "low_traffic",
            HealthState::NoBaseline => "no_baseline",
            HealthState::Healthy => "healthy",
            HealthState::Pending => "pending",
        }
    }
}

/// What one release scope's evaluations found, counted.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HealthInputs {
    /// The signal evaluation ran for this scope.
    pub signals_evaluated: bool,
    /// Signal keys regressed and attributed to the release / regressed and not release-specific.
    pub signals_regressed: i64,
    pub signals_incident: i64,
    /// Keys no worse than a release that runs in the same hours and is itself in an incident.
    pub signals_shared_incident: i64,
    /// Keys with a finding (judged).
    pub signals_judged: i64,
    /// Keys without a finding for lack of traffic (`insufficient_data`, `awaiting_adoption`).
    pub signals_low_traffic: i64,
    /// Keys not judged because telemetry was lost (`unreliable_coverage`).
    pub signals_unreliable: i64,
    pub signals_no_baseline: i64,
    /// `evaluated | insufficient_data | no_baseline | pending | unreliable_coverage` (error verdicts).
    pub errors_status: String,
    /// `regressed` (recurred after a fix in this release) and `escalated` issues.
    pub errors_regressed: i64,
    pub errors_escalated: i64,
    /// `introduced` issues with at least the escalation's floor of affected units and level.
    pub errors_introduced: i64,
    /// Escalations or introductions that other releases show in the same hours.
    pub errors_not_release_specific: i64,
    /// Telemetry the release's SDKs reported dropping, and events ingest refused (quota), in
    /// the judged window; `lost_share` = lost ÷ (lost + stored), `None` when nothing was stored.
    pub sdk_dropped: i64,
    pub ingest_refused: i64,
    pub lost_share: Option<f64>,
}

/// Lost telemetry from this share on is named, whatever was judged: one event in a hundred.
pub const MATERIAL_LOSS_SHARE: f64 = 0.01;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Health {
    pub state: HealthState,
    /// Why, most important first (`signal_regressions`, `error_escalations`, …).
    pub reasons: Vec<&'static str>,
    /// One sentence for a person.
    pub summary: String,
}

pub fn health(i: &HealthInputs) -> Health {
    let mut reasons = Vec::new();
    let regressed = i.signals_regressed + i.errors_regressed + i.errors_escalated + i.errors_introduced;
    if i.signals_regressed > 0 {
        reasons.push("signal_regressions");
    }
    if i.errors_regressed > 0 {
        reasons.push("fixed_issue_recurred");
    }
    if i.errors_escalated > 0 {
        reasons.push("error_escalations");
    }
    if i.errors_introduced > 0 {
        reasons.push("new_issues");
    }
    let incident = i.signals_incident + i.signals_shared_incident + i.errors_not_release_specific;
    if incident > 0 {
        reasons.push("not_release_specific");
    }
    let material_loss = i.lost_share.is_some_and(|s| s >= MATERIAL_LOSS_SHARE);
    let lossy = i.signals_unreliable > 0 || i.errors_status == "unreliable_coverage" || material_loss;
    if i.signals_unreliable > 0 || i.errors_status == "unreliable_coverage" {
        reasons.push("verdicts_withheld_for_lost_telemetry");
    }
    if material_loss {
        reasons.push("telemetry_lost");
    }
    let judged = i.signals_judged > 0 || i.errors_status == "evaluated";
    let low = i.signals_low_traffic > 0 || i.errors_status == "insufficient_data";
    if !judged && low {
        reasons.push("too_little_traffic");
    }
    let no_baseline = i.signals_no_baseline > 0 || i.errors_status == "no_baseline";
    let (state, summary) = if regressed > 0 {
        (HealthState::Regressed, format!("This release made {regressed} thing(s) materially worse than its baseline."))
    } else if incident > 0 {
        (
            HealthState::Incident,
            format!(
                "{incident} thing(s) are worse, in the same hours for other releases too or after this release had been healthy: an incident, not this release's change."
            ),
        )
    } else if lossy {
        (
            HealthState::TelemetryLoss,
            format!(
                "Telemetry was lost ({} dropped by SDKs, {} refused by ingest): what rests on it is not judged, and nothing judged is worse.",
                i.sdk_dropped, i.ingest_refused
            ),
        )
    } else if !judged && low {
        (HealthState::LowTraffic, "Too little traffic to judge yet: no verdict either way.".to_string())
    } else if !judged && no_baseline {
        (HealthState::NoBaseline, "No earlier release with enough traffic to compare with.".to_string())
    } else if judged {
        (HealthState::Healthy, "Judged against its baseline; nothing is worse.".to_string())
    } else {
        (HealthState::Pending, "Not evaluated yet.".to_string())
    };
    Health { state, reasons, summary }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judged() -> HealthInputs {
        HealthInputs { signals_evaluated: true, signals_judged: 3, errors_status: "evaluated".into(), ..Default::default() }
    }

    #[test]
    fn a_release_specific_finding_wins_over_everything_else() {
        let i = HealthInputs { signals_regressed: 1, signals_incident: 2, signals_unreliable: 1, ..judged() };
        let h = health(&i);
        assert_eq!(h.state, HealthState::Regressed);
        assert_eq!(h.reasons, ["signal_regressions", "not_release_specific", "verdicts_withheld_for_lost_telemetry"]);
    }

    #[test]
    fn the_four_look_alikes_get_their_own_names() {
        assert_eq!(health(&HealthInputs { signals_incident: 1, ..judged() }).state, HealthState::Incident);
        assert_eq!(health(&HealthInputs { errors_not_release_specific: 1, ..judged() }).state, HealthState::Incident);
        assert_eq!(health(&HealthInputs { signals_unreliable: 1, ..judged() }).state, HealthState::TelemetryLoss);
        assert_eq!(health(&HealthInputs { sdk_dropped: 50, lost_share: Some(0.2), ..judged() }).state, HealthState::TelemetryLoss);
        let low = HealthInputs { signals_evaluated: true, signals_low_traffic: 2, errors_status: "insufficient_data".into(), ..Default::default() };
        assert_eq!(health(&low).state, HealthState::LowTraffic);
        let none = HealthInputs { signals_evaluated: true, signals_no_baseline: 2, errors_status: "no_baseline".into(), ..Default::default() };
        assert_eq!(health(&none).state, HealthState::NoBaseline);
        assert_eq!(health(&judged()).state, HealthState::Healthy);
        assert_eq!(health(&HealthInputs::default()).state, HealthState::Pending);
        // A loss below one event in a hundred is not named.
        assert_eq!(health(&HealthInputs { sdk_dropped: 1, lost_share: Some(0.001), ..judged() }).state, HealthState::Healthy);
    }

    #[test]
    fn attribution_follows_the_yardstick() {
        assert_eq!(attribute("concurrent", None, None).0, Attribution::Release);
        assert_eq!(attribute("degraded_concurrent", None, None).0, Attribution::Release);
        assert_eq!(attribute("previous_release", None, None).0, Attribution::Release);
        assert_eq!(attribute("previous_release", Some(false), None).0, Attribution::Release);
        assert_eq!(attribute("previous_release", Some(true), None), (Attribution::NotReleaseSpecific, Some(REASON_OWN_EARLIER_HEALTHY)));
        assert_eq!(attribute("same_release_earlier", None, None), (Attribution::NotReleaseSpecific, Some(REASON_OWN_EARLIER_HEALTHY)));
        assert_eq!(attribute("previous_release", None, Some(true)), (Attribution::NotReleaseSpecific, Some(REASON_CONCURRENT_AS_BAD)));
    }
}

//! Flood caps (G17, docs/adr/0034 §1): how many new issues and how many alerts the events of one
//! hour may cause, per subject (the application's user account) and per project.
//!
//! A public ingest key is in every app bundle; every distinct fingerprint used to be a new issue
//! and every new issue one delivery per matching rule (`e2e security_abuse.rs`). The caps bound
//! that amplification without losing data: over a cap, events are still stored and counted, they
//! only do not open further issues or send further alerts in that hour, and one `flood` alert
//! says what tripped.
//!
//! Stored per project in the ingest settings (`projects.settings -> 'ingest' -> 'flood'`); every
//! field is optional and an absent one takes the default below.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// New issues the events of one project may open per hour. Chosen from data (ADR 0034 §1):
/// the busiest real run measured opened 70 issues in one project in under an hour (G8 Next
/// matrix, one build: 70 cells), a deliberate crash battery 44 in 26 minutes (G6), a full-stack
/// device run 26 in 21 minutes; the measured attack opened 300 from 300 events in seconds.
pub const DEFAULT_PROJECT_NEW_ISSUES_PER_HOUR: u32 = 200;
/// Alerts (one per issue moment, delivered to every matching rule) per project and hour. Every
/// measured run above stayed at or under 70; the attack sent 300.
pub const DEFAULT_PROJECT_ALERTS_PER_HOUR: u32 = 100;
/// New issues the events of ONE subject may open per hour. The busiest single device measured
/// (the crash battery, one installation) opened 44 in 26 minutes; a person who meets more than
/// 50 distinct new failures in an hour is not an incident, it is a script.
pub const DEFAULT_SUBJECT_NEW_ISSUES_PER_HOUR: u32 = 50;
/// Alerts the events of one subject may cause per hour.
pub const DEFAULT_SUBJECT_ALERTS_PER_HOUR: u32 = 50;
/// Upper bound of every cap: larger values are a typo, not a policy.
pub const MAX_CAP: u32 = 1_000_000;

/// What a project stored. `None`: the default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloodSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_issues_per_hour: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alerts_per_hour: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_new_issues_per_hour: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_alerts_per_hour: Option<u32>,
}

/// The caps in force: stored values over the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloodCaps {
    pub new_issues_per_hour: u32,
    pub alerts_per_hour: u32,
    pub subject_new_issues_per_hour: u32,
    pub subject_alerts_per_hour: u32,
}

impl Default for FloodCaps {
    fn default() -> Self {
        FloodCaps {
            new_issues_per_hour: DEFAULT_PROJECT_NEW_ISSUES_PER_HOUR,
            alerts_per_hour: DEFAULT_PROJECT_ALERTS_PER_HOUR,
            subject_new_issues_per_hour: DEFAULT_SUBJECT_NEW_ISSUES_PER_HOUR,
            subject_alerts_per_hour: DEFAULT_SUBJECT_ALERTS_PER_HOUR,
        }
    }
}

impl FloodSettings {
    /// 0 is refused: a cap of 0 would silence every new issue of the project, which is never what
    /// a flood cap is for (the per-minute error limit exists for that).
    pub fn validate(&self) -> Result<(), String> {
        for (name, v) in [
            ("new_issues_per_hour", self.new_issues_per_hour),
            ("alerts_per_hour", self.alerts_per_hour),
            ("subject_new_issues_per_hour", self.subject_new_issues_per_hour),
            ("subject_alerts_per_hour", self.subject_alerts_per_hour),
        ] {
            if v.is_some_and(|n| n == 0 || n > MAX_CAP) {
                return Err(format!("flood.{name} must be 1..={MAX_CAP} or absent (default)"));
            }
        }
        Ok(())
    }

    pub fn caps(&self) -> FloodCaps {
        let d = FloodCaps::default();
        FloodCaps {
            new_issues_per_hour: self.new_issues_per_hour.unwrap_or(d.new_issues_per_hour),
            alerts_per_hour: self.alerts_per_hour.unwrap_or(d.alerts_per_hour),
            subject_new_issues_per_hour: self.subject_new_issues_per_hour.unwrap_or(d.subject_new_issues_per_hour),
            subject_alerts_per_hour: self.subject_alerts_per_hour.unwrap_or(d.subject_alerts_per_hour),
        }
    }
}

/// The caps of a stored ingest settings object (`projects.settings -> 'ingest'`). An unreadable
/// `flood` value falls back to the defaults: a bad settings row must not lift the caps.
pub fn caps_of_ingest_settings(ingest: Option<&Value>) -> FloodCaps {
    ingest
        .and_then(|v| v.get("flood"))
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<FloodSettings>(v.clone()).ok())
        .filter(|s| s.validate().is_ok())
        .map(|s| s.caps())
        .unwrap_or_default()
}

/// Which cap held something back. Stable names: they appear in alerts, alarms and the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cap {
    /// `new_issues_per_hour` of the project.
    ProjectNewIssues,
    /// `alerts_per_hour` of the project.
    ProjectAlerts,
    /// `subject_new_issues_per_hour` of one subject.
    SubjectNewIssues,
    /// `subject_alerts_per_hour` of one subject.
    SubjectAlerts,
}

impl Cap {
    pub fn as_str(self) -> &'static str {
        match self {
            Cap::ProjectNewIssues => "project_new_issues",
            Cap::ProjectAlerts => "project_alerts",
            Cap::SubjectNewIssues => "subject_new_issues",
            Cap::SubjectAlerts => "subject_alerts",
        }
    }

    pub fn limit(self, caps: &FloodCaps) -> u32 {
        match self {
            Cap::ProjectNewIssues => caps.new_issues_per_hour,
            Cap::ProjectAlerts => caps.alerts_per_hour,
            Cap::SubjectNewIssues => caps.subject_new_issues_per_hour,
            Cap::SubjectAlerts => caps.subject_alerts_per_hour,
        }
    }

    /// "new issues" / "alerts", for messages.
    pub fn what(self) -> &'static str {
        match self {
            Cap::ProjectNewIssues | Cap::SubjectNewIssues => "new issues",
            Cap::ProjectAlerts | Cap::SubjectAlerts => "alerts",
        }
    }

    pub fn is_subject(self) -> bool {
        matches!(self, Cap::SubjectNewIssues | Cap::SubjectAlerts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn absent_fields_take_the_defaults_and_zero_is_refused() {
        assert_eq!(caps_of_ingest_settings(None), FloodCaps::default());
        assert_eq!(caps_of_ingest_settings(Some(&json!({ "max_errors_per_minute": 5 }))), FloodCaps::default());
        let c = caps_of_ingest_settings(Some(&json!({ "flood": { "new_issues_per_hour": 7, "subject_alerts_per_hour": 2 } })));
        assert_eq!((c.new_issues_per_hour, c.alerts_per_hour, c.subject_new_issues_per_hour, c.subject_alerts_per_hour), (7, 100, 50, 2));
        assert!(FloodSettings { alerts_per_hour: Some(0), ..Default::default() }.validate().is_err());
        assert!(FloodSettings { new_issues_per_hour: Some(MAX_CAP + 1), ..Default::default() }.validate().is_err());
        // A stored value this binary cannot read keeps the defaults, never "no cap".
        assert_eq!(caps_of_ingest_settings(Some(&json!({ "flood": { "new_issues_per_hour": 0 } }))), FloodCaps::default());
        assert_eq!(caps_of_ingest_settings(Some(&json!({ "flood": { "typo": 1 } }))), FloodCaps::default());
    }

    #[test]
    fn the_defaults_stay_above_every_measured_run_and_below_the_measured_attack() {
        // ADR 0034 §1: busiest measured project hour 70 new issues (G8), busiest device 44 (G6);
        // the attack: 300 distinct fingerprints from one public key in seconds.
        let d = FloodCaps::default();
        assert!(d.new_issues_per_hour > 70 && d.new_issues_per_hour < 300);
        assert!(d.alerts_per_hour > 70 && d.alerts_per_hour < 300);
        assert!(d.subject_new_issues_per_hour > 44 && d.subject_alerts_per_hour > 44);
    }
}

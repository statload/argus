//! Noise and budget controls (docs/adr/0041): the bodies of the control routes, their
//! validation, and the pure rules the server and the worker apply. No I/O.

use chrono::{DateTime, NaiveTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::scrub::{ScrubStats, scrub_text};
use crate::wire::EventKind;

/// Longest mute reason kept (characters, after scrubbing).
pub const MAX_REASON_CHARS: usize = 200;
pub const MAX_MORE_PEOPLE: i32 = 10_000_000;
pub const MAX_KEEP_PER_HOUR: i32 = 100_000;
pub const MIN_DIGEST_MINUTES: i32 = 5;
pub const MAX_DIGEST_MINUTES: i32 = 1440;
pub const MAX_BUDGET_EVENTS: u64 = 1_000_000_000_000;
/// Issues a digest message lists by name; the rest are counted.
pub const DIGEST_ISSUES: usize = 20;

fn refuse_unknown(body: &Value, fields: &[&str]) -> Result<(), String> {
    let obj = body.as_object().ok_or("body must be a JSON object")?;
    match obj.keys().find(|k| !fields.contains(&k.as_str())) {
        Some(unknown) => Err(format!("unknown field {unknown:?} (allowed: {})", fields.join(", "))),
        None => Ok(()),
    }
}

// ---------------------------------------------------------------------------------------------
// Mute / snooze
// ---------------------------------------------------------------------------------------------

/// `PUT …/issues/{issue}/mute`. The first condition met lifts the mute.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MuteSpec {
    #[serde(default)]
    pub until: Option<DateTime<Utc>>,
    #[serde(default)]
    pub until_regression: bool,
    #[serde(default)]
    pub until_more_people: Option<i32>,
    #[serde(default)]
    pub reason: Option<String>,
}

impl MuteSpec {
    /// Parses and checks a body; the reason is scrubbed (it is free text a person typed, and may
    /// name a customer) and bounded. `now` refuses a date already passed.
    pub fn from_body(body: &Value, now: DateTime<Utc>) -> Result<MuteSpec, String> {
        refuse_unknown(body, &["until", "until_regression", "until_more_people", "reason"])?;
        let mut spec: MuteSpec = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
        if spec.until.is_none() && !spec.until_regression && spec.until_more_people.is_none() {
            return Err(
                "say when the mute ends: until (a date), until_regression (true) or until_more_people (a number); a mute without an end is not offered".into(),
            );
        }
        if spec.until.is_some_and(|u| u <= now) {
            return Err("until must be in the future".into());
        }
        if spec.until_more_people.is_some_and(|n| !(1..=MAX_MORE_PEOPLE).contains(&n)) {
            return Err(format!("until_more_people must be 1..={MAX_MORE_PEOPLE}"));
        }
        spec.reason = spec.reason.as_deref().map(clean_reason).filter(|r| !r.is_empty());
        Ok(spec)
    }

    /// One plain sentence: when the mute ends.
    pub fn lifts_when(&self, people_at_mute: i64) -> String {
        let mut parts = Vec::new();
        if let Some(u) = self.until {
            parts.push(format!("on {} UTC", u.format("%Y-%m-%d %H:%M")));
        }
        if self.until_regression {
            parts.push("when the issue comes back after it was resolved".to_string());
        }
        if let Some(n) = self.until_more_people {
            parts.push(format!("when {n} more people are affected (it had {people_at_mute} when muted)"));
        }
        format!("Alerts for this issue are paused until the first of: {}. Its events are still stored and counted.", parts.join("; "))
    }
}

/// A mute reason as it is stored: scrubbed, control characters removed, at most 200 characters.
pub fn clean_reason(raw: &str) -> String {
    let mut stats = ScrubStats::default();
    let scrubbed = scrub_text(raw, &mut stats);
    scrubbed.chars().filter(|c| !c.is_control()).take(MAX_REASON_CHARS).collect::<String>().trim().to_string()
}

/// Why a stored mute ends now, if it does (checked by the worker on every occurrence and by its
/// periodic sweep for the date).
pub fn mute_lifted(spec: &MuteSpec, people_at_mute: i64, people_now: i64, regressed: bool, now: DateTime<Utc>) -> Option<String> {
    if spec.until.is_some_and(|u| u <= now) {
        return Some("the mute date was reached".into());
    }
    if spec.until_regression && regressed {
        return Some("the issue came back after it was resolved".into());
    }
    if let Some(n) = spec.until_more_people
        && people_now >= people_at_mute + i64::from(n)
    {
        return Some(format!("{} more people were affected", people_now - people_at_mute));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Per-issue sampling
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplingSpec {
    pub keep_per_hour: i32,
}

impl SamplingSpec {
    pub fn from_body(body: &Value) -> Result<SamplingSpec, String> {
        refuse_unknown(body, &["keep_per_hour"])?;
        let spec: SamplingSpec = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
        if !(1..=MAX_KEEP_PER_HOUR).contains(&spec.keep_per_hour) {
            return Err(format!("keep_per_hour must be 1..={MAX_KEEP_PER_HOUR}"));
        }
        Ok(spec)
    }
}

// ---------------------------------------------------------------------------------------------
// Alert digest / quiet hours
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuietHours {
    /// Local time `HH:MM` the quiet window starts.
    pub start: String,
    /// Local time `HH:MM` it ends; before `start` = over midnight.
    pub end: String,
    /// IANA time zone of the rule (`Europe/Istanbul`).
    pub timezone: String,
    /// An issue whose priority is `urgent` (ADR 0037) is sent at once even in quiet hours.
    #[serde(default)]
    pub urgent_bypass: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliverySpec {
    #[serde(default)]
    pub digest_minutes: Option<i32>,
    #[serde(default)]
    pub quiet_hours: Option<QuietHours>,
}

fn parse_hhmm(s: &str) -> Option<NaiveTime> {
    (s.len() == 5).then(|| NaiveTime::parse_from_str(s, "%H:%M").ok()).flatten()
}

impl DeliverySpec {
    pub fn from_body(body: &Value) -> Result<DeliverySpec, String> {
        refuse_unknown(body, &["digest_minutes", "quiet_hours"])?;
        if let Some(q) = body.get("quiet_hours").filter(|q| !q.is_null()) {
            refuse_unknown(q, &["start", "end", "timezone", "urgent_bypass"]).map_err(|e| format!("quiet_hours: {e}"))?;
        }
        let spec: DeliverySpec = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
        spec.validate()?;
        Ok(spec)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.digest_minutes.is_some_and(|m| !(MIN_DIGEST_MINUTES..=MAX_DIGEST_MINUTES).contains(&m)) {
            return Err(format!("digest_minutes must be {MIN_DIGEST_MINUTES}..={MAX_DIGEST_MINUTES} or null"));
        }
        if let Some(q) = &self.quiet_hours {
            let (Some(start), Some(end)) = (parse_hhmm(&q.start), parse_hhmm(&q.end)) else {
                return Err("quiet_hours.start and quiet_hours.end must be times like 22:00".into());
            };
            if start == end {
                return Err("quiet_hours.start and quiet_hours.end must differ".into());
            }
            if q.timezone.parse::<chrono_tz::Tz>().is_err() {
                return Err(format!("quiet_hours.timezone {:?} is not a time zone name (like Europe/Istanbul or UTC)", q.timezone));
            }
        }
        Ok(())
    }

    pub fn is_off(&self) -> bool {
        self.digest_minutes.is_none() && self.quiet_hours.is_none()
    }
}

// ---------------------------------------------------------------------------------------------
// Project event budget
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetPeriod {
    Day,
    Month,
}

impl BudgetPeriod {
    pub fn as_str(self) -> &'static str {
        match self {
            BudgetPeriod::Day => "day",
            BudgetPeriod::Month => "month",
        }
    }

    /// Start and end of the UTC calendar day / month containing `at`.
    pub fn bounds(self, at: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
        use chrono::{Datelike, Duration, NaiveDate};
        let d = at.date_naive();
        let (start, end) = match self {
            BudgetPeriod::Day => (d, d + Duration::days(1)),
            BudgetPeriod::Month => {
                let first = NaiveDate::from_ymd_opt(d.year(), d.month(), 1).unwrap_or(d);
                let next = if d.month() == 12 { NaiveDate::from_ymd_opt(d.year() + 1, 1, 1) } else { NaiveDate::from_ymd_opt(d.year(), d.month() + 1, 1) };
                (first, next.unwrap_or(first + Duration::days(31)))
            }
        };
        let utc = |n: NaiveDate| n.and_hms_opt(0, 0, 0).map(|t| t.and_utc()).unwrap_or(at);
        (utc(start), utc(end))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventBudget {
    pub period: BudgetPeriod,
    pub max_events: u64,
}

impl EventBudget {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_BUDGET_EVENTS).contains(&self.max_events) {
            return Err(format!("event_budget.max_events must be 1..={MAX_BUDGET_EVENTS}"));
        }
        Ok(())
    }

    pub fn from_body(body: &Value) -> Result<Option<EventBudget>, String> {
        if body.is_null() {
            return Ok(None);
        }
        refuse_unknown(body, &["period", "max_events"])?;
        let b: EventBudget = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
        b.validate()?;
        Ok(Some(b))
    }

    /// What the budget does at this usage.
    pub fn stage(&self, used: u64) -> BudgetStage {
        let max = self.max_events as f64;
        let used = used as f64;
        if used >= max {
            BudgetStage::TimelineOff
        } else if used >= max * LOW_CLASS_FROM {
            BudgetStage::SheddingLow
        } else {
            BudgetStage::Normal
        }
    }
}

/// Share of the budget from which the lowest class is dropped.
pub const LOW_CLASS_FROM: f64 = 0.8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BudgetStage {
    Normal,
    /// The SDK's lowest class (`low`) is dropped.
    SheddingLow,
    /// Every timeline class (`low`, `normal`) is dropped; errors, crashes, sessions, SDK health
    /// reports and check-ins are kept.
    TimelineOff,
}

impl BudgetStage {
    pub fn as_str(self) -> &'static str {
        match self {
            BudgetStage::Normal => "normal",
            BudgetStage::SheddingLow => "shedding_low",
            BudgetStage::TimelineOff => "timeline_off",
        }
    }
}

/// The SDK's drop classes (`packages/sdk-core/src/adapters.ts` `PRIORITY`, `fit.ts` `priorityOf`;
/// wire-v1 §9 "drop priority"), lowest first. The server sheds in the same order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DropClass {
    Low = 0,
    Normal = 1,
    Error = 2,
    Crash = 3,
}

impl DropClass {
    pub fn as_str(self) -> &'static str {
        match self {
            DropClass::Low => "low",
            DropClass::Normal => "normal",
            DropClass::Error => "error",
            DropClass::Crash => "crash",
        }
    }
}

/// `priorityOf` of the SDK, on the server: crash → crash, error → error, network / navigation /
/// lifecycle / health → low, any other kind → low at level `debug`, else normal.
pub fn drop_class(kind: EventKind, level: Option<&str>) -> DropClass {
    match kind {
        EventKind::Crash => DropClass::Crash,
        EventKind::Error => DropClass::Error,
        EventKind::Network | EventKind::Navigation | EventKind::Lifecycle | EventKind::Health => DropClass::Low,
        _ if level == Some("debug") => DropClass::Low,
        _ => DropClass::Normal,
    }
}

/// Whether the budget drops an event of this class at this stage. `always_kept` covers what is
/// never dropped whatever its class: sessions (release health), SDK health reports and monitor
/// check-ins (the caller decides, as the quota does).
pub fn budget_drops(stage: BudgetStage, class: DropClass, always_kept: bool) -> bool {
    if always_kept {
        return false;
    }
    match stage {
        BudgetStage::Normal => false,
        BudgetStage::SheddingLow => class == DropClass::Low,
        BudgetStage::TimelineOff => class <= DropClass::Normal,
    }
}

/// The class table every budget answer carries.
pub fn class_table() -> Value {
    serde_json::json!([
        { "class": "low", "kinds": ["network", "navigation", "lifecycle", "health (except sdk.health and monitor check-ins)", "any event at level debug"], "dropped_from": LOW_CLASS_FROM },
        { "class": "normal", "kinds": ["domain", "span"], "dropped_from": 1.0 },
        { "class": "session", "kinds": ["session"], "dropped_from": null, "note": "kept: release health counts sessions" },
        { "class": "error", "kinds": ["error"], "dropped_from": null },
        { "class": "crash", "kinds": ["crash"], "dropped_from": null },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        "2026-11-15T10:00:00Z".parse().unwrap()
    }

    #[test]
    fn a_mute_needs_an_end_and_its_reason_is_scrubbed() {
        assert!(MuteSpec::from_body(&json!({}), now()).unwrap_err().contains("say when"));
        assert!(MuteSpec::from_body(&json!({ "until": "2026-11-14T00:00:00Z" }), now()).is_err());
        assert!(MuteSpec::from_body(&json!({ "until_more_people": 0 }), now()).is_err());
        assert!(MuteSpec::from_body(&json!({ "until_regression": true, "why": "x" }), now()).unwrap_err().contains("unknown field"));
        let long = "x".repeat(500);
        let m = MuteSpec::from_body(&json!({ "until_regression": true, "reason": format!("ask jane@example.com\u{7} {long}") }), now()).unwrap();
        let reason = m.reason.unwrap();
        assert!(!reason.contains("jane@example.com") && !reason.contains('\u{7}'), "{reason}");
        assert_eq!(reason.chars().count(), MAX_REASON_CHARS);
    }

    #[test]
    fn the_first_condition_met_lifts_a_mute() {
        let m = MuteSpec { until: Some("2026-11-16T00:00:00Z".parse().unwrap()), until_regression: true, until_more_people: Some(3), reason: None };
        assert_eq!(mute_lifted(&m, 10, 12, false, now()), None);
        assert!(mute_lifted(&m, 10, 13, false, now()).unwrap().contains("3 more people"));
        assert!(mute_lifted(&m, 10, 10, true, now()).unwrap().contains("came back"));
        assert!(mute_lifted(&m, 10, 10, false, "2026-11-16T00:00:00Z".parse().unwrap()).unwrap().contains("date"));
        assert!(m.lifts_when(10).contains("3 more people"));
    }

    #[test]
    fn delivery_settings_are_checked() {
        assert!(DeliverySpec::from_body(&json!({ "digest_minutes": 4 })).is_err());
        assert!(DeliverySpec::from_body(&json!({ "digest_minutes": 60 })).is_ok());
        let q = |start: &str, end: &str, tz: &str| json!({ "quiet_hours": { "start": start, "end": end, "timezone": tz } });
        assert!(DeliverySpec::from_body(&q("22:00", "07:00", "Europe/Istanbul")).is_ok());
        assert!(DeliverySpec::from_body(&q("22:00", "22:00", "UTC")).is_err());
        assert!(DeliverySpec::from_body(&q("7:00", "08:00", "UTC")).is_err());
        assert!(DeliverySpec::from_body(&q("22:00", "07:00", "Mars/Olympus")).unwrap_err().contains("time zone"));
        assert!(DeliverySpec::from_body(&json!({ "quiet_hours": { "start": "22:00", "end": "07:00", "timezone": "UTC", "loud": true } })).is_err());
        assert!(DeliverySpec::from_body(&json!({})).unwrap().is_off());
    }

    #[test]
    fn the_budget_sheds_the_sdk_classes_lowest_first() {
        let b = EventBudget { period: BudgetPeriod::Day, max_events: 100 };
        assert_eq!(b.stage(79), BudgetStage::Normal);
        assert_eq!(b.stage(80), BudgetStage::SheddingLow);
        assert_eq!(b.stage(100), BudgetStage::TimelineOff);
        let class = |k: EventKind, l: Option<&str>| drop_class(k, l);
        assert_eq!(class(EventKind::Network, None), DropClass::Low);
        assert_eq!(class(EventKind::Domain, Some("debug")), DropClass::Low);
        assert_eq!(class(EventKind::Domain, Some("info")), DropClass::Normal);
        assert_eq!(class(EventKind::Span, None), DropClass::Normal);
        for stage in [BudgetStage::Normal, BudgetStage::SheddingLow, BudgetStage::TimelineOff] {
            assert!(!budget_drops(stage, DropClass::Error, false) && !budget_drops(stage, DropClass::Crash, false), "errors and crashes are always kept");
            assert!(!budget_drops(stage, DropClass::Normal, true));
        }
        assert!(budget_drops(BudgetStage::SheddingLow, DropClass::Low, false) && !budget_drops(BudgetStage::SheddingLow, DropClass::Normal, false));
        assert!(budget_drops(BudgetStage::TimelineOff, DropClass::Normal, false));
        assert!(EventBudget::from_body(&json!({ "period": "week", "max_events": 5 })).is_err());
        assert!(EventBudget::from_body(&json!({ "period": "day", "max_events": 0 })).is_err());
        assert_eq!(EventBudget::from_body(&Value::Null).unwrap(), None);
        let (s, e) = BudgetPeriod::Month.bounds("2026-12-15T10:00:00Z".parse().unwrap());
        assert_eq!((s.to_rfc3339(), e.to_rfc3339()), ("2026-12-01T00:00:00+00:00".into(), "2027-01-01T00:00:00+00:00".into()));
    }
}

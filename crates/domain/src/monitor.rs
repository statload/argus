//! Scheduled-job monitors (docs/adr/0006): schedule arithmetic, the check-in wire shape and the
//! state machine. Pure and clock-free — every function takes the time it reasons about, so
//! missed / late / timeout / recovery and DST behaviour are unit-testable without a database.
//!
//! One monitor tracks ONE expectation at a time: `next_expected_at`, the earliest scheduled run
//! that has not been accounted for. A check-in accounts for it and moves it forward; the
//! evaluator reports it as missed once `grace_seconds` have passed without one.

use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use croner::Cron;
use croner::parser::{CronParser, Seconds, Year};
use serde_json::{Map, Value};

use crate::wire::Event;

/// Reserved event name: a `health` event with this name is a monitor check-in (wire-v1 §11).
pub const CHECKIN_EVENT_NAME: &str = "argus.monitor.checkin";

pub const DEFAULT_GRACE_SECONDS: i64 = 60;
pub const DEFAULT_MAX_RUNTIME_SECONDS: i64 = 1800;
pub const MAX_GRACE_SECONDS: i64 = 86_400;
pub const MAX_RUNTIME_SECONDS: i64 = 7 * 86_400;
pub const MAX_EVERY_SECONDS: i64 = 366 * 86_400;
const MAX_SLUG_LEN: usize = 100;
const MAX_CHECK_IN_ID_LEN: usize = 64;
const MAX_CRON_LEN: usize = 200;

/// `[a-z0-9][a-z0-9._-]{0,99}`: stable in URLs and safe to print in an alert title.
pub fn slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_SLUG_LEN
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
}

// ---------------------------------------------------------------------------------------------
// Schedule
// ---------------------------------------------------------------------------------------------

/// The stored form of a schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleSpec {
    /// 5-field cron (an optional leading seconds field is accepted), evaluated in an IANA zone.
    Cron { expr: String, timezone: String },
    /// Fixed interval, measured from the previous check-in rather than from the wall clock.
    Every { seconds: i64 },
}

#[derive(Debug, Clone)]
enum Compiled {
    Cron(Box<Cron>, Tz),
    Every(Duration),
}

#[derive(Debug, Clone)]
pub struct Schedule {
    spec: ScheduleSpec,
    compiled: Compiled,
}

impl Schedule {
    pub fn parse(spec: ScheduleSpec) -> Result<Schedule, String> {
        let compiled = match &spec {
            ScheduleSpec::Cron { expr, timezone } => {
                if expr.len() > MAX_CRON_LEN {
                    return Err("cron expression is too long".into());
                }
                let tz: Tz = timezone.parse().map_err(|_| format!("unknown time zone {timezone:?} (IANA name expected, e.g. Europe/Istanbul)"))?;
                let cron = CronParser::builder()
                    .seconds(Seconds::Optional)
                    .year(Year::Disallowed)
                    .build()
                    .parse(expr)
                    .map_err(|e| format!("invalid cron expression: {e}"))?;
                // `0 0 30 2 *` parses but never fires; a monitor on it would be missed forever.
                if cron.find_next_occurrence(&Utc::now().with_timezone(&tz), false).is_err() {
                    return Err("cron expression never fires".into());
                }
                Compiled::Cron(Box::new(cron), tz)
            }
            ScheduleSpec::Every { seconds } => {
                if !(1..=MAX_EVERY_SECONDS).contains(seconds) {
                    return Err(format!("every_seconds must be between 1 and {MAX_EVERY_SECONDS}"));
                }
                Compiled::Every(Duration::seconds(*seconds))
            }
        };
        Ok(Schedule { spec, compiled })
    }

    pub fn spec(&self) -> &ScheduleSpec {
        &self.spec
    }

    /// First scheduled time strictly after `t`. For an interval: one period after `t`.
    pub fn next_after(&self, t: DateTime<Utc>) -> DateTime<Utc> {
        match &self.compiled {
            Compiled::Every(period) => t + *period,
            Compiled::Cron(cron, tz) => cron
                .find_next_occurrence(&t.with_timezone(tz), false)
                .map(|d| d.with_timezone(&Utc))
                // Unreachable for a schedule that passed `parse`; never loop or panic on it.
                .unwrap_or(t + Duration::days(1)),
        }
    }

    /// The run expected after a check-in that happened at `t`.
    ///
    /// A cron job's clock and ours differ: a check-in stamped a moment BEFORE its tick must
    /// still count for that tick, or the tick would be reported missed a minute later. A
    /// check-in within the tolerance before a tick therefore accounts for it. The tolerance is
    /// bounded by the grace period, by 60 s and by a quarter of the gap to the following tick,
    /// so a run that merely finishes shortly before the next one never swallows it on a dense
    /// schedule.
    pub fn next_expected(&self, t: DateTime<Utc>, grace_seconds: i64) -> DateTime<Utc> {
        let first = self.next_after(t);
        if matches!(self.compiled, Compiled::Every(_)) {
            return first;
        }
        let second = self.next_after(first);
        let tolerance = Duration::seconds(grace_seconds.clamp(0, 60)).min((second - first) / 4);
        if first - t <= tolerance { second } else { first }
    }
}

/// Monitor settings as sent by an SDK or the API; `None` = keep the stored value / default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigInput {
    pub schedule: ScheduleSpec,
    pub grace_seconds: Option<i64>,
    pub max_runtime_seconds: Option<i64>,
}

impl ConfigInput {
    /// Parses `{cron, timezone?} | {every_seconds}` plus optional `grace_seconds` and
    /// `max_runtime_seconds`. Everything is validated here, at the edge, so a stored monitor
    /// always has a schedule that compiles.
    pub fn from_json(v: &Map<String, Value>) -> Result<ConfigInput, String> {
        let int = |key: &str, min: i64, max: i64| -> Result<Option<i64>, String> {
            match v.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(n) => n.as_i64().filter(|n| (min..=max).contains(n)).map(Some).ok_or_else(|| format!("{key} must be an integer between {min} and {max}")),
            }
        };
        let cron = v.get("cron").filter(|c| !c.is_null());
        let every = int("every_seconds", 1, MAX_EVERY_SECONDS)?;
        let schedule = match (cron, every) {
            (Some(_), Some(_)) => return Err("schedule takes either cron or every_seconds, not both".into()),
            (None, None) => return Err("schedule needs cron or every_seconds".into()),
            (Some(c), None) => {
                let expr = c.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("cron must be a non-empty string")?;
                let timezone = match v.get("timezone") {
                    None | Some(Value::Null) => "UTC",
                    Some(tz) => tz.as_str().ok_or("timezone must be a string")?,
                };
                ScheduleSpec::Cron { expr: expr.to_string(), timezone: timezone.to_string() }
            }
            (None, Some(seconds)) => {
                if v.get("timezone").is_some_and(|t| !t.is_null()) {
                    return Err("timezone only applies to cron schedules".into());
                }
                ScheduleSpec::Every { seconds }
            }
        };
        Schedule::parse(schedule.clone())?;
        Ok(ConfigInput {
            schedule,
            grace_seconds: int("grace_seconds", 0, MAX_GRACE_SECONDS)?,
            max_runtime_seconds: int("max_runtime_seconds", 1, MAX_RUNTIME_SECONDS)?,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Check-in (wire)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckInStatus {
    InProgress,
    Ok,
    Error,
}

impl CheckInStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckInStatus::InProgress => "in_progress",
            CheckInStatus::Ok => "ok",
            CheckInStatus::Error => "error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckIn {
    pub slug: String,
    pub status: CheckInStatus,
    /// Pairs the `in_progress` and the final check-in of one run.
    pub check_in_id: Option<String>,
    /// Present when the SDK declares the schedule: creates or updates the monitor.
    pub config: Option<ConfigInput>,
}

impl CheckIn {
    /// Reads `attributes` of a check-in event. `Err` is the reject detail.
    pub fn from_attributes(attrs: Option<&Map<String, Value>>) -> Result<CheckIn, String> {
        let attrs = attrs.ok_or("monitor check-in needs attributes")?;
        let slug = attrs.get("monitor").and_then(Value::as_str).filter(|s| slug_ok(s)).ok_or("attributes.monitor must match [a-z0-9][a-z0-9._-]{0,99}")?;
        let status = match attrs.get("status").and_then(Value::as_str) {
            Some("in_progress") => CheckInStatus::InProgress,
            Some("ok") => CheckInStatus::Ok,
            Some("error") => CheckInStatus::Error,
            _ => return Err("attributes.status must be in_progress|ok|error".into()),
        };
        let check_in_id = match attrs.get("check_in_id") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_str()
                    .filter(|s| !s.is_empty() && s.len() <= MAX_CHECK_IN_ID_LEN && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
                    .ok_or("attributes.check_in_id must be 1..64 chars of [A-Za-z0-9_-]")?
                    .to_string(),
            ),
        };
        let config = match attrs.get("schedule") {
            None | Some(Value::Null) => None,
            Some(Value::Object(s)) => Some(ConfigInput::from_json(s).map_err(|e| format!("attributes.schedule: {e}"))?),
            Some(_) => return Err("attributes.schedule must be an object".into()),
        };
        Ok(CheckIn { slug: slug.to_string(), status, check_in_id, config })
    }

    /// `Ok(None)`: not a check-in event.
    pub fn from_event(event: &Event) -> Result<Option<CheckIn>, String> {
        if event.kind != crate::wire::EventKind::Health || event.name.as_deref() != Some(CHECKIN_EVENT_NAME) {
            return Ok(None);
        }
        CheckIn::from_attributes(event.attributes.as_ref()).map(Some)
    }
}

// ---------------------------------------------------------------------------------------------
// State machine
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Created, no check-in yet. The first run is already expected.
    Pending,
    Ok,
    Missed,
    TimedOut,
    Failed,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Ok => "ok",
            Status::Missed => "missed",
            Status::TimedOut => "timed_out",
            Status::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Status> {
        Some(match s {
            "pending" => Status::Pending,
            "ok" => Status::Ok,
            "missed" => Status::Missed,
            "timed_out" => Status::TimedOut,
            "failed" => Status::Failed,
            _ => return None,
        })
    }

    pub fn is_bad(self) -> bool {
        matches!(self, Status::Missed | Status::TimedOut | Status::Failed)
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub schedule: Schedule,
    pub grace_seconds: i64,
    pub max_runtime_seconds: i64,
}

/// The mutable part of a monitor row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub status: Status,
    pub next_expected_at: DateTime<Utc>,
    /// Start of the run currently in flight (an `in_progress` without its final check-in).
    pub in_progress_since: Option<DateTime<Utc>>,
    pub in_progress_id: Option<String>,
    pub last_checkin_at: Option<DateTime<Utc>>,
    /// Id of the last finished run; a late `in_progress` of that run must not reopen it.
    pub last_completed_id: Option<String>,
}

impl State {
    /// State of a monitor created at `now` that has not checked in yet.
    pub fn new(cfg: &Config, now: DateTime<Utc>) -> State {
        State {
            status: Status::Pending,
            next_expected_at: cfg.schedule.next_after(now),
            in_progress_since: None,
            in_progress_id: None,
            last_checkin_at: None,
            last_completed_id: None,
        }
    }
}

/// What a check-in or an evaluation changed, as far as alerting is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    None,
    /// The check-in is older than what the monitor already knows; nothing was changed.
    Stale,
    /// Healthy → bad: opens an incident (one alert).
    Incident(Status),
    /// Already bad, another failure of the same incident: counted, not alerted again.
    StillBad(Status),
    /// Bad → ok: clears the incident.
    Recovered,
}

/// Applies a check-in that happened at `at` (client clock). `reschedule` is true when this
/// check-in changed the schedule: the old expectation no longer means anything.
pub fn apply_check_in(cfg: &Config, s: &mut State, status: CheckInStatus, check_in_id: Option<&str>, at: DateTime<Utc>, reschedule: bool) -> Transition {
    // Jobs for one batch run concurrently, and spooled events arrive late: an older check-in
    // must not undo a newer one.
    if s.last_checkin_at.is_some_and(|last| at < last) {
        return Transition::Stale;
    }
    let first = s.last_checkin_at.is_none() || reschedule;
    let advance = |s: &mut State, candidate: DateTime<Utc>| {
        s.next_expected_at = if first { candidate } else { s.next_expected_at.max(candidate) };
    };
    match status {
        CheckInStatus::InProgress => {
            if check_in_id.is_some() && check_in_id == s.last_completed_id.as_deref() {
                return Transition::Stale;
            }
            s.in_progress_since = Some(at);
            s.in_progress_id = check_in_id.map(str::to_string);
            // The run started: its tick is accounted for. Whether it succeeds is a separate question.
            advance(s, cfg.schedule.next_expected(at, cfg.grace_seconds));
            s.last_checkin_at = Some(at);
            Transition::None
        }
        CheckInStatus::Ok | CheckInStatus::Error => {
            let closes_open_run =
                s.in_progress_since.is_some() && (check_in_id.is_none() || s.in_progress_id.is_none() || check_in_id == s.in_progress_id.as_deref());
            if closes_open_run {
                s.in_progress_since = None;
                s.in_progress_id = None;
                // The tick was accounted for when the run started. Ticks that passed while it
                // ran were shadowed by it, so expect the first one after it ended — without the
                // early tolerance, which would swallow the tick right after a long run.
                advance(s, cfg.schedule.next_after(at));
            } else {
                advance(s, cfg.schedule.next_expected(at, cfg.grace_seconds));
            }
            s.last_checkin_at = Some(at);
            s.last_completed_id = check_in_id.map(str::to_string);
            let was_bad = s.status.is_bad();
            if status == CheckInStatus::Ok {
                s.status = Status::Ok;
                if was_bad { Transition::Recovered } else { Transition::None }
            } else {
                s.status = Status::Failed;
                if was_bad { Transition::StillBad(Status::Failed) } else { Transition::Incident(Status::Failed) }
            }
        }
    }
}

/// True when `evaluate` would change something at `now`; lets storage skip untouched rows.
pub fn is_due(cfg: &Config, s: &State, now: DateTime<Utc>) -> bool {
    match s.in_progress_since {
        Some(since) => now > since + Duration::seconds(cfg.max_runtime_seconds),
        None => now > s.next_expected_at + Duration::seconds(cfg.grace_seconds),
    }
}

/// Periodic evaluation at `now` (server clock).
pub fn evaluate(cfg: &Config, s: &mut State, now: DateTime<Utc>) -> Transition {
    let grace = Duration::seconds(cfg.grace_seconds);
    let kind = match s.in_progress_since {
        Some(since) if now > since + Duration::seconds(cfg.max_runtime_seconds) => {
            s.in_progress_since = None;
            s.in_progress_id = None;
            Status::TimedOut
        }
        // A run is in flight and within its budget: the ticks it overlaps are not "missed".
        Some(_) => return Transition::None,
        None if now > s.next_expected_at + grace => Status::Missed,
        None => return Transition::None,
    };
    // Report once, then wait for the next tick whose deadline is still ahead. A long outage
    // therefore yields one transition per missed run, never a backlog of them.
    s.next_expected_at = s.next_expected_at.max(cfg.schedule.next_after(now - grace));
    let was_bad = s.status.is_bad();
    s.status = kind;
    if was_bad { Transition::StillBad(kind) } else { Transition::Incident(kind) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn cron(expr: &str, tz: &str) -> Schedule {
        Schedule::parse(ScheduleSpec::Cron { expr: expr.into(), timezone: tz.into() }).unwrap()
    }

    fn cfg(schedule: Schedule, grace: i64, max_runtime: i64) -> Config {
        Config { schedule, grace_seconds: grace, max_runtime_seconds: max_runtime }
    }

    fn hourly() -> Config {
        cfg(cron("0 * * * *", "UTC"), 60, 600)
    }

    #[test]
    fn schedules_validate_at_the_edge() {
        let parse = |v: Value| ConfigInput::from_json(v.as_object().unwrap());
        assert_eq!(
            parse(json!({"cron": " 0 3 * * * ", "timezone": "Europe/Istanbul", "grace_seconds": 120})).unwrap(),
            ConfigInput {
                schedule: ScheduleSpec::Cron { expr: "0 3 * * *".into(), timezone: "Europe/Istanbul".into() },
                grace_seconds: Some(120),
                max_runtime_seconds: None
            }
        );
        assert_eq!(parse(json!({"every_seconds": 300})).unwrap().schedule, ScheduleSpec::Every { seconds: 300 });
        // BullMQ repeat patterns commonly carry a leading seconds field.
        assert!(parse(json!({"cron": "0 */5 * * * *"})).is_ok());
        for bad in [
            json!({}),
            json!({"cron": "0 3 * * *", "every_seconds": 60}),
            json!({"cron": "not a cron"}),
            json!({"cron": "0 3 * * *", "timezone": "Mars/Olympus"}),
            json!({"cron": "0 0 30 2 *"}),
            json!({"cron": "0 0 1 1 * 2030 2031"}),
            json!({"every_seconds": 0}),
            json!({"every_seconds": 60, "timezone": "UTC"}),
            json!({"every_seconds": 60, "grace_seconds": -1}),
            json!({"every_seconds": 60, "max_runtime_seconds": 0}),
            json!({"cron": 5}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn check_in_attributes_are_validated() {
        let parse = |v: Value| CheckIn::from_attributes(v.as_object());
        let c = parse(
            json!({"monitor": "nightly-report", "status": "ok", "check_in_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", "schedule": {"every_seconds": 60}}),
        )
        .unwrap();
        assert_eq!((c.slug.as_str(), c.status, c.config.is_some()), ("nightly-report", CheckInStatus::Ok, true));
        assert_eq!(parse(json!({"monitor": "a", "status": "in_progress"})).unwrap().check_in_id, None);
        for bad in [
            json!({"status": "ok"}),
            json!({"monitor": "Nightly Report", "status": "ok"}),
            json!({"monitor": "a", "status": "done"}),
            json!({"monitor": "a", "status": "ok", "check_in_id": "has space"}),
            json!({"monitor": "a", "status": "ok", "schedule": "0 3 * * *"}),
            json!({"monitor": "a", "status": "ok", "schedule": {"cron": "nope"}}),
        ] {
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
        assert!(CheckIn::from_attributes(None).is_err());
    }

    #[test]
    fn cron_runs_in_its_time_zone() {
        // Istanbul is UTC+3 all year: 09:00 on weekdays is 06:00Z. 2026-11-13 is a Friday.
        let s = cron("0 9 * * 1-5", "Europe/Istanbul");
        assert_eq!(s.next_after(t("2026-11-12T06:00:00Z")), t("2026-11-13T06:00:00Z"));
        assert_eq!(s.next_after(t("2026-11-13T06:00:00Z")), t("2026-11-16T06:00:00Z"));
        // The same expression in UTC fires three hours later.
        assert_eq!(cron("0 9 * * 1-5", "UTC").next_after(t("2026-11-12T06:00:00Z")), t("2026-11-12T09:00:00Z"));
    }

    #[test]
    fn cron_follows_dst_transitions_of_its_zone() {
        let s = cron("30 2 * * *", "Europe/Berlin");
        // Winter (CET, UTC+1): 02:30 local = 01:30Z.
        assert_eq!(s.next_after(t("2027-03-26T12:00:00Z")), t("2027-03-27T01:30:00Z"));
        // 2027-03-28: clocks jump 02:00 → 03:00, so 02:30 does not exist. The run happens at the
        // first valid instant after the gap, 03:00 CEST = 01:00Z — not 24 h after the last run.
        assert_eq!(s.next_after(t("2027-03-27T01:30:00Z")), t("2027-03-28T01:00:00Z"));
        // Summer (CEST, UTC+2): 02:30 local = 00:30Z.
        assert_eq!(s.next_after(t("2027-03-28T01:00:00Z")), t("2027-03-29T00:30:00Z"));
        // 2026-10-25: 03:00 → 02:00, so 02:30 happens twice. One run, at the first pass (00:30Z).
        assert_eq!(s.next_after(t("2026-10-24T12:00:00Z")), t("2026-10-25T00:30:00Z"));
        assert_eq!(s.next_after(t("2026-10-25T00:30:00Z")), t("2026-10-26T01:30:00Z"));
    }

    #[test]
    fn a_run_missing_at_the_dst_boundary_is_missed_at_the_shifted_time() {
        let c = cfg(cron("30 2 * * *", "Europe/Berlin"), 300, 600);
        let mut s = State::new(&c, t("2027-03-26T12:00:00Z"));
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Ok, None, t("2027-03-27T01:30:04Z"), false), Transition::None);
        assert_eq!(s.next_expected_at, t("2027-03-28T01:00:00Z"));
        // Not due at the naive "same UTC time as yesterday" minus one second past grace…
        assert_eq!(evaluate(&c, &mut s, t("2027-03-28T01:05:00Z")), Transition::None);
        // …but due right after the shifted deadline.
        assert_eq!(evaluate(&c, &mut s, t("2027-03-28T01:05:01Z")), Transition::Incident(Status::Missed));
        assert_eq!(s.next_expected_at, t("2027-03-29T00:30:00Z"));
    }

    #[test]
    fn late_within_grace_is_fine_and_past_grace_is_missed_once_per_run() {
        let c = hourly();
        let mut s = State::new(&c, t("2026-11-12T09:30:00Z"));
        assert_eq!((s.status, s.next_expected_at), (Status::Pending, t("2026-11-12T10:00:00Z")));

        // 45 s late, grace 60 s: nothing to report, and the check-in accounts for the 10:00 run.
        assert!(!is_due(&c, &s, t("2026-11-12T10:00:45Z")));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:00:45Z")), Transition::None);
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Ok, None, t("2026-11-12T10:00:45Z"), false), Transition::None);
        assert_eq!((s.status, s.next_expected_at), (Status::Ok, t("2026-11-12T11:00:00Z")));

        // The 11:00 run never checks in.
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T11:01:00Z")), Transition::None, "exactly at the deadline is not past it");
        assert!(is_due(&c, &s, t("2026-11-12T11:01:01Z")));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T11:01:01Z")), Transition::Incident(Status::Missed));
        assert_eq!((s.status, s.next_expected_at), (Status::Missed, t("2026-11-12T12:00:00Z")));
        // Evaluated again and again before the next deadline: no second report.
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T11:30:00Z")), Transition::None);
        // The 12:00 run is missed too: same incident, counted but not a new one.
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T12:02:00Z")), Transition::StillBad(Status::Missed));
        // After a long outage (worker down for hours) there is one report, not one per lost tick.
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T18:30:00Z")), Transition::StillBad(Status::Missed));
        assert_eq!(s.next_expected_at, t("2026-11-12T19:00:00Z"));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T18:31:00Z")), Transition::None);
    }

    #[test]
    fn recovery_clears_the_incident_and_error_opens_one() {
        let c = hourly();
        let mut s = State::new(&c, t("2026-11-12T09:30:00Z"));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:02:00Z")), Transition::Incident(Status::Missed));
        // A started run does not prove health; only `ok` recovers.
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::InProgress, Some("r1"), t("2026-11-12T11:00:01Z"), false), Transition::None);
        assert_eq!(s.status, Status::Missed);
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Ok, Some("r1"), t("2026-11-12T11:00:09Z"), false), Transition::Recovered);
        assert_eq!((s.status, s.in_progress_since, s.next_expected_at), (Status::Ok, None, t("2026-11-12T12:00:00Z")));
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Ok, Some("r2"), t("2026-11-12T12:00:02Z"), false), Transition::None);

        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Error, Some("r3"), t("2026-11-12T13:00:02Z"), false), Transition::Incident(Status::Failed));
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Error, Some("r4"), t("2026-11-12T14:00:02Z"), false), Transition::StillBad(Status::Failed));
        // Failing and then not running at all is still the same incident.
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T15:01:30Z")), Transition::StillBad(Status::Missed));
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Ok, Some("r5"), t("2026-11-12T16:00:02Z"), false), Transition::Recovered);
    }

    #[test]
    fn a_run_past_its_budget_times_out_once_and_a_running_job_is_not_missed() {
        // Hourly, 10 min budget.
        let c = hourly();
        let mut s = State::new(&c, t("2026-11-12T09:30:00Z"));
        apply_check_in(&c, &mut s, CheckInStatus::InProgress, Some("r1"), t("2026-11-12T10:00:02Z"), false);
        assert_eq!(s.next_expected_at, t("2026-11-12T11:00:00Z"));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:10:02Z")), Transition::None);
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:10:03Z")), Transition::Incident(Status::TimedOut));
        assert_eq!((s.status, s.in_progress_since), (Status::TimedOut, None));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:11:00Z")), Transition::None, "reported once");
        // The run finishes after all: that clears the incident.
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Ok, Some("r1"), t("2026-11-12T10:20:00Z"), false), Transition::Recovered);
        assert_eq!(s.next_expected_at, t("2026-11-12T11:00:00Z"));

        // A generous budget: a run that overlaps the next tick is neither timed out nor missed,
        // and the tick it shadowed is not demanded afterwards.
        let c = cfg(cron("0 * * * *", "UTC"), 60, 3 * 3600);
        let mut s = State::new(&c, t("2026-11-12T09:30:00Z"));
        apply_check_in(&c, &mut s, CheckInStatus::InProgress, Some("r1"), t("2026-11-12T10:00:02Z"), false);
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T11:05:00Z")), Transition::None);
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Ok, Some("r1"), t("2026-11-12T11:10:00Z"), false), Transition::None);
        assert_eq!(s.next_expected_at, t("2026-11-12T12:00:00Z"));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T11:30:00Z")), Transition::None);
    }

    #[test]
    fn clock_skew_and_reordering_do_not_raise_false_alarms() {
        let c = hourly();
        // The job's clock is 2 s behind: its 10:00 run is stamped 09:59:58. It still counts
        // for the 10:00 tick.
        let mut s = State::new(&c, t("2026-11-12T09:30:00Z"));
        apply_check_in(&c, &mut s, CheckInStatus::Ok, None, t("2026-11-12T09:59:58Z"), false);
        assert_eq!(s.next_expected_at, t("2026-11-12T11:00:00Z"));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:30:00Z")), Transition::None);

        // A paired run that ends just before the next tick must not swallow that tick.
        apply_check_in(&c, &mut s, CheckInStatus::InProgress, Some("a"), t("2026-11-12T11:00:01Z"), false);
        apply_check_in(&c, &mut s, CheckInStatus::Ok, Some("a"), t("2026-11-12T11:59:50Z"), false);
        assert_eq!(s.next_expected_at, t("2026-11-12T12:00:00Z"));

        // `ok` processed before the `in_progress` of the same run (same millisecond, parallel
        // jobs): the late in_progress must not reopen the run and time it out later.
        let mut s = State::new(&c, t("2026-11-12T09:30:00Z"));
        apply_check_in(&c, &mut s, CheckInStatus::Ok, Some("b"), t("2026-11-12T10:00:01Z"), false);
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::InProgress, Some("b"), t("2026-11-12T10:00:01Z"), false), Transition::Stale);
        assert_eq!(s.in_progress_since, None);
        // An older check-in arriving late (spooled offline) changes nothing.
        let before = s.clone();
        assert_eq!(apply_check_in(&c, &mut s, CheckInStatus::Error, Some("old"), t("2026-11-12T09:00:00Z"), false), Transition::Stale);
        assert_eq!(s, before);

        // Dense schedule: the early tolerance is capped at a quarter of the period, so a
        // check-in 20 s before the next minute still expects that minute.
        let c = cfg(cron("* * * * *", "UTC"), 60, 600);
        let mut s = State::new(&c, t("2026-11-12T09:30:10Z"));
        apply_check_in(&c, &mut s, CheckInStatus::Ok, None, t("2026-11-12T09:31:40Z"), false);
        assert_eq!(s.next_expected_at, t("2026-11-12T09:32:00Z"));
    }

    #[test]
    fn intervals_are_measured_from_the_last_check_in_and_a_new_schedule_resets_the_expectation() {
        let c = cfg(Schedule::parse(ScheduleSpec::Every { seconds: 300 }).unwrap(), 30, 600);
        let mut s = State::new(&c, t("2026-11-12T10:00:00Z"));
        assert_eq!(s.next_expected_at, t("2026-11-12T10:05:00Z"));
        apply_check_in(&c, &mut s, CheckInStatus::Ok, None, t("2026-11-12T10:03:20Z"), false);
        assert_eq!(s.next_expected_at, t("2026-11-12T10:08:20Z"));
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:08:50Z")), Transition::None);
        assert_eq!(evaluate(&c, &mut s, t("2026-11-12T10:08:51Z")), Transition::Incident(Status::Missed));

        // Daily → hourly: without the reset the monitor would keep waiting for tomorrow.
        let daily = cfg(cron("0 3 * * *", "UTC"), 60, 600);
        let mut s = State::new(&daily, t("2026-11-12T02:00:00Z"));
        apply_check_in(&daily, &mut s, CheckInStatus::Ok, None, t("2026-11-12T03:00:05Z"), false);
        assert_eq!(s.next_expected_at, t("2026-11-13T03:00:00Z"));
        let c = hourly();
        apply_check_in(&c, &mut s, CheckInStatus::Ok, None, t("2026-11-12T04:00:05Z"), true);
        assert_eq!(s.next_expected_at, t("2026-11-12T05:00:00Z"));
    }
}

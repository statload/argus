//! Issue priority (docs/adr/0037): one of four levels for every open issue, from facts Argus
//! already stores, with the reasons as data. Pure rules: facts in, level and reasons out.
//!
//! The question is the owner's: "which failures matter most, and why?". The answer must be
//! explainable in one sentence, must not flap between neighbouring levels on small changes and
//! must say where the evidence is thin instead of ranking an issue down silently. So:
//!
//! * the rule is a table ([`RULES`], [`CAPS`]), evaluated top-down, versioned ([`RULE_VERSION`])
//!   like grouping: a stored priority names the version that made it;
//! * every numeric threshold has a lower *keep* threshold ([`KEEP_FACTOR`]): an issue reaches a
//!   level on the full threshold and stays there until it falls clearly below it;
//! * a trend ("growing") is a statistical claim and only counts once it passed the two-stage
//!   gate of ADR 0030 (decided by the caller, handed in as [`Growth`]);
//! * uncertainty (a low evidence limit, errors held by a flood cap, lost telemetry, an unknown
//!   share) never lowers a level; it adds the reason `impact_may_be_larger`.

use serde_json::{Value, json};

/// Version of the rule table. A change of any threshold, rule or cap is a new version.
pub const RULE_VERSION: i32 = 1;

/// The window that counts as "now" for affected users, flows and shares.
pub const WINDOW_DAYS: i64 = 7;

/// A level is kept while the facts that earned it stay above this share of their thresholds
/// (rounded up, at least 1): reached at 5 users, kept down to 3.
pub const KEEP_FACTOR: f64 = 0.6;

/// Hours without an occurrence after which an error issue is at most `medium`, and after
/// which it is `low`. Both only grow while nothing arrives, and the next occurrence resets them,
/// so they cannot flap.
pub const QUIET_MEDIUM_HOURS: f64 = 72.0;
pub const QUIET_LOW_HOURS: f64 = 168.0;

/// An issue younger than this with a single affected user says "little data yet".
pub const LITTLE_DATA_HOURS: f64 = 24.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Low = 0,
    Medium = 1,
    High = 2,
    Urgent = 3,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Urgent, Level::High, Level::Medium, Level::Low];

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Low => "low",
            Level::Medium => "medium",
            Level::High => "high",
            Level::Urgent => "urgent",
        }
    }

    pub fn parse(s: &str) -> Option<Level> {
        Level::ALL.into_iter().find(|l| l.as_str() == s)
    }

    /// Sort key stored with the issue (higher first); `-1` is "no priority" (closed or not assessed).
    pub fn rank(self) -> i16 {
        self as i16
    }

    fn up(self) -> Level {
        match self {
            Level::Low => Level::Medium,
            Level::Medium => Level::High,
            Level::High | Level::Urgent => Level::Urgent,
        }
    }
}

/// What kind of failure an issue is.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A captured error (handled or not).
    Error,
    /// The process died: a crash, a fatal error, an ANR.
    Crash { anr: bool },
    /// A confirmed regression of a flow's failure / abandonment / error-code rate (ADR 0013, 0030).
    FlowSignal { flow: String, critical: bool },
    /// A confirmed regression of a duration (route, flow, vital).
    PerformanceSignal,
    /// A scheduled job missed or failed its check-in.
    Monitor,
    /// A dependency alert rule's threshold was crossed.
    Dependency,
}

/// Runs of one flow that an issue's errors happened in and that did not finish (failed or
/// abandoned), in the window.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowHit {
    pub flow: String,
    pub critical: bool,
    /// Distinct users (subjects; sessions when the runs name no subject) whose run did not finish.
    pub users: i64,
    pub runs: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// New in this release, confirmed (ADR 0007).
    Introduced,
    /// Much more frequent in this release than in its baseline.
    Escalated,
    /// A fixed issue came back in this release.
    Regressed,
    /// As frequent in other releases in the same period: an outage, not this release's change.
    NotReleaseSpecific,
    /// First seen in this release, not (yet) enough traffic to confirm it is new.
    FirstSeenUnconfirmed,
}

impl Verdict {
    pub fn parse(s: &str) -> Option<Verdict> {
        Some(match s {
            "introduced" => Verdict::Introduced,
            "escalated" => Verdict::Escalated,
            "regressed" => Verdict::Regressed,
            "not_release_specific" => Verdict::NotReleaseSpecific,
            "first_seen_unconfirmed" => Verdict::FirstSeenUnconfirmed,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Introduced => "introduced",
            Verdict::Escalated => "escalated",
            Verdict::Regressed => "regressed",
            Verdict::NotReleaseSpecific => "not_release_specific",
            Verdict::FirstSeenUnconfirmed => "first_seen_unconfirmed",
        }
    }
}

/// The newest release verdict of the issue.
#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseFact {
    pub release: String,
    pub platform: Option<String>,
    pub verdict: Verdict,
    /// The release is the newest one of its scope (environment + platform).
    pub latest: bool,
}

/// The fix an issue came back after.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FixRef {
    pub pr_number: Option<i64>,
    pub fixed_in_release: Option<String>,
}

/// The trend over the window, as decided by the caller with the gate of ADR 0030.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Growth {
    /// Not judged: the issue is younger than two days or too small.
    NotJudged,
    /// No rise beyond the recovery bar.
    Flat,
    /// A rise that is not overwhelming waits for later data (`verdict_candidates`).
    Candidate,
    /// The rise held on data the first look never saw, or was overwhelming.
    Confirmed,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trend {
    /// Affected units (sessions, or occurrences without sessions) in the last 24 hours.
    pub recent: i64,
    /// The same per day over the six days before.
    pub baseline_per_day: f64,
    pub growth: Growth,
}

impl Default for Trend {
    fn default() -> Self {
        Trend { recent: 0, baseline_per_day: 0.0, growth: Growth::NotJudged }
    }
}

/// What the evidence cannot show. None of it lowers a level.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Uncertainty {
    /// `argus.limits` level of the issue's evidence (ADR 0029): `low | medium | high`.
    pub evidence_limit: Option<String>,
    /// The codes of the gaps that lowered it (`lowered_by`), most limiting first.
    pub evidence_gaps: Vec<String>,
    /// Of those, the gaps of lost telemetry (dimension `telemetry_loss`: SDK drops, sampling,
    /// quota, flood caps): the ones under which counts can be too low.
    pub loss_gaps: Vec<String>,
    /// Evidence of the issue was received in an hour in which a flood cap (ADR 0034) held errors:
    /// some of them may be this failure under a fingerprint that has no issue yet.
    pub flood_held: bool,
    /// A release scope of the issue lost telemetry (ADR 0030 `telemetry_loss`).
    pub telemetry_loss: Option<String>,
    /// Grouped from unsymbolicated frames: unrelated errors may share it.
    pub provisional: bool,
}

/// Which count `users` is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserBasis {
    /// Distinct subjects (the app's user ids).
    Subjects,
    /// Distinct sessions: the events name no subject.
    Sessions,
    /// Occurrences: no session either (a backend).
    Occurrences,
}

impl UserBasis {
    fn noun(self, n: i64) -> &'static str {
        match (self, n == 1) {
            (UserBasis::Subjects, true) => "user",
            (UserBasis::Subjects, false) => "users",
            (UserBasis::Sessions, true) => "session",
            (UserBasis::Sessions, false) => "sessions",
            (UserBasis::Occurrences, true) => "occurrence",
            (UserBasis::Occurrences, false) => "occurrences",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            UserBasis::Subjects => "subjects",
            UserBasis::Sessions => "sessions",
            UserBasis::Occurrences => "occurrences",
        }
    }
}

/// Everything the rule reads about one open issue.
#[derive(Debug, Clone, PartialEq)]
pub struct Inputs {
    pub kind: Kind,
    pub platform: Option<String>,
    /// Level `warning`, `info` or `debug`: an expected or handled condition the app reports.
    pub expected: bool,
    /// The issue was resolved and came back (state `regressed`).
    pub regressed: bool,
    pub fix: Option<FixRef>,
    /// Affected users in the window, on `basis`.
    pub users: i64,
    pub basis: UserBasis,
    pub sessions: i64,
    pub occurrences: i64,
    /// Active users of the platform in the window (subjects; sessions on that basis). `None`
    /// when unknown (no sessions reported): no share can be stated.
    pub active_users: Option<i64>,
    pub flows: Vec<FlowHit>,
    pub release: Option<ReleaseFact>,
    pub hours_since_last_seen: f64,
    pub hours_since_first_seen: f64,
    pub trend: Trend,
    pub uncertainty: Uncertainty,
}

impl Inputs {
    /// A minimal open error issue (tests and fresh issues build on it).
    pub fn error() -> Inputs {
        Inputs {
            kind: Kind::Error,
            platform: None,
            expected: false,
            regressed: false,
            fix: None,
            users: 1,
            basis: UserBasis::Subjects,
            sessions: 1,
            occurrences: 1,
            active_users: None,
            flows: Vec::new(),
            release: None,
            hours_since_last_seen: 0.0,
            hours_since_first_seen: 0.0,
            trend: Trend::default(),
            uncertainty: Uncertainty::default(),
        }
    }

    fn share(&self) -> Option<f64> {
        self.active_users.filter(|a| *a > 0 && self.basis != UserBasis::Occurrences).map(|a| self.users as f64 / a as f64)
    }

    fn is_crash(&self) -> bool {
        matches!(self.kind, Kind::Crash { .. })
    }

    fn is_error_like(&self) -> bool {
        matches!(self.kind, Kind::Error | Kind::Crash { .. })
    }

    fn worst_flow(&self, critical_only: bool) -> Option<&FlowHit> {
        self.flows.iter().filter(|f| !critical_only || f.critical).max_by_key(|f| (f.users, f.runs))
    }
}

/// One condition of a rule. Numeric ones are lowered by [`KEEP_FACTOR`] when the rule's level
/// is not above the issue's previous level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cond {
    /// Not an expected / handled condition (level error or fatal).
    Unexpected,
    /// The process died.
    Crash,
    /// Runs of a critical flow did not finish for at least n users.
    CriticalFlowUsers(i64),
    /// Runs of any flow did not finish for at least n users.
    FlowUsers(i64),
    /// At least n affected in the window, on any basis (users, sessions, or occurrences).
    Users(i64),
    /// At least n people affected: users or sessions, not occurrences (a backend's count of
    /// occurrences says nothing about how many people it hit).
    People(i64),
    /// At least this share of the platform's active users, and at least n users.
    Share(f64, i64),
    /// Introduced or escalated in the newest release of its scope.
    NewInLatestRelease,
    /// Came back after being resolved.
    RegressedAfterFix,
    /// A confirmed flow regression; `true`: of a critical flow.
    FlowSignal(bool),
    PerformanceSignal,
    Monitor,
    Dependency,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rule {
    pub id: &'static str,
    pub level: Level,
    /// Every condition must hold.
    pub all: &'static [Cond],
}

use Cond::*;

/// The rule table, highest level first. The first rule whose conditions hold decides; a level is
/// never decided by a sum of points.
pub const RULES: &[Rule] = &[
    // -- urgent: people cannot do what the app is for, or the app dies for many.
    Rule { id: "critical_flow_broken", level: Level::Urgent, all: &[Unexpected, CriticalFlowUsers(5)] },
    Rule { id: "critical_flow_regressed", level: Level::Urgent, all: &[FlowSignal(true)] },
    Rule { id: "crash_after_release", level: Level::Urgent, all: &[Crash, NewInLatestRelease, People(3)] },
    Rule { id: "crash_after_fix", level: Level::Urgent, all: &[Crash, RegressedAfterFix, People(3)] },
    Rule { id: "crash_widespread", level: Level::Urgent, all: &[Crash, Share(0.01, 5)] },
    // A quarter of the platform's active users, at least 20 people, even with no tracked flow.
    Rule { id: "widespread", level: Level::Urgent, all: &[Unexpected, Share(0.25, 20)] },
    // -- high: someone should look today.
    Rule { id: "critical_flow_hit", level: Level::High, all: &[Unexpected, CriticalFlowUsers(1)] },
    Rule { id: "flow_broken", level: Level::High, all: &[Unexpected, FlowUsers(5)] },
    Rule { id: "flow_regressed", level: Level::High, all: &[FlowSignal(false)] },
    Rule { id: "crash", level: Level::High, all: &[Crash] },
    Rule { id: "regressed_after_fix", level: Level::High, all: &[Unexpected, RegressedAfterFix] },
    // Five affected units: what release health needs before a new issue makes a release
    // `regressed` (ADR 0030 §2); fewer is a medium "new in release" below.
    Rule { id: "new_in_release", level: Level::High, all: &[Unexpected, NewInLatestRelease, Users(5)] },
    Rule { id: "many_users", level: Level::High, all: &[Unexpected, Share(0.01, 5)] },
    Rule { id: "many_users_no_share", level: Level::High, all: &[Unexpected, People(50)] },
    Rule { id: "monitor_failing", level: Level::High, all: &[Monitor] },
    Rule { id: "dependency_failing", level: Level::High, all: &[Dependency] },
    // -- medium: real, recurring, worth a slot this week.
    Rule { id: "flow_hit", level: Level::Medium, all: &[Unexpected, FlowUsers(1)] },
    Rule { id: "new_in_release_few", level: Level::Medium, all: &[Unexpected, NewInLatestRelease] },
    Rule { id: "recurring", level: Level::Medium, all: &[Unexpected, Users(2)] },
    Rule { id: "performance_regressed", level: Level::Medium, all: &[PerformanceSignal] },
    Rule { id: "expected_widespread", level: Level::Medium, all: &[People(10)] },
];

/// Applied after the rules, in this order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cap {
    pub id: &'static str,
    pub max: Level,
}

pub const CAPS: &[Cap] = &[
    // An expected / handled condition (warning, info) is never more than medium: the app said so.
    Cap { id: "expected", max: Level::Medium },
    // Error issues quiet for 3 days are at most medium, for 7 days low.
    Cap { id: "quiet_3_days", max: Level::Medium },
    Cap { id: "quiet_7_days", max: Level::Low },
];

/// One reason, as data: a stable `code`, a sentence for people, the numbers behind it.
#[derive(Debug, Clone, PartialEq)]
pub struct Reason {
    pub code: &'static str,
    pub text: String,
    pub value: Value,
}

impl Reason {
    pub fn to_json(&self) -> Value {
        json!({ "code": self.code, "text": self.text, "value": self.value })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Assessment {
    pub level: Level,
    /// The rule (or cap) that decided the level; `default` when no rule matched.
    pub rule: &'static str,
    /// The deciding reason first, then the supporting facts, then what is uncertain.
    pub reasons: Vec<Reason>,
    /// One sentence: why the issue is where it is.
    pub summary: String,
    /// The evidence may understate the impact (see `impact_may_be_larger`).
    pub uncertain: bool,
}

impl Assessment {
    pub fn reasons_json(&self) -> Value {
        Value::Array(self.reasons.iter().map(Reason::to_json).collect())
    }
}

fn keep(threshold: i64, keeping: bool) -> i64 {
    if keeping { ((threshold as f64 * KEEP_FACTOR).ceil() as i64).max(1) } else { threshold }
}

fn holds(c: Cond, i: &Inputs, keeping: bool) -> bool {
    match c {
        Unexpected => !i.expected,
        Crash => i.is_crash(),
        CriticalFlowUsers(n) => i.worst_flow(true).is_some_and(|f| f.users >= keep(n, keeping)),
        FlowUsers(n) => i.worst_flow(false).is_some_and(|f| f.users >= keep(n, keeping)),
        Users(n) => i.is_error_like() && i.users >= keep(n, keeping),
        People(n) => i.is_error_like() && i.basis != UserBasis::Occurrences && i.users >= keep(n, keeping),
        Share(s, n) => {
            let s = if keeping { s * KEEP_FACTOR } else { s };
            i.is_error_like() && i.users >= keep(n, keeping) && i.share().is_some_and(|share| share >= s)
        }
        NewInLatestRelease => i.release.as_ref().is_some_and(|r| r.latest && matches!(r.verdict, Verdict::Introduced | Verdict::Escalated)),
        RegressedAfterFix => i.regressed,
        FlowSignal(critical) => matches!(&i.kind, Kind::FlowSignal { critical: c, .. } if *c == critical),
        PerformanceSignal => i.kind == Kind::PerformanceSignal,
        Monitor => i.kind == Kind::Monitor,
        Dependency => i.kind == Kind::Dependency,
    }
}

fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn users_text(i: &Inputs, n: i64) -> String {
    format!("{n} {}", i.basis.noun(n))
}

fn since_release(i: &Inputs) -> String {
    match &i.release {
        Some(r) if matches!(r.verdict, Verdict::Introduced | Verdict::Escalated | Verdict::Regressed | Verdict::FirstSeenUnconfirmed) => {
            format!(" since release {}", r.release)
        }
        _ => format!(" in the last {WINDOW_DAYS} days"),
    }
}

fn platform_text(i: &Inputs) -> String {
    i.platform.as_deref().filter(|p| !p.is_empty()).map(|p| format!(" on {}", platform_name(p))).unwrap_or_default()
}

/// Display name of a platform tag.
pub fn platform_name(p: &str) -> String {
    match p {
        "ios" => "iOS".into(),
        "android" => "Android".into(),
        "web" | "javascript" => "the web".into(),
        "node" => "the server".into(),
        "react-native" => "mobile".into(),
        other => other.to_string(),
    }
}

fn crash_word(i: &Inputs) -> &'static str {
    match i.kind {
        Kind::Crash { anr: true } => "freeze (ANR)",
        _ => "crash",
    }
}

fn fix_text(fix: Option<&FixRef>) -> String {
    match fix {
        Some(FixRef { pr_number: Some(n), .. }) => format!("fix #{n}"),
        Some(FixRef { fixed_in_release: Some(r), .. }) => format!("the fix in {r}"),
        _ => "being resolved".into(),
    }
}

/// The sentence of the deciding rule.
fn rule_text(rule: &str, i: &Inputs) -> String {
    let flow = |critical| i.worst_flow(critical).map(|f| (users_text(i, f.users), f.flow.clone(), f.critical));
    match rule {
        "critical_flow_broken" | "critical_flow_hit" | "flow_broken" | "flow_hit" => {
            let (u, name, critical) = flow(rule.starts_with("critical")).unwrap_or_default();
            format!("{u} could not finish {name}{}{}", if critical { " (a critical flow)" } else { "" }, since_release(i))
        }
        "critical_flow_regressed" | "flow_regressed" => match &i.kind {
            Kind::FlowSignal { flow, critical } => {
                format!("{flow}{} fails or is abandoned more often than before{}", if *critical { " (a critical flow)" } else { "" }, since_release(i))
            }
            _ => "a flow got worse".into(),
        },
        "crash_after_release" => {
            let r = i.release.as_ref().map(|r| r.release.as_str()).unwrap_or("the newest release");
            format!("New {}{} in release {r}, {} so far", crash_word(i), platform_text(i), users_text(i, i.users))
        }
        "crash_after_fix" => format!("The {} came back after {}, {}", crash_word(i), fix_text(i.fix.as_ref()), users_text(i, i.users)),
        "crash_widespread" | "widespread" | "many_users" => {
            let pct = i.share().map(|s| format!(" ({:.1} % of active {})", s * 100.0, i.basis.noun(2))).unwrap_or_default();
            let what = if i.is_crash() { format!("The app {}es", if crash_word(i) == "crash" { "crash" } else { "freez" }) } else { "This error hits".into() };
            if i.is_crash() {
                format!("{what}{} for {}{pct}{}", platform_text(i), users_text(i, i.users), since_release(i))
            } else {
                format!("{what} {}{pct}{}", users_text(i, i.users), since_release(i))
            }
        }
        "crash" => format!("{}{} for {}{}", capitalize(crash_word(i)), platform_text(i), users_text(i, i.users), since_release(i)),
        "regressed_after_fix" => format!("Came back after {}, {}", fix_text(i.fix.as_ref()), users_text(i, i.users)),
        "new_in_release" | "new_in_release_few" => {
            let r = i.release.as_ref().map(|r| (r.release.as_str(), r.verdict)).unwrap_or(("the newest release", Verdict::Introduced));
            match r.1 {
                Verdict::Escalated => format!("Much more frequent in release {}, {}", r.0, users_text(i, i.users)),
                _ => format!("New in release {}, {}", r.0, users_text(i, i.users)),
            }
        }
        "many_users_no_share" => affected_text(i),
        "monitor_failing" => "A scheduled job missed or failed its check-in".into(),
        "dependency_failing" => "A dependency is failing or slow beyond its alert threshold".into(),
        "performance_regressed" => format!("Slower than before{}", since_release(i)),
        "recurring" | "expected_widespread" => affected_text(i),
        _ => match i.kind {
            Kind::PerformanceSignal | Kind::FlowSignal { .. } | Kind::Monitor | Kind::Dependency => "Open".into(),
            _ => affected_text(i),
        },
    }
}

/// "12 users affected in the last 7 days"; for a runtime without users or sessions (a backend
/// job) the count is of occurrences and says so.
fn affected_text(i: &Inputs) -> String {
    match i.basis {
        UserBasis::Occurrences => {
            format!("{} in the last {WINDOW_DAYS} days (no user or session ids are reported)", capitalize(&plural(i.users, "occurrence", "occurrences")))
        }
        _ => format!("{} affected in the last {WINDOW_DAYS} days", capitalize(&users_text(i, i.users))),
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The level and reasons of one issue. `previous`: the level stored by the last assessment
/// (same rule version), for the keep thresholds.
pub fn assess(i: &Inputs, previous: Option<Level>) -> Assessment {
    // 1. The rules, top-down. A rule at or below the previous level is checked with the keep
    //    thresholds, so an issue keeps its level until its facts fall clearly below it.
    let mut decided: Option<(&'static Rule, bool)> = None;
    for r in RULES {
        let keeping = previous.is_some_and(|p| r.level <= p);
        if r.all.iter().all(|c| holds(*c, i, keeping)) {
            let strict = r.all.iter().all(|c| holds(*c, i, false));
            decided = Some((r, !strict));
            break;
        }
    }
    let (mut level, mut rule, held) = match decided {
        Some((r, held)) => (r.level, r.id, held),
        None => (Level::Low, "default", false),
    };
    let mut reasons = vec![Reason { code: rule, text: rule_text(rule, i), value: rule_value(rule, i) }];
    if held && let Some(p) = previous {
        reasons.push(Reason {
            code: "held",
            text: format!("Kept at {} although the numbers dropped a little: a level is left only when they fall clearly below it", p.as_str()),
            value: json!({ "keep_factor": KEEP_FACTOR }),
        });
    }

    // 2. A confirmed rise lifts one level (not for expected conditions; caps still apply).
    match i.trend.growth {
        Growth::Confirmed if !i.expected && i.is_error_like() => {
            let lifted = level.up();
            reasons.push(Reason {
                code: "growing",
                text: format!(
                    "Growing: {} in the last 24 hours against {:.1} a day before (confirmed on later data)",
                    i.trend.recent, i.trend.baseline_per_day
                ),
                value: json!({ "recent_24h": i.trend.recent, "baseline_per_day": round1(i.trend.baseline_per_day), "lifted_from": level.as_str() }),
            });
            if lifted != level {
                level = lifted;
                rule = "growing";
            }
        }
        Growth::Candidate if i.is_error_like() => reasons.push(Reason {
            code: "growth_unconfirmed",
            text: format!(
                "May be growing ({} in the last 24 hours against {:.1} a day before); not ranked up until later data confirms it",
                i.trend.recent, i.trend.baseline_per_day
            ),
            value: json!({ "recent_24h": i.trend.recent, "baseline_per_day": round1(i.trend.baseline_per_day) }),
        }),
        _ => {}
    }

    // 3. Caps.
    let quiet = i.is_error_like() && i.hours_since_last_seen >= QUIET_MEDIUM_HOURS;
    for cap in CAPS {
        let applies = match cap.id {
            "expected" => i.expected,
            "quiet_3_days" => quiet && i.hours_since_last_seen < QUIET_LOW_HOURS,
            "quiet_7_days" => i.is_error_like() && i.hours_since_last_seen >= QUIET_LOW_HOURS,
            _ => false,
        };
        if !applies {
            continue;
        }
        let text = match cap.id {
            "expected" => "Reported by the app as expected or handled (level warning or info): at most medium".to_string(),
            _ => format!("Not seen for {}: fading", plural((i.hours_since_last_seen / 24.0).floor() as i64, "day", "days")),
        };
        reasons.push(Reason {
            code: if cap.id == "expected" { "expected" } else { "quiet" },
            text,
            value: json!({ "max": cap.max.as_str(), "hours_since_last_seen": round1(i.hours_since_last_seen) }),
        });
        if level > cap.max {
            level = cap.max;
            rule = cap.id;
        }
    }

    // 4. Supporting facts that the deciding reason did not already say.
    supporting(i, rule, &mut reasons);

    // 5. What the evidence cannot show. Never lowers the level.
    //    The evidence limit of ADR 0029 is stated as it is; counts are said to be possibly too low
    //    only when telemetry was lost (that is what can hide affected users).
    let mut why = Vec::new();
    if !i.uncertainty.loss_gaps.is_empty() {
        why.push(format!("telemetry was lost ({})", i.uncertainty.loss_gaps.join(", ")));
    }
    if i.uncertainty.flood_held {
        why.push("a flood cap held errors in the same hours".to_string());
    }
    if let Some(r) = &i.uncertainty.telemetry_loss {
        why.push(format!("release {r} lost telemetry"));
    }
    let uncertain = !why.is_empty();
    if uncertain {
        reasons.push(Reason {
            code: "impact_may_be_larger",
            text: format!("Impact may be larger than shown: {}", why.join(", ")),
            value: json!({ "loss_gaps": i.uncertainty.loss_gaps, "flood_held": i.uncertainty.flood_held, "telemetry_loss": i.uncertainty.telemetry_loss }),
        });
    }
    if let Some(level) = i.uncertainty.evidence_limit.as_deref().filter(|l| matches!(*l, "low" | "medium")) {
        let gaps = if i.uncertainty.evidence_gaps.is_empty() { String::new() } else { format!(" ({})", i.uncertainty.evidence_gaps.join(", ")) };
        let means = if level == "low" { "where in the code this fails is not known from the evidence" } else { "part of what happened was not observed" };
        reasons.push(Reason {
            code: "evidence_limit",
            text: format!("Evidence limit {level}{gaps}: {means}; the level above does not depend on it"),
            value: json!({ "level": level, "gaps": i.uncertainty.evidence_gaps }),
        });
    }
    if i.is_error_like() && i.active_users.is_none() && i.basis != UserBasis::Occurrences {
        reasons.push(Reason {
            code: "share_unknown",
            text: "The share of active users is unknown: no sessions were reported for this platform".into(),
            value: Value::Null,
        });
    }
    if i.uncertainty.provisional {
        reasons.push(Reason {
            code: "provisional",
            text: "Grouped from unsymbolicated frames: unrelated errors may be counted together until the build's symbols arrive".into(),
            value: Value::Null,
        });
    }
    if i.is_error_like() && i.users <= 1 && i.hours_since_first_seen < LITTLE_DATA_HOURS {
        reasons.push(Reason {
            code: "little_data",
            text: "First seen less than a day ago for one user: little data yet".into(),
            value: json!({ "users": i.users }),
        });
    }

    let summary = format!("{}.", reasons[0].text);
    let summary = if rule != reasons[0].code {
        // A cap or a lift decided: say both.
        let decider =
            reasons.iter().find(|r| r.code == rule || (rule.starts_with("quiet") && r.code == "quiet") || (rule == "expected" && r.code == "expected"));
        match decider {
            Some(d) => format!("{}. {}.", reasons[0].text, d.text),
            None => summary,
        }
    } else {
        summary
    };
    Assessment { level, rule, reasons, summary, uncertain }
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn rule_value(rule: &str, i: &Inputs) -> Value {
    let flow = |critical| i.worst_flow(critical).map(|f| json!({ "flow": f.flow, "critical": f.critical, "users": f.users, "runs": f.runs }));
    match rule {
        "critical_flow_broken" | "critical_flow_hit" => flow(true).unwrap_or(Value::Null),
        "flow_broken" | "flow_hit" => flow(false).unwrap_or(Value::Null),
        "critical_flow_regressed" | "flow_regressed" => match &i.kind {
            Kind::FlowSignal { flow, critical } => json!({ "flow": flow, "critical": critical }),
            _ => Value::Null,
        },
        _ => {
            json!({ "users": i.users, "basis": i.basis.as_str(), "share": i.share().map(|s| (s * 10_000.0).round() / 10_000.0), "active_users": i.active_users })
        }
    }
}

fn supporting(i: &Inputs, rule: &str, out: &mut Vec<Reason>) {
    if i.is_error_like() && !matches!(rule, "recurring" | "many_users" | "many_users_no_share" | "widespread" | "expected_widespread" | "default") {
        out.push(Reason {
            code: "users",
            text: format!(
                "{} affected in the last {WINDOW_DAYS} days ({} {}, {})",
                capitalize(&users_text(i, i.users)),
                i.sessions,
                if i.sessions == 1 { "session" } else { "sessions" },
                plural(i.occurrences, "occurrence", "occurrences")
            ),
            value: json!({ "users": i.users, "basis": i.basis.as_str(), "sessions": i.sessions, "occurrences": i.occurrences, "active_users": i.active_users,
                           "share": i.share().map(|s| (s * 10_000.0).round() / 10_000.0) }),
        });
    }
    if i.is_crash() && !rule.starts_with("crash") {
        out.push(Reason {
            code: "crash",
            text: format!("The app {}", if crash_word(i) == "crash" { "crashed" } else { "froze (ANR)" }),
            value: json!({ "anr": matches!(i.kind, Kind::Crash { anr: true }) }),
        });
    }
    if !rule.contains("flow")
        && let Some(f) = i.worst_flow(false)
    {
        out.push(Reason {
            code: "breaks_flow",
            text: format!("{} could not finish {}{}", capitalize(&users_text(i, f.users)), f.flow, if f.critical { " (a critical flow)" } else { "" }),
            value: json!({ "flow": f.flow, "critical": f.critical, "users": f.users, "runs": f.runs }),
        });
    }
    if let Some(r) = &i.release
        && !matches!(rule, "new_in_release" | "new_in_release_few" | "crash_after_release")
    {
        let text = match r.verdict {
            Verdict::Introduced => format!("New in release {}", r.release),
            Verdict::Escalated => format!("Much more frequent in release {}", r.release),
            Verdict::Regressed => format!("Came back in release {}", r.release),
            Verdict::NotReleaseSpecific => {
                format!("Not specific to release {}: other releases show it as often in the same period (an outage, not a code change)", r.release)
            }
            Verdict::FirstSeenUnconfirmed => format!("First seen in release {}; too little traffic yet to confirm it is new there", r.release),
        };
        out.push(Reason {
            code: "release",
            text,
            value: json!({ "release": r.release, "platform": r.platform, "verdict": r.verdict.as_str(), "latest": r.latest }),
        });
    }
    if i.regressed && !rule.contains("after_fix") {
        out.push(Reason { code: "regressed_after_fix", text: format!("Came back after {}", fix_text(i.fix.as_ref())), value: fix_value(i.fix.as_ref()) });
    }
}

fn fix_value(fix: Option<&FixRef>) -> Value {
    fix.map_or(Value::Null, |f| json!({ "pr_number": f.pr_number, "fixed_in_release": f.fixed_in_release }))
}

/// The rule table as data (the API's `rules` and the ADR's table).
pub fn rules_json() -> Value {
    json!({
        "version": RULE_VERSION,
        "window_days": WINDOW_DAYS,
        "keep_factor": KEEP_FACTOR,
        "rules": RULES.iter().map(|r| json!({ "id": r.id, "level": r.level.as_str(), "all": r.all.iter().map(|c| format!("{c:?}")).collect::<Vec<_>>() })).collect::<Vec<_>>(),
        "caps": CAPS.iter().map(|c| json!({ "id": c.id, "max": c.max.as_str() })).collect::<Vec<_>>(),
        "lift": "a rise confirmed by the gate of docs/adr/0030 lifts an error or crash one level",
        "uncertainty": "a low or medium evidence limit, errors held by a flood cap and lost telemetry add `impact_may_be_larger`; they never lower a level",
    })
}

// ---------------------------------------------------------------------------------------------
// The trend test
// ---------------------------------------------------------------------------------------------

/// A rise counts as material when the last 24 hours have at least this many affected units ...
pub const GROWTH_MIN_RECENT: i64 = 5;
/// ... and at least this many times the baseline's daily rate (the recovery bar of ADR 0013 is
/// 1.5×; a rise must be clearly larger to be called growth).
pub const GROWTH_RATIO: f64 = 2.0;
/// A confirmed rise stays "growing" while the last 24 hours keep this ratio (the recovery bar).
pub const GROWTH_KEEP_RATIO: f64 = 1.5;
/// The trend is judged only for issues at least this old (a baseline of whole days).
pub const GROWTH_MIN_AGE_HOURS: f64 = 48.0;

/// Whether the last 24 hours (`recent` of `recent_exposure`) are a material rise over the six
/// days before (`baseline` of `baseline_exposure`). `keeping`: the rise was confirmed before.
pub fn material_rise(recent: i64, recent_exposure: i64, baseline: i64, baseline_exposure: i64, keeping: bool) -> bool {
    if recent_exposure <= 0 || baseline_exposure <= 0 || recent < if keeping { keep(GROWTH_MIN_RECENT, true) } else { GROWTH_MIN_RECENT } {
        return false;
    }
    let ratio = if keeping { GROWTH_KEEP_RATIO } else { GROWTH_RATIO };
    let base_rate = baseline as f64 / baseline_exposure as f64;
    let rate = recent as f64 / recent_exposure as f64;
    base_rate <= 0.0 || rate >= ratio * base_rate
}

#[cfg(test)]
mod tests {
    use super::*;

    fn critical_flow(users: i64) -> Inputs {
        Inputs {
            users,
            sessions: users,
            occurrences: users,
            flows: vec![FlowHit { flow: "offer.submit".into(), critical: true, users, runs: users }],
            ..Inputs::error()
        }
    }

    #[test]
    fn a_broken_critical_flow_is_urgent_and_says_so_in_one_sentence() {
        let mut i = critical_flow(32);
        i.release = Some(ReleaseFact { release: "1.4.2".into(), platform: Some("ios".into()), verdict: Verdict::Introduced, latest: true });
        let a = assess(&i, None);
        assert_eq!(a.level, Level::Urgent);
        assert_eq!(a.rule, "critical_flow_broken");
        assert_eq!(a.summary, "32 users could not finish offer.submit (a critical flow) since release 1.4.2.");
        assert_eq!(a.reasons[0].value["users"], 32);
    }

    #[test]
    fn levels_are_kept_until_the_facts_fall_clearly_below_them() {
        // Reached at 5 users, kept at 4 and 3, left at 2.
        assert_eq!(assess(&critical_flow(4), None).level, Level::High);
        assert_eq!(assess(&critical_flow(5), None).level, Level::Urgent);
        for (users, level) in [(4, Level::Urgent), (3, Level::Urgent), (2, Level::High)] {
            let a = assess(&critical_flow(users), Some(Level::Urgent));
            assert_eq!(a.level, level, "{users} users");
            assert_eq!(a.reasons.iter().any(|r| r.code == "held"), level == Level::Urgent, "{users}");
        }
        // Adjacent counts never alternate: 4 → 5 → 4 → 5 is urgent from the first 5 on.
        let mut prev = None;
        let seen: Vec<Level> = [4, 5, 4, 5, 4]
            .iter()
            .map(|u| {
                let l = assess(&critical_flow(*u), prev).level;
                prev = Some(l);
                l
            })
            .collect();
        assert_eq!(seen, [Level::High, Level::Urgent, Level::Urgent, Level::Urgent, Level::Urgent]);
    }

    #[test]
    fn a_crash_is_high_from_the_first_user_and_urgent_after_a_release() {
        let mut i = Inputs { kind: Kind::Crash { anr: false }, platform: Some("android".into()), ..Inputs::error() };
        let a = assess(&i, None);
        assert_eq!((a.level, a.rule), (Level::High, "crash"));
        assert!(a.reasons.iter().any(|r| r.code == "little_data"));
        i.users = 3;
        i.release = Some(ReleaseFact { release: "1.4.2".into(), platform: Some("android".into()), verdict: Verdict::Introduced, latest: true });
        let a = assess(&i, None);
        assert_eq!((a.level, a.rule), (Level::Urgent, "crash_after_release"));
        assert_eq!(a.summary, "New crash on Android in release 1.4.2, 3 users so far.");
    }

    #[test]
    fn new_in_the_newest_release_needs_five_affected_to_be_high() {
        let mut i = Inputs {
            users: 1,
            release: Some(ReleaseFact { release: "worker@1.39.0".into(), platform: None, verdict: Verdict::Introduced, latest: true }),
            ..Inputs::error()
        };
        let a = assess(&i, None);
        assert_eq!((a.level, a.summary.as_str()), (Level::Medium, "New in release worker@1.39.0, 1 user."));
        i.users = 5;
        assert_eq!(assess(&i, None).level, Level::High);
        // Not the newest release any more: an older introduction is history.
        i.release.as_mut().unwrap().latest = false;
        assert_eq!(assess(&i, None).level, Level::Medium);
    }

    #[test]
    fn regressed_after_a_fix_names_the_fix() {
        let i = Inputs { regressed: true, users: 2, fix: Some(FixRef { pr_number: Some(12), fixed_in_release: Some("1.4.1".into()) }), ..Inputs::error() };
        let a = assess(&i, None);
        assert_eq!((a.level, a.summary.as_str()), (Level::High, "Came back after fix #12, 2 users."));
    }

    #[test]
    fn expected_errors_are_at_most_medium_even_in_a_critical_flow() {
        let mut i = critical_flow(40);
        i.expected = true;
        let a = assess(&i, None);
        assert_eq!(a.level, Level::Medium);
        assert!(a.reasons.iter().any(|r| r.code == "expected"));
    }

    #[test]
    fn quiet_issues_fade_and_say_why() {
        let mut i = critical_flow(40);
        i.hours_since_last_seen = 80.0;
        assert_eq!(assess(&i, None).level, Level::Medium);
        i.hours_since_last_seen = 200.0;
        let a = assess(&i, None);
        assert_eq!(a.level, Level::Low);
        assert!(a.summary.contains("Not seen for 8 days"), "{}", a.summary);
    }

    #[test]
    fn uncertainty_never_lowers_a_level_and_is_said() {
        let mut i = critical_flow(6);
        let plain = assess(&i, None);
        i.uncertainty = Uncertainty {
            evidence_limit: Some("low".into()),
            evidence_gaps: vec!["artifact_missing".into(), "sdk_spool_eviction".into()],
            loss_gaps: vec!["sdk_spool_eviction".into()],
            flood_held: true,
            telemetry_loss: Some("1.4.2".into()),
            provisional: true,
        };
        let a = assess(&i, None);
        assert_eq!(a.level, plain.level);
        assert!(a.uncertain);
        let r = a.reasons.iter().find(|r| r.code == "impact_may_be_larger").expect("said");
        assert!(r.text.starts_with("Impact may be larger than shown"), "{}", r.text);
        assert_eq!(r.value["flood_held"], true);
        assert!(r.text.contains("telemetry was lost (sdk_spool_eviction)"), "{}", r.text);
        let e = a.reasons.iter().find(|r| r.code == "evidence_limit").expect("the limit is stated");
        assert!(e.text.starts_with("Evidence limit low (artifact_missing, sdk_spool_eviction)"), "{}", e.text);
        // A low limit without lost telemetry does not claim a larger impact.
        i.uncertainty = Uncertainty { evidence_limit: Some("low".into()), evidence_gaps: vec!["artifact_missing".into()], ..Uncertainty::default() };
        let a = assess(&i, None);
        assert!(!a.uncertain && a.reasons.iter().any(|r| r.code == "evidence_limit"));
    }

    #[test]
    fn growth_lifts_one_level_only_once_confirmed() {
        let mut i = Inputs { users: 3, sessions: 3, occurrences: 9, hours_since_first_seen: 200.0, ..Inputs::error() };
        assert_eq!(assess(&i, None).level, Level::Medium);
        i.trend = Trend { recent: 9, baseline_per_day: 0.5, growth: Growth::Candidate };
        let a = assess(&i, None);
        assert_eq!(a.level, Level::Medium);
        assert!(a.reasons.iter().any(|r| r.code == "growth_unconfirmed"));
        i.trend.growth = Growth::Confirmed;
        assert_eq!(assess(&i, None).level, Level::High);
        assert!(material_rise(9, 100, 3, 600, false));
        assert!(!material_rise(4, 100, 0, 600, false), "too few in the last day");
        assert!(!material_rise(9, 100, 30, 600, false), "not twice the baseline rate");
        assert!(material_rise(8, 100, 30, 600, true), "kept at the recovery bar");
    }

    #[test]
    fn signals_monitors_and_dependencies_have_their_own_rules() {
        let flow = Inputs { kind: Kind::FlowSignal { flow: "checkout".into(), critical: true }, ..Inputs::error() };
        assert_eq!(assess(&flow, None).level, Level::Urgent);
        let flow = Inputs { kind: Kind::FlowSignal { flow: "search".into(), critical: false }, ..Inputs::error() };
        assert_eq!(assess(&flow, None).level, Level::High);
        let perf = Inputs { kind: Kind::PerformanceSignal, expected: true, ..Inputs::error() };
        assert_eq!(assess(&perf, None).level, Level::Medium);
        assert_eq!(assess(&Inputs { kind: Kind::Monitor, ..Inputs::error() }, None).level, Level::High);
        // A monitor issue does not fade: it is open while the job keeps failing.
        assert_eq!(assess(&Inputs { kind: Kind::Monitor, hours_since_last_seen: 500.0, ..Inputs::error() }, None).level, Level::High);
    }

    #[test]
    fn one_user_once_is_low_two_are_medium_and_a_share_is_stated() {
        assert_eq!(assess(&Inputs::error(), None).level, Level::Low);
        let mut i = Inputs { users: 2, sessions: 2, occurrences: 2, active_users: Some(1000), ..Inputs::error() };
        assert_eq!(assess(&i, None).level, Level::Medium);
        i.users = 12;
        let a = assess(&i, None);
        assert_eq!((a.level, a.rule), (Level::High, "many_users"));
        assert_eq!(a.summary, "This error hits 12 users (1.2 % of active users) in the last 7 days.");
        i.active_users = None;
        let a = assess(&i, None);
        assert_eq!(a.level, Level::Medium);
        assert!(a.reasons.iter().any(|r| r.code == "share_unknown"));
    }

    #[test]
    fn the_rule_table_is_ordered_highest_level_first() {
        assert!(RULES.windows(2).all(|w| w[0].level >= w[1].level));
        let ids: std::collections::HashSet<&str> = RULES.iter().map(|r| r.id).collect();
        assert_eq!(ids.len(), RULES.len(), "rule ids are unique");
        assert_eq!(rules_json()["version"], RULE_VERSION);
    }
}

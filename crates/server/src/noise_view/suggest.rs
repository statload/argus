//! The one-click suggestions of the "Noise and budget" view (docs/adr/0041, "The Noise and
//! budget view"). Pure functions: numbers in, a suggestion out, or nothing when a threshold is
//! not met. Each suggestion's `action` is one call to an existing control route and its `undo`
//! restores today's value; the text says what the numbers are and what applying does.

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

/// An alert counts as acted on when, within this many hours after it, a person set its issue
/// acknowledged or resolved or a fix attempt was reported for it.
pub const ACT_WINDOW_HOURS: i64 = 24;

/// `sample_noisy_issue`: share of the project's error events, minimum events, maximum people.
pub const NOISY_SHARE: f64 = 0.20;
pub const NOISY_MIN_EVENTS: i64 = 100;
pub const NOISY_MAX_PEOPLE: i64 = 3;
/// Events per hour the sampling suggestion keeps whole.
pub const SAMPLE_KEEP_PER_HOUR: i32 = 10;

/// `mute_ignored_issue`: judged alerts of the issue, none acted on.
pub const MUTE_MIN_IGNORED: i64 = 3;
/// The suggested mute: at most this many days, until it regresses, or until this many more people.
pub const MUTE_DAYS: i64 = 14;
pub const MUTE_MORE_PEOPLE: i64 = 5;

/// `lower_issue_sampling`: sampled at least this many times what was kept, and at least this many.
pub const FAR_OVER_RATIO: i64 = 10;
pub const FAR_OVER_MIN_SAMPLED: i64 = 1_000;

/// `raise_rule_min_priority`: judged alerts of the rule, none acted on.
pub const RULE_MIN_JUDGED: i64 = 10;

/// `digest_busy_rule`: messages sent at once and per day on average; the suggested window.
pub const DIGEST_MIN_MESSAGES: i64 = 20;
pub const DIGEST_MIN_PER_DAY: f64 = 4.0;
pub const DIGEST_MINUTES: i64 = 60;

/// `raise_event_budget` / `raise_triage_budget`: share used, and the share of the period that
/// must have passed before the pace is trusted; the new limit is the projection times this.
pub const NEAR_LIMIT: f64 = 0.8;
pub const PACE_MIN_ELAPSED: f64 = 0.1;
pub const RAISE_FACTOR: f64 = 1.25;

/// `raise_artifact_quota`: share used (the quota's own warning, ADR 0034 §3); a dismissal holds
/// until the share grew this much.
pub const ARTIFACT_NEAR: f64 = argus_domain::artifact_quota::WARN_AT_SHARE;
pub const ARTIFACT_REGROW: f64 = 0.05;

/// Rule triggers whose alerts carry an issue priority to filter by.
pub const PRIORITY_TRIGGERS: [&str; 2] = ["new_issue", "regression"];

const LEVELS: [&str; 4] = ["low", "medium", "high", "urgent"];

pub fn level_rank(level: Option<&str>) -> i64 {
    level.and_then(|l| LEVELS.iter().position(|x| *x == l)).map_or(-1, |i| i as i64)
}

/// The next stricter minimum priority, `None` when the rule already asks for `urgent`.
pub fn next_level(current: Option<&str>) -> Option<&'static str> {
    match current {
        None | Some("low") => Some("medium"),
        Some("medium") => Some("high"),
        Some("high") => Some("urgent"),
        _ => None,
    }
}

/// 1234567 → "1,234,567".
pub fn n(v: i64) -> String {
    let s = v.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if v < 0 { format!("-{out}") } else { out }
}

pub fn pct(share: f64) -> String {
    format!("{:.0} %", share * 100.0)
}

fn usd(micro: i64) -> String {
    format!("{:.2} USD", micro as f64 / 1_000_000.0)
}

fn bytes(b: i64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if b as f64 >= GIB { format!("{:.1} GB", b as f64 / GIB) } else { format!("{:.0} MB", b as f64 / MIB) }
}

/// Rounds up to two significant digits: 12 345 → 13 000.
pub fn nice_ceil(v: f64) -> u64 {
    if v <= 0.0 {
        return 1;
    }
    let digits = v.log10().floor() as i32;
    let step = 10f64.powi((digits - 1).max(0));
    ((v / step).ceil() * step) as u64
}

/// How a span reads: "in the last 7 days" or "since 2026-11-14 09:30 UTC (its last change)".
pub fn span(since: DateTime<Utc>, from: DateTime<Utc>, days: i64) -> String {
    if since <= from { format!("in the last {days} days") } else { format!("since {} UTC", since.format("%Y-%m-%d %H:%M")) }
}

fn short_title(t: &str) -> String {
    let t: String = t.chars().filter(|c| !c.is_control()).collect();
    if t.chars().count() > 80 { format!("{}…", t.chars().take(79).collect::<String>()) } else { t }
}

pub struct Target<'a> {
    pub slug: &'a str,
}

impl Target<'_> {
    fn call(&self, method: &str, rest: &str, body: Value) -> Value {
        json!({ "method": method, "path": format!("projects/{}/{rest}", self.slug), "body": body })
    }

    #[allow(clippy::too_many_arguments)]
    fn suggestion(
        &self,
        kind: &str,
        target: Value,
        text: String,
        evidence: Value,
        threshold: Value,
        since: DateTime<Utc>,
        action: Value,
        undo: Value,
        reversible: &str,
    ) -> Value {
        let id = format!("{kind}:{}", target["id"].as_str().unwrap_or("project"));
        json!({
            "id": id, "kind": kind, "target": target, "text": text, "evidence": evidence, "threshold": threshold,
            "evidence_since": since, "action": action, "undo": undo, "reversible": reversible,
            "dismiss": { "method": "POST", "path": format!("projects/{}/noise/suggestions/{id}/dismiss", self.slug), "body": null },
        })
    }
}

fn issue_target(id: Uuid, short_id: i64, title: &str) -> Value {
    json!({ "type": "issue", "id": id.to_string(), "label": format!("#{short_id} {}", short_title(title)) })
}

fn rule_target(id: Uuid, name: &str) -> Value {
    json!({ "type": "rule", "id": id.to_string(), "label": short_title(name) })
}

fn project_target(label: &str) -> Value {
    json!({ "type": "project", "id": null, "label": label })
}

/// An issue's numbers over a suggestion's evidence span.
pub struct IssueSpan<'a> {
    pub id: Uuid,
    pub short_id: i64,
    pub title: &'a str,
    pub events: i64,
    pub people: i64,
    pub project_events: i64,
    pub since: DateTime<Utc>,
}

fn people_words(people: i64) -> String {
    match people {
        0 => "with no person attached".into(),
        1 => "from 1 person".into(),
        p => format!("from {p} people"),
    }
}

/// `sample_noisy_issue`: one issue fills the project's errors from very few people.
pub fn sample_noisy_issue(t: &Target, s: &IssueSpan, from: DateTime<Utc>, days: i64) -> Option<Value> {
    if s.project_events <= 0 || s.events < NOISY_MIN_EVENTS || s.people > NOISY_MAX_PEOPLE {
        return None;
    }
    let share = s.events as f64 / s.project_events as f64;
    if share < NOISY_SHARE {
        return None;
    }
    let path = format!("issues/{}/sampling", s.id);
    Some(t.suggestion(
        "sample_noisy_issue",
        issue_target(s.id, s.short_id, s.title),
        format!(
            "Issue #{} produced {} of this project's errors {} ({} of {}) {}: sample it, so only {} of its events an hour are kept in full and the rest are counted. Counts and people stay exact.",
            s.short_id,
            pct(share),
            span(s.since, from, days),
            n(s.events),
            n(s.project_events),
            people_words(s.people),
            SAMPLE_KEEP_PER_HOUR
        ),
        json!({ "events": s.events, "project_events": s.project_events, "share": (share * 1000.0).round() / 1000.0, "people": s.people }),
        json!({ "min_share": NOISY_SHARE, "min_events": NOISY_MIN_EVENTS, "max_people": NOISY_MAX_PEOPLE }),
        s.since,
        t.call("PUT", &path, json!({ "keep_per_hour": SAMPLE_KEEP_PER_HOUR })),
        t.call("DELETE", &path, Value::Null),
        "Undo turns sampling off again; events already counted without details stay counted.",
    ))
}

/// `mute_ignored_issue`: its alerts were never acted on.
#[allow(clippy::too_many_arguments)]
pub fn mute_ignored_issue(
    t: &Target,
    id: Uuid,
    short_id: i64,
    title: &str,
    ignored: i64,
    since: DateTime<Utc>,
    from: DateTime<Utc>,
    days: i64,
    now: DateTime<Utc>,
) -> Option<Value> {
    if ignored < MUTE_MIN_IGNORED {
        return None;
    }
    let path = format!("issues/{id}/mute");
    let until = now + Duration::days(MUTE_DAYS);
    let reason = format!("Suggested by Noise and budget: {ignored} alerts, none acted on");
    Some(t.suggestion(
        "mute_ignored_issue",
        issue_target(id, short_id, title),
        format!(
            "Issue #{short_id} raised {} alerts {} and none was acted on within {ACT_WINDOW_HOURS} hours: mute it for {MUTE_DAYS} days. It still stores and counts every event, and the mute ends early if the issue comes back after a fix or reaches {MUTE_MORE_PEOPLE} more people.",
            n(ignored),
            span(since, from, days)
        ),
        json!({ "ignored_alerts": ignored, "acted_on": 0 }),
        json!({ "min_ignored_alerts": MUTE_MIN_IGNORED, "acted_window_hours": ACT_WINDOW_HOURS }),
        since,
        t.call("PUT", &path, json!({ "until": until, "until_regression": true, "until_more_people": MUTE_MORE_PEOPLE, "reason": reason })),
        t.call("DELETE", &path, Value::Null),
        "Undo removes the mute; alerts held back meanwhile are not sent afterwards.",
    ))
}

/// `lower_issue_sampling`: a sampled issue still sends far more than it keeps.
#[allow(clippy::too_many_arguments)]
pub fn lower_issue_sampling(
    t: &Target,
    id: Uuid,
    short_id: i64,
    title: &str,
    keep_per_hour: i32,
    kept: i64,
    sampled: i64,
    since: DateTime<Utc>,
    from: DateTime<Utc>,
    days: i64,
) -> Option<Value> {
    if keep_per_hour <= 1 || sampled < FAR_OVER_MIN_SAMPLED || sampled < FAR_OVER_RATIO * kept.max(1) {
        return None;
    }
    let new = (keep_per_hour / 10).max(1);
    let path = format!("issues/{id}/sampling");
    Some(t.suggestion(
        "lower_issue_sampling",
        issue_target(id, short_id, title),
        format!(
            "Issue #{short_id} is far over its sampling: {} {} events were counted without details and {} kept in full at {keep_per_hour} an hour. Keep {new} an hour to store less; counts and people stay exact.",
            span(since, from, days),
            n(sampled),
            n(kept)
        ),
        json!({ "kept": kept, "sampled": sampled, "keep_per_hour": keep_per_hour }),
        json!({ "min_sampled": FAR_OVER_MIN_SAMPLED, "min_ratio_sampled_to_kept": FAR_OVER_RATIO }),
        since,
        t.call("PUT", &path, json!({ "keep_per_hour": new })),
        t.call("PUT", &path, json!({ "keep_per_hour": keep_per_hour })),
        "Undo puts the previous number per hour back.",
    ))
}

/// A rule's alerts over a suggestion's evidence span.
pub struct RuleSpan<'a> {
    pub id: Uuid,
    pub name: &'a str,
    pub trigger: &'a str,
    pub min_priority: Option<&'a str>,
    pub judged: i64,
    pub acted_on: i64,
    /// Judged alerts whose issue is at or above the stricter level now.
    pub would_pass: i64,
    pub since: DateTime<Utc>,
}

/// `raise_rule_min_priority`: a rule nobody acts on.
pub fn raise_rule_min_priority(t: &Target, r: &RuleSpan, new_level: &str, from: DateTime<Utc>, days: i64) -> Option<Value> {
    if !PRIORITY_TRIGGERS.contains(&r.trigger) || r.judged < RULE_MIN_JUDGED || r.acted_on > 0 {
        return None;
    }
    let path = format!("alert-rules/{}", r.id);
    Some(t.suggestion(
        "raise_rule_min_priority",
        rule_target(r.id, r.name),
        format!(
            "Rule \"{}\" fired {} times {} and none was acted on within {ACT_WINDOW_HOURS} hours: raise its minimum priority to {new_level}. With today's priorities {} of those alerts would still have been sent.",
            short_title(r.name),
            n(r.judged),
            span(r.since, from, days),
            n(r.would_pass)
        ),
        json!({ "alerts": r.judged, "acted_on": 0, "min_priority": r.min_priority, "would_pass": r.would_pass }),
        json!({ "min_judged_alerts": RULE_MIN_JUDGED, "max_acted_on": 0, "acted_window_hours": ACT_WINDOW_HOURS }),
        r.since,
        t.call("PATCH", &path, json!({ "min_priority": new_level })),
        t.call("PATCH", &path, json!({ "min_priority": r.min_priority })),
        "Undo puts the previous minimum priority back.",
    ))
}

/// `digest_busy_rule`: a rule that sends many messages one by one.
#[allow(clippy::too_many_arguments)]
pub fn digest_busy_rule(
    t: &Target,
    id: Uuid,
    name: &str,
    delivery: &Value,
    messages: i64,
    busiest_hour: i64,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    from: DateTime<Utc>,
    days: i64,
) -> Option<Value> {
    if !delivery["digest_minutes"].is_null() || messages < DIGEST_MIN_MESSAGES {
        return None;
    }
    let span_days = ((now - since).num_minutes() as f64 / 1440.0).max(1.0);
    let per_day = messages as f64 / span_days;
    if per_day < DIGEST_MIN_PER_DAY {
        return None;
    }
    let path = format!("alert-rules/{id}/delivery");
    let current = json!({ "digest_minutes": delivery["digest_minutes"], "quiet_hours": delivery["quiet_hours"] });
    Some(t.suggestion(
        "digest_busy_rule",
        rule_target(id, name),
        format!(
            "Rule \"{}\" sent {} messages {} (about {:.0} a day, up to {} in one hour): send them as one digest per hour instead. Nothing is dropped; the alerts arrive together at the end of each hour.",
            short_title(name),
            n(messages),
            span(since, from, days),
            per_day,
            busiest_hour
        ),
        json!({ "messages": messages, "per_day": (per_day * 10.0).round() / 10.0, "busiest_hour": busiest_hour }),
        json!({ "min_messages": DIGEST_MIN_MESSAGES, "min_per_day": DIGEST_MIN_PER_DAY }),
        since,
        t.call("PUT", &path, json!({ "digest_minutes": DIGEST_MINUTES, "quiet_hours": delivery["quiet_hours"] })),
        t.call("PUT", &path, current),
        "Undo sends the rule's alerts one by one again; alerts already held still go out as one digest.",
    ))
}

/// Share of a period that has passed.
pub fn elapsed_share(start: DateTime<Utc>, end: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    let total = (end - start).num_seconds().max(1) as f64;
    ((now - start).num_seconds() as f64 / total).clamp(0.0, 1.0)
}

/// `raise_event_budget`: the budget is nearly used or will be at this pace.
#[allow(clippy::too_many_arguments)]
pub fn raise_event_budget(t: &Target, period: &str, max_events: u64, events: i64, elapsed: f64, period_word: &str) -> Option<Value> {
    let fraction = events as f64 / max_events.max(1) as f64;
    let projected = (elapsed >= PACE_MIN_ELAPSED).then(|| events as f64 / elapsed);
    if fraction < NEAR_LIMIT && projected.is_none_or(|p| p < max_events as f64) {
        return None;
    }
    let base = projected.unwrap_or(events as f64).max(events as f64).max(max_events as f64);
    let new = nice_ceil(base * RAISE_FACTOR).min(argus_domain::noise::MAX_BUDGET_EVENTS);
    if new <= max_events {
        return None;
    }
    let pace = projected.map_or(String::new(), |p| format!(" and at this pace reaches {} by the end of the {period_word}", n(p.round() as i64)));
    Some(t.suggestion(
        "raise_event_budget",
        project_target("event budget"),
        format!(
            "The event budget is {} used ({} of {} events this {period_word}){pace}: from 80 % network, navigation and lifecycle events are dropped, at 100 % also domain events and spans. Raise it to {} a {period_word}. Errors, crashes and sessions are always kept.",
            pct(fraction),
            n(events),
            n(max_events as i64),
            n(new as i64)
        ),
        json!({ "events": events, "max_events": max_events, "fraction": (fraction * 1000.0).round() / 1000.0,
                "projected": projected.map(|p| p.round() as i64), "period_elapsed": (elapsed * 1000.0).round() / 1000.0 }),
        json!({ "near_limit": NEAR_LIMIT, "pace_after_period_share": PACE_MIN_ELAPSED, "raise_factor": RAISE_FACTOR }),
        Utc::now(),
        t.call("PUT", "settings/event-budget", json!({ "period": period, "max_events": new })),
        t.call("PUT", "settings/event-budget", json!({ "period": period, "max_events": max_events })),
        "Undo puts the previous budget back.",
    ))
}

/// `raise_error_quota`: the per-minute error limit dropped errors. `settings` is the stored ingest
/// settings as `PUT …/settings/ingest` takes them; `proposed` the same with the new limit.
#[allow(clippy::too_many_arguments)]
pub fn raise_error_quota(
    t: &Target,
    limit: u32,
    new_limit: u32,
    dropped: i64,
    settings: &Value,
    proposed: &Value,
    since: DateTime<Utc>,
    from: DateTime<Utc>,
    days: i64,
) -> Option<Value> {
    if dropped <= 0 || new_limit <= limit {
        return None;
    }
    Some(t.suggestion(
        "raise_error_quota",
        project_target("error limit"),
        format!(
            "The error limit of {} a minute dropped {} errors {}: those errors are lost. Raise it to {} a minute.",
            n(i64::from(limit)),
            n(dropped),
            span(since, from, days),
            n(i64::from(new_limit))
        ),
        json!({ "dropped_errors": dropped, "max_errors_per_minute": limit }),
        json!({ "min_dropped_errors": 1 }),
        since,
        t.call("PUT", "settings/ingest", proposed.clone()),
        t.call("PUT", "settings/ingest", settings.clone()),
        "Undo puts the previous ingest settings back.",
    ))
}

/// `raise_artifact_quota`: artifacts nearly fill their quota.
pub fn raise_artifact_quota(t: &Target, used: i64, quota: u64, new_quota: u64, settings: &Value, proposed: &Value) -> Option<Value> {
    let share = used as f64 / quota.max(1) as f64;
    if share < ARTIFACT_NEAR || new_quota <= quota {
        return None;
    }
    Some(t.suggestion(
        "raise_artifact_quota",
        project_target("artifact storage"),
        format!(
            "Source maps and symbols take {} of their {} quota ({}): the next uploads remove the oldest builds, and errors of those builds can no longer be read. Raise the quota to {}.",
            pct(share),
            bytes(quota as i64),
            bytes(used),
            bytes(new_quota as i64)
        ),
        json!({ "used_bytes": used, "quota_bytes": quota, "used_share": (share * 1000.0).round() / 1000.0 }),
        json!({ "near_limit": ARTIFACT_NEAR }),
        Utc::now(),
        t.call("PUT", "settings/ingest", proposed.clone()),
        t.call("PUT", "settings/ingest", settings.clone()),
        "Undo puts the previous quota back; builds already removed do not come back.",
    ))
}

/// `raise_triage_budget`: the month's triage cap is nearly used or will run out at this pace.
pub fn raise_triage_budget(
    t: &Target,
    cap_micro: i64,
    used_micro: i64,
    elapsed: f64,
    settings: &Value,
    proposed_cents: u32,
    current_cents: u32,
) -> Option<Value> {
    if cap_micro <= 0 || proposed_cents <= current_cents {
        return None;
    }
    let fraction = used_micro as f64 / cap_micro as f64;
    let projected = (elapsed >= PACE_MIN_ELAPSED).then(|| used_micro as f64 / elapsed);
    if fraction < NEAR_LIMIT && projected.is_none_or(|p| p < cap_micro as f64) {
        return None;
    }
    let mut proposed = settings.clone();
    proposed["monthly_budget_usd_cents"] = json!(proposed_cents);
    let pace = projected.map_or(String::new(), |p| format!(" and at this pace the month would cost {}", usd(p.round() as i64)));
    Some(t.suggestion(
        "raise_triage_budget",
        project_target("triage budget"),
        format!(
            "Triage used {} of its {} monthly budget ({}){pace}: once it runs out new issues are not triaged until next month. Raise the budget to {}.",
            usd(used_micro),
            usd(cap_micro),
            pct(fraction),
            usd(i64::from(proposed_cents) * 10_000)
        ),
        json!({ "used_micro_usd": used_micro, "cap_micro_usd": cap_micro, "fraction": (fraction * 1000.0).round() / 1000.0,
                "projected_micro_usd": projected.map(|p| p.round() as i64), "month_elapsed": (elapsed * 1000.0).round() / 1000.0 }),
        json!({ "near_limit": NEAR_LIMIT, "pace_after_month_share": PACE_MIN_ELAPSED, "raise_factor": RAISE_FACTOR }),
        Utc::now(),
        t.call("PUT", "settings/triage", proposed),
        t.call("PUT", "settings/triage", settings.clone()),
        "Undo puts the previous budget back.",
    ))
}

/// The new monthly triage budget in cents: the larger of what is used and the pace, times the
/// raise factor, rounded up to 10 USD, at least 10 USD more than today.
pub fn triage_cents(cap_micro: i64, used_micro: i64, elapsed: f64, max_cents: u32) -> u32 {
    let base = if elapsed >= PACE_MIN_ELAPSED { (used_micro as f64 / elapsed).max(used_micro as f64) } else { used_micro as f64 };
    let base_cents = base.max(cap_micro as f64) / 10_000.0 * RAISE_FACTOR;
    let rounded = ((base_cents / 1000.0).ceil() * 1000.0) as i64;
    let at_least = cap_micro / 10_000 + 1000;
    rounded.max(at_least).clamp(0, i64::from(max_cents)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t() -> Target<'static> {
        Target { slug: "app" }
    }

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn numbers_read_plainly() {
        assert_eq!(n(1_234_567), "1,234,567");
        assert_eq!(n(999), "999");
        assert_eq!(pct(0.414), "41 %");
        assert_eq!(nice_ceil(12_345.0), 13_000);
        assert_eq!(nice_ceil(10.0), 10);
        assert_eq!(nice_ceil(7.2), 8);
        assert_eq!(next_level(None), Some("medium"));
        assert_eq!(next_level(Some("high")), Some("urgent"));
        assert_eq!(next_level(Some("urgent")), None);
    }

    #[test]
    fn a_noisy_issue_from_few_people_is_suggested_for_sampling_with_its_numbers() {
        let from = at("2026-11-08T00:00:00Z");
        let s = IssueSpan { id: Uuid::nil(), short_id: 12, title: "TypeError", events: 820, people: 2, project_events: 2000, since: from };
        let v = sample_noisy_issue(&t(), &s, from, 7).unwrap();
        assert_eq!(v["id"], format!("sample_noisy_issue:{}", Uuid::nil()));
        let text = v["text"].as_str().unwrap();
        assert!(text.contains("#12 produced 41 %") && text.contains("820 of 2,000") && text.contains("from 2 people"), "{text}");
        assert_eq!(v["action"]["method"], "PUT");
        assert_eq!(v["action"]["path"], format!("projects/app/issues/{}/sampling", Uuid::nil()));
        assert_eq!(v["undo"]["method"], "DELETE");
        // Each threshold holds it back on its own.
        assert!(sample_noisy_issue(&t(), &IssueSpan { people: 4, ..s }, from, 7).is_none());
        let s = IssueSpan { id: Uuid::nil(), short_id: 12, title: "x", events: 99, people: 1, project_events: 100, since: from };
        assert!(sample_noisy_issue(&t(), &s, from, 7).is_none());
        let s = IssueSpan { events: 100, project_events: 600, ..s };
        assert!(sample_noisy_issue(&t(), &s, from, 7).is_none(), "under 20 %");
    }

    #[test]
    fn a_rule_nobody_acts_on_gets_a_stricter_minimum_priority_and_its_undo() {
        let from = at("2026-11-08T00:00:00Z");
        let r = RuleSpan { id: Uuid::nil(), name: "R", trigger: "new_issue", min_priority: None, judged: 37, acted_on: 0, would_pass: 3, since: from };
        let v = raise_rule_min_priority(&t(), &r, "medium", from, 7).unwrap();
        let text = v["text"].as_str().unwrap();
        assert!(text.contains("fired 37 times in the last 7 days") && text.contains("3 of those"), "{text}");
        assert_eq!(v["action"]["body"], json!({ "min_priority": "medium" }));
        assert_eq!(v["undo"]["body"], json!({ "min_priority": null }));
        assert!(raise_rule_min_priority(&t(), &RuleSpan { acted_on: 1, ..r }, "medium", from, 7).is_none());
        let r = RuleSpan { id: Uuid::nil(), name: "R", trigger: "monitor", min_priority: None, judged: 37, acted_on: 0, would_pass: 3, since: from };
        assert!(raise_rule_min_priority(&t(), &r, "medium", from, 7).is_none(), "only issue-priority triggers");
    }

    #[test]
    fn budgets_are_suggested_when_near_or_on_pace_to_pass_their_limit() {
        // 50 % used at 25 % of the day: on pace for 200 %.
        let v = raise_event_budget(&t(), "day", 10_000, 5_000, 0.25, "day").unwrap();
        assert_eq!(v["action"]["body"], json!({ "period": "day", "max_events": 25_000 }));
        assert_eq!(v["undo"]["body"], json!({ "period": "day", "max_events": 10_000 }));
        // 50 % used at 75 % of the day: fine.
        assert!(raise_event_budget(&t(), "day", 10_000, 5_000, 0.75, "day").is_none());
        // 85 % used, too early to trust the pace: near the limit is enough.
        assert!(raise_event_budget(&t(), "day", 10_000, 8_500, 0.05, "day").is_some());

        let cents = triage_cents(150_000_000, 121_000_000, 0.5, 1_000_000);
        assert_eq!(cents, 31_000, "242 USD pace × 1.25 = 302.5 → 310 USD");
        let settings = json!({ "enabled": true, "monthly_budget_usd_cents": 15000, "model": "claude-opus-5-5" });
        let v = raise_triage_budget(&t(), 150_000_000, 121_000_000, 0.5, &settings, cents, 15_000).unwrap();
        assert_eq!(v["action"]["body"]["monthly_budget_usd_cents"], 31_000);
        assert_eq!(v["action"]["body"]["model"], "claude-opus-5-5");
        assert_eq!(v["undo"]["body"], settings);
        assert!(v["text"].as_str().unwrap().contains("121.00 USD of its 150.00 USD"));
        assert!(raise_triage_budget(&t(), 150_000_000, 30_000_000, 0.5, &settings, 20_000, 15_000).is_none());
    }

    #[test]
    fn a_busy_rule_is_suggested_a_digest_unless_it_has_one() {
        let now = at("2026-11-15T00:00:00Z");
        let from = now - Duration::days(7);
        let off = json!({ "digest_minutes": null, "quiet_hours": null });
        let v = digest_busy_rule(&t(), Uuid::nil(), "R", &off, 84, 9, from, now, from, 7).unwrap();
        assert!(v["text"].as_str().unwrap().contains("84 messages in the last 7 days (about 12 a day, up to 9 in one hour)"), "{v}");
        assert_eq!(v["action"]["body"], json!({ "digest_minutes": 60, "quiet_hours": null }));
        assert_eq!(v["undo"]["body"], off);
        assert!(digest_busy_rule(&t(), Uuid::nil(), "R", &off, 21, 2, from, now, from, 7).is_none(), "3 a day");
        assert!(digest_busy_rule(&t(), Uuid::nil(), "R", &json!({ "digest_minutes": 15 }), 84, 9, from, now, from, 7).is_none());
    }

    #[test]
    fn sampling_far_over_and_ignored_alerts_have_their_own_thresholds() {
        let now = at("2026-11-15T00:00:00Z");
        let from = now - Duration::days(7);
        let v = lower_issue_sampling(&t(), Uuid::nil(), 7, "x", 100, 1_300, 13_400, from, from, 7).unwrap();
        assert_eq!(v["action"]["body"], json!({ "keep_per_hour": 10 }));
        assert_eq!(v["undo"]["body"], json!({ "keep_per_hour": 100 }));
        assert!(lower_issue_sampling(&t(), Uuid::nil(), 7, "x", 100, 1_600, 9_000, from, from, 7).is_none());
        assert!(lower_issue_sampling(&t(), Uuid::nil(), 7, "x", 1, 10, 13_400, from, from, 7).is_none());
        let v = mute_ignored_issue(&t(), Uuid::nil(), 3, "x", 3, from, from, 7, now).unwrap();
        assert_eq!(v["action"]["body"]["until_more_people"], MUTE_MORE_PEOPLE);
        assert_eq!(v["undo"]["method"], "DELETE");
        assert!(mute_ignored_issue(&t(), Uuid::nil(), 3, "x", 2, from, from, 7, now).is_none());
    }
}

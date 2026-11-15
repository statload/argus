//! The monitoring check of one release × app (docs/adr/0038 §3): a pure function of what the
//! worker read. Never `proven` by default: a part is proven only by evidence, an unknown part is
//! no proof, and every part that is not proven says why and what to do, in plain words.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::diagnose::{self, Status as DiagStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Proven,
    Missing,
    NotApplicable,
    Unknown,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Proven => "proven",
            Status::Missing => "missing",
            Status::NotApplicable => "not_applicable",
            Status::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Proven,
    Partly,
    NotProven,
    NoTraffic,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Proven => "proven",
            State::Partly => "partly",
            State::NotProven => "not_proven",
            State::NoTraffic => "no_traffic",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Part {
    pub id: &'static str,
    pub status: Status,
    pub reason: Option<String>,
    pub fix: Option<String>,
    pub evidence: Value,
}

fn part(id: &'static str, status: Status, reason: Option<String>, fix: Option<String>, evidence: Value) -> Part {
    Part { id, status, reason, fix, evidence }
}

/// The parts whose absence means Argus may not see this release's errors at all.
const CRITICAL: [&str; 4] = ["events", "not_silenced", "symbols", "canary"];

/// What the part means, for a summary sentence.
fn title(id: &str) -> &'static str {
    match id {
        "events" => "events from this release arrive",
        "sdk_health" => "the SDK reports itself healthy",
        "symbols" => "error locations can be read (symbols of this build)",
        "trace_link" => "app errors link to the backend",
        "expected_kinds" => "the usual kinds of events arrive",
        "not_silenced" => "nothing switches reporting off",
        "canary" => "a test error arrived",
        _ => "a check",
    }
}

/// Timing of the check (worker settings).
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How long a release may show no event before that counts as missing.
    pub grace_secs: i64,
}

pub struct Inputs<'a> {
    pub now: DateTime<Utc>,
    pub release: &'a str,
    pub platform: &'a str,
    /// `''`: the app reports no environment (or is the placeholder of a release × platform).
    pub environment: &'a str,
    pub live_since: DateTime<Utc>,
    /// `events`, `canary`, `build`, `checked`.
    pub seen_by: &'a [String],
    /// Every event of this release × app counted so far, by kind (non-overlapping windows).
    pub kinds: &'a BTreeMap<String, i64>,
    /// Newest `sdk.health` report of each runtime of this release × app.
    pub health: &'a [Value],
    /// `monitoring::symbol_facts`.
    pub symbols: &'a Value,
    /// `diagnosis::trace_links` when a link can be expected: a client app in a project that has a
    /// backend sending to it. `None`: not applicable.
    pub trace: Option<&'a Value>,
    /// The previous release of the same app and its kind counts.
    pub previous: Option<(&'a str, &'a BTreeMap<String, i64>)>,
    /// The stored expected-kinds gate.
    pub gate: &'a Value,
    /// `monitoring::latest_canary`.
    pub canary: Option<&'a Value>,
    pub timing: Timing,
}

pub struct Outcome {
    pub parts: Vec<Part>,
    pub state: State,
    pub summary: String,
    pub gate: Value,
}

fn ago(secs: i64) -> String {
    match secs.max(0) {
        s @ 0..=89 => format!("{s} seconds"),
        s @ 90..=5399 => format!("{} minutes", (s + 30) / 60),
        s => format!("{} hours", (s + 1800) / 3600),
    }
}

fn hhmm(v: &Value) -> String {
    v.as_str().map(|s| s.chars().skip(11).take(5).collect::<String>()).filter(|s| !s.is_empty()).unwrap_or_else(|| "?".into())
}

/// Kinds that are not "expected": errors are not a goal, health reports have their own part.
fn telemetry(kind: &str) -> bool {
    !matches!(kind, "error" | "crash" | "health")
}

pub fn evaluate(i: &Inputs<'_>) -> Outcome {
    let r = i.release;
    let verify = format!("`argus-build verify --release {r}`");
    let mut parts = Vec::with_capacity(7);
    let total: i64 = i.kinds.values().sum();

    // events
    let age = (i.now - i.live_since).num_seconds();
    parts.push(if total > 0 {
        part("events", Status::Proven, None, None, json!({ "events": total, "by_kind": i.kinds }))
    } else if age >= i.timing.grace_secs {
        let how = if i.seen_by.iter().any(|s| s == "build") {
            "its build was uploaded"
        } else if i.seen_by.iter().any(|s| s == "canary") {
            "a test error was registered for it"
        } else {
            "it was first seen"
        };
        part(
            "events",
            Status::Missing,
            Some(format!("No event from this release has reached Argus in the {} since {how}.", ago(age))),
            Some(format!(
                "Check that this build has the Argus DSN and the release name `{r}`, and that the SDK starts (`argus-build doctor`). {verify} sends a test error through the real build."
            )),
            json!({ "events": 0, "seen_by": i.seen_by, "live_for_seconds": age }),
        )
    } else {
        part("events", Status::Unknown, Some("Nothing has arrived from this release yet.".into()), None, json!({ "events": 0, "seen_by": i.seen_by }))
    });

    // sdk_health
    parts.push(if i.health.is_empty() {
        part(
            "sdk_health",
            Status::Unknown,
            Some("The SDK of this release has not reported on itself yet.".into()),
            Some(format!("It reports with the first error of a session and every few minutes after a change; {verify} makes it report.")),
            json!({ "reports": 0 }),
        )
    } else {
        let failures: Vec<(String, String, String)> =
            i.health.iter().flat_map(diagnose::health_problems).filter(|(_, _, _, failure)| *failure).map(|(code, cause, fix, _)| (code, cause, fix)).collect();
        match failures.first() {
            Some((_, cause, fix)) => part(
                "sdk_health",
                Status::Missing,
                Some(format!("The SDK says: {cause}.")),
                Some(format!("{fix}.")),
                json!({ "reports": i.health.len(), "problems": failures.iter().map(|f| &f.0).collect::<Vec<_>>() }),
            ),
            None => part("sdk_health", Status::Proven, None, None, json!({ "reports": i.health.len() })),
        }
    });

    // symbols
    parts.push(symbols(i, &verify));

    // trace_link
    parts.push(match i.trace {
        None => part(
            "trace_link",
            Status::NotApplicable,
            Some(if matches!(i.platform, "web" | "ios" | "android") {
                "No backend of this project sends to Argus, so there is no link to check.".to_string()
            } else {
                "A backend starts its own traces; the link is checked from the app's side.".to_string()
            }),
            None,
            json!({}),
        ),
        // An app propagates only to its tracePropagationTargets: judged on its own platform's evidence.
        Some(t) if matches!(i.platform, "ios" | "android") => match diagnose::check_client_trace_link(t, i.platform, i.health) {
            diagnose::ClientTrace::Judged(c) => trace_part(&c),
            diagnose::ClientTrace::NotApplicable(why) => {
                part("trace_link", Status::NotApplicable, Some(why), None, json!({ "trace_propagation": "off", "evidence": t["by_platform"][i.platform] }))
            }
            diagnose::ClientTrace::Unknown(why) => part(
                "trace_link",
                Status::Unknown,
                Some(why),
                Some(
                    "Nothing to do if the app is not meant to join the backend's traces; to link them, list the API's host in `tracePropagationTargets`."
                        .into(),
                ),
                json!({ "trace_propagation": diagnose::reported_propagation(i.health), "evidence": t["by_platform"][i.platform] }),
            ),
        },
        Some(t) => trace_part(&diagnose::check_trace_link(t)),
    });

    // expected_kinds
    let (expected, gate) = expected_kinds(i);
    parts.push(expected);

    // not_silenced
    parts.push(not_silenced(i));

    // canary
    parts.push(canary(i, &verify));

    let missing_critical = parts.iter().find(|p| p.status == Status::Missing && CRITICAL.contains(&p.id));
    let events_unknown = parts[0].status == Status::Unknown;
    let (state, summary) = if let Some(p) = missing_critical {
        (State::NotProven, format!("Not proven: {}", p.reason.clone().unwrap_or_else(|| format!("{} is not confirmed.", title(p.id)))))
    } else if events_unknown && !parts.iter().any(|p| p.status == Status::Missing) {
        (State::NoTraffic, "Nothing has arrived from this release yet, so nothing is proven.".to_string())
    } else if parts.iter().all(|p| matches!(p.status, Status::Proven | Status::NotApplicable)) {
        (State::Proven, "Argus receives this release's errors and can read where they happen.".to_string())
    } else {
        let open = parts.iter().find(|p| p.status == Status::Missing).or_else(|| parts.iter().find(|p| p.status == Status::Unknown));
        (State::Partly, format!("Partly proven: not confirmed yet that {}.", open.map_or("every part holds", |p| title(p.id))))
    };
    Outcome { parts, state, summary, gate }
}

/// The `trace_link` part of a judged trace check (a browser, or an app whose requests propagate).
fn trace_part(c: &diagnose::Check) -> Part {
    let t = &c.evidence;
    let joined = t["joined_server"].as_i64().unwrap_or(0) + t["requests"]["joined_server"].as_i64().unwrap_or(0);
    let status = match c.status {
        DiagStatus::Pass => Status::Proven,
        DiagStatus::Warn if joined > 0 => Status::Proven,
        DiagStatus::Fail | DiagStatus::Warn => Status::Missing,
        DiagStatus::Unknown => Status::Unknown,
    };
    let (reason, fix) = match status {
        Status::Missing => (
            Some(format!("Errors of the app do not link to the backend: {}.", c.cause.clone().unwrap_or_else(|| c.summary.clone()))),
            c.fix.clone().map(|f| format!("{f}.")),
        ),
        Status::Unknown => (Some("No app error or failed request with a trace has arrived yet.".into()), None),
        _ => (None, None),
    };
    part("trace_link", status, reason, fix, json!({ "summary": c.summary }))
}

fn symbols(i: &Inputs<'_>, verify: &str) -> Part {
    let r = i.release;
    let named: Vec<&Value> = i.symbols["named"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let uploaded: Vec<&str> = i.symbols["uploaded"].as_array().into_iter().flatten().filter_map(|u| u["artifact_set_id"].as_str()).collect();
    let status_of = |v: &Value| v["status"].as_str().unwrap_or("").to_string();
    let evidence = json!({ "named": i.symbols["named"], "uploaded": i.symbols["uploaded"] });
    let upload_fix =
        "Upload this build's symbols in the build step: the build plugin (withArgus, the Expo plugin) or `argus-build upload` with ARGUS_UPLOAD_KEY set."
            .to_string();
    // A set uploaded for another release: the app names it, so its map would print wrong lines.
    if let Some(w) = named.iter().find(|n| n["set_known"] == true && n["set_release"].as_str().is_some_and(|sr| sr != r)) {
        return part(
            "symbols",
            Status::Missing,
            Some(format!(
                "The app says it is build `{}`, but the symbols uploaded under that id belong to release `{}`, not `{r}`.",
                w["artifact_set_id"].as_str().unwrap_or("?"),
                w["set_release"].as_str().unwrap_or("?")
            )),
            Some(format!("Give every build its own build id (the build tools derive one per build) and upload this build's symbols. {upload_fix}")),
            evidence,
        );
    }
    let resolved = named.iter().find(|n| matches!(status_of(n).as_str(), "symbolicated" | "premapped" | "partial"));
    let unresolved = named.iter().find(|n| matches!(status_of(n).as_str(), "missing_artifact" | "invalid_artifact" | "failed"));
    if let Some(u) = unresolved.filter(|_| resolved.is_none()) {
        let set = u["artifact_set_id"].as_str();
        let (reason, fix) = match (set, status_of(u).as_str()) {
            (None, _) => (
                "This release's errors do not say which build they come from, so no symbols can be found for them.".to_string(),
                "Let the build plugin set the build id (withArgus, the Expo plugin); a hand-written init needs `artifactSetId`.".to_string(),
            ),
            (Some(s), "missing_artifact") if !uploaded.is_empty() && !uploaded.contains(&s) => (
                format!("The app names build `{s}`, but this release's symbols were uploaded as `{}`.", uploaded.join("`, `")),
                format!("The build id baked into the app and the one used for the upload must be the same build. {upload_fix}"),
            ),
            (Some(s), "missing_artifact") => (format!("No symbols were uploaded for build `{s}`."), upload_fix),
            (Some(s), status) => (
                format!("The symbols uploaded for build `{s}` could not be used ({status})."),
                format!("Upload them again from this build; `argus artifacts status --set {s}` says what was wrong."),
            ),
        };
        return part("symbols", Status::Missing, Some(reason), Some(fix), evidence);
    }
    if resolved.is_some() {
        return part("symbols", Status::Proven, None, None, evidence);
    }
    if !named.is_empty() && named.iter().all(|n| status_of(n) == "not_applicable") {
        return part("symbols", Status::NotApplicable, Some("This app runs its source files: there is nothing to translate.".into()), None, evidence);
    }
    if named.iter().any(|n| status_of(n) == "unsupported") {
        return part("symbols", Status::Unknown, Some("The symbols of this kind of build are not supported yet.".into()), None, evidence);
    }
    if named.iter().any(|n| status_of(n) == "pending") {
        return part("symbols", Status::Unknown, Some("This release's errors are still being processed.".into()), None, evidence);
    }
    part(
        "symbols",
        Status::Unknown,
        Some("No error from this build has been seen yet, so it is not known whether its symbols work.".into()),
        Some(format!("{verify} sends a test error and checks where Argus says it happened.")),
        evidence,
    )
}

/// Expected kinds with the two-stage gate of ADR 0030 §4, adapted to "a kind that the previous
/// release sent is absent": absent at once only when the previous release's share predicts at
/// least 14 events (P(0) = e^-14 < 1e-6 under that rate); otherwise the kind becomes a candidate
/// and is confirmed missing only by data counted after the candidate look that predicts at least
/// 5 (P(0) = e^-5 < 0.05). A kind that shows up clears it.
fn expected_kinds(i: &Inputs<'_>) -> (Part, Value) {
    let Some((prev, prev_counts)) = i.previous else {
        return (part("expected_kinds", Status::NotApplicable, Some("No earlier release of this app to compare with.".into()), None, json!({})), json!({}));
    };
    let prev_total: i64 = prev_counts.iter().filter(|(k, _)| telemetry(k)).map(|(_, n)| *n).sum();
    let cur_total: i64 = i.kinds.iter().filter(|(k, _)| telemetry(k)).map(|(_, n)| *n).sum();
    if prev_total < 50 {
        return (
            part(
                "expected_kinds",
                Status::NotApplicable,
                Some(format!("Release `{prev}` sent too few events ({prev_total}) to say what to expect.")),
                None,
                json!({ "previous_release": prev, "previous_events": prev_total }),
            ),
            json!({}),
        );
    }
    let mut gate = serde_json::Map::new();
    let (mut missing, mut checking, mut present) = (Vec::new(), Vec::new(), Vec::new());
    for (kind, n) in prev_counts.iter().filter(|(k, n)| telemetry(k) && **n >= 5) {
        let rate = *n as f64 / prev_total as f64;
        if i.kinds.get(kind).copied().unwrap_or(0) > 0 {
            present.push(kind.clone());
            continue;
        }
        let candidate = i.gate.get(kind);
        let confirmed = candidate.and_then(|c| c["confirmed"].as_bool()).unwrap_or(false);
        let at_total = candidate.and_then(|c| c["at_total"].as_i64());
        let expected_now = rate * cur_total as f64;
        let after = at_total.map(|t| rate * (cur_total - t) as f64).unwrap_or(0.0);
        let entry =
            json!({ "kind": kind, "previous": n, "previous_share": (rate * 1000.0).round() / 1000.0, "expected_now": (expected_now * 10.0).round() / 10.0 });
        if confirmed || expected_now >= 14.0 || after >= 5.0 {
            gate.insert(kind.clone(), json!({ "at_total": at_total.unwrap_or(cur_total), "confirmed": true }));
            missing.push(entry);
        } else if cur_total > 0 {
            gate.insert(kind.clone(), json!({ "at_total": at_total.unwrap_or(cur_total), "confirmed": false }));
            checking.push(entry);
        }
    }
    let evidence =
        json!({ "previous_release": prev, "previous_events": prev_total, "events": cur_total, "present": present, "missing": missing, "checking": checking });
    let gate = Value::Object(gate);
    if let Some(m) = missing.first() {
        let kinds: Vec<&str> = missing.iter().filter_map(|m| m["kind"].as_str()).collect();
        return (
            part(
                "expected_kinds",
                Status::Missing,
                Some(format!(
                    "This release sent no `{}` events, while release `{prev}` of the same app sent {} of {prev_total} ({:.0} %).",
                    kinds.join("`, `"),
                    m["previous"],
                    m["previous_share"].as_f64().unwrap_or(0.0) * 100.0
                )),
                Some("Check that this build still starts that part of the SDK (an init option or integration may have been removed) and that no sampling setting changed.".into()),
                evidence,
            ),
            gate,
        );
    }
    if cur_total == 0 || !checking.is_empty() {
        let reason = if cur_total == 0 {
            "No events to compare yet.".to_string()
        } else {
            "Still collecting enough events to compare with the previous release.".to_string()
        };
        return (part("expected_kinds", Status::Unknown, Some(reason), None, evidence), gate);
    }
    (part("expected_kinds", Status::Proven, None, None, evidence), gate)
}

fn not_silenced(i: &Inputs<'_>) -> Part {
    if i.health.is_empty() {
        return part(
            "not_silenced",
            Status::Unknown,
            Some("No SDK report yet, so it is not known whether consent or a setting switches reporting off.".into()),
            None,
            json!({ "reports": 0 }),
        );
    }
    let caps = |r: &Value| r["attributes"]["capabilities"].clone();
    let withheld = i.health.iter().filter(|r| caps(r)["consent"] == "withheld").count();
    let disabled = i.health.iter().filter(|r| caps(r)["enabled"] == false || caps(r)["disabled_reason"].is_string()).count();
    let n = i.health.len();
    let evidence = json!({ "reports": n, "consent_withheld": withheld, "disabled": disabled });
    if disabled == n {
        return part(
            "not_silenced",
            Status::Missing,
            Some("The SDK of this release says it is switched off, so it sends no errors.".into()),
            Some("Remove `enabled: false` (or the setting that disables it) from the app's Argus init for this build.".into()),
            evidence,
        );
    }
    if withheld + disabled == n {
        return part(
            "not_silenced",
            Status::Missing,
            Some("Every user of this release has consent withheld, so the app sends nothing.".into()),
            Some("Check the app's consent flow: it must call setConsent('granted') once the user agrees (and the default must not be `withheld` for users who did).".into()),
            evidence,
        );
    }
    part("not_silenced", Status::Proven, None, None, evidence)
}

fn canary(i: &Inputs<'_>, verify: &str) -> Part {
    let Some(c) = i.canary else {
        return part(
            "canary",
            Status::Unknown,
            Some("No test error (canary) was sent for this release.".into()),
            Some(format!("Run {verify} after the deploy, in CI.")),
            json!({}),
        );
    };
    // A canary registered without an environment proves the environment its test error came
    // from: dev and prod of one release are judged each on its own (docs/adr/0038 §3a).
    let (arrivals, elsewhere): (Vec<Value>, Vec<Value>) = c["arrivals"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .partition(|a| i.environment.is_empty() || a["environment"].as_str().is_none_or(|e| e.is_empty() || e == i.environment));
    let evidence = json!({ "canary_id": c["id"], "registered_at": c["created_at"], "expires_at": c["expires_at"], "arrivals": arrivals.iter().take(3).collect::<Vec<_>>() });
    if arrivals.iter().any(|a| a["grouped"] == true) {
        return part("canary", Status::Proven, None, None, evidence);
    }
    if arrivals.is_empty()
        && let Some(other) = elsewhere.iter().find_map(|a| a["environment"].as_str())
    {
        return part(
            "canary",
            Status::Unknown,
            Some(format!("The test error of this release arrived from environment `{other}`, not from `{}`.", i.environment)),
            Some(format!("Run {verify} against this environment's deployment (with `--environment {}`).", i.environment)),
            evidence,
        );
    }
    if !arrivals.is_empty() {
        return part("canary", Status::Unknown, Some("The test error arrived and is being processed.".into()), None, evidence);
    }
    if c["expired"] == true {
        return part(
            "canary",
            Status::Missing,
            Some(format!("The test error registered at {} UTC never arrived (it expired at {} UTC).", hhmm(&c["created_at"]), hhmm(&c["expires_at"]))),
            Some(format!(
                "The deployed build did not send it: check the DSN and release name baked into the build, network or CSP rules, and that the test ran against this build ({verify} names the step that failed)."
            )),
            evidence,
        );
    }
    part(
        "canary",
        Status::Unknown,
        Some(format!("A test error is registered and has not arrived yet (it expires at {} UTC).", hhmm(&c["expires_at"]))),
        None,
        evidence,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs<'a>(kinds: &'a BTreeMap<String, i64>, health: &'a [Value], symbols: &'a Value, gate: &'a Value) -> Inputs<'a> {
        Inputs {
            now: Utc::now(),
            release: "web@2",
            platform: "web",
            environment: "",
            live_since: Utc::now() - chrono::Duration::minutes(30),
            seen_by: &[],
            kinds,
            health,
            symbols,
            trace: None,
            previous: None,
            gate,
            canary: None,
            timing: Timing { grace_secs: 600 },
        }
    }

    #[test]
    fn nothing_is_proven_by_default() {
        let (k, s, g) = (BTreeMap::new(), json!({}), json!({}));
        let o = evaluate(&inputs(&k, &[], &s, &g));
        assert_eq!(o.state, State::NotProven, "no events for 30 min after the release appeared");
        let k: BTreeMap<String, i64> = [("session".to_string(), 3)].into();
        let o = evaluate(&inputs(&k, &[], &s, &g));
        assert_eq!(o.state, State::Partly, "events alone prove nothing else: {}", o.summary);
        assert!(o.parts.iter().any(|p| p.id == "canary" && p.status == Status::Unknown));
    }

    #[test]
    fn a_canary_proves_the_environment_it_arrived_from() {
        let (k, s, g) = (BTreeMap::new(), json!({}), json!({}));
        let c = json!({ "id": "c", "expired": true, "arrivals": [{ "environment": "dev", "grouped": true }] });
        let status = |env: &str| {
            let mut i = inputs(&k, &[], &s, &g);
            i.environment = env;
            i.canary = Some(&c);
            canary(&i, "verify")
        };
        assert_eq!(status("dev").status, Status::Proven);
        assert_eq!(status("").status, Status::Proven, "an app without environment takes every arrival");
        let prod = status("prod");
        assert_eq!(prod.status, Status::Unknown, "arrived elsewhere is neither proof nor missing, even once expired");
        assert!(prod.reason.unwrap().contains("from environment `dev`, not from `prod`"));
    }

    #[test]
    fn an_app_link_is_judged_on_whether_its_requests_propagate() {
        let (k, s, g) = (BTreeMap::new(), json!({}), json!({}));
        let report = |p: Option<&str>| match p {
            Some(p) => json!({ "attributes": { "capabilities": { "durable_spool": true, "trace_propagation": p } } }),
            None => json!({ "attributes": { "capabilities": { "durable_spool": true } } }),
        };
        // The store-only app with `tracePropagationTargets: []`: errors carry the trace id of a request
        // that never sent it; the backend handled other requests (whole-project counts say "fail").
        let off = json!({ "client_errors": 3, "client_platforms": ["android"], "examined": 3, "joined_server": 0, "server_events_in_window": 40,
                          "server_requests_with_inbound_trace": 0, "requests": { "examined": 0, "joined_server": 0, "platforms": [], "by_platform": {} },
                          "by_platform": { "android": { "errors": 3, "examined": 0, "joined_server": 0, "unpropagated_errors": 3,
                                                        "requests_propagated": 0, "requests_not_propagated": 25 } } });
        let judge = |t: &Value, health: &[Value]| {
            let mut i = inputs(&k, health, &s, &g);
            i.platform = "android";
            i.trace = Some(t);
            evaluate(&i).parts.into_iter().find(|p| p.id == "trace_link").unwrap()
        };
        let p = judge(&off, &[report(Some("off"))]);
        assert_eq!(p.status, Status::NotApplicable, "{:?}", p.reason);
        assert!(p.reason.unwrap().contains("(3 of its errors came from requests that did not send it)"));
        let p = judge(&off, &[report(None)]);
        assert_eq!(p.status, Status::Unknown, "an older SDK that does not say: unknown, not missing: {:?}", p.reason);
        assert_eq!(judge(&off, &[]).status, Status::Unknown);
        // The same app whose requests did send `traceparent` and never joined: missing.
        let mut on = off.clone();
        on["by_platform"]["android"]["requests_propagated"] = json!(4);
        on["requests"]["by_platform"] = json!({ "android": { "examined": 2, "joined_server": 0 } });
        on["requests"]["examined"] = json!(2);
        let p = judge(&on, &[report(Some("off"))]);
        assert_eq!(p.status, Status::Missing, "evidence of propagation wins over what the SDK says: {:?}", p.reason);
        assert!(p.fix.unwrap().contains("tracePropagationTargets"));
        // An app error whose trace the backend continued proves it, with or without a request event.
        let joined = json!({ "by_platform": { "android": { "errors": 1, "examined": 1, "joined_server": 1, "unpropagated_errors": 0,
                                                           "requests_propagated": 0, "requests_not_propagated": 0 } },
                             "requests": { "examined": 0, "joined_server": 0, "by_platform": {} }, "server_events_in_window": 1 });
        assert_eq!(judge(&joined, &[report(None)]).status, Status::Proven);
        // A browser is judged as before, on the whole evidence: the same counts fail.
        let mut i = inputs(&k, &[], &s, &g);
        i.trace = Some(&off);
        assert_eq!(evaluate(&i).parts.into_iter().find(|p| p.id == "trace_link").unwrap().status, Status::Missing);
    }

    #[test]
    fn an_expected_kind_is_confirmed_missing_only_on_later_data() {
        let prev: BTreeMap<String, i64> = [("navigation".to_string(), 100), ("session".to_string(), 900)].into();
        let s = json!({});
        // 20 events: navigation predicted 2 — a candidate, not missing.
        let k: BTreeMap<String, i64> = [("session".to_string(), 20)].into();
        let g = json!({});
        let mut i = inputs(&k, &[], &s, &g);
        i.previous = Some(("web@1", &prev));
        let (p, gate) = expected_kinds(&i);
        assert_eq!(p.status, Status::Unknown);
        assert_eq!(gate["navigation"]["at_total"], 20);
        // 60 events later: 6 predicted on data after the candidate look → missing.
        let k2: BTreeMap<String, i64> = [("session".to_string(), 80)].into();
        let mut i = inputs(&k2, &[], &s, &gate);
        i.previous = Some(("web@1", &prev));
        let (p, _) = expected_kinds(&i);
        assert_eq!(p.status, Status::Missing, "{:?}", p.reason);
        // One look with 200 events and none: 20 predicted, missing at once.
        let k3: BTreeMap<String, i64> = [("session".to_string(), 200)].into();
        let empty = json!({});
        let mut i = inputs(&k3, &[], &s, &empty);
        i.previous = Some(("web@1", &prev));
        assert_eq!(expected_kinds(&i).0.status, Status::Missing);
    }
}

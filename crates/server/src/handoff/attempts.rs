//! Fix attempts: validation of what a reporter sends and the stage an attempt is shown in
//! ("PR #12 merged in release app@1.2.4 → awaiting traffic"). Pure; storage is
//! `argus_storage_postgres::fix_attempts`, the handlers are in `api.rs`.

use serde::Deserialize;
use serde_json::{Value, json};

pub(crate) const MAX_SUMMARY_CHARS: usize = 4000;
const MAX_URL_CHARS: usize = 500;
const MAX_NAME_CHARS: usize = 200;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegisterBody {
    pub pr_url: Option<String>,
    pub commit_sha: Option<String>,
    pub branch: Option<String>,
    pub agent: Option<String>,
    pub summary: Option<String>,
    pub handoff_digest: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateBody {
    pub state: Option<String>,
    pub pr_url: Option<String>,
    pub merge_commit_sha: Option<String>,
    pub release: Option<String>,
}

fn present(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn hex_ok(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// An https URL without credentials. Only the shape is checked: Argus stores the link and shows
/// it, it never fetches it.
fn pr_url_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.chars().count() <= MAX_URL_CHARS
        && !authority.is_empty()
        && !authority.contains('@')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>' | '`' | '\\'))
}

/// `…/pull/12`, `…/pulls/12`, `…/merge_requests/12`, `…/pull-requests/12` → 12. Display only.
pub(crate) fn pr_number(url: &str) -> Option<i32> {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    while let Some(seg) = segments.next() {
        if matches!(seg, "pull" | "pulls" | "merge_requests" | "pull-requests") {
            return segments.next().and_then(|n| n.parse::<i32>().ok()).filter(|n| *n > 0);
        }
    }
    None
}

fn name_ok(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.chars().any(char::is_control)
}

fn sha(v: Option<String>, field: &str) -> Result<Option<String>, String> {
    match present(v) {
        Some(s) if hex_ok(&s, 7, 64) => Ok(Some(s.to_ascii_lowercase())),
        Some(_) => Err(format!("{field} must be 7 to 64 hexadecimal characters")),
        None => Ok(None),
    }
}

fn url(v: Option<String>) -> Result<Option<String>, String> {
    match present(v) {
        Some(u) if pr_url_ok(&u) => Ok(Some(u)),
        Some(_) => Err(format!("pr_url must be an https URL without credentials, at most {MAX_URL_CHARS} characters")),
        None => Ok(None),
    }
}

impl RegisterBody {
    /// Normalizes and checks the report. Lengths are refused, not cut: a silently shortened
    /// summary would be a different statement than the one the reporter made.
    pub(crate) fn validated(self) -> Result<Self, String> {
        let pr_url = url(self.pr_url)?;
        let commit_sha = sha(self.commit_sha, "commit_sha")?;
        if pr_url.is_none() && commit_sha.is_none() {
            return Err("send pr_url, commit_sha, or both: an attempt must point at a change".into());
        }
        let branch = present(self.branch);
        if let Some(b) = &branch
            && (!name_ok(b, MAX_NAME_CHARS) || b.starts_with('-') || b.chars().any(char::is_whitespace))
        {
            return Err(format!("branch must be a git branch name of at most {MAX_NAME_CHARS} characters"));
        }
        let agent = present(self.agent);
        if agent.as_deref().is_some_and(|a| !name_ok(a, MAX_NAME_CHARS)) {
            return Err(format!("agent must be at most {MAX_NAME_CHARS} characters without control characters"));
        }
        let summary = present(self.summary);
        if summary.as_deref().is_some_and(|s| s.chars().count() > MAX_SUMMARY_CHARS) {
            return Err(format!("summary must be at most {MAX_SUMMARY_CHARS} characters"));
        }
        let handoff_digest = present(self.handoff_digest).map(|d| d.to_ascii_lowercase());
        if handoff_digest.as_deref().is_some_and(|d| !hex_ok(d, 64, 64)) {
            return Err("handoff_digest must be the 64 hexadecimal characters of a handoff's `digest`".into());
        }
        Ok(RegisterBody { pr_url, commit_sha, branch, agent, summary, handoff_digest })
    }
}

impl UpdateBody {
    pub(crate) fn validated(self) -> Result<Self, String> {
        let state = present(self.state);
        if let Some(s) = &state
            && !matches!(s.as_str(), "merged" | "abandoned")
        {
            return Err("state must be merged or abandoned (an attempt starts as opened and only moves forward)".into());
        }
        let release = present(self.release);
        if release.as_deref().is_some_and(|r| !name_ok(r, MAX_NAME_CHARS)) {
            return Err(format!("release must be at most {MAX_NAME_CHARS} characters without control characters"));
        }
        let out = UpdateBody { state, pr_url: url(self.pr_url)?, merge_commit_sha: sha(self.merge_commit_sha, "merge_commit_sha")?, release };
        if out.state.is_none() && out.pr_url.is_none() && out.merge_commit_sha.is_none() && out.release.is_none() {
            return Err("nothing to change: send state, pr_url, merge_commit_sha or release".into());
        }
        Ok(out)
    }
}

/// What a CI step reports after a merge or a deploy: which change (any of pull request URL,
/// branch, commit) and what happened to it.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReportWire {
    pr_url: Option<String>,
    branch: Option<String>,
    commit_sha: Option<String>,
    state: Option<String>,
    merge_commit_sha: Option<String>,
    release: Option<String>,
}

pub(crate) struct ReportBody {
    pub pr_url: Option<String>,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub update: UpdateBody,
}

impl ReportWire {
    pub(crate) fn validated(self) -> Result<ReportBody, String> {
        let pr_url = url(self.pr_url)?;
        let commit_sha = sha(self.commit_sha, "commit_sha")?;
        let branch = present(self.branch);
        if let Some(b) = &branch
            && (!name_ok(b, MAX_NAME_CHARS) || b.starts_with('-') || b.chars().any(char::is_whitespace))
        {
            return Err(format!("branch must be a git branch name of at most {MAX_NAME_CHARS} characters"));
        }
        if pr_url.is_none() && branch.is_none() && commit_sha.is_none() {
            return Err("send pr_url, branch or commit_sha: the report must name the change".into());
        }
        // The pull request is how the change is found here, not a field to record.
        let update = UpdateBody { state: self.state, pr_url: None, merge_commit_sha: self.merge_commit_sha, release: self.release }.validated()?;
        Ok(ReportBody { pr_url, branch, commit_sha, update })
    }
}

fn label(a: &Value) -> String {
    match (a["pr_number"].as_i64(), a["pr_url"].as_str(), a["commit_sha"].as_str()) {
        (Some(n), _, _) => format!("PR #{n}"),
        (None, Some(_), _) => "Pull request".to_string(),
        (None, None, Some(sha)) => format!("Commit {}", &sha[..sha.len().min(10)]),
        _ => "Attempt".to_string(),
    }
}

/// Adds `stage`, `status_line` and (for the attempt that is the issue's current fix)
/// `verification` to a stored attempt. `fix_verification` is the issue's, or null.
///
/// Stages: `opened`, `abandoned`, `merged_awaiting_release`, then the fix-verification state
/// (`awaiting_traffic`, `verified`, `recurred`, `not_tracked`), or `superseded` once the issue
/// was reopened or resolved again by something other than this attempt.
pub(crate) fn decorate(attempt: &mut Value, fix_verification: &Value) {
    let what = label(attempt);
    let release = attempt["release"].as_str().map(str::to_string);
    let tracked = attempt["tracks_current_fix"] == true;
    let (stage, line) = match (attempt["state"].as_str().unwrap_or_default(), &release) {
        ("opened", _) => ("opened", format!("{what} open → not merged yet")),
        ("abandoned", _) => ("abandoned", format!("{what} abandoned")),
        ("merged", None) => ("merged_awaiting_release", format!("{what} merged → the release that carries it is not named yet")),
        ("merged", Some(release)) => {
            let merged = format!("{what} merged in release {release}");
            let v = fix_verification;
            let unit = if v["basis"] == "events" { "events" } else { "sessions" };
            match v["state"].as_str().filter(|_| tracked) {
                Some("awaiting_traffic") => (
                    "awaiting_traffic",
                    match (v["exposure_since_fix"].as_i64(), v["required_exposure"].as_i64()) {
                        (Some(since), Some(required)) => format!("{merged} → awaiting traffic ({since} of {required} {unit})"),
                        _ => format!("{merged} → awaiting traffic (no pre-fix rate is known, so it cannot be verified)"),
                    },
                ),
                Some("verified") => {
                    ("verified", format!("{merged} → verified ({} {unit} without a recurrence)", v["exposure_since_fix"].as_i64().unwrap_or(0)))
                }
                Some("recurred") => (
                    "recurred",
                    match v["recurrence"]["release"].as_str() {
                        Some(r) => format!("{merged} → recurred in release {r}"),
                        None => format!("{merged} → recurred"),
                    },
                ),
                Some("not_tracked") => ("not_tracked", format!("{merged} → not tracked (no traffic baseline)")),
                _ => ("superseded", format!("{merged} → superseded (the issue was reopened or resolved again since)")),
            }
        }
        _ => ("opened", what),
    };
    attempt["stage"] = json!(stage);
    attempt["status_line"] = json!(line);
    attempt["verification"] = if tracked && fix_verification.is_object() {
        let v = fix_verification;
        json!({ "state": v["state"], "basis": v["basis"], "required_exposure": v["required_exposure"], "exposure_since_fix": v["exposure_since_fix"],
                "remaining_exposure": v["remaining_exposure"], "recurrence": v["recurrence"] })
    } else {
        Value::Null
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn register(v: Value) -> Result<RegisterBody, String> {
        serde_json::from_value::<RegisterBody>(v).map_err(|e| e.to_string())?.validated()
    }

    #[test]
    fn a_report_must_point_at_a_change_and_carry_no_credentials() {
        let ok = register(
            json!({ "pr_url": " https://github.com/acme/app/pull/12 ", "commit_sha": "ABCDEF1234", "branch": "argus/fix-7", "agent": "x", "summary": "s" }),
        )
        .unwrap();
        assert_eq!((ok.pr_url.as_deref(), ok.commit_sha.as_deref()), (Some("https://github.com/acme/app/pull/12"), Some("abcdef1234")));
        assert!(register(json!({ "commit_sha": "abcdef1" })).is_ok());
        for bad in [
            json!({}),
            json!({ "branch": "x" }),
            json!({ "pr_url": "http://github.com/acme/app/pull/1" }),
            json!({ "pr_url": "https://user:token@github.com/acme/app/pull/1" }),
            json!({ "pr_url": "https://github.com/a b" }),
            json!({ "pr_url": "https:///pull/1" }),
            json!({ "pr_url": "javascript:alert(1)" }),
            json!({ "commit_sha": "zzzzzzz" }),
            json!({ "commit_sha": "abc" }),
            json!({ "commit_sha": "abcdef1", "branch": "--force" }),
            json!({ "commit_sha": "abcdef1", "branch": "a b" }),
            json!({ "commit_sha": "abcdef1", "summary": "x".repeat(MAX_SUMMARY_CHARS + 1) }),
            json!({ "commit_sha": "abcdef1", "handoff_digest": "short" }),
            json!({ "commit_sha": "abcdef1", "state": "merged" }),
        ] {
            assert!(register(bad.clone()).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn pr_numbers_are_read_from_the_usual_url_shapes() {
        assert_eq!(pr_number("https://github.com/acme/app/pull/12"), Some(12));
        assert_eq!(pr_number("https://gitlab.com/acme/app/-/merge_requests/7?x=1"), Some(7));
        assert_eq!(pr_number("https://bitbucket.org/acme/app/pull-requests/3/diff"), Some(3));
        assert_eq!(pr_number("https://example.com/acme/app/changes/3"), None);
        assert_eq!(pr_number("https://github.com/acme/app/pull/abc"), None);
    }

    #[test]
    fn updates_only_move_forward() {
        let update = |v: Value| serde_json::from_value::<UpdateBody>(v).map_err(|e| e.to_string()).and_then(UpdateBody::validated);
        assert!(update(json!({ "state": "merged", "release": "app@1.2.4", "merge_commit_sha": "abcdef12" })).is_ok());
        assert!(update(json!({ "state": "opened" })).is_err());
        assert!(update(json!({})).is_err());
        assert!(update(json!({ "state": "merged", "issue_id": "x" })).is_err());
        assert!(update(json!({ "release": "a\u{0}b" })).is_err());
    }

    #[test]
    fn the_stage_follows_the_fix_verification_of_the_issue() {
        let attempt = |state: &str, release: Option<&str>, tracked: bool| json!({ "state": state, "pr_number": 12, "pr_url": "https://x/pull/12", "release": release, "tracks_current_fix": tracked });
        let stage = |mut a: Value, v: Value| {
            decorate(&mut a, &v);
            (a["stage"].as_str().unwrap().to_string(), a["status_line"].as_str().unwrap().to_string(), a["verification"].clone())
        };
        assert_eq!(stage(attempt("opened", None, false), Value::Null).0, "opened");
        assert_eq!(stage(attempt("abandoned", None, false), Value::Null).1, "PR #12 abandoned");
        assert_eq!(stage(attempt("merged", None, false), Value::Null).0, "merged_awaiting_release");

        let waiting = json!({ "state": "awaiting_traffic", "basis": "sessions", "required_exposure": 30, "exposure_since_fix": 12, "remaining_exposure": 18 });
        let (s, line, v) = stage(attempt("merged", Some("app@1.2.4"), true), waiting.clone());
        assert_eq!((s.as_str(), line.as_str()), ("awaiting_traffic", "PR #12 merged in release app@1.2.4 → awaiting traffic (12 of 30 sessions)"));
        assert_eq!(v["remaining_exposure"], 18);
        let (s, line, _) = stage(attempt("merged", Some("app@1.2.4"), true), json!({ "state": "verified", "basis": "events", "exposure_since_fix": 300 }));
        assert_eq!((s.as_str(), line.as_str()), ("verified", "PR #12 merged in release app@1.2.4 → verified (300 events without a recurrence)"));
        let (s, line, _) = stage(attempt("merged", Some("app@1.2.4"), true), json!({ "state": "recurred", "recurrence": { "release": "app@1.2.5" } }));
        assert_eq!((s.as_str(), line.as_str()), ("recurred", "PR #12 merged in release app@1.2.4 → recurred in release app@1.2.5"));
        // Somebody reopened or re-resolved the issue: its verification is no longer this attempt's.
        let (s, _, v) = stage(attempt("merged", Some("app@1.2.4"), false), waiting);
        assert_eq!((s.as_str(), v), ("superseded", Value::Null));
        // Without a PR the commit names the attempt.
        let mut bare = json!({ "state": "opened", "commit_sha": "0123456789abcdef", "tracks_current_fix": false });
        decorate(&mut bare, &Value::Null);
        assert_eq!(bare["status_line"], "Commit 0123456789 open → not merged yet");
    }
}

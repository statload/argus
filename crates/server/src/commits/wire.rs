//! The commit upload (docs/protocol/commits-v1.md): shape, bounds and normalization.
//!
//! Everything a build sends is untrusted input. Nothing is cut silently: the build truncates
//! and says so (`files_truncated`, `hunks_truncated`, `range.complete: false`); an upload that
//! is over a limit anyway is refused whole. What is not in these structs is not stored — there
//! is no field that could carry file contents.

use argus_storage_postgres::commits::{Commit, OwnerRule};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

pub const COMMITS_SCHEMA_VERSION: u32 = 1;
/// The whole request body.
pub const MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_COMMITS: usize = 500;
pub const MAX_FILES_PER_COMMIT: usize = 500;
pub const MAX_HUNKS_PER_FILE: usize = 200;
pub const MAX_PARENTS: usize = 8;
pub const MAX_OWNER_RULES: usize = 2000;
pub const MAX_OWNERS_PER_RULE: usize = 20;
pub const MAX_SUBJECT_CHARS: usize = 300;
pub const MAX_BODY_CHARS: usize = 4000;
pub const MAX_PATH_BYTES: usize = 1024;
pub const MAX_NAME_CHARS: usize = 200;
const MAX_EMAIL_CHARS: usize = 320;
const MAX_PATTERN_CHARS: usize = 500;
/// No source file has more lines than this; larger numbers are garbage.
const MAX_LINE: u64 = 50_000_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upload {
    pub schema_version: u32,
    pub head_sha: String,
    #[serde(default)]
    pub base_sha: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub path_prefix: Option<String>,
    pub identity: String,
    pub range: RangeDecl,
    pub commits: Vec<CommitIn>,
    #[serde(default)]
    pub owners: Option<OwnersIn>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RangeDecl {
    pub complete: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorIn {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitIn {
    pub sha: String,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub author: Option<AuthorIn>,
    #[serde(default)]
    pub committed_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub files: Vec<FileIn>,
    #[serde(default)]
    pub files_truncated: bool,
    #[serde(default)]
    pub diff_unavailable: Option<String>,
    #[serde(default)]
    pub parent_diffs: Option<Vec<ParentDiffIn>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileIn {
    pub path: String,
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// `[new_start, new_count, old_start, old_count]`; a merge's own changes have no old side.
    #[serde(default)]
    pub hunks: Vec<Vec<u64>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hunks_truncated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ParentDiffIn {
    pub parent: String,
    #[serde(default)]
    pub files: Vec<FileIn>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub files_truncated: bool,
    /// Why the build could not send this diff (too large, timed out).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnersIn {
    pub source: String,
    pub rules: Vec<RuleIn>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub skipped_lines: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleIn {
    pub pattern: String,
    #[serde(default)]
    pub owners: Vec<String>,
    #[serde(default)]
    pub line: Option<u32>,
}

/// A checked upload, ready for storage.
#[derive(Debug)]
pub struct Checked {
    pub head_sha: String,
    pub base_sha: Option<String>,
    pub range_complete: bool,
    pub range_reason: Option<String>,
    pub platform: Option<String>,
    pub environment: Option<String>,
    pub path_prefix: String,
    pub identity: String,
    pub commits: Vec<Commit>,
    pub owners_source: Option<String>,
    pub owners_truncated: bool,
    pub rules: Vec<OwnerRule>,
}

fn sha(s: &str, field: &str) -> Result<String, String> {
    let s = s.trim().to_ascii_lowercase();
    if (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(s)
    } else {
        Err(format!("{field} must be a full commit id (40 or 64 hexadecimal characters)"))
    }
}

fn plain(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

fn optional(v: Option<String>, max: usize, field: &str) -> Result<Option<String>, String> {
    match v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        Some(s) if plain(&s, max) => Ok(Some(s)),
        Some(_) => Err(format!("{field} must be at most {max} characters without control characters")),
        None => Ok(None),
    }
}

/// A release name as it appears in a URL path and in events.
pub fn release_ok(release: &str) -> bool {
    plain(release, MAX_NAME_CHARS) && release.trim() == release
}

/// A repository-relative path: no root, no `..`, no control characters.
fn repo_path(p: &str, field: &str) -> Result<(), String> {
    let bad = p.is_empty()
        || p.len() > MAX_PATH_BYTES
        || p.starts_with('/')
        || p.chars().any(char::is_control)
        || p.split('/').any(|seg| seg == ".." || seg == "." || seg.is_empty());
    if bad { Err(format!("{field} must be a repository-relative path of at most {MAX_PATH_BYTES} bytes")) } else { Ok(()) }
}

fn files(list: &[FileIn], what: &str) -> Result<(), String> {
    if list.len() > MAX_FILES_PER_COMMIT {
        return Err(format!("{what} lists {} files (limit {MAX_FILES_PER_COMMIT}); send the first ones with files_truncated", list.len()));
    }
    for f in list {
        repo_path(&f.path, "files[].path")?;
        match (f.change.as_str(), &f.old_path) {
            ("renamed", Some(old)) => repo_path(old, "files[].old_path")?,
            ("renamed", None) => return Err(format!("{what}: a renamed file needs old_path")),
            ("added" | "modified" | "deleted", None) => {}
            ("added" | "modified" | "deleted", Some(_)) => return Err(format!("{what}: old_path belongs to a renamed file only")),
            (other, _) => return Err(format!("{what}: change must be added, modified, deleted or renamed, not {other:?}")),
        }
        if f.hunks.len() > MAX_HUNKS_PER_FILE {
            return Err(format!("{what}: {} has {} hunks (limit {MAX_HUNKS_PER_FILE}); send the first ones with hunks_truncated", f.path, f.hunks.len()));
        }
        for h in &f.hunks {
            if !(h.len() == 2 || h.len() == 4) || h.iter().any(|n| *n > MAX_LINE) {
                return Err(format!("{what}: a hunk is [new_start, new_count] or [new_start, new_count, old_start, old_count]"));
            }
        }
    }
    Ok(())
}

impl Upload {
    /// Checks every bound and normalizes. The declared `identity` is binding: author fields
    /// beyond it are dropped here, so a misconfigured client cannot store more personal data
    /// than its own configuration says.
    pub fn checked(self) -> Result<Checked, String> {
        if self.schema_version != COMMITS_SCHEMA_VERSION {
            return Err(format!("schema_version must be {COMMITS_SCHEMA_VERSION}"));
        }
        let head_sha = sha(&self.head_sha, "head_sha")?;
        let base_sha = self.base_sha.as_deref().map(|s| sha(s, "base_sha")).transpose()?;
        if !matches!(self.identity.as_str(), "none" | "name" | "name+email") {
            return Err("identity must be none, name or name+email".into());
        }
        let (keep_name, keep_email) = (self.identity != "none", self.identity == "name+email");
        if let Some(p) = &self.platform
            && !matches!(p.as_str(), "ios" | "android" | "web" | "node")
        {
            return Err("platform must be ios, android, web or node".into());
        }
        let environment = optional(self.environment, MAX_NAME_CHARS, "environment")?;
        let path_prefix = self.path_prefix.unwrap_or_default().trim_matches('/').to_string();
        if !path_prefix.is_empty() {
            repo_path(&path_prefix, "path_prefix")?;
        }
        let range_reason = optional(self.range.reason, 100, "range.reason")?;
        if self.commits.len() > MAX_COMMITS {
            return Err(format!("{} commits (limit {MAX_COMMITS}); send the newest ones with range.complete: false", self.commits.len()));
        }

        let mut seen: HashSet<String> = HashSet::new();
        let mut commits = Vec::with_capacity(self.commits.len());
        for c in self.commits {
            let id = sha(&c.sha, "commits[].sha")?;
            if !seen.insert(id.clone()) {
                return Err(format!("commit {id} is listed twice"));
            }
            if c.parents.len() > MAX_PARENTS {
                return Err(format!("commit {id} has {} parents (limit {MAX_PARENTS})", c.parents.len()));
            }
            let parents = c.parents.iter().map(|p| sha(p, "commits[].parents[]")).collect::<Result<Vec<_>, _>>()?;
            let subject = c.subject.trim().to_string();
            if subject.chars().count() > MAX_SUBJECT_CHARS || subject.chars().any(char::is_control) {
                return Err(format!("commit {id}: subject must be one line of at most {MAX_SUBJECT_CHARS} characters"));
            }
            let body = c.body.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
            if body.as_deref().is_some_and(|b| b.chars().count() > MAX_BODY_CHARS || b.chars().any(|ch| ch.is_control() && ch != '\n' && ch != '\t')) {
                return Err(format!("commit {id}: body must be at most {MAX_BODY_CHARS} characters"));
            }
            let (name, email) = c.author.map_or((None, None), |a| (a.name, a.email));
            let author_name = optional(name, MAX_NAME_CHARS, "author.name")?.filter(|_| keep_name);
            let author_email = optional(email, MAX_EMAIL_CHARS, "author.email")?.filter(|_| keep_email);
            files(&c.files, &format!("commit {id}"))?;
            let diff_unavailable = optional(c.diff_unavailable, 100, "diff_unavailable")?;
            let parent_diffs = match c.parent_diffs {
                None => None,
                Some(_) if parents.len() < 2 => return Err(format!("commit {id}: parent_diffs belong to merge commits only")),
                Some(mut diffs) => {
                    if diffs.len() > parents.len() {
                        return Err(format!("commit {id}: more parent_diffs than parents"));
                    }
                    for d in &mut diffs {
                        d.parent = sha(&d.parent, "parent_diffs[].parent")?;
                        if !parents.contains(&d.parent) {
                            return Err(format!("commit {id}: parent_diffs names {}, which is not a parent", d.parent));
                        }
                        d.unavailable = optional(d.unavailable.take(), 100, "parent_diffs[].unavailable")?;
                        files(&d.files, &format!("commit {id} (diff against {})", d.parent))?;
                    }
                    Some(json!(diffs))
                }
            };
            commits.push(Commit {
                sha: id,
                parents,
                author_name,
                author_email,
                committed_at: c.committed_at,
                subject,
                body,
                files: json!(c.files),
                files_truncated: c.files_truncated,
                parent_diffs,
                diff_unavailable,
            });
        }
        if base_sha.as_ref().is_some_and(|b| seen.contains(b)) {
            return Err("base_sha is the commit the range starts after; it must not be listed in commits".into());
        }
        let same_commit = base_sha.as_ref() == Some(&head_sha);
        match (commits.is_empty(), same_commit) {
            (true, true) => {}
            (true, false) => return Err("commits is empty: the list must contain head_sha (an empty range is base_sha == head_sha)".into()),
            (false, true) => return Err("base_sha equals head_sha, so the range is empty, but commits are listed".into()),
            (false, false) if !seen.contains(&head_sha) => return Err("head_sha must be one of the listed commits".into()),
            (false, false) => {}
        }
        // Without a base there is no "since": the list is the last few commits, not a range.
        let range_complete = self.range.complete && base_sha.is_some();

        let (mut owners_source, mut owners_truncated, mut rules) = (None, false, Vec::new());
        if let Some(o) = self.owners {
            if !plain(&o.source, MAX_NAME_CHARS) {
                return Err("owners.source must name the CODEOWNERS file".into());
            }
            if o.rules.len() > MAX_OWNER_RULES {
                return Err(format!("{} owner rules (limit {MAX_OWNER_RULES}); send the first ones with owners.truncated", o.rules.len()));
            }
            for r in o.rules {
                if !plain(&r.pattern, MAX_PATTERN_CHARS) {
                    return Err(format!("owner pattern must be 1 to {MAX_PATTERN_CHARS} characters"));
                }
                if r.owners.len() > MAX_OWNERS_PER_RULE || r.owners.iter().any(|w| !plain(w, MAX_NAME_CHARS) || w.chars().any(char::is_whitespace)) {
                    return Err(format!("an owner rule has at most {MAX_OWNERS_PER_RULE} owners of at most {MAX_NAME_CHARS} characters, without whitespace"));
                }
                rules.push(OwnerRule { pattern: r.pattern, owners: r.owners, line: r.line.and_then(|l| i32::try_from(l).ok()) });
            }
            owners_source = Some(o.source);
            owners_truncated = o.truncated;
        }
        Ok(Checked {
            head_sha,
            base_sha,
            range_complete,
            range_reason,
            platform: self.platform,
            environment,
            path_prefix,
            identity: self.identity,
            commits,
            owners_source,
            owners_truncated,
            rules,
        })
    }
}

/// The documented bounds, returned with every answer that depends on them.
pub fn limits() -> Value {
    json!({
        "max_upload_bytes": MAX_UPLOAD_BYTES, "max_commits": MAX_COMMITS, "max_files_per_commit": MAX_FILES_PER_COMMIT,
        "max_hunks_per_file": MAX_HUNKS_PER_FILE, "max_parents": MAX_PARENTS, "max_owner_rules": MAX_OWNER_RULES,
        "max_owners_per_rule": MAX_OWNERS_PER_RULE, "max_subject_chars": MAX_SUBJECT_CHARS, "max_body_chars": MAX_BODY_CHARS,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccc";

    fn upload(patch: Value) -> Result<Checked, String> {
        let mut body = json!({
            "schema_version": 1, "head_sha": B, "base_sha": A, "identity": "name", "range": { "complete": true },
            "commits": [{ "sha": B, "parents": [A], "author": { "name": "Ada", "email": "ada@example.com" }, "committed_at": "2026-11-13T10:00:00Z",
                          "subject": "Tighten the offer limit",
                          "files": [{ "path": "src/offer.ts", "change": "modified", "hunks": [[14, 3, 14, 2]] }] }],
        });
        for (k, v) in patch.as_object().unwrap() {
            body[k] = v.clone();
        }
        serde_json::from_value::<Upload>(body).map_err(|e| e.to_string())?.checked()
    }

    #[test]
    fn the_declared_identity_mode_limits_what_is_stored() {
        let c = upload(json!({})).unwrap();
        assert_eq!((c.commits[0].author_name.as_deref(), c.commits[0].author_email.as_deref()), (Some("Ada"), None));
        let c = upload(json!({ "identity": "name+email" })).unwrap();
        assert_eq!(c.commits[0].author_email.as_deref(), Some("ada@example.com"));
        let c = upload(json!({ "identity": "none" })).unwrap();
        assert_eq!((c.commits[0].author_name.as_deref(), c.commits[0].author_email.as_deref()), (None, None));
        assert!(upload(json!({ "identity": "hash" })).is_err());
    }

    #[test]
    fn a_range_is_consistent_or_refused() {
        // An empty range is two releases built from one commit.
        let same = upload(json!({ "head_sha": A, "commits": [] })).unwrap();
        assert!(same.commits.is_empty() && same.range_complete);
        assert!(upload(json!({ "commits": [] })).unwrap_err().contains("must contain head_sha"));
        assert!(upload(json!({ "head_sha": C })).unwrap_err().contains("head_sha must be one of the listed commits"));
        assert!(upload(json!({ "base_sha": B })).unwrap_err().contains("must not be listed"));
        // No base: the list is a lookback, never a complete range, whatever the client claims.
        assert!(!upload(json!({ "base_sha": null })).unwrap().range_complete);
        assert!(upload(json!({ "head_sha": "abc123" })).unwrap_err().contains("full commit id"));
        assert!(upload(json!({ "schema_version": 2 })).is_err());
    }

    #[test]
    fn nothing_over_a_limit_and_nothing_unknown_is_accepted() {
        let commit = |files: Value| json!([{ "sha": B, "parents": [A], "subject": "s", "files": files }]);
        let file = |patch: Value| {
            let mut f = json!({ "path": "src/a.ts", "change": "modified", "hunks": [[1, 1, 1, 1]] });
            for (k, v) in patch.as_object().unwrap() {
                f[k] = v.clone();
            }
            json!([f])
        };
        for (bad, why) in [
            (file(json!({ "path": "/etc/passwd" })), "repository-relative"),
            (file(json!({ "path": "src/../../x" })), "repository-relative"),
            (file(json!({ "change": "copied" })), "change must be"),
            (file(json!({ "change": "renamed" })), "needs old_path"),
            (file(json!({ "old_path": "b.ts" })), "renamed file only"),
            (file(json!({ "hunks": [[1, 2, 3]] })), "a hunk is"),
            (file(json!({ "hunks": vec![json!([1, 1, 1, 1]); MAX_HUNKS_PER_FILE + 1] })), "hunks_truncated"),
            (json!(vec![json!({ "path": "a", "change": "added" }); MAX_FILES_PER_COMMIT + 1]), "files_truncated"),
            // There is no field for file contents.
            (file(json!({ "content": "const secret = 1" })), "unknown field"),
            (file(json!({ "patch": "@@ -1 +1 @@" })), "unknown field"),
        ] {
            let err = upload(json!({ "commits": commit(bad) })).err().unwrap_or_else(|| panic!("accepted: {why}"));
            assert!(err.contains(why), "{err} (expected {why})");
        }
        let many: Vec<Value> = (0..=MAX_COMMITS).map(|n| json!({ "sha": format!("{n:040x}"), "subject": "s" })).collect();
        assert!(upload(json!({ "head_sha": format!("{:040x}", 0), "base_sha": null, "commits": many })).unwrap_err().contains("limit 500"));
        assert!(upload(json!({ "commits": [{ "sha": B, "subject": "two\nlines" }] })).unwrap_err().contains("one line"));
        assert!(upload(json!({ "commits": [{ "sha": B, "parents": [A], "parent_diffs": [] }] })).unwrap_err().contains("merge commits only"));
        assert!(upload(json!({ "diff": "x" })).unwrap_err().contains("unknown field"));
    }

    #[test]
    fn merges_and_owner_rules_are_normalized() {
        let merge = json!([
            { "sha": C, "parents": [B, A], "subject": "Merge", "files": [{ "path": "src/a.ts", "change": "modified", "hunks": [[4, 2]] }],
              "parent_diffs": [{ "parent": B.to_uppercase(), "files": [{ "path": "src/a.ts", "change": "modified", "hunks": [[4, 2, 4, 1]] }] },
                               { "parent": A, "unavailable": "too_large" }] },
            { "sha": B, "parents": [A], "subject": "work", "diff_unavailable": "shallow_boundary" },
        ]);
        let owners =
            json!({ "source": ".github/CODEOWNERS", "rules": [{ "pattern": "*", "owners": ["@org/all"], "line": 1 }, { "pattern": "/gen/", "owners": [] }] });
        let c =
            upload(json!({ "head_sha": C, "base_sha": null, "range": { "complete": false, "reason": "shallow_clone" }, "commits": merge, "owners": owners }))
                .unwrap();
        assert_eq!(c.commits[0].parent_diffs.as_ref().unwrap()[0]["parent"], B);
        assert_eq!(c.commits[0].parent_diffs.as_ref().unwrap()[1]["unavailable"], "too_large");
        assert_eq!(c.commits[1].diff_unavailable.as_deref(), Some("shallow_boundary"));
        assert_eq!((c.range_reason.as_deref(), c.rules.len(), c.rules[1].owners.len()), (Some("shallow_clone"), 2, 0));
        assert!(upload(json!({ "owners": { "source": "CODEOWNERS", "rules": [{ "pattern": "*", "owners": ["two words"] }] } })).is_err());
        assert!(
            upload(json!({ "commits": [{ "sha": B, "parents": [A, C], "parent_diffs": [{ "parent": "d".repeat(40) }] }] }))
                .unwrap_err()
                .contains("not a parent")
        );
    }
}

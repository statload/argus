//! Fix attempts: somebody else's pull request or commit, reported as an attempt to fix an issue
//! (P3 F12 / F3; docs/adr/0010). Argus stores the report and, once the release that carries the
//! change is named, ties it to fix verification. It never talks to the repository.

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

/// More than this per issue is refused: the list is returned whole in the issue's handoff.
pub const MAX_ATTEMPTS_PER_ISSUE: i64 = 50;

/// `tracks_current_fix`: the attempt named the release the issue is currently resolved in, so
/// the issue's fix verification is this attempt's verification. False again as soon as someone
/// reopens or re-resolves the issue by hand (`resolved_at` moves or is cleared).
const ATTEMPT_JSON: &str = r#"
  jsonb_build_object(
    'id', a.id, 'issue_id', ci.id, 'state', a.state, 'pr_url', a.pr_url, 'pr_number', a.pr_number,
    'commit_sha', a.commit_sha, 'branch', a.branch, 'agent', a.agent, 'summary', a.summary,
    'merge_commit_sha', a.merge_commit_sha, 'release', a.release, 'handoff_digest', a.handoff_digest,
    'created_by', a.created_by, 'created_at', a.created_at, 'updated_at', a.updated_at,
    'merged_at', a.merged_at, 'abandoned_at', a.abandoned_at, 'released_at', a.released_at,
    'tracks_current_fix', (a.tracked_resolved_at IS NOT NULL AND a.tracked_resolved_at = ci.resolved_at))"#;

/// An attempt reported against an issue that was since merged into another one belongs to the
/// surviving issue (`ci`).
const ATTEMPT_FROM: &str = "FROM fix_attempts a JOIN issues oi ON oi.id = a.issue_id JOIN issues ci ON ci.id = COALESCE(oi.merged_into, oi.id)";

pub struct NewAttempt<'a> {
    pub pr_url: Option<&'a str>,
    pub pr_number: Option<i32>,
    pub commit_sha: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub handoff_digest: Option<&'a str>,
    pub created_by: &'a str,
}

pub enum Registered {
    Created(Value),
    /// The same pull request (or, without one, the same commit) was reported before.
    Existing(Value),
    LimitReached,
}

async fn find(tx: &mut Tx, project_id: Uuid, id: Uuid) -> Result<Option<Value>> {
    let sql = format!("SELECT {ATTEMPT_JSON} {ATTEMPT_FROM} WHERE a.project_id = $1 AND a.id = $2");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(id).fetch_optional(&mut **tx).await?;
    Ok(row.map(|r| r.get(0)))
}

pub async fn get(tx: &mut Tx, project_id: Uuid, id: Uuid) -> Result<Option<Value>> {
    find(tx, project_id, id).await
}

/// Attempts of an issue, newest first.
pub async fn list(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {ATTEMPT_JSON} {ATTEMPT_FROM}
         WHERE a.project_id = $1 AND ci.id = $2 AND a.issue_id IN (SELECT m.id FROM issues m WHERE m.id = $2 OR m.merged_into = $2)
         ORDER BY a.created_at DESC, a.id DESC LIMIT $3"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).bind(MAX_ATTEMPTS_PER_ISSUE).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// At most this many attempts are changed by one CI report.
pub const MAX_REPORT_MATCHES: i64 = 20;

/// Attempts of the project that name a change: the same pull request URL, the same branch, or a
/// commit id where one is a prefix of the other (a CI system knows the full id; a reporter may
/// have sent a short one). Abandoned attempts are not matched: a CI report cannot revive one.
/// `(issue the attempt is reported against, attempt id)`, oldest first.
pub async fn find_by_change(tx: &mut Tx, project_id: Uuid, pr_url: Option<&str>, branch: Option<&str>, commit_sha: Option<&str>) -> Result<Vec<(Uuid, Uuid)>> {
    let rows = sqlx::query(
        "SELECT issue_id, id FROM fix_attempts
         WHERE project_id = $1 AND state <> 'abandoned'
           AND (($2::text IS NOT NULL AND pr_url = $2)
             OR ($3::text IS NOT NULL AND branch = $3)
             OR ($4::text IS NOT NULL AND commit_sha IS NOT NULL AND (starts_with($4, commit_sha) OR starts_with(commit_sha, $4))))
         ORDER BY created_at, id LIMIT $5",
    )
    .bind(project_id)
    .bind(pr_url)
    .bind(branch)
    .bind(commit_sha)
    .bind(MAX_REPORT_MATCHES)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get("issue_id"), r.get("id"))).collect())
}

/// Registers an attempt. Idempotent on the pull request URL, or on the commit when there is no
/// pull request: the insert and the "already there" answer are one statement each under the
/// unique indexes, so two concurrent reports of the same change yield one row.
pub async fn register(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, new: &NewAttempt<'_>) -> Result<Registered> {
    // Serializes registrations per issue so the limit cannot be passed by a burst.
    sqlx::query("SELECT 1 FROM issues WHERE project_id = $1 AND id = $2 FOR UPDATE").bind(project_id).bind(issue_id).execute(&mut **tx).await?;
    // A fix attempt is a fact of the issue's priority and next steps (docs/adr/0037).
    crate::priority::mark_changed(tx, tenant_id, project_id, issue_id, 0.0).await?;
    let existing: Option<Uuid> = sqlx::query(
        "SELECT id FROM fix_attempts
         WHERE project_id = $1 AND issue_id = $2
           AND (($3::text IS NOT NULL AND pr_url = $3) OR ($3::text IS NULL AND pr_url IS NULL AND commit_sha = $4))",
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(new.pr_url)
    .bind(new.commit_sha)
    .fetch_optional(&mut **tx)
    .await?
    .map(|r| r.get(0));
    if let Some(id) = existing {
        return Ok(find(tx, project_id, id).await?.map_or(Registered::LimitReached, Registered::Existing));
    }
    let count: i64 = sqlx::query("SELECT count(*) FROM fix_attempts WHERE project_id = $1 AND issue_id = $2")
        .bind(project_id)
        .bind(issue_id)
        .fetch_one(&mut **tx)
        .await?
        .get(0);
    if count >= MAX_ATTEMPTS_PER_ISSUE {
        return Ok(Registered::LimitReached);
    }
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO fix_attempts (id, tenant_id, project_id, issue_id, pr_url, pr_number, commit_sha, branch, agent, summary, handoff_digest, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(issue_id)
    .bind(new.pr_url)
    .bind(new.pr_number)
    .bind(new.commit_sha)
    .bind(new.branch)
    .bind(new.agent)
    .bind(new.summary)
    .bind(new.handoff_digest)
    .bind(new.created_by)
    .execute(&mut **tx)
    .await?;
    Ok(find(tx, project_id, id).await?.map_or(Registered::LimitReached, Registered::Created))
}

#[derive(Default)]
pub struct Change<'a> {
    /// `merged` or `abandoned`; `None` keeps the state.
    pub state: Option<&'a str>,
    pub pr_url: Option<&'a str>,
    pub pr_number: Option<i32>,
    pub merge_commit_sha: Option<&'a str>,
    /// The release that carries the fix. Naming it resolves the issue in that release.
    pub release: Option<&'a str>,
}

/// What naming the release did to the issue.
pub struct Resolved {
    pub issue_id: Uuid,
    pub release: String,
    /// `None` when the issue was already resolved in this release (its baseline is kept).
    pub previous_state: Option<String>,
}

pub enum Updated {
    NotFound,
    /// The change contradicts what is recorded; nothing was written.
    Conflict(String),
    Done {
        attempt: Value,
        before: Value,
        resolved: Option<Resolved>,
    },
}

/// Applies a state change. States only move forward (`opened → merged | abandoned`), a pull
/// request URL and a release are each recorded once, and repeating a change that is already
/// recorded is a no-op — so a CI step can be retried blindly.
pub async fn update(tx: &mut Tx, project_id: Uuid, id: Uuid, actor: &str, change: &Change<'_>) -> Result<Updated> {
    let row = sqlx::query("SELECT issue_id, state, pr_url, release FROM fix_attempts WHERE project_id = $1 AND id = $2 FOR UPDATE")
        .bind(project_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(row) = row else { return Ok(Updated::NotFound) };
    sqlx::query("UPDATE issues SET priority_dirty = true, priority_marked_at = clock_timestamp() WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(row.get::<Uuid, _>("issue_id"))
        .execute(&mut **tx)
        .await?;
    let Some(before) = find(tx, project_id, id).await? else { return Ok(Updated::NotFound) };
    let (reported_issue, current): (Uuid, String) = (row.get("issue_id"), row.get("state"));
    let (current_pr, current_release): (Option<String>, Option<String>) = (row.get("pr_url"), row.get("release"));

    let target = change.state.unwrap_or(&current);
    if target != current && current != "opened" {
        return Ok(Updated::Conflict(format!("the attempt is {current}; it cannot become {target}")));
    }
    if let (Some(new), Some(old)) = (change.pr_url, current_pr.as_deref())
        && new != old
    {
        return Ok(Updated::Conflict(format!("the attempt already records the pull request {old}")));
    }
    if (change.release.is_some() || change.merge_commit_sha.is_some()) && target != "merged" {
        return Ok(Updated::Conflict("a merge commit or a release can only be recorded for a merged attempt (send state: merged)".into()));
    }
    if let (Some(new), Some(old)) = (change.release, current_release.as_deref())
        && new != old
    {
        return Ok(Updated::Conflict(format!("the attempt is already recorded as shipped in release {old}")));
    }
    if let Some(url) = change.pr_url.filter(|_| current_pr.is_none()) {
        let taken = sqlx::query("SELECT 1 AS x FROM fix_attempts WHERE issue_id = $1 AND pr_url = $2 AND id <> $3")
            .bind(reported_issue)
            .bind(url)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
        if taken.is_some() {
            return Ok(Updated::Conflict("another attempt of this issue already records that pull request".into()));
        }
    }

    sqlx::query(
        "UPDATE fix_attempts SET
           state = $3,
           merged_at = CASE WHEN $3 = 'merged' THEN COALESCE(merged_at, now()) ELSE merged_at END,
           abandoned_at = CASE WHEN $3 = 'abandoned' THEN COALESCE(abandoned_at, now()) ELSE abandoned_at END,
           pr_url = COALESCE(pr_url, $4), pr_number = COALESCE(pr_number, $5),
           merge_commit_sha = COALESCE($6, merge_commit_sha),
           updated_by = $7, updated_at = now()
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project_id)
    .bind(id)
    .bind(target)
    .bind(change.pr_url)
    .bind(change.pr_number)
    .bind(change.merge_commit_sha)
    .bind(actor)
    .execute(&mut **tx)
    .await?;

    let mut resolved = None;
    if let Some(release) = change.release.filter(|_| current_release.is_none()) {
        let issue = sqlx::query(
            "SELECT ci.id, ci.state, ci.resolved_in_release FROM issues oi JOIN issues ci ON ci.id = COALESCE(oi.merged_into, oi.id)
             WHERE oi.project_id = $1 AND oi.id = $2 FOR UPDATE OF ci",
        )
        .bind(project_id)
        .bind(reported_issue)
        .fetch_one(&mut **tx)
        .await?;
        let issue_id: Uuid = issue.get("id");
        let already = issue.get::<String, _>("state") == "resolved" && issue.get::<Option<String>, _>("resolved_in_release").as_deref() == Some(release);
        // An issue somebody already resolved in this very release keeps its baseline and the
        // traffic counted since; resolving it again would restart the measurement.
        let previous_state = if already { None } else { crate::query::set_issue_state(tx, project_id, issue_id, "resolved", Some(release)).await? };
        sqlx::query(
            "UPDATE fix_attempts SET release = $3, released_at = now(),
                    tracked_resolved_at = (SELECT resolved_at FROM issues WHERE project_id = $1 AND id = $4)
             WHERE project_id = $1 AND id = $2",
        )
        .bind(project_id)
        .bind(id)
        .bind(release)
        .bind(issue_id)
        .execute(&mut **tx)
        .await?;
        resolved = Some(Resolved { issue_id, release: release.to_string(), previous_state });
    }
    match find(tx, project_id, id).await? {
        Some(attempt) => Ok(Updated::Done { attempt, before, resolved }),
        None => Ok(Updated::NotFound),
    }
}

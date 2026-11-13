//! Commit metadata sent by build pipelines (P3 F2; docs/adr/0012, migration 0012).
//!
//! Argus never reads a repository. A build uploads the commit it was made from, the commits
//! since the previous build (ids, parents, changed paths and line ranges) and its CODEOWNERS
//! rules; everything here is that report, stored per release and deduplicated per commit.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, StorageError, Tx};

/// How many earlier releases of a scope are looked at for one with commit data.
pub const MAX_PREDECESSORS: i64 = 20;
/// How many releases are listed for one commit (a commit is "in" every release built on top).
pub const MAX_RELEASES_PER_COMMIT: i64 = 5;

#[derive(Debug, Clone, Serialize)]
pub struct CommitSet {
    pub release: String,
    pub head_sha: String,
    pub base_sha: Option<String>,
    pub range_complete: bool,
    pub range_reason: Option<String>,
    pub platform: Option<String>,
    pub environment: Option<String>,
    pub path_prefix: String,
    pub identity: String,
    pub commit_count: i32,
    pub owners_source: Option<String>,
    pub owners_truncated: bool,
    pub owner_rules: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub struct NewSet<'a> {
    pub release: &'a str,
    pub head_sha: &'a str,
    pub base_sha: Option<&'a str>,
    pub range_complete: bool,
    pub range_reason: Option<&'a str>,
    pub platform: Option<&'a str>,
    pub environment: Option<&'a str>,
    pub path_prefix: &'a str,
    pub identity: &'a str,
    pub owners_source: Option<&'a str>,
    pub owners_truncated: bool,
    pub created_by: &'a str,
}

#[derive(Debug, Clone)]
pub struct Commit {
    pub sha: String,
    pub parents: Vec<String>,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
    pub committed_at: Option<DateTime<Utc>>,
    pub subject: String,
    pub body: Option<String>,
    pub files: Value,
    pub files_truncated: bool,
    pub parent_diffs: Option<Value>,
    pub diff_unavailable: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OwnerRule {
    pub pattern: String,
    pub owners: Vec<String>,
    pub line: Option<i32>,
}

pub enum Recorded {
    Created(CommitSet),
    /// The stored record of this release (same commit) had an incomplete range and this upload a
    /// complete one: the list and the owner rules were replaced.
    Replaced(CommitSet),
    /// The release is already recorded for this commit; the stored record stands.
    Existing(CommitSet),
    /// The release is recorded as built from another commit. Nothing was written.
    Conflict {
        head_sha: String,
    },
}

const SET_COLUMNS: &str = "s.release, s.head_sha, s.base_sha, s.range_complete, s.range_reason, s.platform, s.environment, s.path_prefix, s.identity,
        s.commit_count, s.owners_source, s.owners_truncated, s.created_at, s.updated_at,
        (SELECT count(*) FROM release_owner_rules o WHERE o.project_id = s.project_id AND o.release = s.release) AS owner_rules";

fn set_of(r: &sqlx::postgres::PgRow) -> CommitSet {
    CommitSet {
        release: r.get("release"),
        head_sha: r.get("head_sha"),
        base_sha: r.get("base_sha"),
        range_complete: r.get("range_complete"),
        range_reason: r.get("range_reason"),
        platform: r.get("platform"),
        environment: r.get("environment"),
        path_prefix: r.get("path_prefix"),
        identity: r.get("identity"),
        commit_count: r.get("commit_count"),
        owners_source: r.get("owners_source"),
        owners_truncated: r.get("owners_truncated"),
        owner_rules: r.get("owner_rules"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    }
}

pub async fn get_set(tx: &mut Tx, project_id: Uuid, release: &str) -> Result<Option<CommitSet>> {
    let sql = format!("SELECT {SET_COLUMNS} FROM release_commit_sets s WHERE s.project_id = $1 AND s.release = $2");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(release).fetch_optional(&mut **tx).await?;
    Ok(row.as_ref().map(set_of))
}

/// Releases built from exactly this commit, oldest upload first.
pub async fn sets_by_head(tx: &mut Tx, project_id: Uuid, head_sha: &str) -> Result<Vec<CommitSet>> {
    let sql = format!("SELECT {SET_COLUMNS} FROM release_commit_sets s WHERE s.project_id = $1 AND s.head_sha = $2 ORDER BY s.created_at, s.release LIMIT 10");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(head_sha).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(set_of).collect())
}

/// The most recently uploaded commit sets other than `release`: what a build may diff against.
/// A given platform / environment narrows the list to builds that declared the same one.
pub async fn recent_sets(
    tx: &mut Tx,
    project_id: Uuid,
    release: &str,
    platform: Option<&str>,
    environment: Option<&str>,
    limit: i64,
) -> Result<Vec<CommitSet>> {
    let sql = format!(
        "SELECT {SET_COLUMNS} FROM release_commit_sets s
         WHERE s.project_id = $1 AND s.release <> $2
           AND ($3::text IS NULL OR s.platform = $3) AND ($4::text IS NULL OR s.environment = $4)
         ORDER BY s.created_at DESC, s.release LIMIT $5"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(release).bind(platform).bind(environment).bind(limit).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(set_of).collect())
}

async fn upsert_commit(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, c: &Commit) -> Result<bool> {
    // A commit is immutable, so a second report changes nothing — except that it may know more:
    // the diff of a commit first seen at the edge of a shallow clone, or an author the first
    // build was configured not to send.
    let row = sqlx::query(
        "INSERT INTO repo_commits AS rc (tenant_id, project_id, sha, parents, author_name, author_email, committed_at, subject, body,
                                         files, files_truncated, parent_diffs, diff_unavailable)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
         ON CONFLICT (project_id, sha) DO UPDATE SET
           author_name = COALESCE(rc.author_name, EXCLUDED.author_name),
           author_email = COALESCE(rc.author_email, EXCLUDED.author_email),
           body = COALESCE(rc.body, EXCLUDED.body),
           parents = CASE WHEN rc.diff_unavailable IS NOT NULL AND EXCLUDED.diff_unavailable IS NULL THEN EXCLUDED.parents ELSE rc.parents END,
           files = CASE WHEN rc.diff_unavailable IS NOT NULL AND EXCLUDED.diff_unavailable IS NULL THEN EXCLUDED.files ELSE rc.files END,
           files_truncated = CASE WHEN rc.diff_unavailable IS NOT NULL AND EXCLUDED.diff_unavailable IS NULL THEN EXCLUDED.files_truncated ELSE rc.files_truncated END,
           parent_diffs = CASE WHEN rc.diff_unavailable IS NOT NULL AND EXCLUDED.diff_unavailable IS NULL THEN EXCLUDED.parent_diffs ELSE rc.parent_diffs END,
           diff_unavailable = CASE WHEN EXCLUDED.diff_unavailable IS NULL THEN NULL ELSE rc.diff_unavailable END
         RETURNING (xmax = 0) AS inserted",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(&c.sha)
    .bind(&c.parents)
    .bind(&c.author_name)
    .bind(&c.author_email)
    .bind(c.committed_at)
    .bind(&c.subject)
    .bind(&c.body)
    .bind(&c.files)
    .bind(c.files_truncated)
    .bind(&c.parent_diffs)
    .bind(&c.diff_unavailable)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get("inserted"))
}

/// Records what a build reported for a release. Returns the outcome and how many commits were
/// new to the project.
///
/// One release is one commit: the same commit again is idempotent, another commit is a
/// conflict. The stored list of a release is only ever replaced by a better one (an incomplete
/// range by a complete one), so the meaning of `base_sha..head_sha` never mixes two uploads.
pub async fn record(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, set: &NewSet<'_>, commits: &[Commit], rules: &[OwnerRule]) -> Result<(Recorded, u64)> {
    // Serializes uploads of one release, so two builds racing on the same name see each other.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 12))").bind(format!("{project_id}:{}", set.release)).execute(&mut **tx).await?;
    let existing = get_set(tx, project_id, set.release).await?;
    if let Some(e) = &existing
        && e.head_sha != set.head_sha
    {
        return Ok((Recorded::Conflict { head_sha: e.head_sha.clone() }, 0));
    }
    let mut added = 0u64;
    for c in commits {
        added += u64::from(upsert_commit(tx, tenant_id, project_id, c).await?);
    }
    let replace = existing.as_ref().is_some_and(|e| !e.range_complete && set.range_complete);
    if existing.is_some() && !replace {
        let stored =
            get_set(tx, project_id, set.release).await?.ok_or_else(|| StorageError::Other("commit set disappeared inside its own transaction".into()))?;
        return Ok((Recorded::Existing(stored), added));
    }
    sqlx::query(
        "INSERT INTO release_commit_sets (tenant_id, project_id, release, head_sha, base_sha, range_complete, range_reason, platform, environment,
                                          path_prefix, identity, commit_count, owners_source, owners_truncated, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (project_id, release) DO UPDATE SET
           base_sha = EXCLUDED.base_sha, range_complete = EXCLUDED.range_complete, range_reason = EXCLUDED.range_reason,
           platform = EXCLUDED.platform, environment = EXCLUDED.environment, path_prefix = EXCLUDED.path_prefix, identity = EXCLUDED.identity,
           commit_count = EXCLUDED.commit_count, owners_source = EXCLUDED.owners_source, owners_truncated = EXCLUDED.owners_truncated,
           updated_at = now()",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(set.release)
    .bind(set.head_sha)
    .bind(set.base_sha)
    .bind(set.range_complete)
    .bind(set.range_reason)
    .bind(set.platform)
    .bind(set.environment)
    .bind(set.path_prefix)
    .bind(set.identity)
    .bind(commits.len() as i32)
    .bind(set.owners_source)
    .bind(set.owners_truncated)
    .bind(set.created_by)
    .execute(&mut **tx)
    .await?;
    if replace {
        sqlx::query("DELETE FROM release_commits WHERE project_id = $1 AND release = $2").bind(project_id).bind(set.release).execute(&mut **tx).await?;
        sqlx::query("DELETE FROM release_owner_rules WHERE project_id = $1 AND release = $2").bind(project_id).bind(set.release).execute(&mut **tx).await?;
    }
    let shas: Vec<&str> = commits.iter().map(|c| c.sha.as_str()).collect();
    sqlx::query(
        "INSERT INTO release_commits (tenant_id, project_id, release, sha, position)
         SELECT $1, $2, $3, t.sha, (t.n - 1)::int FROM unnest($4::text[]) WITH ORDINALITY AS t(sha, n)",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(set.release)
    .bind(&shas)
    .execute(&mut **tx)
    .await?;
    for (position, rule) in rules.iter().enumerate() {
        sqlx::query("INSERT INTO release_owner_rules (tenant_id, project_id, release, position, pattern, owners, line) VALUES ($1, $2, $3, $4, $5, $6, $7)")
            .bind(tenant_id)
            .bind(project_id)
            .bind(set.release)
            .bind(position as i32)
            .bind(&rule.pattern)
            .bind(&rule.owners)
            .bind(rule.line)
            .execute(&mut **tx)
            .await?;
    }
    let stored = get_set(tx, project_id, set.release).await?.ok_or_else(|| StorageError::Other("commit set disappeared inside its own transaction".into()))?;
    Ok((if replace { Recorded::Replaced(stored) } else { Recorded::Created(stored) }, added))
}

/// The commits a release's build listed, newest first.
pub async fn release_shas(tx: &mut Tx, project_id: Uuid, release: &str) -> Result<Vec<String>> {
    let rows = sqlx::query("SELECT sha FROM release_commits WHERE project_id = $1 AND release = $2 ORDER BY position")
        .bind(project_id)
        .bind(release)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Stored commits by sha. `with_diffs: false` leaves the changed files out (listings).
pub async fn commits_by_sha(tx: &mut Tx, project_id: Uuid, shas: &[String], with_diffs: bool) -> Result<Vec<Commit>> {
    let rows = sqlx::query(
        "SELECT sha, parents, author_name, author_email, committed_at, subject, body, files_truncated, diff_unavailable,
                CASE WHEN $3 THEN files ELSE jsonb_build_array(jsonb_array_length(files)) END AS files,
                CASE WHEN $3 THEN parent_diffs END AS parent_diffs
         FROM repo_commits WHERE project_id = $1 AND sha = ANY($2)",
    )
    .bind(project_id)
    .bind(shas)
    .bind(with_diffs)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Commit {
            sha: r.get("sha"),
            parents: r.get("parents"),
            author_name: r.get("author_name"),
            author_email: r.get("author_email"),
            committed_at: r.get("committed_at"),
            subject: r.get("subject"),
            body: r.get("body"),
            files: r.get("files"),
            files_truncated: r.get("files_truncated"),
            parent_diffs: r.get("parent_diffs"),
            diff_unavailable: r.get("diff_unavailable"),
        })
        .collect())
}

pub async fn owner_rules(tx: &mut Tx, project_id: Uuid, release: &str) -> Result<Vec<OwnerRule>> {
    let rows = sqlx::query("SELECT pattern, owners, line FROM release_owner_rules WHERE project_id = $1 AND release = $2 ORDER BY position")
        .bind(project_id)
        .bind(release)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows.iter().map(|r| OwnerRule { pattern: r.get("pattern"), owners: r.get("owners"), line: r.get("line") }).collect())
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitSighting {
    pub release: String,
    pub sha: String,
    pub uploaded_at: DateTime<Utc>,
}

/// Releases whose build listed a commit, oldest upload first. `sha` may be abbreviated (at
/// least 7 hex characters, checked by the caller): an abbreviation that matches more than one
/// stored commit identifies none, and the answer is empty.
pub async fn releases_listing_commit(tx: &mut Tx, project_id: Uuid, sha: &str) -> Result<Vec<CommitSighting>> {
    let rows = sqlx::query(
        "SELECT rc.release, rc.sha, s.created_at
         FROM release_commits rc JOIN release_commit_sets s ON s.project_id = rc.project_id AND s.release = rc.release
         WHERE rc.project_id = $1 AND rc.sha LIKE $2 || '%'
         ORDER BY s.created_at, rc.release LIMIT 50",
    )
    .bind(project_id)
    .bind(sha)
    .fetch_all(&mut **tx)
    .await?;
    let found: Vec<CommitSighting> = rows.iter().map(|r| CommitSighting { release: r.get(0), sha: r.get(1), uploaded_at: r.get(2) }).collect();
    let ambiguous = found.iter().any(|s| s.sha != found[0].sha);
    Ok(if ambiguous { Vec::new() } else { found.into_iter().take(MAX_RELEASES_PER_COMMIT as usize).collect() })
}

/// One release an issue was seen in, in one environment + platform.
#[derive(Debug, Clone)]
pub struct IssueRelease {
    pub release: String,
    pub environment: String,
    pub platform: String,
    pub verdict: Option<String>,
    pub verdict_at: Option<DateTime<Utc>>,
    pub first_seen_at: DateTime<Utc>,
    pub regressed_at: Option<DateTime<Utc>>,
}

/// Every release scope that showed the issue (bounded), for choosing where it appeared.
pub async fn issue_releases(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Vec<IssueRelease>> {
    let rows = sqlx::query(
        "SELECT release, environment, platform, verdict, verdict_at, first_seen_at, regressed_at
         FROM release_issues WHERE project_id = $1 AND issue_id = $2 AND occurrences > 0
         ORDER BY first_seen_at LIMIT 200",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|r| IssueRelease {
            release: r.get("release"),
            environment: r.get("environment"),
            platform: r.get("platform"),
            verdict: r.get("verdict"),
            verdict_at: r.get("verdict_at"),
            first_seen_at: r.get("first_seen_at"),
            regressed_at: r.get("regressed_at"),
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
pub struct Predecessor {
    pub release: String,
    pub first_seen_at: DateTime<Utc>,
    /// The commit the release was built from, when its build uploaded commit data.
    pub head_sha: Option<String>,
}

/// The releases first seen before `release` in one environment + platform, nearest first
/// (ADR 0007's release order), each with the commit it was built from if known. `None` when the
/// release itself was never seen in that scope.
pub async fn predecessors(tx: &mut Tx, project_id: Uuid, environment: &str, platform: &str, release: &str) -> Result<Option<Vec<Predecessor>>> {
    let seen: Option<DateTime<Utc>> =
        sqlx::query("SELECT first_seen_at FROM release_scopes WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4")
            .bind(project_id)
            .bind(environment)
            .bind(platform)
            .bind(release)
            .fetch_optional(&mut **tx)
            .await?
            .map(|r| r.get(0));
    let Some(seen) = seen else { return Ok(None) };
    let rows = sqlx::query(
        "SELECT rs.release, rs.first_seen_at, s.head_sha
         FROM release_scopes rs LEFT JOIN release_commit_sets s ON s.project_id = rs.project_id AND s.release = rs.release
         WHERE rs.project_id = $1 AND rs.environment = $2 AND rs.platform = $3 AND rs.release <> $4
           AND (rs.first_seen_at, rs.release) < ($5, $4)
         ORDER BY rs.first_seen_at DESC, rs.release DESC LIMIT $6",
    )
    .bind(project_id)
    .bind(environment)
    .bind(platform)
    .bind(release)
    .bind(seen)
    .bind(MAX_PREDECESSORS)
    .fetch_all(&mut **tx)
    .await?;
    Ok(Some(rows.iter().map(|r| Predecessor { release: r.get(0), first_seen_at: r.get(1), head_sha: r.get(2) }).collect()))
}

/// The best retained sample of an issue in one release: its frames carry that build's line
/// numbers, which is what commit line ranges can be compared against.
pub async fn sample_in_release(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, release: &str) -> Result<Option<Value>> {
    let row = sqlx::query(
        "SELECT jsonb_build_object('event_id', e.event_id, 'occurred_at', e.occurred_at, 'release', e.release, 'environment', e.environment,
                                   'platform', e.platform, 'artifact_set_id', e.artifact_set_id,
                                   'symbolication_status', e.symbolication_status, 'derived', e.derived)
         FROM error_events e
         WHERE e.project_id = $1 AND e.issue_id = $2 AND e.release = $3
         ORDER BY (e.symbolication_status = 'symbolicated') DESC, e.occurred_at DESC LIMIT 1",
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(release)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| r.get(0)))
}

/// Retention, aligned with releases: a commit set goes when its release has no rollup row left
/// (the release aged out, or never reported an event) and the upload itself is older than the
/// cutoff. Commits no remaining release lists go with it.
pub async fn delete_expired(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    let sets = sqlx::query(
        "DELETE FROM release_commit_sets s
         WHERE s.created_at < $1
           AND NOT EXISTS (SELECT 1 FROM release_scopes rs WHERE rs.project_id = s.project_id AND rs.release = s.release)",
    )
    .bind(cutoff)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if sets > 0 {
        sqlx::query(
            "DELETE FROM repo_commits c
             WHERE NOT EXISTS (SELECT 1 FROM release_commits rc WHERE rc.project_id = c.project_id AND rc.sha = c.sha)
               AND NOT EXISTS (SELECT 1 FROM release_commit_sets s WHERE s.project_id = c.project_id AND s.head_sha = c.sha)",
        )
        .execute(&mut **tx)
        .await?;
    }
    Ok(sets)
}

/// Whether any of `releases` lists the commit `sha` (full id).
pub async fn commit_listed_in(tx: &mut Tx, project_id: Uuid, sha: &str, releases: &[String]) -> Result<bool> {
    let row = sqlx::query("SELECT 1 AS x FROM release_commits WHERE project_id = $1 AND sha = $2 AND release = ANY($3) LIMIT 1")
        .bind(project_id)
        .bind(sha)
        .bind(releases)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.is_some())
}

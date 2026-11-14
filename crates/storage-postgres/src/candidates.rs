//! Verdicts that later data must confirm (docs/adr/0030, migration 0026).
//!
//! A release scope is judged after every burst of its events, for weeks. A look that finds a
//! key worse — but not overwhelmingly — makes it a candidate here, with the cumulative counts of
//! that moment; the first evaluation that has enough data counted after it decides once whether
//! the rise holds on that independent sample. A candidate that is not confirmed keeps the key
//! quiet for a day, so a window that stays significant on the same data cannot ask again.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

use crate::regressions::Scope;
use crate::{Result, Tx};

/// How long a key that failed its confirmation stays quiet: the recent window of ADR 0013, so
/// the next candidate rests on data the rejected one never saw.
pub const QUIET_HOURS: i64 = 24;

/// `kind` of an error issue's escalation (the others are signal names).
pub const ERROR_KIND: &str = "error";

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// `candidate` | `rejected`
    pub state: String,
    pub since: DateTime<Utc>,
    pub quiet_until: Option<DateTime<Utc>>,
    pub snapshot: Value,
}

impl Candidate {
    pub fn waiting(&self) -> bool {
        self.state == "candidate"
    }

    /// A rejected key may become a candidate again.
    pub fn quiet_at(&self, now: DateTime<Utc>) -> bool {
        self.state == "rejected" && self.quiet_until.is_some_and(|q| q > now)
    }
}

/// Every candidate of one release scope, by `(kind, key)`.
pub async fn of_scope(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>) -> Result<HashMap<(String, String), Candidate>> {
    let rows = sqlx::query(
        "SELECT kind, key, state, since, quiet_until, snapshot FROM verdict_candidates
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|r| {
            (
                (r.get("kind"), r.get("key")),
                Candidate { state: r.get("state"), since: r.get("since"), quiet_until: r.get("quiet_until"), snapshot: r.get("snapshot") },
            )
        })
        .collect())
}

/// Makes `(kind, key)` a candidate as of `now`, with the counts of this look.
#[allow(clippy::too_many_arguments)]
pub async fn start(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    scope: &Scope<'_>,
    kind: &str,
    key: &str,
    now: DateTime<Utc>,
    snapshot: &Value,
    evidence: &Value,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO verdict_candidates (tenant_id, project_id, environment, platform, release, kind, key, state, since, quiet_until, snapshot, evidence, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'candidate', $8, NULL, $9, $10, $8)
         ON CONFLICT (project_id, environment, platform, release, kind, key) DO UPDATE SET
           state = 'candidate', since = $8, quiet_until = NULL, snapshot = $9, evidence = $10, updated_at = $8",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(kind)
    .bind(key)
    .bind(now)
    .bind(snapshot)
    .bind(evidence)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The confirmation failed: the key stays quiet for [`QUIET_HOURS`] after the candidate look.
#[allow(clippy::too_many_arguments)]
pub async fn reject(
    tx: &mut Tx,
    project_id: Uuid,
    scope: &Scope<'_>,
    kind: &str,
    key: &str,
    since: DateTime<Utc>,
    now: DateTime<Utc>,
    result: &Value,
) -> Result<()> {
    sqlx::query(
        "UPDATE verdict_candidates SET state = 'rejected', quiet_until = $7, evidence = evidence || jsonb_build_object('confirmation', $8::jsonb), updated_at = $9
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND kind = $5 AND key = $6",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(kind)
    .bind(key)
    .bind(since + Duration::hours(QUIET_HOURS))
    .bind(result)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The key opened (or no longer needs a candidate).
pub async fn clear(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>, kind: &str, key: &str) -> Result<()> {
    sqlx::query("DELETE FROM verdict_candidates WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND kind = $5 AND key = $6")
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(scope.release)
        .bind(kind)
        .bind(key)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// What the confirmation of one key decided on this look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Open the verdict now.
    Open,
    /// Not (yet): no verdict.
    Hold,
}

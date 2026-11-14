//! Grouping version per project (docs/adr/0035): the current choice, its history, and what the
//! v1 → v2 transition needs to know about an existing issue.

use argus_domain::derived::Derived;
use argus_domain::fingerprint::{self, GROUPING_VERSION, Hints, SUPPORTED_GROUPING_VERSIONS};
use argus_domain::wire::Event;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

/// The version new events of the project are grouped with: the newest recorded choice, else the
/// binary's default (every new installation and project starts there).
pub async fn current_version(tx: &mut Tx, project_id: Uuid) -> Result<i32> {
    let v: Option<i32> = sqlx::query_scalar("SELECT version FROM project_grouping_versions WHERE project_id = $1 ORDER BY seq DESC LIMIT 1")
        .bind(project_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(v.unwrap_or(GROUPING_VERSION))
}

/// Every recorded choice, oldest first.
pub async fn history(tx: &mut Tx, project_id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query("SELECT version, set_at, set_by, reason FROM project_grouping_versions WHERE project_id = $1 ORDER BY seq")
        .bind(project_id)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            json!({ "version": r.get::<i32, _>("version"), "set_at": r.get::<chrono::DateTime<chrono::Utc>, _>("set_at"),
                    "set_by": r.get::<String, _>("set_by"), "reason": r.get::<String, _>("reason") })
        })
        .collect())
}

/// Records a new choice. Refuses a version this binary cannot group with. Returns false when the
/// project is already at that version (nothing recorded).
pub async fn set_version(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, version: i32, set_by: &str, reason: &str) -> Result<bool> {
    if !SUPPORTED_GROUPING_VERSIONS.contains(&version) {
        return Err(crate::StorageError::Other(format!("grouping version {version} is not one this server implements ({SUPPORTED_GROUPING_VERSIONS:?})")));
    }
    // Serialize concurrent switches of one project.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(format!("grouping-version:{project_id}")).execute(&mut **tx).await?;
    if current_version(tx, project_id).await? == version {
        return Ok(false);
    }
    sqlx::query("INSERT INTO project_grouping_versions (tenant_id, project_id, version, set_by, reason) VALUES ($1, $2, $3, $4, $5)")
        .bind(tenant_id)
        .bind(project_id)
        .bind(version)
        .bind(set_by)
        .bind(reason)
        .execute(&mut **tx)
        .await?;
    Ok(true)
}

/// The fingerprint, under `version`, of the event that opened `issue_id` (its earliest retained
/// occurrence): which of the v2 groups an old v1 issue was ABOUT — its title came from that event.
/// `None` when no occurrence of the issue is retained or its stored form no longer parses.
pub async fn anchor_hash(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, version: i32) -> Result<Option<String>> {
    let row = sqlx::query(
        "SELECT e.payload, e.derived, e.platform FROM issue_occurrences o
         JOIN error_events e ON e.project_id = o.project_id AND e.event_id = o.event_id
         WHERE o.project_id = $1 AND o.issue_id = $2 AND e.derived IS NOT NULL
         ORDER BY o.occurred_at, o.event_id LIMIT 1",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let (payload, derived, platform): (Value, Value, Option<String>) = (row.get("payload"), row.get("derived"), row.get("platform"));
    let (Ok(event), Ok(derived)) = (Event::deserialize(&payload), Derived::deserialize(&derived)) else { return Ok(None) };
    let platform = platform.or_else(|| event.platform.clone());
    let hints = Hints::of_event(&event, platform.as_deref());
    Ok(Some(fingerprint::compute_version(&derived, &hints, version).0.hash))
}

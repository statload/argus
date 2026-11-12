//! Per-project ingest settings (`projects.settings -> 'ingest'`) and the rollup of events the
//! server dropped by quota or sampling (`ingest_drops`, one row per project/minute/kind/reason).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

/// One counter delta to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropDelta {
    pub project_id: Uuid,
    /// Start of the minute the drops happened in.
    pub bucket: DateTime<Utc>,
    pub kind: &'static str,
    pub reason: &'static str,
    pub count: i64,
}

/// The stored settings object, `None` when the project never configured any.
pub async fn get_ingest_settings(tx: &mut Tx, project_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query("SELECT settings -> 'ingest' AS s FROM projects WHERE id = $1").bind(project_id).fetch_optional(&mut **tx).await?;
    Ok(row.and_then(|r| r.get::<Option<Value>, _>("s")).filter(|v| !v.is_null()))
}

pub async fn set_ingest_settings(tx: &mut Tx, project_id: Uuid, settings: &Value) -> Result<()> {
    sqlx::query("UPDATE projects SET settings = jsonb_set(settings, '{ingest}', $2, true) WHERE id = $1")
        .bind(project_id)
        .bind(settings)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Adds the deltas of one tenant in a single statement. `deltas` must not repeat a
/// (project, bucket, kind, reason) key. The join skips a project that was deleted meanwhile, so
/// one stale counter can never make the whole flush fail forever.
pub async fn add_drops(tx: &mut Tx, deltas: &[DropDelta]) -> Result<()> {
    if deltas.is_empty() {
        return Ok(());
    }
    let projects: Vec<Uuid> = deltas.iter().map(|d| d.project_id).collect();
    let buckets: Vec<DateTime<Utc>> = deltas.iter().map(|d| d.bucket).collect();
    let kinds: Vec<&str> = deltas.iter().map(|d| d.kind).collect();
    let reasons: Vec<&str> = deltas.iter().map(|d| d.reason).collect();
    let counts: Vec<i64> = deltas.iter().map(|d| d.count).collect();
    sqlx::query(
        r#"
        INSERT INTO ingest_drops (tenant_id, project_id, bucket, kind, reason, count)
        SELECT p.tenant_id, u.project_id, u.bucket, u.kind, u.reason, u.count
        FROM unnest($1::uuid[], $2::timestamptz[], $3::text[], $4::text[], $5::bigint[]) AS u(project_id, bucket, kind, reason, count)
        JOIN projects p ON p.id = u.project_id
        ON CONFLICT (project_id, bucket, kind, reason) DO UPDATE SET count = ingest_drops.count + EXCLUDED.count
        "#,
    )
    .bind(projects)
    .bind(buckets)
    .bind(kinds)
    .bind(reasons)
    .bind(counts)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Drops of one project in `[from, to)`: total, by reason, by kind + reason, and an hourly series.
pub async fn drop_summary(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH d AS (SELECT bucket, kind, reason, count FROM ingest_drops WHERE project_id = $1 AND bucket >= $2 AND bucket < $3)
        SELECT jsonb_build_object(
          'total', COALESCE((SELECT sum(count) FROM d), 0),
          'by_reason', COALESCE((SELECT jsonb_object_agg(reason, n) FROM (SELECT reason, sum(count) AS n FROM d GROUP BY reason) s), '{}'::jsonb),
          'by_kind', COALESCE((SELECT jsonb_agg(jsonb_build_object('kind', kind, 'reason', reason, 'count', n) ORDER BY n DESC, kind, reason)
                               FROM (SELECT kind, reason, sum(count) AS n FROM d GROUP BY kind, reason) s), '[]'::jsonb),
          'series', COALESCE((SELECT jsonb_agg(jsonb_build_object('bucket', h, 'count', n) ORDER BY h)
                              FROM (SELECT date_trunc('hour', bucket) AS h, sum(count) AS n FROM d GROUP BY 1) s), '[]'::jsonb),
          'last_drop_at', (SELECT max(bucket) FROM d)
        ) AS v
        "#,
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get("v"))
}

/// Retention for the rollup (called from tenant retention).
pub async fn delete_drops_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    Ok(sqlx::query("DELETE FROM ingest_drops WHERE bucket < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected())
}

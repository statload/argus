//! Embedded forward-only migrations. One authorized job runs them (`argus migrate`); server and
//! worker processes never race on schema changes — they only check the schema version.

use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, Row};

use crate::{Result, StorageError};

struct Migration {
    version: i32,
    name: &'static str,
    sql: &'static str,
}

const MIGRATIONS: &[Migration] = &[
    Migration { version: 1, name: "init", sql: include_str!("../migrations/0001_init.sql") },
    Migration { version: 2, name: "alerts", sql: include_str!("../migrations/0002_alerts.sql") },
    Migration { version: 3, name: "process_run_index", sql: include_str!("../migrations/0003_process_run_index.sql") },
    Migration { version: 4, name: "alert_channels", sql: include_str!("../migrations/0004_alert_channels.sql") },
    Migration { version: 5, name: "monitors", sql: include_str!("../migrations/0005_monitors.sql") },
    Migration { version: 6, name: "ingest_quota", sql: include_str!("../migrations/0006_ingest_quota.sql") },
    Migration { version: 7, name: "release_regressions", sql: include_str!("../migrations/0007_release_regressions.sql") },
    Migration { version: 8, name: "triage", sql: include_str!("../migrations/0008_triage.sql") },
    Migration { version: 9, name: "alert_rule_recovery", sql: include_str!("../migrations/0009_alert_rule_recovery.sql") },
    Migration { version: 10, name: "fix_attempts", sql: include_str!("../migrations/0010_fix_attempts.sql") },
    Migration { version: 11, name: "causal_links", sql: include_str!("../migrations/0011_causal_links.sql") },
    Migration { version: 12, name: "suspect_commits", sql: include_str!("../migrations/0012_suspect_commits.sql") },
    Migration { version: 14, name: "flows_and_signals", sql: include_str!("../migrations/0014_flows_and_signals.sql") },
    Migration { version: 15, name: "health_reports_index", sql: include_str!("../migrations/0015_health_reports_index.sql") },
    Migration { version: 16, name: "issue_flags", sql: include_str!("../migrations/0016_issue_flags.sql") },
    Migration { version: 17, name: "dependency_context", sql: include_str!("../migrations/0017_dependency_context.sql") },
    Migration { version: 18, name: "mcp_connections", sql: include_str!("../migrations/0018_mcp_connections.sql") },
    Migration { version: 19, name: "job_lanes", sql: include_str!("../migrations/0019_job_lanes.sql") },
    Migration { version: 20, name: "ingest_diagnosis", sql: include_str!("../migrations/0020_ingest_diagnosis.sql") },
    Migration { version: 21, name: "key_lifecycle", sql: include_str!("../migrations/0021_key_lifecycle.sql") },
    Migration { version: 22, name: "dependency_alerts", sql: include_str!("../migrations/0022_dependency_alerts.sql") },
    Migration { version: 23, name: "job_metrics", sql: include_str!("../migrations/0023_job_metrics.sql") },
    Migration { version: 24, name: "alert_test_delivery", sql: include_str!("../migrations/0024_alert_test_delivery.sql") },
    Migration { version: 25, name: "evidence_limits", sql: include_str!("../migrations/0025_evidence_limits.sql") },
    Migration { version: 26, name: "verdict_candidates", sql: include_str!("../migrations/0026_verdict_candidates.sql") },
    Migration { version: 27, name: "flood_caps", sql: include_str!("../migrations/0027_flood_caps.sql") },
    Migration { version: 28, name: "artifact_quota", sql: include_str!("../migrations/0028_artifact_quota.sql") },
    Migration { version: 29, name: "grouping_versions", sql: include_str!("../migrations/0029_grouping_versions.sql") },
    Migration { version: 30, name: "issue_priority", sql: include_str!("../migrations/0030_issue_priority.sql") },
    Migration { version: 31, name: "release_monitoring", sql: include_str!("../migrations/0031_release_monitoring.sql") },
    Migration { version: 32, name: "outcome_expectations", sql: include_str!("../migrations/0032_outcome_expectations.sql") },
    Migration { version: 33, name: "outcome_digest_keys", sql: include_str!("../migrations/0033_outcome_digest_keys.sql") },
    Migration { version: 34, name: "noise_controls", sql: include_str!("../migrations/0034_noise_controls.sql") },
    Migration { version: 35, name: "repro_runs", sql: include_str!("../migrations/0035_repro_runs.sql") },
    Migration { version: 36, name: "artifact_set_last_named", sql: include_str!("../migrations/0036_artifact_set_last_named.sql") },
    Migration { version: 37, name: "artifact_reuse_index", sql: include_str!("../migrations/0037_artifact_reuse_index.sql") },
];

/// Arbitrary constant for `pg_advisory_lock`: serializes concurrent migrators.
const LOCK_KEY: i64 = 0x4152_4755_5300_0001;

pub fn latest_version() -> i32 {
    MIGRATIONS.last().map_or(0, |m| m.version)
}

fn checksum(sql: &str) -> String {
    hex::encode(Sha256::digest(sql.as_bytes()))
}

/// Applies pending migrations using an owner/migration connection URL.
pub async fn run(owner_url: &str) -> Result<Vec<String>> {
    let mut conn = PgConnection::connect(owner_url).await?;
    sqlx::query("SELECT pg_advisory_lock($1)").bind(LOCK_KEY).execute(&mut conn).await?;
    let result = run_locked(&mut conn, |_| true).await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(LOCK_KEY).execute(&mut conn).await;
    result
}

/// Applies only the pending migrations whose version `wanted` accepts, in order. For upgrade
/// tests: a database that missed a version a branch numbered below the ones already applied
/// (e.g. 0014 landing after 0015–0017) must take it on the next `run`.
pub async fn run_only(owner_url: &str, wanted: impl Fn(i32) -> bool) -> Result<Vec<String>> {
    let mut conn = PgConnection::connect(owner_url).await?;
    sqlx::query("SELECT pg_advisory_lock($1)").bind(LOCK_KEY).execute(&mut conn).await?;
    let result = run_locked(&mut conn, wanted).await;
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(LOCK_KEY).execute(&mut conn).await;
    result
}

/// Every embedded version, in order.
pub fn versions() -> Vec<i32> {
    MIGRATIONS.iter().map(|m| m.version).collect()
}

/// How a database's applied migrations compare with the ones this binary embeds. Compared as
/// sets, never by the highest number: branches land migrations out of order (0014 after 0017).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SchemaStatus {
    /// Highest version this binary embeds.
    pub binary_latest: i32,
    /// Highest version applied to the database (0: empty database).
    pub database_latest: i32,
    /// Embedded but not applied: `argus migrate` applies them.
    pub pending: Vec<String>,
    /// Applied but not embedded: the database was migrated by a newer binary. This binary must
    /// not run against it, and its `migrate` refuses (a downgrade needs the pre-upgrade backup).
    pub unknown: Vec<i32>,
    /// Applied with a different checksum than the embedded file.
    pub modified: Vec<String>,
}

impl SchemaStatus {
    /// Server and worker may run: the schema is exactly the one this binary was built for.
    pub fn is_current(&self) -> bool {
        self.pending.is_empty() && self.unknown.is_empty() && self.modified.is_empty()
    }

    /// `argus migrate` with this binary would bring the database to `is_current`.
    pub fn can_migrate(&self) -> bool {
        self.unknown.is_empty() && self.modified.is_empty()
    }

    /// One line for logs, `doctor` and the refusal message.
    pub fn summary(&self) -> String {
        if self.is_current() {
            return format!("version {} (all {} migrations applied)", self.binary_latest, MIGRATIONS.len());
        }
        let mut parts = Vec::new();
        if !self.pending.is_empty() {
            parts.push(format!("pending {} (run `argus migrate`)", self.pending.join(", ")));
        }
        if !self.unknown.is_empty() {
            let v: Vec<String> = self.unknown.iter().map(|v| format!("{v:04}")).collect();
            parts.push(format!(
                "applied by a newer binary: {} (this binary is older than the database; going back needs the backup taken before the upgrade)",
                v.join(", ")
            ));
        }
        if !self.modified.is_empty() {
            parts.push(format!("changed after being applied: {}", self.modified.join(", ")));
        }
        parts.join("; ")
    }
}

/// Pure comparison of applied `(version, checksum)` pairs with the embedded migrations.
pub fn compare(applied: &[(i32, String)]) -> SchemaStatus {
    compare_with(MIGRATIONS, applied)
}

fn compare_with(embedded: &[Migration], applied: &[(i32, String)]) -> SchemaStatus {
    let mut status = SchemaStatus {
        binary_latest: embedded.last().map_or(0, |m| m.version),
        database_latest: applied.iter().map(|(v, _)| *v).max().unwrap_or(0),
        pending: Vec::new(),
        unknown: Vec::new(),
        modified: Vec::new(),
    };
    for m in embedded {
        match applied.iter().find(|(v, _)| *v == m.version) {
            None => status.pending.push(format!("{:04}_{}", m.version, m.name)),
            Some((_, sum)) if *sum != checksum(m.sql) => status.modified.push(format!("{:04}_{}", m.version, m.name)),
            Some(_) => {}
        }
    }
    let mut unknown: Vec<i32> = applied.iter().map(|(v, _)| *v).filter(|v| !embedded.iter().any(|m| m.version == *v)).collect();
    unknown.sort_unstable();
    status.unknown = unknown;
    status
}

async fn applied_on(conn: &mut PgConnection) -> Result<Vec<(i32, String)>> {
    let exists: bool = sqlx::query("SELECT to_regclass('_argus_migrations') IS NOT NULL").fetch_one(&mut *conn).await?.get(0);
    if !exists {
        return Ok(Vec::new());
    }
    let rows = sqlx::query("SELECT version, checksum FROM _argus_migrations ORDER BY version").fetch_all(&mut *conn).await?;
    Ok(rows.iter().map(|r| (r.get("version"), r.get("checksum"))).collect())
}

/// Schema status as seen by any role that may read `_argus_migrations` (server, worker, doctor).
pub async fn status(pool: &sqlx::PgPool) -> Result<SchemaStatus> {
    let mut conn = pool.acquire().await?;
    Ok(compare(&applied_on(&mut conn).await?))
}

/// Schema status over a fresh connection; changes nothing (`argus migrate --plan`).
pub async fn status_at(url: &str) -> Result<SchemaStatus> {
    let mut conn = PgConnection::connect(url).await?;
    Ok(compare(&applied_on(&mut conn).await?))
}

/// Versions are looked up one by one, never compared with the highest applied: a migration
/// numbered below an applied one is still applied.
async fn run_locked(conn: &mut PgConnection, wanted: impl Fn(i32) -> bool) -> Result<Vec<String>> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS _argus_migrations (
           version int PRIMARY KEY, name text NOT NULL, checksum text NOT NULL,
           applied_at timestamptz NOT NULL DEFAULT now())",
    )
    .execute(&mut *conn)
    .await?;

    let applied = applied_on(&mut *conn).await?;
    let before = compare(&applied);
    if !before.unknown.is_empty() {
        // An older binary must not "migrate" a database a newer one already moved on: nothing it
        // could apply makes the schema its own again. The way back is the pre-upgrade backup.
        return Err(StorageError::Migration(format!("refusing to migrate: {}", before.summary())));
    }

    let mut ran = Vec::new();
    for m in MIGRATIONS {
        if let Some((_, sum)) = applied.iter().find(|(v, _)| *v == m.version) {
            if *sum != checksum(m.sql) {
                return Err(StorageError::Migration(format!("migration {} ({}) was modified after being applied", m.version, m.name)));
            }
            continue;
        }
        if !wanted(m.version) {
            continue;
        }
        let mut tx = conn.begin().await?;
        sqlx::raw_sql(m.sql).execute(&mut *tx).await.map_err(|e| StorageError::Migration(format!("{} ({}): {e}", m.version, m.name)))?;
        sqlx::query("INSERT INTO _argus_migrations (version, name, checksum) VALUES ($1, $2, $3)")
            .bind(m.version)
            .bind(m.name)
            .bind(checksum(m.sql))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        ran.push(format!("{:04}_{}", m.version, m.name));
    }
    sqlx::raw_sql("GRANT SELECT ON _argus_migrations TO argus_app").execute(&mut *conn).await?;
    Ok(ran)
}

/// Gives the runtime role a login password. Run with the owner connection.
pub async fn set_app_role_password(owner_url: &str, password: &str) -> Result<()> {
    if password.is_empty() || password.contains(['\'', '\\', '\0']) {
        return Err(StorageError::Migration("app role password must be non-empty and contain no quotes/backslashes".into()));
    }
    let mut conn = PgConnection::connect(owner_url).await?;
    // Utility statements cannot take bind parameters; the value is validated above.
    let sql = format!("ALTER ROLE argus_app LOGIN PASSWORD '{password}'");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut conn).await?;
    Ok(())
}

/// Highest applied version as seen by any role. Not a compatibility check on its own (versions
/// land out of order): use [`status`] for that.
pub async fn current_version(pool: &sqlx::PgPool) -> Result<i32> {
    let row = sqlx::query("SELECT COALESCE(max(version), 0) AS v FROM _argus_migrations").fetch_one(pool).await?;
    Ok(row.get("v"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Migration = Migration { version: 1, name: "a", sql: "SELECT 1" };
    const B: Migration = Migration { version: 2, name: "b", sql: "SELECT 2" };
    const D: Migration = Migration { version: 4, name: "d", sql: "SELECT 4" };

    fn applied(ms: &[&Migration]) -> Vec<(i32, String)> {
        ms.iter().map(|m| (m.version, checksum(m.sql))).collect()
    }

    #[test]
    fn same_set_is_current() {
        let s = compare_with(&[A, B, D], &applied(&[&A, &B, &D]));
        assert!(s.is_current() && s.can_migrate(), "{s:?}");
        assert_eq!((s.binary_latest, s.database_latest), (4, 4));
    }

    #[test]
    fn a_gap_below_the_highest_is_pending_although_the_highest_matches() {
        // The old max(version) comparison called this database current.
        let s = compare_with(&[A, B, D], &applied(&[&A, &D]));
        assert_eq!(s.pending, ["0002_b"]);
        assert!(!s.is_current() && s.can_migrate());
        assert_eq!((s.binary_latest, s.database_latest), (4, 4));
    }

    #[test]
    fn a_database_migrated_by_a_newer_binary_cannot_be_used_or_migrated() {
        let s = compare_with(&[A, B], &applied(&[&A, &B, &D]));
        assert_eq!(s.unknown, [4]);
        assert!(!s.is_current() && !s.can_migrate());
        assert!(s.summary().contains("newer binary"), "{}", s.summary());
    }

    #[test]
    fn a_changed_file_is_reported_and_blocks_migration() {
        let mut rows = applied(&[&A, &B]);
        rows[1].1 = "0000".into();
        let s = compare_with(&[A, B], &rows);
        assert_eq!(s.modified, ["0002_b"]);
        assert!(!s.can_migrate());
    }

    #[test]
    fn an_empty_database_has_everything_pending() {
        let s = compare_with(&[A, B], &[]);
        assert_eq!(s.pending, ["0001_a", "0002_b"]);
        assert_eq!(s.database_latest, 0);
        assert!(s.can_migrate());
    }
}

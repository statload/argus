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

    let rows = sqlx::query("SELECT version, checksum FROM _argus_migrations ORDER BY version").fetch_all(&mut *conn).await?;
    let applied: Vec<(i32, String)> = rows.iter().map(|r| (r.get("version"), r.get("checksum"))).collect();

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

/// Schema version as seen by any role; used by `/ready` and `argus doctor`.
pub async fn current_version(pool: &sqlx::PgPool) -> Result<i32> {
    let row = sqlx::query("SELECT COALESCE(max(version), 0) AS v FROM _argus_migrations").fetch_one(pool).await?;
    Ok(row.get("v"))
}

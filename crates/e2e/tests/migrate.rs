//! Upgrade order. Migration numbers are claimed by branches that land in any order: a database
//! that already has later versions (staging had 0015–0017 before 0014 landed) must still take
//! the missing one, and the result must be the schema a fresh install gets.

use argus_storage_postgres::migrate;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
use uuid::Uuid;

fn admin_url() -> String {
    std::env::var("ARGUS_TEST_PG").unwrap_or_else(|_| "postgres://postgres@127.0.0.1:54329/postgres".into())
}

fn database(admin: &str, name: &str) -> String {
    let (base, _) = admin.rsplit_once('/').expect("postgres url with a database");
    format!("{base}/{name}")
}

async fn applied(url: &str) -> Vec<i32> {
    let mut conn = PgConnection::connect(url).await.unwrap();
    sqlx::query("SELECT version FROM _argus_migrations ORDER BY version").fetch_all(&mut conn).await.unwrap().iter().map(|r| r.get(0)).collect()
}

/// Tables, columns, policies and functions of the public schema, as one comparable list.
async fn schema(url: &str) -> Vec<String> {
    let mut conn = PgConnection::connect(url).await.unwrap();
    let sql = "SELECT 'column ' || table_name || '.' || column_name || ' ' || data_type FROM information_schema.columns WHERE table_schema = 'public' AND table_name <> '_argus_migrations'
               UNION ALL SELECT 'policy ' || tablename || '.' || policyname FROM pg_policies WHERE schemaname = 'public'
               UNION ALL SELECT 'index ' || indexname FROM pg_indexes WHERE schemaname = 'public'
               UNION ALL SELECT 'function ' || p.proname FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'public'
               UNION ALL SELECT 'rls ' || relname || ' ' || relrowsecurity || ' ' || relforcerowsecurity FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition
               ORDER BY 1";
    sqlx::query(sql).fetch_all(&mut conn).await.unwrap().iter().map(|r| r.get(0)).collect()
}

#[tokio::test]
async fn a_version_below_the_applied_ones_is_still_applied_and_gives_the_fresh_schema() {
    let admin = admin_url();
    let (upgraded, fresh) = (format!("argus_m_{}", Uuid::new_v4().simple()), format!("argus_m_{}", Uuid::new_v4().simple()));
    let mut conn = PgConnection::connect(&admin).await.unwrap_or_else(|e| panic!("cannot reach test Postgres at {admin}: {e}"));
    for db in [&upgraded, &fresh] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db}"))).execute(&mut conn).await.unwrap();
    }
    let (up, new) = (database(&admin, &upgraded), database(&admin, &fresh));

    // Staging before this branch: everything but 0014, the later versions included.
    let later: Vec<i32> = migrate::versions().into_iter().filter(|v| *v > 14).collect();
    assert!(!later.is_empty(), "the case under test: versions above 14 exist");
    migrate::run_only(&up, |v| v != 14).await.unwrap();
    let before = applied(&up).await;
    assert!(!before.contains(&14) && later.iter().all(|v| before.contains(v)), "{before:?}");
    // The next deploy: only 0014 runs.
    assert_eq!(migrate::run(&up).await.unwrap(), ["0014_flows_and_signals"]);
    assert_eq!(applied(&up).await, migrate::versions());
    assert!(migrate::run(&up).await.unwrap().is_empty());

    migrate::run(&new).await.unwrap();
    assert_eq!(schema(&up).await, schema(&new).await, "an upgraded database has the schema of a fresh one");

    for db in [&upgraded, &fresh] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE {db} WITH (FORCE)"))).execute(&mut conn).await.unwrap();
    }
}

/// The way back from an upgrade that ran migrations is the backup, never the old binary: a
/// database that has a version this binary does not embed is neither served nor "migrated".
#[tokio::test]
async fn a_database_migrated_by_a_newer_binary_is_refused_and_left_unchanged() {
    let admin = admin_url();
    let name = format!("argus_m_{}", Uuid::new_v4().simple());
    let mut conn = PgConnection::connect(&admin).await.unwrap_or_else(|e| panic!("cannot reach test Postgres at {admin}: {e}"));
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}"))).execute(&mut conn).await.unwrap();
    let url = database(&admin, &name);

    let fresh = migrate::status_at(&url).await.unwrap();
    assert!(fresh.can_migrate() && !fresh.is_current() && fresh.pending.len() == migrate::versions().len(), "{fresh:?}");
    migrate::run(&url).await.unwrap();
    assert!(migrate::status_at(&url).await.unwrap().is_current());

    // A newer binary added 0999.
    let mut db = PgConnection::connect(&url).await.unwrap();
    sqlx::query("INSERT INTO _argus_migrations (version, name, checksum) VALUES (999, 'from_the_future', 'x')").execute(&mut db).await.unwrap();
    let status = migrate::status_at(&url).await.unwrap();
    assert_eq!(status.unknown, [999]);
    assert!(!status.is_current() && !status.can_migrate());
    let err = migrate::run(&url).await.unwrap_err().to_string();
    assert!(err.contains("refusing to migrate") && err.contains("0999"), "{err}");
    assert_eq!(applied(&url).await.last(), Some(&999));

    drop(db);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP DATABASE {name} WITH (FORCE)"))).execute(&mut conn).await.unwrap();
}

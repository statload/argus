//! Postgres storage: migrations, tenant-scoped transactions and all SQL.
//!
//! Every tenant-scoped statement runs inside [`Db::tenant_tx`], which binds `app.tenant_id` for
//! the transaction. The runtime role is subject to FORCE ROW LEVEL SECURITY, so a query that
//! forgets its tenant predicate returns nothing instead of another tenant's rows.

pub mod alerts;
pub mod artifacts;
pub mod auth;
pub mod candidates;
pub mod capacity;
pub mod causal;
pub mod commits;
pub mod coverage;
pub mod dependencies;
pub mod dependency_alerts;
pub mod diagnosis;
pub mod errors;
pub mod fix_attempts;
pub mod flags;
pub mod flood;
pub mod flows;
pub mod grouping;
pub mod impact;
pub mod ingest;
pub mod job_metrics;
pub mod jobs;
pub mod maintenance;
pub mod mcp;
pub mod migrate;
pub mod monitoring;
pub mod monitors;
pub mod noise;
pub mod noise_view;
pub mod ops;
pub mod outcomes;
pub mod priority;
pub mod query;
pub mod quota;
pub mod regressions;
pub mod repro_runs;
pub mod subject_text;
pub mod triage;

use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::{Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

pub use sqlx;

pub type Tx = Transaction<'static, Postgres>;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error("migration failed: {0}")]
    Migration(String),
    #[error("serialization: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, StorageError>;

#[derive(Clone)]
pub struct Db {
    pool: PgPool,
}

impl Db {
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self> {
        let pool = PgPoolOptions::new().max_connections(max_connections).acquire_timeout(Duration::from_secs(10)).connect(url).await?;
        Ok(Db { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Db { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Begins a transaction bound to one tenant. `set_config(.., true)` is transaction-local, so
    /// the binding cannot leak to the next user of the pooled connection.
    pub async fn tenant_tx(&self, tenant_id: Uuid) -> Result<Tx> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT set_config('app.tenant_id', $1, true)").bind(tenant_id.to_string()).execute(&mut *tx).await?;
        Ok(tx)
    }

    pub async fn ping(&self) -> Result<()> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }
}

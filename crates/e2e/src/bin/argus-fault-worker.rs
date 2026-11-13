//! A real worker process for the fault-injection tests (`tests/reliability.rs`): the same
//! `Worker::run` loop `argus worker` runs, configured from the environment so a test can start,
//! SIGTERM, SIGKILL and restart it. Prints `ready` once connected and `stopped` after a clean exit.
//!
//! ARGUS_FW_DATABASE_URL, ARGUS_FW_BLOB_DIR (required); ARGUS_FW_OWNER, ARGUS_FW_LEASE_SECS,
//! ARGUS_FW_CONCURRENCY, ARGUS_FW_POLL_MS, ARGUS_FW_RECOVER_MS, ARGUS_FW_GRACE_MS,
//! ARGUS_FW_RETRY_BASE_SECS (optional).

use argus_blobstore::BlobStore;
use argus_storage_postgres::Db;
use argus_worker::{Worker, WorkerConfig};
use std::time::Duration;

fn var<T: std::str::FromStr>(name: &str) -> Option<T> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let url = std::env::var("ARGUS_FW_DATABASE_URL")?;
    let dir = std::env::var("ARGUS_FW_BLOB_DIR")?;
    let db = Db::connect(&url, 16).await?;
    let blobs = BlobStore::open_fs(std::path::Path::new(&dir)).await?;
    let defaults = WorkerConfig::default();
    let config = WorkerConfig {
        owner: std::env::var("ARGUS_FW_OWNER").unwrap_or(defaults.owner.clone()),
        concurrency: var("ARGUS_FW_CONCURRENCY").unwrap_or(4),
        lease_secs: var("ARGUS_FW_LEASE_SECS").unwrap_or(30.0),
        poll_interval: Duration::from_millis(var("ARGUS_FW_POLL_MS").unwrap_or(500)),
        recover_interval: var::<u64>("ARGUS_FW_RECOVER_MS").map(Duration::from_millis).unwrap_or(defaults.recover_interval),
        shutdown_grace: var::<u64>("ARGUS_FW_GRACE_MS").map(Duration::from_millis).unwrap_or(defaults.shutdown_grace),
        retry_base_secs: var("ARGUS_FW_RETRY_BASE_SECS").unwrap_or(defaults.retry_base_secs),
        maintenance: false,
        allow_private_webhook_targets: true,
        release_eval_delay_secs: 0.0,
        triage_delay_secs: 0.0,
        causal_link_delay_secs: 0.0,
        ..defaults
    };
    let worker = Worker::new(db, blobs, config);
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        argus_server::shutdown_signal().await;
        let _ = tx.send(true);
        // After the flag is set: a test that saw this line knows no new claim starts.
        println!("stopping");
    });
    println!("ready");
    worker.run(rx).await?;
    println!("stopped");
    Ok(())
}

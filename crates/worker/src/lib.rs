//! Argus worker: claims jobs with a Postgres lease, symbolicates, groups and rolls up.
//!
//! Correctness rules (RFC §11):
//! * no row lock is held while symbolicating — claim commits first, work happens outside;
//! * a job's effects and its completion commit in ONE transaction, guarded by a compare-and-swap
//!   on the lease, so a worker that lost its lease cannot apply (or double-apply) effects;
//! * every effect is idempotent per event (occurrence keyed by event id, ledger for rollups), so
//!   a crash between any two steps is repaired by simply running the job again.

mod alert;
pub mod email;
mod process;

use argus_blobstore::BlobStore;
use argus_storage_postgres::flows::fold::RollupFold;
use argus_storage_postgres::jobs::Job;
use argus_storage_postgres::maintenance::Retention;
use argus_storage_postgres::{Db, jobs};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Lease owner identity; unique per worker process.
    pub owner: String,
    pub concurrency: usize,
    pub lease_secs: f64,
    pub poll_interval: Duration,
    pub retention: Retention,
    /// Run retention/partition maintenance from this worker.
    pub maintenance: bool,
    /// Allow alert webhooks to plain-http and private/loopback targets. Development and tests
    /// only: in production this would let a project admin reach the internal network.
    pub allow_private_webhook_targets: bool,
    /// Public base URL of the dashboard; Slack and e-mail alerts link to the issue through it.
    pub public_url: Option<String>,
    /// SMTP relay for the `email` alert channel. `None`: e-mail deliveries fail visibly.
    pub smtp: Option<email::SmtpConfig>,
    /// Debounce of release regression evaluation: a release is re-evaluated at most once per
    /// this many seconds however many events arrive (0 in tests: evaluate on the next drain).
    pub release_eval_delay_secs: f64,
    /// Model provider and prices of the triage agent (docs/adr/0008). `None`: no provider key
    /// on this worker; a triage run then ends as `provider_unavailable` without any call.
    pub triage: Option<argus_server::triage::TriageRuntime>,
    /// Wait between an issue transition and its automatic triage run, so the rest of the batch
    /// (timeline, trace, session rollup) is processed before the evidence is read. 0 in tests.
    pub triage_delay_secs: f64,
    /// Wait between grouping an error and examining it for causal links to other errors
    /// (docs/adr/0011): the spans and the other runtimes' errors that prove a link arrive in
    /// other batches. 0 in tests.
    pub causal_link_delay_secs: f64,
    /// How often one hour bucket of the flow and performance rollups may be written from an
    /// event's transaction; the changes of the events in between are folded in memory and
    /// written with the next one, or by the periodic flush (`flows::fold`). Zero writes with
    /// every event. A hard kill loses at most this much of the bucket deltas (docs/adr/0013).
    pub rollup_flush_interval: Duration,
    /// How often expired leases are looked for (a worker that died mid-job): with the lease
    /// this bounds how long a killed worker's job waits.
    pub recover_interval: Duration,
    /// On shutdown, how long in-flight jobs may run on.
    pub shutdown_grace: Duration,
    /// First retry delay of a failed job; doubled per attempt, capped at one hour.
    pub retry_base_secs: f64,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        WorkerConfig {
            owner: format!("worker-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()),
            concurrency: 4,
            lease_secs: 120.0,
            poll_interval: Duration::from_millis(500),
            retention: Retention::default(),
            maintenance: true,
            allow_private_webhook_targets: false,
            public_url: None,
            smtp: None,
            release_eval_delay_secs: 30.0,
            triage: None,
            triage_delay_secs: 30.0,
            causal_link_delay_secs: 30.0,
            rollup_flush_interval: Duration::from_secs(1),
            recover_interval: Duration::from_secs(15),
            shutdown_grace: Duration::from_secs(8),
            retry_base_secs: 5.0,
        }
    }
}

pub struct Worker {
    pub db: Db,
    pub blobs: BlobStore,
    pub config: WorkerConfig,
    pub sym: argus_symbolication::Config,
    /// Hour-bucket deltas of this process not yet written.
    pub rollups: RollupFold,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BatchOutcome {
    pub completed: usize,
    pub failed: usize,
    /// Lease was lost mid-flight; another worker owns the job now.
    pub lost: usize,
}

impl Worker {
    pub fn new(db: Db, blobs: BlobStore, config: WorkerConfig) -> Arc<Self> {
        let sym = argus_symbolication::Config { cache_dir: Some(blobs.cache_dir()) };
        let rollups = RollupFold::new(config.rollup_flush_interval);
        Arc::new(Worker { db, blobs, config, sym, rollups })
    }

    /// Claims up to `concurrency` jobs and runs them to completion. Returns what happened.
    /// Used by the main loop and directly by integration tests.
    pub async fn run_batch(self: &Arc<Self>) -> anyhow::Result<BatchOutcome> {
        let claimed = self.db.claim_jobs(&self.config.owner, self.config.concurrency as i64, self.config.lease_secs).await?;
        let mut outcome = BatchOutcome::default();
        if claimed.is_empty() {
            return Ok(outcome);
        }
        let mut set = JoinSet::new();
        for job in claimed {
            let worker = self.clone();
            set.spawn(async move { worker.run_job(job).await });
        }
        while let Some(res) = set.join_next().await {
            match res {
                Ok(JobResult::Completed) => outcome.completed += 1,
                Ok(JobResult::Failed) => outcome.failed += 1,
                Ok(JobResult::LeaseLost) => outcome.lost += 1,
                Err(e) => {
                    // A panicking job leaves its lease to expire; stale-lease recovery retries it.
                    tracing::error!(error = %e, "job task panicked");
                    outcome.failed += 1;
                }
            }
        }
        Ok(outcome)
    }

    /// Drains the queue (bounded), then writes the bucket deltas folded meanwhile, so what the
    /// drained events changed is readable when it returns. Test/CLI helper.
    pub async fn drain(self: &Arc<Self>, max_batches: usize) -> anyhow::Result<BatchOutcome> {
        let mut total = BatchOutcome::default();
        for _ in 0..max_batches {
            let o = self.run_batch().await?;
            if o == BatchOutcome::default() {
                break;
            }
            total.completed += o.completed;
            total.failed += o.failed;
            total.lost += o.lost;
        }
        self.rollups.flush(&self.db).await?;
        Ok(total)
    }

    async fn run_job(self: Arc<Self>, job: Job) -> JobResult {
        // Keep the lease alive while a long symbolication runs.
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let hb = {
            let worker = self.clone();
            let job = job.clone();
            tokio::spawn(async move {
                let period = Duration::from_secs_f64((worker.config.lease_secs / 3.0).max(1.0));
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(period) => {
                            match worker.db.heartbeat_job(&job, &worker.config.owner, worker.config.lease_secs).await {
                                Ok(true) => {}
                                Ok(false) => break,
                                Err(e) => tracing::warn!(job = job.id, error = %e, "heartbeat failed"),
                            }
                        }
                        _ = stop_rx.changed() => break,
                    }
                }
            })
        };

        let result = process::run(&self, &job).await;
        let _ = stop_tx.send(true);
        let _ = hb.await;

        match result {
            Ok(true) => JobResult::Completed,
            Ok(false) => {
                tracing::warn!(job = job.id, kind = %job.kind, "lease lost before completion; effects rolled back");
                JobResult::LeaseLost
            }
            Err(e) => {
                let msg = format!("{e:#}");
                // Exponential backoff, capped at 1 h; dead-lettered by storage after max_attempts.
                let retry_in = (self.config.retry_base_secs * 2f64.powi(job.attempts.clamp(1, 10) - 1)).min(3600.0);
                tracing::warn!(job = job.id, kind = %job.kind, attempt = job.attempts, error = %msg, retry_in, "job failed");
                if let Err(e) = self.db.fail_job(&job, &self.config.owner, &msg, retry_in).await {
                    tracing::error!(job = job.id, error = %e, "could not record job failure; lease expiry will retry it");
                }
                JobResult::Failed
            }
        }
    }

    /// Main loop: process until `shutdown` flips to true, finishing in-flight jobs.
    pub async fn run(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) -> anyhow::Result<()> {
        tracing::info!(owner = %self.config.owner, concurrency = self.config.concurrency, "argus worker started");
        let mut last_recover = tokio::time::Instant::now();
        let mut last_maintenance: Option<tokio::time::Instant> = None;
        let mut last_flush = tokio::time::Instant::now();
        loop {
            if *shutdown.borrow() {
                break;
            }
            // Bucket deltas of buckets that went quiet: busy ones ride along with their events.
            if last_flush.elapsed() >= self.config.rollup_flush_interval {
                last_flush = tokio::time::Instant::now();
                if let Err(e) = self.rollups.flush(&self.db).await {
                    tracing::warn!(error = %e, "flushing rollup deltas failed; kept for the next flush");
                }
            }
            if last_recover.elapsed() > self.config.recover_interval {
                last_recover = tokio::time::Instant::now();
                match self.db.recover_stale_jobs().await {
                    Ok(n) if n > 0 => tracing::warn!(jobs = n, "recovered jobs with expired leases"),
                    Ok(_) => {}
                    Err(e) => tracing::error!(error = %e, "stale job recovery failed"),
                }
                // The evaluation job re-queues itself; this only repairs a chain that broke.
                match self.db.ensure_monitor_evaluators().await {
                    Ok(n) if n > 0 => tracing::warn!(jobs = n, "re-armed monitor evaluation"),
                    Ok(_) => {}
                    Err(e) => tracing::error!(error = %e, "could not re-arm monitor evaluation"),
                }
                // Flow abandonment: armed when a tenant has open runs and no live sweeper.
                match self.db.ensure_flow_sweepers().await {
                    Ok(_) => {}
                    Err(e) => tracing::error!(error = %e, "could not arm the flow sweeper"),
                }
            }
            if self.config.maintenance && last_maintenance.is_none_or(|t| t.elapsed() > Duration::from_secs(3600)) {
                last_maintenance = Some(tokio::time::Instant::now());
                if let Err(e) = self.maintenance().await {
                    tracing::error!(error = %e, "maintenance failed");
                }
            }
            let idle = match self.run_batch().await {
                Ok(o) => o == BatchOutcome::default(),
                Err(e) => {
                    tracing::error!(error = %e, "claim failed");
                    true
                }
            };
            if idle {
                tokio::select! {
                    _ = tokio::time::sleep(self.config.poll_interval) => {}
                    _ = shutdown.changed() => {}
                }
            }
        }
        // In-flight jobs have finished: what they folded is written before the process exits.
        // (Only a hard kill skips this; `flows::upkeep::heal` repairs the run counters then.)
        match self.rollups.flush(&self.db).await {
            Ok(n) => tracing::info!(rollup_rows = n, "argus worker stopped"),
            Err(e) => tracing::error!(error = %e, pending = self.rollups.pending_keys(), "argus worker stopped; rollup deltas could not be written"),
        }
        Ok(())
    }

    /// Partition pre-creation, retention and temp cleanup. Safe to run from several workers.
    pub async fn maintenance(&self) -> anyhow::Result<()> {
        let now = chrono::Utc::now();
        let created = self.db.ensure_event_partitions().await?;
        let dropped = self.db.retention_global(self.config.retention, now).await?;
        let mut dedup = 0;
        let mut errors = 0;
        let (mut healed, mut compacted) = (0, 0);
        for tenant in self.db.list_tenant_ids().await? {
            let r = self.db.retention_tenant(tenant, self.config.retention, now).await?;
            dedup += r.dedup_rows;
            errors += r.error_events;
            let (h, c) = self.db.flow_upkeep(tenant, now).await?;
            healed += h;
            compacted += c.rows_removed;
        }
        let swept = self.blobs.sweep_temp(Duration::from_secs(6 * 3600)).await.unwrap_or(0);
        tracing::info!(partitions_created = created, partitions_dropped = ?dropped, dedup_rows = dedup, error_events = errors, temp_files = swept,
                       flow_buckets_healed = healed, bucket_rows_compacted = compacted, "maintenance done");
        Ok(())
    }
}

enum JobResult {
    Completed,
    Failed,
    LeaseLost,
}

pub use jobs::QueueStats;

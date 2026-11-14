//! Argus worker: claims jobs with a Postgres lease, symbolicates, groups and rolls up.
//!
//! Correctness rules (RFC §11):
//! * no row lock is held while symbolicating — claim commits first, work happens outside;
//! * a job's effects and its completion commit in ONE transaction, guarded by a compare-and-swap
//!   on the lease, so a worker that lost its lease cannot apply (or double-apply) effects;
//! * every effect is idempotent per event (occurrence keyed by event id, ledger for rollups), so
//!   a crash between any two steps is repaired by simply running the job again.
//!
//! Scheduling (docs/adr/0019):
//! * every job belongs to a lane (`jobs::Lane`); each lane has slots of its own, so slow jobs of
//!   one kind never occupy the slots another kind needs;
//! * a lane takes the next job as soon as one of its slots frees up — no batch barrier — and an
//!   idle lane wakes on `NOTIFY` from ingest, with the poll interval as the fallback;
//! * every job runs under its lane's time limit; a panic or a timeout is a failed attempt with
//!   its reason, not a lease left to expire;
//! * maintenance, lease recovery and rollup flushes run beside the lanes, never in front of them;
//! * shutdown stops claiming, lets jobs in flight finish within a grace period and gives back what
//!   is still running (queued at once, the attempt not counted).
//!
//! Every attempt's wait (due → claimed), run time and outcome is folded into the job metrics
//! (docs/adr/0027) and written per minute on a timer, never per job.

mod alert;
pub mod email;
mod process;

use argus_blobstore::BlobStore;
use argus_storage_postgres::flows::fold::RollupFold;
use argus_storage_postgres::job_metrics::{Attempt, JobMetricsFold, Outcome};
use argus_storage_postgres::jobs::{Job, Lane};
use argus_storage_postgres::maintenance::Retention;
use argus_storage_postgres::{Db, jobs};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio::task::{AbortHandle, JoinSet};

/// Slots of the lanes other than `event` (whose slots are `WorkerConfig::concurrency`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaneSlots {
    pub symbolication: usize,
    pub alert: usize,
    pub triage: usize,
    pub background: usize,
}

impl Default for LaneSlots {
    fn default() -> Self {
        LaneSlots { symbolication: 2, alert: 2, triage: 1, background: 2 }
    }
}

/// Longest a job of each lane may run. Past it the attempt is abandoned and retried with
/// backoff (and dead-lettered after `max_attempts`): a job that hangs frees its slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobTimeouts {
    pub event: Duration,
    pub symbolication: Duration,
    pub alert: Duration,
    pub triage: Duration,
    pub background: Duration,
}

impl Default for JobTimeouts {
    fn default() -> Self {
        JobTimeouts {
            event: Duration::from_secs(300),
            symbolication: Duration::from_secs(600),
            alert: Duration::from_secs(120),
            triage: Duration::from_secs(1800),
            background: Duration::from_secs(900),
        }
    }
}

impl JobTimeouts {
    pub fn of(&self, lane: Lane) -> Duration {
        match lane {
            Lane::Event => self.event,
            Lane::Symbolication => self.symbolication,
            Lane::Alert => self.alert,
            Lane::Triage => self.triage,
            Lane::Background => self.background,
        }
    }
}

#[derive(Debug, Clone)]
pub struct WorkerConfig {
    /// Lease owner identity; unique per worker process.
    pub owner: String,
    /// Slots of the event lane (`ARGUS_WORKER_CONCURRENCY`), and the batch size of `run_batch`.
    pub concurrency: usize,
    /// Slots of the other lanes. Total jobs in flight: `concurrency` + these.
    pub slots: LaneSlots,
    pub job_timeouts: JobTimeouts,
    pub lease_secs: f64,
    /// How long an idle lane waits before looking again when no `NOTIFY` arrives (jobs that
    /// became due, notifications lost while the listener reconnected, other writers).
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
    /// Debounce of the issue priority assessment (docs/adr/0037): a project's priorities are
    /// assessed at most once per this many seconds however many events arrive. 0 in tests.
    pub priority_delay_secs: f64,
    /// The release monitoring check (docs/adr/0038): debounce, interval, grace and alarm delay.
    pub monitoring: argus_server::monitoring::Config,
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
    /// On shutdown, how long in-flight jobs may run on before they are given back.
    pub shutdown_grace: Duration,
    /// First retry delay of a failed job; doubled per attempt, capped at one hour.
    pub retry_base_secs: f64,
    /// How often the job metrics folded in memory are written (docs/adr/0027). A hard kill loses
    /// at most this much of them.
    pub metrics_flush_interval: Duration,
    /// How long after its deadline an outcome expectation without a fulfilment waits for
    /// evidence of lost telemetry before it is judged (docs/adr/0039). 0 in tests.
    pub outcome_settle_secs: f64,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        WorkerConfig {
            owner: format!("worker-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()),
            concurrency: 4,
            slots: LaneSlots::default(),
            job_timeouts: JobTimeouts::default(),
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
            priority_delay_secs: 10.0,
            monitoring: argus_server::monitoring::Config::default(),
            causal_link_delay_secs: 30.0,
            rollup_flush_interval: Duration::from_secs(1),
            recover_interval: Duration::from_secs(15),
            // Below Docker's default 10 s stop timeout: the give-back happens before a SIGKILL.
            shutdown_grace: Duration::from_secs(8),
            retry_base_secs: 5.0,
            metrics_flush_interval: Duration::from_secs(10),
            outcome_settle_secs: argus_domain::outcome::DEFAULT_SETTLE_SECS,
        }
    }
}

impl WorkerConfig {
    pub fn slots_of(&self, lane: Lane) -> usize {
        match lane {
            Lane::Event => self.concurrency,
            Lane::Symbolication => self.slots.symbolication,
            Lane::Alert => self.slots.alert,
            Lane::Triage => self.slots.triage,
            Lane::Background => self.slots.background,
        }
    }

    /// Jobs this worker runs at once, all lanes together.
    pub fn total_slots(&self) -> usize {
        Lane::ALL.iter().map(|l| self.slots_of(*l)).sum()
    }
}

pub struct Worker {
    pub db: Db,
    pub blobs: BlobStore,
    pub config: WorkerConfig,
    pub sym: argus_symbolication::Config,
    /// Hour-bucket deltas of this process not yet written.
    pub rollups: RollupFold,
    /// Job metrics of this process not yet written.
    pub job_metrics: JobMetricsFold,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BatchOutcome {
    pub completed: usize,
    pub failed: usize,
    /// Lease was lost mid-flight; another worker owns the job now.
    pub lost: usize,
}

impl BatchOutcome {
    fn add(&mut self, r: JobResult) {
        match r {
            JobResult::Completed => self.completed += 1,
            JobResult::Failed => self.failed += 1,
            JobResult::LeaseLost => self.lost += 1,
        }
    }
}

/// One wake-up signal per lane: `notify_one` keeps a permit when the lane is busy, so a wake
/// is never lost, and many wakes while busy are one claim.
struct Wakers([Notify; 5]);

impl Wakers {
    fn new() -> Arc<Wakers> {
        Arc::new(Wakers(std::array::from_fn(|_| Notify::new())))
    }
    fn of(&self, lane: Lane) -> &Notify {
        &self.0[Lane::ALL.iter().position(|l| *l == lane).unwrap_or(0)]
    }
    fn wake(&self, lanes: &[Lane]) {
        for lane in lanes {
            self.of(*lane).notify_one();
        }
    }
}

/// Aborts a spawned task when its owner goes away (an aborted or timed-out job takes its
/// heartbeat and its body with it).
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn panic_message(e: tokio::task::JoinError) -> String {
    if e.is_cancelled() {
        return "cancelled".into();
    }
    let p = e.into_panic();
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a non-string panic payload".into())
}

impl Worker {
    pub fn new(db: Db, blobs: BlobStore, config: WorkerConfig) -> Arc<Self> {
        let sym = argus_symbolication::Config { cache_dir: Some(blobs.cache_dir()) };
        let rollups = RollupFold::new(config.rollup_flush_interval);
        Arc::new(Worker { db, blobs, config, sym, rollups, job_metrics: JobMetricsFold::default() })
    }

    /// Claims up to `concurrency` jobs of any lane and runs them to completion. Returns what
    /// happened. A test and CLI helper (`drain`); the main loop is [`Worker::run`].
    pub async fn run_batch(self: &Arc<Self>) -> anyhow::Result<BatchOutcome> {
        let claimed = self.db.claim_jobs(&self.config.owner, self.config.concurrency as i64, self.config.lease_secs).await?;
        let mut outcome = BatchOutcome::default();
        let mut set = JoinSet::new();
        for job in claimed {
            set.spawn(self.clone().run_job(job));
        }
        while let Some(res) = set.join_next().await {
            match res {
                Ok(r) => outcome.add(r),
                Err(e) => {
                    tracing::error!(error = %e, "job task failed");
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
        self.job_metrics.flush(&self.db).await?;
        Ok(total)
    }

    async fn run_job(self: Arc<Self>, job: Job) -> JobResult {
        let lane = Lane::of(&job.kind, &job.payload);
        // Keep the lease alive while a long symbolication runs.
        let hb = {
            let worker = self.clone();
            let job = job.clone();
            tokio::spawn(async move {
                let period = Duration::from_secs_f64((worker.config.lease_secs / 3.0).max(1.0));
                loop {
                    tokio::time::sleep(period).await;
                    match worker.db.heartbeat_job(&job, &worker.config.owner, worker.config.lease_secs).await {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => tracing::warn!(job = job.id, error = %e, "heartbeat failed"),
                    }
                }
            })
        };
        let _hb = AbortOnDrop(hb.abort_handle());

        // The body runs in a task of its own: a panic becomes this attempt's recorded failure,
        // and a timeout abandons it (its open transaction rolls back) without waiting for it.
        let body = {
            let worker = self.clone();
            let job = job.clone();
            tokio::spawn(async move { process::run(&worker, &job).await })
        };
        let _body = AbortOnDrop(body.abort_handle());
        let limit = self.config.job_timeouts.of(lane);
        let started = std::time::Instant::now();
        #[derive(Clone, Copy)]
        enum Cause {
            Error,
            Panic,
            Timeout,
        }
        let result = match tokio::time::timeout(limit, body).await {
            Ok(Ok(r)) => r.map_err(|e| (Cause::Error, e)),
            Ok(Err(e)) => Err((Cause::Panic, anyhow::anyhow!("job panicked: {}", panic_message(e)))),
            Err(_) => Err((Cause::Timeout, anyhow::anyhow!("timed out after {} s (the {} lane's limit)", limit.as_secs_f64(), lane.as_str()))),
        };
        let run_ms = started.elapsed().as_secs_f64() * 1000.0;
        drop(_hb);

        let (result, outcome) = match result {
            Ok(true) => (JobResult::Completed, Some(Outcome::Completed)),
            Ok(false) => {
                tracing::warn!(job = job.id, kind = %job.kind, "lease lost before completion; effects rolled back");
                (JobResult::LeaseLost, Some(Outcome::LeaseLost))
            }
            Err((cause, e)) => {
                let msg = format!("{e:#}");
                // Exponential backoff, capped at 1 h; dead-lettered by storage after max_attempts.
                let retry_in = (self.config.retry_base_secs * 2f64.powi(job.attempts.clamp(1, 10) - 1)).min(3600.0);
                tracing::warn!(job = job.id, kind = %job.kind, attempt = job.attempts, error = %msg, retry_in, "job failed");
                let outcome = match self.db.fail_job_state(&job, &self.config.owner, &msg, retry_in).await {
                    Ok(Some(dead)) => Some(match cause {
                        Cause::Error if dead => Outcome::Dead,
                        Cause::Error => Outcome::Failed,
                        Cause::Panic => Outcome::Panicked { dead },
                        Cause::Timeout => Outcome::TimedOut { dead },
                    }),
                    // Someone else owns the job's outcome now.
                    Ok(None) => Some(Outcome::LeaseLost),
                    Err(e) => {
                        tracing::error!(job = job.id, error = %e, "could not record job failure; lease expiry will retry it");
                        // The attempt is counted when its lease is recovered.
                        None
                    }
                };
                (JobResult::Failed, outcome)
            }
        };
        if let Some(outcome) = outcome {
            self.job_metrics.record(Attempt {
                tenant_id: job.tenant_id,
                project_id: job.project_id,
                kind: &job.kind,
                payload: &job.payload,
                wait_ms: Some(job.wait_ms),
                run_ms: Some(run_ms),
                outcome,
            });
        }
        result
    }

    /// Main loop: process until `shutdown` flips to true, then finish (or give back) in-flight jobs.
    pub async fn run(self: Arc<Self>, shutdown: watch::Receiver<bool>) -> anyhow::Result<()> {
        let pool_max = self.db.pool().options().get_max_connections() as usize;
        let slots = self.config.total_slots();
        tracing::info!(owner = %self.config.owner, slots, event = self.config.concurrency, symbolication = self.config.slots.symbolication,
                       alert = self.config.slots.alert, triage = self.config.slots.triage, background = self.config.slots.background, "argus worker started");
        if pool_max < slots + 3 {
            tracing::warn!(
                pool_max,
                slots,
                "the database pool is smaller than the job slots + 3 (listener, heartbeats, housekeeping): jobs will wait for connections"
            );
        }
        let wakers = Wakers::new();
        let mut side = JoinSet::new();
        side.spawn(self.clone().listen(wakers.clone(), shutdown.clone()));
        side.spawn(self.clone().housekeeping(wakers.clone(), shutdown.clone()));
        if self.config.maintenance {
            side.spawn(self.clone().maintenance_loop(shutdown.clone()));
        }
        let mut lanes = JoinSet::new();
        for lane in Lane::ALL {
            let n = self.config.slots_of(lane);
            if n > 0 {
                lanes.spawn(self.clone().lane_loop(lane, n, wakers.clone(), shutdown.clone()));
            } else {
                tracing::warn!(lane = lane.as_str(), "lane has no slots in this worker: its jobs wait for another worker");
            }
        }

        // Every lane returns once shutdown flips, with the jobs it still runs.
        let mut in_flight = Vec::new();
        while let Some(r) = lanes.join_next().await {
            match r {
                Ok(set) => in_flight.push(set),
                Err(e) => tracing::error!(error = %e, "lane task failed"),
            }
        }
        let deadline = tokio::time::Instant::now() + self.config.shutdown_grace;
        let mut left = 0;
        for set in &mut in_flight {
            while let Ok(Some(_)) = tokio::time::timeout_at(deadline, set.join_next()).await {}
            left += set.len();
        }
        if left > 0 {
            // First give the jobs back (another worker may start them now), then stop them: a job
            // that still reaches its completion meanwhile is refused by the lease CAS.
            match self.db.release_jobs(&self.config.owner).await {
                Ok(n) => tracing::warn!(given_back = n, still_running = left, "shutdown grace over; jobs given back"),
                Err(e) => tracing::error!(error = %e, still_running = left, "could not give jobs back; their leases will expire"),
            }
            for set in &mut in_flight {
                set.abort_all();
                while set.join_next().await.is_some() {}
            }
        }
        side.abort_all();
        while side.join_next().await.is_some() {}
        // What the finished jobs folded is written before the process exits.
        // (Only a hard kill skips this; `flows::upkeep::heal` repairs the run counters then.)
        if let Err(e) = self.job_metrics.flush(&self.db).await {
            tracing::warn!(error = %e, pending = self.job_metrics.pending_keys(), "job metrics could not be written at shutdown");
        }
        match self.rollups.flush(&self.db).await {
            Ok(n) => tracing::info!(rollup_rows = n, "argus worker stopped"),
            Err(e) => tracing::error!(error = %e, pending = self.rollups.pending_keys(), "argus worker stopped; rollup deltas could not be written"),
        }
        Ok(())
    }

    /// One lane: keeps its slots busy while it has due jobs; claims again the moment a slot frees
    /// up; idles until a wake-up, a job finishing, the poll interval or shutdown. Returns the jobs
    /// still running when shutdown flipped.
    async fn lane_loop(self: Arc<Self>, lane: Lane, slots: usize, wakers: Arc<Wakers>, mut shutdown: watch::Receiver<bool>) -> JoinSet<JobResult> {
        let mut running: JoinSet<JobResult> = JoinSet::new();
        loop {
            while let Some(r) = running.try_join_next() {
                self.finished(lane, r, &wakers);
            }
            if *shutdown.borrow() {
                break;
            }
            // Every pass claims for the free slots: after a job finished (the next one starts at
            // once), after a wake-up, after the poll interval. A claim that fills the slots may
            // have left more behind; the next completion claims again.
            let free = slots.saturating_sub(running.len());
            if free > 0 {
                match self.db.claim_lane(&self.config.owner, lane, free as i64, self.config.lease_secs).await {
                    Ok(jobs) => {
                        for job in jobs {
                            running.spawn(self.clone().run_job(job));
                        }
                    }
                    Err(e) => tracing::error!(lane = lane.as_str(), error = %e, "claim failed"),
                }
            }
            tokio::select! {
                Some(r) = running.join_next(), if !running.is_empty() => self.finished(lane, r, &wakers),
                _ = wakers.of(lane).notified() => {}
                _ = tokio::time::sleep(self.config.poll_interval) => {}
                _ = shutdown.changed() => {}
            }
        }
        running
    }

    fn finished(&self, lane: Lane, r: Result<JobResult, tokio::task::JoinError>, wakers: &Wakers) {
        match r {
            // Grouping an error may have queued an alert, a triage run or a causal examination.
            Ok(JobResult::Completed) if lane == Lane::Symbolication => wakers.wake(&[Lane::Alert, Lane::Triage, Lane::Background]),
            Ok(_) => {}
            Err(e) => tracing::error!(lane = lane.as_str(), error = %e, "job task failed"),
        }
    }

    /// Turns `NOTIFY`s on `jobs::WAKE_CHANNEL` into lane wake-ups. Reconnects after a lost
    /// connection; notifications sent meanwhile are lost, which the poll interval covers.
    async fn listen(self: Arc<Self>, wakers: Arc<Wakers>, mut shutdown: watch::Receiver<bool>) {
        loop {
            let mut listener = match self.db.job_listener().await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!(error = %e, "cannot listen for new jobs; polling only until the database is back");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(1)) => continue,
                        _ = shutdown.changed() => return,
                    }
                }
            };
            // Whatever was notified while not listening.
            wakers.wake(&Lane::ALL);
            loop {
                tokio::select! {
                    n = listener.recv() => match n {
                        Ok(n) => wakers.wake(&Lane::woken_by(n.payload())),
                        Err(e) => {
                            tracing::warn!(error = %e, "job listener lost its connection");
                            break;
                        }
                    },
                    _ = shutdown.changed() => return,
                }
            }
        }
    }

    /// Lease recovery, singleton re-arming and the rollup flush, on their own timers.
    async fn housekeeping(self: Arc<Self>, wakers: Arc<Wakers>, mut shutdown: watch::Receiver<bool>) {
        let mut recover = tokio::time::interval(self.config.recover_interval);
        let mut flush = tokio::time::interval(self.config.rollup_flush_interval.max(Duration::from_millis(100)));
        let mut metrics = tokio::time::interval(self.config.metrics_flush_interval.max(Duration::from_millis(100)));
        recover.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        metrics.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = recover.tick() => {
                    match self.db.recover_stale_jobs_detailed().await {
                        Ok(jobs) if !jobs.is_empty() => {
                            tracing::warn!(jobs = jobs.len(), "recovered jobs with expired leases");
                            for j in &jobs {
                                self.job_metrics.record(Attempt {
                                    tenant_id: j.tenant_id,
                                    project_id: j.project_id,
                                    kind: &j.kind,
                                    payload: &j.payload,
                                    wait_ms: None,
                                    run_ms: None,
                                    outcome: Outcome::LeaseExpired { dead: j.dead },
                                });
                            }
                            wakers.wake(&Lane::ALL);
                        }
                        Ok(_) => {}
                        Err(e) => tracing::error!(error = %e, "stale job recovery failed"),
                    }
                    // The evaluation job re-queues itself; this only repairs a chain that broke.
                    match self.db.ensure_monitor_evaluators().await {
                        Ok(n) if n > 0 => {
                            tracing::warn!(jobs = n, "re-armed monitor evaluation");
                            wakers.wake(&[Lane::Background]);
                        }
                        Ok(_) => {}
                        Err(e) => tracing::error!(error = %e, "could not re-arm monitor evaluation"),
                    }
                    // Dependency alert rules: the same repair for their evaluation chain.
                    match self.db.ensure_dependency_evaluators().await {
                        Ok(n) if n > 0 => {
                            tracing::warn!(jobs = n, "re-armed dependency alert evaluation");
                            wakers.wake(&[Lane::Background]);
                        }
                        Ok(_) => {}
                        Err(e) => tracing::error!(error = %e, "could not re-arm dependency alert evaluation"),
                    }
                    // Flow abandonment: armed when a tenant has open runs and no live sweeper.
                    if let Err(e) = self.db.ensure_flow_sweepers().await {
                        tracing::error!(error = %e, "could not arm the flow sweeper");
                    }
                    // Outcome expectations (docs/adr/0039): the same repair for their sweeper.
                    if let Err(e) = self.db.ensure_outcome_sweepers().await {
                        tracing::error!(error = %e, "could not arm the outcome sweeper");
                    }
                    // Issue priorities (docs/adr/0037): projects with dirty issues no event queued a
                    // job for (monitors, signals, state changes) and the hourly sweep.
                    // Release monitoring (docs/adr/0038): every project with a live release is checked
                    // about once per interval (debounced by its queue flag).
                    match self.db.ensure_monitoring_evaluations(self.config.monitoring.interval_secs).await {
                        Ok(n) if n > 0 => wakers.wake(&[Lane::Background]),
                        Ok(_) => {}
                        Err(e) => tracing::error!(error = %e, "could not queue the release monitoring check"),
                    }
                    match self.db.ensure_priority_assessments(self.config.priority_delay_secs).await {
                        Ok(n) if n > 0 => wakers.wake(&[Lane::Background]),
                        Ok(_) => {}
                        Err(e) => tracing::error!(error = %e, "could not queue the priority assessment"),
                    }
                }
                // Bucket deltas of buckets that went quiet: busy ones ride along with their events.
                _ = flush.tick() => {
                    if let Err(e) = self.rollups.flush(&self.db).await {
                        tracing::warn!(error = %e, "flushing rollup deltas failed; kept for the next flush");
                    }
                }
                _ = metrics.tick() => {
                    if let Err(e) = self.job_metrics.flush(&self.db).await {
                        tracing::warn!(error = %e, "writing job metrics failed; kept for the next flush");
                    }
                }
                _ = shutdown.changed() => return,
            }
        }
    }

    /// Maintenance at start and then hourly, beside the lanes: however long it takes, jobs keep
    /// being processed (it uses its own connections, in bounded steps).
    async fn maintenance_loop(self: Arc<Self>, mut shutdown: watch::Receiver<bool>) {
        loop {
            if let Err(e) = self.maintenance().await {
                tracing::error!(error = %e, "maintenance failed");
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(3600)) => {}
                _ = shutdown.changed() => return,
            }
        }
    }

    /// Partition pre-creation, retention and temp cleanup. Safe to run from several workers.
    pub async fn maintenance(&self) -> anyhow::Result<()> {
        let now = chrono::Utc::now();
        let created = self.db.ensure_event_partitions().await?;
        let dropped = self.db.retention_global(self.config.retention, now).await?;
        let mut dedup = 0;
        let mut errors = 0;
        let (mut healed, mut compacted, mut monitoring) = (0, 0, 0);
        for tenant in self.db.list_tenant_ids().await? {
            let r = self.db.retention_tenant(tenant, self.config.retention, now).await?;
            dedup += r.dedup_rows;
            errors += r.error_events;
            monitoring += r.monitoring.total();
            let (h, c) = self.db.flow_upkeep(tenant, now).await?;
            healed += h;
            compacted += c.rows_removed;
        }
        // Job metrics are kept as long as the timeline they describe.
        let metrics = self.db.delete_job_metrics_before(now - chrono::Duration::days(self.config.retention.timeline_days)).await?;
        let swept = self.blobs.sweep_temp(Duration::from_secs(6 * 3600)).await.unwrap_or(0);
        tracing::info!(partitions_created = created, partitions_dropped = ?dropped, dedup_rows = dedup, error_events = errors, temp_files = swept,
                       flow_buckets_healed = healed, bucket_rows_compacted = compacted, job_metric_rows = metrics, monitoring_rows = monitoring,
                       "maintenance done");
        Ok(())
    }
}

enum JobResult {
    Completed,
    Failed,
    LeaseLost,
}

pub use jobs::QueueStats;

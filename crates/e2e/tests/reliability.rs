//! G11 fault injection against real Postgres: workers killed mid-job (SIGKILL of a real worker
//! process), restarted, shut down with jobs in flight, slow jobs holding slots, leases taken over,
//! database connections dropped during ingest and during processing, the database refusing
//! connections for a while, and duplicate delivery after a lost ACK at the quota boundary.
//!
//! Every test asserts the EFFECT exactly once — events stored, timeline ledger rows, session
//! counters, issue occurrences — and a bounded recovery time.
//!
//! Synchronisation never relies on a sleep alone: a job is held mid-transaction by a row lock the
//! test takes on purpose (it is then provably "in flight": its backend shows up in
//! `pg_stat_activity` waiting on that lock), and every wait polls a database condition with a
//! deadline. The only sleep is `fresh_minute`, which aligns quota tests with the wall-clock
//! minute the quota window uses.

use argus_e2e::{Harness, admin_url, now_iso};
use argus_storage_postgres::jobs;
use argus_storage_postgres::sqlx::{self, PgPool, Row};
use argus_worker::{Worker, WorkerConfig};
use serde_json::{Value, json};
use std::future::Future;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use uuid::Uuid;

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

/// Polls `check` every 10 ms until it holds; panics after `limit`. Returns how long it took.
async fn wait_for<F, Fut>(what: &str, limit: Duration, mut check: F) -> Duration
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = Instant::now();
    loop {
        if check().await {
            return start.elapsed();
        }
        assert!(start.elapsed() < limit, "timed out after {limit:?} waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Superuser pool on the test database (bypasses row level security): locks, counts, kills.
async fn superuser(h: &Harness) -> PgPool {
    PgPool::connect(&h.owner_url).await.unwrap()
}

async fn scalar(pool: &PgPool, sql: &'static str) -> i64 {
    sqlx::query(sql).fetch_one(pool).await.unwrap().get::<i64, _>(0)
}

/// Backends of the runtime role in this test database that wait for a lock.
async fn lock_waiters(pool: &PgPool, db: &str) -> Vec<(i32, String)> {
    sqlx::query("SELECT pid, query FROM pg_stat_activity WHERE datname = $1 AND usename = 'argus_app' AND wait_event_type = 'Lock'")
        .bind(db)
        .fetch_all(pool)
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("pid"), r.get("query")))
        .collect()
}

async fn wait_for_lock_waiters(pool: &PgPool, db: &str, n: usize, what: &str) {
    wait_for(what, Duration::from_secs(15), || async { lock_waiters(pool, db).await.len() >= n }).await;
}

/// A `domain` event: it also feeds the flow rollups, so its job is completed FIRST in its
/// transaction (the job row is locked by the open transaction while the rest is written).
fn domain(session: Uuid) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "cart.add", "occurred_at": now_iso(), "session_id": session })
}

/// A `network` event: its job is completed LAST, after the effects (the job row is untouched
/// while the transaction is open).
fn network(session: Uuid) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "network", "name": "GET /api/cart", "occurred_at": now_iso(), "session_id": session })
}

/// Every error of this shape is one issue.
fn error(session: Uuid) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": session, "platform": "node",
            "exception": { "handled": false, "mechanism": "node_uncaught", "values": [{ "type": "Error", "message": "reliability boom" }] } })
}

/// Timeline ledger rows: one per event whose processing committed.
async fn processed(pool: &PgPool) -> i64 {
    scalar(pool, "SELECT count(*) FROM processing_ledger WHERE processor = 'timeline'").await
}

async fn session_count(pool: &PgPool, session: Uuid) -> i64 {
    sqlx::query("SELECT event_count::bigint FROM sessions WHERE session_id = $1").bind(session).fetch_one(pool).await.unwrap().get(0)
}

/// Takes the session's row lock and keeps it until the returned transaction ends: the next event
/// of that session is then held in the middle of its processing transaction.
async fn hold_session(pool: &PgPool, session: Uuid) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM sessions WHERE session_id = $1 FOR UPDATE").bind(session).fetch_one(&mut *tx).await.unwrap();
    tx
}

/// Quota windows are wall-clock minutes: start a quota test with at least 10 s of the minute left.
async fn fresh_minute() {
    let s = chrono::Utc::now().timestamp().rem_euclid(60);
    if s > 50 {
        tokio::time::sleep(Duration::from_secs((61 - s) as u64)).await;
    }
}

/// The in-process worker's main loop, stopped (and awaited) by `stop`.
struct Loop {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Loop {
    fn start(worker: Arc<Worker>) -> Loop {
        let (stop, rx) = watch::channel(false);
        Loop { stop, task: tokio::spawn(worker.run(rx)) }
    }
    async fn stop(self) {
        let _ = self.stop.send(true);
        tokio::time::timeout(Duration::from_secs(30), self.task).await.expect("worker loop stops").unwrap().unwrap();
    }
}

fn worker(h: &Harness, owner: &str, config: WorkerConfig) -> Arc<Worker> {
    Worker::new(
        h.db.clone(),
        h.blobs.clone(),
        WorkerConfig {
            owner: owner.into(),
            allow_private_webhook_targets: true,
            release_eval_delay_secs: 0.0,
            triage_delay_secs: 0.0,
            causal_link_delay_secs: 0.0,
            poll_interval: Duration::from_millis(500),
            ..config
        },
    )
}

/// A real worker process (`argus-fault-worker`: `Worker::run`, as `argus worker` runs it).
struct WorkerProcess {
    child: Child,
    stopping: Arc<std::sync::atomic::AtomicBool>,
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl WorkerProcess {
    async fn start(h: &Harness, owner: &str, env: &[(&str, &str)]) -> WorkerProcess {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_argus-fault-worker"));
        cmd.env("ARGUS_FW_DATABASE_URL", &h.app_url)
            .env("ARGUS_FW_BLOB_DIR", &h.blob_dir)
            .env("ARGUS_FW_OWNER", owner)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn argus-fault-worker");
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let first = tokio::time::timeout(Duration::from_secs(30), lines.next_line()).await.expect("worker process starts").unwrap();
        assert_eq!(first.as_deref(), Some("ready"));
        let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (seen_stopping, seen_stopped) = (stopping.clone(), stopped.clone());
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                match line.as_str() {
                    "stopping" => seen_stopping.store(true, std::sync::atomic::Ordering::SeqCst),
                    "stopped" => seen_stopped.store(true, std::sync::atomic::Ordering::SeqCst),
                    _ => {}
                }
            }
        });
        WorkerProcess { child, stopping, stopped }
    }

    /// Sends SIGTERM and waits until the worker has seen it (`stopping`): from then on it starts
    /// no new claim.
    async fn sigterm(&self) {
        let pid = self.child.id().expect("running").to_string();
        assert!(std::process::Command::new("kill").args(["-TERM", &pid]).status().unwrap().success());
        wait_for("`stopping` on stdout", Duration::from_secs(5), || async { self.stopping.load(std::sync::atomic::Ordering::SeqCst) }).await;
    }

    async fn sigkill(&mut self) {
        self.child.kill().await.unwrap();
    }

    fn running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Waits for a clean exit (status 0, `stopped` printed) within `limit`.
    async fn exits_cleanly(&mut self, limit: Duration) -> Duration {
        let start = Instant::now();
        let status = tokio::time::timeout(limit, self.child.wait()).await.unwrap_or_else(|_| panic!("worker process did not exit within {limit:?}")).unwrap();
        assert!(status.success(), "worker process exited with {status}");
        wait_for("`stopped` on stdout", Duration::from_secs(2), || async { self.stopped.load(std::sync::atomic::Ordering::SeqCst) }).await;
        start.elapsed()
    }
}

// ---------------------------------------------------------------------------------------------
// Kill, restart, shutdown
// ---------------------------------------------------------------------------------------------

/// SIGKILL of a real worker process while its job's transaction is open (effects written, not
/// committed). Nothing of that attempt survives, the lease expires, a restarted worker applies the
/// event exactly once — within lease + recovery interval.
#[tokio::test]
async fn sigkill_mid_job_applies_the_event_exactly_once_after_restart() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let session = Uuid::now_v7();
    h.ingest(vec![domain(session)], json!({})).await;
    h.drain().await;

    let lock = hold_session(&pg, session).await;
    let fast = [("ARGUS_FW_LEASE_SECS", "2"), ("ARGUS_FW_RECOVER_MS", "200"), ("ARGUS_FW_POLL_MS", "50")];
    let mut first = WorkerProcess::start(&h, "killed", &fast).await;
    h.ingest(vec![domain(session)], json!({})).await;
    wait_for_lock_waiters(&pg, &h.db_name, 1, "the worker to hold the event mid-transaction").await;
    first.sigkill().await;
    lock.rollback().await.unwrap();

    // The killed attempt left a lease behind and no effect.
    let row = sqlx::query("SELECT state, lease_owner FROM jobs WHERE kind = 'process_event'").fetch_one(&pg).await.unwrap();
    assert_eq!((row.get::<String, _>("state"), row.get::<Option<String>, _>("lease_owner")), ("running".into(), Some("killed".into())));
    assert_eq!(session_count(&pg, session).await, 1);

    let started = Instant::now();
    let mut second = WorkerProcess::start(&h, "restarted", &fast).await;
    wait_for("the restarted worker to apply the event", Duration::from_secs(10), || async { scalar(&pg, "SELECT count(*) FROM jobs").await == 0 }).await;
    let recovery = started.elapsed();
    eprintln!("sigkill recovery: {recovery:?} (lease 2 s, recovery interval 0.2 s)");
    assert!(recovery < Duration::from_secs(5), "recovered in {recovery:?}");

    assert_eq!(scalar(&pg, "SELECT count(*) FROM events").await, 2);
    assert_eq!(processed(&pg).await, 2);
    assert_eq!(session_count(&pg, session).await, 2);
    second.sigterm().await;
    second.exits_cleanly(Duration::from_secs(10)).await;
}

/// SIGTERM with a job in flight: the worker stops claiming, lets the job finish, writes what it
/// folded and exits 0. Nothing is applied twice, nothing is left leased.
#[tokio::test]
async fn sigterm_lets_the_job_in_flight_finish_then_exits_cleanly() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let session = Uuid::now_v7();
    h.ingest(vec![network(session)], json!({})).await;
    h.drain().await;

    let lock = hold_session(&pg, session).await;
    let mut w = WorkerProcess::start(&h, "graceful", &[("ARGUS_FW_GRACE_MS", "30000"), ("ARGUS_FW_POLL_MS", "50")]).await;
    h.ingest(vec![network(session)], json!({})).await;
    wait_for_lock_waiters(&pg, &h.db_name, 1, "the job to be in flight").await;
    w.sigterm().await;
    // Still running: the job in flight is waited for.
    tokio::task::yield_now().await;
    assert!(w.running());
    // Queued after the signal: must not be claimed by the stopping worker.
    h.ingest(vec![network(Uuid::now_v7())], json!({})).await;
    lock.rollback().await.unwrap();
    w.exits_cleanly(Duration::from_secs(10)).await;

    assert_eq!(session_count(&pg, session).await, 2);
    let left = sqlx::query("SELECT state, attempts, lease_owner FROM jobs").fetch_all(&pg).await.unwrap();
    assert_eq!(left.len(), 1, "only the job queued after SIGTERM is left");
    assert_eq!(left[0].get::<String, _>("state"), "queued");
    assert_eq!(left[0].get::<i32, _>("attempts"), 0, "a stopping worker claims nothing new");
    h.drain().await;
    assert_eq!(processed(&pg).await, 3);
}

/// SIGTERM with a job that outlasts the shutdown grace: the worker gives the job back (queued at
/// once, the attempt not counted) and exits within the grace, instead of waiting for it or
/// leaving it leased until the lease expires. Another worker then applies it exactly once.
#[tokio::test]
async fn sigterm_past_the_grace_gives_the_job_back_and_exits() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let session = Uuid::now_v7();
    h.ingest(vec![network(session)], json!({})).await;
    h.drain().await;

    let lock = hold_session(&pg, session).await;
    let mut w = WorkerProcess::start(&h, "impatient", &[("ARGUS_FW_GRACE_MS", "500"), ("ARGUS_FW_POLL_MS", "50"), ("ARGUS_FW_LEASE_SECS", "120")]).await;
    h.ingest(vec![network(session)], json!({})).await;
    wait_for_lock_waiters(&pg, &h.db_name, 1, "the job to be in flight").await;
    w.sigterm().await;
    let took = w.exits_cleanly(Duration::from_secs(5)).await;
    eprintln!("exit past the grace: {took:?} (grace 0.5 s)");

    let row = sqlx::query("SELECT state, attempts, lease_owner, run_at <= now() AS due FROM jobs").fetch_one(&pg).await.unwrap();
    assert_eq!(row.get::<String, _>("state"), "queued", "given back, not left leased for 120 s");
    assert_eq!(row.get::<Option<String>, _>("lease_owner"), None);
    assert_eq!(row.get::<i32, _>("attempts"), 0, "an interrupted attempt is not a failure");
    assert!(row.get::<bool, _>("due"));
    lock.rollback().await.unwrap();
    h.drain().await;
    assert_eq!(session_count(&pg, session).await, 2);
    assert_eq!(processed(&pg).await, 2);
    assert_eq!(scalar(&pg, "SELECT count(*) FROM jobs").await, 0);
}

/// Continuous ingest across two restarts and a SIGKILL: every event is applied exactly once.
#[tokio::test]
async fn restarts_and_a_kill_under_continuous_ingest_lose_and_double_nothing() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let fast = [("ARGUS_FW_LEASE_SECS", "2"), ("ARGUS_FW_RECOVER_MS", "200"), ("ARGUS_FW_POLL_MS", "50"), ("ARGUS_FW_GRACE_MS", "2000")];
    let sessions: Vec<Uuid> = (0..5).map(|_| Uuid::now_v7()).collect();
    let mut sent = 0usize;
    for round in 0..3 {
        let mut w = WorkerProcess::start(&h, &format!("round-{round}"), &fast).await;
        for i in 0..20 {
            h.ingest(vec![domain(sessions[i % sessions.len()]), domain(sessions[(i + 1) % sessions.len()])], json!({})).await;
        }
        sent += 40;
        // Some of this round's events are processed, some may be in flight right now.
        wait_for("processing to start", Duration::from_secs(10), || async { processed(&pg).await > 0 }).await;
        if round == 1 {
            w.sigkill().await;
        } else {
            w.sigterm().await;
            w.exits_cleanly(Duration::from_secs(10)).await;
        }
    }
    let mut last = WorkerProcess::start(&h, "last", &fast).await;
    let sent = sent as i64;
    wait_for("every event to be applied", Duration::from_secs(20), || async {
        processed(&pg).await == sent && scalar(&pg, "SELECT count(*) FROM jobs").await == 0
    })
    .await;
    assert_eq!(scalar(&pg, "SELECT count(*) FROM events").await, sent);
    assert_eq!(scalar(&pg, "SELECT sum(event_count)::bigint FROM sessions").await, sent);
    last.sigterm().await;
    last.exits_cleanly(Duration::from_secs(10)).await;
}

// ---------------------------------------------------------------------------------------------
// Leases and heartbeats
// ---------------------------------------------------------------------------------------------

/// A worker whose heartbeat stopped reaching the database loses its lease; another worker takes
/// the job over. When the first one wakes up, its compare-and-swap completion is refused and its
/// effects roll back: one effect, not two.
#[tokio::test]
async fn a_lost_lease_is_taken_over_and_the_late_worker_applies_nothing() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let session = Uuid::now_v7();
    h.ingest(vec![network(session)], json!({})).await;
    h.drain().await;

    let lock = hold_session(&pg, session).await;
    h.ingest(vec![network(session)], json!({})).await;
    let a = worker(&h, "a", WorkerConfig::default());
    let first = tokio::spawn({
        let a = a.clone();
        async move { a.run_batch().await }
    });
    wait_for_lock_waiters(&pg, &h.db_name, 1, "worker a mid-transaction").await;
    // No heartbeat for longer than the lease: the lease expires and is recovered.
    sqlx::query("UPDATE jobs SET lease_expires_at = now() - interval '1 second'").execute(&pg).await.unwrap();
    assert_eq!(h.db.recover_stale_jobs().await.unwrap(), 1);
    let b = worker(&h, "b", WorkerConfig::default());
    let second = tokio::spawn({
        let b = b.clone();
        async move { b.run_batch().await }
    });
    wait_for_lock_waiters(&pg, &h.db_name, 2, "worker b on the same event").await;
    lock.rollback().await.unwrap();

    let (first, second) = (first.await.unwrap().unwrap(), second.await.unwrap().unwrap());
    assert_eq!((first.completed, first.lost), (0, 1), "a: {first:?}");
    assert_eq!((second.completed, second.lost), (1, 0), "b: {second:?}");
    assert_eq!(session_count(&pg, session).await, 2);
    assert_eq!(processed(&pg).await, 2);
    assert_eq!(scalar(&pg, "SELECT count(*) FROM jobs").await, 0);
}

// ---------------------------------------------------------------------------------------------
// Slow jobs, starvation, maintenance
// ---------------------------------------------------------------------------------------------

/// One slow event job holds one slot; the other slots keep taking jobs as they free up (no batch
/// barrier: a worker takes the next job when one finishes, not when the whole batch has).
#[tokio::test]
async fn one_slow_job_does_not_hold_back_the_rest_of_its_kind() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let slow = Uuid::now_v7();
    h.ingest(vec![network(slow)], json!({})).await;
    h.drain().await;

    let lock = hold_session(&pg, slow).await;
    let w = Loop::start(worker(&h, "lanes", WorkerConfig::default()));
    h.ingest(vec![network(slow)], json!({})).await;
    wait_for_lock_waiters(&pg, &h.db_name, 1, "the slow job to hold its slot").await;
    let started = Instant::now();
    for _ in 0..10 {
        h.ingest((0..3).map(|_| network(Uuid::now_v7())).collect(), json!({})).await;
    }
    let took = wait_for("30 fast events next to the slow one", Duration::from_secs(5), || async { processed(&pg).await == 31 }).await;
    eprintln!("30 events processed next to one held job in {took:?} (since first ingest: {:?})", started.elapsed());
    lock.rollback().await.unwrap();
    wait_for("the slow job", Duration::from_secs(5), || async { processed(&pg).await == 32 }).await;
    w.stop().await;
    assert_eq!(session_count(&pg, slow).await, 2);
}

/// A flood of error events stuck in their processing (here: the issue row they all update is
/// locked) must not delay ordinary event processing: symbolication has slots of its own.
#[tokio::test]
async fn stuck_error_processing_does_not_starve_event_processing() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    h.ingest(vec![error(Uuid::now_v7())], json!({})).await;
    h.drain().await;
    assert_eq!(scalar(&pg, "SELECT count(*) FROM issues").await, 1);

    let mut lock = pg.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM issues FOR UPDATE").fetch_one(&mut *lock).await.unwrap();
    let w = Loop::start(worker(&h, "lanes", WorkerConfig::default()));
    h.ingest((0..12).map(|_| error(Uuid::now_v7())).collect(), json!({})).await;
    wait_for_lock_waiters(&pg, &h.db_name, 1, "error processing to be stuck").await;

    let before = processed(&pg).await;
    let started = Instant::now();
    for _ in 0..10 {
        h.ingest((0..2).map(|_| domain(Uuid::now_v7())).collect(), json!({})).await;
    }
    let took = wait_for("20 events next to 12 stuck errors", Duration::from_secs(5), || async { processed(&pg).await == before + 20 }).await;
    eprintln!("20 events next to 12 stuck error jobs: {took:?} after the last ingest, {:?} after the first", started.elapsed());
    lock.rollback().await.unwrap();
    wait_for("the errors", Duration::from_secs(20), || async { scalar(&pg, "SELECT count(*) FROM jobs WHERE kind = 'process_event'").await == 0 }).await;
    w.stop().await;
    assert_eq!(scalar(&pg, "SELECT occurrence_count::bigint FROM issues").await, 13);
    assert_eq!(scalar(&pg, "SELECT count(*) FROM issue_occurrences").await, 13);
}

/// Maintenance that takes long (here: blocked on a table lock) runs beside the job loop, not in
/// front of it.
#[tokio::test]
async fn slow_maintenance_does_not_stop_event_processing() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let mut lock = pg.begin().await.unwrap();
    sqlx::raw_sql("LOCK TABLE user_sessions IN ACCESS EXCLUSIVE MODE").execute(&mut *lock).await.unwrap();
    let w = Loop::start(worker(&h, "maintaining", WorkerConfig { maintenance: true, ..Default::default() }));
    wait_for_lock_waiters(&pg, &h.db_name, 1, "maintenance to be stuck").await;
    assert!(lock_waiters(&pg, &h.db_name).await.iter().any(|(_, q)| q.contains("user_sessions")));

    for _ in 0..5 {
        h.ingest((0..2).map(|_| domain(Uuid::now_v7())).collect(), json!({})).await;
    }
    let took = wait_for("10 events while maintenance is stuck", Duration::from_secs(5), || async { processed(&pg).await == 10 }).await;
    eprintln!("10 events while maintenance is stuck: {took:?}");
    lock.rollback().await.unwrap();
    w.stop().await;
}

// ---------------------------------------------------------------------------------------------
// Database connection loss
// ---------------------------------------------------------------------------------------------

async fn put_ingest_settings(h: &Harness, body: Value) {
    let res = h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
}

fn statuses(res: &Value) -> Vec<String> {
    res["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| format!("{}{}", r["status"].as_str().unwrap(), r["reason"].as_str().map(|r| format!(":{r}")).unwrap_or_default()))
        .collect()
}

async fn drops(h: &Harness, pg: &PgPool) -> i64 {
    h.server.quota.flush(&h.db).await.unwrap();
    scalar(pg, "SELECT COALESCE(sum(count), 0)::bigint FROM ingest_drops").await
}

/// The ingest transaction loses its connection before it commits: the client is told to retry
/// (503), nothing was stored, and the retry is accepted — also when the batch fills the
/// project's quota exactly: the failed attempt must not have used it up.
#[tokio::test]
async fn connection_lost_during_ingest_is_retryable_and_the_retry_is_not_eaten_by_the_quota() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    put_ingest_settings(&h, json!({ "max_events_per_minute": 3 })).await;
    fresh_minute().await;

    let batch: Vec<Value> = (0..3).map(|_| domain(Uuid::now_v7())).collect();
    let mut lock = pg.begin().await.unwrap();
    sqlx::raw_sql("LOCK TABLE event_dedup IN SHARE MODE").execute(&mut *lock).await.unwrap();
    let attempt = tokio::spawn({
        let (http, url, key, batch) = (h.http.clone(), h.url("/v1/events"), h.a.ingest_key.clone(), batch.clone());
        async move {
            let body = json!({ "schema_version": 1, "batch_id": Uuid::now_v7(), "sdk": {"name": "e2e", "version": "0"}, "events": batch });
            let res = http.post(url).bearer_auth(key).json(&body).send().await.unwrap();
            (res.status().as_u16(), res.json::<Value>().await.unwrap_or(Value::Null))
        }
    });
    wait_for_lock_waiters(&pg, &h.db_name, 1, "the ingest transaction to be in flight").await;
    for (pid, _) in lock_waiters(&pg, &h.db_name).await {
        sqlx::query("SELECT pg_terminate_backend($1)").bind(pid).execute(&pg).await.unwrap();
    }
    lock.rollback().await.unwrap();
    let (status, body) = attempt.await.unwrap();
    assert_eq!(status, 503, "{body}");
    assert_eq!(scalar(&pg, "SELECT count(*) FROM events").await, 0);

    let retry = h.ingest(batch, json!({})).await;
    assert_eq!(statuses(&retry), ["accepted", "accepted", "accepted"]);
    assert_eq!(scalar(&pg, "SELECT count(*) FROM events").await, 3);
    assert_eq!(drops(&h, &pg).await, 0);
}

/// The database refuses every connection for a while, with a job in flight and ingest arriving:
/// ingest answers 503 (retryable) meanwhile, the job's attempt is rolled back, and after the
/// outage the worker applies everything exactly once within a bounded time.
#[tokio::test]
async fn a_database_outage_during_processing_and_ingest_loses_and_doubles_nothing() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let cluster = PgPool::connect(&admin_url()).await.unwrap();
    let session = Uuid::now_v7();
    h.ingest(vec![domain(session)], json!({})).await;
    h.drain().await;

    let lock = hold_session(&pg, session).await;
    let fast = [("ARGUS_FW_LEASE_SECS", "2"), ("ARGUS_FW_RECOVER_MS", "200"), ("ARGUS_FW_POLL_MS", "50"), ("ARGUS_FW_RETRY_BASE_SECS", "0.2")];
    let mut w = WorkerProcess::start(&h, "outage", &fast).await;
    h.ingest(vec![domain(session)], json!({})).await;
    wait_for_lock_waiters(&pg, &h.db_name, 1, "the job to be in flight").await;

    // Outage: no new connections to the test database, every existing one of the runtime role cut.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("ALTER DATABASE {} ALLOW_CONNECTIONS false", h.db_name))).execute(&cluster).await.unwrap();
    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND usename = 'argus_app'")
        .bind(&h.db_name)
        .execute(&cluster)
        .await
        .unwrap();
    lock.rollback().await.unwrap();
    let during = domain(session);
    let (status, body) = h.ingest_as(&h.a.ingest_key, vec![during.clone()], json!({})).await;
    assert_eq!(status, 503, "ingest during the outage: {body}");

    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("ALTER DATABASE {} ALLOW_CONNECTIONS true", h.db_name))).execute(&cluster).await.unwrap();
    let restored = Instant::now();
    // The SDK retries the batch the outage refused.
    let retry = h.ingest(vec![during], json!({})).await;
    assert_eq!(statuses(&retry), ["accepted"]);
    let took = wait_for("everything applied after the outage", Duration::from_secs(15), || async {
        processed(&pg).await == 3 && scalar(&pg, "SELECT count(*) FROM jobs").await == 0
    })
    .await;
    eprintln!("recovery after the outage: {:?} ({took:?} of waiting)", restored.elapsed());
    assert_eq!(session_count(&pg, session).await, 3);
    assert_eq!(scalar(&pg, "SELECT count(*) FROM events").await, 3);
    w.sigterm().await;
    w.exits_cleanly(Duration::from_secs(10)).await;
}

// ---------------------------------------------------------------------------------------------
// Lost ACK at the quota boundary
// ---------------------------------------------------------------------------------------------

/// A queue slower than the debounce collects copies of one evaluation (its queue flag looks
/// lost and it is queued again). One run answers all of them, and nothing that asks for
/// something else.
#[tokio::test]
async fn copies_of_an_evaluation_are_answered_by_one_run() {
    let h = Harness::start().await;
    h.drain().await;
    let other = Harness::make_tenant(&h.db, "Other", "other").await;
    let (a, b) = ((h.a.tenant_id, h.a.project_id), (other.tenant_id, other.project_id));
    let release = |r: &str| json!({ "environment": "production", "platform": "web", "release": r });
    let add = async |(tenant, project): (Uuid, Uuid), kind: &str, payload: Value, copies: usize, later: bool| {
        let run_at = later.then(|| chrono::Utc::now() + chrono::Duration::hours(1));
        let mut tx = h.db.tenant_tx(tenant).await.unwrap();
        for _ in 0..copies {
            jobs::enqueue(&mut tx, tenant, Some(project), kind, payload.clone(), run_at).await.unwrap();
        }
        tx.commit().await.unwrap();
    };
    add(a, jobs::KIND_EVALUATE_RELEASE, release("1"), 5, false).await;
    add(a, jobs::KIND_EVALUATE_RELEASE, release("1"), 1, true).await;
    add(a, jobs::KIND_EVALUATE_RELEASE, release("2"), 1, false).await;
    add(b, jobs::KIND_EVALUATE_RELEASE, release("1"), 1, false).await;
    let queued = "SELECT count(*) FROM jobs WHERE state = 'queued' AND kind = 'evaluate_release'";
    let job = h.db.claim_jobs("one", 1, 60.0).await.unwrap().remove(0);
    let mut tx = h.db.tenant_tx(job.tenant_id).await.unwrap();
    assert_eq!(jobs::absorb_copies(&mut tx, &job).await.unwrap(), 4);
    tx.commit().await.unwrap();
    assert_eq!(h.count(queued).await, 3, "not due yet, another release, another tenant");

    // The worker: copies it claimed together all run, the rest are gone.
    for kind in ["assess_priorities", "evaluate_release_monitoring"] {
        add(a, kind, json!({}), 100, false).await;
    }
    add(a, jobs::KIND_EVALUATE_RELEASE, release("3"), 100, false).await;
    let o = h.drain().await;
    assert_eq!(o.failed + o.lost, 0, "{o:?}");
    assert!(o.completed >= 5 && o.completed <= 30, "{o:?}");
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE state = 'queued' AND run_at <= now()").await, 0);
}

/// A retry after a lost ACK carries events that are already stored. They are duplicates: they
/// use no quota, are not answered as dropped and are not counted as dropped — so a new event in
/// the same retry still fits the budget the first attempt left.
#[tokio::test]
async fn lost_ack_duplicates_at_the_quota_boundary_use_no_quota_and_are_not_counted_as_dropped() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    put_ingest_settings(&h, json!({ "max_events_per_minute": 3 })).await;
    fresh_minute().await;

    let (a, b) = (domain(Uuid::now_v7()), domain(Uuid::now_v7()));
    let first = h.ingest(vec![a.clone(), b.clone()], json!({})).await;
    assert_eq!(statuses(&first), ["accepted", "accepted"]);
    // The ACK was lost: the SDK sends the same two again, with one new event.
    let retry = h.ingest(vec![a.clone(), b.clone(), domain(Uuid::now_v7())], json!({})).await;
    assert_eq!(statuses(&retry), ["duplicate", "duplicate", "accepted"]);
    // The budget (3) is used by the three stored events; the next new one is a real drop.
    let over = h.ingest(vec![a, domain(Uuid::now_v7())], json!({})).await;
    assert_eq!(statuses(&over), ["duplicate", "rejected:quota_exceeded"]);

    assert_eq!(scalar(&pg, "SELECT count(*) FROM events").await, 3);
    assert_eq!(drops(&h, &pg).await, 1, "only the event that was not stored is counted as dropped");
}

// ---------------------------------------------------------------------------------------------
// Poison jobs, dead letters, time limits
// ---------------------------------------------------------------------------------------------

async fn api(h: &Harness, method: reqwest::Method, key: &str, path: &str) -> (u16, Value) {
    let res = h.http.request(method, h.url(&format!("/api/v1/projects/app{path}"))).bearer_auth(key).send().await.unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

/// Runs `drain` until the queue is empty, forcing every retry due (no waiting for the backoff).
async fn drain_forcing_retries(h: &Harness, pg: &PgPool) -> argus_worker::BatchOutcome {
    let mut total = argus_worker::BatchOutcome::default();
    for _ in 0..20 {
        sqlx::query("UPDATE jobs SET run_at = now() WHERE state = 'queued'").execute(pg).await.unwrap();
        let o = h.drain().await;
        if o == argus_worker::BatchOutcome::default() {
            break;
        }
        total.completed += o.completed;
        total.failed += o.failed;
    }
    total
}

/// A job that fails on every attempt is dead-lettered with the reason of its last attempt; the
/// project admin sees it through the API and re-runs it. While the cause persists the re-run dies
/// again (with the count of re-runs); once it is fixed the re-run applies the event exactly once.
/// A repeated re-run request is refused (409), a re-run of a finished job is 404, other keys 403.
#[tokio::test]
async fn a_poison_job_is_dead_lettered_with_its_reason_and_reruns_safely_through_the_api() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let session = Uuid::now_v7();
    h.ingest(vec![network(session)], json!({})).await;
    h.drain().await;
    // The poison: every attempt to count a second event of this session violates a constraint.
    sqlx::raw_sql("ALTER TABLE sessions ADD CONSTRAINT reliability_poison CHECK (event_count < 2) NOT VALID").execute(&pg).await.unwrap();
    h.ingest(vec![network(session)], json!({})).await;
    sqlx::query("UPDATE jobs SET max_attempts = 2").execute(&pg).await.unwrap();
    let o = drain_forcing_retries(&h, &pg).await;
    assert_eq!((o.completed, o.failed), (0, 2));

    let (status, body) = api(&h, reqwest::Method::GET, &h.a.admin_key, "/jobs/dead").await;
    assert_eq!(status, 200, "{body}");
    let dead = body["data"]["jobs"].as_array().unwrap();
    assert_eq!(dead.len(), 1, "{body}");
    let job = &dead[0];
    assert_eq!(
        (job["kind"].as_str(), job["lane"].as_str(), job["attempts"].as_i64(), job["reruns"].as_i64()),
        (Some("process_event"), Some("event"), Some(2), Some(0))
    );
    assert!(job["last_error"].as_str().unwrap().contains("reliability_poison"), "{job}");
    assert!(job["dead_at"].is_string());
    let id = job["id"].as_i64().unwrap();
    assert_eq!(api(&h, reqwest::Method::GET, &h.a.read_key, "/jobs/dead").await.0, 403);
    assert_eq!(api(&h, reqwest::Method::POST, &h.a.read_key, &format!("/jobs/{id}/rerun")).await.0, 403);

    // Re-run while the cause persists: it dies again, counted.
    assert_eq!(api(&h, reqwest::Method::POST, &h.a.admin_key, &format!("/jobs/{id}/rerun")).await.0, 200);
    drain_forcing_retries(&h, &pg).await;
    let (_, body) = api(&h, reqwest::Method::GET, &h.a.admin_key, "/jobs/dead").await;
    assert_eq!(body["data"]["jobs"][0]["reruns"], 1);
    assert_eq!(session_count(&pg, session).await, 1);

    // Fixed: the re-run applies it once; asking twice queues it once.
    sqlx::raw_sql("ALTER TABLE sessions DROP CONSTRAINT reliability_poison").execute(&pg).await.unwrap();
    assert_eq!(api(&h, reqwest::Method::POST, &h.a.admin_key, &format!("/jobs/{id}/rerun")).await.0, 200);
    let (status, body) = api(&h, reqwest::Method::POST, &h.a.admin_key, &format!("/jobs/{id}/rerun")).await;
    assert_eq!((status, body["error"]["code"].as_str()), (409, Some("not_dead")));
    assert_eq!(h.drain().await.completed, 1);
    assert_eq!(api(&h, reqwest::Method::POST, &h.a.admin_key, &format!("/jobs/{id}/rerun")).await.0, 404);
    assert_eq!(session_count(&pg, session).await, 2);
    assert_eq!(processed(&pg).await, 2);
    assert_eq!(scalar(&pg, "SELECT count(*) FROM audit_log WHERE action = 'job.rerun'").await, 2);
}

/// A job that hangs (here: blocked on a lock it will not get) is abandoned at its lane's time
/// limit: the slot is free again, the attempt is recorded as timed out and retried, and the
/// abandoned attempt's open transaction applies nothing.
#[tokio::test]
async fn a_hanging_job_is_abandoned_at_its_time_limit_and_applied_once_later() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let session = Uuid::now_v7();
    h.ingest(vec![network(session)], json!({})).await;
    h.drain().await;

    let lock = hold_session(&pg, session).await;
    h.ingest(vec![network(session)], json!({})).await;
    let timeouts = argus_worker::JobTimeouts { event: Duration::from_millis(300), ..Default::default() };
    let w = worker(&h, "limited", WorkerConfig { job_timeouts: timeouts, ..Default::default() });
    let started = Instant::now();
    let o = w.run_batch().await.unwrap();
    assert_eq!((o.completed, o.failed), (0, 1));
    assert!(started.elapsed() < Duration::from_secs(3), "abandoned after {:?}", started.elapsed());
    let row = sqlx::query("SELECT state, last_error FROM jobs").fetch_one(&pg).await.unwrap();
    assert_eq!(row.get::<String, _>("state"), "queued");
    assert!(row.get::<String, _>("last_error").contains("timed out after 0.3 s"), "{:?}", row.get::<String, _>("last_error"));

    lock.rollback().await.unwrap();
    drain_forcing_retries(&h, &pg).await;
    assert_eq!(session_count(&pg, session).await, 2);
    assert_eq!(processed(&pg).await, 2);
}

/// A model provider that answers only once the test opens the gate: triage runs that take as
/// long as the test wants.
struct GatedProvider {
    inner: Arc<argus_server::triage::fake::FakeProvider>,
    gate: Arc<tokio::sync::Semaphore>,
    entered: std::sync::atomic::AtomicUsize,
}

impl argus_server::triage::provider::Provider for GatedProvider {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn complete<'a>(
        &'a self,
        request: &'a argus_server::triage::provider::ModelRequest,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<argus_server::triage::provider::ModelResponse, argus_server::triage::provider::ProviderError>> + Send + 'a>>
    {
        Box::pin(async move {
            self.entered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _open = self.gate.acquire().await.unwrap();
            self.inner.complete(request).await
        })
    }
}

/// A flood of triage runs that each take long (the provider does not answer) occupies the triage
/// lane only: events and errors keep being processed meanwhile.
#[tokio::test]
async fn slow_triage_runs_do_not_starve_event_or_error_processing() {
    use argus_server::triage::{Availability, PriceTable, TriageRuntime};
    let config = argus_server::ServerConfig { triage: Availability { provider_configured: true, prices: PriceTable::default() }, ..Default::default() };
    let h = Harness::start_with(config).await;
    let pg = superuser(&h).await;
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/triage"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "enabled": true, "monthly_budget_usd_cents": 500 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let provider = Arc::new(GatedProvider {
        inner: argus_server::triage::fake::FakeProvider::scripted(|_, _| Ok(argus_server::triage::fake::answer("no conclusion"))),
        gate: Arc::new(tokio::sync::Semaphore::new(0)),
        entered: Default::default(),
    });
    let triage = Some(TriageRuntime::new(provider.clone(), PriceTable::default()));
    let w = Loop::start(worker(&h, "triaging", WorkerConfig { triage, ..Default::default() }));

    // Six new issues: six triage runs, each stuck in its model call.
    let issues: Vec<Value> = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"]
        .iter()
        .map(|word| {
            let mut e = error(Uuid::now_v7());
            e["exception"]["values"][0]["type"] = json!(format!("{word}Error"));
            e
        })
        .collect();
    h.ingest(issues, json!({})).await;
    wait_for("a triage run in its model call", Duration::from_secs(10), || async { provider.entered.load(std::sync::atomic::Ordering::SeqCst) >= 1 }).await;
    wait_for("six issues", Duration::from_secs(10), || async { scalar(&pg, "SELECT count(*) FROM issues").await == 6 }).await;

    let before = processed(&pg).await;
    let started = Instant::now();
    h.ingest((0..10).map(|_| network(Uuid::now_v7())).chain((0..3).map(|_| error(Uuid::now_v7()))).collect(), json!({})).await;
    let took = wait_for("13 events next to 6 stuck triage runs", Duration::from_secs(5), || async { processed(&pg).await == before + 13 }).await;
    eprintln!("13 events (3 errors) next to 6 stuck triage runs: {took:?} ({:?} since ingest)", started.elapsed());
    assert_eq!(provider.entered.load(std::sync::atomic::Ordering::SeqCst), 1, "one triage slot: one run at a time");

    provider.gate.add_permits(1000);
    wait_for("the triage runs", Duration::from_secs(30), || async { scalar(&pg, "SELECT count(*) FROM jobs WHERE kind = 'triage_issue'").await == 0 }).await;
    w.stop().await;
    // Six issues of one error each, a seventh with the three later errors; one triage run each.
    assert_eq!(scalar(&pg, "SELECT count(*) FROM issues").await, 7);
    assert_eq!(scalar(&pg, "SELECT sum(occurrence_count)::bigint FROM issues").await, 9);
    assert_eq!(scalar(&pg, "SELECT max(occurrence_count)::bigint FROM issues").await, 3);
    assert_eq!(provider.entered.load(std::sync::atomic::Ordering::SeqCst), 7);
}

/// The lane of a job is computed twice: by the claim (SQL `argus_job_lane`) and by the worker
/// and the API (`Lane::of`). They must agree for every kind.
#[tokio::test]
async fn the_sql_and_rust_lane_mappings_agree() {
    use argus_storage_postgres::jobs::Lane;
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let kinds = [
        "process_event",
        "deliver_alert",
        "triage_issue",
        "evaluate_release",
        "evaluate_monitors",
        "evaluate_dependencies",
        "link_causal",
        "sweep_flows",
        "delete_subject",
        "reprocess_artifacts",
        "unknown",
    ];
    let payloads = [json!({}), json!({ "kind": "error" }), json!({ "kind": "crash" }), json!({ "kind": "span" }), json!({ "kind": 7 })];
    for kind in kinds {
        for payload in &payloads {
            let sql: String = sqlx::query("SELECT argus_job_lane($1, $2)").bind(kind).bind(payload).fetch_one(&pg).await.unwrap().get(0);
            assert_eq!(sql, Lane::of(kind, payload).as_str(), "{kind} {payload}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Measurement (not an assertion): how long an idle worker takes to pick up a new job
// ---------------------------------------------------------------------------------------------

/// `cargo test -p argus-e2e --test reliability -- --ignored --nocapture pickup_latency`:
/// ingest one event at a time into an idle worker loop and measure ingest ACK → job done.
#[tokio::test]
#[ignore = "measurement; run by hand, numbers go to docs/STATUS.md"]
async fn pickup_latency() {
    let h = Harness::start().await;
    let pg = superuser(&h).await;
    let w = Loop::start(worker(&h, "idle", WorkerConfig::default()));
    let mut samples = Vec::new();
    for i in 0..40i64 {
        // Idle: whatever the loop does between polls, the event arrives at a random moment of it.
        tokio::time::sleep(Duration::from_millis(37 * (i as u64 % 7))).await;
        h.ingest(vec![domain(Uuid::now_v7())], json!({})).await;
        let started = Instant::now();
        wait_for("the job", Duration::from_secs(10), || async { processed(&pg).await == i + 1 }).await;
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    w.stop().await;
    samples.sort_by(f64::total_cmp);
    let at = |q: f64| samples[((samples.len() as f64 - 1.0) * q).round() as usize];
    eprintln!("pickup latency over {} events: p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms", samples.len(), at(0.5), at(0.95), at(1.0));
}

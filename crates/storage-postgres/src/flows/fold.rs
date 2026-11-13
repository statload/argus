//! Hour-bucket deltas between the worker's event transactions and the bucket rows
//! (docs/adr/0013 §3).
//!
//! Every run of a busy flow changes the same `flow_buckets` row (and every request of a route
//! the same `perf_buckets` row). Written from each event's transaction, that row's lock is held
//! until the commit and the worker's jobs queue behind each other (measured: an operation event
//! cost about twice what it did before the rollups, docs/STATUS.md). So a bucket is written from
//! an event's transaction at most once per interval per worker process; what the events in
//! between changed stays in memory and rides along with the next write, or with the periodic
//! flush when the bucket goes quiet. The pattern of `argus_server::traffic`.
//!
//! What is deferred is a counter of an aggregate, never a run: a run's state and its per-actor
//! counters commit with the event as before. The first change of a bucket in a process is
//! written at once, so the row exists (and the flow shows up) from the first commit on.
//! Deltas are signed sums, so a take-back folded here and the addition it takes back, written
//! by another process, give the same row in either order.
//!
//! A hard kill (no shutdown flush) loses the bucket deltas this process folded since its last
//! write of each bucket — at most one interval of them. Never a run, never an actor counter.
//! `flows::heal` recomputes the run counters of quiet hours from the runs; the distinct
//! session / subject counts of that interval stay lost (they depend on the order in which
//! actors crossed zero, which the runs do not record).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

use super::{RollupDelta, RollupKey, write_rollups};
use crate::{Db, Result};

/// Buckets remembered per process. Beyond it a new bucket is written by every event, as if the
/// interval were zero: correct, only without the saving.
const MAX_KEYS: usize = 50_000;
/// A bucket without changes for this long is forgotten (its next change is written at once).
const FORGET_AFTER: Duration = Duration::from_secs(600);

struct Entry {
    /// When a write of this bucket was last started.
    written_at: Instant,
    /// Changed since then, not yet in the database.
    pending: Option<RollupDelta>,
}

pub struct RollupFold {
    interval: Duration,
    keys: Mutex<HashMap<RollupKey, Entry>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn add(slot: &mut Option<RollupDelta>, d: &RollupDelta) {
    match slot {
        Some(p) => {
            p.absorb(d);
        }
        None => *slot = Some(d.clone()),
    }
}

/// One event's share of the bookkeeping, between "statement sent" and "transaction committed".
/// Dropped without [`Claim::settle`] (the transaction failed, the lease was lost), it puts back
/// what it took, so a failed write costs nothing: the job is retried and computes its own
/// deltas again.
pub struct Claim<'a> {
    owner: &'a RollupFold,
    /// To write in this transaction: the event's own changes plus what was pending.
    write: Vec<RollupDelta>,
    /// The event's changes of buckets written recently: pending once the event is durable.
    defer: Vec<RollupDelta>,
    /// What `write` took over, to undo: previously pending changes and the previous write time
    /// (`None`: the bucket was new).
    took: Vec<(RollupKey, Option<RollupDelta>, Option<Instant>)>,
    settled: bool,
}

impl Claim<'_> {
    pub fn to_write(&self) -> &[RollupDelta] {
        &self.write
    }

    /// The transaction committed.
    pub fn settle(mut self) {
        self.settled = true;
        let mut keys = lock(&self.owner.keys);
        for d in &self.defer {
            // Missing only if it was forgotten meanwhile; then the change waits for the flush
            // under a fresh entry.
            let entry = keys.entry(d.key()).or_insert_with(|| Entry { written_at: Instant::now(), pending: None });
            add(&mut entry.pending, d);
        }
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        // Not durable: the event's own changes go with it (the retry computes them again);
        // what was pending before goes back, and the bucket is due again.
        let mut keys = lock(&self.owner.keys);
        let interval = self.owner.interval;
        for (key, pending, written_at) in self.took.drain(..) {
            match written_at {
                Some(at) => {
                    let entry = keys.entry(key).or_insert_with(|| Entry { written_at: at, pending: None });
                    entry.written_at = at;
                    if let Some(p) = &pending {
                        add(&mut entry.pending, p);
                    }
                }
                // A new bucket whose first write failed: forget it, or — if later events left
                // changes there meanwhile — make it due.
                None => match keys.get_mut(&key) {
                    Some(entry) if entry.pending.is_some() => entry.written_at = entry.written_at.checked_sub(interval).unwrap_or(entry.written_at),
                    Some(_) => {
                        keys.remove(&key);
                    }
                    None => {}
                },
            }
        }
    }
}

impl RollupFold {
    /// `interval` zero writes every event's changes in its own transaction (no deferral).
    pub fn new(interval: Duration) -> Self {
        RollupFold { interval, keys: Mutex::new(HashMap::new()) }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Splits one event's bucket changes into what its transaction writes now and what waits.
    pub fn claim(&self, deltas: Vec<RollupDelta>, now: Instant) -> Claim<'_> {
        let mut claim = Claim { owner: self, write: Vec::new(), defer: Vec::new(), took: Vec::new(), settled: false };
        let deltas = RollupDelta::fold(deltas);
        if self.interval.is_zero() {
            claim.write = deltas;
            return claim;
        }
        let mut keys = lock(&self.keys);
        for mut d in deltas {
            let key = d.key();
            match keys.get_mut(&key) {
                Some(entry) if now.saturating_duration_since(entry.written_at) < self.interval => claim.defer.push(d),
                Some(entry) => {
                    let pending = entry.pending.take();
                    if let Some(p) = &pending {
                        d.absorb(p);
                    }
                    claim.took.push((key, pending, Some(std::mem::replace(&mut entry.written_at, now))));
                    claim.write.push(d);
                }
                None => {
                    if keys.len() < MAX_KEYS {
                        keys.insert(key.clone(), Entry { written_at: now, pending: None });
                        claim.took.push((key, None, None));
                    }
                    claim.write.push(d);
                }
            }
        }
        claim
    }

    /// Writes everything pending, one transaction per tenant, and forgets idle buckets. Changes
    /// whose write failed go back to memory for the next flush. Returns the rows written.
    pub async fn flush(&self, db: &Db) -> Result<usize> {
        let now = Instant::now();
        let mut by_tenant: HashMap<Uuid, Vec<RollupDelta>> = HashMap::new();
        {
            let mut keys = lock(&self.keys);
            keys.retain(|key, entry| match entry.pending.take() {
                Some(d) => {
                    entry.written_at = now;
                    by_tenant.entry(key.tenant_id()).or_default().push(d);
                    true
                }
                None => now.saturating_duration_since(entry.written_at) < FORGET_AFTER,
            });
        }
        let mut written = 0;
        let mut first_error = None;
        for (tenant_id, deltas) in by_tenant {
            let result = async {
                let mut tx = db.tenant_tx(tenant_id).await?;
                write_rollups(&mut tx, &deltas).await?;
                tx.commit().await.map_err(crate::StorageError::from)
            }
            .await;
            match result {
                Ok(()) => written += deltas.len(),
                Err(e) => {
                    let mut keys = lock(&self.keys);
                    for d in &deltas {
                        let entry = keys.entry(d.key()).or_insert_with(|| Entry { written_at: now, pending: None });
                        add(&mut entry.pending, d);
                    }
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(written),
        }
    }

    /// Changes waiting in memory, as runs started (+) or taken back (−); for tests.
    pub fn pending_runs_started(&self) -> i64 {
        lock(&self.keys).values().filter_map(|e| e.pending.as_ref()).map(RollupDelta::runs_started).sum()
    }

    /// Buckets with changes waiting in memory.
    pub fn pending_keys(&self) -> usize {
        lock(&self.keys).values().filter(|e| e.pending.is_some()).count()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BucketDelta, PerfDelta};
    use super::*;
    use argus_domain::flow::Delta;
    use argus_domain::signal::Signal;
    use chrono::{DateTime, Utc};

    const SECOND: Duration = Duration::from_secs(1);

    fn hour(h: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 / 3600 * 3600 + h * 3600, 0).unwrap()
    }

    fn run(tenant: Uuid, flow: &str, at: i64, started: i32, completed: i32, ms: Option<f64>) -> RollupDelta {
        let mut d = BucketDelta::new(tenant, tenant, "production", "ios", "app@1", flow, hour(at)).with_duration(ms.map(|m| (m, i64::from(completed))));
        d.runs = Delta { started, completed, ..Default::default() };
        RollupDelta::Flow(d)
    }

    fn written(c: &Claim<'_>) -> i64 {
        c.to_write().iter().map(RollupDelta::runs_started).sum()
    }

    #[test]
    fn a_bucket_is_written_on_first_change_then_once_per_interval_with_everything_between() {
        let fold = RollupFold::new(SECOND);
        let t = Uuid::now_v7();
        let start = Instant::now();
        let first = fold.claim(vec![run(t, "checkout", 0, 1, 0, None)], start);
        assert_eq!(written(&first), 1, "the row exists after the first commit");
        first.settle();
        // Within the interval nothing is written, other buckets still are.
        let second = fold.claim(vec![run(t, "checkout", 0, 1, 1, Some(400.0)), run(t, "refund", 0, 1, 0, None)], start);
        assert_eq!(second.to_write().len(), 1);
        second.settle();
        let third = fold.claim(vec![run(t, "checkout", 0, 1, 0, None)], start + Duration::from_millis(900));
        assert!(third.to_write().is_empty());
        third.settle();
        assert_eq!(fold.pending_runs_started(), 2);
        // Due: this event carries its own change and all that waited.
        let due = fold.claim(vec![run(t, "checkout", 0, 0, 1, Some(600.0))], start + SECOND);
        let RollupDelta::Flow(d) = &due.to_write()[0] else { panic!() };
        assert_eq!((d.runs.started, d.runs.completed, d.duration_hist.values().sum::<i64>(), d.duration_sum_ms), (2, 2, 2, 1000.0));
        due.settle();
        assert_eq!(fold.pending_keys(), 0);
    }

    #[test]
    fn a_take_back_folds_exactly_on_either_side_of_a_write() {
        let fold = RollupFold::new(SECOND);
        let t = Uuid::now_v7();
        let start = Instant::now();
        // Counted, written; counted again (pending); then both runs taken back (pending): the
        // pending sum is the second run's addition minus both take-backs.
        fold.claim(vec![run(t, "payment", 0, 1, 1, Some(300.0))], start).settle();
        fold.claim(vec![run(t, "payment", 0, 1, 1, Some(300.0))], start).settle();
        fold.claim(vec![run(t, "payment", 0, -1, -1, Some(300.0)), run(t, "checkout", 0, 1, 0, None)], start).settle();
        fold.claim(vec![run(t, "payment", 0, -1, -1, Some(300.0))], start).settle();
        let pending = lock(&fold.keys).values().filter_map(|e| e.pending.clone()).collect::<Vec<_>>();
        let payment = pending.iter().find_map(|d| match d {
            RollupDelta::Flow(b) if b.flow == "payment" => Some(b.clone()),
            _ => None,
        });
        let payment = payment.unwrap();
        // 1 written + (1 − 1 − 1) pending = 0 in the row after the flush.
        assert_eq!((payment.runs.started, payment.runs.completed, payment.duration_hist.values().sum::<i64>(), payment.duration_sum_ms), (-1, -1, -1, -300.0));
        // A change and its take-back in one fold write nothing.
        let mut zero = run(t, "x", 0, 1, 1, Some(5.0));
        zero.absorb(&run(t, "x", 0, -1, -1, Some(5.0)));
        assert!(matches!(&zero, RollupDelta::Flow(b) if b.is_zero()));
    }

    #[test]
    fn a_failed_transaction_loses_nothing_that_was_durable_and_counts_nothing_that_was_not() {
        let fold = RollupFold::new(SECOND);
        let t = Uuid::now_v7();
        let start = Instant::now();
        // The very first write fails: the bucket is unknown again, so the next event creates it.
        drop(fold.claim(vec![run(t, "checkout", 0, 1, 0, None)], start));
        let retry = fold.claim(vec![run(t, "checkout", 0, 1, 0, None)], start);
        assert_eq!(written(&retry), 1);
        retry.settle();
        // Durable events left 3 pending; the event that should have written them fails.
        fold.claim(vec![run(t, "checkout", 0, 3, 0, None)], start).settle();
        let failing = fold.claim(vec![run(t, "checkout", 0, 100, 0, None)], start + SECOND);
        assert_eq!(written(&failing), 103);
        drop(failing);
        assert_eq!(fold.pending_runs_started(), 3, "the failed event's own 100 are gone with it, the 3 are back");
        let next = fold.claim(vec![run(t, "checkout", 0, 1, 0, None)], start + SECOND);
        assert_eq!(written(&next), 4, "and the bucket is due at once");
        next.settle();
        // A deferred change of a failed transaction adds nothing.
        drop(fold.claim(vec![run(t, "checkout", 0, 9, 0, None)], start + SECOND));
        assert_eq!(fold.pending_runs_started(), 0);
    }

    #[test]
    fn interval_zero_writes_every_change_and_an_event_writes_one_row_per_bucket() {
        let fold = RollupFold::new(Duration::ZERO);
        let t = Uuid::now_v7();
        let perf = |ms: f64| {
            RollupDelta::Perf(PerfDelta {
                tenant_id: t,
                project_id: t,
                signal: Signal::WebLcp,
                environment: "production".into(),
                platform: "web".into(),
                release: "web@1".into(),
                bucket_at: hour(0),
                key: "/p".into(),
                samples: 1,
                sum: ms,
                hist: std::collections::BTreeMap::from([(argus_domain::flow::bucket_of(ms), 1)]),
            })
        };
        // A start and the result set aside for it, both in one bucket, and two samples of one key.
        let claim = fold.claim(vec![run(t, "checkout", 0, 1, 0, None), run(t, "checkout", 0, 0, 1, Some(10.0)), perf(100.0), perf(2000.0)], Instant::now());
        assert_eq!(claim.to_write().len(), 2);
        assert!(matches!(&claim.to_write()[1], RollupDelta::Perf(p) if p.samples == 2 && p.sum == 2100.0 && p.hist.len() == 2));
        claim.settle();
        assert_eq!(lock(&fold.keys).len(), 0);
    }
}

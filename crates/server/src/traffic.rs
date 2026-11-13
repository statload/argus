//! Release traffic between ingest and `release_scopes` (docs/adr/0007).
//!
//! Every batch of a release adds to the same scope row. Written from each ingest transaction,
//! that row's lock is held until the commit and concurrent batches of one release queue up
//! behind each other (measured: accept p95 about doubled at 32 clients, docs/STATUS.md). So a scope row is written
//! from an ingest transaction at most once per interval; what the batches in between counted
//! stays in memory and rides along with the next write, or with the periodic flush when the
//! release goes quiet.
//!
//! What is deferred is a counter and `last_seen_at`, never an event: events are durable before
//! the ACK as before. The first batch of a scope always writes, so the row exists (and the
//! release is ordered) from the first commit on. A hard kill loses the traffic counted since the
//! last write — at most one interval per scope, of a number that is only a denominator.

use argus_storage_postgres::ingest::{self as store, ScopeTraffic};
use argus_storage_postgres::{Db, StorageError};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Scopes remembered per process. Beyond it a new scope is simply written by every batch, as
/// if the interval were zero: correct, only without the saving.
const MAX_SCOPES: usize = 20_000;
/// A scope without traffic for this long is forgotten (its next batch writes immediately).
const FORGET_AFTER: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    tenant_id: Uuid,
    project_id: Uuid,
    environment: String,
    platform: String,
    release: String,
}

impl Key {
    fn of(tenant_id: Uuid, project_id: Uuid, t: &ScopeTraffic) -> Key {
        Key { tenant_id, project_id, environment: t.environment.clone(), platform: t.platform.clone(), release: t.release.clone() }
    }
}

struct Entry {
    /// When a write of this scope was last started.
    written_at: Instant,
    /// Counted since then, not yet in the database.
    pending: Option<ScopeTraffic>,
}

pub struct ReleaseTraffic {
    interval: Duration,
    scopes: Mutex<HashMap<Key, Entry>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn add(slot: &mut Option<ScopeTraffic>, t: &ScopeTraffic) {
    match slot {
        Some(p) => p.merge(t),
        None => *slot = Some(t.clone()),
    }
}

/// One batch's share of the bookkeeping, between "statement sent" and "transaction committed".
/// Dropped without [`Claim::settle`] (the transaction failed, the request was cancelled), it
/// puts back what it took, so a failed write costs nothing and is retried by the next batch.
pub struct Claim<'a> {
    owner: &'a ReleaseTraffic,
    tenant_id: Uuid,
    project_id: Uuid,
    /// To write in this transaction: the batch's own traffic plus what was pending.
    write: Vec<ScopeTraffic>,
    /// The batch's traffic for scopes written recently: pending once the batch is durable.
    defer: Vec<ScopeTraffic>,
    /// What `write` took over, to undo: previously pending traffic and the previous write time
    /// (`None`: the scope was new).
    took: Vec<(Key, Option<ScopeTraffic>, Option<Instant>)>,
    settled: bool,
}

impl Claim<'_> {
    pub fn to_write(&self) -> &[ScopeTraffic] {
        &self.write
    }

    /// The transaction committed.
    pub fn settle(mut self) {
        self.settled = true;
        let mut scopes = lock(&self.owner.scopes);
        for t in &self.defer {
            // The entry can only be missing if it was forgotten meanwhile; then this traffic
            // waits for the flush under a fresh entry.
            let entry = scopes.entry(Key::of(self.tenant_id, self.project_id, t)).or_insert_with(|| Entry { written_at: Instant::now(), pending: None });
            add(&mut entry.pending, t);
        }
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        // Not durable: this batch's own traffic is dropped with it (a retry counts it then);
        // what was pending before goes back, and the scope is due again.
        let mut scopes = lock(&self.owner.scopes);
        for (key, pending, written_at) in self.took.drain(..) {
            match written_at {
                Some(at) => {
                    let entry = scopes.entry(key).or_insert_with(|| Entry { written_at: at, pending: None });
                    entry.written_at = at;
                    if let Some(p) = &pending {
                        add(&mut entry.pending, p);
                    }
                }
                // New scope whose first write failed: the next batch must create the row. Forget
                // the scope, or — if later batches already left traffic there — make it due.
                None => {
                    let interval = self.owner.interval;
                    match scopes.get_mut(&key) {
                        Some(entry) if entry.pending.is_some() => entry.written_at = entry.written_at.checked_sub(interval).unwrap_or(entry.written_at),
                        Some(_) => {
                            scopes.remove(&key);
                        }
                        None => {}
                    }
                }
            }
        }
    }
}

impl ReleaseTraffic {
    /// `interval` zero writes every batch's traffic in its own transaction (no deferral).
    pub fn new(interval: Duration) -> Self {
        ReleaseTraffic { interval, scopes: Mutex::new(HashMap::new()) }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Splits a batch's traffic into what its transaction must write now and what can wait.
    pub fn claim(&self, tenant_id: Uuid, project_id: Uuid, batch: Vec<ScopeTraffic>, now: Instant) -> Claim<'_> {
        let mut claim = Claim { owner: self, tenant_id, project_id, write: Vec::new(), defer: Vec::new(), took: Vec::new(), settled: false };
        if self.interval.is_zero() {
            claim.write = batch;
            return claim;
        }
        let mut scopes = lock(&self.scopes);
        for mut t in batch {
            let key = Key::of(tenant_id, project_id, &t);
            match scopes.get_mut(&key) {
                Some(entry) if now.saturating_duration_since(entry.written_at) < self.interval => claim.defer.push(t),
                Some(entry) => {
                    let pending = entry.pending.take();
                    if let Some(p) = &pending {
                        t.merge(p);
                    }
                    claim.took.push((key, pending, Some(std::mem::replace(&mut entry.written_at, now))));
                    claim.write.push(t);
                }
                None => {
                    if scopes.len() < MAX_SCOPES {
                        scopes.insert(key.clone(), Entry { written_at: now, pending: None });
                        claim.took.push((key, None, None));
                    }
                    claim.write.push(t);
                }
            }
        }
        claim
    }

    /// Writes everything pending, one transaction per tenant, and forgets idle scopes. Traffic
    /// whose write failed goes back to memory for the next flush. Returns the rows written.
    pub async fn flush(&self, db: &Db) -> Result<usize, StorageError> {
        let now = Instant::now();
        let mut by_tenant: HashMap<Uuid, HashMap<Uuid, Vec<ScopeTraffic>>> = HashMap::new();
        {
            let mut scopes = lock(&self.scopes);
            scopes.retain(|key, entry| match entry.pending.take() {
                Some(t) => {
                    entry.written_at = now;
                    by_tenant.entry(key.tenant_id).or_default().entry(key.project_id).or_default().push(t);
                    true
                }
                None => now.saturating_duration_since(entry.written_at) < FORGET_AFTER,
            });
        }
        let mut written = 0;
        let mut first_error = None;
        for (tenant_id, projects) in by_tenant {
            let result = async {
                let mut tx = db.tenant_tx(tenant_id).await?;
                for (project_id, traffic) in &projects {
                    store::add_scope_traffic(&mut tx, tenant_id, *project_id, traffic).await?;
                }
                tx.commit().await.map_err(StorageError::from)
            }
            .await;
            match result {
                Ok(()) => written += projects.values().map(Vec::len).sum::<usize>(),
                Err(e) => {
                    let mut scopes = lock(&self.scopes);
                    for (project_id, traffic) in &projects {
                        for t in traffic {
                            let entry = scopes.entry(Key::of(tenant_id, *project_id, t)).or_insert_with(|| Entry { written_at: now, pending: None });
                            add(&mut entry.pending, t);
                        }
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

    #[cfg(test)]
    fn pending_events(&self) -> i64 {
        lock(&self.scopes).values().filter_map(|e| e.pending.as_ref()).map(|p| p.events).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + secs, 0).unwrap()
    }

    fn traffic(release: &str, events: i64, secs: i64) -> ScopeTraffic {
        ScopeTraffic {
            environment: "production".into(),
            platform: "ios".into(),
            release: release.into(),
            events,
            first_seen_at: at(secs),
            last_seen_at: at(secs),
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn interval_zero_writes_every_batch_and_keeps_nothing() {
        let rt = ReleaseTraffic::new(Duration::ZERO);
        let (t, p) = (Uuid::now_v7(), Uuid::now_v7());
        for _ in 0..3 {
            let claim = rt.claim(t, p, vec![traffic("app@1", 50, 0)], Instant::now());
            assert_eq!(claim.to_write(), [traffic("app@1", 50, 0)]);
            claim.settle();
        }
        assert_eq!((rt.pending_events(), lock(&rt.scopes).len()), (0, 0));
    }

    #[test]
    fn a_scope_is_written_on_first_sight_then_once_per_interval_with_everything_counted_between() {
        let rt = ReleaseTraffic::new(SECOND);
        let (t, p) = (Uuid::now_v7(), Uuid::now_v7());
        let start = Instant::now();

        // First batch: the row must exist after this commit.
        let first = rt.claim(t, p, vec![traffic("app@1", 50, 0)], start);
        assert_eq!(first.to_write(), [traffic("app@1", 50, 0)]);
        // A concurrent batch of the same scope does not write (that is the point), nor wait.
        let second = rt.claim(t, p, vec![traffic("app@1", 7, 1), traffic("app@2", 3, 1)], start);
        assert_eq!(second.to_write(), [traffic("app@2", 3, 1)], "only the scope nobody wrote yet");
        first.settle();
        second.settle();
        assert_eq!(rt.pending_events(), 7);
        let third = rt.claim(t, p, vec![traffic("app@1", 5, 2)], start + Duration::from_millis(900));
        assert!(third.to_write().is_empty());
        third.settle();
        assert_eq!(rt.pending_events(), 12);

        // The interval passed: this batch carries its own traffic and all that waited, with the
        // seen-range of both.
        let due = rt.claim(t, p, vec![traffic("app@1", 1, 9)], start + SECOND);
        assert_eq!(
            due.to_write(),
            [ScopeTraffic {
                environment: "production".into(),
                platform: "ios".into(),
                release: "app@1".into(),
                events: 13,
                first_seen_at: at(1),
                last_seen_at: at(9)
            }]
        );
        due.settle();
        assert_eq!(rt.pending_events(), 0);
        // Other tenants and projects never share a counter.
        let other = rt.claim(Uuid::now_v7(), p, vec![traffic("app@1", 4, 9)], start + SECOND);
        assert_eq!(other.to_write(), [traffic("app@1", 4, 9)]);
    }

    #[test]
    fn a_failed_transaction_loses_nothing_that_was_durable_and_counts_nothing_that_was_not() {
        let rt = ReleaseTraffic::new(SECOND);
        let (t, p) = (Uuid::now_v7(), Uuid::now_v7());
        let start = Instant::now();

        // The very first write fails: the scope is unknown again, so the next batch creates it.
        drop(rt.claim(t, p, vec![traffic("app@1", 50, 0)], start));
        let retry = rt.claim(t, p, vec![traffic("app@1", 50, 0)], start);
        assert_eq!(retry.to_write(), [traffic("app@1", 50, 0)]);
        retry.settle();

        // Durable batches left 7 pending; the batch that should have written them fails.
        rt.claim(t, p, vec![traffic("app@1", 7, 1)], start).settle();
        let failing = rt.claim(t, p, vec![traffic("app@1", 100, 2)], start + SECOND);
        assert_eq!(failing.to_write()[0].events, 107);
        drop(failing);
        assert_eq!(rt.pending_events(), 7, "the failed batch's own 100 are gone with it, the 7 are back");
        // …and the scope is due immediately, not one interval later.
        let next = rt.claim(t, p, vec![traffic("app@1", 1, 3)], start + SECOND);
        assert_eq!(next.to_write()[0].events, 8);
        next.settle();

        // A deferred batch that fails adds nothing.
        drop(rt.claim(t, p, vec![traffic("app@1", 9, 4)], start + SECOND));
        assert_eq!(rt.pending_events(), 0);
    }

    #[test]
    fn beyond_the_scope_limit_new_scopes_are_written_through() {
        let rt = ReleaseTraffic::new(SECOND);
        let (t, p) = (Uuid::now_v7(), Uuid::now_v7());
        let now = Instant::now();
        let many: Vec<ScopeTraffic> = (0..MAX_SCOPES).map(|i| traffic(&format!("app@{i}"), 1, 0)).collect();
        rt.claim(t, p, many, now).settle();
        for _ in 0..2 {
            let claim = rt.claim(t, p, vec![traffic("one-too-many", 5, 0)], now);
            assert_eq!(claim.to_write(), [traffic("one-too-many", 5, 0)]);
            claim.settle();
        }
        assert_eq!(rt.pending_events(), 0);
        assert_eq!(lock(&rt.scopes).len(), MAX_SCOPES);
    }
}

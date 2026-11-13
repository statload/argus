//! What ingest turned away, per project (docs/adr/0022): counters persisted to
//! `ingest_rejections` like the drop counters are to `ingest_drops` (in memory, one upsert per
//! key per flush), plus a bounded in-memory list of the newest per-event answers so a diagnosis
//! can say what happened to one event id that was never stored.
//!
//! Quota and sampling drops stay in `quota.rs` / `ingest_drops`; they are also entered into the
//! recent list here, so an event id lookup covers every answer that was not `accepted`.

use argus_storage_postgres::diagnosis::{self as store, KeyStatus, RejectionDelta};
use argus_storage_postgres::{Db, StorageError};
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Newest per-event answers kept per server process (all projects together).
pub const RECENT_CAPACITY: usize = 4096;
const MAX_PENDING_KEYS: usize = 50_000;
const KEY_STATUS_TTL: Duration = Duration::from_secs(30);
const DETAIL_MAX: usize = 200;

/// The four kinds of answers that store nothing new.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// The request's credential was refused, but it names this project (revoked / wrong kind).
    Auth,
    /// The whole request was refused (unparsable batch, too large, rate limit, backpressure).
    Request,
    /// One event was refused (validation, deleted subject, duplicate inside its batch).
    Event,
    /// The event was already stored: answered `duplicate` (a retry, or an id sent twice).
    Duplicate,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Class::Auth => "auth",
            Class::Request => "request",
            Class::Event => "event",
            Class::Duplicate => "duplicate",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    tenant_id: Uuid,
    project_id: Uuid,
    minute: i64,
    class: Class,
    reason: String,
}

#[derive(Debug, Clone)]
struct Pending {
    count: u64,
    last_at: DateTime<Utc>,
    last_detail: Option<String>,
    last_event_id: Option<Uuid>,
}

/// One event the server answered with something else than `accepted`.
#[derive(Debug, Clone, Serialize)]
pub struct RecentAnswer {
    #[serde(skip)]
    pub project_id: Uuid,
    pub event_id: Uuid,
    /// `rejected` or `duplicate`.
    pub status: &'static str,
    pub reason: String,
    pub detail: Option<String>,
    pub at: DateTime<Utc>,
}

type CachedStatus = (Option<KeyStatus>, Instant);

#[derive(Default)]
pub struct IngestLedger {
    pending: Mutex<HashMap<Key, Pending>>,
    recent: Mutex<VecDeque<RecentAnswer>>,
    key_status: Mutex<HashMap<Vec<u8>, CachedStatus>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Reasons are short machine codes: anything else is folded so the table's check holds.
fn clean_reason(reason: &str) -> String {
    let r: String = reason.chars().map(|c| if c.is_ascii_alphanumeric() || "_:.-".contains(c) { c.to_ascii_lowercase() } else { '_' }).take(64).collect();
    if r.is_empty() { "unknown".into() } else { r }
}

fn clean_detail(detail: Option<&str>) -> Option<String> {
    detail.map(|d| d.chars().filter(|c| !c.is_control()).take(DETAIL_MAX).collect())
}

impl IngestLedger {
    /// Counts `n` answers of one (class, reason) for the persisted rollup; the newest example wins.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        tenant_id: Uuid,
        project_id: Uuid,
        at: DateTime<Utc>,
        class: Class,
        reason: &str,
        detail: Option<&str>,
        event_id: Option<Uuid>,
        n: u64,
    ) {
        if n == 0 {
            return;
        }
        let key = Key { tenant_id, project_id, minute: at.timestamp().div_euclid(60), class, reason: clean_reason(reason) };
        let mut pending = lock(&self.pending);
        if pending.len() >= MAX_PENDING_KEYS && !pending.contains_key(&key) {
            tracing::error!(%project_id, "ingest rejection counters cannot be persisted and the backlog is full; this count is lost");
            return;
        }
        let p = pending.entry(key).or_insert(Pending { count: 0, last_at: at, last_detail: None, last_event_id: None });
        p.count += n;
        if at >= p.last_at || p.last_detail.is_none() {
            p.last_at = at;
            p.last_detail = clean_detail(detail);
            p.last_event_id = event_id.or(p.last_event_id);
        }
    }

    /// Remembers one event's answer (bounded; the oldest is forgotten first).
    pub fn remember(&self, project_id: Uuid, event_id: Uuid, status: &'static str, reason: &str, detail: Option<&str>, at: DateTime<Utc>) {
        let mut recent = lock(&self.recent);
        if recent.len() >= RECENT_CAPACITY {
            recent.pop_front();
        }
        recent.push_back(RecentAnswer { project_id, event_id, status, reason: clean_reason(reason), detail: clean_detail(detail), at });
    }

    /// The newest non-accepted answer this process gave for one event of one project.
    pub fn answer_for(&self, project_id: Uuid, event_id: Uuid) -> Option<RecentAnswer> {
        lock(&self.recent).iter().rev().find(|r| r.project_id == project_id && r.event_id == event_id).cloned()
    }

    /// Up to `limit` of the newest answers for one project, newest first.
    pub fn recent_for(&self, project_id: Uuid, since: DateTime<Utc>, limit: usize) -> Vec<RecentAnswer> {
        lock(&self.recent).iter().rev().filter(|r| r.project_id == project_id && r.at >= since).take(limit).cloned().collect()
    }

    /// What a refused credential is (cached, so a client hammering with a revoked key costs one
    /// query per key per 30 s).
    pub async fn key_status(&self, db: &Db, token: &str) -> Option<KeyStatus> {
        if !token.starts_with("argus_") || token.len() > 128 {
            return None;
        }
        let hash = argus_storage_postgres::auth::hash_token(token);
        if let Some((s, at)) = lock(&self.key_status).get(&hash)
            && at.elapsed() < KEY_STATUS_TTL
        {
            return s.clone();
        }
        let status = match store::key_status(db.pool(), token).await {
            Ok(s) => s,
            Err(e) => {
                tracing::debug!(error = %e, "key status lookup failed");
                return None;
            }
        };
        let mut cache = lock(&self.key_status);
        if cache.len() > 10_000 {
            cache.retain(|_, (_, at)| at.elapsed() < KEY_STATUS_TTL);
        }
        cache.insert(hash, (status.clone(), Instant::now()));
        status
    }

    /// Writes pending counters, one statement per tenant; a failed write goes back to memory.
    pub async fn flush(&self, db: &Db) -> Result<usize, StorageError> {
        let taken = std::mem::take(&mut *lock(&self.pending));
        if taken.is_empty() {
            return Ok(0);
        }
        let mut by_tenant: HashMap<Uuid, Vec<(Key, Pending)>> = HashMap::new();
        for (k, p) in taken {
            by_tenant.entry(k.tenant_id).or_default().push((k, p));
        }
        let mut written = 0;
        let mut first_error = None;
        for (tenant_id, rows) in by_tenant {
            let deltas: Vec<RejectionDelta> = rows
                .iter()
                .filter_map(|(k, p)| {
                    Some(RejectionDelta {
                        project_id: k.project_id,
                        bucket: DateTime::from_timestamp(k.minute * 60, 0)?,
                        class: k.class.as_str(),
                        reason: k.reason.clone(),
                        count: i64::try_from(p.count).ok()?,
                        last_at: p.last_at,
                        last_detail: p.last_detail.clone(),
                        last_event_id: p.last_event_id,
                    })
                })
                .collect();
            let result = async {
                let mut tx = db.tenant_tx(tenant_id).await?;
                store::add_rejections(&mut tx, &deltas).await?;
                tx.commit().await.map_err(StorageError::from)
            }
            .await;
            match result {
                Ok(()) => written += deltas.len(),
                Err(e) => {
                    let mut pending = lock(&self.pending);
                    for (k, p) in rows {
                        match pending.get_mut(&k) {
                            Some(q) => q.count += p.count,
                            None => {
                                pending.insert(k, p);
                            }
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_accumulate_and_keep_the_newest_example() {
        let l = IngestLedger::default();
        let (t, p) = (Uuid::now_v7(), Uuid::now_v7());
        let at = DateTime::from_timestamp(6000, 0).unwrap();
        let later = DateTime::from_timestamp(6010, 0).unwrap();
        let (e1, e2) = (Uuid::now_v7(), Uuid::now_v7());
        l.record(t, p, at, Class::Event, "invalid_schema", Some("kind missing"), Some(e1), 1);
        l.record(t, p, later, Class::Event, "invalid_schema", Some("attributes must be an object"), Some(e2), 2);
        l.record(t, p, at, Class::Auth, "Wrong Key Kind:upload!", None, None, 1);
        let pending = lock(&l.pending);
        assert_eq!(pending.len(), 2);
        let ev = pending.iter().find(|(k, _)| k.class == Class::Event).unwrap().1;
        assert_eq!((ev.count, ev.last_detail.as_deref(), ev.last_event_id), (3, Some("attributes must be an object"), Some(e2)));
        assert!(pending.keys().any(|k| k.reason == "wrong_key_kind:upload_"), "reasons are folded to the table's alphabet");
    }

    #[test]
    fn recent_answers_are_bounded_and_found_by_event_id() {
        let l = IngestLedger::default();
        let p = Uuid::now_v7();
        let first = Uuid::now_v7();
        let at = Utc::now();
        l.remember(p, first, "rejected", "quota_exceeded", Some("project limit of 4 error events per minute reached"), at);
        assert_eq!(l.answer_for(p, first).unwrap().reason, "quota_exceeded");
        assert!(l.answer_for(Uuid::now_v7(), first).is_none(), "another project never sees it");
        for _ in 0..RECENT_CAPACITY {
            l.remember(p, Uuid::now_v7(), "duplicate", "duplicate", None, at);
        }
        assert!(l.answer_for(p, first).is_none(), "the oldest answer is forgotten first");
        assert_eq!(l.recent_for(p, at, 10).len(), 10);
    }
}

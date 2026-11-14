//! Per-project ingest quotas and server-side sampling (P2.5 B2).
//!
//! Goal: one noisy project or one noisy event kind must not fill the database, and nothing is
//! dropped silently — every dropped event is answered per event (`rejected`, reason
//! `quota_exceeded` or `sampled`) and counted per project / kind / reason.
//!
//! **Limits are per server process.** Counters live in this process's memory: there is no
//! database or network round-trip per event. The "Lite" profile runs one server, so the
//! configured number is the real limit. With N server processes behind a load balancer each
//! enforces the limit on the share of traffic it sees, so a project can get up to N × the
//! configured number through; sampling is unaffected (it is a pure function of the event), and
//! the persisted drop counters stay correct because every process adds its own deltas.
//!
//! Windows are fixed wall-clock minutes: cheap and easy to explain, at the price that a burst
//! straddling a minute boundary can pass up to twice the limit within 60 seconds.

use argus_domain::artifact_quota::{ArtifactQuota, ArtifactStorageSettings};
use argus_domain::flood::{FloodCaps, FloodSettings};
use argus_domain::monitor::CHECKIN_EVENT_NAME;
use argus_domain::noise::{self as noise_rules, EventBudget};
use argus_domain::outcome::OUTCOME_EVENT_NAME;
use argus_domain::wire::{Event, EventKind};
use argus_storage_postgres::noise::{self as noise_store, UsageDelta};
use argus_storage_postgres::quota::{self as store, DropDelta};
use argus_storage_postgres::{Db, StorageError};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a server process may keep using settings it loaded. A change made through this
/// process applies at once (the entry is invalidated); other processes follow within this time.
pub const SETTINGS_TTL: Duration = Duration::from_secs(30);
/// How often the binary persists pending drop counters.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(10);
const SDK_HEALTH_EVENT_NAME: &str = "sdk.health";

/// What the limits mean across processes, as the API states it (`enforcement`).
pub const ENFORCEMENT: Enforcement = Enforcement {
    scope: "per_server_process",
    window: "wall_clock_minute",
    duplicates_use_quota: false,
    failed_commits_use_quota: false,
    drop_counters: "exact_across_processes_lag_one_flush_interval",
};

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Enforcement {
    /// Each server process counts its own traffic: N processes let up to N × the limit through.
    pub scope: &'static str,
    /// A burst straddling a minute boundary can pass up to twice the limit within 60 seconds.
    pub window: &'static str,
    /// An event already stored (a retry after a lost ACK) is answered `duplicate` and is free.
    pub duplicates_use_quota: bool,
    /// A batch whose transaction failed (answered 503) gives its budget back.
    pub failed_commits_use_quota: bool,
    pub drop_counters: &'static str,
}
const MAX_PER_MINUTE: u32 = 10_000_000;
/// Guard for a database outage that outlasts ingest traffic; far above any normal backlog.
const MAX_PENDING_KEYS: usize = 100_000;

/// Kinds that may get their own per-minute limit.
pub const LIMITABLE_KINDS: &[EventKind] =
    &[EventKind::Domain, EventKind::Network, EventKind::Navigation, EventKind::Lifecycle, EventKind::Session, EventKind::Span];
/// Kinds that may be sampled. `session` is missing on purpose: session start/heartbeat/end feed
/// the session statistics, and sampling them would skew crash-free rates.
pub const SAMPLABLE_KINDS: &[EventKind] = &[EventKind::Domain, EventKind::Network, EventKind::Navigation, EventKind::Lifecycle, EventKind::Span];

const FIELDS: &[&str] =
    &["max_events_per_minute", "max_errors_per_minute", "max_per_kind_per_minute", "sample_rates", "flood", "artifact_storage", "event_budget"];

/// Stored per project (`projects.settings -> 'ingest'`). The default — nothing set — changes
/// nothing: only the global per-project token bucket (`ARGUS_INGEST_RATE`) applies.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IngestSettings {
    /// Shared budget of all non-error telemetry that has no limit of its own. `None` = unlimited.
    #[serde(default)]
    pub max_events_per_minute: Option<u32>,
    /// Safety valve for `error` events only. Never shared with telemetry. `None` = unlimited.
    #[serde(default)]
    pub max_errors_per_minute: Option<u32>,
    /// A kind listed here is counted against its own limit INSTEAD of the shared budget, so a
    /// noisy kind can be capped without starving the rest (and the other way round).
    #[serde(default)]
    pub max_per_kind_per_minute: HashMap<EventKind, u32>,
    /// Fraction kept, 0..=1, per kind. Absent = keep everything.
    #[serde(default)]
    pub sample_rates: HashMap<EventKind, f64>,
    /// Flood caps of the worker (docs/adr/0034 §1). Absent fields take the defaults: the caps
    /// are always on, they are not part of "unlimited".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flood: Option<FloodSettings>,
    /// Artifact storage quota (docs/adr/0034 §3); absent fields take the defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_storage: Option<ArtifactStorageSettings>,
    /// Events the project may store per UTC day or month (docs/adr/0041 §4). From 80 % the SDK's
    /// lowest class is dropped, from 100 % every timeline class; errors, crashes, sessions, SDK
    /// health reports and check-ins are always kept. Absent = no budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_budget: Option<EventBudget>,
}

impl IngestSettings {
    /// The flood caps in force (stored values over the defaults).
    pub fn flood_caps(&self) -> FloodCaps {
        self.flood.as_ref().map(FloodSettings::caps).unwrap_or_default()
    }

    /// The artifact storage quota in force.
    pub fn artifact_quota(&self) -> ArtifactQuota {
        self.artifact_storage.as_ref().map(ArtifactStorageSettings::quota).unwrap_or_default()
    }

    pub fn is_unlimited(&self) -> bool {
        self.max_events_per_minute.is_none()
            && self.max_errors_per_minute.is_none()
            && self.max_per_kind_per_minute.is_empty()
            && self.sample_rates.is_empty()
            && self.event_budget.is_none()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.max_events_per_minute.is_some_and(|n| n > MAX_PER_MINUTE) {
            return Err(format!("max_events_per_minute must be 0..={MAX_PER_MINUTE} or null"));
        }
        // 0 would silence every error of the project; that is never what a safety valve is for.
        if self.max_errors_per_minute.is_some_and(|n| n == 0 || n > MAX_PER_MINUTE) {
            return Err(format!("max_errors_per_minute must be 1..={MAX_PER_MINUTE} or null"));
        }
        for (kind, n) in &self.max_per_kind_per_minute {
            if !LIMITABLE_KINDS.contains(kind) {
                return Err(format!("max_per_kind_per_minute: {} cannot be limited (allowed: {})", kind.as_str(), names(LIMITABLE_KINDS)));
            }
            if *n > MAX_PER_MINUTE {
                return Err(format!("max_per_kind_per_minute.{} must be 0..={MAX_PER_MINUTE}", kind.as_str()));
            }
        }
        for (kind, rate) in &self.sample_rates {
            if !SAMPLABLE_KINDS.contains(kind) {
                return Err(format!("sample_rates: {} cannot be sampled (allowed: {})", kind.as_str(), names(SAMPLABLE_KINDS)));
            }
            if !(rate.is_finite() && (0.0..=1.0).contains(rate)) {
                return Err(format!("sample_rates.{} must be a number in 0..=1", kind.as_str()));
            }
        }
        if let Some(f) = &self.flood {
            f.validate()?;
        }
        if let Some(a) = &self.artifact_storage {
            a.validate()?;
        }
        if let Some(b) = &self.event_budget {
            b.validate()?;
        }
        Ok(())
    }

    /// Parses an API body. Unknown fields are refused: a typo must not read as "no limit".
    pub fn from_body(body: &Value) -> Result<IngestSettings, String> {
        let obj = body.as_object().ok_or("body must be a JSON object")?;
        if let Some(unknown) = obj.keys().find(|k| !FIELDS.contains(&k.as_str())) {
            return Err(format!("unknown field {unknown:?} (allowed: {})", FIELDS.join(", ")));
        }
        let settings: IngestSettings = serde_json::from_value(body.clone()).map_err(|e| e.to_string())?;
        settings.validate()?;
        Ok(settings)
    }

    /// Reads the stored value. Fails open (unlimited) on a value this binary cannot read: a bad
    /// settings row must not stop a project's ingest.
    fn from_stored(project_id: Uuid, stored: Option<Value>) -> IngestSettings {
        let Some(v) = stored else { return IngestSettings::default() };
        match serde_json::from_value::<IngestSettings>(v).map_err(|e| e.to_string()).and_then(|s| s.validate().map(|()| s)) {
            Ok(s) => s,
            Err(e) => {
                tracing::error!(%project_id, error = %e, "stored ingest settings are unreadable; treating the project as unlimited");
                IngestSettings::default()
            }
        }
    }
}

fn names(kinds: &[EventKind]) -> String {
    kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DropReason {
    /// Over the project's per-minute limit. Wire reason `quota_exceeded`.
    QuotaExceeded,
    /// Not in the project's server-side sample. Wire reason `sampled`.
    Sampled,
    /// The project's event budget sheds this class (docs/adr/0041 §4). Counted as `budget`; the
    /// wire answer is `quota_exceeded` (a project limit), so SDKs need no new reason.
    Budget,
}

impl DropReason {
    /// The reason the drop counters (`ingest_drops`) and the diagnosis use.
    pub fn as_str(self) -> &'static str {
        match self {
            DropReason::QuotaExceeded => "quota_exceeded",
            DropReason::Sampled => "sampled",
            DropReason::Budget => "budget",
        }
    }

    /// The reason of the per-event answer (wire-v1 §12).
    pub fn wire(self) -> &'static str {
        match self {
            DropReason::QuotaExceeded | DropReason::Budget => "quota_exceeded",
            DropReason::Sampled => "sampled",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Keep,
    Drop { reason: DropReason, detail: String },
}

impl Verdict {
    pub fn reason(&self) -> Option<DropReason> {
        match self {
            Verdict::Keep => None,
            Verdict::Drop { reason, .. } => Some(*reason),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Bucket {
    Telemetry,
    Errors,
    Kind(EventKind),
}

#[derive(Debug, PartialEq)]
enum Class {
    /// Never dropped here: crashes, SDK health reports, monitor check-ins.
    Exempt,
    Error,
    Telemetry,
}

fn classify(event: &Event) -> Class {
    match event.kind {
        // A crash is one per process run and the most valuable event there is.
        EventKind::Crash => Class::Exempt,
        EventKind::Error => Class::Error,
        // Dropping a check-in reads as a missed run, dropping an SDK health report hides the
        // client's own losses: both would raise false alarms. Only the two reserved names are
        // exempt, so the kind cannot be used to smuggle arbitrary telemetry past the quota.
        // A dropped check-in reads as a missed run, a dropped outcome signal as an unmet
        // expectation (docs/adr/0039): neither is sampled or limited.
        EventKind::Health if matches!(event.name.as_deref(), Some(CHECKIN_EVENT_NAME | SDK_HEALTH_EVENT_NAME | OUTCOME_EVENT_NAME)) => Class::Exempt,
        _ => Class::Telemetry,
    }
}

/// Deterministic position of an event in [0, 1). Keyed by `session_id`, else `trace_id`, else
/// `event_id`, so a session (or a trace outside any session) is kept or dropped as a whole, on
/// every server process and across retries. The same position is compared against every kind's
/// rate: a session kept at a low rate is also kept at every higher one.
fn sample_position(event: &Event) -> f64 {
    let mut h = Sha256::new();
    if let Some(s) = event.session_id {
        h.update(s.as_bytes());
    } else if let Some(t) = event.trace_id.as_deref() {
        h.update(t.as_bytes());
    } else {
        h.update(event.event_id.as_bytes());
    }
    let d = h.finalize();
    let n = u64::from_be_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]);
    // 53 bits: every value is exactly representable, and the result is strictly below 1.
    (n >> 11) as f64 / (1u64 << 53) as f64
}

/// Event kinds whose stored sample rate drops every event of this session: the position of a
/// session is fixed, so whether sampling keeps it is known without looking at any event.
pub(crate) fn session_sampled_out_kinds(settings: &IngestSettings, session_id: Uuid) -> Vec<&'static str> {
    let d = Sha256::digest(session_id.as_bytes());
    let n = u64::from_be_bytes([d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]]);
    let position = (n >> 11) as f64 / (1u64 << 53) as f64;
    let mut kinds: Vec<&'static str> = settings.sample_rates.iter().filter(|(_, rate)| position >= **rate).map(|(kind, _)| kind.as_str()).collect();
    kinds.sort_unstable();
    kinds
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DropKey {
    tenant_id: Uuid,
    project_id: Uuid,
    minute: i64,
    kind: EventKind,
    reason: DropReason,
}

type CachedSettings = (Arc<IngestSettings>, Instant);

/// A budget period: (tenant, project, period, start in seconds since the epoch).
type BudgetKey = (Uuid, Uuid, &'static str, i64);

/// What this process knows of a project's budget usage in the current period: the stored count
/// when the settings were last loaded (plus this process's counts not yet written then), and what
/// it admitted since.
#[derive(Debug, Clone, Copy, Default)]
struct BudgetUse {
    tenant_id: Uuid,
    period_start: i64,
    base: u64,
    since_load: u64,
}

#[derive(Default)]
pub struct Quota {
    settings: Mutex<HashMap<Uuid, CachedSettings>>,
    /// (project, bucket) → (minute, events admitted in that minute).
    windows: Mutex<HashMap<(Uuid, Bucket), (i64, u32)>>,
    /// Drop counters not yet written to `ingest_drops`.
    pending: Mutex<HashMap<DropKey, u64>>,
    /// Event budget usage per project (docs/adr/0041 §4).
    budget: Mutex<HashMap<Uuid, BudgetUse>>,
    /// Budget usage not yet written to `event_budget_usage`.
    budget_pending: Mutex<HashMap<BudgetKey, i64>>,
}

fn budget_start(b: &EventBudget, minute: i64) -> i64 {
    let at = DateTime::from_timestamp(minute * 60, 0).unwrap_or_default();
    b.period.bounds(at).0.timestamp()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Quota {
    /// The project's settings, from memory unless older than `SETTINGS_TTL`: one small query
    /// per project per TTL, never one per request or event.
    pub async fn settings_for(&self, db: &Db, tenant_id: Uuid, project_id: Uuid) -> Result<Arc<IngestSettings>, StorageError> {
        let stale = {
            let cache = lock(&self.settings);
            match cache.get(&project_id) {
                Some((s, at)) if at.elapsed() < SETTINGS_TTL => return Ok(s.clone()),
                other => other.map(|(s, _)| s.clone()),
            }
        };
        let loaded = async {
            let mut tx = db.tenant_tx(tenant_id).await?;
            let stored = store::get_ingest_settings(&mut tx, project_id).await?;
            let settings = IngestSettings::from_stored(project_id, stored);
            // The budget's stored usage is read with the settings: one query more per TTL.
            let usage = match &settings.event_budget {
                Some(b) => {
                    let start = b.period.bounds(chrono::Utc::now()).0;
                    Some((b.period.as_str(), start.timestamp(), noise_store::usage(&mut tx, project_id, b.period.as_str(), start).await?))
                }
                None => None,
            };
            Ok::<_, StorageError>((settings, usage))
        }
        .await;
        let settings = match (loaded, stale) {
            (Ok((settings, usage)), _) => {
                if let Some((period, start, stored)) = usage {
                    let unflushed: i64 = lock(&self.budget_pending).get(&(tenant_id, project_id, period, start)).copied().unwrap_or(0);
                    let base = (stored + unflushed).max(0) as u64;
                    lock(&self.budget).insert(project_id, BudgetUse { tenant_id, period_start: start, base, since_load: 0 });
                }
                Arc::new(settings)
            }
            // Keep enforcing what we know rather than failing the request over a refresh.
            (Err(e), Some(stale)) => {
                tracing::warn!(%project_id, error = %e, "ingest settings refresh failed; using the previous settings");
                stale
            }
            (Err(e), None) => return Err(e),
        };
        let mut cache = lock(&self.settings);
        if cache.len() > 10_000 {
            cache.retain(|_, (_, at)| at.elapsed() < SETTINGS_TTL);
        }
        cache.insert(project_id, (settings.clone(), Instant::now()));
        Ok(settings)
    }

    /// Forget the cached settings of a project (after an update through this process).
    pub fn invalidate(&self, project_id: Uuid) {
        lock(&self.settings).remove(&project_id);
    }

    /// Decides every event of one batch, in order. `minute` is the server's receive time in whole
    /// minutes since the epoch. Sampling runs first, so sampled-out events use no quota.
    pub fn admit<'a>(&self, project_id: Uuid, s: &IngestSettings, events: impl Iterator<Item = &'a Event>, minute: i64) -> Vec<Verdict> {
        let events: Vec<&Event> = events.collect();
        let mut verdicts = self.admit_limits(project_id, s, events.iter().copied(), minute);
        if let Some(b) = &s.event_budget {
            self.apply_budget(project_id, b, &events, &mut verdicts, minute);
        }
        verdicts
    }

    /// The project's event budget over the verdicts of the limits: an event the limits kept
    /// either uses a unit of the budget or is dropped by it, lowest SDK class first (docs/adr/0041 §4).
    fn apply_budget(&self, project_id: Uuid, b: &EventBudget, events: &[&Event], verdicts: &mut [Verdict], minute: i64) {
        let start = budget_start(b, minute);
        let mut budget = lock(&self.budget);
        let u = budget.entry(project_id).or_default();
        if u.period_start != start {
            *u = BudgetUse { tenant_id: u.tenant_id, period_start: start, base: 0, since_load: 0 };
        }
        let mut admitted = 0i64;
        for (e, v) in events.iter().zip(verdicts.iter_mut()) {
            if *v != Verdict::Keep {
                continue;
            }
            let used = u.base + u.since_load;
            let stage = b.stage(used);
            let always_kept = e.kind == EventKind::Session || classify(e) == Class::Exempt;
            let class = noise_rules::drop_class(e.kind, e.level.as_deref());
            if noise_rules::budget_drops(stage, class, always_kept) {
                *v = Verdict::Drop {
                    reason: DropReason::Budget,
                    detail: format!(
                        "project event budget: {used} of {} events this {} used; {} class events are dropped {}",
                        b.max_events,
                        b.period.as_str(),
                        class.as_str(),
                        if stage == noise_rules::BudgetStage::SheddingLow { "from 80 %" } else { "at 100 %" }
                    ),
                };
            } else {
                u.since_load += 1;
                admitted += 1;
            }
        }
        let tenant_id = u.tenant_id;
        drop(budget);
        if admitted > 0 {
            *lock(&self.budget_pending).entry((tenant_id, project_id, b.period.as_str(), start)).or_insert(0) += admitted;
        }
    }

    fn admit_limits<'a>(&self, project_id: Uuid, s: &IngestSettings, events: impl Iterator<Item = &'a Event>, minute: i64) -> Vec<Verdict> {
        let mut windows = lock(&self.windows);
        if windows.len() > 50_000 {
            // Bounded memory: windows of past minutes carry no information.
            windows.retain(|_, (m, _)| *m >= minute);
        }
        let mut take = |bucket: Bucket, limit: Option<u32>, what: &str| -> Verdict {
            let Some(limit) = limit else { return Verdict::Keep };
            let (at, used) = windows.entry((project_id, bucket)).or_insert((minute, 0));
            // `!=`, not `<`: a clock stepping backwards starts a fresh window instead of freezing one.
            if *at != minute {
                (*at, *used) = (minute, 0);
            }
            if *used < limit {
                *used += 1;
                Verdict::Keep
            } else {
                Verdict::Drop { reason: DropReason::QuotaExceeded, detail: format!("project limit of {limit} {what} per minute reached") }
            }
        };
        events
            .map(|e| match classify(e) {
                Class::Exempt => Verdict::Keep,
                Class::Error => take(Bucket::Errors, s.max_errors_per_minute, "error events"),
                Class::Telemetry => {
                    let kind = e.kind;
                    if let Some(rate) = s.sample_rates.get(&kind).filter(|rate| sample_position(e) >= **rate) {
                        return Verdict::Drop { reason: DropReason::Sampled, detail: format!("server-side sample rate for {} is {rate}", kind.as_str()) };
                    }
                    match s.max_per_kind_per_minute.get(&kind) {
                        Some(limit) => take(Bucket::Kind(kind), Some(*limit), &format!("{} events", kind.as_str())),
                        None => take(Bucket::Telemetry, s.max_events_per_minute, "telemetry events"),
                    }
                }
            })
            .collect()
    }

    /// Gives back the budget `admit` charged for events that were kept but stored nothing new:
    /// the batch's transaction failed (the client retries them), or they turned out to be
    /// duplicates of events another request stored meanwhile. Without it a database hiccup or a
    /// concurrent retry would use up a minute's budget for events that were never stored, and the
    /// retry itself would be dropped as over quota. Only the minute that charged is refunded.
    pub fn refund<'a>(&self, project_id: Uuid, s: &IngestSettings, events: impl Iterator<Item = &'a Event>, minute: i64) {
        let events: Vec<&Event> = events.collect();
        if let Some(b) = &s.event_budget {
            let start = budget_start(b, minute);
            let mut budget = lock(&self.budget);
            if let Some(u) = budget.get_mut(&project_id).filter(|u| u.period_start == start) {
                let n = (events.len() as u64).min(u.since_load);
                u.since_load -= n;
                let tenant_id = u.tenant_id;
                drop(budget);
                *lock(&self.budget_pending).entry((tenant_id, project_id, b.period.as_str(), start)).or_insert(0) -= n as i64;
            }
        }
        let mut windows = lock(&self.windows);
        for e in events {
            let bucket = match classify(e) {
                Class::Exempt => continue,
                Class::Error if s.max_errors_per_minute.is_some() => Bucket::Errors,
                Class::Error => continue,
                Class::Telemetry => match s.max_per_kind_per_minute.contains_key(&e.kind) {
                    true => Bucket::Kind(e.kind),
                    false if s.max_events_per_minute.is_some() => Bucket::Telemetry,
                    false => continue,
                },
            };
            if let Some((at, used)) = windows.get_mut(&(project_id, bucket))
                && *at == minute
            {
                *used = used.saturating_sub(1);
            }
        }
    }

    /// Counts dropped events for the persisted rollup.
    pub fn record_drop(&self, tenant_id: Uuid, project_id: Uuid, minute: i64, kind: EventKind, reason: DropReason, n: u64) {
        let key = DropKey { tenant_id, project_id, minute, kind, reason };
        let mut pending = lock(&self.pending);
        if pending.len() >= MAX_PENDING_KEYS && !pending.contains_key(&key) {
            tracing::error!(%project_id, n, "drop counters cannot be persisted and the backlog is full; this count is lost from the rollup");
            return;
        }
        *pending.entry(key).or_insert(0) += n;
    }

    /// Writes pending counters to `ingest_drops`, one statement per tenant. Counters whose write
    /// failed go back to memory and are retried by the next flush. Returns the rows written.
    pub async fn flush(&self, db: &Db) -> Result<usize, StorageError> {
        let budget = self.flush_budget(db).await;
        let drops = self.flush_drops(db).await;
        Ok(drops? + budget?)
    }

    /// Writes pending budget usage to `event_budget_usage`; failed writes go back to memory.
    async fn flush_budget(&self, db: &Db) -> Result<usize, StorageError> {
        let taken = std::mem::take(&mut *lock(&self.budget_pending));
        let mut by_tenant: HashMap<Uuid, Vec<(BudgetKey, i64)>> = HashMap::new();
        for (k, n) in taken.into_iter().filter(|(_, n)| *n != 0) {
            by_tenant.entry(k.0).or_default().push((k, n));
        }
        let mut written = 0;
        let mut first_error = None;
        for (tenant_id, rows) in by_tenant {
            let deltas: Vec<UsageDelta> = rows
                .iter()
                .filter_map(|((_, project_id, period, start), n)| {
                    Some(UsageDelta { project_id: *project_id, period, period_start: DateTime::from_timestamp(*start, 0)?, events: *n })
                })
                .collect();
            let result = async {
                let mut tx = db.tenant_tx(tenant_id).await?;
                noise_store::add_usage(&mut tx, &deltas).await?;
                tx.commit().await.map_err(StorageError::from)
            }
            .await;
            match result {
                Ok(()) => written += deltas.len(),
                Err(e) => {
                    let mut pending = lock(&self.budget_pending);
                    for (k, n) in rows {
                        *pending.entry(k).or_insert(0) += n;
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

    async fn flush_drops(&self, db: &Db) -> Result<usize, StorageError> {
        let taken = std::mem::take(&mut *lock(&self.pending));
        if taken.is_empty() {
            return Ok(0);
        }
        let mut by_tenant: HashMap<Uuid, Vec<(DropKey, u64)>> = HashMap::new();
        for (key, n) in taken {
            by_tenant.entry(key.tenant_id).or_default().push((key, n));
        }
        let mut written = 0;
        let mut first_error = None;
        for (tenant_id, rows) in by_tenant {
            let deltas: Vec<DropDelta> = rows
                .iter()
                .filter_map(|(k, n)| {
                    Some(DropDelta {
                        project_id: k.project_id,
                        bucket: DateTime::from_timestamp(k.minute * 60, 0)?,
                        kind: k.kind.as_str(),
                        reason: k.reason.as_str(),
                        count: i64::try_from(*n).ok()?,
                    })
                })
                .collect();
            let result = async {
                let mut tx = db.tenant_tx(tenant_id).await?;
                store::add_drops(&mut tx, &deltas).await?;
                tx.commit().await.map_err(StorageError::from)
            }
            .await;
            match result {
                Ok(()) => written += deltas.len(),
                Err(e) => {
                    let mut pending = lock(&self.pending);
                    for (key, n) in rows {
                        *pending.entry(key).or_insert(0) += n;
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
    use serde_json::json;

    fn event(kind: &str, extra: Value) -> Event {
        let mut v = json!({ "event_id": Uuid::now_v7(), "kind": kind, "occurred_at": "2026-11-12T10:00:00Z" });
        v.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
        serde_json::from_value(v).unwrap()
    }

    fn settings(v: Value) -> IngestSettings {
        IngestSettings::from_body(&v).unwrap()
    }

    fn kept(q: &Quota, project: Uuid, s: &IngestSettings, events: &[Event], minute: i64) -> Vec<bool> {
        q.admit(project, s, events.iter(), minute).iter().map(|v| *v == Verdict::Keep).collect()
    }

    fn count(q: &Quota, project: Uuid, s: &IngestSettings, kind: &str, n: usize, minute: i64) -> usize {
        let events: Vec<Event> = (0..n).map(|_| event(kind, json!({}))).collect();
        kept(q, project, s, &events, minute).into_iter().filter(|k| *k).count()
    }

    #[test]
    fn default_settings_keep_everything() {
        let (q, p, s) = (Quota::default(), Uuid::now_v7(), IngestSettings::default());
        assert!(s.is_unlimited());
        assert_eq!(count(&q, p, &s, "network", 5000, 1), 5000);
        assert_eq!(count(&q, p, &s, "error", 5000, 1), 5000);
        assert!(lock(&q.windows).is_empty(), "no limit, no bookkeeping");
    }

    #[test]
    fn window_cuts_at_the_limit_and_resets_with_the_minute() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "max_events_per_minute": 10 }));
        assert_eq!(count(&q, p, &s, "domain", 7, 100), 7);
        // The budget is shared by all telemetry kinds and carries across batches of one minute.
        let verdicts =
            q.admit(p, &s, [event("network", json!({})), event("span", json!({})), event("domain", json!({})), event("domain", json!({}))].iter(), 100);
        assert_eq!(verdicts.iter().map(|v| v.reason()).collect::<Vec<_>>(), [None, None, None, Some(DropReason::QuotaExceeded)]);
        assert!(matches!(&verdicts[3], Verdict::Drop { detail, .. } if detail == "project limit of 10 telemetry events per minute reached"));
        assert_eq!(count(&q, p, &s, "domain", 5, 100), 0);
        // next minute: a fresh budget
        assert_eq!(count(&q, p, &s, "domain", 25, 101), 10);
        // another project has its own counters
        assert_eq!(count(&q, Uuid::now_v7(), &s, "domain", 25, 101), 10);
        // a zero limit turns telemetry off
        assert_eq!(count(&q, Uuid::now_v7(), &settings(json!({ "max_events_per_minute": 0 })), "domain", 3, 101), 0);
    }

    #[test]
    fn per_kind_override_replaces_the_shared_budget_for_that_kind() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "max_events_per_minute": 5, "max_per_kind_per_minute": { "network": 2, "span": 100 } }));
        assert_eq!(count(&q, p, &s, "network", 10, 1), 2, "network has its own, tighter limit");
        assert_eq!(count(&q, p, &s, "span", 50, 1), 50, "span has its own, wider limit");
        assert_eq!(count(&q, p, &s, "domain", 10, 1), 5, "kinds with an override did not eat the shared budget");
        assert_eq!(count(&q, p, &s, "navigation", 10, 1), 0, "kinds without an override share one budget");
        // An override alone leaves every other kind unlimited.
        let only = settings(json!({ "max_per_kind_per_minute": { "network": 1 } }));
        let p2 = Uuid::now_v7();
        assert_eq!(count(&q, p2, &only, "network", 10, 1), 1);
        assert_eq!(count(&q, p2, &only, "domain", 1000, 1), 1000);
    }

    #[test]
    fn errors_have_their_own_valve_and_crashes_always_pass() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "max_events_per_minute": 3, "max_errors_per_minute": 4 }));
        // Telemetry flood first: the telemetry limit must not touch errors.
        assert_eq!(count(&q, p, &s, "network", 100, 1), 3);
        assert_eq!(count(&q, p, &s, "error", 3, 1), 3);
        // Errors do not use the telemetry budget either.
        let telemetry_only = settings(json!({ "max_events_per_minute": 3 }));
        let p2 = Uuid::now_v7();
        assert_eq!(count(&q, p2, &telemetry_only, "error", 500, 1), 500);
        assert_eq!(count(&q, p2, &telemetry_only, "domain", 5, 1), 3);
        // The valve itself: the 5th error of the minute is dropped, a crash never is.
        let verdicts = q.admit(p, &s, [event("error", json!({})), event("error", json!({})), event("crash", json!({}))].iter(), 1);
        assert_eq!(verdicts.iter().map(|v| v.reason()).collect::<Vec<_>>(), [None, Some(DropReason::QuotaExceeded), None]);
        assert!(matches!(&verdicts[1], Verdict::Drop { detail, .. } if detail == "project limit of 4 error events per minute reached"));
        assert_eq!(count(&q, p, &s, "crash", 1000, 1), 1000, "crashes are outside every quota");
        assert_eq!(count(&q, p, &s, "error", 10, 2), 4);
    }

    #[test]
    fn health_reports_and_monitor_check_ins_are_exempt() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "max_events_per_minute": 0, "max_errors_per_minute": 1 }));
        let events = [
            event("health", json!({ "name": "argus.monitor.checkin" })),
            event("health", json!({ "name": "sdk.health" })),
            event("health", json!({ "name": "argus.outcome" })),
            // Not a reserved name: ordinary telemetry, or `health` would be a way around the quota.
            event("health", json!({ "name": "anything.else" })),
            event("health", json!({})),
            event("session", json!({ "name": "session.start" })),
        ];
        assert_eq!(kept(&q, p, &s, &events, 1), [true, true, true, false, false, false]);
    }

    #[test]
    fn sampling_is_deterministic_and_keeps_or_drops_a_session_as_a_whole() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "sample_rates": { "network": 0.5, "span": 0.5, "domain": 0.5 } }));
        let (mut kept_sessions, mut dropped_sessions) = (0, 0);
        for _ in 0..400 {
            let session = Uuid::new_v4();
            let events: Vec<Event> = ["network", "span", "domain", "network"]
                .iter()
                // A session id wins over the trace id: different traces of one session stay together.
                .map(|k| event(k, json!({ "session_id": session, "trace_id": format!("{:032x}", Uuid::new_v4().as_u128()) })))
                .collect();
            let first = kept(&q, p, &s, &events, 1);
            assert!(first.iter().all(|k| *k == first[0]), "a session is kept or dropped as a whole");
            // Same answer on a retry, in another minute, and in another process (a fresh limiter).
            assert_eq!(kept(&q, p, &s, &events, 7), first);
            assert_eq!(kept(&Quota::default(), Uuid::now_v7(), &s, &events, 1), first);
            if first[0] {
                kept_sessions += 1
            } else {
                dropped_sessions += 1
            }
            // Errors and crashes of a sampled-out session are still kept.
            let always = [event("error", json!({ "session_id": session })), event("crash", json!({ "session_id": session }))];
            assert_eq!(kept(&q, p, &s, &always, 1), [true, true]);
        }
        assert!((140..=260).contains(&kept_sessions), "about half the sessions are kept, got {kept_sessions}");
        assert_eq!(kept_sessions + dropped_sessions, 400);

        // Without a session the trace decides, without a trace the event itself.
        let trace = "0af7651916cd43dd8448eb211c80319c";
        let spans: Vec<Event> = (0..20).map(|_| event("span", json!({ "trace_id": trace }))).collect();
        let v = kept(&q, p, &s, &spans, 1);
        assert!(v.iter().all(|k| *k == v[0]), "a trace is kept or dropped as a whole");
        let lone: Vec<Event> = (0..400).map(|_| event("network", json!({}))).collect();
        let n = kept(&q, p, &s, &lone, 1).into_iter().filter(|k| *k).count();
        assert!((140..=260).contains(&n), "events without session or trace are sampled one by one, got {n}");
    }

    #[test]
    fn sample_rates_nest_and_respect_the_extremes() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "sample_rates": { "network": 0.2, "span": 0.7, "domain": 0.0, "navigation": 1.0 } }));
        for _ in 0..300 {
            let extra = json!({ "session_id": Uuid::new_v4() });
            let events = [event("network", extra.clone()), event("span", extra.clone()), event("domain", extra.clone()), event("navigation", extra.clone())];
            let k = kept(&q, p, &s, &events, 1);
            assert!(!k[0] || k[1], "a session kept at 0.2 is also kept at 0.7");
            assert!(!k[2], "rate 0 drops everything");
            assert!(k[3], "rate 1 keeps everything");
            // lifecycle has no rate: untouched
            assert_eq!(kept(&q, p, &s, &[event("lifecycle", extra)], 1), [true]);
        }
    }

    #[test]
    fn sampled_out_events_use_no_quota() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "max_events_per_minute": 5, "sample_rates": { "network": 0.0 } }));
        let verdicts = q.admit(p, &s, (0..50).map(|_| event("network", json!({}))).collect::<Vec<_>>().iter(), 1);
        assert!(verdicts.iter().all(|v| v.reason() == Some(DropReason::Sampled)));
        assert_eq!(count(&q, p, &s, "domain", 10, 1), 5);
    }

    #[test]
    fn settings_validation() {
        assert_eq!(settings(json!({})), IngestSettings::default());
        assert_eq!(settings(json!({ "max_events_per_minute": null, "max_errors_per_minute": null })), IngestSettings::default());
        for bad in [
            json!([]),
            json!({ "max_event_per_minute": 5 }),
            json!({ "max_events_per_minute": -1 }),
            json!({ "max_events_per_minute": 1.5 }),
            json!({ "max_events_per_minute": 10_000_001 }),
            json!({ "max_errors_per_minute": 0 }),
            json!({ "max_per_kind_per_minute": { "error": 5 } }),
            json!({ "max_per_kind_per_minute": { "crash": 5 } }),
            json!({ "max_per_kind_per_minute": { "health": 5 } }),
            json!({ "max_per_kind_per_minute": { "nonsense": 5 } }),
            json!({ "sample_rates": { "error": 0.5 } }),
            json!({ "sample_rates": { "session": 0.5 } }),
            json!({ "sample_rates": { "health": 0.5 } }),
            json!({ "sample_rates": { "network": 1.01 } }),
            json!({ "sample_rates": { "network": -0.1 } }),
            json!({ "sample_rates": { "network": "half" } }),
        ] {
            assert!(IngestSettings::from_body(&bad).is_err(), "{bad} must be refused");
        }
        // Round trip through storage; an unreadable stored value fails open.
        let s = settings(json!({ "max_events_per_minute": 10, "max_per_kind_per_minute": { "span": 3 }, "sample_rates": { "network": 0.25 } }));
        assert_eq!(IngestSettings::from_stored(Uuid::nil(), Some(serde_json::to_value(&s).unwrap())), s);
        assert_eq!(IngestSettings::from_stored(Uuid::nil(), Some(json!({ "sample_rates": { "error": 0.1 } }))), IngestSettings::default());
        assert_eq!(IngestSettings::from_stored(Uuid::nil(), None), IngestSettings::default());
    }

    #[test]
    fn refund_gives_back_exactly_what_admit_charged_in_that_minute() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(
            json!({ "max_events_per_minute": 3, "max_errors_per_minute": 2, "max_per_kind_per_minute": { "span": 1 }, "sample_rates": { "network": 0.0 } }),
        );
        let batch = [event("domain", json!({})), event("domain", json!({})), event("error", json!({})), event("span", json!({})), event("crash", json!({}))];
        assert_eq!(kept(&q, p, &s, &batch, 5), [true, true, true, true, true]);
        // The transaction failed: the whole batch is given back, the retry fits again.
        q.refund(p, &s, batch.iter(), 5);
        assert_eq!(kept(&q, p, &s, &batch, 5), [true, true, true, true, true]);
        assert_eq!(count(&q, p, &s, "domain", 5, 5), 1, "3 telemetry per minute, 2 used by the retry");
        // A refund never goes below zero, never touches another minute and never another project.
        q.refund(p, &s, batch.iter().chain(batch.iter()), 6);
        assert_eq!(count(&q, p, &s, "domain", 5, 5), 0);
        q.refund(Uuid::now_v7(), &s, batch.iter(), 5);
        assert_eq!(count(&q, p, &s, "span", 2, 5), 0);
        // Unlimited classes and sampled kinds were never charged, so nothing is given back for them.
        let unlimited = IngestSettings::default();
        q.refund(p, &unlimited, batch.iter(), 5);
        assert_eq!(count(&q, p, &s, "domain", 1, 5), 0);
    }

    #[test]
    fn the_event_budget_sheds_the_lowest_class_first_and_never_errors_crashes_or_sessions() {
        let (q, p) = (Quota::default(), Uuid::now_v7());
        let s = settings(json!({ "event_budget": { "period": "day", "max_events": 10 } }));
        assert!(!s.is_unlimited());
        let minute = 29_000_000;
        assert_eq!(count(&q, p, &s, "domain", 8, minute), 8);
        // 8 of 10 used: from 80 % the low class (network, navigation, lifecycle, debug) goes.
        let v = q.admit(p, &s, [event("network", json!({})), event("domain", json!({ "level": "debug" })), event("domain", json!({}))].iter(), minute);
        assert_eq!(v.iter().map(|v| v.reason()).collect::<Vec<_>>(), [Some(DropReason::Budget), Some(DropReason::Budget), None]);
        assert!(matches!(&v[0], Verdict::Drop { detail, .. } if detail.contains("low class") && detail.contains("from 80 %")), "{v:?}");
        assert_eq!(count(&q, p, &s, "span", 1, minute), 1, "9 → 10");
        // 10 of 10: every timeline class goes; errors, crashes, sessions and check-ins stay (and count).
        let batch = [
            event("domain", json!({})),
            event("span", json!({})),
            event("error", json!({})),
            event("crash", json!({})),
            event("session", json!({ "name": "session.start" })),
            event("health", json!({ "name": "argus.monitor.checkin" })),
            // An outcome signal (docs/adr/0039): dropping it would read as an unmet expectation.
            event("health", json!({ "name": OUTCOME_EVENT_NAME })),
        ];
        let v = q.admit(p, &s, batch.iter(), minute);
        assert_eq!(v.iter().map(|v| v.reason()).collect::<Vec<_>>(), [Some(DropReason::Budget), Some(DropReason::Budget), None, None, None, None, None]);
        assert_eq!((DropReason::Budget.as_str(), DropReason::Budget.wire()), ("budget", "quota_exceeded"));
        // A refund gives the units back; the next UTC day starts from zero.
        q.refund(p, &s, batch[2..].iter(), minute);
        assert_eq!(count(&q, p, &s, "domain", 1, minute), 0, "15 admitted, 5 given back: 10 of 10");
        assert_eq!(count(&q, p, &s, "domain", 3, minute + 24 * 60), 3);
        let pending: i64 = lock(&q.budget_pending).values().sum();
        assert_eq!(pending, 8 + 1 + 1 + 5 - 5 + 3);
    }

    #[test]
    fn drop_counters_accumulate_per_key() {
        let q = Quota::default();
        let (t, p) = (Uuid::now_v7(), Uuid::now_v7());
        q.record_drop(t, p, 10, EventKind::Network, DropReason::QuotaExceeded, 2);
        q.record_drop(t, p, 10, EventKind::Network, DropReason::QuotaExceeded, 3);
        q.record_drop(t, p, 10, EventKind::Network, DropReason::Sampled, 1);
        q.record_drop(t, p, 11, EventKind::Network, DropReason::QuotaExceeded, 1);
        let pending = lock(&q.pending);
        assert_eq!(pending.len(), 3);
        assert_eq!(pending[&DropKey { tenant_id: t, project_id: p, minute: 10, kind: EventKind::Network, reason: DropReason::QuotaExceeded }], 5);
    }
}

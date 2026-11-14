//! Business flows and performance rollups (docs/adr/0013, migration 0014).
//!
//! The write path runs inside the worker's transaction for one event, after the timeline
//! ledger said the event is new, so every counter moves exactly once per event:
//!
//! * a `domain` event of an operation moves its run through `argus_domain::flow::transition`
//!   and writes what changed — the run and the per-session / per-subject counters, exactly, in
//!   the event's transaction. What that changes in the run's hour bucket is returned as a
//!   [`RollupDelta`]. A constant number of statements per event, none of which reads `events`
//!   again;
//! * a `span` of a backend request and the vitals events become one sample each of a
//!   histogram bucket, also returned as deltas;
//! * runs past their deadline are marked abandoned by a per-tenant sweeper job.
//!
//! Hour buckets are hot rows: every run of a busy flow writes the same one. The worker folds
//! the deltas in memory per process and writes each bucket at most once per short interval
//! ([`fold`]); a run's state never waits for that. Deltas are pure signed addition, so every
//! correction (a run taken back, a late result) is exact whichever write reaches the row first.
//! A hard kill loses the bucket deltas of the last interval; [`heal`] recomputes the run
//! counters of quiet hours from `flow_runs`.
//!
//! Lock order, the same everywhere: the run, then its actor rows (session before subject), then
//! the session and release-scope rows (the caller's, after [`record`] returns), then buckets in
//! key order — taken last and held only until the commit. The release-scope row is hot (every
//! new session counts there), so nothing that can be done before it is done under it. The
//! sweeper touches many runs in one transaction and therefore takes all actor rows before any
//! bucket row, and asks for the release evaluation (a release-scope row) only after it committed.

pub mod evaluate;
pub mod fold;
pub mod read;
pub mod upkeep;

use argus_domain::flow::{self, Delta, Histogram, Input, Outcome, Phase, Run};
use argus_domain::signal::Signal;
use chrono::{DateTime, Duration, DurationRound, Utc};
use serde_json::Value;
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::regressions::Scope;
use crate::{Db, Result, Tx, jobs};

pub const KIND_SWEEP_FLOWS: &str = "sweep_flows";
/// Flows tracked per project. Operation names are developer-chosen, so the set is small in a
/// healthy app; the limit keeps a name with an id in it from growing the rollups without bound.
pub const MAX_FLOWS_PER_PROJECT: i64 = 200;
/// Routes / screens per signal, release scope and hour; the rest is counted under `(other)`.
pub const MAX_PERF_KEYS_PER_HOUR: i64 = 100;
pub const OTHER_KEY: &str = "(other)";
/// Key of signals that are about the app as a whole (cold start).
pub const APP_KEY: &str = "(app)";
pub const MAX_FAILED_CODES: i32 = 20;
const MAX_HIST_KEYS: i32 = 1000;
/// How often a tenant's open runs are checked against their deadlines.
pub const SWEEP_INTERVAL_SECS: i64 = 30;
const SWEEP_BATCH: i64 = 200;
/// Runs one sweep marks at most; the next sweep continues.
const SWEEP_MAX_BATCHES: usize = 50;
/// A flow's derived timeout is recomputed at most this often.
const TIMEOUT_REFRESH_SECS: i64 = 3600;
const REGISTRY_TOUCH_SECS: i64 = 300;
const MAX_KEY_CHARS: usize = 200;

pub fn hour_floor(t: DateTime<Utc>) -> DateTime<Utc> {
    t.duration_trunc(Duration::hours(1)).unwrap_or(t)
}

fn clip(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

// ---------------------------------------------------------------------------------------------
// The event as the rollups need it
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SignalEvent {
    pub kind: String,
    pub name: Option<String>,
    pub occurred_at: DateTime<Utc>,
    pub session_id: Option<Uuid>,
    pub subject_id: Option<String>,
    pub operation_id: Option<Uuid>,
    /// Per-runtime counter of the SDK (wire-v1): orders events of one runtime exactly.
    pub sequence: Option<i64>,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub platform: Option<String>,
    pub duration_ms: Option<f64>,
    pub error_code: Option<String>,
    pub critical: bool,
    pub route: Option<String>,
    pub span_kind: Option<String>,
    pub start_type: Option<String>,
    pub excluded: bool,
    pub lcp: Option<f64>,
    pub inp: Option<f64>,
    pub cls: Option<f64>,
    pub cold_start: Option<f64>,
    pub transition: Option<f64>,
    /// As `errors::load_timeline_row` computes it (an exception marked fatal).
    pub fatal: bool,
    /// `attributes.operation_event` (wire-v1 "Operations"): `start` | `result` on the run's own
    /// events from SDKs that mark them; absent on steps and from older SDKs.
    pub operation_event: Option<String>,
    /// `attributes.operation_started_at` (wire-v1 "Operations"): the run's own start time on
    /// its result event, from SDKs that send it; anything that is not RFC 3339 is unknown.
    pub operation_started_at: Option<DateTime<Utc>>,
}

impl SignalEvent {
    /// The same event as the session rollup needs it: for the kinds read here this load
    /// replaces `errors::load_timeline_row`, so the event is read once.
    pub fn timeline_row(&self) -> crate::errors::TimelineRow {
        crate::errors::TimelineRow {
            occurred_at: self.occurred_at,
            kind: self.kind.clone(),
            session_id: self.session_id,
            subject_id: self.subject_id.clone(),
            release: self.release.clone(),
            environment: self.environment.clone(),
            platform: self.platform.clone(),
            sequence: self.sequence,
            // SDK drop reports are `health` events, which are never loaded through here.
            sdk_dropped: 0,
            fatal: self.fatal,
        }
    }
}

/// One primary-key read of the stored event. Numbers are taken only where the payload holds a
/// JSON number: a string in a metric's place is not a measurement.
pub async fn load_signal_event(tx: &mut Tx, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> Result<Option<SignalEvent>> {
    let row = sqlx::query(
        r#"
        SELECT kind, name, occurred_at, session_id, subject_id, operation_id, sequence, release, environment, platform, duration_ms, error_code,
               COALESCE(a -> 'critical' = 'true'::jsonb, false) AS critical,
               CASE WHEN jsonb_typeof(a -> 'route') = 'string' THEN a ->> 'route' END AS route,
               payload #>> '{span,kind}' AS span_kind,
               CASE WHEN jsonb_typeof(a -> 'start_type') = 'string' THEN a ->> 'start_type' END AS start_type,
               COALESCE(jsonb_typeof(a -> 'excluded') NOT IN ('null'), false) AS excluded,
               CASE WHEN jsonb_typeof(a #> '{lcp,value}') = 'number' THEN (a #>> '{lcp,value}')::double precision END AS lcp,
               CASE WHEN jsonb_typeof(a #> '{inp,value}') = 'number' THEN (a #>> '{inp,value}')::double precision END AS inp,
               CASE WHEN jsonb_typeof(a #> '{cls,value}') = 'number' THEN (a #>> '{cls,value}')::double precision END AS cls,
               CASE WHEN jsonb_typeof(a #> '{cold_start,value}') = 'number' THEN (a #>> '{cold_start,value}')::double precision END AS cold_start,
               CASE WHEN jsonb_typeof(a #> '{transition,value}') = 'number' THEN (a #>> '{transition,value}')::double precision END AS transition,
               (kind = 'crash' OR COALESCE((payload #>> '{exception,fatal}')::boolean, false)) AS fatal,
               CASE WHEN jsonb_typeof(a -> 'operation_event') = 'string' THEN a ->> 'operation_event' END AS operation_event,
               CASE WHEN jsonb_typeof(a -> 'operation_started_at') = 'string' THEN left(a ->> 'operation_started_at', 40) END AS operation_started_at
        FROM (SELECT e.*, COALESCE(e.payload -> 'attributes', '{}'::jsonb) AS a
              FROM events e WHERE e.received_at = $3 AND e.project_id = $1 AND e.event_id = $2) s
        "#,
    )
    .bind(project_id)
    .bind(event_id)
    .bind(received_at)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| SignalEvent {
        kind: r.get("kind"),
        name: r.get("name"),
        occurred_at: r.get("occurred_at"),
        session_id: r.get("session_id"),
        subject_id: r.get("subject_id"),
        operation_id: r.get("operation_id"),
        sequence: r.get("sequence"),
        release: r.get("release"),
        environment: r.get("environment"),
        platform: r.get("platform"),
        duration_ms: r.get("duration_ms"),
        error_code: r.get("error_code"),
        critical: r.get("critical"),
        route: r.get("route"),
        span_kind: r.get("span_kind"),
        start_type: r.get("start_type"),
        excluded: r.get("excluded"),
        lcp: r.get("lcp"),
        inp: r.get("inp"),
        cls: r.get("cls"),
        cold_start: r.get("cold_start"),
        transition: r.get("transition"),
        fatal: r.get("fatal"),
        operation_event: r.get("operation_event"),
        operation_started_at: r
            .get::<Option<String>, _>("operation_started_at")
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|t| t.with_timezone(&Utc)),
    }))
}

/// Event kinds the flow and performance rollups read. Every other kind costs nothing here.
pub fn feeds_signals(kind: &str) -> bool {
    matches!(kind, "domain" | "span" | "navigation")
}

/// Folds one stored event (see [`load_signal_event`]) into the flow and performance rollups.
/// The caller guarantees "once per event" (the timeline ledger). Runs and their per-actor
/// counters are written here, in the caller's transaction; what the event changes in the hour
/// buckets is returned, for the caller to write (last) or to fold with other events' changes
/// and write later ([`fold::RollupFold`]). Empty: no rollup a verdict reads has changed.
pub async fn record(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>, ev: &SignalEvent) -> Result<Vec<RollupDelta>> {
    match ev.kind.as_str() {
        "domain" => flow_event(tx, tenant_id, project_id, event_id, received_at, ev).await,
        "span" | "navigation" => Ok(perf_deltas(tenant_id, project_id, ev, hour_floor(received_at)).into_iter().map(RollupDelta::Perf).collect()),
        _ => Ok(Vec::new()),
    }
}

// ---------------------------------------------------------------------------------------------
// Flow runs
// ---------------------------------------------------------------------------------------------

struct RunRow {
    flow: Option<String>,
    environment: String,
    release: String,
    session_id: Option<Uuid>,
    subject_id: Option<String>,
    critical: bool,
    outcome: Outcome,
    counted: bool,
    start_seen: bool,
    late: bool,
    error_code: Option<String>,
    duration_ms: Option<f64>,
    started_at: Option<DateTime<Utc>>,
    received_at: DateTime<Utc>,
    bucket_at: Option<DateTime<Utc>>,
    deadline_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    last_step: Option<String>,
    last_step_at: Option<DateTime<Utc>>,
    start_event_id: Option<Uuid>,
    result_event_id: Option<Uuid>,
    pending: Vec<PendingResult>,
    /// An event of the run carried the SDK's marker: its unmarked events are steps.
    marked: bool,
}

/// A result-shaped event of a run that is counted under ANOTHER flow and whose `.started` has
/// not been seen: either a step named like a result or the operation's own result — only the
/// start can say. Kept on the run until it does.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PendingResult {
    flow: String,
    /// `completed` | `failed` | `cancelled`
    phase: String,
    occurred_at: DateTime<Utc>,
    duration_ms: Option<f64>,
    error_code: Option<String>,
    event_id: Uuid,
}

/// An operation with more result-shaped steps than this before its start is processed keeps the first ones.
const MAX_PENDING_RESULTS: usize = 4;

const RUN_COLUMNS: &str = "r.flow, r.environment, r.release, r.session_id, r.subject_id, r.critical, r.outcome, r.counted, r.start_seen, r.late,
                           r.error_code, r.duration_ms, r.started_at, r.received_at, r.bucket_at, r.deadline_at, r.finished_at,
                           r.last_step, r.last_step_at, r.start_event_id, r.result_event_id, r.pending_results, r.marked";

fn read_run(r: &sqlx::postgres::PgRow) -> RunRow {
    RunRow {
        flow: r.get("flow"),
        environment: r.get("environment"),
        release: r.get("release"),
        session_id: r.get("session_id"),
        subject_id: r.get("subject_id"),
        critical: r.get("critical"),
        outcome: Outcome::parse(r.get::<&str, _>("outcome")).unwrap_or(Outcome::Open),
        counted: r.get("counted"),
        start_seen: r.get("start_seen"),
        late: r.get("late"),
        error_code: r.get("error_code"),
        duration_ms: r.get("duration_ms"),
        started_at: r.get("started_at"),
        received_at: r.get("received_at"),
        bucket_at: r.get("bucket_at"),
        deadline_at: r.get("deadline_at"),
        finished_at: r.get("finished_at"),
        last_step: r.get("last_step"),
        last_step_at: r.get("last_step_at"),
        start_event_id: r.get("start_event_id"),
        result_event_id: r.get("result_event_id"),
        pending: serde_json::from_value(r.get::<Value, _>("pending_results")).unwrap_or_default(),
        marked: r.get("marked"),
    }
}

/// One run: an operation id on one platform.
struct RunKey<'a> {
    tenant_id: Uuid,
    project_id: Uuid,
    operation_id: Uuid,
    platform: &'a str,
}

/// What one transition adds to (or takes from) the run's actors and bucket.
struct Change {
    delta: Delta,
    /// Error code of a failed run entering (+1) or leaving (−1) the bucket.
    failed_code: Option<(String, i64)>,
    /// Duration (ms) of a completed run entering (+1) or leaving (−1) the bucket.
    duration: Option<(f64, i64)>,
}

/// A step inside an operation (`op.track`): remembered as where the run last was. One statement.
async fn step_event(tx: &mut Tx, key: &RunKey<'_>, name: &str, ev: &SignalEvent, received_at: DateTime<Utc>) -> Result<Vec<RollupDelta>> {
    sqlx::query(
        "INSERT INTO flow_runs AS r (tenant_id, project_id, operation_id, platform, received_at, last_step, last_step_at, last_step_seq, steps)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 1)
         ON CONFLICT (project_id, operation_id, platform) DO UPDATE SET
           steps = r.steps + 1, updated_at = clock_timestamp(),
           last_step = CASE WHEN r.last_step_at IS NULL OR (EXCLUDED.last_step_at, COALESCE(EXCLUDED.last_step_seq, -1)) >= (r.last_step_at, COALESCE(r.last_step_seq, -1))
                            THEN EXCLUDED.last_step ELSE r.last_step END,
           last_step_seq = CASE WHEN r.last_step_at IS NULL OR (EXCLUDED.last_step_at, COALESCE(EXCLUDED.last_step_seq, -1)) >= (r.last_step_at, COALESCE(r.last_step_seq, -1))
                                THEN EXCLUDED.last_step_seq ELSE r.last_step_seq END,
           last_step_at = GREATEST(r.last_step_at, EXCLUDED.last_step_at)",
    )
    .bind(key.tenant_id)
    .bind(key.project_id)
    .bind(key.operation_id)
    .bind(key.platform)
    .bind(received_at)
    .bind(clip(name, MAX_KEY_CHARS))
    .bind(ev.occurred_at)
    .bind(ev.sequence)
    .execute(&mut **tx)
    .await?;
    Ok(Vec::new())
}

/// Registers a flow on first sight. False when the project is at its limit: the event is
/// counted on the overflow row and the flow is not tracked.
async fn register_flow(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, name: &str, critical: bool, at: DateTime<Utc>) -> Result<bool> {
    let inserted = sqlx::query(
        "INSERT INTO flows (tenant_id, project_id, name, critical, first_seen_at, last_seen_at)
         SELECT $1, $2, $3, $4, $5, $5 WHERE (SELECT count(*) FROM flows WHERE project_id = $2 AND name <> '') < $6
         ON CONFLICT (project_id, name) DO NOTHING",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(name)
    .bind(critical)
    .bind(at)
    .bind(MAX_FLOWS_PER_PROJECT)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if inserted == 1 {
        return Ok(true);
    }
    // Registered by a concurrent event, or over the limit.
    let exists: bool =
        sqlx::query("SELECT EXISTS (SELECT 1 FROM flows WHERE project_id = $1 AND name = $2)").bind(project_id).bind(name).fetch_one(&mut **tx).await?.get(0);
    if !exists {
        sqlx::query(
            "INSERT INTO flows AS f (tenant_id, project_id, name, overflow_events, first_seen_at, last_seen_at) VALUES ($1, $2, '', 1, $3, $3)
             ON CONFLICT (project_id, name) DO UPDATE SET overflow_events = f.overflow_events + 1, last_seen_at = GREATEST(f.last_seen_at, EXCLUDED.last_seen_at)",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(at)
        .execute(&mut **tx)
        .await?;
    }
    Ok(exists)
}

/// Counter changes of one actor (a session or a subject) in one release scope and flow.
#[derive(Debug, Clone, PartialEq)]
struct ActorDelta {
    environment: String,
    platform: String,
    release: String,
    flow: String,
    /// `session` | `subject`
    kind: &'static str,
    actor: String,
    delta: Delta,
    at: DateTime<Utc>,
}

/// What an actor delta did to the DISTINCT counts: +1 when the actor reached an outcome for
/// the first time in the scope, −1 when its last run of that outcome was taken back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Distinct {
    started: i64,
    settled: i64,
    completed: i64,
    failed: i64,
    cancelled: i64,
    abandoned: i64,
}

impl Distinct {
    fn add(&mut self, o: Distinct) {
        self.started += o.started;
        self.settled += o.settled;
        self.completed += o.completed;
        self.failed += o.failed;
        self.cancelled += o.cancelled;
        self.abandoned += o.abandoned;
    }
}

fn crossing(old: i64, new: i64) -> i64 {
    i64::from(old <= 0 && new > 0) - i64::from(old > 0 && new <= 0)
}

/// Applies actor deltas in key order (one statement) and returns, per row of the sorted input,
/// what changed in the distinct counts. `rows` must hold each actor key at most once.
async fn apply_actor_deltas(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, rows: &mut [ActorDelta]) -> Result<Vec<Distinct>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    rows.sort_by(|a, b| {
        (&a.environment, &a.platform, &a.release, &a.flow, a.kind, &a.actor).cmp(&(&b.environment, &b.platform, &b.release, &b.flow, b.kind, &b.actor))
    });
    let text = |f: fn(&ActorDelta) -> &str| rows.iter().map(|r| f(r).to_string()).collect::<Vec<_>>();
    let num = |f: fn(&Delta) -> i32| rows.iter().map(|r| f(&r.delta)).collect::<Vec<i32>>();
    let returned = sqlx::query(
        r#"
        INSERT INTO flow_actors AS a (tenant_id, project_id, environment, platform, release, flow, kind, actor,
                                      started, completed, failed, cancelled, abandoned, last_seen_at)
        SELECT $1, $2, t.environment, t.platform, t.release, t.flow, t.kind, t.actor, t.started, t.completed, t.failed, t.cancelled, t.abandoned, t.at
        FROM unnest($3::text[], $4::text[], $5::text[], $6::text[], $7::text[], $8::text[],
                    $9::int[], $10::int[], $11::int[], $12::int[], $13::int[], $14::timestamptz[])
             WITH ORDINALITY AS t(environment, platform, release, flow, kind, actor, started, completed, failed, cancelled, abandoned, at, n)
        ORDER BY t.n
        ON CONFLICT (project_id, environment, platform, release, flow, kind, actor) DO UPDATE SET
          started = a.started + EXCLUDED.started, completed = a.completed + EXCLUDED.completed, failed = a.failed + EXCLUDED.failed,
          cancelled = a.cancelled + EXCLUDED.cancelled, abandoned = a.abandoned + EXCLUDED.abandoned,
          last_seen_at = GREATEST(a.last_seen_at, EXCLUDED.last_seen_at)
        RETURNING a.environment, a.platform, a.release, a.flow, a.kind, a.actor, a.started, a.completed, a.failed, a.cancelled, a.abandoned
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(text(|r| &r.environment))
    .bind(text(|r| &r.platform))
    .bind(text(|r| &r.release))
    .bind(text(|r| &r.flow))
    .bind(rows.iter().map(|r| r.kind.to_string()).collect::<Vec<_>>())
    .bind(text(|r| &r.actor))
    .bind(num(|d| d.started))
    .bind(num(|d| d.completed))
    .bind(num(|d| d.failed))
    .bind(num(|d| d.cancelled))
    .bind(num(|d| d.abandoned))
    .bind(rows.iter().map(|r| r.at).collect::<Vec<_>>())
    .fetch_all(&mut **tx)
    .await?;
    type Key = (String, String, String, String, String, String);
    let mut now: BTreeMap<Key, [i64; 5]> = BTreeMap::new();
    for r in &returned {
        let counts = ["started", "completed", "failed", "cancelled", "abandoned"].map(|c| i64::from(r.get::<i32, _>(c)));
        now.insert((r.get("environment"), r.get("platform"), r.get("release"), r.get("flow"), r.get("kind"), r.get("actor")), counts);
    }
    Ok(rows
        .iter()
        .map(|row| {
            let key = (row.environment.clone(), row.platform.clone(), row.release.clone(), row.flow.clone(), row.kind.to_string(), row.actor.clone());
            let Some(new) = now.get(&key) else { return Distinct::default() };
            let d = [row.delta.started, row.delta.completed, row.delta.failed, row.delta.cancelled, row.delta.abandoned].map(i64::from);
            distinct_change(std::array::from_fn(|i| new[i] - d[i]), *new)
        })
        .collect())
}

/// `[started, completed, failed, cancelled, abandoned]` of one actor before and after a write.
fn distinct_change(old: [i64; 5], new: [i64; 5]) -> Distinct {
    let settled = |c: &[i64; 5]| c[1].max(0) + c[2].max(0) + c[3].max(0) + c[4].max(0);
    Distinct {
        started: crossing(old[0], new[0]),
        settled: crossing(settled(&old), settled(&new)),
        completed: crossing(old[1], new[1]),
        failed: crossing(old[2], new[2]),
        cancelled: crossing(old[3], new[3]),
        abandoned: crossing(old[4], new[4]),
    }
}

/// Counter changes of one hour bucket. Pure addition: changes of one bucket fold into one in
/// any order (`absorb`), which is what lets the worker keep them in memory between writes.
#[derive(Debug, Clone, PartialEq)]
pub struct BucketDelta {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub environment: String,
    pub platform: String,
    pub release: String,
    pub flow: String,
    pub bucket_at: DateTime<Utc>,
    runs: Delta,
    sessions: Distinct,
    subjects: Distinct,
    /// Error code → failed runs entering (+) or leaving (−) the bucket.
    failed_codes: BTreeMap<String, i64>,
    /// Histogram bucket → completed runs entering (+) or leaving (−) the bucket, and their sum.
    duration_hist: BTreeMap<u16, i64>,
    duration_sum_ms: f64,
}

impl BucketDelta {
    fn new(tenant_id: Uuid, project_id: Uuid, environment: &str, platform: &str, release: &str, flow: &str, bucket_at: DateTime<Utc>) -> Self {
        BucketDelta {
            tenant_id,
            project_id,
            environment: environment.to_string(),
            platform: platform.to_string(),
            release: release.to_string(),
            flow: flow.to_string(),
            bucket_at,
            runs: Delta::default(),
            sessions: Distinct::default(),
            subjects: Distinct::default(),
            failed_codes: BTreeMap::new(),
            duration_hist: BTreeMap::new(),
            duration_sum_ms: 0.0,
        }
    }

    fn with_code(mut self, code: Option<(String, i64)>) -> Self {
        if let Some((code, n)) = code {
            *self.failed_codes.entry(code).or_insert(0) += n;
        }
        self
    }

    fn with_duration(mut self, duration: Option<(f64, i64)>) -> Self {
        if let Some((ms, n)) = duration {
            *self.duration_hist.entry(flow::bucket_of(ms)).or_insert(0) += n;
            self.duration_sum_ms += ms * n as f64;
        }
        self
    }

    /// Folds a later (or earlier) change of the same bucket into this one.
    pub fn absorb(&mut self, other: &BucketDelta) {
        let (a, b) = (&mut self.runs, &other.runs);
        a.started += b.started;
        a.completed += b.completed;
        a.failed += b.failed;
        a.cancelled += b.cancelled;
        a.abandoned += b.abandoned;
        a.implied += b.implied;
        a.late += b.late;
        self.sessions.add(other.sessions);
        self.subjects.add(other.subjects);
        for (code, n) in &other.failed_codes {
            *self.failed_codes.entry(code.clone()).or_insert(0) += n;
        }
        for (bucket, n) in &other.duration_hist {
            *self.duration_hist.entry(*bucket).or_insert(0) += n;
        }
        self.duration_sum_ms += other.duration_sum_ms;
    }

    /// Whether writing this changes nothing (a change and its take-back folded together).
    pub fn is_zero(&self) -> bool {
        self.runs.is_zero()
            && self.sessions == Distinct::default()
            && self.subjects == Distinct::default()
            && self.failed_codes.values().all(|n| *n == 0)
            && self.duration_hist.values().all(|n| *n == 0)
    }
}

fn counters_json<K: ToString>(m: &BTreeMap<K, i64>) -> Value {
    Value::Object(m.iter().filter(|(_, n)| **n != 0).map(|(k, n)| (k.to_string(), Value::from(*n))).collect())
}

type PgQuery = sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments>;

/// Parameters $1..$30: the bucket's key, then its deltas. Signed addition, never clamped: a
/// take-back folded in another worker process can reach the row before the addition it takes
/// back, and only exact addition gives the same row in every order.
const BUCKET_UPDATE: &str = r#"
    UPDATE flow_buckets SET
      started = started + $7, completed = completed + $8, failed = failed + $9, cancelled = cancelled + $10, abandoned = abandoned + $11,
      implied_starts = implied_starts + $12, late_results = late_results + $13,
      sessions_started = sessions_started + $14, sessions_settled = sessions_settled + $15, sessions_completed = sessions_completed + $16,
      sessions_failed = sessions_failed + $17, sessions_cancelled = sessions_cancelled + $18, sessions_abandoned = sessions_abandoned + $19,
      subjects_started = subjects_started + $20, subjects_settled = subjects_settled + $21, subjects_completed = subjects_completed + $22,
      subjects_failed = subjects_failed + $23, subjects_cancelled = subjects_cancelled + $24, subjects_abandoned = subjects_abandoned + $25,
      failed_codes = argus_counter_merge(failed_codes, $26::jsonb, $29::int),
      duration_hist = argus_counter_merge(duration_hist, $27::jsonb, $30::int),
      duration_sum_ms = duration_sum_ms + $28
    WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND flow = $5 AND bucket_at = $6"#;

fn bind_bucket(q: PgQuery, d: &BucketDelta) -> PgQuery {
    q.bind(d.project_id)
        .bind(d.environment.clone())
        .bind(d.platform.clone())
        .bind(d.release.clone())
        .bind(d.flow.clone())
        .bind(d.bucket_at)
        .bind(i64::from(d.runs.started))
        .bind(i64::from(d.runs.completed))
        .bind(i64::from(d.runs.failed))
        .bind(i64::from(d.runs.cancelled))
        .bind(i64::from(d.runs.abandoned))
        .bind(i64::from(d.runs.implied))
        .bind(i64::from(d.runs.late))
        .bind(d.sessions.started)
        .bind(d.sessions.settled)
        .bind(d.sessions.completed)
        .bind(d.sessions.failed)
        .bind(d.sessions.cancelled)
        .bind(d.sessions.abandoned)
        .bind(d.subjects.started)
        .bind(d.subjects.settled)
        .bind(d.subjects.completed)
        .bind(d.subjects.failed)
        .bind(d.subjects.cancelled)
        .bind(d.subjects.abandoned)
        .bind(counters_json(&d.failed_codes))
        .bind(counters_json(&d.duration_hist))
        .bind(d.duration_sum_ms)
        .bind(MAX_FAILED_CODES)
        .bind(MAX_HIST_KEYS)
}

/// The first run of a flow in an hour creates its bucket.
async fn create_bucket(tx: &mut Tx, d: &BucketDelta) -> Result<()> {
    sqlx::query(
        "INSERT INTO flow_buckets (tenant_id, project_id, environment, platform, release, flow, bucket_at) VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT DO NOTHING",
    )
    .bind(d.tenant_id)
    .bind(d.project_id)
    .bind(&d.environment)
    .bind(&d.platform)
    .bind(&d.release)
    .bind(&d.flow)
    .bind(d.bucket_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// One statement when the bucket exists (every write of an hour but the first).
async fn apply_bucket_delta(tx: &mut Tx, d: &BucketDelta) -> Result<()> {
    if d.is_zero() {
        return Ok(());
    }
    for attempt in 0..2 {
        if bind_bucket(sqlx::query(BUCKET_UPDATE), d).execute(&mut **tx).await?.rows_affected() == 1 || attempt == 1 {
            break;
        }
        create_bucket(tx, d).await?;
    }
    Ok(())
}

/// Samples of one performance key (signal × release scope × hour × route / screen).
#[derive(Debug, Clone, PartialEq)]
pub struct PerfDelta {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub signal: Signal,
    pub environment: String,
    pub platform: String,
    pub release: String,
    pub bucket_at: DateTime<Utc>,
    pub key: String,
    samples: i64,
    sum: f64,
    hist: BTreeMap<u16, i64>,
}

impl PerfDelta {
    pub fn absorb(&mut self, other: &PerfDelta) {
        self.samples += other.samples;
        self.sum += other.sum;
        for (bucket, n) in &other.hist {
            *self.hist.entry(*bucket).or_insert(0) += n;
        }
    }
}

/// A change of one rollup row, as the worker folds and writes it.
#[derive(Debug, Clone, PartialEq)]
pub enum RollupDelta {
    Flow(BucketDelta),
    Perf(PerfDelta),
}

/// The row a [`RollupDelta`] changes. Ordered the way rows are taken: flow buckets, then
/// performance buckets, each in key order.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RollupKey {
    Flow {
        tenant_id: Uuid,
        project_id: Uuid,
        environment: String,
        platform: String,
        release: String,
        flow: String,
        bucket_at: DateTime<Utc>,
    },
    Perf {
        tenant_id: Uuid,
        project_id: Uuid,
        signal: &'static str,
        environment: String,
        platform: String,
        release: String,
        bucket_at: DateTime<Utc>,
        key: String,
    },
}

impl RollupKey {
    pub fn tenant_id(&self) -> Uuid {
        match self {
            RollupKey::Flow { tenant_id, .. } | RollupKey::Perf { tenant_id, .. } => *tenant_id,
        }
    }
}

impl RollupDelta {
    pub fn key(&self) -> RollupKey {
        match self {
            RollupDelta::Flow(d) => RollupKey::Flow {
                tenant_id: d.tenant_id,
                project_id: d.project_id,
                environment: d.environment.clone(),
                platform: d.platform.clone(),
                release: d.release.clone(),
                flow: d.flow.clone(),
                bucket_at: d.bucket_at,
            },
            RollupDelta::Perf(d) => RollupKey::Perf {
                tenant_id: d.tenant_id,
                project_id: d.project_id,
                signal: d.signal.as_str(),
                environment: d.environment.clone(),
                platform: d.platform.clone(),
                release: d.release.clone(),
                bucket_at: d.bucket_at,
                key: d.key.clone(),
            },
        }
    }

    /// Folds another change of the same row into this one. False (nothing done) for another row.
    pub fn absorb(&mut self, other: &RollupDelta) -> bool {
        if self.key() != other.key() {
            return false;
        }
        match (self, other) {
            (RollupDelta::Flow(a), RollupDelta::Flow(b)) => a.absorb(b),
            (RollupDelta::Perf(a), RollupDelta::Perf(b)) => a.absorb(b),
            _ => return false,
        }
        true
    }

    /// Changes of the same row folded into one, in key order.
    pub fn fold(deltas: impl IntoIterator<Item = RollupDelta>) -> Vec<RollupDelta> {
        let mut by_key: BTreeMap<RollupKey, RollupDelta> = BTreeMap::new();
        for d in deltas {
            match by_key.entry(d.key()) {
                std::collections::btree_map::Entry::Occupied(mut e) => {
                    e.get_mut().absorb(&d);
                }
                std::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(d);
                }
            }
        }
        by_key.into_values().collect()
    }

    /// Runs this change counts as started (+) or takes back (−); for tests and logs.
    pub fn runs_started(&self) -> i64 {
        match self {
            RollupDelta::Flow(d) => i64::from(d.runs.started),
            RollupDelta::Perf(_) => 0,
        }
    }
}

/// Writes rollup changes, folded per row and in lock order (flow buckets after everything the
/// caller wrote, in key order; then performance buckets). The worker calls this as the last
/// write of an event's transaction for the rows that are due, and from its periodic flush.
pub async fn write_rollups(tx: &mut Tx, deltas: &[RollupDelta]) -> Result<()> {
    for d in RollupDelta::fold(deltas.iter().cloned()) {
        match &d {
            RollupDelta::Flow(b) => apply_bucket_delta(tx, b).await?,
            RollupDelta::Perf(p) => write_perf(tx, p).await?,
        }
    }
    Ok(())
}

/// What one transition of a counted run changes: writes its actors and returns the change of
/// its bucket, which the caller writes last.
async fn run_delta(tx: &mut Tx, key: &RunKey<'_>, run: &RunRow, change: Change, at: DateTime<Utc>) -> Result<Option<BucketDelta>> {
    let (tenant_id, project_id, platform) = (key.tenant_id, key.project_id, key.platform);
    let Change { delta, failed_code, duration } = change;
    let (Some(flow_name), Some(bucket_at)) = (run.flow.as_deref(), run.bucket_at) else { return Ok(None) };
    let mut bucket =
        BucketDelta::new(tenant_id, project_id, &run.environment, platform, &run.release, flow_name, bucket_at).with_code(failed_code).with_duration(duration);
    bucket.runs = delta;
    // Actors count runs per outcome; "implied" and "late" are facts about the run only.
    let counted = Delta { implied: 0, late: 0, ..delta };
    if !counted.is_zero() {
        let actor = |kind: &'static str, actor: String| ActorDelta {
            environment: run.environment.clone(),
            platform: platform.to_string(),
            release: run.release.clone(),
            flow: flow_name.to_string(),
            kind,
            actor,
            delta: counted,
            at,
        };
        let mut actors: Vec<ActorDelta> = Vec::with_capacity(2);
        actors.extend(run.session_id.map(|s| actor("session", s.to_string())));
        actors.extend(run.subject_id.clone().map(|s| actor("subject", s)));
        let changes = apply_actor_deltas(tx, tenant_id, project_id, &mut actors).await?;
        for (row, change) in actors.iter().zip(changes) {
            if row.kind == "session" { bucket.sessions = change } else { bucket.subjects = change }
        }
    }
    Ok(Some(bucket))
}

/// The run's columns as `SET` assignments, parameters from `$first` on (22 of them), with
/// `WHERE` on the project (`$1`), the operation (the last parameter) and the platform (`$platform`).
fn run_update_sql(first: usize, platform: usize) -> String {
    let p = |i: usize| format!("${}", first + i);
    format!(
        "UPDATE flow_runs SET flow = {}, environment = {}, release = {}, session_id = {}, subject_id = {}, critical = {}, outcome = {},
                counted = {}, start_seen = {}, late = {}, error_code = {}, duration_ms = {}, started_at = {}, bucket_at = {},
                deadline_at = {}, finished_at = {}, start_event_id = {}, result_event_id = {}, last_step = {}, last_step_at = {},
                pending_results = {}, marked = {}, updated_at = clock_timestamp()
         WHERE project_id = $1 AND operation_id = {} AND platform = ${platform}",
        p(0),
        p(1),
        p(2),
        p(3),
        p(4),
        p(5),
        p(6),
        p(7),
        p(8),
        p(9),
        p(10),
        p(11),
        p(12),
        p(13),
        p(14),
        p(15),
        p(16),
        p(17),
        p(18),
        p(19),
        p(20),
        p(21),
        p(22)
    )
}

fn bind_run(q: PgQuery, operation_id: Uuid, run: &RunRow) -> Result<PgQuery> {
    Ok(q.bind(run.flow.clone())
        .bind(run.environment.clone())
        .bind(run.release.clone())
        .bind(run.session_id)
        .bind(run.subject_id.clone())
        .bind(run.critical)
        .bind(run.outcome.as_str())
        .bind(run.counted)
        .bind(run.start_seen)
        .bind(run.late)
        .bind(run.error_code.clone())
        .bind(run.duration_ms)
        .bind(run.started_at)
        .bind(run.bucket_at)
        .bind(run.deadline_at)
        .bind(run.finished_at)
        .bind(run.start_event_id)
        .bind(run.result_event_id)
        .bind(run.last_step.clone())
        .bind(run.last_step_at)
        .bind(serde_json::to_value(&run.pending)?)
        .bind(run.marked)
        .bind(operation_id))
}

async fn write_run(tx: &mut Tx, key: &RunKey<'_>, run: &RunRow) -> Result<()> {
    // $1 project, $2 platform, $3.. the run.
    let q = sqlx::query(sqlx::AssertSqlSafe(run_update_sql(3, 2))).bind(key.project_id).bind(key.platform.to_string());
    bind_run(q, key.operation_id, run)?.execute(&mut **tx).await?;
    Ok(())
}

fn valid_duration(d: Option<f64>) -> Option<f64> {
    d.filter(|d| d.is_finite() && *d >= 0.0)
}

/// One start or result of a run, as an event reported it.
struct Fact<'a> {
    flow: &'a str,
    phase: Phase,
    occurred_at: DateTime<Utc>,
    duration_ms: Option<f64>,
    error_code: Option<String>,
    event_id: Uuid,
}

/// Who and where, from the event being processed.
struct Origin<'a> {
    key: &'a RunKey<'a>,
    ev: &'a SignalEvent,
    received_at: DateTime<Utc>,
    /// The flow's timeout setting and derived timeout, seconds.
    timeout: (Option<i64>, Option<i64>),
}

/// Applies one fact to a locked run: the state machine, the run's fields and its actors.
/// Returns whether the run row changed, and the change of its bucket if there is one. The
/// caller writes both.
async fn apply_fact(tx: &mut Tx, o: &Origin<'_>, run: &mut RunRow, fact: &Fact<'_>) -> Result<(bool, Option<BucketDelta>)> {
    let before = Run { counted: run.counted, start_seen: run.start_seen, outcome: run.outcome };
    let input = match fact.phase {
        Phase::Started => Input::Start,
        Phase::Completed => Input::Result(Outcome::Completed),
        Phase::Failed => Input::Result(Outcome::Failed),
        Phase::Cancelled => Input::Result(Outcome::Cancelled),
    };
    let (after, delta) = flow::transition(before, input);
    let mut changed = false;
    if !before.counted && after.counted {
        // The first counted event places the run: its release scope, who ran it, its hour.
        run.flow = Some(fact.flow.to_string());
        run.environment = o.ev.environment.clone().unwrap_or_default();
        run.release = o.ev.release.clone().unwrap_or_default();
        run.session_id = o.ev.session_id;
        run.subject_id = o.ev.subject_id.clone();
        run.bucket_at = Some(hour_floor(run.received_at));
        changed = true;
    }
    if fact.phase == Phase::Started && !before.start_seen {
        run.started_at = Some(fact.occurred_at);
        run.start_event_id = Some(fact.event_id);
        // Display only: a run counted by its result has no actor rows for ids it did not carry.
        run.session_id = run.session_id.or(o.ev.session_id);
        run.subject_id = run.subject_id.clone().or_else(|| o.ev.subject_id.clone());
        changed = true;
    }
    if o.ev.critical && !run.critical {
        run.critical = true;
        changed = true;
    }
    let duration = valid_duration(fact.duration_ms);
    if after.outcome != before.outcome {
        run.error_code = fact.error_code.as_deref().map(|c| clip(c, 100));
        run.duration_ms = duration;
        run.finished_at = Some(fact.occurred_at);
        run.result_event_id = Some(fact.event_id);
        run.late = delta.late > 0;
        run.deadline_at = None;
        if run.started_at.is_none() {
            // The SDK's own start time when the result carries it (its start event may never
            // arrive); else derived from the duration.
            run.started_at =
                o.ev.operation_started_at
                    .filter(|t| *t <= fact.occurred_at)
                    .or_else(|| Some(fact.occurred_at - Duration::milliseconds(duration.unwrap_or(0.0).min(86_400_000.0) as i64)));
        }
        changed = true;
    }
    run.counted = after.counted;
    run.start_seen = after.start_seen;
    run.outcome = after.outcome;
    if run.counted && run.outcome == Outcome::Open && run.deadline_at.is_none() {
        // Server clock: the result has `timeout` from the moment the server knew of the start.
        let (timeout, _) = flow::effective_timeout(o.timeout.0, o.timeout.1);
        run.deadline_at = Some(o.received_at + Duration::seconds(timeout));
        changed = true;
    }
    if delta.is_zero() {
        return Ok((changed, None));
    }
    let failed_code = (delta.failed == 1).then(|| (run.error_code.clone().unwrap_or_default(), 1));
    let completed_in = (delta.completed == 1).then_some(duration).flatten().map(|d| (d, 1));
    let bucket = run_delta(tx, o.key, run, Change { delta, failed_code, duration: completed_in }, o.received_at).await?;
    Ok((true, bucket))
}

/// A start or result event of an operation.
async fn flow_event(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>, ev: &SignalEvent) -> Result<Vec<RollupDelta>> {
    let (Some(operation_id), Some(name)) = (ev.operation_id, ev.name.as_deref()) else { return Ok(Vec::new()) };
    let platform = ev.platform.as_deref().unwrap_or("");
    let key = RunKey { tenant_id, project_id, operation_id, platform };
    let Some((flow_name, phase)) = flow::parse_event_name(name) else {
        return step_event(tx, &key, name, ev, received_at).await;
    };
    // Creates the run or locks it: two events of one run are applied one after the other.
    let sql = format!(
        "INSERT INTO flow_runs AS r (tenant_id, project_id, operation_id, platform, received_at) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (project_id, operation_id, platform) DO UPDATE SET operation_id = EXCLUDED.operation_id
         RETURNING {RUN_COLUMNS},
           (SELECT jsonb_build_object('timeout_secs', f.timeout_secs, 'derived_timeout_secs', f.derived_timeout_secs, 'critical', f.critical,
                                      'stale', f.last_seen_at < $5 - make_interval(secs => $7))
            FROM flows f WHERE f.project_id = $2 AND f.name = $6) AS registry"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(operation_id)
        .bind(platform)
        .bind(received_at)
        .bind(flow_name)
        .bind(REGISTRY_TOUCH_SECS as f64)
        .fetch_one(&mut **tx)
        .await?;
    let mut run = read_run(&row);
    let fact = Fact { flow: flow_name, phase, occurred_at: ev.occurred_at, duration_ms: ev.duration_ms, error_code: ev.error_code.clone(), event_id };

    // The SDK's marker (wire-v1 "Operations") says what the name cannot: this is the run's own
    // start or result. A marker that contradicts the name is not the SDK's and is ignored.
    let marked = matches!(
        (ev.operation_event.as_deref(), phase),
        (Some("start"), Phase::Started) | (Some("result"), Phase::Completed | Phase::Failed | Phase::Cancelled)
    );
    if !marked && run.marked {
        // The run comes from an SDK that marks its own events: an unmarked one is a step.
        return step_event(tx, &key, name, ev, received_at).await;
    }
    // The bucket of a run that had to be taken back (rare; see below).
    let mut taken_back: Option<BucketDelta> = None;
    let newly_marked = marked && !run.marked;
    if newly_marked {
        run.marked = true;
        // Everything the run was counted on so far came from unmarked events of an SDK that
        // marks: steps named like a result. Take that back, whatever flow it named, and the
        // results set aside are steps too.
        if run.counted && !run.start_seen {
            taken_back = take_back(tx, &key, &mut run, received_at).await?;
        }
        let pending = std::mem::take(&mut run.pending);
        remember_newest_step(&mut run, pending.iter());
    }
    if run.flow.as_deref().is_some_and(|f| f != flow_name) {
        if !(run.counted && !run.start_seen) {
            // Inside a run whose start named another flow, this is a step whatever its name ends in.
            return step_event(tx, &key, name, ev, received_at).await;
        }
        // The run is counted on an implied start under another flow, and its `.started` has not
        // arrived: a step named like a result (`payment.completed` inside `checkout`) and the
        // operation's own result cannot be told apart yet.
        if phase != Phase::Started {
            // Set aside until the start says which flow the run is.
            if run.pending.len() < MAX_PENDING_RESULTS {
                run.pending.push(PendingResult {
                    flow: flow_name.to_string(),
                    phase: phase_name(phase).to_string(),
                    occurred_at: ev.occurred_at,
                    duration_ms: ev.duration_ms,
                    error_code: ev.error_code.clone(),
                    event_id,
                });
                sqlx::query(
                    "UPDATE flow_runs SET pending_results = $4, updated_at = clock_timestamp() WHERE project_id = $1 AND operation_id = $2 AND platform = $3",
                )
                .bind(project_id)
                .bind(operation_id)
                .bind(platform)
                .bind(serde_json::to_value(&run.pending)?)
                .execute(&mut **tx)
                .await?;
            }
            return Ok(Vec::new());
        }
        // The start is authoritative: what was counted was a step. Take that run back.
        taken_back = take_back(tx, &key, &mut run, received_at).await?;
    }

    let registry: Option<Value> = row.get("registry");
    let timeout = match &registry {
        Some(r) => {
            if r["stale"] == true || (ev.critical && r["critical"] != true) {
                sqlx::query("UPDATE flows SET last_seen_at = GREATEST(last_seen_at, $3), critical = critical OR $4 WHERE project_id = $1 AND name = $2")
                    .bind(project_id)
                    .bind(flow_name)
                    .bind(received_at)
                    .bind(ev.critical)
                    .execute(&mut **tx)
                    .await?;
            }
            (r["timeout_secs"].as_i64(), r["derived_timeout_secs"].as_i64())
        }
        None => {
            if !register_flow(tx, tenant_id, project_id, flow_name, ev.critical, received_at).await? {
                // Not tracked. Do not leave the placeholder this event may have created; a run
                // that was just taken back stays, reset, with its steps.
                sqlx::query("DELETE FROM flow_runs WHERE project_id = $1 AND operation_id = $2 AND platform = $3 AND NOT counted AND steps = 0")
                    .bind(project_id)
                    .bind(operation_id)
                    .bind(platform)
                    .execute(&mut **tx)
                    .await?;
                // (An UPDATE: a placeholder deleted above stays deleted.)
                if taken_back.is_some() || newly_marked {
                    write_run(tx, &key, &run).await?;
                }
                return Ok(taken_back.map(RollupDelta::Flow).into_iter().collect());
            }
            (None, None)
        }
    };

    let origin = Origin { key: &key, ev, received_at, timeout };
    let (mut row_changed, mut bucket) = apply_fact(tx, &origin, &mut run, &fact).await?;
    if phase == Phase::Started {
        // The start names the flow: a result of this flow that was set aside is its result.
        let pending = std::mem::take(&mut run.pending);
        row_changed |= !pending.is_empty();
        // The others were steps: the newest one is where the run last was.
        remember_newest_step(&mut run, pending.iter().filter(|p| p.flow != flow_name));
        if let Some(p) = pending.iter().find(|p| p.flow == flow_name)
            && let Some(phase) = phase_of(&p.phase)
        {
            let late =
                Fact { flow: flow_name, phase, occurred_at: p.occurred_at, duration_ms: p.duration_ms, error_code: p.error_code.clone(), event_id: p.event_id };
            let (changed, more) = apply_fact(tx, &origin, &mut run, &late).await?;
            row_changed |= changed;
            // Same run, same bucket: one write.
            bucket = match (bucket, more) {
                (Some(mut first), Some(second)) => {
                    first.absorb(&second);
                    Some(first)
                }
                (first, second) => first.or(second),
            };
        }
    }
    if row_changed || newly_marked || taken_back.is_some() || bucket.is_some() {
        write_run(tx, &key, &run).await?;
    }
    // The bucket of the flow the run was taken back from, and its own: the caller writes them
    // (in key order, last) or folds them.
    Ok(taken_back.into_iter().chain(bucket).map(RollupDelta::Flow).collect())
}

/// Result-shaped events that turned out to be steps: the newest one is where the run last was,
/// unless a later step is known.
fn remember_newest_step<'a>(run: &mut RunRow, steps: impl Iterator<Item = &'a PendingResult>) {
    if let Some(step) = steps.max_by_key(|p| p.occurred_at)
        && run.last_step_at.is_none_or(|at| step.occurred_at >= at)
    {
        run.last_step = Some(clip(&format!("{}.{}", step.flow, step.phase), MAX_KEY_CHARS));
        run.last_step_at = Some(step.occurred_at);
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Started => "started",
        Phase::Completed => "completed",
        Phase::Failed => "failed",
        Phase::Cancelled => "cancelled",
    }
}

fn phase_of(name: &str) -> Option<Phase> {
    match name {
        "completed" => Some(Phase::Completed),
        "failed" => Some(Phase::Failed),
        "cancelled" => Some(Phase::Cancelled),
        _ => None,
    }
}

/// Removes a run that was counted on an implied start from the rollups and resets it; what it
/// was counted as becomes its last step. Its actors are written here; the change of its bucket
/// (the bucket of the OTHER flow) is returned for the caller to write with the buckets, last.
async fn take_back(tx: &mut Tx, key: &RunKey<'_>, run: &mut RunRow, at: DateTime<Utc>) -> Result<Option<BucketDelta>> {
    // `late` too: the bucket counted the late result of a run that is no run of this flow.
    let mut delta = Delta { started: -1, implied: -1, late: -i32::from(run.late), ..Default::default() };
    match run.outcome {
        Outcome::Completed => delta.completed = -1,
        Outcome::Failed => delta.failed = -1,
        Outcome::Cancelled => delta.cancelled = -1,
        Outcome::Abandoned => delta.abandoned = -1,
        Outcome::Open => {}
    }
    let failed_code = (run.outcome == Outcome::Failed).then(|| (run.error_code.clone().unwrap_or_default(), -1));
    let duration = (run.outcome == Outcome::Completed).then_some(run.duration_ms).flatten().map(|d| (d, -1));
    let bucket = run_delta(tx, key, run, Change { delta, failed_code, duration }, at).await?;
    let step = format!("{}.{}", run.flow.as_deref().unwrap_or_default(), run.outcome.as_str());
    if run.last_step_at.is_none() || run.finished_at >= run.last_step_at {
        run.last_step = Some(clip(&step, MAX_KEY_CHARS));
        run.last_step_at = run.finished_at.or(run.last_step_at);
    }
    run.flow = None;
    run.counted = false;
    run.outcome = Outcome::Open;
    run.late = false;
    run.error_code = None;
    run.duration_ms = None;
    run.started_at = None;
    run.bucket_at = None;
    run.deadline_at = None;
    run.finished_at = None;
    run.result_event_id = None;
    Ok(bucket)
}

// ---------------------------------------------------------------------------------------------
// Performance samples
// ---------------------------------------------------------------------------------------------

/// The measurements one event carries, as `(signal, key, value)`.
pub fn perf_samples(ev: &SignalEvent) -> Vec<(Signal, String, f64)> {
    let route = || ev.route.as_deref().filter(|r| !r.is_empty()).map(|r| clip(r, MAX_KEY_CHARS));
    let unknown = || "(unknown)".to_string();
    match (ev.kind.as_str(), ev.name.as_deref()) {
        // A request or a job as the backend handled it. Client and internal spans are parts of
        // something that is measured elsewhere.
        ("span", name) if matches!(ev.span_kind.as_deref(), Some("server" | "consumer")) => {
            let key = route().or_else(|| name.filter(|n| !n.is_empty()).map(|n| clip(n, MAX_KEY_CHARS)));
            key.zip(valid_duration(ev.duration_ms)).map(|(k, d)| vec![(Signal::SpanDuration, k, d)]).unwrap_or_default()
        }
        ("navigation", Some("web_vitals")) => {
            let key = route().unwrap_or_else(unknown);
            [(Signal::WebLcp, ev.lcp), (Signal::WebInp, ev.inp), (Signal::WebCls, ev.cls.map(|c| c * 1000.0))]
                .into_iter()
                .filter_map(|(s, v)| valid_duration(v).map(|v| (s, key.clone(), v)))
                .collect()
        }
        // Prewarmed, background and implausible starts carry no `cold_start`; `excluded` is checked anyway.
        ("navigation", Some("app_start")) if ev.start_type.as_deref() == Some("cold") && !ev.excluded => {
            valid_duration(ev.cold_start).map(|v| vec![(Signal::MobileColdStart, APP_KEY.to_string(), v)]).unwrap_or_default()
        }
        ("navigation", Some("screen_vitals")) => {
            valid_duration(ev.transition).map(|v| vec![(Signal::MobileTransition, route().unwrap_or_else(unknown), v)]).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

/// One sample per measurement of the event, each a change of its key's hour bucket.
fn perf_deltas(tenant_id: Uuid, project_id: Uuid, ev: &SignalEvent, bucket_at: DateTime<Utc>) -> Vec<PerfDelta> {
    perf_samples(ev)
        .into_iter()
        .map(|(signal, key, value)| PerfDelta {
            tenant_id,
            project_id,
            signal,
            environment: ev.environment.clone().unwrap_or_default(),
            platform: ev.platform.clone().unwrap_or_default(),
            release: ev.release.clone().unwrap_or_default(),
            bucket_at,
            key,
            samples: 1,
            sum: value,
            hist: BTreeMap::from([(flow::bucket_of(value), 1)]),
        })
        .collect()
}

/// One statement when the key's bucket exists.
async fn write_perf(tx: &mut Tx, d: &PerfDelta) -> Result<()> {
    if d.samples == 0 {
        return Ok(());
    }
    let hist = counters_json(&d.hist);
    let updated = sqlx::query(
        "UPDATE perf_buckets SET samples = samples + $8, sum = sum + $9, hist = argus_counter_merge(hist, $10::jsonb, $11::int)
         WHERE project_id = $1 AND signal = $2 AND environment = $3 AND platform = $4 AND release = $5 AND bucket_at = $6 AND key = $7",
    )
    .bind(d.project_id)
    .bind(d.signal.as_str())
    .bind(&d.environment)
    .bind(&d.platform)
    .bind(&d.release)
    .bind(d.bucket_at)
    .bind(&d.key)
    .bind(d.samples)
    .bind(d.sum)
    .bind(&hist)
    .bind(MAX_HIST_KEYS)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if updated == 1 {
        return Ok(());
    }
    // First samples of this key in the hour: routes are client strings, so the hour's key set is capped.
    let keys: i64 = sqlx::query(
        "SELECT count(*) FROM (SELECT 1 FROM perf_buckets
                               WHERE project_id = $1 AND signal = $2 AND environment = $3 AND platform = $4 AND release = $5 AND bucket_at = $6
                               LIMIT $7) s",
    )
    .bind(d.project_id)
    .bind(d.signal.as_str())
    .bind(&d.environment)
    .bind(&d.platform)
    .bind(&d.release)
    .bind(d.bucket_at)
    .bind(MAX_PERF_KEYS_PER_HOUR)
    .fetch_one(&mut **tx)
    .await?
    .get(0);
    let key = if keys >= MAX_PERF_KEYS_PER_HOUR { OTHER_KEY } else { d.key.as_str() };
    sqlx::query(
        "INSERT INTO perf_buckets AS b (tenant_id, project_id, signal, environment, platform, release, bucket_at, key, samples, sum, hist)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, argus_counter_merge('{}'::jsonb, $11::jsonb, $12::int))
         ON CONFLICT (project_id, signal, environment, platform, release, bucket_at, key) DO UPDATE SET
           samples = b.samples + EXCLUDED.samples, sum = b.sum + EXCLUDED.sum, hist = argus_counter_merge(b.hist, $11::jsonb, $12::int)",
    )
    .bind(d.tenant_id)
    .bind(d.project_id)
    .bind(d.signal.as_str())
    .bind(&d.environment)
    .bind(&d.platform)
    .bind(&d.release)
    .bind(d.bucket_at)
    .bind(key)
    .bind(d.samples)
    .bind(d.sum)
    .bind(&hist)
    .bind(MAX_HIST_KEYS)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A histogram from `(bucket, count)` rows as SQL returns them. Keys that are not bucket
/// numbers (a counter object that overflowed into `(other)`) are skipped.
pub(crate) fn histogram_from<'a>(rows: impl Iterator<Item = (&'a str, i64)>) -> Histogram {
    let mut h = Histogram::new();
    for (key, count) in rows {
        if let (Ok(bucket), true) = (key.parse::<u16>(), count > 0) {
            h.add(bucket, count as u64);
        }
    }
    h
}

// ---------------------------------------------------------------------------------------------
// Release traffic per hour (adoption)
// ---------------------------------------------------------------------------------------------

/// One more session of the release in the hour it was first seen. Called where the session is
/// counted for its release scope, so both move together.
pub async fn count_session_hour(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, at: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "INSERT INTO release_traffic AS t (tenant_id, project_id, environment, platform, bucket_at, release, sessions)
         VALUES ($1, $2, $3, $4, date_trunc('hour', $6::timestamptz AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', $5, 1)
         ON CONFLICT (project_id, environment, platform, bucket_at, release) DO UPDATE SET sessions = t.sessions + 1",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Stored telemetry events per release scope and hour, written with (and as rarely as) the
/// `release_scopes` traffic. `traffic` is already in lock order.
pub async fn add_event_traffic(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, traffic: &[&crate::ingest::ScopeTraffic]) -> Result<()> {
    if !traffic.iter().any(|t| t.events > 0) {
        return Ok(());
    }
    let text = |f: fn(&crate::ingest::ScopeTraffic) -> &str| traffic.iter().map(|t| f(t).to_string()).collect::<Vec<_>>();
    sqlx::query(
        r#"
        INSERT INTO release_traffic AS rt (tenant_id, project_id, environment, platform, bucket_at, release, events)
        SELECT $1, $2, t.environment, t.platform, date_trunc('hour', t.seen_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC', t.release, t.events
        FROM unnest($3::text[], $4::text[], $5::text[], $6::timestamptz[], $7::bigint[]) WITH ORDINALITY AS t(environment, platform, release, seen_at, events, n)
        WHERE t.events > 0
        ORDER BY t.n
        ON CONFLICT (project_id, environment, platform, bucket_at, release) DO UPDATE SET events = rt.events + EXCLUDED.events
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(text(|t| &t.environment))
    .bind(text(|t| &t.platform))
    .bind(text(|t| &t.release))
    .bind(traffic.iter().map(|t| t.last_seen_at).collect::<Vec<_>>())
    .bind(traffic.iter().map(|t| t.events).collect::<Vec<_>>())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Abandonment sweep
// ---------------------------------------------------------------------------------------------

/// A queued evaluation that has not started after this long is considered lost (see
/// `regressions::request_evaluation`).
const EVALUATION_LOST_AFTER_SECS: f64 = 900.0;

/// Queues a signal-only evaluation of a release that has left its 14-day observation window:
/// its error verdicts are frozen (docs/adr/0007), its flows and latencies are still watched.
/// Inside the window this matches nothing — `regressions::request_evaluation` covers it.
pub async fn request_evaluation_after_observation(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, delay_secs: f64) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE release_scopes SET eval_queued_at = now()
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4
           AND (eval_queued_at IS NULL OR eval_queued_at < now() - make_interval(secs => $6))
           AND first_seen_at <= now() - make_interval(days => $5)",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(argus_domain::regression::OBSERVATION_DAYS as i32)
    .bind(EVALUATION_LOST_AFTER_SECS + delay_secs.max(0.0))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(false);
    }
    let payload = serde_json::json!({ "environment": scope.environment, "platform": scope.platform, "release": scope.release, "signals_only": true });
    let run_at = Utc::now() + Duration::milliseconds((delay_secs.max(0.0) * 1000.0) as i64);
    jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_EVALUATE_RELEASE, payload, Some(run_at)).await?;
    Ok(true)
}

/// Marks up to one batch of overdue open runs abandoned. Returns how many.
///
/// Many runs in one transaction: all run rows first (claimed with SKIP LOCKED), then all actor
/// rows in key order, then all bucket rows in key order — never an actor after a bucket, so
/// this cannot deadlock with the per-event path, which takes one actor pair and then one bucket.
async fn sweep_batch(tx: &mut Tx, tenant_id: Uuid, now: DateTime<Utc>) -> Result<(usize, Vec<SweptScope>)> {
    let due = sqlx::query(
        "SELECT project_id, operation_id, platform, flow, environment, release, session_id, subject_id, bucket_at, deadline_at
         FROM flow_runs
         WHERE tenant_id = $1 AND outcome = 'open' AND counted AND deadline_at <= $2
         ORDER BY deadline_at LIMIT $3 FOR UPDATE SKIP LOCKED",
    )
    .bind(tenant_id)
    .bind(now)
    .bind(SWEEP_BATCH)
    .fetch_all(&mut **tx)
    .await?;
    if due.is_empty() {
        return Ok((0, Vec::new()));
    }
    sqlx::query(
        "UPDATE flow_runs r SET outcome = 'abandoned', finished_at = r.deadline_at, updated_at = clock_timestamp()
         FROM unnest($1::uuid[], $2::uuid[], $3::text[]) AS u(project_id, operation_id, platform)
         WHERE r.project_id = u.project_id AND r.operation_id = u.operation_id AND r.platform = u.platform",
    )
    .bind(due.iter().map(|r| r.get::<Uuid, _>("project_id")).collect::<Vec<_>>())
    .bind(due.iter().map(|r| r.get::<Uuid, _>("operation_id")).collect::<Vec<_>>())
    .bind(due.iter().map(|r| r.get::<String, _>("platform")).collect::<Vec<_>>())
    .execute(&mut **tx)
    .await?;

    type BucketKey = (String, String, String, String, DateTime<Utc>);
    type ActorKey = (String, String, String, String, &'static str, String);
    /// Runs per bucket, and runs per actor with the bucket of the actor's first run.
    type Touched = (BTreeMap<BucketKey, i32>, BTreeMap<ActorKey, (i32, BucketKey)>);
    let abandoned = Delta { abandoned: 1, ..Default::default() };
    // Per project: runs per bucket, and runs per actor with the bucket of the actor's first run.
    let mut projects: BTreeMap<Uuid, Touched> = BTreeMap::new();
    for r in &due {
        let (Some(flow_name), Some(bucket_at)) = (r.get::<Option<String>, _>("flow"), r.get::<Option<DateTime<Utc>>, _>("bucket_at")) else { continue };
        let (environment, platform, release): (String, String, String) = (r.get("environment"), r.get("platform"), r.get("release"));
        let bucket: BucketKey = (environment.clone(), platform.clone(), release.clone(), flow_name.clone(), bucket_at);
        let (buckets, actors) = projects.entry(r.get("project_id")).or_default();
        *buckets.entry(bucket.clone()).or_insert(0) += 1;
        let session = r.get::<Option<Uuid>, _>("session_id").map(|s| ("session", s.to_string()));
        let subject = r.get::<Option<String>, _>("subject_id").map(|s| ("subject", s));
        for (kind, actor) in session.into_iter().chain(subject) {
            actors.entry((environment.clone(), platform.clone(), release.clone(), flow_name.clone(), kind, actor)).or_insert((0, bucket.clone())).0 += 1;
        }
    }
    let mut pending: Vec<(Uuid, BucketDelta)> = Vec::new();
    for (project_id, (buckets, actors)) in projects {
        let mut rows: Vec<ActorDelta> = actors
            .iter()
            .map(|((environment, platform, release, flow_name, kind, actor), (n, _))| ActorDelta {
                environment: environment.clone(),
                platform: platform.clone(),
                release: release.clone(),
                flow: flow_name.clone(),
                kind,
                actor: actor.clone(),
                delta: Delta { abandoned: *n, ..Default::default() },
                at: now,
            })
            .collect();
        let changes = apply_actor_deltas(tx, tenant_id, project_id, &mut rows).await?;
        let mut deltas: BTreeMap<BucketKey, BucketDelta> = buckets
            .into_iter()
            .map(|(key, n)| {
                let mut d = BucketDelta::new(tenant_id, project_id, &key.0, &key.1, &key.2, &key.3, key.4);
                d.runs = Delta { abandoned: abandoned.abandoned * n, ..Default::default() };
                (key, d)
            })
            .collect();
        for (row, change) in rows.iter().zip(changes) {
            let key: ActorKey = (row.environment.clone(), row.platform.clone(), row.release.clone(), row.flow.clone(), row.kind, row.actor.clone());
            let Some(bucket) = actors.get(&key).and_then(|(_, bucket)| deltas.get_mut(bucket)) else { continue };
            if row.kind == "session" { bucket.sessions.add(change) } else { bucket.subjects.add(change) }
        }
        pending.extend(deltas.into_values().map(|d| (project_id, d)));
    }
    let mut scopes: std::collections::BTreeSet<SweptScope> = std::collections::BTreeSet::new();
    for (project_id, delta) in &pending {
        // Written here, not folded: the sweep already writes many runs per statement.
        apply_bucket_delta(tx, delta).await?;
        if !delta.release.is_empty() {
            scopes.insert((*project_id, delta.environment.clone(), delta.platform.clone(), delta.release.clone()));
        }
    }
    Ok((due.len(), scopes.into_iter().collect()))
}

/// Project, environment, platform and release whose rates a sweep changed.
type SweptScope = (Uuid, String, String, String);

/// Recomputes the derived timeout of flows whose value is older than an hour: 3 × p99 of the
/// runs completed in the last 14 days, all release scopes together.
pub async fn refresh_timeouts(tx: &mut Tx, now: DateTime<Utc>) -> Result<usize> {
    let stale = sqlx::query(
        "SELECT project_id, name FROM flows
         WHERE name <> '' AND timeout_secs IS NULL AND last_seen_at > $1 - interval '1 day'
           AND (derived_at IS NULL OR derived_at < $1 - make_interval(secs => $2))
         ORDER BY derived_at NULLS FIRST LIMIT 20",
    )
    .bind(now)
    .bind(TIMEOUT_REFRESH_SECS as f64)
    .fetch_all(&mut **tx)
    .await?;
    for row in &stale {
        let (project_id, name): (Uuid, String) = (row.get("project_id"), row.get("name"));
        let buckets = sqlx::query(
            "SELECT h.key, sum(h.value::bigint)::bigint AS n FROM flow_buckets b, jsonb_each_text(b.duration_hist) h
             WHERE b.project_id = $1 AND b.flow = $2 AND b.bucket_at >= $3 - interval '14 days' GROUP BY h.key",
        )
        .bind(project_id)
        .bind(&name)
        .bind(now)
        .fetch_all(&mut **tx)
        .await?;
        let keyed: Vec<(String, i64)> = buckets.iter().map(|r| (r.get("key"), r.get("n"))).collect();
        let hist = histogram_from(keyed.iter().map(|(k, n)| (k.as_str(), *n)));
        let derived = flow::derived_timeout_secs(hist.total(), hist.quantile(0.99));
        sqlx::query("UPDATE flows SET derived_timeout_secs = $3, derived_at = $4 WHERE project_id = $1 AND name = $2")
            .bind(project_id)
            .bind(&name)
            .bind(derived.map(|d| d as i32))
            .bind(now)
            .execute(&mut **tx)
            .await?;
    }
    Ok(stale.len())
}

pub async fn any_open(tx: &mut Tx) -> Result<bool> {
    Ok(sqlx::query("SELECT EXISTS (SELECT 1 FROM flow_runs WHERE outcome = 'open' AND counted)").fetch_one(&mut **tx).await?.get(0))
}

/// When the tenant's next sweep should run.
pub fn next_sweep(now: DateTime<Utc>) -> DateTime<Utc> {
    now + Duration::seconds(SWEEP_INTERVAL_SECS)
}

impl Db {
    /// Marks every open run of the tenant whose deadline passed before `now` as abandoned, in
    /// bounded transactions of its own: each is complete and idempotent by itself (a run is
    /// only taken while it is still open), so the job that calls this can be retried freely.
    pub async fn sweep_flows(&self, tenant_id: Uuid, now: DateTime<Utc>, eval_delay_secs: f64) -> Result<usize> {
        let mut total = 0;
        for _ in 0..SWEEP_MAX_BATCHES {
            let mut tx = self.tenant_tx(tenant_id).await?;
            let (n, scopes) = sweep_batch(&mut tx, tenant_id, now).await?;
            tx.commit().await?;
            // An abandonment changes a rate without any event arriving: ask for the verdict.
            // After the commit, not in it — a release-scope row is never taken while flow rows
            // are held. Should the worker die in between, the release's next event asks.
            let mut tx = self.tenant_tx(tenant_id).await?;
            for (project_id, environment, platform, release) in &scopes {
                let scope = Scope { environment, platform, release };
                if !crate::regressions::request_evaluation(&mut tx, tenant_id, *project_id, &scope, eval_delay_secs).await? {
                    request_evaluation_after_observation(&mut tx, tenant_id, *project_id, &scope, eval_delay_secs).await?;
                }
            }
            tx.commit().await?;
            total += n;
            if n < SWEEP_BATCH as usize {
                break;
            }
        }
        Ok(total)
    }

    /// The maintenance job's share of the flow rollups for one tenant: recompute buckets whose
    /// deltas were lost ([`upkeep::heal`]), then compact closed days ([`upkeep::compact`]).
    pub async fn flow_upkeep(&self, tenant_id: Uuid, now: DateTime<Utc>) -> Result<(usize, upkeep::Compacted)> {
        let mut tx = self.tenant_tx(tenant_id).await?;
        let healed = upkeep::heal(&mut tx, now).await?;
        tx.commit().await?;
        let mut tx = self.tenant_tx(tenant_id).await?;
        let compacted = upkeep::compact(&mut tx, now).await?;
        tx.commit().await?;
        Ok((healed, compacted))
    }

    /// Arms the sweeper of every tenant that has open runs and no live sweeper (the first run
    /// after an idle period, or a sweeper that was dead-lettered). Returns the jobs created.
    pub async fn ensure_flow_sweepers(&self) -> Result<u64> {
        let mut created = 0;
        // FORCE RLS: there is no cross-tenant query to ask this in one go (as for monitors).
        for tenant_id in self.list_tenant_ids().await? {
            let mut tx = self.tenant_tx(tenant_id).await?;
            created += sqlx::query(
                "INSERT INTO jobs (tenant_id, kind) SELECT $1, $2 WHERE EXISTS (SELECT 1 FROM flow_runs WHERE outcome = 'open' AND counted) ON CONFLICT DO NOTHING",
            )
            .bind(tenant_id)
            .bind(KIND_SWEEP_FLOWS)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
        }
        Ok(created)
    }
}

// ---------------------------------------------------------------------------------------------
// Settings, deletion, retention
// ---------------------------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub enum SetTimeout {
    Saved,
    /// The project already tracks [`MAX_FLOWS_PER_PROJECT`] flows and this is not one of them.
    TooManyFlows,
}

/// Sets (or, with `None`, clears) a flow's abandonment timeout. A flow can be declared before
/// its first run. Runs that are already open keep the deadline they were given.
pub async fn set_timeout(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, name: &str, timeout_secs: Option<i32>) -> Result<SetTimeout> {
    let updated = sqlx::query("UPDATE flows SET timeout_secs = $3 WHERE project_id = $1 AND name = $2")
        .bind(project_id)
        .bind(name)
        .bind(timeout_secs)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    if updated == 1 {
        return Ok(SetTimeout::Saved);
    }
    if !register_flow(tx, tenant_id, project_id, name, false, Utc::now()).await? {
        return Ok(SetTimeout::TooManyFlows);
    }
    sqlx::query("UPDATE flows SET timeout_secs = $3 WHERE project_id = $1 AND name = $2")
        .bind(project_id)
        .bind(name)
        .bind(timeout_secs)
        .execute(&mut **tx)
        .await?;
    Ok(SetTimeout::Saved)
}

/// Removes a deleted subject's runs and actor rows. The hour buckets keep their counts: they
/// are aggregates without an identity in them.
pub async fn forget_subject(tx: &mut Tx, project_id: Uuid, subject_id: &str, sessions: &[Uuid]) -> Result<u64> {
    let runs = sqlx::query("DELETE FROM flow_runs WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3))")
        .bind(project_id)
        .bind(subject_id)
        .bind(sessions)
        .execute(&mut **tx)
        .await?
        .rows_affected();
    sqlx::query("DELETE FROM flow_actors WHERE project_id = $1 AND ((kind = 'subject' AND actor = $2) OR (kind = 'session' AND actor = ANY($3)))")
        .bind(project_id)
        .bind(subject_id)
        .bind(sessions.iter().map(Uuid::to_string).collect::<Vec<_>>())
        .execute(&mut **tx)
        .await?;
    Ok(runs)
}

/// Retention. Runs carry session and subject ids and are joined with the occurrence ledger:
/// they live as long as it does. Everything else is an aggregate and lives as long as the
/// release rollups.
pub async fn delete_expired(tx: &mut Tx, runs_before: DateTime<Utc>, aggregates_before: DateTime<Utc>) -> Result<()> {
    sqlx::query("DELETE FROM flow_runs WHERE received_at < $1").bind(runs_before).execute(&mut **tx).await?;
    for (table, column) in [
        ("flow_actors", "last_seen_at"),
        ("flow_buckets", "bucket_at"),
        ("perf_buckets", "bucket_at"),
        ("release_traffic", "bucket_at"),
        ("release_signals", "updated_at"),
        ("release_signal_scopes", "evaluated_at"),
        ("verdict_candidates", "updated_at"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table} WHERE {column} < $1"))).bind(aggregates_before).execute(&mut **tx).await?;
    }
    sqlx::query("DELETE FROM signal_issues WHERE state = 'recovered' AND updated_at < $1").bind(aggregates_before).execute(&mut **tx).await?;
    // A flow with a setting is configuration and stays; one that only ever ran is forgotten.
    sqlx::query("DELETE FROM flows WHERE last_seen_at < $1 AND timeout_secs IS NULL").bind(aggregates_before).execute(&mut **tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: &str, name: Option<&str>) -> SignalEvent {
        SignalEvent {
            kind: kind.into(),
            name: name.map(str::to_string),
            occurred_at: Utc::now(),
            session_id: None,
            subject_id: None,
            operation_id: None,
            sequence: None,
            release: None,
            environment: None,
            platform: None,
            duration_ms: None,
            error_code: None,
            critical: false,
            route: None,
            span_kind: None,
            start_type: None,
            excluded: false,
            lcp: None,
            inp: None,
            cls: None,
            cold_start: None,
            transition: None,
            fatal: false,
            operation_event: None,
            operation_started_at: None,
        }
    }

    #[test]
    fn only_backend_handlings_and_vitals_are_measurements() {
        // A server span by route; without a route its name is the key.
        let mut span = event("span", Some("trpc.offer.submit"));
        span.span_kind = Some("server".into());
        span.duration_ms = Some(120.0);
        assert_eq!(perf_samples(&span), [(Signal::SpanDuration, "trpc.offer.submit".to_string(), 120.0)]);
        span.route = Some("/api/offers/:id".into());
        assert_eq!(perf_samples(&span)[0].1, "/api/offers/:id");
        // Client and internal spans are parts of a request, not requests.
        for kind in ["client", "internal", "producer"] {
            span.span_kind = Some(kind.into());
            assert!(perf_samples(&span).is_empty(), "{kind}");
        }
        span.span_kind = Some("consumer".into());
        span.duration_ms = Some(f64::NAN);
        assert!(perf_samples(&span).is_empty());

        // One page view carries up to three vitals; an absent metric is absent, never zero.
        let mut vitals = event("navigation", Some("web_vitals"));
        vitals.route = Some("/offers/:id".into());
        vitals.lcp = Some(2600.0);
        vitals.cls = Some(0.13);
        let samples = perf_samples(&vitals);
        assert_eq!(samples.len(), 2);
        assert_eq!(samples[0], (Signal::WebLcp, "/offers/:id".to_string(), 2600.0));
        assert_eq!(samples[1].0, Signal::WebCls);
        assert!((samples[1].2 - 130.0).abs() < 1e-9, "CLS is stored ×1000");

        // Cold starts only, and never an excluded one.
        let mut start = event("navigation", Some("app_start"));
        start.start_type = Some("cold".into());
        start.cold_start = Some(812.0);
        assert_eq!(perf_samples(&start), [(Signal::MobileColdStart, APP_KEY.to_string(), 812.0)]);
        start.excluded = true;
        assert!(perf_samples(&start).is_empty());
        start.excluded = false;
        start.start_type = Some("warm".into());
        assert!(perf_samples(&start).is_empty());

        let mut screen = event("navigation", Some("screen_vitals"));
        screen.transition = Some(180.0);
        assert_eq!(perf_samples(&screen), [(Signal::MobileTransition, "(unknown)".to_string(), 180.0)]);
        // Plain navigation, domain events and everything else carry no measurement.
        assert!(perf_samples(&event("navigation", Some("navigation"))).is_empty());
        assert!(perf_samples(&event("domain", Some("checkout.completed"))).is_empty());
    }

    #[test]
    fn a_distinct_actor_is_counted_when_its_counter_leaves_or_reaches_zero() {
        // [started, completed, failed, cancelled, abandoned]
        // First run of a session: started and settled (failed) for the first time.
        let d = distinct_change([0, 0, 0, 0, 0], [1, 0, 1, 0, 0]);
        assert_eq!(d, Distinct { started: 1, settled: 1, failed: 1, ..Default::default() });
        // Its second failure changes no distinct count.
        assert_eq!(distinct_change([1, 0, 1, 0, 0], [2, 0, 2, 0, 0]), Distinct::default());
        // A late completion of its only abandoned run: one fewer abandoned session, one more completed, still settled.
        let d = distinct_change([1, 0, 0, 0, 1], [1, 1, 0, 0, 0]);
        assert_eq!(d, Distinct { completed: 1, abandoned: -1, ..Default::default() });
        // A run taken back entirely.
        let d = distinct_change([1, 1, 0, 0, 0], [0, 0, 0, 0, 0]);
        assert_eq!(d, Distinct { started: -1, settled: -1, completed: -1, ..Default::default() });
    }

    #[test]
    fn stored_counter_objects_become_histograms() {
        // Rows as `jsonb_each_text` returns them; an overflowed object has an `(other)` key.
        let h = histogram_from([("81", 3), ("82", 1), ("(other)", 9), ("x", 1), ("90", 0), ("91", -4)].into_iter());
        assert_eq!(h.total(), 4);
        assert_eq!(h.buckets().collect::<Vec<_>>(), [(81, 3), (82, 1)]);
        assert!(histogram_from(std::iter::empty()).is_empty());
    }
}

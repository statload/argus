//! Outcome expectations (docs/adr/0039): instances, verdicts, the sweeper, the outcome issue.
//!
//! The rules live in `argus_domain::outcome` (pure). This module moves an instance's state under
//! its row lock, in the caller's transaction:
//!
//! * `apply` — one side (expect / fulfil) of one instance, from the explicit signal or a rule.
//!   Exactly one verdict per (name, environment, key digest): a repeated delivery of either side
//!   is counted (`duplicates`), never a second verdict; a fulfilment that arrives first waits as
//!   an `orphan` for its expectation; a fulfilment after an `unmet` / `unknown` verdict revises it
//!   (`late`, or `wrong`) and the release's counters move with it.
//! * `Db::sweep_outcomes` — expectations whose deadline + settle time passed without a
//!   fulfilment: `unknown` when telemetry that could have carried the fulfilment was lost, else
//!   `unmet`, with the path that did happen.
//! * the outcome issue: one per expectation × failure mode × environment, every failure an
//!   occurrence (the expecting event), alerts through the rules with the flood caps.
//!
//! Lock order, every transaction: expectation row (read without a lock, written rarely) →
//! instance → outcome issue / issue → bucket rows, last.

use argus_domain::outcome::{self, Loss, PathFacts, Rule, Side, SideFacts, Verdict};
use chrono::{DateTime, Duration, DurationRound, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;
use uuid::Uuid;

use crate::regressions::Scope;
use crate::{Db, Result, Tx, alerts, priority};

pub const KIND_SWEEP_OUTCOMES: &str = "sweep_outcomes";
/// Marks issues that belong to an outcome expectation rather than to a fingerprint.
pub const OUTCOME_GROUPING_VERSION: i32 = -3;
/// How often the sweeper looks while expectations are open.
pub const SWEEP_INTERVAL_SECS: i64 = 15;
const SWEEP_BATCH: i64 = 200;
const SWEEP_MAX_BATCHES: usize = 20;
/// Instances are kept as long as the occurrence ledger they are joined with.
pub const INSTANCE_RETENTION_DAYS: i64 = 30;
/// Health reports read per sweep batch and fulfilling side; beyond it the loss is "not assessed".
const MAX_HEALTH_REPORTS: i64 = 5_000;
/// A failure after this long without one is a new incident (the `outcome` alert trigger).
const INCIDENT_QUIET_SECS: i64 = 3_600;
/// How far after the expectation "did the fulfilling route run at all" is looked for.
const ROUTE_ACTIVITY_WINDOW_SECS: i64 = 1_800;
/// A rule's cached copy in a worker process (another process's change applies within this).
const RULE_CACHE_SECS: u64 = 30;

// ---------------------------------------------------------------------------------------------
// The per-project digest key
// ---------------------------------------------------------------------------------------------

static KEYS: LazyLock<Mutex<HashMap<Uuid, [u8; 32]>>> = LazyLock::new(Mutex::default);

/// The project's outcome digest key, created on first use (migration 0033). Never changes, so a
/// process caches it for its lifetime.
pub async fn digest_key(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid) -> Result<[u8; 32]> {
    if let Some(k) = KEYS.lock().ok().and_then(|m| m.get(&project_id).copied()) {
        return Ok(k);
    }
    let mut fresh = [0u8; 32];
    fresh[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    fresh[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    sqlx::query("INSERT INTO outcome_digest_keys (tenant_id, project_id, key) VALUES ($1, $2, $3) ON CONFLICT (project_id) DO NOTHING")
        .bind(tenant_id)
        .bind(project_id)
        .bind(&fresh[..])
        .execute(&mut **tx)
        .await?;
    let stored: Vec<u8> = sqlx::query_scalar("SELECT key FROM outcome_digest_keys WHERE project_id = $1").bind(project_id).fetch_one(&mut **tx).await?;
    let mut key = [0u8; 32];
    key.copy_from_slice(&stored[..32]);
    if let Ok(mut m) = KEYS.lock() {
        m.insert(project_id, key);
    }
    Ok(key)
}

// ---------------------------------------------------------------------------------------------
// One side of an instance, as the worker sees it
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Observed {
    pub name: String,
    pub side: Side,
    pub facts: SideFacts,
    /// `sdk` (the explicit signal) or `rule`.
    pub source: &'static str,
    /// For a rule: the kind its fulfilment events are (`domain` / `span`); the loss check reads it.
    pub fulfil_kind: &'static str,
    pub event_id: Uuid,
    pub received_at: DateTime<Utc>,
    /// The event's own time, never later than its receipt.
    pub at: DateTime<Utc>,
    pub environment: String,
    pub release: String,
    pub platform: String,
    pub session_id: Option<Uuid>,
    pub subject_id: Option<String>,
    pub trace_id: Option<String>,
    pub operation_id: Option<Uuid>,
    /// Where a fulfilment ran: `queue/job` inside a BullMQ job, else the span's route / name.
    pub route: Option<String>,
}

fn route_of(attrs: &Value) -> Option<String> {
    if let Some(r) = attrs["route"].as_str() {
        return Some(r.chars().take(200).collect());
    }
    let queue = attrs["queue_namespace"].as_str()?;
    let queue = queue.strip_prefix("bull:").unwrap_or(queue);
    let job = attrs["job_name"].as_str().unwrap_or("");
    Some(format!("{queue}/{job}").chars().take(200).collect())
}

const EVENT_COLUMNS: &str = "occurred_at, received_at, kind, name, outcome, environment, release, platform, session_id, subject_id, trace_id, operation_id,
                             payload -> 'attributes' AS a, payload #>> '{span,status}' AS span_status";

/// A stored outcome signal (`health` / `argus.outcome`); `None` for any other event.
pub async fn load_signal(tx: &mut Tx, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> Result<Option<Observed>> {
    let sql = format!("SELECT {EVENT_COLUMNS} FROM events WHERE received_at = $3 AND project_id = $1 AND event_id = $2 AND kind = 'health' AND name = $4");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(event_id)
        .bind(received_at)
        .bind(outcome::OUTCOME_EVENT_NAME)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(r) = row else { return Ok(None) };
    let attrs: Option<Value> = r.get("a");
    let Some(signal) = outcome::Signal::from_stored(attrs.as_ref().and_then(Value::as_object)) else { return Ok(None) };
    let route = attrs.as_ref().and_then(route_of);
    Ok(Some(observed_from(&r, event_id, signal.name, signal.side, signal.facts, "sdk", "health", route)))
}

#[allow(clippy::too_many_arguments)]
fn observed_from(
    r: &sqlx::postgres::PgRow,
    event_id: Uuid,
    name: String,
    side: Side,
    facts: SideFacts,
    source: &'static str,
    fulfil_kind: &'static str,
    route: Option<String>,
) -> Observed {
    let occurred: DateTime<Utc> = r.get("occurred_at");
    let received: DateTime<Utc> = r.get("received_at");
    let s = |c: &str| r.get::<Option<String>, _>(c).unwrap_or_default();
    Observed {
        name,
        side,
        facts,
        source,
        fulfil_kind,
        event_id,
        received_at: received,
        at: occurred.min(received),
        environment: s("environment"),
        release: s("release"),
        platform: s("platform"),
        session_id: r.get("session_id"),
        subject_id: r.get("subject_id"),
        trace_id: r.get("trace_id"),
        operation_id: r.get("operation_id"),
        route,
    }
}

/// The enabled rules of a project, cached per process for [`RULE_CACHE_SECS`].
type RuleSet = Arc<Vec<(String, Rule, bool)>>;
static RULES: LazyLock<Mutex<HashMap<Uuid, (Instant, RuleSet)>>> = LazyLock::new(Mutex::default);

/// Forgets this process's copy of a project's rules (the API process, after a change).
pub fn forget_rules(project_id: Uuid) {
    if let Ok(mut m) = RULES.lock() {
        m.remove(&project_id);
    }
}

async fn rules_of(tx: &mut Tx, project_id: Uuid) -> Result<RuleSet> {
    if let Some((at, rules)) = RULES.lock().ok().and_then(|m| m.get(&project_id).cloned())
        && at.elapsed().as_secs() < RULE_CACHE_SECS
    {
        return Ok(rules);
    }
    let rows = sqlx::query("SELECT name, rule, store_keys FROM outcome_expectations WHERE project_id = $1 AND source = 'rule' AND enabled")
        .bind(project_id)
        .fetch_all(&mut **tx)
        .await?;
    let rules: RuleSet = Arc::new(
        rows.iter()
            .filter_map(|r| {
                let rule = Rule::from_json(&r.get::<Value, _>("rule")).ok()?;
                Some((r.get("name"), rule, r.get("store_keys")))
            })
            .collect(),
    );
    if let Ok(mut m) = RULES.lock() {
        m.insert(project_id, (Instant::now(), rules.clone()));
    }
    Ok(rules)
}

/// Whether the project has any enabled rule (cached): the worker reads nothing more of a
/// `domain` / `span` event for outcomes otherwise.
pub async fn has_rules(tx: &mut Tx, project_id: Uuid) -> Result<bool> {
    Ok(!rules_of(tx, project_id).await?.is_empty())
}

/// The sides of rules a stored `domain` or `span` event is. Costs nothing beyond a cache lookup
/// for a project without rules or an event whose name no rule names; otherwise one read of the
/// event. A matching event whose key attribute is unusable is counted on the expectation.
pub async fn rule_observations(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    event_id: Uuid,
    received_at: DateTime<Utc>,
    kind: &str,
    name: Option<&str>,
) -> Result<Vec<Observed>> {
    let Some(name) = name else { return Ok(Vec::new()) };
    if !matches!(kind, "domain" | "span") {
        return Ok(Vec::new());
    }
    let rules = rules_of(tx, project_id).await?;
    if !rules.iter().any(|(_, r, _)| (r.trigger.kind == kind && r.trigger.name == name) || (r.fulfil.kind == kind && r.fulfil.name == name)) {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT {EVENT_COLUMNS} FROM events WHERE received_at = $3 AND project_id = $1 AND event_id = $2");
    let Some(r) = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(event_id).bind(received_at).fetch_optional(&mut **tx).await? else {
        return Ok(Vec::new());
    };
    let attrs: Option<Value> = r.get("a");
    let status: Option<String> = if kind == "span" { r.get("span_status") } else { r.get("outcome") };
    let view = outcome::EventView { kind, name, status: status.as_deref(), attributes: attrs.as_ref().and_then(Value::as_object) };
    let key = digest_key(tx, tenant_id, project_id).await?;
    let mut out = Vec::new();
    for (rule_name, rule, store_keys) in rules.iter() {
        for (side, m) in [(Side::Expect, &rule.trigger), (Side::Fulfil, &rule.fulfil)] {
            match outcome::match_side(m, &view) {
                None => {}
                Some(Err(())) => {
                    sqlx::query("UPDATE outcome_expectations SET untracked = untracked + 1 WHERE project_id = $1 AND name = $2")
                        .bind(project_id)
                        .bind(rule_name)
                        .execute(&mut **tx)
                        .await?;
                }
                Some(Ok(business_key)) => {
                    let mut facts = outcome::rule_facts(rule, rule_name, side, &business_key, &view, &key);
                    if *store_keys {
                        facts.key_text = Some(business_key);
                    }
                    let fulfil_kind = if rule.fulfil.kind == "span" { "span" } else { "domain" };
                    let route = if kind == "span" { attrs.as_ref().and_then(route_of).or(Some(name.to_string())) } else { attrs.as_ref().and_then(route_of) };
                    out.push(observed_from(&r, event_id, rule_name.clone(), side, facts, "rule", fulfil_kind, route));
                }
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Applying one side
// ---------------------------------------------------------------------------------------------

/// A signed change of one bucket row.
#[derive(Debug, Clone, Default, PartialEq)]
struct Delta {
    expected: i64,
    counts: BTreeMap<Verdict, i64>,
    duplicates: i64,
    fulfil_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct BucketKey {
    project_id: Uuid,
    environment: String,
    platform: String,
    release: String,
    name: String,
    bucket_at: DateTime<Utc>,
}

#[derive(Default)]
struct Deltas(BTreeMap<BucketKey, Delta>);

impl Deltas {
    fn at(&mut self, k: BucketKey) -> &mut Delta {
        self.0.entry(k).or_default()
    }

    fn verdict(&mut self, k: BucketKey, v: Verdict, n: i64) {
        if matches!(v, Verdict::Pending | Verdict::Orphan) {
            return;
        }
        *self.at(k).counts.entry(v).or_insert(0) += n;
    }

    /// Written last, in key order (no deadlock between two writers of the same rows).
    async fn write(self, tx: &mut Tx, tenant_id: Uuid) -> Result<()> {
        for (k, d) in self.0 {
            let c = |v: Verdict| d.counts.get(&v).copied().unwrap_or(0);
            if d == Delta::default() {
                continue;
            }
            sqlx::query(
                "INSERT INTO outcome_buckets AS b (tenant_id, project_id, environment, platform, release, name, bucket_at,
                                                   expected, met, late, unmet, wrong, unknown, duplicates, fulfil_ms_sum, fulfil_ms_max)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, COALESCE($15, 0), COALESCE($15, 0))
                 ON CONFLICT (project_id, environment, platform, release, name, bucket_at) DO UPDATE SET
                   expected = b.expected + EXCLUDED.expected, met = b.met + EXCLUDED.met, late = b.late + EXCLUDED.late,
                   unmet = b.unmet + EXCLUDED.unmet, wrong = b.wrong + EXCLUDED.wrong, unknown = b.unknown + EXCLUDED.unknown,
                   duplicates = b.duplicates + EXCLUDED.duplicates, fulfil_ms_sum = b.fulfil_ms_sum + EXCLUDED.fulfil_ms_sum,
                   fulfil_ms_max = GREATEST(b.fulfil_ms_max, EXCLUDED.fulfil_ms_max)",
            )
            .bind(tenant_id)
            .bind(k.project_id)
            .bind(&k.environment)
            .bind(&k.platform)
            .bind(&k.release)
            .bind(&k.name)
            .bind(k.bucket_at)
            .bind(d.expected)
            .bind(c(Verdict::Met))
            .bind(c(Verdict::Late))
            .bind(c(Verdict::Unmet))
            .bind(c(Verdict::Wrong))
            .bind(c(Verdict::Unknown))
            .bind(d.duplicates)
            .bind(d.fulfil_ms)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
}

fn hour(t: DateTime<Utc>) -> DateTime<Utc> {
    t.duration_trunc(Duration::hours(1)).unwrap_or(t)
}

/// The row of one instance, as far as the transitions need it.
#[derive(Debug, Clone)]
struct InstanceRow {
    verdict: Verdict,
    expected_at: Option<DateTime<Utc>>,
    deadline_at: Option<DateTime<Utc>>,
    within_ms: Option<i64>,
    expect_event_id: Option<Uuid>,
    expect_received_at: Option<DateTime<Utc>>,
    release: String,
    platform: String,
    session_id: Option<Uuid>,
    subject_id: Option<String>,
    critical: bool,
    expect_values: SideFacts,
    fulfilled_at: Option<DateTime<Utc>>,
    fulfil_values: SideFacts,
    bucket_at: Option<DateTime<Utc>>,
    trace_id: Option<String>,
    operation_id: Option<Uuid>,
    path: Option<Value>,
}

fn facts_of(v: &Value) -> SideFacts {
    SideFacts {
        value_digests: v["values"].as_object().map(|m| m.iter().filter_map(|(k, d)| Some((k.clone(), d.as_str()?.to_string()))).collect()).unwrap_or_default(),
        states: v["states"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        state: v["state"].as_str().map(str::to_string),
        ..Default::default()
    }
}

const INSTANCE_COLUMNS: &str = "verdict, expected_at, deadline_at, within_ms, expect_event_id, expect_received_at, release, platform, session_id, subject_id,
                                critical, expect_values, states, fulfilled_at, fulfil_values, fulfil_state, bucket_at, trace_id, operation_id, path";

fn instance_of(r: &sqlx::postgres::PgRow) -> InstanceRow {
    let mut expect_values = facts_of(&json!({ "values": r.get::<Value, _>("expect_values") }));
    expect_values.states =
        r.get::<Value, _>("states").as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let mut fulfil_values = facts_of(&json!({ "values": r.get::<Value, _>("fulfil_values") }));
    fulfil_values.state = r.get("fulfil_state");
    InstanceRow {
        verdict: Verdict::parse(r.get("verdict")).unwrap_or(Verdict::Pending),
        expected_at: r.get("expected_at"),
        deadline_at: r.get("deadline_at"),
        within_ms: r.get("within_ms"),
        expect_event_id: r.get("expect_event_id"),
        expect_received_at: r.get("expect_received_at"),
        release: r.get("release"),
        platform: r.get("platform"),
        session_id: r.get("session_id"),
        subject_id: r.get("subject_id"),
        critical: r.get("critical"),
        expect_values,
        fulfilled_at: r.get("fulfilled_at"),
        fulfil_values,
        bucket_at: r.get("bucket_at"),
        trace_id: r.get("trace_id"),
        operation_id: r.get("operation_id"),
        path: r.get("path"),
    }
}

/// What applying one side did.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    pub before: Option<Verdict>,
    pub verdict: Verdict,
    pub duplicate: bool,
    /// An issue got an occurrence (a `wrong` fulfilment).
    pub issue: Option<Uuid>,
    /// A new expectation is waiting: the sweeper must be armed.
    pub waiting: bool,
    /// The expectation is not tracked (disabled, or the project's limit of names is reached).
    pub untracked: bool,
}

struct Expectation {
    enabled: bool,
    critical: bool,
    fulfilled_by: Value,
}

/// The expectation's row: read without a lock and written only when it changes (every side of
/// every instance passes here — a hot row otherwise).
async fn expectation(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, o: &Observed) -> Result<Option<Expectation>> {
    async fn read(tx: &mut Tx, project_id: Uuid, name: &str) -> Result<Option<sqlx::postgres::PgRow>> {
        Ok(sqlx::query("SELECT enabled, critical, fulfilled_by, last_seen_at FROM outcome_expectations WHERE project_id = $1 AND name = $2")
            .bind(project_id)
            .bind(name)
            .fetch_optional(&mut **tx)
            .await?)
    }
    let mut row = read(tx, project_id, &o.name).await?;
    if row.is_none() {
        sqlx::query(
            "INSERT INTO outcome_expectations (tenant_id, project_id, name, source, critical, first_seen_at, last_seen_at)
             SELECT $1, $2, $3, $4, $5, $6, $6 WHERE (SELECT count(*) FROM outcome_expectations WHERE project_id = $2) < $7
             ON CONFLICT (project_id, name) DO NOTHING",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(&o.name)
        .bind(o.source)
        .bind(o.facts.critical)
        .bind(o.received_at)
        .bind(outcome::MAX_EXPECTATIONS_PER_PROJECT)
        .execute(&mut **tx)
        .await?;
        row = read(tx, project_id, &o.name).await?;
    }
    let Some(r) = row else { return Ok(None) };
    let mut e = Expectation { enabled: r.get("enabled"), critical: r.get("critical"), fulfilled_by: r.get("fulfilled_by") };
    let last: DateTime<Utc> = r.get("last_seen_at");
    let critical_now = o.side == Side::Expect && o.facts.critical && !e.critical;
    if critical_now || last < o.received_at - Duration::seconds(60) {
        sqlx::query(
            "UPDATE outcome_expectations SET last_seen_at = GREATEST(last_seen_at, $3), critical = critical OR $4, updated_at = now()
             WHERE project_id = $1 AND name = $2",
        )
        .bind(project_id)
        .bind(&o.name)
        .bind(o.received_at)
        .bind(critical_now)
        .execute(&mut **tx)
        .await?;
        e.critical |= critical_now;
    }
    Ok(Some(e))
}

/// Learns where fulfilments come from (route, platform) — the path of an unmet one and the loss
/// check read it. Written only when something new is learned.
async fn learn(tx: &mut Tx, project_id: Uuid, name: &str, known: &Value, route: Option<&str>, platform: &str) -> Result<()> {
    let new_route = route.is_some_and(|r| known["routes"].get(r).is_none());
    let new_platform = !platform.is_empty() && known["platforms"].get(platform).is_none();
    if !new_route && !new_platform {
        return Ok(());
    }
    let mut next = if known.is_object() { known.clone() } else { json!({}) };
    if let Some(r) = route.filter(|_| new_route) {
        let routes = next["routes"].as_object().map(|m| m.len()).unwrap_or(0);
        if routes < 8 {
            next["routes"][r] = json!(Utc::now());
        }
    }
    if new_platform {
        next["platforms"][platform] = json!(Utc::now());
    }
    sqlx::query("UPDATE outcome_expectations SET fulfilled_by = $3, updated_at = now() WHERE project_id = $1 AND name = $2")
        .bind(project_id)
        .bind(name)
        .bind(next)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Applies one side of one instance. Idempotent per event: the worker calls it once per event
/// (the event's processing ledger), and a repeat of the same side by another event is counted
/// as a duplicate.
pub async fn apply(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, o: &Observed, now: DateTime<Utc>) -> Result<Applied> {
    let mut applied = Applied { before: None, verdict: Verdict::Pending, duplicate: false, issue: None, waiting: false, untracked: false };
    let Some(exp) = expectation(tx, tenant_id, project_id, o).await? else {
        applied.untracked = true;
        return Ok(applied);
    };
    if !exp.enabled {
        applied.untracked = true;
        return Ok(applied);
    }
    async fn lock(tx: &mut Tx, project_id: Uuid, o: &Observed) -> Result<Option<InstanceRow>> {
        let sql =
            format!("SELECT {INSTANCE_COLUMNS} FROM outcome_instances WHERE project_id = $1 AND name = $2 AND environment = $3 AND key_digest = $4 FOR UPDATE");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(project_id)
            .bind(&o.name)
            .bind(&o.environment)
            .bind(&o.facts.key_digest)
            .fetch_optional(&mut **tx)
            .await?;
        Ok(row.map(|r| instance_of(&r)))
    }
    let mut deltas = Deltas::default();
    let mut current = lock(tx, project_id, o).await?;
    if current.is_none() {
        let inserted = match o.side {
            Side::Expect => {
                let within = o.facts.within_ms.unwrap_or(outcome::MIN_WITHIN_MS);
                let deadline = o.at + Duration::milliseconds(within);
                sqlx::query(
                    "INSERT INTO outcome_instances (tenant_id, project_id, name, environment, key_digest, verdict, key_text, critical,
                                                    expected_at, within_ms, deadline_at, expect_event_id, expect_received_at, release, platform,
                                                    session_id, subject_id, trace_id, operation_id, expect_values, states, bucket_at)
                     VALUES ($1, $2, $3, $4, $5, 'pending', $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20, $21)
                     ON CONFLICT DO NOTHING",
                )
                .bind(tenant_id)
                .bind(project_id)
                .bind(&o.name)
                .bind(&o.environment)
                .bind(&o.facts.key_digest)
                .bind(&o.facts.key_text)
                .bind(o.facts.critical || exp.critical)
                .bind(o.at)
                .bind(within)
                .bind(deadline)
                .bind(o.event_id)
                .bind(o.received_at)
                .bind(&o.release)
                .bind(&o.platform)
                .bind(o.session_id)
                .bind(&o.subject_id)
                .bind(&o.trace_id)
                .bind(o.operation_id)
                .bind(json!(o.facts.value_digests))
                .bind(json!(o.facts.states))
                .bind(hour(o.received_at))
                .execute(&mut **tx)
                .await?
                .rows_affected()
            }
            Side::Fulfil => sqlx::query(
                "INSERT INTO outcome_instances (tenant_id, project_id, name, environment, key_digest, verdict, key_text, fulfilled_at, fulfil_event_id,
                                                fulfil_received_at, fulfil_release, fulfil_platform, fulfil_route, fulfil_values, fulfil_state)
                 VALUES ($1, $2, $3, $4, $5, 'orphan', $6, $7, $8, $9, $10, $11, $12, $13, $14)
                 ON CONFLICT DO NOTHING",
            )
            .bind(tenant_id)
            .bind(project_id)
            .bind(&o.name)
            .bind(&o.environment)
            .bind(&o.facts.key_digest)
            .bind(&o.facts.key_text)
            .bind(o.at)
            .bind(o.event_id)
            .bind(o.received_at)
            .bind(&o.release)
            .bind(&o.platform)
            .bind(&o.route)
            .bind(json!(o.facts.value_digests))
            .bind(&o.facts.state)
            .execute(&mut **tx)
            .await?
            .rows_affected(),
        };
        if inserted == 1 {
            if o.side == Side::Expect {
                deltas.at(bucket_key(project_id, &o.environment, &o.platform, &o.release, &o.name, hour(o.received_at))).expected += 1;
                applied.waiting = true;
                deltas.write(tx, tenant_id).await?;
                applied.verdict = Verdict::Pending;
            } else {
                applied.verdict = Verdict::Orphan;
                applied.waiting = true;
            }
            return Ok(applied);
        }
        // Another transaction created it first: it is ours now that we wait for its lock.
        current = lock(tx, project_id, o).await?;
    }
    let Some(inst) = current else { return Ok(applied) };
    applied.before = Some(inst.verdict);
    applied.verdict = inst.verdict;
    match (o.side, inst.verdict) {
        // The expectation of a fulfilment that came first: judged at once.
        (Side::Expect, Verdict::Orphan) => {
            let within = o.facts.within_ms.unwrap_or(outcome::MIN_WITHIN_MS);
            let deadline = o.at + Duration::milliseconds(within);
            let fulfilled_at = inst.fulfilled_at.unwrap_or(o.at);
            let check = outcome::check(&o.facts, &inst.fulfil_values);
            let verdict = outcome::verdict_on_fulfilment(&check, fulfilled_at.timestamp_millis(), deadline.timestamp_millis());
            sqlx::query(
                "UPDATE outcome_instances SET verdict = $5, key_text = COALESCE(key_text, $6), critical = $7, expected_at = $8, within_ms = $9,
                        deadline_at = $10, expect_event_id = $11, expect_received_at = $12, release = $13, platform = $14, session_id = $15,
                        subject_id = $16, trace_id = $17, operation_id = $18, expect_values = $19, states = $20, bucket_at = $21,
                        result_check = $22, judged_at = $23, updated_at = $23
                 WHERE project_id = $1 AND name = $2 AND environment = $3 AND key_digest = $4",
            )
            .bind(project_id)
            .bind(&o.name)
            .bind(&o.environment)
            .bind(&o.facts.key_digest)
            .bind(verdict.as_str())
            .bind(&o.facts.key_text)
            .bind(o.facts.critical || exp.critical)
            .bind(o.at)
            .bind(within)
            .bind(deadline)
            .bind(o.event_id)
            .bind(o.received_at)
            .bind(&o.release)
            .bind(&o.platform)
            .bind(o.session_id)
            .bind(&o.subject_id)
            .bind(&o.trace_id)
            .bind(o.operation_id)
            .bind(json!(o.facts.value_digests))
            .bind(json!(o.facts.states))
            .bind(hour(o.received_at))
            .bind(check.to_json())
            .bind(now)
            .execute(&mut **tx)
            .await?;
            let k = bucket_key(project_id, &o.environment, &o.platform, &o.release, &o.name, hour(o.received_at));
            deltas.at(k.clone()).expected += 1;
            deltas.verdict(k.clone(), verdict, 1);
            if matches!(verdict, Verdict::Met | Verdict::Late) {
                deltas.at(k).fulfil_ms = Some((fulfilled_at - o.at).num_milliseconds().max(0) as f64);
            }
            applied.verdict = verdict;
            if verdict == Verdict::Wrong {
                let inst = InstanceRow {
                    expected_at: Some(o.at),
                    deadline_at: Some(deadline),
                    within_ms: Some(within),
                    expect_event_id: Some(o.event_id),
                    expect_received_at: Some(o.received_at),
                    release: o.release.clone(),
                    platform: o.platform.clone(),
                    session_id: o.session_id,
                    subject_id: o.subject_id.clone(),
                    critical: o.facts.critical || exp.critical,
                    trace_id: o.trace_id.clone(),
                    operation_id: o.operation_id,
                    ..inst
                };
                applied.issue = Some(raise(tx, tenant_id, project_id, &o.name, &o.environment, &inst, Verdict::Wrong, Some(&check), now).await?);
            }
        }
        // The same expectation again (a re-delivered callback, a retried request): counted.
        (Side::Expect, _) => {
            applied.duplicate = true;
            duplicate(tx, project_id, o, false).await?;
            if let Some(b) = inst.bucket_at {
                deltas.at(bucket_key(project_id, &o.environment, &inst.platform, &inst.release, &o.name, b)).duplicates += 1;
            }
        }
        (Side::Fulfil, Verdict::Orphan) => {
            applied.duplicate = true;
            duplicate(tx, project_id, o, inst.fulfil_values.value_digests != o.facts.value_digests || inst.fulfil_values.state != o.facts.state).await?;
        }
        (Side::Fulfil, v) if outcome::open_to_fulfilment(v) => {
            let deadline = inst.deadline_at.unwrap_or(o.at);
            let check = outcome::check(&inst.expect_values, &o.facts);
            let verdict = outcome::verdict_on_fulfilment(&check, o.at.timestamp_millis(), deadline.timestamp_millis());
            let revised = matches!(v, Verdict::Unmet | Verdict::Unknown);
            sqlx::query(
                "UPDATE outcome_instances SET verdict = $5, fulfilled_at = $6, fulfil_event_id = $7, fulfil_received_at = $8, fulfil_release = $9,
                        fulfil_platform = $10, fulfil_route = $11, fulfil_values = $12, fulfil_state = $13, result_check = $14,
                        revised_at = CASE WHEN $15 THEN $16 ELSE revised_at END, judged_at = COALESCE(judged_at, $16), updated_at = $16
                 WHERE project_id = $1 AND name = $2 AND environment = $3 AND key_digest = $4",
            )
            .bind(project_id)
            .bind(&o.name)
            .bind(&o.environment)
            .bind(&o.facts.key_digest)
            .bind(verdict.as_str())
            .bind(o.at)
            .bind(o.event_id)
            .bind(o.received_at)
            .bind(&o.release)
            .bind(&o.platform)
            .bind(&o.route)
            .bind(json!(o.facts.value_digests))
            .bind(&o.facts.state)
            .bind(check.to_json())
            .bind(revised)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            if let Some(b) = inst.bucket_at {
                let k = bucket_key(project_id, &o.environment, &inst.platform, &inst.release, &o.name, b);
                deltas.verdict(k.clone(), v, -1);
                deltas.verdict(k.clone(), verdict, 1);
                if matches!(verdict, Verdict::Met | Verdict::Late) {
                    deltas.at(k).fulfil_ms = inst.expected_at.map(|e| (o.at - e).num_milliseconds().max(0) as f64);
                }
            }
            if matches!(verdict, Verdict::Met | Verdict::Late) {
                learn(tx, project_id, &o.name, &exp.fulfilled_by, o.route.as_deref(), &o.platform).await?;
            }
            applied.verdict = verdict;
            if verdict == Verdict::Wrong {
                applied.issue = Some(raise(tx, tenant_id, project_id, &o.name, &o.environment, &inst, Verdict::Wrong, Some(&check), now).await?);
            }
        }
        // Already decided by the first fulfilment: a repeat (or a conflicting one) is counted.
        (Side::Fulfil, _) => {
            applied.duplicate = true;
            let conflicting = inst.fulfil_values.value_digests != o.facts.value_digests || inst.fulfil_values.state != o.facts.state;
            duplicate(tx, project_id, o, conflicting).await?;
            if let Some(b) = inst.bucket_at {
                deltas.at(bucket_key(project_id, &o.environment, &inst.platform, &inst.release, &o.name, b)).duplicates += 1;
            }
        }
    }
    deltas.write(tx, tenant_id).await?;
    Ok(applied)
}

fn bucket_key(project_id: Uuid, environment: &str, platform: &str, release: &str, name: &str, bucket_at: DateTime<Utc>) -> BucketKey {
    BucketKey { project_id, environment: environment.into(), platform: platform.into(), release: release.into(), name: name.into(), bucket_at }
}

async fn duplicate(tx: &mut Tx, project_id: Uuid, o: &Observed, conflicting: bool) -> Result<()> {
    sqlx::query(
        "UPDATE outcome_instances SET duplicates = duplicates + 1, conflicting = conflicting + CASE WHEN $5 THEN 1 ELSE 0 END, updated_at = now()
         WHERE project_id = $1 AND name = $2 AND environment = $3 AND key_digest = $4",
    )
    .bind(project_id)
    .bind(&o.name)
    .bind(&o.environment)
    .bind(&o.facts.key_digest)
    .bind(conflicting)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Arms the tenant's sweeper unless one is queued or running.
pub async fn ensure_sweeper(tx: &mut Tx, tenant_id: Uuid) -> Result<()> {
    sqlx::query("INSERT INTO jobs (tenant_id, kind) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(tenant_id)
        .bind(KIND_SWEEP_OUTCOMES)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub async fn any_open(tx: &mut Tx) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM outcome_instances WHERE verdict IN ('pending', 'orphan'))").fetch_one(&mut **tx).await?)
}

pub fn next_sweep(now: DateTime<Utc>) -> DateTime<Utc> {
    now + Duration::seconds(SWEEP_INTERVAL_SECS)
}

// ---------------------------------------------------------------------------------------------
// The outcome issue
// ---------------------------------------------------------------------------------------------

fn within_text(ms: i64) -> String {
    let s = ms / 1000;
    match s {
        s if s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

fn title_of(name: &str, mode: Verdict, inst: &InstanceRow, check: Option<&outcome::Check>) -> String {
    match (mode, check) {
        (Verdict::Wrong, Some(c)) if c.state_not_allowed.is_some() => {
            format!("Outcome {name} wrong: state {} is not an allowed result", c.state_not_allowed.as_deref().unwrap_or(""))
        }
        (Verdict::Wrong, Some(c)) => format!("Outcome {name} wrong: {} differ from the expectation", c.mismatched.join(", ")),
        (Verdict::Wrong, None) => format!("Outcome {name} wrong"),
        _ => format!("Outcome {name} not met: no fulfilment within {}", within_text(inst.within_ms.unwrap_or(0))),
    }
}

/// Opens or joins the issue of (expectation, failure mode, environment) and adds this instance
/// as an occurrence (its expecting event). Alerts: `new_issue` on the first, `regression` when a
/// resolved one fails again, `outcome` on the first failure of an incident (opened, reopened, or
/// after an hour without failures) — all through the flood caps of the expecting event.
#[allow(clippy::too_many_arguments)]
async fn raise(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    name: &str,
    environment: &str,
    inst: &InstanceRow,
    mode: Verdict,
    check: Option<&outcome::Check>,
    now: DateTime<Utc>,
) -> Result<Uuid> {
    let mode_text = mode.mode().unwrap_or("unmet");
    let title = title_of(name, mode, inst, check);
    let error_type = if mode == Verdict::Wrong { "OutcomeWrong" } else { "OutcomeUnmet" };
    let release = Some(inst.release.as_str()).filter(|r| !r.is_empty());
    let platform = Some(inst.platform.as_str()).filter(|p| !p.is_empty());
    let known = sqlx::query(
        "SELECT o.issue_id, o.alerted_at, i.state, i.last_seen_at FROM outcome_issues o JOIN issues i ON i.id = o.issue_id
         WHERE o.project_id = $1 AND o.environment = $2 AND o.name = $3 AND o.mode = $4 FOR UPDATE OF o, i",
    )
    .bind(project_id)
    .bind(environment)
    .bind(name)
    .bind(mode_text)
    .fetch_optional(&mut **tx)
    .await?;
    let (issue_id, lifecycle, incident) = match known {
        Some(r) => {
            let id: Uuid = r.get("issue_id");
            let state: String = r.get("state");
            let last: DateTime<Utc> = r.get("last_seen_at");
            let reopened = state == "resolved";
            sqlx::query(
                "UPDATE issues SET title = $2, occurrence_count = occurrence_count + 1, last_seen_at = $3, last_occurred_at = GREATEST(last_occurred_at, $4),
                        last_release = COALESCE($5, last_release),
                        state = CASE WHEN state = 'resolved' THEN 'regressed' ELSE state END,
                        resolved_at = CASE WHEN state = 'resolved' THEN NULL ELSE resolved_at END
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&title)
            .bind(now)
            .bind(inst.expected_at.unwrap_or(now))
            .bind(release)
            .execute(&mut **tx)
            .await?;
            let quiet = last < now - Duration::seconds(INCIDENT_QUIET_SECS);
            (id, reopened.then_some("regression"), reopened || quiet)
        }
        None => {
            let short_id: i64 = sqlx::query_scalar("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING issue_counter")
                .bind(project_id)
                .fetch_one(&mut **tx)
                .await?;
            let id = Uuid::now_v7();
            let at = inst.expected_at.unwrap_or(now);
            sqlx::query(
                "INSERT INTO issues (id, tenant_id, project_id, short_id, title, culprit, error_type, level, platform, grouping_version, occurrence_count,
                                     first_seen_at, last_seen_at, first_occurred_at, last_occurred_at, first_release, last_release)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 'error', $8, $9, 1, $10, $10, $11, $11, $12, $12)",
            )
            .bind(id)
            .bind(tenant_id)
            .bind(project_id)
            .bind(short_id)
            .bind(&title)
            .bind(name)
            .bind(error_type)
            .bind(platform)
            .bind(OUTCOME_GROUPING_VERSION)
            .bind(now)
            .bind(at)
            .bind(release)
            .execute(&mut **tx)
            .await?;
            sqlx::query("INSERT INTO outcome_issues (tenant_id, project_id, environment, name, mode, issue_id) VALUES ($1, $2, $3, $4, $5, $6)")
                .bind(tenant_id)
                .bind(project_id)
                .bind(environment)
                .bind(name)
                .bind(mode_text)
                .bind(id)
                .execute(&mut **tx)
                .await?;
            (id, Some("new_issue"), true)
        }
    };
    if let (Some(event_id), Some(received_at)) = (inst.expect_event_id, inst.expect_received_at) {
        // An instance that was unmet and then turned out wrong moves to the wrong issue.
        sqlx::query(
            "INSERT INTO issue_occurrences (tenant_id, project_id, event_id, issue_id, occurred_at, received_at, release, environment, session_id, subject_id,
                                            platform, operation_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, NULLIF($8, ''), $9, $10, $11, $12)
             ON CONFLICT (project_id, event_id) DO UPDATE SET issue_id = EXCLUDED.issue_id",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(event_id)
        .bind(issue_id)
        .bind(inst.expected_at.unwrap_or(received_at))
        .bind(received_at)
        .bind(release)
        .bind(environment)
        .bind(inst.session_id)
        .bind(&inst.subject_id)
        .bind(platform)
        .bind(inst.operation_id)
        .execute(&mut **tx)
        .await?;
    }
    sqlx::query("UPDATE outcome_instances SET issue_id = $5 WHERE project_id = $1 AND name = $2 AND environment = $3 AND expect_event_id = $4")
        .bind(project_id)
        .bind(name)
        .bind(environment)
        .bind(inst.expect_event_id)
        .bind(issue_id)
        .execute(&mut **tx)
        .await?;
    let detail = json!({ "outcome": { "name": name, "mode": mode_text, "release": release, "critical": inst.critical,
                                      "within_seconds": inst.within_ms.map(|ms| ms / 1000),
                                      "path": inst.path.as_ref().and_then(|p| p.get("kind")).cloned(),
                                      "fields": check.map(|c| json!(c.mismatched)), "state": check.and_then(|c| c.state_not_allowed.clone()) } });
    let cause = alerts::AlertCause { subject: inst.subject_id.as_deref(), received_at: inst.expect_received_at.unwrap_or(now) };
    let env = Some(environment).filter(|e| !e.is_empty());
    if let Some(trigger) = lifecycle {
        alerts::fan_out_for_event(tx, tenant_id, project_id, issue_id, trigger, env, Some(&detail), cause).await?;
    }
    if incident {
        alerts::fan_out_for_event(tx, tenant_id, project_id, issue_id, "outcome", env, Some(&detail), cause).await?;
        sqlx::query("UPDATE outcome_issues SET alerted_at = $2 WHERE issue_id = $1").bind(issue_id).bind(now).execute(&mut **tx).await?;
    }
    priority::mark_dirty(tx, tenant_id, project_id, issue_id, 0.0).await?;
    Ok(issue_id)
}

// ---------------------------------------------------------------------------------------------
// The sweeper
// ---------------------------------------------------------------------------------------------

/// One runtime's drop counters as its health reports carried them, in time order.
struct Report {
    at: DateTime<Utc>,
    lost: i64,
    sampled_out: i64,
    by_reason: BTreeMap<String, i64>,
}

/// (from, to, increase by reason, sampled_out increase) of one runtime's counters.
type Interval = (DateTime<Utc>, DateTime<Utc>, BTreeMap<String, i64>, i64);

/// What a fulfilling side could have lost: per runtime, the windows between two health reports
/// in which a loss counter rose (the drop happened somewhere in that interval).
struct LossIndex {
    intervals: Vec<Interval>,
    truncated: bool,
    /// Quota refusals / server sampling of the fulfilling kind, per minute.
    server: Vec<(DateTime<Utc>, String, String, i64)>,
}

async fn loss_index(tx: &mut Tx, project_id: Uuid, environment: &str, platforms: &[String], since: DateTime<Utc>, kinds: &[&str]) -> Result<LossIndex> {
    let rows = sqlx::query(
        "SELECT runtime_id, occurred_at, payload #> '{attributes,dropped}' AS dropped FROM events
         WHERE project_id = $1 AND kind = 'health' AND name = 'sdk.health' AND received_at >= $2 AND COALESCE(environment, '') = $3
           AND (cardinality($4::text[]) = 0 OR COALESCE(platform, '') = ANY($4)) AND runtime_id IS NOT NULL
         ORDER BY runtime_id, occurred_at LIMIT $5",
    )
    .bind(project_id)
    // The report before the window says where the counters stood.
    .bind(since - Duration::hours(6))
    .bind(environment)
    .bind(platforms)
    .bind(MAX_HEALTH_REPORTS + 1)
    .fetch_all(&mut **tx)
    .await?;
    let truncated = rows.len() as i64 > MAX_HEALTH_REPORTS;
    let mut by_runtime: BTreeMap<Uuid, Vec<Report>> = BTreeMap::new();
    for r in rows.iter().take(MAX_HEALTH_REPORTS as usize) {
        let dropped: Option<Value> = r.get("dropped");
        let mut rep = Report { at: r.get("occurred_at"), lost: 0, sampled_out: 0, by_reason: BTreeMap::new() };
        for (reason, n) in dropped.as_ref().and_then(Value::as_object).into_iter().flatten().take(64) {
            let Some(n) = n.as_i64().filter(|n| (0..1_000_000_000_000).contains(n)) else { continue };
            if reason == "sampled_out" {
                rep.sampled_out += n;
            } else if outcome::loses_outcome_events(reason) {
                rep.lost += n;
                rep.by_reason.insert(reason.chars().take(64).collect(), n);
            }
        }
        by_runtime.entry(r.get("runtime_id")).or_default().push(rep);
    }
    let mut intervals = Vec::new();
    for reports in by_runtime.values() {
        // The first report of a runtime counts from the runtime's start: an increase before it
        // is unknown in time, so it covers everything up to that report.
        let mut prev: Option<&Report> = None;
        for rep in reports {
            let (from, base_lost, base_sampled, base_reasons) = match prev {
                Some(p) => (p.at, p.lost, p.sampled_out, p.by_reason.clone()),
                None => (rep.at - Duration::hours(6), 0, 0, BTreeMap::new()),
            };
            let rose = rep.lost > base_lost || rep.sampled_out > base_sampled;
            // A counter that went down is a restarted runtime with the same id: its whole value is new.
            let reset = rep.lost < base_lost || rep.sampled_out < base_sampled;
            if rose || reset {
                let mut inc = BTreeMap::new();
                for (reason, n) in &rep.by_reason {
                    let d = if reset { *n } else { n - base_reasons.get(reason).copied().unwrap_or(0) };
                    if d > 0 {
                        inc.insert(reason.clone(), d);
                    }
                }
                let sampled = if reset { rep.sampled_out } else { (rep.sampled_out - base_sampled).max(0) };
                if !inc.is_empty() || sampled > 0 {
                    intervals.push((from, rep.at, inc, sampled));
                }
            }
            prev = Some(rep);
        }
    }
    let mut server = Vec::new();
    if !kinds.is_empty() {
        let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        for r in sqlx::query(
            "SELECT bucket, kind, reason, count FROM ingest_drops WHERE project_id = $1 AND bucket >= date_trunc('minute', $2::timestamptz) AND kind = ANY($3)",
        )
        .bind(project_id)
        .bind(since)
        .bind(&kinds)
        .fetch_all(&mut **tx)
        .await?
        {
            server.push((r.get("bucket"), r.get("kind"), r.get("reason"), r.get("count")));
        }
    }
    Ok(LossIndex { intervals, truncated, server })
}

impl LossIndex {
    fn over(&self, from: DateTime<Utc>, to: DateTime<Utc>, rule: bool) -> Loss {
        let mut loss = Loss { not_assessed: self.truncated, ..Default::default() };
        for (a, b, inc, sampled) in &self.intervals {
            if *b < from || *a > to {
                continue;
            }
            for (reason, n) in inc {
                *loss.sdk_dropped.entry(reason.clone()).or_insert(0) += n;
            }
            if rule {
                loss.sdk_sampled_out += sampled;
            }
        }
        for (bucket, _, reason, n) in &self.server {
            if *bucket + Duration::minutes(1) < from || *bucket > to {
                continue;
            }
            match reason.as_str() {
                "sampled" => loss.server_sampled += n,
                _ => loss.quota_refused += n,
            }
        }
        loss
    }
}

struct Due {
    project_id: Uuid,
    name: String,
    environment: String,
    key_digest: String,
    inst: InstanceRow,
}

impl Db {
    /// Judges every expectation of the tenant whose deadline plus `settle_secs` passed before
    /// `now` without a fulfilment, in bounded transactions (each complete and idempotent by
    /// itself: an instance is only taken while it is still pending). Removes orphans past their
    /// wait. Returns the instances judged.
    pub async fn sweep_outcomes(&self, tenant_id: Uuid, now: DateTime<Utc>, settle_secs: f64, eval_delay_secs: f64) -> Result<usize> {
        let mut total = 0;
        for _ in 0..SWEEP_MAX_BATCHES {
            let mut tx = self.tenant_tx(tenant_id).await?;
            let (n, scopes) = sweep_batch(&mut tx, tenant_id, now, settle_secs).await?;
            tx.commit().await?;
            // A verdict changes a rate without an event arriving: ask for the release's
            // evaluation — after the commit, as the flow sweeper does.
            if !scopes.is_empty() {
                let mut tx = self.tenant_tx(tenant_id).await?;
                for (project_id, environment, platform, release) in &scopes {
                    let scope = Scope { environment, platform, release };
                    if !crate::regressions::request_evaluation(&mut tx, tenant_id, *project_id, &scope, eval_delay_secs).await? {
                        crate::flows::request_evaluation_after_observation(&mut tx, tenant_id, *project_id, &scope, eval_delay_secs).await?;
                    }
                }
                tx.commit().await?;
            }
            total += n;
            if n < SWEEP_BATCH as usize {
                break;
            }
        }
        let mut tx = self.tenant_tx(tenant_id).await?;
        sqlx::query("DELETE FROM outcome_instances WHERE ctid IN (SELECT ctid FROM outcome_instances WHERE verdict = 'orphan' AND created_at < $1 LIMIT 1000)")
            .bind(now - Duration::days(outcome::ORPHAN_TTL_DAYS))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(total)
    }

    /// Arms the sweeper of every tenant with open expectations and no live sweeper.
    pub async fn ensure_outcome_sweepers(&self) -> Result<u64> {
        let mut created = 0;
        for tenant_id in self.list_tenant_ids().await? {
            let mut tx = self.tenant_tx(tenant_id).await?;
            created += sqlx::query(
                "INSERT INTO jobs (tenant_id, kind) SELECT $1, $2 WHERE EXISTS (SELECT 1 FROM outcome_instances WHERE verdict IN ('pending', 'orphan'))
                 ON CONFLICT DO NOTHING",
            )
            .bind(tenant_id)
            .bind(KIND_SWEEP_OUTCOMES)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
        }
        Ok(created)
    }
}

type ScopeKey = (Uuid, String, String, String);

async fn sweep_batch(tx: &mut Tx, tenant_id: Uuid, now: DateTime<Utc>, settle_secs: f64) -> Result<(usize, Vec<ScopeKey>)> {
    let sql = format!(
        "SELECT project_id, name, environment, key_digest, {INSTANCE_COLUMNS} FROM outcome_instances
         WHERE verdict = 'pending' AND deadline_at < $1 - make_interval(secs => $2)
         ORDER BY deadline_at LIMIT $3 FOR UPDATE SKIP LOCKED"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(now).bind(settle_secs).bind(SWEEP_BATCH).fetch_all(&mut **tx).await?;
    let due: Vec<Due> = rows
        .iter()
        .map(|r| Due {
            project_id: r.get("project_id"),
            name: r.get("name"),
            environment: r.get("environment"),
            key_digest: r.get("key_digest"),
            inst: instance_of(r),
        })
        .collect();
    if due.is_empty() {
        return Ok((0, Vec::new()));
    }
    // What each expectation is (source, rule, learned fulfilling side), once per batch.
    let mut expectations: HashMap<(Uuid, String), (String, Option<Rule>, Value)> = HashMap::new();
    let mut indexes: HashMap<(Uuid, String, String), LossIndex> = HashMap::new();
    let mut route_ran: HashMap<(Uuid, String, i64), bool> = HashMap::new();
    let mut deltas = Deltas::default();
    let mut scopes: Vec<ScopeKey> = Vec::new();
    for d in &due {
        let key = (d.project_id, d.name.clone());
        if !expectations.contains_key(&key) {
            let r = sqlx::query("SELECT source, rule, fulfilled_by FROM outcome_expectations WHERE project_id = $1 AND name = $2")
                .bind(d.project_id)
                .bind(&d.name)
                .fetch_optional(&mut **tx)
                .await?;
            let v = r
                .map(|r| {
                    (r.get::<String, _>("source"), r.get::<Option<Value>, _>("rule").and_then(|v| Rule::from_json(&v).ok()), r.get::<Value, _>("fulfilled_by"))
                })
                .unwrap_or(("sdk".into(), None, json!({})));
            expectations.insert(key.clone(), v);
        }
        let (source, rule, fulfilled_by) = &expectations[&key];
        let is_rule = source == "rule";
        let mut platforms: Vec<String> = fulfilled_by["platforms"].as_object().map(|m| m.keys().cloned().collect()).unwrap_or_default();
        platforms.sort();
        let kinds: Vec<&str> = match rule {
            Some(r) if is_rule => vec![if r.fulfil.kind == "span" { "span" } else { "domain" }],
            _ => vec![],
        };
        let idx_key = (d.project_id, d.environment.clone(), format!("{}|{}", platforms.join(","), kinds.join(",")));
        if !indexes.contains_key(&idx_key) {
            let since = due.iter().filter(|x| x.project_id == d.project_id).filter_map(|x| x.inst.expected_at).min().unwrap_or(now);
            indexes.insert(idx_key.clone(), loss_index(tx, d.project_id, &d.environment, &platforms, since, &kinds).await?);
        }
        let expected_at = d.inst.expected_at.unwrap_or(now);
        let loss = indexes[&idx_key].over(expected_at, now, is_rule);
        let verdict = outcome::verdict_when_missing(&loss);
        // The path that did happen (unmet only: an unknown one says what was lost instead).
        let mut path = Value::Null;
        if verdict == Verdict::Unmet {
            let mut facts = PathFacts { traced: d.inst.trace_id.is_some(), ..Default::default() };
            let until = d.inst.deadline_at.unwrap_or(now) + Duration::seconds(settle_secs as i64);
            if d.inst.trace_id.is_some() || d.inst.operation_id.is_some() {
                let trail = sqlx::query(
                    "SELECT kind, payload #>> '{span,kind}' AS span_kind, payload #>> '{span,status}' AS status,
                            COALESCE(payload #>> '{attributes,route}', name) AS route
                     FROM events
                     WHERE project_id = $1 AND received_at >= $2 AND received_at <= $3 + interval '10 minutes' AND occurred_at >= $2 - interval '5 seconds'
                       AND (($4::text IS NOT NULL AND trace_id = $4) OR ($5::uuid IS NOT NULL AND operation_id = $5))
                       AND kind IN ('span', 'error', 'crash')
                     LIMIT 500",
                )
                .bind(d.project_id)
                .bind(expected_at)
                .bind(until)
                .bind(&d.inst.trace_id)
                .bind(d.inst.operation_id)
                .fetch_all(&mut **tx)
                .await?;
                for e in &trail {
                    let kind: String = e.get("kind");
                    if kind != "span" {
                        facts.errors += 1;
                        continue;
                    }
                    if e.get::<Option<String>, _>("span_kind").as_deref() != Some("consumer") {
                        continue;
                    }
                    match e.get::<Option<String>, _>("status").as_deref() {
                        Some("error") => facts.jobs_failed += 1,
                        _ => facts.jobs_ok += 1,
                    }
                    if let Some(r) = e.get::<Option<String>, _>("route")
                        && facts.job_routes.len() < 4
                        && !facts.job_routes.contains(&r)
                    {
                        facts.job_routes.push(r);
                    }
                }
            }
            // The route fulfilments of this expectation came from, learned; did it run at all?
            let route = fulfilled_by["routes"].as_object().and_then(|m| m.iter().max_by(|a, b| a.1.as_str().cmp(&b.1.as_str())).map(|(k, _)| k.clone()));
            if let Some(r) = &route {
                let minute = expected_at.timestamp() / 60;
                let k = (d.project_id, r.clone(), minute);
                if !route_ran.contains_key(&k) {
                    let ran: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM events WHERE project_id = $1 AND received_at >= $2 AND received_at <= $3 AND kind = 'span'
                                          AND payload #>> '{attributes,route}' = $4)",
                    )
                    .bind(d.project_id)
                    .bind(expected_at)
                    .bind((expected_at + Duration::seconds(ROUTE_ACTIVITY_WINDOW_SECS)).min(now))
                    .bind(r)
                    .fetch_one(&mut **tx)
                    .await?;
                    route_ran.insert(k.clone(), ran);
                }
                facts.fulfilling_route = route.clone();
                facts.fulfilling_route_ran = route_ran.get(&k).copied();
            }
            let (kind, sentence) = outcome::explain_path(&d.name, &facts);
            path = json!({ "kind": kind.as_str(), "sentence": sentence, "jobs_ok": facts.jobs_ok, "jobs_failed": facts.jobs_failed,
                           "job_routes": facts.job_routes, "errors": facts.errors, "traced": facts.traced,
                           "fulfilling_route": facts.fulfilling_route, "fulfilling_route_ran": facts.fulfilling_route_ran });
        }
        sqlx::query(
            "UPDATE outcome_instances SET verdict = $5, first_verdict = $5, judged_at = $6, path = $7, loss = $8, updated_at = $6
             WHERE project_id = $1 AND name = $2 AND environment = $3 AND key_digest = $4 AND verdict = 'pending'",
        )
        .bind(d.project_id)
        .bind(&d.name)
        .bind(&d.environment)
        .bind(&d.key_digest)
        .bind(verdict.as_str())
        .bind(now)
        .bind(Some(&path).filter(|p| !p.is_null()))
        .bind(loss.possible().then(|| loss.to_json()))
        .execute(&mut **tx)
        .await?;
        if verdict == Verdict::Unmet {
            let inst = InstanceRow { path: Some(path.clone()), ..d.inst.clone() };
            raise(tx, tenant_id, d.project_id, &d.name, &d.environment, &inst, Verdict::Unmet, None, now).await?;
        }
        if let Some(b) = d.inst.bucket_at {
            deltas.verdict(bucket_key(d.project_id, &d.environment, &d.inst.platform, &d.inst.release, &d.name, b), verdict, 1);
        }
        let scope = (d.project_id, d.environment.clone(), d.inst.platform.clone(), d.inst.release.clone());
        if !d.inst.release.is_empty() && !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
    deltas.write(tx, tenant_id).await?;
    Ok((due.len(), scopes))
}

// ---------------------------------------------------------------------------------------------
// Fix verification (docs/adr/0039 §Fix verification)
// ---------------------------------------------------------------------------------------------

/// Settled instances (and failures) of an expectation in an environment, in the fix-carrying
/// releases (`fix_release` and those first seen after it; every release without one).
async fn settled_in(tx: &mut Tx, project_id: Uuid, name: &str, environment: &str, fix_release: Option<&str>) -> Result<(i64, i64)> {
    let r = sqlx::query(
        "SELECT COALESCE(sum(b.met + b.late + b.unmet + b.wrong), 0)::bigint AS settled, COALESCE(sum(b.unmet + b.wrong), 0)::bigint AS failed
         FROM outcome_buckets b
         WHERE b.project_id = $1 AND b.name = $2 AND b.environment = $3
           AND ($4::text IS NULL OR b.release = $4
                OR (SELECT r.first_seen_at FROM releases r WHERE r.project_id = $1 AND r.release = b.release)
                   >= (SELECT r.first_seen_at FROM releases r WHERE r.project_id = $1 AND r.release = $4))",
    )
    .bind(project_id)
    .bind(name)
    .bind(environment)
    .bind(fix_release)
    .fetch_one(&mut **tx)
    .await?;
    Ok((r.get("settled"), r.get("failed")))
}

/// The baseline of an outcome issue when it is resolved: its expectation's failure rate before,
/// and how many settled instances the fix-carrying releases had at that moment. `None` for any
/// other issue.
pub async fn fix_baseline(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, fix_release: Option<&str>) -> Result<Option<Value>> {
    let Some(o) = sqlx::query("SELECT name, environment, mode FROM outcome_issues WHERE project_id = $1 AND issue_id = $2")
        .bind(project_id)
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    let (name, environment, mode): (String, String, String) = (o.get("name"), o.get("environment"), o.get("mode"));
    let (settled_before, failed_before) = settled_in(tx, project_id, &name, &environment, None).await?;
    let (eligible, _) = settled_in(tx, project_id, &name, &environment, fix_release).await?;
    // Relevant traffic is the expectation itself: `max(30, ⌈3 ÷ pre-fix failure rate⌉)` settled
    // instances, the rule of ADR 0030 §6 with instances as runs.
    let required = argus_domain::regression::required_exposure(argus_domain::regression::Basis::Sessions, failed_before, settled_before);
    Ok(Some(json!({
        "fix_release": fix_release,
        "basis": "outcome_instances",
        "scopes": [],
        "affected_before": failed_before,
        "exposure_before": settled_before,
        "eligible_at_resolve": { "sessions": 0, "events": 0 },
        "required_exposure": required,
        "relevant_flow": null,
        "outcome": { "name": name, "environment": environment, "mode": mode, "failed_before": failed_before, "settled_before": settled_before,
                     "eligible_settled_at_resolve": eligible, "required_settled": required },
    })))
}

/// Where the fix of an outcome issue stands: `verified` only once the fix-carrying releases
/// settled enough instances of the expectation since the fix without a failure (a failure
/// reopens the issue: `recurred`), and none of them was `unknown` (a failure may hide there).
pub async fn fix_state(
    tx: &mut Tx,
    project_id: Uuid,
    baseline: &Value,
    recurred: bool,
    fix_release: Option<&str>,
    resolved_at: Option<DateTime<Utc>>,
) -> Result<Value> {
    let o = &baseline["outcome"];
    let (name, environment) = (o["name"].as_str().unwrap_or(""), o["environment"].as_str().unwrap_or(""));
    let (now, _) = settled_in(tx, project_id, name, environment, fix_release).await?;
    let since = (now - o["eligible_settled_at_resolve"].as_i64().unwrap_or(0)).max(0);
    let required = o["required_settled"].as_i64();
    let unknown: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM outcome_instances WHERE project_id = $1 AND name = $2 AND environment = $3 AND verdict = 'unknown' AND judged_at >= $4",
    )
    .bind(project_id)
    .bind(name)
    .bind(environment)
    .bind(resolved_at.unwrap_or_else(Utc::now))
    .fetch_one(&mut **tx)
    .await?;
    let mut state = argus_domain::regression::fix_state(recurred, required, since);
    let mut held_back: Option<&str> = None;
    if unknown > 0 && matches!(state, argus_domain::regression::FixState::Verified | argus_domain::regression::FixState::AwaitingTraffic) {
        state = argus_domain::regression::FixState::AwaitingTraffic;
        held_back = Some("telemetry_loss");
    } else if state == argus_domain::regression::FixState::AwaitingTraffic && required.is_some() {
        held_back = Some("relevant_traffic");
    }
    let reason = match state {
        argus_domain::regression::FixState::Recurred => "The expectation failed again after the fix, in the fixed release or a later one.".to_string(),
        argus_domain::regression::FixState::Verified => {
            format!("{since} instances of {name} settled in the fixed release (and later ones) since the fix, all met: the chain completes again.")
        }
        _ if held_back == Some("telemetry_loss") => format!(
            "{unknown} instance(s) of {name} since the fix are unknown (their fulfilment may have been lost with dropped telemetry): a failure may be among them."
        ),
        _ if required.is_none() => {
            "No pre-fix failure rate is known for this expectation, so the traffic that would verify the fix cannot be defined.".to_string()
        }
        _ => format!("{since} of the {} settled instances of {name} needed since the fix so far.", required.unwrap_or(0)),
    };
    Ok(json!({
        "state": state.as_str(),
        "held_back_by": held_back,
        "relevant_traffic": { "outcome": name, "environment": Some(environment).filter(|e| !e.is_empty()), "required_instances": required,
                              "settled_since_fix": since, "remaining_instances": required.map(|r| (r - since).max(0)),
                              "unknown_since_fix": unknown },
        "required_exposure": required,
        "exposure_since_fix": since,
        "remaining_exposure": required.map(|r| (r - since).max(0)),
        "basis": "outcome_instances",
        "reason": reason,
    }))
}

// ---------------------------------------------------------------------------------------------
// Settings (API)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// `Some(Some(rule))` sets the rule (the expectation becomes rule-based), `Some(None)` is
    /// refused for a rule-based one (disable it instead), `None` keeps what is there.
    pub rule: Option<Rule>,
    pub enabled: Option<bool>,
    pub critical: Option<bool>,
    pub store_keys: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    Created,
    Updated,
    /// No such expectation and no rule to create it from.
    NotFound,
    TooMany,
    /// A rule for a name the SDK already declares: one name, one source.
    DeclaredBySdk,
}

/// Creates a rule-based expectation, or changes the settings of an existing one.
pub async fn put(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, name: &str, s: &Settings, now: DateTime<Utc>) -> Result<Put> {
    let existing: Option<String> = sqlx::query_scalar("SELECT source FROM outcome_expectations WHERE project_id = $1 AND name = $2 FOR UPDATE")
        .bind(project_id)
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?;
    let created = match (&existing, &s.rule) {
        (None, None) => return Ok(Put::NotFound),
        (Some(src), Some(_)) if src == "sdk" => return Ok(Put::DeclaredBySdk),
        (None, Some(rule)) => {
            let rules: i64 = sqlx::query_scalar("SELECT count(*) FROM outcome_expectations WHERE project_id = $1 AND source = 'rule'")
                .bind(project_id)
                .fetch_one(&mut **tx)
                .await?;
            let all: i64 = sqlx::query_scalar("SELECT count(*) FROM outcome_expectations WHERE project_id = $1").bind(project_id).fetch_one(&mut **tx).await?;
            if rules >= outcome::MAX_RULES_PER_PROJECT || all >= outcome::MAX_EXPECTATIONS_PER_PROJECT {
                return Ok(Put::TooMany);
            }
            sqlx::query(
                "INSERT INTO outcome_expectations (tenant_id, project_id, name, source, rule, critical, first_seen_at, last_seen_at)
                 VALUES ($1, $2, $3, 'rule', $4, $5, $6, $6)",
            )
            .bind(tenant_id)
            .bind(project_id)
            .bind(name)
            .bind(rule.to_json())
            .bind(rule.critical)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            true
        }
        _ => false,
    };
    sqlx::query(
        "UPDATE outcome_expectations SET rule = COALESCE($3, rule), enabled = COALESCE($4, enabled),
                critical = COALESCE($5, critical), store_keys = COALESCE($6, store_keys), updated_at = $7
         WHERE project_id = $1 AND name = $2",
    )
    .bind(project_id)
    .bind(name)
    .bind(s.rule.as_ref().map(Rule::to_json))
    .bind(s.enabled)
    .bind(s.critical.or(s.rule.as_ref().map(|r| r.critical)))
    .bind(s.store_keys)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    forget_rules(project_id);
    Ok(if created { Put::Created } else { Put::Updated })
}

// ---------------------------------------------------------------------------------------------
// Retention, deletion
// ---------------------------------------------------------------------------------------------

/// Instances older than the occurrence ledger, buckets older than the release rollups (90 days).
pub async fn retention(tx: &mut Tx, now: DateTime<Utc>) -> Result<(u64, u64)> {
    let instances = sqlx::query("DELETE FROM outcome_instances WHERE created_at < $1 AND verdict NOT IN ('pending', 'orphan')")
        .bind(now - Duration::days(INSTANCE_RETENTION_DAYS))
        .execute(&mut **tx)
        .await?
        .rows_affected();
    let buckets = sqlx::query("DELETE FROM outcome_buckets WHERE bucket_at < $1").bind(now - Duration::days(90)).execute(&mut **tx).await?.rows_affected();
    Ok((instances, buckets))
}

/// A deleted subject's instances (they name its subject and sessions). The counters keep their
/// numbers: they carry no identity.
pub async fn forget_subject(tx: &mut Tx, project_id: Uuid, subject_id: &str, sessions: &[Uuid]) -> Result<u64> {
    Ok(sqlx::query("DELETE FROM outcome_instances WHERE project_id = $1 AND (subject_id = $2 OR session_id = ANY($3))")
        .bind(project_id)
        .bind(subject_id)
        .bind(sessions)
        .execute(&mut **tx)
        .await?
        .rows_affected())
}

pub mod read;

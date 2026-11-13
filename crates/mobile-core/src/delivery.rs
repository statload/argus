//! Delivery state: queue → batch → (the platform sends it) → per-event results, wire-v1 §7–§9.
//!
//! The same decisions as `DeliveryEngine` in `packages/sdk-core/src/delivery.ts`, without its
//! promises and timers: the core performs no network I/O and owns no clock, timer or random
//! source (ADR 0009). The platform drives it:
//!
//! ```text
//! enqueue(event)            → wake_at        arm one timer for `wake_at`
//! next(now)                 → Send { body }  POST it with URLSession / HttpURLConnection
//!                           | Wait { wake_at }
//! complete(outcome, now)    → continue?      true: call `next` again; false: arm the timer
//! ```
//!
//! Invariants (the engine's): a record leaves the queue only after the server confirmed it, or it
//! is terminally rejected / expired / evicted, each counted by reason; an event id never changes
//! across retries; a retried identical batch reuses its `batch_id`.
#![forbid(unsafe_code)]

use crate::batch::build_batch;
use crate::fit::{fit_event, max_bytes_for, priority_of};
use crate::json::{self, Object, Value, js_string};
use crate::limits;
use crate::queue::{Queue, Record};
use crate::time::{iso_from_ms, parse_iso_ms};

#[derive(Clone, Debug, PartialEq)]
pub struct DeliveryConfig {
    pub flush_interval_ms: f64,
    pub flush_at: f64,
    pub batch_bytes: f64,
    pub max_batch_events: f64,
    pub max_spool_bytes: f64,
    pub max_spool_events: f64,
    pub ttl_normal_ms: f64,
    pub ttl_error_ms: f64,
    pub request_timeout_ms: f64,
    pub retry_base_ms: f64,
    pub retry_cap_ms: f64,
    pub circuit_base_ms: f64,
    pub circuit_cap_ms: f64,
}

impl Default for DeliveryConfig {
    /// `DEFAULT_DELIVERY_CONFIG`.
    fn default() -> Self {
        DeliveryConfig {
            flush_interval_ms: limits::FLUSH_INTERVAL_MS as f64,
            flush_at: limits::FLUSH_AT_EVENTS as f64,
            batch_bytes: limits::BATCH_TARGET_BYTES as f64,
            max_batch_events: limits::FLUSH_AT_EVENTS as f64,
            max_spool_bytes: limits::SPOOL_MAX_BYTES as f64,
            max_spool_events: limits::SPOOL_MAX_EVENTS as f64,
            ttl_normal_ms: limits::TTL_NORMAL_MS as f64,
            ttl_error_ms: limits::TTL_ERROR_MS as f64,
            request_timeout_ms: limits::REQUEST_TIMEOUT_MS as f64,
            retry_base_ms: limits::RETRY_BASE_MS as f64,
            retry_cap_ms: limits::RETRY_CAP_MS as f64,
            circuit_base_ms: limits::CIRCUIT_BASE_MS as f64,
            circuit_cap_ms: limits::CIRCUIT_CAP_MS as f64,
        }
    }
}

impl DeliveryConfig {
    /// Overrides from the JSON form of the SDK's `DeliveryConfig` (same camelCase names). A field
    /// that is absent, not a number or negative keeps its default.
    pub fn from_json(v: Option<&Value>) -> Self {
        let mut c = DeliveryConfig::default();
        let Some(o) = v.and_then(Value::as_object) else {
            return c;
        };
        let set = |name: &str, slot: &mut f64| {
            if let Some(n) = o.get(name).and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0) {
                *slot = n;
            }
        };
        set("flushIntervalMs", &mut c.flush_interval_ms);
        set("flushAt", &mut c.flush_at);
        set("batchBytes", &mut c.batch_bytes);
        set("maxBatchEvents", &mut c.max_batch_events);
        set("maxSpoolBytes", &mut c.max_spool_bytes);
        set("maxSpoolEvents", &mut c.max_spool_events);
        set("ttlNormalMs", &mut c.ttl_normal_ms);
        set("ttlErrorMs", &mut c.ttl_error_ms);
        set("requestTimeoutMs", &mut c.request_timeout_ms);
        set("retryBaseMs", &mut c.retry_base_ms);
        set("retryCapMs", &mut c.retry_cap_ms);
        set("circuitBaseMs", &mut c.circuit_base_ms);
        set("circuitCapMs", &mut c.circuit_cap_ms);
        c
    }
}

/// Counters of `HealthState` that delivery writes.
#[derive(Clone, Debug, Default)]
pub struct Health {
    /// Every drop by reason, in first-seen order (`overflow_low`, `ttl_expired`, `rejected:<reason>`, …).
    pub dropped: Object,
    pub delivered: f64,
    pub last_success_at: Option<f64>,
    pub last_failure: Option<String>,
    pub consecutive_failures: f64,
    pub circuit_open: bool,
    pub sdk_errors: f64,
}

impl Health {
    pub fn drop(&mut self, reason: &str, n: u64) {
        if n == 0 {
            return;
        }
        let current = self.dropped.get(reason).and_then(Value::as_f64).unwrap_or(0.0);
        self.dropped.set(reason, current + n as f64);
    }

    fn failure(&mut self, code: &str) {
        self.last_failure = Some(code.to_owned());
        self.consecutive_failures += 1.0;
    }

    fn success(&mut self, now_ms: f64, delivered: usize) {
        self.last_success_at = Some(now_ms);
        self.consecutive_failures = 0.0;
        self.circuit_open = false;
        self.delivered += delivered as f64;
    }
}

const OVERFLOW_REASON: [&str; 4] = ["overflow_low", "overflow_normal", "overflow_error", "overflow_crash"];
const MAX_ROUNDS_PER_CYCLE: u32 = 200;
const MIN_RETRY_MS: f64 = 50.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Enqueued {
    Queued {
        event_id: String,
        bytes: usize,
    },
    /// Not queued; the reason is also counted in health (`too_large`, `spool_error`) or, for an
    /// event the SDK would have thrown on, as an SDK error (`invalid_event`).
    Dropped {
        reason: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// POST `body` to `{base}/v1/events`, then report the outcome with `complete`.
    Send { batch_id: String, body: String, event_ids: Vec<String> },
    /// Nothing to send now. `wake_at` is the monotonic time of the next attempt, if one is due.
    Wait,
    /// A batch is on the wire; its outcome has not been reported yet.
    Busy,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// The server answered. `body` is the response body of a 200; `retry_after_ms` the parsed
    /// `Retry-After` header.
    Response { status: f64, body: Option<String>, retry_after_ms: Option<f64> },
    /// Network error or timeout: delivery state unknown, retry with the same event ids.
    NetworkError { timeout: bool },
}

struct Cycle {
    ignore_backoff: bool,
    round: u32,
    failed: bool,
    in_flight: Option<Vec<String>>,
}

pub struct Engine {
    pub config: DeliveryConfig,
    pub queue: Queue,
    pub health: Health,
    sdk: Object,
    backoff_until: f64,
    circuit_until: f64,
    failures: u32,
    auth_failures: u32,
    batch_limit: f64,
    last_batch: Option<(String, String)>,
    /// Monotonic time the platform's timer is armed for.
    timer_due: Option<f64>,
    cycle: Option<Cycle>,
    closed: bool,
}

/// Validated shape of a 200 body (`parseBatchResponse`): an object whose `results` is an array of
/// objects with a string `status`. Anything else is an unknown delivery state.
fn parse_batch_response(body: Option<&str>) -> Option<Vec<Object>> {
    let parsed = json::parse(body?).ok()?;
    let results = parsed.get("results")?.as_array()?;
    let mut out = Vec::with_capacity(results.len());
    for item in results {
        let item = item.as_object()?;
        item.get("status")?.as_str()?;
        out.push(item.clone());
    }
    Some(out)
}

impl Engine {
    pub fn new(config: DeliveryConfig, sdk: Object, queue: Queue) -> Self {
        let batch_limit = config.max_batch_events.min(limits::MAX_BATCH_EVENTS as f64);
        Engine {
            config,
            queue,
            health: Health::default(),
            sdk,
            backoff_until: 0.0,
            circuit_until: 0.0,
            failures: 0,
            auth_failures: 0,
            batch_limit,
            last_batch: None,
            timer_due: None,
            cycle: None,
            closed: false,
        }
    }

    /// Monotonic time at which the platform must call `next` again (`None`: no timer needed).
    pub fn wake_at(&self) -> Option<f64> {
        self.timer_due
    }

    pub fn circuit_open(&self, mono: f64) -> bool {
        mono < self.circuit_until
    }

    /// Earliest monotonic time at which a send may be attempted.
    fn blocked_until(&self, ignore_backoff: bool) -> f64 {
        self.circuit_until.max(if ignore_backoff { 0.0 } else { self.backoff_until })
    }

    fn schedule(&mut self, delay_ms: f64, mono: f64) {
        if self.closed {
            return;
        }
        let due = (mono + delay_ms).max(self.blocked_until(false));
        if self.timer_due.is_some_and(|t| t <= due) {
            return;
        }
        self.timer_due = Some(due);
    }

    /// Spools an already-scrubbed event: fit → record → put → prune when over the cap.
    pub fn enqueue(&mut self, event: Object, wall: f64, mono: f64) -> Enqueued {
        let max = max_bytes_for(&event);
        let fitted = match fit_event(event, max) {
            Ok(Some(f)) => f,
            Ok(None) => {
                self.health.drop("too_large", 1);
                return Enqueued::Dropped { reason: "too_large" };
            }
            Err(_) => {
                self.health.sdk_errors += 1.0;
                return Enqueued::Dropped { reason: "invalid_event" };
            }
        };
        let (Some(id), Some(kind)) =
            (fitted.event.get("event_id").and_then(Value::as_str).filter(|i| !i.is_empty()), fitted.event.get("kind").and_then(Value::as_str))
        else {
            self.health.sdk_errors += 1.0;
            return Enqueued::Dropped { reason: "invalid_event" };
        };
        let occurred = fitted.event.get("occurred_at").and_then(Value::as_str).and_then(parse_iso_ms).map(|t| t as f64);
        let ttl = if kind == "error" || kind == "crash" { self.config.ttl_error_ms } else { self.config.ttl_normal_ms };
        let record = Record {
            id: id.to_owned(),
            kind: kind.to_owned(),
            priority: priority_of(&fitted.event),
            bytes: fitted.bytes as u64,
            created_at: wall,
            // A timestamp from the future must not extend the record's life.
            expires_at: occurred.filter(|o| *o <= wall).unwrap_or(wall) + ttl,
            event_json: fitted.json,
        };
        let queued = Enqueued::Queued { event_id: record.id.clone(), bytes: fitted.bytes };
        if self.queue.put(vec![record]).is_err() {
            self.health.drop("spool_error", 1);
            return Enqueued::Dropped { reason: "spool_error" };
        }
        let (count, bytes) = self.queue.size();
        let (count, bytes) = (count as f64, bytes as f64);
        if (bytes > self.config.max_spool_bytes || count > self.config.max_spool_events) && self.prune(wall).is_err() {
            self.health.drop("spool_error", 1);
            return queued;
        }
        let urgent = count >= self.config.flush_at || bytes >= self.config.batch_bytes;
        self.schedule(if urgent { 0.0 } else { self.config.flush_interval_ms }, mono);
        queued
    }

    fn prune(&mut self, wall: f64) -> std::io::Result<()> {
        let res = self.queue.prune(wall, self.config.max_spool_bytes, self.config.max_spool_events)?;
        self.health.drop("ttl_expired", res.expired);
        for (priority, n) in res.evicted.iter().enumerate() {
            self.health.drop(OVERFLOW_REASON[priority], *n);
        }
        Ok(())
    }

    /// Connectivity regained: forget transient backoff. Follow with `next(ignore_backoff = true)`.
    pub fn notify_online(&mut self) {
        self.backoff_until = 0.0;
    }

    pub fn close(&mut self) {
        self.closed = true;
        self.timer_due = None;
    }

    /// Something is left (blocked, retryable, or more than one cycle's worth): come back later.
    fn end_cycle(&mut self, mono: f64) {
        let failed = self.cycle.take().is_some_and(|c| c.failed);
        if self.queue.size().0 > 0 {
            // Blocked by backoff/circuit → wake exactly when it lifts; otherwise a normal interval.
            let blocked = failed || mono < self.blocked_until(false);
            self.schedule(if blocked { 0.0 } else { self.config.flush_interval_ms }, mono);
        }
    }

    /// Starts a delivery cycle, or continues the running one, up to the next batch to send.
    ///
    /// `timer_fired`: this call is the platform's timer going off (the timer is then no longer
    /// armed). `new_batch_id`: a fresh UUID, used unless this is a retry of the previous batch.
    pub fn next(&mut self, wall: f64, mono: f64, ignore_backoff: bool, timer_fired: bool, new_batch_id: &str) -> Step {
        if timer_fired {
            self.timer_due = None;
        }
        if self.closed {
            return Step::Wait;
        }
        if self.cycle.is_none() {
            self.cycle = Some(Cycle { ignore_backoff, round: 0, failed: false, in_flight: None });
            if self.prune(wall).is_err() {
                self.health.drop("spool_error", 1);
            }
        }
        let (round, ignore, busy) = self.cycle.as_ref().map_or((0, false, false), |c| (c.round, c.ignore_backoff, c.in_flight.is_some()));
        if busy {
            return Step::Busy;
        }
        if round >= MAX_ROUNDS_PER_CYCLE || mono < self.blocked_until(ignore) {
            self.end_cycle(mono);
            return Step::Wait;
        }
        let records = match self.queue.peek_batch(self.batch_limit as usize, self.config.batch_bytes) {
            Ok(r) => r,
            Err(_) => {
                self.health.drop("spool_error", 1);
                self.end_cycle(mono);
                return Step::Wait;
            }
        };
        if records.is_empty() {
            self.cycle = None;
            return Step::Wait;
        }
        let event_ids: Vec<String> = records.iter().map(|r| r.id.clone()).collect();
        let key = event_ids.join(",");
        let batch_id = match &self.last_batch {
            Some((k, id)) if *k == key => id.clone(),
            _ => new_batch_id.to_owned(),
        };
        self.last_batch = Some((key, batch_id.clone()));
        // Bodies were serialized by this crate and checksummed on disk; one that does not parse
        // any more is sent as an empty object and rejected by the server for that event only.
        let events = records.iter().map(|r| json::parse(&r.event_json).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default()).collect();
        let sent_at = iso_from_ms(wall as i64).unwrap_or_default();
        let body = build_batch(events, &batch_id, &self.sdk, &sent_at).to_json();
        if let Some(c) = self.cycle.as_mut() {
            c.in_flight = Some(event_ids.clone());
        }
        Step::Send { batch_id, body, event_ids }
    }

    /// Applies the outcome of the batch handed out by `next`. `random` is a uniform draw from
    /// [0, 1) for full jitter. Returns true when `next` may be called again immediately.
    pub fn complete(&mut self, outcome: Outcome, wall: f64, mono: f64, random: f64) -> bool {
        let Some(ids) = self.cycle.as_mut().and_then(|c| c.in_flight.take()) else {
            return false; // nothing was on the wire
        };
        let proceed = self.apply(&ids, outcome, wall, mono, random);
        match self.cycle.as_mut() {
            Some(c) if proceed => c.round += 1,
            _ => self.end_cycle(mono),
        }
        proceed
    }

    fn remove(&mut self, ids: &[String]) {
        if self.queue.remove(ids).is_err() {
            self.health.drop("spool_error", 1);
        }
    }

    fn apply(&mut self, ids: &[String], outcome: Outcome, wall: f64, mono: f64, random: f64) -> bool {
        let (status, body, retry_after_ms) = match outcome {
            Outcome::NetworkError { timeout } => {
                self.backoff(if timeout { "timeout" } else { "network" }, None, mono, random);
                return false;
            }
            Outcome::Response { status, body, retry_after_ms } => (status, body, retry_after_ms),
        };
        if status == 200.0 {
            let Some(results) = parse_batch_response(body.as_deref()) else {
                // 200 with an unreadable body: delivery state unknown → retry the same ids.
                self.backoff("bad_response", None, mono, random);
                return false;
            };
            self.last_batch = None;
            let mut acked: Vec<String> = Vec::new();
            let mut rejected: Vec<String> = Vec::new();
            let mut handled: Vec<&str> = Vec::new();
            let mut kept = 0usize;
            for result in &results {
                let id = match (result.get("event_id"), result.get("index")) {
                    (Some(Value::String(id)), _) => Some(id.as_str()),
                    // `records[index]`: only a non-negative integer names an element.
                    (_, Some(Value::Number(i))) if i.fract() == 0.0 && *i >= 0.0 => ids.get(*i as usize).map(String::as_str),
                    _ => None,
                };
                let Some(id) = id.filter(|id| !id.is_empty() && ids.iter().any(|i| i == id) && !handled.contains(id)) else {
                    continue;
                };
                handled.push(id);
                match result.get("status").and_then(Value::as_str) {
                    Some("accepted" | "duplicate") => acked.push(id.to_owned()),
                    Some("rejected") => {
                        rejected.push(id.to_owned());
                        let reason = match result.get("reason") {
                            None | Some(Value::Null) => "unknown".to_owned(),
                            Some(r) => js_string(r),
                        };
                        self.health.drop(&format!("rejected:{reason}"), 1);
                    }
                    _ => kept += 1, // retryable (or an unknown future status): keep, same event_id
                }
            }
            kept += ids.len() - handled.len(); // events the server did not mention stay queued
            if self.queue.remove(&acked).and_then(|()| self.queue.remove(&rejected)).is_err() {
                self.health.drop("spool_error", 1);
            }
            self.failures = 0;
            self.auth_failures = 0;
            self.circuit_until = 0.0;
            self.batch_limit = self.config.max_batch_events.min(limits::MAX_BATCH_EVENTS as f64).min(self.batch_limit * 2.0);
            self.health.success(wall, acked.len());
            if kept > 0 {
                self.backoff("retryable", None, mono, random);
                return false;
            }
            return true;
        }
        if status == 413.0 {
            self.last_batch = None;
            if ids.len() > 1 {
                self.batch_limit = (ids.len() / 2).max(1) as f64;
                return true;
            }
            self.remove(ids);
            self.health.drop("too_large", 1);
            return true;
        }
        if status == 400.0 {
            // Envelope unparsable for the server: terminal for this batch, never retried forever.
            self.last_batch = None;
            self.remove(ids);
            self.health.drop("bad_request", ids.len() as u64);
            return true;
        }
        if status == 401.0 || status == 403.0 {
            self.auth_failures += 1;
            let open = self.config.circuit_cap_ms.min(self.config.circuit_base_ms * 2f64.powi(self.auth_failures as i32 - 1));
            self.circuit_until = mono + open;
            self.health.circuit_open = true;
            self.health.failure("auth");
            return false;
        }
        // 429 / 503 and any other unexpected status: retry later with the same event ids.
        self.backoff(&format!("http_{}", js_string(&Value::Number(status))), retry_after_ms, mono, random);
        false
    }

    fn backoff(&mut self, code: &str, retry_after_ms: Option<f64>, mono: f64, random: f64) {
        self.failures += 1;
        let ceiling = self.config.retry_cap_ms.min(self.config.retry_base_ms * 2f64.powi((self.failures - 1).min(30) as i32));
        // Full jitter; an explicit Retry-After from the server wins (bounded by the circuit cap).
        // The small floor only prevents a hot loop when the jitter draw is ~0.
        let delay = match retry_after_ms {
            Some(ms) => ms.min(self.config.circuit_cap_ms),
            None => MIN_RETRY_MS.max(random * ceiling),
        };
        self.backoff_until = mono + delay;
        if let Some(c) = self.cycle.as_mut() {
            c.failed = true;
        }
        self.health.failure(code);
    }

    /// `HealthSnapshot` fields this crate knows (the SDK adds sampling, ring and capabilities).
    pub fn health_json(&self, mono: f64) -> Object {
        let (count, bytes) = self.queue.size();
        let mut o = Object::new();
        o.set("queue_depth", count as f64);
        o.set("queue_bytes", bytes as f64);
        o.set("dropped", self.health.dropped.clone());
        o.set("delivered", self.health.delivered);
        o.set("last_success_at", self.health.last_success_at.and_then(|t| iso_from_ms(t as i64)).map_or(Value::Null, Value::String));
        if let Some(f) = &self.health.last_failure {
            o.set("last_failure", f.as_str());
        }
        o.set("consecutive_failures", self.health.consecutive_failures);
        o.set("circuit", if self.circuit_open(mono) { "open" } else { "closed" });
        o.set("storage", if self.queue.is_durable() { "core_log" } else { "core_memory" });
        o.set("sdk_errors", self.health.sdk_errors);
        let stats = self.queue.stats();
        let mut store = Object::new();
        store.set("file_bytes", stats.file_bytes as f64);
        store.set("corrupt_dropped", stats.corrupt_dropped as f64);
        store.set("recovered_tail_bytes", stats.recovered_tail_bytes as f64);
        store.set("compactions", stats.compactions as f64);
        o.set("store", store);
        o
    }
}

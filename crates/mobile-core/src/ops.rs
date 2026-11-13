//! The operations behind the C ABI, as JSON request → JSON response (ADR 0009).
//!
//! Everything here is safe code operating on already-validated UTF-8; `ffi.rs` only moves bytes
//! across the boundary and turns panics into an error code.
#![forbid(unsafe_code)]

use std::path::Path;

use crate::batch::build_batch;
use crate::crash::to_crash_event;
use crate::delivery::{DeliveryConfig, Engine, Enqueued, Outcome, Step};
use crate::fit::{fit_event, max_bytes_for};
use crate::json::{self, Object, Value, write_string};
use crate::queue::{Queue, Record, SyncPolicy};
use crate::scrub::{ScrubOptions, scrub_event};
use crate::time::parse_retry_after_ms;

/// Requests larger than this are refused before parsing (the largest legitimate one is a crash
/// event of 512 KiB plus its envelope).
pub const MAX_INPUT_BYTES: usize = 2 * 1024 * 1024;

/// Status codes of the C ABI. Stable: values are never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Status {
    Ok = 0,
    /// A null pointer, an unknown operation, or a request without a required field.
    InvalidArgument = 1,
    InvalidUtf8 = 2,
    InvalidJson = 3,
    /// The event is not shaped like a wire-v1 event (see `scrub::InvalidEvent`).
    InvalidEvent = 4,
    /// The handle was never opened or is already closed.
    InvalidHandle = 5,
    Io = 6,
    /// The queue file is open through another handle (this or another process).
    Busy = 7,
    InputTooLarge = 8,
    /// An earlier call on this handle panicked; its state is no longer trusted.
    Poisoned = 9,
    /// A bug in the core. The call had no effect that can be relied on.
    Panic = 10,
}

/// Stateless operations (`argus_core_invoke`). Stable numbering.
pub mod op {
    pub const SCRUB_EVENT: u32 = 1;
    pub const FIT_EVENT: u32 = 2;
    pub const CRASH_EVENT: u32 = 3;
    pub const BUILD_BATCH: u32 = 4;
    /// Panics on purpose. The answer must be `Status::Panic`: this is how the build's smoke test
    /// and the native modules prove, on the shipped binary, that a panic cannot leave the core.
    pub const SELF_TEST_PANIC: u32 = 255;

    // Operations on an open core (`argus_core_call`).
    pub const ENQUEUE_EVENT: u32 = 16;
    pub const ENQUEUE_CRASH_REPORT: u32 = 17;
    pub const QUEUE_PUT: u32 = 20;
    pub const QUEUE_PEEK: u32 = 21;
    pub const QUEUE_REMOVE: u32 = 22;
    pub const QUEUE_SIZE: u32 = 23;
    pub const QUEUE_PRUNE: u32 = 24;
    pub const FLUSH_NEXT: u32 = 30;
    pub const FLUSH_RESULT: u32 = 31;
    pub const NOTIFY_ONLINE: u32 = 32;
    pub const HEALTH: u32 = 33;

    pub const STATELESS: [u32; 4] = [SCRUB_EVENT, FIT_EVENT, CRASH_EVENT, BUILD_BATCH];
    pub const STATEFUL: [u32; 11] =
        [ENQUEUE_EVENT, ENQUEUE_CRASH_REPORT, QUEUE_PUT, QUEUE_PEEK, QUEUE_REMOVE, QUEUE_SIZE, QUEUE_PRUNE, FLUSH_NEXT, FLUSH_RESULT, NOTIFY_ONLINE, HEALTH];
}

#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub status: Status,
    pub message: String,
}

impl Failure {
    pub fn new(status: Status, message: impl Into<String>) -> Self {
        Failure { status, message: message.into() }
    }

    /// `{"error": "..."}` — what the caller finds in the output buffer of a failed call.
    pub fn to_json(&self) -> String {
        let mut out = String::from("{\"error\":");
        write_string(&self.message, &mut out);
        out.push('}');
        out
    }
}

type Reply = Result<String, Failure>;

fn bad(message: &str) -> Failure {
    Failure::new(Status::InvalidArgument, message)
}

fn io_failure(e: std::io::Error) -> Failure {
    let status = if e.kind() == std::io::ErrorKind::WouldBlock { Status::Busy } else { Status::Io };
    Failure::new(status, e.to_string())
}

/// Bytes → parsed request object.
pub fn parse_request(input: &[u8]) -> Result<Object, Failure> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(Failure::new(Status::InputTooLarge, "request larger than 2 MiB"));
    }
    let text = std::str::from_utf8(input).map_err(|_| Failure::new(Status::InvalidUtf8, "request is not UTF-8"))?;
    match json::parse(text).map_err(|e| Failure::new(Status::InvalidJson, e.to_string()))? {
        Value::Object(o) => Ok(o),
        _ => Err(bad("request must be a JSON object")),
    }
}

fn number(req: &Object, name: &'static str) -> Result<f64, Failure> {
    req.get(name).and_then(Value::as_f64).filter(|n| n.is_finite()).ok_or_else(|| Failure::new(Status::InvalidArgument, format!("`{name}` must be a number")))
}

fn text<'a>(req: &'a Object, name: &'static str) -> Result<&'a str, Failure> {
    req.get(name).and_then(Value::as_str).ok_or_else(|| Failure::new(Status::InvalidArgument, format!("`{name}` must be a string")))
}

fn flag(req: &Object, name: &str) -> bool {
    req.get(name).and_then(Value::as_bool).unwrap_or(false)
}

fn take_object(req: &mut Object, name: &'static str) -> Result<Object, Failure> {
    match req.remove(name) {
        Some(Value::Object(o)) => Ok(o),
        _ => Err(Failure::new(Status::InvalidArgument, format!("`{name}` must be an object"))),
    }
}

fn invalid_event(e: crate::scrub::InvalidEvent) -> Failure {
    Failure::new(Status::InvalidEvent, e.to_string())
}

/// `{"event": <json>}` or `{"event": null}`.
fn event_reply(event: Option<&str>, extra: &str) -> String {
    format!("{{\"event\":{}{extra}}}", event.unwrap_or("null"))
}

/// Operations that need no open core.
pub fn invoke(operation: u32, input: &[u8]) -> Reply {
    let mut req = parse_request(input)?;
    match operation {
        // {event, options?} → {event}
        op::SCRUB_EVENT => {
            let opts = ScrubOptions::from_json(req.get("options"));
            let event = req.remove("event").ok_or_else(|| bad("`event` is required"))?;
            let out = scrub_event(event, &opts).map_err(invalid_event)?;
            Ok(event_reply(Some(&out.to_json()), ""))
        }
        // {event, max_bytes?} → {event, bytes} | {event: null}
        op::FIT_EVENT => {
            let event = take_object(&mut req, "event")?;
            let max = match req.get("max_bytes") {
                None => max_bytes_for(&event),
                Some(_) => number(&req, "max_bytes")?.max(0.0) as usize,
            };
            match fit_event(event, max).map_err(invalid_event)? {
                Some(f) => Ok(event_reply(Some(&f.json), &format!(",\"bytes\":{}", f.bytes))),
                None => Ok(event_reply(None, "")),
            }
        }
        // {report, environment?} → {event} | {event: null}
        op::CRASH_EVENT => {
            let report = req.get("report").ok_or_else(|| bad("`report` is required"))?;
            let event = to_crash_event(report, req.get("environment").and_then(Value::as_str));
            Ok(event_reply(event.map(|e| e.to_json()).as_deref(), ""))
        }
        // {events, batch_id, sdk, sent_at} → the batch
        op::BUILD_BATCH => {
            let Some(Value::Array(items)) = req.remove("events") else {
                return Err(bad("`events` must be an array"));
            };
            let mut events = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Object(o) => events.push(o),
                    _ => return Err(bad("`events` must contain objects")),
                }
            }
            let sdk = take_object(&mut req, "sdk")?;
            Ok(build_batch(events, text(&req, "batch_id")?, &sdk, text(&req, "sent_at")?).to_json())
        }
        op::SELF_TEST_PANIC => panic!("argus core self-test: deliberate panic"),
        _ => Err(bad("unknown operation")),
    }
}

/// One open core: a queue, its delivery state and the options events are prepared with.
pub struct Core {
    engine: Engine,
    scrub: ScrubOptions,
    environment: Option<String>,
}

fn record_json(r: &Record, out: &mut String) {
    out.push_str("{\"id\":");
    write_string(&r.id, out);
    out.push_str(",\"kind\":");
    write_string(&r.kind, out);
    out.push_str(&format!(",\"priority\":{},\"bytes\":{},\"createdAt\":", r.priority, r.bytes));
    json::write_number(r.created_at, out);
    out.push_str(",\"expiresAt\":");
    json::write_number(r.expires_at, out);
    out.push_str(",\"event\":");
    out.push_str(&r.event_json);
    out.push('}');
}

/// A `SpoolRecord` as the SDK serializes it.
fn record_from(v: Value) -> Result<Record, Failure> {
    let Value::Object(mut o) = v else {
        return Err(bad("a record must be an object"));
    };
    let event = take_object(&mut o, "event")?;
    let event_json = event.to_json();
    let priority = number(&o, "priority")?;
    if priority.fract() != 0.0 || !(0.0..=3.0).contains(&priority) {
        return Err(bad("`priority` must be 0..3"));
    }
    // The SDK's own measure of the event; it is what eviction and batch cuts are computed from.
    let bytes = match o.get("bytes").and_then(Value::as_f64) {
        Some(b) if b.fract() == 0.0 && (0.0..9e15).contains(&b) => b as u64,
        _ => event_json.len() as u64,
    };
    Ok(Record {
        id: text(&o, "id")?.to_owned(),
        kind: text(&o, "kind")?.to_owned(),
        priority: priority as u8,
        bytes,
        created_at: number(&o, "createdAt")?,
        expires_at: number(&o, "expiresAt")?,
        event_json,
    })
}

fn wake_field(engine: &Engine) -> String {
    let mut out = String::from("\"wake_at_mono_ms\":");
    match engine.wake_at() {
        Some(t) => json::write_number(t, &mut out),
        None => out.push_str("null"),
    }
    out
}

impl Core {
    /// Config: `{ path?, sdk: {name, version}, delivery?, scrub?, environment?, sync? }`.
    /// Without `path` the queue lives in memory.
    pub fn open(config: &[u8]) -> Result<Core, Failure> {
        let cfg = parse_request(config)?;
        let sdk = match cfg.get("sdk") {
            Some(Value::Object(o)) if o.get("name").is_some_and(|n| n.as_str().is_some()) && o.get("version").is_some_and(|v| v.as_str().is_some()) => {
                o.clone()
            }
            _ => return Err(bad("`sdk` must be {name, version}")),
        };
        let sync = match cfg.get("sync").and_then(Value::as_str) {
            None | Some("errors") => SyncPolicy::Errors,
            Some("always") => SyncPolicy::Always,
            Some("never") => SyncPolicy::Never,
            Some(_) => return Err(bad("`sync` must be errors | always | never")),
        };
        let queue = match cfg.get("path") {
            None | Some(Value::Null) => Queue::in_memory(),
            Some(Value::String(p)) if !p.is_empty() => Queue::open(Path::new(p), sync).map_err(io_failure)?,
            Some(_) => return Err(bad("`path` must be a non-empty string")),
        };
        Ok(Core {
            engine: Engine::new(DeliveryConfig::from_json(cfg.get("delivery")), sdk, queue),
            scrub: ScrubOptions::from_json(cfg.get("scrub")),
            environment: cfg.get("environment").and_then(Value::as_str).filter(|e| !e.is_empty()).map(str::to_owned),
        })
    }

    fn enqueue(&mut self, event: Value, scrub: bool, req: &Object) -> Reply {
        let (wall, mono) = (number(req, "now_ms")?, number(req, "mono_ms")?);
        let event = if scrub { scrub_event(event, &self.scrub).map_err(invalid_event)? } else { event };
        let Value::Object(event) = event else {
            return Err(Failure::new(Status::InvalidEvent, "invalid event: event"));
        };
        let wake = |engine: &Engine| wake_field(engine);
        Ok(match self.engine.enqueue(event, wall, mono) {
            Enqueued::Queued { event_id, bytes } => {
                let mut out = String::from("{\"status\":\"queued\",\"event_id\":");
                write_string(&event_id, &mut out);
                out.push_str(&format!(",\"bytes\":{bytes},{}}}", wake(&self.engine)));
                out
            }
            Enqueued::Dropped { reason } => format!("{{\"status\":\"dropped\",\"reason\":\"{reason}\",{}}}", wake(&self.engine)),
        })
    }

    pub fn call(&mut self, operation: u32, input: &[u8]) -> Reply {
        let mut req = parse_request(input)?;
        match operation {
            // {event, now_ms, mono_ms, scrub?: true} → {status: queued | dropped, …, wake_at_mono_ms}
            op::ENQUEUE_EVENT => {
                let scrub = req.get("scrub").and_then(Value::as_bool).unwrap_or(true);
                let event = req.remove("event").ok_or_else(|| bad("`event` is required"))?;
                self.enqueue(event, scrub, &req)
            }
            // {report, now_ms, mono_ms} → as ENQUEUE_EVENT; a report that is not an event is `dropped`
            op::ENQUEUE_CRASH_REPORT => {
                let report = req.remove("report").ok_or_else(|| bad("`report` is required"))?;
                match to_crash_event(&report, self.environment.as_deref()) {
                    Some(event) => self.enqueue(Value::Object(event), true, &req),
                    None => {
                        number(&req, "now_ms")?;
                        self.engine.health.drop("native_report_invalid", 1);
                        Ok(format!("{{\"status\":\"dropped\",\"reason\":\"native_report_invalid\",{}}}", wake_field(&self.engine)))
                    }
                }
            }
            // {records: [SpoolRecord]} → {}
            op::QUEUE_PUT => {
                let Some(Value::Array(items)) = req.remove("records") else {
                    return Err(bad("`records` must be an array"));
                };
                let records = items.into_iter().map(record_from).collect::<Result<Vec<_>, _>>()?;
                self.engine.queue.put(records).map_err(io_failure)?;
                Ok("{}".into())
            }
            // {maxEvents, maxBytes} → {records: [SpoolRecord]}
            op::QUEUE_PEEK => {
                let max_events = number(&req, "maxEvents")?.max(1.0) as usize;
                let records = self.engine.queue.peek_batch(max_events, number(&req, "maxBytes")?).map_err(io_failure)?;
                let mut out = String::from("{\"records\":[");
                for (i, r) in records.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    record_json(r, &mut out);
                }
                out.push_str("]}");
                Ok(out)
            }
            // {ids: [string]} → {}
            op::QUEUE_REMOVE => {
                let Some(Value::Array(ids)) = req.get("ids") else {
                    return Err(bad("`ids` must be an array"));
                };
                let ids: Vec<&str> = ids.iter().filter_map(Value::as_str).collect();
                self.engine.queue.remove(&ids).map_err(io_failure)?;
                Ok("{}".into())
            }
            // {} → {count, bytes}
            op::QUEUE_SIZE => {
                let (count, bytes) = self.engine.queue.size();
                Ok(format!("{{\"count\":{count},\"bytes\":{bytes}}}"))
            }
            // {now, maxBytes, maxEvents} → {expired, evicted: {"<priority>": n}}
            op::QUEUE_PRUNE => {
                let res = self.engine.queue.prune(number(&req, "now")?, number(&req, "maxBytes")?, number(&req, "maxEvents")?).map_err(io_failure)?;
                let evicted: Vec<String> = res.evicted.iter().enumerate().filter(|(_, n)| **n > 0).map(|(p, n)| format!("\"{p}\":{n}")).collect();
                Ok(format!("{{\"expired\":{},\"evicted\":{{{}}}}}", res.expired, evicted.join(",")))
            }
            // {now_ms, mono_ms, batch_id, ignore_backoff?, timer?}
            //   → {action: "send", batch_id, event_ids, timeout_ms, body} | {action: "wait" | "busy", wake_at_mono_ms}
            op::FLUSH_NEXT => {
                let (wall, mono) = (number(&req, "now_ms")?, number(&req, "mono_ms")?);
                let step = self.engine.next(wall, mono, flag(&req, "ignore_backoff"), flag(&req, "timer"), text(&req, "batch_id")?);
                Ok(match step {
                    Step::Send { batch_id, body, event_ids } => {
                        let mut out = String::from("{\"action\":\"send\",\"batch_id\":");
                        write_string(&batch_id, &mut out);
                        out.push_str(",\"event_ids\":[");
                        for (i, id) in event_ids.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            write_string(id, &mut out);
                        }
                        out.push_str("],\"timeout_ms\":");
                        json::write_number(self.engine.config.request_timeout_ms, &mut out);
                        // The body travels as a string: the platform posts exactly these bytes.
                        out.push_str(",\"body\":");
                        write_string(&body, &mut out);
                        out.push('}');
                        out
                    }
                    Step::Wait => format!("{{\"action\":\"wait\",{}}}", wake_field(&self.engine)),
                    Step::Busy => format!("{{\"action\":\"busy\",{}}}", wake_field(&self.engine)),
                })
            }
            // {now_ms, mono_ms, random, outcome: {type: "response", status, body?, retry_after?}
            //                                  | {type: "network_error", timeout?}}
            //   → {continue, wake_at_mono_ms}
            op::FLUSH_RESULT => {
                let (wall, mono, random) = (number(&req, "now_ms")?, number(&req, "mono_ms")?, number(&req, "random")?);
                let Some(Value::Object(o)) = req.get("outcome") else {
                    return Err(bad("`outcome` must be an object"));
                };
                let outcome = match text(o, "type")? {
                    "network_error" => Outcome::NetworkError { timeout: flag(o, "timeout") },
                    "response" => Outcome::Response {
                        status: number(o, "status")?,
                        body: o.get("body").and_then(Value::as_str).map(str::to_owned),
                        // The raw header value; delta-seconds or an HTTP date.
                        retry_after_ms: o.get("retry_after").and_then(Value::as_str).and_then(|h| parse_retry_after_ms(h, wall as i64)),
                    },
                    _ => return Err(bad("`outcome.type` must be response | network_error")),
                };
                let proceed = self.engine.complete(outcome, wall, mono, random.clamp(0.0, 1.0));
                Ok(format!("{{\"continue\":{proceed},{}}}", wake_field(&self.engine)))
            }
            // {} → {}; follow with FLUSH_NEXT {ignore_backoff: true}
            op::NOTIFY_ONLINE => {
                self.engine.notify_online();
                Ok("{}".into())
            }
            // {mono_ms?} → health snapshot
            op::HEALTH => {
                let mono = req.get("mono_ms").and_then(Value::as_f64).unwrap_or(0.0);
                Ok(self.engine.health_json(mono).to_json())
            }
            _ => Err(bad("unknown operation")),
        }
    }

    pub fn engine(&mut self) -> &mut Engine {
        &mut self.engine
    }
}

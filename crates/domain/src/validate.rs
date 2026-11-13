//! Batch envelope parsing and per-event validation/sanitization.
//!
//! One bad event never poisons a batch: every event is prepared independently and gets its own
//! result (`accepted` later by storage, or `rejected` here).

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::limits;
use crate::scrub::{self, ScrubStats};
use crate::wire::{BatchEnvelope, Event, EventKind, SCHEMA_VERSION};

#[derive(Debug, thiserror::Error)]
pub enum EnvelopeError {
    #[error("json nesting deeper than {0}")]
    TooDeep(usize),
    #[error("malformed batch: {0}")]
    Malformed(String),
    #[error("unsupported schema_version {0}")]
    UnsupportedVersion(u32),
    #[error("batch has {0} events, max {1}")]
    TooManyEvents(usize, usize),
    #[error("batch has no events")]
    Empty,
}

/// Cheap pre-parse scan so hostile nesting is rejected before any allocation-heavy parsing.
pub fn json_depth_ok(bytes: &[u8], max_depth: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

pub fn parse_envelope(bytes: &[u8]) -> Result<BatchEnvelope, EnvelopeError> {
    // Report payloads (KSCrash JSON) nest deeper than ordinary events; allow headroom for them
    // while still bounding recursion well below serde_json's own limit.
    if !json_depth_ok(bytes, limits::MAX_JSON_DEPTH + 16) {
        return Err(EnvelopeError::TooDeep(limits::MAX_JSON_DEPTH + 16));
    }
    let env: BatchEnvelope = serde_json::from_slice(bytes).map_err(|e| EnvelopeError::Malformed(e.to_string()))?;
    if env.schema_version != SCHEMA_VERSION {
        return Err(EnvelopeError::UnsupportedVersion(env.schema_version));
    }
    if env.events.is_empty() {
        return Err(EnvelopeError::Empty);
    }
    if env.events.len() > limits::MAX_BATCH_EVENTS {
        return Err(EnvelopeError::TooManyEvents(env.events.len(), limits::MAX_BATCH_EVENTS));
    }
    Ok(env)
}

#[derive(Debug, Clone)]
pub struct Reject {
    pub event_id: Option<Uuid>,
    pub reason: &'static str,
    pub detail: String,
}

/// A validated, scrubbed event ready for the durable transaction.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub event: Event,
    /// Merged (defaults applied) + scrubbed JSON; this is what gets stored.
    pub payload: Value,
    /// `occurred_at` clamped against absurd client clocks; used for indexed columns.
    pub occurred_at: DateTime<Utc>,
    pub stats: ScrubStats,
}

const NO_DEFAULT_KEYS: &[&str] = &["event_id", "kind", "name", "occurred_at", "sequence"];

fn reject(event_id: Option<Uuid>, reason: &'static str, detail: impl Into<String>) -> Reject {
    Reject { event_id, reason, detail: detail.into() }
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) && s.bytes().any(|b| b != b'0')
}

fn artifact_set_id_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= limits::MAX_ARTIFACT_SET_ID_LEN && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

pub fn artifact_set_id_valid(s: &str) -> bool {
    artifact_set_id_ok(s)
}

fn bound_field(obj: &mut Map<String, Value>, key: &str, max: usize, stats: &mut ScrubStats) {
    if let Some(Value::String(s)) = obj.get_mut(key) {
        scrub::bound_string(s, max, stats);
    }
}

fn sanitize_exception(exc: &mut Map<String, Value>, stats: &mut ScrubStats) {
    if let Some(Value::Array(values)) = exc.get_mut("values") {
        if values.len() > limits::MAX_EXCEPTION_CHAIN {
            values.truncate(limits::MAX_EXCEPTION_CHAIN);
            stats.truncations += 1;
        }
        for value in values.iter_mut().filter_map(Value::as_object_mut) {
            if let Some(Value::String(msg)) = value.get_mut("message") {
                let mut out = scrub::scrub_text(msg, stats);
                scrub::bound_string(&mut out, limits::MAX_MESSAGE_BYTES, stats);
                *msg = out;
            }
            bound_field(value, "type", limits::MAX_SHORT_FIELD_LEN, stats);
            let Some(stack) = value.get_mut("stack").and_then(Value::as_object_mut) else { continue };
            if let Some(Value::String(raw)) = stack.get_mut("raw") {
                let mut out = scrub::scrub_code_text(raw, stats);
                scrub::bound_string(&mut out, limits::MAX_RAW_STACK_BYTES, stats);
                *raw = out;
            }
            if let Some(Value::Array(frames)) = stack.get_mut("frames") {
                if frames.len() > limits::MAX_FRAMES {
                    frames.truncate(limits::MAX_FRAMES);
                    stats.truncations += 1;
                }
                for frame in frames.iter_mut().filter_map(Value::as_object_mut) {
                    if let Some(Value::String(file)) = frame.get_mut("file") {
                        let stripped = scrub::strip_query(file);
                        if stripped.len() != file.len() {
                            *file = stripped.to_string();
                            stats.redactions += 1;
                        }
                        scrub::bound_string(file, 1024, stats);
                    }
                    bound_field(frame, "function", 512, stats);
                    bound_field(frame, "module", 512, stats);
                }
            }
        }
    }
    if let Some(Value::String(cs)) = exc.get_mut("component_stack") {
        let mut out = scrub::scrub_code_text(cs, stats);
        scrub::bound_string(&mut out, limits::MAX_COMPONENT_STACK_BYTES, stats);
        *cs = out;
    }
    if let Some(Value::Array(images)) = exc.get_mut("debug_images")
        && images.len() > limits::MAX_DEBUG_IMAGES
    {
        images.truncate(limits::MAX_DEBUG_IMAGES);
        stats.truncations += 1;
    }
}

/// Validates + sanitizes one raw event. `now` is the server receive time.
pub fn prepare_event(mut raw: Value, defaults: Option<&Map<String, Value>>, now: DateTime<Utc>) -> Result<Prepared, Reject> {
    let Some(obj) = raw.as_object_mut() else {
        return Err(reject(None, "invalid_schema", "event is not an object"));
    };
    let event_id = obj.get("event_id").and_then(Value::as_str).and_then(|s| Uuid::parse_str(s).ok());
    let Some(event_id) = event_id else {
        return Err(reject(None, "invalid_schema", "event_id missing or not a UUID"));
    };
    let eid = Some(event_id);
    if event_id.is_nil() {
        return Err(reject(eid, "invalid_schema", "event_id is nil"));
    }
    let kind = obj.get("kind").and_then(Value::as_str).ok_or_else(|| reject(eid, "invalid_schema", "kind missing"))?;
    let Some(kind) = EventKind::parse(kind) else {
        return Err(reject(eid, "unsupported_kind", format!("unknown kind {kind:?}")));
    };

    // Size is measured on the event as sent, before defaults are merged in.
    let size = serde_json::to_vec(&*obj).map(|v| v.len()).unwrap_or(usize::MAX);
    let max = if kind == EventKind::Crash { limits::MAX_CRASH_EVENT_BYTES } else { limits::MAX_EVENT_BYTES };
    if size > max {
        return Err(reject(eid, "too_large", format!("event is {size} bytes, max {max}")));
    }

    if let Some(defaults) = defaults {
        for (k, v) in defaults {
            if !NO_DEFAULT_KEYS.contains(&k.as_str()) && !obj.contains_key(k) {
                obj.insert(k.clone(), v.clone());
            }
        }
    }

    // --- sanitize in place -------------------------------------------------------------------
    let mut stats = ScrubStats::default();
    bound_field(obj, "name", limits::MAX_NAME_LEN, &mut stats);
    for key in ["release", "dist", "environment", "platform", "level", "outcome"] {
        bound_field(obj, key, limits::MAX_SHORT_FIELD_LEN, &mut stats);
    }
    bound_field(obj, "error_code", limits::MAX_ERROR_CODE_LEN, &mut stats);
    match obj.get_mut("fingerprint") {
        Some(Value::Array(parts)) => {
            if parts.len() > limits::MAX_FINGERPRINT_PARTS {
                parts.truncate(limits::MAX_FINGERPRINT_PARTS);
                stats.truncations += 1;
            }
            for part in parts.iter_mut() {
                match part {
                    Value::String(s) => scrub::bound_string(s, limits::MAX_FINGERPRINT_PART_LEN, &mut stats),
                    _ => return Err(reject(eid, "invalid_schema", "fingerprint must be an array of strings")),
                }
            }
        }
        Some(Value::Null) | None => {}
        Some(_) => return Err(reject(eid, "invalid_schema", "fingerprint must be an array of strings")),
    }
    let identifiers = scrub::identifier_attributes(kind.as_str(), obj.get("name").and_then(Value::as_str));
    match obj.get_mut("attributes") {
        Some(Value::Object(attrs)) => scrub::scrub_attributes_with(attrs, identifiers, &mut stats),
        Some(Value::Null) | None => {}
        Some(_) => return Err(reject(eid, "invalid_schema", "attributes must be an object")),
    }
    for key in ["device", "app"] {
        match obj.get_mut(key) {
            Some(Value::Object(m)) => scrub::scrub_attributes_with(m, if key == "app" { scrub::APP_IDENTIFIERS } else { &[] }, &mut stats),
            Some(Value::Null) | None => {}
            Some(_) => return Err(reject(eid, "invalid_schema", format!("{key} must be an object"))),
        }
    }
    if let Some(Value::Object(exc)) = obj.get_mut("exception") {
        sanitize_exception(exc, &mut stats);
    }
    if let Some(Value::Object(report)) = obj.get_mut("report")
        && let Some(payload) = report.get_mut("payload")
    {
        scrub::scrub_report_payload(payload, &mut stats);
    }

    // --- typed view + semantic validation ----------------------------------------------------
    let event = Event::deserialize(&raw).map_err(|e| reject(eid, "invalid_schema", e.to_string()))?;

    let bad = |detail: &str| reject(eid, "invalid_schema", detail);
    if let Some(s) = &event.subject_id
        && (s.is_empty() || s.len() > limits::MAX_SUBJECT_LEN)
    {
        return Err(bad("subject_id length"));
    }
    if let Some(s) = &event.request_id
        && s.len() > limits::MAX_REQUEST_ID_LEN
    {
        return Err(bad("request_id length"));
    }
    if let Some(s) = &event.trace_id
        && !is_lower_hex(s, 32)
    {
        return Err(bad("trace_id must be 32 lowercase hex chars and not all zero"));
    }
    for (name, v) in [("span_id", &event.span_id), ("parent_span_id", &event.parent_span_id)] {
        if let Some(s) = v
            && !is_lower_hex(s, 16)
        {
            return Err(bad(&format!("{name} must be 16 lowercase hex chars and not all zero")));
        }
    }
    if let Some(s) = &event.artifact_set_id
        && !artifact_set_id_ok(s)
    {
        return Err(bad("artifact_set_id charset/length"));
    }
    if let Some(p) = &event.platform
        && !matches!(p.as_str(), "ios" | "android" | "web" | "node")
    {
        return Err(bad("platform must be ios|android|web|node"));
    }
    if let Some(seq) = event.sequence
        && seq < 0
    {
        return Err(bad("sequence must be >= 0"));
    }
    if let Some(d) = event.duration_ms
        && (!d.is_finite() || d < 0.0)
    {
        return Err(bad("duration_ms must be a finite non-negative number"));
    }
    match kind {
        EventKind::Error => {
            if event.exception.as_ref().is_none_or(|e| e.values.is_empty()) {
                return Err(bad("error events need exception.values"));
            }
        }
        EventKind::Crash => {
            let has_exc = event.exception.as_ref().is_some_and(|e| !e.values.is_empty());
            let Some(report) = &event.report else {
                if has_exc {
                    return finish(event, raw, now, stats);
                }
                return Err(bad("crash events need report or exception"));
            };
            if report.payload.is_none() && report.payload_b64.is_none() {
                return Err(bad("report needs payload or payload_b64"));
            }
        }
        EventKind::Span => {
            if event.trace_id.is_none() || event.span_id.is_none() {
                return Err(bad("span events need trace_id and span_id"));
            }
        }
        EventKind::Domain | EventKind::Network | EventKind::Navigation | EventKind::Lifecycle | EventKind::Session | EventKind::Health => {
            if event.name.as_deref().is_none_or(str::is_empty) {
                return Err(bad("name is required for this kind"));
            }
            // A malformed check-in is rejected here, where the SDK sees it in the batch result,
            // rather than accepted and silently ignored by the worker.
            if let Err(detail) = crate::monitor::CheckIn::from_event(&event) {
                return Err(reject(eid, "invalid_schema", format!("monitor check-in: {detail}")));
            }
        }
    }
    finish(event, raw, now, stats)
}

fn finish(event: Event, payload: Value, now: DateTime<Utc>, stats: ScrubStats) -> Result<Prepared, Reject> {
    if event.occurred_at < now - Duration::days(limits::MAX_EVENT_AGE_DAYS) {
        return Err(reject(Some(event.event_id), "too_old", "occurred_at is older than the dedup window"));
    }
    // A device clock far in the future must not create far-future rows; received_at is trusted.
    let occurred_at = if event.occurred_at > now + Duration::hours(limits::MAX_FUTURE_SKEW_HOURS) { now } else { event.occurred_at };
    Ok(Prepared { event, payload, occurred_at, stats })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        "2026-11-12T10:00:10Z".parse().unwrap()
    }

    fn base() -> Value {
        json!({
            "event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f",
            "kind": "domain",
            "name": "offer.submit.failed",
            "occurred_at": "2026-11-12T10:00:00.000Z",
            "attributes": {"error_code": "OFFER_LIMIT", "email": "a@b.co"}
        })
    }

    #[test]
    fn accepts_and_scrubs() {
        let defaults = json!({"release": "app@1.2.0+34", "platform": "ios", "name": "ignored"});
        let p = prepare_event(base(), defaults.as_object(), now()).unwrap();
        assert_eq!(p.event.release.as_deref(), Some("app@1.2.0+34"));
        assert_eq!(p.event.name.as_deref(), Some("offer.submit.failed"));
        assert_eq!(p.payload["attributes"]["email"], "[email]");
        assert!(p.stats.redactions >= 1);
    }

    #[test]
    fn rejects_bad_shapes() {
        let mut e = base();
        e["trace_id"] = json!("XYZ");
        assert_eq!(prepare_event(e, None, now()).unwrap_err().reason, "invalid_schema");

        let mut e = base();
        e["kind"] = json!("video");
        assert_eq!(prepare_event(e, None, now()).unwrap_err().reason, "unsupported_kind");

        let mut e = base();
        e["occurred_at"] = json!("2026-10-01T00:00:00Z");
        assert_eq!(prepare_event(e, None, now()).unwrap_err().reason, "too_old");

        let mut e = base();
        e["kind"] = json!("error");
        assert_eq!(prepare_event(e, None, now()).unwrap_err().reason, "invalid_schema");

        let mut e = base();
        e["attributes"] = json!({"blob": "x".repeat(40_000)});
        assert_eq!(prepare_event(e, None, now()).unwrap_err().reason, "too_large");

        assert!(prepare_event(json!({"kind": "domain"}), None, now()).unwrap_err().event_id.is_none());
    }

    #[test]
    fn monitor_check_ins_are_validated_at_ingest() {
        let check_in = |attributes: Value| {
            json!({ "event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", "kind": "health", "name": crate::monitor::CHECKIN_EVENT_NAME,
                    "occurred_at": "2026-11-12T10:00:00.000Z", "duration_ms": 1200, "attributes": attributes })
        };
        // Scrubbing must leave the schedule intact: digits and slashes here are not personal data.
        let p = prepare_event(
            check_in(json!({"monitor": "nightly-report", "status": "ok", "check_in_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f",
                            "schedule": {"cron": "*/15 0-6 1,15 * *", "timezone": "Europe/Istanbul", "grace_seconds": 120}})),
            None,
            now(),
        )
        .unwrap();
        assert_eq!(p.payload["attributes"]["schedule"], json!({"cron": "*/15 0-6 1,15 * *", "timezone": "Europe/Istanbul", "grace_seconds": 120}));
        let parsed = crate::monitor::CheckIn::from_event(&p.event).unwrap().unwrap();
        assert_eq!((parsed.slug.as_str(), parsed.check_in_id.as_deref()), ("nightly-report", Some("0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f")));

        for bad in
            [json!({"monitor": "x", "status": "weird"}), json!({"monitor": "x", "status": "ok", "schedule": {"cron": "every day"}}), json!({"status": "ok"})]
        {
            let r = prepare_event(check_in(bad), None, now()).unwrap_err();
            assert_eq!(r.reason, "invalid_schema");
            assert!(r.detail.starts_with("monitor check-in: "), "{}", r.detail);
        }
        // A run id chosen by the job: a millisecond timestamp, which passes the card checksum one
        // time in ten. It is an identifier here (wire-v1 §10): scrubbed to `[card]` it would fail
        // the check-in grammar, the event would be rejected and the run reported as missed.
        let p =
            prepare_event(check_in(json!({"monitor": "nightly-report", "status": "ok", "check_in_id": "1763028000000", "note": "1763028000000"})), None, now())
                .unwrap();
        assert_eq!(crate::monitor::CheckIn::from_event(&p.event).unwrap().unwrap().check_in_id.as_deref(), Some("1763028000000"));
        assert_eq!(p.payload["attributes"]["note"], "[card]");
        // The same attribute on an ordinary event is application text.
        let mut e = check_in(json!({"check_in_id": "1763028000000"}));
        e["name"] = json!("sdk.health");
        assert_eq!(prepare_event(e, None, now()).unwrap().payload["attributes"]["check_in_id"], "[card]");
        // `app` build identifiers survive (server-side scrub of `app` / `device`), free text in it does not.
        let mut e = check_in(json!({"monitor": "a", "status": "ok"}));
        e["app"] = json!({"version": "1.2.0", "build": "20261113120004", "channel": "20261113120004"});
        let p = prepare_event(e, None, now()).unwrap();
        assert_eq!(p.payload["app"], json!({"version": "1.2.0", "build": "20261113120004", "channel": "[card]"}));

        // Other health events are untouched by the check-in rules.
        let mut e = check_in(json!({"queue_depth": 3}));
        e["name"] = json!("sdk.health");
        assert!(prepare_event(e, None, now()).is_ok());
    }

    #[test]
    fn future_clock_is_clamped() {
        let mut e = base();
        e["occurred_at"] = json!("2031-01-01T00:00:00Z");
        let p = prepare_event(e, None, now()).unwrap();
        assert_eq!(p.occurred_at, now());
    }

    #[test]
    fn exception_is_bounded_and_scrubbed() {
        let frames: Vec<Value> = (0..300).map(|i| json!({"function": format!("f{i}"), "file": "https://a/b.js?token=1", "line": 1, "column": i})).collect();
        let e = json!({
            "event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f",
            "kind": "error",
            "occurred_at": "2026-11-12T10:00:00.000Z",
            "exception": {"values": [{"type": "Error", "message": "user a@b.co failed", "stack": {"format": "js", "frames": frames}}]}
        });
        let p = prepare_event(e, None, now()).unwrap();
        let v = &p.event.exception.unwrap().values[0];
        assert_eq!(v.message.as_deref(), Some("user [email] failed"));
        let st = v.stack.as_ref().unwrap();
        assert_eq!(st.frames.len(), limits::MAX_FRAMES);
        assert_eq!(st.frames[0].file.as_deref(), Some("https://a/b.js"));
    }

    #[test]
    fn depth_scan() {
        assert!(json_depth_ok(br#"{"a":[{"b":"[[[[{{{"}]}"#, 3));
        assert!(!json_depth_ok(b"[[[[1]]]]", 3));
    }
}

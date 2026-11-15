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

/// The fields of an event wire-v1 defines (§3–§6), per object. Everything else is dropped
/// before the event is stored: §3 says unknown fields are ignored, and a field the server does
/// not know is a field §10 does not scrub — a `beforeSend` hook or another client adding
/// `user`, `request.headers` or frame `vars` must not have them stored and served verbatim.
const EVENT_FIELDS: &[&str] = &[
    "event_id",
    "kind",
    "name",
    "occurred_at",
    "monotonic_ms",
    "sequence",
    "session_id",
    "runtime_id",
    "process_run_id",
    "operation_id",
    "subject_id",
    "trace_id",
    "span_id",
    "parent_span_id",
    "request_id",
    "release",
    "dist",
    "environment",
    "platform",
    "artifact_set_id",
    "level",
    "duration_ms",
    "outcome",
    "error_code",
    "device",
    "app",
    "fingerprint",
    "attributes",
    "flags",
    "recorder",
    "exception",
    "report",
    "crash_context",
    "span",
];
const EXCEPTION_FIELDS: &[&str] = &["handled", "fatal", "mechanism", "capture_id", "values", "component_stack", "debug_images"];
const EXCEPTION_VALUE_FIELDS: &[&str] = &["type", "message", "stack"];
const STACK_FIELDS: &[&str] = &["format", "premapped", "frames", "raw"];
const FRAME_FIELDS: &[&str] =
    &["function", "module", "file", "line", "column", "debug_id", "in_app", "instruction_addr", "image_addr", "image_uuid", "symbol_addr", "package"];
const DEBUG_IMAGE_FIELDS: &[&str] = &["type", "uuid", "build_id", "arch", "image_addr", "image_size", "name"];
const REPORT_FIELDS: &[&str] = &["format", "version", "payload", "payload_b64"];
const CRASH_CONTEXT_FIELDS: &[&str] = &["context_revision", "context_persisted_at", "identity_epoch", "collector_report_id", "installation_id", "uncertain"];
const SPAN_FIELDS: &[&str] = &["kind", "start", "status", "links"];
const SPAN_LINK_FIELDS: &[&str] = &["trace_id", "span_id"];

fn retain_fields(map: &mut Map<String, Value>, known: &[&str], stats: &mut ScrubStats) {
    let before = map.len();
    map.retain(|k, _| known.contains(&k.as_str()));
    stats.redactions += u32::try_from(before - map.len()).unwrap_or(u32::MAX);
}

fn each_object(v: Option<&mut Value>) -> impl Iterator<Item = &mut Map<String, Value>> {
    v.and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut)
}

/// Drops every field wire-v1 does not define, at every level of the typed event. `attributes`,
/// `device`, `app`, `flags` and `report.payload` are open objects and are scrubbed instead.
fn drop_unknown_fields(obj: &mut Map<String, Value>, stats: &mut ScrubStats) {
    retain_fields(obj, EVENT_FIELDS, stats);
    if let Some(Value::Object(exc)) = obj.get_mut("exception") {
        retain_fields(exc, EXCEPTION_FIELDS, stats);
        for value in each_object(exc.get_mut("values")) {
            retain_fields(value, EXCEPTION_VALUE_FIELDS, stats);
            if let Some(Value::Object(stack)) = value.get_mut("stack") {
                retain_fields(stack, STACK_FIELDS, stats);
                for frame in each_object(stack.get_mut("frames")) {
                    retain_fields(frame, FRAME_FIELDS, stats);
                }
            }
        }
        for image in each_object(exc.get_mut("debug_images")) {
            retain_fields(image, DEBUG_IMAGE_FIELDS, stats);
        }
    }
    if let Some(Value::Object(report)) = obj.get_mut("report") {
        retain_fields(report, REPORT_FIELDS, stats);
    }
    if let Some(Value::Object(cc)) = obj.get_mut("crash_context") {
        retain_fields(cc, CRASH_CONTEXT_FIELDS, stats);
    }
    if let Some(Value::Object(span)) = obj.get_mut("span") {
        retain_fields(span, SPAN_FIELDS, stats);
        for link in each_object(span.get_mut("links")) {
            retain_fields(link, SPAN_LINK_FIELDS, stats);
        }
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

fn truncate_chars(s: &mut String, max: usize, stats: &mut ScrubStats) {
    if let Some((cut, _)) = s.char_indices().nth(max) {
        s.truncate(cut);
        stats.truncations += 1;
    }
}

/// `flags` (wire-v1 §3.2): `{ key: string | boolean | number }`, at most `MAX_FLAGS` entries.
/// An entry with an empty or over-long key, or a variant of another type, is removed — the event
/// is kept: a flag set is context, and an error must not be lost over it.
///
/// Keys are NOT matched against the sensitive-key list. They are configuration names
/// (`new_token_flow`), and redacting such a flag's variant would hide exactly what the flag
/// correlation asks about. String variants do go through the value rules: a secret or an e-mail
/// passed as a variant by mistake is not stored.
fn sanitize_flags(flags: &mut Map<String, Value>, stats: &mut ScrubStats) {
    let before = flags.len();
    flags.retain(|key, variant| {
        !key.is_empty() && key.chars().count() <= limits::MAX_FLAG_KEY_CHARS && matches!(variant, Value::String(_) | Value::Bool(_) | Value::Number(_))
    });
    while flags.len() > limits::MAX_FLAGS {
        let Some(last) = flags.keys().next_back().cloned() else { break };
        flags.remove(&last);
    }
    if flags.len() != before {
        stats.truncations += 1;
    }
    for (key, variant) in flags.iter_mut() {
        if let Value::String(s) = variant {
            let mut out = scrub::scrub_text_of(key, s, stats);
            truncate_chars(&mut out, limits::MAX_FLAG_VARIANT_CHARS, stats);
            *s = out;
        }
    }
}

fn recorder_class_name_ok(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && name.len() <= limits::MAX_RECORDER_CLASS_NAME_LEN
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A count as the SDK sends it: a non-negative whole number that a double holds exactly.
fn recorder_count(v: Option<&Value>) -> Option<u64> {
    let n = v?.as_f64()?;
    (n.is_finite() && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n.trunc() as u64)
}

/// `recorder` (wire-v1 §3.1) is the SDK's own account of its flight recorder: numbers and two
/// flags. It is rebuilt from exactly the fields the protocol names, so nothing else — free text
/// in particular — can ride along unscrubbed. Class names are a grammar, not a closed list: a
/// newer SDK may record a class this server does not know yet.
/// The reproduction context keys of `device` (wire-v1 §3, "Reproduction context"): each is kept
/// only as a short token of its own grammar, so a recipe can quote it; anything else under these
/// names is dropped (the rest of `device` is free-form and scrubbed like attributes).
pub const DEVICE_CONTEXT: &[(&str, usize)] = &[("locale", 35), ("timezone", 64), ("browser", 40), ("browser_version", 20), ("connection", 20)];

fn bound_device_context(device: &mut Map<String, Value>) {
    for (key, max) in DEVICE_CONTEXT {
        let keep = match device.get(*key) {
            None => continue,
            Some(Value::String(s)) => {
                !s.is_empty() && s.len() <= *max && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./+ ".contains(&b)) && !s.starts_with([' ', '/'])
            }
            Some(_) => false,
        };
        if !keep {
            device.remove(*key);
        }
    }
}

fn sanitize_recorder(recorder: &mut Map<String, Value>, stats: &mut ScrubStats) {
    let mut out = Map::new();
    if let Some(ms) = recorder_count(recorder.get("window_ms")) {
        out.insert("window_ms".into(), ms.into());
    }
    if let Some(scope @ ("process" | "trace")) = recorder.get("scope").and_then(Value::as_str) {
        out.insert("scope".into(), scope.into());
    }
    let mut classes = Map::new();
    if let Some(Value::Object(given)) = recorder.get("classes") {
        for (name, class) in given {
            if classes.len() >= limits::MAX_RECORDER_CLASSES || !recorder_class_name_ok(name) {
                continue;
            }
            let Some(class) = class.as_object() else { continue };
            let mut c = Map::new();
            for field in ["count", "bytes", "evicted"] {
                c.insert(field.into(), recorder_count(class.get(field)).unwrap_or(0).into());
            }
            classes.insert(name.clone(), Value::Object(c));
        }
    }
    out.insert("classes".into(), Value::Object(classes));
    for flag in ["evicted_exact", "recovered"] {
        if let Some(Value::Bool(b)) = recorder.get(flag) {
            out.insert(flag.into(), (*b).into());
        }
    }
    if out != *recorder {
        stats.truncations += 1;
    }
    *recorder = out;
}

/// Validates + sanitizes one raw event. `now` is the server receive time.
pub fn prepare_event(raw: Value, defaults: Option<&Map<String, Value>>, now: DateTime<Utc>) -> Result<Prepared, Reject> {
    prepare_event_with(raw, defaults, now, None)
}

/// Whether a raw event is an outcome signal (`health` / `argus.outcome`, docs/adr/0039): ingest
/// then needs the project's digest key before it prepares the batch.
pub fn is_outcome_signal(raw: &Value) -> bool {
    raw.get("kind").and_then(Value::as_str) == Some("health") && raw.get("name").and_then(Value::as_str) == Some(crate::outcome::OUTCOME_EVENT_NAME)
}

/// [`prepare_event`], with the project's outcome digest key: the raw key and values of an
/// outcome signal are replaced by their digests before the scrubber runs and before anything is
/// stored. Without a key an outcome signal is refused (nothing else needs it).
pub fn prepare_event_with(
    mut raw: Value,
    defaults: Option<&Map<String, Value>>,
    now: DateTime<Utc>,
    outcome_key: Option<&[u8; 32]>,
) -> Result<Prepared, Reject> {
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
    drop_unknown_fields(obj, &mut stats);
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
    if kind == EventKind::Health && obj.get("name").and_then(Value::as_str) == Some(crate::outcome::OUTCOME_EVENT_NAME) {
        let key = outcome_key.ok_or_else(|| reject(eid, "invalid_schema", "outcome signal: this endpoint cannot seal outcome signals"))?;
        match obj.get_mut("attributes") {
            Some(Value::Object(attrs)) => crate::outcome::seal(attrs, key).map_err(|d| reject(eid, "invalid_schema", format!("outcome signal: {d}")))?,
            _ => return Err(reject(eid, "invalid_schema", "outcome signal: attributes are required")),
        }
    }
    let identifiers = scrub::identifier_attributes(kind.as_str(), obj.get("name").and_then(Value::as_str));
    match obj.get_mut("attributes") {
        Some(Value::Object(attrs)) => scrub::scrub_attributes_with(attrs, identifiers, &mut stats),
        Some(Value::Null) | None => {}
        Some(_) => return Err(reject(eid, "invalid_schema", "attributes must be an object")),
    }
    match obj.get_mut("flags") {
        Some(Value::Object(flags)) => {
            sanitize_flags(flags, &mut stats);
            if flags.is_empty() {
                obj.remove("flags");
            }
        }
        Some(Value::Null) | None => {}
        Some(_) => return Err(reject(eid, "invalid_schema", "flags must be an object")),
    }
    match obj.get_mut("recorder") {
        Some(Value::Object(recorder)) => sanitize_recorder(recorder, &mut stats),
        Some(Value::Null) | None => {}
        Some(_) => return Err(reject(eid, "invalid_schema", "recorder must be an object")),
    }
    for key in ["device", "app"] {
        match obj.get_mut(key) {
            Some(Value::Object(m)) => {
                scrub::scrub_attributes_with(m, if key == "app" { scrub::APP_IDENTIFIERS } else { &[] }, &mut stats);
                if key == "device" {
                    bound_device_context(m);
                }
            }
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

    /// The allow-lists above must name every field a real SDK sends: a field missing from them
    /// would vanish from storage without an error. The fixtures are batches recorded from
    /// published and packed SDKs (`fixtures/wire-compat`).
    #[test]
    fn nothing_a_recorded_sdk_batch_sends_is_dropped_as_undefined() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/wire-compat");
        let mut events = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name == "compat.json" || !name.ends_with(".json") {
                continue;
            }
            let rec: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for batch in rec["batches"].as_array().unwrap() {
                for event in batch["events"].as_array().unwrap() {
                    let mut kept = event.as_object().unwrap().clone();
                    drop_unknown_fields(&mut kept, &mut ScrubStats::default());
                    assert_eq!(Value::Object(kept), *event, "{name}: a field of a real SDK event is not in the allow-lists");
                    events += 1;
                }
            }
        }
        assert!(events >= 8, "only {events} recorded events were checked");
    }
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
    fn outcome_signals_are_sealed_before_the_scrubber_and_stored_without_key_or_values() {
        let key = [3u8; 32];
        let signal = |attrs: Value| {
            json!({ "event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", "kind": "health", "name": crate::outcome::OUTCOME_EVENT_NAME,
                    "occurred_at": "2026-11-12T10:00:00.000Z", "platform": "node", "attributes": attrs })
        };
        // A phone number as the key, a card number as a value: neither is stored, both compare.
        let raw = signal(json!({ "outcome": "order.paid", "outcome_event": "expect", "key": "+905551234567", "within_ms": 120000,
                                 "values": { "amount": "120.50", "card": "4111111111111111" } }));
        let p = prepare_event_with(raw, None, now(), Some(&key)).unwrap();
        let text = p.payload.to_string();
        assert!(!text.contains("905551234567") && !text.contains("4111") && !text.contains("120.5"), "{text}");
        let attrs = p.payload["attributes"].as_object().unwrap();
        assert_eq!(attrs["key_digest"], json!(crate::outcome::key_digest(&key, "order.paid", "+905551234567")));
        // The scrubber left the digests alone (no digit run, letters a–p only; a field called
        // `card` is a value here, not a key the sensitive-key rule redacts).
        let s = crate::outcome::Signal::from_stored(Some(attrs)).unwrap();
        assert_eq!(s.facts.value_digests["amount"], crate::outcome::value_digest(&key, "order.paid", "amount", "n:120.5"));
        assert_eq!(s.facts.value_digests["card"], crate::outcome::value_digest(&key, "order.paid", "card", "n:4111111111111111"));
        // Shown on request — and then scrubbed like any other string.
        let raw = signal(json!({ "outcome": "order.paid", "outcome_event": "fulfil", "key": "+905551234567", "show_key": true }));
        let p = prepare_event_with(raw, None, now(), Some(&key)).unwrap();
        assert_eq!(p.payload["attributes"]["key"], "[phone]");
        // Malformed: refused with the reason. Without a digest key: refused.
        let raw = signal(json!({ "outcome": "order.paid", "outcome_event": "expect", "key": "k" }));
        assert!(prepare_event_with(raw.clone(), None, now(), Some(&key)).unwrap_err().detail.starts_with("outcome signal: attributes.within_ms"));
        assert!(prepare_event(raw, None, now()).is_err());
        assert!(is_outcome_signal(&signal(json!({}))));
    }

    #[test]
    fn future_clock_is_clamped() {
        let mut e = base();
        e["occurred_at"] = json!("2031-01-01T00:00:00Z");
        let p = prepare_event(e, None, now()).unwrap();
        assert_eq!(p.occurred_at, now());
    }

    /// wire-v1 §3: unknown fields are ignored — and therefore not stored, at any level: what the
    /// server does not know, §10 does not scrub.
    #[test]
    fn fields_wire_v1_does_not_define_are_not_stored() {
        let mut raw = base();
        raw["kind"] = json!("crash");
        raw["user"] = json!({ "email": "jane@example.com" });
        raw["request"] = json!({ "headers": { "authorization": "Bearer abcdefghijkl" } });
        raw["exception"] = json!({ "handled": false, "extra": "x", "values": [{ "type": "E", "message": "m", "value": "jane@example.com",
            "stack": { "format": "js", "frames": [{ "function": "f", "file": "a.js", "line": 1, "vars": { "password": "hunter2" }, "context_line": "pw" }], "registers": {} } }],
            "debug_images": [{ "type": "elf", "build_id": "ab", "path": "/home/jane/lib.so" }] });
        raw["report"] = json!({ "format": "argus_android_uncaught", "version": "1", "payload": { "thread": { "name": "main" } }, "note": "x" });
        raw["crash_context"] = json!({ "context_revision": 1, "collector_report_id": "r", "user_name": "jane" });
        raw["span"] = json!({ "kind": "server", "status": "ok", "note": "x", "links": [{ "trace_id": "t", "span_id": "s", "attrs": "x" }] });
        raw["device"] = json!({ "model": "Pixel", "custom": "kept and scrubbed: jane@example.com" });
        let p = prepare_event(raw, None, now()).unwrap();
        let stored = p.payload.to_string();
        for gone in
            ["\"user\"", "\"request\"", "\"extra\"", "\"value\"", "\"vars\"", "context_line", "registers", "\"path\"", "\"note\"", "user_name", "\"attrs\""]
        {
            assert!(!stored.contains(gone), "{gone} stored: {stored}");
        }
        assert!(!stored.contains("jane@example.com") && !stored.contains("hunter2"), "{stored}");
        // What wire-v1 defines stays, open objects included.
        assert_eq!(p.payload["exception"]["values"][0]["stack"]["frames"][0]["function"], "f");
        assert_eq!(p.payload["exception"]["debug_images"][0]["build_id"], "ab");
        assert_eq!(p.payload["span"]["links"][0], json!({ "trace_id": "t", "span_id": "s" }));
        assert_eq!(p.payload["crash_context"]["collector_report_id"], "r");
        assert_eq!(p.payload["report"]["payload"]["thread"]["name"], "main");
        assert_eq!(p.payload["device"]["custom"], "kept and scrubbed: [email]");
        assert_eq!(p.payload["attributes"]["error_code"], "OFFER_LIMIT");
    }

    /// What a client before 0.7.0-rc.1 sends unmasked (G17: credentials, IBAN, IP addresses) is masked by
    /// the server in every scrubbed position; versions under a version key are not addresses.
    #[test]
    fn credentials_ibans_and_ip_addresses_are_masked_whatever_the_client_sent() {
        let key = format!("ghp_{}", "aB3dE6gH9k".repeat(4));
        let text = format!("ip 203.0.113.42 / 2001:db8::7 IBAN TR33 0006 1005 1978 6457 8413 26 key {key}");
        let masked = "ip 203.0.113.0 / 2001:db8:: IBAN [iban] key [credential]";
        let mut raw = base();
        raw["kind"] = json!("crash");
        raw["attributes"] = json!({ "note": text, "app_version": "1.2.3.4", "nested": { "host": "1.2.3.4" } });
        raw["flags"] = json!({ "min_version": "2.1.0.4", "ab_host": "2.1.0.4", "iban": "TR330006100519786457841326" });
        raw["device"] = json!({ "model": text, "os_version": "5.15.153.1-microsoft-standard-WSL2" });
        raw["app"] = json!({ "version": "1.2.3.4", "note": text });
        raw["exception"] =
            json!({ "values": [{ "type": "E", "message": text, "stack": { "format": "js", "frames": [], "raw": text } }], "component_stack": text });
        raw["report"] = json!({ "format": "kscrash_json", "version": "1", "payload": { "note": text, "system": { "os_version": "10.0.0.1" } } });
        let p = prepare_event(raw, None, now()).unwrap();
        let v = &p.payload;
        for got in [
            &v["attributes"]["note"],
            &v["device"]["model"],
            &v["app"]["note"],
            &v["exception"]["values"][0]["message"],
            &v["exception"]["values"][0]["stack"]["raw"],
            &v["exception"]["component_stack"],
            &v["report"]["payload"]["note"],
        ] {
            assert_eq!(got, masked);
        }
        assert_eq!((&v["attributes"]["app_version"], &v["attributes"]["nested"]["host"]), (&json!("1.2.3.4"), &json!("1.2.3.0")));
        assert_eq!(v["flags"], json!({ "min_version": "2.1.0.4", "ab_host": "2.1.0.0", "iban": "[iban]" }));
        assert_eq!(v["device"]["os_version"], "5.15.153.1-microsoft-standard-WSL2");
        assert_eq!((&v["app"]["version"], &v["report"]["payload"]["system"]["os_version"]), (&json!("1.2.3.4"), &json!("10.0.0.1")));
        assert!(!v.to_string().contains(&key));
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

    fn error_event(extra: Value) -> Value {
        let mut e = json!({
            "event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", "kind": "error", "occurred_at": "2026-11-12T10:00:00.000Z",
            "exception": {"values": [{"type": "Error", "message": "boom"}]}
        });
        for (k, v) in extra.as_object().unwrap() {
            e[k.as_str()] = v.clone();
        }
        e
    }

    #[test]
    fn flags_are_bounded_and_value_scrubbed_but_keys_are_not_secrets() {
        let p = prepare_event(
            error_event(json!({"flags": {
                "checkout_v2": "on", "new_nav": true, "price_test": 2, "ratio": 0.25,
                "new_token_flow": true, "password_reset_v2": "treatment",
                "owner": "ali@example.com", "auth": "Bearer abcdefgh12345678",
                "long": "v".repeat(100), "astral": format!("a{}", "😀".repeat(80)),
                "": "empty key", "k".repeat(65): "key too long", "obj": {"a": 1}, "list": ["a"], "nil": null
            }})),
            None,
            now(),
        )
        .unwrap();
        let flags = p.payload["flags"].as_object().unwrap();
        assert_eq!(flags["checkout_v2"], "on");
        assert_eq!(flags["new_nav"], true);
        assert_eq!(flags["price_test"], 2);
        // Flag names that contain a sensitive word are still flag names.
        assert_eq!(flags["new_token_flow"], true);
        assert_eq!(flags["password_reset_v2"], "treatment");
        // Variants are scrubbed like any text and cut to 64 characters.
        assert_eq!(flags["owner"], "[email]");
        assert_eq!(flags["auth"], "Bearer [redacted]");
        assert_eq!(flags["long"], "v".repeat(64));
        assert_eq!(flags["astral"].as_str().unwrap().chars().count(), 64);
        for gone in ["", "obj", "list", "nil"] {
            assert!(!flags.contains_key(gone), "{gone}");
        }
        assert!(!flags.keys().any(|k| k.len() > 64));
        assert_eq!(flags.len(), 10);
        // The typed view gives variants as text.
        let variants = p.event.flag_variants();
        assert!(variants.contains(&("new_nav".into(), "true".into())));
        assert!(variants.contains(&("price_test".into(), "2".into())));
        assert!(variants.contains(&("ratio".into(), "0.25".into())));

        // More than 64 flags: 64 are kept, the event is accepted.
        let many: Map<String, Value> = (0..200).map(|i| (format!("flag_{i:03}"), json!(i % 2 == 0))).collect();
        let p = prepare_event(error_event(json!({"flags": many})), None, now()).unwrap();
        let kept = p.payload["flags"].as_object().unwrap();
        assert_eq!(kept.len(), limits::MAX_FLAGS);
        assert!(kept.contains_key("flag_000") && kept.contains_key("flag_063") && !kept.contains_key("flag_064"));
        assert!(p.stats.truncations >= 1);

        // Nothing usable left: the field is removed. Null is absent. Another type is a schema error.
        let p = prepare_event(error_event(json!({"flags": {"a": null, "b": [1]}})), None, now()).unwrap();
        assert!(p.payload.get("flags").is_none() && p.event.flags.is_none());
        assert!(prepare_event(error_event(json!({"flags": null})), None, now()).unwrap().event.flags.is_none());
        for bad in [json!("checkout_v2=on"), json!(["a"]), json!(5), json!(true)] {
            let r = prepare_event(error_event(json!({"flags": bad})), None, now()).unwrap_err();
            assert_eq!((r.reason, r.detail.as_str()), ("invalid_schema", "flags must be an object"));
        }
        // Flags on a session event (exposure) are handled the same way.
        let session = json!({"event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", "kind": "session", "name": "session.flags",
                             "occurred_at": "2026-11-12T10:00:00.000Z", "flags": {"a": "ali@example.com"}});
        assert_eq!(prepare_event(session, None, now()).unwrap().payload["flags"], json!({"a": "[email]"}));
    }

    #[test]
    fn recorder_account_is_rebuilt_from_the_named_fields_only() {
        let p = prepare_event(
            error_event(json!({"recorder": {
                "window_ms": 41200, "scope": "process", "recovered": true, "evicted_exact": false,
                "classes": {
                    "network": {"count": 40, "bytes": 18230, "evicted": 340, "note": "ali@example.com"},
                    "breadcrumb": {"count": 3},
                    "future_class": {"count": 1, "bytes": 2, "evicted": 0},
                    "Bad Name": {"count": 1}, "negative": {"count": -1, "bytes": 1.5, "evicted": "7"}, "text": "x"
                },
                "note": "ali@example.com", "token": "abc"
            }})),
            None,
            now(),
        )
        .unwrap();
        assert_eq!(
            p.payload["recorder"],
            json!({"window_ms": 41200, "scope": "process", "recovered": true, "evicted_exact": false, "classes": {
                "network": {"count": 40, "bytes": 18230, "evicted": 340},
                "breadcrumb": {"count": 3, "bytes": 0, "evicted": 0},
                "future_class": {"count": 1, "bytes": 2, "evicted": 0},
                "negative": {"count": 0, "bytes": 1, "evicted": 0}
            }})
        );
        let r = p.event.recorder.unwrap();
        assert_eq!(r.classes["network"], crate::wire::RecorderClassSummary { count: 40, bytes: 18230, evicted: 340 });
        assert_eq!((r.window_ms, r.scope.as_deref(), r.recovered), (Some(41200), Some("process"), Some(true)));
        assert!(p.stats.truncations >= 1);

        // Odd values are dropped field by field; the error is kept.
        let p =
            prepare_event(error_event(json!({"recorder": {"window_ms": -5, "scope": "galaxy", "classes": "none", "recovered": "yes"}})), None, now()).unwrap();
        assert_eq!(p.payload["recorder"], json!({"classes": {}}));
        // At most 16 classes.
        let many: Map<String, Value> = (0..40).map(|i| (format!("class_{i:02}"), json!({"count": 1}))).collect();
        let p = prepare_event(error_event(json!({"recorder": {"classes": many}})), None, now()).unwrap();
        assert_eq!(p.event.recorder.unwrap().classes.len(), limits::MAX_RECORDER_CLASSES);
        assert_eq!(prepare_event(error_event(json!({"recorder": [1]})), None, now()).unwrap_err().detail, "recorder must be an object");
        assert!(prepare_event(error_event(json!({"recorder": null})), None, now()).unwrap().event.recorder.is_none());
    }

    #[test]
    fn depth_scan() {
        assert!(json_depth_ok(br#"{"a":[{"b":"[[[[{{{"}]}"#, 3));
        assert!(!json_depth_ok(b"[[[[1]]]]", 3));
    }

    #[test]
    fn device_reproduction_context_is_kept_only_as_short_tokens() {
        let mut raw = base();
        raw["device"] = json!({ "model": "Pixel", "locale": "tr-TR", "timezone": "America/Argentina/Buenos_Aires", "browser": "Chrome", "browser_version": "131",
                                "connection": "4g" });
        let p = prepare_event(raw, None, now()).unwrap();
        assert_eq!(
            p.payload["device"],
            json!({ "model": "Pixel", "locale": "tr-TR", "timezone": "America/Argentina/Buenos_Aires", "browser": "Chrome", "browser_version": "131", "connection": "4g" })
        );
        let mut raw = base();
        raw["device"] = json!({ "model": "Pixel", "locale": "x".repeat(36), "timezone": "<script>", "browser": { "name": "Chrome" }, "browser_version": 131,
                                "connection": "" });
        let p = prepare_event(raw, None, now()).unwrap();
        assert_eq!(p.payload["device"], json!({ "model": "Pixel" }), "anything else under these names is dropped, the event is kept");
    }
}

//! Wire protocol v1 types (see `docs/protocol/wire-v1.md`).
//!
//! Only `Deserialize` is needed for inbound events: the server stores the merged + scrubbed
//! JSON value as-is, so unknown fields survive and nothing is silently re-shaped.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Deserialize)]
pub struct BatchEnvelope {
    pub schema_version: u32,
    #[serde(default)]
    pub batch_id: Option<Uuid>,
    #[serde(default)]
    pub sdk: Option<SdkInfo>,
    #[serde(default)]
    pub defaults: Option<serde_json::Map<String, Value>>,
    pub events: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdkInfo {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Error,
    Crash,
    Domain,
    Network,
    Navigation,
    Lifecycle,
    Session,
    Span,
    Health,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Error => "error",
            EventKind::Crash => "crash",
            EventKind::Domain => "domain",
            EventKind::Network => "network",
            EventKind::Navigation => "navigation",
            EventKind::Lifecycle => "lifecycle",
            EventKind::Session => "session",
            EventKind::Span => "span",
            EventKind::Health => "health",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "error" => EventKind::Error,
            "crash" => EventKind::Crash,
            "domain" => EventKind::Domain,
            "network" => EventKind::Network,
            "navigation" => EventKind::Navigation,
            "lifecycle" => EventKind::Lifecycle,
            "session" => EventKind::Session,
            "span" => EventKind::Span,
            "health" => EventKind::Health,
            _ => return None,
        })
    }

    /// Kinds that go through symbolication + grouping.
    pub fn is_error_like(self) -> bool {
        matches!(self, EventKind::Error | EventKind::Crash)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Event {
    pub event_id: Uuid,
    pub kind: EventKind,
    #[serde(default)]
    pub name: Option<String>,
    pub occurred_at: DateTime<Utc>,
    #[serde(default)]
    pub monotonic_ms: Option<f64>,
    #[serde(default)]
    pub sequence: Option<i64>,

    #[serde(default)]
    pub session_id: Option<Uuid>,
    #[serde(default)]
    pub runtime_id: Option<Uuid>,
    #[serde(default)]
    pub process_run_id: Option<Uuid>,
    #[serde(default)]
    pub operation_id: Option<Uuid>,
    #[serde(default)]
    pub subject_id: Option<String>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
    #[serde(default)]
    pub parent_span_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,

    #[serde(default)]
    pub release: Option<String>,
    #[serde(default)]
    pub dist: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub artifact_set_id: Option<String>,

    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<f64>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub error_code: Option<String>,

    #[serde(default)]
    pub attributes: Option<serde_json::Map<String, Value>>,
    /// Application-chosen grouping key (error/crash kinds). Replaces the computed fingerprint.
    #[serde(default)]
    pub fingerprint: Option<Vec<String>>,
    /// Feature flag / experiment evaluations in effect: `{ key: string | bool | number }`,
    /// bounded and scrubbed by `validate` (wire-v1 §3.2).
    #[serde(default)]
    pub flags: Option<serde_json::Map<String, Value>>,
    /// The flight recorder's account of what it flushed with this event (wire-v1 §3.1).
    #[serde(default)]
    pub recorder: Option<RecorderSummary>,
    #[serde(default)]
    pub exception: Option<Exception>,
    #[serde(default)]
    pub report: Option<Report>,
    #[serde(default)]
    pub crash_context: Option<CrashContext>,
    #[serde(default)]
    pub span: Option<SpanInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Exception {
    #[serde(default)]
    pub handled: Option<bool>,
    #[serde(default)]
    pub fatal: Option<bool>,
    #[serde(default)]
    pub mechanism: Option<String>,
    #[serde(default)]
    pub capture_id: Option<String>,
    #[serde(default)]
    pub values: Vec<ExceptionValue>,
    #[serde(default)]
    pub component_stack: Option<String>,
    #[serde(default)]
    pub debug_images: Vec<DebugImage>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExceptionValue {
    #[serde(default, rename = "type")]
    pub ty: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub stack: Option<Stack>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StackFormat {
    #[default]
    Js,
    Hermes,
    Java,
    Native,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Stack {
    #[serde(default)]
    pub format: StackFormat,
    #[serde(default)]
    pub premapped: bool,
    #[serde(default)]
    pub frames: Vec<Frame>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

/// A raw stack frame as sent by a collector (or produced by a report parser).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_app: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DebugImage {
    #[serde(default, rename = "type")]
    pub ty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Report {
    pub format: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
    #[serde(default)]
    pub payload_b64: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct CrashContext {
    #[serde(default)]
    pub context_revision: Option<i64>,
    #[serde(default)]
    pub context_persisted_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub identity_epoch: Option<i64>,
    #[serde(default)]
    pub collector_report_id: Option<String>,
    #[serde(default)]
    pub installation_id: Option<String>,
    #[serde(default)]
    pub uncertain: Option<bool>,
}

/// What the SDK's flight recorder held and had evicted when an error flushed it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecorderSummary {
    /// Time between the oldest flushed entry and the error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<u64>,
    /// `process` (everything the runtime held) or `trace` (the error's own trace, servers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default)]
    pub classes: std::collections::BTreeMap<String, RecorderClassSummary>,
    /// `false`: evictions of this trace could no longer be told apart from other traces'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evicted_exact: Option<bool>,
    /// The entries were read back from a store after the run died.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderClassSummary {
    /// Entries flushed with the event.
    #[serde(default)]
    pub count: u64,
    /// Their size as the recorder accounted it.
    #[serde(default)]
    pub bytes: u64,
    /// Older entries of the class evicted before the flush.
    #[serde(default)]
    pub evicted: u64,
}

/// Flag evaluations as text: `true` / `false` for booleans, the shortest decimal form for
/// numbers. A string variant `"true"` and the boolean are deliberately the same variant.
pub fn flag_variants(flags: &serde_json::Map<String, Value>) -> Vec<(String, String)> {
    flags
        .iter()
        .filter_map(|(k, v)| {
            let variant = match v {
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                _ => return None,
            };
            Some((k.clone(), variant))
        })
        .collect()
}

impl Event {
    /// See [`flag_variants`].
    pub fn flag_variants(&self) -> Vec<(String, String)> {
        self.flags.as_ref().map(flag_variants).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SpanInfo {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub start: Option<DateTime<Utc>>,
    #[serde(default)]
    pub status: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Response
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultStatus {
    Accepted,
    Duplicate,
    Rejected,
    Retryable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventResult {
    pub event_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    pub status: ResultStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchResponse {
    pub schema_version: u32,
    pub batch_id: Option<Uuid>,
    pub results: Vec<EventResult>,
}

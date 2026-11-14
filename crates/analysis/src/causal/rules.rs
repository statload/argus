//! The edge rules of the causal graph — every rule, and nothing but the rules (docs/adr/0011).
//!
//! A rule turns identifiers that two stored events share into one edge. Each rule has ONE kind
//! and ONE strength, fixed in [`RULES`]: nothing downstream can upgrade an edge, because the
//! strength is a property of the rule that produced it, not a field somebody sets.
//!
//! What the rules never look at to create or orient an edge between two runtimes: wall-clock
//! time. A device clock and a server clock are not comparable (RFC §7); direction across
//! runtimes comes from parent ids, echoed request ids, capture ids and digests only. Time is
//! used in exactly two places, both inside ONE runtime: the `preceded` rule (which is labelled
//! correlation) and the refusal to call a span a cause of an error it started after.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Triggered,
    Enqueued,
    Retried,
    PartOf,
    ObservedIn,
    CausedFailure,
    SameErrorObserved,
    Preceded,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Triggered => "triggered",
            Kind::Enqueued => "enqueued",
            Kind::Retried => "retried",
            Kind::PartOf => "part_of",
            Kind::ObservedIn => "observed_in",
            Kind::CausedFailure => "caused_failure",
            Kind::SameErrorObserved => "same_error_observed",
            Kind::Preceded => "preceded",
        }
    }
}

/// Ordered weakest first, so `min` over a path is the path's strength.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Strength {
    CorrelationOnly,
    Inferred,
    Proven,
}

impl Strength {
    pub fn as_str(self) -> &'static str {
        match self {
            Strength::CorrelationOnly => "correlation_only",
            Strength::Inferred => "inferred",
            Strength::Proven => "proven",
        }
    }

    pub fn parse(s: &str) -> Option<Strength> {
        Some(match s {
            "correlation_only" => Strength::CorrelationOnly,
            "inferred" => Strength::Inferred,
            "proven" => Strength::Proven,
            _ => return None,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Rule {
    pub id: &'static str,
    pub kind: Kind,
    pub strength: Strength,
    /// What must hold in the stored data for the rule to fire.
    pub proof: &'static str,
}

macro_rules! rules {
    ($($name:ident = $id:literal, $kind:ident, $strength:ident, $proof:literal;)*) => {
        $(pub static $name: Rule = Rule { id: $id, kind: Kind::$kind, strength: Strength::$strength, proof: $proof };)*
        /// The complete rule table, in the order the ADR documents it.
        pub static RULES: &[&Rule] = &[$(&$name),*];
    };
}

rules! {
    TRACE_PARENT = "trace_parent", Triggered, Proven,
        "Same trace_id, and the handling span's parent_span_id is the span_id of the request (W3C traceparent sent with the request).";
    REQUEST_ID_ECHO = "request_id_echo", Triggered, Proven,
        "A client request and a server handling from different runtimes carry the same request_id, and that id matches exactly one request and one handling.";
    JOB_TRACE_PARENT = "job_trace_parent", Enqueued, Proven,
        "The job attempt's consumer span continues the trace context carried in the job options: same trace_id, parent_span_id = the span that enqueued it.";
    JOB_ATTEMPT_IDENTITY = "job_attempt_identity", Retried, Proven,
        "Two attempt spans carry the same (queue_namespace, job_id, execution_id) and consecutive attempt numbers.";
    SPAN_ID = "span_id", PartOf, Proven,
        "The event carries the trace_id and span_id of the span it was recorded in.";
    SPAN_NESTING = "span_nesting", PartOf, Proven,
        "Same trace_id, and the span's parent_span_id is the span_id of the enclosing span.";
    REQUEST_ID_LOCAL = "request_id_local", PartOf, Proven,
        "The event carries the request_id of exactly one request recorded by the same runtime.";
    OPERATION_ID = "operation_id", PartOf, Proven,
        "The event carries the operation_id of the business operation.";
    SESSION_ID = "session_id", PartOf, Proven,
        "The event carries the session_id.";
    RELEASE = "release", ObservedIn, Proven,
        "The event was reported by a runtime of that release.";
    SPAN_PARENTAGE = "span_parentage", CausedFailure, Proven,
        "A failed span (or an unhandled error in a span) is the direct child, by parent_span_id in one trace, of the span in which the other failure surfaced.";
    SPAN_PARENTAGE_UNVERIFIED = "span_parentage_unverified_hop", CausedFailure, Inferred,
        "Linked by parent_span_ids in one trace, but a span on the path was not received, did not report a status, or ended ok: the ids connect the two failures, the propagation between them is not observed.";
    PROCEDURE_CALL = "procedure_call", CausedFailure, Proven,
        "A call span (attributes.procedure_path P) that failed, or holds the call's outcome report (mechanism trpc, also for an answer the app classified expected), is a direct child of the handling of a request, and a client error recorded in that request names the call P; it is the only client error of the request that does (one request may carry several calls: a tRPC HTTP batch).";
    PROCEDURE_CALL_AMBIGUOUS = "procedure_call_ambiguous", CausedFailure, Inferred,
        "As procedure_call, but several client errors of the request name the same procedure path: the procedure was called more than once in the batch, and the path names the procedure, not which of its calls.";
    CAPTURE_CAUSE_CHAIN = "capture_cause_chain", CausedFailure, Proven,
        "Two reports share a capture_id and the cause chain of one contains the thrown exception of the other.";
    CAUSE_CHAIN_MATCH = "cause_chain_match", CausedFailure, Inferred,
        "The cause chain of one report names the exception (type and message) thrown in the other, and both carry the same trace_id, request_id or operation_id; no capture_id joins them.";
    CAPTURE_ID = "capture_id", SameErrorObserved, Proven,
        "Two error reports carry the same exception.capture_id: one thrown error seen on two capture paths.";
    CAPTURE_ID_REFERENCE = "capture_id_reference", SameErrorObserved, Proven,
        "An event's attributes.capture_id names the capture_id of an error report.";
    ERROR_DIGEST = "error_digest", SameErrorObserved, Proven,
        "A client-side observation carries the digest of exactly one stored server-side error report.";
    ERROR_DIGEST_OCCURRENCE_UNKNOWN = "error_digest_occurrence_unknown", SameErrorObserved, Inferred,
        "A client-side observation carries a digest that several stored server-side reports share: the digest proves which error it is, not which occurrence; the report closest in server receive time is linked.";
    TEMPORAL_ADJACENCY = "temporal_adjacency", Preceded, CorrelationOnly,
        "Two failures recorded next to each other by ONE runtime in the same session or operation, with no identifier linking them. Order is the runtime's own sequence. This is correlation, never a cause.";
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct Exc {
    #[serde(default, rename = "type")]
    pub ty: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// One stored event, reduced to what the rules read (`argus_storage_postgres::causal`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Ev {
    pub event_id: Uuid,
    pub kind: String,
    #[serde(default)]
    pub name: Option<String>,
    pub occurred_at: DateTime<Utc>,
    #[serde(default)]
    pub received_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub duration_ms: Option<f64>,
    #[serde(default)]
    pub runtime_id: Option<Uuid>,
    #[serde(default)]
    pub sequence: Option<i64>,
    #[serde(default)]
    pub session_id: Option<Uuid>,
    #[serde(default)]
    pub operation_id: Option<Uuid>,
    #[serde(default)]
    pub trace_id: Option<String>,
    #[serde(default)]
    pub span_id: Option<String>,
    #[serde(default)]
    pub parent_span_id: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub release: Option<String>,
    #[serde(default)]
    pub span_kind: Option<String>,
    #[serde(default)]
    pub span_status: Option<String>,
    /// `exception.capture_id`: the identity of one thrown error.
    #[serde(default)]
    pub capture_id: Option<String>,
    /// `attributes.capture_id`: an event that points at an error report.
    #[serde(default)]
    pub ref_capture_id: Option<String>,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub mechanism: Option<String>,
    #[serde(default)]
    pub handled: Option<bool>,
    /// `[0]` is the thrown error, the rest its cause chain.
    #[serde(default)]
    pub exceptions: Vec<Exc>,
    #[serde(default)]
    pub attrs: Map<String, Value>,
    #[serde(default)]
    pub issue_id: Option<Uuid>,
    /// False when only the error projection is left (timeline retention passed).
    #[serde(default = "yes")]
    pub in_timeline: bool,
}

fn yes() -> bool {
    true
}

impl Ev {
    pub fn is_error(&self) -> bool {
        self.kind == "error" || self.kind == "crash"
    }

    /// A span-like event: it IS a span (its span_id names itself), not an event inside one.
    pub fn is_span(&self) -> bool {
        (self.kind == "span" || self.kind == "network") && self.trace_id.is_some() && self.span_id.is_some()
    }

    pub fn span_key(&self) -> Option<(&str, &str)> {
        Some((self.trace_id.as_deref()?, self.span_id.as_deref()?))
    }

    pub fn end(&self) -> Option<DateTime<Utc>> {
        let ms = self.duration_ms.filter(|d| d.is_finite() && *d >= 0.0)?;
        Some(self.occurred_at + chrono::Duration::milliseconds(ms.min(86_400_000.0) as i64))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpanRole {
    /// An outgoing request: a browser/mobile `network` event or a `client` / `producer` span.
    Request,
    /// The handling of an incoming request: a `server` span.
    Handling,
    /// One attempt of a queue job: a `consumer` span.
    Job,
    Internal,
}

impl SpanRole {
    pub fn node_type(self) -> &'static str {
        match self {
            SpanRole::Request => "request",
            SpanRole::Handling => "handling",
            SpanRole::Job => "job",
            SpanRole::Internal => "span",
        }
    }
}

pub fn span_role(ev: &Ev) -> SpanRole {
    if ev.kind == "network" {
        return SpanRole::Request;
    }
    match ev.span_kind.as_deref() {
        Some("client" | "producer") => SpanRole::Request,
        Some("server") => SpanRole::Handling,
        Some("consumer") => SpanRole::Job,
        _ => SpanRole::Internal,
    }
}

/// Whether the span-like event says it failed. `None`: it does not say (status `unset`, a
/// cancelled request) — unknown is never read as ok.
pub fn span_failed(ev: &Ev) -> Option<bool> {
    match (ev.span_status.as_deref(), ev.outcome.as_deref()) {
        (Some("error"), _) | (_, Some("error" | "timeout")) => Some(true),
        (Some("ok"), _) | (_, Some("ok")) => Some(false),
        _ => None,
    }
}

/// A failure the analysis reasons about: an error or crash report, or any event that says it
/// ended in error.
pub fn is_failure(ev: &Ev) -> bool {
    ev.is_error() || span_failed(ev) == Some(true)
}

/// The edge a stored parent link stands for, by what the CHILD is. The parent link itself
/// (same trace_id, child.parent_span_id = parent.span_id) is checked by the caller's lookup.
pub fn span_link(child: SpanRole) -> &'static Rule {
    match child {
        SpanRole::Handling => &TRACE_PARENT,
        SpanRole::Job => &JOB_TRACE_PARENT,
        SpanRole::Request | SpanRole::Internal => &SPAN_NESTING,
    }
}

/// Whether a failure travels along a parent link towards the parent. A job attempt runs after
/// the request that enqueued it has answered: its failure is not the request's.
pub fn failure_travels_up(child: SpanRole) -> bool {
    child != SpanRole::Job
}

/// How one failure site relates to the nearest failure site above it in the span tree.
/// `source_failed`: the source's own span reported an error, or an unhandled error was captured
/// in it. `between`: status of every span passed on the way up (none for a direct child).
pub fn propagation(source_failed: bool, between: &[Option<bool>]) -> &'static Rule {
    if source_failed && between.is_empty() { &SPAN_PARENTAGE } else { &SPAN_PARENTAGE_UNVERIFIED }
}

/// Inside ONE runtime: did `source` begin after `target` was recorded? Then it cannot be its
/// cause. Across runtimes the answer is always "unknown" (false): clocks are not comparable.
pub fn began_after(source: &Ev, target: &Ev) -> bool {
    if source.runtime_id.is_none() || source.runtime_id != target.runtime_id {
        return false;
    }
    // A span's sequence number is taken when it ends; only for point events is it "when".
    match (source.is_span(), target.is_span(), source.sequence, target.sequence) {
        (false, false, Some(a), Some(b)) => a > b,
        _ => source.occurred_at > target.end().unwrap_or(target.occurred_at),
    }
}

/// Which of two events of ONE runtime was recorded first, and by what. `None` across runtimes.
pub fn recorded_before(a: &Ev, b: &Ev) -> Option<(bool, &'static str)> {
    if a.runtime_id.is_none() || a.runtime_id != b.runtime_id {
        return None;
    }
    Some(match (a.sequence, b.sequence) {
        (Some(x), Some(y)) if x != y => (x < y, "sequence"),
        _ => ((a.occurred_at, a.event_id) < (b.occurred_at, b.event_id), "runtime_clock"),
    })
}

/// `preceded`: two failures next to each other in one runtime, sharing a session or operation.
/// Returns what they share. Never fires across runtimes.
pub fn temporal_adjacency(earlier: &Ev, later: &Ev) -> Option<&'static str> {
    recorded_before(earlier, later).filter(|(before, _)| *before)?;
    if earlier.operation_id.is_some() && earlier.operation_id == later.operation_id {
        Some("operation_id")
    } else if earlier.session_id.is_some() && earlier.session_id == later.session_id {
        Some("session_id")
    } else {
        None
    }
}

fn same_exception(a: &Exc, b: &Exc) -> bool {
    let filled = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.trim().is_empty());
    filled(&a.ty) && filled(&a.message) && a.ty == b.ty && a.message == b.message
}

/// Does `wrapper`'s cause chain (everything after the thrown error) contain what `inner` threw?
pub fn wraps(wrapper: &Ev, inner: &Ev) -> bool {
    let Some(thrown) = inner.exceptions.first() else { return false };
    wrapper.exceptions.len() > 1 && wrapper.exceptions[1..].iter().any(|c| same_exception(c, thrown))
}

/// An identifier two events share that scopes them to one request / trace / operation.
pub fn shared_scope(a: &Ev, b: &Ev) -> Option<&'static str> {
    if a.trace_id.is_some() && a.trace_id == b.trace_id {
        Some("trace_id")
    } else if a.request_id.is_some() && a.request_id == b.request_id {
        Some("request_id")
    } else if a.operation_id.is_some() && a.operation_id == b.operation_id {
        Some("operation_id")
    } else {
        None
    }
}

pub struct Link {
    pub rule: &'static Rule,
    /// `true`: the edge runs from the first argument to the second.
    pub forward: bool,
    pub directed: bool,
}

/// Two error reports with the same capture id. Directed (inner → wrapper) only when the cause
/// chain says which one wraps the other; otherwise it is one error seen twice, with no direction.
pub fn capture_link(a: &Ev, b: &Ev) -> Option<Link> {
    let id = a.capture_id.as_deref().filter(|c| !c.is_empty())?;
    if a.event_id == b.event_id || b.capture_id.as_deref() != Some(id) || !a.is_error() || !b.is_error() {
        return None;
    }
    Some(match (wraps(b, a), wraps(a, b)) {
        (true, false) => Link { rule: &CAPTURE_CAUSE_CHAIN, forward: true, directed: true },
        (false, true) => Link { rule: &CAPTURE_CAUSE_CHAIN, forward: false, directed: true },
        _ => Link { rule: &CAPTURE_ID, forward: true, directed: false },
    })
}

/// Cause chain without a capture id: `inner → wrapper`, inferred, and only inside a shared
/// trace / request / operation — an equal message elsewhere proves nothing.
pub fn cause_chain_link(wrapper: &Ev, inner: &Ev) -> Option<&'static str> {
    if wrapper.event_id == inner.event_id || !wrapper.is_error() || !inner.is_error() {
        return None;
    }
    let joined_by_capture = wrapper.capture_id.is_some() && wrapper.capture_id == inner.capture_id;
    if joined_by_capture || !wraps(wrapper, inner) || wraps(inner, wrapper) {
        return None;
    }
    shared_scope(wrapper, inner)
}

/// Is this the server-side report a digest originates from?
pub fn digest_origin(ev: &Ev) -> bool {
    ev.is_error() && (ev.platform.as_deref() == Some("node") || ev.mechanism.as_deref() == Some("next_request"))
}

/// The server report(s) an observation's digest points at. One candidate: proven. Several: the
/// digest names the error, not the occurrence — the one closest in SERVER receive time (one
/// clock for both sides) is linked, as an inference.
pub fn digest_link<'a>(observer: &Ev, origins: &[&'a Ev]) -> Option<(&'static Rule, &'a Ev)> {
    let digest = observer.digest.as_deref().filter(|d| !d.is_empty())?;
    let candidates: Vec<&Ev> = origins
        .iter()
        .copied()
        .filter(|o| o.event_id != observer.event_id && o.digest.as_deref() == Some(digest) && digest_origin(o) && o.runtime_id != observer.runtime_id)
        .collect();
    match candidates.as_slice() {
        [] => None,
        [only] => Some((&ERROR_DIGEST, only)),
        many => {
            let at = observer.received_at.unwrap_or(observer.occurred_at);
            let distance = |o: &&Ev| ((o.received_at.unwrap_or(o.occurred_at) - at).num_milliseconds().abs(), o.event_id);
            many.iter().copied().min_by_key(distance).map(|o| (&ERROR_DIGEST_OCCURRENCE_UNKNOWN, o))
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum RequestIdMatch {
    /// Exactly one request and one handling: `(client index, server index)`.
    Unique(usize, usize),
    /// The id is not an identity here (reused, retried, or generated per page).
    Ambiguous {
        requests: usize,
        handlings: usize,
    },
    None,
}

/// `request_id` is an application value, not a trace id (wire-v1 §3): it proves a link only
/// when it is unique on both sides and the two sides are different runtimes.
pub fn request_id_match(requests: &[&Ev], handlings: &[&Ev]) -> RequestIdMatch {
    match (requests.len(), handlings.len()) {
        (0, _) | (_, 0) => RequestIdMatch::None,
        (1, 1) if requests[0].runtime_id.is_some() && requests[0].runtime_id != handlings[0].runtime_id => RequestIdMatch::Unique(0, 0),
        (1, 1) => RequestIdMatch::None,
        (r, h) => RequestIdMatch::Ambiguous { requests: r, handlings: h },
    }
}

/// Clocks of two runtimes joined by a proven link disagree when the child starts before its
/// parent does, or (for a synchronous hop) after the parent ended. Returns the disagreement in
/// ms: negative = the child's clock is behind. Informational: it never changes an edge.
pub const CLOCK_SKEW_TOLERANCE_MS: i64 = 250;

pub fn clock_skew_ms(parent: &Ev, child: &Ev, synchronous: bool) -> Option<i64> {
    if parent.runtime_id.is_some() && parent.runtime_id == child.runtime_id {
        return None;
    }
    let early = (child.occurred_at - parent.occurred_at).num_milliseconds();
    if early < -CLOCK_SKEW_TOLERANCE_MS {
        return Some(early);
    }
    let late = (child.occurred_at - parent.end().filter(|_| synchronous)?).num_milliseconds();
    (late > CLOCK_SKEW_TOLERANCE_MS).then_some(late)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct JobIdentity {
    pub queue_namespace: String,
    pub job_id: String,
    pub execution_id: String,
}

fn attr_text(ev: &Ev, key: &str) -> Option<String> {
    match ev.attrs.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The call of a request an event is about (wire-v1 "tRPC calls"): `attributes.procedure_path` on
/// a call span, on the error recorded in it, and on the client error of that call.
pub fn procedure_path(ev: &Ev) -> Option<String> {
    attr_text(ev, "procedure_path").filter(|p| p.len() <= 200 && !redacted(p))
}

/// Markers the scrubber (wire-v1 §10) leaves where it replaced something. A job or execution
/// id made of 13+ digits can look like a card or phone number to it.
const SCRUB_MARKERS: &[&str] = &["[card]", "[phone]", "[tckn]", "[email]", "[jwt]", "[redacted]"];

fn redacted(text: &str) -> bool {
    SCRUB_MARKERS.iter().any(|m| text.contains(m))
}

/// The execution id current SDKs send (wire-v1 §10.1): `ex1` + 32 letters `a`–`p`, a hash of
/// queue namespace, job id and creation time. It is the whole identity of an execution by
/// itself, and no scrub rule can match it.
pub fn opaque_execution_id(id: &str) -> bool {
    id.len() == 35 && id.strip_prefix("ex1").is_some_and(|rest| rest.bytes().all(|b| (b'a'..=b'p').contains(&b)))
}

/// The event names a job, but its identity was replaced by the scrubber. Only data of SDKs
/// before the opaque execution id can be in this state: their id was `<job id>@<timestamp ms>`,
/// and `42@[card]` is what every execution of job 42 whose timestamp happens to pass a checksum
/// looks like, so it identifies none of them. With an opaque execution id a redacted `job_id`
/// or queue name (application text, scrubbed like any other) costs a label, not the identity.
pub fn job_identity_redacted(ev: &Ev) -> bool {
    if attr_text(ev, "execution_id").is_some_and(|id| opaque_execution_id(&id)) {
        return false;
    }
    ["queue_namespace", "job_id", "execution_id"].iter().any(|k| attr_text(ev, k).is_some_and(|v| redacted(&v)))
}

/// `(identity, attempt)` of a job attempt span or of an error captured in one (wire: the
/// BullMQ integration's attributes). A job id alone is not an identity: ids are reused. A
/// redacted legacy id is not one either.
pub fn job_attempt(ev: &Ev) -> Option<(JobIdentity, i64)> {
    if job_identity_redacted(ev) {
        return None;
    }
    let identity =
        JobIdentity { queue_namespace: attr_text(ev, "queue_namespace")?, job_id: attr_text(ev, "job_id")?, execution_id: attr_text(ev, "execution_id")? };
    let attempt = ev.attrs.get("attempt").and_then(Value::as_i64).filter(|a| (1..=1_000_000).contains(a))?;
    Some((identity, attempt))
}

/// Why a chain stops, or why an absence must not be read as "nothing happened".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GapKind {
    NoBackendHandling,
    RequestNotPropagated,
    MissingParent,
    SpanNotReceived,
    JobWithoutProducer,
    JobIdentityRedacted,
    AmbiguousRequestId,
    ClockSkew,
    OrderUnknownAcrossRuntimes,
    TelemetryDropped,
    TimelineExpired,
    TraceTruncated,
    GraphTruncated,
}

impl GapKind {
    pub fn as_str(self) -> &'static str {
        match self {
            GapKind::NoBackendHandling => "no_backend_handling",
            GapKind::RequestNotPropagated => "request_not_propagated",
            GapKind::MissingParent => "missing_parent",
            GapKind::SpanNotReceived => "span_not_received",
            GapKind::JobWithoutProducer => "job_without_producer",
            GapKind::JobIdentityRedacted => "job_identity_redacted",
            GapKind::AmbiguousRequestId => "ambiguous_request_id",
            GapKind::ClockSkew => "clock_skew",
            GapKind::OrderUnknownAcrossRuntimes => "order_unknown_across_runtimes",
            GapKind::TelemetryDropped => "telemetry_dropped",
            GapKind::TimelineExpired => "timeline_expired",
            GapKind::TraceTruncated => "trace_truncated",
            GapKind::GraphTruncated => "graph_truncated",
        }
    }
}

/// "browser" reads better than "web" in a sentence about a request.
pub fn runtime_word(platform: Option<&str>) -> &'static str {
    match platform {
        Some("web") => "browser",
        Some("ios" | "android") => "mobile",
        Some("node") => "server-side",
        _ => "client",
    }
}

/// The request's ids never left its runtime. SDKs that give every request a span of its own
/// say so with `attributes.trace_propagated = false` (wire-v1 §3); older ones sent such a
/// request without trace ids at all.
pub fn request_not_propagated(platform: Option<&str>, label: &str) -> String {
    let who = runtime_word(platform);
    format!(
        "The {who} request {label} carried no trace context (its host is not a trace propagation target, or it is a third party): its handling cannot be linked."
    )
}

/// `false` only when the SDK said so: absence means the ids were sent (every SDK before the flag
/// attached ids only to requests that carried them).
pub fn trace_propagated(ev: &Ev) -> bool {
    ev.attrs.get("trace_propagated") != Some(&Value::Bool(false))
}

/// A span that says which datastore it called (`attributes.db.system`, wire-v1 §3): a query or
/// a cache command. It is an outgoing request like any other, except that nothing on the other
/// side reports to Argus by design — so its failure is never a "no backend handling" gap.
pub fn is_datastore_call(ev: &Ev) -> bool {
    ev.kind == "span" && ev.attrs.get("db_system").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

pub fn no_backend_handling(platform: Option<&str>, label: &str) -> String {
    let who = runtime_word(platform);
    format!(
        "The {who} request {label} has no matching backend handling — the called service is not instrumented, or its telemetry was dropped or sampled out. Nothing is known about what happened behind this request."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const T: &str = "0af7651916cd43dd8448eb211c80319c";

    fn at(ms: i64) -> DateTime<Utc> {
        "2026-11-13T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::milliseconds(ms)
    }

    fn ev(kind: &str, runtime: u128, ms: i64) -> Ev {
        Ev { event_id: Uuid::now_v7(), kind: kind.into(), occurred_at: at(ms), runtime_id: Some(Uuid::from_u128(runtime)), ..Default::default() }
    }

    fn error(runtime: u128, ms: i64, chain: &[(&str, &str)]) -> Ev {
        let exceptions = chain.iter().map(|(t, m)| Exc { ty: Some(t.to_string()), message: Some(m.to_string()) }).collect();
        Ev { exceptions, ..ev("error", runtime, ms) }
    }

    #[test]
    fn every_rule_has_one_kind_one_strength_and_a_unique_id() {
        let mut ids: Vec<&str> = RULES.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), RULES.len());
        assert!(RULES.iter().all(|r| !r.proof.is_empty()));
        // Temporal order is the only source of `preceded`, and `preceded` is the only kind that
        // is correlation: no rule can make time a cause, and none can make correlation stronger.
        for r in RULES.iter() {
            assert_eq!(r.kind == Kind::Preceded, r.strength == Strength::CorrelationOnly, "{}", r.id);
            assert_eq!(r.kind == Kind::Preceded, r.id == "temporal_adjacency", "{}", r.id);
        }
        assert!(Strength::CorrelationOnly < Strength::Inferred && Strength::Inferred < Strength::Proven);
        for s in [Strength::CorrelationOnly, Strength::Inferred, Strength::Proven] {
            assert_eq!(Strength::parse(s.as_str()), Some(s));
        }
    }

    #[test]
    fn a_parent_link_is_named_by_what_the_child_is() {
        assert_eq!(span_link(SpanRole::Handling).id, "trace_parent");
        assert_eq!(span_link(SpanRole::Job).id, "job_trace_parent");
        assert_eq!(span_link(SpanRole::Internal).id, "span_nesting");
        assert_eq!(span_link(SpanRole::Request).id, "span_nesting");
        // A job's failure is not the failure of the request that enqueued it.
        assert!(!failure_travels_up(SpanRole::Job));
        assert!(failure_travels_up(SpanRole::Handling) && failure_travels_up(SpanRole::Internal));
    }

    #[test]
    fn span_roles_and_status_come_from_the_event_and_unknown_is_not_ok() {
        let span = |kind: &str, status: Option<&str>, outcome: Option<&str>| Ev {
            trace_id: Some(T.into()),
            span_id: Some("b7ad6b7169203331".into()),
            span_kind: Some(kind.into()),
            span_status: status.map(str::to_string),
            outcome: outcome.map(str::to_string),
            ..ev("span", 1, 0)
        };
        assert_eq!(span_role(&span("server", None, None)), SpanRole::Handling);
        assert_eq!(span_role(&span("client", None, None)), SpanRole::Request);
        assert_eq!(span_role(&span("consumer", None, None)), SpanRole::Job);
        assert_eq!(span_role(&span("internal", None, None)), SpanRole::Internal);
        assert_eq!(span_role(&Ev { kind: "network".into(), ..span("", None, None) }), SpanRole::Request);
        assert_eq!(span_failed(&span("server", Some("error"), None)), Some(true));
        assert_eq!(span_failed(&span("server", Some("ok"), Some("ok"))), Some(false));
        assert_eq!(span_failed(&span("server", Some("unset"), None)), None);
        assert_eq!(span_failed(&span("client", None, Some("timeout"))), Some(true));
        assert_eq!(span_failed(&span("client", None, Some("cancelled"))), None);
        // An error event without ids is a failure but not a span.
        assert!(is_failure(&ev("error", 1, 0)) && !ev("error", 1, 0).is_span());
        assert!(!is_failure(&ev("domain", 1, 0)));
    }

    #[test]
    fn propagation_is_proven_only_for_a_failed_direct_child() {
        assert_eq!(propagation(true, &[]).id, "span_parentage");
        assert_eq!(propagation(true, &[]).strength, Strength::Proven);
        // The source's own span did not say it failed.
        assert_eq!(propagation(false, &[]).strength, Strength::Inferred);
        // A span in between was not received, said nothing, or ended ok.
        for hop in [None, Some(false)] {
            assert_eq!(propagation(true, &[hop]).id, "span_parentage_unverified_hop");
        }
    }

    #[test]
    fn a_span_that_began_after_the_error_is_not_its_cause_but_only_one_clock_can_say_so() {
        let failure = Ev { sequence: Some(10), ..ev("error", 1, 1_000) };
        let later_call = Ev { trace_id: Some(T.into()), span_id: Some("00f067aa0ba902b7".into()), ..ev("span", 1, 1_500) };
        let earlier_call = Ev { duration_ms: Some(200.0), ..Ev { occurred_at: at(700), ..later_call.clone() } };
        assert!(began_after(&later_call, &failure));
        assert!(!began_after(&earlier_call, &failure));
        // Another runtime, same timestamps: its clock proves nothing.
        let remote = Ev { runtime_id: Some(Uuid::from_u128(2)), ..later_call.clone() };
        assert!(!began_after(&remote, &failure));
        // Two point events of one runtime: the sequence decides, even against the wall clock.
        let first = Ev { sequence: Some(4), ..ev("error", 1, 9_000) };
        let second = Ev { sequence: Some(5), ..ev("error", 1, 100) };
        assert!(began_after(&second, &first) && !began_after(&first, &second));
    }

    #[test]
    fn preceded_needs_one_runtime_and_a_shared_session_or_operation() {
        let session = Some(Uuid::from_u128(77));
        let a = Ev { sequence: Some(1), session_id: session, ..ev("error", 1, 0) };
        let b = Ev { sequence: Some(2), session_id: session, ..ev("error", 1, 50) };
        assert_eq!(temporal_adjacency(&a, &b), Some("session_id"));
        assert_eq!(temporal_adjacency(&b, &a), None, "direction is the runtime's own order");
        // The wall clock went backwards (NTP step): the sequence still decides.
        let b_skewed = Ev { occurred_at: at(-60_000), ..b.clone() };
        assert_eq!(temporal_adjacency(&a, &b_skewed), Some("session_id"));
        // Same session id, another runtime (a server that was handed the session id): no order.
        let other_runtime = Ev { runtime_id: Some(Uuid::from_u128(2)), ..b.clone() };
        assert_eq!(temporal_adjacency(&a, &other_runtime), None);
        assert_eq!(recorded_before(&a, &other_runtime), None);
        // Same runtime, nothing shared: adjacency alone is not even a correlation edge.
        let no_session = Ev { session_id: None, ..b.clone() };
        assert_eq!(temporal_adjacency(&a, &no_session), None);
        let op = Some(Uuid::from_u128(5));
        assert_eq!(temporal_adjacency(&Ev { operation_id: op, ..a.clone() }, &Ev { operation_id: op, ..no_session }), Some("operation_id"));
    }

    #[test]
    fn a_shared_capture_id_is_one_error_and_the_cause_chain_gives_the_direction() {
        let inner = Ev { capture_id: Some("c1".into()), ..error(1, 0, &[("DbTimeout", "pool exhausted")]) };
        let wrapper = Ev { capture_id: Some("c1".into()), ..error(1, 5, &[("CheckoutError", "payment failed"), ("DbTimeout", "pool exhausted")]) };
        let link = capture_link(&inner, &wrapper).unwrap();
        assert_eq!((link.rule.id, link.forward, link.directed), ("capture_cause_chain", true, true));
        let reversed = capture_link(&wrapper, &inner).unwrap();
        assert_eq!((reversed.rule.id, reversed.forward), ("capture_cause_chain", false));
        // Same capture id, same exception on two paths: one error seen twice, no direction.
        let twin = Ev { event_id: Uuid::now_v7(), ..inner.clone() };
        let same = capture_link(&inner, &twin).unwrap();
        assert_eq!((same.rule.id, same.directed), ("capture_id", false));
        // Different capture ids, an empty id, or the event itself: nothing.
        assert!(capture_link(&inner, &Ev { capture_id: Some("c2".into()), ..wrapper.clone() }).is_none());
        assert!(capture_link(&Ev { capture_id: Some(String::new()), ..inner.clone() }, &Ev { capture_id: Some(String::new()), ..wrapper.clone() }).is_none());
        assert!(capture_link(&inner, &inner).is_none());
    }

    #[test]
    fn a_cause_chain_without_capture_id_is_an_inference_and_needs_a_shared_scope() {
        let inner = Ev { trace_id: Some(T.into()), ..error(1, 0, &[("DbTimeout", "pool exhausted")]) };
        let wrapper = Ev { trace_id: Some(T.into()), ..error(2, 0, &[("CheckoutError", "payment failed"), ("DbTimeout", "pool exhausted")]) };
        assert_eq!(cause_chain_link(&wrapper, &inner), Some("trace_id"));
        assert_eq!(CAUSE_CHAIN_MATCH.strength, Strength::Inferred);
        // The same text in an unrelated trace proves nothing.
        let elsewhere = Ev { trace_id: Some("f".repeat(32)), ..inner.clone() };
        assert_eq!(cause_chain_link(&wrapper, &elsewhere), None);
        // The thrown error of the wrapper is not its own cause chain.
        let same_top = Ev { trace_id: Some(T.into()), ..error(1, 0, &[("CheckoutError", "payment failed")]) };
        assert_eq!(cause_chain_link(&wrapper, &same_top), None);
        // A type without a message is too weak to match on.
        let vague = Ev { exceptions: vec![Exc { ty: Some("Error".into()), message: None }], ..inner.clone() };
        let vague_wrapper = Ev { exceptions: vec![wrapper.exceptions[0].clone(), Exc { ty: Some("Error".into()), message: None }], ..wrapper.clone() };
        assert_eq!(cause_chain_link(&vague_wrapper, &vague), None);
    }

    #[test]
    fn a_digest_names_the_error_and_names_the_occurrence_only_when_it_is_alone() {
        let server = |ms: i64| Ev {
            digest: Some("3912".into()),
            platform: Some("node".into()),
            mechanism: Some("next_request".into()),
            received_at: Some(at(ms)),
            ..error(2, ms, &[("Error", "render failed")])
        };
        let seen = Ev { digest: Some("3912".into()), platform: Some("web".into()), received_at: Some(at(900)), ..ev("domain", 1, 500_000) };
        let one = server(0);
        let (rule, origin) = digest_link(&seen, &[&one]).unwrap();
        assert_eq!((rule.id, origin.event_id), ("error_digest", one.event_id));
        // Several server reports share the digest: an inference, chosen by SERVER receive time —
        // the observer's own clock (500 s ahead here) plays no part.
        let (far, near) = (server(-50_000), server(1_000));
        let (rule, origin) = digest_link(&seen, &[&far, &near]).unwrap();
        assert_eq!((rule.id, rule.strength, origin.event_id), ("error_digest_occurrence_unknown", Strength::Inferred, near.event_id));
        // Another digest, a non-server report, or the same runtime: no link.
        assert!(digest_link(&seen, &[&Ev { digest: Some("other".into()), ..server(0) }]).is_none());
        assert!(digest_link(&seen, &[&Ev { platform: Some("web".into()), mechanism: None, ..server(0) }]).is_none());
        assert!(digest_link(&seen, &[&Ev { runtime_id: seen.runtime_id, ..server(0) }]).is_none());
        assert!(digest_link(&Ev { digest: None, ..seen.clone() }, &[&one]).is_none());
    }

    #[test]
    fn a_request_id_links_only_when_it_is_unique_on_both_sides() {
        let client = ev("network", 1, 0);
        let server = ev("span", 2, 0);
        assert_eq!(request_id_match(&[&client], &[&server]), RequestIdMatch::Unique(0, 0));
        assert_eq!(request_id_match(&[&client, &client], &[&server]), RequestIdMatch::Ambiguous { requests: 2, handlings: 1 });
        assert_eq!(request_id_match(&[&client], &[&server, &server]), RequestIdMatch::Ambiguous { requests: 1, handlings: 2 });
        assert_eq!(request_id_match(&[&client], &[]), RequestIdMatch::None);
        // One runtime calling itself is not an echo.
        assert_eq!(request_id_match(&[&client], &[&ev("span", 1, 0)]), RequestIdMatch::None);
    }

    #[test]
    fn clock_skew_is_reported_never_acted_on() {
        let request = Ev { duration_ms: Some(300.0), ..ev("network", 1, 10_000) };
        // The server clock is five minutes behind: its handling "starts" before the request.
        assert_eq!(clock_skew_ms(&request, &ev("span", 2, -290_000), true), Some(-300_000));
        // … or ahead: it "starts" after the request has ended.
        assert_eq!(clock_skew_ms(&request, &ev("span", 2, 40_300), true), Some(30_000));
        // Within tolerance, or one runtime: nothing to report.
        assert_eq!(clock_skew_ms(&request, &ev("span", 2, 10_100), true), None);
        assert_eq!(clock_skew_ms(&request, &ev("span", 1, -290_000), true), None);
        // A job legitimately starts long after its producer ended.
        assert_eq!(clock_skew_ms(&request, &ev("span", 2, 3_600_000), false), None);
        assert_eq!(clock_skew_ms(&request, &ev("span", 2, 0), false), Some(-10_000));
    }

    #[test]
    fn a_job_attempt_is_identified_by_queue_job_execution_and_attempt() {
        let attempt = |n: Value, execution: &str| {
            let attrs = json!({ "queue_namespace": "bull:mail", "job_id": 17, "execution_id": execution, "attempt": n });
            Ev { attrs: attrs.as_object().unwrap().clone(), ..ev("span", 3, 0) }
        };
        let (first, n1) = job_attempt(&attempt(json!(1), "17@1700")).unwrap();
        let (second, n2) = job_attempt(&attempt(json!(2), "17@1700")).unwrap();
        assert_eq!((first.clone(), n1, n2), (second, 1, 2));
        assert_eq!(first.job_id, "17");
        // A re-run of the same job id is another execution, not a retry.
        assert_ne!(job_attempt(&attempt(json!(1), "17@1800")).unwrap().0, first);
        // Hostile or missing attempt numbers identify nothing.
        for bad in [json!("2"), json!(0), json!(-1), json!(1e12), Value::Null] {
            assert!(job_attempt(&attempt(bad, "17@1700")).is_none());
        }
        assert!(job_attempt(&ev("span", 3, 0)).is_none());
        // Data of SDKs before the opaque id: an execution id whose timestamp passed the card
        // checksum arrived redacted. Every such execution of the job looks the same: no identity.
        let scrubbed = attempt(json!(1), "17@[card]");
        assert!(job_identity_redacted(&scrubbed) && job_attempt(&scrubbed).is_none());
        // The same format where the id survived keeps identifying the execution.
        assert!(!job_identity_redacted(&attempt(json!(1), "17@1700")));
    }

    #[test]
    fn an_opaque_execution_id_is_the_identity_whatever_happened_to_the_job_id() {
        let ex = |c: char| format!("ex1{}", c.to_string().repeat(32));
        let attempt = |job_id: &str, queue: &str, execution: &str, n: i64| {
            let attrs = json!({ "queue_namespace": queue, "job_id": job_id, "execution_id": execution, "attempt": n });
            Ev { attrs: attrs.as_object().unwrap().clone(), ..ev("span", 3, 0) }
        };
        assert!(opaque_execution_id(&ex('a')) && opaque_execution_id(&ex('p')));
        for other in ["17@1700", "17@[card]", "ex1", &ex('q'), &ex('A'), &format!("{}a", ex('a')), &ex('a')[..34], &format!("ex2{}", "a".repeat(32)), ""] {
            assert!(!opaque_execution_id(other), "{other:?}");
        }
        // The application's job id was a phone number and its queue is named after a mailbox:
        // both are redacted, the execution is still one execution with two attempts…
        let (first, n1) = job_attempt(&attempt("[phone]", "bull:[email]", &ex('c'), 1)).unwrap();
        let (second, n2) = job_attempt(&attempt("[phone]", "bull:[email]", &ex('c'), 2)).unwrap();
        assert_eq!((first.clone(), n1, n2), (second, 1, 2));
        assert!(!job_identity_redacted(&attempt("[phone]", "bull:[email]", &ex('c'), 1)));
        // …and another job whose id was redacted to the same text is another execution.
        assert_ne!(job_attempt(&attempt("[phone]", "bull:[email]", &ex('d'), 1)).unwrap().0, first);
        // A marker inside something that only looks opaque is still a redacted legacy id.
        assert!(job_identity_redacted(&attempt("17", "bull:mail", "ex1[card]", 1)));
    }

    #[test]
    fn the_missing_backend_sentence_says_what_is_not_known() {
        let text = no_backend_handling(Some("web"), "POST /api/pay");
        assert!(text.starts_with("The browser request POST /api/pay has no matching backend handling — "), "{text}");
        assert!(text.contains("not instrumented") && text.contains("dropped"));
        assert!(no_backend_handling(Some("node"), "GET /x").starts_with("The server-side request"));
        // A request whose ids were never sent is not "a backend that did not report".
        let text = request_not_propagated(Some("ios"), "GET [external]");
        assert!(text.starts_with("The mobile request GET [external] carried no trace context"), "{text}");
        let request = |attrs: Value| Ev { attrs: attrs.as_object().unwrap().clone(), ..ev("network", 1, 0) };
        assert!(!trace_propagated(&request(json!({ "trace_propagated": false }))));
        // Absent (every SDK before the flag), true, or not a boolean: the ids were sent.
        for attrs in [json!({}), json!({ "trace_propagated": true }), json!({ "trace_propagated": "false" }), json!({ "trace_propagated": 0 })] {
            assert!(trace_propagated(&request(attrs)));
        }
        // A datastore call is not a request something should have answered for.
        let call = |kind: &str, attrs: Value| Ev { attrs: attrs.as_object().unwrap().clone(), ..ev(kind, 1, 0) };
        assert!(is_datastore_call(&call("span", json!({ "db_system": "postgresql" }))));
        assert!(!is_datastore_call(&call("span", json!({}))) && !is_datastore_call(&call("network", json!({ "db_system": "redis" }))));
    }
}

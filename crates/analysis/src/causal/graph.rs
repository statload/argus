//! Builds the causal graph of one investigation from loaded events, and reads it: which failure
//! is the earliest proven cause, which failures are consequences, which merely happened nearby.
//!
//! Pure: no database, no clock. The rules that decide whether an edge exists and how strong it
//! is live in [`super::rules`]; this module finds the candidates, applies the rules and walks
//! the result.
//!
//! Vocabulary used below:
//! * a **span** is a stored span-like event (`span`, or a `network` event with trace ids), or a
//!   span known only because an event names it as the span it ran in (`observed: false`);
//! * a **failure unit** is one failure as far as the evidence can tell: a failed span together
//!   with the failure events recorded in it, or a failure event that sits in no span;
//! * the **causal order** is the order of `caused_failure` / directed `same_error_observed`
//!   edges between units. It is the only order the analysis uses. `preceded` edges are drawn and
//!   reported, and never walked.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use uuid::Uuid;

use super::rules::{self, Ev, GapKind, Kind, Rule, SpanRole, Strength};

const MAX_LABEL_CHARS: usize = 160;
const MAX_WALK: usize = 64;
/// Events sharing one capture id / digest that are compared pairwise.
const MAX_GROUP: usize = 8;

#[derive(Debug, Clone)]
pub struct Node {
    pub id: String,
    /// `error | event | request | handling | job | span | operation | session | release`.
    pub ty: &'static str,
    pub label: String,
    pub event_id: Option<Uuid>,
    pub issue_id: Option<Uuid>,
    pub runtime_id: Option<Uuid>,
    pub platform: Option<String>,
    pub release: Option<String>,
    pub occurred_at: Option<DateTime<Utc>>,
    pub duration_ms: Option<f64>,
    pub failed: Option<bool>,
    /// False for a span that was never received and is known only from an event that ran in it.
    pub observed: bool,
    pub attrs: Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct Edge {
    pub id: String,
    pub from: usize,
    pub to: usize,
    pub directed: bool,
    pub rule: &'static Rule,
    pub basis: Value,
    pub refs: Vec<String>,
}

impl Edge {
    pub fn kind(&self) -> Kind {
        self.rule.kind
    }
    pub fn strength(&self) -> Strength {
        self.rule.strength
    }
    pub fn reference(&self) -> String {
        format!("edge:{}", self.id)
    }
}

#[derive(Debug, Clone)]
pub struct Gap {
    pub kind: GapKind,
    pub node: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Up {
    Nested,
    Triggered,
    Enqueued,
}

struct Span {
    node: usize,
    ev: Option<usize>,
    trace: String,
    id: String,
    parent: Option<String>,
    role: SpanRole,
    failed: Option<bool>,
    runtime: Option<Uuid>,
    /// Non-span events recorded in this span.
    members: Vec<usize>,
    request_ids: BTreeSet<String>,
    up: Option<(usize, Up)>,
    has_child: bool,
}

/// One failure, as far as the evidence can tell.
#[derive(Debug, Clone, Default)]
pub struct Unit {
    /// Graph nodes of the unit: the span (if any) and the failure events in it.
    pub nodes: Vec<usize>,
    /// The node edges are drawn from/to: the first failure event, else the span.
    pub primary: usize,
    /// Error / crash events of the unit (indices into the loaded events).
    errors: Vec<usize>,
    span: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
struct UnitEdge {
    from: usize,
    to: usize,
    edge: usize,
}

pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub gaps: Vec<Gap>,
    pub units: Vec<Unit>,
    unit_of_node: HashMap<usize, usize>,
    unit_edges: Vec<UnitEdge>,
    node_of_event: HashMap<Uuid, usize>,
    events: Vec<Ev>,
    ev_of_node: HashMap<usize, usize>,
}

fn clip(s: &str) -> String {
    let s = s.trim();
    if s.chars().count() <= MAX_LABEL_CHARS {
        return s.to_string();
    }
    let mut out: String = s.chars().take(MAX_LABEL_CHARS).collect();
    out.push('…');
    out
}

fn label(ev: &Ev) -> String {
    if ev.is_error() {
        if let Some(x) = ev.exceptions.first() {
            let text = match (x.ty.as_deref(), x.message.as_deref()) {
                (Some(t), Some(m)) if !m.is_empty() => format!("{t}: {m}"),
                (Some(t), _) => t.to_string(),
                (None, Some(m)) => m.to_string(),
                (None, None) => String::new(),
            };
            if !text.is_empty() {
                return clip(&text);
            }
        }
        return clip(ev.name.as_deref().unwrap_or(&ev.kind));
    }
    let text = |k: &str| ev.attrs.get(k).and_then(Value::as_str).filter(|s| !s.is_empty());
    if ev.kind == "network" {
        let status = ev.attrs.get("status_code").and_then(Value::as_i64).map(|s| format!(" → {s}")).unwrap_or_default();
        let target = text("route").or(text("host")).unwrap_or("(unknown)");
        return clip(&format!("{} {target}{status}", text("method").unwrap_or("?")));
    }
    clip(ev.name.as_deref().unwrap_or(&ev.kind))
}

fn edge_id(kind: Kind, from: &str, to: &str, rule: &str) -> String {
    let digest = Sha256::digest(format!("{}|{from}|{to}|{rule}", kind.as_str()).as_bytes());
    hex::encode(&digest[..8])
}

struct Builder {
    events: Vec<Ev>,
    nodes: Vec<Node>,
    node_ids: HashMap<String, usize>,
    node_of_event: HashMap<Uuid, usize>,
    ev_of_node: HashMap<usize, usize>,
    edges: Vec<Edge>,
    edge_keys: HashSet<(Kind, usize, usize)>,
    gaps: Vec<Gap>,
    gap_keys: HashSet<(GapKind, Option<usize>)>,
    spans: Vec<Span>,
    span_idx: HashMap<(String, String), usize>,
    /// event index → span it was recorded in.
    anchor: HashMap<usize, usize>,
}

impl Builder {
    fn node(&mut self, node: Node) -> usize {
        if let Some(&n) = self.node_ids.get(&node.id) {
            return n;
        }
        let n = self.nodes.len();
        self.node_ids.insert(node.id.clone(), n);
        self.nodes.push(node);
        n
    }

    fn event_node(&mut self, i: usize, ty: &'static str, id: String, failed: Option<bool>) -> usize {
        let ev = &self.events[i];
        let mut attrs = ev.attrs.clone();
        for (key, value) in [("name", &ev.name), ("outcome", &ev.outcome), ("mechanism", &ev.mechanism), ("span_kind", &ev.span_kind)] {
            if let Some(v) = value {
                attrs.insert(key.into(), json!(v));
            }
        }
        if let Some(handled) = ev.handled.filter(|_| ev.is_error()) {
            attrs.insert("handled".into(), json!(handled));
        }
        let node = Node {
            id,
            ty,
            label: label(ev),
            event_id: Some(ev.event_id),
            issue_id: ev.issue_id,
            runtime_id: ev.runtime_id,
            platform: ev.platform.clone(),
            release: ev.release.clone(),
            occurred_at: Some(ev.occurred_at),
            duration_ms: ev.duration_ms,
            failed,
            observed: true,
            attrs,
        };
        let event_id = ev.event_id;
        let n = self.node(node);
        self.node_of_event.insert(event_id, n);
        self.ev_of_node.insert(n, i);
        n
    }

    fn context_node(&mut self, ty: &'static str, id: String, label: String) -> usize {
        self.node(Node {
            id,
            ty,
            label,
            event_id: None,
            issue_id: None,
            runtime_id: None,
            platform: None,
            release: None,
            occurred_at: None,
            duration_ms: None,
            failed: None,
            observed: true,
            attrs: Map::new(),
        })
    }

    fn refs_of(&self, nodes: &[usize]) -> Vec<String> {
        let mut refs = BTreeSet::new();
        for &n in nodes {
            let node = &self.nodes[n];
            if let Some(id) = node.event_id {
                refs.insert(format!("event:{id}"));
            }
            match node.ty {
                "operation" | "session" | "release" => {
                    refs.insert(node.id.clone());
                }
                _ => {}
            }
            // A span that was not received is known from the events that ran in it.
            if let Some(rest) = node.id.strip_prefix("span:") {
                if let Some((trace, _)) = rest.split_once(':') {
                    refs.insert(format!("trace:{trace}"));
                }
                if !node.observed
                    && let Some(&s) = self.span_idx.get(&split_span_id(&node.id))
                {
                    refs.extend(self.spans[s].members.iter().map(|&m| format!("event:{}", self.events[m].event_id)));
                }
            }
        }
        refs.into_iter().collect()
    }

    /// Adds an edge unless the same kind already joins the two nodes. Returns its index.
    fn edge(&mut self, rule: &'static Rule, from: usize, to: usize, directed: bool, basis: Value) -> Option<usize> {
        if from == to {
            return None;
        }
        let key = if directed { (rule.kind, from, to) } else { (rule.kind, from.min(to), from.max(to)) };
        if !self.edge_keys.insert(key) {
            return None;
        }
        let id = edge_id(rule.kind, &self.nodes[from].id, &self.nodes[to].id, rule.id);
        let refs = self.refs_of(&[from, to]);
        self.edges.push(Edge { id, from, to, directed, rule, basis, refs });
        Some(self.edges.len() - 1)
    }

    fn gap(&mut self, kind: GapKind, node: Option<usize>, message: String) {
        if self.gap_keys.insert((kind, node)) {
            self.gaps.push(Gap { kind, node, message });
        }
    }
}

/// What the loader could not load completely. An absence is reported as a gap only where the
/// loader looked.
#[derive(Debug, Default, Clone)]
pub struct Partial {
    /// Traces of which not every event was loaded.
    pub truncated_traces: HashSet<String>,
    /// `(trace, span)` whose children were asked for by id, so "it has none" is known even in a
    /// truncated trace.
    pub children_loaded: HashSet<(String, String)>,
}

fn split_span_id(node_id: &str) -> (String, String) {
    let rest = node_id.strip_prefix("span:").unwrap_or(node_id);
    let (trace, span) = rest.split_once(':').unwrap_or((rest, ""));
    (trace.to_string(), span.to_string())
}

/// Builds the graph. `partial`: what was not loaded completely — an absence there is not
/// reported as a gap.
pub fn build(events: Vec<Ev>, partial: &Partial) -> Graph {
    let truncated_traces = &partial.truncated_traces;
    let mut events = events;
    // Deterministic output whatever order the loader returned.
    events.sort_by_key(|e| (e.occurred_at, e.event_id));
    let mut seen = HashSet::new();
    events.retain(|e| seen.insert(e.event_id));

    let mut b = Builder {
        events,
        nodes: Vec::new(),
        node_ids: HashMap::new(),
        node_of_event: HashMap::new(),
        ev_of_node: HashMap::new(),
        edges: Vec::new(),
        edge_keys: HashSet::new(),
        gaps: Vec::new(),
        gap_keys: HashSet::new(),
        spans: Vec::new(),
        span_idx: HashMap::new(),
        anchor: HashMap::new(),
    };

    // ---- 1. spans that were received --------------------------------------------------------
    for i in 0..b.events.len() {
        let ev = &b.events[i];
        if !ev.is_span() {
            continue;
        }
        let (trace, id) = ev.span_key().map(|(t, s)| (t.to_string(), s.to_string())).expect("is_span");
        if b.span_idx.contains_key(&(trace.clone(), id.clone())) {
            continue; // a second event claiming the same span id: kept out, the first one stands
        }
        let (role, failed, runtime, parent) = (rules::span_role(ev), rules::span_failed(ev), ev.runtime_id, ev.parent_span_id.clone());
        let request_ids: BTreeSet<String> = ev.request_id.iter().cloned().collect();
        let node = b.event_node(i, role.node_type(), format!("span:{trace}:{id}"), failed);
        b.span_idx.insert((trace.clone(), id.clone()), b.spans.len());
        b.spans.push(Span { node, ev: Some(i), trace, id, parent, role, failed, runtime, members: Vec::new(), request_ids, up: None, has_child: false });
    }

    // ---- 2. events, and the spans they say they ran in --------------------------------------
    for i in 0..b.events.len() {
        if b.node_of_event.contains_key(&b.events[i].event_id) {
            continue;
        }
        let ev = &b.events[i];
        let ty = if ev.is_error() {
            "error"
        } else if ev.kind == "network" {
            "request"
        } else {
            "event"
        };
        let failed = rules::is_failure(ev).then_some(true);
        let key = ev.span_key().map(|(t, s)| (t.to_string(), s.to_string()));
        let (runtime, parent, platform, request_id) = (ev.runtime_id, ev.parent_span_id.clone(), ev.platform.clone(), ev.request_id.clone());
        let id = format!("event:{}", ev.event_id);
        b.event_node(i, ty, id, failed);
        let Some((trace, span_id)) = key else { continue };
        let s = match b.span_idx.get(&(trace.clone(), span_id.clone())) {
            Some(&s) => s,
            None => {
                let short: String = span_id.chars().take(16).collect();
                let node = b.node(Node {
                    id: format!("span:{trace}:{span_id}"),
                    ty: "span",
                    label: format!("span {short} (not received)"),
                    event_id: None,
                    issue_id: None,
                    runtime_id: runtime,
                    platform,
                    release: None,
                    occurred_at: None,
                    duration_ms: None,
                    failed: None,
                    observed: false,
                    attrs: Map::new(),
                });
                b.span_idx.insert((trace.clone(), span_id.clone()), b.spans.len());
                b.spans.push(Span {
                    node,
                    ev: None,
                    trace,
                    id: span_id,
                    parent: None,
                    role: SpanRole::Internal,
                    failed: None,
                    runtime,
                    members: Vec::new(),
                    request_ids: BTreeSet::new(),
                    up: None,
                    has_child: false,
                });
                b.spans.len() - 1
            }
        };
        // An event in a span carries that span's parent too: the only thing known about a span
        // that was never received.
        if b.spans[s].ev.is_none() && b.spans[s].parent.is_none() {
            b.spans[s].parent = parent;
        }
        b.spans[s].members.push(i);
        b.spans[s].request_ids.extend(request_id);
        b.anchor.insert(i, s);
    }

    // ---- 3. events tied to a request of their own runtime by request id ---------------------
    for i in 0..b.events.len() {
        let ev = &b.events[i];
        if ev.is_span() || b.anchor.contains_key(&i) {
            continue;
        }
        let Some(rid) = ev.request_id.as_deref() else { continue };
        let candidates: Vec<usize> = (0..b.spans.len())
            .filter(|&s| {
                b.spans[s].ev.is_some_and(|e| {
                    b.events[e].request_id.as_deref() == Some(rid) && b.events[e].runtime_id.is_some() && b.events[e].runtime_id == ev.runtime_id
                })
            })
            .collect();
        match candidates.as_slice() {
            [] => {}
            [s] => {
                b.spans[*s].members.push(i);
                b.anchor.insert(i, *s);
            }
            many => {
                let n = b.node_of_event[&ev.event_id];
                let msg = format!("request_id {rid:?} names {} requests of the same runtime: the event cannot be tied to one of them.", many.len());
                b.gap(GapKind::AmbiguousRequestId, Some(n), msg);
            }
        }
    }

    // ---- 4. parent links ---------------------------------------------------------------------
    for s in 0..b.spans.len() {
        let Some(parent_id) = b.spans[s].parent.clone() else {
            if b.spans[s].role == SpanRole::Job {
                let msg = format!(
                    "Job attempt {} carries no trace context of its producer (the job was not enqueued with the trace in its options): what enqueued it is unknown.",
                    b.nodes[b.spans[s].node].label
                );
                b.gap(GapKind::JobWithoutProducer, Some(b.spans[s].node), msg);
            }
            continue;
        };
        let Some(&p) = b.span_idx.get(&(b.spans[s].trace.clone(), parent_id.clone())) else {
            if !truncated_traces.contains(&b.spans[s].trace) {
                let short: String = parent_id.chars().take(16).collect();
                let msg = format!(
                    "{} references parent span {short}, which was not received (sampled out, dropped, or an uninstrumented hop): the chain above it is unknown.",
                    b.nodes[b.spans[s].node].label
                );
                b.gap(GapKind::MissingParent, Some(b.spans[s].node), msg);
            }
            continue;
        };
        if p == s {
            continue;
        }
        let role = b.spans[s].role;
        let rule = rules::span_link(role);
        let (child_node, parent_node) = (b.spans[s].node, b.spans[p].node);
        let mut basis = json!({ "trace_id": b.spans[s].trace, "parent_span_id": parent_id, "span_id": b.spans[s].id });
        let up = match role {
            SpanRole::Handling => Up::Triggered,
            SpanRole::Job => Up::Enqueued,
            _ => Up::Nested,
        };
        if let Some((job, attempt)) = b.spans[s].ev.and_then(|e| rules::job_attempt(&b.events[e])) {
            basis["job"] = json!({ "queue_namespace": job.queue_namespace, "job_id": job.job_id, "execution_id": job.execution_id, "attempt": attempt });
        }
        // Clocks of the two runtimes, when both spans were received: reported, never used.
        if let (Some(pe), Some(ce)) = (b.spans[p].ev, b.spans[s].ev)
            && let Some(skew) = rules::clock_skew_ms(&b.events[pe], &b.events[ce], up == Up::Triggered)
        {
            basis["clock_skew_ms"] = json!(skew);
            basis["order_basis"] = json!("link");
            let msg = format!(
                "The clocks of two runtimes disagree by about {} ms ({} vs {}): their order is taken from the trace link, not from the timestamps.",
                skew.abs(),
                b.nodes[parent_node].label,
                b.nodes[child_node].label
            );
            b.gap(GapKind::ClockSkew, Some(child_node), msg);
        }
        match up {
            Up::Nested => b.edge(rule, child_node, parent_node, true, basis),
            _ => b.edge(rule, parent_node, child_node, true, basis),
        };
        b.spans[s].up = Some((p, up));
        b.spans[p].has_child = true;
    }

    // ---- 5. request ids echoed between runtimes ----------------------------------------------
    let mut by_request_id: BTreeMap<String, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for s in 0..b.spans.len() {
        for rid in b.spans[s].request_ids.clone() {
            let entry = by_request_id.entry(rid).or_default();
            match b.spans[s].role {
                SpanRole::Request => entry.0.push(s),
                // A handling, or a span that was not received but whose events carry the id.
                _ if b.spans[s].up.is_none() => entry.1.push(s),
                _ => {}
            }
        }
    }
    for (rid, (requests, handlings)) in by_request_id {
        // Stand-in events: a span that was not received speaks through its first member.
        let rep = |s: usize| b.spans[s].ev.or(b.spans[s].members.first().copied());
        let (Some(reqs), Some(hands)) =
            (requests.iter().map(|&s| rep(s)).collect::<Option<Vec<usize>>>(), handlings.iter().map(|&s| rep(s)).collect::<Option<Vec<usize>>>())
        else {
            continue;
        };
        let req_evs: Vec<&Ev> = reqs.iter().map(|&e| &b.events[e]).collect();
        let hand_evs: Vec<&Ev> = hands.iter().map(|&e| &b.events[e]).collect();
        match rules::request_id_match(&req_evs, &hand_evs) {
            rules::RequestIdMatch::Unique(r, h) => {
                let (rs, hs) = (requests[r], handlings[h]);
                // Already joined by the trace: the request id adds nothing.
                if b.spans[rs].has_child && b.spans[rs].trace == b.spans[hs].trace {
                    continue;
                }
                let basis = json!({ "request_id": rid, "request_runtime": b.spans[rs].runtime, "handling_runtime": b.spans[hs].runtime });
                let (from, to) = (b.spans[rs].node, b.spans[hs].node);
                b.edge(&rules::REQUEST_ID_ECHO, from, to, true, basis);
                b.spans[hs].up = Some((rs, Up::Triggered));
                b.spans[rs].has_child = true;
            }
            rules::RequestIdMatch::Ambiguous { requests: r, handlings: h } => {
                let node = requests.first().map(|&s| b.spans[s].node);
                let msg = format!(
                    "request_id {rid:?} matches {r} request(s) and {h} handling(s): it is not an identity here, so no request is linked to a handling by it."
                );
                b.gap(GapKind::AmbiguousRequestId, node, msg);
            }
            rules::RequestIdMatch::None => {}
        }
    }

    // ---- 6. attempts of one job --------------------------------------------------------------
    let mut attempts: HashMap<rules::JobIdentity, Vec<(i64, usize)>> = HashMap::new();
    for s in 0..b.spans.len() {
        if b.spans[s].role == SpanRole::Job && b.spans[s].ev.is_some_and(|e| rules::job_identity_redacted(&b.events[e])) {
            let msg = format!(
                "The identity of job attempt {} was redacted at ingest (a job or execution id that looks like a card or phone number, sent by an SDK older than the opaque execution id): it cannot be told apart from other executions of the job, so its attempts are not linked.",
                b.nodes[b.spans[s].node].label
            );
            b.gap(GapKind::JobIdentityRedacted, Some(b.spans[s].node), msg);
        }
        if b.spans[s].role == SpanRole::Job
            && let Some((job, n)) = b.spans[s].ev.and_then(|e| rules::job_attempt(&b.events[e]))
        {
            attempts.entry(job).or_default().push((n, s));
        }
    }
    let mut attempt_groups: Vec<(rules::JobIdentity, Vec<(i64, usize)>)> = attempts.into_iter().collect();
    attempt_groups.sort_by(|a, c| (&a.0.queue_namespace, &a.0.job_id, &a.0.execution_id).cmp(&(&c.0.queue_namespace, &c.0.job_id, &c.0.execution_id)));
    for (job, mut list) in attempt_groups {
        list.sort();
        list.dedup_by_key(|(n, _)| *n);
        for pair in list.windows(2) {
            let ((a, sa), (c, sc)) = (pair[0], pair[1]);
            if c == a + 1 {
                let basis =
                    json!({ "queue_namespace": job.queue_namespace, "job_id": job.job_id, "execution_id": job.execution_id, "attempt": a, "next_attempt": c });
                let (from, to) = (b.spans[sa].node, b.spans[sc].node);
                b.edge(&rules::JOB_ATTEMPT_IDENTITY, from, to, true, basis);
            }
        }
    }

    // ---- 7. membership ------------------------------------------------------------------------
    for i in 0..b.events.len() {
        let ev = b.events[i].clone();
        let n = b.node_of_event[&ev.event_id];
        if let Some(&s) = b.anchor.get(&i) {
            let span_node = b.spans[s].node;
            let by_trace = ev.span_key().is_some_and(|(t, id)| t == b.spans[s].trace && id == b.spans[s].id);
            if by_trace {
                b.edge(&rules::SPAN_ID, n, span_node, true, json!({ "trace_id": b.spans[s].trace, "span_id": b.spans[s].id }));
            } else {
                b.edge(&rules::REQUEST_ID_LOCAL, n, span_node, true, json!({ "request_id": ev.request_id, "runtime_id": ev.runtime_id }));
            }
        }
        if let Some(op) = ev.operation_id {
            let o = b.context_node("operation", format!("operation:{op}"), format!("operation {op}"));
            b.edge(&rules::OPERATION_ID, n, o, true, json!({ "operation_id": op }));
        }
        if !rules::is_failure(&ev) {
            continue;
        }
        if let Some(session) = ev.session_id {
            let s = b.context_node("session", format!("session:{session}"), format!("session {session}"));
            b.edge(&rules::SESSION_ID, n, s, true, json!({ "session_id": session }));
        }
        if let Some(release) = ev.release.as_deref().filter(|_| ev.is_error()) {
            let r = b.context_node("release", format!("release:{release}"), clip(release));
            b.edge(&rules::RELEASE, n, r, true, json!({ "release": release }));
        }
    }

    // ---- 8. failure units ---------------------------------------------------------------------
    let mut units: Vec<Unit> = Vec::new();
    let mut unit_of_span: HashMap<usize, usize> = HashMap::new();
    // A request that carried several calls (a tRPC HTTP batch, ADR 0025): the client errors that
    // name their call are one failure per procedure path, not one failure of the request.
    let mut calls_of_span: HashMap<usize, Vec<(String, usize)>> = HashMap::new();
    let order = |events: &[Ev], list: &mut Vec<usize>| {
        list.sort_by_key(|&i| (events[i].runtime_id, events[i].sequence.unwrap_or(i64::MAX), events[i].occurred_at, events[i].event_id))
    };
    // A handling that failed only because calls inside it failed (no failure of its own was
    // recorded) is where those failures pass through to the request, not a failure of its own:
    // otherwise every call's failure would reach every call's client error through it.
    // A call failed when its span says so, or when it holds the integration's outcome report (an
    // error the app classified `expected` does not mark the span failed).
    let call_path = |b: &Builder, c: usize| match b.spans[c].ev {
        Some(e) => rules::procedure_path(&b.events[e]),
        None => b.spans[c].members.iter().find_map(|&m| rules::procedure_path(&b.events[m])),
    };
    let call_failed =
        |b: &Builder, c: usize| b.spans[c].failed == Some(true) || b.spans[c].members.iter().any(|&m| b.events[m].mechanism.as_deref() == Some("trpc"));
    let mut explained_by_calls: HashSet<usize> = HashSet::new();
    // (handling, procedure path) → failed calls: a path that failed twice in one batch names neither.
    let mut failed_calls: HashMap<(usize, String), usize> = HashMap::new();
    for c in 0..b.spans.len() {
        let Some((p, Up::Nested)) = b.spans[c].up else { continue };
        let Some(path) = call_path(&b, c) else { continue };
        if b.spans[p].role != SpanRole::Handling || !call_failed(&b, c) {
            continue;
        }
        *failed_calls.entry((p, path)).or_default() += 1;
        if !b.spans[p].members.iter().any(|&m| rules::is_failure(&b.events[m])) {
            explained_by_calls.insert(p);
        }
    }
    for s in 0..b.spans.len() {
        let mut failures: Vec<usize> = b.spans[s].members.iter().copied().filter(|&m| rules::is_failure(&b.events[m])).collect();
        if b.spans[s].failed != Some(true) && failures.is_empty() || explained_by_calls.contains(&s) {
            continue;
        }
        order(&b.events, &mut failures);
        if b.spans[s].ev.is_none() {
            let first = failures.iter().find(|&&m| b.events[m].is_error()).or(failures.first());
            let primary = first.map_or(b.spans[s].node, |&m| b.node_of_event[&b.events[m].event_id]);
            let msg = format!(
                "The span {} ran in was not received (still open, sampled out or dropped): whether it failed, and what it called, is unknown.",
                b.nodes[primary].label
            );
            b.gap(GapKind::SpanNotReceived, Some(b.spans[s].node), msg);
        }
        let mut by_call: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        if b.spans[s].role == SpanRole::Request {
            failures.retain(|&m| match rules::procedure_path(&b.events[m]).filter(|_| b.events[m].is_error()) {
                Some(path) => {
                    by_call.entry(path).or_default().push(m);
                    false
                }
                None => true,
            });
        }
        let node_of = |m: &usize| b.node_of_event[&b.events[*m].event_id];
        if b.spans[s].failed == Some(true) || !failures.is_empty() {
            let mut nodes = vec![b.spans[s].node];
            nodes.extend(failures.iter().map(node_of));
            let errors: Vec<usize> = failures.iter().copied().filter(|&m| b.events[m].is_error()).collect();
            let primary = errors.first().or(failures.first()).map_or(b.spans[s].node, node_of);
            unit_of_span.insert(s, units.len());
            units.push(Unit { nodes, primary, errors, span: Some(s) });
        }
        for (path, errors) in by_call {
            calls_of_span.entry(s).or_default().push((path, units.len()));
            units.push(Unit { nodes: errors.iter().map(node_of).collect(), primary: node_of(&errors[0]), errors, span: Some(s) });
        }
    }
    for i in 0..b.events.len() {
        let ev = &b.events[i];
        if ev.is_span() || b.anchor.contains_key(&i) || !rules::is_failure(ev) {
            continue;
        }
        let n = b.node_of_event[&ev.event_id];
        units.push(Unit { nodes: vec![n], primary: n, errors: if ev.is_error() { vec![i] } else { vec![] }, span: None });
    }

    // ---- 9. failures travelling up the span tree ---------------------------------------------
    let mut unit_edges: Vec<UnitEdge> = Vec::new();
    for u in 0..units.len() {
        let Some(s) = units[u].span else { continue };
        let unhandled = b.spans[s].members.iter().any(|&m| b.events[m].is_error() && b.events[m].handled == Some(false));
        let source_failed = b.spans[s].failed == Some(true) || (b.spans[s].failed.is_none() && unhandled);
        // Which call the failure is in: the call span it happened in or below (a span that was not
        // received is known by its errors, which carry the path too). An error recorded in the
        // handling itself, outside any call, belongs to the whole request.
        let in_call = |b: &Builder, c: usize| (b.spans[c].role != SpanRole::Handling).then(|| call_path(b, c)).flatten().map(|path| (c, path));
        let mut call = in_call(&b, s);
        let mut handling: Option<usize> = None;
        let mut between: Vec<Option<bool>> = Vec::new();
        let mut between_roles: Vec<SpanRole> = Vec::new();
        let mut via: Vec<String> = Vec::new();
        let mut cur = s;
        let mut visited = HashSet::from([s]);
        let target = loop {
            let Some((p, up)) = b.spans[cur].up else { break None };
            if up == Up::Enqueued || !rules::failure_travels_up(b.spans[cur].role) || visited.len() > MAX_WALK || !visited.insert(p) {
                break None;
            }
            if unit_of_span.contains_key(&p) || calls_of_span.contains_key(&p) {
                break Some(p);
            }
            between.push(b.spans[p].failed);
            between_roles.push(b.spans[p].role);
            via.push(b.spans[p].id.clone());
            if call.is_none() {
                call = in_call(&b, p);
            }
            if handling.is_none() && b.spans[p].role == SpanRole::Handling {
                handling = Some(p);
            }
            cur = p;
        };
        let Some(target_span) = target else { continue };
        // The units of the target span this failure reaches, and by which rule.
        let mut targets: Vec<(usize, &'static Rule)> = Vec::new();
        let calls = calls_of_span.get(&target_span);
        let path = call.as_ref().map(|(_, p)| p.as_str());
        // Calls of the same procedure that failed in this request: two of them name neither.
        let failed_with_path = match (handling, path) {
            (Some(h), Some(p)) => failed_calls.get(&(h, p.to_string())).copied().unwrap_or(0),
            _ => 0,
        };
        match (calls, path) {
            (Some(calls), Some(path)) => {
                if let Some(&(_, t)) = calls.iter().find(|(c, _)| c == path) {
                    // The client error names this call; through nothing but the request's handling.
                    let direct = call.as_ref().is_some_and(|(c, _)| *c == s && call_failed(&b, s))
                        && between_roles.iter().all(|r| *r == SpanRole::Handling)
                        && between.len() <= 1;
                    let rule = if units[t].errors.len() > 1 || failed_with_path > 1 {
                        &rules::PROCEDURE_CALL_AMBIGUOUS
                    } else if direct {
                        &rules::PROCEDURE_CALL
                    } else {
                        rules::propagation(source_failed, &between)
                    };
                    targets.push((t, rule));
                } else if let Some(&t) = unit_of_span.get(&target_span) {
                    // No client error names this call: it reaches only the request's own failure.
                    targets.push((t, rules::propagation(source_failed, &between)));
                }
            }
            (Some(calls), None) => {
                // A failure of the whole request: every call of it failed with it.
                targets.extend(unit_of_span.get(&target_span).map(|&t| (t, rules::propagation(source_failed, &between))));
                targets.extend(calls.iter().map(|&(_, t)| (t, rules::propagation(source_failed, &between))));
            }
            (None, _) => targets.extend(unit_of_span.get(&target_span).map(|&t| (t, rules::propagation(source_failed, &between)))),
        }
        let from = units[u].primary;
        let source_ev = b.ev_of_node.get(&from).map(|&i| b.events[i].clone());
        for (t, rule) in targets {
            // The first failure of the target that the source did not begin after; if every one of
            // them was recorded before the source began, only the target span's own failure is left.
            let to = units[t]
                .nodes
                .iter()
                .copied()
                .filter(|n| *n != b.spans[target_span].node)
                .find(|n| match (&source_ev, b.ev_of_node.get(n)) {
                    (Some(src), Some(&i)) => !rules::began_after(src, &b.events[i]),
                    _ => true,
                })
                .or((b.spans[target_span].failed == Some(true) && unit_of_span.get(&target_span) == Some(&t)).then_some(b.spans[target_span].node));
            let Some(to) = to else { continue };
            let mut basis = json!({
                "trace_id": b.spans[s].trace,
                "failed_span_id": b.spans[s].id,
                "surfaced_in_span_id": b.spans[target_span].id,
                "source_span_status": match b.spans[s].failed { Some(true) => "error", Some(false) => "ok", None => if b.spans[s].ev.is_some() { "unset" } else { "not_received" } },
                "spans_between": via,
                "spans_between_status": between.iter().map(|f| match f { Some(true) => "error", Some(false) => "ok", None => "unknown" }).collect::<Vec<_>>(),
            });
            if let (Some(path), true) = (path, calls.is_some_and(|c| c.iter().any(|(_, x)| *x == t))) {
                basis["procedure_path"] = json!(path);
                basis["client_errors_with_path"] = json!(units[t].errors.len());
                basis["failed_calls_with_path"] = json!(failed_with_path);
            }
            if let Some(e) = b.edge(rule, from, to, true, basis) {
                unit_edges.push(UnitEdge { from: u, to: t, edge: e });
            }
        }
    }

    // ---- 10. one error on several paths: capture ids, digests, cause chains -------------------
    let mut unit_of_node: HashMap<usize, usize> = HashMap::new();
    for (u, unit) in units.iter().enumerate() {
        for &n in &unit.nodes {
            unit_of_node.insert(n, u);
        }
    }
    let mut same_failure: Vec<(usize, usize)> = Vec::new();
    let mut link = |b: &mut Builder, rule: &'static Rule, from_ev: usize, to_ev: usize, directed: bool, basis: Value| {
        let (from, to) = (b.node_of_event[&b.events[from_ev].event_id], b.node_of_event[&b.events[to_ev].event_id]);
        let Some(e) = b.edge(rule, from, to, directed, basis) else { return };
        if let (Some(&uf), Some(&ut)) = (unit_of_node.get(&from), unit_of_node.get(&to))
            && uf != ut
        {
            if directed {
                unit_edges.push(UnitEdge { from: uf, to: ut, edge: e });
            } else {
                same_failure.push((uf, ut));
            }
        }
    };
    let mut by_capture: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut by_digest: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, ev) in b.events.iter().enumerate() {
        if let Some(c) = ev.capture_id.as_deref().filter(|c| !c.is_empty() && ev.is_error()) {
            by_capture.entry(c.to_string()).or_default().push(i);
        }
        if let Some(d) = ev.digest.as_deref().filter(|d| !d.is_empty()) {
            by_digest.entry(d.to_string()).or_default().push(i);
        }
    }
    for (capture, group) in &by_capture {
        let group = &group[..group.len().min(MAX_GROUP)];
        for (x, &i) in group.iter().enumerate() {
            for &j in &group[x + 1..] {
                let Some(l) = rules::capture_link(&b.events[i], &b.events[j]) else { continue };
                let (from, to) = if l.forward { (i, j) } else { (j, i) };
                link(&mut b, l.rule, from, to, l.directed, json!({ "capture_id": capture }));
            }
        }
    }
    for i in 0..b.events.len() {
        let Some(capture) = b.events[i].ref_capture_id.clone().filter(|c| !c.is_empty()) else { continue };
        for &j in by_capture.get(&capture).map(Vec::as_slice).unwrap_or_default().iter().take(MAX_GROUP) {
            if i != j {
                link(&mut b, &rules::CAPTURE_ID_REFERENCE, j, i, true, json!({ "capture_id": capture }));
            }
        }
    }
    for (digest, group) in &by_digest {
        let origins: Vec<usize> = group.iter().copied().filter(|&i| rules::digest_origin(&b.events[i])).collect();
        for &i in group.iter().filter(|i| !origins.contains(i)).take(MAX_GROUP) {
            let origin_evs: Vec<&Ev> = origins.iter().map(|&o| &b.events[o]).collect();
            let Some((rule, origin)) = rules::digest_link(&b.events[i], &origin_evs) else { continue };
            let o = origins[origin_evs.iter().position(|e| e.event_id == origin.event_id).expect("one of the origins")];
            let issues: BTreeSet<Option<Uuid>> = origin_evs.iter().map(|e| e.issue_id).collect();
            let basis = json!({ "digest": digest, "server_reports_with_digest": origins.len(), "server_reports_one_issue": issues.len() == 1 && !issues.contains(&None),
                                "occurrence_chosen_by": if origins.len() > 1 { json!("closest server receive time") } else { Value::Null } });
            link(&mut b, rule, o, i, true, basis);
        }
    }
    let wrappers: Vec<usize> = (0..b.events.len()).filter(|&i| b.events[i].is_error() && b.events[i].exceptions.len() > 1).collect();
    for &w in wrappers.iter().take(MAX_GROUP * 4) {
        for i in 0..b.events.len() {
            if let Some(shared) = rules::cause_chain_link(&b.events[w], &b.events[i]) {
                let basis = json!({ "shared": shared, "exception_type": b.events[i].exceptions.first().and_then(|x| x.ty.clone()) });
                link(&mut b, &rules::CAUSE_CHAIN_MATCH, i, w, true, basis);
            }
        }
    }

    // One error reported twice with no direction is one failure: merge the two units.
    let mut parent: Vec<usize> = (0..units.len()).collect();
    fn find(parent: &mut [usize], x: usize) -> usize {
        let mut root = x;
        while parent[root] != root {
            root = parent[root];
        }
        let mut cur = x;
        while parent[cur] != root {
            let next = parent[cur];
            parent[cur] = root;
            cur = next;
        }
        root
    }
    for (x, y) in same_failure {
        let (rx, ry) = (find(&mut parent, x), find(&mut parent, y));
        if rx != ry {
            parent[rx.max(ry)] = rx.min(ry);
        }
    }
    let mut merged: Vec<Unit> = Vec::new();
    let mut new_index: HashMap<usize, usize> = HashMap::new();
    for u in 0..units.len() {
        let root = find(&mut parent, u);
        let idx = *new_index.entry(root).or_insert_with(|| {
            merged.push(Unit { primary: units[root].primary, span: units[root].span, ..Default::default() });
            merged.len() - 1
        });
        merged[idx].nodes.extend(units[u].nodes.iter().copied());
        merged[idx].errors.extend(units[u].errors.iter().copied());
        new_index.insert(u, idx);
    }
    let unit_edges: Vec<UnitEdge> =
        unit_edges.into_iter().map(|e| UnitEdge { from: new_index[&e.from], to: new_index[&e.to], edge: e.edge }).filter(|e| e.from != e.to).collect();
    let units = merged;
    let mut unit_of_node: HashMap<usize, usize> = HashMap::new();
    for (u, unit) in units.iter().enumerate() {
        for &n in &unit.nodes {
            unit_of_node.insert(n, u);
        }
    }

    let mut g = Graph {
        nodes: b.nodes,
        edges: b.edges,
        gaps: b.gaps,
        units,
        unit_of_node,
        unit_edges,
        node_of_event: b.node_of_event,
        events: b.events,
        ev_of_node: b.ev_of_node,
    };

    // ---- 11. requests nothing answered for ----------------------------------------------------
    for s in &b.spans {
        let children_unknown = truncated_traces.contains(&s.trace) && !partial.children_loaded.contains(&(s.trace.clone(), s.id.clone()));
        if s.role != SpanRole::Request || s.failed != Some(true) || s.has_child || children_unknown {
            continue;
        }
        // A datastore call has no handling to wait for: its failure is the end of the chain.
        if s.ev.is_some_and(|e| rules::is_datastore_call(&g.events[e])) {
            continue;
        }
        let node = &g.nodes[s.node];
        // Nothing can answer for a request whose ids were never sent: that is the gap, not a
        // backend that failed to report.
        if s.ev.is_some_and(|e| !rules::trace_propagated(&g.events[e])) {
            let message = rules::request_not_propagated(node.platform.as_deref(), &node.label);
            g.gaps.push(Gap { kind: GapKind::RequestNotPropagated, node: Some(s.node), message });
            continue;
        }
        let message = rules::no_backend_handling(node.platform.as_deref(), &node.label);
        g.gaps.push(Gap { kind: GapKind::NoBackendHandling, node: Some(s.node), message });
    }
    for (i, ev) in g.events.iter().enumerate() {
        if ev.kind == "network" && !ev.is_span() && rules::is_failure(ev) && !b.anchor.contains_key(&i) {
            let n = g.node_of_event[&ev.event_id];
            let message = rules::request_not_propagated(ev.platform.as_deref(), &g.nodes[n].label);
            g.gaps.push(Gap { kind: GapKind::RequestNotPropagated, node: Some(n), message });
        }
    }
    for trace in truncated_traces.iter().collect::<BTreeSet<_>>() {
        g.gaps.push(Gap {
            kind: GapKind::TraceTruncated,
            node: None,
            message: format!(
                "Trace {trace} has more events than were loaded (failures and their ancestors first): absences inside it are not reported as gaps."
            ),
        });
    }

    g.preceded();
    g
}

impl Graph {
    pub fn node_of_event(&self, event_id: Uuid) -> Option<usize> {
        self.node_of_event.get(&event_id).copied()
    }

    pub fn event_of_node(&self, node: usize) -> Option<&Ev> {
        self.ev_of_node.get(&node).map(|&i| &self.events[i])
    }

    pub fn unit_of_node(&self, node: usize) -> Option<usize> {
        self.unit_of_node.get(&node).copied()
    }

    fn causes_of(&self, unit: usize) -> impl Iterator<Item = &UnitEdge> {
        self.unit_edges.iter().filter(move |e| e.to == unit)
    }

    fn effects_of(&self, unit: usize) -> impl Iterator<Item = &UnitEdge> {
        self.unit_edges.iter().filter(move |e| e.from == unit)
    }

    /// Units reachable from `start` along (`down`) or against the causal order, each with the
    /// strength of its best path (the weakest edge on it) and the edges of that path, nearest
    /// first. A cycle (only hostile input can form one) ends the walk where it closes.
    fn reach(&self, start: usize, down: bool) -> Vec<(usize, Strength, usize, Vec<usize>)> {
        let mut best: HashMap<usize, (Strength, usize, Vec<usize>)> = HashMap::new();
        // Proven-only first, so a unit reachable on a proven path is never reported through a weaker one.
        for floor in [Strength::Proven, Strength::Inferred] {
            let mut queue = VecDeque::from([(start, 0usize, Vec::<usize>::new())]);
            let mut seen = HashSet::from([start]);
            while let Some((u, dist, path)) = queue.pop_front() {
                let next: Vec<&UnitEdge> = if down { self.effects_of(u).collect() } else { self.causes_of(u).collect() };
                for e in next {
                    let other = if down { e.to } else { e.from };
                    if self.edges[e.edge].strength() < floor || !seen.insert(other) {
                        continue;
                    }
                    let mut p = path.clone();
                    p.push(e.edge);
                    best.entry(other).or_insert((floor, dist + 1, p.clone()));
                    queue.push_back((other, dist + 1, p));
                }
            }
        }
        let mut out: Vec<(usize, Strength, usize, Vec<usize>)> = best.into_iter().map(|(u, (s, d, p))| (u, s, d, p)).collect();
        out.sort_by_key(|(u, s, d, _)| (*d, std::cmp::Reverse(*s), *u));
        out
    }

    /// `preceded`: neighbours in one runtime's own record that nothing else links. Drawn last, so
    /// "nothing else links them" is known; never part of any walk above.
    fn preceded(&mut self) {
        let mut by_runtime: BTreeMap<Uuid, Vec<usize>> = BTreeMap::new();
        for (i, ev) in self.events.iter().enumerate() {
            if let (true, Some(rt)) = (rules::is_failure(ev), ev.runtime_id) {
                by_runtime.entry(rt).or_default().push(i);
            }
        }
        let mut new_edges = Vec::new();
        for list in by_runtime.values_mut() {
            // A total order even when only some events carry a sequence number; the rule below
            // re-checks every neighbouring pair.
            list.sort_by_key(|&i| (self.events[i].sequence.unwrap_or(i64::MAX), self.events[i].occurred_at, self.events[i].event_id));
            for pair in list.windows(2) {
                let (a, c) = (&self.events[pair[0]], &self.events[pair[1]]);
                let Some(shared) = rules::temporal_adjacency(a, c) else { continue };
                let (na, nc) = (self.node_of_event[&a.event_id], self.node_of_event[&c.event_id]);
                let (ua, uc) = (self.unit_of_node.get(&na).copied(), self.unit_of_node.get(&nc).copied());
                let linked = match (ua, uc) {
                    (Some(x), Some(y)) => x == y || self.reach(x, true).iter().any(|r| r.0 == y) || self.reach(y, true).iter().any(|r| r.0 == x),
                    _ => false,
                };
                if linked || self.edges.iter().any(|e| (e.from, e.to) == (na, nc) || (e.from, e.to) == (nc, na)) {
                    continue;
                }
                let order_by = rules::recorded_before(a, c).map_or("sequence", |(_, by)| by);
                let basis = json!({ "shared": shared, "runtime_id": a.runtime_id, "order_by": order_by,
                                    "note": "recorded next to each other by one runtime; no identifier links them" });
                new_edges.push((na, nc, basis));
            }
        }
        for (from, to, basis) in new_edges {
            let id = edge_id(Kind::Preceded, &self.nodes[from].id, &self.nodes[to].id, rules::TEMPORAL_ADJACENCY.id);
            let refs = [from, to].iter().filter_map(|&n| self.nodes[n].event_id.map(|e| format!("event:{e}"))).collect();
            self.edges.push(Edge { id, from, to, directed: true, rule: &rules::TEMPORAL_ADJACENCY, basis, refs });
        }
    }

    /// Every event the graph was built from.
    pub fn events(&self) -> &[Ev] {
        &self.events
    }

    /// The span-like events of the failure sites on the causal path to `node`: the unit the
    /// node belongs to (distance 0 — an error names the span it was recorded in) and every
    /// unit upstream of it, nearest first, each with the strength of its best path and the
    /// rule of the weakest edge on it. Used by the dependency context (docs/adr/0016): "which
    /// failed calls are on the proven path to this error".
    pub fn failure_spans_upstream(&self, node: usize) -> Vec<(&Ev, Strength, &'static str, usize)> {
        let Some(u) = self.unit_of_node(node) else { return Vec::new() };
        let mut units = vec![(u, Strength::Proven, rules::SPAN_ID.id, 0usize)];
        for (unit, strength, distance, path) in self.reach(u, false) {
            let weakest = path.iter().map(|&e| &self.edges[e]).min_by_key(|e| e.strength()).map_or(rules::SPAN_PARENTAGE.id, |e| e.rule.id);
            units.push((unit, strength, weakest, distance));
        }
        let mut out = Vec::new();
        for (unit, strength, rule, distance) in units {
            for &n in &self.units[unit].nodes {
                if let Some(ev) = self.event_of_node(n).filter(|ev| ev.is_span()) {
                    out.push((ev, strength, rule, distance));
                }
            }
        }
        out
    }

    /// Error-to-error links for the cross-issue rollup: for every error event, the error events
    /// of the nearest failure units downstream that carry any, with the strength of the path.
    /// `(cause event, effect event, strength, rule id of the weakest edge, units between)`.
    pub fn error_pairs(&self) -> Vec<(Uuid, Uuid, Strength, &'static str, usize)> {
        let mut out = Vec::new();
        for (u, unit) in self.units.iter().enumerate() {
            if unit.errors.is_empty() {
                continue;
            }
            // Nearest units with error events: do not walk past one.
            let mut queue = VecDeque::from([(u, Strength::Proven, "", 0usize)]);
            let mut seen = HashSet::from([u]);
            while let Some((cur, strength, rule, dist)) = queue.pop_front() {
                for e in self.effects_of(cur) {
                    if !seen.insert(e.to) {
                        continue;
                    }
                    let edge = &self.edges[e.edge];
                    let (s, r) = if edge.strength() <= strength { (edge.strength(), edge.rule.id) } else { (strength, rule) };
                    if self.units[e.to].errors.is_empty() {
                        queue.push_back((e.to, s, r, dist + 1));
                        continue;
                    }
                    for &c in &unit.errors {
                        for &f in &self.units[e.to].errors {
                            out.push((self.events[c].event_id, self.events[f].event_id, s, r, dist));
                        }
                    }
                }
            }
        }
        out.sort();
        out.dedup_by_key(|p| (p.0, p.1));
        out
    }

    fn node_ref(&self, n: usize) -> Value {
        let node = &self.nodes[n];
        json!({ "node": node.id, "type": node.ty, "label": node.label, "event_id": node.event_id, "issue_id": node.issue_id,
                "runtime_id": node.runtime_id, "platform": node.platform })
    }

    fn unit_ref(&self, u: usize) -> Value {
        let unit = &self.units[u];
        let issues: BTreeSet<Uuid> = unit.errors.iter().filter_map(|&i| self.events[i].issue_id).collect();
        let mut v = self.node_ref(unit.primary);
        v["issue_ids"] = json!(issues);
        v["error_events"] = json!(unit.errors.iter().map(|&i| self.events[i].event_id).collect::<Vec<_>>());
        v["nodes"] = json!(unit.nodes.iter().map(|&n| self.nodes[n].id.as_str()).collect::<Vec<_>>());
        v
    }

    /// The request / job chain that started the work a node belongs to: `triggered` and
    /// `enqueued` edges walked upstream. Provenance, not failure causation.
    fn origin(&self, node: usize) -> Vec<Value> {
        let mut out = Vec::new();
        let mut cur = node;
        let mut seen = HashSet::from([node]);
        while out.len() < MAX_WALK {
            // Climb membership and nesting first, then one hop across a runtime or queue.
            let step = self.edges.iter().find(|e| e.to == cur && matches!(e.kind(), Kind::Triggered | Kind::Enqueued)).map(|e| (e, e.from)).or_else(|| {
                self.edges.iter().find(|e| e.from == cur && e.kind() == Kind::PartOf && self.nodes[e.to].id.starts_with("span:")).map(|e| (e, e.to))
            });
            let Some((edge, next)) = step else { break };
            if !seen.insert(next) {
                break;
            }
            if edge.kind() != Kind::PartOf {
                out.push(json!({ "edge": edge.reference(), "kind": edge.kind().as_str(), "strength": edge.strength().as_str(), "rule": edge.rule.id,
                                 "from": self.node_ref(edge.from), "to": self.node_ref(edge.to), "basis": edge.basis }));
            }
            cur = next;
        }
        out
    }

    /// Reads the graph from one focus node. See the module comment for the vocabulary.
    pub fn analyze(&self, focus: usize) -> Value {
        let Some(u) = self.unit_of_node(focus) else {
            return json!({
                "focus": self.node_ref(focus), "is_failure": false, "root_candidates": [], "upstream": [], "consequences": [], "unlinked": [],
                "origin": self.origin(focus), "hops": [],
                "note": "The focus is not a failure (no error, no failed outcome): there is no cause to look for.",
            });
        };
        let up = self.reach(u, false);
        let down = self.reach(u, true);
        let path = |edges: &[usize]| edges.iter().map(|&e| self.edges[e].reference()).collect::<Vec<_>>();
        let entry = |unit: usize, strength: Strength, distance: usize, edges: &[usize]| {
            let mut v = self.unit_ref(unit);
            v["strength"] = json!(strength.as_str());
            v["distance"] = json!(distance);
            v["path"] = json!(path(edges));
            v
        };

        // Root candidates: the units upstream that nothing is proven or inferred to have caused.
        let mut roots: Vec<Value> = Vec::new();
        for (unit, strength, distance, edges) in &up {
            if self.causes_of(*unit).next().is_none() {
                let mut v = entry(*unit, *strength, *distance, edges);
                v["is_focus"] = json!(false);
                v["why_the_chain_ends_here"] = json!(self.chain_end(*unit));
                roots.push(v);
            }
        }
        if up.is_empty() {
            let mut v = entry(u, Strength::Proven, 0, &[]);
            v["is_focus"] = json!(true);
            v["strength"] = Value::Null;
            v["why_the_chain_ends_here"] = json!(self.chain_end(u));
            roots.push(v);
        }

        // Everything else that failed nearby, and what — if anything — relates it to the focus.
        let mut in_cluster: HashSet<usize> = HashSet::from([u]);
        in_cluster.extend(up.iter().map(|r| r.0));
        in_cluster.extend(down.iter().map(|r| r.0));
        // Siblings: other consequences of the same roots.
        let mut siblings: Vec<Value> = Vec::new();
        for (root, ..) in up.iter().filter(|r| self.causes_of(r.0).next().is_none()) {
            for (unit, strength, distance, edges) in self.reach(*root, true) {
                if in_cluster.insert(unit) {
                    let mut v = entry(unit, strength, distance, &edges);
                    v["root"] = json!(self.nodes[self.units[*root].primary].id);
                    siblings.push(v);
                }
            }
        }
        let focus_ev = self.event_of_node(self.units[u].primary).or_else(|| self.units[u].nodes.iter().find_map(|&n| self.event_of_node(n)));
        let mut unlinked: Vec<Value> = Vec::new();
        let mut unknown_order = 0usize;
        for other in 0..self.units.len() {
            if in_cluster.contains(&other) {
                continue;
            }
            let adjacent = self.edges.iter().find(|e| {
                e.kind() == Kind::Preceded && {
                    let (a, c) = (self.unit_of_node(e.from), self.unit_of_node(e.to));
                    (a == Some(other) && c.is_some_and(|x| in_cluster.contains(&x))) || (c == Some(other) && a.is_some_and(|x| in_cluster.contains(&x)))
                }
            });
            let retry = self.job_of(u).is_some() && self.job_of(u) == self.job_of(other);
            let other_ev = self.units[other].nodes.iter().find_map(|&n| self.event_of_node(n));
            let mut shared: Vec<&str> = Vec::new();
            if let (Some(f), Some(o)) = (focus_ev, other_ev) {
                for (name, same) in [
                    ("trace_id", f.trace_id.is_some() && f.trace_id == o.trace_id),
                    ("operation_id", f.operation_id.is_some() && f.operation_id == o.operation_id),
                    ("session_id", f.session_id.is_some() && f.session_id == o.session_id),
                    ("runtime_id", f.runtime_id.is_some() && f.runtime_id == o.runtime_id),
                ] {
                    if same {
                        shared.push(name);
                    }
                }
            }
            let cross_runtime = matches!((focus_ev, other_ev), (Some(f), Some(o)) if f.runtime_id != o.runtime_id);
            if cross_runtime && adjacent.is_none() {
                unknown_order += 1;
            }
            let mut v = self.unit_ref(other);
            v["relation"] = json!(if retry {
                "another_attempt_of_the_same_job"
            } else if adjacent.is_some() {
                "correlation_only"
            } else {
                "unproven"
            });
            v["strength"] = if adjacent.is_some() { json!(Strength::CorrelationOnly.as_str()) } else { Value::Null };
            v["edge"] = json!(adjacent.map(Edge::reference));
            v["shares"] = json!(shared);
            v["order_known"] = json!(!cross_runtime || adjacent.is_some());
            // What the neighbour's own chain says, so "the request failed just before" can be followed.
            v["its_root_candidates"] =
                json!(self.reach(other, false).iter().filter(|r| self.causes_of(r.0).next().is_none()).take(3).map(|r| self.unit_ref(r.0)).collect::<Vec<_>>());
            unlinked.push(v);
        }

        let best_root = up.iter().filter(|r| self.causes_of(r.0).next().is_none()).min_by_key(|r| (std::cmp::Reverse(r.1), r.2));
        let hops: Vec<Value> = best_root
            .map(|(_, _, _, edges)| {
                edges
                    .iter()
                    .map(|&e| {
                        let edge = &self.edges[e];
                        json!({ "edge": edge.reference(), "kind": edge.kind().as_str(), "strength": edge.strength().as_str(), "rule": edge.rule.id,
                                "cause": self.nodes[edge.from].id, "effect": self.nodes[edge.to].id })
                    })
                    .collect()
            })
            .unwrap_or_default();

        json!({
            "focus": self.unit_ref(u),
            "is_failure": true,
            "root_candidates": roots,
            "upstream": up.iter().map(|(unit, s, d, e)| entry(*unit, *s, *d, e)).collect::<Vec<_>>(),
            "consequences": down.iter().map(|(unit, s, d, e)| entry(*unit, *s, *d, e)).collect::<Vec<_>>(),
            "same_cause": siblings,
            "unlinked": unlinked,
            "unlinked_with_unknown_order": unknown_order,
            "origin": self.origin(self.units[u].primary),
            "hops": hops,
        })
    }

    /// The job execution a failure unit belongs to, from its attempt span or an error captured in it.
    fn job_of(&self, unit: usize) -> Option<rules::JobIdentity> {
        self.units[unit].nodes.iter().find_map(|&n| self.event_of_node(n).and_then(rules::job_attempt)).map(|(job, _)| job)
    }

    /// Why nothing is known above a unit: the gap recorded on one of its nodes, or the plain
    /// statement that the evidence starts here.
    fn chain_end(&self, unit: usize) -> String {
        let nodes: HashSet<usize> = self.units[unit].nodes.iter().copied().collect();
        // Requests this failure made that nothing answered for are the most telling end.
        let unanswered = self.gaps.iter().find(|g| {
            g.kind == GapKind::NoBackendHandling
                && g.node.is_some_and(|n| self.edges.iter().any(|e| e.from == n && e.kind() == Kind::PartOf && nodes.contains(&e.to)) || nodes.contains(&n))
        });
        if let Some(g) = unanswered {
            return g.message.clone();
        }
        for kind in [GapKind::MissingParent, GapKind::SpanNotReceived, GapKind::JobWithoutProducer, GapKind::RequestNotPropagated] {
            if let Some(g) = self.gaps.iter().find(|g| g.kind == kind && g.node.is_some_and(|n| nodes.contains(&n))) {
                return g.message.clone();
            }
        }
        "No earlier failure is linked to this one by any identifier: it is the earliest failure in the evidence, or its cause was not captured.".into()
    }

    /// The graph as JSON, at most `max_nodes` nodes: the focus units, everything causally tied
    /// to them and the nodes their gaps point at come first. Returns `(data, omitted nodes,
    /// omitted edges)`.
    pub fn to_json(&self, focus: &[usize], max_nodes: usize) -> (Value, usize, usize) {
        fn mark(rank: &mut [u8], n: usize, r: u8) {
            rank[n] = rank[n].min(r);
        }
        let mut rank: Vec<u8> = vec![3; self.nodes.len()];
        let mut cluster: HashSet<usize> = HashSet::new();
        for &f in focus {
            mark(&mut rank, f, 0);
            if let Some(u) = self.unit_of_node(f) {
                cluster.insert(u);
                cluster.extend(self.reach(u, false).iter().map(|r| r.0));
                cluster.extend(self.reach(u, true).iter().map(|r| r.0));
            }
        }
        for &u in &cluster {
            self.units[u].nodes.iter().for_each(|&n| mark(&mut rank, n, 0));
        }
        for e in &self.edges {
            let causal = matches!(e.kind(), Kind::CausedFailure | Kind::SameErrorObserved | Kind::Triggered | Kind::Enqueued | Kind::Retried);
            if causal && (rank[e.from] == 0 || rank[e.to] == 0) {
                mark(&mut rank, e.from, 1);
                mark(&mut rank, e.to, 1);
            }
        }
        for unit in &self.units {
            unit.nodes.iter().for_each(|&n| mark(&mut rank, n, 2));
        }
        for g in &self.gaps {
            if let Some(n) = g.node {
                mark(&mut rank, n, 2);
            }
        }
        let mut order: Vec<usize> = (0..self.nodes.len()).collect();
        order.sort_by_key(|&n| (rank[n], n));
        let kept: HashSet<usize> = order.iter().copied().take(max_nodes.max(1)).collect();

        let nodes: Vec<Value> = (0..self.nodes.len())
            .filter(|n| kept.contains(n))
            .map(|n| {
                let node = &self.nodes[n];
                json!({
                    "id": node.id, "type": node.ty, "label": node.label, "event_id": node.event_id, "issue_id": node.issue_id,
                    "runtime_id": node.runtime_id, "platform": node.platform, "release": node.release,
                    "occurred_at": node.occurred_at, "duration_ms": node.duration_ms, "failed": node.failed, "observed": node.observed,
                    "is_focus": focus.contains(&n), "attributes": node.attrs,
                })
            })
            .collect();
        let max_edges = max_nodes.max(1) * 3;
        let mut edge_order: Vec<usize> = (0..self.edges.len()).filter(|&e| kept.contains(&self.edges[e].from) && kept.contains(&self.edges[e].to)).collect();
        // Membership is the first thing to go when edges must be cut.
        edge_order.sort_by_key(|&e| (matches!(self.edges[e].kind(), Kind::PartOf | Kind::ObservedIn), rank[self.edges[e].from].max(rank[self.edges[e].to]), e));
        let kept_edges: BTreeSet<usize> = edge_order.iter().copied().take(max_edges).collect();
        let edges: Vec<Value> = kept_edges
            .iter()
            .map(|&e| {
                let edge = &self.edges[e];
                json!({
                    "id": edge.id, "ref": edge.reference(), "kind": edge.kind().as_str(), "from": self.nodes[edge.from].id, "to": self.nodes[edge.to].id,
                    "directed": edge.directed, "strength": edge.strength().as_str(), "rule": edge.rule.id,
                    "basis": edge.basis, "evidence_refs": edge.refs,
                })
            })
            .collect();
        let gaps: Vec<Value> =
            self.gaps.iter().map(|g| json!({ "kind": g.kind.as_str(), "node": g.node.map(|n| self.nodes[n].id.as_str()), "message": g.message })).collect();
        let omitted_nodes = self.nodes.len() - nodes.len();
        let omitted_edges = self.edges.len() - edges.len();
        (json!({ "nodes": nodes, "edges": edges, "gaps": gaps }), omitted_nodes, omitted_edges)
    }

    /// Edge counts per strength and per kind (the coverage block of an answer).
    pub fn counts(&self) -> Value {
        let mut by_strength: BTreeMap<&str, usize> = BTreeMap::new();
        let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
        for e in &self.edges {
            *by_strength.entry(e.strength().as_str()).or_default() += 1;
            *by_kind.entry(e.kind().as_str()).or_default() += 1;
        }
        let mut gaps: BTreeMap<&str, usize> = BTreeMap::new();
        for g in &self.gaps {
            *gaps.entry(g.kind.as_str()).or_default() += 1;
        }
        json!({ "nodes": self.nodes.len(), "edges": self.edges.len(), "failure_units": self.units.len(),
                "edges_by_strength": by_strength, "edges_by_kind": by_kind, "gaps_by_kind": gaps })
    }
}

#[cfg(test)]
mod tests;

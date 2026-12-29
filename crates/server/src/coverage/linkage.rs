//! Backend linkage facts, asked of the causal graph engine (docs/adr/0011).
//!
//! Whether a client request has a backend handling is decided by the causal rules and by
//! nothing else: the failing event and the session's newest client requests are loaded as one
//! neighbourhood (`causal::load`), the graph is built (`causal::graph`), and a request counts
//! as linked exactly when a `triggered` edge leaves it. The gaps are the graph's own.

use argus_storage_postgres::Tx;
use argus_storage_postgres::causal::EventRef;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

use super::model::LinkFacts;
use crate::causal::graph;
use crate::causal::load::{self, Budget};
use crate::causal::rules::{self, Kind};
use crate::error::ApiResult;

/// The newest client requests of a session that are examined.
pub(crate) const MAX_REQUESTS: usize = 30;
/// One trace lookup per request and one per echoed request id, with room for the focus's own
/// chain. Proof-carrying identifiers only: nearby failures are not what is asked here.
const BUDGET: Budget = Budget { max_events: 2000, max_lookups: 90, context: false };
const MAX_LINKED_ERRORS: usize = 10;
/// Gap kinds of the graph that say a link is missing (the others are about clocks and size).
const LINK_GAPS: &[&str] = &[
    "no_backend_handling",
    "request_not_propagated",
    "missing_parent",
    "span_not_received",
    "job_without_producer",
    "job_identity_redacted",
    "ambiguous_request_id",
    "trace_truncated",
];

/// What the graph says about one client request of the timeline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RequestLink {
    /// A `triggered` edge joins it to a backend handling.
    pub has_handling: bool,
    pub failed: bool,
    /// It carried trace context or a request id.
    pub propagated: bool,
    /// A failure was recorded in its trace (its own included).
    pub trace_has_failure: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Linkage {
    pub facts: LinkFacts,
    /// By event id.
    pub requests: HashMap<String, RequestLink>,
    /// Errors of other events the graph links to the focus (causes, consequences, same cause).
    pub linked_errors: Vec<Uuid>,
}

fn is_client_request(e: &Value) -> bool {
    e["kind"] == "network" && e["platform"] != "node"
}

fn event_id(e: &Value) -> Option<Uuid> {
    e["event_id"].as_str().and_then(|s| Uuid::parse_str(s).ok())
}

fn event_ref(e: &Value) -> Option<EventRef> {
    Some(EventRef { event_id: event_id(e)?, received_at: e["received_at"].as_str().and_then(|s| s.parse().ok()) })
}

/// `timeline`: the session's events before the failure, oldest first; `None` when there is no
/// session timeline to read. `focus`: the failing event.
pub(crate) async fn examine(tx: &mut Tx, project_id: Uuid, focus: Option<Uuid>, timeline: Option<&[Value]>, server_focus: bool) -> ApiResult<Linkage> {
    let all: Vec<&Value> = timeline.unwrap_or_default().iter().filter(|e| is_client_request(e)).collect();
    let examined = &all[all.len().saturating_sub(MAX_REQUESTS)..];
    let mut out = Linkage::default();
    out.facts.server_focus = server_focus;
    out.facts.timeline_available = timeline.is_some();
    out.facts.not_examined = all.len() - examined.len();
    out.facts.hops = json!([]);

    let mut events: Vec<EventRef> = focus.into_iter().map(EventRef::from).collect();
    events.extend(examined.iter().filter_map(|e| event_ref(e)).filter(|e| Some(e.event_id) != focus));
    if events.is_empty() {
        return Ok(out);
    }
    let loaded = load::neighbourhood(tx, project_id, &events, BUDGET).await?;
    out.facts.cut = loaded.cut.clone();
    let g = graph::build(loaded.events, &loaded.partial);

    // Traces in which something failed.
    let failed_traces: HashSet<&str> =
        (0..g.nodes.len()).filter_map(|n| g.event_of_node(n)).filter(|ev| rules::is_failure(ev)).filter_map(|ev| ev.trace_id.as_deref()).collect();

    for e in examined {
        let Some(id) = event_id(e) else { continue };
        let node = g.node_of_event(id);
        let has_handling = node.is_some_and(|n| g.edges.iter().any(|edge| edge.from == n && edge.kind() == Kind::Triggered));
        let failed = matches!(e["outcome"].as_str(), Some("error" | "timeout"));
        // Current SDKs give every request ids and say when they were not sent
        // (`attributes.trace_propagated: false`, wire-v1 §3); older ones omitted the ids.
        let ids_sent = e["trace_id"].is_string() && e["span_id"].is_string() && e["attributes"]["trace_propagated"] != false;
        let propagated = ids_sent || e["request_id"].is_string();
        let trace_has_failure = failed || e["trace_id"].as_str().is_some_and(|t| failed_traces.contains(t));
        out.requests.insert(id.to_string(), RequestLink { has_handling, failed, propagated, trace_has_failure });
        if propagated {
            out.facts.propagated += 1;
            out.facts.propagated_with_handling += usize::from(has_handling);
        } else {
            out.facts.not_propagated += 1;
        }
        if failed && !has_handling {
            out.facts.failed_without_handling += 1;
            out.facts.failed_not_propagated += usize::from(!propagated);
        }
    }

    let mut gaps: Vec<&graph::Gap> = g.gaps.iter().filter(|x| LINK_GAPS.contains(&x.kind.as_str())).collect();
    gaps.sort_by_key(|x| x.kind);
    out.facts.graph_gaps = gaps.into_iter().map(|x| (x.kind.as_str().to_string(), x.message.clone())).collect();

    if let Some(focus_node) = focus.and_then(|id| g.node_of_event(id)) {
        out.facts.focus_has_trace = g.event_of_node(focus_node).is_some_and(|ev| ev.trace_id.is_some());
        let analysis = g.analyze(focus_node);
        out.facts.hops = analysis["hops"].clone();
        out.facts.inbound_linked = analysis["origin"].as_array().is_some_and(|o| !o.is_empty());
        let mut linked: Vec<Uuid> = ["upstream", "consequences", "same_cause"]
            .iter()
            .flat_map(|key| analysis[*key].as_array().into_iter().flatten())
            .flat_map(|unit| unit["error_events"].as_array().into_iter().flatten())
            .filter_map(|id| id.as_str().and_then(|s| Uuid::parse_str(s).ok()))
            .filter(|id| Some(*id) != focus)
            .collect();
        linked.sort();
        linked.dedup();
        linked.truncate(MAX_LINKED_ERRORS);
        out.linked_errors = linked;
    }
    Ok(out)
}

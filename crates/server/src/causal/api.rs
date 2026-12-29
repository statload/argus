//! Read side of the causal graph: the two endpoints, and the summary the investigation bundle
//! and the handoff embed. MCP `get_causal_graph` and the triage agent's tool of the same name
//! are these functions behind a GET and a `ReadCtx`.

use argus_storage_postgres::causal as store;
use argus_storage_postgres::query as q;
use argus_storage_postgres::{Tx, quota as quota_store};
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Duration;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use uuid::Uuid;

use super::graph::{self, Gap, Graph};
use super::load::{self, Budget, Loaded, READ_BUDGET};
use super::rules::{self, GapKind};
use crate::SharedState;
use crate::auth;
use crate::error::{ApiError, ApiResult};
use crate::query::{Envelope, ReadCtx, TIMELINE_RETENTION_DAYS, UNTRUSTED_NOTICE, load_issue, minute_floor};

pub const DEFAULT_NODES: usize = 200;
pub const MAX_NODES: usize = 500;
const DEFAULT_SAMPLES: usize = 3;
const MAX_SAMPLES: usize = 5;
const MAX_GAP_WARNINGS: usize = 12;

const NOT_A_DIAGNOSIS: &str =
    "A root candidate is the earliest failure the stored evidence links to the focus, not a diagnosis: its own cause may not have been captured.";
const CORRELATION_NOTICE: &str = "`preceded` edges (strength correlation_only) say that two failures were recorded next to each other by one runtime. They are never evidence of cause and are not used to find root candidates or consequences.";
const ORDER_NOTICE: &str =
    "Order between runtimes comes from links (trace parents, echoed request ids, capture ids, digests) only: device and server timestamps are not compared.";

pub fn router() -> Router<SharedState> {
    Router::new()
        .route("/projects/{project}/issues/{issue}/causal-graph", get(issue_graph))
        .route("/projects/{project}/events/{event_id}/causal-graph", get(event_graph))
}

#[derive(Deserialize, Default)]
pub(crate) struct GraphParams {
    /// Nodes in the answer, 1..=500 (default 200). The graph is cut from the outside in.
    pub(crate) max_nodes: Option<usize>,
    /// Issue graph only: how many of the newest occurrences to start from, 1..=5 (default 3).
    pub(crate) samples: Option<usize>,
}

async fn issue_graph(
    State(state): State<SharedState>,
    Path((project, issue)): Path<(String, String)>,
    Query(p): Query<GraphParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(issue_graph_envelope(&ReadCtx::of(&state, &access).await, &issue, &p).await?.into_json())
}

async fn event_graph(
    State(state): State<SharedState>,
    Path((project, event_id)): Path<(String, String)>,
    Query(p): Query<GraphParams>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let access = auth::authorize_project(&state, &headers, &project, false).await?;
    Ok(event_graph_envelope(&ReadCtx::of(&state, &access).await, &event_id, &p).await?.into_json())
}

/// A loaded and built graph with the focus events that were found.
struct Computed {
    graph: Graph,
    /// `(event id, node)` of each focus event, in the order asked for.
    focus: Vec<(Uuid, usize)>,
    cut: Vec<String>,
    lookups: usize,
    events_loaded: usize,
    budget: Budget,
}

async fn compute(tx: &mut Tx, project_id: Uuid, focus_ids: &[Uuid], budget: Budget, with_drop_facts: bool) -> ApiResult<Computed> {
    let focus: Vec<store::EventRef> = focus_ids.iter().copied().map(store::EventRef::from).collect();
    let loaded: Loaded = load::neighbourhood(tx, project_id, &focus, budget).await?;
    let (cut, lookups, events_loaded, expired) = (loaded.cut.clone(), loaded.lookups, loaded.events.len(), loaded.expired.clone());
    let received: Vec<chrono::DateTime<chrono::Utc>> = loaded.events.iter().filter_map(|e| e.received_at).collect();
    let sessions: BTreeSet<Uuid> = loaded.events.iter().filter(|e| focus_ids.contains(&e.event_id)).filter_map(|e| e.session_id).collect();
    let mut g = graph::build(loaded.events, &loaded.partial);
    let focus: Vec<(Uuid, usize)> = focus_ids.iter().filter_map(|id| g.node_of_event(*id).map(|n| (*id, n))).collect();

    for id in &expired {
        g.gaps.push(Gap {
            kind: GapKind::TimelineExpired,
            node: g.node_of_event(*id),
            message: format!(
                "Event {id} is older than the timeline retention ({TIMELINE_RETENTION_DAYS} days): only the error itself is left, the spans and events around it are gone. No link can be shown for it."
            ),
        });
    }
    if with_drop_facts {
        // Dropped telemetry is the difference between "no link" and "no link was stored".
        for session in sessions.iter().take(MAX_SAMPLES) {
            let Some(s) = q::get_session(tx, project_id, *session).await? else { continue };
            // Only what the SDK itself reported: sequence numbers are per runtime, so a gap in
            // one session's numbers proves nothing about that session.
            let dropped = s["sdk_dropped"].as_i64().unwrap_or(0);
            if dropped > 0 {
                let message = format!(
                    "The SDK of session {session} reported dropping {dropped} event(s) before delivery: a link that is missing here may be one of them."
                );
                g.gaps.push(Gap { kind: GapKind::TelemetryDropped, node: None, message });
            }
        }
        if let (Some(first), Some(last)) = (received.iter().min(), received.iter().max()) {
            let drops =
                quota_store::drop_summary(tx, project_id, minute_floor(*first - Duration::minutes(5)), minute_floor(*last + Duration::minutes(6))).await?;
            let total = drops["total"].as_i64().unwrap_or(0);
            if total > 0 {
                g.gaps.push(Gap {
                    kind: GapKind::TelemetryDropped,
                    node: None,
                    message: format!(
                        "The server dropped {total} event(s) of this project by quota or sampling while these events were received ({}): a span or request that is missing here may be one of them.",
                        drops["by_reason"]
                    ),
                });
            }
        }
    }
    Ok(Computed { graph: g, focus, cut, lookups, events_loaded, budget })
}

/// Issue ids named anywhere in the graph, with their short identity.
async fn briefs(tx: &mut Tx, project_id: Uuid, g: &Graph) -> ApiResult<BTreeMap<String, Value>> {
    let ids: BTreeSet<Uuid> = g.nodes.iter().filter_map(|n| n.issue_id).collect();
    let rows = store::issues_brief(tx, project_id, &ids.into_iter().collect::<Vec<_>>()).await?;
    Ok(rows.into_iter().filter_map(|r| r["id"].as_str().map(|id| (id.to_string(), r.clone()))).collect())
}

/// Puts the issue's short identity next to every `issue_ids` list of an analysis.
fn decorate(v: &mut Value, briefs: &BTreeMap<String, Value>) {
    match v {
        Value::Object(o) => {
            if let Some(ids) = o.get("issue_ids").and_then(Value::as_array) {
                let issues: Vec<Value> = ids
                    .iter()
                    .filter_map(|id| briefs.get(id.as_str()?))
                    .map(|b| json!({ "id": b["current_id"], "short_id": b["short_id"], "title": b["title"], "state": b["state"] }))
                    .collect();
                o.insert("issues".into(), json!(issues));
            }
            o.values_mut().for_each(|x| decorate(x, briefs));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| decorate(x, briefs)),
        _ => {}
    }
}

fn short(entry: &Value) -> Value {
    json!({
        "node": entry["node"], "type": entry["type"], "label": entry["label"], "event_id": entry["event_id"], "platform": entry["platform"],
        "issue": entry["issues"].get(0).cloned().unwrap_or(Value::Null),
        "strength": entry["strength"], "distance": entry["distance"], "edges": entry["path"],
    })
}

/// Root candidates, consequences and unlinked failures of every focus event, merged and cut to
/// a size that fits a bundle. `issue_links`: the stored cross-issue counts, when asked for.
fn summarize(analyses: &[Value], g: &Graph, issue_links: Option<&Value>, more: &str) -> Value {
    let mut seen: HashSet<String> = HashSet::new();
    let mut fresh = |v: &Value| v["node"].as_str().is_some_and(|n| seen.insert(n.to_string()));
    let (mut roots, mut consequences, mut same_cause, mut unlinked) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for a in analyses {
        for r in a["root_candidates"].as_array().into_iter().flatten() {
            if fresh(r) {
                let mut v = short(r);
                v["is_focus"] = r["is_focus"].clone();
                v["why_the_chain_ends_here"] = r["why_the_chain_ends_here"].clone();
                roots.push(v);
            }
        }
    }
    for a in analyses {
        consequences.extend(a["consequences"].as_array().into_iter().flatten().filter(|c| fresh(c)).map(short));
        same_cause.extend(a["same_cause"].as_array().into_iter().flatten().filter(|c| fresh(c)).map(short));
    }
    for a in analyses {
        for u in a["unlinked"].as_array().into_iter().flatten() {
            if fresh(u) {
                let mut v = short(u);
                v["relation"] = u["relation"].clone();
                v["shares"] = u["shares"].clone();
                v["edge"] = u["edge"].clone();
                v["order_known"] = u["order_known"].clone();
                unlinked.push(v);
            }
        }
    }
    let upstream: Vec<&Value> = roots.iter().filter(|r| r["is_focus"] == false).collect();
    let status = if analyses.is_empty() {
        "no_event_to_start_from"
    } else if analyses.iter().all(|a| a["is_failure"] == false) {
        "focus_is_not_a_failure"
    } else if upstream.is_empty() {
        "no_upstream_cause_in_evidence"
    } else if upstream.iter().any(|r| r["strength"] == "proven") {
        "upstream_cause_proven"
    } else {
        "upstream_cause_inferred"
    };
    let origin: Vec<Value> = analyses
        .first()
        .and_then(|a| a["origin"].as_array())
        .into_iter()
        .flatten()
        .take(4)
        .map(|o| {
            json!({ "kind": o["kind"], "strength": o["strength"], "rule": o["rule"], "edge": o["edge"], "from": o["from"]["label"], "to": o["to"]["label"],
                         "from_platform": o["from"]["platform"], "to_platform": o["to"]["platform"] })
        })
        .collect();
    let cut = |list: Vec<Value>, n: usize| (list.len(), list.into_iter().take(n).collect::<Vec<_>>());
    let (consequences_total, consequences) = cut(consequences, 8);
    let (same_cause_total, same_cause) = cut(same_cause, 5);
    let (unlinked_total, unlinked) = cut(unlinked, 5);
    let gaps: Vec<&str> = g.gaps.iter().map(|x| x.message.as_str()).take(5).collect();
    let usually = issue_links.map(|l| {
        let top = |key: &str| l[key].as_array().into_iter().flatten().take(3).cloned().collect::<Vec<_>>();
        json!({ "examined_occurrences": l["examined"], "consequence_of": top("consequence_of"), "cause_of": top("cause_of"),
                "note": "Counts over the occurrences the worker has examined; a lower bound of the real share (links are found only when both errors and the spans between them arrived in time)." })
    });
    json!({
        "status": status,
        "focus_events": analyses.iter().filter_map(|a| a["focus"]["event_id"].as_str().or(a["focus"]["error_events"][0].as_str())).collect::<Vec<_>>(),
        "root_candidates": roots.into_iter().take(5).collect::<Vec<_>>(),
        "consequences": consequences, "consequences_total": consequences_total,
        "same_cause": same_cause, "same_cause_total": same_cause_total,
        "also_happened_unproven": unlinked, "also_happened_unproven_total": unlinked_total,
        "origin": origin,
        "across_occurrences": usually,
        "gaps": gaps, "gaps_total": g.gaps.len(),
        "strengths": { "proven": "identifiers recorded by the SDKs link the two directly", "inferred": "identifiers link them, but a hop between was not observed",
                       "correlation_only": "recorded next to each other by one runtime; not evidence of cause" },
        "full_graph": more,
    })
}

/// The summary cut down to what a small bundle must still say: where the failure came from.
pub(crate) fn slim_summary(summary: &Value) -> Value {
    let roots: Vec<Value> = summary["root_candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .take(3)
        .map(|r| json!({ "node": r["node"], "label": r["label"], "issue": r["issue"], "event_id": r["event_id"], "strength": r["strength"], "is_focus": r["is_focus"] }))
        .collect();
    json!({
        "status": summary["status"], "focus_events": summary["focus_events"], "root_candidates": roots,
        "consequences_total": summary["consequences_total"], "also_happened_unproven_total": summary["also_happened_unproven_total"],
        "gaps_total": summary["gaps_total"], "full_graph": summary["full_graph"],
        "omitted": "over byte budget; use get_causal_graph",
    })
}

fn rule_table() -> Value {
    json!(rules::RULES.iter().map(|r| json!({ "id": r.id, "kind": r.kind.as_str(), "strength": r.strength.as_str(), "proof": r.proof })).collect::<Vec<_>>())
}

struct Shaped {
    data: Value,
    refs: Vec<String>,
    coverage: Value,
    warnings: Vec<String>,
    truncated: bool,
}

/// Turns a computed graph into the answer's parts. `issue_links`: stored cross-issue counts.
async fn shape(tx: &mut Tx, project_id: Uuid, c: &Computed, max_nodes: Option<usize>, issue_links: Option<Value>, more: &str) -> ApiResult<Shaped> {
    let max_nodes = max_nodes.unwrap_or(DEFAULT_NODES).clamp(1, MAX_NODES);
    let g = &c.graph;
    let briefs = briefs(tx, project_id, g).await?;
    let focus_nodes: Vec<usize> = c.focus.iter().map(|f| f.1).collect();
    let mut analyses: Vec<Value> = focus_nodes.iter().map(|&n| g.analyze(n)).collect();
    analyses.iter_mut().for_each(|a| decorate(a, &briefs));
    let (mut graph_json, omitted_nodes, omitted_edges) = g.to_json(&focus_nodes, max_nodes);
    let summary = summarize(&analyses, g, issue_links.as_ref(), more);

    let mut refs: BTreeSet<String> = BTreeSet::new();
    for e in graph_json["edges"].as_array().into_iter().flatten() {
        refs.extend(e["ref"].as_str().map(str::to_string));
        refs.extend(e["evidence_refs"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string));
    }
    for n in graph_json["nodes"].as_array().into_iter().flatten() {
        refs.extend(n["event_id"].as_str().map(|id| format!("event:{id}")));
        refs.extend(n["issue_id"].as_str().map(|id| format!("issue:{id}")));
    }

    // Per hop: what each step of the chain above the first focus rests on, and why it ends.
    let first = analyses.first();
    let mut causal_chain: Vec<Value> = first.and_then(|a| a["hops"].as_array()).cloned().unwrap_or_default();
    if let Some(root) = first.and_then(|a| a["root_candidates"].get(0)) {
        causal_chain.push(json!({ "status": "chain_ends", "at": root["node"], "reason": root["why_the_chain_ends_here"] }));
    }
    let coverage = json!({
        "graph": g.counts(),
        "hops": { "causal_chain": causal_chain, "origin_chain": first.map(|a| a["origin"].clone()).unwrap_or(json!([])) },
        "loaded": { "events": c.events_loaded, "lookups": c.lookups, "max_events": c.budget.max_events, "max_lookups": c.budget.max_lookups, "cut": c.cut },
        "output": { "max_nodes": max_nodes, "omitted_nodes": omitted_nodes, "omitted_edges": omitted_edges },
        "order_across_runtimes": "links only",
        "timeline_retention_days": TIMELINE_RETENTION_DAYS,
    });

    let truncated = omitted_nodes > 0 || omitted_edges > 0 || !c.cut.is_empty();
    let mut warnings: Vec<String> = Vec::new();
    if omitted_nodes > 0 || omitted_edges > 0 {
        let msg = format!(
            "The graph was cut to {max_nodes} nodes: {omitted_nodes} node(s) and {omitted_edges} edge(s) are omitted (context first; the focus, its causes and its consequences are kept). Ask for the graph of a single event, or a larger max_nodes."
        );
        graph_json["gaps"].as_array_mut().expect("gaps").push(json!({ "kind": GapKind::GraphTruncated.as_str(), "node": null, "message": msg }));
        warnings.push(msg);
    }
    warnings.extend(c.cut.iter().cloned());
    // The gaps that explain the focus come first; all of them are in `data.graph.gaps`.
    let mut gap_messages: Vec<&Gap> = g.gaps.iter().collect();
    gap_messages.sort_by_key(|x| (x.kind, x.node.map(|n| !focus_nodes.contains(&n))));
    let total = gap_messages.len();
    warnings.extend(gap_messages.iter().take(MAX_GAP_WARNINGS).map(|x| x.message.clone()));
    if total > MAX_GAP_WARNINGS {
        warnings.push(format!("{} more gap(s) are listed in data.graph.gaps.", total - MAX_GAP_WARNINGS));
    }
    warnings.push(ORDER_NOTICE.into());
    warnings.push(CORRELATION_NOTICE.into());
    warnings.push(NOT_A_DIAGNOSIS.into());
    warnings.push(UNTRUSTED_NOTICE.into());

    let focus: Vec<Value> = c.focus.iter().map(|(id, n)| json!({ "event_id": id, "node": g.nodes[*n].id, "issue_id": g.nodes[*n].issue_id })).collect();
    let issues: Map<String, Value> = briefs.into_iter().collect();
    let data = json!({
        "focus": focus,
        "summary": summary,
        "analysis": analyses,
        "graph": graph_json,
        "issues": issues,
        "issue_links": issue_links,
        "rules": rule_table(),
    });
    Ok(Shaped { data, refs: refs.into_iter().collect(), coverage, warnings, truncated })
}

fn envelope(shaped: Shaped, extra_refs: Vec<String>) -> Envelope {
    let mut env = Envelope::new(shaped.data);
    env.evidence_refs = shaped.refs;
    env.evidence_refs.extend(extra_refs);
    env.coverage = shaped.coverage;
    env.warnings = shaped.warnings;
    env.truncated = shaped.truncated;
    env
}

/// The causal graph around one event.
pub(crate) async fn event_graph_envelope(ctx: &ReadCtx<'_>, event_id: &str, p: &GraphParams) -> ApiResult<Envelope> {
    // An unparsable id cannot exist: answer exactly like a missing row.
    let event_id = Uuid::parse_str(event_id).map_err(|_| ApiError::not_found("event"))?;
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let computed = compute(&mut tx, ctx.project.id, &[event_id], READ_BUDGET, true).await?;
    if computed.focus.is_empty() {
        return Err(ApiError::not_found("event"));
    }
    let more = format!("/api/v1/projects/{}/events/{event_id}/causal-graph", ctx.project.slug);
    let shaped = shape(&mut tx, ctx.project.id, &computed, p.max_nodes, None, &more).await?;
    let mut env = envelope(shaped, vec![format!("event:{event_id}")]);
    env.warnings.extend(ctx.flush_warning.clone());
    Ok(env)
}

/// The causal graph of an issue: the graphs around its newest occurrences, merged, plus the
/// stored counts of which issues its occurrences were found to follow and to cause.
pub(crate) async fn issue_graph_envelope(ctx: &ReadCtx<'_>, issue: &str, p: &GraphParams) -> ApiResult<Envelope> {
    let mut tx = ctx.db.tenant_tx(ctx.project.tenant_id).await?;
    let (_, issue_id) = load_issue(&mut tx, ctx.project.id, issue).await?;
    let samples = p.samples.unwrap_or(DEFAULT_SAMPLES).clamp(1, MAX_SAMPLES);
    let since = chrono::Utc::now() - Duration::days(TIMELINE_RETENTION_DAYS);
    let focus = store::issue_focus_events(&mut tx, ctx.project.id, issue_id, since, samples as i64).await?;
    let computed = compute(&mut tx, ctx.project.id, &focus, READ_BUDGET, true).await?;
    let links = links_with_coverage(&mut tx, ctx.project.id, issue_id).await?;
    let more = format!("/api/v1/projects/{}/issues/{issue_id}/causal-graph", ctx.project.slug);
    let mut shaped = shape(&mut tx, ctx.project.id, &computed, p.max_nodes, Some(links.0), &more).await?;
    shaped.coverage["issue_links"] = links.1;
    shaped.coverage["occurrences_examined_for_the_graph"] = json!(computed.focus.len());
    if focus.is_empty() {
        shaped.warnings.insert(0, "No occurrence of this issue is retained any more: there is no event to start a graph from.".into());
    }
    shaped.warnings.extend(links.2);
    let mut env = envelope(shaped, vec![format!("issue:{issue_id}")]);
    env.warnings.extend(ctx.flush_warning.clone());
    Ok(env)
}

/// The stored cross-issue counts of an issue, what they cover, and what to say about that.
async fn links_with_coverage(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> ApiResult<(Value, Value, Vec<String>)> {
    let mut links = store::issue_links(tx, project_id, issue_id).await?;
    let examined = links["examined"].as_i64().unwrap_or(0);
    let limit = links["link_rows"]["limit"].as_i64().unwrap_or(store::MAX_ROLLUP_ROWS);
    let capped = ["as_effect", "as_cause"].iter().any(|k| links["link_rows"][k].as_i64().unwrap_or(0) > limit);
    for key in ["consequence_of", "cause_of"] {
        for row in links[key].as_array_mut().into_iter().flatten() {
            let n = row["occurrences"].as_i64().unwrap_or(0);
            row["of_examined"] = json!(examined);
            // "Usually" needs a base: say it only when most examined occurrences agree.
            row["usually"] = json!(examined >= 5 && n * 2 > examined);
            row["proven_by"] = row["rules"].clone();
        }
    }
    let mut warnings = Vec::new();
    if examined == 0 {
        warnings.push("No occurrence of this issue has been examined for causal links yet (the worker examines an occurrence shortly after it is grouped): the cross-issue counts are empty, not zero.".into());
    }
    if capped {
        warnings.push(format!("The cross-issue counts cover the newest {limit} stored links of this issue only."));
    }
    let coverage = json!({
        "counts": "lower_bound", "examined_occurrences": examined, "capped": capped,
        "note": "A link is stored when both errors, and the spans between them, had arrived by the time the worker examined the later one. Late telemetry (offline devices), sampled-out spans and expired events are not counted.",
    });
    Ok((links.take(), coverage, warnings))
}

/// The causal summary of an issue for the investigation bundle and the handoff: root
/// candidates, consequences and unlinked failures of one occurrence, labelled by strength, and
/// the stored cross-issue counts. Returns the summary and the references it makes citable.
pub(crate) async fn bundle_summary(
    tx: &mut Tx,
    project_slug: &str,
    project_id: Uuid,
    issue_id: Uuid,
    primary_event: Option<Uuid>,
) -> ApiResult<(Value, Vec<String>)> {
    let focus: Vec<Uuid> = primary_event.into_iter().collect();
    let computed = compute(tx, project_id, &focus, READ_BUDGET, false).await?;
    let g = &computed.graph;
    let briefs = briefs(tx, project_id, g).await?;
    let mut analyses: Vec<Value> = computed.focus.iter().map(|f| g.analyze(f.1)).collect();
    analyses.iter_mut().for_each(|a| decorate(a, &briefs));
    let links = links_with_coverage(tx, project_id, issue_id).await?;
    let more = format!("/api/v1/projects/{project_slug}/issues/{issue_id}/causal-graph");
    let mut summary = summarize(&analyses, g, Some(&links.0), &more);
    summary["coverage"] = json!({ "graph": g.counts(), "events_loaded": computed.events_loaded, "cut": computed.cut, "across_occurrences": links.1 });

    let mut refs: BTreeSet<String> = BTreeSet::new();
    fn collect(v: &Value, refs: &mut BTreeSet<String>) {
        match v {
            Value::String(s) if s.starts_with("edge:") => {
                refs.insert(s.clone());
            }
            Value::Object(o) => {
                if let Some(id) = o.get("event_id").and_then(Value::as_str) {
                    refs.insert(format!("event:{id}"));
                }
                o.values().for_each(|x| collect(x, refs));
            }
            Value::Array(a) => a.iter().for_each(|x| collect(x, refs)),
            _ => {}
        }
    }
    collect(&summary, &mut refs);
    Ok((summary, refs.into_iter().collect()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::causal::rules::Ev;

    #[test]
    fn the_rule_table_in_every_answer_is_the_rule_module() {
        let table = rule_table();
        assert_eq!(table.as_array().unwrap().len(), rules::RULES.len());
        let preceded: Vec<&Value> = table.as_array().unwrap().iter().filter(|r| r["kind"] == "preceded").collect();
        assert_eq!(preceded.len(), 1);
        assert_eq!(preceded[0]["strength"], "correlation_only");
    }

    #[test]
    fn a_summary_without_an_event_says_so_instead_of_claiming_no_cause() {
        let g = graph::build(Vec::<Ev>::new(), &graph::Partial::default());
        let s = summarize(&[], &g, None, "/x");
        assert_eq!(s["status"], "no_event_to_start_from");
        assert_eq!(s["root_candidates"], json!([]));
        assert!(s["across_occurrences"].is_null());
    }
}

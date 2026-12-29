//! Loads the neighbourhood of one or more events: everything an identifier can reach from
//! them, within a budget.
//!
//! Identifiers that can PROVE a link (trace, request id, capture id, digest) are followed
//! transitively — a request's trace leads to the job it enqueued, the job's error to its other
//! reports. Containers (operation, session) are opened only for the focus events, and only the
//! failures found in them are followed further: they supply "what else failed nearby", which
//! the graph labels as context and never as cause.
//!
//! The budget is counted in lookups and in events, so the cost of one graph is bounded whatever
//! the size of the trace or the session. What a budget cut is reported, never silent.

use argus_storage_postgres::causal::{self as store, EventRef};
use argus_storage_postgres::{Result, Tx};
use chrono::{DateTime, Duration, Utc};
use std::collections::{HashMap, HashSet, VecDeque};
use uuid::Uuid;

use super::graph::Partial;
use super::rules::{self, Ev, SpanRole};
use crate::TIMELINE_RETENTION_DAYS;

#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub max_events: usize,
    pub max_lookups: usize,
    /// Open the focus events' sessions and operations for failures that happened nearby.
    pub context: bool,
}

/// One graph for a reader.
pub const READ_BUDGET: Budget = Budget { max_events: 1500, max_lookups: 40, context: true };
/// The worker's examination of one error occurrence: proof-carrying identifiers only.
pub const LINK_BUDGET: Budget = Budget { max_events: 600, max_lookups: 12, context: false };

const TRACE_LIMIT: i64 = 400;
const REQUEST_LIMIT: i64 = 50;
const OPERATION_LIMIT: i64 = 100;
const CAPTURE_LIMIT: i64 = 20;
const DIGEST_LIMIT: i64 = 20;
const SESSION_LIMIT: i64 = 60;
/// How far proof-carrying identifiers are followed from a focus event.
const MAX_DEPTH: u8 = 3;
/// Rounds of fetching the ancestors a cut trace still owes.
const MAX_PARENT_ROUNDS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Trace(String),
    Request(String),
    Capture(String),
    Digest(String),
    Operation(Uuid),
    Session(Uuid),
}

#[derive(Debug, Default)]
pub struct Loaded {
    pub events: Vec<Ev>,
    /// What could not be loaded completely.
    pub partial: Partial,
    /// What a budget or a limit cut, in words.
    pub cut: Vec<String>,
    pub lookups: usize,
    /// Focus events that exist only as an error projection (timeline retention passed).
    pub expired: Vec<Uuid>,
    /// Focus events that do not exist for this project.
    pub missing: Vec<Uuid>,
}

fn parse(rows: Vec<serde_json::Value>) -> Vec<Ev> {
    // A row the rules cannot read (a schema older than this binary) is left out, not guessed at.
    rows.into_iter().filter_map(|r| serde_json::from_value::<Ev>(r).ok()).collect()
}

fn proof_keys(ev: &Ev) -> Vec<Key> {
    let mut keys = Vec::new();
    keys.extend(ev.trace_id.clone().map(Key::Trace));
    keys.extend(ev.request_id.clone().map(Key::Request));
    keys.extend(ev.capture_id.clone().or(ev.ref_capture_id.clone()).filter(|c| !c.is_empty()).map(Key::Capture));
    keys.extend(ev.digest.clone().filter(|d| !d.is_empty()).map(Key::Digest));
    keys
}

pub async fn neighbourhood(tx: &mut Tx, project_id: Uuid, focus: &[EventRef], budget: Budget) -> Result<Loaded> {
    let since = Utc::now() - Duration::days(TIMELINE_RETENTION_DAYS + 1);
    let mut out = Loaded::default();
    let mut events: HashMap<Uuid, Ev> = HashMap::new();
    let mut queue: VecDeque<(Key, u8, DateTime<Utc>)> = VecDeque::new();
    let mut queued: HashSet<Key> = HashSet::new();

    let found = parse(store::events_by_ids(tx, project_id, focus, since).await?);
    out.lookups += 1;
    for EventRef { event_id: id, .. } in focus {
        let ev = match found.iter().find(|e| e.event_id == *id) {
            Some(ev) => ev.clone(),
            None => match store::error_projection(tx, project_id, *id).await? {
                Some(row) => match parse(vec![row]).pop() {
                    Some(ev) => {
                        out.expired.push(*id);
                        ev
                    }
                    None => continue,
                },
                None => {
                    out.missing.push(*id);
                    continue;
                }
            },
        };
        // The moment a container is opened around: the session's own clock for a session, the
        // server's receive clock for a digest or a capture id.
        let at = ev.occurred_at;
        let received = ev.received_at.unwrap_or(at);
        for key in proof_keys(&ev) {
            let around = if matches!(key, Key::Digest(_) | Key::Capture(_)) { received } else { at };
            if queued.insert(key.clone()) {
                queue.push_back((key, 0, around));
            }
        }
        if budget.context {
            for key in ev.operation_id.map(Key::Operation).into_iter().chain(ev.session_id.map(Key::Session)) {
                if queued.insert(key.clone()) {
                    queue.push_back((key, 0, at));
                }
            }
        }
        events.insert(ev.event_id, ev);
    }

    while let Some((key, depth, around)) = queue.pop_front() {
        if out.lookups >= budget.max_lookups || events.len() >= budget.max_events {
            out.cut.push(format!(
                "The lookup budget of one graph ({} lookups, {} events) was used up with {} identifier(s) still to follow: links further out are not in this graph.",
                budget.max_lookups,
                budget.max_events,
                queue.len() + 1
            ));
            break;
        }
        out.lookups += 1;
        let container = matches!(key, Key::Operation(_) | Key::Session(_));
        let mut rows = match &key {
            Key::Trace(trace) => {
                let mut rows = parse(store::trace_events(tx, project_id, trace, since, TRACE_LIMIT + 1).await?);
                if rows.len() as i64 > TRACE_LIMIT {
                    rows.truncate(TRACE_LIMIT as usize);
                    out.partial.truncated_traces.insert(trace.clone());
                    // Failures came first; fetch the ancestors they name, level by level.
                    for _ in 0..MAX_PARENT_ROUNDS {
                        if out.lookups >= budget.max_lookups {
                            break;
                        }
                        let have: HashSet<&str> = rows.iter().filter(|e| e.is_span()).filter_map(|e| e.span_id.as_deref()).collect();
                        let mut want: Vec<String> = rows
                            .iter()
                            .filter(|e| rules::is_failure(e) || !e.is_span())
                            .flat_map(|e| if e.is_span() { vec![e.parent_span_id.clone()] } else { vec![e.span_id.clone(), e.parent_span_id.clone()] })
                            .flatten()
                            .filter(|id| !have.contains(id.as_str()))
                            .collect();
                        // Ancestors of what was just fetched, whether or not it failed.
                        want.extend(rows.iter().skip(TRACE_LIMIT as usize).filter_map(|e| e.parent_span_id.clone()).filter(|id| !have.contains(id.as_str())));
                        want.sort();
                        want.dedup();
                        want.truncate(200);
                        if want.is_empty() {
                            break;
                        }
                        out.lookups += 1;
                        let known: HashSet<Uuid> = rows.iter().map(|e| e.event_id).collect();
                        let more: Vec<Ev> = parse(store::trace_spans(tx, project_id, trace, &want, since).await?)
                            .into_iter()
                            .filter(|e| !known.contains(&e.event_id))
                            .collect();
                        if more.is_empty() {
                            break;
                        }
                        rows.extend(more);
                    }
                    // Did anything answer for the failed requests? Ask for their children by id.
                    let asked: Vec<String> = rows
                        .iter()
                        .filter(|e| e.is_span() && rules::span_role(e) == SpanRole::Request && rules::span_failed(e) == Some(true))
                        .filter_map(|e| e.span_id.clone())
                        .take(50)
                        .collect();
                    if !asked.is_empty() && out.lookups < budget.max_lookups {
                        out.lookups += 1;
                        let known: HashSet<Uuid> = rows.iter().map(|e| e.event_id).collect();
                        let children = parse(store::trace_children(tx, project_id, trace, &asked, since).await?);
                        // Only a complete answer makes "it has no child" a fact.
                        if (children.len() as i64) < store::MAX_TRACE_CHILDREN {
                            out.partial.children_loaded.extend(asked.into_iter().map(|id| (trace.clone(), id)));
                        }
                        rows.extend(children.into_iter().filter(|e| !known.contains(&e.event_id)));
                    }
                }
                rows
            }
            Key::Request(id) => parse(store::request_events(tx, project_id, id, since, REQUEST_LIMIT).await?),
            Key::Capture(id) => parse(store::capture_events(tx, project_id, id, around, since, CAPTURE_LIMIT).await?),
            Key::Digest(digest) => parse(store::digest_events(tx, project_id, digest, around, since, DIGEST_LIMIT).await?),
            Key::Operation(id) => parse(store::operation_events(tx, project_id, *id, since, OPERATION_LIMIT).await?),
            Key::Session(id) => parse(store::session_failures(tx, project_id, *id, around, since, SESSION_LIMIT).await?),
        };
        rows.retain(|e| !events.contains_key(&e.event_id));
        for ev in rows {
            if events.len() >= budget.max_events {
                break;
            }
            // Out of a container only failures lead anywhere; a proof-carrying identifier is
            // followed as far as MAX_DEPTH.
            let follow = if container { depth == 0 && rules::is_failure(&ev) } else { depth < MAX_DEPTH };
            if follow {
                let received = ev.received_at.unwrap_or(ev.occurred_at);
                for next in proof_keys(&ev) {
                    let around = if matches!(next, Key::Digest(_) | Key::Capture(_)) { received } else { ev.occurred_at };
                    if queued.insert(next.clone()) {
                        queue.push_back((next, depth + 1, around));
                    }
                }
            }
            events.insert(ev.event_id, ev);
        }
    }

    out.events = events.into_values().collect();
    Ok(out)
}

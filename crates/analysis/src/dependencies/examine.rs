//! The worker's side of the dependency context (docs/adr/0016).
//!
//! * [`examine`] runs inside the `link_causal` job, on the graph that job has just built for
//!   one error occurrence: which failed or slow dependency calls are on the causal path of the
//!   error, which merely share its trace, and which queue attempt the error was reported in.
//!   No rule of its own decides "caused": a call is on the causal path exactly when the causal
//!   engine's edges lead from it to the error, and it carries that path's strength.
//! * [`fold_stats`] adds one `argus.dependency.stats` event to the baseline rollup and to the
//!   5-minute window the dependency alerts and the inspection view read.

use argus_storage_postgres::causal::EventRef;
use argus_storage_postgres::dependencies::{self as store, CallRow, Examined, JobAttempt};
use argus_storage_postgres::{Tx, errors};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

use super::model::{self, Call};
use crate::TIMELINE_RETENTION_DAYS;
use crate::causal::graph::Graph;
use crate::causal::rules::Strength;

/// Dependency calls stored per occurrence: the causal path first, then failures, then the slowest.
pub const MAX_CALLS_PER_OCCURRENCE: usize = 20;
/// Span-like events of the focus trace looked at per occurrence.
const MAX_CANDIDATES: usize = 400;
const STATS_PROCESSOR: &str = "dependency_stats";
const EXHAUSTED_EVENT: &str = "bullmq.job.retries_exhausted";

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub causal: usize,
    pub same_trace: usize,
}

/// The queue attempt an error was reported in, and whether it was the last one. `exhausted`
/// is proven when the integration's `retries_exhausted` event names this error's capture id;
/// otherwise it is the attempt counter's word (`attempts_estimate`: a custom backoff strategy
/// or an unrecoverable error can end a job earlier).
fn job_attempt(attempt: &Value, exhausted_event: bool) -> Option<JobAttempt> {
    let queue = attempt["queue_namespace"].as_str().filter(|q| !q.is_empty())?;
    let small = |key: &str| attempt[key].as_f64().filter(|n| n.is_finite() && (0.0..=1_000_000.0).contains(n)).map(|n| n as i32);
    let number = small("attempt").filter(|n| *n >= 1)?;
    let max_attempts = small("max_attempts").filter(|n| *n >= 1);
    let (outcome, basis) = match (exhausted_event, max_attempts) {
        (true, _) => (Some("exhausted"), Some("retries_exhausted_event")),
        (false, Some(max)) if number >= max => (Some("exhausted"), Some("attempts_estimate")),
        (false, Some(_)) => (Some("will_retry"), Some("attempts_estimate")),
        (false, None) => (None, None),
    };
    Some(JobAttempt {
        queue: queue.chars().take(200).collect(),
        attempt: number,
        max_attempts,
        outcome,
        basis,
        stalled_count: small("stalled_count").filter(|n| *n > 0),
        backoff_delay_ms: attempt["backoff_delay_ms"].as_f64().filter(|n| n.is_finite() && (0.0..=86_400_000.0 * 30.0).contains(n)).map(|n| n as i64),
        backoff_type: attempt["backoff_type"]
            .as_str()
            .filter(|t| !t.is_empty() && t.len() <= 24 && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
            .map(str::to_string),
    })
}

fn to_row(call: Call, relation: &'static str, strength: Option<&'static str>, rule: Option<&'static str>) -> CallRow {
    CallRow {
        span_event_id: call.event_id,
        fingerprint: call.fingerprint,
        system: call.system.as_str().to_string(),
        operation: call.operation,
        target: call.target,
        shape: call.shape,
        relation,
        strength,
        rule,
        failed: call.failed,
        slow: call.slow,
        error_class: call.error_class,
        duration_ms: call.duration_ms,
        release: call.release,
    }
}

/// Examines the occurrence `event_id` on the graph built around it; the caller commits.
pub async fn examine(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    event_id: Uuid,
    issue_id: Uuid,
    received_at: DateTime<Utc>,
    g: &Graph,
) -> argus_storage_postgres::Result<Outcome> {
    let focus = g.events().iter().find(|e| e.event_id == event_id);
    let focus_trace = focus.and_then(|e| e.trace_id.clone());
    let capture = focus.and_then(|e| e.capture_id.clone()).filter(|c| !c.is_empty());

    // What the causal engine links to the error: `(strength, rule, distance)` per span event.
    let mut on_path: HashMap<Uuid, (Strength, &'static str, usize)> = HashMap::new();
    if let Some(node) = g.node_of_event(event_id) {
        for (ev, strength, rule, distance) in g.failure_spans_upstream(node) {
            on_path.entry(ev.event_id).or_insert((strength, rule, distance));
        }
    }
    let mut candidates: Vec<Uuid> = on_path.keys().copied().collect();
    candidates.extend(
        g.events()
            .iter()
            .filter(|e| e.is_span() && focus_trace.is_some() && e.trace_id == focus_trace && !on_path.contains_key(&e.event_id))
            .map(|e| e.event_id)
            .take(MAX_CANDIDATES),
    );

    // The graph has just read these events: it knows when each was received.
    let received: HashMap<Uuid, Option<DateTime<Utc>>> = g.events().iter().map(|e| (e.event_id, e.received_at)).collect();
    let candidates: Vec<EventRef> =
        candidates.into_iter().map(|event_id| EventRef { event_id, received_at: received.get(&event_id).copied().flatten() }).collect();
    let since = Utc::now() - Duration::days(TIMELINE_RETENTION_DAYS + 1);
    let rows = store::calls_by_ids(tx, project_id, &candidates, since).await?;
    let mut causal: Vec<(usize, CallRow)> = Vec::new();
    let mut nearby: Vec<CallRow> = Vec::new();
    for call in rows.iter().filter_map(model::recognise) {
        match on_path.get(&call.event_id) {
            Some(&(strength, rule, distance)) => {
                let strength = match strength {
                    Strength::Proven => "proven",
                    Strength::Inferred => "inferred",
                    // The causal order never walks a correlation edge.
                    Strength::CorrelationOnly => continue,
                };
                causal.push((distance, to_row(call, "causal_path", Some(strength), Some(rule))));
            }
            // A successful, fast call next to an error says nothing: only failures and slow calls are kept.
            None if call.failed || call.slow => nearby.push(to_row(call, "same_trace", None, None)),
            None => {}
        }
    }
    causal.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.span_event_id.cmp(&b.1.span_event_id)));
    nearby.sort_by(|a, b| {
        b.failed.cmp(&a.failed).then(b.duration_ms.partial_cmp(&a.duration_ms).unwrap_or(std::cmp::Ordering::Equal)).then(a.span_event_id.cmp(&b.span_event_id))
    });
    // One row per call and occurrence, whatever the graph listed it under.
    let mut seen = std::collections::HashSet::new();
    let calls: Vec<CallRow> =
        causal.into_iter().map(|(_, c)| c).chain(nearby).filter(|c| seen.insert(c.span_event_id)).take(MAX_CALLS_PER_OCCURRENCE).collect();
    let on_causal_path = calls.iter().filter(|c| c.relation == "causal_path").count();
    let outcome = Outcome { causal: on_causal_path, same_trace: calls.len() - on_causal_path };

    let exhausted =
        capture.as_deref().is_some_and(|c| g.events().iter().any(|e| e.name.as_deref() == Some(EXHAUSTED_EVENT) && e.ref_capture_id.as_deref() == Some(c)));
    let job = match store::occurrence_attempt(tx, project_id, event_id).await? {
        Some(attempt) => job_attempt(&attempt, exhausted),
        None => None,
    };
    store::store_examination(tx, tenant_id, project_id, &Examined { event_id, issue_id, received_at, job: job.as_ref() }, &calls).await?;
    Ok(outcome)
}

/// Folds one `argus.dependency.stats` event into the day's rollup and into its 5-minute window
/// (migration 0022) — once, however often the job runs: both writes ride on the same ledger
/// mark, in the same transaction. Returns the number of histograms added.
///
/// The window is the 5-minute bucket of the event's own time (the client's clock), never later
/// than receipt; an event whose time lies before the windows' retention is counted in the daily
/// baseline only.
pub async fn fold_stats(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> argus_storage_postgres::Result<usize> {
    let Some(ev) = store::load_stats(tx, project_id, event_id, received_at).await? else { return Ok(0) };
    if !errors::ledger_mark(tx, tenant_id, project_id, event_id, STATS_PROCESSOR, 1).await? {
        return Ok(0);
    }
    let entries = model::parse_stats(&ev.attributes);
    let release: String = ev.release.unwrap_or_default().chars().take(200).collect();
    store::fold_stats(tx, tenant_id, project_id, &release, received_at.date_naive(), &entries).await?;
    let at = ev.occurred_at.min(received_at);
    if at >= received_at - Duration::hours(store::WINDOW_RETENTION_HOURS) && !entries.is_empty() {
        let environment: String = ev.environment.unwrap_or_default().chars().take(200).collect();
        store::fold_windows(tx, tenant_id, project_id, &environment, store::window_bucket(at), &entries).await?;
    }
    Ok(entries.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_attempt_is_final_by_proof_or_by_the_counter() {
        let base = json!({ "queue_namespace": "bull:mail", "attempt": 2, "max_attempts": 3, "backoff_delay_ms": 1000, "backoff_type": "exponential", "stalled_count": 1 });
        let a = job_attempt(&base, false).unwrap();
        assert_eq!((a.queue.as_str(), a.attempt, a.max_attempts, a.outcome, a.basis), ("bull:mail", 2, Some(3), Some("will_retry"), Some("attempts_estimate")));
        assert_eq!((a.stalled_count, a.backoff_delay_ms, a.backoff_type.as_deref()), (Some(1), Some(1000), Some("exponential")));
        // The integration said so: proof, even though the counter says a retry is left.
        let proven = job_attempt(&base, true).unwrap();
        assert_eq!((proven.outcome, proven.basis), (Some("exhausted"), Some("retries_exhausted_event")));
        let last = job_attempt(&json!({ "queue_namespace": "bull:mail", "attempt": 3, "max_attempts": 3 }), false).unwrap();
        assert_eq!((last.outcome, last.basis, last.stalled_count), (Some("exhausted"), Some("attempts_estimate"), None));
        let unknown = job_attempt(&json!({ "queue_namespace": "bull:mail", "attempt": 1 }), false).unwrap();
        assert_eq!((unknown.outcome, unknown.basis), (None, None));
        // Not a job attempt, or values that are not what the integration sends.
        for not in [
            json!({}),
            json!({ "attempt": 1 }),
            json!({ "queue_namespace": "", "attempt": 1 }),
            json!({ "queue_namespace": "q", "attempt": 0 }),
            json!({ "queue_namespace": "q", "attempt": "2" }),
        ] {
            assert!(job_attempt(&not, false).is_none(), "{not}");
        }
        let hostile = job_attempt(
            &json!({ "queue_namespace": "q".repeat(500), "attempt": 1, "backoff_type": "<script>", "backoff_delay_ms": -5, "stalled_count": 1e12 }),
            false,
        )
        .unwrap();
        assert_eq!((hostile.queue.len(), hostile.backoff_type, hostile.backoff_delay_ms, hostile.stalled_count), (200, None, None, None));
    }
}

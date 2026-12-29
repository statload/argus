//! The worker's examination of one error occurrence (job `link_causal`, docs/adr/0011).
//!
//! Some seconds after an error was grouped into an issue, the worker loads what proof-carrying
//! identifiers reach from it (bounded: [`LINK_BUDGET`]), builds the same graph a reader would
//! get, and stores every error-to-error link the event takes part in — as effect and as cause.
//! Both sides are examined, each when its own job runs, so a link is stored as soon as the
//! later of the two (and the spans between them) has arrived by then.
//!
//! Late evidence: a span or request of the occurrence's trace that arrives after this
//! examination queues it again (`requeue_for_late_evidence` in storage, docs/adr/0029) — at most
//! three times, one pending job at a time. The examination rewrites its own rows, so a repeat
//! never counts a link twice.
//!
//! What is stored is ids, a strength and a rule name. `preceded` edges never get here: the
//! graph does not walk them, so correlation cannot become a stored link.

use argus_storage_postgres::Tx;
use argus_storage_postgres::causal::{self as store, EventRef, Examined, LinkRow};
use uuid::Uuid;

use super::graph;
use super::load::{self, LINK_BUDGET};
use super::rules::Strength;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    /// The event is an occurrence of an issue (otherwise nothing is stored for it).
    pub examined: bool,
    pub causes: usize,
    pub effects: usize,
    pub events_loaded: usize,
    pub lookups: usize,
}

/// Examines `event_id` inside the caller's tenant transaction; the caller commits.
pub async fn examine(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid) -> argus_storage_postgres::Result<Outcome> {
    let Some((issue_id, received_at)) = store::occurrence(tx, project_id, event_id).await? else {
        // Reclassified or deleted since the job was queued.
        store::forget_event(tx, project_id, event_id).await?;
        argus_storage_postgres::dependencies::forget_event(tx, project_id, event_id).await?;
        return Ok(Outcome::default());
    };
    let loaded = load::neighbourhood(tx, project_id, &[EventRef { event_id, received_at: Some(received_at) }], LINK_BUDGET).await?;
    let (events_loaded, lookups) = (loaded.events.len(), loaded.lookups);
    // The other end's issue and receive time, as the ledger had them when the events were read.
    let known: std::collections::HashMap<Uuid, (Option<Uuid>, chrono::DateTime<chrono::Utc>)> =
        loaded.events.iter().map(|e| (e.event_id, (e.issue_id, e.received_at.unwrap_or(e.occurred_at)))).collect();
    let seen: Vec<Uuid> = known.keys().copied().collect();
    let trace_id = loaded.events.iter().find(|e| e.event_id == event_id).and_then(|e| e.trace_id.clone());
    let g = graph::build(loaded.events, &loaded.partial);

    let mut causes = Vec::new();
    let mut effects = Vec::new();
    for (cause, effect, strength, rule, distance) in g.error_pairs() {
        if cause != event_id && effect != event_id {
            continue;
        }
        let other = if cause == event_id { effect } else { cause };
        // An error that is not grouped yet stores the link itself when its own job runs.
        let Some(&(Some(other_issue), other_received)) = known.get(&other) else { continue };
        if other_issue == issue_id {
            continue; // two occurrences of one issue are not a cross-issue link
        }
        let strength = match strength {
            Strength::Proven => "proven",
            Strength::Inferred => "inferred",
            Strength::CorrelationOnly => continue,
        };
        let row = |cause_issue_id, effect_issue_id| LinkRow {
            cause_event_id: cause,
            effect_event_id: effect,
            cause_issue_id,
            effect_issue_id,
            strength,
            rule,
            distance: distance as i32,
            received_at: received_at.max(other_received),
        };
        if effect == event_id {
            causes.push(row(other_issue, issue_id));
        } else {
            effects.push(row(issue_id, other_issue));
        }
    }
    let x = Examined { event_id, issue_id, received_at, trace_id: trace_id.as_deref(), seen: &seen };
    store::store_examination(tx, tenant_id, project_id, &x, &causes, &effects).await?;
    // The same graph answers "which dependency calls are on the causal path of this error" (docs/adr/0016).
    crate::dependencies::examine::examine(tx, tenant_id, project_id, event_id, issue_id, received_at, &g).await?;
    Ok(Outcome { examined: true, causes: causes.len(), effects: effects.len(), events_loaded, lookups })
}

//! Job handlers. Each returns `Ok(true)` when effects + completion committed, `Ok(false)` when
//! the lease was lost (everything rolled back), `Err` for a retryable failure.

use anyhow::{Context, anyhow};
use argus_domain::derived::Derived;
use argus_domain::fingerprint::{self, Hints};
use argus_domain::monitor;
use argus_domain::wire::Event;
use argus_storage_postgres::errors::{self, ErrorEventRow, IssueInput, TimelineRow};
use argus_storage_postgres::jobs::{self, Job};
use argus_storage_postgres::regressions::{self, Scope};
use argus_storage_postgres::{Tx, alerts, causal, dependency_alerts, flood, flows, maintenance, monitors, noise, outcomes, priority, sqlx};
use argus_symbolication::{ArtifactRequest, Normalized, Resolution};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::HashMap;
use uuid::Uuid;

use crate::Worker;

const TIMELINE_PROCESSOR: &str = "timeline";
const MONITOR_PROCESSOR: &str = "monitor";
const OUTCOME_PROCESSOR: &str = "outcome";

pub(crate) async fn run(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    match job.kind.as_str() {
        jobs::KIND_PROCESS_EVENT => process_event(worker, job).await,
        jobs::KIND_DELETE_SUBJECT => delete_subject(worker, job).await,
        jobs::KIND_DELIVER_ALERT => crate::alert::deliver(worker, job).await,
        jobs::KIND_EVALUATE_MONITORS => evaluate_monitors(worker, job).await,
        dependency_alerts::KIND_EVALUATE_DEPENDENCIES => evaluate_dependencies(worker, job).await,
        jobs::KIND_EVALUATE_RELEASE => evaluate_release(worker, job).await,
        jobs::KIND_TRIAGE_ISSUE => triage_issue(worker, job).await,
        causal::KIND_LINK_CAUSAL => link_causal(worker, job).await,
        flows::KIND_SWEEP_FLOWS => sweep_flows(worker, job).await,
        outcomes::KIND_SWEEP_OUTCOMES => sweep_outcomes(worker, job).await,
        priority::KIND_ASSESS_PRIORITIES => assess_priorities(worker, job).await,
        argus_storage_postgres::monitoring::KIND_EVALUATE_MONITORING => evaluate_monitoring(worker, job).await,
        noise::KIND_NOISE_SWEEP => noise_sweep(worker, job).await,
        other => Err(anyhow!("unknown job kind {other:?}")),
    }
}

#[derive(Deserialize)]
struct ProcessEvent {
    event_id: Uuid,
    received_at: DateTime<Utc>,
    kind: String,
}

/// Commits the job's effects together with its completion, or rolls everything back.
pub(crate) async fn finish(mut tx: Tx, worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

async fn process_event(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let p: ProcessEvent = serde_json::from_value(job.payload.clone()).context("process_event payload")?;
    let project_id = job.project_id.ok_or_else(|| anyhow!("process_event job without project"))?;
    let tenant_id = job.tenant_id;
    let error_like = p.kind == "error" || p.kind == "crash";

    // ---- phase 1: read + symbolicate, no locks held ------------------------------------------
    let mut computed: Option<(Derived, Event)> = None;
    if error_like {
        let mut tx = worker.db.tenant_tx(tenant_id).await?;
        let row = errors::load_error_event(&mut tx, project_id, p.event_id).await?;
        tx.commit().await?;
        if let Some(row) = row {
            let event = Event::deserialize(&row.payload).context("stored payload no longer matches the wire schema")?;
            let normalized = argus_symbolication::normalize(&event);
            let requests = argus_symbolication::plan(&event, &normalized);
            let resolved = resolve(worker, tenant_id, project_id, &requests, event.platform.as_deref()).await?;
            let derived = symbolicate_blocking(worker, event.clone(), normalized, resolved, row.derived_version + 1).await?;
            computed = Some((derived, event));
        }
    }

    // ---- phase 2: one transaction for all effects + job completion ---------------------------
    let mut tx = worker.db.tenant_tx(tenant_id).await?;
    let mut crashed_override = None;
    // (release, environment, platform) of the event: the release summary it may have changed.
    let mut touched: Option<(Option<String>, Option<String>, Option<String>)> = None;
    let mut new_in_release: Option<Uuid> = None;
    let mut sampled_away = false;
    if let Some((mut derived, event)) = computed {
        // Re-read under a row lock: the version may have advanced while we were symbolicating.
        if let Some(row) = errors::load_error_event(&mut tx, project_id, p.event_id).await? {
            derived.derived_version = row.derived_version + 1;
            demote_js_fatal_duplicate(&mut tx, project_id, &event, &mut derived).await?;
            requeue_native_wrappers_of_js_fatal(&mut tx, tenant_id, project_id, &p.kind, &event).await?;
            errors::save_derived(&mut tx, tenant_id, project_id, p.event_id, &derived).await?;
            if row.canary_id.is_some() {
                // A canary (docs/adr/0038): stored, symbolicated and grouped into the project's
                // canary issue of its platform — and nothing else. No alert, triage, priority,
                // release health, session, flow, flag or causal bookkeeping, no flood cap.
                let version = match row.grouped_with() {
                    Some(v) => v,
                    None => argus_storage_postgres::grouping::current_version(&mut tx, project_id).await?,
                };
                argus_storage_postgres::monitoring::assign_canary_issue(&mut tx, tenant_id, project_id, &row, version).await?;
                argus_storage_postgres::monitoring::request(&mut tx, tenant_id, project_id, worker.config.monitoring.delay_secs).await?;
                return finish(tx, worker, job).await;
            }
            let grouped = group(&mut tx, tenant_id, project_id, &row, &event, &derived, &worker.config).await?;
            // Links to other errors are looked for once the rest of the request's telemetry had
            // time to arrive; a regrouped event is examined again under its new issue. A sampled
            // event's full copy is gone: there is nothing to examine.
            if !grouped.sampled {
                causal::request_link(&mut tx, tenant_id, project_id, p.event_id, worker.config.causal_link_delay_secs).await?;
            }
            sampled_away = grouped.sampled;
            crashed_override = Some(grouped.fatal);
            new_in_release = grouped.new_in_release;
            touched = Some((row.release, row.environment, row.platform));
        }
    }
    // A span or request that arrives after errors of its trace were examined may be the hop that
    // proves a link between them: those occurrences are examined again — bounded, one pending
    // job each, idempotent (docs/adr/0029). Errors need no such step: whichever of two errors is
    // examined later stores the link from both sides.
    if matches!(p.kind.as_str(), "span" | "network") {
        let n = causal::requeue_for_late_evidence(&mut tx, tenant_id, project_id, p.event_id, p.received_at, worker.config.causal_link_delay_secs).await?;
        if n > 0 {
            tracing::debug!(event = %p.event_id, occurrences = n, "late trace evidence: error occurrences queued for re-examination");
        }
    }
    // Outcome expectations (docs/adr/0039): the explicit signal, or a side of a project's rule
    // over its existing events. Once per event (its own ledger mark), before the rollups below
    // take the session and release-scope rows.
    if matches!(p.kind.as_str(), "health" | "domain" | "span") {
        outcome_sides(&mut tx, tenant_id, project_id, &p).await?;
    }
    // Operations, backend spans and vitals also feed the flow and performance rollups
    // (docs/adr/0013): for those kinds the event is read once, with what both rollups need.
    let signal = match flows::feeds_signals(&p.kind) {
        true => flows::load_signal_event(&mut tx, project_id, p.event_id, p.received_at).await?,
        false => None,
    };
    let timeline = match &signal {
        Some(ev) => Some(ev.timeline_row()),
        None => errors::load_timeline_row(&mut tx, project_id, p.event_id, p.received_at).await?,
    };
    if let Some(mut row) = timeline {
        if let Some(crashed) = crashed_override {
            row.fatal = crashed;
        }
        if errors::ledger_mark(&mut tx, tenant_id, project_id, p.event_id, TIMELINE_PROCESSOR, 1).await? {
            if let Some(ev) = &signal {
                return rollup_signal_event(worker, job, tx, project_id, &p, &row, ev).await;
            }
            if let Some(release) = &row.release {
                errors::touch_release(&mut tx, tenant_id, project_id, release, p.received_at).await?;
            }
            rollup_session(&mut tx, tenant_id, project_id, p.received_at, &row).await?;
        }
        touched = Some((row.release, row.environment, row.platform));
    }
    if let Some((release, environment, platform)) = &touched
        && let Some(scope) = Scope::of(release.as_deref(), environment.as_deref(), platform.as_deref())
    {
        // Verdicts follow the data without anyone asking: one debounced job per release scope.
        let delay = worker.config.release_eval_delay_secs;
        // Flows and latencies of a release are judged even after the 14 days in which its
        // error verdicts are computed.
        regressions::request_evaluation(&mut tx, tenant_id, project_id, &scope, delay).await?;
        if let Some(issue_id) = new_in_release {
            regressions::recheck_later_releases(&mut tx, tenant_id, project_id, &scope, issue_id, delay).await?;
        }
    }
    if p.kind == "health" {
        check_in(&mut tx, tenant_id, project_id, p.event_id, p.received_at).await?;
        // The SDKs' per-minute call statistics: the baseline of the dependency context (docs/adr/0016).
        argus_analysis::dependencies::examine::fold_stats(&mut tx, tenant_id, project_id, p.event_id, p.received_at).await?;
    }
    // Flag evaluations travel on errors (the set in effect) and session events (exposure). After
    // grouping and the session rollup: both rows this attaches to exist by now.
    if (error_like && !sampled_away) || p.kind == "session" {
        argus_storage_postgres::flags::observe_event(&mut tx, tenant_id, project_id, p.event_id, p.received_at).await?;
    }
    finish(tx, worker, job).await
}

/// An operation, span or navigation event rolled up for the first time. Every event of one run
/// (start, steps, result) arrives together and takes the same run and session rows, so they are
/// processed one after another whatever the concurrency; what each holds those rows for is the
/// cost of a run. So the job's completion and the reads come first, and the rows are taken in
/// one stretch at the end, in the lock order every transaction follows (docs/adr/0013 §3):
/// release row (rarely written) → run → actors → session → release scope (hot: every new
/// session counts there) → hour buckets, last and only when due (`flows::fold`).
async fn rollup_signal_event(
    worker: &Worker,
    job: &Job,
    mut tx: Tx,
    project_id: Uuid,
    p: &ProcessEvent,
    row: &TimelineRow,
    ev: &flows::SignalEvent,
) -> anyhow::Result<bool> {
    let tenant_id = job.tenant_id;
    if let Some(release) = &row.release {
        errors::touch_release(&mut tx, tenant_id, project_id, release, p.received_at).await?;
    }
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    let deltas = flows::record(&mut tx, tenant_id, project_id, p.event_id, p.received_at, ev).await?;
    // A run an issue's error happened in may just have failed: the issue's priority reads it.
    if let Some(operation_id) = ev.operation_id {
        priority::note_run(&mut tx, tenant_id, project_id, operation_id, worker.config.priority_delay_secs).await?;
    }
    rollup_session(&mut tx, tenant_id, project_id, p.received_at, row).await?;
    if let Some(scope) = Scope::of(row.release.as_deref(), row.environment.as_deref(), row.platform.as_deref()) {
        // Verdicts follow the data without anyone asking: one debounced job per release scope.
        // Flows and latencies of a release are judged even after the 14 days in which its error
        // verdicts are computed.
        let delay = worker.config.release_eval_delay_secs;
        if !regressions::request_evaluation(&mut tx, tenant_id, project_id, &scope, delay).await? {
            flows::request_evaluation_after_observation(&mut tx, tenant_id, project_id, &scope, delay).await?;
        }
    }
    let claim = worker.rollups.claim(deltas, std::time::Instant::now());
    flows::write_rollups(&mut tx, claim.to_write()).await?;
    tx.commit().await?;
    claim.settle();
    Ok(true)
}

/// Applies a monitor check-in event to its monitor, exactly once per event.
async fn check_in(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> anyhow::Result<()> {
    let Some(ev) = monitors::load_check_in(tx, project_id, event_id, received_at).await? else { return Ok(()) };
    if !errors::ledger_mark(tx, tenant_id, project_id, event_id, MONITOR_PROCESSOR, 1).await? {
        return Ok(());
    }
    let outcome = monitors::record_check_in(tx, tenant_id, project_id, &ev, Utc::now()).await?;
    match outcome {
        monitors::CheckInOutcome::UnknownMonitor => {
            tracing::debug!(monitor = %ev.check_in.slug, "check-in for an unknown monitor without a schedule; ignored")
        }
        monitors::CheckInOutcome::Applied(t) if t != monitor::Transition::None => {
            tracing::info!(monitor = %ev.check_in.slug, transition = ?t, "monitor state changed by check-in")
        }
        _ => {}
    }
    Ok(())
}

/// Periodic evaluation of one tenant's monitors. The job is a per-tenant singleton that
/// re-queues itself in the transaction that completes it: the state changes, their alerts,
/// this run's completion and the next run commit together, guarded by the lease CAS — a worker
/// that lost its lease changes nothing and schedules nothing.
async fn evaluate_monitors(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let now = Utc::now();
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let changed = monitors::evaluate_due(&mut tx, job.tenant_id, now).await?;
    if changed > 0 {
        tracing::info!(tenant = %job.tenant_id, changed, "monitors evaluated");
    }
    let again = monitors::any_enabled(&mut tx).await?;
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    // After the delete above: the singleton index would reject a second live job.
    if again {
        jobs::enqueue(&mut tx, job.tenant_id, None, jobs::KIND_EVALUATE_MONITORS, serde_json::json!({}), Some(monitors::next_evaluation(now))).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Periodic evaluation of one tenant's `dependency` alert rules (P4 G10). The same per-tenant
/// singleton as `evaluate_monitors`: state changes, their issues and alerts, this run's completion
/// and the next run commit together, guarded by the lease CAS.
async fn evaluate_dependencies(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let now = Utc::now();
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let e = argus_analysis::dependencies::alert::evaluate(&mut tx, job.tenant_id, now).await?;
    if e.opened + e.recovered > 0 {
        tracing::info!(tenant = %job.tenant_id, rules = e.rules, judged = e.judged, opened = e.opened, recovered = e.recovered, alerts = e.alerts,
                       "dependency alert rules evaluated");
    }
    let again = dependency_alerts::any_enabled(&mut tx).await?;
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    // After the delete above: the singleton index would reject a second live job.
    if again {
        jobs::enqueue(
            &mut tx,
            job.tenant_id,
            None,
            dependency_alerts::KIND_EVALUATE_DEPENDENCIES,
            serde_json::json!({}),
            Some(dependency_alerts::next_evaluation(now)),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The noise controls' own clock (docs/adr/0041): digests whose window ended are sent, mutes
/// whose date passed are lifted (recorded as automatic changes), and the next sweep is queued for
/// the earliest moment still pending — all in the transaction that completes the job.
async fn noise_sweep(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let now = Utc::now();
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let digests = noise::release_due_digests(&mut tx, job.tenant_id, now).await?;
    let lifted = noise::lift_due_mutes(&mut tx, job.tenant_id, now).await?;
    if digests + lifted > 0 {
        tracing::info!(tenant = %job.tenant_id, digests, lifted, "noise sweep");
    }
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    // After the completion above, so this job no longer counts as the queued one.
    let next = noise::next_due(&mut tx, job.tenant_id).await?;
    noise::schedule_sweep(&mut tx, job.tenant_id, next.map(|at| at.max(now + chrono::Duration::seconds(1)))).await?;
    tx.commit().await?;
    Ok(true)
}

#[derive(Deserialize)]
struct TriageIssue {
    run_id: Uuid,
}

/// One budgeted triage run (docs/adr/0008). The model is called outside any transaction; the
/// run records its own spend and outcome, so completing the job is all that is left here. A
/// provider failure is an outcome of the run, not a job failure: it is never retried into a
/// second paid attempt.
async fn triage_issue(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let p: TriageIssue = serde_json::from_value(job.payload.clone()).context("triage_issue payload")?;
    let project_id = job.project_id.ok_or_else(|| anyhow!("triage_issue job without project"))?;
    argus_server::triage::run_job(&worker.db, worker.config.triage.as_ref(), job.tenant_id, project_id, p.run_id).await?;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    // A stored result is a fact the priority's filters and the next steps read.
    priority::mark_triaged(&mut tx, job.tenant_id, project_id, p.run_id, worker.config.priority_delay_secs).await?;
    finish(tx, worker, job).await
}

#[derive(Deserialize)]
struct LinkCausal {
    event_id: Uuid,
}

/// Examines one error occurrence for links to other errors and stores them (docs/adr/0011).
/// Bounded reads, a handful of row writes, all inside the job's transaction.
async fn link_causal(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let p: LinkCausal = serde_json::from_value(job.payload.clone()).context("link_causal payload")?;
    let project_id = job.project_id.ok_or_else(|| anyhow!("link_causal job without project"))?;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let outcome = argus_analysis::causal::link::examine(&mut tx, job.tenant_id, project_id, p.event_id).await?;
    if outcome.causes + outcome.effects > 0 {
        tracing::debug!(event = %p.event_id, causes = outcome.causes, effects = outcome.effects, lookups = outcome.lookups, "causal links stored");
    }
    finish(tx, worker, job).await
}

#[derive(Deserialize)]
struct EvaluateRelease {
    environment: String,
    platform: String,
    release: String,
    /// Queued for a release past its observation window, or deferred (below): error verdicts
    /// are not touched.
    #[serde(default)]
    signals_only: bool,
    /// The signal evaluation that was put off because the scope had just been evaluated.
    #[serde(default)]
    deferred: bool,
}

/// Marks the tenant's overdue open flow runs abandoned (docs/adr/0013). A per-tenant singleton
/// like `evaluate_monitors`: it re-queues itself, in the transaction that completes it, while
/// any run is open. The marking itself commits in batches of its own — each is idempotent, so
/// a worker that loses its lease mid-way has done nothing a retry would repeat.
/// Applies the outcome sides an event is. The signal is a `health` event; a rule's sides are
/// `domain` / `span` events of names a rule of the project names (a cache lookup otherwise).
async fn outcome_sides(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, p: &ProcessEvent) -> anyhow::Result<()> {
    let sides = if p.kind == "health" {
        outcomes::load_signal(tx, project_id, p.event_id, p.received_at).await?.into_iter().collect::<Vec<_>>()
    } else if !outcomes::has_rules(tx, project_id).await? {
        return Ok(());
    } else {
        let name: Option<String> = sqlx::query_scalar("SELECT name FROM events WHERE received_at = $3 AND project_id = $1 AND event_id = $2")
            .bind(project_id)
            .bind(p.event_id)
            .bind(p.received_at)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
        outcomes::rule_observations(tx, tenant_id, project_id, p.event_id, p.received_at, &p.kind, name.as_deref()).await?
    };
    if sides.is_empty() || !errors::ledger_mark(tx, tenant_id, project_id, p.event_id, OUTCOME_PROCESSOR, 1).await? {
        return Ok(());
    }
    let now = Utc::now();
    let mut waiting = false;
    for o in &sides {
        let a = outcomes::apply(tx, tenant_id, project_id, o, now).await?;
        waiting |= a.waiting;
        if a.verdict != a.before.unwrap_or(a.verdict) || a.issue.is_some() {
            tracing::debug!(outcome = %o.name, side = o.side.as_str(), before = ?a.before, verdict = a.verdict.as_str(), "outcome instance changed");
        }
    }
    if waiting {
        outcomes::ensure_sweeper(tx, tenant_id).await?;
    }
    Ok(())
}

/// Judges the expectations whose deadline passed without a fulfilment (docs/adr/0039).
async fn sweep_outcomes(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let now = Utc::now();
    let judged = worker.db.sweep_outcomes(job.tenant_id, now, worker.config.outcome_settle_secs, worker.config.release_eval_delay_secs).await?;
    if judged > 0 {
        tracing::info!(tenant = %job.tenant_id, judged, "outcome expectations past their deadline judged");
    }
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let again = outcomes::any_open(&mut tx).await?;
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    if again {
        jobs::enqueue(&mut tx, job.tenant_id, None, outcomes::KIND_SWEEP_OUTCOMES, serde_json::json!({}), Some(outcomes::next_sweep(now))).await?;
    }
    tx.commit().await?;
    Ok(true)
}

async fn sweep_flows(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let now = Utc::now();
    let abandoned = worker.db.sweep_flows(job.tenant_id, now, worker.config.release_eval_delay_secs).await?;
    if abandoned > 0 {
        tracing::info!(tenant = %job.tenant_id, abandoned, "open flow runs passed their deadline");
    }
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    if abandoned > 0 {
        // A run an issue's error happened in may have been abandoned: a broken flow (docs/adr/0037).
        priority::note_abandoned(&mut tx, job.tenant_id, worker.config.priority_delay_secs).await?;
    }
    flows::refresh_timeouts(&mut tx, now).await?;
    let again = flows::any_open(&mut tx).await?;
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    // After the delete above: the singleton index would reject a second live job.
    if again {
        jobs::enqueue(&mut tx, job.tenant_id, None, flows::KIND_SWEEP_FLOWS, serde_json::json!({}), Some(flows::next_sweep(now))).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Assesses a project's issue priorities (docs/adr/0037): the dirty issues, every open issue
/// once an hour, and the evidence limits that are due. The queue flag is cleared first, in its
/// own transaction, so what changes during the run queues the next one; the results are written
/// in short transactions of their own, and the job completes with the run's counts.
async fn assess_priorities(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let project_id = job.project_id.ok_or_else(|| anyhow!("assess_priorities job without project"))?;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let begun = priority::begin(&mut tx, job.tenant_id, project_id).await?;
    jobs::absorb_copies(&mut tx, job).await?;
    tx.commit().await?;
    let Some(project) = worker.db.find_project(job.tenant_id, &project_id.to_string()).await? else {
        let tx = worker.db.tenant_tx(job.tenant_id).await?;
        return finish(tx, worker, job).await;
    };
    let started = std::time::Instant::now();
    let c = argus_server::priority::assess_project(&worker.db, &project, &begun).await?;
    let elapsed_ms = started.elapsed().as_millis() as u64;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let counts = serde_json::json!({ "assessed": c.assessed, "changed": c.changed, "evidence_read": c.expensive, "urgent_alerts": c.urgent_alerts,
                                     "more": c.more, "sweep": begun.sweep, "elapsed_ms": elapsed_ms });
    priority::finish(&mut tx, project_id, begun.sweep && !c.more, &counts).await?;
    if c.changed > 0 || c.urgent_alerts > 0 {
        tracing::info!(project = %project_id, assessed = c.assessed, changed = c.changed, evidence_read = c.expensive, urgent_alerts = c.urgent_alerts, more = c.more,
                       elapsed_ms, "issue priorities updated");
    }
    if !jobs::complete_in_tx(&mut tx, job, &worker.config.owner).await? {
        tx.rollback().await?;
        return Ok(false);
    }
    // More than one batch: the next run follows (the queue flag was cleared when this one began).
    if c.more {
        priority::request(&mut tx, job.tenant_id, project_id, worker.config.priority_delay_secs.min(2.0)).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The monitoring check of a project's live releases (docs/adr/0038). The queue flag is cleared
/// first, in its own transaction, so what changes during the run queues the next one; each
/// release × app is written in a short transaction of its own.
async fn evaluate_monitoring(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let project_id = job.project_id.ok_or_else(|| anyhow!("evaluate_release_monitoring job without project"))?;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    argus_storage_postgres::monitoring::begin(&mut tx, job.tenant_id, project_id).await?;
    jobs::absorb_copies(&mut tx, job).await?;
    tx.commit().await?;
    let Some(project) = worker.db.find_project(job.tenant_id, &project_id.to_string()).await? else {
        let tx = worker.db.tenant_tx(job.tenant_id).await?;
        return finish(tx, worker, job).await;
    };
    let c = argus_server::monitoring::evaluate_project(&worker.db, &project, &worker.config.monitoring).await?;
    if c.changed > 0 || c.alerts > 0 {
        tracing::info!(project = %project_id, apps = c.apps, changed = c.changed, alerts = c.alerts, "release monitoring checked");
    }
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    argus_storage_postgres::monitoring::finish(&mut tx, project_id, &serde_json::json!({ "apps": c.apps, "changed": c.changed, "alerts": c.alerts })).await?;
    finish(tx, worker, job).await
}

/// Recomputes one release's regression verdicts from its rollups (docs/adr/0007).
async fn evaluate_release(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let p: EvaluateRelease = serde_json::from_value(job.payload.clone()).context("evaluate_release payload")?;
    let project_id = job.project_id.ok_or_else(|| anyhow!("evaluate_release job without project"))?;
    let scope = Scope { environment: &p.environment, platform: &p.platform, release: &p.release };
    // Re-open the queue flag first, in its own transaction: an event that commits while the
    // evaluation runs must be able to queue the next one. If this worker dies after the commit,
    // the job is still leased and is retried.
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    regressions::begin_evaluation(&mut tx, project_id, &scope).await?;
    jobs::absorb_copies(&mut tx, job).await?;
    tx.commit().await?;
    // What this process folded is judged too. (Other processes write theirs within one flush
    // interval, far below the evaluation debounce.)
    worker.rollups.flush(&worker.db).await?;

    // The same job, the same rollup-only rule: flow rates and durations of the release
    // (docs/adr/0013). In a transaction of its own, before the error verdicts: it opens issues
    // (project and issue rows) and must not do so while holding the release-scope row the
    // error evaluation writes last — event processing takes those two in the other order.
    // Idempotent (state per signal key, `alerted_at` guard), so a retry of the job repeats nothing.
    // It reads two weeks of buckets, so a busy scope gets it once per two debounces; the
    // evaluation it is put off to is queued by `due`.
    let now = Utc::now();
    let interval = flows::evaluate::INTERVAL_FACTOR * worker.config.release_eval_delay_secs;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let signals = match p.deferred || flows::evaluate::due(&mut tx, job.tenant_id, project_id, &scope, interval, now).await? == flows::evaluate::Due::Now {
        true => flows::evaluate::evaluate(&mut tx, job.tenant_id, project_id, &scope, now).await?,
        false => None,
    };
    tx.commit().await?;
    if let Some(e) = &signals
        && (e.opened > 0 || e.recovered > 0 || e.alerts > 0)
    {
        tracing::info!(release = %p.release, environment = %p.environment, platform = %p.platform, judged = e.judged, regressed = e.regressed,
                       opened = e.opened, recovered = e.recovered, alerts = e.alerts, "release signal verdicts updated");
    }

    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let mut verdicts_changed = false;
    if !p.signals_only
        && let Some(e) = regressions::evaluate(&mut tx, job.tenant_id, project_id, &scope).await?
        && (e.verdicts_changed > 0 || e.alerts > 0)
    {
        tracing::info!(release = %p.release, environment = %p.environment, platform = %p.platform, status = e.status, baseline = ?e.baseline_release,
                       verdicts_changed = e.verdicts_changed, alerts = e.alerts, "release regression verdicts updated");
        verdicts_changed = true;
    }
    if !finish(tx, worker, job).await? {
        return Ok(false);
    }
    // The release's monitoring check follows its data (docs/adr/0038); debounced per project.
    {
        let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
        argus_storage_postgres::monitoring::request(&mut tx, job.tenant_id, project_id, worker.config.monitoring.delay_secs).await?;
        tx.commit().await?;
    }
    // Verdicts and signals are facts of the priority (docs/adr/0037). In a transaction of its own,
    // after the evaluation committed: it writes issue rows, which event processing takes before
    // the release-scope row the evaluation holds. If it fails, the hourly sweep catches up.
    let signals_changed = signals.as_ref().is_some_and(|e| e.opened > 0 || e.recovered > 0);
    if verdicts_changed || signals_changed {
        let delay = worker.config.priority_delay_secs;
        let marked: anyhow::Result<()> = async {
            let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
            if verdicts_changed {
                priority::mark_scope_dirty(&mut tx, job.tenant_id, project_id, scope.environment, scope.platform, scope.release, delay).await?;
            }
            if signals_changed {
                priority::mark_signals_dirty(&mut tx, job.tenant_id, project_id, delay).await?;
            }
            tx.commit().await?;
            Ok(())
        }
        .await;
        if let Err(e) = marked {
            tracing::warn!(error = %e, release = %p.release, "could not mark the release's issues for a priority assessment; the hourly sweep will");
        }
    }
    Ok(true)
}

/// One failure, one occurrence: a native report that only wraps a fatal JS exception becomes a timeline observation when the JS error event of the same
/// process run was delivered. If the JS event never made it to disk, the native report stays
/// the crash — the failure is never lost, only never counted twice.
async fn demote_js_fatal_duplicate(tx: &mut Tx, project_id: Uuid, event: &Event, derived: &mut Derived) -> anyhow::Result<()> {
    // iOS: `RCTFatalException: Unhandled JS Exception…` (NSException → abort).
    // Android: `com.facebook.react.common.JavascriptException`, rethrown natively (seen from the
    // expo-updates error recovery thread when updates are enabled).
    let wraps_js = derived
        .exceptions
        .first()
        .and_then(|e| e.ty.as_deref())
        .is_some_and(|t| t.starts_with("RCTFatalException") || t == "com.facebook.react.common.JavascriptException");
    let (true, Some(run), Some(crash)) = (wraps_js, event.process_run_id, derived.crash.as_mut()) else { return Ok(()) };
    let since = event.occurred_at - chrono::Duration::days(8);
    if errors::run_has_fatal_js_error(tx, project_id, run, since).await? {
        crash.classification = "observation".into();
        crash.exit_reason = Some("js_fatal_error_reported_separately".into());
    }
    Ok(())
}

/// The other order of the same pair: the native wrapper was processed first (alone it is the
/// only record of the failure, so it counted) and the fatal JS error of that run arrives later —
/// a later batch, a retried upload. The wrapper is queued for processing again, where
/// `demote_js_fatal_duplicate` now finds the JS event and takes its occurrence back. Without this
/// the order of arrival decided whether one failure became one issue or two.
async fn requeue_native_wrappers_of_js_fatal(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, kind: &str, event: &Event) -> anyhow::Result<()> {
    let fatal = event.exception.as_ref().and_then(|e| e.fatal).unwrap_or(false);
    let (true, true, Some(run)) = (kind == "error", fatal, event.process_run_id) else { return Ok(()) };
    let since = event.occurred_at - chrono::Duration::days(8);
    let n = errors::enqueue_reprocess_js_fatal_wrappers(tx, tenant_id, project_id, run, since).await?;
    if n > 0 {
        tracing::info!(%run, wrappers = n, "fatal JS error arrived after its native wrapper; wrapper queued for reprocessing");
    }
    Ok(())
}

/// The session rollup (and through it the release scope's session count). The caller applies it
/// once per event (the timeline ledger), after `touch_release`.
async fn rollup_session(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, received_at: DateTime<Utc>, row: &TimelineRow) -> anyhow::Result<()> {
    if let Some(session_id) = row.session_id {
        errors::rollup_session(tx, tenant_id, project_id, session_id, row, received_at).await?;
    }
    Ok(())
}

struct Grouped {
    /// The event counts as a session crash.
    fatal: bool,
    /// The issue the event's release showed for the first time, if it did.
    new_in_release: Option<Uuid>,
    /// Per-issue sampling kept the occurrence only (docs/adr/0041 §2).
    sampled: bool,
}

/// Fingerprints and assigns the issue.
async fn group(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    row: &ErrorEventRow,
    event: &Event,
    derived: &Derived,
    config: &crate::WorkerConfig,
) -> anyhow::Result<Grouped> {
    let classification = derived.crash.as_ref().map(|c| c.classification.as_str());
    let fatal = match classification {
        Some("crash") => true,
        // OS kills, exits already captured by our own handler, estimates: recorded on the
        // timeline but neither an issue nor a crashed session.
        Some("observation") => {
            // Reprocessing may turn an earlier "crash" into an observation: take its occurrence back.
            errors::unassign_issue(tx, project_id, row.event_id).await?;
            causal::forget_event(tx, project_id, row.event_id).await?;
            return Ok(Grouped { fatal: false, new_in_release: None, sampled: false });
        }
        Some(_) => false,
        None => row.kind == "crash" || event.exception.as_ref().and_then(|e| e.fatal).unwrap_or(false),
    };
    // Release must exist before the regression check compares release order.
    if let Some(release) = &row.release {
        errors::touch_release(tx, tenant_id, project_id, release, row.received_at).await?;
    }
    // The build the error names is in use, whichever release it was uploaded for (ADR 0038 §10):
    // the artifact quota keeps it while errors name it.
    if let Some(set) = &row.artifact_set_id {
        argus_storage_postgres::artifacts::note_named(tx, project_id, set, row.received_at).await?;
    }
    // The event keeps the version it was grouped with; a new event takes the project's (docs/adr/0035).
    let version = match row.grouped_with() {
        Some(v) => v,
        None => argus_storage_postgres::grouping::current_version(tx, project_id).await?,
    };
    let hints = Hints::of_event(event, row.platform.as_deref());
    let (fp, provisional) = fingerprint::compute_version(derived, &hints, version);
    // Under v2, the same event's v1 fingerprint names the issue it would have joined before.
    let before = (version >= 2).then(|| fingerprint::compute_version(derived, &hints, 1).0).filter(|old| old.hash != fp.hash);
    let level =
        if fatal { "fatal" } else { event.level.as_deref().filter(|l| matches!(*l, "debug" | "info" | "warning" | "error" | "fatal")).unwrap_or("error") };
    // Flood caps (docs/adr/0034 §1): an event's first grouping that would open a new issue takes a
    // unit of its subject's and its project's cap of the hour it was received in. Over a cap the
    // error is kept with its fingerprint and grouping version, no issue; it joins the issue its
    // fingerprint opens later. An event that already has an issue (reprocessing after its
    // artifacts arrived) is bookkeeping. A v2 issue split from a v1 issue is a new issue and takes
    // a unit too, but holding it sends no flood alert (docs/adr/0035).
    if row.issue_id.is_none() && flood_gate(tx, tenant_id, project_id, &fp, before.as_ref(), row).await? != flood::Gate::Open {
        flood::hold_event(tx, project_id, row.event_id, &fp, provisional, row.received_at).await?;
        return Ok(Grouped { fatal, new_in_release: None, sampled: false });
    }
    let assignment =
        errors::assign_issue(tx, tenant_id, project_id, row, &IssueInput { fingerprint: &fp, provisional, level, predecessor: before.as_ref() }).await?;
    flood::clear_hold(tx, project_id, row.event_id).await?;
    if assignment.created || assignment.adopted {
        let n = flood::release_held(tx, tenant_id, project_id, &fp.hash).await?;
        if n > 0 {
            tracing::info!(issue = %assignment.issue_id, held = n, "errors held by a flood cap join the issue their fingerprint opened");
        }
    }
    if assignment.created || assignment.regressed || assignment.moved_from.is_some() {
        tracing::info!(issue = %assignment.issue_id, event = %row.event_id, created = assignment.created, regressed = assignment.regressed,
                       moved_from = ?assignment.moved_from, split_from = ?assignment.split_from, grouping_version = version, provisional, "issue assignment");
    }
    // A mute ends when its condition is met (docs/adr/0041 §1): before any alert of this
    // occurrence is decided, so the regression that lifts it is announced.
    if let Some(why) = noise::lift_if_met(tx, tenant_id, project_id, assignment.issue_id, assignment.regressed).await? {
        tracing::info!(issue = %assignment.issue_id, %why, "issue unmuted automatically");
    }
    // Per-issue sampling (docs/adr/0041 §2): a first grouping that neither opens nor brings back
    // the issue, and is no fatal crash, takes a place in the issue's hour; over the setting the
    // occurrence stays (counts, people, release health, priority) and the full event goes.
    let sampled = row.issue_id.is_none()
        && !fatal
        && !(assignment.created || assignment.regressed || assignment.adopted || assignment.moved_from.is_some())
        && !noise::take_sample_slot(tx, tenant_id, project_id, assignment.issue_id, row.received_at).await?;
    if sampled {
        noise::drop_sampled_copy(tx, project_id, row.event_id).await?;
    }
    // Alerts only for what a human should look at now: an issue seen for the first time, or a
    // regression. An event moving to a new issue because its artifacts arrived is bookkeeping,
    // not a second incident.
    let trigger = if assignment.regressed {
        Some("regression")
    } else if assignment.created && assignment.moved_from.is_none() && assignment.split_from.is_none() {
        // A split of an older-version issue is not news: that issue was announced when it was
        // new; a recurrence of a resolved one arrives as the regression above.
        Some("new_issue")
    } else {
        None
    };
    // Priority follows the occurrence (docs/adr/0037): a new or returning issue gets its level now,
    // so an alert rule with `min_priority` hears the right one; every other occurrence marks the
    // issue for the project's debounced assessment.
    if trigger.is_some() {
        argus_server::priority::assess_now(tx, tenant_id, project_id, assignment.issue_id, config.priority_delay_secs).await?;
    } else {
        priority::mark_dirty(tx, tenant_id, project_id, assignment.issue_id, config.priority_delay_secs).await?;
    }
    if let Some(trigger) = trigger {
        // The one alert for a regression: the release summary records the same event
        // (`regressions::mark_regressed`) and never announces it again.
        let detail = assignment.regressed.then(|| {
            let mut d = serde_json::json!({ "reason": "recurred_after_fix", "release": row.release });
            if let Some(p) = assignment.split_from {
                // The fix was made on the older-version issue this one was split from.
                d["split_from"] = serde_json::json!(p);
            }
            d
        });
        let cause = alerts::AlertCause { subject: row.subject_id.as_deref(), received_at: row.received_at };
        alerts::fan_out_for_event(tx, tenant_id, project_id, assignment.issue_id, trigger, row.environment.as_deref(), detail.as_ref(), cause).await?;
        // The same two moments start a triage run, if the project turned triage on. Independent
        // of alert rules: triage stores hypotheses on the issue and notifies nobody.
        argus_server::triage::request_automatic(tx, tenant_id, project_id, assignment.issue_id, trigger, level, config.triage_delay_secs).await?;
    }
    Ok(Grouped { fatal, new_in_release: assignment.first_in_release.then_some(assignment.issue_id), sampled })
}

/// Whether the event may open the issue of `fingerprint`: always when the fingerprint already has
/// one; otherwise when the flood caps admit a new issue. Takes the fingerprint's creation lock
/// (the one `assign_issue` takes again, re-entrant within the transaction), so no other slot can
/// create the issue between this decision and the assignment: a unit taken is a unit used.
async fn flood_gate(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    fp: &fingerprint::Fingerprint,
    before: Option<&fingerprint::Fingerprint>,
    row: &ErrorEventRow,
) -> anyhow::Result<flood::Gate> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))").bind(format!("{project_id}:{}", fp.hash)).execute(&mut **tx).await?;
    let subject = row.subject_id.as_deref();
    Ok(match errors::creation(tx, project_id, fp, before).await? {
        // Joins an issue that exists, or continues the older version's issue: nothing new.
        errors::Creation::Exists | errors::Creation::Continues(_) => flood::Gate::Open,
        errors::Creation::Creates { split_from: None } => flood::admit_new_issue(tx, tenant_id, project_id, row.received_at, subject).await?,
        errors::Creation::Creates { split_from: Some(_) } => flood::admit_split(tx, tenant_id, project_id, row.received_at, subject).await?,
    })
}

async fn symbolicate_blocking(
    worker: &Worker,
    event: Event,
    n: Normalized,
    resolved: HashMap<ArtifactRequest, Resolution>,
    version: i32,
) -> anyhow::Result<Derived> {
    let config = worker.sym.clone();
    // Parsing maps/dSYMs is CPU-bound and can take seconds: keep it off the async workers.
    tokio::task::spawn_blocking(move || argus_symbolication::symbolicate(&event, n, &resolved, &config, version)).await.context("symbolication task panicked")
}

/// Artifacts for the requests of one event: shared with the reproduction runs, which must
/// symbolicate an observed failure exactly as an occurrence is (docs/adr/0040).
async fn resolve(
    worker: &Worker,
    tenant_id: Uuid,
    project_id: Uuid,
    requests: &[ArtifactRequest],
    event_platform: Option<&str>,
) -> anyhow::Result<HashMap<ArtifactRequest, Resolution>> {
    argus_server::symbolicate::resolve(&worker.db, &worker.blobs, tenant_id, project_id, requests, event_platform).await
}

#[derive(Deserialize)]
struct DeleteSubject {
    request_id: Uuid,
    subject_id: String,
}

async fn delete_subject(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let p: DeleteSubject = serde_json::from_value(job.payload.clone()).context("delete_subject payload")?;
    let project_id = job.project_id.ok_or_else(|| anyhow!("delete_subject job without project"))?;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let detail = maintenance::delete_subject(&mut tx, project_id, p.request_id, &p.subject_id).await?;
    tracing::info!(request = %p.request_id, %detail, "subject deletion completed");
    finish(tx, worker, job).await
}

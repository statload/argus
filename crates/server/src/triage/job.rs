//! The worker side of a triage run: preconditions, the engine, and the audit record.
//!
//! No database transaction is open while the model is called. The run row is moved to
//! `running` and committed first, every model call settles its own cost, and the result is
//! written last — so whatever happens in between, the run row says what was spent.

use argus_storage_postgres::triage::{self as store, Start};
use argus_storage_postgres::{Db, StorageError};
use serde_json::Value;
use uuid::Uuid;

use super::engine::{self, PgBudget, RunInput};
use super::evidence::ProjectEvidence;
use super::{PROMPT_VERSION, TriageRuntime, TriageSettings};

async fn close(db: &Db, tenant_id: Uuid, run_id: Uuid, outcome: &str, reason: &str) -> Result<(), StorageError> {
    let mut tx = db.tenant_tx(tenant_id).await?;
    store::finish_run(&mut tx, run_id, outcome, Some(reason), None, 0).await?;
    tx.commit().await?;
    tracing::info!(run = %run_id, outcome, reason, "triage run closed without a model call");
    Ok(())
}

/// Executes one queued run to its end. `Ok` means the run row is final (whatever its outcome)
/// and the job can be completed; `Err` is a storage failure the job queue retries — the retry
/// finds the run `running` and closes it as `interrupted` instead of paying twice.
pub async fn run_job(db: &Db, runtime: Option<&TriageRuntime>, tenant_id: Uuid, project_id: Uuid, run_id: Uuid) -> Result<(), StorageError> {
    let mut tx = db.tenant_tx(tenant_id).await?;
    let start = store::start_run(&mut tx, run_id).await?;
    let (issue_id, trigger) = match start {
        Start::Started { issue_id, trigger } => (issue_id, trigger),
        Start::AlreadyRunning => {
            let reason =
                "an earlier attempt of this run was cut short (worker restart or lost lease); what it spent is recorded, and no further model call was made";
            store::finish_run(&mut tx, run_id, "interrupted", Some(reason), None, 0).await?;
            tx.commit().await?;
            return Ok(());
        }
        Start::Finished | Start::Missing => return Ok(()),
    };
    tx.commit().await?;

    let Some(issue_id) = issue_id else {
        return close(db, tenant_id, run_id, "evidence_unavailable", "the issue no longer exists").await;
    };
    let Some(project) = db.find_project(tenant_id, &project_id.to_string()).await? else {
        return close(db, tenant_id, run_id, "evidence_unavailable", "the project no longer exists").await;
    };
    let stored = {
        let mut tx = db.tenant_tx(tenant_id).await?;
        store::get_settings(&mut tx, project_id).await?
    };
    // Settings are read when the run starts, not when it was requested: disabling triage stops
    // the runs that are still queued.
    let settings = match TriageSettings::from_stored(stored) {
        Ok(s) if s.enabled => s,
        Ok(_) => return close(db, tenant_id, run_id, "disabled", "triage is disabled for the project").await,
        Err(e) => return close(db, tenant_id, run_id, "disabled", &format!("the stored triage settings are unreadable ({e}); triage stays off")).await,
    };
    let Some(runtime) = runtime else {
        let reason = "no model provider is configured on this worker (ARGUS_TRIAGE_ANTHROPIC_API_KEY is not set)";
        return close(db, tenant_id, run_id, "provider_unavailable", reason).await;
    };
    let Some(price) = runtime.prices.get(&settings.model) else {
        let reason = format!(
            "no price is configured for model {:?} on this worker (ARGUS_TRIAGE_PRICES); without a price the budget cannot be enforced",
            settings.model
        );
        return close(db, tenant_id, run_id, "provider_unavailable", &reason).await;
    };
    {
        let mut tx = db.tenant_tx(tenant_id).await?;
        store::set_run_model(&mut tx, run_id, runtime.provider.name(), &settings.model, PROMPT_VERSION).await?;
        tx.commit().await?;
    }

    let evidence = ProjectEvidence { db: db.clone(), project, issue_id };
    let budget = PgBudget {
        db: db.clone(),
        tenant_id,
        project_id,
        run_id,
        cap_micro_usd: settings.budget_micro_usd(),
        reservation_ttl_secs: runtime.reservation_ttl_secs,
    };
    let report = engine::run(RunInput {
        provider: runtime.provider.as_ref(),
        evidence: &evidence,
        budget: &budget,
        price,
        model: &settings.model,
        max_rounds: settings.max_rounds,
        max_output_tokens: runtime.max_output_tokens,
        issue_id,
        trigger: &trigger,
    })
    .await;

    let mut tx = db.tenant_tx(tenant_id).await?;
    let document: Option<Value> = match report.document.clone() {
        Some(mut doc) => {
            doc["issue_id"] = serde_json::json!(issue_id);
            doc["run_id"] = serde_json::json!(run_id);
            doc["generated_at"] = serde_json::json!(chrono::Utc::now());
            doc["provenance"] = engine::provenance(runtime.provider.name(), &settings.model, &report);
            // What the month looked like when this result was written; the API shows it live.
            let status = store::budget_status(&mut tx, project_id, store::month_of(chrono::Utc::now())).await?;
            doc["budget"] = super::api::budget_view(&settings, &status);
            Some(doc)
        }
        None => None,
    };
    store::finish_run(&mut tx, run_id, report.outcome, report.reason.as_deref(), document.as_ref(), report.tool_calls as i32).await?;
    tx.commit().await?;
    tracing::info!(run = %run_id, issue = %issue_id, outcome = report.outcome, rounds = report.rounds, tool_calls = report.tool_calls,
                   cost_micro_usd = report.cost_micro_usd, reason = report.reason.as_deref().unwrap_or(""), "triage run finished");
    Ok(())
}

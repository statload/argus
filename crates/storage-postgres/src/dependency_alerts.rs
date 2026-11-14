//! Storage side of the dependency alerts (P4 G10, migration 0022): the enabled `dependency`
//! rules, the state each rule last judged per fingerprint, and the one issue per fingerprint
//! the incidents are recorded on. The decisions are `argus_analysis::dependencies::alert`'s;
//! this module only reads and writes rows, in the caller's transaction, so a transition, its
//! issue and its alert commit together or not at all.

use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sqlx::Row;
use std::collections::HashMap;
use uuid::Uuid;

use crate::{Db, Result, Tx};

/// Per-tenant singleton (unique index `jobs_dependency_evaluator`) that re-queues itself.
pub const KIND_EVALUATE_DEPENDENCIES: &str = "evaluate_dependencies";
/// How often a tenant's dependency rules are evaluated. The stats arrive once a minute per process.
pub const EVALUATE_INTERVAL_SECS: i64 = 60;
/// Marks issues that belong to a dependency rather than to an error fingerprint (monitors: 0,
/// release signals: -1).
pub const DEPENDENCY_GROUPING_VERSION: i32 = -2;

/// An enabled `dependency` rule, with what it is judged by.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub environment: Option<String>,
    pub error_rate: Option<f64>,
    pub p95_ms: Option<f64>,
    pub min_calls: i64,
    pub window_secs: i64,
    pub system: Option<String>,
}

pub async fn enabled_rules(tx: &mut Tx) -> Result<Vec<Rule>> {
    let rows = sqlx::query(
        "SELECT id, project_id, name, environment, dep_error_rate, dep_p95_ms, dep_min_calls, dep_window_secs, dep_system
         FROM alert_rules WHERE enabled AND trigger = 'dependency' ORDER BY project_id, created_at, id",
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|r| Rule {
            id: r.get(0),
            project_id: r.get(1),
            name: r.get(2),
            environment: r.get(3),
            error_rate: r.get(4),
            p95_ms: r.get(5),
            min_calls: i64::from(r.get::<Option<i32>, _>(6).unwrap_or(1)),
            window_secs: i64::from(r.get::<Option<i32>, _>(7).unwrap_or(600)),
            system: r.get(8),
        })
        .collect())
}

pub async fn any_enabled(tx: &mut Tx) -> Result<bool> {
    Ok(sqlx::query("SELECT EXISTS (SELECT 1 FROM alert_rules WHERE enabled AND trigger = 'dependency')").fetch_one(&mut **tx).await?.get(0))
}

/// Arms the tenant's evaluation job unless one is already queued or running.
pub async fn ensure_evaluator(tx: &mut Tx, tenant_id: Uuid) -> Result<()> {
    sqlx::query("INSERT INTO jobs (tenant_id, kind) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(tenant_id)
        .bind(KIND_EVALUATE_DEPENDENCIES)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// When the tenant's next evaluation should run.
pub fn next_evaluation(now: DateTime<Utc>) -> DateTime<Utc> {
    now + Duration::seconds(EVALUATE_INTERVAL_SECS)
}

impl Db {
    /// Re-arms the evaluation job of every tenant with an enabled dependency rule: the job
    /// re-queues itself, this repairs a chain that was dead-lettered. Returns the jobs created.
    pub async fn ensure_dependency_evaluators(&self) -> Result<u64> {
        let mut created = 0;
        // `alert_rules` is FORCE-RLS'd: no cross-tenant query to ask this in one go.
        for tenant_id in self.list_tenant_ids().await? {
            let mut tx = self.tenant_tx(tenant_id).await?;
            created += sqlx::query(
                "INSERT INTO jobs (tenant_id, kind) SELECT $1, $2 WHERE EXISTS (SELECT 1 FROM alert_rules WHERE enabled AND trigger = 'dependency')
                 ON CONFLICT DO NOTHING",
            )
            .bind(tenant_id)
            .bind(KIND_EVALUATE_DEPENDENCIES)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
        }
        Ok(created)
    }
}

/// What a rule last judged for one fingerprint.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    pub firing: bool,
    pub since: DateTime<Utc>,
}

/// The stored states of one rule, locked for this evaluation.
pub async fn lock_states(tx: &mut Tx, rule_id: Uuid) -> Result<HashMap<String, State>> {
    let rows =
        sqlx::query("SELECT fingerprint, state, since FROM dependency_alert_states WHERE rule_id = $1 FOR UPDATE").bind(rule_id).fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(|r| (r.get::<String, _>(0), State { firing: r.get::<String, _>(1) == "firing", since: r.get(2) })).collect())
}

/// The numbers of one judged window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Numbers {
    pub calls: i64,
    pub errors: i64,
    pub error_rate: Option<f64>,
    pub p95_ms: Option<f64>,
}

#[allow(clippy::too_many_arguments)]
pub async fn save_state(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    rule_id: Uuid,
    fingerprint: &str,
    firing: bool,
    since: DateTime<Utc>,
    n: &Numbers,
    now: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO dependency_alert_states (tenant_id, project_id, rule_id, fingerprint, state, since, evaluated_at, calls, errors, error_rate, p95_ms)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (rule_id, fingerprint) DO UPDATE SET state = EXCLUDED.state, since = EXCLUDED.since, evaluated_at = EXCLUDED.evaluated_at,
           calls = EXCLUDED.calls, errors = EXCLUDED.errors, error_rate = EXCLUDED.error_rate, p95_ms = EXCLUDED.p95_ms",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(rule_id)
    .bind(fingerprint)
    .bind(if firing { "firing" } else { "ok" })
    .bind(since)
    .bind(now)
    .bind(n.calls)
    .bind(n.errors)
    .bind(n.error_rate)
    .bind(n.p95_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What the issue of a new incident says. Built by the caller from validated, literal-free parts.
pub struct IssueText<'a> {
    pub title: &'a str,
    pub culprit: &'a str,
    /// `DependencyErrorRate` | `DependencyLatency`.
    pub error_type: &'a str,
}

/// Opens the fingerprint's issue, or counts one more incident on it (regressing it when it was
/// resolved). Returns the issue id.
pub async fn raise_issue(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, fingerprint: &str, text: &IssueText<'_>, now: DateTime<Utc>) -> Result<Uuid> {
    let known: Option<Uuid> = sqlx::query(
        "SELECT d.issue_id FROM dependency_issues d JOIN issues i ON i.id = d.issue_id WHERE d.project_id = $1 AND d.fingerprint = $2 FOR UPDATE OF i",
    )
    .bind(project_id)
    .bind(fingerprint)
    .fetch_optional(&mut **tx)
    .await?
    .map(|r| r.get(0));
    if let Some(id) = known {
        sqlx::query(
            "UPDATE issues SET title = $2, error_type = $3, occurrence_count = occurrence_count + 1, last_seen_at = $4, last_occurred_at = $4,
                    state = CASE WHEN state = 'resolved' THEN 'regressed' ELSE state END,
                    resolved_at = CASE WHEN state = 'resolved' THEN NULL ELSE resolved_at END,
                    resolved_in_release = CASE WHEN state = 'resolved' THEN NULL ELSE resolved_in_release END
             WHERE id = $1",
        )
        .bind(id)
        .bind(text.title)
        .bind(text.error_type)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        return Ok(id);
    }
    let short_id: i64 = sqlx::query("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING issue_counter")
        .bind(project_id)
        .fetch_one(&mut **tx)
        .await?
        .get(0);
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO issues (id, tenant_id, project_id, short_id, title, culprit, error_type, level, grouping_version, occurrence_count,
                             first_seen_at, last_seen_at, first_occurred_at, last_occurred_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, 'error', $8, 1, $9, $9, $9, $9)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(short_id)
    .bind(text.title)
    .bind(text.culprit)
    .bind(text.error_type)
    .bind(DEPENDENCY_GROUPING_VERSION)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO dependency_issues (tenant_id, project_id, fingerprint, issue_id) VALUES ($1, $2, $3, $4)")
        .bind(tenant_id)
        .bind(project_id)
        .bind(fingerprint)
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(id)
}

/// The fingerprint's issue, if it has one.
pub async fn issue_of(tx: &mut Tx, project_id: Uuid, fingerprint: &str) -> Result<Option<Uuid>> {
    Ok(sqlx::query("SELECT issue_id FROM dependency_issues WHERE project_id = $1 AND fingerprint = $2")
        .bind(project_id)
        .bind(fingerprint)
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| r.get(0)))
}

/// Resolves the fingerprint's issue when no rule is firing for it any more. Returns whether it
/// was resolved now.
pub async fn resolve_if_quiet(tx: &mut Tx, project_id: Uuid, fingerprint: &str, now: DateTime<Utc>) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE issues i SET state = 'resolved', resolved_at = $3, resolved_in_release = NULL
         FROM dependency_issues d
         WHERE d.project_id = $1 AND d.fingerprint = $2 AND i.id = d.issue_id AND i.state <> 'resolved'
           AND NOT EXISTS (SELECT 1 FROM dependency_alert_states s WHERE s.project_id = $1 AND s.fingerprint = $2 AND s.state = 'firing')",
    )
    .bind(project_id)
    .bind(fingerprint)
    .bind(now)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// What disabling or deleting a rule leaves behind: its firing states end without a message (a
/// rule switched off says nothing about the dependency), and an issue no rule fires for any
/// more is resolved. Returns the issues resolved.
pub async fn settle_orphans(tx: &mut Tx, now: DateTime<Utc>) -> Result<u64> {
    sqlx::query(
        "UPDATE dependency_alert_states s SET state = 'ok', since = $1, evaluated_at = $1
         FROM alert_rules r WHERE r.id = s.rule_id AND s.state = 'firing' AND NOT r.enabled",
    )
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(sqlx::query(
        "UPDATE issues i SET state = 'resolved', resolved_at = $1, resolved_in_release = NULL
         FROM dependency_issues d
         WHERE i.id = d.issue_id AND i.state <> 'resolved'
           AND NOT EXISTS (SELECT 1 FROM dependency_alert_states s WHERE s.project_id = d.project_id AND s.fingerprint = d.fingerprint AND s.state = 'firing')",
    )
    .bind(now)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

// ---------------------------------------------------------------------------------------------
// Reads for the inspection view
// ---------------------------------------------------------------------------------------------

/// Per fingerprint of `fingerprints`: the enabled rules firing for it (`{rule_id, name, since}`).
pub async fn firing_by_fingerprint(tx: &mut Tx, project_id: Uuid, fingerprints: &[String]) -> Result<HashMap<String, Vec<Value>>> {
    if fingerprints.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(
        "SELECT s.fingerprint, jsonb_build_object('rule_id', r.id, 'name', r.name, 'since', s.since)
         FROM dependency_alert_states s JOIN alert_rules r ON r.id = s.rule_id
         WHERE s.project_id = $1 AND s.fingerprint = ANY($2) AND s.state = 'firing' AND r.enabled ORDER BY s.since, r.id",
    )
    .bind(project_id)
    .bind(fingerprints)
    .fetch_all(&mut **tx)
    .await?;
    let mut out: HashMap<String, Vec<Value>> = HashMap::new();
    for r in &rows {
        out.entry(r.get(0)).or_default().push(r.get(1));
    }
    Ok(out)
}

/// Per fingerprint of `fingerprints`: its alert issue `{id, short_id, title, state}`.
pub async fn issues_by_fingerprint(tx: &mut Tx, project_id: Uuid, fingerprints: &[String]) -> Result<HashMap<String, Value>> {
    if fingerprints.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(
        "SELECT d.fingerprint, jsonb_build_object('id', i.id, 'short_id', i.short_id, 'title', i.title, 'state', i.state)
         FROM dependency_issues d JOIN issues i ON i.id = d.issue_id WHERE d.project_id = $1 AND d.fingerprint = ANY($2)",
    )
    .bind(project_id)
    .bind(fingerprints)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// Every rule's state for one fingerprint, firing first.
pub async fn states_of(tx: &mut Tx, project_id: Uuid, fingerprint: &str) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT jsonb_build_object('rule_id', r.id, 'rule_name', r.name, 'enabled', r.enabled, 'state', s.state, 'since', s.since,
                                   'evaluated_at', s.evaluated_at, 'calls', s.calls, 'errors', s.errors, 'error_rate', s.error_rate, 'p95_ms', s.p95_ms)
         FROM dependency_alert_states s JOIN alert_rules r ON r.id = s.rule_id
         WHERE s.project_id = $1 AND s.fingerprint = $2 ORDER BY s.state = 'firing' DESC, s.since DESC, r.id",
    )
    .bind(project_id)
    .bind(fingerprint)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

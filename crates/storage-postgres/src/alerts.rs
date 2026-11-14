//! Alert rules and the delivery outbox (RFC §19).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx, flood, jobs, noise};

pub struct NewRule<'a> {
    pub name: &'a str,
    pub trigger: &'a str,
    pub environment: Option<&'a str>,
    pub min_level: &'a str,
    /// Only issues at or above this priority (docs/adr/0037); `None`: any.
    pub min_priority: Option<&'a str>,
    pub cooldown_secs: i32,
    /// `webhook` | `slack` | `email`.
    pub channel: &'a str,
    /// Target of the `webhook` and `slack` channels.
    pub webhook_url: Option<&'a str>,
    /// Only the generic webhook is signed.
    pub signing_secret: Option<&'a str>,
    /// Recipients of the `email` channel.
    pub email_to: Option<&'a [String]>,
    /// `monitor` and `dependency` rules: also announce the recovery of an incident the rule announced.
    pub notify_recovery: bool,
    pub created_by: &'a str,
    /// `dependency` rules only (`None` for every other trigger).
    pub dependency: Option<DependencyThresholds>,
}

/// What a `dependency` rule fires on (migration 0022): an error rate and / or a p95 over the
/// newest `window_secs` of 5-minute buckets, with at least `min_calls` calls in them.
#[derive(Debug, Clone, PartialEq)]
pub struct DependencyThresholds {
    pub error_rate: Option<f64>,
    pub p95_ms: Option<f64>,
    pub min_calls: i32,
    pub window_secs: i32,
    /// `postgresql` | `redis` | `http`; `None`: every system.
    pub system: Option<String>,
}

pub async fn create_rule(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, r: &NewRule<'_>) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO alert_rules (id, tenant_id, project_id, name, trigger, environment, min_level, cooldown_secs, webhook_url, signing_secret, created_by,
                                  channel, email_to, notify_recovery, dep_error_rate, dep_p95_ms, dep_min_calls, dep_window_secs, dep_system, min_priority)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19, $20)",
    )
    .bind(id)
    .bind(tenant_id)
    .bind(project_id)
    .bind(r.name)
    .bind(r.trigger)
    .bind(r.environment)
    .bind(r.min_level)
    .bind(r.cooldown_secs)
    .bind(r.webhook_url)
    .bind(r.signing_secret)
    .bind(r.created_by)
    .bind(r.channel)
    .bind(r.email_to)
    .bind(r.notify_recovery)
    .bind(r.dependency.as_ref().and_then(|d| d.error_rate))
    .bind(r.dependency.as_ref().and_then(|d| d.p95_ms))
    .bind(r.dependency.as_ref().map(|d| d.min_calls))
    .bind(r.dependency.as_ref().map(|d| d.window_secs))
    .bind(r.dependency.as_ref().and_then(|d| d.system.as_deref()))
    .bind(r.min_priority)
    .execute(&mut **tx)
    .await?;
    if r.dependency.is_some() {
        crate::dependency_alerts::ensure_evaluator(tx, tenant_id).await?;
    }
    Ok(id)
}

/// What a rule is, which no edit can change; decides which fields an edit may touch.
pub struct RuleKind {
    pub trigger: String,
    pub channel: String,
    /// The stored thresholds of a `dependency` rule: an edit must leave at least one of them.
    pub dep_error_rate: Option<f64>,
    pub dep_p95_ms: Option<f64>,
}

/// Locks the rule for an edit, so validation and the update see the same row.
pub async fn lock_rule(tx: &mut Tx, project_id: Uuid, rule_id: Uuid) -> Result<Option<RuleKind>> {
    let row = sqlx::query("SELECT trigger, channel, dep_error_rate, dep_p95_ms FROM alert_rules WHERE project_id = $1 AND id = $2 FOR UPDATE")
        .bind(project_id)
        .bind(rule_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.map(|r| RuleKind { trigger: r.get("trigger"), channel: r.get("channel"), dep_error_rate: r.get("dep_error_rate"), dep_p95_ms: r.get("dep_p95_ms") }))
}

/// An edit of a rule: `None` keeps the stored value. Values are validated by the caller; the
/// table's CHECK constraints remain the backstop.
#[derive(Debug, Default, PartialEq)]
pub struct RuleUpdate {
    pub enabled: Option<bool>,
    pub name: Option<String>,
    pub min_level: Option<String>,
    /// `Some(None)` clears the priority filter (any priority).
    pub min_priority: Option<Option<String>>,
    /// `Some(None)` clears the filter (any environment).
    pub environment: Option<Option<String>>,
    pub cooldown_secs: Option<i32>,
    pub email_to: Option<Vec<String>>,
    pub notify_recovery: Option<bool>,
    pub webhook_url: Option<String>,
    /// A freshly generated secret (rotation); the old one stops verifying immediately.
    pub signing_secret: Option<String>,
    /// `dependency` rules: `Some(None)` clears a threshold (one must remain) or the system filter.
    pub dep_error_rate: Option<Option<f64>>,
    pub dep_p95_ms: Option<Option<f64>>,
    pub dep_min_calls: Option<i32>,
    pub dep_window_secs: Option<i32>,
    pub dep_system: Option<Option<String>>,
}

impl RuleUpdate {
    /// Names of the fields this edit sets — what the audit trail records (never the values:
    /// URLs embed tokens, recipients are personal data).
    pub fn fields(&self) -> Vec<&'static str> {
        [
            ("enabled", self.enabled.is_some()),
            ("name", self.name.is_some()),
            ("min_level", self.min_level.is_some()),
            ("min_priority", self.min_priority.is_some()),
            ("environment", self.environment.is_some()),
            ("cooldown_secs", self.cooldown_secs.is_some()),
            ("email_to", self.email_to.is_some()),
            ("notify_recovery", self.notify_recovery.is_some()),
            ("webhook_url", self.webhook_url.is_some()),
            ("signing_secret", self.signing_secret.is_some()),
            ("dep_error_rate", self.dep_error_rate.is_some()),
            ("dep_p95_ms", self.dep_p95_ms.is_some()),
            ("dep_min_calls", self.dep_min_calls.is_some()),
            ("dep_window_secs", self.dep_window_secs.is_some()),
            ("dep_system", self.dep_system.is_some()),
        ]
        .into_iter()
        .filter_map(|(name, set)| set.then_some(name))
        .collect()
    }
}

pub async fn update_rule(tx: &mut Tx, project_id: Uuid, rule_id: Uuid, u: &RuleUpdate) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE alert_rules SET enabled = COALESCE($3, enabled), name = COALESCE($4, name), min_level = COALESCE($5, min_level),
                environment = CASE WHEN $6 THEN $7 ELSE environment END, cooldown_secs = COALESCE($8, cooldown_secs),
                email_to = COALESCE($9, email_to), notify_recovery = COALESCE($10, notify_recovery),
                webhook_url = COALESCE($11, webhook_url), signing_secret = COALESCE($12, signing_secret),
                dep_error_rate = CASE WHEN $13 THEN $14 ELSE dep_error_rate END, dep_p95_ms = CASE WHEN $15 THEN $16 ELSE dep_p95_ms END,
                dep_min_calls = COALESCE($17, dep_min_calls), dep_window_secs = COALESCE($18, dep_window_secs),
                dep_system = CASE WHEN $19 THEN $20 ELSE dep_system END,
                min_priority = CASE WHEN $21 THEN $22 ELSE min_priority END
         WHERE project_id = $1 AND id = $2",
    )
    .bind(project_id)
    .bind(rule_id)
    .bind(u.enabled)
    .bind(u.name.as_deref())
    .bind(u.min_level.as_deref())
    .bind(u.environment.is_some())
    .bind(u.environment.as_ref().and_then(|e| e.as_deref()))
    .bind(u.cooldown_secs)
    .bind(u.email_to.as_deref())
    .bind(u.notify_recovery)
    .bind(u.webhook_url.as_deref())
    .bind(u.signing_secret.as_deref())
    .bind(u.dep_error_rate.is_some())
    .bind(u.dep_error_rate.flatten())
    .bind(u.dep_p95_ms.is_some())
    .bind(u.dep_p95_ms.flatten())
    .bind(u.dep_min_calls)
    .bind(u.dep_window_secs)
    .bind(u.dep_system.is_some())
    .bind(u.dep_system.as_ref().and_then(|s| s.as_deref()))
    .bind(u.min_priority.is_some())
    .bind(u.min_priority.as_ref().and_then(|p| p.as_deref()))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// Rules without their secrets: the webhook/Slack URL is reduced to its host (URLs embed tokens)
/// and recipient addresses keep only their first character and domain.
pub async fn list_rules(tx: &mut Tx, project_id: Uuid) -> Result<Vec<Value>> {
    rules(tx, project_id, None).await
}

/// One rule as [`list_rules`] shows it.
pub async fn get_rule(tx: &mut Tx, project_id: Uuid, rule_id: Uuid) -> Result<Option<Value>> {
    Ok(rules(tx, project_id, Some(rule_id)).await?.pop())
}

async fn rules(tx: &mut Tx, project_id: Uuid, rule_id: Option<Uuid>) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'id', r.id, 'name', r.name, 'trigger', r.trigger, 'environment', r.environment, 'min_level', r.min_level,
          'min_priority', r.min_priority, 'cooldown_secs', r.cooldown_secs, 'enabled', r.enabled, 'created_by', r.created_by, 'created_at', r.created_at,
          'channel', r.channel, 'notify_recovery', r.notify_recovery,
          'dep_error_rate', r.dep_error_rate, 'dep_p95_ms', r.dep_p95_ms, 'dep_min_calls', r.dep_min_calls,
          'dep_window_secs', r.dep_window_secs, 'dep_system', r.dep_system,
          'delivery', jsonb_build_object('digest_minutes', r.digest_minutes, 'quiet_hours', r.quiet_hours),
          'webhook_host', substring(r.webhook_url from '^[a-z]+://([^/:?#]+)'),
          'email_to', (SELECT jsonb_agg(regexp_replace(a, '^(.)[^@]*', '\1***')) FROM unnest(r.email_to) AS a),
          'deliveries', (SELECT COALESCE(jsonb_object_agg(s.state, s.n), '{}'::jsonb)
                         FROM (SELECT state, count(*) AS n FROM alert_deliveries d WHERE d.rule_id = r.id GROUP BY state) s))
        FROM alert_rules r WHERE r.project_id = $1 AND ($2::uuid IS NULL OR r.id = $2) ORDER BY r.created_at
        "#,
    )
    .bind(project_id)
    .bind(rule_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

pub async fn delete_rule(tx: &mut Tx, project_id: Uuid, rule_id: Uuid) -> Result<bool> {
    let n = sqlx::query("DELETE FROM alert_rules WHERE project_id = $1 AND id = $2").bind(project_id).bind(rule_id).execute(&mut **tx).await?.rows_affected();
    Ok(n == 1)
}

pub async fn list_deliveries(tx: &mut Tx, project_id: Uuid, rule_id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT jsonb_build_object('id', d.id, 'issue_id', d.issue_id, 'trigger', d.trigger, 'state', d.state, 'attempts', d.attempts,
                                   'response_status', d.response_status, 'last_error', d.last_error, 'created_at', d.created_at, 'sent_at', d.sent_at)
         FROM alert_deliveries d WHERE d.project_id = $1 AND d.rule_id = $2 ORDER BY d.created_at DESC LIMIT 100",
    )
    .bind(project_id)
    .bind(rule_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// `alert_deliveries.trigger` of a monitor's "recovered" message. Its payload keeps
/// `trigger: "monitor"` (the rule's trigger) and adds `recovered: true`.
pub const TRIGGER_MONITOR_RECOVERY: &str = "monitor_recovery";

/// The issue as every payload shows it: a summary, never stacks, attributes or subject ids.
const ISSUE_SUMMARY: &str = "jsonb_build_object('id', i.id, 'short_id', i.short_id, 'title', i.title, 'culprit', i.culprit, 'level', i.level,
                                             'platform', i.platform, 'state', i.state, 'provisional', i.provisional,
                                             'first_release', i.first_release, 'last_release', i.last_release,
                                             'occurrence_count', i.occurrence_count,
                                             'priority', i.priority, 'priority_summary', i.priority_summary)";

/// Creates one delivery per matching rule and queues it. The dedup key includes the rule's
/// cooldown window, so an error storm yields one message per rule/issue/window, not one per
/// event. Returns how many deliveries were queued.
///
/// The payload carries an issue summary only: no stack, no attributes, no subject ids.
pub async fn fan_out(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, trigger: &str, environment: Option<&str>) -> Result<usize> {
    fan_out_with(tx, tenant_id, project_id, issue_id, trigger, environment, None).await
}

/// [`fan_out`] with extra top-level payload fields (why a `regression` fired, in which release).
/// `detail` must be an object of summary facts: the secrecy rule of `fan_out` still holds.
pub async fn fan_out_with(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    trigger: &str,
    environment: Option<&str>,
    detail: Option<&Value>,
) -> Result<usize> {
    fan_out_inner(tx, tenant_id, project_id, issue_id, trigger, environment, detail, None, None).await
}

/// What caused an alert, for the flood caps (docs/adr/0034 §1): the event's subject and the time
/// the event was received (its hour is the window). Alerts without one count for the project now.
#[derive(Debug, Clone, Copy)]
pub struct AlertCause<'a> {
    pub subject: Option<&'a str>,
    pub received_at: DateTime<Utc>,
}

/// [`fan_out_with`] for an alert an event caused (`new_issue`, `regression`): the subject's and
/// the project's alert caps of the event's hour apply.
#[allow(clippy::too_many_arguments)]
pub async fn fan_out_for_event(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    trigger: &str,
    environment: Option<&str>,
    detail: Option<&Value>,
    cause: AlertCause<'_>,
) -> Result<usize> {
    fan_out_inner(tx, tenant_id, project_id, issue_id, trigger, environment, detail, None, Some(cause)).await
}

/// [`fan_out_with`] for ONE rule: a `dependency` rule's own thresholds decided that it fires, so
/// the other rules of the trigger are not asked.
#[allow(clippy::too_many_arguments)]
pub async fn fan_out_rule(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    rule_id: Uuid,
    trigger: &str,
    environment: Option<&str>,
    detail: Option<&Value>,
) -> Result<usize> {
    fan_out_inner(tx, tenant_id, project_id, issue_id, trigger, environment, detail, Some(rule_id), None).await
}

#[allow(clippy::too_many_arguments)]
async fn fan_out_inner(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    trigger: &str,
    environment: Option<&str>,
    detail: Option<&Value>,
    rule_id: Option<Uuid>,
    cause: Option<AlertCause<'_>>,
) -> Result<usize> {
    // The flood caps count alerts that would reach someone: a rule matches and its cooldown
    // window has no delivery for this issue yet. Only then is a unit of the caps taken; over a
    // cap nothing is queued (the hour's one `flood` alert says so).
    // A muted issue (docs/adr/0041) alerts nobody: it is left out here, before the caps are asked.
    let would_deliver: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        r#"SELECT EXISTS (
             SELECT 1 FROM alert_rules r JOIN issues i ON i.id = $2 AND i.project_id = r.project_id
             WHERE r.project_id = $1 AND r.enabled AND r.trigger = $3 AND ($5::uuid IS NULL OR r.id = $5)
               AND (r.environment IS NULL OR r.environment = $4)
               AND array_position(ARRAY['debug','info','warning','error','fatal'], i.level)
                   >= array_position(ARRAY['debug','info','warning','error','fatal'], r.min_level)
               AND (r.min_priority IS NULL OR i.priority_rank >= array_position(ARRAY['low','medium','high','urgent'], r.min_priority) - 1)
               AND {NOT_MUTED}
               AND NOT EXISTS (SELECT 1 FROM alert_deliveries d WHERE d.project_id = $1
                                 AND d.dedup_key = r.id::text || ':' || i.id::text || ':' || $3 || ':' || floor(extract(epoch FROM now()) / r.cooldown_secs)::bigint))"#,
        NOT_MUTED = noise::NOT_MUTED
    )))
    .bind(project_id)
    .bind(issue_id)
    .bind(trigger)
    .bind(environment)
    .bind(rule_id)
    .fetch_one(&mut **tx)
    .await?;
    if !would_deliver {
        return Ok(0);
    }
    let (subject, at) = cause.map_or((None, Utc::now()), |c| (c.subject, c.received_at));
    if let flood::Gate::Held(_) = flood::admit_alert(tx, tenant_id, project_id, at, subject).await? {
        return Ok(0);
    }
    let sql = format!(
        r#"
        INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload, state, held_until, hold_reason)
        SELECT gen_random_uuid(), $1, $2, r.id, i.id, $4,
               r.id::text || ':' || i.id::text || ':' || $4 || ':' || floor(extract(epoch FROM now()) / r.cooldown_secs)::bigint,
               jsonb_build_object(
                 'type', 'argus.alert', 'version', 1, 'trigger', $4::text, 'rule', jsonb_build_object('id', r.id, 'name', r.name),
                 'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                 'issue', {ISSUE_SUMMARY},
                 'environment', $5::text,
                 'text', CASE $4 WHEN 'regression' THEN 'Regression' WHEN 'monitor' THEN 'Monitor alert' WHEN 'dependency' THEN 'Dependency alert' WHEN 'priority' THEN 'Urgent issue' ELSE 'New issue' END
                         || ' in ' || p.slug || ' #' || i.short_id || ': ' || i.title)
               || COALESCE($6::jsonb, '{{}}'::jsonb),
               CASE WHEN COALESCE(hold.dg, hold.qu) IS NULL THEN 'pending' ELSE 'held' END,
               GREATEST(hold.dg, hold.qu),
               CASE WHEN hold.qu IS NOT NULL AND (hold.dg IS NULL OR hold.qu >= hold.dg) THEN 'quiet_hours' WHEN hold.dg IS NOT NULL THEN 'digest' END
        FROM alert_rules r
        JOIN issues i ON i.id = $3 AND i.project_id = r.project_id
        JOIN projects p ON p.id = r.project_id
        {HOLD_LATERAL}
        WHERE r.project_id = $2 AND r.enabled AND r.trigger = $4 AND ($7::uuid IS NULL OR r.id = $7)
          AND (r.environment IS NULL OR r.environment = $5)
          AND array_position(ARRAY['debug','info','warning','error','fatal'], i.level)
              >= array_position(ARRAY['debug','info','warning','error','fatal'], r.min_level)
          AND (r.min_priority IS NULL OR i.priority_rank >= array_position(ARRAY['low','medium','high','urgent'], r.min_priority) - 1)
          AND {NOT_MUTED}
        ON CONFLICT (project_id, dedup_key) DO NOTHING
        RETURNING id, state, held_until
        "#,
        HOLD_LATERAL = noise::HOLD_LATERAL,
        NOT_MUTED = noise::NOT_MUTED,
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(issue_id)
        .bind(trigger)
        .bind(environment)
        .bind(detail)
        .bind(rule_id)
        .fetch_all(&mut **tx)
        .await?;
    // Held by a digest window or quiet hours (docs/adr/0041): sent later in one digest message.
    let (held, now): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.get::<String, _>("state") == "held");
    noise::schedule_for_held(tx, tenant_id, &held).await?;
    Ok(enqueue_deliveries(tx, tenant_id, project_id, &now).await? + held.len())
}

/// Queues one "recovered" delivery per `monitor` rule that opted in (`notify_recovery`) AND
/// announced the incident now ending. The rule's latest incident delivery is the dedup key, so
/// there is exactly one recovery per announced incident: an incident the rule stayed silent
/// about (cooldown, filters, rule created later) gets no orphan "recovered", and a replayed
/// transition cannot announce twice.
///
/// Call after the issue was resolved, so the payload shows its final state.
pub async fn fan_out_recovery(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, environment: Option<&str>) -> Result<usize> {
    recovery_inner(tx, tenant_id, project_id, issue_id, environment, Recovery::MONITOR, None, None).await
}

/// `alert_deliveries.trigger` of a dependency rule's "recovered" message. Its payload keeps
/// `trigger: "dependency"` and adds `recovered: true`.
pub const TRIGGER_DEPENDENCY_RECOVERY: &str = "dependency_recovery";

/// [`fan_out_recovery`] for ONE `dependency` rule: its own window went back below its thresholds.
/// The same rule: only with `notify_recovery`, only after an incident delivery of that rule for
/// the issue, once per such delivery.
pub async fn fan_out_rule_recovery(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    rule_id: Uuid,
    environment: Option<&str>,
    detail: Option<&Value>,
) -> Result<usize> {
    recovery_inner(tx, tenant_id, project_id, issue_id, environment, Recovery::DEPENDENCY, Some(rule_id), detail).await
}

struct Recovery {
    rule_trigger: &'static str,
    delivery_trigger: &'static str,
    text: &'static str,
}

impl Recovery {
    const MONITOR: Recovery = Recovery { rule_trigger: "monitor", delivery_trigger: TRIGGER_MONITOR_RECOVERY, text: "Monitor recovered" };
    const DEPENDENCY: Recovery = Recovery { rule_trigger: "dependency", delivery_trigger: TRIGGER_DEPENDENCY_RECOVERY, text: "Dependency recovered" };
}

#[allow(clippy::too_many_arguments)]
async fn recovery_inner(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    environment: Option<&str>,
    kind: Recovery,
    rule_id: Option<Uuid>,
    detail: Option<&Value>,
) -> Result<usize> {
    let sql = format!(
        r#"
        INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
        SELECT gen_random_uuid(), $1, $2, r.id, i.id, $6, r.id::text || ':recovered:' || incident.id::text,
               jsonb_build_object(
                 'type', 'argus.alert', 'version', 1, 'trigger', $5::text, 'recovered', true,
                 'rule', jsonb_build_object('id', r.id, 'name', r.name),
                 'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                 'issue', {ISSUE_SUMMARY},
                 'environment', $4::text,
                 'text', $7::text || ' in ' || p.slug || ' #' || i.short_id || ': ' || i.title)
               || COALESCE($9::jsonb, '{{}}'::jsonb)
        FROM alert_rules r
        JOIN issues i ON i.id = $3 AND i.project_id = r.project_id
        JOIN projects p ON p.id = r.project_id
        JOIN LATERAL (SELECT d.id FROM alert_deliveries d
                      WHERE d.rule_id = r.id AND d.issue_id = i.id AND d.trigger = $5
                      ORDER BY d.created_at DESC, d.id DESC LIMIT 1) incident ON true
        WHERE r.project_id = $2 AND r.enabled AND r.trigger = $5 AND r.notify_recovery AND ($8::uuid IS NULL OR r.id = $8)
        ON CONFLICT (project_id, dedup_key) DO NOTHING
        RETURNING id
        "#
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(issue_id)
        .bind(environment)
        .bind(kind.rule_trigger)
        .bind(kind.delivery_trigger)
        .bind(kind.text)
        .bind(rule_id)
        .bind(detail)
        .fetch_all(&mut **tx)
        .await?;
    enqueue_deliveries(tx, tenant_id, project_id, &rows).await
}

/// `alert_deliveries.trigger` of a test message asked for from the dashboard: no issue behind it.
pub const TRIGGER_TEST: &str = "test";

/// What [`queue_test_delivery`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum TestDelivery {
    Queued(Uuid),
    /// A test message of this rule was queued in the current minute already (one per rule and minute).
    TooSoon,
    /// The rule is disabled: the worker would drop the delivery, so none is made.
    Disabled,
    Missing,
}

/// Queues a test message for one rule: an ordinary delivery (same worker path, signing, retries and
/// history) whose payload names the rule and the project only — no issue, nothing captured from an
/// application. At most one per rule and wall-clock minute (the dedup key), so a held-down button
/// cannot flood the target.
pub async fn queue_test_delivery(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, rule_id: Uuid) -> Result<TestDelivery> {
    let enabled: Option<bool> = sqlx::query_scalar("SELECT enabled FROM alert_rules WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(rule_id)
        .fetch_optional(&mut **tx)
        .await?;
    match enabled {
        None => return Ok(TestDelivery::Missing),
        Some(false) => return Ok(TestDelivery::Disabled),
        Some(true) => {}
    }
    let rows = sqlx::query(
        "INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
         SELECT gen_random_uuid(), $1, $2, r.id, NULL, $4, r.id::text || ':test:' || floor(extract(epoch FROM now()) / 60)::bigint,
                jsonb_build_object('type', 'argus.alert', 'version', 1, 'trigger', $4::text, 'test', true,
                                   'rule', jsonb_build_object('id', r.id, 'name', r.name),
                                   'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                                   'issue', NULL, 'environment', NULL,
                                   'text', 'Test message in ' || p.slug || ': alert rule ' || r.name || ' can reach this channel. No issue is affected.')
         FROM alert_rules r JOIN projects p ON p.id = r.project_id
         WHERE r.project_id = $2 AND r.id = $3
         ON CONFLICT (project_id, dedup_key) DO NOTHING
         RETURNING id",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(rule_id)
    .bind(TRIGGER_TEST)
    .fetch_all(&mut **tx)
    .await?;
    let Some(row) = rows.first() else { return Ok(TestDelivery::TooSoon) };
    let id: Uuid = row.get(0);
    enqueue_deliveries(tx, tenant_id, project_id, &rows).await?;
    Ok(TestDelivery::Queued(id))
}

/// `alert_deliveries.trigger` of the one message of an hour in which a flood cap held new issues
/// or alerts back (docs/adr/0034 §1). Like `test`, it belongs to no issue.
pub const TRIGGER_FLOOD: &str = "flood";

/// The `text` of a flood alert (after "Flood cap reached in <project>").
pub fn flood_text(detail: &Value) -> String {
    let alerts = detail["what"] == "alerts";
    let who = match (detail["subject"].as_str(), detail["top_subject"].as_str()) {
        (Some(s), _) => format!(" by the events of subject {s}"),
        (None, Some(s)) => format!("; most new issues came from subject {s}"),
        _ => String::new(),
    };
    let until: String = detail["window_end"].as_str().map_or_else(String::new, |t| t.chars().skip(11).take(5).collect());
    format!(
        ": {} {} this hour{who}. Events are still stored; no further {} until {until} UTC. `argus alarms` and Data intake show what was held.",
        detail["limit"],
        if alerts { "alerts" } else { "new issues" },
        if alerts { "alerts are sent" } else { "issues are opened" },
    )
}

/// Queues the hour's `flood` alert to every enabled rule of the project, whatever its trigger,
/// level or environment filter: whoever would have been told about the held issues and alerts is
/// told that they are held. Once per rule and window (the dedup key; the caller sends it only for
/// the first trip of the hour). Not counted against the caps.
///
/// Unlike every other payload it may name a subject (`flood.subject`, `flood.top_subject`): the
/// account whose events tripped the cap is what an operator acts on. A subject deletion cleans
/// stored payloads; a message already sent cannot be recalled (docs/security.md "Deletion").
pub async fn fan_out_flood(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, window: DateTime<Utc>, detail: &Value) -> Result<usize> {
    let rows = sqlx::query(
        "INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
         SELECT gen_random_uuid(), $1, $2, r.id, NULL, $3, r.id::text || ':flood:' || extract(epoch FROM $4::timestamptz)::bigint,
                jsonb_build_object('type', 'argus.alert', 'version', 1, 'trigger', $3::text,
                                   'rule', jsonb_build_object('id', r.id, 'name', r.name),
                                   'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                                   'issue', NULL, 'environment', NULL, 'flood', $5::jsonb,
                                   'text', 'Flood cap reached in ' || p.slug || $6::text)
         FROM alert_rules r JOIN projects p ON p.id = r.project_id
         WHERE r.project_id = $2 AND r.enabled
         ON CONFLICT (project_id, dedup_key) DO NOTHING
         RETURNING id",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(TRIGGER_FLOOD)
    .bind(window)
    .bind(detail)
    .bind(flood_text(detail))
    .fetch_all(&mut **tx)
    .await?;
    enqueue_deliveries(tx, tenant_id, project_id, &rows).await
}

/// `alert_rules.trigger` and `alert_deliveries.trigger` of "release X is live with traffic but
/// Argus cannot prove it sees its errors" (docs/adr/0038). Like `flood`, it belongs to no issue.
pub const TRIGGER_MONITORING_UNPROVEN: &str = "monitoring_unproven";

/// Queues the `monitoring_unproven` alert of one release × app to every enabled rule of that
/// trigger (environment filter applies), once per rule, release and app ever (the dedup key; the
/// caller also marks the state row). Takes one unit of the project's alert flood cap first: over
/// the cap nothing is queued and the hour's flood alert says so. `detail` holds the release, app,
/// state and the missing parts — no event data.
pub async fn fan_out_monitoring(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    environment: Option<&str>,
    app_key: &str,
    text: &str,
    detail: &Value,
) -> Result<usize> {
    let would_deliver: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM alert_rules r WHERE r.project_id = $1 AND r.enabled AND r.trigger = $2
                          AND (r.environment IS NULL OR r.environment = $3)
                          AND NOT EXISTS (SELECT 1 FROM alert_deliveries d WHERE d.project_id = $1 AND d.dedup_key = r.id::text || ':monitoring:' || $4))",
    )
    .bind(project_id)
    .bind(TRIGGER_MONITORING_UNPROVEN)
    .bind(environment)
    .bind(app_key)
    .fetch_one(&mut **tx)
    .await?;
    if !would_deliver {
        return Ok(0);
    }
    if let flood::Gate::Held(_) = flood::admit_alert(tx, tenant_id, project_id, Utc::now(), None).await? {
        return Ok(0);
    }
    let rows = sqlx::query(
        "INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
         SELECT gen_random_uuid(), $1, $2, r.id, NULL, $3, r.id::text || ':monitoring:' || $5,
                jsonb_build_object('type', 'argus.alert', 'version', 1, 'trigger', $3::text,
                                   'rule', jsonb_build_object('id', r.id, 'name', r.name),
                                   'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                                   'issue', NULL, 'environment', $4::text, 'monitoring', $6::jsonb,
                                   'text', 'Monitoring not proven in ' || p.slug || ': ' || $7::text)
         FROM alert_rules r JOIN projects p ON p.id = r.project_id
         WHERE r.project_id = $2 AND r.enabled AND r.trigger = $3 AND (r.environment IS NULL OR r.environment = $4)
         ON CONFLICT (project_id, dedup_key) DO NOTHING
         RETURNING id",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(TRIGGER_MONITORING_UNPROVEN)
    .bind(environment)
    .bind(app_key)
    .bind(detail)
    .bind(text)
    .fetch_all(&mut **tx)
    .await?;
    enqueue_deliveries(tx, tenant_id, project_id, &rows).await
}

async fn enqueue_deliveries(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, rows: &[sqlx::postgres::PgRow]) -> Result<usize> {
    for row in rows {
        let id: Uuid = row.get(0);
        jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_DELIVER_ALERT, serde_json::json!({ "delivery_id": id }), None).await?;
    }
    Ok(rows.len())
}

pub struct Delivery {
    pub channel: String,
    pub webhook_url: Option<String>,
    pub signing_secret: Option<String>,
    pub email_to: Vec<String>,
    pub payload: Value,
    pub state: String,
}

pub async fn load_delivery(tx: &mut Tx, delivery_id: Uuid) -> Result<Option<Delivery>> {
    let row = sqlx::query(
        "SELECT r.channel, r.webhook_url, r.signing_secret, COALESCE(r.email_to, '{}') AS email_to, d.payload, d.state
         FROM alert_deliveries d JOIN alert_rules r ON r.id = d.rule_id WHERE d.id = $1 AND r.enabled",
    )
    .bind(delivery_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| Delivery {
        channel: r.get("channel"),
        webhook_url: r.get("webhook_url"),
        signing_secret: r.get("signing_secret"),
        email_to: r.get("email_to"),
        payload: r.get("payload"),
        state: r.get("state"),
    }))
}

pub async fn record_attempt(tx: &mut Tx, delivery_id: Uuid, state: &str, status: Option<i32>, error: Option<&str>) -> Result<()> {
    sqlx::query(
        "UPDATE alert_deliveries SET state = $2, attempts = attempts + 1, response_status = $3, last_error = left($4, 500),
                sent_at = CASE WHEN $2 = 'sent' THEN now() ELSE sent_at END
         WHERE id = $1",
    )
    .bind(delivery_id)
    .bind(state)
    .bind(status)
    .bind(error)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

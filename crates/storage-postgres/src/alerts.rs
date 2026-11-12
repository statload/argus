//! Alert rules and the delivery outbox (RFC §19).

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx, jobs};

pub struct NewRule<'a> {
    pub name: &'a str,
    pub trigger: &'a str,
    pub environment: Option<&'a str>,
    pub min_level: &'a str,
    pub cooldown_secs: i32,
    /// `webhook` | `slack` | `email`.
    pub channel: &'a str,
    /// Target of the `webhook` and `slack` channels.
    pub webhook_url: Option<&'a str>,
    /// Only the generic webhook is signed.
    pub signing_secret: Option<&'a str>,
    /// Recipients of the `email` channel.
    pub email_to: Option<&'a [String]>,
    /// `monitor` rules only: also announce the recovery of an incident the rule announced.
    pub notify_recovery: bool,
    pub created_by: &'a str,
}

pub async fn create_rule(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, r: &NewRule<'_>) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO alert_rules (id, tenant_id, project_id, name, trigger, environment, min_level, cooldown_secs, webhook_url, signing_secret, created_by,
                                  channel, email_to, notify_recovery)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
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
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// What a rule is, which no edit can change; decides which fields an edit may touch.
pub struct RuleKind {
    pub trigger: String,
    pub channel: String,
}

/// Locks the rule for an edit, so validation and the update see the same row.
pub async fn lock_rule(tx: &mut Tx, project_id: Uuid, rule_id: Uuid) -> Result<Option<RuleKind>> {
    let row = sqlx::query("SELECT trigger, channel FROM alert_rules WHERE project_id = $1 AND id = $2 FOR UPDATE")
        .bind(project_id)
        .bind(rule_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.map(|r| RuleKind { trigger: r.get("trigger"), channel: r.get("channel") }))
}

/// An edit of a rule: `None` keeps the stored value. Values are validated by the caller; the
/// table's CHECK constraints remain the backstop.
#[derive(Debug, Default, PartialEq)]
pub struct RuleUpdate {
    pub enabled: Option<bool>,
    pub name: Option<String>,
    pub min_level: Option<String>,
    /// `Some(None)` clears the filter (any environment).
    pub environment: Option<Option<String>>,
    pub cooldown_secs: Option<i32>,
    pub email_to: Option<Vec<String>>,
    pub notify_recovery: Option<bool>,
    pub webhook_url: Option<String>,
    /// A freshly generated secret (rotation); the old one stops verifying immediately.
    pub signing_secret: Option<String>,
}

impl RuleUpdate {
    /// Names of the fields this edit sets — what the audit trail records (never the values:
    /// URLs embed tokens, recipients are personal data).
    pub fn fields(&self) -> Vec<&'static str> {
        [
            ("enabled", self.enabled.is_some()),
            ("name", self.name.is_some()),
            ("min_level", self.min_level.is_some()),
            ("environment", self.environment.is_some()),
            ("cooldown_secs", self.cooldown_secs.is_some()),
            ("email_to", self.email_to.is_some()),
            ("notify_recovery", self.notify_recovery.is_some()),
            ("webhook_url", self.webhook_url.is_some()),
            ("signing_secret", self.signing_secret.is_some()),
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
                webhook_url = COALESCE($11, webhook_url), signing_secret = COALESCE($12, signing_secret)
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
          'cooldown_secs', r.cooldown_secs, 'enabled', r.enabled, 'created_by', r.created_by, 'created_at', r.created_at,
          'channel', r.channel, 'notify_recovery', r.notify_recovery,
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
                                             'occurrence_count', i.occurrence_count)";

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
    let sql = format!(
        r#"
        INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
        SELECT gen_random_uuid(), $1, $2, r.id, i.id, $4,
               r.id::text || ':' || i.id::text || ':' || $4 || ':' || floor(extract(epoch FROM now()) / r.cooldown_secs)::bigint,
               jsonb_build_object(
                 'type', 'argus.alert', 'version', 1, 'trigger', $4::text, 'rule', jsonb_build_object('id', r.id, 'name', r.name),
                 'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                 'issue', {ISSUE_SUMMARY},
                 'environment', $5::text,
                 'text', CASE $4 WHEN 'regression' THEN 'Regression' WHEN 'monitor' THEN 'Monitor alert' ELSE 'New issue' END
                         || ' in ' || p.slug || ' #' || i.short_id || ': ' || i.title)
               || COALESCE($6::jsonb, '{{}}'::jsonb)
        FROM alert_rules r
        JOIN issues i ON i.id = $3 AND i.project_id = r.project_id
        JOIN projects p ON p.id = r.project_id
        WHERE r.project_id = $2 AND r.enabled AND r.trigger = $4
          AND (r.environment IS NULL OR r.environment = $5)
          AND array_position(ARRAY['debug','info','warning','error','fatal'], i.level)
              >= array_position(ARRAY['debug','info','warning','error','fatal'], r.min_level)
        ON CONFLICT (project_id, dedup_key) DO NOTHING
        RETURNING id
        "#
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(issue_id)
        .bind(trigger)
        .bind(environment)
        .bind(detail)
        .fetch_all(&mut **tx)
        .await?;
    enqueue_deliveries(tx, tenant_id, project_id, &rows).await
}

/// Queues one "recovered" delivery per `monitor` rule that opted in (`notify_recovery`) AND
/// announced the incident now ending. The rule's latest incident delivery is the dedup key, so
/// there is exactly one recovery per announced incident: an incident the rule stayed silent
/// about (cooldown, filters, rule created later) gets no orphan "recovered", and a replayed
/// transition cannot announce twice.
///
/// Call after the issue was resolved, so the payload shows its final state.
pub async fn fan_out_recovery(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, environment: Option<&str>) -> Result<usize> {
    let sql = format!(
        r#"
        INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
        SELECT gen_random_uuid(), $1, $2, r.id, i.id, '{TRIGGER_MONITOR_RECOVERY}', r.id::text || ':recovered:' || incident.id::text,
               jsonb_build_object(
                 'type', 'argus.alert', 'version', 1, 'trigger', 'monitor', 'recovered', true,
                 'rule', jsonb_build_object('id', r.id, 'name', r.name),
                 'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                 'issue', {ISSUE_SUMMARY},
                 'environment', $4::text,
                 'text', 'Monitor recovered in ' || p.slug || ' #' || i.short_id || ': ' || i.title)
        FROM alert_rules r
        JOIN issues i ON i.id = $3 AND i.project_id = r.project_id
        JOIN projects p ON p.id = r.project_id
        JOIN LATERAL (SELECT d.id FROM alert_deliveries d
                      WHERE d.rule_id = r.id AND d.issue_id = i.id AND d.trigger = 'monitor'
                      ORDER BY d.created_at DESC, d.id DESC LIMIT 1) incident ON true
        WHERE r.project_id = $2 AND r.enabled AND r.trigger = 'monitor' AND r.notify_recovery
        ON CONFLICT (project_id, dedup_key) DO NOTHING
        RETURNING id
        "#
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(tenant_id).bind(project_id).bind(issue_id).bind(environment).fetch_all(&mut **tx).await?;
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

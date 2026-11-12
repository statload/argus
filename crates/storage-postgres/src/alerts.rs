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
    pub webhook_url: &'a str,
    pub signing_secret: &'a str,
    pub created_by: &'a str,
}

pub async fn create_rule(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, r: &NewRule<'_>) -> Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO alert_rules (id, tenant_id, project_id, name, trigger, environment, min_level, cooldown_secs, webhook_url, signing_secret, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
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
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// Rules without their secrets: the webhook URL is reduced to its host (URLs embed tokens).
pub async fn list_rules(tx: &mut Tx, project_id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'id', r.id, 'name', r.name, 'trigger', r.trigger, 'environment', r.environment, 'min_level', r.min_level,
          'cooldown_secs', r.cooldown_secs, 'enabled', r.enabled, 'created_by', r.created_by, 'created_at', r.created_at,
          'webhook_host', substring(r.webhook_url from '^[a-z]+://([^/:?#]+)'),
          'deliveries', (SELECT COALESCE(jsonb_object_agg(s.state, s.n), '{}'::jsonb)
                         FROM (SELECT state, count(*) AS n FROM alert_deliveries d WHERE d.rule_id = r.id GROUP BY state) s))
        FROM alert_rules r WHERE r.project_id = $1 ORDER BY r.created_at
        "#,
    )
    .bind(project_id)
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

/// Creates one delivery per matching rule and queues it. The dedup key includes the rule's
/// cooldown window, so an error storm yields one message per rule/issue/window, not one per
/// event. Returns how many deliveries were queued.
///
/// The payload carries an issue summary only: no stack, no attributes, no subject ids.
pub async fn fan_out(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, trigger: &str, environment: Option<&str>) -> Result<usize> {
    let rows = sqlx::query(
        r#"
        INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
        SELECT gen_random_uuid(), $1, $2, r.id, i.id, $4,
               r.id::text || ':' || i.id::text || ':' || $4 || ':' || floor(extract(epoch FROM now()) / r.cooldown_secs)::bigint,
               jsonb_build_object(
                 'type', 'argus.alert', 'version', 1, 'trigger', $4::text, 'rule', jsonb_build_object('id', r.id, 'name', r.name),
                 'project', jsonb_build_object('id', p.id, 'slug', p.slug),
                 'issue', jsonb_build_object('id', i.id, 'short_id', i.short_id, 'title', i.title, 'culprit', i.culprit, 'level', i.level,
                                             'platform', i.platform, 'state', i.state, 'provisional', i.provisional,
                                             'first_release', i.first_release, 'last_release', i.last_release),
                 'environment', $5::text,
                 'text', CASE $4 WHEN 'regression' THEN 'Regression' ELSE 'New issue' END || ' in ' || p.slug || ' #' || i.short_id || ': ' || i.title)
        FROM alert_rules r
        JOIN issues i ON i.id = $3 AND i.project_id = r.project_id
        JOIN projects p ON p.id = r.project_id
        WHERE r.project_id = $2 AND r.enabled AND r.trigger = $4
          AND (r.environment IS NULL OR r.environment = $5)
          AND array_position(ARRAY['debug','info','warning','error','fatal'], i.level)
              >= array_position(ARRAY['debug','info','warning','error','fatal'], r.min_level)
        ON CONFLICT (project_id, dedup_key) DO NOTHING
        RETURNING id
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(issue_id)
    .bind(trigger)
    .bind(environment)
    .fetch_all(&mut **tx)
    .await?;
    for row in &rows {
        let id: Uuid = row.get(0);
        jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_DELIVER_ALERT, serde_json::json!({ "delivery_id": id }), None).await?;
    }
    Ok(rows.len())
}

pub struct Delivery {
    pub webhook_url: String,
    pub signing_secret: String,
    pub payload: Value,
    pub state: String,
}

pub async fn load_delivery(tx: &mut Tx, delivery_id: Uuid) -> Result<Option<Delivery>> {
    let row = sqlx::query(
        "SELECT r.webhook_url, r.signing_secret, d.payload, d.state FROM alert_deliveries d JOIN alert_rules r ON r.id = d.rule_id WHERE d.id = $1 AND r.enabled",
    )
    .bind(delivery_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map(|r| Delivery { webhook_url: r.get(0), signing_secret: r.get(1), payload: r.get(2), state: r.get(3) }))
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

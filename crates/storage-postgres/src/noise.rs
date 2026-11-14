//! Noise and budget controls (migration 0034, docs/adr/0041): issue mutes, per-issue sampling,
//! held alerts and their digests, the project event budget's usage, and the history of every
//! change to these controls.

use argus_domain::noise::{DIGEST_ISSUES, DeliverySpec, MuteSpec, SamplingSpec, mute_lifted};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx, jobs};

/// One job kind for everything the controls do on their own later: send the digests whose
/// window ended, lift mutes whose date passed. It re-queues itself for the next due moment.
pub const KIND_NOISE_SWEEP: &str = "noise_sweep";
/// History rows a read returns.
pub const HISTORY_LIMIT: i64 = 20;

// ---------------------------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------------------------

pub struct Change<'a> {
    pub control: &'a str,
    pub target: &'a str,
    pub actor: &'a str,
    /// `user` or `automatic`.
    pub cause: &'a str,
    pub previous: Option<&'a Value>,
    pub value: Option<&'a Value>,
    pub note: Option<&'a str>,
}

pub async fn record(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, c: &Change<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO noise_settings_history (id, tenant_id, project_id, control, target, actor, cause, previous, value, note)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(project_id)
    .bind(c.control)
    .bind(c.target)
    .bind(c.actor)
    .bind(c.cause)
    .bind(c.previous)
    .bind(c.value)
    .bind(c.note)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Newest first.
pub async fn history(tx: &mut Tx, project_id: Uuid, control: &str, target: &str) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT jsonb_build_object('at', at, 'actor', actor, 'cause', cause, 'previous', previous, 'value', value, 'note', note)
         FROM noise_settings_history WHERE project_id = $1 AND control = $2 AND target = $3 ORDER BY at DESC, id DESC LIMIT $4",
    )
    .bind(project_id)
    .bind(control)
    .bind(target)
    .bind(HISTORY_LIMIT)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Every change of the project's controls in `[from, to)`, newest first (the "Noise and budget"
/// view reads it).
pub async fn project_history(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, limit: i64) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        "SELECT jsonb_build_object('control', control, 'target', target, 'at', at, 'actor', actor, 'cause', cause, 'previous', previous, 'value', value, 'note', note)
         FROM noise_settings_history WHERE project_id = $1 AND at >= $2 AND at < $3 ORDER BY at DESC, id DESC LIMIT $4",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(limit.clamp(1, 500))
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

// ---------------------------------------------------------------------------------------------
// Mutes
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct StoredMute {
    pub spec: MuteSpec,
    pub people_at_mute: i64,
    pub muted_by: String,
    pub muted_at: DateTime<Utc>,
}

impl StoredMute {
    /// The API's `Mute` object.
    pub fn to_json(&self) -> Value {
        json!({
            "until": self.spec.until, "until_regression": self.spec.until_regression, "until_more_people": self.spec.until_more_people,
            "people_at_mute": self.people_at_mute, "reason": self.spec.reason, "muted_by": self.muted_by, "muted_at": self.muted_at,
            "lifts_when": self.spec.lifts_when(self.people_at_mute),
        })
    }

    /// The body that sets this mute again (`previous` of a change).
    pub fn body(&self) -> Value {
        serde_json::to_value(&self.spec).unwrap_or(Value::Null)
    }
}

const MUTE_COLUMNS: &str = "until, until_regression, until_more_people, people_at_mute, reason, muted_by, muted_at";

fn mute_of(r: &sqlx::postgres::PgRow) -> StoredMute {
    StoredMute {
        spec: MuteSpec {
            until: r.get("until"),
            until_regression: r.get("until_regression"),
            until_more_people: r.get("until_more_people"),
            reason: r.get("reason"),
        },
        people_at_mute: r.get("people_at_mute"),
        muted_by: r.get("muted_by"),
        muted_at: r.get("muted_at"),
    }
}

pub async fn get_mute(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<StoredMute>> {
    let sql = format!("SELECT {MUTE_COLUMNS} FROM issue_mutes WHERE project_id = $1 AND issue_id = $2");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).fetch_optional(&mut **tx).await?;
    Ok(row.as_ref().map(mute_of))
}

/// People (distinct subject ids) the issue's occurrences name: the count `until_more_people`
/// is judged by, the same one the issue detail shows.
pub async fn people(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(DISTINCT subject_id) FROM issue_occurrences WHERE project_id = $1 AND issue_id = $2")
        .bind(project_id)
        .bind(issue_id)
        .fetch_one(&mut **tx)
        .await?)
}

/// Sets (or replaces) the mute; returns the previous one.
pub async fn set_mute(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    spec: &MuteSpec,
    actor: &str,
) -> Result<(StoredMute, Option<StoredMute>)> {
    let previous = lock_mute(tx, project_id, issue_id).await?;
    let people = people(tx, project_id, issue_id).await?;
    let sql = format!(
        "INSERT INTO issue_mutes (tenant_id, project_id, issue_id, until, until_regression, until_more_people, people_at_mute, reason, muted_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (issue_id) DO UPDATE SET until = EXCLUDED.until, until_regression = EXCLUDED.until_regression,
            until_more_people = EXCLUDED.until_more_people, people_at_mute = EXCLUDED.people_at_mute, reason = EXCLUDED.reason,
            muted_by = EXCLUDED.muted_by, muted_at = now()
         RETURNING {MUTE_COLUMNS}"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(tenant_id)
        .bind(project_id)
        .bind(issue_id)
        .bind(spec.until)
        .bind(spec.until_regression)
        .bind(spec.until_more_people)
        .bind(people)
        .bind(spec.reason.as_deref())
        .bind(actor)
        .fetch_one(&mut **tx)
        .await?;
    let stored = mute_of(&row);
    if spec.until.is_some() {
        schedule_sweep(tx, tenant_id, spec.until).await?;
    }
    Ok((stored, previous))
}

async fn lock_mute(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<StoredMute>> {
    let sql = format!("SELECT {MUTE_COLUMNS} FROM issue_mutes WHERE project_id = $1 AND issue_id = $2 FOR UPDATE");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).fetch_optional(&mut **tx).await?;
    Ok(row.as_ref().map(mute_of))
}

/// Removes the mute; returns what it was.
pub async fn delete_mute(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<StoredMute>> {
    let sql = format!("DELETE FROM issue_mutes WHERE project_id = $1 AND issue_id = $2 RETURNING {MUTE_COLUMNS}");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).fetch_optional(&mut **tx).await?;
    Ok(row.as_ref().map(mute_of))
}

/// Called by the worker for every occurrence of an issue, before any alert of it is decided:
/// lifts a mute whose condition is now met (records the moment and why). Returns the reason.
pub async fn lift_if_met(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, regressed: bool) -> Result<Option<String>> {
    let Some(m) = lock_mute(tx, project_id, issue_id).await? else { return Ok(None) };
    let people_now = if m.spec.until_more_people.is_some() { people(tx, project_id, issue_id).await? } else { m.people_at_mute };
    let Some(why) = mute_lifted(&m.spec, m.people_at_mute, people_now, regressed, Utc::now()) else { return Ok(None) };
    lift(tx, tenant_id, project_id, issue_id, &m, &why).await?;
    Ok(Some(why))
}

async fn lift(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, m: &StoredMute, why: &str) -> Result<()> {
    sqlx::query("DELETE FROM issue_mutes WHERE project_id = $1 AND issue_id = $2").bind(project_id).bind(issue_id).execute(&mut **tx).await?;
    let previous = m.body();
    let note = format!("Unmuted automatically: {why}.");
    record(
        tx,
        tenant_id,
        project_id,
        &Change {
            control: "issue_mute",
            target: &issue_id.to_string(),
            actor: "system",
            cause: "automatic",
            previous: Some(&previous),
            value: None,
            note: Some(&note),
        },
    )
    .await
}

/// Lifts every mute of the tenant whose date has passed. Returns how many.
pub async fn lift_due_mutes(tx: &mut Tx, tenant_id: Uuid, now: DateTime<Utc>) -> Result<usize> {
    let sql = format!(
        "SELECT project_id, issue_id, {MUTE_COLUMNS} FROM issue_mutes WHERE tenant_id = $1 AND until <= $2 ORDER BY until LIMIT 500 FOR UPDATE SKIP LOCKED"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(tenant_id).bind(now).fetch_all(&mut **tx).await?;
    for r in &rows {
        lift(tx, tenant_id, r.get("project_id"), r.get("issue_id"), &mute_of(r), "the mute date was reached").await?;
    }
    Ok(rows.len())
}

/// The SQL condition "issue `i` is not muted now" every alert path uses.
/// A mute whose date has passed no longer holds anything back, even before the sweep lifted it.
pub const NOT_MUTED: &str = "NOT EXISTS (SELECT 1 FROM issue_mutes m WHERE m.issue_id = i.id AND (m.until IS NULL OR m.until > now()))";

// ---------------------------------------------------------------------------------------------
// Per-issue sampling
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct StoredSampling {
    pub spec: SamplingSpec,
    pub set_by: String,
    pub set_at: DateTime<Utc>,
}

impl StoredSampling {
    pub fn to_json(&self) -> Value {
        json!({ "keep_per_hour": self.spec.keep_per_hour, "set_by": self.set_by, "set_at": self.set_at })
    }
    pub fn body(&self) -> Value {
        json!({ "keep_per_hour": self.spec.keep_per_hour })
    }
}

fn sampling_of(r: &sqlx::postgres::PgRow) -> StoredSampling {
    StoredSampling { spec: SamplingSpec { keep_per_hour: r.get("keep_per_hour") }, set_by: r.get("set_by"), set_at: r.get("set_at") }
}

pub async fn get_sampling(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<StoredSampling>> {
    let row = sqlx::query("SELECT keep_per_hour, set_by, set_at FROM issue_sampling WHERE project_id = $1 AND issue_id = $2")
        .bind(project_id)
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.as_ref().map(sampling_of))
}

pub async fn set_sampling(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    issue_id: Uuid,
    spec: &SamplingSpec,
    actor: &str,
) -> Result<(StoredSampling, Option<StoredSampling>)> {
    let previous = sqlx::query("SELECT keep_per_hour, set_by, set_at FROM issue_sampling WHERE project_id = $1 AND issue_id = $2 FOR UPDATE")
        .bind(project_id)
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?
        .as_ref()
        .map(sampling_of);
    let row = sqlx::query(
        "INSERT INTO issue_sampling (tenant_id, project_id, issue_id, keep_per_hour, set_by) VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (issue_id) DO UPDATE SET keep_per_hour = EXCLUDED.keep_per_hour, set_by = EXCLUDED.set_by, set_at = now()
         RETURNING keep_per_hour, set_by, set_at",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(issue_id)
    .bind(spec.keep_per_hour)
    .bind(actor)
    .fetch_one(&mut **tx)
    .await?;
    Ok((sampling_of(&row), previous))
}

pub async fn delete_sampling(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<StoredSampling>> {
    let row = sqlx::query("DELETE FROM issue_sampling WHERE project_id = $1 AND issue_id = $2 RETURNING keep_per_hour, set_by, set_at")
        .bind(project_id)
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.as_ref().map(sampling_of))
}

/// Takes the event's place in its issue's hour: `true` = keep the full event (one of the first
/// `keep_per_hour`, or the issue is not sampled), `false` = keep the occurrence only. Under the
/// hour row's lock, so parallel worker slots never keep more than the setting.
pub async fn take_sample_slot(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, issue_id: Uuid, received_at: DateTime<Utc>) -> Result<bool> {
    let Some(keep): Option<i32> =
        sqlx::query_scalar("SELECT keep_per_hour FROM issue_sampling WHERE issue_id = $1").bind(issue_id).fetch_optional(&mut **tx).await?
    else {
        return Ok(true);
    };
    let hour: DateTime<Utc> = sqlx::query_scalar("SELECT date_trunc('hour', $1::timestamptz)").bind(received_at).fetch_one(&mut **tx).await?;
    sqlx::query("INSERT INTO issue_sampled_hours (tenant_id, project_id, issue_id, hour) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING")
        .bind(tenant_id)
        .bind(project_id)
        .bind(issue_id)
        .bind(hour)
        .execute(&mut **tx)
        .await?;
    let kept: i32 = sqlx::query_scalar("SELECT kept FROM issue_sampled_hours WHERE issue_id = $1 AND hour = $2 FOR UPDATE")
        .bind(issue_id)
        .bind(hour)
        .fetch_one(&mut **tx)
        .await?;
    let keep_it = kept < keep;
    sqlx::query("UPDATE issue_sampled_hours SET kept = kept + $3, sampled = sampled + $4 WHERE issue_id = $1 AND hour = $2")
        .bind(issue_id)
        .bind(hour)
        .bind(i32::from(keep_it))
        .bind(i64::from(!keep_it))
        .execute(&mut **tx)
        .await?;
    Ok(keep_it)
}

/// The full copy of a sampled event goes; its occurrence stays, flagged.
pub async fn drop_sampled_copy(tx: &mut Tx, project_id: Uuid, event_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE issue_occurrences SET sampled = true WHERE project_id = $1 AND event_id = $2")
        .bind(project_id)
        .bind(event_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM error_event_waits WHERE project_id = $1 AND event_id = $2").bind(project_id).bind(event_id).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM error_events WHERE project_id = $1 AND event_id = $2").bind(project_id).bind(event_id).execute(&mut **tx).await?;
    Ok(())
}

/// Sampled counts of an issue, by hour (newest first), with the people of the sampled
/// occurrences — the evidence that people counts include them.
pub async fn sampled_counts(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, limit: i64) -> Result<Value> {
    let row = sqlx::query(
        r#"
        WITH h AS (SELECT hour, kept, sampled FROM issue_sampled_hours WHERE project_id = $1 AND issue_id = $2 ORDER BY hour DESC LIMIT $3)
        SELECT jsonb_build_object(
          'sampled_events', COALESCE((SELECT sum(sampled) FROM issue_sampled_hours WHERE project_id = $1 AND issue_id = $2), 0),
          'hours', COALESCE((SELECT jsonb_agg(jsonb_build_object('hour', h.hour, 'kept', h.kept, 'sampled', h.sampled,
                     'people_sampled', (SELECT count(DISTINCT o.subject_id) FROM issue_occurrences o
                                        WHERE o.project_id = $1 AND o.issue_id = $2 AND o.sampled AND o.received_at >= h.hour AND o.received_at < h.hour + interval '1 hour'))
                     ORDER BY h.hour DESC) FROM h), '[]'::jsonb))
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(limit.clamp(1, 24 * 14))
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// Sampled events of an issue in `[from, to]` (receive time), for its coverage.
pub async fn sampled_between(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COALESCE(sum(sampled), 0)::bigint FROM issue_sampled_hours WHERE project_id = $1 AND issue_id = $2 AND hour >= date_trunc('hour', $3::timestamptz) AND hour <= $4",
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(from)
    .bind(to)
    .fetch_one(&mut **tx)
    .await?)
}

// ---------------------------------------------------------------------------------------------
// Alert delivery: digest and quiet hours
// ---------------------------------------------------------------------------------------------

pub async fn get_delivery(tx: &mut Tx, project_id: Uuid, rule_id: Uuid) -> Result<Option<DeliverySpec>> {
    let row = sqlx::query("SELECT digest_minutes, quiet_hours FROM alert_rules WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(rule_id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.map(|r| DeliverySpec {
        digest_minutes: r.get("digest_minutes"),
        quiet_hours: r.get::<Option<Value>, _>("quiet_hours").and_then(|q| serde_json::from_value(q).ok()),
    }))
}

/// Replaces the rule's delivery settings; returns the previous ones (`None`: no such rule).
pub async fn set_delivery(tx: &mut Tx, project_id: Uuid, rule_id: Uuid, spec: &DeliverySpec) -> Result<Option<DeliverySpec>> {
    let previous = sqlx::query("SELECT digest_minutes, quiet_hours FROM alert_rules WHERE project_id = $1 AND id = $2 FOR UPDATE")
        .bind(project_id)
        .bind(rule_id)
        .fetch_optional(&mut **tx)
        .await?
        .map(|r| DeliverySpec {
            digest_minutes: r.get("digest_minutes"),
            quiet_hours: r.get::<Option<Value>, _>("quiet_hours").and_then(|q| serde_json::from_value(q).ok()),
        });
    if previous.is_none() {
        return Ok(None);
    }
    let quiet = spec.quiet_hours.as_ref().map(|q| serde_json::to_value(q).unwrap_or(Value::Null));
    sqlx::query("UPDATE alert_rules SET digest_minutes = $3, quiet_hours = $4 WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(rule_id)
        .bind(spec.digest_minutes)
        .bind(quiet)
        .execute(&mut **tx)
        .await?;
    Ok(previous)
}

/// Whether the database knows this time zone (the quiet window is computed there).
pub async fn timezone_known(tx: &mut Tx, tz: &str) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)").bind(tz).fetch_one(&mut **tx).await?)
}

/// Held alerts of a rule and when the next digest goes out.
pub async fn held_summary(tx: &mut Tx, project_id: Uuid, rule_id: Uuid) -> Result<Value> {
    let row = sqlx::query(
        "SELECT jsonb_build_object('count', count(*), 'next_send_at', min(held_until)) FROM alert_deliveries WHERE project_id = $1 AND rule_id = $2 AND state = 'held'",
    )
    .bind(project_id)
    .bind(rule_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

/// SQL of the moment a new delivery of rule `r` for issue `i` is held until (`NULL`: send now),
/// and why. Digest windows are aligned to the epoch; quiet hours use the rule's time zone; an
/// `urgent` issue passes quiet hours when the rule says so.
pub const HOLD_LATERAL: &str = "CROSS JOIN LATERAL (
      SELECT CASE WHEN r.digest_minutes IS NOT NULL
                  THEN to_timestamp((floor(extract(epoch FROM now()) / (r.digest_minutes * 60)) + 1) * (r.digest_minutes * 60)) END AS dg,
             CASE WHEN r.quiet_hours IS NOT NULL AND NOT (COALESCE((r.quiet_hours ->> 'urgent_bypass')::boolean, false) AND i.priority = 'urgent')
                  THEN argus_quiet_until((r.quiet_hours ->> 'start')::time, (r.quiet_hours ->> 'end')::time, r.quiet_hours ->> 'timezone', now()) END AS qu
    ) hold";

/// Makes sure a sweep runs at `at` or earlier (one queued job per tenant and moment is enough;
/// the sweep re-queues itself for what is left).
pub async fn schedule_sweep(tx: &mut Tx, tenant_id: Uuid, at: Option<DateTime<Utc>>) -> Result<()> {
    let Some(at) = at else { return Ok(()) };
    let queued: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM jobs WHERE tenant_id = $1 AND kind = $2 AND state = 'queued' AND run_at <= $3)")
        .bind(tenant_id)
        .bind(KIND_NOISE_SWEEP)
        .bind(at)
        .fetch_one(&mut **tx)
        .await?;
    if !queued {
        jobs::enqueue(tx, tenant_id, None, KIND_NOISE_SWEEP, json!({}), Some(at)).await?;
    }
    Ok(())
}

/// After held deliveries were inserted: a sweep for the earliest of them.
pub async fn schedule_for_held(tx: &mut Tx, tenant_id: Uuid, rows: &[sqlx::postgres::PgRow]) -> Result<()> {
    let first = rows.iter().filter_map(|r| r.try_get::<Option<DateTime<Utc>>, _>("held_until").ok().flatten()).min();
    schedule_sweep(tx, tenant_id, first).await
}

/// Sends the digests whose window ended: per rule and `held_until`, one `digest` delivery with
/// the counts and the first issues; the held rows become `digested` and point at it. Returns the
/// digests queued.
pub async fn release_due_digests(tx: &mut Tx, tenant_id: Uuid, now: DateTime<Utc>) -> Result<usize> {
    let groups = sqlx::query(
        "SELECT project_id, rule_id, held_until, array_agg(id ORDER BY created_at) AS ids
         FROM (SELECT id, project_id, rule_id, held_until, created_at FROM alert_deliveries
               WHERE tenant_id = $1 AND state = 'held' AND held_until <= $2 ORDER BY held_until LIMIT 5000 FOR UPDATE SKIP LOCKED) d
         GROUP BY project_id, rule_id, held_until",
    )
    .bind(tenant_id)
    .bind(now)
    .fetch_all(&mut **tx)
    .await?;
    let mut queued = 0;
    for g in &groups {
        let (project_id, rule_id, held_until, ids): (Uuid, Uuid, DateTime<Utc>, Vec<Uuid>) =
            (g.get("project_id"), g.get("rule_id"), g.get("held_until"), g.get("ids"));
        let row = sqlx::query(
            r#"
            WITH held AS (SELECT d.id, d.trigger, d.hold_reason, d.created_at, d.payload FROM alert_deliveries d WHERE d.id = ANY($4)),
            agg AS (
              SELECT count(*) AS n,
                     (SELECT jsonb_object_agg(trigger, c) FROM (SELECT trigger, count(*) AS c FROM held GROUP BY trigger) t) AS by_trigger,
                     (SELECT jsonb_agg(x.issue ORDER BY x.created_at) FROM (SELECT payload -> 'issue' || jsonb_build_object('trigger', trigger, 'held_at', created_at) AS issue, created_at
                                                                            FROM held ORDER BY created_at LIMIT $5) x) AS issues,
                     bool_or(hold_reason = 'quiet_hours') AS quiet,
                     min(created_at) AS first_at
              FROM held)
            INSERT INTO alert_deliveries (id, tenant_id, project_id, rule_id, issue_id, trigger, dedup_key, payload)
            SELECT gen_random_uuid(), $1, $2, r.id, NULL, 'digest', r.id::text || ':digest:' || extract(epoch FROM $3::timestamptz)::bigint,
                   jsonb_build_object('type', 'argus.alert', 'version', 1, 'trigger', 'digest',
                     'rule', jsonb_build_object('id', r.id, 'name', r.name),
                     'project', jsonb_build_object('id', p.id, 'slug', p.slug), 'issue', NULL, 'environment', NULL,
                     'digest', jsonb_build_object('reason', CASE WHEN a.quiet THEN 'quiet_hours' ELSE 'digest' END, 'window_start', a.first_at, 'window_end', $3::timestamptz,
                                                  'count', a.n, 'by_trigger', a.by_trigger, 'issues', a.issues, 'issues_listed', jsonb_array_length(a.issues)),
                     'text', a.n || ' alert' || CASE WHEN a.n = 1 THEN '' ELSE 's' END || ' of rule ' || r.name || ' in ' || p.slug
                             || CASE WHEN a.quiet THEN ' held during quiet hours' ELSE ' in this digest window' END
                             || ' (' || (SELECT string_agg(k || ': ' || v, ', ' ORDER BY k) FROM jsonb_each_text(a.by_trigger) AS e(k, v)) || ')')
            FROM alert_rules r JOIN projects p ON p.id = r.project_id CROSS JOIN agg a
            WHERE r.project_id = $2 AND r.id = $6 AND a.n > 0
            ON CONFLICT (project_id, dedup_key) DO NOTHING
            RETURNING id
            "#,
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(held_until)
        .bind(&ids)
        .bind(DIGEST_ISSUES as i64)
        .bind(rule_id)
        .fetch_optional(&mut **tx)
        .await?;
        let created = row.is_some();
        let digest_id: Option<Uuid> = match row {
            Some(r) => Some(r.get(0)),
            // A digest of this rule and window exists already (a second run): attach to it.
            None => {
                sqlx::query_scalar("SELECT id FROM alert_deliveries WHERE project_id = $1 AND dedup_key = $2")
                    .bind(project_id)
                    .bind(format!("{rule_id}:digest:{}", held_until.timestamp()))
                    .fetch_optional(&mut **tx)
                    .await?
            }
        };
        sqlx::query("UPDATE alert_deliveries SET state = 'digested', digest_id = $2 WHERE id = ANY($1)").bind(&ids).bind(digest_id).execute(&mut **tx).await?;
        if let (Some(id), true) = (digest_id, created) {
            jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_DELIVER_ALERT, json!({ "delivery_id": id }), None).await?;
            queued += 1;
        }
    }
    Ok(queued)
}

/// When the next sweep is due for the tenant: the earliest held delivery or mute date.
pub async fn next_due(tx: &mut Tx, tenant_id: Uuid) -> Result<Option<DateTime<Utc>>> {
    Ok(sqlx::query_scalar(
        "SELECT LEAST((SELECT min(held_until) FROM alert_deliveries WHERE tenant_id = $1 AND state = 'held'),
                      (SELECT min(until) FROM issue_mutes WHERE tenant_id = $1 AND until IS NOT NULL))",
    )
    .bind(tenant_id)
    .fetch_one(&mut **tx)
    .await?)
}

// ---------------------------------------------------------------------------------------------
// Event budget usage
// ---------------------------------------------------------------------------------------------

/// One usage delta to persist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageDelta {
    pub project_id: Uuid,
    pub period: &'static str,
    pub period_start: DateTime<Utc>,
    pub events: i64,
}

/// Adds the deltas of one tenant in one statement (keys must not repeat).
pub async fn add_usage(tx: &mut Tx, deltas: &[UsageDelta]) -> Result<()> {
    if deltas.is_empty() {
        return Ok(());
    }
    let projects: Vec<Uuid> = deltas.iter().map(|d| d.project_id).collect();
    let periods: Vec<&str> = deltas.iter().map(|d| d.period).collect();
    let starts: Vec<DateTime<Utc>> = deltas.iter().map(|d| d.period_start).collect();
    let events: Vec<i64> = deltas.iter().map(|d| d.events).collect();
    sqlx::query(
        "INSERT INTO event_budget_usage (tenant_id, project_id, period, period_start, events)
         SELECT p.tenant_id, u.project_id, u.period, u.period_start, GREATEST(u.events, 0)
         FROM unnest($1::uuid[], $2::text[], $3::timestamptz[], $4::bigint[]) AS u(project_id, period, period_start, events)
         JOIN projects p ON p.id = u.project_id
         ON CONFLICT (project_id, period, period_start) DO UPDATE SET events = event_budget_usage.events + EXCLUDED.events",
    )
    .bind(projects)
    .bind(periods)
    .bind(starts)
    .bind(events)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn usage(tx: &mut Tx, project_id: Uuid, period: &str, period_start: DateTime<Utc>) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE((SELECT events FROM event_budget_usage WHERE project_id = $1 AND period = $2 AND period_start = $3), 0)")
        .bind(project_id)
        .bind(period)
        .bind(period_start)
        .fetch_one(&mut **tx)
        .await?)
}

/// Budget drops of the project since `from`.
pub async fn budget_drops_since(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT COALESCE(sum(count), 0)::bigint FROM ingest_drops WHERE project_id = $1 AND reason = 'budget' AND bucket >= $2")
        .bind(project_id)
        .bind(from)
        .fetch_one(&mut **tx)
        .await?)
}

/// Retention (tenant sweep): sampled-hour counts and budget usage older than `cutoff`.
pub async fn delete_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<u64> {
    let a = sqlx::query("DELETE FROM issue_sampled_hours WHERE hour < $1").bind(cutoff).execute(&mut **tx).await?.rows_affected();
    let b = sqlx::query("DELETE FROM event_budget_usage WHERE period_start < $1 - interval '31 days'").bind(cutoff).execute(&mut **tx).await?.rows_affected();
    Ok(a + b)
}

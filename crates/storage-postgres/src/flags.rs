//! Feature flag evaluations: what the worker records per event, and the counts the flag
//! correlation is computed from (docs/adr/0015, migration 0016).
//!
//! Write side, one call per error / crash / session event, inside the job's transaction:
//! * the occurrence's evaluations, keyed by event (joined to `issue_occurrences` on read);
//! * the session's exposure: each (flag, variant) a session reports is counted once, in the
//!   bucket of the day it was first seen. `session_flags` is the dedup, so a job that runs twice,
//!   or an event that is reprocessed, adds nothing.
//!
//! Read side: bounded by the issue's occurrences and by the rollup, never by `events`.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Map, Value};
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::{Result, Tx};

/// Pairs remembered per session, and variants per flag within it. A session that changes a flag
/// more often than this is not flagging, it is streaming values.
pub const MAX_SESSION_PAIRS: usize = 256;
pub const MAX_SESSION_VARIANTS_PER_FLAG: usize = 8;
/// Newest occurrences of an issue that are aggregated per query.
pub const MAX_OCCURRENCES: i64 = 50_000;
/// Environment + release scopes of an issue whose exposure is summed.
pub const MAX_SCOPES: i64 = 50;
/// Exposure rows read per query.
pub const MAX_EXPOSURE_ROWS: i64 = 5_000;

/// What `observe_event` did, for tests and logs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Observed {
    /// The occurrence's evaluations were stored.
    pub occurrence: bool,
    /// (flag, variant) pairs this event added to its session.
    pub new_pairs: usize,
    /// The session became one that declared its flags with this event.
    pub declared_now: bool,
}

/// Records the flag evaluations of one stored event. A no-op for events without `flags`.
/// `received_at` routes to the event's partition.
pub async fn observe_event(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, event_id: Uuid, received_at: DateTime<Utc>) -> Result<Observed> {
    let mut out = Observed::default();
    let Some(row) = sqlx::query(
        "SELECT kind, session_id, release, environment, payload -> 'flags' AS flags
         FROM events WHERE received_at = $3 AND project_id = $1 AND event_id = $2 AND jsonb_typeof(payload -> 'flags') = 'object'",
    )
    .bind(project_id)
    .bind(event_id)
    .bind(received_at)
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(out);
    };
    let flags: Value = row.get("flags");
    let pairs = argus_domain::wire::flag_variants(flags.as_object().unwrap_or(&Map::new()));
    if pairs.is_empty() {
        return Ok(out);
    }
    let kind: String = row.get("kind");
    let session_id: Option<Uuid> = row.get("session_id");

    if kind == "error" || kind == "crash" {
        let as_text: Map<String, Value> = pairs.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
        // Only for an event that counts as an occurrence: an observation (an exit record that is
        // not a crash) has no row in the ledger and gets none here.
        out.occurrence = sqlx::query(
            "INSERT INTO occurrence_flags (tenant_id, project_id, event_id, flags)
             SELECT $1, $2, $3, $4 WHERE EXISTS (SELECT 1 FROM issue_occurrences WHERE project_id = $2 AND event_id = $3)
             ON CONFLICT (project_id, event_id) DO UPDATE SET flags = EXCLUDED.flags",
        )
        .bind(tenant_id)
        .bind(project_id)
        .bind(event_id)
        .bind(Value::Object(as_text))
        .execute(&mut **tx)
        .await?
        .rows_affected()
            > 0;
    }

    let Some(session_id) = session_id else { return Ok(out) };
    let release: Option<String> = row.get("release");
    let environment: Option<String> = row.get("environment");
    // The session summary is written by the timeline rollup just before this; without it (the
    // event's partition is gone, the session was deleted) there is nothing to attach exposure to.
    sqlx::query(
        "INSERT INTO session_flags (tenant_id, project_id, session_id, environment, release, first_seen_at, updated_at)
         SELECT $1, $2, $3, $4, $5, $6, $6 WHERE EXISTS (SELECT 1 FROM sessions WHERE project_id = $2 AND session_id = $3)
         ON CONFLICT (project_id, session_id) DO NOTHING",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(session_id)
    .bind(environment.as_deref().unwrap_or(""))
    .bind(release.as_deref().unwrap_or(""))
    .bind(received_at)
    .execute(&mut **tx)
    .await?;
    // Row lock: two events of one session processed at once must not both count the same pair.
    let Some(session) = sqlx::query("SELECT flags, declared, environment, release FROM session_flags WHERE project_id = $1 AND session_id = $2 FOR UPDATE")
        .bind(project_id)
        .bind(session_id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(out);
    };
    let stored: Value = session.get("flags");
    let mut known: BTreeMap<String, Vec<String>> = serde_json::from_value(stored).unwrap_or_default();
    let was_declared: bool = session.get("declared");
    let declared = was_declared || kind == "session";
    out.declared_now = declared && !was_declared;

    let mut total: usize = known.values().map(Vec::len).sum();
    let mut added: Vec<(String, String)> = Vec::new();
    for (key, variant) in pairs {
        if total >= MAX_SESSION_PAIRS {
            break;
        }
        let variants = known.entry(key.clone()).or_default();
        if variants.contains(&variant) || variants.len() >= MAX_SESSION_VARIANTS_PER_FLAG {
            continue;
        }
        variants.push(variant.clone());
        added.push((key, variant));
        total += 1;
    }
    known.retain(|_, v| !v.is_empty());
    out.new_pairs = added.len();
    if added.is_empty() && !out.declared_now {
        return Ok(out);
    }

    // (flag, variant) → (sessions, sessions_declared) to add. A pair counted while the session
    // had not declared yet gains its declared count now.
    let mut increments: BTreeMap<(String, String), (i64, i64)> = BTreeMap::new();
    for pair in &added {
        increments.insert(pair.clone(), (1, i64::from(declared)));
    }
    if out.declared_now {
        for (key, variants) in &known {
            for variant in variants {
                increments.entry((key.clone(), variant.clone())).or_insert((0, 1));
            }
        }
    }
    let day: NaiveDate = received_at.date_naive();
    let (mut keys, mut variants, mut sessions, mut declared_counts) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    // BTreeMap order: concurrent transactions lock the rollup rows in the same order.
    for ((key, variant), (s, d)) in increments {
        keys.push(key);
        variants.push(variant);
        sessions.push(s);
        declared_counts.push(d);
    }
    sqlx::query(
        "INSERT INTO flag_exposure AS e (tenant_id, project_id, environment, release, day, flag_key, variant, sessions, sessions_declared)
         SELECT $1, $2, $3, $4, $5, k, v, s, d FROM unnest($6::text[], $7::text[], $8::bigint[], $9::bigint[]) AS t(k, v, s, d)
         ON CONFLICT (project_id, environment, release, flag_key, variant, day)
         DO UPDATE SET sessions = e.sessions + EXCLUDED.sessions, sessions_declared = e.sessions_declared + EXCLUDED.sessions_declared",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(session.get::<String, _>("environment"))
    .bind(session.get::<String, _>("release"))
    .bind(day)
    .bind(&keys)
    .bind(&variants)
    .bind(&sessions)
    .bind(&declared_counts)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE session_flags SET flags = $3, declared = $4, updated_at = $5 WHERE project_id = $1 AND session_id = $2")
        .bind(project_id)
        .bind(session_id)
        .bind(serde_json::to_value(&known)?)
        .bind(declared)
        .bind(received_at)
        .execute(&mut **tx)
        .await?;
    Ok(out)
}

/// One (flag, variant) among an issue's occurrences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AffectedPair {
    pub key: String,
    pub variant: String,
    pub occurrences: i64,
    /// Distinct sessions with an occurrence under this variant.
    pub sessions: i64,
    /// Of those, sessions that declared their flags in a session event.
    pub sessions_declared: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueFlags {
    pub occurrences: i64,
    pub occurrences_with_flags: i64,
    pub occurrences_without_session: i64,
    pub sessions: i64,
    pub sessions_with_flags: i64,
    pub sessions_declared: i64,
    /// More occurrences in the window than were aggregated.
    pub truncated: bool,
    /// Environment + release of the aggregated occurrences ('' = not sent).
    pub scopes: Vec<(String, String)>,
    pub pairs: Vec<AffectedPair>,
}

/// The flag evaluations among an issue's occurrences in a window (client `occurred_at`),
/// optionally of one release. Joins the occurrence ledger, so the issue is whatever the
/// occurrences are assigned to now.
pub async fn issue_flags(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, release: Option<&str>, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<IssueFlags> {
    const OCC: &str = r#"
        WITH occ AS (
          SELECT o.event_id, o.session_id, COALESCE(o.environment, '') AS environment, COALESCE(o.release, '') AS release
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.issue_id = $2 AND o.occurred_at >= $3 AND o.occurred_at <= $4
            AND ($5::text IS NULL OR o.release = $5)
          ORDER BY o.occurred_at DESC LIMIT $6
        ), j AS (
          SELECT occ.session_id, occ.environment, occ.release, f.flags, COALESCE(s.declared, false) AS declared
          FROM occ
          LEFT JOIN occurrence_flags f ON f.project_id = $1 AND f.event_id = occ.event_id
          LEFT JOIN session_flags s ON s.project_id = $1 AND s.session_id = occ.session_id
        )"#;
    let totals = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{OCC}
        SELECT count(*) AS occurrences,
               count(*) FILTER (WHERE flags IS NOT NULL) AS with_flags,
               count(*) FILTER (WHERE session_id IS NULL) AS without_session,
               count(DISTINCT session_id) AS sessions,
               count(DISTINCT session_id) FILTER (WHERE flags IS NOT NULL) AS sessions_with_flags,
               count(DISTINCT session_id) FILTER (WHERE flags IS NOT NULL AND declared) AS sessions_declared,
               (SELECT COALESCE(jsonb_agg(DISTINCT jsonb_build_array(environment, release)), '[]'::jsonb) FROM (SELECT environment, release FROM j LIMIT 100000) x) AS scopes
        FROM j"
    )))
    .bind(project_id)
    .bind(issue_id)
    .bind(from)
    .bind(to)
    .bind(release)
    .bind(MAX_OCCURRENCES + 1)
    .fetch_one(&mut **tx)
    .await?;
    let mut out = IssueFlags {
        occurrences: totals.get("occurrences"),
        occurrences_with_flags: totals.get("with_flags"),
        occurrences_without_session: totals.get("without_session"),
        sessions: totals.get("sessions"),
        sessions_with_flags: totals.get("sessions_with_flags"),
        sessions_declared: totals.get("sessions_declared"),
        ..Default::default()
    };
    out.truncated = out.occurrences > MAX_OCCURRENCES;
    let scopes: Value = totals.get("scopes");
    out.scopes = scopes
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s.get(0)?.as_str()?.to_string(), s.get(1)?.as_str()?.to_string())))
        .take(MAX_SCOPES as usize)
        .collect();
    if out.occurrences_with_flags == 0 {
        return Ok(out);
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{OCC}
        SELECT kv.key, kv.value AS variant, count(*) AS occurrences, count(DISTINCT j.session_id) AS sessions,
               count(DISTINCT j.session_id) FILTER (WHERE j.declared) AS sessions_declared
        FROM j CROSS JOIN LATERAL jsonb_each_text(j.flags) AS kv
        WHERE j.flags IS NOT NULL
        GROUP BY kv.key, kv.value
        ORDER BY count(*) DESC, kv.key, kv.value
        LIMIT 2000"
    )))
    .bind(project_id)
    .bind(issue_id)
    .bind(from)
    .bind(to)
    .bind(release)
    .bind(MAX_OCCURRENCES)
    .fetch_all(&mut **tx)
    .await?;
    out.pairs = rows
        .iter()
        .map(|r| AffectedPair {
            key: r.get("key"),
            variant: r.get("variant"),
            occurrences: r.get("occurrences"),
            sessions: r.get("sessions"),
            sessions_declared: r.get("sessions_declared"),
        })
        .collect();
    Ok(out)
}

/// Affected sessions that declared their flags, per (flag, variant, UTC day of the occurrence)
/// — the strata of a day-by-day comparison (docs/adr/0030). A session affected on two days is
/// counted on each.
pub async fn affected_by_day(
    tx: &mut Tx,
    project_id: Uuid,
    issue_id: Uuid,
    release: Option<&str>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<(String, String, NaiveDate, i64)>> {
    let rows = sqlx::query(
        r#"
        WITH occ AS (
          SELECT o.event_id, o.session_id, (o.occurred_at AT TIME ZONE 'UTC')::date AS day
          FROM issue_occurrences o
          WHERE o.project_id = $1 AND o.issue_id = $2 AND o.occurred_at >= $3 AND o.occurred_at <= $4
            AND ($5::text IS NULL OR o.release = $5)
          ORDER BY o.occurred_at DESC LIMIT $6
        )
        SELECT kv.key, kv.value AS variant, occ.day, count(DISTINCT occ.session_id) AS sessions
        FROM occ
        JOIN occurrence_flags f ON f.project_id = $1 AND f.event_id = occ.event_id
        JOIN session_flags s ON s.project_id = $1 AND s.session_id = occ.session_id AND s.declared
        CROSS JOIN LATERAL jsonb_each_text(f.flags) AS kv
        GROUP BY kv.key, kv.value, occ.day
        LIMIT 20000
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .bind(from)
    .bind(to)
    .bind(release)
    .bind(MAX_OCCURRENCES)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get("key"), r.get("variant"), r.get("day"), r.get("sessions"))).collect())
}

/// Declared sessions per (flag, variant, day) in the given scopes and days.
pub async fn exposure_by_day(
    tx: &mut Tx,
    project_id: Uuid,
    scopes: &[(String, String)],
    keys: &[String],
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<(String, String, NaiveDate, i64)>> {
    if scopes.is_empty() || keys.is_empty() {
        return Ok(Vec::new());
    }
    let (environments, releases): (Vec<&str>, Vec<&str>) = scopes.iter().map(|(e, r)| (e.as_str(), r.as_str())).unzip();
    let rows = sqlx::query(
        "SELECT flag_key, variant, day, sum(sessions_declared)::bigint AS declared
         FROM flag_exposure
         WHERE project_id = $1 AND day >= $2 AND day <= $3 AND flag_key = ANY($4)
           AND (environment, release) IN (SELECT e, r FROM unnest($5::text[], $6::text[]) AS s(e, r))
         GROUP BY flag_key, variant, day
         LIMIT $7",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(keys)
    .bind(&environments)
    .bind(&releases)
    .bind(MAX_EXPOSURE_ROWS * 31)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get("flag_key"), r.get("variant"), r.get("day"), r.get("declared"))).collect())
}

/// Sessions per (flag, variant) in the given scopes and days: `(key, variant, sessions, sessions_declared)`.
pub async fn exposure(
    tx: &mut Tx,
    project_id: Uuid,
    scopes: &[(String, String)],
    keys: &[String],
    from: NaiveDate,
    to: NaiveDate,
) -> Result<Vec<(String, String, i64, i64)>> {
    if scopes.is_empty() || keys.is_empty() {
        return Ok(Vec::new());
    }
    let (environments, releases): (Vec<&str>, Vec<&str>) = scopes.iter().map(|(e, r)| (e.as_str(), r.as_str())).unzip();
    let rows = sqlx::query(
        "SELECT flag_key, variant, sum(sessions)::bigint AS sessions, sum(sessions_declared)::bigint AS sessions_declared
         FROM flag_exposure
         WHERE project_id = $1 AND day >= $2 AND day <= $3 AND flag_key = ANY($4)
           AND (environment, release) IN (SELECT e, r FROM unnest($5::text[], $6::text[]) AS s(e, r))
         GROUP BY flag_key, variant
         ORDER BY sum(sessions) DESC, flag_key, variant
         LIMIT $7",
    )
    .bind(project_id)
    .bind(from)
    .bind(to)
    .bind(keys)
    .bind(&environments)
    .bind(&releases)
    .bind(MAX_EXPOSURE_ROWS)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| (r.get("flag_key"), r.get("variant"), r.get("sessions"), r.get("sessions_declared"))).collect())
}

/// Retention: exposure buckets and session rows older than the session aggregate.
pub async fn delete_before(tx: &mut Tx, cutoff: DateTime<Utc>) -> Result<()> {
    sqlx::query("DELETE FROM flag_exposure WHERE day < $1").bind(cutoff.date_naive()).execute(&mut **tx).await?;
    sqlx::query("DELETE FROM session_flags WHERE updated_at < $1").bind(cutoff).execute(&mut **tx).await?;
    Ok(())
}

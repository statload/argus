//! Read side of outcome expectations: the outcomes page, one expectation, the outcome of an
//! issue. Counters come from `outcome_buckets` (per hour of the expectation's receipt); examples
//! and the slowest fulfilments from `outcome_instances` (kept 30 days).

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::{Result, Tx};

/// Rates of one set of counters: shares of the settled instances (`unknown` is not settled: it
/// is no judgement), and of everything judged for `unknown` itself.
pub fn rates(c: &Value) -> Value {
    let n = |k: &str| c[k].as_i64().unwrap_or(0);
    let settled = n("met") + n("late") + n("unmet") + n("wrong");
    let judged = settled + n("unknown");
    let share = |x: i64, of: i64| (of > 0).then(|| x as f64 / of as f64);
    json!({
        "settled": settled,
        "judged": judged,
        "met": share(n("met"), settled),
        "late": share(n("late"), settled),
        "unmet": share(n("unmet"), settled),
        "wrong": share(n("wrong"), settled),
        "failure": share(n("unmet") + n("wrong"), settled),
        "unknown": share(n("unknown"), judged),
    })
}

const SUMS: &str = "COALESCE(sum(expected), 0)::bigint AS expected, COALESCE(sum(met), 0)::bigint AS met, COALESCE(sum(late), 0)::bigint AS late,
                    COALESCE(sum(unmet), 0)::bigint AS unmet, COALESCE(sum(wrong), 0)::bigint AS wrong, COALESCE(sum(unknown), 0)::bigint AS unknown,
                    COALESCE(sum(duplicates), 0)::bigint AS duplicates, COALESCE(sum(fulfil_ms_sum), 0)::double precision AS fulfil_ms_sum,
                    COALESCE(max(fulfil_ms_max), 0)::double precision AS fulfil_ms_max";

fn counts(r: &sqlx::postgres::PgRow) -> Value {
    let g = |k: &str| r.get::<i64, _>(k);
    let fulfilled = g("met") + g("late");
    let mut c = json!({ "expected": g("expected"), "met": g("met"), "late": g("late"), "unmet": g("unmet"), "wrong": g("wrong"),
                        "unknown": g("unknown"), "duplicates": g("duplicates"),
                        "fulfil_ms": { "mean": (fulfilled > 0).then(|| r.get::<f64, _>("fulfil_ms_sum") / fulfilled as f64),
                                       "max": (fulfilled > 0).then(|| r.get::<f64, _>("fulfil_ms_max")) } });
    c["rates"] = rates(&c);
    c
}

/// Every expectation of the project with its counters in `[from, to)`.
pub async fn list(tx: &mut Tx, project_id: Uuid, from: DateTime<Utc>, to: DateTime<Utc>, environment: Option<&str>) -> Result<Vec<Value>> {
    let defs = sqlx::query(
        "SELECT name, source, rule, enabled, critical, store_keys, fulfilled_by, untracked, first_seen_at, last_seen_at
         FROM outcome_expectations WHERE project_id = $1 ORDER BY critical DESC, name",
    )
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    let sql = format!(
        "SELECT name, {SUMS} FROM outcome_buckets WHERE project_id = $1 AND bucket_at >= $2 AND bucket_at < $3 AND ($4::text IS NULL OR environment = $4)
         GROUP BY name"
    );
    let sums = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(from).bind(to).bind(environment).fetch_all(&mut **tx).await?;
    let open = sqlx::query(
        "SELECT name, count(*) FILTER (WHERE verdict = 'pending')::bigint AS pending, count(*) FILTER (WHERE verdict = 'orphan')::bigint AS orphans,
                count(*) FILTER (WHERE verdict = 'pending' AND deadline_at < now())::bigint AS overdue
         FROM outcome_instances WHERE project_id = $1 AND verdict IN ('pending', 'orphan') AND ($2::text IS NULL OR environment = $2) GROUP BY name",
    )
    .bind(project_id)
    .bind(environment)
    .fetch_all(&mut **tx)
    .await?;
    let issues = sqlx::query(
        "SELECT o.name, o.mode, o.environment, i.id, i.short_id, i.state, i.priority FROM outcome_issues o JOIN issues i ON i.id = o.issue_id
         WHERE o.project_id = $1 AND ($2::text IS NULL OR o.environment = $2) ORDER BY i.last_seen_at DESC",
    )
    .bind(project_id)
    .bind(environment)
    .fetch_all(&mut **tx)
    .await?;
    let zero =
        || json!({ "expected": 0, "met": 0, "late": 0, "unmet": 0, "wrong": 0, "unknown": 0, "duplicates": 0, "fulfil_ms": { "mean": null, "max": null } });
    Ok(defs
        .iter()
        .map(|d| {
            let name: String = d.get("name");
            let mut c = sums.iter().find(|s| s.get::<String, _>("name") == name).map(counts).unwrap_or_else(|| {
                let mut z = zero();
                z["rates"] = rates(&z);
                z
            });
            let o = open.iter().find(|s| s.get::<String, _>("name") == name);
            c["pending"] = json!(o.map_or(0, |o| o.get::<i64, _>("pending")));
            c["overdue_settling"] = json!(o.map_or(0, |o| o.get::<i64, _>("overdue")));
            c["fulfilments_waiting_for_expectation"] = json!(o.map_or(0, |o| o.get::<i64, _>("orphans")));
            let failures = c["unmet"].as_i64().unwrap_or(0) + c["wrong"].as_i64().unwrap_or(0);
            let health = if !d.get::<bool, _>("enabled") {
                "disabled"
            } else if failures > 0 {
                "failing"
            } else if c["unknown"].as_i64().unwrap_or(0) > 0 {
                "unknown"
            } else if c["rates"]["settled"].as_i64().unwrap_or(0) > 0 {
                "ok"
            } else {
                "no_data"
            };
            json!({
                "name": name,
                "source": d.get::<String, _>("source"),
                "rule": d.get::<Option<Value>, _>("rule"),
                "enabled": d.get::<bool, _>("enabled"),
                "critical": d.get::<bool, _>("critical"),
                "store_keys": d.get::<bool, _>("store_keys"),
                "fulfilled_by": d.get::<Value, _>("fulfilled_by"),
                "untracked_events": d.get::<i64, _>("untracked"),
                "first_seen_at": d.get::<DateTime<Utc>, _>("first_seen_at"),
                "last_seen_at": d.get::<DateTime<Utc>, _>("last_seen_at"),
                "health": health,
                "counts": c,
                "issues": issues.iter().filter(|i| i.get::<String, _>("name") == name).map(|i| json!({
                    "issue_id": i.get::<Uuid, _>("id"), "short_id": i.get::<i64, _>("short_id"), "mode": i.get::<String, _>("mode"),
                    "environment": Some(i.get::<String, _>("environment")).filter(|e| !e.is_empty()), "state": i.get::<String, _>("state"),
                    "priority": i.get::<Option<String>, _>("priority"),
                })).collect::<Vec<_>>(),
            })
        })
        .collect())
}

fn instance_json(r: &sqlx::postgres::PgRow) -> Value {
    let expected: Option<DateTime<Utc>> = r.get("expected_at");
    let fulfilled: Option<DateTime<Utc>> = r.get("fulfilled_at");
    let deadline: Option<DateTime<Utc>> = r.get("deadline_at");
    let within: Option<i64> = r.get("within_ms");
    // A fulfilment that came first (out of order) took no time.
    let took = expected.zip(fulfilled).map(|(e, f)| (f - e).num_milliseconds().max(0));
    json!({
        "verdict": r.get::<String, _>("verdict"),
        "first_verdict": r.get::<Option<String>, _>("first_verdict"),
        "revised_at": r.get::<Option<DateTime<Utc>>, _>("revised_at"),
        // The key only when the app opted in; otherwise a short prefix of its digest.
        "key": r.get::<Option<String>, _>("key_text"),
        "key_digest": r.get::<String, _>("key_digest").chars().take(12).collect::<String>(),
        "environment": Some(r.get::<String, _>("environment")).filter(|e| !e.is_empty()),
        "release": Some(r.get::<String, _>("release")).filter(|e| !e.is_empty()),
        "platform": Some(r.get::<String, _>("platform")).filter(|e| !e.is_empty()),
        "critical": r.get::<bool, _>("critical"),
        "expected_at": expected,
        "deadline_at": deadline,
        "within_ms": within,
        "fulfilled_at": fulfilled,
        "fulfil_ms": took,
        "share_of_deadline": took.zip(within).filter(|(_, w)| *w > 0).map(|(t, w)| t as f64 / w as f64),
        "fulfil_release": r.get::<Option<String>, _>("fulfil_release"),
        "fulfil_route": r.get::<Option<String>, _>("fulfil_route"),
        "check": r.get::<Option<Value>, _>("result_check"),
        "duplicates": r.get::<i32, _>("duplicates"),
        "conflicting_fulfilments": r.get::<i32, _>("conflicting"),
        "judged_at": r.get::<Option<DateTime<Utc>>, _>("judged_at"),
        "path": r.get::<Option<Value>, _>("path"),
        "loss": r.get::<Option<Value>, _>("loss"),
        "subject_id": r.get::<Option<String>, _>("subject_id"),
        "session_id": r.get::<Option<Uuid>, _>("session_id"),
        "trace_id": r.get::<Option<String>, _>("trace_id"),
        "operation_id": r.get::<Option<Uuid>, _>("operation_id"),
        "expect_event_id": r.get::<Option<Uuid>, _>("expect_event_id"),
        "issue_id": r.get::<Option<Uuid>, _>("issue_id"),
    })
}

const INSTANCE: &str =
    "verdict, first_verdict, revised_at, key_text, key_digest, environment, release, platform, critical, expected_at, deadline_at, within_ms,
                        fulfilled_at, fulfil_release, fulfil_route, result_check, duplicates, conflicting, judged_at, path, loss, subject_id, session_id,
                        trace_id, operation_id, expect_event_id, issue_id";

/// One expectation: counters, hourly (≤ 72 h) or daily series, per release, the slowest
/// fulfilments against their deadline, recent failures and unknowns with their path.
pub async fn detail(
    tx: &mut Tx,
    project_id: Uuid,
    name: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    environment: Option<&str>,
    limit: i64,
) -> Result<Option<Value>> {
    let Some(list) = list(tx, project_id, from, to, environment).await?.into_iter().find(|e| e["name"] == name) else { return Ok(None) };
    let daily = (to - from).num_hours() > 72;
    let trunc = if daily { "day" } else { "hour" };
    let sql = format!(
        "SELECT date_trunc('{trunc}', bucket_at) AS at, {SUMS} FROM outcome_buckets
         WHERE project_id = $1 AND name = $2 AND bucket_at >= $3 AND bucket_at < $4 AND ($5::text IS NULL OR environment = $5) GROUP BY 1 ORDER BY 1"
    );
    let series: Vec<Value> = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(name)
        .bind(from)
        .bind(to)
        .bind(environment)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|r| {
            let mut c = counts(r);
            c["at"] = json!(r.get::<DateTime<Utc>, _>("at"));
            c
        })
        .collect();
    let sql = format!(
        "SELECT release, environment, platform, min(bucket_at) AS first_at, {SUMS} FROM outcome_buckets
         WHERE project_id = $1 AND name = $2 AND bucket_at >= $3 AND bucket_at < $4 AND ($5::text IS NULL OR environment = $5)
         GROUP BY release, environment, platform ORDER BY min(bucket_at) DESC LIMIT 20"
    );
    let releases: Vec<Value> = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(name)
        .bind(from)
        .bind(to)
        .bind(environment)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|r| {
            let mut c = counts(r);
            c["release"] = json!(Some(r.get::<String, _>("release")).filter(|e| !e.is_empty()));
            c["environment"] = json!(Some(r.get::<String, _>("environment")).filter(|e| !e.is_empty()));
            c["platform"] = json!(Some(r.get::<String, _>("platform")).filter(|e| !e.is_empty()));
            c
        })
        .collect();
    // The release-health verdicts of the signal, per release scope.
    let verdicts: Vec<Value> = sqlx::query(
        "SELECT release, environment, platform, verdict, updated_at FROM release_signals
         WHERE project_id = $1 AND signal = 'outcome_unmet' AND key = $2 ORDER BY updated_at DESC LIMIT 20",
    )
    .bind(project_id)
    .bind(name)
    .fetch_all(&mut **tx)
    .await
    .unwrap_or_default()
    .iter()
    .map(|r| {
        json!({ "release": r.get::<String, _>("release"), "environment": Some(r.get::<String, _>("environment")).filter(|e| !e.is_empty()),
                "platform": Some(r.get::<String, _>("platform")).filter(|e| !e.is_empty()), "verdict": r.get::<String, _>("verdict") })
    })
    .collect();
    let sql = format!(
        "SELECT {INSTANCE} FROM outcome_instances
         WHERE project_id = $1 AND name = $2 AND verdict IN ('met', 'late') AND expected_at >= $3 AND expected_at < $4 AND ($5::text IS NULL OR environment = $5)
           AND within_ms > 0
         ORDER BY (extract(epoch FROM fulfilled_at - expected_at) * 1000 / within_ms) DESC LIMIT 10"
    );
    let slowest: Vec<Value> = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(name)
        .bind(from)
        .bind(to)
        .bind(environment)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(instance_json)
        .collect();
    let sql = format!(
        "SELECT {INSTANCE} FROM outcome_instances
         WHERE project_id = $1 AND name = $2 AND (verdict IN ('unmet', 'wrong', 'unknown') OR first_verdict IN ('unmet', 'unknown'))
           AND expected_at >= $3 AND expected_at < $4 AND ($5::text IS NULL OR environment = $5)
         ORDER BY expected_at DESC LIMIT $6"
    );
    let recent: Vec<Value> = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(name)
        .bind(from)
        .bind(to)
        .bind(environment)
        .bind(limit)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(instance_json)
        .collect();
    let paths: Vec<Value> = sqlx::query(
        "SELECT path ->> 'kind' AS kind, count(*)::bigint AS n FROM outcome_instances
         WHERE project_id = $1 AND name = $2 AND first_verdict = 'unmet' AND expected_at >= $3 AND expected_at < $4 AND ($5::text IS NULL OR environment = $5)
         GROUP BY 1 ORDER BY 2 DESC",
    )
    .bind(project_id)
    .bind(name)
    .bind(from)
    .bind(to)
    .bind(environment)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| json!({ "kind": r.get::<Option<String>, _>("kind"), "count": r.get::<i64, _>("n") }))
    .collect();
    let mut out = list;
    out["series"] = json!(series);
    out["series_unit"] = json!(trunc);
    out["releases"] = json!(releases);
    out["release_health"] = json!(verdicts);
    out["slowest"] = json!(slowest);
    out["recent_failures"] = json!(recent);
    out["unmet_paths"] = json!(paths);
    Ok(Some(out))
}

/// The outcome of an outcome issue: which expectation and mode, its instances with the path
/// that happened, how many of the unmet ones arrived late after all.
pub async fn of_issue(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, limit: i64) -> Result<Option<Value>> {
    let Some(o) = sqlx::query("SELECT name, mode, environment, alerted_at FROM outcome_issues WHERE project_id = $1 AND issue_id = $2")
        .bind(project_id)
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    let name: String = o.get("name");
    let def = sqlx::query("SELECT source, rule, critical, fulfilled_by FROM outcome_expectations WHERE project_id = $1 AND name = $2")
        .bind(project_id)
        .bind(&name)
        .fetch_optional(&mut **tx)
        .await?;
    let totals = sqlx::query(
        "SELECT count(*)::bigint AS n, count(*) FILTER (WHERE verdict = 'late')::bigint AS late_after_all,
                count(*) FILTER (WHERE verdict = 'wrong')::bigint AS wrong, count(*) FILTER (WHERE verdict = 'unmet')::bigint AS still_unmet,
                count(DISTINCT subject_id)::bigint AS subjects, count(DISTINCT release)::bigint AS releases
         FROM outcome_instances WHERE project_id = $1 AND issue_id = $2",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_one(&mut **tx)
    .await?;
    let paths: Vec<Value> = sqlx::query(
        "SELECT path ->> 'kind' AS kind, min(path ->> 'sentence') AS sentence, count(*)::bigint AS n FROM outcome_instances
         WHERE project_id = $1 AND issue_id = $2 AND path IS NOT NULL GROUP BY 1 ORDER BY 3 DESC",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| json!({ "kind": r.get::<Option<String>, _>("kind"), "example": r.get::<Option<String>, _>("sentence"), "count": r.get::<i64, _>("n") }))
    .collect();
    let sql = format!("SELECT {INSTANCE} FROM outcome_instances WHERE project_id = $1 AND issue_id = $2 ORDER BY expected_at DESC LIMIT $3");
    let examples: Vec<Value> =
        sqlx::query(sqlx::AssertSqlSafe(sql)).bind(project_id).bind(issue_id).bind(limit).fetch_all(&mut **tx).await?.iter().map(instance_json).collect();
    let g = |k: &str| totals.get::<i64, _>(k);
    let mode: String = o.get("mode");
    let summary = if mode == "wrong" {
        format!("{} fulfilment(s) of {name} reported a value or state the expectation does not allow.", g("n"))
    } else {
        let late = g("late_after_all");
        let late_text = if late > 0 { format!(" {late} of them arrived after the deadline (late, not lost).") } else { String::new() };
        format!("{} expectation(s) of {name} had no fulfilment by their deadline.{late_text}", g("n"))
    };
    Ok(Some(json!({
        "name": name,
        "mode": mode,
        "environment": Some(o.get::<String, _>("environment")).filter(|e| !e.is_empty()),
        "source": def.as_ref().map(|d| d.get::<String, _>("source")),
        "rule": def.as_ref().and_then(|d| d.get::<Option<Value>, _>("rule")),
        "critical": def.as_ref().is_some_and(|d| d.get::<bool, _>("critical")),
        "fulfilled_by": def.as_ref().map(|d| d.get::<Value, _>("fulfilled_by")),
        "summary": summary,
        "totals": { "instances": g("n"), "late_after_all": g("late_after_all"), "still_unmet": g("still_unmet"), "wrong": g("wrong"),
                    "subjects": g("subjects"), "releases": g("releases") },
        "paths": paths,
        "examples": examples,
        "privacy": "Business keys are stored as keyed digests unless the app opted in (show_key) or a rule stores keys; compared values are never stored, only whether they matched.",
    })))
}

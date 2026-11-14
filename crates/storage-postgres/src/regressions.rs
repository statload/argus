//! Release rollups, regression verdicts and fix verification (docs/adr/0007).
//!
//! Writes are incremental and keyed like the occurrence ledger, so retries and reprocessing keep
//! the counts exact: one upsert per new session, one per occurrence, one per ingest batch (in
//! `ingest.rs`). Verdicts are recomputed by a debounced `evaluate_release` job that reads only
//! these rollups — never `events` or the ledger. The decision rules themselves are pure and live
//! in `argus_domain::regression`.

use argus_domain::regression::{self as rules, Basis, Exposure, IssueCounts, Verdict, Volume};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use crate::errors::ErrorEventRow;
use crate::{Result, Tx, alerts, jobs};

/// Issues of one release judged per evaluation, largest first. Beyond it the summary says so.
pub const MAX_EVALUATED_ISSUES: i64 = 1000;
/// Issues with a verdict returned per scope by the read API.
pub const MAX_LISTED_ISSUES: i64 = 100;
pub const MAX_FIX_VERIFICATIONS: i64 = 50;
/// A queued evaluation that has not started after this long is considered lost (dead-lettered
/// job) and may be queued again. Far above the debounce plus any healthy queue delay.
const EVALUATION_LOST_AFTER_SECS: f64 = 900.0;

/// A release in one environment + platform. `''` stands for "not reported".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope<'a> {
    pub environment: &'a str,
    pub platform: &'a str,
    pub release: &'a str,
}

impl<'a> Scope<'a> {
    /// `None` for events without a release: they belong to no release's summary.
    pub fn of(release: Option<&'a str>, environment: Option<&'a str>, platform: Option<&'a str>) -> Option<Self> {
        let release = release.filter(|r| !r.is_empty())?;
        Some(Scope { environment: environment.unwrap_or(""), platform: platform.unwrap_or(""), release })
    }
}

// ---------------------------------------------------------------------------------------------
// Rollup writes (worker, inside the event's transaction)
// ---------------------------------------------------------------------------------------------

/// One more session for the scope. The caller guarantees "once per session".
pub async fn count_session(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, at: DateTime<Utc>) -> Result<()> {
    sqlx::query(
        "INSERT INTO release_scopes AS rs (tenant_id, project_id, environment, platform, release, first_seen_at, last_seen_at, sessions)
         VALUES ($1, $2, $3, $4, $5, $6, $6, 1)
         ON CONFLICT (project_id, environment, platform, release) DO UPDATE SET
           sessions = rs.sessions + 1,
           first_seen_at = LEAST(rs.first_seen_at, EXCLUDED.first_seen_at),
           last_seen_at = GREATEST(rs.last_seen_at, EXCLUDED.last_seen_at)",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    // The same session in the hour it arrived: a release's adoption over time (docs/adr/0013).
    crate::flows::count_session_hour(tx, tenant_id, project_id, scope, at).await?;
    Ok(())
}

/// Counts a ledger occurrence (already written) towards its release. The session counter moves
/// only for the issue's first occurrence in that session and release. Returns true when this is
/// the first time the release shows the issue at all.
pub async fn record_occurrence(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, issue_id: Uuid, ev: &ErrorEventRow) -> Result<bool> {
    // Ingest creates the scope row; this only covers events stored before the rollup existed.
    sqlx::query(
        "INSERT INTO release_scopes (tenant_id, project_id, environment, platform, release, first_seen_at, last_seen_at)
         VALUES ($1, $2, $3, $4, $5, $6, $6) ON CONFLICT DO NOTHING",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(ev.received_at)
    .execute(&mut **tx)
    .await?;
    let row = sqlx::query(
        r#"
        INSERT INTO release_issues AS ri (tenant_id, project_id, environment, platform, release, issue_id, occurrences, sessions, first_seen_at, last_seen_at)
        VALUES ($1, $2, $3, $4, $5, $6, 1,
                CASE WHEN $7::uuid IS NOT NULL AND NOT EXISTS (
                       SELECT 1 FROM issue_occurrences o
                       WHERE o.project_id = $2 AND o.issue_id = $6 AND o.session_id = $7 AND o.release = $5 AND o.event_id <> $8)
                     THEN 1 ELSE 0 END,
                $9, $9)
        ON CONFLICT (project_id, environment, platform, release, issue_id) DO UPDATE SET
          occurrences = ri.occurrences + 1,
          sessions = ri.sessions + EXCLUDED.sessions,
          first_seen_at = LEAST(ri.first_seen_at, EXCLUDED.first_seen_at),
          last_seen_at = GREATEST(ri.last_seen_at, EXCLUDED.last_seen_at)
        RETURNING ri.occurrences = 1 AS first_in_release
        "#,
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(issue_id)
    .bind(ev.session_id)
    .bind(ev.event_id)
    .bind(ev.received_at)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get("first_in_release"))
}

/// Takes an occurrence back (it moved to another issue or became an observation). Call after
/// the ledger row is gone or re-pointed: the session counter drops only if no other occurrence
/// of the issue is left in that session.
pub async fn remove_occurrence(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>, issue_id: Uuid, session_id: Option<Uuid>) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE release_issues SET
          occurrences = GREATEST(occurrences - 1, 0),
          sessions = GREATEST(sessions - CASE WHEN $6::uuid IS NOT NULL AND NOT EXISTS (
                         SELECT 1 FROM issue_occurrences o
                         WHERE o.project_id = $1 AND o.issue_id = $5 AND o.session_id = $6 AND o.release = $4)
                       THEN 1 ELSE 0 END, 0)
        WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND issue_id = $5
        "#,
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(issue_id)
    .bind(session_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records that the issue went resolved → regressed on an occurrence of this release. The
/// caller fires the `regression` alert in the same transaction, so the row is marked alerted
/// and the evaluation never announces it a second time.
pub async fn mark_regressed(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>, issue_id: Uuid, event_id: Uuid) -> Result<()> {
    sqlx::query(
        r#"
        UPDATE release_issues ri SET
          verdict = 'regressed', verdict_at = now(), regressed_at = now(), regressed_event_id = $6,
          fixed_in_release = i.resolved_in_release, fix_resolved_at = i.resolved_at, alerted_at = now()
        FROM issues i
        WHERE i.id = ri.issue_id
          AND ri.project_id = $1 AND ri.environment = $2 AND ri.platform = $3 AND ri.release = $4 AND ri.issue_id = $5
        "#,
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(issue_id)
    .bind(event_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Takes a deleted subject's sessions out of the release traffic (subject deletion).
pub async fn forget_sessions(tx: &mut Tx, project_id: Uuid, scopes: &[(Option<String>, Option<String>, Option<String>)]) -> Result<()> {
    let mut gone: std::collections::BTreeMap<(&str, &str, &str), i64> = std::collections::BTreeMap::new();
    for (release, environment, platform) in scopes {
        if let Some(s) = Scope::of(release.as_deref(), environment.as_deref(), platform.as_deref()) {
            *gone.entry((s.environment, s.platform, s.release)).or_default() += 1;
        }
    }
    // BTreeMap order = the order every other writer locks these rows in.
    for ((environment, platform, release), n) in gone {
        sqlx::query(
            "UPDATE release_scopes SET sessions = GREATEST(sessions - $5, 0) WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4",
        )
        .bind(project_id)
        .bind(environment)
        .bind(platform)
        .bind(release)
        .bind(n)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------------------------

/// Queues one evaluation of the scope unless one is already queued or the release left its
/// observation window. For a busy release this is a read that matches nothing: the mark is
/// written once per evaluation, not once per event.
pub async fn request_evaluation(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, delay_secs: f64) -> Result<bool> {
    let n = sqlx::query(
        "UPDATE release_scopes SET eval_queued_at = now()
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4
           AND (eval_queued_at IS NULL OR eval_queued_at < now() - make_interval(secs => $6))
           AND first_seen_at > now() - make_interval(days => $5)",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(rules::OBSERVATION_DAYS as i32)
    .bind(EVALUATION_LOST_AFTER_SECS + delay_secs.max(0.0))
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Ok(false);
    }
    let payload = json!({ "environment": scope.environment, "platform": scope.platform, "release": scope.release });
    let run_at = Utc::now() + chrono::Duration::milliseconds((delay_secs.max(0.0) * 1000.0) as i64);
    jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_EVALUATE_RELEASE, payload, Some(run_at)).await?;
    Ok(true)
}

/// An older release just showed `issue_id` for the first time (a late upload from an old build):
/// newer releases that called the issue new must be judged again, even if they receive nothing
/// themselves. Rows are locked oldest first, the same order every transaction takes them in.
pub async fn recheck_later_releases(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>, issue_id: Uuid, delay_secs: f64) -> Result<usize> {
    let rows = sqlx::query(
        r#"
        WITH later AS (
          SELECT rs.release
          FROM release_scopes rs
          JOIN release_scopes t ON t.project_id = rs.project_id AND t.environment = rs.environment AND t.platform = rs.platform AND t.release = $4
          WHERE rs.project_id = $1 AND rs.environment = $2 AND rs.platform = $3
            AND (rs.first_seen_at, rs.release) > (t.first_seen_at, t.release)
            AND rs.eval_queued_at IS NULL AND rs.first_seen_at > now() - make_interval(days => $6)
            AND EXISTS (SELECT 1 FROM release_issues ri
                        WHERE ri.project_id = rs.project_id AND ri.environment = rs.environment AND ri.platform = rs.platform
                          AND ri.release = rs.release AND ri.issue_id = $5 AND ri.verdict IN ('introduced', 'first_seen_unconfirmed'))
          ORDER BY rs.first_seen_at, rs.release
          FOR UPDATE OF rs
        )
        UPDATE release_scopes rs SET eval_queued_at = now()
        FROM later
        WHERE rs.project_id = $1 AND rs.environment = $2 AND rs.platform = $3 AND rs.release = later.release
        RETURNING rs.release
        "#,
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(issue_id)
    .bind(rules::OBSERVATION_DAYS as i32)
    .fetch_all(&mut **tx)
    .await?;
    let run_at = Utc::now() + chrono::Duration::milliseconds((delay_secs.max(0.0) * 1000.0) as i64);
    for row in &rows {
        let payload = json!({ "environment": scope.environment, "platform": scope.platform, "release": row.get::<String, _>("release") });
        jobs::enqueue(tx, tenant_id, Some(project_id), jobs::KIND_EVALUATE_RELEASE, payload, Some(run_at)).await?;
    }
    Ok(rows.len())
}

/// Lets the next event queue a new evaluation. Committed BEFORE the evaluation reads anything,
/// so data that arrives while it runs is never left without a pending job.
pub async fn begin_evaluation(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>) -> Result<()> {
    sqlx::query(
        "UPDATE release_scopes SET eval_queued_at = NULL
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND eval_queued_at IS NOT NULL",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Evaluation {
    pub status: &'static str,
    pub basis: Option<Basis>,
    pub baseline_release: Option<String>,
    pub verdicts_changed: usize,
    pub alerts: usize,
}

fn volume(r: &sqlx::postgres::PgRow) -> Volume {
    Volume { sessions: r.get("sessions"), events: r.get("events") }
}

/// Recomputes every verdict of one release from the rollups and persists the summary.
/// Idempotent: running it twice on the same data changes nothing and alerts nobody twice.
pub async fn evaluate(tx: &mut Tx, tenant_id: Uuid, project_id: Uuid, scope: &Scope<'_>) -> Result<Option<Evaluation>> {
    // Two evaluations of one release (a retry racing a newly queued one) would update the same
    // verdict rows in different orders: run them one after the other.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("release-eval:{project_id}:{}:{}:{}", scope.environment, scope.platform, scope.release))
        .execute(&mut **tx)
        .await?;
    let target =
        sqlx::query("SELECT first_seen_at, sessions, events FROM release_scopes WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4")
            .bind(project_id)
            .bind(scope.environment)
            .bind(scope.platform)
            .bind(scope.release)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(target) = target else { return Ok(None) };
    let first_seen: DateTime<Utc> = target.get("first_seen_at");
    let target_volume = volume(&target);

    // Release order = first seen by the server in this environment + platform (name breaks ties).
    let earlier = sqlx::query(
        "SELECT release, sessions, events FROM release_scopes
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND (first_seen_at, release) < ($4, $5)
         ORDER BY first_seen_at DESC, release DESC LIMIT $6",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(first_seen)
    .bind(scope.release)
    .bind(rules::BASELINE_LOOKBACK as i64)
    .fetch_all(&mut **tx)
    .await?;
    let earlier_total = sqlx::query(
        "SELECT COALESCE(sum(sessions), 0)::bigint AS sessions, COALESCE(sum(events), 0)::bigint AS events, count(*) AS releases FROM release_scopes
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND (first_seen_at, release) < ($4, $5)",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(first_seen)
    .bind(scope.release)
    .fetch_one(&mut **tx)
    .await?;
    let earlier_releases: i64 = earlier_total.get("releases");

    let earlier_volumes: Vec<Volume> = earlier.iter().map(volume).collect();
    let picked = if target_volume.meets_minimum() { rules::pick_baseline(target_volume, &earlier_volumes) } else { None };
    let mut status = match (target_volume.meets_minimum(), picked) {
        (false, _) => "insufficient_data",
        (true, None) => "no_baseline",
        (true, Some(_)) => "evaluated",
    };
    // On the event basis, telemetry the server refused (quota) is missing from the exposure: an
    // error rate per stored event then rises without anything getting worse (docs/adr/0030).
    let mut picked = picked;
    let mut refused_events = 0i64;
    if let Some((_, Basis::Events)) = picked {
        refused_events = sqlx::query_scalar(
            "SELECT COALESCE(sum(count), 0)::bigint FROM ingest_drops
             WHERE project_id = $1 AND reason = 'quota_exceeded' AND kind NOT IN ('error', 'crash') AND bucket >= $2",
        )
        .bind(project_id)
        .bind(first_seen)
        .fetch_one(&mut **tx)
        .await?;
        let stored = target_volume.events.max(0);
        if refused_events > 0 && refused_events as f64 >= argus_domain::health::MATERIAL_LOSS_SHARE * (refused_events + stored) as f64 {
            status = "unreliable_coverage";
            picked = None;
        }
    }

    let mut verdicts_changed = 0usize;
    let mut alerts_sent = 0usize;
    let mut basis = None;
    let mut baseline_release: Option<String> = None;
    let mut exposure_json = Value::Null;
    let mut truncated = false;

    if let Some((index, b)) = picked {
        basis = Some(b);
        let baseline: String = earlier[index].get("release");
        let exposure = Exposure { target: target_volume.of(b), baseline: earlier_volumes[index].of(b), earlier_total: volume(&earlier_total).of(b) };
        exposure_json = json!({ "target": exposure.target, "baseline": exposure.baseline, "earlier_total": exposure.earlier_total });

        let mut rows = sqlx::query(
            r#"
            SELECT ri.issue_id, ri.occurrences, ri.sessions, ri.verdict, ri.regressed_at IS NOT NULL AS regressed,
                   -- An issue split out of an older-version issue (docs/adr/0035) has that issue's
                   -- history: the failure was there before, counted on the predecessor.
                   COALESCE(b.occurrences, bp.occurrences, 0) AS baseline_occurrences, COALESCE(b.sessions, bp.sessions, 0) AS baseline_sessions,
                   EXISTS (
                     SELECT 1 FROM release_issues p
                     JOIN release_scopes ps ON ps.project_id = p.project_id AND ps.environment = p.environment
                                           AND ps.platform = p.platform AND ps.release = p.release
                     WHERE p.project_id = ri.project_id AND p.issue_id IN (ri.issue_id, iss.predecessor_id) AND p.environment = ri.environment
                       AND p.platform = ri.platform AND p.occurrences > 0 AND (ps.first_seen_at, ps.release) < ($5, $4)
                   ) AS seen_before
            FROM release_issues ri
            JOIN issues iss ON iss.id = ri.issue_id
            LEFT JOIN release_issues b ON b.project_id = ri.project_id AND b.environment = ri.environment AND b.platform = ri.platform
                                      AND b.release = $6 AND b.issue_id = ri.issue_id
            LEFT JOIN release_issues bp ON bp.project_id = ri.project_id AND bp.environment = ri.environment AND bp.platform = ri.platform
                                       AND bp.release = $6 AND bp.issue_id = iss.predecessor_id
            WHERE ri.project_id = $1 AND ri.environment = $2 AND ri.platform = $3 AND ri.release = $4 AND ri.occurrences > 0
            ORDER BY ri.occurrences DESC, ri.issue_id
            LIMIT $7
            "#,
        )
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(scope.release)
        .bind(first_seen)
        .bind(&baseline)
        .bind(MAX_EVALUATED_ISSUES + 1)
        .fetch_all(&mut **tx)
        .await?;
        truncated = rows.len() as i64 > MAX_EVALUATED_ISSUES;
        rows.truncate(MAX_EVALUATED_ISSUES as usize);
        let issue_ids: Vec<Uuid> = rows.iter().map(|r| r.get("issue_id")).collect();
        let concurrent = concurrent_counts(tx, project_id, scope, first_seen, b, &issue_ids).await?;
        let candidates = crate::candidates::of_scope(tx, project_id, scope).await?;

        let (mut ids, mut verdicts, mut evidence, mut escalated) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for r in &rows {
            let issue_id: Uuid = r.get("issue_id");
            let counts = IssueCounts {
                target: rules::issue_units(b, r.get("occurrences"), r.get("sessions")),
                baseline: rules::issue_units(b, r.get("baseline_occurrences"), r.get("baseline_sessions")),
                seen_before: r.get("seen_before"),
                regressed: r.get("regressed"),
            };
            let d = rules::decide(counts, exposure);
            let previous: Option<String> = r.get("verdict");
            if d.verdict == Verdict::Regressed {
                continue; // written when it happened; its evidence is the regression itself
            }
            let mut verdict = d.verdict.as_str();
            // Time-aligned, not release-aligned (docs/adr/0030): the other releases of the scope
            // show the issue at the same rate in the same period — an outage, not this release.
            let mut in_same_period = Value::Null;
            if matches!(d.verdict, Verdict::Escalated | Verdict::Introduced) {
                if concurrent.exposure >= b.minimum() {
                    let k_other = concurrent.affected.get(&issue_id).copied().unwrap_or(0);
                    let p = rules::split_p_value(counts.target, k_other, exposure.target, concurrent.exposure);
                    let ratio = (k_other > 0).then(|| (counts.target as f64 / exposure.target.max(1) as f64) / (k_other as f64 / concurrent.exposure as f64));
                    // Not this release's only with evidence elsewhere: the others show the issue
                    // (at least the confirmation's floor of units) at half the target's rate or more.
                    let shared = k_other >= rules::MIN_CONFIRM_UNITS && ratio.is_some_and(|r| r <= 2.0);
                    let specific = !shared;
                    in_same_period = json!({ "releases": concurrent.releases, "affected": k_other, "exposure": concurrent.exposure, "p_value": p,
                                             "rate_ratio": ratio, "release_specific": specific });
                    if !specific {
                        verdict = "not_release_specific";
                    }
                } else {
                    in_same_period = json!({ "releases": concurrent.releases, "exposure": concurrent.exposure, "release_specific": null,
                                             "note": "no other release of the scope ran in the same period with enough traffic to tell an outage from the release" });
                }
            }
            // Repeated looks (docs/adr/0030): a new escalation opens on overwhelming evidence, or
            // when the release's traffic after a candidate look shows the raised rate again.
            let mut confirmation = Value::Null;
            if verdict == "escalated" && previous.as_deref() != Some("escalated") {
                let (opens, result) = confirm_escalation(tx, tenant_id, project_id, scope, issue_id, &candidates, b, counts, exposure, d.p_value).await?;
                confirmation = result;
                if !opens {
                    verdict = "present_before";
                }
            }
            let changed = previous.as_deref() != Some(verdict);
            // Rows without news are not rewritten: most issues of a release are `present_before`.
            if !changed && verdict == "present_before" {
                continue;
            }
            if changed {
                verdicts_changed += 1;
                if verdict == "escalated" {
                    escalated.push(issue_id);
                }
            }
            ids.push(issue_id);
            verdicts.push(verdict.to_string());
            evidence.push(json!({
                "in_same_period": in_same_period,
                "confirmation": confirmation,
                "basis": b.as_str(),
                "target": { "affected": counts.target, "exposure": exposure.target },
                "baseline": { "release": baseline, "affected": counts.baseline, "exposure": exposure.baseline },
                "earlier_exposure": exposure.earlier_total,
                "seen_in_earlier_release": counts.seen_before,
                "p_value": d.p_value,
                "rate_ratio": d.rate_ratio,
            }));
        }
        if !ids.is_empty() {
            sqlx::query(
                r#"
                UPDATE release_issues ri SET
                  verdict = u.verdict,
                  -- How an escalation was confirmed stays with it while it lasts.
                  evidence = CASE WHEN u.verdict = 'escalated' AND ri.verdict = 'escalated' AND ri.evidence ? 'confirmation'
                                  THEN u.evidence || jsonb_build_object('confirmation', ri.evidence -> 'confirmation') ELSE u.evidence END,
                  verdict_at = CASE WHEN ri.verdict IS DISTINCT FROM u.verdict THEN now() ELSE ri.verdict_at END
                FROM unnest($5::uuid[], $6::text[], $7::jsonb[]) AS u(issue_id, verdict, evidence)
                WHERE ri.project_id = $1 AND ri.environment = $2 AND ri.platform = $3 AND ri.release = $4
                  AND ri.issue_id = u.issue_id AND ri.regressed_at IS NULL
                "#,
            )
            .bind(project_id)
            .bind(scope.environment)
            .bind(scope.platform)
            .bind(scope.release)
            .bind(&ids)
            .bind(&verdicts)
            .bind(&evidence)
            .execute(&mut **tx)
            .await?;
        }
        if !escalated.is_empty() {
            // `alerted_at` is the once-only guard: a verdict that flaps or an evaluation that is
            // retried finds the row already marked.
            let fresh = sqlx::query(
                "UPDATE release_issues SET alerted_at = now()
                 WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND issue_id = ANY($5)
                   AND alerted_at IS NULL AND regressed_at IS NULL AND verdict = 'escalated'
                 RETURNING issue_id",
            )
            .bind(project_id)
            .bind(scope.environment)
            .bind(scope.platform)
            .bind(scope.release)
            .bind(&escalated)
            .fetch_all(&mut **tx)
            .await?;
            let detail = json!({ "reason": "rate_escalated", "release": scope.release, "baseline_release": baseline,
                                 "platform": Some(scope.platform).filter(|p| !p.is_empty()) });
            let environment = Some(scope.environment).filter(|e| !e.is_empty());
            for row in &fresh {
                alerts_sent += alerts::fan_out_with(tx, tenant_id, project_id, row.get("issue_id"), "regression", environment, Some(&detail)).await?;
            }
        }
        baseline_release = Some(baseline);
    } else {
        // Without the volume or a baseline there is no statistical verdict; a recorded
        // regression is a fact and stays.
        verdicts_changed += sqlx::query(
            "UPDATE release_issues SET verdict = NULL, verdict_at = NULL, evidence = NULL
             WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND regressed_at IS NULL AND verdict IS NOT NULL",
        )
        .bind(project_id)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(scope.release)
        .execute(&mut **tx)
        .await?
        .rows_affected() as usize;
    }

    let counted = sqlx::query(
        "SELECT COALESCE(verdict, 'not_evaluated') AS verdict, count(*) AS n FROM release_issues
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND occurrences > 0 GROUP BY 1",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .fetch_all(&mut **tx)
    .await?;
    let mut counts = json!({ "introduced": 0, "regressed": 0, "escalated": 0, "first_seen_unconfirmed": 0, "present_before": 0,
                             "not_release_specific": 0, "not_evaluated": 0 });
    let mut issues = 0i64;
    for r in &counted {
        let n: i64 = r.get("n");
        issues += n;
        counts[r.get::<String, _>("verdict")] = json!(n);
    }
    // New issues with the evidence floor of an escalation: what release health counts (docs/adr/0030).
    let material_new: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM release_issues WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND verdict = 'introduced'
           AND (CASE WHEN $5 = 'sessions' THEN sessions ELSE occurrences END) >= $6 AND COALESCE((evidence ->> 'p_value')::float8, 1) < $7",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(basis.map_or("sessions", Basis::as_str))
    .bind(rules::MIN_ESCALATION_UNITS)
    .bind(rules::ESCALATED_ALPHA)
    .fetch_one(&mut **tx)
    .await?;
    let summary = json!({ "counts": counts, "issues": issues, "issues_not_evaluated_over_limit": truncated, "exposure": exposure_json,
                          "earlier_releases": earlier_releases, "introduced_material": material_new, "ingest_refused_events": refused_events });
    sqlx::query(
        "UPDATE release_scopes SET status = $5, basis = $6, baseline_release = $7, summary = $8, evaluated_at = now()
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(status)
    .bind(basis.map(Basis::as_str))
    .bind(&baseline_release)
    .bind(&summary)
    .execute(&mut **tx)
    .await?;
    Ok(Some(Evaluation { status, basis, baseline_release, verdicts_changed, alerts: alerts_sent }))
}

/// The other releases of a scope in the period a release has existed: their exposure, and per
/// issue the affected units (sessions, or occurrences on the event basis) they showed in it.
struct Concurrent {
    releases: Vec<String>,
    exposure: i64,
    affected: std::collections::HashMap<Uuid, i64>,
}

async fn concurrent_counts(tx: &mut Tx, project_id: Uuid, scope: &Scope<'_>, since: DateTime<Utc>, basis: Basis, issues: &[Uuid]) -> Result<Concurrent> {
    let traffic = sqlx::query(
        "SELECT release, COALESCE(sum(sessions), 0)::bigint AS sessions, COALESCE(sum(events), 0)::bigint AS events FROM release_traffic
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release <> $4 AND bucket_at >= date_trunc('hour', $5::timestamptz)
         GROUP BY release ORDER BY release",
    )
    .bind(project_id)
    .bind(scope.environment)
    .bind(scope.platform)
    .bind(scope.release)
    .bind(since)
    .fetch_all(&mut **tx)
    .await?;
    let releases: Vec<String> = traffic.iter().map(|r| r.get("release")).collect();
    let exposure: i64 = traffic.iter().map(|r| volume(r).of(basis)).sum();
    let mut affected = std::collections::HashMap::new();
    if !releases.is_empty() && !issues.is_empty() {
        let rows = sqlx::query(
            "SELECT issue_id, count(DISTINCT session_id) AS sessions, count(*) AS occurrences FROM issue_occurrences
             WHERE project_id = $1 AND release = ANY($2) AND COALESCE(environment, '') = $3 AND COALESCE(platform, '') = $4
               AND issue_id = ANY($5) AND received_at >= $6
             GROUP BY issue_id",
        )
        .bind(project_id)
        .bind(&releases)
        .bind(scope.environment)
        .bind(scope.platform)
        .bind(issues)
        .bind(since)
        .fetch_all(&mut **tx)
        .await?;
        for r in &rows {
            affected.insert(r.get::<Uuid, _>("issue_id"), rules::issue_units(basis, r.get("occurrences"), r.get("sessions")));
        }
    }
    Ok(Concurrent { releases, exposure, affected })
}

/// The confirmation of a new escalation (docs/adr/0030). Returns whether it opens now and what
/// was decided (for the evidence).
#[allow(clippy::too_many_arguments)]
async fn confirm_escalation(
    tx: &mut Tx,
    tenant_id: Uuid,
    project_id: Uuid,
    scope: &Scope<'_>,
    issue_id: Uuid,
    candidates: &std::collections::HashMap<(String, String), crate::candidates::Candidate>,
    basis: Basis,
    counts: IssueCounts,
    exposure: Exposure,
    p_value: Option<f64>,
) -> Result<(bool, Value)> {
    use crate::candidates::{self, ERROR_KIND};
    let key = issue_id.to_string();
    let now = Utc::now();
    let candidate = candidates.get(&(ERROR_KIND.to_string(), key.clone()));
    if p_value.is_some_and(|p| p < rules::ESCALATED_IMMEDIATE_ALPHA) {
        if candidate.is_some() {
            candidates::clear(tx, project_id, scope, ERROR_KIND, &key).await?;
        }
        return Ok((true, json!({ "decided": "immediately", "p_value": p_value, "level": rules::ESCALATED_IMMEDIATE_ALPHA })));
    }
    if let Some(c) = candidate.filter(|c| c.waiting()) {
        let fresh = (c.snapshot["basis"] == basis.as_str())
            .then(|| Some((counts.target - c.snapshot["affected"].as_i64()?, exposure.target - c.snapshot["exposure"].as_i64()?)))
            .flatten()
            .filter(|(k, n)| *k >= 0 && *n >= 0);
        if let Some((k, n)) = fresh {
            let need = c.snapshot["need"].as_i64().unwrap_or_else(|| basis.minimum());
            if n < need {
                return Ok((false, json!({ "decided": "awaiting_confirmation", "since": c.since, "after_candidate": { "affected": k, "exposure": n } })));
            }
            let confirmed = rules::confirms_escalation(k, n, counts.baseline, exposure.baseline);
            let result = json!({ "decided": if confirmed { "confirmed" } else { "not_confirmed" }, "since": c.since, "level": rules::CONFIRM_ALPHA,
                                 "after_candidate": { "affected": k, "exposure": n }, "baseline": { "affected": counts.baseline, "exposure": exposure.baseline } });
            if confirmed {
                candidates::clear(tx, project_id, scope, ERROR_KIND, &key).await?;
            } else {
                candidates::reject(tx, project_id, scope, ERROR_KIND, &key, c.since, now, &result).await?;
            }
            return Ok((confirmed, result));
        }
    } else if candidate.is_some_and(|c| c.quiet_at(now)) {
        return Ok((false, json!({ "decided": "quiet_after_rejection", "quiet_until": candidate.and_then(|c| c.quiet_until) })));
    }
    let rate = (exposure.target > 0).then(|| counts.target as f64 / exposure.target as f64);
    let snapshot = json!({ "basis": basis.as_str(), "affected": counts.target, "exposure": exposure.target,
                           "need": argus_domain::signal::confirmation_units(basis.minimum(), rate) });
    candidates::start(tx, tenant_id, project_id, scope, ERROR_KIND, &key, now, &snapshot, &json!({ "p_value": p_value })).await?;
    Ok((false, json!({ "decided": "awaiting_confirmation", "since": now })))
}

// ---------------------------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------------------------

/// The persisted regression summary of a release: one entry per environment + platform that
/// reported it, each with the issues that carry a verdict. Empty when the release is unknown.
pub async fn release_regressions(tx: &mut Tx, project_id: Uuid, release: &str, environment: Option<&str>, platform: Option<&str>) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'environment', NULLIF(rs.environment, ''), 'platform', NULLIF(rs.platform, ''), 'release', rs.release,
          'first_seen_at', rs.first_seen_at, 'last_seen_at', rs.last_seen_at,
          'status', rs.status, 'basis', rs.basis, 'baseline_release', rs.baseline_release,
          'evaluated_at', rs.evaluated_at, 'evaluation_pending', rs.eval_queued_at IS NOT NULL,
          'observation_open', rs.first_seen_at > now() - make_interval(days => $5),
          'volume', jsonb_build_object('sessions', rs.sessions, 'events', rs.events),
          'baseline_volume', (SELECT jsonb_build_object('sessions', b.sessions, 'events', b.events, 'first_seen_at', b.first_seen_at)
                              FROM release_scopes b
                              WHERE b.project_id = rs.project_id AND b.environment = rs.environment AND b.platform = rs.platform
                                AND b.release = rs.baseline_release),
          'summary', rs.summary,
          'issues', COALESCE((SELECT jsonb_agg(x.j ORDER BY x.occurrences DESC, x.short_id) FROM (
              SELECT jsonb_build_object(
                       'issue_id', i.id, 'short_id', i.short_id, 'title', i.title, 'culprit', i.culprit, 'level', i.level,
                       'state', i.state, 'provisional', i.provisional,
                       'verdict', ri.verdict, 'verdict_at', ri.verdict_at,
                       'occurrences', ri.occurrences, 'sessions_affected', ri.sessions,
                       'first_seen_at', ri.first_seen_at, 'last_seen_at', ri.last_seen_at,
                       'issue_first_seen_at', i.first_seen_at, 'known_before_in_project', i.first_seen_at < rs.first_seen_at,
                       'evidence', ri.evidence,
                       'regression', CASE WHEN ri.regressed_at IS NOT NULL THEN jsonb_build_object(
                           'regressed_at', ri.regressed_at, 'event_id', ri.regressed_event_id,
                           'fixed_in_release', ri.fixed_in_release, 'resolved_at', ri.fix_resolved_at) END,
                       'alerted_at', ri.alerted_at) AS j,
                     ri.occurrences, i.short_id
              FROM release_issues ri JOIN issues i ON i.id = ri.issue_id
              WHERE ri.project_id = rs.project_id AND ri.environment = rs.environment AND ri.platform = rs.platform
                AND ri.release = rs.release AND ri.occurrences > 0
                AND ri.verdict IN ('introduced', 'regressed', 'escalated', 'first_seen_unconfirmed')
              ORDER BY ri.occurrences DESC, i.short_id
              LIMIT $6) x), '[]'::jsonb))
        FROM release_scopes rs
        WHERE rs.project_id = $1 AND rs.release = $2
          AND ($3::text IS NULL OR rs.environment = $3) AND ($4::text IS NULL OR rs.platform = $4)
        ORDER BY rs.environment, rs.platform
        "#,
    )
    .bind(project_id)
    .bind(release)
    .bind(environment)
    .bind(platform)
    .bind(rules::OBSERVATION_DAYS as i32)
    .bind(MAX_LISTED_ISSUES)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Verdicts an issue received in any release (issue detail / investigation bundle).
pub async fn issue_verdicts(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query(
        r#"
        SELECT jsonb_build_object(
          'release', ri.release, 'environment', NULLIF(ri.environment, ''), 'platform', NULLIF(ri.platform, ''),
          'verdict', ri.verdict, 'verdict_at', ri.verdict_at, 'occurrences', ri.occurrences, 'sessions_affected', ri.sessions,
          'evidence', ri.evidence,
          'regression', CASE WHEN ri.regressed_at IS NOT NULL THEN jsonb_build_object(
              'regressed_at', ri.regressed_at, 'event_id', ri.regressed_event_id,
              'fixed_in_release', ri.fixed_in_release, 'resolved_at', ri.fix_resolved_at) END)
        FROM release_issues ri
        WHERE ri.project_id = $1 AND ri.issue_id = $2 AND ri.occurrences > 0
          AND ri.verdict IN ('introduced', 'regressed', 'escalated', 'first_seen_unconfirmed')
        ORDER BY ri.verdict_at DESC NULLS LAST LIMIT 20
        "#,
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

// ---------------------------------------------------------------------------------------------
// Fix verification
// ---------------------------------------------------------------------------------------------

/// Traffic of the releases that carry the fix, in the scopes where the issue was seen: the
/// named release and everything first seen after it — the same order `maybe_regress` uses.
/// Without a named release every release counts, exactly as any release can regress the issue.
async fn eligible_exposure(tx: &mut Tx, project_id: Uuid, environments: &[String], platforms: &[String], fix_release: Option<&str>) -> Result<Volume> {
    let r = sqlx::query(
        r#"
        SELECT COALESCE(sum(rs.sessions), 0)::bigint AS sessions, COALESCE(sum(rs.events), 0)::bigint AS events
        FROM release_scopes rs
        WHERE rs.project_id = $1
          AND (rs.environment, rs.platform) IN (SELECT * FROM unnest($2::text[], $3::text[]))
          AND ($4::text IS NULL OR rs.release = $4
               OR (SELECT r.first_seen_at FROM releases r WHERE r.project_id = $1 AND r.release = rs.release)
                  >= (SELECT r.first_seen_at FROM releases r WHERE r.project_id = $1 AND r.release = $4))
        "#,
    )
    .bind(project_id)
    .bind(environments)
    .bind(platforms)
    .bind(fix_release)
    .fetch_one(&mut **tx)
    .await?;
    Ok(volume(&r))
}

fn baseline_scopes(baseline: &Value) -> (Vec<String>, Vec<String>) {
    let scopes = baseline["scopes"].as_array().map(Vec::as_slice).unwrap_or_default();
    let field = |k: &str| scopes.iter().map(|s| s[k].as_str().unwrap_or_default().to_string()).collect();
    (field("environment"), field("platform"))
}

/// Snapshot taken when an issue is resolved: how often it happened before, and how much traffic
/// the fix-carrying releases had already seen (later traffic is measured from there).
pub async fn fix_baseline(tx: &mut Tx, project_id: Uuid, issue_id: Uuid, fix_release: Option<&str>) -> Result<Value> {
    // An outcome issue is verified on its expectation's own instances (docs/adr/0039).
    if let Some(b) = crate::outcomes::fix_baseline(tx, project_id, issue_id, fix_release).await? {
        return Ok(b);
    }
    let rows = sqlx::query(
        "SELECT ri.environment, ri.platform, ri.occurrences, ri.sessions, rs.sessions AS scope_sessions, rs.events AS scope_events
         FROM release_issues ri
         JOIN release_scopes rs ON rs.project_id = ri.project_id AND rs.environment = ri.environment AND rs.platform = ri.platform AND rs.release = ri.release
         WHERE ri.project_id = $1 AND ri.issue_id = $2 AND ri.occurrences > 0
         ORDER BY ri.last_seen_at DESC LIMIT 500",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut scopes: Vec<(String, String)> = rows.iter().map(|r| (r.get("environment"), r.get("platform"))).collect();
    scopes.sort();
    scopes.dedup();
    let sum = |col: &str| rows.iter().map(|r| r.get::<i64, _>(col)).sum::<i64>();
    let (occurrences, sessions, scope_sessions, scope_events) = (sum("occurrences"), sum("sessions"), sum("scope_sessions"), sum("scope_events"));
    // The pre-fix rate is measured over the releases that showed the issue, in sessions when
    // both sides have them.
    let (basis, units, exposure) = if sessions > 0 && scope_sessions > 0 {
        (Some(Basis::Sessions), sessions, scope_sessions)
    } else if occurrences > 0 && scope_events > 0 {
        (Some(Basis::Events), occurrences, scope_events)
    } else {
        (None, 0, 0)
    };
    let (environments, platforms): (Vec<String>, Vec<String>) = scopes.iter().cloned().unzip();
    let eligible = eligible_exposure(tx, project_id, &environments, &platforms, fix_release).await?;
    // Relevant traffic (docs/adr/0030): when most of the issue's occurrences happened inside one
    // flow, sessions that never ran that flow say nothing about the fix — its runs must be there.
    let flow = sqlx::query(
        "SELECT r.flow, count(DISTINCT o.operation_id) AS runs, (SELECT count(*) FROM issue_occurrences x WHERE x.project_id = $1 AND x.issue_id = $2) AS total
         FROM issue_occurrences o JOIN flow_runs r ON r.project_id = o.project_id AND r.operation_id = o.operation_id AND r.platform = COALESCE(o.platform, '')
         WHERE o.project_id = $1 AND o.issue_id = $2 AND o.operation_id IS NOT NULL AND r.flow IS NOT NULL
         GROUP BY r.flow ORDER BY count(*) DESC LIMIT 1",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_optional(&mut **tx)
    .await?;
    let mut relevant = Value::Null;
    if let Some(f) = flow {
        let (name, affected_runs, total): (String, i64, i64) = (f.get("flow"), f.get("runs"), f.get("total"));
        let (runs_before, _) = flow_runs_of(tx, project_id, &environments, &platforms, None, &name, Some(issue_id)).await?;
        let (runs_at_resolve, _) = flow_runs_of(tx, project_id, &environments, &platforms, fix_release, &name, None).await?;
        if affected_runs * 2 >= total && runs_before > 0 {
            relevant = json!({
                "flow": name, "affected_runs_before": affected_runs, "runs_before": runs_before, "eligible_runs_at_resolve": runs_at_resolve,
                "required_runs": rules::required_exposure(Basis::Sessions, affected_runs, runs_before),
            });
        }
    }
    Ok(json!({
        "fix_release": fix_release,
        "basis": basis.map(Basis::as_str),
        "scopes": scopes.iter().map(|(e, p)| json!({ "environment": e, "platform": p })).collect::<Vec<_>>(),
        "affected_before": units,
        "exposure_before": exposure,
        "eligible_at_resolve": { "sessions": eligible.sessions, "events": eligible.events },
        "required_exposure": basis.and_then(|b| rules::required_exposure(b, units, exposure)),
        "relevant_flow": relevant,
    }))
}

/// Settled runs of one flow (completed, failed or cancelled — a run that reached the code that
/// could fail) in the given scopes: in the fix-carrying releases (`fix_release` as in
/// [`eligible_exposure`]), or with `issue` in the releases that showed that issue. Also returns
/// the abandoned runs, which are not counted.
async fn flow_runs_of(
    tx: &mut Tx,
    project_id: Uuid,
    environments: &[String],
    platforms: &[String],
    fix_release: Option<&str>,
    flow: &str,
    issue: Option<Uuid>,
) -> Result<(i64, i64)> {
    let r = sqlx::query(
        r#"
        SELECT COALESCE(sum(b.completed + b.failed + b.cancelled), 0)::bigint AS settled, COALESCE(sum(b.abandoned), 0)::bigint AS abandoned
        FROM flow_buckets b
        WHERE b.project_id = $1 AND b.flow = $5
          AND (b.environment, b.platform) IN (SELECT * FROM unnest($2::text[], $3::text[]))
          AND CASE WHEN $6::uuid IS NOT NULL
                   THEN EXISTS (SELECT 1 FROM release_issues ri WHERE ri.project_id = $1 AND ri.issue_id = $6 AND ri.release = b.release
                                  AND ri.environment = b.environment AND ri.platform = b.platform AND ri.occurrences > 0)
                   ELSE ($4::text IS NULL OR b.release = $4
                         OR (SELECT r.first_seen_at FROM releases r WHERE r.project_id = $1 AND r.release = b.release)
                            >= (SELECT r.first_seen_at FROM releases r WHERE r.project_id = $1 AND r.release = $4)) END
        "#,
    )
    .bind(project_id)
    .bind(environments)
    .bind(platforms)
    .bind(fix_release)
    .bind(flow)
    .bind(issue)
    .fetch_one(&mut **tx)
    .await?;
    Ok((r.get("settled"), r.get("abandoned")))
}

/// Telemetry lost since a fix in the fix-carrying scopes (docs/adr/0030): `domain` events the
/// server refused (quota; errors are never limited, so a recurrence itself cannot be refused,
/// but the runs that measure relevant traffic can), and the drops the SDKs reported in sessions
/// active since then — a recurrence may be among those.
async fn lost_since(tx: &mut Tx, project_id: Uuid, environments: &[String], platforms: &[String], since: DateTime<Utc>) -> Result<(i64, i64)> {
    let refused: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(count), 0)::bigint FROM ingest_drops WHERE project_id = $1 AND reason = 'quota_exceeded' AND kind = 'domain' AND bucket >= date_trunc('minute', $2::timestamptz)",
    )
    .bind(project_id)
    .bind(since)
    .fetch_one(&mut **tx)
    .await?;
    let sdk: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(sdk_dropped), 0)::bigint FROM sessions
         WHERE project_id = $1 AND last_seen_at >= $4 AND (COALESCE(environment, ''), COALESCE(platform, '')) IN (SELECT * FROM unnest($2::text[], $3::text[]))",
    )
    .bind(project_id)
    .bind(environments)
    .bind(platforms)
    .bind(since)
    .fetch_one(&mut **tx)
    .await?;
    Ok((refused, sdk))
}

/// Where a fix stands: `awaiting_traffic`, `verified`, `recurred` or `not_tracked`. `None` for
/// an issue that is not (or no longer) resolved.
pub async fn fix_verification(tx: &mut Tx, project_id: Uuid, issue_id: Uuid) -> Result<Option<Value>> {
    let row = sqlx::query(
        "SELECT i.id, i.short_id, i.title, i.state, i.resolved_at, i.resolved_in_release, i.fix_baseline,
                (SELECT r.first_seen_at FROM releases r WHERE r.project_id = i.project_id AND r.release = i.resolved_in_release) AS fix_release_first_seen,
                -- The reported change this fix is (docs/adr/0010): the attempt whose release resolved the issue.
                (SELECT jsonb_build_object('id', a.id, 'pr_url', a.pr_url, 'pr_number', a.pr_number, 'commit_sha', a.commit_sha,
                                           'merge_commit_sha', a.merge_commit_sha, 'branch', a.branch, 'release', a.release, 'agent', a.agent)
                 FROM fix_attempts a
                 WHERE a.project_id = i.project_id AND a.tracked_resolved_at = i.resolved_at
                   AND a.issue_id IN (SELECT m.id FROM issues m WHERE m.id = i.id OR m.merged_into = i.id)
                 ORDER BY a.released_at DESC LIMIT 1) AS fix_attempt
         FROM issues i WHERE i.project_id = $1 AND i.id = $2",
    )
    .bind(project_id)
    .bind(issue_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let state: String = row.get("state");
    let baseline: Option<Value> = row.get("fix_baseline");
    let resolved_at: Option<DateTime<Utc>> = row.get("resolved_at");
    let fix_release: Option<String> = row.get("resolved_in_release");
    let fix_release_first_seen: Option<DateTime<Utc>> = row.get("fix_release_first_seen");
    let recurred = state == "regressed";
    if !(recurred || state == "resolved") || (recurred && baseline.is_none()) {
        return Ok(None);
    }
    let mut out = json!({
        "issue_id": row.get::<Uuid, _>("id"), "short_id": row.get::<i64, _>("short_id"), "title": row.get::<String, _>("title"),
        "issue_state": state, "resolved_at": resolved_at, "fix_release": fix_release,
        "fix_release_first_seen_at": fix_release_first_seen,
        "fix_attempt": row.get::<Option<Value>, _>("fix_attempt"),
    });
    let Some(baseline) = baseline else {
        out["state"] = json!(rules::FixState::NotTracked.as_str());
        out["reason"] = json!(
            "Resolved without a traffic baseline (before fix verification existed, or by a monitor's recovery): recurrence still reopens the issue, but no amount of traffic will mark it verified."
        );
        return Ok(Some(out));
    };
    if baseline["outcome"].is_object() {
        let state = crate::outcomes::fix_state(tx, project_id, &baseline, recurred, fix_release.as_deref(), resolved_at).await?;
        if let (Some(o), Some(s)) = (out.as_object_mut(), state.as_object()) {
            o.extend(s.clone());
        }
        out["pre_fix"] = json!({ "affected": baseline["affected_before"], "exposure": baseline["exposure_before"] });
        out["recurrence"] = Value::Null;
        return Ok(Some(out));
    }
    let basis = baseline["basis"].as_str().and_then(Basis::parse);
    let required = baseline["required_exposure"].as_i64();
    let (environments, platforms) = baseline_scopes(&baseline);
    let now = eligible_exposure(tx, project_id, &environments, &platforms, fix_release.as_deref()).await?;
    let since = basis.map(|b| {
        let at_resolve = Volume {
            sessions: baseline["eligible_at_resolve"]["sessions"].as_i64().unwrap_or(0),
            events: baseline["eligible_at_resolve"]["events"].as_i64().unwrap_or(0),
        };
        (now.of(b) - at_resolve.of(b)).max(0)
    });
    let mut fix_state = rules::fix_state(recurred, required, since.unwrap_or(0));
    // `verified` needs relevant traffic and no lost telemetry as well (docs/adr/0030).
    let mut held_back: Option<&'static str> = None;
    let relevant = &baseline["relevant_flow"];
    let mut runs_short = false;
    if let (Some(flow), Some(required_runs)) = (relevant["flow"].as_str(), relevant["required_runs"].as_i64()) {
        let (runs_now, abandoned) = flow_runs_of(tx, project_id, &environments, &platforms, fix_release.as_deref(), flow, None).await?;
        let runs_since = (runs_now - relevant["eligible_runs_at_resolve"].as_i64().unwrap_or(0)).max(0);
        out["relevant_traffic"] = json!({ "flow": flow, "required_runs": required_runs, "runs_since_fix": runs_since,
                                          "remaining_runs": (required_runs - runs_since).max(0), "abandoned_runs_not_counted": abandoned,
                                          "affected_runs_before": relevant["affected_runs_before"], "runs_before": relevant["runs_before"] });
        runs_short = runs_since < required_runs;
    }
    let mut lost = false;
    if let Some(at) = resolved_at {
        let (refused, sdk) = lost_since(tx, project_id, &environments, &platforms, at).await?;
        let events_since = (now.events - baseline["eligible_at_resolve"]["events"].as_i64().unwrap_or(0)).max(0);
        let sdk_material = sdk > 0 && sdk as f64 >= argus_domain::health::MATERIAL_LOSS_SHARE * (events_since + sdk) as f64;
        // Refused operation events matter where runs are what is counted.
        lost = sdk_material || (relevant["flow"].is_string() && refused > 0);
        out["coverage"] = json!({ "domain_events_refused_since_fix": refused, "sdk_dropped_since_fix": sdk, "telemetry_loss": lost });
    }
    // Lost telemetry is named whenever the fix is not settled: more traffic alone would not do.
    if lost && matches!(fix_state, rules::FixState::Verified | rules::FixState::AwaitingTraffic) {
        fix_state = rules::FixState::AwaitingTraffic;
        held_back = Some("telemetry_loss");
    } else if fix_state == rules::FixState::Verified && runs_short {
        fix_state = rules::FixState::AwaitingTraffic;
        held_back = Some("relevant_traffic");
    }
    out["state"] = json!(fix_state.as_str());
    out["held_back_by"] = json!(held_back);
    out["basis"] = baseline["basis"].clone();
    out["scopes"] = json!(
        environments
            .iter()
            .zip(&platforms)
            .map(|(e, p)| json!({ "environment": Some(e).filter(|e| !e.is_empty()), "platform": Some(p).filter(|p| !p.is_empty()) }))
            .collect::<Vec<_>>()
    );
    out["pre_fix"] = json!({ "affected": baseline["affected_before"], "exposure": baseline["exposure_before"] });
    out["required_exposure"] = json!(required);
    out["exposure_since_fix"] = json!(since);
    out["remaining_exposure"] = json!(required.zip(since).map(|(r, s)| (r - s).max(0)));
    out["recurrence"] = Value::Null;
    out["reason"] = json!(match fix_state {
        _ if held_back == Some("relevant_traffic") =>
            "Enough sessions since the fix, but too few runs of the flow the issue happened in: traffic that never ran that flow cannot show the fix works.",
        _ if held_back == Some("telemetry_loss") =>
            "Enough traffic since the fix, but telemetry was lost since then (operation events refused by a quota, or events dropped by SDKs): a recurrence, or the runs that would show the fix, may be among what was lost.",
        rules::FixState::Recurred => "The issue occurred again after it was resolved, in the fixed release or a later one.",
        rules::FixState::Verified => "The fixed release (and later ones) carried the required traffic since the fix without a single recurrence.",
        _ if required.is_none() =>
            "No pre-fix rate is known for this issue (its releases reported no sessions or telemetry to measure against), so the traffic that would verify the fix cannot be defined.",
        _ if fix_release.is_some() && fix_release_first_seen.is_none() => "The fix release has not reported any event yet.",
        _ => "The fixed release (and later ones) have not carried the required traffic yet.",
    });
    if recurred {
        let hit = sqlx::query(
            "SELECT jsonb_build_object('release', ri.release, 'environment', NULLIF(ri.environment, ''), 'platform', NULLIF(ri.platform, ''),
                                       'regressed_at', ri.regressed_at, 'event_id', ri.regressed_event_id)
             FROM release_issues ri
             WHERE ri.project_id = $1 AND ri.issue_id = $2 AND ri.regressed_at IS NOT NULL AND ($3::timestamptz IS NULL OR ri.regressed_at >= $3)
             ORDER BY ri.regressed_at DESC LIMIT 1",
        )
        .bind(project_id)
        .bind(issue_id)
        .bind(resolved_at)
        .fetch_optional(&mut **tx)
        .await?;
        out["recurrence"] = hit.map(|r| r.get::<Value, _>(0)).unwrap_or(Value::Null);
    }
    Ok(Some(out))
}

/// Fix verification of the most recently resolved issues (resolved or reopened after a fix).
pub async fn list_fix_verifications(tx: &mut Tx, project_id: Uuid, limit: i64) -> Result<Vec<Value>> {
    let ids: Vec<Uuid> = sqlx::query(
        "SELECT id FROM issues
         WHERE project_id = $1 AND merged_into IS NULL AND (state = 'resolved' OR (state = 'regressed' AND fix_baseline IS NOT NULL))
         ORDER BY resolved_at DESC NULLS LAST, id DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit.clamp(1, MAX_FIX_VERIFICATIONS))
    .fetch_all(&mut **tx)
    .await?
    .iter()
    .map(|r| r.get("id"))
    .collect();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(v) = fix_verification(tx, project_id, id).await? {
            out.push(v);
        }
    }
    Ok(out)
}

/// Per-release verdict counts for the release list.
pub async fn release_summaries(tx: &mut Tx, project_id: Uuid) -> Result<Value> {
    let row = sqlx::query(
        r#"
        SELECT COALESCE(jsonb_object_agg(s.release, s.j), '{}'::jsonb) FROM (
          SELECT rs.release, jsonb_agg(jsonb_build_object(
                   'environment', NULLIF(rs.environment, ''), 'platform', NULLIF(rs.platform, ''), 'status', rs.status,
                   'baseline_release', rs.baseline_release, 'counts', rs.summary -> 'counts', 'summary', rs.summary) ORDER BY rs.environment, rs.platform) AS j
          FROM release_scopes rs WHERE rs.project_id = $1 GROUP BY rs.release) s
        "#,
    )
    .bind(project_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.get(0))
}

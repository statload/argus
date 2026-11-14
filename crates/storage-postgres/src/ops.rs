//! Operator alarms (docs/adr/0027): worker lag, failing / timing-out / dead-lettered jobs, lost
//! leases, artifact and symbolication errors, disk. The database side is read here
//! ([`Db::alarm_inputs`]); [`evaluate`] is a pure function of those inputs and the thresholds,
//! so every alarm is testable without waiting for a real backlog. `argus alarms` adds the disk
//! of the data directory; the host side (`install.sh alarm-check`) adds the host's disks and the
//! backup's freshness, and delivers.
//!
//! Installation-wide by design: these are operator numbers, never part of a project's answer.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use crate::job_metrics::{JobMetricsReport, MetricsScope};
use crate::jobs::{Lane, LaneStats};
use crate::{Db, Result};

/// Thresholds. Defaults are chosen from the lanes' purpose (docs/adr/0027 §Alarms).
#[derive(Debug, Clone, Serialize)]
pub struct AlarmThresholds {
    /// Window the rates are computed over.
    pub window_secs: i64,
    /// Oldest due job of the lane older than this: the lane is behind.
    pub lag_secs: [(Lane, f64); 5],
    /// Failed attempts / attempts of a lane above this (with at least `min_attempts`).
    pub failure_ratio: f64,
    pub min_attempts: i64,
    /// Error / crash events whose symbolication failed or hit an invalid artifact, above this
    /// share of the project's errors in the window (with at least `min_attempts` errors).
    pub symbolication_failure_ratio: f64,
    /// Share of a project's errors that waited for a missing artifact: a warning (the upload
    /// step of a build is broken, or the app reports a set that was never uploaded).
    pub missing_artifact_ratio: f64,
    /// Used share of the data directory's file system, percent.
    pub disk_used_pct: f64,
}

impl Default for AlarmThresholds {
    fn default() -> Self {
        AlarmThresholds {
            window_secs: 900,
            // Event processing is what a user waits on ("why don't I see my error?"); triage and
            // background work are minutes-long by design and debounced by 30 s.
            lag_secs: [(Lane::Event, 60.0), (Lane::Symbolication, 300.0), (Lane::Alert, 120.0), (Lane::Triage, 1800.0), (Lane::Background, 900.0)],
            failure_ratio: 0.10,
            min_attempts: 20,
            symbolication_failure_ratio: 0.05,
            missing_artifact_ratio: 0.50,
            disk_used_pct: 85.0,
        }
    }
}

impl AlarmThresholds {
    pub fn lag_of(&self, lane: Lane) -> f64 {
        self.lag_secs.iter().find(|(l, _)| *l == lane).map_or(f64::INFINITY, |(_, s)| *s)
    }
}

/// Symbolication outcomes of one project's error / crash events received in the window.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProjectSymbolication {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub project: String,
    pub errors: i64,
    pub failed: i64,
    pub invalid_artifact: i64,
    pub missing_artifact: i64,
    /// Artifact files refused at upload (corrupt, wrong debug id, …) in sets created in the window.
    pub artifacts_rejected: i64,
}

/// The data directory's file system.
#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
pub struct DiskUsage {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl DiskUsage {
    pub fn used_pct(&self) -> f64 {
        if self.total_bytes == 0 {
            return 0.0;
        }
        100.0 * (self.total_bytes.saturating_sub(self.free_bytes)) as f64 / self.total_bytes as f64
    }
}

/// An hour of the last two in which a flood cap of the project held new issues or alerts back
/// (docs/adr/0034 §1).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProjectFlood {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub project: String,
    pub window_start: DateTime<Utc>,
    /// `project_new_issues`, `subject_alerts`, …: every cap that held something in the hour.
    pub caps: Vec<String>,
    pub events_held: i64,
    pub alerts_held: i64,
    pub top_subject: Option<String>,
}

/// A project's artifact storage against its quota (docs/adr/0034 §3).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProjectArtifactStorage {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub project: String,
    pub used_bytes: i64,
    pub quota_bytes: i64,
    /// Builds the quota evicted in the alarm window.
    pub evicted_in_window: i64,
}

/// What the database says, read in one go.
#[derive(Debug, Clone, Serialize)]
pub struct AlarmInputs {
    pub at: DateTime<Utc>,
    pub lanes: Vec<LaneStats>,
    pub metrics: JobMetricsReport,
    pub symbolication: Vec<ProjectSymbolication>,
    pub floods: Vec<ProjectFlood>,
    pub artifact_storage: Vec<ProjectArtifactStorage>,
    /// Release × apps with traffic whose monitoring check is `not_proven`
    /// (docs/adr/0038), as `Db::monitoring_alarms` returns them.
    pub monitoring: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Ok,
    Warn,
    Alarm,
}

/// One check's verdict.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Alarm {
    /// Stable name, e.g. `worker_lag.event`, `dead_letters`, `symbolication.<project id>`.
    pub check: String,
    pub level: Level,
    pub summary: String,
    /// The measured value and the threshold it was compared with.
    pub value: Option<f64>,
    pub threshold: Option<f64>,
    /// What to do about it (only when not ok).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

fn ok(check: impl Into<String>, summary: impl Into<String>, value: Option<f64>, threshold: Option<f64>) -> Alarm {
    Alarm { check: check.into(), level: Level::Ok, summary: summary.into(), value, threshold, fix: None }
}

/// Every check, ok ones included (an operator sees what was looked at).
pub fn evaluate(i: &AlarmInputs, disk: Option<DiskUsage>, t: &AlarmThresholds) -> Vec<Alarm> {
    let mut out = Vec::new();
    let window_min = t.window_secs as f64 / 60.0;

    // 1. Worker lag: the oldest due job of each lane.
    for l in &i.lanes {
        let limit = t.lag_of(l.lane);
        let age = l.oldest_due_age_secs.unwrap_or(0.0);
        let check = format!("worker_lag.{}", l.lane.as_str());
        if age > limit {
            out.push(Alarm {
                check,
                level: Level::Alarm,
                summary: format!("{} lane: {} job(s) due, the oldest waiting {:.0} s (limit {:.0} s); {} running", l.lane.as_str(), l.due, age, limit, l.running),
                value: Some(age),
                threshold: Some(limit),
                fix: Some(if l.running == 0 {
                    "No job of this lane is running: is the worker up (`docker compose ps worker`, its log)? A lane with 0 slots needs another worker.".into()
                } else {
                    "The lane is busy but not keeping up: see `argus jobs metrics` for its run times; add slots (ARGUS_WORKER_*_CONCURRENCY) or CPU, or `argus capacity`.".into()
                }),
            });
        } else {
            out.push(ok(check, format!("{} lane: {} due, oldest {:.0} s (limit {:.0} s)", l.lane.as_str(), l.due, age, limit), Some(age), Some(limit)));
        }
    }

    // 2. Failures, timeouts and lost leases per lane over the window.
    for lane in i.metrics.lanes() {
        let check = format!("job_failures.{}", lane.lane.as_str());
        let attempts = lane.started.max(lane.completed + lane.failed);
        let ratio = if attempts > 0 { lane.failed as f64 / attempts as f64 } else { 0.0 };
        if attempts >= t.min_attempts && ratio > t.failure_ratio {
            out.push(Alarm {
                check,
                level: Level::Alarm,
                summary: format!(
                    "{} lane: {} of {} attempts failed in the last {:.0} min ({:.0} %; {} timed out, {} panicked)",
                    lane.lane.as_str(),
                    lane.failed,
                    attempts,
                    window_min,
                    ratio * 100.0,
                    lane.timed_out,
                    lane.panicked
                ),
                value: Some(ratio),
                threshold: Some(t.failure_ratio),
                fix: Some(
                    "The worker log names each failure (`job failed`, with the error); `argus jobs dead` shows the ones that ran out of attempts.".into(),
                ),
            });
        } else {
            out.push(ok(
                check,
                format!("{} lane: {} failed of {} attempts in {:.0} min", lane.lane.as_str(), lane.failed, attempts, window_min),
                Some(ratio),
                Some(t.failure_ratio),
            ));
        }
        if lane.lease_expired > 0 || lane.lease_lost > 0 {
            out.push(Alarm {
                check: format!("lease_loss.{}", lane.lane.as_str()),
                level: Level::Warn,
                summary: format!(
                    "{} lane: {} job(s) found with an expired lease and {} completion(s) refused for a lost lease in {:.0} min",
                    lane.lane.as_str(),
                    lane.lease_expired,
                    lane.lease_lost,
                    window_min
                ),
                value: Some((lane.lease_expired + lane.lease_lost) as f64),
                threshold: Some(0.0),
                fix: Some("A worker died or was killed mid-job (out of memory? `docker compose ps`, `dmesg`), or stalled longer than the lease (120 s) without a heartbeat (database unreachable).".into()),
            });
        }
    }

    // 3. Dead letters added in the window.
    let dead: i64 = i.metrics.kinds.iter().map(|k| k.dead).sum();
    if dead > 0 {
        let kinds: Vec<String> = i.metrics.kinds.iter().filter(|k| k.dead > 0).map(|k| format!("{} {}", k.dead, k.kind)).collect();
        out.push(Alarm {
            check: "dead_letters".into(),
            level: Level::Alarm,
            summary: format!("{dead} job(s) dead-lettered in the last {window_min:.0} min: {}", kinds.join(", ")),
            value: Some(dead as f64),
            threshold: Some(0.0),
            fix: Some("`argus jobs dead` shows each reason; after fixing the cause, `argus jobs rerun <ids>` (safe to repeat).".into()),
        });
    } else {
        out.push(ok("dead_letters", format!("no job dead-lettered in the last {window_min:.0} min"), Some(0.0), Some(0.0)));
    }
    let total_dead: i64 = i.lanes.iter().map(|l| l.dead).sum();
    if total_dead > 0 {
        out.push(Alarm {
            check: "dead_letters.waiting".into(),
            level: Level::Warn,
            summary: format!("{total_dead} dead-lettered job(s) wait for a decision (kept 30 days)"),
            value: Some(total_dead as f64),
            threshold: Some(0.0),
            fix: Some("`argus jobs dead`; re-run with `argus jobs rerun`, or leave them to expire.".into()),
        });
    }

    // 4. Artifacts and symbolication, per project.
    let mut sym_ok = true;
    for p in &i.symbolication {
        let broken = p.failed + p.invalid_artifact;
        let ratio = if p.errors > 0 { broken as f64 / p.errors as f64 } else { 0.0 };
        if p.errors >= t.min_attempts && ratio > t.symbolication_failure_ratio {
            sym_ok = false;
            out.push(Alarm {
                check: format!("symbolication.{}", p.project_id),
                level: Level::Alarm,
                summary: format!(
                    "project {}: {} of {} errors in {:.0} min could not be symbolicated ({} failed, {} invalid artifact)",
                    p.project, broken, p.errors, window_min, p.failed, p.invalid_artifact
                ),
                value: Some(ratio),
                threshold: Some(t.symbolication_failure_ratio),
                fix: Some(
                    "`GET /api/v1/projects/<project>/events/<id>/symbolication` says why for one event; `argus artifacts status` for the build's set.".into(),
                ),
            });
        }
        let missing = if p.errors > 0 { p.missing_artifact as f64 / p.errors as f64 } else { 0.0 };
        if p.errors >= t.min_attempts && missing > t.missing_artifact_ratio {
            sym_ok = false;
            out.push(Alarm {
                check: format!("missing_artifacts.{}", p.project_id),
                level: Level::Warn,
                summary: format!(
                    "project {}: {} of {} errors in {:.0} min wait for an artifact that was never uploaded",
                    p.project, p.missing_artifact, p.errors, window_min
                ),
                value: Some(missing),
                threshold: Some(t.missing_artifact_ratio),
                fix: Some("The build's upload step did not run or used another artifact set id (`argus-build doctor` in the app).".into()),
            });
        }
        if p.artifacts_rejected > 0 {
            sym_ok = false;
            out.push(Alarm {
                check: format!("artifact_uploads.{}", p.project_id),
                level: Level::Alarm,
                summary: format!(
                    "project {}: {} artifact file(s) refused at upload in {:.0} min (corrupt or not matching their manifest)",
                    p.project, p.artifacts_rejected, window_min
                ),
                value: Some(p.artifacts_rejected as f64),
                threshold: Some(0.0),
                fix: Some("`argus artifacts status --set <id>` names each refused file and why; the CI upload log has the same.".into()),
            });
        }
    }
    if sym_ok {
        let errors: i64 = i.symbolication.iter().map(|p| p.errors).sum();
        out.push(ok(
            "symbolication",
            format!("{errors} error(s) in {window_min:.0} min; no artifact or symbolication failures above the thresholds"),
            None,
            None,
        ));
    }

    // 5. Flood caps that held something back in the current or the previous hour.
    if i.floods.is_empty() {
        out.push(ok("flood", "no flood cap held new issues or alerts in the last two hours", Some(0.0), Some(0.0)));
    }
    for f in &i.floods {
        let who = f.top_subject.as_deref().map_or_else(String::new, |s| format!("; most new issues from subject {s}"));
        out.push(Alarm {
            check: format!("flood.{}", f.project_id),
            level: Level::Warn,
            summary: format!(
                "project {}: flood cap {} reached in the hour from {} UTC: {} error(s) stored without opening an issue, {} alert(s) held{who}",
                f.project,
                f.caps.join(", "),
                f.window_start.format("%H:%M"),
                f.events_held,
                f.alerts_held
            ),
            value: Some(f.events_held as f64),
            threshold: Some(0.0),
            fix: Some(
                "`GET /api/v1/projects/<project>/stats/flood` (Data intake) lists the held errors and subjects. A public key in a flood? Rotate the ingest key; a real incident? Raise the caps (ingest settings `flood`); held errors join their issues when their fingerprint returns."
                    .into(),
            ),
        });
    }

    // 6. Artifact storage against each project's quota: a warning before uploads have to evict.
    for a in &i.artifact_storage {
        let share = if a.quota_bytes > 0 { a.used_bytes as f64 / a.quota_bytes as f64 } else { 0.0 };
        let gib = |b: i64| b as f64 / (1u64 << 30) as f64;
        let check = format!("artifact_storage.{}", a.project_id);
        let summary = format!(
            "project {}: artifacts take {:.2} of {:.2} GiB ({:.0} %); {} build(s) evicted in {:.0} min",
            a.project,
            gib(a.used_bytes),
            gib(a.quota_bytes),
            share * 100.0,
            a.evicted_in_window,
            window_min
        );
        if share >= argus_domain::artifact_quota::WARN_AT_SHARE || a.evicted_in_window > 0 {
            out.push(Alarm {
                check,
                level: Level::Warn,
                summary,
                value: Some(share),
                threshold: Some(argus_domain::artifact_quota::WARN_AT_SHARE),
                fix: Some(
                    "Uploads evict the oldest builds (those of releases without recent events first) once the quota is full; raise `artifact_storage.quota_bytes` in the project's ingest settings, or leave emulator ABIs out of the build upload (the default)."
                        .into(),
                ),
            });
        } else {
            out.push(ok(check, summary, Some(share), Some(argus_domain::artifact_quota::WARN_AT_SHARE)));
        }
    }

    // 7. Releases live with traffic whose monitoring is not proven (docs/adr/0038).
    if i.monitoring.is_empty() {
        out.push(ok("monitoring", "every release with traffic in the last hour is proven, or still being checked", Some(0.0), Some(0.0)));
    }
    for m in &i.monitoring {
        let text = |k: &str| m[k].as_str().unwrap_or("");
        let not_proven = text("state") == "not_proven";
        let fix = m["parts"].as_array().into_iter().flatten().find(|p| p["status"] == "missing").and_then(|p| p["fix"].as_str()).map(str::to_string);
        out.push(Alarm {
            check: format!("monitoring.{}.{}.{}", m["project_id"].as_str().unwrap_or(""), text("release"), m["platform"].as_str().unwrap_or("app")),
            level: if not_proven { Level::Alarm } else { Level::Warn },
            summary: format!("project {}: release {} ({}) — {}", text("project"), text("release"), m["platform"].as_str().unwrap_or("app"), text("summary")),
            value: None,
            threshold: None,
            fix: Some(fix.unwrap_or_else(|| {
                format!("`GET /api/v1/projects/{}/releases/{}/monitoring` lists each part and what to do.", text("project"), text("release"))
            })),
        });
    }

    // 8. Disk of the data directory.
    match disk {
        Some(d) => {
            let used = d.used_pct();
            let summary = format!("data directory file system {used:.0} % used, {:.1} GiB free", d.free_bytes as f64 / (1u64 << 30) as f64);
            if used >= t.disk_used_pct {
                out.push(Alarm {
                    check: "disk".into(),
                    level: Level::Alarm,
                    summary,
                    value: Some(used),
                    threshold: Some(t.disk_used_pct),
                    fix: Some("Grow the volume, or lower the retention (ARGUS_RETENTION_*_DAYS) / sample (project ingest settings); `argus capacity` says what each costs.".into()),
                });
            } else {
                out.push(ok("disk", summary, Some(used), Some(t.disk_used_pct)));
            }
        }
        None => out.push(Alarm {
            check: "disk".into(),
            level: Level::Warn,
            summary: "the data directory's file system could not be read".into(),
            value: None,
            threshold: Some(t.disk_used_pct),
            fix: Some("Run where ARGUS_DATA_DIR exists (the worker container), or rely on `install.sh disk-check` on the host.".into()),
        }),
    }
    out
}

impl Db {
    /// Everything [`evaluate`] reads, for the last `window_secs`. Error counts are read tenant by
    /// tenant (row level security binds the runtime role to one tenant per transaction).
    pub async fn alarm_inputs(&self, window_secs: i64) -> Result<AlarmInputs> {
        let at = Utc::now();
        let lanes = self.lane_stats().await?;
        let metrics = self.job_metrics(MetricsScope::Installation, window_secs).await?;
        let since = at - chrono::TimeDelta::seconds(window_secs);
        let mut symbolication = Vec::new();
        let (mut floods, mut artifact_storage) = (Vec::new(), Vec::new());
        for tenant in self.list_tenant_ids().await? {
            symbolication.extend(self.project_symbolication(tenant, None, since).await?);
            floods.extend(self.project_floods(tenant, None, at).await?);
            artifact_storage.extend(self.project_artifact_storage(tenant, None, since).await?);
        }
        let mut monitoring = Vec::new();
        for tenant in self.list_tenant_ids().await? {
            monitoring.extend(self.monitoring_alarms(tenant, None, at - chrono::TimeDelta::hours(1)).await?);
        }
        Ok(AlarmInputs { at, lanes, metrics, symbolication, floods, artifact_storage, monitoring })
    }

    /// [`Self::alarm_inputs`] of ONE project: its own jobs per lane, its job metrics and its errors
    /// only (G15, the dashboard's operator page). Nothing of other projects or of the installation.
    pub async fn project_alarm_inputs(&self, tenant_id: Uuid, project_id: Uuid, window_secs: i64) -> Result<AlarmInputs> {
        let at = Utc::now();
        let lanes = self.lane_stats_of(Some((tenant_id, project_id))).await?;
        let metrics = self.job_metrics(MetricsScope::Project { tenant_id, project_id }, window_secs).await?;
        let since = at - chrono::TimeDelta::seconds(window_secs);
        let symbolication = self.project_symbolication(tenant_id, Some(project_id), since).await?;
        let floods = self.project_floods(tenant_id, Some(project_id), at).await?;
        let artifact_storage = self.project_artifact_storage(tenant_id, Some(project_id), since).await?;
        let monitoring = self.monitoring_alarms(tenant_id, Some(project_id), at - chrono::TimeDelta::hours(1)).await?;
        Ok(AlarmInputs { at, lanes, metrics, symbolication, floods, artifact_storage, monitoring })
    }

    /// Flood trips of the current and the previous hour, per project of one tenant.
    async fn project_floods(&self, tenant: Uuid, project: Option<Uuid>, at: DateTime<Utc>) -> Result<Vec<ProjectFlood>> {
        let mut tx = self.tenant_tx(tenant).await?;
        let projects: Vec<(Uuid, String)> = sqlx::query(
            "SELECT DISTINCT p.id, p.slug FROM projects p JOIN flood_windows w ON w.project_id = p.id
             WHERE w.window_start >= $1 AND w.alerted_at IS NOT NULL AND ($2::uuid IS NULL OR p.id = $2) ORDER BY p.slug",
        )
        .bind(crate::flood::window_of(at) - chrono::TimeDelta::hours(1))
        .bind(project)
        .fetch_all(&mut *tx)
        .await?
        .iter()
        .map(|r| (r.get("id"), r.get("slug")))
        .collect();
        let mut out = Vec::new();
        for (project_id, slug) in projects {
            for t in crate::flood::trips(&mut tx, project_id, at - chrono::TimeDelta::hours(1), at).await? {
                out.push(ProjectFlood {
                    tenant_id: tenant,
                    project_id,
                    project: slug.clone(),
                    window_start: t.window_start,
                    caps: t.caps,
                    events_held: t.events_held,
                    alerts_held: t.alerts_held,
                    top_subject: t.top_subject,
                });
            }
        }
        tx.commit().await?;
        Ok(out)
    }

    /// Artifact storage against the quota, per project of one tenant that stores any artifact.
    async fn project_artifact_storage(&self, tenant: Uuid, project: Option<Uuid>, since: DateTime<Utc>) -> Result<Vec<ProjectArtifactStorage>> {
        let mut tx = self.tenant_tx(tenant).await?;
        let rows = sqlx::query(
            "SELECT p.id, p.slug, p.settings -> 'ingest' AS ingest,
                    COALESCE((SELECT sum(size) FROM blobs b WHERE b.project_id = p.id), 0)::bigint AS used,
                    (SELECT count(*) FROM artifact_sets s WHERE s.project_id = p.id AND s.evicted_at >= $1) AS evicted
             FROM projects p
             WHERE ($2::uuid IS NULL OR p.id = $2) AND EXISTS (SELECT 1 FROM artifact_sets s WHERE s.project_id = p.id)
             ORDER BY p.slug",
        )
        .bind(since)
        .bind(project)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows
            .iter()
            .map(|r| {
                let ingest: Option<serde_json::Value> = r.get("ingest");
                let quota = argus_domain::artifact_quota::quota_of_ingest_settings(ingest.as_ref());
                ProjectArtifactStorage {
                    tenant_id: tenant,
                    project_id: r.get("id"),
                    project: r.get("slug"),
                    used_bytes: r.get("used"),
                    quota_bytes: i64::try_from(quota.quota_bytes).unwrap_or(i64::MAX),
                    evicted_in_window: r.get("evicted"),
                }
            })
            .collect())
    }

    /// Symbolication outcomes per project of one tenant (`project`: only that one).
    async fn project_symbolication(&self, tenant: Uuid, project: Option<Uuid>, since: DateTime<Utc>) -> Result<Vec<ProjectSymbolication>> {
        let mut symbolication = Vec::new();
        {
            let mut tx = self.tenant_tx(tenant).await?;
            let rows = sqlx::query(
                r#"
                SELECT p.id, p.slug,
                       COALESCE(e.errors, 0) AS errors, COALESCE(e.failed, 0) AS failed,
                       COALESCE(e.invalid, 0) AS invalid, COALESCE(e.missing, 0) AS missing,
                       COALESCE(a.rejected, 0) AS rejected
                FROM projects p
                LEFT JOIN (
                  SELECT project_id, count(*) AS errors,
                         count(*) FILTER (WHERE symbolication_status = 'failed') AS failed,
                         count(*) FILTER (WHERE symbolication_status = 'invalid_artifact') AS invalid,
                         count(*) FILTER (WHERE symbolication_status = 'missing_artifact') AS missing
                  FROM error_events WHERE received_at >= $1 GROUP BY project_id
                ) e ON e.project_id = p.id
                LEFT JOIN (
                  SELECT a.project_id, count(*) AS rejected FROM artifacts a JOIN artifact_sets s ON s.id = a.set_id
                  WHERE a.state = 'invalid' AND s.created_at >= $1 GROUP BY a.project_id
                ) a ON a.project_id = p.id
                WHERE (e.errors IS NOT NULL OR a.rejected IS NOT NULL) AND ($2::uuid IS NULL OR p.id = $2)
                ORDER BY p.slug
                "#,
            )
            .bind(since)
            .bind(project)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            for r in rows {
                symbolication.push(ProjectSymbolication {
                    tenant_id: tenant,
                    project_id: r.get("id"),
                    project: r.get("slug"),
                    errors: r.get("errors"),
                    failed: r.get("failed"),
                    invalid_artifact: r.get("invalid"),
                    missing_artifact: r.get("missing"),
                    artifacts_rejected: r.get("rejected"),
                });
            }
        }
        Ok(symbolication)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job_metrics::test_kind;

    fn lane(lane: Lane, due: i64, running: i64, oldest: Option<f64>) -> LaneStats {
        LaneStats { lane, queued: due, due, running, dead: 0, oldest_due_age_secs: oldest }
    }

    fn inputs(lanes: Vec<LaneStats>, kinds: Vec<crate::job_metrics::KindMetrics>, symbolication: Vec<ProjectSymbolication>) -> AlarmInputs {
        let at = Utc::now();
        AlarmInputs {
            at,
            lanes,
            metrics: JobMetricsReport { from: at, to: at, window_secs: 900.0, kinds },
            symbolication,
            floods: vec![],
            artifact_storage: vec![],
            monitoring: vec![],
        }
    }

    fn level(alarms: &[Alarm], check: &str) -> Level {
        alarms.iter().find(|a| a.check == check).unwrap_or_else(|| panic!("no {check}: {alarms:?}")).level
    }

    const DISK_OK: Option<DiskUsage> = Some(DiskUsage { total_bytes: 100, free_bytes: 50 });

    #[test]
    fn a_quiet_healthy_installation_raises_nothing() {
        let a = evaluate(&inputs(Lane::ALL.iter().map(|l| lane(*l, 0, 0, None)).collect(), vec![], vec![]), DISK_OK, &AlarmThresholds::default());
        assert!(a.iter().all(|a| a.level == Level::Ok), "{a:?}");
        assert!(a.iter().any(|a| a.check == "worker_lag.event") && a.iter().any(|a| a.check == "disk"));
    }

    #[test]
    fn worker_lag_names_the_lane_and_whether_anything_runs() {
        let t = AlarmThresholds::default();
        let a = evaluate(&inputs(vec![lane(Lane::Event, 500, 0, Some(61.0)), lane(Lane::Triage, 3, 1, Some(600.0))], vec![], vec![]), DISK_OK, &t);
        assert_eq!(level(&a, "worker_lag.event"), Level::Alarm);
        assert!(a.iter().find(|a| a.check == "worker_lag.event").unwrap().fix.as_deref().unwrap().contains("worker up"));
        // Ten minutes is normal for triage (limit 30 min).
        assert_eq!(level(&a, "worker_lag.triage"), Level::Ok);
    }

    #[test]
    fn failures_dead_letters_and_lease_loss_over_the_window() {
        let t = AlarmThresholds::default();
        let kinds = vec![
            // started, completed, failed, timed_out, panicked, lease_lost, lease_expired, dead
            test_kind(Lane::Symbolication, "process_event:error", [40, 30, 10, 4, 0, 0, 1, 2]),
            test_kind(Lane::Event, "process_event:span", [1000, 999, 1, 0, 0, 0, 0, 0]),
        ];
        let a = evaluate(&inputs(vec![], kinds, vec![]), DISK_OK, &t);
        assert_eq!(level(&a, "job_failures.symbolication"), Level::Alarm);
        assert_eq!(level(&a, "job_failures.event"), Level::Ok);
        assert_eq!(level(&a, "dead_letters"), Level::Alarm);
        assert_eq!(level(&a, "lease_loss.symbolication"), Level::Warn);
        // Few attempts are not a rate.
        let few = vec![test_kind(Lane::Alert, "deliver_alert", [3, 1, 2, 0, 0, 0, 0, 0])];
        assert_eq!(level(&evaluate(&inputs(vec![], few, vec![]), DISK_OK, &t), "job_failures.alert"), Level::Ok);
    }

    #[test]
    fn artifact_and_symbolication_errors_are_per_project() {
        let p = |errors, failed, invalid, missing, rejected| ProjectSymbolication {
            tenant_id: Uuid::nil(),
            project_id: Uuid::from_u128(7),
            project: "web".into(),
            errors,
            failed,
            invalid_artifact: invalid,
            missing_artifact: missing,
            artifacts_rejected: rejected,
        };
        let t = AlarmThresholds::default();
        let a = evaluate(&inputs(vec![], vec![], vec![p(100, 3, 4, 60, 1)]), DISK_OK, &t);
        let id = Uuid::from_u128(7);
        assert_eq!(level(&a, &format!("symbolication.{id}")), Level::Alarm);
        assert_eq!(level(&a, &format!("missing_artifacts.{id}")), Level::Warn);
        assert_eq!(level(&a, &format!("artifact_uploads.{id}")), Level::Alarm);
        let fine = evaluate(&inputs(vec![], vec![], vec![p(100, 1, 0, 2, 0)]), DISK_OK, &t);
        assert_eq!(level(&fine, "symbolication"), Level::Ok);
    }

    #[test]
    fn flood_trips_and_artifact_storage_warn_before_the_quota_is_reached() {
        let t = AlarmThresholds::default();
        let id = Uuid::from_u128(9);
        let mut i = inputs(vec![], vec![], vec![]);
        assert_eq!(level(&evaluate(&i, DISK_OK, &t), "flood"), Level::Ok);
        i.floods.push(ProjectFlood {
            tenant_id: Uuid::nil(),
            project_id: id,
            project: "web".into(),
            window_start: Utc::now(),
            caps: vec!["project_new_issues".into()],
            events_held: 100,
            alerts_held: 3,
            top_subject: Some("u-1".into()),
        });
        let storage = |used: i64, evicted: i64| ProjectArtifactStorage {
            tenant_id: Uuid::nil(),
            project_id: id,
            project: "web".into(),
            used_bytes: used,
            quota_bytes: 1000,
            evicted_in_window: evicted,
        };
        i.artifact_storage = vec![storage(500, 0)];
        let a = evaluate(&i, DISK_OK, &t);
        assert_eq!(level(&a, &format!("flood.{id}")), Level::Warn);
        assert!(a.iter().find(|a| a.check == format!("flood.{id}")).unwrap().summary.contains("100 error(s) stored"));
        assert_eq!(level(&a, &format!("artifact_storage.{id}")), Level::Ok);
        i.artifact_storage = vec![storage(800, 0)];
        assert_eq!(level(&evaluate(&i, DISK_OK, &t), &format!("artifact_storage.{id}")), Level::Warn, "at 80 %, before the quota is reached");
        i.artifact_storage = vec![storage(100, 2)];
        assert_eq!(level(&evaluate(&i, DISK_OK, &t), &format!("artifact_storage.{id}")), Level::Warn, "evictions in the window");
    }

    #[test]
    fn disk_over_the_threshold_or_unreadable() {
        let t = AlarmThresholds::default();
        let full = evaluate(&inputs(vec![], vec![], vec![]), Some(DiskUsage { total_bytes: 100, free_bytes: 10 }), &t);
        assert_eq!(level(&full, "disk"), Level::Alarm);
        assert_eq!(level(&evaluate(&inputs(vec![], vec![], vec![]), None, &t), "disk"), Level::Warn);
    }
}

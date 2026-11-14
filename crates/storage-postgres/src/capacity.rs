//! Capacity report (docs/adr/0027): from this installation's own numbers and, when given, a
//! measured load profile of the machine shape (`scripts/capacity-load`), what the retention and
//! sampling settings cost and when the server must grow.
//!
//! Every statement carries its basis: the measured numbers it was computed from, each named with
//! its source (`instance` = read from this database now, `profile:<run id>` = the load
//! measurement). Where a number is missing the report says so instead of assuming one.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::Row;

use crate::job_metrics::{JobMetricsReport, LanePeak, MetricsScope};
use crate::jobs::{Lane, LaneStats};
use crate::ops::DiskUsage;
use crate::{Db, Result};

#[derive(Debug, Clone, Serialize)]
pub struct TableSize {
    /// Table name; event partitions are summed under `events`.
    pub name: String,
    pub total_bytes: i64,
    pub index_bytes: i64,
    /// Planner estimate (`reltuples`), exact enough for sizing.
    pub rows_estimate: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct KindCount {
    pub kind: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DayCount {
    pub day: chrono::NaiveDate,
    pub count: i64,
}

/// The instance's own numbers, read now.
#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub at: DateTime<Utc>,
    pub database_bytes: i64,
    /// Bytes of WAL written since the cluster was initialised (`pg_current_wal_lsn`).
    pub wal_position_bytes: f64,
    pub tables: Vec<TableSize>,
    /// Events received in the last 24 h, per kind (exact).
    pub events_24h: Vec<KindCount>,
    /// Events received per UTC day, the last 8 days (today partial).
    pub events_per_day: Vec<DayCount>,
    /// Stored artifact bytes and files (the blob store's index).
    pub artifact_bytes: i64,
    pub artifact_files: i64,
    pub lanes: Vec<LaneStats>,
    pub job_metrics_24h: JobMetricsReport,
    pub lane_peaks_7d: Vec<LanePeak>,
    /// Projects with ingest limits or sampling configured: `{project, settings}`.
    pub ingest_settings: Vec<Value>,
}

impl Snapshot {
    fn table(&self, name: &str) -> Option<&TableSize> {
        self.tables.iter().find(|t| t.name == name)
    }
    pub fn events_last_24h(&self) -> i64 {
        self.events_24h.iter().map(|k| k.count).sum()
    }
}

impl Db {
    /// Reads the [`Snapshot`]. Event and artifact counts are read tenant by tenant (row level
    /// security); sizes come from the catalog. A few seconds on a large installation: an
    /// operator command, not a request path.
    pub async fn capacity_snapshot(&self) -> Result<Snapshot> {
        let at = Utc::now();
        let r = sqlx::query("SELECT pg_database_size(current_database())::int8 AS db, pg_wal_lsn_diff(pg_current_wal_lsn(), '0/0')::float8 AS wal")
            .fetch_one(self.pool())
            .await?;
        let (database_bytes, wal_position_bytes): (i64, f64) = (r.get("db"), r.get("wal"));
        let rows = sqlx::query(
            r#"
            SELECT CASE WHEN c.relispartition AND p.relname = 'events' THEN 'events' ELSE c.relname::text END AS name,
                   sum(pg_total_relation_size(c.oid))::int8 AS total, sum(pg_indexes_size(c.oid))::int8 AS idx,
                   sum(GREATEST(c.reltuples, 0))::int8 AS rows
            FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            LEFT JOIN pg_inherits i ON i.inhrelid = c.oid LEFT JOIN pg_class p ON p.oid = i.inhparent
            WHERE n.nspname = 'public' AND c.relkind = 'r'
            GROUP BY 1 ORDER BY 2 DESC
            "#,
        )
        .fetch_all(self.pool())
        .await?;
        let tables = rows
            .iter()
            .map(|r| TableSize { name: r.get("name"), total_bytes: r.get("total"), index_bytes: r.get("idx"), rows_estimate: r.get("rows") })
            .collect();

        let mut kinds: std::collections::BTreeMap<String, i64> = Default::default();
        let mut days: std::collections::BTreeMap<chrono::NaiveDate, i64> = Default::default();
        let (mut artifact_bytes, mut artifact_files) = (0i64, 0i64);
        let mut ingest_settings = Vec::new();
        for tenant in self.list_tenant_ids().await? {
            let mut tx = self.tenant_tx(tenant).await?;
            for r in sqlx::query("SELECT kind, count(*)::int8 AS n FROM events WHERE received_at >= now() - interval '24 hours' GROUP BY kind")
                .fetch_all(&mut *tx)
                .await?
            {
                *kinds.entry(r.get("kind")).or_default() += r.get::<i64, _>("n");
            }
            for r in sqlx::query(
                "SELECT (received_at AT TIME ZONE 'UTC')::date AS day, count(*)::int8 AS n FROM events
                 WHERE received_at >= date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' - interval '7 days' GROUP BY 1",
            )
            .fetch_all(&mut *tx)
            .await?
            {
                *days.entry(r.get("day")).or_default() += r.get::<i64, _>("n");
            }
            let b = sqlx::query("SELECT COALESCE(sum(size), 0)::int8 AS bytes, count(*)::int8 AS n FROM blobs").fetch_one(&mut *tx).await?;
            artifact_bytes += b.get::<i64, _>("bytes");
            artifact_files += b.get::<i64, _>("n");
            for r in sqlx::query(
                "SELECT slug, settings -> 'ingest' AS s FROM projects WHERE settings ? 'ingest' AND settings -> 'ingest' <> '{}'::jsonb ORDER BY slug",
            )
            .fetch_all(&mut *tx)
            .await?
            {
                ingest_settings.push(serde_json::json!({ "project": r.get::<String, _>("slug"), "settings": r.get::<Value, _>("s") }));
            }
            tx.commit().await?;
        }
        Ok(Snapshot {
            at,
            database_bytes,
            wal_position_bytes,
            tables,
            events_24h: kinds.into_iter().map(|(kind, count)| KindCount { kind, count }).collect(),
            events_per_day: days.into_iter().map(|(day, count)| DayCount { day, count }).collect(),
            artifact_bytes,
            artifact_files,
            lanes: self.lane_stats().await?,
            job_metrics_24h: self.job_metrics(MetricsScope::Installation, 24 * 3600).await?,
            lane_peaks_7d: self.job_lane_peaks(7 * 24 * 3600).await?,
            ingest_settings,
        })
    }
}

/// The settings the report evaluates (what the worker runs with).
#[derive(Debug, Clone, Serialize)]
pub struct Settings {
    pub timeline_days: i64,
    pub error_days: i64,
    pub slots: Vec<(Lane, usize)>,
    pub disk_alarm_pct: f64,
}

/// One number a statement rests on.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Basis {
    /// `instance` or `profile:<run id>`.
    pub source: String,
    pub name: String,
    pub value: f64,
    pub unit: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// A fact, nothing to do.
    Info,
    /// Within limits, but the margin is small or the data is thin.
    Watch,
    /// Act now (or by the date given).
    Act,
    /// Cannot be answered from what was measured.
    NotMeasured,
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub topic: String,
    pub verdict: Verdict,
    pub statement: String,
    pub basis: Vec<Basis>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub at: DateTime<Utc>,
    pub settings: Settings,
    pub profile: Option<String>,
    pub findings: Vec<Finding>,
}

const GIB: f64 = (1u64 << 30) as f64;
/// Below this many retained events, the instance's all-in bytes per event is dominated by fixed
/// overhead (catalog, empty indexes): the profile's measurement is used instead.
const MIN_EVENTS_FOR_INSTANCE_SIZE: i64 = 10_000;
/// Busy share of a lane's slots, or of the measured sustained rate, above which the report
/// says "grow": queueing delay rises steeply past ~70 % utilisation (M/M/c), and the peak minute
/// is already an average over 60 s.
const GROW_AT_UTILISATION: f64 = 0.70;
/// Kinds the server may sample (docs/protocol/wire-v1.md §12).
const SAMPLEABLE: [&str; 5] = ["domain", "network", "navigation", "lifecycle", "span"];

fn b(source: &str, name: &str, value: f64, unit: &str) -> Basis {
    Basis { source: source.into(), name: name.into(), value, unit: unit.into() }
}

fn num(v: &Value, path: &[&str]) -> Option<f64> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_f64()
}

/// Builds the report. `profile` is the `capacity_profile` object a load run wrote
/// (`scripts/capacity-load`), measured on the machine shape this server runs on.
pub fn report(s: &Snapshot, disk: Option<DiskUsage>, settings: Settings, profile: Option<&Value>) -> Report {
    let mut f = Vec::new();
    let psrc = profile.and_then(|p| p.get("run_id")).and_then(Value::as_str).map(|id| format!("profile:{id}"));
    let psrc_s = psrc.clone().unwrap_or_else(|| "profile".into());

    // --- Traffic -----------------------------------------------------------------------------
    let day = s.events_last_24h();
    let full_days: Vec<&DayCount> = s.events_per_day.iter().filter(|d| d.day < s.at.date_naive()).collect();
    let busiest_day = full_days.iter().map(|d| d.count).max().unwrap_or(0);
    let mut by_kind: Vec<&KindCount> = s.events_24h.iter().collect();
    by_kind.sort_by_key(|k| std::cmp::Reverse(k.count));
    f.push(Finding {
        topic: "traffic".into(),
        verdict: if day == 0 { Verdict::NotMeasured } else { Verdict::Info },
        statement: if day == 0 {
            "No event was received in the last 24 h: traffic, growth and headroom cannot be computed from this instance.".into()
        } else {
            format!(
                "{day} events in the last 24 h ({:.2}/s on average); busiest full day of the last 7: {busiest_day}. By kind: {}.",
                day as f64 / 86_400.0,
                by_kind.iter().map(|k| format!("{} {} ({:.0} %)", k.kind, k.count, 100.0 * k.count as f64 / day as f64)).collect::<Vec<_>>().join(", ")
            )
        },
        basis: std::iter::once(b("instance", "events_24h", day as f64, "events"))
            .chain(std::iter::once(b("instance", "busiest_day_7d", busiest_day as f64, "events")))
            .chain(by_kind.iter().map(|k| b("instance", &format!("events_24h.{}", k.kind), k.count as f64, "events")))
            .collect(),
    });

    // --- Storage per event ----------------------------------------------------------------------
    let events_rows = s.table("events").map_or(0, |t| t.rows_estimate);
    let (per_event, per_event_basis) = if events_rows >= MIN_EVENTS_FOR_INSTANCE_SIZE {
        let v = s.database_bytes as f64 / events_rows as f64;
        (
            Some(v),
            vec![
                b("instance", "database_bytes", s.database_bytes as f64, "bytes"),
                b("instance", "events_retained", events_rows as f64, "events"),
                b("instance", "bytes_per_event_all_in", v, "bytes"),
            ],
        )
    } else if let Some(v) = profile.and_then(|p| num(p, &["bytes_per_event", "database_all_in"])) {
        (Some(v), vec![b("instance", "events_retained", events_rows as f64, "events"), b(&psrc_s, "bytes_per_event.database_all_in", v, "bytes")])
    } else {
        (None, vec![b("instance", "events_retained", events_rows as f64, "events")])
    };
    let errors_rows = s.table("error_events").map_or(0, |t| t.rows_estimate);
    let per_error = s.table("error_events").filter(|t| t.rows_estimate >= 1_000).map(|t| t.total_bytes as f64 / t.rows_estimate as f64);
    let daily_errors: i64 = s.events_24h.iter().filter(|k| k.kind == "error" || k.kind == "crash").map(|k| k.count).sum();
    match per_event {
        None => f.push(Finding {
            topic: "storage".into(),
            verdict: Verdict::NotMeasured,
            statement: format!(
                "Only {events_rows} events are retained and no load profile was given: bytes per event cannot be measured here. Run scripts/capacity-load on this machine shape and pass --profile."
            ),
            basis: per_event_basis,
        }),
        Some(per_event) => {
            let daily = day as f64 * per_event;
            // Errors stay `error_days`; their extra days beyond the timeline cost the error row.
            let extra_error_days = (settings.error_days - settings.timeline_days).max(0) as f64;
            let daily_error_bytes = per_error.map(|p| p * daily_errors as f64);
            let steady = daily * settings.timeline_days as f64 + daily_error_bytes.unwrap_or(0.0) * extra_error_days;
            let mut basis = per_event_basis.clone();
            basis.push(b("instance", "events_24h", day as f64, "events"));
            basis.push(b("instance", "timeline_days", settings.timeline_days as f64, "days"));
            basis.push(b("instance", "error_days", settings.error_days as f64, "days"));
            if let Some(p) = per_error {
                basis.push(b("instance", "error_event_bytes", p, "bytes"));
                basis.push(b("instance", "errors_retained", errors_rows as f64, "events"));
                basis.push(b("instance", "errors_24h", daily_errors as f64, "events"));
            }
            f.push(Finding {
                topic: "storage".into(),
                verdict: Verdict::Info,
                statement: format!(
                    "{per_event:.0} bytes per retained event (database, indexes included); at the last 24 h's traffic the database grows {:.2} GiB/day \
                     until retention removes as much as arrives. Steady state with timeline {} d / errors {} d: {:.1} GiB.{}",
                    daily / GIB,
                    settings.timeline_days,
                    settings.error_days,
                    steady / GIB,
                    if per_error.is_none() && daily_errors > 0 { " (Error rows beyond the timeline are not included: fewer than 1 000 retained to size them.)" } else { "" }
                ),
                basis: basis.clone(),
            });
            f.push(Finding {
                topic: "retention".into(),
                verdict: Verdict::Info,
                statement: format!(
                    "Each day of timeline retention (ARGUS_RETENTION_TIMELINE_DAYS) costs {:.2} GiB at this traffic{}.",
                    daily / GIB,
                    match daily_error_bytes {
                        Some(e) => format!("; each day of error retention beyond it (ARGUS_RETENTION_ERROR_DAYS) {:.3} GiB", e / GIB),
                        None => String::new(),
                    }
                ),
                basis: basis.clone(),
            });
            // Disk: days until the alarm threshold, before the steady state is reached.
            if let Some(d) = disk {
                let usable = d.total_bytes as f64 * settings.disk_alarm_pct / 100.0 - (d.total_bytes - d.free_bytes) as f64;
                let current_data = s.database_bytes as f64 + s.artifact_bytes as f64;
                let to_steady = (steady - s.database_bytes as f64).max(0.0);
                let mut basis = basis.clone();
                basis.push(b("instance", "disk_total_bytes", d.total_bytes as f64, "bytes"));
                basis.push(b("instance", "disk_free_bytes", d.free_bytes as f64, "bytes"));
                basis.push(b("instance", "artifact_bytes", s.artifact_bytes as f64, "bytes"));
                basis.push(b("instance", "disk_alarm_pct", settings.disk_alarm_pct, "%"));
                let (verdict, statement) = if usable <= 0.0 {
                    (Verdict::Act, format!("The disk is past the alarm threshold ({:.0} %) now: grow the volume or lower retention.", settings.disk_alarm_pct))
                } else if daily <= 0.0 || to_steady <= usable {
                    (
                        if usable - to_steady < 0.2 * usable { Verdict::Watch } else { Verdict::Info },
                        format!(
                            "The steady state fits: {:.1} GiB more until retention balances, {:.1} GiB usable below the {:.0} % alarm (data now {:.1} GiB, artifacts included). Grow when traffic rises above {:.1}× today's.",
                            to_steady / GIB,
                            usable / GIB,
                            settings.disk_alarm_pct,
                            current_data / GIB,
                            if steady > 0.0 { (usable + s.database_bytes as f64) / steady } else { f64::INFINITY }
                        ),
                    )
                } else {
                    let days = usable / daily;
                    let when = s.at + chrono::TimeDelta::seconds((days * 86_400.0) as i64);
                    (
                        if days < 14.0 { Verdict::Act } else { Verdict::Watch },
                        format!(
                            "At this traffic the disk reaches the {:.0} % alarm in {days:.0} days ({}), before retention balances: grow the volume by at least {:.1} GiB, or lower timeline retention to {} days.",
                            settings.disk_alarm_pct,
                            when.format("%Y-%m-%d"),
                            (to_steady - usable) / GIB / (settings.disk_alarm_pct / 100.0),
                            ((usable + s.database_bytes as f64 - daily_error_bytes.unwrap_or(0.0) * extra_error_days) / daily).floor().max(1.0)
                        ),
                    )
                };
                f.push(Finding { topic: "disk".into(), verdict, statement, basis });
            } else {
                f.push(Finding {
                    topic: "disk".into(),
                    verdict: Verdict::NotMeasured,
                    statement: "The data directory's file system could not be read: run where ARGUS_DATA_DIR exists (the worker container).".into(),
                    basis: vec![],
                });
            }
            // Sampling: bytes per kind come from the profile only (the instance cannot attribute
            // its database size to kinds).
            let mut basis = Vec::new();
            let mut parts = Vec::new();
            for k in s.events_24h.iter().filter(|k| SAMPLEABLE.contains(&k.kind.as_str())) {
                if let Some(bk) = profile.and_then(|p| num(p, &["bytes_per_event", "by_kind", &k.kind])) {
                    let saved = 0.5 * k.count as f64 * bk;
                    basis.push(b("instance", &format!("events_24h.{}", k.kind), k.count as f64, "events"));
                    basis.push(b(&psrc_s, &format!("bytes_per_event.by_kind.{}", k.kind), bk, "bytes"));
                    parts.push(format!("{} at 0.5 saves {:.2} GiB/day ({:.1} GiB at steady state)", k.kind, saved / GIB, saved * settings.timeline_days as f64 / GIB));
                }
            }
            f.push(if parts.is_empty() {
                Finding {
                    topic: "sampling".into(),
                    verdict: Verdict::NotMeasured,
                    statement: "What sampling a kind saves needs bytes per event by kind: give a load profile (--profile) that measured them.".into(),
                    basis: vec![],
                }
            } else {
                Finding { topic: "sampling".into(), verdict: Verdict::Info, statement: format!("Sampling (project ingest settings, sample_rates): {}.", parts.join("; ")), basis }
            });
            if let (Some(wal), Some(src)) = (profile.and_then(|p| num(p, &["bytes_per_event", "wal"])), psrc.as_deref()) {
                f.push(Finding {
                    topic: "wal".into(),
                    verdict: Verdict::Info,
                    statement: format!("WAL: {wal:.0} bytes per event measured → {:.2} GiB/day of WAL at this traffic (recycled after checkpoints; what an off-site WAL archive would ship).", wal * day as f64 / GIB),
                    basis: vec![b(src, "bytes_per_event.wal", wal, "bytes"), b("instance", "events_24h", day as f64, "events")],
                });
            }
            if let (Some(bk), Some(src)) = (profile.and_then(|p| num(p, &["bytes_per_event", "backup"])), psrc.as_deref()) {
                let at_steady = bk * day as f64 * settings.timeline_days as f64;
                f.push(Finding {
                    topic: "backup".into(),
                    verdict: Verdict::Info,
                    statement: format!(
                        "Backup: {bk:.0} bytes per retained event measured (compressed dump) → about {:.1} GiB per nightly backup at steady state, plus the artifacts ({:.1} GiB now); KEEP_DAYS copies of it on the backup disk.",
                        at_steady / GIB,
                        s.artifact_bytes as f64 / GIB
                    ),
                    basis: vec![b(src, "bytes_per_event.backup", bk, "bytes"), b("instance", "events_24h", day as f64, "events"), b("instance", "artifact_bytes", s.artifact_bytes as f64, "bytes")],
                });
            }
        }
    }

    // --- Processing headroom ---------------------------------------------------------------------
    for (lane, slots) in &settings.slots {
        let Some(peak) = s.lane_peaks_7d.iter().find(|p| p.lane == *lane) else { continue };
        if *slots == 0 {
            continue;
        }
        let util = peak.busy_slots / *slots as f64;
        let basis = vec![
            b("instance", &format!("peak_minute_busy_slots.{}", lane.as_str()), peak.busy_slots, "slots"),
            b("instance", &format!("slots.{}", lane.as_str()), *slots as f64, "slots"),
            b("instance", &format!("peak_minute_completed.{}", lane.as_str()), peak.completed as f64, "jobs/min"),
        ];
        f.push(Finding {
            topic: format!("worker.{}", lane.as_str()),
            verdict: if util > GROW_AT_UTILISATION {
                Verdict::Act
            } else if util > GROW_AT_UTILISATION / 2.0 {
                Verdict::Watch
            } else {
                Verdict::Info
            },
            statement: format!(
                "{} lane: in its busiest minute of the last 7 days ({}) it kept {:.2} of {} slots busy ({:.0} %), {} jobs. {}",
                lane.as_str(),
                peak.minute.format("%Y-%m-%d %H:%M"),
                peak.busy_slots,
                slots,
                util * 100.0,
                peak.completed,
                if util > GROW_AT_UTILISATION {
                    "Above 70 %: queueing delay rises steeply from here; add slots (if CPU is idle) or CPU.".to_string()
                } else {
                    format!("Room for about {:.1}× that peak before 70 %.", GROW_AT_UTILISATION / util.max(1e-9))
                }
            ),
            basis,
        });
    }
    let ev: Vec<&LanePeak> = s.lane_peaks_7d.iter().filter(|p| matches!(p.lane, Lane::Event | Lane::Symbolication)).collect();
    let peak_eps = ev.iter().map(|p| p.completed).sum::<i64>() as f64 / 60.0;
    match (profile.and_then(|p| num(p, &["sustained_events_per_sec"])), psrc.as_deref()) {
        (Some(cap), Some(src)) if cap > 0.0 => {
            let util = peak_eps / cap;
            f.push(Finding {
                topic: "throughput".into(),
                verdict: if util > GROW_AT_UTILISATION { Verdict::Act } else if util > GROW_AT_UTILISATION / 2.0 { Verdict::Watch } else { Verdict::Info },
                statement: format!(
                    "Busiest minute of the last 7 days: about {peak_eps:.1} events/s processed (upper bound: the lanes' busiest minutes may differ); measured sustained on this machine shape: {cap:.0} events/s with the profile's traffic mix ({:.0} %). Grow (CPU, then a separate worker) before peaks reach {:.0} events/s.",
                    util * 100.0,
                    cap * GROW_AT_UTILISATION
                ),
                basis: vec![b("instance", "peak_minute_events_per_sec", peak_eps, "events/s"), b(src, "sustained_events_per_sec", cap, "events/s")],
            });
        }
        _ => f.push(Finding {
            topic: "throughput".into(),
            verdict: Verdict::NotMeasured,
            statement: format!(
                "Busiest minute of the last 7 days: about {peak_eps:.1} events/s processed. How much this machine sustains is not measured here: run scripts/capacity-load on this machine shape (or a copy of it) and pass --profile."
            ),
            basis: vec![b("instance", "peak_minute_events_per_sec", peak_eps, "events/s")],
        }),
    }
    if !s.ingest_settings.is_empty() {
        f.push(Finding {
            topic: "ingest_settings".into(),
            verdict: Verdict::Info,
            statement: format!(
                "Projects with ingest limits or sampling: {}.",
                s.ingest_settings.iter().map(|v| format!("{} {}", v["project"].as_str().unwrap_or("?"), v["settings"])).collect::<Vec<_>>().join("; ")
            ),
            basis: vec![],
        });
    }
    Report { at: s.at, settings, profile: psrc, findings: f }
}

impl Report {
    pub fn markdown(&self, s: &Snapshot) -> String {
        let mut out = format!(
            "# Argus capacity report — {}\n\nRetention: timeline {} d, errors {} d. Profile: {}.\n\n| Topic | Verdict | Statement |\n|---|---|---|\n",
            self.at.format("%Y-%m-%d %H:%M UTC"),
            self.settings.timeline_days,
            self.settings.error_days,
            self.profile.as_deref().unwrap_or("none (instance numbers only)")
        );
        for f in &self.findings {
            let verdict = match f.verdict {
                Verdict::Info => "info",
                Verdict::Watch => "watch",
                Verdict::Act => "**act**",
                Verdict::NotMeasured => "not measured",
            };
            out.push_str(&format!("| {} | {} | {} |\n", f.topic, verdict, f.statement.replace('|', "\\|")));
        }
        out.push_str("\n## Basis\n\n| Topic | Source | Name | Value | Unit |\n|---|---|---|---:|---|\n");
        for f in &self.findings {
            for x in &f.basis {
                out.push_str(&format!("| {} | {} | {} | {} | {} |\n", f.topic, x.source, x.name, fmt_num(x.value), x.unit));
            }
        }
        out.push_str("\n## Largest tables\n\n| Table | Total | Indexes | Rows (estimate) |\n|---|---:|---:|---:|\n");
        for t in s.tables.iter().take(12) {
            out.push_str(&format!(
                "| {} | {:.1} MiB | {:.1} MiB | {} |\n",
                t.name,
                t.total_bytes as f64 / 1048576.0,
                t.index_bytes as f64 / 1048576.0,
                t.rows_estimate
            ));
        }
        out
    }
}

fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 { format!("{v:.0}") } else { format!("{v:.3}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job_metrics::JobMetricsReport;

    fn snapshot(events_rows: i64, db: i64, day: i64) -> Snapshot {
        let at = "2026-11-14T12:00:00Z".parse().unwrap();
        Snapshot {
            at,
            database_bytes: db,
            wal_position_bytes: 0.0,
            tables: vec![
                TableSize { name: "events".into(), total_bytes: db / 2, index_bytes: db / 8, rows_estimate: events_rows },
                TableSize { name: "error_events".into(), total_bytes: 50_000_000, index_bytes: 5_000_000, rows_estimate: 10_000 },
            ],
            events_24h: vec![
                KindCount { kind: "span".into(), count: day * 6 / 10 },
                KindCount { kind: "error".into(), count: day / 10 },
                KindCount { kind: "network".into(), count: day * 3 / 10 },
            ],
            events_per_day: vec![],
            artifact_bytes: 1 << 30,
            artifact_files: 10,
            lanes: vec![],
            job_metrics_24h: JobMetricsReport { from: at, to: at, window_secs: 86_400.0, kinds: vec![] },
            lane_peaks_7d: vec![LanePeak { lane: Lane::Event, minute: at, completed: 6_000, busy_slots: 3.2 }],
            ingest_settings: vec![],
        }
    }

    fn settings() -> Settings {
        Settings { timeline_days: 14, error_days: 30, slots: vec![(Lane::Event, 4), (Lane::Symbolication, 2)], disk_alarm_pct: 85.0 }
    }

    fn find<'a>(r: &'a Report, topic: &str) -> &'a Finding {
        r.findings.iter().find(|f| f.topic == topic).unwrap_or_else(|| panic!("no {topic}: {:?}", r.findings))
    }

    #[test]
    fn a_small_instance_without_a_profile_says_not_measured_instead_of_guessing() {
        let r = report(&snapshot(500, 20 << 20, 300), Some(DiskUsage { total_bytes: 30 << 30, free_bytes: 25 << 30 }), settings(), None);
        assert_eq!(find(&r, "storage").verdict, Verdict::NotMeasured);
        assert_eq!(find(&r, "throughput").verdict, Verdict::NotMeasured);
        assert!(r.findings.iter().all(|f| f.topic != "disk" && f.topic != "sampling"), "no projection without a per-event size");
    }

    #[test]
    fn disk_running_out_before_retention_balances_is_an_action_with_a_date() {
        // 2 M events retained in 3 GiB → ~1 610 bytes/event; 1 M events/day → 1.5 GiB/day;
        // steady state 14 d ≈ 21 GiB + errors; 30 GiB disk with 25 GiB free → usable ≈ 20.5 GiB.
        let s = snapshot(2_000_000, 3 << 30, 1_000_000);
        let r = report(&s, Some(DiskUsage { total_bytes: 30 << 30, free_bytes: 8 << 30 }), settings(), None);
        let disk = find(&r, "disk");
        assert_eq!(disk.verdict, Verdict::Act, "{}", disk.statement);
        assert!(disk.statement.contains("2026-11-"), "{}", disk.statement);
        assert!(disk.basis.iter().any(|b| b.name == "disk_free_bytes" && b.source == "instance"));
        // The worker lane at 3.2 of 4 slots in its peak minute: above 70 %.
        assert_eq!(find(&r, "worker.event").verdict, Verdict::Act);
    }

    #[test]
    fn a_profile_supplies_capacity_and_per_kind_bytes_and_is_cited() {
        let profile = serde_json::json!({ "run_id": "t4g-small-1", "sustained_events_per_sec": 400.0,
            "bytes_per_event": { "database_all_in": 1500.0, "wal": 3000.0, "backup": 300.0, "by_kind": { "span": 900.0, "network": 700.0 } } });
        let r = report(&snapshot(500, 20 << 20, 100_000), Some(DiskUsage { total_bytes: 30 << 30, free_bytes: 25 << 30 }), settings(), Some(&profile));
        let storage = find(&r, "storage");
        assert_eq!(storage.verdict, Verdict::Info);
        assert!(storage.basis.iter().any(|b| b.source == "profile:t4g-small-1" && b.name == "bytes_per_event.database_all_in"));
        let throughput = find(&r, "throughput");
        assert_eq!(throughput.verdict, Verdict::Info, "{}", throughput.statement);
        assert!(find(&r, "sampling").statement.contains("span at 0.5"));
        assert!(find(&r, "wal").basis[0].source.starts_with("profile:"));
        assert!(r.markdown(&snapshot(500, 20 << 20, 100_000)).contains("| throughput |"));
    }
}

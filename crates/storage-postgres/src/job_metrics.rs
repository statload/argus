//! Job metrics per lane and kind (docs/adr/0027, migration 0023).
//!
//! A completed job's row is deleted with its effects, so the worker keeps what each attempt
//! waited (due → claimed) and ran (claimed → finished), and how it ended, in a fold in memory
//! ([`JobMetricsFold`]) and adds it to one `job_metrics` row per minute, project, lane and kind
//! on a timer. Reading sums those rows over a window ([`Db::job_metrics`]).
//!
//! Scope is part of every read: [`MetricsScope::Installation`] is the operator's view (CLI,
//! `/metrics`, capacity report), [`MetricsScope::Project`] is what a project admin may see.

use chrono::{DateTime, DurationRound, TimeDelta, Utc};
use serde::Serialize;
use sqlx::Row;
use std::collections::HashMap;
use std::sync::Mutex;
use uuid::Uuid;

use crate::jobs::{KIND_PROCESS_EVENT, Lane};
use crate::{Db, Result};

/// Upper bounds (ms) of the duration histogram buckets; one more, open bucket follows.
pub const BOUNDS_MS: [f64; 15] = [5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1_000.0, 2_500.0, 5_000.0, 10_000.0, 30_000.0, 60_000.0, 300_000.0, 900_000.0];
const BUCKETS: usize = BOUNDS_MS.len() + 1;

fn bucket_of(ms: f64) -> usize {
    BOUNDS_MS.iter().position(|b| ms <= *b).unwrap_or(BOUNDS_MS.len())
}

/// The metrics name of a job: its kind, and for event processing the event kind as well.
pub fn metric_kind(kind: &str, payload: &serde_json::Value) -> String {
    match (kind, payload.get("kind").and_then(serde_json::Value::as_str)) {
        // Event kinds are a fixed vocabulary (validated at ingest); anything else is folded.
        (KIND_PROCESS_EVENT, Some(k)) if k.len() <= 32 && k.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') => format!("{KIND_PROCESS_EVENT}:{k}"),
        _ => kind.to_string(),
    }
}

/// How one attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    /// Failed and queued again with backoff.
    Failed,
    /// Failed for the last time: dead-lettered.
    Dead,
    TimedOut {
        dead: bool,
    },
    Panicked {
        dead: bool,
    },
    /// The completion was refused: another worker owns the job now (effects rolled back).
    LeaseLost,
    /// The job was found with an expired lease (its worker died or hung) and queued again, or
    /// dead-lettered when it had no attempt left. Not an attempt of this worker: no durations.
    LeaseExpired {
        dead: bool,
    },
}

#[derive(Debug, Clone, Default)]
struct Agg {
    started: i64,
    completed: i64,
    failed: i64,
    timed_out: i64,
    panicked: i64,
    lease_lost: i64,
    lease_expired: i64,
    dead: i64,
    wait_sum: f64,
    wait_max: f64,
    wait_hist: [i64; BUCKETS],
    run_sum: f64,
    run_max: f64,
    run_hist: [i64; BUCKETS],
}

impl Agg {
    fn merge(&mut self, o: &Agg) {
        self.started += o.started;
        self.completed += o.completed;
        self.failed += o.failed;
        self.timed_out += o.timed_out;
        self.panicked += o.panicked;
        self.lease_lost += o.lease_lost;
        self.lease_expired += o.lease_expired;
        self.dead += o.dead;
        self.wait_sum += o.wait_sum;
        self.wait_max = self.wait_max.max(o.wait_max);
        self.run_sum += o.run_sum;
        self.run_max = self.run_max.max(o.run_max);
        for i in 0..BUCKETS {
            self.wait_hist[i] += o.wait_hist[i];
            self.run_hist[i] += o.run_hist[i];
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Key {
    bucket: DateTime<Utc>,
    tenant_id: Uuid,
    project_id: Option<Uuid>,
    lane: Lane,
    kind: String,
}

/// What the worker recorded and has not written yet.
#[derive(Default)]
pub struct JobMetricsFold {
    pending: Mutex<HashMap<Key, Agg>>,
}

fn minute(at: DateTime<Utc>) -> DateTime<Utc> {
    at.duration_trunc(TimeDelta::minutes(1)).unwrap_or(at)
}

/// One attempt, as the worker saw it.
pub struct Attempt<'a> {
    pub tenant_id: Uuid,
    pub project_id: Option<Uuid>,
    pub kind: &'a str,
    pub payload: &'a serde_json::Value,
    /// Due → claimed. `None` for outcomes that are not an attempt of this worker.
    pub wait_ms: Option<f64>,
    /// Claimed → finished.
    pub run_ms: Option<f64>,
    pub outcome: Outcome,
}

impl JobMetricsFold {
    pub fn record(&self, a: Attempt<'_>) {
        self.record_at(a, Utc::now());
    }

    pub fn record_at(&self, a: Attempt<'_>, at: DateTime<Utc>) {
        let key = Key {
            bucket: minute(at),
            tenant_id: a.tenant_id,
            project_id: a.project_id,
            lane: Lane::of(a.kind, a.payload),
            kind: metric_kind(a.kind, a.payload),
        };
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let agg = pending.entry(key).or_default();
        if let Some(w) = a.wait_ms {
            let w = w.max(0.0);
            agg.started += 1;
            agg.wait_sum += w;
            agg.wait_max = agg.wait_max.max(w);
            agg.wait_hist[bucket_of(w)] += 1;
        }
        if let Some(r) = a.run_ms {
            let r = r.max(0.0);
            agg.run_sum += r;
            agg.run_max = agg.run_max.max(r);
            agg.run_hist[bucket_of(r)] += 1;
        }
        match a.outcome {
            Outcome::Completed => agg.completed += 1,
            Outcome::Failed => agg.failed += 1,
            Outcome::Dead => {
                agg.failed += 1;
                agg.dead += 1;
            }
            Outcome::TimedOut { dead } => {
                agg.failed += 1;
                agg.timed_out += 1;
                agg.dead += i64::from(dead);
            }
            Outcome::Panicked { dead } => {
                agg.failed += 1;
                agg.panicked += 1;
                agg.dead += i64::from(dead);
            }
            Outcome::LeaseLost => agg.lease_lost += 1,
            Outcome::LeaseExpired { dead } => {
                agg.lease_expired += 1;
                agg.dead += i64::from(dead);
            }
        }
    }

    pub fn pending_keys(&self) -> usize {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Adds what was recorded to `job_metrics`. On a failure the deltas are kept for the next
    /// flush (merged with what arrived meanwhile). Returns the rows written.
    pub async fn flush(&self, db: &Db) -> Result<usize> {
        let mut taken: Vec<(Key, Agg)> = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
        // One order in every process: two workers flushing the same minute's rows in hash order
        // deadlocked on each other's upserts (found with several worker processes racing, G17).
        taken.sort_by(|(a, _), (b, _)| {
            (a.bucket, a.tenant_id, a.project_id, a.lane.as_str(), &a.kind).cmp(&(b.bucket, b.tenant_id, b.project_id, b.lane.as_str(), &b.kind))
        });
        if taken.is_empty() {
            return Ok(0);
        }
        match write(db, &taken).await {
            Ok(()) => Ok(taken.len()),
            Err(e) => {
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                for (k, a) in taken {
                    pending.entry(k).or_default().merge(&a);
                }
                Err(e)
            }
        }
    }
}

async fn write(db: &Db, rows: &[(Key, Agg)]) -> Result<()> {
    let mut tx = db.pool().begin().await?;
    for (k, a) in rows {
        sqlx::query(
            r#"
            INSERT INTO job_metrics (bucket, tenant_id, project_id, lane, kind, started, completed, failed, timed_out, panicked, lease_lost,
                                     lease_expired, dead, wait_ms_sum, wait_ms_max, wait_hist, run_ms_sum, run_ms_max, run_hist)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19)
            ON CONFLICT (bucket, tenant_id, (COALESCE(project_id, '00000000-0000-0000-0000-000000000000'::uuid)), lane, kind) DO UPDATE SET
              started = job_metrics.started + EXCLUDED.started,
              completed = job_metrics.completed + EXCLUDED.completed,
              failed = job_metrics.failed + EXCLUDED.failed,
              timed_out = job_metrics.timed_out + EXCLUDED.timed_out,
              panicked = job_metrics.panicked + EXCLUDED.panicked,
              lease_lost = job_metrics.lease_lost + EXCLUDED.lease_lost,
              lease_expired = job_metrics.lease_expired + EXCLUDED.lease_expired,
              dead = job_metrics.dead + EXCLUDED.dead,
              wait_ms_sum = job_metrics.wait_ms_sum + EXCLUDED.wait_ms_sum,
              wait_ms_max = GREATEST(job_metrics.wait_ms_max, EXCLUDED.wait_ms_max),
              wait_hist = ARRAY(SELECT a + b FROM unnest(job_metrics.wait_hist, EXCLUDED.wait_hist) WITH ORDINALITY AS h(a, b, i) ORDER BY i),
              run_ms_sum = job_metrics.run_ms_sum + EXCLUDED.run_ms_sum,
              run_ms_max = GREATEST(job_metrics.run_ms_max, EXCLUDED.run_ms_max),
              run_hist = ARRAY(SELECT a + b FROM unnest(job_metrics.run_hist, EXCLUDED.run_hist) WITH ORDINALITY AS h(a, b, i) ORDER BY i)
            "#,
        )
        .bind(k.bucket)
        .bind(k.tenant_id)
        .bind(k.project_id)
        .bind(k.lane.as_str())
        .bind(&k.kind)
        .bind(a.started)
        .bind(a.completed)
        .bind(a.failed)
        .bind(a.timed_out)
        .bind(a.panicked)
        .bind(a.lease_lost)
        .bind(a.lease_expired)
        .bind(a.dead)
        .bind(a.wait_sum)
        .bind(a.wait_max)
        .bind(a.wait_hist.to_vec())
        .bind(a.run_sum)
        .bind(a.run_max)
        .bind(a.run_hist.to_vec())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Whose jobs a read covers.
#[derive(Debug, Clone, Copy)]
pub enum MetricsScope {
    /// Every tenant: the operator's view only (direct database access, internal `/metrics`).
    Installation,
    /// One tenant's jobs, tenant-wide ones included (operator only).
    Tenant { tenant_id: Uuid },
    /// One project's jobs (never the tenant-wide ones): what that project's admin may see.
    Project { tenant_id: Uuid, project_id: Uuid },
}

/// A duration distribution over a window. Percentiles are histogram bucket bounds ("at most"),
/// capped at the largest value seen.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Durations {
    pub count: i64,
    pub mean_ms: Option<f64>,
    pub p50_ms: Option<f64>,
    pub p95_ms: Option<f64>,
    pub p99_ms: Option<f64>,
    pub max_ms: Option<f64>,
}

fn durations(hist: &[i64], sum: f64, max: f64) -> Durations {
    let count: i64 = hist.iter().sum();
    let pct = |p: f64| -> Option<f64> {
        if count == 0 {
            return None;
        }
        let rank = ((count as f64) * p).ceil().max(1.0) as i64;
        let mut seen = 0;
        for (i, n) in hist.iter().enumerate() {
            seen += n;
            if seen >= rank {
                return Some(BOUNDS_MS.get(i).copied().unwrap_or(max).min(max));
            }
        }
        Some(max)
    };
    Durations {
        count,
        mean_ms: (count > 0).then(|| sum / count as f64),
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        max_ms: (count > 0).then_some(max),
    }
}

/// The metrics of one lane and kind over a window.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KindMetrics {
    pub lane: Lane,
    /// Job kind (`process_event:<event kind>` for event processing); `*` for a lane's total.
    pub kind: String,
    pub started: i64,
    pub completed: i64,
    pub failed: i64,
    pub timed_out: i64,
    pub panicked: i64,
    pub lease_lost: i64,
    pub lease_expired: i64,
    pub dead: i64,
    /// Completed per second over the window.
    pub throughput_per_sec: f64,
    pub wait: Durations,
    pub run: Durations,
    /// Busy slot-seconds per second of the window: how many slots this kind kept busy on average.
    pub busy_slots: f64,
    #[serde(skip)]
    raw: Raw,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Raw {
    wait_sum: f64,
    wait_max: f64,
    wait_hist: Vec<i64>,
    run_sum: f64,
    run_max: f64,
    run_hist: Vec<i64>,
}

impl Raw {
    fn add(&mut self, o: &Raw) {
        self.wait_sum += o.wait_sum;
        self.wait_max = self.wait_max.max(o.wait_max);
        self.run_sum += o.run_sum;
        self.run_max = self.run_max.max(o.run_max);
        for (dst, src) in [(&mut self.wait_hist, &o.wait_hist), (&mut self.run_hist, &o.run_hist)] {
            if dst.len() < src.len() {
                dst.resize(src.len(), 0);
            }
            for (d, s) in dst.iter_mut().zip(src) {
                *d += s;
            }
        }
    }
}

/// Counters in the order of the `job_metrics` columns: started, completed, failed, timed_out,
/// panicked, lease_lost, lease_expired, dead.
type Counts = [i64; 8];

fn kind_metrics(lane: Lane, kind: String, counts: Counts, raw: Raw, window: f64) -> KindMetrics {
    let [started, completed, failed, timed_out, panicked, lease_lost, lease_expired, dead] = counts;
    KindMetrics {
        lane,
        kind,
        started,
        completed,
        failed,
        timed_out,
        panicked,
        lease_lost,
        lease_expired,
        dead,
        throughput_per_sec: completed as f64 / window,
        wait: durations(&raw.wait_hist, raw.wait_sum, raw.wait_max),
        run: durations(&raw.run_hist, raw.run_sum, raw.run_max),
        busy_slots: raw.run_sum / 1000.0 / window,
        raw,
    }
}

/// A [`KindMetrics`] from counts only (tests of what reads the metrics).
#[cfg(test)]
pub(crate) fn test_kind(lane: Lane, kind: &str, counts: Counts) -> KindMetrics {
    kind_metrics(lane, kind.into(), counts, Raw::default(), 900.0)
}

/// Job metrics over the last `window`, one entry per lane and kind seen.
#[derive(Debug, Clone, Serialize)]
pub struct JobMetricsReport {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub window_secs: f64,
    pub kinds: Vec<KindMetrics>,
}

impl JobMetricsReport {
    /// One entry per lane seen (`kind` = `*`): the sums of its kinds, percentiles over the
    /// lane's summed histograms.
    pub fn lanes(&self) -> Vec<KindMetrics> {
        Lane::ALL
            .into_iter()
            .filter_map(|lane| {
                let of: Vec<&KindMetrics> = self.kinds.iter().filter(|k| k.lane == lane).collect();
                if of.is_empty() {
                    return None;
                }
                let mut raw = Raw::default();
                let mut counts: Counts = [0; 8];
                for k in &of {
                    raw.add(&k.raw);
                    for (c, v) in counts.iter_mut().zip([k.started, k.completed, k.failed, k.timed_out, k.panicked, k.lease_lost, k.lease_expired, k.dead]) {
                        *c += v;
                    }
                }
                Some(kind_metrics(lane, "*".into(), counts, raw, self.window_secs))
            })
            .collect()
    }
}

/// Peak per-minute completions of one lane (capacity planning: the busiest minute).
#[derive(Debug, Clone, Serialize)]
pub struct LanePeak {
    pub lane: Lane,
    pub minute: DateTime<Utc>,
    pub completed: i64,
    pub busy_slots: f64,
}

impl Db {
    /// Job metrics of the last `window_secs` seconds (whole minutes; the current minute counts
    /// as far as it was flushed).
    pub async fn job_metrics(&self, scope: MetricsScope, window_secs: i64) -> Result<JobMetricsReport> {
        let to = Utc::now();
        let from = minute(to - TimeDelta::seconds(window_secs.max(60)));
        let (tenant, project, all) = match scope {
            MetricsScope::Installation => (None, None, true),
            MetricsScope::Tenant { tenant_id } => (Some(tenant_id), None, false),
            MetricsScope::Project { tenant_id, project_id } => (Some(tenant_id), Some(project_id), false),
        };
        // The histograms have a fixed length: summed element by element.
        let hist = |col: &str| (1..=BUCKETS).map(|i| format!("COALESCE(sum({col}[{i}]), 0)::int8")).collect::<Vec<_>>().join(", ");
        let sql = format!(
            r#"
            SELECT lane, kind, sum(started)::int8, sum(completed)::int8, sum(failed)::int8, sum(timed_out)::int8, sum(panicked)::int8,
                   sum(lease_lost)::int8, sum(lease_expired)::int8, sum(dead)::int8,
                   sum(wait_ms_sum), max(wait_ms_max), sum(run_ms_sum), max(run_ms_max),
                   ARRAY[{}] AS wait_hist, ARRAY[{}] AS run_hist
            FROM job_metrics
            WHERE bucket >= $1 AND ($4 OR (tenant_id = $2 AND ($3::uuid IS NULL OR project_id = $3)))
            GROUP BY lane, kind
            ORDER BY lane, kind
            "#,
            hist("wait_hist"),
            hist("run_hist")
        );
        // The only text spliced in is the fixed histogram column list (no input).
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(from).bind(tenant).bind(project).bind(all).fetch_all(self.pool()).await?;
        let window = (to - from).num_milliseconds().max(1) as f64 / 1000.0;
        let mut kinds = Vec::new();
        for r in rows {
            let Some(lane) = Lane::parse(r.get::<String, _>(0).as_str()) else { continue };
            let counts: Counts = [r.get(2), r.get(3), r.get(4), r.get(5), r.get(6), r.get(7), r.get(8), r.get(9)];
            let raw = Raw { wait_sum: r.get(10), wait_max: r.get(11), run_sum: r.get(12), run_max: r.get(13), wait_hist: r.get(14), run_hist: r.get(15) };
            kinds.push(kind_metrics(lane, r.get(1), counts, raw, window));
        }
        Ok(JobMetricsReport { from, to, window_secs: window, kinds })
    }

    /// The busiest minute of each lane over the last `window_secs` (installation-wide: operator only).
    pub async fn job_lane_peaks(&self, window_secs: i64) -> Result<Vec<LanePeak>> {
        let rows = sqlx::query(
            r#"
            SELECT DISTINCT ON (lane) lane, bucket, completed, busy FROM (
              SELECT lane, bucket, sum(completed)::int8 AS completed, sum(run_ms_sum) / 60000.0 AS busy
              FROM job_metrics WHERE bucket >= now() - make_interval(secs => $1) GROUP BY lane, bucket
            ) x ORDER BY lane, completed DESC, bucket DESC
            "#,
        )
        .bind(window_secs as f64)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                Some(LanePeak {
                    lane: Lane::parse(r.get::<String, _>("lane").as_str())?,
                    minute: r.get("bucket"),
                    completed: r.get("completed"),
                    busy_slots: r.get("busy"),
                })
            })
            .collect())
    }

    /// Retention of the job metrics (operator: kept as long as the timeline).
    pub async fn delete_job_metrics_before(&self, cutoff: DateTime<Utc>) -> Result<u64> {
        let mut total = 0;
        loop {
            let n = sqlx::query("DELETE FROM job_metrics WHERE ctid IN (SELECT ctid FROM job_metrics WHERE bucket < $1 LIMIT 5000)")
                .bind(cutoff)
                .execute(self.pool())
                .await?
                .rows_affected();
            total += n;
            if n < 5000 {
                return Ok(total);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_processing_is_named_by_event_kind_and_other_jobs_by_job_kind() {
        assert_eq!(metric_kind("process_event", &json!({ "kind": "span" })), "process_event:span");
        assert_eq!(metric_kind("process_event", &json!({ "kind": "Bad Kind; drop" })), "process_event");
        assert_eq!(metric_kind("process_event", &json!({})), "process_event");
        assert_eq!(metric_kind("triage_issue", &json!({ "run_id": "x" })), "triage_issue");
    }

    #[test]
    fn percentiles_are_bucket_bounds_capped_at_the_max() {
        let mut hist = [0i64; BUCKETS];
        // 90 jobs ≤ 5 ms, 9 ≤ 100 ms, 1 at 7 s.
        hist[0] = 90;
        hist[4] = 9;
        hist[bucket_of(7_000.0)] = 1;
        let d = durations(&hist, 90.0 * 3.0 + 9.0 * 80.0 + 7_000.0, 7_000.0);
        assert_eq!(d.count, 100);
        assert_eq!(d.p50_ms, Some(5.0));
        assert_eq!(d.p95_ms, Some(100.0));
        assert_eq!(d.p99_ms, Some(100.0));
        assert_eq!(d.max_ms, Some(7_000.0));
        // The open bucket reports the max, never an invented bound.
        let mut open = [0i64; BUCKETS];
        open[BUCKETS - 1] = 1;
        assert_eq!(durations(&open, 2_000_000.0, 2_000_000.0).p50_ms, Some(2_000_000.0));
        assert_eq!(durations(&[0; BUCKETS], 0.0, 0.0).p50_ms, None);
    }

    #[test]
    fn the_fold_counts_outcomes_and_a_recovered_lease_is_not_an_attempt() {
        let fold = JobMetricsFold::default();
        let t = Uuid::now_v7();
        let p = json!({ "kind": "error" });
        let at = Utc::now();
        let rec = |outcome, wait: Option<f64>, run: Option<f64>| {
            fold.record_at(Attempt { tenant_id: t, project_id: None, kind: "process_event", payload: &p, wait_ms: wait, run_ms: run, outcome }, at)
        };
        rec(Outcome::Completed, Some(3.0), Some(40.0));
        rec(Outcome::TimedOut { dead: true }, Some(1.0), Some(600_000.0));
        rec(Outcome::LeaseExpired { dead: false }, None, None);
        let pending = fold.pending.lock().unwrap();
        assert_eq!(pending.len(), 1);
        let (k, a) = pending.iter().next().unwrap();
        assert_eq!((k.lane, k.kind.as_str()), (Lane::Symbolication, "process_event:error"));
        assert_eq!((a.started, a.completed, a.failed, a.timed_out, a.dead, a.lease_expired), (2, 1, 1, 1, 1, 1));
        assert_eq!(a.run_hist.iter().sum::<i64>(), 2);
        assert_eq!(a.wait_max, 3.0);
    }
}

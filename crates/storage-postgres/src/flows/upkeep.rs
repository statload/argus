//! Upkeep of the hour buckets, run by the maintenance job (docs/adr/0013 §3):
//!
//! * [`heal`] — the bucket deltas a worker folds in memory are lost if the process is killed
//!   hard. The run counters of a bucket are a pure function of the runs counted in it, so the
//!   runs of quiet hours are compared with their buckets and the counters recomputed where they
//!   differ.
//! * [`compact`] — an evaluation reads two weeks of buckets of the release and its baseline
//!   candidates. Hours of a day that closed more than [`COMPACT_AFTER_DAYS`] ago are merged into
//!   one row per day, split at every hour in which a release of the scope appeared. Every window
//!   an evaluation reads begins at a release's first hour, a day boundary, or within the last
//!   [`COMPACT_AFTER_DAYS`] days (`evaluate::Windows`), so it still begins and ends on a row
//!   boundary: verdicts are the same before and after. Histograms and counters merge by integer
//!   addition, so nothing is approximated.

use chrono::{DateTime, Duration, DurationRound, Utc};
use serde_json::Value;
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use uuid::Uuid;

use super::{MAX_FAILED_CODES, hour_floor};
use crate::{Result, Tx};

pub fn day_floor(t: DateTime<Utc>) -> DateTime<Utc> {
    t.duration_trunc(Duration::days(1)).unwrap_or(t)
}

// ---------------------------------------------------------------------------------------------
// Heal
// ---------------------------------------------------------------------------------------------

/// Hours examined: `[now − FROM, now − TO)`, whole hours. A run settles within its timeout
/// (default 30 min, derived ≤ 60 min); two hours later its bucket has normally stopped moving.
/// The maintenance job runs hourly, so every hour is examined at least once.
const HEAL_FROM_HOURS: i64 = 4;
const HEAL_TO_HOURS: i64 = 2;
/// A bucket is recomputed only when no run of its release scope and hour was written for this
/// long: a delta of a live process is in memory for one flush interval (a second), so after
/// this every delta of every write the runs show has reached the row — or was lost.
pub const HEAL_QUIET_SECS: i64 = 600;

/// The run counters of one bucket, in `flow_buckets` column order.
const RUN_COLUMNS: [&str; 7] = ["started", "completed", "failed", "cancelled", "abandoned", "implied_starts", "late_results"];

type BucketKey = (Uuid, String, String, String, String, DateTime<Utc>);

fn bucket_key(r: &sqlx::postgres::PgRow) -> BucketKey {
    (r.get("project_id"), r.get("environment"), r.get("platform"), r.get("release"), r.get("flow"), r.get("bucket_at"))
}

/// What the runs of a bucket add up to, and whether the bucket agrees.
const RUNS_OF_BUCKET: &str = "
    count(*)::bigint AS started,
    count(*) FILTER (WHERE r.outcome = 'completed')::bigint AS completed,
    count(*) FILTER (WHERE r.outcome = 'failed')::bigint AS failed,
    count(*) FILTER (WHERE r.outcome = 'cancelled')::bigint AS cancelled,
    count(*) FILTER (WHERE r.outcome = 'abandoned')::bigint AS abandoned,
    count(*) FILTER (WHERE NOT r.start_seen)::bigint AS implied_starts,
    count(*) FILTER (WHERE r.late)::bigint AS late_results,
    COALESCE(sum(r.duration_ms) FILTER (WHERE r.outcome = 'completed'), 0)::double precision AS duration_sum_ms";

fn same_sum(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1.0)
}

/// Recomputes the run counters, error codes and duration histogram of buckets in recent quiet
/// hours whose counters disagree with their runs. The distinct session / subject counts are left
/// as they are: they record the order in which actors first reached an outcome, which the runs
/// do not. Returns the buckets rewritten.
pub async fn heal(tx: &mut Tx, now: DateTime<Utc>) -> Result<usize> {
    let to = hour_floor(now) - Duration::hours(HEAL_TO_HOURS);
    let from = hour_floor(now) - Duration::hours(HEAL_FROM_HOURS);
    // Candidates, unlocked: buckets and runs of the band that disagree. Read again under the
    // bucket's lock below before anything is written.
    let sql = format!(
        "WITH runs AS (SELECT r.project_id, r.environment, r.platform, r.release, r.flow, r.bucket_at, {RUNS_OF_BUCKET}
                       FROM flow_runs r WHERE r.received_at >= $1 AND r.received_at < $2 AND r.counted AND r.flow IS NOT NULL
                       GROUP BY 1, 2, 3, 4, 5, 6)
         SELECT COALESCE(b.project_id, r.project_id) AS project_id, COALESCE(b.environment, r.environment) AS environment,
                COALESCE(b.platform, r.platform) AS platform, COALESCE(b.release, r.release) AS release, COALESCE(b.flow, r.flow) AS flow,
                COALESCE(b.bucket_at, r.bucket_at) AS bucket_at
         FROM (SELECT * FROM flow_buckets WHERE bucket_at >= $1 AND bucket_at < $2 AND hours = 1) b
         FULL JOIN runs r ON (b.project_id, b.environment, b.platform, b.release, b.flow, b.bucket_at) = (r.project_id, r.environment, r.platform, r.release, r.flow, r.bucket_at)
         WHERE b.project_id IS NULL OR r.project_id IS NULL
            OR (b.started, b.completed, b.failed, b.cancelled, b.abandoned, b.implied_starts, b.late_results)
               IS DISTINCT FROM (r.started, r.completed, r.failed, r.cancelled, r.abandoned, r.implied_starts, r.late_results)
            OR abs(b.duration_sum_ms - r.duration_sum_ms) > 1e-6 * greatest(abs(b.duration_sum_ms), abs(r.duration_sum_ms), 1)
         ORDER BY 1, 2, 3, 4, 5, 6"
    );
    let candidates: Vec<BucketKey> = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(from).bind(to).fetch_all(&mut **tx).await?.iter().map(bucket_key).collect();
    let mut healed = 0;
    for key in candidates {
        if heal_one(tx, &key, now).await? {
            healed += 1;
        }
    }
    Ok(healed)
}

async fn heal_one(tx: &mut Tx, key: &BucketKey, now: DateTime<Utc>) -> Result<bool> {
    let (project_id, environment, platform, release, flow_name, bucket_at) = key;
    // The bucket's lock first: a write of a delta that is due waits for this transaction, and
    // one that commits later adds to what is set here.
    let bucket = sqlx::query(
        "SELECT tenant_id, started, completed, failed, cancelled, abandoned, implied_starts, late_results, duration_sum_ms FROM flow_buckets
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND flow = $5 AND bucket_at = $6 FOR UPDATE",
    )
    .bind(project_id)
    .bind(environment)
    .bind(platform)
    .bind(release)
    .bind(flow_name)
    .bind(bucket_at)
    .fetch_optional(&mut **tx)
    .await?;
    // Then the runs, in one statement with "has any run of this scope and hour been written
    // lately": a run written after this statement started is not in it, and its delta adds to
    // the counters set here when it is written.
    let sql = format!(
        "SELECT {RUNS_OF_BUCKET},
                (SELECT max(q.updated_at) FROM flow_runs q
                 WHERE q.project_id = $1 AND q.environment = $2 AND q.platform = $3 AND q.release = $4
                   AND q.received_at >= $6 AND q.received_at < $6 + interval '1 hour') AS last_write
         FROM flow_runs r
         WHERE r.project_id = $1 AND r.environment = $2 AND r.platform = $3 AND r.release = $4 AND r.flow = $5 AND r.bucket_at = $6 AND r.counted"
    );
    let runs = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(project_id)
        .bind(environment)
        .bind(platform)
        .bind(release)
        .bind(flow_name)
        .bind(bucket_at)
        .fetch_one(&mut **tx)
        .await?;
    let last_write: Option<DateTime<Utc>> = runs.get("last_write");
    if last_write.is_some_and(|at| at > now - Duration::seconds(HEAL_QUIET_SECS)) {
        return Ok(false);
    }
    let expected: Vec<i64> = RUN_COLUMNS.iter().map(|c| runs.get::<i64, _>(*c)).collect();
    let expected_sum: f64 = runs.get("duration_sum_ms");
    let tenant_id: Uuid = match &bucket {
        Some(b) => {
            let stored: Vec<i64> = RUN_COLUMNS.iter().map(|c| b.get::<i64, _>(*c)).collect();
            if stored == expected && same_sum(b.get("duration_sum_ms"), expected_sum) {
                return Ok(false);
            }
            b.get("tenant_id")
        }
        None if expected.iter().all(|n| *n == 0) => return Ok(false),
        None => sqlx::query("SELECT tenant_id FROM projects WHERE id = $1").bind(project_id).fetch_one(&mut **tx).await?.get(0),
    };
    // The details, from the runs too.
    let codes = sqlx::query(
        "SELECT COALESCE(error_code, '') AS code, count(*)::bigint AS n FROM flow_runs
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND flow = $5 AND bucket_at = $6 AND counted AND outcome = 'failed'
         GROUP BY 1",
    )
    .bind(project_id)
    .bind(environment)
    .bind(platform)
    .bind(release)
    .bind(flow_name)
    .bind(bucket_at)
    .fetch_all(&mut **tx)
    .await?;
    let codes = capped_codes(codes.iter().map(|r| (r.get::<String, _>("code"), r.get::<i64, _>("n"))).collect());
    let durations = sqlx::query(
        "SELECT duration_ms FROM flow_runs
         WHERE project_id = $1 AND environment = $2 AND platform = $3 AND release = $4 AND flow = $5 AND bucket_at = $6 AND counted
           AND outcome = 'completed' AND duration_ms IS NOT NULL",
    )
    .bind(project_id)
    .bind(environment)
    .bind(platform)
    .bind(release)
    .bind(flow_name)
    .bind(bucket_at)
    .fetch_all(&mut **tx)
    .await?;
    let mut hist: BTreeMap<String, i64> = BTreeMap::new();
    for r in &durations {
        *hist.entry(argus_domain::flow::bucket_of(r.get("duration_ms")).to_string()).or_insert(0) += 1;
    }
    sqlx::query(
        "INSERT INTO flow_buckets AS b (tenant_id, project_id, environment, platform, release, flow, bucket_at,
                                        started, completed, failed, cancelled, abandoned, implied_starts, late_results, failed_codes, duration_hist, duration_sum_ms)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
         ON CONFLICT (project_id, environment, platform, release, flow, bucket_at) DO UPDATE SET
           started = EXCLUDED.started, completed = EXCLUDED.completed, failed = EXCLUDED.failed, cancelled = EXCLUDED.cancelled,
           abandoned = EXCLUDED.abandoned, implied_starts = EXCLUDED.implied_starts, late_results = EXCLUDED.late_results,
           failed_codes = EXCLUDED.failed_codes, duration_hist = EXCLUDED.duration_hist, duration_sum_ms = EXCLUDED.duration_sum_ms",
    )
    .bind(tenant_id)
    .bind(project_id)
    .bind(environment)
    .bind(platform)
    .bind(release)
    .bind(flow_name)
    .bind(bucket_at)
    .bind(expected[0])
    .bind(expected[1])
    .bind(expected[2])
    .bind(expected[3])
    .bind(expected[4])
    .bind(expected[5])
    .bind(expected[6])
    .bind(serde_json::to_value(&codes)?)
    .bind(serde_json::to_value(&hist)?)
    .bind(expected_sum)
    .execute(&mut **tx)
    .await?;
    tracing::warn!(%project_id, flow = %flow_name, release = %release, %bucket_at, "flow bucket recomputed from its runs (bucket deltas were lost)");
    Ok(true)
}

/// Error codes as the write path keeps them: at most [`MAX_FAILED_CODES`] keys, the rest under
/// `(other)`. When there are more, the largest are named (the write path keeps the first ones
/// seen, which the stored rows do not record).
fn capped_codes(codes: Vec<(String, i64)>) -> BTreeMap<String, i64> {
    let mut summed: BTreeMap<String, i64> = BTreeMap::new();
    for (code, n) in codes {
        *summed.entry(code).or_insert(0) += n;
    }
    if summed.len() <= MAX_FAILED_CODES as usize {
        return summed;
    }
    let other = summed.remove(super::OTHER_KEY).unwrap_or(0);
    let mut ranked: Vec<(String, i64)> = summed.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rest: i64 = ranked.iter().skip(MAX_FAILED_CODES as usize - 1).map(|(_, n)| n).sum();
    let mut out: BTreeMap<String, i64> = ranked.into_iter().take(MAX_FAILED_CODES as usize - 1).collect();
    out.insert(super::OTHER_KEY.to_string(), other + rest);
    out
}

// ---------------------------------------------------------------------------------------------
// Compaction
// ---------------------------------------------------------------------------------------------

/// Hour buckets of the last this many whole days (and today) stay hourly: the recent window of an
/// evaluation (24 hours) and the API's hourly series (≤ 72 hours) read single hours.
pub const COMPACT_AFTER_DAYS: i64 = 3;

/// The first hour that stays hourly.
pub fn compaction_cutoff(now: DateTime<Utc>) -> DateTime<Utc> {
    day_floor(now) - Duration::days(COMPACT_AFTER_DAYS)
}

/// Where a release of an environment + platform appeared: segment boundaries.
type Splits = HashMap<(Uuid, String, String), BTreeSet<DateTime<Utc>>>;

async fn splits(tx: &mut Tx) -> Result<Splits> {
    let mut out: Splits = HashMap::new();
    for r in sqlx::query("SELECT project_id, environment, platform, first_seen_at FROM release_scopes").fetch_all(&mut **tx).await? {
        out.entry((r.get("project_id"), r.get("environment"), r.get("platform"))).or_default().insert(hour_floor(r.get("first_seen_at")));
    }
    Ok(out)
}

/// `[start, start + hours)`: the stored row an hour belongs to after compaction.
pub fn segment(hour: DateTime<Utc>, splits: Option<&BTreeSet<DateTime<Utc>>>) -> (DateTime<Utc>, i16) {
    let day = day_floor(hour);
    let next_day = day + Duration::days(1);
    let start = splits.and_then(|s| s.range(day..=hour).next_back().copied()).unwrap_or(day).max(day);
    let end = splits.and_then(|s| s.range((std::ops::Bound::Excluded(hour), std::ops::Bound::Excluded(next_day))).next().copied()).unwrap_or(next_day);
    (start, ((end - start).num_hours().clamp(1, 24)) as i16)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Compacted {
    /// Rows merged away.
    pub rows_removed: u64,
    /// Rows written in their place.
    pub rows_written: u64,
}

/// Compacts the tenant's closed days of flow and performance buckets older than the cut-off.
/// Reads only rows that are still single hours: the day that just crossed the cut-off, hours
/// that late results wrote into an already compacted day (merged into it), days a stopped
/// maintenance job missed, and one-hour segments (left as they are). Idempotent.
pub async fn compact(tx: &mut Tx, now: DateTime<Utc>) -> Result<Compacted> {
    let to = compaction_cutoff(now);
    let splits = splits(tx).await?;
    let mut done = Compacted::default();
    for table in [Table::Flow, Table::Perf] {
        let c = compact_table(tx, table, &splits, to).await?;
        done.rows_removed += c.rows_removed;
        done.rows_written += c.rows_written;
    }
    Ok(done)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Table {
    Flow,
    Perf,
}

impl Table {
    fn name(self) -> &'static str {
        match self {
            Table::Flow => "flow_buckets",
            Table::Perf => "perf_buckets",
        }
    }

    /// Key columns other than `bucket_at`, in primary-key order.
    fn key_columns(self) -> &'static [&'static str] {
        match self {
            Table::Flow => &["project_id", "environment", "platform", "release", "flow"],
            Table::Perf => &["project_id", "signal", "environment", "platform", "release", "key"],
        }
    }

    fn counter_columns(self) -> &'static [&'static str] {
        match self {
            Table::Flow => &[
                "started",
                "completed",
                "failed",
                "cancelled",
                "abandoned",
                "implied_starts",
                "late_results",
                "sessions_started",
                "sessions_settled",
                "sessions_completed",
                "sessions_failed",
                "sessions_cancelled",
                "sessions_abandoned",
                "subjects_started",
                "subjects_settled",
                "subjects_completed",
                "subjects_failed",
                "subjects_cancelled",
                "subjects_abandoned",
            ],
            Table::Perf => &["samples"],
        }
    }

    fn sum_column(self) -> &'static str {
        match self {
            Table::Flow => "duration_sum_ms",
            Table::Perf => "sum",
        }
    }

    /// Counter objects, with the number of keys each keeps.
    fn json_columns(self) -> &'static [(&'static str, usize)] {
        match self {
            Table::Flow => &[("failed_codes", MAX_FAILED_CODES as usize), ("duration_hist", usize::MAX)],
            Table::Perf => &[("hist", usize::MAX)],
        }
    }
}

/// One stored row being merged.
#[derive(Default)]
struct Merged {
    tenant_id: Option<Uuid>,
    counters: Vec<i64>,
    sum: f64,
    objects: Vec<BTreeMap<String, i64>>,
}

async fn compact_table(tx: &mut Tx, table: Table, splits: &Splits, to: DateTime<Utc>) -> Result<Compacted> {
    let keys = table.key_columns();
    let key_list = keys.join(", ");
    // Hour rows of compacted days: by key and position only, unlocked.
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT {key_list}, bucket_at, hours FROM {} WHERE bucket_at < $1 AND hours = 1", table.name())))
        .bind(to)
        .fetch_all(&mut **tx)
        .await?;
    let key_of = |r: &sqlx::postgres::PgRow| -> Vec<String> {
        keys.iter().map(|c| if *c == "project_id" { r.get::<Uuid, _>(*c).to_string() } else { r.get::<String, _>(*c) }).collect()
    };
    // (row key, segment start) → (segment hours, hour rows: (bucket_at, hours)).
    type Group = (i16, Vec<(DateTime<Utc>, i16)>);
    let mut groups: BTreeMap<(Vec<String>, DateTime<Utc>), Group> = BTreeMap::new();
    for r in &rows {
        let key = key_of(r);
        let project_id: Uuid = r.get("project_id");
        let (environment, platform): (String, String) = (r.get("environment"), r.get("platform"));
        let (start, hours) = segment(r.get("bucket_at"), splits.get(&(project_id, environment, platform)));
        let g = groups.entry((key, start)).or_insert((hours, Vec::new()));
        g.1.push((r.get("bucket_at"), r.get("hours")));
    }
    let mut done = Compacted::default();
    for ((key, start), (hours, members)) in groups {
        if members.len() == 1 && members[0] == (start, hours) {
            continue;
        }
        // The segment's own row, if the day was compacted before: the hours merge into it.
        let mut positions: Vec<DateTime<Utc>> = members.iter().map(|m| m.0).collect();
        if !positions.contains(&start) {
            positions.push(start);
        }
        // Take the rows out and read what they hold in the same statement: a write that waited
        // for one of them finds it gone and creates a new hour row, merged by a later run.
        let mut sql = format!("DELETE FROM {} WHERE ", table.name());
        for (i, c) in keys.iter().enumerate() {
            let cast = if *c == "project_id" { "::uuid" } else { "" };
            sql.push_str(&format!("{c} = ${}{cast} AND ", i + 1));
        }
        let n = keys.len();
        sql.push_str(&format!("bucket_at = ANY(${}) RETURNING *", n + 1));
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for v in &key {
            q = q.bind(v.clone());
        }
        let gone = q.bind(positions).fetch_all(&mut **tx).await?;
        if gone.is_empty() {
            continue;
        }
        let mut m =
            Merged { counters: vec![0; table.counter_columns().len()], objects: vec![BTreeMap::new(); table.json_columns().len()], ..Default::default() };
        for r in &gone {
            m.tenant_id = Some(r.get("tenant_id"));
            for (i, c) in table.counter_columns().iter().enumerate() {
                m.counters[i] += r.get::<i64, _>(*c);
            }
            m.sum += r.get::<f64, _>(table.sum_column());
            for (i, (c, _)) in table.json_columns().iter().enumerate() {
                if let Value::Object(o) = r.get::<Value, _>(*c) {
                    for (k, v) in o {
                        *m.objects[i].entry(k).or_insert(0) += v.as_i64().unwrap_or(0);
                    }
                }
            }
        }
        for (i, (_, max_keys)) in table.json_columns().iter().enumerate() {
            if m.objects[i].len() > *max_keys {
                m.objects[i] = capped_codes(std::mem::take(&mut m.objects[i]).into_iter().collect());
            }
        }
        insert_merged(tx, table, &key, start, hours, &m).await?;
        done.rows_removed += gone.len() as u64;
        done.rows_written += 1;
    }
    Ok(done)
}

/// Writes a merged row; adds to a row a concurrent write created at the same position meanwhile.
async fn insert_merged(tx: &mut Tx, table: Table, key: &[String], start: DateTime<Utc>, hours: i16, m: &Merged) -> Result<()> {
    let keys = table.key_columns();
    let counters = table.counter_columns();
    let objects = table.json_columns();
    let mut columns: Vec<String> = vec!["tenant_id".into()];
    columns.extend(keys.iter().map(|c| c.to_string()));
    columns.extend(["bucket_at".to_string(), "hours".to_string()]);
    columns.extend(counters.iter().map(|c| c.to_string()));
    columns.push(table.sum_column().into());
    columns.extend(objects.iter().map(|(c, _)| c.to_string()));
    let casts: Vec<String> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let cast = match c.as_str() {
                "tenant_id" | "project_id" => "::uuid",
                "bucket_at" => "::timestamptz",
                "hours" => "::smallint",
                _ if counters.contains(&c.as_str()) => "::bigint",
                _ if c == table.sum_column() => "::double precision",
                _ if objects.iter().any(|(o, _)| o == c) => "::jsonb",
                _ => "",
            };
            format!("${}{cast}", i + 1)
        })
        .collect();
    let mut updates: Vec<String> = counters.iter().map(|c| format!("{c} = t.{c} + EXCLUDED.{c}")).collect();
    updates.push(format!("{0} = t.{0} + EXCLUDED.{0}", table.sum_column()));
    updates.extend(objects.iter().map(|(c, max)| format!("{c} = argus_counter_merge(t.{c}, EXCLUDED.{c}, {})", (*max).min(1000))));
    updates.push("hours = EXCLUDED.hours".into());
    let mut pk: Vec<&str> = keys.to_vec();
    // `bucket_at` is the sixth primary-key column of both tables.
    pk.insert(5, "bucket_at");
    let sql = format!(
        "INSERT INTO {} AS t ({}) VALUES ({}) ON CONFLICT ({}) DO UPDATE SET {}",
        table.name(),
        columns.join(", "),
        casts.join(", "),
        pk.join(", "),
        updates.join(", ")
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(m.tenant_id);
    for (i, v) in key.iter().enumerate() {
        q = if keys[i] == "project_id" { q.bind(Uuid::parse_str(v).ok()) } else { q.bind(v.clone()) };
    }
    q = q.bind(start).bind(hours);
    for n in &m.counters {
        q = q.bind(*n);
    }
    q = q.bind(m.sum);
    for o in &m.objects {
        q = q.bind(serde_json::to_value(o)?);
    }
    q.execute(&mut **tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: i64, hour: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 / 86_400 * 86_400 + day * 86_400 + hour * 3600, 0).unwrap()
    }

    #[test]
    fn a_day_is_one_segment_unless_a_release_appeared_in_it() {
        assert_eq!(segment(at(0, 0), None), (at(0, 0), 24));
        assert_eq!(segment(at(0, 17), None), (at(0, 0), 24));
        // A release appeared at 09:00 of day 0 and one at 00:00 of day 1.
        let splits = BTreeSet::from([at(0, 9), at(1, 0), at(-3, 5)]);
        assert_eq!(segment(at(0, 3), Some(&splits)), (at(0, 0), 9));
        assert_eq!(segment(at(0, 8), Some(&splits)), (at(0, 0), 9));
        assert_eq!(segment(at(0, 9), Some(&splits)), (at(0, 9), 15));
        assert_eq!(segment(at(0, 23), Some(&splits)), (at(0, 9), 15));
        assert_eq!(segment(at(1, 0), Some(&splits)), (at(1, 0), 24));
        assert_eq!(segment(at(-3, 4), Some(&splits)), (at(-3, 0), 5));
        assert_eq!(segment(at(-3, 5), Some(&splits)), (at(-3, 5), 19));
    }

    #[test]
    fn error_codes_keep_the_largest_named_and_the_rest_together() {
        let mut codes: Vec<(String, i64)> = (0..30).map(|i| (format!("E{i:02}"), i + 1)).collect();
        codes.push((super::super::OTHER_KEY.to_string(), 5));
        let capped = capped_codes(codes);
        assert_eq!(capped.len(), MAX_FAILED_CODES as usize);
        assert_eq!(capped.values().sum::<i64>(), (1..=30).sum::<i64>() + 5);
        assert!(capped.contains_key("E29") && !capped.contains_key("E00"));
    }
}

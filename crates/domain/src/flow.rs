//! Business flows (docs/adr/0013): what an operation's events mean for its run, when an open
//! run counts as abandoned, and the duration histogram the rollups store. Pure: no clock, no
//! database.
//!
//! A flow is an operation name. One run of it is the set of `domain` events sharing an
//! `operation_id` on one platform: `<flow>.started`, then at most one of `<flow>.completed`,
//! `<flow>.failed`, `<flow>.cancelled` (wire-v1). Events arrive in any order and any number of
//! times; [`transition`] says what each one changes, so the rollups stay exact whatever the
//! order.

use serde::Serialize;
use std::collections::BTreeMap;

/// Operation names longer than this are not flows (the event name limit is 200).
pub const MAX_FLOW_NAME: usize = 190;

/// An open run is abandoned after this long when the flow has no setting and no history.
/// The product session ends after 30 minutes of inactivity (wire-v1 §3): past that the user is
/// not coming back to the same run.
pub const DEFAULT_TIMEOUT_SECS: i64 = 1800;
/// Bounds of the timeout derived from a flow's own durations.
pub const MIN_DERIVED_TIMEOUT_SECS: i64 = 60;
pub const MAX_DERIVED_TIMEOUT_SECS: i64 = 3600;
/// Bounds of the explicit per-flow setting.
pub const MIN_EXPLICIT_TIMEOUT_SECS: i64 = 1;
pub const MAX_EXPLICIT_TIMEOUT_SECS: i64 = 86_400;
/// Derived timeout = this many times the p99 of completed runs: a run three times slower than
/// the slowest percent is no longer "still running".
pub const TIMEOUT_P99_FACTOR: f64 = 3.0;
/// Completed runs needed before a p99 is trusted enough to replace the default.
pub const MIN_RUNS_FOR_DERIVED_TIMEOUT: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Started,
    Completed,
    Failed,
    Cancelled,
}

/// Splits `<flow>.<phase>` (wire-v1 "Operations"). `None` for any other event name: inside an
/// operation that is a step, outside one it is not part of a flow.
pub fn parse_event_name(name: &str) -> Option<(&str, Phase)> {
    let (flow, suffix) = name.rsplit_once('.')?;
    let phase = match suffix {
        "started" => Phase::Started,
        "completed" => Phase::Completed,
        "failed" => Phase::Failed,
        "cancelled" => Phase::Cancelled,
        _ => return None,
    };
    (!flow.is_empty() && flow.len() <= MAX_FLOW_NAME).then_some((flow, phase))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Started, no result yet, deadline not reached.
    Open,
    Completed,
    Failed,
    Cancelled,
    /// Started and no result arrived within the flow's timeout.
    Abandoned,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Open => "open",
            Outcome::Completed => "completed",
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
            Outcome::Abandoned => "abandoned",
        }
    }

    pub fn parse(s: &str) -> Option<Outcome> {
        Some(match s {
            "open" => Outcome::Open,
            "completed" => Outcome::Completed,
            "failed" => Outcome::Failed,
            "cancelled" => Outcome::Cancelled,
            "abandoned" => Outcome::Abandoned,
            _ => return None,
        })
    }

    /// A final state: the run counts in every rate's denominator.
    pub fn is_settled(self) -> bool {
        self != Outcome::Open
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The `.started` event.
    Start,
    /// A result event: `Completed`, `Failed` or `Cancelled`.
    Result(Outcome),
    /// The deadline passed without a result.
    Timeout,
}

/// What one input adds to the counters of the run's bucket. Every field is −1, 0 or +1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Delta {
    pub started: i32,
    pub completed: i32,
    pub failed: i32,
    pub cancelled: i32,
    pub abandoned: i32,
    /// Runs counted without their `.started` event (it has not arrived, or never will).
    pub implied: i32,
    /// A result that arrived after the run had been counted abandoned.
    pub late: i32,
}

impl Delta {
    pub fn is_zero(&self) -> bool {
        *self == Delta::default()
    }

    fn outcome(mut self, o: Outcome, by: i32) -> Self {
        match o {
            Outcome::Completed => self.completed += by,
            Outcome::Failed => self.failed += by,
            Outcome::Cancelled => self.cancelled += by,
            Outcome::Abandoned => self.abandoned += by,
            Outcome::Open => {}
        }
        self
    }
}

/// The run as the rollups know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// Its start was counted (by a `.started` event, or implied by a result).
    pub counted: bool,
    /// The `.started` event itself was seen.
    pub start_seen: bool,
    pub outcome: Outcome,
}

impl Run {
    pub const NEW: Run = Run { counted: false, start_seen: false, outcome: Outcome::Open };
}

/// Applies one input. Idempotent: the same input twice changes nothing the second time.
///
/// * The first result wins. A second, different result of the same run (an SDK bug, or a
///   backend echoing the client's operation) is ignored: one run has one outcome.
/// * A result without a start implies the start, so `completed ≤ started` always holds and a
///   start lost to a quota does not make the rates lie.
/// * A result after the timeout takes the abandonment back: the run was slow or its events
///   were late, not abandoned.
pub fn transition(run: Run, input: Input) -> (Run, Delta) {
    let mut d = Delta::default();
    let mut next = run;
    match input {
        Input::Start => {
            if !run.counted {
                d.started = 1;
                next.counted = true;
            } else if !run.start_seen {
                d.implied = -1;
            }
            next.start_seen = true;
        }
        Input::Result(o) if matches!(o, Outcome::Completed | Outcome::Failed | Outcome::Cancelled) => {
            if !run.counted {
                d.started = 1;
                d.implied = 1;
                next.counted = true;
                next.outcome = o;
                d = d.outcome(o, 1);
            } else if run.outcome == Outcome::Open {
                next.outcome = o;
                d = d.outcome(o, 1);
            } else if run.outcome == Outcome::Abandoned {
                next.outcome = o;
                d = d.outcome(Outcome::Abandoned, -1).outcome(o, 1);
                d.late = 1;
            }
        }
        Input::Result(_) => {}
        Input::Timeout => {
            if run.counted && run.outcome == Outcome::Open {
                next.outcome = Outcome::Abandoned;
                d.abandoned = 1;
            }
        }
    }
    (next, d)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeoutSource {
    /// Set for this flow by a project admin.
    Setting,
    /// 3 × p99 of the flow's completed runs, within the floor and ceiling.
    DerivedFromP99,
    /// Too little history: the session inactivity timeout.
    Default,
}

impl TimeoutSource {
    pub fn as_str(self) -> &'static str {
        match self {
            TimeoutSource::Setting => "setting",
            TimeoutSource::DerivedFromP99 => "derived_from_p99",
            TimeoutSource::Default => "default",
        }
    }
}

/// Timeout from the flow's own history: `None` until enough completed runs exist.
pub fn derived_timeout_secs(completed_runs: u64, p99_ms: Option<f64>) -> Option<i64> {
    let p99 = p99_ms.filter(|p| p.is_finite() && *p >= 0.0)?;
    if completed_runs < MIN_RUNS_FOR_DERIVED_TIMEOUT {
        return None;
    }
    let secs = (TIMEOUT_P99_FACTOR * p99 / 1000.0).ceil();
    Some((secs.min(MAX_DERIVED_TIMEOUT_SECS as f64) as i64).clamp(MIN_DERIVED_TIMEOUT_SECS, MAX_DERIVED_TIMEOUT_SECS))
}

/// The timeout a new run of the flow gets: the setting, else the derived value, else the default.
pub fn effective_timeout(setting_secs: Option<i64>, derived_secs: Option<i64>) -> (i64, TimeoutSource) {
    if let Some(s) = setting_secs {
        return (s.clamp(MIN_EXPLICIT_TIMEOUT_SECS, MAX_EXPLICIT_TIMEOUT_SECS), TimeoutSource::Setting);
    }
    match derived_secs {
        Some(d) => (d.clamp(MIN_DERIVED_TIMEOUT_SECS, MAX_DERIVED_TIMEOUT_SECS), TimeoutSource::DerivedFromP99),
        None => (DEFAULT_TIMEOUT_SECS, TimeoutSource::Default),
    }
}

/// Why a flow has the timeout it has, in one sentence for a person (docs/adr/0030). Every value
/// in it is a constant above, so the answer and the rule cannot drift apart.
pub fn explain_timeout(seconds: i64, source: TimeoutSource, derived_secs: Option<i64>) -> String {
    match source {
        TimeoutSource::Setting => format!(
            "{seconds} s: set for this flow by a project admin (allowed {MIN_EXPLICIT_TIMEOUT_SECS} s – {MAX_EXPLICIT_TIMEOUT_SECS} s). It applies to runs started after the change; {}.",
            match derived_secs {
                Some(d) => format!("the flow's own history would give {d} s"),
                None => "the flow has too little history for a derived value".to_string(),
            }
        ),
        TimeoutSource::DerivedFromP99 => format!(
            "{seconds} s: {TIMEOUT_P99_FACTOR} × the p99 of the flow's completed runs over 14 days, kept within {MIN_DERIVED_TIMEOUT_SECS} s – {MAX_DERIVED_TIMEOUT_SECS} s and refreshed hourly. \
             A completed run took longer than its p99 only once in a hundred times, and three times that is far beyond what a working run needs, \
             so a run without a result by then was given up; the floor keeps a fast flow's slow network from counting as abandonment, \
             the ceiling keeps one stuck outlier from hiding abandonment for hours."
        ),
        TimeoutSource::Default => format!(
            "{seconds} s: the flow has fewer than {MIN_RUNS_FOR_DERIVED_TIMEOUT} completed runs to learn from, so the session inactivity timeout of wire-v1 applies: \
             a user idle that long is not coming back to the run. Set a timeout for the flow if it should be judged sooner (a payment that must answer in seconds) \
             or later (a run that waits for a person)."
        ),
    }
}

// ---------------------------------------------------------------------------------------------
// Duration histogram
// ---------------------------------------------------------------------------------------------

/// Buckets per doubling of the value. Bucket edges are powers of 2^(1/8), so a value is known
/// to within ±4.4 % of its bucket's geometric centre whatever its magnitude.
pub const BUCKETS_PER_OCTAVE: u32 = 8;
/// Last bucket: everything from 2^24 (4.6 hours in milliseconds) up.
pub const MAX_BUCKET: u16 = 1 + 24 * BUCKETS_PER_OCTAVE as u16;

/// Bucket of a non-negative value. Bucket 0 holds everything below 1; bucket `i ≥ 1` holds
/// `[2^((i−1)/8), 2^(i/8))`.
pub fn bucket_of(value: f64) -> u16 {
    if value.is_nan() || value < 1.0 {
        return 0;
    }
    let i = 1.0 + (value.log2() * f64::from(BUCKETS_PER_OCTAVE)).floor();
    if i >= f64::from(MAX_BUCKET) { MAX_BUCKET } else { i as u16 }
}

/// `[lower, upper)` of a bucket. The last bucket has no upper edge; one bucket width is used.
pub fn bucket_bounds(bucket: u16) -> (f64, f64) {
    if bucket == 0 {
        return (0.0, 1.0);
    }
    let edge = |i: u16| 2f64.powf(f64::from(i) / f64::from(BUCKETS_PER_OCTAVE));
    (edge(bucket - 1), edge(bucket))
}

/// A mergeable distribution: counts per fixed bucket. Fixed edges instead of a t-digest or a
/// DDSketch library because merging is integer addition per key — expressible in one SQL
/// upsert and one `GROUP BY`, exact under any merge order — and the relative error is fixed
/// and known. The price is resolution: a shift smaller than a bucket cannot be seen, which is
/// far below the effect size a verdict needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Histogram {
    counts: BTreeMap<u16, u64>,
    total: u64,
}

impl Histogram {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, value: f64) {
        self.add(bucket_of(value), 1);
    }

    pub fn add(&mut self, bucket: u16, count: u64) {
        if count > 0 {
            *self.counts.entry(bucket.min(MAX_BUCKET)).or_insert(0) += count;
            self.total += count;
        }
    }

    pub fn merge(&mut self, other: &Histogram) {
        for (b, c) in &other.counts {
            self.add(*b, *c);
        }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// What was added to `earlier` to make `self` (both cumulative counts of one stream).
    /// `None` when some bucket of `earlier` is larger: they are not counts of one stream.
    pub fn minus(&self, earlier: &Histogram) -> Option<Histogram> {
        let mut out = Histogram::new();
        for (b, c) in &earlier.counts {
            if self.counts.get(b).copied().unwrap_or(0) < *c {
                return None;
            }
        }
        for (b, c) in &self.counts {
            out.add(*b, c - earlier.counts.get(b).copied().unwrap_or(0));
        }
        Some(out)
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Buckets in ascending order with their counts.
    pub fn buckets(&self) -> impl Iterator<Item = (u16, u64)> + '_ {
        self.counts.iter().map(|(b, c)| (*b, *c))
    }

    /// The bucket that contains quantile `q` (0..=1).
    pub fn quantile_bucket(&self, q: f64) -> Option<u16> {
        if self.total == 0 {
            return None;
        }
        let rank = (q.clamp(0.0, 1.0) * self.total as f64).ceil().max(1.0) as u64;
        let mut seen = 0u64;
        for (b, c) in &self.counts {
            seen += c;
            if seen >= rank {
                return Some(*b);
            }
        }
        self.counts.keys().next_back().copied()
    }

    /// Quantile `q` (0..=1), interpolated inside its bucket on the log scale the edges are
    /// spaced on. `None` for an empty histogram.
    pub fn quantile(&self, q: f64) -> Option<f64> {
        if self.total == 0 {
            return None;
        }
        let target = q.clamp(0.0, 1.0) * self.total as f64;
        let mut seen = 0f64;
        for (b, c) in &self.counts {
            let c = *c as f64;
            if seen + c >= target {
                let fraction = ((target - seen) / c).clamp(0.0, 1.0);
                let (lo, hi) = bucket_bounds(*b);
                return Some(if *b == 0 { lo + (hi - lo) * fraction } else { lo * (hi / lo).powf(fraction) });
            }
            seen += c;
        }
        self.counts.keys().next_back().map(|b| bucket_bounds(*b).1)
    }

    /// Samples in buckets strictly above `bucket`.
    pub fn count_above(&self, bucket: u16) -> u64 {
        self.counts.range((std::ops::Bound::Excluded(bucket), std::ops::Bound::Unbounded)).map(|(_, c)| *c).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_names_split_into_flow_and_phase() {
        assert_eq!(parse_event_name("checkout.started"), Some(("checkout", Phase::Started)));
        assert_eq!(parse_event_name("offer.submit.failed"), Some(("offer.submit", Phase::Failed)));
        assert_eq!(parse_event_name("checkout.completed"), Some(("checkout", Phase::Completed)));
        assert_eq!(parse_event_name("checkout.cancelled"), Some(("checkout", Phase::Cancelled)));
        // A step inside an operation, or anything else.
        assert_eq!(parse_event_name("checkout.payment_step"), None);
        assert_eq!(parse_event_name("started"), None);
        assert_eq!(parse_event_name(".started"), None);
        assert_eq!(parse_event_name(&format!("{}.started", "x".repeat(MAX_FLOW_NAME + 1))), None);
    }

    fn apply(inputs: &[Input]) -> (Run, Delta) {
        let mut run = Run::NEW;
        let mut total = Delta::default();
        for i in inputs {
            let (next, d) = transition(run, *i);
            run = next;
            total.started += d.started;
            total.completed += d.completed;
            total.failed += d.failed;
            total.cancelled += d.cancelled;
            total.abandoned += d.abandoned;
            total.implied += d.implied;
            total.late += d.late;
        }
        (run, total)
    }

    const OK: Input = Input::Result(Outcome::Completed);
    const FAIL: Input = Input::Result(Outcome::Failed);

    #[test]
    fn a_run_is_counted_once_in_whatever_order_its_events_arrive() {
        let expected = Delta { started: 1, completed: 1, ..Default::default() };
        // In order, reversed, and with every event repeated.
        for order in [vec![Input::Start, OK], vec![OK, Input::Start], vec![Input::Start, Input::Start, OK, OK], vec![OK, OK, Input::Start, Input::Start]] {
            let (run, d) = apply(&order);
            assert_eq!((run.outcome, run.counted, run.start_seen), (Outcome::Completed, true, true), "{order:?}");
            assert_eq!(d, expected, "{order:?}");
        }
        // A result whose start never arrives still counts as a started run, flagged as implied.
        let (run, d) = apply(&[FAIL]);
        assert_eq!((run.outcome, run.start_seen), (Outcome::Failed, false));
        assert_eq!(d, Delta { started: 1, failed: 1, implied: 1, ..Default::default() });
    }

    #[test]
    fn the_first_result_wins() {
        let (run, d) = apply(&[Input::Start, OK, FAIL, Input::Result(Outcome::Cancelled)]);
        assert_eq!(run.outcome, Outcome::Completed);
        assert_eq!(d, Delta { started: 1, completed: 1, ..Default::default() });
        // "Open" or "abandoned" are not results an event can report.
        let (run, d) = apply(&[Input::Start, Input::Result(Outcome::Abandoned), Input::Result(Outcome::Open)]);
        assert_eq!((run.outcome, d), (Outcome::Open, Delta { started: 1, ..Default::default() }));
    }

    #[test]
    fn abandonment_needs_the_timeout_and_a_late_result_takes_it_back() {
        // Open until the deadline, whatever else happens to the session.
        let (run, d) = apply(&[Input::Start]);
        assert_eq!((run.outcome, d.abandoned), (Outcome::Open, 0));
        let (run, d) = apply(&[Input::Start, Input::Timeout, Input::Timeout]);
        assert_eq!((run.outcome, d), (Outcome::Abandoned, Delta { started: 1, abandoned: 1, ..Default::default() }));
        // The result arrives after all: the run was late, not abandoned.
        let (run, d) = apply(&[Input::Start, Input::Timeout, OK]);
        assert_eq!(run.outcome, Outcome::Completed);
        assert_eq!(d, Delta { started: 1, completed: 1, late: 1, ..Default::default() });
        // A timeout never touches a finished run or one that was never started.
        assert_eq!(apply(&[Input::Start, FAIL, Input::Timeout]).1, Delta { started: 1, failed: 1, ..Default::default() });
        assert_eq!(apply(&[Input::Timeout]), (Run::NEW, Delta::default()));
        // The late start of an abandoned run changes nothing but the "implied" bookkeeping.
        let (_, d) = apply(&[FAIL, Input::Start]);
        assert_eq!(d, Delta { started: 1, failed: 1, ..Default::default() });
    }

    #[test]
    fn timeout_comes_from_the_setting_then_the_flows_own_p99_then_the_default() {
        assert_eq!(effective_timeout(Some(45), Some(600)), (45, TimeoutSource::Setting));
        assert_eq!(effective_timeout(Some(0), None), (MIN_EXPLICIT_TIMEOUT_SECS, TimeoutSource::Setting));
        assert_eq!(effective_timeout(Some(10_000_000), None), (MAX_EXPLICIT_TIMEOUT_SECS, TimeoutSource::Setting));
        assert_eq!(effective_timeout(None, Some(600)), (600, TimeoutSource::DerivedFromP99));
        assert_eq!(effective_timeout(None, None), (DEFAULT_TIMEOUT_SECS, TimeoutSource::Default));

        // 3 × p99, never below a minute, never above an hour.
        assert_eq!(derived_timeout_secs(500, Some(200_000.0)), Some(600));
        assert_eq!(derived_timeout_secs(500, Some(800.0)), Some(MIN_DERIVED_TIMEOUT_SECS));
        assert_eq!(derived_timeout_secs(500, Some(9_000_000.0)), Some(MAX_DERIVED_TIMEOUT_SECS));
        assert_eq!(derived_timeout_secs(500, Some(f64::INFINITY)), None);
        // Too few completed runs: a p99 of 29 samples is its maximum.
        assert_eq!(derived_timeout_secs(MIN_RUNS_FOR_DERIVED_TIMEOUT - 1, Some(200_000.0)), None);
        assert_eq!(derived_timeout_secs(MIN_RUNS_FOR_DERIVED_TIMEOUT, Some(200_000.0)), Some(600));
        assert_eq!(derived_timeout_secs(500, None), None);
    }

    #[test]
    fn buckets_have_a_fixed_relative_width() {
        assert_eq!(bucket_of(0.0), 0);
        assert_eq!(bucket_of(0.99), 0);
        assert_eq!(bucket_of(-5.0), 0);
        assert_eq!(bucket_of(f64::NAN), 0);
        assert_eq!(bucket_of(1.0), 1);
        assert_eq!(bucket_of(2.0), 9);
        assert_eq!(bucket_of(1024.0), 81);
        assert_eq!(bucket_of(1e12), MAX_BUCKET);
        assert_eq!(bucket_of(f64::INFINITY), MAX_BUCKET);
        for v in [1.0, 3.7, 42.0, 999.0, 12_345.6, 3_600_000.0] {
            let (lo, hi) = bucket_bounds(bucket_of(v));
            assert!(lo <= v && v < hi, "{v} not in [{lo}, {hi})");
            assert!((hi / lo - 2f64.powf(1.0 / 8.0)).abs() < 1e-12);
        }
    }

    #[test]
    fn quantiles_survive_merging_within_the_bucket_error() {
        // 1..=10 000 ms, split over three histograms merged in a different order.
        let mut parts = [Histogram::new(), Histogram::new(), Histogram::new()];
        for v in 1..=10_000u32 {
            parts[(v % 3) as usize].record(f64::from(v));
        }
        let mut a = Histogram::new();
        parts.iter().for_each(|p| a.merge(p));
        let mut b = Histogram::new();
        parts.iter().rev().for_each(|p| b.merge(p));
        assert_eq!(a, b);
        assert_eq!(a.total(), 10_000);
        for (q, exact) in [(0.5, 5_000.0), (0.75, 7_500.0), (0.95, 9_500.0), (0.99, 9_900.0)] {
            let got = a.quantile(q).unwrap();
            assert!((got / exact - 1.0).abs() < 0.045, "q{q}: {got} vs {exact}");
        }
        assert_eq!(Histogram::new().quantile(0.5), None);
        assert_eq!(a.quantile_bucket(1.0), Some(bucket_of(10_000.0)));
        assert_eq!(a.count_above(bucket_of(10_000.0)), 0);
        assert_eq!(a.count_above(0), 10_000);
        // One value: every quantile is inside its bucket.
        let mut one = Histogram::new();
        one.record(250.0);
        let (lo, hi) = bucket_bounds(bucket_of(250.0));
        assert!((lo..=hi).contains(&one.quantile(0.5).unwrap()) && (lo..=hi).contains(&one.quantile(0.99).unwrap()));
    }
}

//! False alarms of verdicts that are evaluated again and again (G13, docs/adr/0030).
//!
//! A release is judged after every burst of events for weeks: one comparison of one key is
//! looked at thousands of times, on windows that overlap almost completely. The level of ONE
//! test says nothing about the chance that some look of a key's life crosses it. These
//! simulations run the evaluation rules exactly as the worker applies them — the same windows,
//! the same state machine — on null traffic (target and baseline drawn from ONE rate) and
//! count what they would have announced.
//!
//! `cargo test --release -p argus-domain --test repeated_looks -- --ignored --nocapture` prints
//! the full grid; the always-on test runs a smaller grid and holds the bound.

use argus_domain::signal::{self, Finding, Proportion};

/// SplitMix64: a fixed-seed generator, the same stream on every machine.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn uniform(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn poisson(&mut self, mean: f64) -> i64 {
        if mean > 60.0 {
            // Normal approximation; exact enough for arrival counts.
            let (u, v) = (self.uniform().max(1e-300), self.uniform());
            let z = (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos();
            return (mean + z * mean.sqrt()).round().max(0.0) as i64;
        }
        let (limit, mut k, mut p) = ((-mean).exp(), 0i64, 1.0);
        loop {
            p *= self.uniform();
            if p <= limit {
                return k;
            }
            k += 1;
        }
    }
    fn binomial(&mut self, n: i64, p: f64) -> i64 {
        (0..n).filter(|_| self.uniform() < p).count() as i64
    }
}

/// One key of one release over its life: hourly buckets of a target and a concurrent baseline.
#[derive(Clone, Copy)]
struct Traffic {
    /// The one failure (or abandonment) rate of both sides.
    rate: f64,
    /// The target's rate when it differs (a real regression), from hour `.0` on.
    broken: Option<(usize, f64)>,
    /// Settled sessions per hour of the target release and of the baseline release next to it.
    target_per_hour: f64,
    baseline_per_hour: f64,
}

/// What a key's life produced.
#[derive(Default, Debug, Clone, Copy)]
struct Life {
    /// Incidents opened (state went from not regressed to regressed).
    incidents: u32,
    /// Look at which the first incident opened.
    first: Option<usize>,
}

const DAYS: usize = 14;
const LOOKS_PER_HOUR: usize = 4;

/// Runs one key of one release through `DAYS` of looks: the target window is the release's last
/// 24 hours when they hold [`signal::MIN_RATE_UNITS`], else everything since it appeared; the
/// baseline is the concurrent release in the same hours (the like-with-like choice of a staged
/// rollout); the state machine is the worker's.
fn live(rng: &mut Rng, t: Traffic, rule: &dyn Fn(&mut Gate, Proportion, Proportion, usize) -> Finding) -> Life {
    let hours = DAYS * 24;
    let mut target = vec![(0i64, 0i64); hours];
    let mut baseline = vec![(0i64, 0i64); hours];
    let mut regressed = false;
    let mut life = Life::default();
    let mut gate = Gate::default();
    for h in 0..hours {
        for look in 0..LOOKS_PER_HOUR {
            let target_rate = t.broken.filter(|(from, _)| h >= *from).map_or(t.rate, |(_, r)| r);
            for (side, per_hour, rate) in [(&mut target, t.target_per_hour, target_rate), (&mut baseline, t.baseline_per_hour, t.rate)] {
                let n = rng.poisson(per_hour / LOOKS_PER_HOUR as f64);
                let k = rng.binomial(n, rate);
                side[h].0 += k;
                side[h].1 += n;
            }
            let sum = |v: &[(i64, i64)], from: usize| {
                v[from..=h].iter().fold(Proportion::default(), |p, (k, n)| Proportion { affected: p.affected + k, units: p.units + n })
            };
            let recent_from = h.saturating_sub(signal::RECENT_WINDOW_HOURS as usize - 1);
            let from = if signal::pick_target_window(sum(&target, recent_from).units, signal::MIN_RATE_UNITS) == signal::TargetWindow::Recent {
                recent_from
            } else {
                0
            };
            let now = h * LOOKS_PER_HOUR + look;
            gate.hour = h;
            gate.regressed = regressed;
            gate.all = (sum(&target, 0), sum(&baseline, 0));
            let finding = rule(&mut gate, sum(&target, from), sum(&baseline, from), now);
            let next = signal::next_regressed(regressed, finding);
            if next && !regressed {
                life.incidents += 1;
                life.first.get_or_insert(now);
            }
            regressed = next;
        }
    }
    life
}

/// What a rule may remember between looks of one key (the worker keeps it in a row).
#[derive(Default)]
struct Gate {
    hour: usize,
    regressed: bool,
    /// The candidate look: its hour, the cumulative counts of both sides then, and the target
    /// units the confirmation needs (`signal::confirmation_units`) — as the worker stores them.
    since: Option<(usize, Proportion, Proportion, i64)>,
    /// Cumulative counts of both sides now.
    all: (Proportion, Proportion),
    quiet_until: usize,
}

/// The rule of G13: a look opens at once only on overwhelming evidence; otherwise the first
/// `worse` look makes the key a candidate, and the hours after it must show the rise again.
fn confirmed(g: &mut Gate, target: Proportion, baseline: Proportion, _: usize) -> Finding {
    let d = signal::decide_rate(target, baseline);
    if g.regressed {
        g.since = None;
        return d.finding;
    }
    let hold = if d.finding == Finding::Worse { Finding::Elevated } else { d.finding };
    if let Some((since, t0, b0, need)) = g.since {
        let minus = |now: Proportion, then: Proportion| Proportion { affected: now.affected - then.affected, units: now.units - then.units };
        let (t, b) = (minus(g.all.0, t0), minus(g.all.1, b0));
        if t.units < need || b.units < signal::MIN_RATE_UNITS {
            return if d.finding == Finding::Worse && d.p_value.is_some_and(|p| p < signal::RATE_IMMEDIATE_ALPHA) { Finding::Worse } else { hold };
        }
        g.since = None;
        if signal::confirms_rate(t, b) {
            return Finding::Worse;
        }
        g.quiet_until = since + signal::RECENT_WINDOW_HOURS as usize;
        return hold;
    }
    if d.finding == Finding::Worse {
        if d.p_value.is_some_and(|p| p < signal::RATE_IMMEDIATE_ALPHA) {
            return Finding::Worse;
        }
        if g.hour >= g.quiet_until {
            g.since = Some((g.hour, g.all.0, g.all.1, signal::confirmation_units(signal::MIN_RATE_UNITS, target.rate())));
        }
    }
    hold
}

/// The rule before G13: every look is a test at `RATE_ALPHA`.
fn per_look(_: &mut Gate, target: Proportion, baseline: Proportion, _: usize) -> Finding {
    signal::decide_rate(target, baseline).finding
}

fn grid() -> Vec<Traffic> {
    let mut out = Vec::new();
    for rate in [0.01, 0.03, 0.1, 0.3] {
        for per_hour in [3.0, 20.0, 100.0] {
            for staged in [1.0, 5.0] {
                out.push(Traffic { rate, broken: None, target_per_hour: per_hour, baseline_per_hour: per_hour * staged });
            }
        }
    }
    out
}

fn measure(name: &str, keys_per_cell: u32, rule: &dyn Fn(&mut Gate, Proportion, Proportion, usize) -> Finding) -> (u32, u32, u32) {
    let mut rng = Rng(0x0613_0030);
    let (mut keys, mut with_incident, mut incidents) = (0u32, 0u32, 0u32);
    for t in grid() {
        let (mut cell_keys, mut cell_incidents) = (0u32, 0u32);
        for _ in 0..keys_per_cell {
            let life = live(&mut rng, t, rule);
            keys += 1;
            cell_keys += 1;
            with_incident += u32::from(life.incidents > 0);
            incidents += life.incidents;
            cell_incidents += life.incidents;
        }
        println!(
            "{name}: rate {:>4} target {:>5}/h baseline {:>5}/h: {cell_incidents} false incident(s) in {cell_keys} key-lives of {DAYS} days",
            t.rate, t.target_per_hour, t.baseline_per_hour
        );
    }
    println!("{name}: {with_incident} of {keys} keys had a false incident in {DAYS} days ({incidents} incidents)");
    (keys, with_incident, incidents)
}

#[test]
#[ignore = "measurement: prints the false-alarm grid (run with --release --ignored --nocapture)"]
fn measure_false_alarms_of_repeated_looks() {
    measure("per-look", 200, &per_look);
    measure("confirmed", 200, &confirmed);
    power("per-look", &per_look);
    power("confirmed", &confirmed);
}

/// Real regressions: found at all, and how late (in hours after the break).
fn power(name: &str, rule: &dyn Fn(&mut Gate, Proportion, Proportion, usize) -> Finding) {
    let mut rng = Rng(0x0613_0031);
    for (rate, broken, per_hour, at) in [
        (0.03, 0.30, 3.0, 0),
        (0.03, 0.30, 20.0, 0),
        (0.03, 0.30, 20.0, 72),
        (0.03, 0.08, 20.0, 0),
        (0.01, 0.03, 100.0, 0),
        (0.2, 0.4, 20.0, 0),
        (0.2, 0.32, 100.0, 48),
    ] {
        let t = Traffic { rate, broken: Some((at, broken)), target_per_hour: per_hour, baseline_per_hour: per_hour * 4.0 };
        let lives: Vec<Life> = (0..100).map(|_| live(&mut rng, t, rule)).collect();
        let found: Vec<f64> = lives.iter().filter_map(|l| l.first).map(|look| look as f64 / LOOKS_PER_HOUR as f64 - at as f64).collect();
        let mut sorted = found.clone();
        sorted.sort_by(f64::total_cmp);
        let median = sorted.get(sorted.len() / 2).copied();
        println!("{name}: {rate} -> {broken} at {per_hour}/h from hour {at}: found in {} of 100, median {:?} h after the break", found.len(), median);
    }
}

/// Error verdicts (ADR 0007): an issue seen in the baseline release, evaluated on the whole life
/// of both releases after every burst. `escalated` is announced once per issue and release.
fn error_life(rng: &mut Rng, rate: f64, target_per_hour: f64, baseline_history: i64, baseline_per_hour: f64, confirm: bool) -> bool {
    use argus_domain::regression::{self, Exposure, IssueCounts, Verdict};
    let (mut kt, mut nt) = (0i64, 0i64);
    let mut kb = rng.binomial(baseline_history, rate);
    let mut nb = baseline_history;
    let mut candidate: Option<(i64, i64, i64)> = None;
    let mut quiet_until = 0usize;
    for h in 0..DAYS * 24 {
        for _ in 0..LOOKS_PER_HOUR {
            let n = rng.poisson(target_per_hour / LOOKS_PER_HOUR as f64);
            kt += rng.binomial(n, rate);
            nt += n;
            let n = rng.poisson(baseline_per_hour / LOOKS_PER_HOUR as f64);
            kb += rng.binomial(n, rate);
            nb += n;
            if nt < regression::MIN_SESSIONS {
                continue;
            }
            let d = regression::decide(
                IssueCounts { target: kt, baseline: kb, seen_before: true, regressed: false },
                Exposure { target: nt, baseline: nb, earlier_total: nb },
            );
            if !confirm {
                if d.verdict == Verdict::Escalated {
                    return true;
                }
                continue;
            }
            if let Some((k0, n0, need)) = candidate {
                if nt - n0 >= need {
                    candidate = None;
                    if regression::confirms_escalation(kt - k0, nt - n0, kb, nb) {
                        return true;
                    }
                    quiet_until = h + 24;
                }
            } else if d.verdict == Verdict::Escalated {
                if d.p_value.is_some_and(|p| p < regression::ESCALATED_IMMEDIATE_ALPHA) {
                    return true;
                }
                if h >= quiet_until {
                    candidate = Some((kt, nt, signal::confirmation_units(regression::MIN_SESSIONS, Some(kt as f64 / nt as f64))));
                }
            }
        }
    }
    false
}

#[test]
#[ignore = "measurement: prints the false-alarm count of error escalations (run with --release --ignored --nocapture)"]
fn measure_false_escalations_of_repeated_looks() {
    for confirm in [false, true] {
        let mut rng = Rng(0x0613_0032);
        let (mut lives, mut escalated) = (0u32, 0u32);
        for rate in [0.005, 0.02, 0.1] {
            for per_hour in [3.0, 20.0, 100.0] {
                for (history, concurrent) in [(1_000, 0.0), (20_000, 0.0), (2_000, 4.0)] {
                    for _ in 0..100 {
                        lives += 1;
                        escalated += u32::from(error_life(&mut rng, rate, per_hour, history, per_hour * concurrent, confirm));
                    }
                }
            }
        }
        println!("errors, confirm {confirm}: {escalated} of {lives} unchanged issues were announced as escalated within {DAYS} days");
    }
}

/// Always on (a smaller grid of the measurement above, same seed): with the confirmation, at
/// most one unchanged key of 480 opens a false incident in 14 days of looks, and a real break
/// is still found every time.
#[test]
fn confirmation_keeps_false_alarms_of_repeated_looks_rare() {
    let (keys, with_incident, _) = measure("confirmed", 20, &confirmed);
    assert_eq!(keys, 480);
    assert!(with_incident <= 1, "{with_incident} of {keys} unchanged keys opened a false incident");
    let mut rng = Rng(0x0613_0033);
    let t = Traffic { rate: 0.03, broken: Some((0, 0.30)), target_per_hour: 20.0, baseline_per_hour: 80.0 };
    let found = (0..20).filter(|_| live(&mut rng, t, &confirmed).first.is_some()).count();
    assert_eq!(found, 20, "3 % -> 30 % at 20 sessions an hour must always be found");
}

//! How the repository's recorded scenarios rank under priority rule v1 (docs/adr/0037, the
//! table "Recorded scenarios"). The numbers come from the recorded definitions themselves:
//! `scripts/release-scenarios/scenarios.json` (G13, read here), `scripts/crash-matrix/matrix.json`
//! (G6: one device, one user per cell) and `scripts/fullstack-matrix/matrix.json` (one synthetic
//! user per scenario). `cargo test -p argus-domain --test priority_scenarios -- --nocapture`
//! prints the table.

use argus_domain::priority::{FixRef, FlowHit, Inputs, Kind, Level, ReleaseFact, UserBasis, Verdict, assess};
use serde_json::Value;

fn scenarios() -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/release-scenarios/scenarios.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// The G13 error issue of a situation: the failures of the `now` phase that the app captured as
/// exceptions inside the critical flow (`capture` is not false), with every release's users as
/// the active ones. `None` when the situation captures no exception (expected failures only).
fn g13(situation: &str) -> Option<(Inputs, String)> {
    let spec = scenarios();
    let now = spec["situations"][situation]["now"].as_array().unwrap().clone();
    let active: i64 = now.iter().map(|r| r["users"].as_i64().unwrap()).sum();
    let captured: Vec<&Value> = now.iter().filter(|r| r["capture"] != false).collect();
    if captured.is_empty() {
        return None;
    }
    let failed: i64 = captured.iter().map(|r| r["failed"].as_i64().unwrap()).sum();
    let code = captured[0]["code"].as_str().unwrap().to_string();
    let fixed = spec["fixed_code"] == code.as_str();
    let network = captured.iter().any(|r| r["network"] == true);
    let new_release = spec["new"].as_str().unwrap().to_string();
    let verdict = if network {
        // Every release failed in the same hours: the verdict ADR 0030 gives an outage.
        Verdict::NotReleaseSpecific
    } else if fixed {
        Verdict::Regressed
    } else {
        Verdict::Introduced
    };
    let flow = spec["flow"].as_str().unwrap().to_string();
    let inputs = Inputs {
        platform: Some(spec["platform"].as_str().unwrap().into()),
        regressed: fixed,
        fix: fixed.then(|| FixRef { pr_number: None, fixed_in_release: Some(new_release.clone()) }),
        users: failed,
        sessions: failed,
        occurrences: failed,
        active_users: Some(active),
        flows: vec![FlowHit { flow, critical: true, users: failed, runs: failed }],
        release: Some(ReleaseFact { release: new_release, platform: Some("ios".into()), verdict, latest: true }),
        hours_since_first_seen: if fixed { 30.0 } else { 1.0 },
        ..Inputs::error()
    };
    Some((inputs, format!("{code} captured in {failed} failed runs of {active} users")))
}

fn one_user(kind: Kind, level: &str, platform: &str, occurrences: i64) -> Inputs {
    Inputs {
        kind,
        platform: Some(platform.into()),
        expected: matches!(level, "warning" | "info"),
        occurrences,
        basis: if platform == "node" { UserBasis::Occurrences } else { UserBasis::Subjects },
        users: if platform == "node" { occurrences } else { 1 },
        ..Inputs::error()
    }
}

#[test]
fn recorded_scenarios_rank_as_the_adr_says() {
    let mut rows: Vec<(String, String, Option<Level>, String)> = Vec::new();
    let mut add = |source: &str, case: &str, inputs: Option<Inputs>, expect: Option<Level>| {
        let got = inputs.as_ref().map(|i| assess(i, None));
        assert_eq!(got.as_ref().map(|a| a.level), expect, "{source} {case}: {:?}", got.as_ref().map(|a| &a.summary));
        rows.push((
            source.into(),
            case.into(),
            expect,
            got.map_or("no open error issue (the failures are expected, `capture: false`)".into(), |a| format!("{} — {}", a.rule, a.summary)),
        ));
    };

    // G13 release scenarios (docs/evidence/g13-release-scenarios-2026-11-14).
    for (situation, expect) in [
        ("healthy", None),
        ("regression", Some(Level::Urgent)),
        ("outage", Some(Level::Urgent)),
        ("low_traffic", None),
        ("ingest_loss", None),
        ("sdk_loss", None),
    ] {
        let g = g13(situation);
        let case = match &g {
            Some((_, what)) => format!("{situation}: {what}"),
            None => situation.to_string(),
        };
        add("G13", &case, g.map(|g| g.0), expect);
    }
    // The flow regression issue G13 "regression" opens (release health `signal_regressions`).
    add(
        "G13",
        "regression: the offer.submit failure-rate signal",
        Some(Inputs { kind: Kind::FlowSignal { flow: "offer.submit".into(), critical: true }, ..Inputs::error() }),
        Some(Level::Urgent),
    );

    // G6 crash matrix: one device, one user, one occurrence per cell.
    add("G6", "native / prejs / signal / oom crash", Some(one_user(Kind::Crash { anr: false }, "fatal", "android", 1)), Some(Level::High));
    add("G6", "anr", Some(one_user(Kind::Crash { anr: true }, "fatal", "android", 1)), Some(Level::High));
    add("G6", "js_fatal (fatal JS error)", Some(one_user(Kind::Crash { anr: false }, "fatal", "ios", 1)), Some(Level::High));
    add("G6", "handled / rejection / render error", Some(one_user(Kind::Error, "error", "ios", 1)), Some(Level::Low));

    // Full-stack device matrix: one synthetic user per scenario.
    add("full-stack", "net_* (TRPCClientError on the phone)", Some(one_user(Kind::Error, "error", "android", 1)), Some(Level::Low));
    add(
        "full-stack",
        "trpc_validation / trpc_auth / trpc_business (warning on the backend)",
        Some(one_user(Kind::Error, "warning", "node", 1)),
        Some(Level::Low),
    );
    add("full-stack", "dep_pg_* / dep_http (backend error, one occurrence)", Some(one_user(Kind::Error, "error", "node", 1)), Some(Level::Low));
    add("full-stack", "argus_down (80 phone errors of one user)", Some(one_user(Kind::Error, "error", "android", 80)), Some(Level::Low));
    add("full-stack", "argus_down (80 backend errors, no sessions)", Some(one_user(Kind::Error, "error", "node", 80)), Some(Level::Medium));
    add("full-stack", "job_monitor_missed", Some(Inputs { kind: Kind::Monitor, ..Inputs::error() }), Some(Level::High));

    println!("| Source | Case | Level | Rule — sentence |\n|---|---|---|---|");
    for (source, case, level, said) in rows {
        println!("| {source} | {case} | {} | {said} |", level.map_or("—", Level::as_str));
    }
}

//! Grouping replay (docs/adr/0035): recorded and reconstructed batches through the server's own
//! pipeline (ingest validation + scrubbing, normalization, symbolication without artifacts,
//! fingerprint) under grouping version 1 and version 2, compared with the truth — which failure
//! each event really was.
//!
//! * over-merged: an issue holding more than one failure (counted: failures beyond the first);
//! * over-split: a failure spread over more than one issue (counted: issues beyond the first).
//!
//! `cargo test -p argus-symbolication --test grouping_replay -- --nocapture` prints the table
//! (docs/adr/0035 and docs/protocol/grouping.md carry it). The expected numbers are pinned below:
//! a rule change that moves them must update the ADR with them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use argus_domain::fingerprint::{self, Hints};
use argus_domain::validate;
use serde_json::{Map, Value, json};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> Value {
    serde_json::from_slice(&std::fs::read(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))).unwrap()
}

struct Case {
    truth: String,
    raw: Value,
    defaults: Option<Map<String, Value>>,
}

struct Set {
    name: String,
    source: &'static str,
    cases: Vec<Case>,
}

/// (v1 issue hash, v2 issue hash) of one event; `None` when the event makes no issue.
fn group(case: &Case, n: usize) -> Option<(String, String, Vec<String>, String)> {
    let mut raw = case.raw.clone();
    let obj = raw.as_object_mut().unwrap();
    obj.entry("event_id").or_insert_with(|| json!(format!("00000000-0000-4000-8000-{n:012}")));
    obj.entry("occurred_at").or_insert_with(|| json!("2026-11-14T10:00:00Z"));
    obj.entry("kind").or_insert_with(|| json!("error"));
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-14T10:00:05Z").unwrap().into();
    let prepared = validate::prepare_event(raw, case.defaults.as_ref(), now).unwrap_or_else(|r| panic!("{}: rejected {} {}", case.truth, r.reason, r.detail));
    let event = prepared.event;
    let normalized = argus_symbolication::normalize(&event);
    let derived = argus_symbolication::symbolicate(&event, normalized, &HashMap::new(), &argus_symbolication::Config::default(), 1);
    if derived.crash.as_ref().is_some_and(|c| c.classification == "observation") {
        return None;
    }
    let hints = Hints::of_event(&event, event.platform.as_deref());
    let a = fingerprint::compute_version(&derived, &hints, 1).0;
    let b = fingerprint::compute_version(&derived, &hints, 2).0;
    // No recorded truth: the failure is the platform plus the innermost exception's type and text.
    let truth = if case.truth.is_empty() {
        let inner = derived.exceptions.last();
        let text = |o: Option<&String>| o.map(|s| s.lines().next().unwrap_or("").to_string()).unwrap_or_default();
        format!("{} | {} | {}", event.platform.as_deref().unwrap_or("-"), text(inner.and_then(|e| e.ty.as_ref())), text(inner.and_then(|e| e.message.as_ref())))
    } else {
        case.truth.clone()
    };
    Some((a.hash, b.hash, b.components, truth))
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    events: usize,
    failures: usize,
    v1_issues: usize,
    v2_issues: usize,
    v1_merged: usize,
    v2_merged: usize,
    v1_split: usize,
    v2_split: usize,
}

fn measure(set: &Set) -> (Counts, Vec<String>) {
    let mut v1: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut v2: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut by_truth_1: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut by_truth_2: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut components: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut events = 0;
    for (n, case) in set.cases.iter().enumerate() {
        let Some((a, b, c, truth)) = group(case, n + 1) else { continue };
        events += 1;
        v1.entry(a.clone()).or_default().insert(truth.clone());
        v2.entry(b.clone()).or_default().insert(truth.clone());
        by_truth_1.entry(truth.clone()).or_default().insert(a);
        by_truth_2.entry(truth).or_default().insert(b.clone());
        components.entry(b).or_insert(c);
    }
    let merged = |m: &BTreeMap<String, BTreeSet<String>>| m.values().map(|t| t.len() - 1).sum();
    let split = |m: &BTreeMap<String, BTreeSet<String>>| m.values().map(|h| h.len() - 1).sum();
    let counts = Counts {
        events,
        failures: by_truth_2.len(),
        v1_issues: v1.len(),
        v2_issues: v2.len(),
        v1_merged: merged(&v1),
        v2_merged: merged(&v2),
        v1_split: split(&by_truth_1),
        v2_split: split(&by_truth_2),
    };
    let mut notes = Vec::new();
    for (hash, truths) in &v2 {
        if truths.len() > 1 {
            notes.push(format!("v2 merges {truths:?} ({:?})", components[hash]));
        }
    }
    for (truth, hashes) in &by_truth_2 {
        if hashes.len() > 1 {
            let parts: Vec<String> =
                hashes.iter().map(|h| components[h].iter().find(|c| c.starts_with("msg:")).cloned().unwrap_or_else(|| components[h].join(" "))).collect();
            notes.push(format!("v2 splits {truth:?} into {}: {parts:?}", hashes.len()));
        }
    }
    (counts, notes)
}

fn defaults_of(v: &Value) -> Option<Map<String, Value>> {
    v.get("defaults").and_then(Value::as_object).cloned()
}

fn sets() -> Vec<Set> {
    let mut out = Vec::new();
    // Recorded: the full-stack backend and its job worker (scripts/grouping-replay/capture-backend.mjs).
    let capture = read("fixtures/grouping/backend-capture.json");
    let mut cases = Vec::new();
    for b in capture["batches"].as_array().unwrap() {
        for e in b["events"].as_array().unwrap() {
            cases.push(Case { truth: b["label"].as_str().unwrap().to_string(), raw: e.clone(), defaults: defaults_of(b) });
        }
    }
    out.push(Set { name: "node backend + BullMQ worker of the full-stack matrix (pg, redis, partner HTTP)".into(), source: "recorded", cases });

    // Reconstructed sets with their truth.
    for s in read("fixtures/grouping/cases.json")["sets"].as_array().unwrap() {
        let defaults = defaults_of(s);
        let cases = s["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| Case { truth: c["truth"].as_str().unwrap().to_string(), raw: c["event"].clone(), defaults: defaults.clone() })
            .collect();
        let name = s["set"].as_str().unwrap().to_string();
        let source = if name.contains("(recorded") { "recorded" } else { "reconstructed" };
        out.push(Set { name, source, cases });
    }

    // Every SDK batch recorded for wire compatibility: no truth beyond "each event its own
    // failure unless platform, type and message agree" — the regression check that nothing moves.
    let mut cases = Vec::new();
    for f in ["node-0.3.0", "node-0.5.0", "node-0.6.0", "react-native-0.3.0", "react-native-0.5.0", "react-native-0.5.0-native-reports", "react-native-0.6.0"] {
        let doc = read(&format!("fixtures/wire-compat/{f}.json"));
        let batches: Vec<Value> = match doc.get("batches") {
            Some(b) => b.as_array().unwrap().clone(),
            None => vec![doc["batch"].clone()],
        };
        for b in batches {
            for e in b["events"].as_array().into_iter().flatten() {
                if !matches!(e["kind"].as_str(), Some("error" | "crash")) {
                    continue;
                }
                cases.push(Case { truth: String::new(), raw: e.clone(), defaults: defaults_of(&b) });
            }
        }
    }
    out.push(Set { name: "every error / crash of the wire-compat SDK batches (node / RN 0.3–0.6)".into(), source: "recorded", cases });
    out
}

/// (v1 issues, v2 issues, v1 over-merged, v2 over-merged, v1 over-split, v2 over-split) per set,
/// in the order of `sets()`. Moving one of these is a grouping change: say so in docs/adr/0035.
const EXPECTED: &[(usize, usize, usize, usize, usize, usize)] = &[
    (12, 17, 5, 0, 0, 0),
    (1, 10, 9, 0, 0, 0),
    (10, 10, 0, 0, 0, 0),
    (1, 4, 3, 0, 0, 0),
    (2, 2, 0, 0, 0, 0),
    (1, 4, 1, 0, 0, 2),
    (2, 5, 2, 0, 0, 1),
    (1, 1, 1, 1, 0, 0),
    (1, 1, 0, 0, 0, 0),
    (1, 1, 0, 0, 0, 0),
    (2, 2, 0, 0, 0, 0),
    (1, 2, 1, 0, 0, 0),
    (2, 1, 0, 0, 1, 0),
    (1, 1, 0, 0, 0, 0),
    (4, 4, 0, 0, 3, 3),
    (2, 2, 0, 0, 0, 0),
    (8, 8, 0, 0, 0, 0),
];

#[test]
fn replay_v1_and_v2() {
    let mut table =
        String::from("| Set | Source | Events | Failures | Issues v1 → v2 | Over-merged v1 → v2 | Over-split v1 → v2 |\n|---|---|---|---|---|---|---|\n");
    let mut total = Counts::default();
    let mut got = Vec::new();
    let mut all_notes = Vec::new();
    for set in sets() {
        let (c, notes) = measure(&set);
        table.push_str(&format!(
            "| {} | {} | {} | {} | {} → {} | {} → {} | {} → {} |\n",
            set.name, set.source, c.events, c.failures, c.v1_issues, c.v2_issues, c.v1_merged, c.v2_merged, c.v1_split, c.v2_split
        ));
        for n in notes {
            all_notes.push(format!("{}: {n}", set.name));
        }
        total.events += c.events;
        total.failures += c.failures;
        total.v1_issues += c.v1_issues;
        total.v2_issues += c.v2_issues;
        total.v1_merged += c.v1_merged;
        total.v2_merged += c.v2_merged;
        total.v1_split += c.v1_split;
        total.v2_split += c.v2_split;
        got.push((c.v1_issues, c.v2_issues, c.v1_merged, c.v2_merged, c.v1_split, c.v2_split));
    }
    table.push_str(&format!(
        "| **all** | | {} | {} | {} → {} | {} → {} | {} → {} |\n",
        total.events, total.failures, total.v1_issues, total.v2_issues, total.v1_merged, total.v2_merged, total.v1_split, total.v2_split
    ));
    println!("{table}");
    for n in &all_notes {
        println!("- {n}");
    }
    assert_eq!(got, EXPECTED, "the replay numbers moved; update docs/adr/0035 and EXPECTED");
}

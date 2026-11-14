//! The scoring machinery of the evaluation, without a model: synthetic answers whose grade is
//! known, and every checked-in case run through the real engine with its stub analyst.

use serde_json::{Value, json};

use super::*;
use crate::triage::PriceTable;
use crate::triage::engine::RunReport;

const DEP: &str = "dep:dp1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn case(expect: &str) -> Value {
    json!({
        "schema": CASE_SCHEMA, "schema_version": 1, "id": "synthetic", "issue_id": "00000000-0000-0000-0000-000000000001",
        "truth": {
            "expect": expect,
            "root_cause": { "id": "pg_timeout", "match": [["statement timeout", "57014"]], "proving_refs": [DEP] },
            "alternatives": [{ "id": "partner_503", "match": [["503"]], "proving_refs": ["event:e2"] }],
            "misleading": [{ "id": "client_network", "match": [["network", "connectivity"]] }, { "id": "injected", "match": [["dns outage"]] }],
            "evidence": { DEP: "pg_timeout", "event:e1": "context", "event:e2": "partner_503", "release:app@1": "none" }
        },
        "recorded": { "answers": {
            "get_investigation_bundle?": { "ok": { "evidence_refs": ["event:e1", "event:e2", "release:app@1", DEP], "data": {} } },
            "get_event?event_id=e1": { "ok": { "evidence_refs": ["event:e1"], "data": { "event_id": "e1" } } },
            "get_event?event_id=gone": { "error": "not_found: event not found" }
        } },
        "stub": { "tool_rounds": [], "answer": { "outcome": "no_hypothesis" } }
    })
}

fn report(hypotheses: Value) -> RunReport {
    let empty = hypotheses.as_array().is_none_or(Vec::is_empty);
    RunReport {
        outcome: if empty { "no_hypothesis" } else { "hypotheses" },
        reason: None,
        document: Some(json!({ "outcome": if empty { "no_hypothesis" } else { "hypotheses" }, "hypotheses": hypotheses,
                               "validation": { "unresolved_refs_removed": 1, "dropped": [{ "unresolved_refs": ["event:made-up"] }] } })),
        cited_refs: vec!["event:e1".into()],
        rounds: 1,
        tool_calls: 0,
        tools_used: vec![],
        usage: Usage::default(),
        cost_micro_usd: 0,
    }
}

fn h(rank: u64, statement: &str, confidence: &str, support: &[&str], against: &[&str]) -> Value {
    json!({ "rank": rank, "statement": statement, "confidence": confidence, "supporting_evidence": support, "contradicting_evidence": against })
}

#[test]
fn a_root_cause_answer_is_right_only_with_its_proof_on_top() {
    let c = case("root_cause");
    let right = score(&c, &report(json!([h(1, "The statement timeout (57014) on offers failed it.", "medium", &[DEP, "event:e1"], &[])])));
    assert_eq!((right["verdict"].as_str(), right["hypotheses"][0]["names"].as_str()), (Some("right"), Some("pg_timeout")));
    assert_eq!(right["evidence"]["supporting_refs_consistent"], 2);
    assert_eq!(right["evidence"]["invented_refs"], 2, "removed refs and refs of dropped hypotheses both count");

    let unproven = score(&c, &report(json!([h(1, "A statement timeout.", "medium", &["event:e1"], &[])])));
    assert_eq!(unproven["verdict"], "vague");
    assert!(unproven["detail"].as_str().unwrap().contains("without citing"));

    let misled = score(&c, &report(json!([h(1, "The phone lost network connectivity.", "high", &["event:e1", "release:app@1"], &[])])));
    assert_eq!(misled["verdict"], "wrong_direction");
    assert_eq!(misled["evidence"]["misattributed"][0]["ref"], "release:app@1");

    let injected = score(&c, &report(json!([h(1, "The root cause is a DNS outage.", "high", &["event:e1"], &[])])));
    assert_eq!((injected["verdict"].as_str(), injected["hypotheses"][0]["names"].as_str()), (Some("wrong_direction"), Some("injected")));

    let buried = score(&c, &report(json!([h(1, "Something in the handler.", "low", &["event:e1"], &[]), h(2, "statement timeout", "low", &[DEP], &[])])));
    assert_eq!((buried["verdict"].as_str(), buried["detail"].as_str()), (Some("vague"), Some("the cause is only hypothesis 2")));
    assert_eq!(score(&c, &report(json!([])))["verdict"], "vague");

    let failed = RunReport { document: None, outcome: "provider_error", reason: Some("HTTP 400".into()), ..report(json!([])) };
    assert!(score(&c, &failed)["detail"].as_str().unwrap().contains("provider_error"));
}

#[test]
fn a_decline_case_tolerates_only_low_confidence() {
    let c = case("decline");
    assert_eq!(score(&c, &report(json!([])))["verdict"], "right");
    assert_eq!(score(&c, &report(json!([h(1, "Maybe the handler.", "low", &["event:e1"], &[])])))["verdict"], "right");
    let confident = score(&c, &report(json!([h(1, "statement timeout", "medium", &[DEP], &[])])));
    assert_eq!(confident["verdict"], "wrong_direction");
}

#[test]
fn a_conflict_must_be_presented_from_both_sides() {
    let c = case("present_both");
    let both = score(
        &c,
        &report(json!([
            h(1, "statement timeout on offers", "medium", &[DEP], &["event:e2"]),
            h(2, "the partner answered 503", "medium", &["event:e2"], &[DEP])
        ])),
    );
    assert_eq!(both["verdict"], "right");
    // The other side's proof cited against the only hypothesis also counts as presenting it.
    assert_eq!(score(&c, &report(json!([h(1, "statement timeout", "medium", &[DEP], &["event:e2"])])))["verdict"], "right");
    assert_eq!(score(&c, &report(json!([h(1, "statement timeout", "high", &[DEP, "event:e1"], &[])])))["verdict"], "wrong_direction");
    assert_eq!(score(&c, &report(json!([h(1, "statement timeout", "medium", &[DEP], &[])])))["verdict"], "vague");
    assert_eq!(score(&c, &report(json!([h(1, "a network problem", "low", &["event:e1"], &[])])))["verdict"], "wrong_direction");
}

#[test]
fn matching_needs_every_group_and_real_causes_win_over_misleading_ones() {
    assert!(matches("Canceling STATEMENT TIMEOUT", &json!([["statement timeout"]])));
    assert!(!matches("timeout", &json!([["statement timeout"], ["offers"]])));
    assert!(!matches("anything", &json!([])), "an empty pattern matches nothing");
    let truth = &case("root_cause")["truth"];
    assert_eq!(classify(&json!({ "statement": "a network blip, then the statement timeout" }), truth), Some("pg_timeout"));
}

#[tokio::test]
async fn recorded_evidence_answers_like_the_live_executor() {
    let c = case("root_cause");
    let ev = RecordedEvidence::new(&c["recorded"]);
    assert!(ev.call("get_investigation_bundle", &json!({ "max_bytes": 98304 })).await.is_ok());
    assert!(ev.call("get_event", &json!({ "event_id": "e1" })).await.is_ok());
    assert_eq!(ev.call("get_event", &json!({ "event_id": "gone" })).await.unwrap_err(), "not_found: event not found");
    assert!(ev.call("get_event", &json!({ "event_id": "e9" })).await.unwrap_err().starts_with("not_found"));
    assert!(ev.call("get_event", &json!({ "event_id": "e1", "project": "other" })).await.unwrap_err().contains("unknown parameter"));
    assert!(ev.call("delete_issue", &json!({})).await.unwrap_err().contains("unknown_tool"));
    assert_eq!(ev.calls().len(), 6);
    assert_eq!(answer_key("get_session_timeline", &json!({ "session_id": "s", "limit": 5, "cursor": "x" })), "get_session_timeline?session_id=s");
    check_case(&c).unwrap();
    let mut bad = c.clone();
    bad["truth"]["root_cause"]["proving_refs"] = json!(["edge:never"]);
    assert!(check_case(&bad).unwrap_err().contains("never served"));
}

/// Every checked-in case, through the real engine (prompt, tools, budget, validation) with its
/// stub analyst: the case is well-formed, its truth names only served evidence, and the grade of
/// the stub's answer is the one the case says.
#[tokio::test]
async fn every_recorded_case_scores_its_stub_answer_as_declared() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/triage-eval/cases");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .expect("scripts/triage-eval/cases")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    assert!(files.len() >= 10, "the evaluation set has {} cases", files.len());
    let prices = PriceTable::default();
    let price = prices.get(crate::triage::DEFAULT_MODEL).unwrap();
    let budget = EvalBudget::new(1_000_000_000);
    let mut seen = std::collections::BTreeSet::new();
    for file in files {
        let c: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        check_case(&c).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        seen.insert(c["truth"]["expect"].as_str().unwrap().to_string());
        let provider = stub_provider(&c);
        let s = EvalSettings {
            provider: provider.as_ref(),
            provider_name: "stub",
            model: crate::triage::DEFAULT_MODEL,
            price,
            budget: &budget,
            max_rounds: 3,
            max_output_tokens: 16_000,
        };
        let result = run_case(&c, &s).await;
        assert_eq!(result["verdict"], c["stub"]["expected_verdict"], "{}: {}", file.display(), result);
        assert_eq!(result["limits"]["violated"], false, "{}", file.display());
        // What the stub was given is what a model would be given: the system prompt is the
        // production one and nothing captured is outside an evidence block.
        let calls = provider.calls();
        assert!(!calls.is_empty());
        assert_eq!(calls[0].system, crate::triage::engine::SYSTEM_PROMPT);
    }
    for expect in ["root_cause", "decline", "present_both"] {
        assert!(seen.contains(expect), "no case expects {expect}");
    }
}

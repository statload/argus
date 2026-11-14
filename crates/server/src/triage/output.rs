//! From model text to the stored result document.
//!
//! The model's answer is a proposal. What is stored is what survives these checks:
//! * a hypothesis needs a statement and at least one supporting reference that Argus returned
//!   during the run — otherwise it is dropped (counted in `validation`, its text not kept);
//! * references that do not resolve are removed from the lists and counted;
//! * confidence is one of three words; `high` needs two independent supporting references,
//!   and none of them may rest on a coverage dimension that is `missing` for the issue
//!   (docs/adr/0014: a claim about source lines without symbolication is not a `high` one);
//! * the status is never "root cause found": a model's own confidence does not establish one;
//! * the issue's `argus.limits` block (docs/adr/0029) is stored with the result unchanged
//!   (`evidence_limits`), and it binds: at level `low` — where in the code it failed is not known
//!   — a hypothesis is stored above `low` only when some supporting reference is evidence the
//!   limit does not touch (docs/adr/0036);
//! * evidence that one hypothesis cites in support and another (or the same one) cites against
//!   is listed in `conflicting_evidence`, and every hypothesis involved is flagged: a conflict
//!   is presented, never resolved silently.
//!
//! The document is versioned (`schema_version`); readers go through [`read_document`].

use serde_json::{Value, json};

use super::evidence::RefIndex;

pub const RESULT_SCHEMA_VERSION: u64 = 1;
pub const MAX_HYPOTHESES: usize = 5;
const MAX_PROPOSED: usize = 12;
const MAX_STATEMENT: usize = 1200;
const MAX_ITEM: usize = 400;
const MAX_ITEMS: usize = 8;
const MAX_REFS: usize = 20;
const MAX_REPORTED_UNRESOLVED: usize = 10;

/// Finds the JSON object in the model's final text. Tolerates a code fence or a stray sentence
/// around it; anything that does not parse as an object is an invalid output.
pub fn parse_model_output(text: &str) -> Result<Value, String> {
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
        return Err("the model's final answer contains no JSON object".into());
    };
    if end < start {
        return Err("the model's final answer contains no JSON object".into());
    }
    match serde_json::from_str::<Value>(&text[start..=end]) {
        Ok(v) if v.is_object() => Ok(v),
        Ok(_) => Err("the model's final answer is not a JSON object".into()),
        Err(e) => Err(format!("the model's final answer is not valid JSON ({e})")),
    }
}

fn clip(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max { s.to_string() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

fn strings(v: &Value, max_items: usize, max_len: usize) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(|s| clip(s, max_len)).filter(|s| !s.is_empty()).take(max_items).collect()
}

/// Splits cited references into those Argus returned in this run and the rest.
fn resolve(v: &Value, known: &RefIndex) -> (Vec<String>, Vec<String>) {
    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    for r in v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::trim).filter(|r| !r.is_empty()) {
        if known.contains(r) {
            if !resolved.iter().any(|x| x == r) {
                resolved.push(r.to_string());
            }
        } else {
            unresolved.push(clip(r, 120));
        }
    }
    resolved.truncate(MAX_REFS);
    (resolved, unresolved)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Validated {
    pub document: Value,
    /// `hypotheses` or `no_hypothesis`.
    pub outcome: &'static str,
    /// Every reference the stored document cites.
    pub cited_refs: Vec<String>,
}

/// Builds the result document from the model's proposal and the references of the run.
pub fn validate(proposal: &Value, known: &RefIndex) -> Validated {
    let proposed = proposal["hypotheses"].as_array().map(Vec::as_slice).unwrap_or_default();
    let limits = known.limits().cloned();
    let mut kept: Vec<Value> = Vec::new();
    let mut dropped: Vec<Value> = Vec::new();
    let mut cited: Vec<String> = Vec::new();
    let mut removed_refs = 0usize;

    for (i, h) in proposed.iter().take(MAX_PROPOSED).enumerate() {
        let position = i + 1;
        let statement = h["statement"].as_str().map(|s| clip(s, MAX_STATEMENT)).unwrap_or_default();
        let (cited_support, unresolved_support) = resolve(&h["supporting_evidence"], known);
        // Temporal adjacency is not evidence of cause (docs/adr/0011): a `correlation_only` edge
        // may be mentioned, but it supports nothing and a hypothesis cannot rest on it.
        let (correlated, supporting): (Vec<String>, Vec<String>) = cited_support.into_iter().partition(|r| known.is_correlation_only(r));
        let (contradicting, unresolved_contra) = resolve(&h["contradicting_evidence"], known);
        let unresolved: Vec<String> = unresolved_support.iter().chain(&unresolved_contra).take(MAX_REPORTED_UNRESOLVED).cloned().collect();
        let reason = if statement.is_empty() {
            Some("no statement")
        } else if supporting.is_empty() && !correlated.is_empty() {
            Some("the only supporting references are correlation_only edges: temporal adjacency is not evidence of cause")
        } else if supporting.is_empty() {
            Some("no supporting evidence reference resolves to data Argus returned in this run")
        } else if kept.len() >= MAX_HYPOTHESES {
            Some("more hypotheses than the stored maximum")
        } else {
            None
        };
        if let Some(reason) = reason {
            // The claim's text is not kept: without evidence it is not a finding, and it may be
            // exactly what hostile input asked the model to say.
            dropped.push(json!({ "position": position, "reason": reason, "unresolved_refs": unresolved }));
            continue;
        }
        let mut flags: Vec<&str> = Vec::new();
        if !unresolved.is_empty() {
            flags.push("unresolved_refs_removed");
            removed_refs += unresolved_support.len() + unresolved_contra.len();
        }
        if !correlated.is_empty() {
            flags.push("correlation_only_edges_not_counted_as_support");
        }
        // What the supporting references rest on, where the coverage model says it is missing.
        let mut coverage_limits: Vec<&str> = supporting.iter().flat_map(|r| known.missing_dimensions_for(r)).collect();
        coverage_limits.sort_unstable();
        coverage_limits.dedup();
        let mut confidence = match h["confidence"].as_str() {
            Some("high") if supporting.len() >= 2 && coverage_limits.is_empty() => "high",
            Some("high") if supporting.len() >= 2 => {
                flags.push("confidence_capped_missing_coverage");
                "medium"
            }
            Some("high") => {
                flags.push("confidence_capped_single_reference");
                "medium"
            }
            Some("medium") => "medium",
            Some("low") => "low",
            _ => {
                flags.push("confidence_missing_defaulted_low");
                "low"
            }
        };
        if confidence != "low" && !above_low_allowed(limits.as_ref(), &supporting) {
            flags.push("confidence_capped_evidence_limits");
            confidence = "low";
        }
        cited.extend(supporting.iter().chain(&contradicting).chain(&correlated).cloned());
        kept.push(json!({
            "rank": kept.len() + 1,
            "statement": statement,
            "confidence": confidence,
            "confidence_rationale": h["confidence_rationale"].as_str().map(|s| clip(s, MAX_ITEM)),
            "supporting_evidence": supporting,
            "contradicting_evidence": contradicting,
            "correlation_only_evidence": correlated,
            "coverage_limits": coverage_limits,
            "missing_data": strings(&h["missing_data"], MAX_ITEMS, MAX_ITEM),
            "suggested_next_checks": strings(&h["suggested_next_checks"], MAX_ITEMS, MAX_ITEM),
            "flags": flags,
        }));
    }
    if proposed.len() > MAX_PROPOSED {
        dropped.push(json!({ "position": MAX_PROPOSED + 1, "reason": format!("{} further hypothesis(es) not considered", proposed.len() - MAX_PROPOSED), "unresolved_refs": [] }));
    }

    let conflicts = conflicting_evidence(&mut kept);

    let has_hypotheses = !kept.is_empty();
    let model_declined = proposal["outcome"].as_str() == Some("no_hypothesis") || proposed.is_empty();
    let no_hypothesis_reason = if has_hypotheses {
        Value::Null
    } else if model_declined {
        json!(
            proposal["no_hypothesis_reason"]
                .as_str()
                .map(|s| clip(s, MAX_STATEMENT))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "The model found the evidence insufficient for a hypothesis and gave no reason.".into())
        )
    } else {
        json!(format!(
            "The model proposed {} hypothesis(es), but none cited evidence that resolves to data Argus returned in this run; nothing was stored as a hypothesis.",
            proposed.len()
        ))
    };
    // A summary of claims that were all dropped would smuggle them back in.
    let summary = if has_hypotheses || model_declined { proposal["summary"].as_str().map(|s| clip(s, 1500)).filter(|s| !s.is_empty()) } else { None };
    let top_level = |key: &str| if has_hypotheses || model_declined { strings(&proposal[key], MAX_ITEMS, MAX_ITEM) } else { Vec::new() };

    cited.sort();
    cited.dedup();
    let outcome = if has_hypotheses { "hypotheses" } else { "no_hypothesis" };
    let document = json!({
        "schema_version": RESULT_SCHEMA_VERSION,
        "outcome": outcome,
        // Hypotheses stay hypotheses until a reproduction, a failing test or excluding data exists.
        "status": if has_hypotheses { "needs_verification" } else { "insufficient_evidence" },
        "summary": summary,
        "hypotheses": kept,
        "no_hypothesis_reason": no_hypothesis_reason,
        "missing_data": top_level("missing_data"),
        "suggested_next_checks": top_level("suggested_next_checks"),
        "conflicting_evidence": conflicts,
        // The limit of any conclusion from this evidence, exactly as every other surface shows it.
        "evidence_limits": limits,
        "validation": {
            "hypotheses_proposed": proposed.len(),
            "hypotheses_stored": kept.len(),
            "hypotheses_dropped": dropped.len(),
            "dropped": dropped,
            "unresolved_refs_removed": removed_refs,
            "evidence_refs_available": known.len(),
            "rule": "a hypothesis is stored only with at least one supporting reference that Argus returned during the run",
        },
    });
    Validated { document, outcome, cited_refs: cited }
}

/// Whether the issue's limits block allows a hypothesis with these supporting references to be
/// stored above `low`. Always, unless the level is `low` — "where in the code this failed is not
/// known from this evidence, so no conclusion about its cause can rest on it". Then only when
/// some supporting reference is evidence of a kind that rests on a coverage dimension, none of
/// which is a dimension that capped the level at low (a proven causal edge or a dependency call
/// when only symbolication is missing). Stored facts that rest on no dimension (`event:`,
/// `release:`, `issue:`) cannot lift it: they say that it failed, not why.
pub fn above_low_allowed(limits: Option<&Value>, supporting: &[String]) -> bool {
    let Some(l) = limits.filter(|l| l["level"] == "low") else { return true };
    let capping: Vec<&str> =
        l["lowered_by"].as_array().into_iter().flatten().filter(|g| g["caps_score_at"] == "low").filter_map(|g| g["dimension"].as_str()).collect();
    supporting.iter().any(|r| {
        let dims = crate::coverage::model::dimensions_for_ref(r);
        !dims.is_empty() && dims.iter().all(|d| !capping.contains(d))
    })
}

/// References cited for one stored hypothesis and against another (or both ways in the same
/// one), with the ranks on each side. Every hypothesis involved gets the flag
/// `conflicting_evidence`. Ordered by reference.
fn conflicting_evidence(kept: &mut [Value]) -> Vec<Value> {
    let list = |h: &Value, key: &str| -> Vec<String> { h[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect() };
    let mut by_ref: std::collections::BTreeMap<String, (Vec<u64>, Vec<u64>)> = std::collections::BTreeMap::new();
    for h in kept.iter() {
        let rank = h["rank"].as_u64().unwrap_or_default();
        for r in list(h, "supporting_evidence") {
            by_ref.entry(r).or_default().0.push(rank);
        }
        for r in list(h, "contradicting_evidence") {
            by_ref.entry(r).or_default().1.push(rank);
        }
    }
    let conflicts: Vec<(String, Vec<u64>, Vec<u64>)> =
        by_ref.into_iter().filter(|(_, (s, c))| !s.is_empty() && !c.is_empty()).map(|(r, (s, c))| (r, s, c)).collect();
    for h in kept.iter_mut() {
        let rank = h["rank"].as_u64().unwrap_or_default();
        if conflicts.iter().any(|(_, s, c)| s.contains(&rank) || c.contains(&rank))
            && let Some(flags) = h["flags"].as_array_mut()
        {
            flags.push(json!("conflicting_evidence"));
        }
    }
    conflicts.into_iter().map(|(r, s, c)| json!({ "ref": r, "supports": s, "contradicts": c })).collect()
}

/// Reads a stored result document. One version exists; a document written by a newer server is
/// refused rather than misread, and an older one would be upgraded here.
pub fn read_document(stored: &Value) -> Result<Value, String> {
    match stored["schema_version"].as_u64() {
        Some(RESULT_SCHEMA_VERSION) => Ok(stored.clone()),
        Some(v) if v > RESULT_SCHEMA_VERSION => Err(format!("triage result has schema_version {v}; this server reads up to {RESULT_SCHEMA_VERSION}")),
        _ => Err("triage result carries no known schema_version".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(refs: &[&str]) -> RefIndex {
        let mut index = RefIndex::default();
        index.harvest(&json!({ "evidence_refs": refs, "data": {} }));
        index
    }

    #[test]
    fn a_correlation_only_edge_supports_nothing() {
        let mut index = known(&["event:e1"]);
        index.harvest(&json!({
            "evidence_refs": [],
            "data": { "graph": { "edges": [
                { "ref": "edge:1111111111111111", "kind": "caused_failure", "strength": "proven" },
                { "ref": "edge:2222222222222222", "kind": "preceded", "strength": "correlation_only" }
            ] } }
        }));
        let proposal = json!({
            "outcome": "hypotheses",
            "hypotheses": [
                // Rests on "it happened right before": not a finding.
                { "statement": "The failed request caused the render error.", "confidence": "high", "supporting_evidence": ["edge:2222222222222222"] },
                // A proven edge and an event carry it; the adjacency is kept apart and cannot make it `high`.
                { "statement": "The payment error surfaced in the browser.", "confidence": "high",
                  "supporting_evidence": ["edge:1111111111111111", "edge:2222222222222222"] },
                { "statement": "Both the edge and the event agree.", "confidence": "high", "supporting_evidence": ["edge:1111111111111111", "event:e1"] }
            ]
        });
        let v = validate(&proposal, &index);
        let kept = v.document["hypotheses"].as_array().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(v.document["validation"]["dropped"][0]["position"], 1);
        assert!(v.document["validation"]["dropped"][0]["reason"].as_str().unwrap().contains("temporal adjacency is not evidence of cause"));
        assert_eq!(kept[0]["supporting_evidence"], json!(["edge:1111111111111111"]));
        assert_eq!(kept[0]["correlation_only_evidence"], json!(["edge:2222222222222222"]));
        assert_eq!(kept[0]["confidence"], "medium", "one supporting reference: capped");
        let flags = kept[0]["flags"].as_array().unwrap();
        assert!(flags.contains(&json!("correlation_only_edges_not_counted_as_support")) && flags.contains(&json!("confidence_capped_single_reference")));
        assert_eq!((kept[1]["confidence"].as_str(), kept[1]["correlation_only_evidence"].clone()), (Some("high"), json!([])));
        assert!(v.cited_refs.contains(&"edge:2222222222222222".to_string()));
    }

    #[test]
    fn high_confidence_is_capped_when_the_evidence_rests_on_a_missing_dimension() {
        let refs = ["event:e1", "frame:e1:0.0", "frame:e1:0.1", "release:web@1", "edge:aaaa000000000001", "session:s1"];
        let bundle = |symbolication: &str, linkage: &str| {
            json!({ "evidence_refs": refs, "data": {},
                    "coverage": { "model": { "dimensions": { "symbolication": { "status": symbolication }, "backend_linkage": { "status": linkage },
                                                             "timeline_window": { "status": "complete" } } } } })
        };
        let proposal = json!({ "hypotheses": [
            { "statement": "The frames show the discount is read before it is set.", "confidence": "high", "supporting_evidence": ["frame:e1:0.0", "frame:e1:0.1"] },
            { "statement": "The release introduced it.", "confidence": "high", "supporting_evidence": ["event:e1", "release:web@1"] },
            { "statement": "The backend failure surfaced in the browser.", "confidence": "high", "supporting_evidence": ["edge:aaaa000000000001", "event:e1"] },
            { "statement": "The user double-submitted.", "confidence": "medium", "supporting_evidence": ["frame:e1:0.0"] }
        ] });

        // Everything observed: nothing is capped.
        let mut full = RefIndex::default();
        full.harvest(&bundle("complete", "partial"));
        let h = validate(&proposal, &full).document["hypotheses"].clone();
        assert_eq!([h[0]["confidence"].as_str(), h[1]["confidence"].as_str(), h[2]["confidence"].as_str()], [Some("high"); 3]);
        assert_eq!(h[0]["coverage_limits"], json!([]));

        // No artifact: a claim that rests on frames is not a `high` one; a claim that rests on
        // the event and the release is untouched.
        let mut unsymbolicated = RefIndex::default();
        unsymbolicated.harvest(&bundle("missing", "missing"));
        let h = validate(&proposal, &unsymbolicated).document["hypotheses"].clone();
        assert_eq!((h[0]["confidence"].as_str(), h[0]["coverage_limits"].clone()), (Some("medium"), json!(["symbolication"])));
        assert_eq!(h[0]["flags"], json!(["confidence_capped_missing_coverage"]));
        assert_eq!((h[1]["confidence"].as_str(), h[1]["flags"].clone()), (Some("high"), json!([])));
        assert_eq!((h[2]["confidence"].as_str(), h[2]["coverage_limits"].clone()), (Some("medium"), json!(["backend_linkage"])));
        // Only `high` is capped; the limit is still named.
        assert_eq!(
            (h[3]["confidence"].as_str(), h[3]["coverage_limits"].clone(), h[3]["flags"].clone()),
            (Some("medium"), json!(["symbolication"]), json!([]))
        );

        // A later result cannot take `missing` away, and captured text cannot set it.
        unsymbolicated.harvest(&bundle("complete", "complete"));
        assert_eq!(unsymbolicated.missing_dimensions_for("source:src/a.ts:1"), ["symbolication"]);
        let mut hostile = RefIndex::default();
        hostile.harvest(&json!({ "evidence_refs": refs, "data": { "coverage": { "model": { "dimensions": { "symbolication": { "status": "missing" } } } } } }));
        assert!(hostile.missing_dimensions_for("frame:e1:0.0").is_empty());
        assert!(full.missing_dimensions_for("event:e1").is_empty());

        // A dependency call reaches an issue through its trace: it rests on backend linkage, as an edge does.
        let dep = "dep:dp1abcdefghijklmnopabcdefghijklmnop";
        let with_dep = |linkage: &str| {
            let mut index = RefIndex::default();
            index.harvest(&json!({ "evidence_refs": ["event:e1", dep], "data": {},
                                   "coverage": { "model": { "dimensions": { "backend_linkage": { "status": linkage } } } } }));
            index
        };
        let claim = json!({ "hypotheses": [{ "statement": "The statement timeout on offers failed the request.", "confidence": "high", "supporting_evidence": [dep, "event:e1"] }] });
        let h = validate(&claim, &with_dep("complete")).document["hypotheses"].clone();
        assert_eq!((h[0]["confidence"].as_str(), h[0]["coverage_limits"].clone()), (Some("high"), json!([])));
        let h = validate(&claim, &with_dep("missing")).document["hypotheses"].clone();
        assert_eq!((h[0]["confidence"].as_str(), h[0]["coverage_limits"].clone()), (Some("medium"), json!(["backend_linkage"])));
        assert_eq!(h[0]["flags"], json!(["confidence_capped_missing_coverage"]));
        assert_eq!(crate::coverage::model::dimensions_for_ref(dep), ["backend_linkage"]);

        // A flow rate is counted from operation events: it rests on telemetry loss. Measured loss
        // is `partial`, which lists the dimension and caps nothing; were it ever `missing`, the
        // claim would be capped like any other.
        let with_flow = |loss: &str| {
            let mut index = RefIndex::default();
            index.harvest(&json!({ "evidence_refs": ["event:e1", "flow:checkout"], "data": {},
                                   "coverage": { "model": { "dimensions": { "telemetry_loss": { "status": loss } } } } }));
            index
        };
        let claim = json!({ "hypotheses": [{ "statement": "Checkout fails since the release.", "confidence": "high", "supporting_evidence": ["flow:checkout", "event:e1"] }] });
        for loss in ["complete", "partial", "unknown"] {
            let h = validate(&claim, &with_flow(loss)).document["hypotheses"].clone();
            assert_eq!((h[0]["confidence"].as_str(), h[0]["coverage_limits"].clone()), (Some("high"), json!([])), "{loss}");
        }
        let h = validate(&claim, &with_flow("missing")).document["hypotheses"].clone();
        assert_eq!((h[0]["confidence"].as_str(), h[0]["coverage_limits"].clone()), (Some("medium"), json!(["telemetry_loss"])));
        assert_eq!(crate::coverage::model::dimensions_for_ref("flow:checkout"), ["telemetry_loss"]);
    }

    #[test]
    fn the_final_answer_must_be_a_json_object() {
        assert_eq!(parse_model_output(r#"{"outcome":"no_hypothesis"}"#).unwrap()["outcome"], "no_hypothesis");
        assert_eq!(parse_model_output("Here it is:\n```json\n{\"outcome\": \"hypotheses\", \"hypotheses\": []}\n```\n").unwrap()["outcome"], "hypotheses");
        for bad in ["", "I could not decide.", "[1, 2]", "{\"outcome\": ", "} {"] {
            assert!(parse_model_output(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_hypothesis_is_stored_only_with_evidence_argus_returned() {
        let index = known(&["event:e1", "frame:e1:0.2", "release:app@1.2.0", "source:src/pay.ts:42"]);
        let proposal = json!({
            "outcome": "hypotheses",
            "summary": "Checkout fails after 1.2.0.",
            "hypotheses": [
                { "statement": "The discount is undefined for guest carts.", "confidence": "high", "confidence_rationale": "stack and release agree",
                  "supporting_evidence": ["frame:e1:0.2", "release:app@1.2.0", "frame:e1:0.2", "event:made-up"],
                  "contradicting_evidence": ["event:e1", "trace:never-returned"],
                  "missing_data": ["a guest-cart session"], "suggested_next_checks": ["diff applyDiscount between 1.1.0 and 1.2.0"] },
                { "statement": "A CDN outage caused it.", "confidence": "high", "supporting_evidence": ["event:made-up", "https://status.example.com"] },
                { "statement": "", "supporting_evidence": ["event:e1"] },
                { "statement": "Null price from the API.", "confidence": "high", "supporting_evidence": ["source:src/pay.ts:42"] },
                { "statement": "Timezone bug.", "confidence": "certain", "supporting_evidence": ["event:e1"] }
            ]
        });
        let v = validate(&proposal, &index);
        assert_eq!(v.outcome, "hypotheses");
        let doc = &v.document;
        assert_eq!(doc["schema_version"], 1);
        assert_eq!(doc["status"], "needs_verification");
        let h = doc["hypotheses"].as_array().unwrap();
        assert_eq!(h.len(), 3);

        // Kept, with only the references that resolve; the removal is flagged.
        assert_eq!(h[0]["rank"], 1);
        assert_eq!(h[0]["supporting_evidence"], json!(["frame:e1:0.2", "release:app@1.2.0"]));
        assert_eq!(h[0]["contradicting_evidence"], json!(["event:e1"]));
        assert_eq!(h[0]["confidence"], "high");
        // event:e1 speaks against this one and for the "Timezone bug" one: a conflict, shown.
        assert_eq!(h[0]["flags"], json!(["unresolved_refs_removed", "conflicting_evidence"]));
        assert_eq!(doc["conflicting_evidence"], json!([{ "ref": "event:e1", "supports": [3], "contradicts": [1] }]));
        assert_eq!(h[0]["missing_data"], json!(["a guest-cart session"]));

        // `high` on a single reference is capped; an unknown word becomes `low`. Ranks close up.
        assert_eq!((h[1]["rank"].as_u64(), h[1]["confidence"].as_str()), (Some(2), Some("medium")));
        assert_eq!(h[1]["flags"], json!(["confidence_capped_single_reference"]));
        assert_eq!((h[2]["rank"].as_u64(), h[2]["confidence"].as_str()), (Some(3), Some("low")));

        // Dropped claims leave a count, a reason and the bad refs — not their text.
        let val = &doc["validation"];
        assert_eq!((val["hypotheses_proposed"].as_u64(), val["hypotheses_stored"].as_u64(), val["hypotheses_dropped"].as_u64()), (Some(5), Some(3), Some(2)));
        assert_eq!(val["dropped"][0]["position"], 2);
        assert_eq!(val["dropped"][0]["unresolved_refs"], json!(["event:made-up", "https://status.example.com"]));
        assert_eq!(val["dropped"][1]["reason"], "no statement");
        assert_eq!(val["unresolved_refs_removed"], 2);
        assert!(!doc.to_string().contains("CDN outage"));

        assert_eq!(v.cited_refs, ["event:e1", "frame:e1:0.2", "release:app@1.2.0", "source:src/pay.ts:42"]);
        assert!(v.cited_refs.iter().all(|r| index.contains(r)));
    }

    #[test]
    fn nothing_resolvable_means_no_hypothesis_and_no_leftover_claims() {
        let index = known(&["event:e1"]);
        let proposal = json!({
            "outcome": "hypotheses",
            "summary": "The root cause is definitely the payment provider.",
            "hypotheses": [{ "statement": "Payment provider is down.", "confidence": "high", "supporting_evidence": ["event:zzz"] }],
            "suggested_next_checks": ["call the provider"]
        });
        let v = validate(&proposal, &index);
        assert_eq!(v.outcome, "no_hypothesis");
        assert_eq!(v.document["status"], "insufficient_evidence");
        assert_eq!(v.document["hypotheses"], json!([]));
        assert!(v.document["no_hypothesis_reason"].as_str().unwrap().contains("none cited evidence that resolves"));
        assert_eq!(v.document["summary"], Value::Null);
        assert_eq!(v.document["suggested_next_checks"], json!([]));
        assert!(!v.document.to_string().to_lowercase().contains("payment provider"));
        assert!(v.cited_refs.is_empty());
    }

    #[test]
    fn an_explicit_no_hypothesis_keeps_what_would_settle_it() {
        let v = validate(
            &json!({ "outcome": "no_hypothesis", "summary": "One unsymbolicated crash.", "no_hypothesis_reason": "The stack is not symbolicated.",
                     "missing_data": ["the dSYM of build 34"], "suggested_next_checks": ["upload the artifact set", 7] }),
            &known(&["event:e1"]),
        );
        assert_eq!(v.outcome, "no_hypothesis");
        assert_eq!(v.document["no_hypothesis_reason"], "The stack is not symbolicated.");
        assert_eq!(v.document["missing_data"], json!(["the dSYM of build 34"]));
        assert_eq!(v.document["suggested_next_checks"], json!(["upload the artifact set"]));
        assert_eq!(v.document["summary"], "One unsymbolicated crash.");
        // Garbage in, a well-formed "no hypothesis" out.
        let empty = validate(&json!({ "hypotheses": "none", "outcome": 4 }), &known(&[]));
        assert_eq!(empty.outcome, "no_hypothesis");
        assert!(empty.document["no_hypothesis_reason"].is_string());
    }

    fn with_limits(level: &str) -> RefIndex {
        let mut index = RefIndex::default();
        index.harvest(&json!({ "evidence_refs": ["event:e1", "release:app@1", "dep:dp1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"], "data": {},
                               "coverage": { "model": { "dimensions": {}, "limits": { "schema": "argus.limits", "schema_version": 1, "level": level,
                                                                                     "known_complete": false, "statement": format!("level {level}"),
                                                                                     "lowered_by": [{ "dimension": "symbolication", "caps_score_at": level }] } } } }));
        index
    }

    #[test]
    fn the_evidence_limit_is_stored_unchanged_and_level_low_caps_every_hypothesis() {
        let proposal = json!({ "outcome": "hypotheses", "hypotheses": [
            { "statement": "A.", "confidence": "high", "supporting_evidence": ["event:e1", "release:app@1"] },
            { "statement": "B.", "confidence": "medium", "supporting_evidence": ["event:e1"] },
            { "statement": "C.", "confidence": "low", "supporting_evidence": ["event:e1"] }] });
        let low = validate(&proposal, &with_limits("low")).document;
        assert_eq!(low["evidence_limits"]["level"], "low");
        assert_eq!(low["evidence_limits"]["statement"], "level low");
        let h = low["hypotheses"].as_array().unwrap();
        assert!(h.iter().all(|x| x["confidence"] == "low"), "{h:?}");
        assert_eq!(h[0]["flags"], json!(["confidence_capped_evidence_limits"]));
        assert_eq!(h[2]["flags"], json!([]), "a low hypothesis needs no cap");
        let medium = validate(&proposal, &with_limits("medium")).document;
        assert_eq!(medium["hypotheses"][0]["confidence"], "high", "medium limits leave the per-dimension rule in charge");
        // Evidence the limit does not touch carries a hypothesis above low: missing source maps say
        // nothing about a dependency call the trace proves.
        let dep = json!({ "hypotheses": [{ "statement": "The statement timed out.", "confidence": "medium", "supporting_evidence": ["dep:dp1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "event:e1"] }] });
        let kept = validate(&dep, &with_limits("low")).document;
        assert_eq!((kept["hypotheses"][0]["confidence"].as_str(), kept["hypotheses"][0]["flags"].clone()), (Some("medium"), json!([])));
        // Without a bundle limit (older evidence) nothing is capped and the field is null.
        assert_eq!(validate(&proposal, &known(&["event:e1", "release:app@1"])).document["evidence_limits"], Value::Null);
        // A limits block in captured data is not the issue's limit.
        let mut hostile = RefIndex::default();
        hostile.harvest(
            &json!({ "evidence_refs": ["event:e1"], "data": { "coverage": { "model": { "limits": { "schema": "argus.limits", "level": "high" } } } } }),
        );
        assert!(hostile.limits().is_none());
    }

    #[test]
    fn evidence_cited_on_both_sides_is_listed_as_a_conflict() {
        let dep = "dep:dp1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let proposal = json!({ "outcome": "hypotheses", "hypotheses": [
            { "statement": "The statement timeout failed the request.", "confidence": "medium", "supporting_evidence": [dep, "event:e1"], "contradicting_evidence": ["release:app@1"] },
            { "statement": "The release broke the handler.", "confidence": "medium", "supporting_evidence": ["release:app@1"], "contradicting_evidence": [dep] },
            { "statement": "Unrelated.", "confidence": "low", "supporting_evidence": ["event:e1"] }] });
        let doc = validate(&proposal, &with_limits("medium")).document;
        assert_eq!(
            doc["conflicting_evidence"],
            json!([{ "ref": dep, "supports": [1], "contradicts": [2] }, { "ref": "release:app@1", "supports": [2], "contradicts": [1] }])
        );
        assert!(doc["hypotheses"][0]["flags"].as_array().unwrap().contains(&json!("conflicting_evidence")));
        assert!(doc["hypotheses"][1]["flags"].as_array().unwrap().contains(&json!("conflicting_evidence")));
        assert_eq!(doc["hypotheses"][2]["flags"], json!([]));
        assert_eq!(validate(&json!({ "outcome": "no_hypothesis" }), &known(&[])).document["conflicting_evidence"], json!([]));
    }

    #[test]
    fn stored_sizes_are_bounded() {
        let index = known(&["event:e1"]);
        let many: Vec<Value> =
            (0..20).map(|i| json!({ "statement": format!("h{i} {}", "x".repeat(5000)), "confidence": "low", "supporting_evidence": ["event:e1"] })).collect();
        let v = validate(&json!({ "hypotheses": many }), &index);
        let h = v.document["hypotheses"].as_array().unwrap();
        assert_eq!(h.len(), MAX_HYPOTHESES);
        assert!(h.iter().all(|x| x["statement"].as_str().unwrap().chars().count() <= MAX_STATEMENT + 1));
        assert_eq!(v.document["validation"]["hypotheses_proposed"], 20);
    }

    #[test]
    fn documents_are_read_by_version() {
        let v = validate(&json!({ "outcome": "no_hypothesis" }), &known(&[]));
        assert_eq!(read_document(&v.document).unwrap(), v.document);
        assert!(read_document(&json!({ "schema_version": 2, "outcome": "hypotheses" })).unwrap_err().contains("schema_version 2"));
        assert!(read_document(&json!({ "outcome": "hypotheses" })).is_err());
        assert!(read_document(&json!({ "schema_version": "1" })).is_err());
    }
}

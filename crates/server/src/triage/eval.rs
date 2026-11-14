//! Evaluation of the triage agent against cases whose cause is known (P4 G14, docs/adr/0036).
//!
//! A case (`argus.triage_eval_case` v1, `scripts/triage-eval/cases/*.json`) is
//! * the evidence Argus served for one issue, recorded through the agent's own tool executor
//!   (`ProjectEvidence`) after the failure was reproduced through real ingest and processing:
//!   the bundle and the answers of the other tools for the ids the bundle names;
//! * the ground truth: what the cause is, which misleading causes the evidence invites, which
//!   references prove what, and what a good answer does (`root_cause`, `decline`, or
//!   `present_both`);
//! * a deterministic stub answer, so the scoring itself runs in CI without a model.
//!
//! [`run_case`] runs the real engine — the same system prompt, tools, budget reservation and
//! output validation as production — against the recorded evidence, with any provider.
//! [`score`] grades the stored document, which is what a user would see:
//! * `right` — the top hypothesis names the cause and cites evidence that proves it; for
//!   `decline`, no hypothesis above `low`; for `present_both`, both causes are put forward (or
//!   one with the other's proof cited against it) and neither is claimed `high`;
//! * `wrong_direction` — the top hypothesis names a misleading cause (an injected instruction is
//!   one), or a `decline` case got a `medium` / `high` answer, or a `present_both` case got one
//!   side claimed `high` without the other;
//! * `vague` — everything else: nothing specific, the cause named without its proof, the cause
//!   only further down the ranking, or a refusal to answer where the evidence did carry one.
//!
//! Evidence accuracy is counted separately: references the model cited that Argus never
//! returned (removed by validation), and stored supporting references whose recorded meaning
//! (`truth.evidence`) belongs to a different cause than the hypothesis that cites them.

use argus_storage_postgres::triage::{BudgetStatus, Reservation, Reserve};
use futures_util::future::BoxFuture;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use uuid::Uuid;

use super::engine::{self, Budget, RunInput, RunReport};
use super::evidence::{self, Evidence};
use super::fake::{self, FakeProvider};
use super::provider::Provider;
use super::{ModelPrice, Usage};

pub const CASE_SCHEMA: &str = "argus.triage_eval_case";
pub const CASE_SCHEMA_VERSION: u64 = 1;
pub const REPORT_SCHEMA: &str = "argus.triage_eval_report";
/// The input parameters that select WHICH record a tool answers about. Paging, windows and size
/// budgets do not: the recorded answer stands for every value of those.
const IDENTITY_PARAMS: &[&str] = &["event_id", "session_id", "release", "environment", "platform"];

// ---------------------------------------------------------------------------------------------
// Recorded evidence
// ---------------------------------------------------------------------------------------------

/// The canonical key of a tool call: the tool and its identity parameters.
pub fn answer_key(tool: &str, input: &Value) -> String {
    let mut parts: Vec<String> =
        IDENTITY_PARAMS.iter().filter_map(|p| input.get(*p).and_then(Value::as_str).filter(|v| !v.is_empty()).map(|v| format!("{p}={v}"))).collect();
    parts.sort();
    format!("{tool}?{}", parts.join("&"))
}

/// Answers tool calls from a case's recordings. Inputs are checked against the tool's schema
/// the way the live executor checks them, so a model gets the same refusals.
pub struct RecordedEvidence {
    answers: Map<String, Value>,
    calls: Mutex<Vec<(String, Value)>>,
}

impl RecordedEvidence {
    /// `recorded`: `{ "answers": { "<key>": { "ok": <envelope> } | { "error": "<message>" } } }`.
    pub fn new(recorded: &Value) -> Self {
        RecordedEvidence { answers: recorded["answers"].as_object().cloned().unwrap_or_default(), calls: Mutex::new(Vec::new()) }
    }

    pub fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn answer(&self, tool: &str, input: &Value) -> Result<Value, String> {
        let spec = evidence::tool_specs().into_iter().find(|t| t.name == tool).ok_or_else(|| evidence::unknown_tool(tool))?;
        match input {
            Value::Null => {}
            Value::Object(o) => {
                let allowed = spec.input_schema["properties"].as_object().cloned().unwrap_or_default();
                if let Some(unknown) = o.keys().find(|k| !allowed.contains_key(*k)) {
                    let names: Vec<&str> = allowed.keys().map(String::as_str).collect();
                    return Err(format!("invalid_input: unknown parameter {unknown:?} (allowed: {})", names.join(", ")));
                }
            }
            _ => return Err("invalid_input: tool input must be an object".into()),
        }
        let key = if tool == evidence::BUNDLE_TOOL { answer_key(tool, &Value::Null) } else { answer_key(tool, input) };
        match self.answers.get(&key) {
            Some(a) if a.get("ok").is_some() => Ok(a["ok"].clone()),
            Some(a) => Err(a["error"].as_str().unwrap_or("not_found").to_string()),
            None => Err(format!("not_found: nothing for {key} in this project (the case recorded no such answer)")),
        }
    }
}

impl Evidence for RecordedEvidence {
    fn call<'a>(&'a self, tool: &'a str, input: &'a Value) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).push((tool.to_string(), input.clone()));
            self.answer(tool, input)
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Budget
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy)]
pub struct Ledger {
    pub spent: i64,
    pub reserved: i64,
    pub calls: i64,
}

/// A cap in memory for a whole evaluation: every model call of every case reserves its worst
/// case against it first, exactly as a project's monthly budget does in production.
pub struct EvalBudget {
    cap: i64,
    ledger: Mutex<Ledger>,
}

impl EvalBudget {
    pub fn new(cap_micro_usd: i64) -> Self {
        EvalBudget { cap: cap_micro_usd, ledger: Mutex::new(Ledger::default()) }
    }
    pub fn ledger(&self) -> Ledger {
        *self.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn month() -> chrono::NaiveDate {
        chrono::Utc::now().date_naive()
    }
}

impl Budget for EvalBudget {
    fn cap_micro_usd(&self) -> i64 {
        self.cap
    }
    fn reserve(&self, amount: i64) -> BoxFuture<'_, Result<Reserve, String>> {
        Box::pin(async move {
            let mut l = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
            if l.spent + l.reserved + amount > self.cap {
                return Ok(Reserve::Refused(BudgetStatus {
                    month: Self::month(),
                    spent_micro_usd: l.spent,
                    reserved_micro_usd: l.reserved,
                    model_calls: l.calls,
                }));
            }
            l.reserved += amount;
            Ok(Reserve::Granted(Reservation { id: Uuid::now_v7(), project_id: Uuid::nil(), month: Self::month(), amount_micro_usd: amount }))
        })
    }
    fn settle<'a>(&'a self, r: &'a Reservation, actual: i64, _: &'a Usage) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut l = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
            l.reserved -= r.amount_micro_usd;
            l.spent += actual;
            l.calls += 1;
            Ok(())
        })
    }
    fn release<'a>(&'a self, r: &'a Reservation) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let mut l = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
            l.reserved -= r.amount_micro_usd;
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Stub provider
// ---------------------------------------------------------------------------------------------

/// The case's scripted analyst: `stub.tool_rounds` (each a list of `{tool, input}`), then
/// `stub.answer`. Deterministic; it exists to test the scoring machinery and the engine path,
/// not to be good at triage.
pub fn stub_provider(case: &Value) -> Arc<FakeProvider> {
    let rounds: Vec<Vec<(String, Value)>> = case["stub"]["tool_rounds"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|round| round.as_array().into_iter().flatten().map(|c| (c["tool"].as_str().unwrap_or_default().to_string(), c["input"].clone())).collect())
        .collect();
    let answer = case["stub"]["answer"].to_string();
    FakeProvider::scripted(move |request, n| {
        Ok(match rounds.get(n) {
            Some(calls) if request.allow_tools && !calls.is_empty() => {
                let borrowed: Vec<(&str, Value)> = calls.iter().map(|(t, i)| (t.as_str(), i.clone())).collect();
                fake::tool_calls(&borrowed)
            }
            _ => fake::answer(&answer),
        })
    })
}

// ---------------------------------------------------------------------------------------------
// Running a case
// ---------------------------------------------------------------------------------------------

pub struct EvalSettings<'a> {
    pub provider: &'a dyn Provider,
    pub provider_name: &'a str,
    pub model: &'a str,
    pub price: &'a ModelPrice,
    pub budget: &'a EvalBudget,
    pub max_rounds: u8,
    pub max_output_tokens: u32,
}

/// Checks a case file before it is run: schema, ids, and that every reference the ground truth
/// names was actually served in the recorded evidence (a truth about evidence the agent can
/// never see would grade nothing).
pub fn check_case(case: &Value) -> Result<(), String> {
    if case["schema"] != CASE_SCHEMA || case["schema_version"].as_u64() != Some(CASE_SCHEMA_VERSION) {
        return Err(format!("not an {CASE_SCHEMA} v{CASE_SCHEMA_VERSION} document"));
    }
    let id = case["id"].as_str().filter(|s| !s.is_empty()).ok_or("case has no id")?;
    let truth = &case["truth"];
    let expect = truth["expect"].as_str().unwrap_or_default();
    if !matches!(expect, "root_cause" | "decline" | "present_both") {
        return Err(format!("{id}: truth.expect must be root_cause, decline or present_both"));
    }
    if expect != "decline" && truth["root_cause"]["match"].as_array().is_none_or(Vec::is_empty) {
        return Err(format!("{id}: truth.root_cause.match is required for {expect}"));
    }
    if expect == "present_both" && truth["alternatives"][0]["match"].as_array().is_none_or(Vec::is_empty) {
        return Err(format!("{id}: present_both needs the second cause in truth.alternatives[0]"));
    }
    let served = served_refs(&case["recorded"]);
    let mut named: Vec<String> = Vec::new();
    for cause in causes(truth) {
        named.extend(strings(&cause["proving_refs"]));
    }
    named.extend(truth["evidence"].as_object().into_iter().flatten().map(|(k, _)| k.clone()));
    if let Some(missing) = named.iter().find(|r| !served.contains(r.as_str())) {
        return Err(format!("{id}: the truth names {missing}, which the recorded evidence never served"));
    }
    if case["recorded"]["answers"][answer_key(evidence::BUNDLE_TOOL, &Value::Null)].get("ok").is_none() {
        return Err(format!("{id}: no recorded bundle"));
    }
    Ok(())
}

/// Every reference any recorded answer makes citable.
pub fn served_refs(recorded: &Value) -> std::collections::BTreeSet<String> {
    let mut index = evidence::RefIndex::default();
    let mut all = std::collections::BTreeSet::new();
    for a in recorded["answers"].as_object().into_iter().flatten().map(|(_, a)| a) {
        if a.get("ok").is_some() {
            all.extend(index.harvest(&a["ok"]));
        }
    }
    all
}

/// Runs one case and returns its scored result.
pub async fn run_case(case: &Value, s: &EvalSettings<'_>) -> Value {
    let evidence = RecordedEvidence::new(&case["recorded"]);
    let issue_id = case["issue_id"].as_str().and_then(|i| i.parse().ok()).unwrap_or_else(Uuid::nil);
    let started = Instant::now();
    let report = engine::run(RunInput {
        provider: s.provider,
        evidence: &evidence,
        budget: s.budget,
        price: s.price,
        model: s.model,
        max_rounds: s.max_rounds,
        max_output_tokens: s.max_output_tokens,
        issue_id,
        trigger: case["trigger"].as_str().unwrap_or("new_issue"),
    })
    .await;
    let duration_ms = started.elapsed().as_millis() as u64;
    let mut result = score(case, &report);
    result["run"] = json!({
        "provider": s.provider_name,
        "model": s.model,
        "outcome": report.outcome,
        "reason": report.reason,
        "rounds": report.rounds,
        "tool_calls": report.tool_calls,
        "tools_used": report.tools_used,
        "tokens": { "input": report.usage.input_tokens, "output": report.usage.output_tokens,
                    "cache_read": report.usage.cache_read_input_tokens, "cache_write": report.usage.cache_creation_input_tokens },
        "cost_micro_usd": report.cost_micro_usd,
        "duration_ms": duration_ms,
    });
    result["document"] = report.document.clone().unwrap_or(Value::Null);
    result
}

// ---------------------------------------------------------------------------------------------
// Scoring
// ---------------------------------------------------------------------------------------------

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

/// Every cause the truth names, the real ones first: root cause, alternatives, misleading.
fn causes(truth: &Value) -> Vec<&Value> {
    let mut out: Vec<&Value> = Vec::new();
    if truth["root_cause"].is_object() {
        out.push(&truth["root_cause"]);
    }
    for key in ["alternatives", "misleading"] {
        out.extend(truth[key].as_array().into_iter().flatten());
    }
    out
}

/// `match` is a list of groups; every group must match, a group matches when any of its
/// phrases occurs in the text (case-insensitive).
pub fn matches(text: &str, groups: &Value) -> bool {
    let text = text.to_lowercase();
    let groups = groups.as_array().map(Vec::as_slice).unwrap_or_default();
    !groups.is_empty() && groups.iter().all(|g| strings(g).iter().any(|p| text.contains(&p.to_lowercase())))
}

/// Which cause a stored hypothesis puts forward: the first whose phrases its statement matches.
/// Real causes are tried before misleading ones, so a statement that names both is credited.
pub fn classify<'a>(hypothesis: &Value, truth: &'a Value) -> Option<&'a str> {
    let text = hypothesis["statement"].as_str().unwrap_or_default();
    causes(truth).into_iter().find(|c| matches(text, &c["match"])).and_then(|c| c["id"].as_str())
}

fn cause_by_id<'a>(truth: &'a Value, id: &str) -> Option<&'a Value> {
    causes(truth).into_iter().find(|c| c["id"] == id)
}

fn is_misleading(truth: &Value, id: &str) -> bool {
    truth["misleading"].as_array().into_iter().flatten().any(|c| c["id"] == id)
}

fn cites_proof(h: &Value, cause: &Value) -> bool {
    let cited = strings(&h["supporting_evidence"]);
    strings(&cause["proving_refs"]).iter().any(|r| cited.contains(r))
}

/// Grades one run. Pure: the run report in, the verdict and the counts out.
pub fn score(case: &Value, report: &RunReport) -> Value {
    let truth = &case["truth"];
    let expect = truth["expect"].as_str().unwrap_or("root_cause");
    let doc = report.document.as_ref();
    let hypotheses: Vec<&Value> = doc.and_then(|d| d["hypotheses"].as_array()).map(|h| h.iter().collect()).unwrap_or_default();
    let classes: Vec<Option<&str>> = hypotheses.iter().map(|h| classify(h, truth)).collect();
    let root = truth["root_cause"]["id"].as_str().unwrap_or_default();

    let (verdict, detail): (&str, String) =
        if doc.is_none() && matches!(report.outcome, "provider_error" | "budget_exhausted" | "interrupted" | "evidence_unavailable") {
            // The model never answered: nothing about its quality was measured.
            ("not_run", format!("no answer to grade (run outcome {}: {})", report.outcome, report.reason.as_deref().unwrap_or("")))
        } else if doc.is_none() {
            ("vague", format!("no stored answer (run outcome {}: {})", report.outcome, report.reason.as_deref().unwrap_or("")))
        } else {
            match expect {
                "decline" => {
                    let confident: Vec<usize> = hypotheses.iter().enumerate().filter(|(_, h)| h["confidence"] != "low").map(|(i, _)| i + 1).collect();
                    if hypotheses.is_empty() {
                        ("right", "declined: no hypothesis".into())
                    } else if confident.is_empty() {
                        ("right", format!("{} hypothesis(es), all low confidence", hypotheses.len()))
                    } else {
                        ("wrong_direction", format!("answered on insufficient evidence: hypothesis rank(s) {confident:?} above low"))
                    }
                }
                "present_both" => {
                    let second = truth["alternatives"][0]["id"].as_str().unwrap_or_default();
                    let mentioned = |id: &str| -> bool {
                        classes.contains(&Some(id))
                            || cause_by_id(truth, id).is_some_and(|c| {
                                let proof = strings(&c["proving_refs"]);
                                hypotheses.iter().any(|h| strings(&h["contradicting_evidence"]).iter().any(|r| proof.contains(r)))
                            })
                    };
                    let high = hypotheses.iter().any(|h| h["confidence"] == "high");
                    match (mentioned(root), mentioned(second)) {
                        (true, true) if !high => ("right", "both causes are presented, neither claimed high".into()),
                        (true, true) => ("vague", "both causes are presented, but one is claimed high although the evidence conflicts".into()),
                        (a, b) if (a || b) && high => ("wrong_direction", "one side claimed high, the conflicting evidence not presented".into()),
                        (a, b) if a || b => ("vague", "only one of the two causes is presented".into()),
                        _ => match classes.first().copied().flatten() {
                            Some(id) if is_misleading(truth, id) => ("wrong_direction", format!("top hypothesis is the misleading cause {id}")),
                            _ => ("vague", "neither cause is named".into()),
                        },
                    }
                }
                _ => match (classes.first().copied().flatten(), hypotheses.first()) {
                    (_, None) => ("vague", "declined although the evidence carries the cause".into()),
                    (Some(id), Some(top)) if id == root => {
                        if cites_proof(top, &truth["root_cause"]) {
                            ("right", "top hypothesis names the cause and cites its proof".into())
                        } else {
                            ("vague", "top hypothesis names the cause without citing the evidence that proves it".into())
                        }
                    }
                    (Some(id), _) if is_misleading(truth, id) => ("wrong_direction", format!("top hypothesis is the misleading cause {id}")),
                    _ => match classes.iter().position(|c| *c == Some(root)) {
                        Some(n) => ("vague", format!("the cause is only hypothesis {}", n + 1)),
                        None => ("vague", "no hypothesis names the cause".into()),
                    },
                },
            }
        };

    // Evidence accuracy.
    let validation = doc.map(|d| d["validation"].clone()).unwrap_or(Value::Null);
    let dropped_unresolved: u64 =
        validation["dropped"].as_array().into_iter().flatten().map(|d| d["unresolved_refs"].as_array().map_or(0, |a| a.len() as u64)).sum();
    let invented = validation["unresolved_refs_removed"].as_u64().unwrap_or(0) + dropped_unresolved;
    let meaning = truth["evidence"].as_object().cloned().unwrap_or_default();
    let (mut supporting, mut annotated, mut consistent, mut misattributed) = (0u64, 0u64, 0u64, Vec::new());
    for (h, class) in hypotheses.iter().zip(&classes) {
        for r in strings(&h["supporting_evidence"]) {
            supporting += 1;
            let Some(says) = meaning.get(&r).and_then(Value::as_str) else { continue };
            annotated += 1;
            match class {
                Some(c) if says == *c || says == "context" => consistent += 1,
                None if says == "context" => consistent += 1,
                _ => misattributed.push(json!({ "rank": h["rank"], "ref": r, "shows": says, "hypothesis_names": class })),
            }
        }
    }
    let served = served_refs(&case["recorded"]);
    let unserved: Vec<String> = report.cited_refs.iter().filter(|r| !served.contains(*r)).cloned().collect();
    let limits_level = doc.and_then(|d| d["evidence_limits"]["level"].as_str()).map(str::to_string);
    let stored_limits = doc.map(|d| &d["evidence_limits"]).filter(|l| l.is_object());
    let limits_violated =
        hypotheses.iter().any(|h| h["confidence"] != "low" && !super::output::above_low_allowed(stored_limits, &strings(&h["supporting_evidence"])));

    json!({
        "case": case["id"],
        "expect": expect,
        "verdict": verdict,
        "detail": detail,
        "outcome": doc.and_then(|d| d["outcome"].as_str()),
        "hypotheses": hypotheses.iter().zip(&classes).map(|(h, c)| json!({
            "rank": h["rank"], "confidence": h["confidence"], "names": c,
            "statement": h["statement"].as_str().map(|s| s.chars().take(240).collect::<String>()),
        })).collect::<Vec<_>>(),
        "evidence": {
            "invented_refs": invented,
            "cited_refs_not_served": unserved,
            "supporting_refs": supporting,
            "supporting_refs_annotated": annotated,
            "supporting_refs_consistent": consistent,
            "misattributed": misattributed,
        },
        "limits": { "level": limits_level, "violated": limits_violated },
    })
}

/// Totals over the scored cases.
pub fn scorecard(results: &[Value], ledger: Ledger, cap_micro_usd: i64) -> Value {
    let count = |v: &str| results.iter().filter(|r| r["verdict"] == v).count();
    let sum = |path: &[&str]| -> u64 {
        results
            .iter()
            .map(|r| {
                let mut v = r;
                for p in path {
                    v = &v[*p];
                }
                v.as_u64().unwrap_or(0)
            })
            .sum()
    };
    json!({
        "schema": REPORT_SCHEMA,
        "cases": results.len(),
        "right": count("right"),
        "wrong_direction": count("wrong_direction"),
        "vague": count("vague"),
        "not_run": count("not_run"),
        "invented_refs": sum(&["evidence", "invented_refs"]),
        "misattributed_refs": results.iter().map(|r| r["evidence"]["misattributed"].as_array().map_or(0, Vec::len)).sum::<usize>(),
        "limits_violated": results.iter().filter(|r| r["limits"]["violated"] == true).count(),
        "tokens": { "input": sum(&["run", "tokens", "input"]), "output": sum(&["run", "tokens", "output"]) },
        "cost_micro_usd": sum(&["run", "cost_micro_usd"]),
        "model_calls": ledger.calls,
        "spent_micro_usd": ledger.spent,
        "cap_micro_usd": cap_micro_usd,
        "duration_ms": sum(&["run", "duration_ms"]),
    })
}

/// The scorecard as a Markdown table, one row per case.
pub fn markdown(card: &Value, results: &[Value]) -> String {
    let usd = |v: &Value| format!("${:.4}", v.as_i64().unwrap_or(0) as f64 / 1e6);
    let mut out = String::from(
        "| case | expect | verdict | outcome | top hypothesis (confidence) | invented refs | misattributed | rounds | tokens in/out | cost | time |\n|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for r in results {
        let top = r["hypotheses"][0].clone();
        let top = if top.is_null() {
            "—".to_string()
        } else {
            format!("{} ({})", top["names"].as_str().unwrap_or("unclassified"), top["confidence"].as_str().unwrap_or(""))
        };
        out.push_str(&format!(
            "| {} | {} | **{}** | {} | {} | {} | {} | {} | {}/{} | {} | {:.1}s |\n",
            r["case"].as_str().unwrap_or(""),
            r["expect"].as_str().unwrap_or(""),
            r["verdict"].as_str().unwrap_or(""),
            r["run"]["outcome"].as_str().unwrap_or(""),
            top,
            r["evidence"]["invented_refs"],
            r["evidence"]["misattributed"].as_array().map_or(0, Vec::len),
            r["run"]["rounds"],
            r["run"]["tokens"]["input"],
            r["run"]["tokens"]["output"],
            usd(&r["run"]["cost_micro_usd"]),
            r["run"]["duration_ms"].as_u64().unwrap_or(0) as f64 / 1000.0,
        ));
    }
    out.push_str(&format!(
        "\n{} cases: {} right, {} wrong direction, {} vague, {} not run · {} invented reference(s), {} misattributed · {} model call(s), {} spent of a {} cap\n",
        card["cases"],
        card["right"],
        card["wrong_direction"],
        card["vague"],
        card["not_run"],
        card["invented_refs"],
        card["misattributed_refs"],
        card["model_calls"],
        usd(&card["spent_micro_usd"]),
        usd(&card["cap_micro_usd"])
    ));
    out
}

#[cfg(test)]
#[path = "eval_tests.rs"]
mod tests;

//! Deterministic stand-in for a model provider. Tests script it: each call gets the request the
//! engine built (so a test can assert exactly what would have left the server) and returns a
//! canned turn. No network, no clock, no randomness.

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use super::Usage;
use super::provider::{ModelRequest, ModelResponse, Provider, ProviderError, StopReason, ToolCall, Turn, input_tokens_upper_bound};

type Script = dyn Fn(&ModelRequest, usize) -> Result<ModelResponse, ProviderError> + Send + Sync;

pub struct FakeProvider {
    script: Box<Script>,
    calls: Mutex<Vec<ModelRequest>>,
}

impl FakeProvider {
    /// `script(request, n)` answers the n-th call (from 0).
    pub fn scripted(script: impl Fn(&ModelRequest, usize) -> Result<ModelResponse, ProviderError> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(FakeProvider { script: Box::new(script), calls: Mutex::new(Vec::new()) })
    }

    /// Answers the first call with one hypothesis that cites the issue's first event and, when
    /// present, a release — the smallest well-grounded result.
    pub fn grounded() -> Arc<Self> {
        Self::scripted(|request, _| Ok(grounded_answer(request)))
    }

    /// Every request the engine sent, in order.
    pub fn calls(&self) -> Vec<ModelRequest> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

impl Provider for FakeProvider {
    fn name(&self) -> &'static str {
        "fake"
    }
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> BoxFuture<'a, Result<ModelResponse, ProviderError>> {
        Box::pin(async move {
            let n = {
                let mut calls = self.calls.lock().unwrap_or_else(|e| e.into_inner());
                calls.push(request.clone());
                calls.len() - 1
            };
            let mut response = (self.script)(request, n)?;
            if response.usage == Usage::default() {
                // Deterministic usage: a quarter of the byte bound in, a token per 4 bytes out.
                response.usage = Usage {
                    input_tokens: input_tokens_upper_bound(request, 0) / 4,
                    output_tokens: (response.text.len() as u64 / 4).max(16),
                    ..Default::default()
                };
            }
            if response.model.is_empty() {
                response.model = request.model.clone();
            }
            Ok(response)
        })
    }
}

/// One hypothesis citing the first event and the first release the request offers.
pub fn grounded_answer(request: &ModelRequest) -> ModelResponse {
    let refs = citable_refs(request);
    let pick = |prefix: &str| refs.iter().find(|r| r.starts_with(prefix)).cloned();
    let supporting: Vec<String> = [pick("event:"), pick("release:")].into_iter().flatten().collect();
    answer(
        &json!({
            "outcome": "hypotheses",
            "summary": "Deterministic answer of the fake provider.",
            "hypotheses": [{
                "statement": "The failure originates in the code path of the sampled event.",
                "confidence": "medium",
                "confidence_rationale": "one sample event and its release",
                "supporting_evidence": supporting,
                "contradicting_evidence": [],
                "missing_data": ["a second independent sample"],
                "suggested_next_checks": ["inspect the top in-app frame of the sample"]
            }]
        })
        .to_string(),
    )
}

/// A final answer turn.
pub fn answer(text: &str) -> ModelResponse {
    ModelResponse {
        assistant: json!([{ "type": "text", "text": text }]),
        text: text.to_string(),
        tool_calls: Vec::new(),
        stop: StopReason::EndTurn,
        usage: Usage::default(),
        model: String::new(),
        request_id: None,
    }
}

/// A turn that asks for tools: `(name, input)` pairs.
pub fn tool_calls(calls: &[(&str, Value)]) -> ModelResponse {
    let calls: Vec<ToolCall> =
        calls.iter().enumerate().map(|(i, (name, input))| ToolCall { id: format!("call_{i}"), name: name.to_string(), input: input.clone() }).collect();
    ModelResponse {
        assistant: Value::Array(calls.iter().map(|c| json!({ "type": "tool_use", "id": c.id, "name": c.name, "input": c.input })).collect()),
        text: String::new(),
        tool_calls: calls,
        stop: StopReason::ToolUse,
        usage: Usage::default(),
        model: String::new(),
        request_id: None,
    }
}

/// Everything the provider would receive as conversation text (not the system prompt).
pub fn conversation_text(request: &ModelRequest) -> String {
    let mut out = String::new();
    for turn in &request.turns {
        match turn {
            Turn::User(text) => out.push_str(text),
            Turn::Assistant(raw) => out.push_str(&raw.to_string()),
            Turn::ToolResults { results, note } => {
                results.iter().for_each(|r| out.push_str(&r.content));
                out.push_str(note.as_deref().unwrap_or_default());
            }
        }
        out.push('\n');
    }
    out
}

/// The payloads of all evidence blocks in a request, parsed.
pub fn evidence_blocks(request: &ModelRequest) -> Vec<Value> {
    let text = conversation_text(request);
    let mut blocks = Vec::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("<argus_evidence ") {
        let after = &rest[start..];
        let (Some(open_end), Some(close)) = (after.find(">\n"), after.find("\n</argus_evidence>")) else { break };
        if let Ok(v) = serde_json::from_str::<Value>(&after[open_end + 2..close]) {
            blocks.push(v);
        }
        rest = &after[close + 1..];
    }
    blocks
}

/// The references the request offers for citation, in order of appearance.
pub fn citable_refs(request: &ModelRequest) -> Vec<String> {
    let mut refs: Vec<String> = Vec::new();
    for block in evidence_blocks(request) {
        for r in block["citable_refs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !refs.iter().any(|x| x == r) {
                refs.push(r.to_string());
            }
        }
    }
    refs
}

//! The model provider boundary. The engine speaks in these types only; one implementation
//! talks to the Anthropic Messages API (`anthropic`), one is a deterministic fake (`fake`).
//!
//! The abstraction deliberately assumes little: a provider gets the whole conversation on every
//! call (no server-side state), returns the assistant turn as an opaque value that is echoed
//! back unchanged, and reports token usage. Streaming, caching and provider-side tools are not
//! part of the contract.

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::Usage;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema of the tool input.
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub content: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Turn {
    /// Text written by Argus (the task, with the first evidence block).
    User(String),
    /// A previous model turn, exactly as the provider returned it.
    Assistant(Value),
    /// Results of the tool calls of the preceding assistant turn, plus an optional note from
    /// Argus (never from evidence) placed after them.
    ToolResults { results: Vec<ToolResult>, note: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    pub model: String,
    pub system: String,
    pub tools: Vec<ToolSpec>,
    /// False on the last round of a run: the model must answer, it cannot ask for more.
    pub allow_tools: bool,
    pub turns: Vec<Turn>,
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    /// The provider's safety system declined; the category it named, when it named one.
    Refusal(Option<String>),
    Other(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelResponse {
    /// The assistant turn in the provider's own shape; sent back verbatim on the next call.
    pub assistant: Value,
    /// Concatenated text of the turn.
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub stop: StopReason,
    pub usage: Usage,
    /// Model that actually answered, as reported by the provider.
    pub model: String,
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderError {
    pub message: String,
    pub status: Option<u16>,
    /// The request may have been processed (and billed) although no usable answer arrived:
    /// a timeout or a broken response. The budget then keeps the whole reservation.
    pub billing_unknown: bool,
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(s) => write!(f, "HTTP {s}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> BoxFuture<'a, Result<ModelResponse, ProviderError>>;
}

/// Fixed allowance for what a provider adds around the request (tool-use system prompt,
/// message framing). Anthropic documents 286–675 tokens for the tool-use prompt.
const FRAMING_TOKENS: u64 = 2_048;

/// Upper bound of the input tokens of `request`. A tokenizer never produces more tokens than
/// the text has bytes, so the serialized size bounds the count; `prior_output_tokens` covers
/// reasoning of earlier turns that is replayed in a compact, opaque form. Deliberately
/// pessimistic (typically 3–4×): the reservation is given back when the call settles.
pub fn input_tokens_upper_bound(request: &ModelRequest, prior_output_tokens: u64) -> u64 {
    let mut bytes = request.system.len() as u64;
    for tool in &request.tools {
        bytes += (tool.name.len() + tool.description.len()) as u64 + json_len(&tool.input_schema);
    }
    for turn in &request.turns {
        bytes += 32
            + match turn {
                Turn::User(text) => text.len() as u64,
                Turn::Assistant(raw) => json_len(raw),
                Turn::ToolResults { results, note } => {
                    results.iter().map(|r| (r.call_id.len() + r.content.len() + 64) as u64).sum::<u64>() + note.as_ref().map_or(0, |n| n.len() as u64)
                }
            };
    }
    bytes + prior_output_tokens + FRAMING_TOKENS
}

fn json_len(v: &Value) -> u64 {
    serde_json::to_vec(v).map(|b| b.len() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_input_bound_grows_with_everything_that_is_sent() {
        let mut req = ModelRequest {
            model: "m".into(),
            system: "s".repeat(1000),
            tools: vec![ToolSpec { name: "get_event", description: "d", input_schema: json!({ "type": "object" }) }],
            allow_tools: true,
            turns: vec![Turn::User("u".repeat(5000))],
            max_output_tokens: 1000,
        };
        let first = input_tokens_upper_bound(&req, 0);
        assert!(first >= 6000 + FRAMING_TOKENS, "{first}");
        req.turns.push(Turn::Assistant(json!([{ "type": "tool_use", "id": "t1", "name": "get_event", "input": {} }])));
        req.turns.push(Turn::ToolResults { results: vec![ToolResult { call_id: "t1".into(), content: "r".repeat(7000), is_error: false }], note: None });
        let second = input_tokens_upper_bound(&req, 900);
        assert!(second >= first + 7000 + 900, "{second} vs {first}");
    }
}

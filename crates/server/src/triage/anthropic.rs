//! Anthropic Messages API client (`POST /v1/messages`), written against the public API
//! reference as of 2026-11-13 and re-read on 2026-11-14 (platform.claude.com/docs: API overview —
//! request and response headers —, authentication — selecting a workspace —, Messages, tool use,
//! errors, rate limits, pricing, models overview).
//!
//! Choices that follow from that reference:
//! * Headers: `x-api-key` (documented as the still-supported alternative to `Authorization`),
//!   `anthropic-version`, `content-type`, and `anthropic-workspace-id` when the operator names a
//!   workspace. The reference requires that header for an API key that is not scoped to a
//!   workspace and makes it optional for the others; a key created for one workspace runs there
//!   without it. Argus never guesses a workspace: unset means the header is not sent.
//! * Non-streaming request with a bounded `max_tokens` and a client timeout; one request, one
//!   complete answer, usage in the response body.
//! * No `temperature` / `top_p` / `top_k` (rejected on API version 2026-10-21) and no `thinking`
//!   field: current models think adaptively by default, and thinking is billed as output
//!   tokens, which `max_tokens` bounds.
//! * `tool_choice` is `auto`, or `none` on the last round. Forced tool use (`any` / `tool`) is
//!   rejected by current models and is never sent.
//! * The assistant turn is echoed back exactly as received (thinking blocks included), which
//!   the API requires in a tool-use conversation.
//! * No prompt caching, no server-side fallback model, no `inference_geo`, no `speed: "fast"`:
//!   the budget prices a call by the one model the project configured, at standard rates. The
//!   price check of 2026-11-14 found three rates the table did not know (1-hour cache writes,
//!   US-only inference 1.1 ×, fast mode); none is requested, but each is read from the
//!   response's `usage` (`cache_creation.ephemeral_1h_input_tokens`, `inference_geo`, `speed`)
//!   and priced if it appears — a workspace can default to US-only inference — and every
//!   reservation assumes the 1.1 × (docs/adr/0041 §5).
//! * Retries for rate limits (429), server errors (500 `api_error`, 502, 503) and overload
//!   (529), as the reference and the official SDKs do, and for connection failures that happen
//!   before the request is sent; at most `MAX_RETRIES`, honouring `retry-after`. Not retried:
//!   a 429 whose `error.details.error_code` is `enforced_spend_limit_reached` (the spend cap: it
//!   keeps failing until access resumes and carries no `retry-after`), a `retry-after` longer
//!   than `MAX_RETRY_AFTER` (the call fails now instead of holding a worker slot), and any
//!   timeout — a client timeout, a 504, or a `timeout_error` of any status — because the request
//!   may have been processed: its usage is unknown and the reservation is kept as spend.
//! * `stop_reason: refusal` carries `stop_details.category`; it is kept in the run's reason.

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::time::Duration;

use super::Usage;
use super::provider::{ModelRequest, ModelResponse, Provider, ProviderError, StopReason, ToolCall, Turn};

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
pub const API_VERSION: &str = "2026-10-21";
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;
pub const MAX_RETRIES: u32 = 2;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);

pub struct AnthropicProvider {
    http: reqwest::Client,
    endpoint: String,
    api_key: String,
    /// `anthropic-workspace-id`, for an API key that is not scoped to a workspace.
    workspace_id: Option<String>,
    /// First retry delay; doubles per attempt. Shortened by tests.
    backoff: Duration,
}

impl std::fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnthropicProvider").field("endpoint", &self.endpoint).field("workspace_id", &self.workspace_id).finish_non_exhaustive()
    }
}

/// The key travels in a header: only https, or loopback for a local proxy / test server.
fn base_url_ok(url: &str) -> bool {
    if url.contains(char::is_whitespace) || url.contains('@') {
        return false;
    }
    if url.starts_with("https://") {
        return url.len() > "https://".len();
    }
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit_once(':').map_or(host, |(h, port)| if port.bytes().all(|b| b.is_ascii_digit()) { h } else { host });
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// A workspace id as the Console and the Admin API show it: `wrkspc_` and letters / digits.
pub fn workspace_id_ok(id: &str) -> bool {
    id.strip_prefix("wrkspc_").is_some_and(|rest| (1..=120).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

impl AnthropicProvider {
    pub fn new(api_key: &str, base_url: Option<&str>, workspace_id: Option<&str>, timeout: Duration) -> Result<Self, String> {
        let base = base_url.unwrap_or(DEFAULT_BASE_URL).trim_end_matches('/');
        if !base_url_ok(base) {
            return Err("ARGUS_TRIAGE_ANTHROPIC_BASE_URL must be an https:// URL without credentials (plain http only for loopback)".into());
        }
        if api_key.is_empty() || !api_key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("ARGUS_TRIAGE_ANTHROPIC_API_KEY is not a valid header value".into());
        }
        let workspace_id = workspace_id.map(str::trim).filter(|w| !w.is_empty());
        if workspace_id.is_some_and(|w| !workspace_id_ok(w)) {
            return Err(
                "ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID must be a workspace id as the Claude Console shows it (wrkspc_ followed by letters and digits)".into()
            );
        }
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .connect_timeout(Duration::from_secs(10))
            // Evidence leaves only towards the configured host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(AnthropicProvider {
            http,
            endpoint: format!("{base}/v1/messages"),
            api_key: api_key.to_string(),
            workspace_id: workspace_id.map(str::to_string),
            backoff: Duration::from_secs(1),
        })
    }

    #[cfg(test)]
    fn with_backoff(mut self, backoff: Duration) -> Self {
        self.backoff = backoff;
        self
    }
}

/// The request body. Pure, so the exact shape is unit-tested.
pub fn request_body(req: &ModelRequest) -> Value {
    let messages: Vec<Value> = req
        .turns
        .iter()
        .map(|turn| match turn {
            Turn::User(text) => json!({ "role": "user", "content": [{ "type": "text", "text": text }] }),
            Turn::Assistant(raw) => json!({ "role": "assistant", "content": raw }),
            Turn::ToolResults { results, note } => {
                // All results of one assistant turn go back in ONE user message, results first.
                let mut content: Vec<Value> = results
                    .iter()
                    .map(|r| {
                        let mut block = json!({ "type": "tool_result", "tool_use_id": r.call_id, "content": r.content });
                        if r.is_error {
                            block["is_error"] = json!(true);
                        }
                        block
                    })
                    .collect();
                if let Some(note) = note {
                    content.push(json!({ "type": "text", "text": note }));
                }
                json!({ "role": "user", "content": content })
            }
        })
        .collect();
    let tools: Vec<Value> = req.tools.iter().map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.input_schema })).collect();
    json!({
        "model": req.model,
        "max_tokens": req.max_output_tokens,
        "system": req.system,
        "tools": tools,
        "tool_choice": { "type": if req.allow_tools { "auto" } else { "none" } },
        "messages": messages,
    })
}

fn broken(message: impl Into<String>) -> ProviderError {
    // A 200 arrived, so the call was processed: the usage is unknown, not zero.
    ProviderError { message: message.into(), status: Some(200), billing_unknown: true }
}

/// Reads a successful response body.
pub fn parse_response(body: &Value, request_id: Option<String>) -> Result<ModelResponse, ProviderError> {
    let content = body["content"].as_array().ok_or_else(|| broken("response has no content array"))?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for block in content {
        match block["type"].as_str() {
            Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
            Some("tool_use") => {
                let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) else {
                    return Err(broken("tool_use block without id or name"));
                };
                tool_calls.push(ToolCall { id: id.to_string(), name: name.to_string(), input: block["input"].clone() });
            }
            // thinking and any block type added later: kept in `assistant`, not interpreted.
            _ => {}
        }
    }
    let stop = match body["stop_reason"].as_str() {
        Some("end_turn") | Some("stop_sequence") => StopReason::EndTurn,
        Some("tool_use") => StopReason::ToolUse,
        Some("max_tokens") => StopReason::MaxTokens,
        Some("refusal") => StopReason::Refusal(
            body["stop_details"]["category"]
                .as_str()
                .map(|c| c.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(40).collect())
                .filter(|c: &String| !c.is_empty()),
        ),
        other => StopReason::Other(other.unwrap_or("missing").to_string()),
    };
    let u = &body["usage"];
    let (Some(input), Some(output)) = (u["input_tokens"].as_u64(), u["output_tokens"].as_u64()) else {
        return Err(broken("response carries no token usage"));
    };
    let usage = Usage {
        input_tokens: input,
        output_tokens: output,
        cache_creation_input_tokens: u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
        cache_read_input_tokens: u["cache_read_input_tokens"].as_u64().unwrap_or(0),
        // Argus requests neither caching, nor US-only inference, nor fast mode; whatever the
        // response reports is still priced at its own rate, never at a cheaper one.
        cache_creation_1h_input_tokens: u["cache_creation"]["ephemeral_1h_input_tokens"].as_u64().unwrap_or(0),
        us_only: u["inference_geo"].as_str() == Some("us"),
        fast: u["speed"].as_str() == Some("fast"),
    };
    Ok(ModelResponse {
        assistant: Value::Array(content.clone()),
        text,
        tool_calls,
        stop,
        usage,
        model: body["model"].as_str().unwrap_or_default().to_string(),
        request_id,
    })
}

/// What an error response says: `error.type: error.message`, bounded (never the request or the
/// key), and the two machine-readable parts the retry decision reads.
struct ErrorBody {
    message: String,
    kind: Option<String>,
    code: Option<String>,
}

fn error_body(body: &str) -> ErrorBody {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    match &parsed {
        Some(v) if v["error"].is_object() => {
            let kind = v["error"]["type"].as_str().map(str::to_string);
            let message = format!("{}: {}", kind.as_deref().unwrap_or("error"), v["error"]["message"].as_str().unwrap_or_default());
            ErrorBody { message: message.chars().take(300).collect(), kind, code: v["error"]["details"]["error_code"].as_str().map(str::to_string) }
        }
        _ => ErrorBody { message: "unexpected error response".to_string(), kind: None, code: None },
    }
}

/// How an error status is handled.
#[derive(Debug, PartialEq, Eq)]
enum OnError {
    Retry,
    Final,
    /// The request may have been processed (and billed): final, usage unknown.
    FinalBillingUnknown,
}

fn on_error(status: u16, e: &ErrorBody) -> OnError {
    if status == 504 || e.kind.as_deref() == Some("timeout_error") {
        return OnError::FinalBillingUnknown;
    }
    match status {
        429 if e.code.as_deref() == Some("enforced_spend_limit_reached") => OnError::Final,
        429 | 500 | 502 | 503 | 529 => OnError::Retry,
        _ => OnError::Final,
    }
}

impl AnthropicProvider {
    async fn send(&self, req: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let body = request_body(req);
        let mut attempt = 0u32;
        loop {
            let mut builder = self
                .http
                .post(&self.endpoint)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", API_VERSION)
                .header("content-type", "application/json");
            if let Some(workspace) = &self.workspace_id {
                builder = builder.header("anthropic-workspace-id", workspace);
            }
            let sent = builder.json(&body).send().await;
            let (error, wait) = match sent {
                Err(e) if e.is_connect() => (ProviderError { message: "could not connect to the provider".into(), status: None, billing_unknown: false }, None),
                Err(e) => {
                    let what =
                        if e.is_timeout() { "the provider did not answer within the timeout" } else { "the connection to the provider failed mid-request" };
                    return Err(ProviderError { message: what.into(), status: None, billing_unknown: true });
                }
                Ok(res) => {
                    let status = res.status().as_u16();
                    let header = |name: &str| res.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
                    let request_id = header("request-id");
                    let retry_after = header("retry-after").and_then(|v| v.trim().parse::<u64>().ok()).map(Duration::from_secs);
                    if status == 200 {
                        let value: Value = res.json().await.map_err(|_| broken("response body is not JSON"))?;
                        return parse_response(&value, request_id);
                    }
                    let text = res.text().await.unwrap_or_default();
                    let body = error_body(&text);
                    let mut message = body.message.clone();
                    if let Some(id) = request_id {
                        message.push_str(&format!(" (request {id})"));
                    }
                    let mut error = ProviderError { message, status: Some(status), billing_unknown: false };
                    match on_error(status, &body) {
                        OnError::Final => return Err(error),
                        OnError::FinalBillingUnknown => {
                            error.billing_unknown = true;
                            return Err(error);
                        }
                        OnError::Retry => {}
                    }
                    if let Some(wait) = retry_after.filter(|w| *w > MAX_RETRY_AFTER) {
                        error.message.push_str(&format!("; the provider asks to wait {}s, longer than a run waits", wait.as_secs()));
                        return Err(error);
                    }
                    (error, retry_after)
                }
            };
            if attempt >= MAX_RETRIES {
                return Err(error);
            }
            let delay = wait.unwrap_or(self.backoff * 2u32.pow(attempt));
            tracing::warn!(attempt, error = %error, delay_ms = delay.as_millis() as u64, "triage provider call failed; retrying");
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }
}

impl Provider for AnthropicProvider {
    fn name(&self) -> &'static str {
        "anthropic"
    }
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> BoxFuture<'a, Result<ModelResponse, ProviderError>> {
        Box::pin(self.send(request))
    }
}

#[cfg(test)]
mod tests {
    use super::super::provider::{ToolResult, ToolSpec};
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Mutex;

    fn request() -> ModelRequest {
        ModelRequest {
            model: "claude-sonnet-5-5".into(),
            system: "system text".into(),
            tools: vec![ToolSpec { name: "get_event", description: "Get one event.", input_schema: json!({ "type": "object", "properties": {} }) }],
            allow_tools: true,
            turns: vec![
                Turn::User("task".into()),
                Turn::Assistant(json!([{ "type": "thinking", "thinking": "", "signature": "sig" },
                                       { "type": "tool_use", "id": "toolu_1", "name": "get_event", "input": { "event_id": "e" } }])),
                Turn::ToolResults {
                    results: vec![
                        ToolResult { call_id: "toolu_1".into(), content: "result".into(), is_error: false },
                        ToolResult { call_id: "toolu_2".into(), content: "nope".into(), is_error: true },
                    ],
                    note: Some("last round".into()),
                },
            ],
            max_output_tokens: 16_000,
        }
    }

    #[test]
    fn request_body_matches_the_documented_shape() {
        let body = request_body(&request());
        assert_eq!(body["model"], "claude-sonnet-5-5");
        assert_eq!(body["max_tokens"], 16_000);
        assert_eq!(body["system"], "system text");
        assert_eq!(body["tool_choice"], json!({ "type": "auto" }));
        assert_eq!(body["tools"][0], json!({ "name": "get_event", "description": "Get one event.", "input_schema": { "type": "object", "properties": {} } }));
        let m = body["messages"].as_array().unwrap();
        assert_eq!(m[0], json!({ "role": "user", "content": [{ "type": "text", "text": "task" }] }));
        // The assistant turn goes back untouched, thinking block and signature included.
        assert_eq!(m[1]["role"], "assistant");
        assert_eq!(m[1]["content"][0]["signature"], "sig");
        // Every tool result of the turn in one user message, results before the note.
        assert_eq!(
            m[2]["content"],
            json!([{ "type": "tool_result", "tool_use_id": "toolu_1", "content": "result" },
                   { "type": "tool_result", "tool_use_id": "toolu_2", "content": "nope", "is_error": true },
                   { "type": "text", "text": "last round" }])
        );
        // Parameters current models reject are never sent.
        for absent in ["temperature", "top_p", "top_k", "thinking", "stream"] {
            assert!(body.get(absent).is_none(), "{absent}");
        }
        let mut last = request();
        last.allow_tools = false;
        assert_eq!(request_body(&last)["tool_choice"], json!({ "type": "none" }));
    }

    #[test]
    fn responses_are_parsed_with_their_usage() {
        let body = json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-5-5", "stop_reason": "tool_use",
            "content": [{ "type": "thinking", "thinking": "", "signature": "s" }, { "type": "text", "text": "Looking. " },
                        { "type": "tool_use", "id": "toolu_9", "name": "get_event", "input": { "event_id": "abc" } }],
            "usage": { "input_tokens": 1200, "output_tokens": 80, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 5 }
        });
        let r = parse_response(&body, Some("req_1".into())).unwrap();
        assert_eq!(r.stop, StopReason::ToolUse);
        assert_eq!(r.text, "Looking. ");
        assert_eq!(r.tool_calls, [ToolCall { id: "toolu_9".into(), name: "get_event".into(), input: json!({ "event_id": "abc" }) }]);
        assert_eq!(r.usage, Usage { input_tokens: 1200, output_tokens: 80, cache_read_input_tokens: 5, ..Default::default() });
        // 1-hour cache writes, US-only inference and fast mode are read from the usage when reported.
        let special = json!({ "content": [], "stop_reason": "end_turn",
                              "usage": { "input_tokens": 1, "output_tokens": 1, "cache_creation_input_tokens": 30,
                                         "cache_creation": { "ephemeral_5m_input_tokens": 10, "ephemeral_1h_input_tokens": 20 },
                                         "inference_geo": "us", "speed": "fast" } });
        let u = parse_response(&special, None).unwrap().usage;
        assert_eq!((u.cache_creation_input_tokens, u.cache_creation_1h_input_tokens, u.us_only, u.fast), (30, 20, true, true));
        assert_eq!(r.assistant.as_array().unwrap().len(), 3, "the whole turn is kept for the echo");
        assert_eq!(r.request_id.as_deref(), Some("req_1"));

        let stop =
            |s: &str| parse_response(&json!({ "content": [], "stop_reason": s, "usage": { "input_tokens": 1, "output_tokens": 1 } }), None).unwrap().stop;
        assert_eq!(stop("end_turn"), StopReason::EndTurn);
        assert_eq!(stop("max_tokens"), StopReason::MaxTokens);
        assert_eq!(stop("refusal"), StopReason::Refusal(None));
        let refused = json!({ "content": [], "stop_reason": "refusal", "stop_details": { "type": "refusal", "category": "cyber", "explanation": "…" },
                              "usage": { "input_tokens": 1, "output_tokens": 1 } });
        assert_eq!(parse_response(&refused, None).unwrap().stop, StopReason::Refusal(Some("cyber".into())));
        assert_eq!(stop("pause_turn"), StopReason::Other("pause_turn".into()));

        // A 200 without usage was still processed: the budget must not treat it as free.
        let err = parse_response(&json!({ "content": [], "stop_reason": "end_turn" }), None).unwrap_err();
        assert!(err.billing_unknown);
    }

    #[test]
    fn only_https_or_loopback_base_urls() {
        for ok in ["https://api.anthropic.com", "https://proxy.internal/anthropic", "http://127.0.0.1:9000", "http://localhost:1", "http://[::1]:8080"] {
            assert!(base_url_ok(ok), "{ok}");
        }
        for bad in ["http://api.anthropic.com", "https://", "https://user:pw@host", "ftp://x", "http://127.0.0.1.evil.com", "https://a b"] {
            assert!(!base_url_ok(bad), "{bad}");
        }
    }

    /// Tiny HTTP/1.1 server: answers each request with the next canned `(status, headers, body)`.
    async fn mock(responses: Vec<(u16, &'static str, String)>) -> (String, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let hits = Arc::new(AtomicUsize::new(0));
        let (store, counter) = (seen.clone(), hits.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let (status, headers, body) = responses.get(n).cloned().unwrap_or((500, "", "{}".to_string()));
                let store = store.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    loop {
                        let read = sock.read(&mut chunk).await.unwrap_or(0);
                        if read == 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..read]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                            let len = head
                                .lines()
                                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            if rest.len() >= len {
                                store.lock().await.push(text);
                                break;
                            }
                        }
                    }
                    let res = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(res.as_bytes()).await;
                });
            }
        });
        (base, seen, hits)
    }

    fn ok_body() -> String {
        json!({ "type": "message", "model": "claude-sonnet-5-5", "stop_reason": "end_turn", "content": [{ "type": "text", "text": "{}" }],
                "usage": { "input_tokens": 10, "output_tokens": 2 } })
        .to_string()
    }

    fn client(base: &str) -> AnthropicProvider {
        AnthropicProvider::new("sk-ant-unit-test", Some(base), None, Duration::from_secs(5)).unwrap().with_backoff(Duration::from_millis(5))
    }

    /// What the API answers a key that is not scoped to a workspace when the header is missing
    /// (the message the owner's key got on 2026-11-14), and a success when it is present.
    async fn workspace_stub() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let store = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let store = store.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    let head = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                            let len = head
                                .lines()
                                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            if rest.len() >= len {
                                break head.to_ascii_lowercase();
                            }
                        }
                    };
                    store.lock().await.push(head.clone());
                    let workspace = head.lines().find_map(|l| l.strip_prefix("anthropic-workspace-id:").map(|v| v.trim().to_string()));
                    let (status, body) = match workspace.as_deref() {
                        Some("wrkspc_01jwqvzr7rxla5agx3hkffuj") => (200, ok_body()),
                        Some(_) => {
                            (403, json!({ "type": "error", "error": { "type": "permission_error", "message": "no access to this workspace" } }).to_string())
                        }
                        None => (
                            400,
                            json!({ "type": "error", "error": { "type": "invalid_request_error",
                                    "message": "This API key is not scoped to a workspace, so this request must include the anthropic-workspace-id header" } })
                            .to_string(),
                        ),
                    };
                    let res =
                        format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                    let _ = sock.write_all(res.as_bytes()).await;
                });
            }
        });
        (base, seen)
    }

    #[tokio::test]
    async fn an_unscoped_key_works_only_with_the_workspace_header() {
        let (base, seen) = workspace_stub().await;
        // Without the setting the request is refused for exactly the reason the real API gave.
        let err = client(&base).complete(&request()).await.unwrap_err();
        assert_eq!(err.status, Some(400));
        assert!(err.message.contains("must include the anthropic-workspace-id header"), "{}", err.message);
        assert!(!seen.lock().await[0].contains("anthropic-workspace-id"), "nothing is sent when no workspace is configured");
        // With it, the header goes on every request and the call succeeds.
        let scoped = AnthropicProvider::new("sk-ant-unit-test", Some(&base), Some(" wrkspc_01JwQvzr7rXLA5AGx3HKfFUJ "), Duration::from_secs(5)).unwrap();
        let ok = scoped.complete(&request()).await.unwrap();
        assert_eq!(ok.usage.input_tokens, 10);
        assert!(seen.lock().await[1].contains("anthropic-workspace-id: wrkspc_01jwqvzr7rxla5agx3hkffuj"));
        assert!(format!("{scoped:?}").contains("wrkspc_01JwQvzr7rXLA5AGx3HKfFUJ") && !format!("{scoped:?}").contains("sk-ant"));
        // A malformed id is refused at start-up, not discovered on the first call.
        for bad in ["01JwQvzr7rXLA5AGx3HKfFUJ", "wrkspc_", "wrkspc_a b", "wrkspc_x\r\nx-api-key: y"] {
            assert!(AnthropicProvider::new("k", Some(&base), Some(bad), Duration::from_secs(5)).unwrap_err().contains("WORKSPACE_ID"), "{bad:?}");
        }
        assert!(AnthropicProvider::new("k", Some(&base), Some("  "), Duration::from_secs(5)).is_ok(), "an empty variable means unset");
    }

    #[tokio::test]
    async fn the_spend_cap_a_long_wait_and_server_timeouts_are_not_retried() {
        let cap = json!({ "type": "error", "error": { "type": "rate_limit_error", "message": "You have reached your API usage limits",
                          "details": { "error_code": "enforced_spend_limit_reached" } } })
        .to_string();
        let (base, _, hits) = mock(vec![(429, "", cap), (200, "", ok_body())]).await;
        let err = client(&base).complete(&request()).await.unwrap_err();
        assert_eq!((hits.load(Ordering::SeqCst), err.status, err.billing_unknown), (1, Some(429), false));

        let (base, _, hits) = mock(vec![(429, "retry-after: 600\r\n", "{}".into()), (200, "", ok_body())]).await;
        let err = client(&base).complete(&request()).await.unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(err.message.contains("wait 600s"), "{}", err.message);

        // A timeout on the provider's side may have been processed: final, and billing is unknown.
        let timeout = json!({ "type": "error", "error": { "type": "timeout_error", "message": "Request timed out" } }).to_string();
        for (status, body) in [(504, timeout.clone()), (500, timeout)] {
            let (base, _, hits) = mock(vec![(status, "", body), (200, "", ok_body())]).await;
            let err = client(&base).complete(&request()).await.unwrap_err();
            assert_eq!((hits.load(Ordering::SeqCst), err.billing_unknown), (1, true), "{status}");
        }

        // Gateway errors are retried like the SDKs retry any 5xx.
        let (base, _, hits) = mock(vec![(502, "", "<html>".into()), (503, "", "{}".into()), (200, "", ok_body())]).await;
        assert!(client(&base).complete(&request()).await.is_ok());
        assert_eq!(hits.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn sends_the_documented_headers_and_retries_only_retryable_statuses() {
        let overloaded = json!({ "type": "error", "error": { "type": "overloaded_error", "message": "Overloaded" } }).to_string();
        let (base, seen, hits) = mock(vec![(529, "", overloaded), (429, "retry-after: 0\r\n", "{}".into()), (200, "request-id: req_7\r\n", ok_body())]).await;
        let res = client(&base).complete(&request()).await.unwrap();
        assert_eq!(res.usage.input_tokens, 10);
        assert_eq!(res.request_id.as_deref(), Some("req_7"));
        assert_eq!(hits.load(Ordering::SeqCst), 3, "529 and 429 are retried");
        let first = seen.lock().await[0].to_ascii_lowercase();
        assert!(first.starts_with("post /v1/messages "), "{first}");
        assert!(first.contains("x-api-key: sk-ant-unit-test"));
        assert!(first.contains("anthropic-version: 2026-10-21"));
        assert!(first.contains("content-type: application/json"));
        assert!(!first.contains("authorization:"));
    }

    #[tokio::test]
    async fn a_client_error_is_final_and_does_not_leak_the_key() {
        let bad =
            json!({ "type": "error", "error": { "type": "invalid_request_error", "message": "max_tokens: too large" }, "request_id": "req_x" }).to_string();
        let (base, _, hits) = mock(vec![(400, "request-id: req_x\r\n", bad), (200, "", ok_body())]).await;
        let err = client(&base).complete(&request()).await.unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), 1, "a 400 is not retried");
        assert_eq!(err.status, Some(400));
        assert!(!err.billing_unknown);
        assert_eq!(err.message, "invalid_request_error: max_tokens: too large (request req_x)");
        assert!(!err.to_string().contains("sk-ant"));
    }

    #[tokio::test]
    async fn retries_stop_after_the_limit_and_a_timeout_is_not_retried() {
        let (base, _, hits) = mock((0..5).map(|_| (500, "", "{}".to_string())).collect()).await;
        let err = client(&base).complete(&request()).await.unwrap_err();
        assert_eq!(hits.load(Ordering::SeqCst), (MAX_RETRIES + 1) as usize);
        assert_eq!((err.status, err.billing_unknown), (Some(500), false));

        // A server that accepts the request and never answers: one attempt, billing unknown.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                held.push(sock);
            }
        });
        let slow = AnthropicProvider::new("k", Some(&base), None, Duration::from_millis(200)).unwrap().with_backoff(Duration::from_millis(5));
        let err = slow.complete(&request()).await.unwrap_err();
        assert!(err.billing_unknown, "{err}");
        assert_eq!(accepted.load(Ordering::SeqCst), 1);
    }

    /// Hits the real API. Skipped unless a key is present:
    /// `ARGUS_TRIAGE_ANTHROPIC_API_KEY=… cargo test -p argus-server -- --ignored real_api`
    #[tokio::test]
    #[ignore = "calls the real Anthropic API; needs ARGUS_TRIAGE_ANTHROPIC_API_KEY and spends a few cents"]
    async fn real_api_round_trip_with_a_tool() {
        let Ok(key) = std::env::var("ARGUS_TRIAGE_ANTHROPIC_API_KEY") else {
            eprintln!("ARGUS_TRIAGE_ANTHROPIC_API_KEY is not set; nothing was tested");
            return;
        };
        let base = std::env::var("ARGUS_TRIAGE_ANTHROPIC_BASE_URL").ok();
        let workspace = std::env::var("ARGUS_TRIAGE_ANTHROPIC_WORKSPACE_ID").ok();
        let model = std::env::var("ARGUS_TRIAGE_TEST_MODEL").unwrap_or_else(|_| super::super::DEFAULT_MODEL.to_string());
        let provider = AnthropicProvider::new(&key, base.as_deref(), workspace.as_deref(), Duration::from_secs(120)).unwrap();
        let tool = ToolSpec {
            name: "get_event",
            description: "Get one stored event by id.",
            input_schema: json!({ "type": "object", "properties": { "event_id": { "type": "string" } }, "required": ["event_id"], "additionalProperties": false }),
        };
        let mut req = ModelRequest {
            model,
            system: "You look up events. Call get_event for the event the user names, then answer with the single word DONE.".into(),
            tools: vec![tool],
            allow_tools: true,
            turns: vec![Turn::User("Look up event 0193b2c4.".into())],
            max_output_tokens: 2_000,
        };
        let first = provider.complete(&req).await.expect("first call");
        assert_eq!(first.stop, StopReason::ToolUse, "{first:?}");
        assert!(first.usage.input_tokens > 0 && first.usage.output_tokens > 0);
        let call = first.tool_calls.first().expect("a tool call").clone();
        assert_eq!(call.name, "get_event");
        req.turns.push(Turn::Assistant(first.assistant.clone()));
        req.turns.push(Turn::ToolResults {
            results: vec![ToolResult { call_id: call.id, content: "{\"event_id\":\"0193b2c4\",\"message\":\"boom\"}".into(), is_error: false }],
            note: None,
        });
        req.allow_tools = false;
        let second = provider.complete(&req).await.expect("second call (echoed assistant turn, tool_choice none)");
        assert_eq!(second.stop, StopReason::EndTurn, "{second:?}");
        assert!(second.text.contains("DONE"), "{}", second.text);
        let price = super::super::PriceTable::default();
        if let Some(p) = price.get(&req.model) {
            eprintln!("real API round trip cost: {} micro-USD", p.cost_micro_usd(&first.usage) + p.cost_micro_usd(&second.usage));
        }
    }
}

//! Small HTTP client helpers for CLI commands that talk to a running server.

use anyhow::{Context, bail};
use serde_json::Value;
use std::time::Duration;

pub fn http() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder().timeout(Duration::from_secs(600)).connect_timeout(Duration::from_secs(10)).build()?)
}

pub fn join(base: &str, path: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), path)
}

/// Turns a response into JSON, converting API error bodies into readable errors.
pub async fn into_json(res: reqwest::Response) -> anyhow::Result<Value> {
    let status = res.status();
    let text = res.text().await.context("reading response")?;
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
    if !status.is_success() {
        let code = body["error"]["code"].as_str().unwrap_or("error");
        let msg = body["error"]["message"].as_str().map(str::to_string).unwrap_or_else(|| body.to_string());
        bail!("HTTP {} {code}: {msg}", status.as_u16());
    }
    Ok(body)
}

pub async fn get_json(base: &str, key: &str, path: &str, query: &[(&str, String)]) -> anyhow::Result<Value> {
    let res = http()?.get(join(base, path)).bearer_auth(key).query(query).send().await.with_context(|| format!("cannot reach {base}"))?;
    into_json(res).await
}

pub async fn post_bytes(base: &str, key: &str, path: &str, body: Vec<u8>, content_type: &str) -> anyhow::Result<Value> {
    let res = http()?
        .post(join(base, path))
        .bearer_auth(key)
        .header("content-type", content_type)
        .body(body)
        .send()
        .await
        .with_context(|| format!("cannot reach {base}"))?;
    into_json(res).await
}

/// GET that returns the body as text (the Markdown rendering of a handoff).
pub async fn get_text(base: &str, key: &str, path: &str, query: &[(&str, String)]) -> anyhow::Result<String> {
    let res = http()?.get(join(base, path)).bearer_auth(key).query(query).send().await.with_context(|| format!("cannot reach {base}"))?;
    if !res.status().is_success() {
        into_json(res).await?;
        bail!("unexpected response");
    }
    res.text().await.context("reading response")
}

pub async fn send_json(method: reqwest::Method, base: &str, key: &str, path: &str, body: &Value) -> anyhow::Result<Value> {
    let res = http()?.request(method, join(base, path)).bearer_auth(key).json(body).send().await.with_context(|| format!("cannot reach {base}"))?;
    into_json(res).await
}

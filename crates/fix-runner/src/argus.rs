//! The four Argus API calls the runner makes, behind a trait so tests can stand in for the
//! server. The fix key is held here and nowhere else: it is not written to disk, not logged and
//! not part of any child's environment.

use serde_json::Value;
use std::future::Future;
use std::time::Duration;

pub trait ArgusApi {
    /// The handoff document (`data` of the envelope) and its Markdown rendering.
    fn handoff(&self, issue: &str) -> impl Future<Output = Result<(Value, String), String>>;
    /// Registers a fix attempt; returns the stored attempt.
    fn register_attempt(&self, issue: &str, body: &Value) -> impl Future<Output = Result<Value, String>>;
    /// Issues matching the poll filter, newest activity first.
    fn issues(&self, state: &str, query: Option<&str>, release: Option<&str>, limit: usize) -> impl Future<Output = Result<Vec<Value>, String>>;
    /// The reproduction tests Argus generated for the issue (`data` of GET …/repro/tests,
    /// docs/adr/0040), handed to the agent next to the handoff. `None` when there are none.
    fn repro_tests(&self, _issue: &str) -> impl Future<Output = Result<Option<Value>, String>> {
        async { Ok(None) }
    }
}

pub struct HttpArgus {
    base: String,
    project: String,
    key: String,
    http: reqwest::Client,
}

/// Percent-encodes a path segment so an id can never add segments or a query string.
fn enc(segment: &str) -> String {
    segment
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

impl HttpArgus {
    pub fn new(url: &str, project: &str, key: String) -> Result<Self, String> {
        // Redirects are not followed: the key must not travel to a host the config did not name.
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .connect_timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(HttpArgus { base: url.trim_end_matches('/').to_string(), project: project.to_string(), key, http })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/projects/{}{path}", self.base, enc(&self.project))
    }

    async fn text(&self, request: reqwest::RequestBuilder, what: &str) -> Result<String, String> {
        let response = request.bearer_auth(&self.key).send().await.map_err(|e| format!("{what}: cannot reach Argus at {}: {}", self.base, e.without_url()))?;
        let status = response.status();
        let body = response.text().await.map_err(|e| format!("{what}: {}", e.without_url()))?;
        if !status.is_success() {
            let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let detail = parsed["error"]["message"].as_str().map(str::to_string).unwrap_or_else(|| body.chars().take(200).collect());
            return Err(format!("{what}: HTTP {} {}: {detail}", status.as_u16(), parsed["error"]["code"].as_str().unwrap_or("error")));
        }
        Ok(body)
    }

    async fn json(&self, request: reqwest::RequestBuilder, what: &str) -> Result<Value, String> {
        serde_json::from_str(&self.text(request, what).await?).map_err(|e| format!("{what}: Argus answered with something that is not JSON ({e})"))
    }
}

impl ArgusApi for HttpArgus {
    async fn repro_tests(&self, issue: &str) -> Result<Option<Value>, String> {
        let url = self.url(&format!("/issues/{}/repro/tests", enc(issue)));
        let data = self.json(self.http.get(&url), "fetching the reproduction tests").await?["data"].clone();
        Ok((data["manifest"]["status"] == "generated").then_some(data))
    }

    async fn handoff(&self, issue: &str) -> Result<(Value, String), String> {
        let url = self.url(&format!("/issues/{}/handoff", enc(issue)));
        let envelope = self.json(self.http.get(&url), "fetching the handoff").await?;
        let markdown = self.text(self.http.get(&url).query(&[("format", "markdown")]), "fetching the handoff as Markdown").await?;
        Ok((envelope["data"].clone(), markdown))
    }

    async fn register_attempt(&self, issue: &str, body: &Value) -> Result<Value, String> {
        let url = self.url(&format!("/issues/{}/fix-attempts", enc(issue)));
        Ok(self.json(self.http.post(&url).json(body), "registering the fix attempt").await?["data"].clone())
    }

    async fn issues(&self, state: &str, query: Option<&str>, release: Option<&str>, limit: usize) -> Result<Vec<Value>, String> {
        let mut params = vec![("state", state.to_string()), ("limit", limit.clamp(1, 50).to_string())];
        params.extend(query.map(|q| ("q", q.to_string())));
        params.extend(release.map(|r| ("release", r.to_string())));
        let envelope = self.json(self.http.get(self.url("/issues")).query(&params), "listing issues").await?;
        Ok(envelope["data"].as_array().cloned().unwrap_or_default())
    }
}

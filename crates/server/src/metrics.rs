//! Self-monitoring: `/health`, `/ready`, `/metrics` (Prometheus text). Argus never reports its own
//! errors through its own SDK (no recursion); structured stderr + these endpoints are the surface.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::json;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;

use crate::SharedState;

#[derive(Default)]
pub struct Metrics {
    counters: Mutex<BTreeMap<String, u64>>,
}

impl Metrics {
    /// `name` may carry Prometheus labels, e.g. `argus_ingest_events_total{result="accepted"}`.
    pub fn add(&self, name: &str, n: u64) {
        if n == 0 {
            return;
        }
        let mut c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        // Label values are from fixed vocabularies; the cap is a guard against a future mistake.
        if c.len() < 2000 || c.contains_key(name) {
            *c.entry(name.to_string()).or_insert(0) += n;
        }
    }
    pub fn inc(&self, name: &str) {
        self.add(name, 1);
    }
    pub fn event_result(&self, result: &str, reason: Option<&str>, n: u64) {
        match reason {
            Some(r) => self.add(&format!("argus_ingest_events_total{{result=\"{result}\",reason=\"{r}\"}}"), n),
            None => self.add(&format!("argus_ingest_events_total{{result=\"{result}\"}}"), n),
        }
    }
    fn render(&self) -> String {
        let c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = String::new();
        for (k, v) in c.iter() {
            let _ = writeln!(out, "{k} {v}");
        }
        out
    }
}

pub async fn health() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

/// Ready = database reachable and schema at the version this binary expects.
pub async fn ready(State(state): State<SharedState>) -> impl IntoResponse {
    let expected = argus_storage_postgres::migrate::latest_version();
    match argus_storage_postgres::migrate::current_version(state.db.pool()).await {
        Ok(v) if v == expected => (StatusCode::OK, Json(json!({ "status": "ready", "schema_version": v }))),
        Ok(v) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "schema_mismatch", "schema_version": v, "expected": expected, "hint": "run `argus migrate`" })),
        ),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "status": "database_unavailable" }))),
    }
}

pub async fn prometheus(State(state): State<SharedState>) -> impl IntoResponse {
    let mut out = state.metrics.render();
    if let Ok(q) = state.db.queue_stats().await {
        let _ = writeln!(out, "argus_jobs{{state=\"queued\"}} {}", q.queued);
        let _ = writeln!(out, "argus_jobs{{state=\"running\"}} {}", q.running);
        let _ = writeln!(out, "argus_jobs{{state=\"dead\"}} {}", q.dead);
        let _ = writeln!(out, "argus_jobs_oldest_queued_age_seconds {}", q.oldest_queued_age_secs.unwrap_or(0.0));
    }
    let _ = writeln!(out, "argus_ingest_backpressure {}", u8::from(state.backpressure.engaged()));
    ([(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4")], out)
}

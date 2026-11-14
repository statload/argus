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
    /// Events dropped by a project's quota or sampling. The project label is the project id
    /// (slugs are only unique within a tenant). The same counts are persisted per minute in
    /// `ingest_drops` (query API: `stats/ingest-drops`); that copy is what survives a restart.
    pub fn dropped(&self, project_id: uuid::Uuid, kind: &str, reason: &str, n: u64) {
        let series = |project: &str| format!("argus_ingest_dropped_events_total{{project=\"{project}\",kind=\"{kind}\",reason=\"{reason}\"}}");
        let mut name = series(&project_id.to_string());
        {
            // The only label that is not a fixed vocabulary. Past this many series, further
            // projects are summed under "other": nothing goes uncounted and these series can
            // never use up the room `add` leaves for every other metric.
            let c = self.counters.lock().unwrap_or_else(|e| e.into_inner());
            if c.len() >= 1000 && !c.contains_key(&name) {
                name = series("other");
            }
        }
        self.add(&name, n);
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
    match argus_storage_postgres::migrate::status(state.db.pool()).await {
        Ok(s) if s.is_current() => (StatusCode::OK, Json(json!({ "status": "ready", "schema_version": s.database_latest }))),
        Ok(s) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "schema_mismatch", "schema_version": s.database_latest, "expected": s.binary_latest,
                         "pending": s.pending, "unknown": s.unknown, "modified": s.modified, "hint": s.summary() })),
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
    // Per lane (docs/adr/0019): a lane whose due backlog grows while the others drain is a lane
    // short of slots, or stuck.
    if let Ok(lanes) = state.db.lane_stats().await {
        for l in lanes {
            let lane = l.lane.as_str();
            let _ = writeln!(out, "argus_lane_jobs{{lane=\"{lane}\",state=\"due\"}} {}", l.due);
            let _ = writeln!(out, "argus_lane_jobs{{lane=\"{lane}\",state=\"running\"}} {}", l.running);
            let _ = writeln!(out, "argus_lane_jobs{{lane=\"{lane}\",state=\"dead\"}} {}", l.dead);
            let _ = writeln!(out, "argus_lane_oldest_due_age_seconds{{lane=\"{lane}\"}} {}", l.oldest_due_age_secs.unwrap_or(0.0));
        }
    }
    // Per lane and kind over the last five minutes (docs/adr/0027), installation-wide: this
    // endpoint is internal (Caddy answers 404 publicly). Gauges over a window, not counters: the
    // numbers come from every worker process through the database.
    if let Ok(m) = state.db.job_metrics(argus_storage_postgres::job_metrics::MetricsScope::Installation, 300).await {
        for k in m.kinds.iter().chain(m.lanes().iter()) {
            let labels = format!("lane=\"{}\",kind=\"{}\"", k.lane.as_str(), k.kind);
            for (name, v) in [
                ("completed", k.completed),
                ("failed", k.failed),
                ("timed_out", k.timed_out),
                ("lease_lost", k.lease_lost),
                ("lease_expired", k.lease_expired),
                ("dead", k.dead),
            ] {
                let _ = writeln!(out, "argus_job_{name}_5m{{{labels}}} {v}");
            }
            for (name, d) in [("wait", &k.wait), ("run", &k.run)] {
                if let (Some(p50), Some(p95), Some(max)) = (d.p50_ms, d.p95_ms, d.max_ms) {
                    let _ = writeln!(out, "argus_job_{name}_seconds_5m{{{labels},quantile=\"0.5\"}} {}", p50 / 1000.0);
                    let _ = writeln!(out, "argus_job_{name}_seconds_5m{{{labels},quantile=\"0.95\"}} {}", p95 / 1000.0);
                    let _ = writeln!(out, "argus_job_{name}_seconds_5m{{{labels},quantile=\"1\"}} {}", max / 1000.0);
                }
            }
            let _ = writeln!(out, "argus_job_busy_slots_5m{{{labels}}} {:.3}", k.busy_slots);
        }
    }
    let _ = writeln!(out, "argus_ingest_backpressure {}", u8::from(state.backpressure.engaged()));
    ([(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4")], out)
}

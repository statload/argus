//! Worker cost per event, by kind of traffic — the numbers in docs/STATUS.md ("Worker: akış ve
//! performans rollup maliyeti"). A measurement, not a correctness test, so it is `#[ignore]`d:
//!
//! ```text
//! cargo test --release -p argus-e2e --test flows_cost -- --ignored --nocapture
//! ```
//!
//! It uses nothing but ingest and the worker, so the same file measures a checkout from before
//! the flow rollups existed (docs/adr/0013) for the "before" column.

use argus_e2e::{Harness, now_iso};
use argus_server::ServerConfig;
use argus_worker::{Worker, WorkerConfig};
use serde_json::{Value, json};
use std::time::Instant;
use uuid::Uuid;

const EVENTS: usize = 4_000;
const ROUNDS: usize = 3;

fn domain(name: String, session: Uuid, operation: Uuid) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": name, "occurred_at": now_iso(), "session_id": session, "operation_id": operation,
            "attributes": { "critical": true } })
}

/// `EVENTS` events of one kind of traffic.
fn mix(name: &str) -> (Vec<Value>, Value) {
    let mobile = json!({ "release": "app@1.0.0", "environment": "production", "platform": "ios" });
    let mut events = Vec::with_capacity(EVENTS);
    let mut i = 0usize;
    while events.len() < EVENTS {
        i += 1;
        let (session, operation) = (Uuid::now_v7(), Uuid::now_v7());
        match name {
            // What the rollups do not look at: sessions, navigation, client requests, lifecycle.
            "other telemetry" => {
                events.push(json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": now_iso(), "session_id": session }));
                events.push(json!({ "event_id": Uuid::now_v7(), "kind": "network", "name": "http.client", "occurred_at": now_iso(), "session_id": session,
                                    "duration_ms": 120, "attributes": { "method": "GET", "host": "api.example", "route": "/offers/:id", "status_code": 200 } }));
                events.push(json!({ "event_id": Uuid::now_v7(), "kind": "network", "name": "http.client", "occurred_at": now_iso(), "session_id": session,
                                    "duration_ms": 80, "attributes": { "method": "POST", "host": "api.example", "route": "/offers", "status_code": 201 } }));
                events.push(
                    json!({ "event_id": Uuid::now_v7(), "kind": "lifecycle", "name": "app.background", "occurred_at": now_iso(), "session_id": session }),
                );
            }
            // startOperation → two tracked steps → result, one run per session.
            "operations with steps" => {
                events.push(domain("checkout.started".into(), session, operation));
                events.push(domain("checkout.address_entered".into(), session, operation));
                events.push(domain("checkout.payment_form_shown".into(), session, operation));
                let mut result = domain(if i.is_multiple_of(10) { "checkout.failed".into() } else { "checkout.completed".into() }, session, operation);
                result["duration_ms"] = json!(300 + (i % 50) * 10);
                result["outcome"] = json!(if i.is_multiple_of(10) { "error" } else { "ok" });
                events.push(result);
            }
            "operations" => {
                events.push(domain("checkout.started".into(), session, operation));
                let mut result = domain("checkout.completed".into(), session, operation);
                result["duration_ms"] = json!(300 + (i % 50) * 10);
                result["outcome"] = json!("ok");
                events.push(result);
            }
            // Requests as a backend reports them: no session, 20 routes.
            "backend spans" => {
                let trace = Uuid::new_v4().simple().to_string();
                events.push(json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": format!("GET /api/r{}", i % 20), "occurred_at": now_iso(),
                                    "duration_ms": 40 + (i % 60), "trace_id": trace, "span_id": &Uuid::new_v4().simple().to_string()[..16],
                                    "attributes": { "route": format!("/api/r{}", i % 20) }, "span": { "kind": "server", "start": now_iso(), "status": "ok" } }));
            }
            // One page view with three vitals, 20 routes.
            "web vitals" => {
                events.push(json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "web_vitals", "occurred_at": now_iso(), "session_id": session,
                                    "attributes": { "route": format!("/p{}", i % 20), "lcp": { "value": 1800 + (i % 90) * 10 }, "inp": { "value": 120 + i % 80 },
                                                    "cls": { "value": 0.05 } } }));
            }
            other => panic!("unknown mix {other}"),
        }
    }
    events.truncate(EVENTS);
    let defaults = match name {
        "backend spans" => json!({ "release": "api@1", "environment": "production", "platform": "node" }),
        "web vitals" => json!({ "release": "web@1", "environment": "production", "platform": "web" }),
        _ => mobile,
    };
    (events, defaults)
}

/// Milliseconds of wall time per event for the worker to process `EVENTS` events (4 jobs at a time).
/// `flush`: how often an hour bucket may be written from an event's transaction (`flows::fold`);
/// zero writes it with every event, as before the deltas were folded.
async fn measure(name: &str, flush: std::time::Duration) -> f64 {
    let h = Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await;
    // Production debounce: release evaluation is not part of the per-event cost.
    let worker = Worker::new(
        h.db.clone(),
        h.blobs.clone(),
        WorkerConfig {
            owner: "cost".into(),
            concurrency: 4,
            release_eval_delay_secs: 30.0,
            maintenance: false,
            rollup_flush_interval: flush,
            ..Default::default()
        },
    );
    let (events, defaults) = mix(name);
    for chunk in events.chunks(200) {
        let (status, body) = h.ingest_as(&h.a.ingest_key, chunk.to_vec(), defaults.clone()).await;
        assert_eq!(status, 200, "{body}");
    }
    let started = Instant::now();
    let mut done = 0;
    loop {
        let o = worker.drain(10_000).await.unwrap();
        assert_eq!((o.failed, o.lost), (0, 0));
        if o.completed == 0 {
            break;
        }
        done += o.completed;
    }
    assert!(done >= EVENTS, "{done} jobs for {EVENTS} events");
    started.elapsed().as_secs_f64() * 1000.0 / EVENTS as f64
}

#[tokio::test]
#[ignore = "a measurement; run with --release --ignored --nocapture"]
async fn worker_cost_per_event() {
    println!("worker cost per event: {EVENTS} events per mix, 4 jobs at a time, best of {ROUNDS} rounds; bucket writes folded (1 s) / with every event");
    let default = WorkerConfig::default().rollup_flush_interval;
    // `ARGUS_COST_MIX=operations` measures one mix (comma separated for several).
    let only = std::env::var("ARGUS_COST_MIX").ok();
    for name in ["other telemetry", "operations", "operations with steps", "backend spans", "web vitals"] {
        if only.as_deref().is_some_and(|o| !o.split(',').any(|m| m.trim() == name)) {
            continue;
        }
        let (mut folded, mut every) = (f64::MAX, f64::MAX);
        // Alternated, so a change of machine load hits both columns alike.
        for _ in 0..ROUNDS {
            folded = folded.min(measure(name, default).await);
            every = every.min(measure(name, std::time::Duration::ZERO).await);
        }
        println!(
            "{name:<24} folded {folded:>7.3} ms/event {:>6.0} events/s | every event {every:>7.3} ms/event {:>6.0} events/s",
            1000.0 / folded,
            1000.0 / every
        );
    }
}

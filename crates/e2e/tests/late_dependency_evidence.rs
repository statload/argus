//! A dependency call that arrives after its error was examined (docs/adr/0029 §4, docs/adr/0016)
//! end to end: real ingest, the real worker, Postgres under row level security.
//!
//! The event detail's `dependencies.on_causal_path` and the issue's dependency context are both
//! read from the rows the `link_causal` examination stored (`dependency_occurrences`), while the
//! causal graphs are computed when they are read. A failed statement whose span is flushed after
//! the error was examined is in the live graph at once; the stored rows follow only when the
//! late span queues the occurrence again.
//!
//! * Within the bound: the re-examination rewrites the occurrence's own rows, so the event
//!   detail, the issue's dependency context and the live graphs agree.
//! * Past the bound (`MAX_REEXAMINATIONS` per occurrence): nothing is queued any more, and the
//!   stored view stays without the call the live graph proves. This pins the documented limit.

use argus_e2e::Harness;
use argus_server::ServerConfig;
use argus_server::dependencies::model::fingerprint_of;
use argus_storage_postgres::causal::MAX_REEXAMINATIONS;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::cell::Cell;
use uuid::Uuid;

async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

/// One server runtime as the Node SDK reports it.
struct Runtime {
    id: Uuid,
    base: DateTime<Utc>,
    seq: Cell<i64>,
}

impl Runtime {
    fn new() -> Runtime {
        Runtime { id: Uuid::now_v7(), base: Utc::now() - Duration::seconds(300), seq: Cell::new(0) }
    }

    fn ev(&self, ms: i64, mut body: Value) -> Value {
        self.seq.set(self.seq.get() + 1);
        body["event_id"] = json!(Uuid::now_v7());
        body["occurred_at"] = json!((self.base + Duration::milliseconds(ms)).to_rfc3339_opts(SecondsFormat::Millis, true));
        body["runtime_id"] = json!(self.id);
        body["sequence"] = json!(self.seq.get());
        body
    }

    fn defaults(&self) -> Value {
        json!({ "release": "api@3.0.0", "environment": "production", "platform": "node" })
    }
}

fn trace(n: u64) -> String {
    format!("{:032x}", 0x1a7e_0000_u64 + n)
}

fn sid(n: u64) -> String {
    format!("{:016x}", 0x1a70_u64 + n)
}

fn id(ev: &Value) -> String {
    ev["event_id"].as_str().expect("event id").to_string()
}

fn span(trace: &str, id: &str, parent: Option<&str>, kind: &str, status: &str, name: &str) -> Value {
    let mut v = json!({ "kind": "span", "name": name, "trace_id": trace, "span_id": id, "duration_ms": 90,
                        "outcome": if status == "error" { "error" } else { "ok" }, "span": { "kind": kind, "status": status } });
    if let Some(p) = parent {
        v["parent_span_id"] = json!(p);
    }
    v
}

const OFFERS_SHAPE: &str = "SELECT … FROM \"offers\" WHERE \"offers\".\"id\" = ? AND status = ?";

fn offers_fingerprint() -> String {
    fingerprint_of(&["postgresql", "select id , title from \"offers\" where \"offers\" . \"id\" = ? and status = ?"])
}

/// A PostgreSQL statement cancelled by a statement timeout, as `@getargus/node/pg` reports it.
fn timed_out_query(trace: &str, id: &str, parent: &str) -> Value {
    let mut v = span(trace, id, Some(parent), "client", "error", "postgresql SELECT offers");
    v["duration_ms"] = json!(5003.0);
    v["error_code"] = json!("57014");
    v["outcome"] = json!("timeout");
    v["level"] = json!("warning");
    v["attributes"] = json!({ "db.system": "postgresql", "db.operation": "SELECT", "db.tables": ["offers"], "db.statement_shape": OFFERS_SHAPE,
                              "db.statement_fingerprint": offers_fingerprint(), "db.in_transaction": true, "slow_threshold_ms": 500 });
    v
}

/// The request's server span and its procedure span, and the error reported inside the procedure.
/// The statement that failed first is NOT part of it: its span is flushed later.
fn request_without_the_statement(rt: &Runtime, t: &str, handling: &str, procedure: &str) -> (Vec<Value>, Value) {
    let error = rt.ev(
        5_030,
        json!({ "kind": "error", "fingerprint": ["OfferLoadFailed"], "trace_id": t, "span_id": procedure, "parent_span_id": handling,
                "exception": { "handled": false, "capture_id": Uuid::now_v7(), "values": [{ "type": "OfferLoadFailed", "message": "could not load the offer",
                    "stack": { "format": "js", "frames": [{ "function": "run", "file": "app:///src/offerloadfailed.ts", "line": 7, "column": 3 }] } }] } }),
    );
    let batch = vec![
        rt.ev(0, span(t, handling, None, "server", "error", "POST /api/trpc/offer.load")),
        rt.ev(5, span(t, procedure, Some(handling), "internal", "error", "trpc.offer.load")),
        error.clone(),
    ];
    (batch, error)
}

async fn drain_all(h: &Harness) {
    while h.drain().await != Default::default() {}
}

async fn issue_of(h: &Harness, event: &str) -> String {
    h.event(event).await["issue_id"].as_str().unwrap_or_else(|| panic!("event {event} has no issue")).to_string()
}

/// `(reexaminations, reexamine_queued)` of one examined occurrence.
async fn reexaminations(h: &Harness, event: &str) -> (i32, bool) {
    let mut conn = PgConnection::connect(&h.owner_url).await.unwrap();
    sqlx::query_as::<_, (i32, bool)>("SELECT reexaminations, reexamine_queued FROM causal_occurrences WHERE event_id = $1::uuid")
        .bind(event)
        .fetch_one(&mut conn)
        .await
        .unwrap()
}

/// The first root candidate of a live causal graph: `(label, strength, event_id)`.
fn root(graph: &Value) -> (Option<String>, Option<String>, Option<String>) {
    let r = &graph["data"]["summary"]["root_candidates"][0];
    (r["label"].as_str().map(str::to_string), r["strength"].as_str().map(str::to_string), r["event_id"].as_str().map(str::to_string))
}

#[tokio::test]
async fn a_failed_statement_flushed_after_the_error_was_examined_reaches_the_event_detail_and_the_issue_alike() {
    let h = start().await;
    let rt = Runtime::new();
    let t = trace(1);
    let (handling, procedure, q) = (sid(1), sid(2), sid(3));

    // --- the error is examined before the statement's span arrived ---
    let (batch, error) = request_without_the_statement(&rt, &t, &handling, &procedure);
    let body = h.ingest(batch, rt.defaults()).await;
    assert!(body["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{body}");
    drain_all(&h).await;
    let error_id = id(&error);
    let issue = issue_of(&h, &error_id).await;

    let before = h.event(&error_id).await["dependencies"].clone();
    assert_ne!(before["status"], "not_examined", "the occurrence is examined before the late span: {before:#}");
    assert_eq!(before["on_causal_path"].as_array().map(Vec::len), Some(0), "{before:#}");
    let examined_before = before["examined_at"].as_str().expect("examined_at").to_string();
    let (reexamined_before, queued) = reexaminations(&h, &error_id).await;
    assert!(!queued && reexamined_before < MAX_REEXAMINATIONS, "({reexamined_before}, {queued})");
    let issue_before = h.get(&format!("/issues/{issue}/dependencies")).await;
    assert_eq!(issue_before["data"]["on_causal_path"].as_array().map(Vec::len), Some(0), "{issue_before:#}");

    // --- the statement's span is flushed later (a buffered exporter, a restart): same trace ---
    let late = rt.ev(20, timed_out_query(&t, &q, &procedure));
    let query_id = id(&late);
    h.ingest(vec![late], rt.defaults()).await;
    drain_all(&h).await;

    // The late span queued the occurrence once, and the re-examination ran.
    assert_eq!(reexaminations(&h, &error_id).await, (reexamined_before + 1, false));
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'link_causal'").await, 0, "nothing left queued");

    // --- the event detail: its own stored rows were rewritten ---
    let after = h.event(&error_id).await["dependencies"].clone();
    assert_eq!(after["status"], "on_causal_path", "{after:#}");
    let causal = after["on_causal_path"].as_array().unwrap();
    assert_eq!(causal.len(), 1, "{after:#}");
    let call = &causal[0];
    assert_eq!(
        (call["call_event_id"].as_str(), call["fingerprint"].as_str(), call["strength"].as_str(), call["rule"].as_str()),
        (Some(query_id.as_str()), Some(offers_fingerprint().as_str()), Some("proven"), Some("span_parentage")),
        "{after:#}"
    );
    assert_eq!((call["error_class"].as_str(), call["failed"].as_bool()), (Some("57014 query_canceled"), Some(true)), "{after:#}");
    assert_ne!(after["examined_at"].as_str(), Some(examined_before.as_str()), "the examination ran again: {after:#}");

    // --- the issue's dependency context reads the same rows: the same call, the same occurrence ---
    let deps = h.get(&format!("/issues/{issue}/dependencies")).await;
    let d = &deps["data"];
    assert_eq!(d["status"], "on_causal_path", "{deps:#}");
    assert_eq!(
        (d["occurrences"]["examined"].as_i64(), d["occurrences"]["with_causal_dependency"].as_i64()),
        (Some(1), Some(1)),
        "one examined occurrence, counted once after the repeat: {deps:#}"
    );
    let c = &d["on_causal_path"][0];
    assert_eq!(c["fingerprint"], call["fingerprint"], "{deps:#}");
    assert_eq!(c["ref"], call["ref"], "{deps:#}");
    assert_eq!((c["occurrences"].as_i64(), c["of_examined"].as_i64()), (Some(1), Some(1)), "{deps:#}");
    assert_eq!(c["strength"], json!({ "proven": 1, "inferred_only": 0 }), "{deps:#}");
    assert_eq!(c["error_class"], call["error_class"], "{deps:#}");
    assert_eq!(
        (c["sample"]["event_id"].as_str(), c["sample"]["call_event_id"].as_str()),
        (Some(error_id.as_str()), Some(query_id.as_str())),
        "the issue's sample is this event and this call: {deps:#}"
    );

    // --- and both agree with the graphs computed at read time ---
    let label = Some("postgresql SELECT offers".to_string());
    let proven = Some("proven".to_string());
    let event_graph = h.get(&format!("/events/{error_id}/causal-graph")).await;
    assert_eq!(root(&event_graph), (label.clone(), proven.clone(), Some(query_id.clone())), "{event_graph:#}");
    let issue_graph = h.get(&format!("/issues/{issue}/causal-graph")).await;
    assert_eq!(root(&issue_graph), (label, proven, Some(query_id.clone())), "{issue_graph:#}");
}

#[tokio::test]
async fn past_the_reexamination_bound_a_late_failed_statement_is_in_the_live_graph_but_not_in_the_stored_dependencies() {
    let h = start().await;
    let rt = Runtime::new();
    let t = trace(2);
    let (handling, procedure, q) = (sid(11), sid(12), sid(13));

    let (batch, error) = request_without_the_statement(&rt, &t, &handling, &procedure);
    h.ingest(batch, rt.defaults()).await;
    drain_all(&h).await;
    let error_id = id(&error);
    let issue = issue_of(&h, &error_id).await;

    // Late spans that prove nothing use up the occurrence's re-examinations, one flush at a time.
    let mut n = 0;
    while reexaminations(&h, &error_id).await.0 < MAX_REEXAMINATIONS {
        assert!(n <= MAX_REEXAMINATIONS as u64, "each late span of the trace queues one re-examination");
        h.ingest(vec![rt.ev(30 + n as i64, span(&t, &sid(20 + n), Some(&procedure), "internal", "ok", "cache.get"))], rt.defaults()).await;
        drain_all(&h).await;
        n += 1;
    }
    assert_eq!(reexaminations(&h, &error_id).await, (MAX_REEXAMINATIONS, false));

    // Then the failed statement's span arrives: nothing is queued any more.
    let late = rt.ev(20, timed_out_query(&t, &q, &procedure));
    let query_id = id(&late);
    h.ingest(vec![late], rt.defaults()).await;
    drain_all(&h).await;
    assert_eq!(reexaminations(&h, &error_id).await, (MAX_REEXAMINATIONS, false));
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'link_causal'").await, 0);

    // The graphs computed at read time prove the statement at once ...
    let event_graph = h.get(&format!("/events/{error_id}/causal-graph")).await;
    assert_eq!(root(&event_graph), (Some("postgresql SELECT offers".to_string()), Some("proven".to_string()), Some(query_id.clone())), "{event_graph:#}");
    let issue_graph = h.get(&format!("/issues/{issue}/causal-graph")).await;
    assert_eq!(root(&issue_graph).2, Some(query_id), "{issue_graph:#}");

    // ... while the stored dependency rows, the event detail and the issue's dependency context
    // both read, stay as the last examination left them (docs/adr/0029 §4: at most 3 per occurrence).
    let ev = h.event(&error_id).await["dependencies"].clone();
    assert_eq!(ev["on_causal_path"].as_array().map(Vec::len), Some(0), "{ev:#}");
    let deps = h.get(&format!("/issues/{issue}/dependencies")).await;
    assert_eq!(deps["data"]["on_causal_path"].as_array().map(Vec::len), Some(0), "{deps:#}");
}

//! Dependency context (P3 F11, docs/adr/0016) end to end: events as the Node SDK sends them
//! through real ingest, the real worker (grouping, the `link_causal` examination, the fold of
//! call statistics), real Postgres under row level security, and every read surface — the
//! issue endpoint, the event detail, the causal graph, the bundle, the handoff, the triage tool.

use argus_e2e::{Harness, schema};
use argus_server::ServerConfig;
use argus_server::dependencies::model::fingerprint_of;
use argus_server::triage::evidence::{Evidence, ProjectEvidence, RefIndex};
use argus_storage_postgres::dependencies as store;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::Path;
use uuid::Uuid;

async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

/// One server runtime as the Node SDK reports it.
struct Runtime {
    id: Uuid,
    release: &'static str,
    base: DateTime<Utc>,
    seq: Cell<i64>,
}

impl Runtime {
    fn new(release: &'static str) -> Runtime {
        Runtime { id: Uuid::now_v7(), release, base: Utc::now() - Duration::seconds(300), seq: Cell::new(0) }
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
        json!({ "release": self.release, "environment": "production", "platform": "node" })
    }
}

fn trace(n: u64) -> String {
    format!("{:032x}", 0xdeb0_0000_u64 + n)
}

fn sid(n: u64) -> String {
    format!("{:016x}", 0x7000_u64 + n)
}

fn with(mut body: Value, extra: Value) -> Value {
    for (k, v) in extra.as_object().expect("object") {
        body[k] = v.clone();
    }
    body
}

fn id(ev: &Value) -> String {
    ev["event_id"].as_str().expect("event id").to_string()
}

fn span(trace: &str, id: &str, parent: Option<&str>, kind: &str, status: &str, name: &str) -> Value {
    let mut v = json!({ "kind": "span", "name": name, "trace_id": trace, "span_id": id, "duration_ms": 90,
                        "outcome": if status == "error" { json!("error") } else if status == "ok" { json!("ok") } else { Value::Null },
                        "span": { "kind": kind, "status": status } });
    if let Some(p) = parent {
        v["parent_span_id"] = json!(p);
    }
    v
}

fn error(ty: &str, message: &str) -> Value {
    json!({ "kind": "error", "fingerprint": [ty],
            "exception": { "handled": false, "capture_id": Uuid::now_v7(), "values": [{ "type": ty, "message": message,
                "stack": { "format": "js", "frames": [{ "function": "run", "file": format!("app:///src/{}.ts", ty.to_lowercase()), "line": 7, "column": 3 }] } }] } })
}

const OFFERS_SHAPE: &str = "SELECT … FROM \"offers\" WHERE \"offers\".\"id\" = ? AND status = ?";

fn offers_fingerprint() -> String {
    fingerprint_of(&["postgresql", "select id , title from \"offers\" where \"offers\" . \"id\" = ? and status = ?"])
}

/// A PostgreSQL statement as `@getargus/node/pg` reports it.
fn query(trace: &str, id: &str, parent: &str, failure: Option<(&str, &str)>, duration_ms: f64) -> Value {
    let mut v = span(trace, id, Some(parent), "client", if failure.is_some() { "error" } else { "ok" }, "postgresql SELECT offers");
    v["duration_ms"] = json!(duration_ms);
    v["attributes"] = json!({ "db.system": "postgresql", "db.operation": "SELECT", "db.tables": ["offers"], "db.statement_shape": OFFERS_SHAPE,
                              "db.statement_fingerprint": offers_fingerprint(), "db.in_transaction": true });
    if let Some((code, outcome)) = failure {
        v["error_code"] = json!(code);
        v["outcome"] = json!(outcome);
        v["level"] = json!("warning");
    }
    if duration_ms >= 500.0 {
        v["attributes"]["slow_threshold_ms"] = json!(500);
    }
    v
}

fn redis(trace: &str, id: &str, parent: &str, timed_out: bool, duration_ms: f64) -> Value {
    let mut v = span(trace, id, Some(parent), "client", if timed_out { "error" } else { "ok" }, "redis GET");
    v["duration_ms"] = json!(duration_ms);
    v["attributes"] = json!({ "db.system": "redis", "db.operation": "GET", "db.key_pattern": "cart:*", "db.statement_shape": "GET cart:*",
                              "db.statement_fingerprint": fingerprint_of(&["redis", "GET cart:*"]) });
    if timed_out {
        v["outcome"] = json!("timeout");
        v["attributes"]["error.type"] = json!("timeout");
    } else if duration_ms >= 100.0 {
        v["attributes"]["slow_threshold_ms"] = json!(100);
    }
    v
}

/// One `argus.dependency.stats` event: `calls` calls of `fingerprint`, all in one duration bucket.
fn stats(rt: &Runtime, system: &str, fingerprint: &str, bucket: usize, calls: i64, errors: i64) -> Value {
    let mut b = vec![0; 16];
    b[bucket] = calls;
    rt.ev(
        0,
        json!({ "kind": "health", "name": "argus.dependency.stats", "level": "info",
                     "attributes": { "interval_ms": 60000, "entries": [{ "f": fingerprint, "s": system, "n": calls, "e": errors, "b": b }] } }),
    )
}

async fn drain_all(h: &Harness) {
    while h.drain().await != Default::default() {}
}

async fn issue_of(h: &Harness, event: &str) -> String {
    h.event(event).await["issue_id"].as_str().unwrap_or_else(|| panic!("event {event} has no issue")).to_string()
}

/// Ten requests fail with the same error. In nine of them the statement on `offers` was
/// cancelled by a statement timeout first; the tenth failed for another reason. Returns the
/// error events, the timed-out ones first.
async fn ten_failing_requests(h: &Harness, rt: &Runtime) -> Vec<Value> {
    let mut errors = Vec::new();
    let mut batch = Vec::new();
    for n in 0..10u64 {
        let (t, handling, procedure, q, r, ok) = (trace(n), sid(n * 10), sid(n * 10 + 1), sid(n * 10 + 2), sid(n * 10 + 3), sid(n * 10 + 4));
        let at = n as i64 * 1_000;
        batch.push(rt.ev(at, span(&t, &handling, None, "server", "error", "POST /api/trpc/offer.submit")));
        batch.push(rt.ev(at + 5, span(&t, &procedure, Some(&handling), "internal", "error", "trpc.offer.submit")));
        // A cache read that was merely slow, and a fast successful query: both in the trace.
        batch.push(rt.ev(at + 10, redis(&t, &r, &procedure, false, 250.0)));
        batch.push(rt.ev(at + 12, query(&t, &ok, &procedure, None, 3.0)));
        if n < 9 {
            batch.push(rt.ev(at + 20, query(&t, &q, &procedure, Some(("57014", "timeout")), 5003.0)));
        }
        let e = rt.ev(
            at + 5_030,
            with(error("OfferSubmitFailed", "could not load the offer"), json!({ "trace_id": t, "span_id": procedure, "parent_span_id": handling })),
        );
        batch.push(e.clone());
        errors.push(e);
    }
    let body = h.ingest(batch, rt.defaults()).await;
    assert!(body["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{body}");
    errors
}

#[tokio::test]
async fn a_statement_timeout_is_the_proven_cause_of_the_request_error_and_nine_of_ten_occurrences_share_it() {
    let h = start().await;
    let rt = Runtime::new("api@2.0.0");
    let old = Runtime::new("api@1.9.0");
    let fp = offers_fingerprint();
    // What the SDKs counted over EVERY call of the statement: fast on the old release, and on
    // the new one mostly fast with a slow tail. This — not the stored spans — is the baseline.
    h.ingest(vec![stats(&old, "postgresql", &fp, 2, 9_000, 0)], old.defaults()).await;
    h.ingest(vec![stats(&rt, "postgresql", &fp, 2, 950, 0), stats(&rt, "postgresql", &fp, 12, 50, 9)], rt.defaults()).await;
    let errors = ten_failing_requests(&h, &rt).await;
    drain_all(&h).await;
    let issue = issue_of(&h, &id(&errors[0])).await;

    // --- the causal graph proves it with the rule it already had ---
    let graph = h.get(&format!("/events/{}/causal-graph", id(&errors[0]))).await;
    let edges = graph["data"]["graph"]["edges"].as_array().unwrap();
    let nodes = graph["data"]["graph"]["nodes"].as_array().unwrap();
    let query_node = nodes.iter().find(|n| n["label"] == "postgresql SELECT offers" && n["failed"] == true).unwrap_or_else(|| panic!("{graph:#}"));
    let caused: Vec<&Value> = edges.iter().filter(|e| e["kind"] == "caused_failure" && e["from"] == query_node["id"]).collect();
    assert_eq!(caused.len(), 1, "{graph:#}");
    assert_eq!((caused[0]["rule"].as_str(), caused[0]["strength"].as_str()), (Some("span_parentage"), Some("proven")));
    let root = &graph["data"]["summary"]["root_candidates"][0];
    assert_eq!((root["label"].as_str(), root["strength"].as_str(), root["type"].as_str()), (Some("postgresql SELECT offers"), Some("proven"), Some("request")));
    // A database is not a service whose handling is missing: no such gap for the query.
    let gaps = graph["data"]["graph"]["gaps"].as_array().unwrap();
    assert!(gaps.iter().all(|g| g["kind"] != "no_backend_handling" && g["kind"] != "request_not_propagated"), "{gaps:?}");

    // --- the issue's dependency context ---
    let deps = h.get(&format!("/issues/{issue}/dependencies")).await;
    let d = &deps["data"];
    assert_eq!(d["status"], "on_causal_path", "{deps:#}");
    assert_eq!(d["occurrences"], json!({ "examined": 10, "total": 10, "with_causal_dependency": 9, "with_any_dependency": 10 }));
    let causal = d["on_causal_path"].as_array().unwrap();
    assert_eq!(causal.len(), 1, "{deps:#}");
    let c = &causal[0];
    assert_eq!(
        (c["system"].as_str(), c["operation"].as_str(), c["target"].as_str(), c["shape"].as_str(), c["error_class"].as_str()),
        (Some("postgresql"), Some("SELECT"), Some("offers"), Some(OFFERS_SHAPE), Some("57014 query_canceled"))
    );
    assert_eq!((c["occurrences"].as_i64(), c["of_examined"].as_i64()), (Some(9), Some(10)));
    assert_eq!(c["strength"], json!({ "proven": 9, "inferred_only": 0 }));
    assert_eq!(c["rules"], json!(["span_parentage"]));
    assert_eq!((c["calls"].as_i64(), c["failed"].as_i64(), c["slow"].as_i64()), (Some(9), Some(9), Some(9)));
    assert_eq!((c["duration_ms"]["p50"].as_f64(), c["duration_ms"]["max"].as_f64()), (Some(5003.0), Some(5003.0)));
    assert_eq!(
        c["statement"].as_str().unwrap(),
        format!("9 of 10 examined occurrence(s) follow a failed postgresql call (`57014 query_canceled`) on `{OFFERS_SHAPE}` (proven by the causal graph)")
    );
    assert_eq!(d["summary"].as_str().unwrap(), format!("{}.", c["statement"].as_str().unwrap()));
    assert_eq!(c["ref"], json!(format!("dep:{fp}")));
    assert!(deps["evidence_refs"].as_array().unwrap().contains(&json!(format!("dep:{fp}"))));
    assert_eq!(c["sample"]["release"], "api@2.0.0");

    // Against the baseline of 10,000 counted calls: the timed-out call is far above p95, and the
    // per-release split shows where the slow tail lives.
    let baseline = &c["baseline"];
    assert_eq!((baseline["calls"].as_i64(), baseline["errors"].as_i64(), baseline["source"].as_str()), (Some(10_000), Some(9), Some("sdk_call_statistics")));
    assert!((2.0..=5.0).contains(&baseline["p50_ms"].as_f64().unwrap()) && (2.0..=5.0).contains(&baseline["p95_ms"].as_f64().unwrap()), "{baseline}");
    let by_release = baseline["by_release"].as_array().unwrap();
    assert_eq!((by_release[0]["release"].as_str(), by_release[0]["calls"].as_i64()), (Some("api@1.9.0"), Some(9_000)));
    assert_eq!(
        (by_release[1]["release"].as_str(), by_release[1]["calls"].as_i64(), by_release[1]["errors"].as_i64()),
        (Some("api@2.0.0"), Some(1_000), Some(9))
    );
    assert!(by_release[1]["p95_ms"].as_f64().unwrap() > by_release[0]["p95_ms"].as_f64().unwrap());
    assert_eq!(c["vs_baseline"]["above_p95"], true);
    assert!(c["vs_baseline"]["times_p50"].as_f64().unwrap() > 1000.0);

    // The slow cache read is in every trace, and nothing links it to the error: listed apart.
    let nearby = d["in_same_trace"].as_array().unwrap();
    assert_eq!(nearby.len(), 1, "{deps:#}");
    assert_eq!(
        (
            nearby[0]["system"].as_str(),
            nearby[0]["shape"].as_str(),
            nearby[0]["target"].as_str(),
            nearby[0]["occurrences"].as_i64(),
            nearby[0]["slow"].as_i64()
        ),
        (Some("redis"), Some("GET cart:*"), Some("cart:*"), Some(10), Some(10))
    );
    assert!(nearby[0].get("strength").is_none() && nearby[0]["error_class"].is_null());
    assert!(nearby[0]["statement"].as_str().unwrap().contains("share a trace with a slow redis call on `GET cart:*` (same trace only"));
    // No statistics were sent for the Redis command: no baseline is invented for it.
    assert!(nearby[0]["baseline"].is_null() && nearby[0]["vs_baseline"].is_null());
    assert!(deps["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("1 of 2 call(s) have no baseline")));
    assert_eq!(deps["coverage"]["calls_with_baseline"], 1);
    // The fast successful query is in the trace too and is nobody's suspect.
    assert_eq!(h.count("SELECT count(*) FROM dependency_occurrences").await, 9 + 10);
    assert!(d["cannot_conclude"].as_array().unwrap().iter().any(|c| c.as_str().unwrap().contains("root cause")));

    // --- per event ---
    let with_timeout = h.event(&id(&errors[0])).await;
    let ev = &with_timeout["dependencies"];
    assert_eq!(ev["status"], "on_causal_path", "{ev:#}");
    let call = &ev["on_causal_path"][0];
    assert_eq!(
        (call["strength"].as_str(), call["rule"].as_str(), call["error_class"].as_str(), call["duration_ms"].as_f64(), call["failed"].as_bool()),
        (Some("proven"), Some("span_parentage"), Some("57014 query_canceled"), Some(5003.0), Some(true))
    );
    assert_eq!(call["baseline"]["calls"], 10_000);
    assert_eq!(ev["in_same_trace"][0]["shape"], "GET cart:*");
    let without = h.event(&id(&errors[9])).await;
    assert_eq!((without["dependencies"]["status"].as_str(), without["dependencies"]["on_causal_path"].as_array().unwrap().len()), (Some("same_trace_only"), 0));
    // A span is not an occurrence: the section does not apply.
    let query_event = query_node["event_id"].as_str().unwrap();
    assert!(h.event(query_event).await["dependencies"].is_null());

    // --- bundle, handoff ---
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    let b = &bundle["data"]["dependencies"];
    assert_eq!(
        (b["status"].as_str(), b["on_causal_path"][0]["ref"].as_str(), b["on_causal_path_total"].as_u64()),
        (Some("on_causal_path"), Some(format!("dep:{fp}").as_str()), Some(1))
    );
    assert!(bundle["evidence_refs"].as_array().unwrap().contains(&json!(format!("dep:{fp}"))));
    let small = h.get(&format!("/issues/{issue}/bundle?max_bytes=4096")).await;
    assert_eq!(small["data"]["dependencies"]["status"], "on_causal_path", "the status survives the tightest budget");

    let handoff = h.get(&format!("/issues/{issue}/handoff")).await["data"].clone();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol/handoff-v1.schema.json");
    let handoff_schema: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(schema::violations(&handoff_schema, &handoff), Vec::<String>::new());
    let hd = &handoff["evidence"]["dependencies"];
    assert_eq!((hd["status"].as_str(), hd["on_causal_path"][0]["error_class"].as_str()), (Some("on_causal_path"), Some("57014 query_canceled")));
    assert_eq!(hd["on_causal_path"][0]["evidence_ref"], json!(format!("event:{}", c["sample"]["event_id"].as_str().unwrap())));
    assert!(handoff["evidence_refs"].as_array().unwrap().contains(&json!(format!("dep:{fp}"))));
    assert!(handoff["untrusted"]["fields"].as_array().unwrap().contains(&json!("evidence.dependencies.on_causal_path[]")));
    let res = h.http.get(h.url(&format!("/api/v1/projects/app/issues/{issue}/handoff?format=markdown"))).bearer_auth(&h.a.read_key).send().await.unwrap();
    let markdown = res.text().await.unwrap();
    assert!(
        markdown.contains("## Dependency calls — on_causal_path")
            && markdown.contains("- On the causal path: `9 of 10 examined occurrence(s) follow a failed postgresql call"),
        "{markdown}"
    );
    assert!(markdown.contains("baseline p50") && markdown.contains("- Same trace only: `10 of 10"), "{markdown}");

    // --- the triage agent reads the same answer, and may cite what it was shown ---
    let project = h.db.find_project(h.a.tenant_id, "app").await.unwrap().unwrap();
    let evidence = ProjectEvidence { db: h.db.clone(), project, issue_id: issue.parse().unwrap() };
    let envelope = evidence.call("get_dependency_context", &json!({})).await.expect("tool call");
    assert_eq!(envelope["data"]["on_causal_path"][0]["occurrences"], 9);
    let mut index = RefIndex::default();
    index.harvest(&envelope);
    assert!(index.contains(&format!("dep:{fp}")));
    assert!(!index.contains(&format!("dep:{}", fingerprint_of(&["postgresql", "select 1"]))), "a call Argus never showed does not resolve");
    assert!(evidence.call("get_dependency_context", &json!({ "issue_id": "other" })).await.unwrap_err().contains("unknown parameter"));
    let agent_bundle = evidence.call("get_investigation_bundle", &json!({})).await.expect("bundle");
    assert_eq!(agent_bundle["data"]["dependencies"]["on_causal_path"][0]["ref"], json!(format!("dep:{fp}")));

    // --- examining again changes nothing; the statistics were folded once ---
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    for e in &errors {
        argus_storage_postgres::causal::request_link(&mut tx, h.a.tenant_id, h.a.project_id, id(e).parse().unwrap(), 0.0).await.unwrap();
    }
    tx.commit().await.unwrap();
    drain_all(&h).await;
    let again = h.get(&format!("/issues/{issue}/dependencies")).await;
    assert_eq!(again["data"]["on_causal_path"], deps["data"]["on_causal_path"]);
    assert_eq!(again["data"]["occurrences"], deps["data"]["occurrences"]);
    assert_eq!(h.count("SELECT sum(calls)::bigint FROM dependency_rollups").await, 10_000);
    assert_eq!(h.count("SELECT count(*) FROM dependency_rollups").await, 2, "one row per release and day");
}

#[tokio::test]
async fn no_literal_reaches_the_answer_even_from_a_client_that_sends_raw_sql() {
    let h = start().await;
    let rt = Runtime::new("api@2.0.0");
    let (t, handling, q1, q2) = (trace(100), sid(1000), sid(1001), sid(1002));
    // Not the Argus SDK: a client that puts the statement, parameters included, where the shape belongs.
    let mut raw = query(&t, &q1, &handling, Some(("23505", "error")), 12.0);
    raw["name"] = json!("postgresql INSERT users");
    raw["attributes"] = json!({ "db.system": "postgresql", "db.operation": "INSERT", "db.tables": ["users"],
                                "db.statement_shape": "INSERT INTO users (email, card) VALUES ('jane.roe@example.com', '4111 1111 1111 1111')",
                                "db.constraint": "users_email_key" });
    // …and one that claims a fingerprint that is not one.
    let mut odd = redis(&t, &q2, &handling, true, 150.0);
    odd["attributes"]["db.statement_fingerprint"] = json!("5555555555554444");
    odd["attributes"]["db.key_pattern"] = json!("session:*");
    odd["attributes"]["db.statement_shape"] = json!("GET session:jane.roe@example.com");
    let e = rt.ev(100, with(error("SignupFailed", "could not create the account"), json!({ "trace_id": t, "span_id": handling })));
    let events = vec![rt.ev(0, span(&t, &handling, None, "server", "error", "POST /signup")), rt.ev(10, raw), rt.ev(30, odd), e.clone()];
    h.ingest(events, rt.defaults()).await;
    drain_all(&h).await;
    let issue = issue_of(&h, &id(&e)).await;

    let deps = h.get(&format!("/issues/{issue}/dependencies")).await;
    let causal = deps["data"]["on_causal_path"].as_array().unwrap();
    assert_eq!(causal.len(), 2, "{deps:#}");
    let insert = causal.iter().find(|c| c["system"] == "postgresql").unwrap();
    // The shape failed the literal check: it is withheld, and the statement falls back to the tables.
    assert!(insert["shape"].is_null(), "{insert}");
    assert_eq!((insert["target"].as_str(), insert["error_class"].as_str()), (Some("users"), Some("23505 unique_violation")));
    assert!(insert["statement"].as_str().unwrap().contains("(`23505 unique_violation`) on users (proven"));
    // No fingerprint was sent: the server derived one from system, operation and target.
    assert_eq!(insert["fingerprint"], json!(fingerprint_of(&["postgresql", "INSERT", "users"])));
    let get = causal.iter().find(|c| c["system"] == "redis").unwrap();
    // The shape is rebuilt from the validated command and pattern; the bogus fingerprint is replaced.
    assert_eq!((get["shape"].as_str(), get["error_class"].as_str()), (Some("GET session:*"), Some("timeout")));
    assert_eq!(get["fingerprint"], json!(fingerprint_of(&["redis", "GET", "session:*"])));

    // Nothing of the raw statement is in any answer or in the tables this feature writes.
    let event = h.get(&format!("/events/{}", id(&e))).await;
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    let handoff = h.get(&format!("/issues/{issue}/handoff")).await;
    for (name, answer) in [
        ("dependencies", &deps),
        ("event", &event["data"]["dependencies"]),
        ("bundle", &bundle["data"]["dependencies"]),
        ("handoff", &handoff["data"]["evidence"]["dependencies"]),
    ] {
        let text = answer.to_string();
        for literal in ["jane.roe", "example.com", "4111 1111", "VALUES", "5555555555554444"] {
            assert!(!text.contains(literal), "{name} holds {literal:?}: {text}");
        }
    }
    assert_eq!(h.count("SELECT count(*) FROM dependency_calls WHERE shape LIKE '%VALUES%' OR shape LIKE '%jane%' OR target LIKE '%jane%'").await, 0);
    assert_eq!(h.count("SELECT count(*) FROM dependency_calls WHERE system = 'postgresql' AND shape IS NULL AND target = 'users'").await, 1);
    // The event itself went through the ordinary scrubber at ingest like any attribute.
    let stored = h.event(&graph_event_of(&h, &id(&e), "postgresql INSERT users").await).await;
    let stored_shape = stored["raw"]["attributes"]["db.statement_shape"].as_str().unwrap();
    assert!(
        stored_shape.contains("[email]") && stored_shape.contains("[card]") && !stored_shape.contains("jane.roe") && !stored_shape.contains("4111"),
        "{stored_shape}"
    );
}

/// The event id of the span called `label` in the graph around `event`.
async fn graph_event_of(h: &Harness, event: &str, label: &str) -> String {
    let graph = h.get(&format!("/events/{event}/causal-graph")).await;
    let node = graph["data"]["graph"]["nodes"].as_array().unwrap().iter().find(|n| n["label"] == label).unwrap_or_else(|| panic!("{label}: {graph:#}")).clone();
    node["event_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn an_outgoing_request_a_cache_timeout_in_a_job_and_the_attempts_it_was_retried_in() {
    let h = start().await;
    let rt = Runtime::new("worker@1.4.0");

    // --- an error that IS the rejection of an outgoing request: it is recorded in that request's span ---
    let (t, handling, call) = (trace(200), sid(2000), sid(2001));
    let http_fp = fingerprint_of(&["http", "POST", "payments.example.com", "/v1/charges/:id"]);
    let request = rt.ev(
        10,
        json!({ "kind": "network", "name": "http.client", "trace_id": t, "span_id": call, "parent_span_id": handling, "duration_ms": 3000, "outcome": "timeout", "level": "warning",
                "attributes": { "method": "POST", "host": "payments.example.com", "route": "/v1/charges/:id", "status_code": 0, "error.type": "timeout",
                                "http.fingerprint": http_fp, "trace_propagated": false, "retry_count": 2 } }),
    );
    let charge_failed = rt.ev(3_020, with(error("ChargeFailed", "The operation was aborted due to timeout"), json!({ "trace_id": t, "span_id": call })));
    h.ingest(vec![rt.ev(0, span(&t, &handling, None, "server", "error", "POST /checkout")), request, charge_failed.clone()], rt.defaults()).await;

    // --- a job whose Redis read times out: attempt 2 of 3 fails, attempt 3 fails for good ---
    let queue = json!({ "queue_namespace": "bull:mail", "job_id": "welcome-17", "job_name": "send", "execution_id": "ex1abcdefghijklmnopabcdefghijklmnop", "max_attempts": 3,
                        "backoff_delay_ms": 1000, "backoff_type": "exponential" });
    let mut job_errors = Vec::new();
    let mut batch = Vec::new();
    for (n, attempt) in [(0u64, 2), (1, 3)] {
        let (jt, job, cache) = (trace(300 + n), sid(3000 + n * 10), sid(3001 + n * 10));
        let mut attrs = queue.clone();
        attrs["attempt"] = json!(attempt);
        if attempt == 3 {
            attrs["stalled_count"] = json!(1);
        }
        let mut consumer = span(&jt, &job, None, "consumer", "error", "bullmq.mail.process");
        consumer["attributes"] = attrs.clone();
        let mut get = redis(&jt, &cache, &job, true, 150.0);
        // Everything emitted while a processor runs carries the job's attributes.
        for (k, v) in attrs.as_object().unwrap() {
            get["attributes"][k] = v.clone();
        }
        let mut e = with(error("MailJobFailed", "template cache unavailable"), json!({ "trace_id": jt, "span_id": job }));
        e["attributes"] = attrs.clone();
        let e = rt.ev(1_000 + n as i64 * 2_000 + 200, e);
        batch.extend([rt.ev(1_000 + n as i64 * 2_000, consumer), rt.ev(1_010 + n as i64 * 2_000, get), e.clone()]);
        if attempt == 3 {
            // The integration's own statement that the job is finished, naming the error by its capture id.
            let mut done = attrs.clone();
            done["capture_id"] = e["exception"]["capture_id"].clone();
            batch.push(
                rt.ev(5_500, json!({ "kind": "domain", "name": "bullmq.job.retries_exhausted", "level": "error", "outcome": "error", "attributes": done })),
            );
        }
        job_errors.push(e);
    }
    h.ingest(batch, rt.defaults()).await;
    drain_all(&h).await;

    // The request: on the causal path at the error's own span, strength proven, class timeout.
    let charge_issue = issue_of(&h, &id(&charge_failed)).await;
    let deps = h.get(&format!("/issues/{charge_issue}/dependencies")).await;
    let c = &deps["data"]["on_causal_path"][0];
    assert_eq!(deps["data"]["status"], "on_causal_path", "{deps:#}");
    assert_eq!(
        (c["system"].as_str(), c["operation"].as_str(), c["target"].as_str(), c["shape"].as_str(), c["error_class"].as_str()),
        (Some("http"), Some("POST"), Some("payments.example.com /v1/charges/:id"), Some("POST payments.example.com/v1/charges/:id"), Some("timeout"))
    );
    assert_eq!((c["ref"].as_str(), c["strength"]["proven"].as_i64()), (Some(format!("dep:{http_fp}").as_str()), Some(1)));
    assert!(deps["data"]["queue"].is_null(), "not a job: no queue block");
    let event = h.event(&id(&charge_failed)).await;
    assert_eq!((event["dependencies"]["on_causal_path"][0]["rule"].as_str(), event["dependencies"]["job_attempt"].is_null()), (Some("span_id"), true));

    // The job: the cache timeout is the proven cause of both attempts' errors, and the attempts are told apart.
    let job_issue = issue_of(&h, &id(&job_errors[0])).await;
    assert_eq!(job_issue, issue_of(&h, &id(&job_errors[1])).await);
    let deps = h.get(&format!("/issues/{job_issue}/dependencies")).await;
    let c = &deps["data"]["on_causal_path"][0];
    assert_eq!(
        (c["shape"].as_str(), c["error_class"].as_str(), c["occurrences"].as_i64(), c["of_examined"].as_i64()),
        (Some("GET cart:*"), Some("timeout"), Some(2), Some(2))
    );
    assert_eq!(c["strength"], json!({ "proven": 2, "inferred_only": 0 }));
    let attempts = deps["data"]["queue"]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 1, "{deps:#}");
    let a = &attempts[0];
    assert_eq!(
        (
            a["queue_namespace"].as_str(),
            a["occurrences"].as_i64(),
            a["first_attempts"].as_i64(),
            a["retry_attempts"].as_i64(),
            a["exhausted"].as_i64(),
            a["will_retry"].as_i64()
        ),
        (Some("bull:mail"), Some(2), Some(0), Some(2), Some(1), Some(1))
    );
    assert_eq!((a["max_attempt_seen"].as_i64(), a["max_attempts"].as_i64(), a["after_a_stall"].as_i64()), (Some(3), Some(3), Some(1)));
    assert_eq!(a["backoff"], json!({ "type": "exponential", "delay_ms": 1000 }));
    let mut basis: Vec<&str> = a["outcome_basis"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    basis.sort();
    assert_eq!(basis, ["attempts_estimate", "retries_exhausted_event"]);
    // Per occurrence: the retried attempt and the final one.
    let retried = h.event(&id(&job_errors[0])).await["dependencies"]["job_attempt"].clone();
    assert_eq!(
        (retried["attempt"].as_i64(), retried["outcome"].as_str(), retried["outcome_basis"].as_str()),
        (Some(2), Some("will_retry"), Some("attempts_estimate"))
    );
    let last = h.event(&id(&job_errors[1])).await["dependencies"]["job_attempt"].clone();
    assert_eq!(
        (last["attempt"].as_i64(), last["outcome"].as_str(), last["outcome_basis"].as_str(), last["stalled_count"].as_i64()),
        (Some(3), Some("exhausted"), Some("retries_exhausted_event"), Some(1))
    );
    // One attempt's failure is still not drawn as the cause of the next one's (ADR 0011).
    let other_error = id(&job_errors[0]);
    let graph = h.get(&format!("/events/{}/causal-graph", id(&job_errors[1]))).await;
    assert!(graph["data"]["summary"]["root_candidates"].as_array().unwrap().iter().all(|r| r["event_id"].as_str() != Some(other_error.as_str())), "{graph:#}");
}

#[tokio::test]
async fn dependency_context_is_tenant_scoped_and_goes_with_the_errors_it_describes() {
    let h = start().await;
    let rt = Runtime::new("api@2.0.0");
    let fp = offers_fingerprint();
    h.ingest(vec![stats(&rt, "postgresql", &fp, 2, 100, 0)], rt.defaults()).await;
    let errors = ten_failing_requests(&h, &rt).await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    // Tenant B sends statistics for the SAME fingerprint (a hash of a statement shape is not a secret).
    let theirs = Runtime::new("b@1.0.0");
    let (status, body) = h.ingest_as(&b.ingest_key, vec![stats(&theirs, "postgresql", &fp, 14, 7_000, 7_000)], theirs.defaults()).await;
    assert_eq!(status, 200, "{body}");
    drain_all(&h).await;
    let issue = issue_of(&h, &id(&errors[0])).await;

    for path in [format!("/api/v1/projects/other/issues/{issue}/dependencies"), format!("/api/v1/projects/app/issues/{issue}/dependencies")] {
        let (status, body) = h.get_as(&b.read_key, &path).await;
        assert!(status == 404 || status == 403, "{path}: {status} {body}");
        assert!(!body.to_string().contains("offers"));
    }
    // A's baseline is A's 100 calls: B's 7,000 slow failing ones are not in it.
    let deps = h.get(&format!("/issues/{issue}/dependencies")).await;
    let baseline = &deps["data"]["on_causal_path"][0]["baseline"];
    assert_eq!((baseline["calls"].as_i64(), baseline["errors"].as_i64()), (Some(100), Some(0)));
    assert_eq!(h.count("SELECT count(*) FROM dependency_rollups").await, 1, "row level security: A sees its own row only");

    // A malformed statistics event is accepted as an event and adds nothing to the baseline.
    let junk = rt.ev(0, json!({ "kind": "health", "name": "argus.dependency.stats",
                                 "attributes": { "entries": [{ "f": fp, "s": "postgresql", "n": 5, "e": 0, "b": [5] }, { "f": "nope", "s": "postgresql", "n": 1, "e": 0, "b": [1,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0] }] } }));
    h.ingest(vec![junk], rt.defaults()).await;
    drain_all(&h).await;
    assert_eq!(h.count("SELECT sum(calls)::bigint FROM dependency_rollups").await, 100);

    // Retention: the examination rows go when the errors go, the baseline with the timeline.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let removed = store::delete_before(&mut tx, Utc::now() + Duration::hours(1), Utc::now() + Duration::days(2)).await.unwrap();
    tx.commit().await.unwrap();
    assert!(removed >= 9 + 10 + 10 + 1 + 2, "{removed}");
    for table in ["dependency_occurrences", "dependency_examinations", "dependency_rollups", "dependency_calls"] {
        let sql: &'static str = Box::leak(format!("SELECT count(*) FROM {table}").into_boxed_str());
        assert_eq!(h.count(sql).await, 0, "{table}");
    }
    let after = h.get(&format!("/issues/{issue}/dependencies")).await;
    assert_eq!((after["data"]["status"].as_str(), after["data"]["on_causal_path"].as_array().unwrap().len()), (Some("not_examined"), 0));
}

/// A browser session whose request reaches the backend, where a statement times out: the same
/// facts read by the dependency context, the coverage model (ADR 0014) and the reproduction recipe.
#[tokio::test]
async fn a_browser_error_behind_a_backend_statement_timeout_coverage_and_the_recipe_agree() {
    let h = start().await;
    let api = Runtime::new("api@2.0.0");
    let browser = Runtime::new("web@5.0.0");
    let session = Uuid::now_v7();
    let (t, req, handling, q) = (trace(500), sid(5000), sid(5001), sid(5002));
    let web = |mut v: Value| {
        v["session_id"] = json!(session);
        v
    };
    let navigation = browser.ev(0, web(json!({ "kind": "navigation", "name": "navigation", "attributes": { "to": "/offers/new" } })));
    let request = browser.ev(
        1_000,
        web(json!({ "kind": "network", "name": "http.client", "trace_id": t, "span_id": req, "duration_ms": 5100, "outcome": "error",
                    "attributes": { "method": "POST", "host": "app.example.com", "route": "/api/offers", "status_code": 500 } })),
    );
    // The browser SDK stamps the error with the request it came from (ADR 0011, addendum 1).
    let ui = browser.ev(6_200, web(with(error("OfferFormFailed", "The offer could not be submitted"), json!({ "trace_id": t, "span_id": req }))));
    let mut browser_defaults = browser.defaults();
    browser_defaults["platform"] = json!("web");
    h.ingest(vec![navigation, request, ui.clone()], browser_defaults).await;
    let server_error =
        api.ev(6_050, with(error("OfferLoadFailed", "could not load the offer"), json!({ "trace_id": t, "span_id": handling, "parent_span_id": req })));
    h.ingest(
        vec![
            api.ev(1_010, span(&t, &handling, Some(&req), "server", "error", "POST /api/offers")),
            api.ev(1_020, query(&t, &q, &handling, Some(("57014", "timeout")), 5003.0)),
            server_error.clone(),
        ],
        api.defaults(),
    )
    .await;
    drain_all(&h).await;
    let fp = offers_fingerprint();
    let issue = issue_of(&h, &id(&ui)).await;

    // The dependency context of the BROWSER issue reaches across runtimes: the statement is on
    // its causal path, three proven hops up (query → handling → request → the error in it).
    let deps = h.get(&format!("/issues/{issue}/dependencies")).await;
    let c = &deps["data"]["on_causal_path"][0];
    assert_eq!(deps["data"]["status"], "on_causal_path", "{deps:#}");
    assert_eq!(
        (c["ref"].as_str(), c["error_class"].as_str(), c["strength"]["proven"].as_i64()),
        (Some(format!("dep:{fp}").as_str()), Some("57014 query_canceled"), Some(1))
    );

    // Coverage reuses the causal graph, so it agrees with it: the request HAS its backend
    // handling, and the failed statement below that handling is not a missing one.
    let coverage = h.get(&format!("/issues/{issue}/coverage")).await;
    let linkage = &coverage["data"]["dimensions"]["backend_linkage"];
    assert_eq!(linkage["status"], "complete", "{linkage:#}");
    assert_eq!(linkage["gaps"], json!([]), "{linkage:#}");
    let causal_gaps = linkage["evidence"]["causal_gaps"].as_array().cloned().unwrap_or_default();
    assert!(causal_gaps.iter().all(|g| g["kind"] != "no_backend_handling" && g["kind"] != "request_not_propagated"), "{causal_gaps:?}");
    assert_eq!(
        (linkage["evidence"]["requests"]["with_trace_context"].as_u64(), linkage["evidence"]["requests"]["with_backend_handling"].as_u64()),
        (Some(1), Some(1))
    );
    // …for the server's own issue too: nothing about its query reads as an unanswered request.
    let server_issue = issue_of(&h, &id(&server_error)).await;
    let server_coverage = h.get(&format!("/issues/{server_issue}/coverage")).await;
    let server_linkage = &server_coverage["data"]["dimensions"]["backend_linkage"];
    assert_eq!(
        (server_linkage["status"].as_str(), server_linkage["gaps"].clone(), server_linkage["evidence"]["causal_gaps"].clone()),
        (Some("complete"), json!([]), json!([])),
        "{server_linkage:#}"
    );
    // The proven hop from the statement to the error is what coverage shows for the chain.
    assert_eq!(
        (server_linkage["evidence"]["hops"][0]["rule"].as_str(), server_linkage["evidence"]["hops"][0]["strength"].as_str()),
        (Some("span_parentage"), Some("proven"))
    );
    // A `dep:` reference rests on backend linkage, as the answer's own map says.
    assert_eq!(coverage["data"]["depends"]["by_reference_kind"]["dep:"], json!(["backend_linkage"]));

    // The recipe of the browser issue names the backend's failed statement as part of the observed failure.
    let recipe = h.get(&format!("/issues/{issue}/repro")).await;
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol/repro-v1.schema.json");
    let repro_schema: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(schema::violations(&repro_schema, &recipe["data"]), Vec::<String>::new());
    let failure = &recipe["data"]["failure"];
    assert_eq!(
        failure["dependency_calls"],
        json!([{ "ref": format!("dep:{fp}"), "system": "postgresql", "operation": "SELECT", "target": "offers", "shape": OFFERS_SHAPE,
                 "error_class": "57014 query_canceled", "link": "proven" }]),
        "{failure:#}"
    );
    assert!(recipe["data"]["evidence_refs"].as_array().unwrap().contains(&json!(format!("dep:{fp}"))));
    assert!(recipe["data"]["test_skeleton"]["text"].as_str().unwrap().contains("// Behind it, on the server: a failed postgresql call (57014 query_canceled)"));
    // A recipe of an issue without any such call says so with an empty list.
    assert_eq!(h.get(&format!("/sessions/{session}/repro")).await["data"]["failure"]["dependency_calls"].as_array().map(Vec::len), Some(1));
}

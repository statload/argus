//! Causal graph (P3 F1, docs/adr/0011) end to end: real ingest from several "runtimes" with
//! their own clocks, the real worker (grouping + the `link_causal` examination), real Postgres
//! under row level security, the HTTP read paths, the bundle, the handoff and the triage tool.

use argus_e2e::{Harness, schema};
use argus_server::ServerConfig;
use argus_server::triage::fake::{self, FakeProvider};
use argus_server::triage::{Availability, PriceTable, TriageRuntime};
use argus_storage_postgres::causal as store;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
use argus_worker::WorkerConfig;
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::cell::Cell;
use std::path::Path;
use uuid::Uuid;

fn config() -> ServerConfig {
    ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }
}

async fn start() -> Harness {
    Harness::start_with(config()).await
}

/// One runtime as an SDK would report it: its own id, release, sequence counter — and its own
/// clock, `clock_ms` away from the others.
struct Runtime {
    id: Uuid,
    platform: &'static str,
    release: &'static str,
    clock_ms: i64,
    base: DateTime<Utc>,
    seq: Cell<i64>,
}

impl Runtime {
    fn new(platform: &'static str, release: &'static str, clock_ms: i64, base: DateTime<Utc>) -> Runtime {
        Runtime { id: Uuid::now_v7(), platform, release, clock_ms, base, seq: Cell::new(0) }
    }

    /// Stamps an event as this runtime would: id, its clock, its sequence.
    fn ev(&self, ms: i64, mut body: Value) -> Value {
        self.seq.set(self.seq.get() + 1);
        body["event_id"] = json!(Uuid::now_v7());
        body["occurred_at"] = json!((self.base + Duration::milliseconds(ms + self.clock_ms)).to_rfc3339_opts(SecondsFormat::Millis, true));
        body["runtime_id"] = json!(self.id);
        body["sequence"] = json!(self.seq.get());
        body
    }

    fn defaults(&self) -> Value {
        json!({ "release": self.release, "environment": "production", "platform": self.platform })
    }
}

fn base() -> DateTime<Utc> {
    Utc::now() - Duration::seconds(120)
}

fn trace(n: u64) -> String {
    format!("{:032x}", 0xabc0_0000_u64 + n)
}

fn sid(n: u64) -> String {
    format!("{:016x}", 0x5000_u64 + n)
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

/// A browser `http.client` event that sent `traceparent`: it is span `span` of `trace`.
fn request(trace: &str, span: &str, status: i64) -> Value {
    json!({ "kind": "network", "name": "http.client", "trace_id": trace, "span_id": span, "duration_ms": 140,
            "outcome": if status >= 400 || status == 0 { "error" } else { "ok" },
            "attributes": { "method": "POST", "host": "app.example.com", "route": "/api/pay", "status_code": status } })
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

/// An error whose issue is chosen by `ty` (application fingerprint, so grouping is not at stake here).
fn error(ty: &str, message: &str) -> Value {
    json!({ "kind": "error", "fingerprint": [ty],
            "exception": { "handled": false, "capture_id": Uuid::now_v7(), "values": [{ "type": ty, "message": message,
                "stack": { "format": "js", "frames": [{ "function": "run", "file": format!("app:///src/{}.ts", ty.to_lowercase()), "line": 7, "column": 3 }] } }] } })
}

/// Runs the worker until nothing is left: one `drain` is bounded, a large ingest needs several.
async fn drain_all(h: &Harness) -> usize {
    let mut completed = 0;
    loop {
        let outcome = h.drain().await;
        if outcome == Default::default() {
            return completed;
        }
        completed += outcome.completed;
    }
}

async fn graph_of_event(h: &Harness, event: &str) -> Value {
    h.get(&format!("/events/{event}/causal-graph")).await
}

async fn issue_of(h: &Harness, event: &str) -> String {
    h.event(event).await["issue_id"].as_str().unwrap_or_else(|| panic!("event {event} has no issue")).to_string()
}

fn edges<'a>(graph: &'a Value, kind: &str) -> Vec<&'a Value> {
    graph["data"]["graph"]["edges"].as_array().unwrap().iter().filter(|e| e["kind"] == kind).collect()
}

fn warned(envelope: &Value, needle: &str) -> bool {
    envelope["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains(needle))
}

fn gap_kinds(graph: &Value) -> Vec<String> {
    let mut kinds: Vec<String> = graph["data"]["graph"]["gaps"].as_array().unwrap().iter().map(|g| g["kind"].as_str().unwrap().to_string()).collect();
    kinds.sort();
    kinds.dedup();
    kinds
}

/// Browser → API → payments, an error in each, in one trace. Returns the three error events.
struct Chain {
    ui: Value,
    api: Value,
    payments: Value,
    trace: String,
}

async fn three_runtime_failure(h: &Harness, session: Uuid, api_clock: i64, payments_clock: i64) -> Chain {
    let at = base();
    let browser = Runtime::new("web", "web@2.0.0", 0, at);
    let api = Runtime::new("node", "api@7.1.0", api_clock, at);
    let payments = Runtime::new("node", "payments@3.4.0", payments_clock, at);
    let (t, n1, s1, d1, p1) = (trace(1), sid(1), sid(2), sid(3), sid(4));

    let n = browser.ev(1_000, with(request(&t, &n1, 500), json!({ "session_id": session })));
    // The app reports the failed call with the ids of the request it belongs to.
    let ui =
        browser.ev(1_150, with(error("CheckoutFailed", "The payment could not be completed"), json!({ "session_id": session, "trace_id": t, "span_id": n1 })));
    let call = api.ev(1_020, span(&t, &d1, Some(&s1), "client", "error", "POST payments /charge"));
    let api_err = api.ev(1_080, with(error("PaymentError", "payments answered 504"), json!({ "trace_id": t, "span_id": s1, "parent_span_id": n1 })));
    let handling = api.ev(1_010, span(&t, &s1, Some(&n1), "server", "error", "POST /api/pay"));
    let pay_err = payments
        .ev(1_040, with(error("CardVaultTimeout", "card vault did not answer in 3000 ms"), json!({ "trace_id": t, "span_id": p1, "parent_span_id": d1 })));
    let pay_handling = payments.ev(1_030, span(&t, &p1, Some(&d1), "server", "error", "POST /charge"));

    // Three SDKs, three batches, in an order that is not the causal one.
    h.ingest(vec![n, ui.clone()], browser.defaults()).await;
    h.ingest(vec![pay_err.clone(), pay_handling], payments.defaults()).await;
    h.ingest(vec![call, api_err.clone(), handling], api.defaults()).await;
    h.drain().await;
    Chain { ui, api: api_err, payments: pay_err, trace: t }
}

#[tokio::test]
async fn a_browser_error_is_traced_through_the_backend_to_the_failing_dependency_whatever_the_clocks_say() {
    let h = start().await;
    let session = Uuid::now_v7();
    // The API's clock is five minutes behind the browser's, the payments service's ninety minutes ahead.
    let c = three_runtime_failure(&h, session, -300_000, 5_400_000).await;
    let (ui, api, payments) = (id(&c.ui), id(&c.api), id(&c.payments));

    // By timestamps the order would be API → browser → payments. That is what the timeline shows…
    let stamp = |e: &Value| e["occurred_at"].as_str().unwrap().parse::<DateTime<Utc>>().unwrap();
    assert!(stamp(&c.api) < stamp(&c.ui) && stamp(&c.ui) < stamp(&c.payments));

    // …and this is what the identifiers prove.
    let g = graph_of_event(&h, &ui).await;
    let summary = &g["data"]["summary"];
    assert_eq!(summary["status"], "upstream_cause_proven", "{g:#}");
    let roots = summary["root_candidates"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(
        (roots[0]["event_id"].as_str(), roots[0]["strength"].as_str(), roots[0]["is_focus"].as_bool()),
        (Some(payments.as_str()), Some("proven"), Some(false))
    );
    assert_eq!(roots[0]["issue"]["id"].as_str().unwrap(), issue_of(&h, &payments).await);
    assert!(roots[0]["issue"]["title"].as_str().unwrap().contains("CardVaultTimeout"));
    assert_eq!((roots[0]["distance"].as_u64(), roots[0]["edges"].as_array().unwrap().len()), (Some(3), 3));

    // Per hop: three proven caused_failure edges, then why the chain ends at the payments error.
    let chain = g["coverage"]["hops"]["causal_chain"].as_array().unwrap();
    assert_eq!(chain.len(), 4);
    assert!(chain[..3].iter().all(|hop| hop["kind"] == "caused_failure" && hop["strength"] == "proven" && hop["rule"] == "span_parentage"), "{chain:?}");
    assert_eq!(chain[3]["status"], "chain_ends");
    assert!(chain[3]["reason"].as_str().unwrap().contains("earliest failure in the evidence"));

    // The two hops between runtimes are `triggered`, proven by trace parentage.
    let triggered = edges(&g, "triggered");
    assert_eq!(triggered.len(), 2);
    assert!(triggered.iter().all(|e| e["rule"] == "trace_parent" && e["strength"] == "proven" && e["basis"]["trace_id"] == json!(c.trace)));
    // Clock skew is reported on exactly those two links, and changed nothing.
    assert_eq!(gap_kinds(&g), ["clock_skew"]);
    assert!(triggered.iter().all(|e| e["basis"]["order_basis"] == "link" && e["basis"]["clock_skew_ms"].as_i64().unwrap().abs() > 250_000), "{triggered:?}");
    assert!(warned(&g, "order is taken from the trace link, not from the timestamps"));
    assert!(warned(&g, "Order between runtimes comes from links"));
    assert!(edges(&g, "preceded").is_empty());
    assert_eq!(g["coverage"]["graph"]["edges_by_strength"]["correlation_only"], Value::Null);

    // Every edge is citable, names a rule of the table, and its evidence resolves to stored events.
    let rules: Vec<&str> = g["data"]["rules"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect();
    let refs = g["evidence_refs"].as_array().unwrap();
    for e in g["data"]["graph"]["edges"].as_array().unwrap() {
        assert!(rules.contains(&e["rule"].as_str().unwrap()));
        assert!(refs.contains(&e["ref"]), "{} is not citable", e["ref"]);
        for r in e["evidence_refs"].as_array().unwrap() {
            match r.as_str().unwrap().split_once(':').unwrap() {
                ("event", event) => assert_eq!(h.event(event).await["event_id"], event),
                ("trace", t) => assert_eq!(t, c.trace),
                ("session", s) => assert_eq!(s, session.to_string()),
                ("release", name) => assert!(["web@2.0.0", "api@7.1.0", "payments@3.4.0"].contains(&name)),
                other => panic!("unexpected evidence ref {other:?}"),
            }
        }
    }

    // Read from the other end: the payments error's consequences, nearest first, direction intact.
    let down = graph_of_event(&h, &payments).await;
    assert_eq!(down["data"]["summary"]["status"], "no_upstream_cause_in_evidence");
    assert_eq!(down["data"]["summary"]["root_candidates"][0]["is_focus"], true);
    let consequences: Vec<&str> = down["data"]["summary"]["consequences"].as_array().unwrap().iter().filter_map(|c| c["event_id"].as_str()).collect();
    assert_eq!(consequences[consequences.len() - 2..], [api.as_str(), ui.as_str()], "{consequences:?}");
    assert!(down["data"]["summary"]["consequences"].as_array().unwrap().iter().all(|c| c["strength"] == "proven"));
    let origin: Vec<&str> = down["data"]["summary"]["origin"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect();
    assert_eq!(origin, ["triggered", "triggered"], "payments handling ← API call ← browser request");

    // The issue view: same reading, plus what the worker stored about the issue's occurrences.
    let ui_issue = issue_of(&h, &ui).await;
    let api_issue = issue_of(&h, &api).await;
    let ig = h.get(&format!("/issues/{ui_issue}/causal-graph")).await;
    assert_eq!(ig["data"]["summary"]["root_candidates"][0]["event_id"], json!(payments));
    let links = &ig["data"]["issue_links"];
    assert_eq!(links["examined"], 1);
    let follows = links["consequence_of"].as_array().unwrap();
    assert_eq!(follows.len(), 1, "the direct cause; the payments issue is the API issue's cause: {links}");
    assert_eq!(
        (follows[0]["issue_id"].as_str(), follows[0]["occurrences"].as_i64(), follows[0]["proven"].as_i64(), follows[0]["of_examined"].as_i64()),
        (Some(api_issue.as_str()), Some(1), Some(1), Some(1))
    );
    assert_eq!(follows[0]["rules"], json!(["span_parentage"]));
    assert_eq!(follows[0]["usually"], false, "one occurrence is not a pattern");
    assert_eq!(ig["coverage"]["issue_links"]["counts"], "lower_bound");
    let api_links = h.get(&format!("/issues/{api_issue}/causal-graph")).await["data"]["issue_links"].clone();
    assert_eq!(api_links["cause_of"][0]["issue_id"], json!(ui_issue));
    assert_eq!(api_links["consequence_of"][0]["issue_id"].as_str().unwrap(), issue_of(&h, &payments).await);
    // Through a failed span that is not an error report: one unit in between.
    assert_eq!(h.count("SELECT count(*) FROM causal_links WHERE strength = 'proven' AND rule = 'span_parentage'").await, 2);
    assert_eq!(h.count("SELECT max(distance)::bigint FROM causal_links").await, 1);

    // The bundle and the handoff carry the summary, labelled by strength, with citable edges.
    let bundle = h.get(&format!("/issues/{ui_issue}/bundle")).await;
    let causal = &bundle["data"]["causal"];
    assert_eq!((causal["status"].as_str(), causal["root_candidates"][0]["strength"].as_str()), (Some("upstream_cause_proven"), Some("proven")));
    assert_eq!(causal["across_occurrences"]["consequence_of"][0]["issue_id"], json!(api_issue));
    let edge_ref = causal["root_candidates"][0]["edges"][0].as_str().unwrap();
    assert!(edge_ref.starts_with("edge:") && bundle["evidence_refs"].as_array().unwrap().contains(&json!(edge_ref)));
    assert!(g["data"]["graph"]["edges"].as_array().unwrap().iter().any(|e| e["ref"] == edge_ref), "the bundle's edge ref resolves in the graph");

    let handoff = h.get(&format!("/issues/{ui_issue}/handoff")).await["data"].clone();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol/handoff-v1.schema.json");
    let handoff_schema: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(schema::violations(&handoff_schema, &handoff), Vec::<String>::new());
    let hc = &handoff["evidence"]["causal"];
    assert_eq!(
        (hc["status"].as_str(), hc["root_candidates"][0]["strength"].as_str(), hc["root_candidates"][0]["is_this_failure"].as_bool()),
        (Some("upstream_cause_proven"), Some("proven"), Some(false))
    );
    assert_eq!(hc["root_candidates"][0]["evidence_ref"], json!(format!("event:{payments}")));
    assert!(handoff["evidence_refs"].as_array().unwrap().contains(&json!(edge_ref)));
    assert!(handoff["untrusted"]["fields"].as_array().unwrap().contains(&json!("evidence.causal.root_candidates[].label")));
    let res = h.http.get(h.url(&format!("/api/v1/projects/app/issues/{ui_issue}/handoff?format=markdown"))).bearer_auth(&h.a.read_key).send().await.unwrap();
    let markdown = res.text().await.unwrap();
    assert!(markdown.contains("## Cause and effect — upstream_cause_proven"), "{markdown}");
    assert!(markdown.contains("- Root candidate [proven]: `CardVaultTimeout: card vault did not answer in 3000 ms`"));
}

#[tokio::test]
async fn a_job_enqueued_by_a_request_fails_later_and_keeps_its_own_cause() {
    let h = start().await;
    let at = base();
    let api = Runtime::new("node", "api@7.1.0", 0, at);
    let worker = Runtime::new("node", "worker@1.9.0", 2_000, at);
    let (t, s1, j1, j2) = (trace(2), sid(10), sid(11), sid(12));
    let job = |attempt: i64| json!({ "queue_namespace": "bull:mail", "job_id": "42", "job_name": "send", "execution_id": "42@1763028000001", "attempt": attempt, "max_attempts": 2 });

    // The request that enqueued the job succeeded; the job failed twice afterwards.
    let handling = api.ev(0, span(&t, &s1, None, "server", "ok", "POST /api/invite"));
    let attempt = |ms: i64, span_id: &str, n: i64| {
        worker.ev(ms, with(span(&t, span_id, Some(&s1), "consumer", "error", "bullmq.mail.process"), json!({ "attributes": job(n) })))
    };
    let failure = |ms: i64, span_id: &str, n: i64| {
        let mut e = with(
            error("SmtpTimeout", "smtp relay timed out"),
            json!({ "name": "bullmq.job.attempt_failed", "trace_id": t, "span_id": span_id, "parent_span_id": s1 }),
        );
        e["attributes"] = job(n);
        e["exception"]["mechanism"] = json!("bullmq");
        worker.ev(ms, e)
    };
    let (e1, a1) = (failure(5_100, &j1, 1), attempt(5_000, &j1, 1));
    let (e2, a2) = (failure(35_100, &j2, 2), attempt(35_000, &j2, 2));
    // The worker's `failed` listener runs outside the job's context: no trace ids, only the capture id.
    let exhausted = worker.ev(
        35_200,
        json!({ "kind": "domain", "name": "bullmq.job.retries_exhausted", "level": "error", "outcome": "error",
        "attributes": with(job(2), json!({ "capture_id": e2["exception"]["capture_id"], "final_state_source": "finished_on" })) }),
    );
    h.ingest(vec![handling], api.defaults()).await;
    h.ingest(vec![e1.clone(), a1, e2.clone(), a2, exhausted.clone()], worker.defaults()).await;
    h.drain().await;

    let g = graph_of_event(&h, &id(&e2)).await;
    // Provenance is proven and carries the attempt's identity…
    let enqueued = edges(&g, "enqueued");
    assert_eq!(enqueued.len(), 2);
    assert!(enqueued.iter().all(|e| e["rule"] == "job_trace_parent" && e["strength"] == "proven" && e["basis"]["job"]["execution_id"] == "42@1763028000001"));
    let mut attempts: Vec<i64> = enqueued.iter().map(|e| e["basis"]["job"]["attempt"].as_i64().unwrap()).collect();
    attempts.sort();
    assert_eq!(attempts, [1, 2]);
    let retried = edges(&g, "retried");
    assert_eq!((retried.len(), retried[0]["rule"].as_str(), retried[0]["basis"]["next_attempt"].as_i64()), (1, Some("job_attempt_identity"), Some(2)));
    let origin = g["data"]["summary"]["origin"].as_array().unwrap();
    assert_eq!(
        (origin.len(), origin[0]["kind"].as_str(), origin[0]["strength"].as_str(), origin[0]["from"].as_str()),
        (1, Some("enqueued"), Some("proven"), Some("POST /api/invite"))
    );

    // …but it is not a cause: the job's failure is its own root, and nothing travels back to the request.
    assert!(edges(&g, "caused_failure").is_empty(), "{:?}", edges(&g, "caused_failure"));
    let summary = &g["data"]["summary"];
    assert_eq!(summary["status"], "no_upstream_cause_in_evidence");
    assert_eq!(summary["root_candidates"][0]["is_focus"], true);
    // The first attempt is the same job failing before, not a cause of the second.
    let other = summary["also_happened_unproven"].as_array().unwrap();
    assert_eq!(other.len(), 1);
    assert_eq!((other[0]["event_id"].as_str(), other[0]["relation"].as_str()), (Some(id(&e1).as_str()), Some("another_attempt_of_the_same_job")));
    // "Retries exhausted" is tied to the error by its capture id (found through the capture index).
    let same = edges(&g, "same_error_observed");
    assert_eq!((same.len(), same[0]["rule"].as_str(), same[0]["strength"].as_str()), (1, Some("capture_id_reference"), Some("proven")));
    assert_eq!(summary["consequences"][0]["label"], "bullmq.job.retries_exhausted");
    // Two occurrences of one issue: examined, and no cross-issue link invented.
    assert_eq!(h.count("SELECT count(*) FROM causal_occurrences").await, 2);
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 0);

    // The attempts above carry the execution id of published SDKs before 0.6.0-rc.2 (`@getargus/node`
    // up to 0.3.0: `<job id>@<timestamp ms>`)
    // in a case where it survived the scrubber: such data keeps linking, as asserted.
    //
    // The trap in that format: the id ends in a 13-digit timestamp, and one in ten of those
    // passes the card checksum, so the scrubber redacts it at ingest. Such an attempt keeps its
    // proven `enqueued` edge but is not claimed to be a retry of anything. Still reported for
    // stored data and for SDKs that have not been upgraded.
    let (t2, s2) = (trace(22), sid(20));
    let redacted_job = json!({ "queue_namespace": "bull:mail", "job_id": "43", "job_name": "send", "execution_id": "43@1763028000000", "max_attempts": 2 });
    let attempts: Vec<Value> = (1..=2)
        .map(|n| {
            worker.ev(
                60_000 * n,
                with(
                    span(&t2, &sid(20 + n as u64), Some(&s2), "consumer", "error", "bullmq.mail.process"),
                    json!({ "attributes": with(redacted_job.clone(), json!({ "attempt": n })) }),
                ),
            )
        })
        .collect();
    h.ingest(vec![api.ev(50_000, span(&t2, &s2, None, "server", "ok", "POST /api/invite"))], api.defaults()).await;
    h.ingest(attempts.clone(), worker.defaults()).await;
    h.drain().await;
    let g = graph_of_event(&h, &id(&attempts[1])).await;
    assert_eq!(h.event(&id(&attempts[1])).await["raw"]["attributes"]["execution_id"], "43@[card]");
    assert_eq!((edges(&g, "enqueued").len(), edges(&g, "retried").len()), (2, 0));
    assert!(edges(&g, "enqueued").iter().all(|e| e["strength"] == "proven" && e["basis"]["job"].is_null()));
    assert!(gap_kinds(&g).contains(&"job_identity_redacted".to_string()) && warned(&g, "was redacted at ingest"));

    // Current SDKs send an opaque execution id (wire-v1 §10.1). The same unlucky creation time,
    // and a job id that IS that timestamp: the scrubber redacts the job id — it is application
    // text — and the execution keeps its identity through real ingest.
    let (t3, s3) = (trace(23), sid(30));
    let execution = format!("ex1{}", "kfbdaplo".repeat(4));
    let current_job = json!({ "queue_namespace": "bull:mail", "job_id": "1763028000000", "job_name": "send", "execution_id": execution, "max_attempts": 2 });
    let attempts: Vec<Value> = (1..=2)
        .map(|n| {
            worker.ev(
                80_000 * n,
                with(
                    span(&t3, &sid(30 + n as u64), Some(&s3), "consumer", "error", "bullmq.mail.process"),
                    json!({ "attributes": with(current_job.clone(), json!({ "attempt": n })) }),
                ),
            )
        })
        .collect();
    h.ingest(vec![api.ev(70_000, span(&t3, &s3, None, "server", "ok", "POST /api/invite"))], api.defaults()).await;
    h.ingest(attempts.clone(), worker.defaults()).await;
    h.drain().await;
    let stored = h.event(&id(&attempts[1])).await["raw"]["attributes"].clone();
    assert_eq!((stored["job_id"].as_str(), stored["execution_id"].as_str()), (Some("[card]"), Some(execution.as_str())));
    let g = graph_of_event(&h, &id(&attempts[1])).await;
    assert!(!gap_kinds(&g).contains(&"job_identity_redacted".to_string()), "{:?}", gap_kinds(&g));
    let retried = edges(&g, "retried");
    assert_eq!(retried.len(), 1, "{g:#}");
    assert_eq!(
        (retried[0]["rule"].as_str(), retried[0]["strength"].as_str(), retried[0]["basis"]["execution_id"].as_str()),
        (Some("job_attempt_identity"), Some("proven"), Some(execution.as_str()))
    );
    assert!(edges(&g, "enqueued").iter().all(|e| e["strength"] == "proven" && e["basis"]["job"]["execution_id"] == json!(execution)));
}

/// What the browser SDK sends since it stamps an error with the request it came from (ADR 0011
/// addendum 1; asserted on the SDK side in `packages/sdk-browser/test/request-link.test.ts`, and
/// against real Chrome by `scripts/p1-real-e2e.sh`): the unhandled rejection of a failed tRPC
/// call carries the trace and span id of that call's `http.client` event and no parent — the
/// application passes nothing. A request the SDK did not propagate is a span too, marked so.
#[tokio::test]
async fn an_error_the_sdk_stamped_with_its_request_is_proven_through_it_to_the_backend_failure() {
    let h = start().await;
    let at = base();
    // The server's clock is four minutes ahead: by timestamps its failure comes after the browser's.
    let browser = Runtime::new("web", "web@2.1.0", 0, at);
    let api = Runtime::new("node", "api@7.2.0", 240_000, at);
    let session = Uuid::now_v7();
    let (t, n1, s1, p1) = (trace(40), sid(40), sid(41), sid(42));
    let stamped = |ty: &str, message: &str, trace: &str, span: &str| {
        let mut e = with(error(ty, message), json!({ "session_id": session, "trace_id": trace, "span_id": span }));
        e["exception"]["mechanism"] = json!("unhandledrejection");
        e
    };

    let call = browser.ev(
        1_000,
        with(
            json!({ "kind": "network", "name": "http.client", "trace_id": t, "span_id": n1, "duration_ms": 180, "outcome": "error",
                    "attributes": { "method": "POST", "host": "app.example.com", "route": "/api/trpc/offer.confirm", "status_code": 500 } }),
            json!({ "session_id": session }),
        ),
    );
    let ui = browser.ev(1_190, stamped("TRPCClientError", "offer confirmation store unavailable", &t, &n1));
    // Right after, in the same session: an error that names no request, and a failed call to a
    // third party with the error it rejected with.
    let render = browser.ev(1_200, with(error("RenderFailed", "Cannot read properties of undefined"), json!({ "session_id": session })));
    let (t2, n2) = (trace(41), sid(45));
    let geocode = browser.ev(
        1_300,
        with(
            json!({ "kind": "network", "name": "http.client", "trace_id": t2, "span_id": n2, "duration_ms": 30, "outcome": "error",
                    "attributes": { "method": "GET", "host": "[external]", "status_code": 0, "trace_propagated": false } }),
            json!({ "session_id": session }),
        ),
    );
    let offline = browser.ev(1_340, stamped("TypeError", "Failed to fetch", &t2, &n2));

    let handling = api.ev(1_010, span(&t, &s1, Some(&n1), "server", "error", "POST /api/trpc/[trpc]"));
    let procedure = api.ev(1_020, span(&t, &p1, Some(&s1), "internal", "error", "trpc.offer.confirm"));
    let mut backend = with(error("StoreUnavailable", "offer confirmation store unavailable"), json!({ "trace_id": t, "span_id": p1, "parent_span_id": s1 }));
    backend["exception"]["mechanism"] = json!("trpc");
    let backend = api.ev(1_030, backend);

    h.ingest(vec![call.clone(), ui.clone(), render.clone(), geocode.clone(), offline.clone()], browser.defaults()).await;
    h.ingest(vec![backend.clone(), procedure, handling], api.defaults()).await;
    h.drain().await;
    let stamp = |e: &Value| e["occurred_at"].as_str().unwrap().parse::<DateTime<Utc>>().unwrap();
    assert!(stamp(&ui) < stamp(&backend), "by wall clocks the consequence comes first");

    let g = graph_of_event(&h, &id(&ui)).await;
    let summary = &g["data"]["summary"];
    assert_eq!(summary["status"], "upstream_cause_proven", "{g:#}");
    let roots = summary["root_candidates"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!((roots[0]["event_id"].as_str(), roots[0]["strength"].as_str()), (Some(id(&backend).as_str()), Some("proven")));

    // browser error → client request → server handling → server error: every hop proven, by ids.
    let all = g["data"]["graph"]["edges"].as_array().unwrap();
    let find = |kind: &str, from: String, to: String| {
        all.iter()
            .find(|e| e["kind"] == kind && e["from"] == json!(from) && e["to"] == json!(to))
            .unwrap_or_else(|| panic!("no {kind} edge {from} → {to} in {all:#?}"))
    };
    let (request_node, handling_node, procedure_node) = (format!("span:{t}:{n1}"), format!("span:{t}:{s1}"), format!("span:{t}:{p1}"));
    let in_request = find("part_of", format!("event:{}", id(&ui)), request_node.clone());
    assert_eq!((in_request["rule"].as_str(), in_request["strength"].as_str()), (Some("span_id"), Some("proven")));
    assert_eq!(in_request["basis"], json!({ "trace_id": t, "span_id": n1 }));
    let triggered = find("triggered", request_node.clone(), handling_node.clone());
    assert_eq!((triggered["rule"].as_str(), triggered["strength"].as_str()), (Some("trace_parent"), Some("proven")));
    let nested = find("part_of", procedure_node.clone(), handling_node.clone());
    assert_eq!((nested["rule"].as_str(), nested["strength"].as_str()), (Some("span_nesting"), Some("proven")));
    let in_procedure = find("part_of", format!("event:{}", id(&backend)), procedure_node);
    assert_eq!((in_procedure["rule"].as_str(), in_procedure["strength"].as_str()), (Some("span_id"), Some("proven")));
    // The failure itself travels the same path: procedure → handling → the request's error.
    let chain = g["coverage"]["hops"]["causal_chain"].as_array().unwrap();
    assert_eq!(chain.len(), 3, "{chain:?}");
    assert!(chain[..2].iter().all(|hop| hop["kind"] == "caused_failure" && hop["strength"] == "proven" && hop["rule"] == "span_parentage"), "{chain:?}");
    assert_eq!(chain[2]["status"], "chain_ends");
    // The clocks disagree by four minutes; that is reported, and changed nothing.
    assert!(triggered["basis"]["clock_skew_ms"].as_i64().unwrap() > 200_000 && gap_kinds(&g).contains(&"clock_skew".to_string()));

    // The request is not "something that also failed around then": it is where this error is.
    assert!(edges(&g, "preceded").iter().all(|e| e["from"] != json!(request_node) && e["to"] != json!(request_node)), "{:?}", edges(&g, "preceded"));
    // The render error named no request: adjacency, labelled as such, never a cause.
    let near = summary["also_happened_unproven"].as_array().unwrap();
    let render_entry = near.iter().find(|u| u["event_id"] == json!(id(&render))).unwrap_or_else(|| panic!("{near:?}"));
    assert_eq!((render_entry["relation"].as_str(), render_entry["strength"].as_str()), (Some("correlation_only"), Some("correlation_only")));
    let r = graph_of_event(&h, &id(&render)).await;
    assert_eq!(r["data"]["summary"]["status"], "no_upstream_cause_in_evidence");
    let render_node = json!(format!("event:{}", id(&render)));
    assert!(edges(&r, "part_of").iter().all(|e| e["from"] != render_node || e["rule"] != "span_id"), "the render error is in no request");

    // The worker stored the cross-issue link from the same proof.
    let ui_issue = issue_of(&h, &id(&ui)).await;
    let links = h.get(&format!("/issues/{ui_issue}/causal-graph")).await["data"]["issue_links"].clone();
    let follows = links["consequence_of"].as_array().unwrap();
    assert_eq!(follows.len(), 1, "{links}");
    assert_eq!(
        (follows[0]["issue_id"].as_str().map(str::to_string), follows[0]["proven"].as_i64(), follows[0]["rules"].clone()),
        (Some(issue_of(&h, &id(&backend)).await), Some(1), json!(["span_parentage"]))
    );

    // The third-party call: its error is in it (proven), and the chain ends with the true reason —
    // the ids never left the browser — not with "a backend that did not report".
    let o = graph_of_event(&h, &id(&offline)).await;
    assert_eq!(h.event(&id(&geocode)).await["raw"]["attributes"]["trace_propagated"], false);
    let member = edges(&o, "part_of")
        .into_iter()
        .find(|e| e["from"] == json!(format!("event:{}", id(&offline))) && e["rule"] == "span_id")
        .expect("error in its request");
    assert_eq!((member["to"].as_str(), member["strength"].as_str()), (Some(format!("span:{t2}:{n2}").as_str()), Some("proven")));
    assert_eq!(o["data"]["summary"]["status"], "no_upstream_cause_in_evidence");
    let kinds = gap_kinds(&o);
    assert!(kinds.contains(&"request_not_propagated".to_string()) && !kinds.contains(&"no_backend_handling".to_string()), "{kinds:?}");
    let why = o["data"]["summary"]["root_candidates"][0]["why_the_chain_ends_here"].as_str().unwrap();
    assert!(why.starts_with("The browser request GET [external] → 0 carried no trace context"), "{why}");
}

#[tokio::test]
async fn a_backend_failure_and_the_ui_errors_it_produced_are_one_cluster_across_two_issues() {
    let h = start().await;
    let at = base();
    let api = Runtime::new("node", "api@7.1.0", -45_000, at);
    let mut first_backend = None;
    let mut first_ui = None;
    let mut browser_batches = Vec::new();
    let mut api_events = Vec::new();
    // Five sessions hit the failing endpoint; in the first one three components report it.
    for i in 0..5u64 {
        let browser = Runtime::new("web", "web@2.0.0", (i as i64) * 7_000, at);
        let session = Uuid::now_v7();
        let (t, n, s) = (trace(100 + i), sid(100 + i), sid(200 + i));
        let mut events = vec![browser.ev(1_000, with(request(&t, &n, 500), json!({ "session_id": session })))];
        for k in 0..(if i == 0 { 3 } else { 1 }) {
            let ui = browser.ev(
                1_200 + k,
                with(
                    error("CartFailed", "could not update the cart"),
                    json!({ "session_id": session, "subject_id": format!("user-{i}"), "trace_id": t, "span_id": n }),
                ),
            );
            first_ui.get_or_insert(id(&ui));
            events.push(ui);
        }
        browser_batches.push((events, browser.defaults()));
        let backend = api.ev(1_050, with(error("StockError", "stock service returned 500"), json!({ "trace_id": t, "span_id": s, "parent_span_id": n })));
        first_backend.get_or_insert(id(&backend));
        api_events.push(backend);
        api_events.push(api.ev(1_010, span(&t, &s, Some(&n), "server", "error", "POST /api/cart")));
    }
    // A sixth session shows the same UI error with nothing behind the request.
    let lonely = Runtime::new("web", "web@2.0.0", 0, at);
    let (t, n) = (trace(199), sid(199));
    let orphan_ui =
        lonely.ev(1_200, with(error("CartFailed", "could not update the cart"), json!({ "session_id": Uuid::now_v7(), "trace_id": t, "span_id": n })));
    browser_batches.push((vec![lonely.ev(1_000, request(&t, &n, 502)), orphan_ui.clone()], lonely.defaults()));

    h.ingest(api_events, api.defaults()).await;
    for (events, defaults) in browser_batches {
        h.ingest(events, defaults).await;
    }
    h.drain().await;
    let (backend, ui) = (first_backend.unwrap(), first_ui.unwrap());
    let (ui_issue, backend_issue) = (issue_of(&h, &ui).await, issue_of(&h, &backend).await);
    assert_ne!(ui_issue, backend_issue);

    // One backend failure, three UI errors: one cluster, with the direction.
    let g = graph_of_event(&h, &backend).await;
    let consequence = &g["data"]["analysis"][0]["consequences"][0];
    assert_eq!(consequence["error_events"].as_array().unwrap().len(), 3, "{consequence}");
    assert_eq!((consequence["strength"].as_str(), consequence["issues"][0]["id"].as_str()), (Some("proven"), Some(ui_issue.as_str())));
    assert_eq!(g["data"]["summary"]["root_candidates"][0]["is_focus"], true);
    let from_ui = graph_of_event(&h, &ui).await;
    assert_eq!(from_ui["data"]["summary"]["root_candidates"][0]["event_id"], json!(backend));
    assert_eq!(from_ui["data"]["summary"]["root_candidates"][0]["issue"]["id"], json!(backend_issue));

    // Rolled up without reading events: 7 of the 8 examined UI occurrences follow the backend issue.
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 7);
    assert_eq!(h.count("SELECT count(*) FROM causal_occurrences").await, 13);
    let links = h.get(&format!("/issues/{ui_issue}/causal-graph")).await["data"]["issue_links"].clone();
    assert_eq!(links["examined"], 8);
    let follows = &links["consequence_of"][0];
    assert_eq!(
        (
            follows["issue_id"].as_str(),
            follows["occurrences"].as_i64(),
            follows["proven"].as_i64(),
            follows["inferred_only"].as_i64(),
            follows["of_examined"].as_i64()
        ),
        (Some(backend_issue.as_str()), Some(7), Some(7), Some(0), Some(8))
    );
    assert_eq!(follows["usually"], true);
    assert!(follows["title"].as_str().unwrap().contains("StockError"));
    assert_eq!(links["cause_of"], json!([]));
    let caused = h.get(&format!("/issues/{backend_issue}/causal-graph")).await["data"]["issue_links"].clone();
    assert_eq!(caused["examined"], 5);
    assert_eq!(
        (caused["cause_of"][0]["issue_id"].as_str(), caused["cause_of"][0]["occurrences"].as_i64()),
        (Some(ui_issue.as_str()), Some(5)),
        "5 backend occurrences led to a UI error"
    );
    // The bundle of the UI issue says so up front.
    let bundle = h.get(&format!("/issues/{ui_issue}/bundle")).await;
    let across = &bundle["data"]["causal"]["across_occurrences"];
    assert_eq!(
        (across["examined_occurrences"].as_i64(), across["consequence_of"][0]["issue_id"].as_str(), across["consequence_of"][0]["usually"].as_bool()),
        (Some(8), Some(backend_issue.as_str()), Some(true))
    );

    // The occurrence with nothing behind its request is counted as examined, linked to nothing,
    // and its graph says why.
    let orphan = graph_of_event(&h, &id(&orphan_ui)).await;
    assert_eq!(orphan["data"]["summary"]["status"], "no_upstream_cause_in_evidence");
    assert!(warned(&orphan, "has no matching backend handling"));

    // Examining again changes nothing (jobs are retried; regrouping re-queues them).
    let ui_id = Uuid::parse_str(&ui).unwrap();
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let again = argus_server::causal::link::examine(&mut tx, h.a.tenant_id, h.a.project_id, ui_id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!((again.examined, again.causes, again.effects), (true, 1, 0));
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 7);
    assert_eq!(h.count("SELECT count(*) FROM causal_occurrences").await, 13);

    // Regrouping: the backend event moves to another issue → its links follow; it becomes the
    // SAME issue as its effect → the link is no cross-issue link any more and goes.
    let backend_id = Uuid::parse_str(&backend).unwrap();
    let ui_issue_id = Uuid::parse_str(&ui_issue).unwrap();
    let received = Utc::now();
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let moved = store::Examined { event_id: backend_id, issue_id: ui_issue_id, received_at: received, trace_id: None, seen: &[] };
    store::store_examination(&mut tx, h.a.tenant_id, h.a.project_id, &moved, &[], &[]).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 4, "the three links of the first session joined two occurrences of one issue");

    // Deleting a subject takes the rows about their events with it.
    let res =
        h.http.post(h.url("/api/v1/projects/app/subjects/delete")).bearer_auth(&h.a.admin_key).json(&json!({ "subject_id": "user-1" })).send().await.unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 3);
}

#[tokio::test]
async fn a_broken_chain_says_where_it_breaks_and_adjacency_stays_correlation() {
    let h = start().await;
    let at = base();
    let browser = Runtime::new("web", "web@2.0.0", 0, at);
    let session = Uuid::now_v7();
    let (t, n) = (trace(3), sid(30));
    // A first-party request fails; the backend is not instrumented. The app reports the failure
    // with the request's ids. A moment later an unrelated-looking render error is thrown.
    let failed = browser.ev(1_000, with(request(&t, &n, 503), json!({ "session_id": session })));
    let checkout =
        browser.ev(1_100, with(error("CheckoutFailed", "The payment could not be completed"), json!({ "session_id": session, "trace_id": t, "span_id": n })));
    let render = browser.ev(1_300, with(error("RenderFailed", "Cannot read properties of undefined"), json!({ "session_id": session })));
    // The SDK also reports that it had to drop events in this session.
    let health = browser.ev(
        2_000,
        json!({ "kind": "health", "name": "sdk.health", "session_id": session, "attributes": { "queue_depth": 0, "dropped": { "queue_full": 4 } } }),
    );
    // A backend error at the same wall-clock moment, sharing nothing.
    let api = Runtime::new("node", "api@7.1.0", 0, at);
    let backend = api.ev(1_050, error("QueueDown", "redis connection lost"));
    h.ingest(vec![failed, checkout.clone(), render.clone(), health], browser.defaults()).await;
    h.ingest(vec![backend.clone()], api.defaults()).await;
    h.drain().await;

    let g = graph_of_event(&h, &id(&checkout)).await;
    let summary = &g["data"]["summary"];
    assert_eq!(summary["status"], "no_upstream_cause_in_evidence");
    let root = &summary["root_candidates"][0];
    assert_eq!(root["is_focus"], true);
    let sentence = "The browser request POST /api/pay → 503 has no matching backend handling — the called service is not instrumented, or its telemetry was dropped or sampled out.";
    assert!(root["why_the_chain_ends_here"].as_str().unwrap().starts_with(sentence), "{root}");
    assert!(g["warnings"][0].as_str().unwrap().starts_with(sentence), "the gap is the first warning: {}", g["warnings"]);
    assert_eq!(g["coverage"]["hops"]["causal_chain"], json!([{ "status": "chain_ends", "at": root["node"], "reason": root["why_the_chain_ends_here"] }]));
    assert_eq!(gap_kinds(&g), ["no_backend_handling", "telemetry_dropped"]);
    assert!(warned(&g, "reported dropping 4 event(s) before delivery"));

    // The render error right after: recorded next to it by the same runtime — correlation, labelled.
    let near = summary["also_happened_unproven"].as_array().unwrap();
    assert_eq!(near.len(), 1, "the backend error shares no identifier with this session and is not even loaded: {near:?}");
    assert_eq!(
        (near[0]["event_id"].as_str(), near[0]["relation"].as_str(), near[0]["strength"].as_str()),
        (Some(id(&render).as_str()), Some("correlation_only"), Some("correlation_only"))
    );
    let preceded = edges(&g, "preceded");
    assert_eq!(preceded.len(), 1);
    assert_eq!(
        (preceded[0]["strength"].as_str(), preceded[0]["rule"].as_str(), preceded[0]["basis"]["order_by"].as_str()),
        (Some("correlation_only"), Some("temporal_adjacency"), Some("sequence"))
    );
    assert_eq!(near[0]["edge"], preceded[0]["ref"]);
    assert!(warned(&g, "never evidence of cause"));
    // From the render error's side: no cause, and the checkout failure is "also happened".
    let r = graph_of_event(&h, &id(&render)).await;
    assert_eq!(r["data"]["summary"]["status"], "no_upstream_cause_in_evidence");
    assert_eq!(r["data"]["summary"]["consequences"], json!([]));
    assert_eq!(r["data"]["summary"]["also_happened_unproven"][0]["relation"], "correlation_only");
    // The backend error stands alone.
    let b = graph_of_event(&h, &id(&backend)).await;
    assert_eq!(
        (
            b["data"]["graph"]["nodes"].as_array().unwrap().iter().filter(|n| n["type"] == "error").count(),
            b["data"]["summary"]["also_happened_unproven_total"].as_i64()
        ),
        (1, Some(0))
    );

    // Nothing of this became a stored link, and the rollup says "not examined into a link", not "unrelated".
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 0);
    assert_eq!(h.count("SELECT count(*) FROM causal_occurrences").await, 3);
    let issue = issue_of(&h, &id(&checkout)).await;
    let ig = h.get(&format!("/issues/{issue}/causal-graph")).await;
    assert_eq!((ig["data"]["issue_links"]["examined"].as_i64(), ig["data"]["issue_links"]["consequence_of"].clone()), (Some(1), json!([])));
    assert_eq!(ig["coverage"]["issue_links"]["counts"], "lower_bound");
    // The bundle carries the gap as the reason the chain ends.
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    assert!(bundle["data"]["causal"]["gaps"][0].as_str().unwrap().starts_with(sentence));

    // Not found is not found: a random event, an unparsable id.
    for bad in [Uuid::now_v7().to_string(), "nope".to_string()] {
        let (status, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/events/{bad}/causal-graph")).await;
        assert_eq!(status, 404);
    }
    let (status, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{}/causal-graph", Uuid::now_v7())).await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn causal_graphs_and_links_are_tenant_scoped() {
    let h = start().await;
    let c = three_runtime_failure(&h, Uuid::now_v7(), 0, 0).await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;

    // Tenant B reports an error with the SAME trace and span ids (ids are only strings).
    let rt = Runtime::new("node", "b@1.0.0", 0, base());
    let theirs = rt.ev(1_090, with(error("TheirError", "something of tenant B"), json!({ "trace_id": c.trace, "span_id": sid(2), "parent_span_id": sid(1) })));
    let (status, body) = h.ingest_as(&b.ingest_key, vec![theirs.clone()], rt.defaults()).await;
    assert_eq!(status, 200, "{body}");
    h.drain().await;

    // B cannot read A's graph, by event or by issue, through its own project or through A's.
    let (ui, ui_issue) = (id(&c.ui), issue_of(&h, &id(&c.ui)).await);
    for path in [
        format!("/api/v1/projects/other/events/{ui}/causal-graph"),
        format!("/api/v1/projects/other/issues/{ui_issue}/causal-graph"),
        format!("/api/v1/projects/app/events/{ui}/causal-graph"),
        format!("/api/v1/projects/app/issues/{ui_issue}/causal-graph"),
    ] {
        let (status, body) = h.get_as(&b.read_key, &path).await;
        assert!(status == 404 || status == 403, "{path}: {status} {body}");
        assert!(!body.to_string().contains("CardVaultTimeout"));
    }

    // B's own graph holds B's event only, although A has a whole chain under the same trace id.
    let (status, own) = h.get_as(&b.read_key, &format!("/api/v1/projects/other/events/{}/causal-graph", id(&theirs))).await;
    assert_eq!(status, 200, "{own}");
    let events: Vec<&str> = own["data"]["graph"]["nodes"].as_array().unwrap().iter().filter_map(|n| n["event_id"].as_str()).collect();
    assert_eq!(events, [id(&theirs).as_str()]);
    assert_eq!(own["data"]["summary"]["status"], "no_upstream_cause_in_evidence");
    assert!(!own.to_string().contains("PaymentError") && !own.to_string().contains(&ui));
    // …and A's graph does not contain B's event.
    let a_graph = graph_of_event(&h, &ui).await;
    assert!(!a_graph.to_string().contains(&id(&theirs)) && !a_graph.to_string().contains("TheirError"));

    // Row level security on the stored links: A sees its two, B sees none.
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 2);
    let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
    let count = |sql: &'static str| sqlx::query(sql);
    assert_eq!(count("SELECT count(*) FROM causal_links").fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0), 0);
    assert_eq!(count("SELECT count(*) FROM causal_occurrences").fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0), 1);
    // A write naming A's tenant from inside B's transaction is refused by the policy.
    let forged = sqlx::query("INSERT INTO causal_occurrences (tenant_id, project_id, event_id, issue_id, received_at) VALUES ($1, $2, $3, $4, now())")
        .bind(h.a.tenant_id)
        .bind(h.a.project_id)
        .bind(Uuid::now_v7())
        .bind(Uuid::parse_str(&ui_issue).unwrap())
        .execute(&mut *tx)
        .await;
    assert!(forged.is_err());
}

/// A trace far larger than one graph: `healthy` successful spans under the API handling, and
/// the failing call four ok-ended spans deep. Returns the browser error and the failed call.
async fn large_trace(h: &Harness, healthy: usize) -> (Value, Value) {
    let at = base();
    let browser = Runtime::new("web", "web@2.0.0", 0, at);
    let api = Runtime::new("node", "api@7.1.0", 0, at);
    let (t, n, s) = (trace(7), sid(70), sid(71));
    let ui = browser.ev(900_000, with(error("ReportFailed", "the report could not be built"), json!({ "trace_id": t, "span_id": n })));
    h.ingest(vec![browser.ev(1_000, request(&t, &n, 500)), ui.clone()], browser.defaults()).await;

    let mut events = vec![
        api.ev(1_005, span(&t, &s, Some(&n), "server", "error", "POST /api/report")),
        api.ev(800_000, with(error("ReportError", "a section failed"), json!({ "trace_id": t, "span_id": s, "parent_span_id": n }))),
    ];
    for i in 0..healthy {
        events.push(api.ev(1_010 + i as i64, span(&t, &sid(1_000 + i as u64), Some(&s), "internal", "ok", "render section")));
    }
    // handling ← m1 ← m2 ← m3 ← m4 ← failing call; the wrappers end ok (they caught and re-reported)
    // and start after every healthy span, so a time-ordered cut of the trace would not include them.
    let mut parent = s.clone();
    for k in 0..4u64 {
        let m = sid(80 + k);
        events.push(api.ev(700_000 + k as i64, span(&t, &m, Some(&parent), "internal", "ok", "with retry")));
        parent = m;
    }
    let call = api.ev(700_010, span(&t, &sid(90), Some(&parent), "client", "error", "GET warehouse /stock"));
    events.push(call.clone());
    for chunk in events.chunks(200) {
        h.ingest(chunk.to_vec(), api.defaults()).await;
    }
    drain_all(h).await;
    (ui, call)
}

#[tokio::test]
async fn a_large_trace_gives_a_bounded_graph_that_still_holds_the_chain() {
    let h = start().await;
    let (ui, call) = large_trace(&h, 1_200).await;

    let started = std::time::Instant::now();
    let g = h.get(&format!("/events/{}/causal-graph?max_nodes=30", id(&ui))).await;
    let elapsed = started.elapsed();
    let nodes = g["data"]["graph"]["nodes"].as_array().unwrap();
    let all_edges = g["data"]["graph"]["edges"].as_array().unwrap();
    assert_eq!(nodes.len(), 30);
    assert!(all_edges.len() <= 90);
    assert_eq!(g["truncated"], true);
    assert!(g["coverage"]["output"]["omitted_nodes"].as_i64().unwrap() > 300, "{}", g["coverage"]);
    // Loading was bounded too: far fewer events than the trace has, within the lookup budget.
    let loaded = &g["coverage"]["loaded"];
    assert!(loaded["events"].as_i64().unwrap() <= 420 && loaded["lookups"].as_i64().unwrap() <= 12, "{loaded}");
    assert!(gap_kinds(&g).contains(&"trace_truncated".to_string()) && gap_kinds(&g).contains(&"graph_truncated".to_string()));
    assert!(warned(&g, "has more events than were loaded") && warned(&g, "The graph was cut to 30 nodes"));

    // The chain survived both cuts: failures are loaded first, their ancestors are fetched by id.
    let summary = &g["data"]["summary"];
    assert_eq!(summary["status"], "upstream_cause_inferred", "{summary:#}");
    let root = &summary["root_candidates"][0];
    assert_eq!((root["event_id"].as_str(), root["strength"].as_str(), root["type"].as_str()), (Some(id(&call).as_str()), Some("inferred"), Some("request")));
    let hop = all_edges.iter().find(|e| e["rule"] == "span_parentage_unverified_hop").expect("the inferred hop is in the cut graph");
    assert_eq!(hop["basis"]["spans_between_status"], json!(["ok", "ok", "ok", "ok"]));
    assert!(root["why_the_chain_ends_here"].as_str().unwrap().contains("has no matching backend handling"));
    assert!(all_edges.iter().all(|e| nodes.iter().any(|n| n["id"] == e["from"]) && nodes.iter().any(|n| n["id"] == e["to"])));
    assert!(serde_json::to_vec(&g).unwrap().len() < 96 * 1024, "30 nodes fit a tool result");
    assert!(elapsed < std::time::Duration::from_secs(5), "bounded work: took {elapsed:?}");

    // The default answer is bounded as well, and the hard maximum cannot be exceeded.
    let default = h.get(&format!("/events/{}/causal-graph", id(&ui))).await;
    assert_eq!(default["data"]["graph"]["nodes"].as_array().unwrap().len(), 200);
    let most = h.get(&format!("/events/{}/causal-graph?max_nodes=100000", id(&ui))).await;
    assert!(most["data"]["graph"]["nodes"].as_array().unwrap().len() <= 500);
    assert!(most["data"]["graph"]["edges"].as_array().unwrap().len() <= 1_500);
}

#[tokio::test]
async fn the_triage_agent_reads_the_graph_and_may_cite_proven_edges_only_as_support() {
    let provider = FakeProvider::scripted(|request, n| {
        Ok(match n {
            0 => fake::tool_calls(&[("get_causal_graph", json!({ "max_nodes": 40 }))]),
            _ => {
                let graph = fake::evidence_blocks(request).into_iter().find(|b| b["result"]["data"]["graph"].is_object()).expect("the graph was returned");
                let all = graph["result"]["data"]["graph"]["edges"].as_array().unwrap().clone();
                let pick = |kind: &str| all.iter().find(|e| e["kind"] == kind).map(|e| e["ref"].clone()).unwrap_or(Value::Null);
                fake::answer(
                    &json!({ "outcome": "hypotheses", "summary": "The checkout failure follows a backend failure.",
                        "hypotheses": [
                            { "statement": "The browser error is the surfaced payment failure of the API.", "confidence": "medium",
                              "supporting_evidence": [pick("caused_failure"), pick("preceded")], "contradicting_evidence": [] },
                            { "statement": "The render error was caused by the failed checkout because it came right after.", "confidence": "high",
                              "supporting_evidence": [pick("preceded")] },
                            { "statement": "An edge that was never returned.", "confidence": "low", "supporting_evidence": ["edge:0000000000000000"] }
                        ] })
                    .to_string(),
                )
            }
        })
    });
    let server = ServerConfig { triage: Availability { provider_configured: true, prices: PriceTable::default() }, ..config() };
    let worker = WorkerConfig { triage: Some(TriageRuntime::new(provider.clone(), PriceTable::default())), ..Default::default() };
    let h = Harness::start_custom(server, worker).await;
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/triage"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "enabled": true, "monthly_budget_usd_cents": 500, "triggers": [] }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());

    let session = Uuid::now_v7();
    let c = three_runtime_failure(&h, session, -300_000, 0).await;
    // A second, unlinked error right after in the same browser session: a `preceded` edge exists.
    let browser = Runtime::new("web", "web@2.0.0", 0, base());
    browser.seq.set(50);
    let mut render = browser.ev(1_400, with(error("RenderFailed", "Cannot read properties of undefined"), json!({ "session_id": session })));
    // …reported by the same browser runtime as the checkout error.
    render["runtime_id"] = c.ui["runtime_id"].clone();
    h.ingest(vec![render], browser.defaults()).await;
    h.drain().await;

    let issue = issue_of(&h, &id(&c.ui)).await;
    let res = h.http.post(h.url(&format!("/api/v1/projects/app/issues/{issue}/triage"))).bearer_auth(&h.a.admin_key).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 202, "{}", res.text().await.unwrap());
    h.drain().await;

    let t = h.get(&format!("/issues/{issue}/triage")).await;
    let result = &t["data"]["result"];
    assert_eq!(result["outcome"], "hypotheses", "{t:#}");
    assert_eq!(result["provenance"]["tools_used"], json!(["get_causal_graph"]));
    let kept = result["hypotheses"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "adjacency alone and an invented edge support nothing: {result:#}");
    let graph = h.get(&format!("/issues/{issue}/causal-graph")).await;
    let cited = kept[0]["supporting_evidence"][0].as_str().unwrap();
    let edge = graph["data"]["graph"]["edges"].as_array().unwrap().iter().find(|e| e["ref"] == cited).expect("the cited edge resolves in the issue's graph");
    assert_eq!((edge["kind"].as_str(), edge["strength"].as_str()), (Some("caused_failure"), Some("proven")));
    assert_eq!(kept[0]["supporting_evidence"].as_array().unwrap().len(), 1);
    let correlated = kept[0]["correlation_only_evidence"][0].as_str().unwrap();
    assert!(graph["data"]["graph"]["edges"].as_array().unwrap().iter().any(|e| e["ref"] == correlated && e["strength"] == "correlation_only"));
    assert!(kept[0]["flags"].as_array().unwrap().contains(&json!("correlation_only_edges_not_counted_as_support")));
    let dropped = result["validation"]["dropped"].as_array().unwrap();
    assert_eq!(dropped.len(), 2);
    assert!(dropped[0]["reason"].as_str().unwrap().contains("temporal adjacency is not evidence of cause"));
    assert_eq!(dropped[1]["unresolved_refs"], json!(["edge:0000000000000000"]));

    // The same read tools on every call (the graph among them; the exact list is asserted in
    // `triage::evidence`), and the bundle the model started from already carried the causal summary.
    let calls = provider.calls();
    let tools: Vec<&str> = calls[0].tools.iter().map(|t| t.name).collect();
    assert!(tools.contains(&"get_causal_graph") && tools.contains(&"get_suspect_commits"), "{tools:?}");
    assert_eq!(fake::evidence_blocks(&calls[0])[0]["result"]["data"]["causal"]["status"], "upstream_cause_proven");
}

/// Neither an event id alone nor a capture id is an index condition on `events` (its primary key
/// starts with the receive time; an expression over the payload is a filter under row level
/// security): without a receive time each lookup reads the project's whole retention.
#[tokio::test]
async fn an_examination_does_not_read_the_projects_history() {
    let h = start().await;
    let (tenant, project) = (h.a.tenant_id, h.a.project_id);
    let mut tx = h.db.tenant_tx(tenant).await.unwrap();
    sqlx::query(
        "INSERT INTO events (tenant_id, project_id, event_id, received_at, occurred_at, kind, name, payload)
         SELECT $1, $2, gen_random_uuid(), at, at, 'log', 'history', jsonb_build_object('attributes', jsonb_build_object('capture_id', gen_random_uuid()))
           FROM generate_series(now() - interval '3 hours', now() - interval '2 hours', interval '30 milliseconds') AS at",
    )
    .bind(tenant)
    .bind(project)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let c = three_runtime_failure(&h, Uuid::now_v7(), 0, 0).await;
    let mut owner = PgConnection::connect(&h.owner_url).await.unwrap();
    sqlx::query("ANALYZE events").execute(&mut owner).await.unwrap();

    // Reads of the partitions and their indexes, in blocks of 8 kB. The counter belongs to the
    // connection, which may have written the history just before: only the difference counts.
    const READS: &str = "SELECT COALESCE(sum(pg_stat_get_xact_blocks_fetched(oid)), 0)::bigint FROM pg_class WHERE relname LIKE 'events\\_%'";
    let mut tx = h.db.tenant_tx(tenant).await.unwrap();
    let before: i64 = sqlx::query_scalar(READS).fetch_one(&mut *tx).await.unwrap();
    let o = argus_server::causal::link::examine(&mut tx, tenant, project, Uuid::parse_str(&id(&c.ui)).unwrap()).await.unwrap();
    assert!(o.examined && o.causes > 0 && o.events_loaded == 7, "{o:?}");
    let read = sqlx::query_scalar::<_, i64>(READS).fetch_one(&mut *tx).await.unwrap() - before;
    // Planning alone looks into every index of every partition: about 450 blocks. The history has
    // 3,000 blocks, and the primary key of it 1,000.
    assert!(read > 0 && read < 1_000, "one examination read {read} blocks of events");
}

/// The tables keyed by event id keep errors, and other events for some days only. An older
/// request is in neither, and still has its graph for as long as the timeline holds it.
#[tokio::test]
async fn an_old_request_is_still_found_by_its_id() {
    let h = start().await;
    let browser = Runtime::new("web", "web@2.0.0", 0, base());
    let call = browser.ev(1_000, request(&trace(3), &sid(1), 200));
    h.ingest(vec![call.clone()], browser.defaults()).await;
    drain_all(&h).await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let removed = sqlx::query("DELETE FROM event_dedup WHERE event_id = $1").bind(Uuid::parse_str(&id(&call)).unwrap()).execute(&mut *tx).await.unwrap();
    assert_eq!(removed.rows_affected(), 1);
    tx.commit().await.unwrap();

    let g = graph_of_event(&h, &id(&call)).await;
    assert_eq!(g["coverage"]["loaded"]["events"], 1, "{g:#}");
    let (status, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/{}/events/{}/causal-graph", h.a.slug, Uuid::now_v7())).await;
    assert_eq!(status, 404);
}

/// Not a test of behaviour: prints what the feature costs, for docs/adr/0011.
/// `cargo test -p argus-e2e --test causal -- --ignored --nocapture measure`
#[tokio::test]
#[ignore = "measurement; run by hand"]
async fn measure_the_cost_of_examinations_and_graphs() {
    let h = start().await;
    let at = base();
    let api = Runtime::new("node", "api@7.1.0", 0, at);
    const CHAINS: u64 = 300;
    let mut ui_ids = Vec::new();
    let mut api_events = Vec::new();
    let mut browser_events = Vec::new();
    let browser = Runtime::new("web", "web@2.0.0", 0, at);
    for i in 0..CHAINS {
        let (t, n, s) = (trace(10_000 + i), sid(10_000 + i), sid(20_000 + i));
        let session = Uuid::now_v7();
        browser_events.push(browser.ev(i as i64 * 10, with(request(&t, &n, 500), json!({ "session_id": session }))));
        let ui = browser
            .ev(i as i64 * 10 + 5, with(error("CartFailed", "could not update the cart"), json!({ "session_id": session, "trace_id": t, "span_id": n })));
        ui_ids.push(Uuid::parse_str(&id(&ui)).unwrap());
        browser_events.push(ui);
        api_events.push(
            api.ev(i as i64 * 10 + 2, with(error("StockError", "stock service returned 500"), json!({ "trace_id": t, "span_id": s, "parent_span_id": n }))),
        );
        api_events.push(api.ev(i as i64 * 10 + 1, span(&t, &s, Some(&n), "server", "error", "POST /api/cart")));
        for k in 0..6u64 {
            api_events.push(api.ev(i as i64 * 10 + 3, span(&t, &sid(30_000 + i * 10 + k), Some(&s), "internal", "ok", "step")));
        }
    }
    let ingest_started = std::time::Instant::now();
    for chunk in api_events.chunks(200) {
        h.ingest(chunk.to_vec(), api.defaults()).await;
    }
    for chunk in browser_events.chunks(200) {
        h.ingest(chunk.to_vec(), browser.defaults()).await;
    }
    let ingest = ingest_started.elapsed();
    let drain_started = std::time::Instant::now();
    let completed = drain_all(&h).await;
    let drain = drain_started.elapsed();
    eprintln!("ingest of {} events: {ingest:?}; drain of {completed} jobs (process_event + link_causal + release evaluation): {drain:?}", CHAINS * 10);

    // One examination, measured alone (the same function the job runs), over every UI occurrence.
    let mut times = Vec::new();
    let (mut lookups, mut loaded) = (0, 0);
    for event in &ui_ids {
        let started = std::time::Instant::now();
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        let o = argus_server::causal::link::examine(&mut tx, h.a.tenant_id, h.a.project_id, *event).await.unwrap();
        tx.commit().await.unwrap();
        times.push(started.elapsed());
        lookups += o.lookups;
        loaded += o.events_loaded;
    }
    times.sort();
    let n = times.len();
    eprintln!(
        "link_causal examination (10-event trace): p50 {:?}, p95 {:?}, max {:?}; {:.1} lookups and {:.1} events loaded per examination",
        times[n / 2],
        times[n * 95 / 100],
        times[n - 1],
        lookups as f64 / n as f64,
        loaded as f64 / n as f64
    );
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, CHAINS as i64);

    let mut graph_times = Vec::new();
    for event in ui_ids.iter().take(100) {
        let started = std::time::Instant::now();
        h.get(&format!("/events/{event}/causal-graph")).await;
        graph_times.push(started.elapsed());
    }
    graph_times.sort();
    eprintln!("GET event causal-graph (10-event trace, HTTP round trip): p50 {:?}, p95 {:?}", graph_times[50], graph_times[95]);
    let issue = issue_of(&h, &ui_ids[0].to_string()).await;
    let mut issue_times = Vec::new();
    for _ in 0..50 {
        let started = std::time::Instant::now();
        h.get(&format!("/issues/{issue}/causal-graph")).await;
        issue_times.push(started.elapsed());
    }
    issue_times.sort();
    eprintln!("GET issue causal-graph (3 occurrences + rollup over {CHAINS} link rows): p50 {:?}, p95 {:?}", issue_times[25], issue_times[47]);

    let (ui, _) = large_trace(&h, 5_000).await;
    let mut big = Vec::new();
    for _ in 0..20 {
        let started = std::time::Instant::now();
        h.get(&format!("/events/{}/causal-graph", id(&ui))).await;
        big.push(started.elapsed());
    }
    big.sort();
    eprintln!("GET event causal-graph on a 5,000-span trace (cut to 400 + ancestors): p50 {:?}, max {:?}", big[10], big[19]);
    let started = std::time::Instant::now();
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let o = argus_server::causal::link::examine(&mut tx, h.a.tenant_id, h.a.project_id, Uuid::parse_str(&id(&ui)).unwrap()).await.unwrap();
    tx.commit().await.unwrap();
    eprintln!("link_causal examination on the 5,000-span trace: {:?} ({} lookups, {} events loaded)", started.elapsed(), o.lookups, o.events_loaded);
}

/// G9 / ADR 0025: one HTTP request carried three tRPC calls (an HTTP batch). Two failed on the
/// server, both client errors hold the same batch `Response`, so both carry the request's span —
/// and each names its call (`procedure_path`). Each must have its own call's failure as its only
/// cause, in the reader's graph and in the links the worker stored.
#[tokio::test]
async fn each_call_of_a_trpc_batch_takes_only_its_own_backend_failure_as_cause() {
    let h = start().await;
    let at = base();
    let browser = Runtime::new("web", "web@2.2.0", 0, at);
    let api = Runtime::new("node", "api@7.3.0", 0, at);
    let (t, n1, s1) = (trace(60), sid(60), sid(61));
    let call_attrs = |path: &str, index: i64| json!({ "procedure_path": path, "procedure_type": "query", "batch_index": index });
    // All failing calls answered INTERNAL_SERVER_ERROR: tRPC sends 500, the handling is an error.
    let request = browser.ev(1_000, with(request(&t, &n1, 500), json!({})));
    let client_error = |ms: i64, path: &str, message: &str| {
        browser.ev(ms, with(error("TRPCClientError", message), json!({ "trace_id": t, "span_id": n1, "attributes": { "procedure_path": path } })))
    };
    let ui_quote = client_error(1_200, "offer.quote", "quote failed");
    let ui_submit = client_error(1_201, "offer.submit", "ledger rejected write");
    let handling = api.ev(1_010, span(&t, &s1, Some(&n1), "server", "error", "GET /api/trpc/[trpc]"));
    let mut calls = Vec::new();
    let mut backends = Vec::new();
    for (i, (path, ty, status)) in
        [("offer.quote", "QuoteError", "error"), ("health.ping", "", "ok"), ("offer.submit", "LedgerError", "error")].into_iter().enumerate()
    {
        let span_id = sid(70 + i as u64);
        let mut call = span(&t, &span_id, Some(&s1), "internal", status, &format!("trpc.{path}"));
        call["attributes"] = call_attrs(path, i as i64);
        calls.push(api.ev(1_020 + i as i64, call));
        if status == "error" {
            let mut e = with(
                error(ty, &format!("{ty} happened")),
                json!({ "trace_id": t, "span_id": span_id, "parent_span_id": s1, "attributes": call_attrs(path, i as i64) }),
            );
            e["exception"]["mechanism"] = json!("trpc");
            backends.push(api.ev(1_030 + i as i64, e));
        }
    }
    h.ingest(vec![request, ui_quote.clone(), ui_submit.clone()], browser.defaults()).await;
    let mut server = vec![handling];
    server.extend(calls);
    server.extend(backends.iter().cloned());
    h.ingest(server, api.defaults()).await;
    drain_all(&h).await;

    for (ui, own, other) in [(&ui_quote, &backends[0], &backends[1]), (&ui_submit, &backends[1], &backends[0])] {
        let g = graph_of_event(&h, &id(ui)).await;
        let roots = g["data"]["summary"]["root_candidates"].as_array().unwrap();
        assert_eq!(roots.len(), 1, "{g:#}");
        assert_eq!((roots[0]["event_id"].as_str(), roots[0]["strength"].as_str()), (Some(id(own).as_str()), Some("proven")));
        let causes: Vec<&Value> = edges(&g, "caused_failure").into_iter().filter(|e| e["to"] == json!(format!("event:{}", id(ui)))).collect();
        assert_eq!(causes.len(), 1, "{causes:#?}");
        assert_eq!((causes[0]["from"].as_str(), causes[0]["rule"].as_str()), (Some(format!("event:{}", id(own)).as_str()), Some("procedure_call")));
        assert!(
            !edges(&g, "caused_failure").iter().any(|e| e["from"] == json!(format!("event:{}", id(other))) && e["to"] == json!(format!("event:{}", id(ui))))
        );
    }
    // The worker stored one link per client error, each to its own call's error.
    assert_eq!(h.count("SELECT count(*) FROM causal_links WHERE rule = 'procedure_call' AND strength = 'proven'").await, 2);
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 2);
}

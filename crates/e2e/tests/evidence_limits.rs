//! Data quality of inferences (P4 G12, docs/adr/0029) end to end: real ingest, the real worker,
//! Postgres under row level security.
//!
//! * The "done when" of G12: the limit of an inference made with missing evidence reads the same
//!   through the API route, the MCP tool, the dashboard's own request, the bundle and the
//!   handoff (JSON and Markdown).
//! * Late spans re-open the examination of the errors of their trace: bounded and idempotent.
//! * Device clocks days off do not change a single link.
//! * Retention and subject deletions that took part of a session are said, not silently absent.
//! * Sign-in / sign-out inside one session, parallel operations.

use argus_e2e::{Harness, fixtures, now_iso};
use argus_server::ServerConfig;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection};
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

const RELEASE: &str = "web@1.0.0";
const SET: &str = "web-build-0001";

fn config() -> ServerConfig {
    ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }
}

fn web() -> Value {
    json!({ "release": RELEASE, "environment": "production", "platform": "web", "artifact_set_id": SET })
}

fn at(seconds_ago: i64) -> String {
    (Utc::now() - Duration::seconds(seconds_ago)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn trace(n: u64) -> String {
    format!("{:032x}", 0xe1e0_0000_u64 + n)
}

fn span_id(n: u64) -> String {
    format!("{:016x}", 0x9000_u64 + n)
}

fn with(mut e: Value, extra: Value) -> Value {
    for (k, v) in extra.as_object().expect("object") {
        e[k] = v.clone();
    }
    e
}

/// The minified fixture's real stack (fixtures/js/dist/stack.json): symbolicated once the maps are uploaded.
fn js_error(session: Uuid, runtime: Uuid, ty: &str, extra: Value) -> Value {
    let frame =
        |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js?v=3", "line": 1, "column": column });
    with(
        json!({
            "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": session, "runtime_id": runtime,
            "exception": { "handled": false, "mechanism": "onerror", "values": [{ "type": ty, "message": "Offer exceeds the limit",
                "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431), frame("<anonymous>", 549)] } }] }
        }),
        extra,
    )
}

fn ev(session: Uuid, runtime: Uuid, kind: &str, name: &str, seconds_ago: i64, extra: Value) -> Value {
    with(json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": at(seconds_ago), "session_id": session, "runtime_id": runtime }), extra)
}

fn request(session: Uuid, runtime: Uuid, n: u64, route: &str, status: u16) -> Value {
    ev(
        session,
        runtime,
        "network",
        "http.client",
        6,
        json!({ "trace_id": trace(n), "span_id": span_id(n), "duration_ms": 80, "outcome": if status >= 400 { "error" } else { "ok" },
                "attributes": { "method": "POST", "host": "api.example.com", "route": route, "status_code": status } }),
    )
}

fn handling(n: u64) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "POST /api/offers", "occurred_at": at(6), "trace_id": trace(n), "span_id": span_id(n + 500),
            "parent_span_id": span_id(n), "duration_ms": 40, "span": { "kind": "server", "status": "ok" } })
}

fn health(session: Uuid, runtime: Uuid, dropped: Value) -> Value {
    ev(
        session,
        runtime,
        "health",
        "sdk.health",
        1,
        json!({ "attributes": { "queue_depth": 0, "dropped": dropped, "sampled": true, "sample_rate": 1, "ring_depth": 0, "storage": "indexeddb",
                                "capabilities": { "durable_spool": true, "unhandled_rejection": true } } }),
    )
}

fn id(e: &Value) -> String {
    e["event_id"].as_str().expect("event id").to_string()
}

async fn upload_source_maps(h: &Harness) {
    let dist = fixtures().join("js/dist");
    let manifest = json!({
        "schema_version": 1, "artifact_set_id": SET, "platform": "web", "release": RELEASE, "git_sha": "784ad52a",
        "files": [{ "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": "", "size": 0 },
                  { "kind": "js_bundle", "name": "/assets/app.min.js", "sha256": "", "size": 0 }]
    });
    let files = [
        ("assets/app.min.js.map", std::fs::read(dist.join("app.min.js.map")).unwrap()),
        ("/assets/app.min.js", std::fs::read(dist.join("app.min.js")).unwrap()),
    ];
    h.upload_set(&h.a, manifest, &files).await;
    h.drain().await;
}

async fn issue_of(h: &Harness, event: &str) -> String {
    h.event(event).await["issue_id"].as_str().unwrap_or_else(|| panic!("event {event} has no issue")).to_string()
}

/// One `tools/call` over the remote MCP endpoint; the envelope the tool answered with.
async fn mcp_call(h: &Harness, credential: &str, tool: &str, args: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let res = h
        .http
        .post(h.url("/mcp"))
        .bearer_auth(credential)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&body)
        .send()
        .await
        .unwrap();
    let text = res.text().await.unwrap();
    let json_text = text.lines().find_map(|l| l.strip_prefix("data:")).map(str::trim).unwrap_or(&text);
    let reply: Value = serde_json::from_str(json_text).unwrap_or_else(|_| panic!("MCP {tool}: {text}"));
    let content = reply["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("MCP {tool}: {reply}"));
    serde_json::from_str(content).unwrap_or_else(|_| panic!("MCP {tool} answered no envelope: {content}"))
}

/// A dashboard user's session: `(cookie, csrf token)`.
async fn dashboard_login(h: &Harness) -> String {
    let hash = argus_server::session::hash_password("correct horse battery").unwrap();
    h.db.create_user(h.a.tenant_id, "viewer@example.com", &hash, "viewer").await.unwrap();
    let res =
        h.http.post(h.url("/api/v1/auth/login")).json(&json!({ "email": "viewer@example.com", "password": "correct horse battery" })).send().await.unwrap();
    assert_eq!(res.status(), 200);
    res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string()
}

/// The request `apps/dashboard/src/api/index.ts` `issueCoverage` makes, with the browser's cookie.
async fn dashboard_coverage(h: &Harness, cookie: &str, issue: &str) -> Value {
    let res = h.http.get(h.url(&format!("/api/v1/projects/app/issues/{issue}/coverage"))).header("cookie", cookie).send().await.unwrap();
    assert_eq!(res.status(), 200);
    res.json().await.unwrap()
}

fn plain(v: &Value) -> String {
    match v {
        Value::Null => "—".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The limits block of one issue as every surface states it; asserts they are one and the same.
async fn limits_on_every_surface(h: &Harness, cookie: &str, issue: &str) -> Value {
    let api = h.get(&format!("/issues/{issue}/coverage")).await["data"]["limits"].clone();
    assert_eq!(api["schema"], "argus.limits", "{api}");
    let mcp = mcp_call(h, &h.a.read_key, "get_coverage", json!({ "issue_id": issue })).await["data"]["limits"].clone();
    let dashboard = dashboard_coverage(h, cookie, issue).await["data"]["limits"].clone();
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await["coverage"]["model"]["limits"].clone();
    let handoff = h.get(&format!("/issues/{issue}/handoff")).await["data"]["coverage"]["completeness"]["limits"].clone();
    let res = h.http.get(h.url(&format!("/api/v1/projects/app/issues/{issue}/handoff?format=markdown"))).bearer_auth(&h.a.read_key).send().await.unwrap();
    let markdown = res.text().await.unwrap();
    assert_eq!(mcp, api, "MCP get_coverage");
    assert_eq!(dashboard, api, "the dashboard's request");
    assert_eq!(bundle, api, "the investigation bundle");
    assert_eq!(handoff, api, "the handoff JSON");
    let block = argus_server::coverage::model::limits_markdown(&api, plain);
    assert!(markdown.contains(&block), "the handoff Markdown does not carry the block:\n{block}\n---\n{markdown}");
    api
}

#[tokio::test]
async fn the_limit_of_an_inference_with_missing_evidence_reads_the_same_on_every_surface() {
    let h = Harness::start_with_remote_mcp_config(config()).await;
    let cookie = dashboard_login(&h).await;

    // 1. A failed request nothing in the backend answered for: the backend side is unobserved.
    let (s1, r1) = (Uuid::now_v7(), Uuid::now_v7());
    let unlinked = js_error(s1, r1, "CheckoutError", json!({ "subject_id": "user-1" }));
    h.ingest(
        vec![
            ev(s1, r1, "session", "session.start", 9, json!({ "subject_id": "user-1" })),
            ev(s1, r1, "navigation", "navigation", 8, json!({ "attributes": { "to": "/checkout" } })),
            request(s1, r1, 1, "/api/pay", 502),
            health(s1, r1, json!({})),
            unlinked.clone(),
        ],
        web(),
    )
    .await;

    // 2. A runtime that never reported about itself: nothing caps the score, and nothing says it is complete.
    let (s2, r2) = (Uuid::now_v7(), Uuid::now_v7());
    let silent = js_error(s2, r2, "SilentError", json!({ "subject_id": "user-2" }));
    h.ingest(
        vec![
            ev(s2, r2, "session", "session.start", 9, json!({ "subject_id": "user-2" })),
            ev(s2, r2, "navigation", "navigation", 8, json!({ "attributes": { "to": "/feed" } })),
            request(s2, r2, 2, "/api/offers", 200),
            silent.clone(),
        ],
        web(),
    )
    .await;
    h.ingest(vec![handling(2)], json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" })).await;

    // 3. The SDK found queue entries unreadable and removed them (`spool_corrupt`, since this change).
    let (s3, r3) = (Uuid::now_v7(), Uuid::now_v7());
    let corrupt = js_error(s3, r3, "CorruptQueueError", json!({ "subject_id": "user-3" }));
    h.ingest(
        vec![
            ev(s3, r3, "session", "session.start", 9, json!({ "subject_id": "user-3" })),
            ev(s3, r3, "navigation", "navigation", 8, json!({ "attributes": { "to": "/inbox" } })),
            health(s3, r3, json!({ "spool_corrupt": 2, "consent": 1 })),
            corrupt.clone(),
        ],
        web(),
    )
    .await;
    h.drain().await;

    // 4. Before the source maps: where in the code it failed is not known.
    let issue = issue_of(&h, &id(&unlinked)).await;
    let l = limits_on_every_surface(&h, &cookie, &issue).await;
    assert_eq!((l["level"].as_str(), l["known_complete"].as_bool(), l["lowered_by"][0]["code"].as_str()), (Some("low"), Some(false), Some("artifact_missing")));
    assert!(l["statement"].as_str().unwrap().starts_with("Limited: where in the code this failed is not known"));

    upload_source_maps(&h).await;

    let issue = issue_of(&h, &id(&unlinked)).await;
    let l = limits_on_every_surface(&h, &cookie, &issue).await;
    assert_eq!((l["level"].as_str(), l["known_complete"].as_bool()), (Some("medium"), Some(false)), "{l:#}");
    let codes: Vec<&str> = l["lowered_by"].as_array().unwrap().iter().map(|g| g["code"].as_str().unwrap()).collect();
    assert_eq!(codes, ["failed_request_without_backend_handling"]);
    assert_eq!(l["not_assessed"], json!([]));
    // The canonical block the dashboard's own test renders is exactly this server output.
    let canonical: Value = serde_json::from_slice(&std::fs::read(fixtures().join("limits/medium-failed-request.json")).unwrap()).unwrap();
    assert_eq!(l, canonical, "fixtures/limits/medium-failed-request.json is what the server says: update it together with the wording");

    let issue = issue_of(&h, &id(&silent)).await;
    let l = limits_on_every_surface(&h, &cookie, &issue).await;
    assert_eq!((l["level"].as_str(), l["known_complete"].as_bool()), (Some("high"), Some(false)), "{l:#}");
    let unknown: Vec<&str> = l["not_assessed"].as_array().unwrap().iter().map(|d| d["dimension"].as_str().unwrap()).collect();
    assert_eq!(unknown, ["telemetry_loss", "instrumentation"]);
    assert!(l["statement"].as_str().unwrap().contains("telemetry_loss, instrumentation could not be assessed: this evidence is not known to be complete"));

    let issue = issue_of(&h, &id(&corrupt)).await;
    let l = limits_on_every_surface(&h, &cookie, &issue).await;
    assert_eq!((l["level"].as_str(), l["known_complete"].as_bool()), (Some("medium"), Some(false)), "{l:#}");
    let codes: Vec<&str> = l["lowered_by"].as_array().unwrap().iter().map(|g| g["code"].as_str().unwrap()).collect();
    assert_eq!(codes, ["sdk_consent_withheld", "sdk_spool_eviction"]);
    assert!(
        l["lowered_by"][1]["message"].as_str().unwrap().contains("found corrupt")
            && l["lowered_by"][1]["message"].as_str().unwrap().contains("spool_corrupt: 2")
    );
    // No subject id on any surface.
    assert!(!l.to_string().contains("user-3"));
}

// ---------------------------------------------------------------------------------------------
// Late evidence
// ---------------------------------------------------------------------------------------------

fn runtime_ev(runtime: Uuid, ms: i64, mut body: Value) -> Value {
    body["event_id"] = json!(Uuid::now_v7());
    body["occurred_at"] = json!((Utc::now() - Duration::seconds(60) + Duration::milliseconds(ms)).to_rfc3339_opts(SecondsFormat::Millis, true));
    body["runtime_id"] = json!(runtime);
    body
}

fn span(t: &str, id: &str, parent: Option<&str>, kind: &str, status: &str, name: &str) -> Value {
    let mut v = json!({ "kind": "span", "name": name, "trace_id": t, "span_id": id, "duration_ms": 90,
                        "outcome": if status == "error" { "error" } else { "ok" }, "span": { "kind": kind, "status": status } });
    if let Some(p) = parent {
        v["parent_span_id"] = json!(p);
    }
    v
}

fn app_error(ty: &str, extra: Value) -> Value {
    with(
        json!({ "kind": "error", "fingerprint": [ty], "exception": { "handled": false, "capture_id": Uuid::now_v7(), "values": [{ "type": ty, "message": format!("{ty} happened"),
            "stack": { "format": "js", "frames": [{ "function": "run", "file": format!("app:///src/{}.ts", ty.to_lowercase()), "line": 7, "column": 3 }] } }] } }),
        extra,
    )
}

async fn links_between(h: &Harness, cause: &str, effect: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM causal_links WHERE cause_event_id = '{cause}' AND effect_event_id = '{effect}'");
    let mut conn = PgConnection::connect(&h.owner_url).await.unwrap();
    sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).fetch_one(&mut conn).await.unwrap()
}

async fn reexaminations(h: &Harness, event: &str) -> (i32, bool) {
    let mut conn = PgConnection::connect(&h.owner_url).await.unwrap();
    sqlx::query_as::<_, (i32, bool)>("SELECT reexaminations, reexamine_queued FROM causal_occurrences WHERE event_id = $1::uuid")
        .bind(event)
        .fetch_one(&mut conn)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_span_that_arrives_after_the_examination_completes_the_stored_link_bounded_and_idempotent() {
    let h = Harness::start_with(config()).await;
    let (api, payments) = (Uuid::now_v7(), Uuid::now_v7());
    let node = |release: &str| json!({ "platform": "node", "release": release, "environment": "production" });
    let t = trace(40);
    let (handling_s, call_s, pay_s) = (span_id(41), span_id(42), span_id(43));
    // The API handled a request and called payments; payments failed, then the API failed.
    let api_err = runtime_ev(api, 80, app_error("ChargeFailed", json!({ "trace_id": t, "span_id": handling_s })));
    let pay_err = runtime_ev(payments, 40, app_error("VaultTimeout", json!({ "trace_id": t, "span_id": pay_s, "parent_span_id": call_s })));
    h.ingest(vec![runtime_ev(api, 0, span(&t, &handling_s, None, "server", "error", "POST /api/pay")), api_err.clone()], node("api@1")).await;
    h.ingest(vec![runtime_ev(payments, 30, span(&t, &pay_s, Some(&call_s), "server", "error", "POST /charge")), pay_err.clone()], node("payments@1")).await;
    h.drain().await;
    let (api_id, pay_id) = (id(&api_err), id(&pay_err));
    // The API's client span to payments was not flushed yet: the chain breaks at it.
    assert_eq!(links_between(&h, &pay_id, &api_id).await, 0, "no link without the hop");
    assert_eq!(reexaminations(&h, &api_id).await, (0, false));

    // The span arrives a minute later (a flush, an offline buffer): both errors are examined again.
    h.ingest(vec![runtime_ev(api, 20, span(&t, &call_s, Some(&handling_s), "client", "error", "POST payments /charge"))], node("api@1")).await;
    h.drain().await;
    assert_eq!(links_between(&h, &pay_id, &api_id).await, 1, "the late hop proves the link");
    assert_eq!(reexaminations(&h, &api_id).await, (1, false));
    assert_eq!(reexaminations(&h, &pay_id).await, (1, false));
    let api_issue = issue_of(&h, &api_id).await;
    let links = h.get(&format!("/issues/{api_issue}/causal-graph")).await["data"]["issue_links"].clone();
    assert_eq!(links["consequence_of"][0]["issue_id"].as_str().unwrap(), issue_of(&h, &pay_id).await, "{links}");

    // More late spans of the trace: each is one re-examination at most, the link is never counted
    // twice, and after MAX_REEXAMINATIONS nothing more is queued.
    for n in 0..6 {
        h.ingest(vec![runtime_ev(api, 90 + n, span(&t, &span_id(60 + n as u64), Some(&handling_s), "internal", "ok", "cache.get"))], node("api@1")).await;
        h.drain().await;
    }
    assert_eq!(links_between(&h, &pay_id, &api_id).await, 1);
    assert_eq!(reexaminations(&h, &api_id).await, (argus_storage_postgres::causal::MAX_REEXAMINATIONS, false));
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'link_causal'").await, 0, "nothing left queued");
    assert_eq!(links["consequence_of"][0]["occurrences"], 1);
    let links = h.get(&format!("/issues/{api_issue}/causal-graph")).await["data"]["issue_links"].clone();
    assert_eq!((links["examined"].as_i64(), links["consequence_of"][0]["occurrences"].as_i64()), (Some(1), Some(1)), "{links}");
}

// ---------------------------------------------------------------------------------------------
// Clocks
// ---------------------------------------------------------------------------------------------

/// The links between a browser, an API and a payments service, with each clock `offset` ms off.
async fn chain_with_clocks(h: &Harness, n: u64, offsets: [i64; 3]) -> (Value, Vec<(String, String, String)>) {
    let session = Uuid::now_v7();
    let (browser, api, payments) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let stamp = |runtime: Uuid, offset: i64, ms: i64, body: Value| {
        let mut e = runtime_ev(runtime, ms, body);
        e["occurred_at"] = json!((Utc::now() - Duration::seconds(60) + Duration::milliseconds(ms + offset)).to_rfc3339_opts(SecondsFormat::Millis, true));
        e
    };
    let t = trace(100 + n);
    let (req, srv, call, pay) = (span_id(100 + n * 10), span_id(101 + n * 10), span_id(102 + n * 10), span_id(103 + n * 10));
    let ui = stamp(browser, offsets[0], 150, with(app_error(&format!("Ui{n}"), json!({ "trace_id": t, "span_id": req })), json!({ "session_id": session })));
    let api_err = stamp(api, offsets[1], 80, app_error(&format!("Api{n}"), json!({ "trace_id": t, "span_id": srv, "parent_span_id": req })));
    let pay_err = stamp(payments, offsets[2], 40, app_error(&format!("Pay{n}"), json!({ "trace_id": t, "span_id": pay, "parent_span_id": call })));
    let net = with(
        json!({ "kind": "network", "name": "http.client", "trace_id": t, "span_id": req, "duration_ms": 140, "outcome": "error",
                "attributes": { "method": "POST", "host": "app.example.com", "route": "/api/pay", "status_code": 500 } }),
        json!({ "session_id": session }),
    );
    h.ingest(vec![stamp(browser, offsets[0], 0, net), ui.clone()], json!({ "platform": "web", "release": "web@2", "environment": "production" })).await;
    h.ingest(
        vec![
            stamp(api, offsets[1], 10, span(&t, &srv, Some(&req), "server", "error", "POST /api/pay")),
            stamp(api, offsets[1], 20, span(&t, &call, Some(&srv), "client", "error", "POST payments /charge")),
            api_err.clone(),
        ],
        json!({ "platform": "node", "release": "api@7", "environment": "production" }),
    )
    .await;
    h.ingest(
        vec![stamp(payments, offsets[2], 30, span(&t, &pay, Some(&call), "server", "error", "POST /charge")), pay_err.clone()],
        json!({ "platform": "node", "release": "payments@3", "environment": "production" }),
    )
    .await;
    h.drain().await;
    let g = h.get(&format!("/events/{}/causal-graph", id(&ui))).await;
    let mut edges: Vec<(String, String, String)> = g["data"]["graph"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] != "observed_in")
        .map(|e| (e["kind"].as_str().unwrap().to_string(), e["rule"].as_str().unwrap().to_string(), e["strength"].as_str().unwrap().to_string()))
        .collect();
    edges.sort();
    (g, edges)
}

#[tokio::test]
async fn device_and_server_clocks_days_apart_produce_exactly_the_links_of_synchronised_clocks() {
    let h = Harness::start_with(config()).await;
    let (_, synced) = chain_with_clocks(&h, 1, [0, 0, 0]).await;
    // A phone three days behind (inside the 8-day acceptance window), an API 23 hours ahead
    // (inside the 24-hour clamp), a payments host 30 hours ahead (clamped to receive time).
    let day = 86_400_000;
    let (g, skewed) = chain_with_clocks(&h, 2, [-3 * day, 23 * 3_600_000, 30 * 3_600_000]).await;
    assert_eq!(skewed, synced, "the same identifiers, the same links, whatever the clocks");
    assert_eq!(g["data"]["summary"]["status"], "upstream_cause_proven", "{g:#}");
    assert!(g["data"]["summary"]["root_candidates"][0]["issue"]["title"].as_str().unwrap().contains("Pay2"));
    // The disagreement is reported on the links between runtimes, never used.
    let gaps: Vec<&str> = g["data"]["graph"]["gaps"].as_array().unwrap().iter().map(|x| x["kind"].as_str().unwrap()).collect();
    assert!(gaps.contains(&"clock_skew"), "{gaps:?}");
    assert!(g["data"]["graph"]["edges"].as_array().unwrap().iter().filter(|e| e["kind"] == "preceded").count() == 0);
    // The stored cross-issue links (worker examination) are the same too.
    assert_eq!(
        h.count("SELECT count(*) FROM causal_links l JOIN issues i ON i.id = l.cause_issue_id WHERE i.title LIKE 'Pay2%'").await,
        h.count("SELECT count(*) FROM causal_links l JOIN issues i ON i.id = l.cause_issue_id WHERE i.title LIKE 'Pay1%'").await
    );
}

// ---------------------------------------------------------------------------------------------
// Retention, deletion, sessions and operations
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn retention_and_deletion_that_took_part_of_a_session_are_said_and_sign_in_changes_nothing_else() {
    let h = Harness::start_with(config()).await;
    upload_source_maps(&h).await;
    // Retention: the session's oldest events pass the timeline retention (deleted as the
    // maintenance job would, by receive time).
    let (old_session, old_runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let old_error = js_error(old_session, old_runtime, "LongSessionError", json!({}));
    let mut events: Vec<Value> = (0..5).map(|n| ev(old_session, old_runtime, "domain", "poll", 30 - n, json!({}))).collect();
    events.push(health(old_session, old_runtime, json!({})));
    events.push(old_error.clone());
    h.ingest(events, web()).await;
    h.drain().await;
    let mut conn = PgConnection::connect(&h.owner_url).await.unwrap();
    sqlx::query("DELETE FROM events WHERE session_id = $1 AND name = 'poll'").bind(old_session).execute(&mut conn).await.unwrap();
    let doc = h.get(&format!("/events/{}/coverage", id(&old_error))).await["data"].clone();
    let window = &doc["dimensions"]["timeline_window"];
    let gap = window["gaps"].as_array().unwrap().iter().find(|g| g["code"] == "session_partly_expired").unwrap_or_else(|| panic!("{window}"));
    assert!(gap["message"].as_str().unwrap().starts_with("5 event(s) the session summary counted are no longer stored"), "{gap}");
    assert!(!gap["message"].as_str().unwrap().contains("subject deletion"), "no deletion has run: {gap}");
    // A note: said, does not lower the score on its own.
    assert!(doc["score"]["notes"].as_array().unwrap().iter().any(|g| g["code"] == "session_partly_expired"));

    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    // Anonymous, then user-1 signs in, signs out, user-2 signs in — one session, as an SDK that
    // does not rotate the session on sign-out reports it.
    let mut events = vec![ev(session, runtime, "session", "session.start", 60, json!({}))];
    events.push(ev(session, runtime, "navigation", "navigation", 55, json!({ "attributes": { "to": "/" } })));
    for n in 0..4 {
        events.push(ev(session, runtime, "domain", "listing.viewed", 50 - n, json!({ "subject_id": "user-1" })));
    }
    events.push(ev(session, runtime, "lifecycle", "auth.signed_out", 40, json!({})));
    events.push(ev(session, runtime, "navigation", "navigation", 30, json!({ "subject_id": "user-2", "attributes": { "to": "/offers" } })));
    events.push(health(session, runtime, json!({})));
    let error = js_error(session, runtime, "AfterSignInError", json!({ "subject_id": "user-2" }));
    events.push(error.clone());
    h.ingest(events, web()).await;
    h.drain().await;
    let doc = h.get(&format!("/events/{}/coverage", id(&error))).await["data"].clone();
    let window = &doc["dimensions"]["timeline_window"];
    assert_eq!(window["evidence"]["session_events_expired"], 0, "{window}");
    assert_eq!(doc["dimensions"]["identity"]["status"], "complete", "the session carries a subject id");

    // user-1 is deleted: the events that named them go, the session (user-2's now) stays.
    let res =
        h.http.post(h.url("/api/v1/projects/app/subjects/delete")).bearer_auth(&h.a.admin_key).json(&json!({ "subject_id": "user-1" })).send().await.unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    h.drain().await;
    let doc = h.get(&format!("/events/{}/coverage", id(&error))).await["data"].clone();
    let window = &doc["dimensions"]["timeline_window"];
    assert_eq!(window["evidence"]["session_events_expired"], 4, "{window}");
    let gap = window["gaps"].as_array().unwrap().iter().find(|g| g["code"] == "session_partly_expired").unwrap_or_else(|| panic!("{window}"));
    assert!(gap["message"].as_str().unwrap().contains("subject deletion"), "{gap}");
    assert!(!doc.to_string().contains("user-1") && !doc.to_string().contains("user-2"));
}

#[tokio::test]
async fn failures_of_parallel_operations_in_one_session_are_never_each_others_cause() {
    let h = Harness::start_with(config()).await;
    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let (upload, offer) = (Uuid::now_v7(), Uuid::now_v7());
    let mut seq = 0;
    let mut next = |body: Value| {
        seq += 1;
        with(body, json!({ "event_id": Uuid::now_v7(), "occurred_at": at(30 - seq), "session_id": session, "runtime_id": runtime, "sequence": seq }))
    };
    // Two operations run at once and both fail, interleaved on one runtime.
    let a1 = next(json!({ "kind": "domain", "name": "photo.upload.started", "operation_id": upload }));
    let b1 = next(json!({ "kind": "domain", "name": "offer.submit.started", "operation_id": offer }));
    let ea = next(app_error("UploadFailed", json!({ "operation_id": upload })));
    let eb = next(app_error("OfferRejected", json!({ "operation_id": offer })));
    let a2 = next(json!({ "kind": "domain", "name": "photo.upload.failed", "operation_id": upload, "outcome": "error" }));
    let b2 = next(json!({ "kind": "domain", "name": "offer.submit.failed", "operation_id": offer, "outcome": "error" }));
    h.ingest(vec![a1, b1, ea.clone(), eb.clone(), a2, b2], web()).await;
    h.drain().await;
    let g = h.get(&format!("/events/{}/causal-graph", id(&eb))).await;
    let edges = g["data"]["graph"]["edges"].as_array().unwrap();
    let between = |kind: &str| {
        edges
            .iter()
            .any(|e| e["kind"] == kind && [e["from"].as_str().unwrap(), e["to"].as_str().unwrap()].iter().all(|n| n.contains(&id(&ea)) || n.contains(&id(&eb))))
    };
    assert!(!between("caused_failure") && !between("same_error_observed"), "{g:#}");
    // At most correlation, labelled as such, and the summary names no cause for either.
    assert_eq!(g["data"]["summary"]["root_candidates"][0]["is_focus"], true, "{g:#}");
    for e in edges.iter().filter(|e| e["kind"] == "preceded") {
        assert_eq!(e["strength"], "correlation_only");
    }
    assert_eq!(h.count("SELECT count(*) FROM causal_links").await, 0, "nothing joins the two errors but the session and the clock");
}

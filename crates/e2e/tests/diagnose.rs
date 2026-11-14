//! G5: "why does Argus not show my error?" — the server's diagnosis (docs/adr/0022) against
//! deliberately broken integrations. Each case breaks one thing through the real ingest path
//! (real Postgres, real server, the real worker or its absence) and asserts that the report
//! names the true cause and a fix.

use argus_e2e::{Harness, now_iso};
use argus_storage_postgres::auth::KeyKind;
use serde_json::{Value, json};
use uuid::Uuid;

async fn diag(h: &Harness, query: &str) -> Value {
    h.get(&format!("/diagnose?{query}")).await["data"].clone()
}

fn check<'a>(d: &'a Value, id: &str) -> &'a Value {
    d["checks"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap_or_else(|| panic!("no check {id} in {d:#}"))
}

/// Status, and the cause + fix text together (what a human reads).
fn says(d: &Value, id: &str) -> (String, String) {
    let c = check(d, id);
    (
        c["status"].as_str().unwrap().to_string(),
        format!("{} | {} | {}", c["summary"].as_str().unwrap_or(""), c["cause"].as_str().unwrap_or(""), c["fix"].as_str().unwrap_or("")),
    )
}

fn error(id: Uuid, message: &str, extra: Value) -> Value {
    let mut e = json!({ "event_id": id, "kind": "error", "occurred_at": now_iso(), "platform": "node", "release": "api@1.0.0",
        "exception": { "handled": false, "mechanism": "node_uncaught", "values": [{ "type": "LedgerError", "message": message }] } });
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

async fn put_settings(h: &Harness, body: Value) {
    let res = h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
    assert_eq!(res.status(), 200);
}

async fn sql(h: &Harness, q: &str) {
    argus_storage_postgres::sqlx::query(argus_storage_postgres::sqlx::AssertSqlSafe(q.to_string())).execute(h.db.pool()).await.unwrap();
}

#[tokio::test]
async fn a_healthy_project_passes_and_an_unknown_event_never_arrived() {
    let h = Harness::start().await;
    let d = diag(&h, "minutes=10").await;
    assert_eq!(d["schema"], "argus.diagnosis");
    assert_eq!(d["verdict"]["status"], "problems", "nothing arrived is a failure: {d:#}");
    assert_eq!(check(&d, "arrival")["status"], "fail");
    let id = Uuid::now_v7();
    h.ingest(vec![error(id, "ledger refused", json!({ "runtime_id": Uuid::now_v7() }))], json!({})).await;
    h.drain().await;
    let d = diag(&h, &format!("event_id={id}")).await;
    let (status, text) = says(&d, "event");
    assert_eq!(status, "pass", "{text}");
    assert!(text.contains("into issue #1") && text.contains("(new)"), "{text}");
    for c in ["arrival", "ingest_auth", "ingest_rejections", "ingest_drops", "processing", "dead_letters", "issue_visibility", "build_identity", "clock_skew"] {
        assert_eq!(check(&d, c)["status"], "pass", "{c}: {:#}", check(&d, c));
    }
    // An id the server never saw: not stored, not refused.
    let d = diag(&h, &format!("event_id={}", Uuid::now_v7())).await;
    let (status, text) = says(&d, "event");
    assert_eq!(status, "fail");
    assert!(text.contains("never reached this project") && text.contains("argus-build doctor"), "{text}");
    // Another tenant cannot ask.
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    assert_eq!(h.get_as(&b.read_key, "/api/v1/projects/app/diagnose").await.0, 404);
}

#[tokio::test]
async fn revoked_key_and_wrong_key_kind_are_attributed_to_the_project() {
    let h = Harness::start().await;
    // Wrong kind: the DSN holds the upload key.
    let (status, _) = h.ingest_as(&h.a.upload_key, vec![error(Uuid::now_v7(), "x", json!({}))], json!({})).await;
    assert_eq!(status, 403);
    let d = diag(&h, "minutes=5").await;
    let (status, text) = says(&d, "ingest_auth");
    assert_eq!(status, "fail");
    assert!(text.contains("wrong_key_kind:upload") && text.contains("the app's DSN holds an upload key, not an ingest key"), "{text}");
    assert!(text.contains("argus_pk_"), "the fix names the right key kind: {text}");

    // Revoked: a key that was valid and was revoked (never used before, so no cache holds it).
    let key = h.db.create_api_key(h.a.tenant_id, Some(h.a.project_id), KeyKind::Ingest, "old").await.unwrap();
    assert_eq!(h.db.revoke_api_key(h.a.tenant_id, &key[..17]).await.unwrap(), 1);
    let (status, _) = h.ingest_as(&key, vec![error(Uuid::now_v7(), "x", json!({}))], json!({})).await;
    assert_eq!(status, 401);
    let d = diag(&h, "minutes=5").await;
    let refused = &check(&d, "ingest_auth")["evidence"]["refused"];
    assert!(
        refused.as_array().unwrap().iter().any(|r| r["reason"] == "revoked_key:ingest" && r["last_detail"].as_str().unwrap().contains("revoked at")),
        "{refused:#}"
    );
    // A probe (argus-build doctor) is answered but not counted.
    let res = h.http.post(h.url("/v1/events")).bearer_auth(&key).header("x-argus-probe", "1").body("{}").send().await.unwrap();
    assert_eq!(res.status(), 401);
    let d2 = diag(&h, "minutes=5").await;
    assert_eq!(check(&d2, "ingest_auth")["evidence"]["refused"], *refused);
    // A token that never existed names no project: nothing to count, nothing leaks.
    assert_eq!(h.ingest_as("argus_pk_doesnotexist000000000000000000000", vec![], json!({})).await.0, 401);
}

#[tokio::test]
async fn quota_sampling_duplicates_and_validation_name_the_reason_per_event() {
    let h = Harness::start().await;
    put_settings(&h, json!({ "max_errors_per_minute": 1, "sample_rates": { "network": 0.0 } })).await;
    let (kept, over) = (Uuid::now_v7(), Uuid::now_v7());
    let net = Uuid::now_v7();
    let bad = Uuid::now_v7();
    let res = h
        .ingest(
            vec![
                error(kept, "a", json!({})),
                error(over, "b", json!({})),
                json!({ "event_id": net, "kind": "network", "name": "http.client", "occurred_at": now_iso(), "platform": "web" }),
                json!({ "event_id": bad, "kind": "telepathy", "occurred_at": now_iso() }),
            ],
            json!({}),
        )
        .await;
    assert_eq!(res["results"][1]["reason"], "quota_exceeded", "{res}");
    // Duplicate: the same event again.
    let again = h.ingest(vec![error(kept, "a", json!({}))], json!({})).await;
    assert_eq!(again["results"][0]["status"], "duplicate");

    let (status, text) = says(&diag(&h, &format!("event_id={over}")).await, "event");
    assert_eq!(status, "fail");
    assert!(text.contains("quota_exceeded") && text.contains("max_errors_per_minute"), "{text}");
    let (status, text) = says(&diag(&h, &format!("event_id={net}")).await, "event");
    assert_eq!(status, "fail");
    assert!(text.contains("sampled") && text.contains("sample_rates"), "{text}");
    let (status, text) = says(&diag(&h, &format!("event_id={bad}")).await, "event");
    assert_eq!(status, "fail");
    assert!(text.contains("unsupported_kind"), "{text}");

    let d = diag(&h, "minutes=5").await;
    let (status, text) = says(&d, "ingest_drops");
    assert_eq!(status, "fail", "an error over the quota is a failure: {text}");
    assert!(text.contains("1 error event(s) over max_errors_per_minute = 1"), "{text}");
    let (status, text) = says(&d, "ingest_rejections");
    assert_eq!(status, "fail");
    assert!(text.contains("unsupported_kind"), "{text}");
    let (status, text) = says(&d, "duplicates");
    assert_eq!(status, "pass");
    assert!(text.contains("1 event(s) answered `duplicate`"), "{text}");
    // Persisted: the counters survive this process (flushed by the read).
    assert!(h.count("SELECT count(*) FROM ingest_rejections").await >= 2);
}

#[tokio::test]
async fn a_stopped_worker_and_a_poison_job_are_named() {
    let h = Harness::start().await;
    let (waiting, dead) = (Uuid::now_v7(), Uuid::now_v7());
    h.ingest(vec![error(waiting, "queued", json!({})), error(dead, "poison", json!({}))], json!({})).await;
    // No worker runs in this harness until drain(): make the queue five minutes old.
    sql(&h, "UPDATE jobs SET run_at = now() - interval '5 minutes', created_at = now() - interval '5 minutes'").await;
    sql(&h, &format!("UPDATE jobs SET state = 'dead', attempts = 8, dead_at = now(), last_error = 'job panicked: unexpected frame layout' WHERE payload ->> 'event_id' = '{dead}'")).await;

    let d = diag(&h, &format!("event_id={waiting}")).await;
    let (status, text) = says(&d, "event");
    assert_eq!(status, "fail");
    assert!(text.contains("waiting in the symbolication lane for 5 min"), "{text}");
    let (status, text) = says(&d, "processing");
    assert_eq!(status, "fail");
    assert!(text.contains("symbolication lane has 1 job(s) due") && text.contains("no worker is processing jobs") && text.contains("argus worker"), "{text}");
    assert_eq!(d["verdict"]["status"], "problems");

    let d = diag(&h, &format!("event_id={dead}")).await;
    let (status, text) = says(&d, "event");
    assert_eq!(status, "fail");
    assert!(text.contains("dead-lettered") && text.contains("unexpected frame layout") && text.contains("argus jobs rerun"), "{text}");
    let (status, text) = says(&d, "dead_letters");
    assert_eq!(status, "fail");
    assert!(text.contains("1 job(s) dead-lettered") && text.contains("unexpected frame layout"), "{text}");

    // The worker starts: the backlog goes, the dead job stays dead until re-run.
    h.drain().await;
    let d = diag(&h, "minutes=10").await;
    assert_eq!(check(&d, "processing")["status"], "pass", "{:#}", check(&d, "processing"));
    assert_eq!(check(&d, "dead_letters")["status"], "fail");
}

#[tokio::test]
async fn a_resolved_issue_and_a_skewed_clock_explain_a_hidden_occurrence() {
    let h = Harness::start().await;
    let first = Uuid::now_v7();
    h.ingest(vec![error(first, "ledger down", json!({ "runtime_id": Uuid::now_v7() }))], json!({})).await;
    h.drain().await;
    let issue = h.event(&first.to_string()).await["issue_id"].as_str().unwrap().to_string();
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/issues/{issue}")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "state": "resolved" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    // The same error from a device whose clock is three hours behind.
    let late = Uuid::now_v7();
    let behind = (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    h.ingest(vec![error(late, "ledger down", json!({ "runtime_id": Uuid::now_v7(), "occurred_at": behind }))], json!({})).await;
    h.drain().await;

    let d = diag(&h, &format!("event_id={late}")).await;
    let (status, text) = says(&d, "event");
    assert_eq!(status, "pass", "it was stored and processed: {text}");
    assert!(text.contains("(resolved)"), "{text}");
    let (status, text) = says(&d, "issue_visibility");
    assert_eq!(status, "warn");
    assert!(text.contains("is resolved") && text.contains("before the resolution") && text.contains("3 h 0 min behind"), "{text}");
    assert!(text.contains("Resolved tab"), "{text}");
    let (status, text) = says(&d, "clock_skew");
    assert_eq!(status, "warn");
    assert!(text.contains("3 h 0 min behind the server") && text.contains("NTP"), "{text}");
}

/// A phone whose clock is right but whose queue held most events for two hours (offline, then a
/// flush): the clock check must not call that a clock behind (G12). The median of
/// occurred − received used to say "2 h behind".
#[tokio::test]
async fn a_phone_that_held_its_events_has_no_clock_skew() {
    let h = Harness::start().await;
    let runtime = Uuid::now_v7();
    let held = (chrono::Utc::now() - chrono::Duration::hours(2)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut events: Vec<Value> = (0..15)
        .map(|n| json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "navigation", "occurred_at": held, "runtime_id": runtime, "sequence": n }))
        .collect();
    events.extend((15..18).map(
        |n| json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "navigation", "occurred_at": now_iso(), "runtime_id": runtime, "sequence": n }),
    ));
    h.ingest(events, json!({ "platform": "ios", "release": "app@1.0.0" })).await;
    h.drain().await;
    let d = diag(&h, "").await;
    let (status, text) = says(&d, "clock_skew");
    assert_eq!(status, "pass", "{text}");
}

#[tokio::test]
async fn a_missing_artifact_names_what_was_looked_up() {
    let h = Harness::start().await;
    let id = Uuid::now_v7();
    let frame = |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js", "line": 1, "column": column });
    h.ingest(
        vec![json!({ "event_id": id, "kind": "error", "occurred_at": now_iso(), "platform": "web", "release": "web@1.0.0", "artifact_set_id": "web-1.0.0-never-uploaded",
            "exception": { "handled": false, "mechanism": "onerror", "values": [{ "type": "TypeError", "message": "x is undefined",
                "stack": { "format": "js", "frames": [frame("a", 316), frame("b", 397)] } }] } })],
        json!({}),
    )
    .await;
    h.drain().await;
    let d = diag(&h, &format!("event_id={id}")).await;
    let (status, text) = says(&d, "symbolication");
    assert_eq!(status, "fail", "{text}");
    assert!(text.contains("web-1.0.0-never-uploaded"), "the report names the identity looked for: {text}");
    assert!(text.contains("not_uploaded") || text.contains("wrong_id"), "{text}");
    assert!(!check(&d, "symbolication")["evidence"]["reports"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_browser_error_whose_trace_never_reached_the_server() {
    let h = Harness::start().await;
    let trace = format!("{:032x}", Uuid::new_v4().as_u128());
    let span = |trace: &str, parent: Option<&str>| {
        let mut s = json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "GET /api/offer", "occurred_at": now_iso(), "platform": "node",
            "trace_id": trace, "span_id": format!("{:016x}", Uuid::new_v4().as_u128() as u64), "span": { "kind": "server", "start": now_iso(), "status": "error" } });
        if let Some(p) = parent {
            s["parent_span_id"] = json!(p);
        }
        s
    };
    // The server handled the request, but in a trace of its own: the browser's traceparent was stripped.
    let server_trace = format!("{:032x}", Uuid::new_v4().as_u128());
    h.ingest(
        vec![error(Uuid::now_v7(), "offer failed", json!({ "platform": "web", "trace_id": trace, "span_id": "00f067aa0ba902b7" })), span(&server_trace, None)],
        json!({}),
    )
    .await;
    let d = diag(&h, "minutes=5").await;
    let (status, text) = says(&d, "trace_link");
    assert_eq!(status, "fail", "{text}");
    assert!(text.contains("traceparent") && text.contains("tracePropagationTargets"), "{text}");

    // With the header reaching the server the same check passes.
    let h2 = Harness::start().await;
    let t2 = format!("{:032x}", Uuid::new_v4().as_u128());
    h2.ingest(
        vec![
            error(Uuid::now_v7(), "offer failed", json!({ "platform": "web", "trace_id": t2, "span_id": "00f067aa0ba902b7" })),
            span(&t2, Some("00f067aa0ba902b7")),
        ],
        json!({}),
    )
    .await;
    assert_eq!(check(&diag(&h2, "minutes=5").await, "trace_link")["status"], "pass");

    // No browser error at all, but a failed browser request whose trace the server never joined.
    let h3 = Harness::start().await;
    let t3 = format!("{:032x}", Uuid::new_v4().as_u128());
    let request = |trace: &str, status: u16| {
        json!({ "event_id": Uuid::now_v7(), "kind": "network", "name": "http.client", "occurred_at": now_iso(), "platform": "web", "trace_id": trace,
                "span_id": format!("{:016x}", Uuid::new_v4().as_u128() as u64), "attributes": { "method": "POST", "route": "/api/trpc/offer.submit", "status_code": status } })
    };
    let ok_trace = format!("{:032x}", Uuid::new_v4().as_u128());
    h3.ingest(vec![request(&t3, 502), request(&ok_trace, 200), span(&format!("{:032x}", Uuid::new_v4().as_u128()), None)], json!({})).await;
    let d = diag(&h3, "minutes=5").await;
    let (status, text) = says(&d, "trace_link");
    assert_eq!(status, "fail", "{text}");
    assert!(text.contains("1 of 1 failed browser request(s) with a trace have no server span") && text.contains("traceparent"), "{text}");
}

#[tokio::test]
async fn sdk_self_reports_name_native_module_queue_and_double_init() {
    let h = Harness::start().await;
    let d = diag(&h, "minutes=5").await;
    assert_eq!(check(&d, "sdk_health")["status"], "unknown", "no report: unknown, never pass");
    let report = |platform: &str, caps: Value| {
        json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "sdk.health", "occurred_at": now_iso(), "platform": platform, "runtime_id": Uuid::now_v7(),
            "attributes": { "queue_depth": 0, "dropped": { "overflow_low": 4 }, "storage": "memory", "sampled": true, "sample_rate": 1, "consecutive_failures": 0,
                            "circuit": "closed", "capabilities": caps, "sdk": "argus-react-native@0.5.0" } })
    };
    h.ingest(
        vec![
            report("android", json!({ "native_module": false, "native_crash_capture": false, "durable_spool": false })),
            report("web", json!({ "init_count": 2, "durable_spool": true })),
        ],
        json!({}),
    )
    .await;
    let d = diag(&h, "minutes=5").await;
    let c = check(&d, "sdk_health");
    assert_eq!(c["status"], "fail", "{c:#}");
    assert!(c["cause"].as_str().unwrap().contains("without the Argus native module"), "{c:#}");
    assert!(c["fix"].as_str().unwrap().contains("rebuild the binary"), "{c:#}");
    let codes: Vec<&str> = c["evidence"]["problems"].as_array().unwrap().iter().filter_map(|p| p["code"].as_str()).collect();
    for code in ["native_module_absent", "queue_not_durable", "queue_dropped", "initialised_twice"] {
        assert!(codes.contains(&code), "{code} missing in {codes:?}");
    }
    // Narrowed to the web runtime only the double init remains (a warning).
    let web = diag(&h, "minutes=5&platform=web").await;
    let c = check(&web, "sdk_health");
    assert_eq!(c["status"], "warn", "{c:#}");
    assert!(c["cause"].as_str().unwrap().contains("init() ran 2 times"), "{c:#}");
}

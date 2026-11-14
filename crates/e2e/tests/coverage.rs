//! Trace completeness and coverage scoring (P3 F8, docs/adr/0014) end to end: real ingest from
//! a browser, a backend and a phone, the real worker (symbolication against the source-map
//! fixture), real Postgres under row level security, the three coverage endpoints, the bundle
//! and the handoff that embed the same model.

use argus_e2e::{Harness, fixtures, now_iso};
use argus_server::ServerConfig;
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

const RELEASE: &str = "web@1.0.0";
const SET: &str = "web-build-0001";

async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

fn web() -> Value {
    json!({ "release": RELEASE, "environment": "production", "platform": "web", "artifact_set_id": SET })
}

fn at(seconds_ago: i64) -> String {
    (Utc::now() - Duration::seconds(seconds_ago)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn trace(n: u64) -> String {
    format!("{:032x}", 0xc0e0_0000_u64 + n)
}

fn span(n: u64) -> String {
    format!("{:016x}", 0x7000_u64 + n)
}

/// The minified fixture's real stack (fixtures/js/dist/stack.json), as a browser reports it.
fn js_error(session: Uuid, runtime: Uuid, kind_of_error: &str, extra: Value) -> Value {
    let frame =
        |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js?v=3", "line": 1, "column": column });
    let mut e = json!({
        "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": session, "runtime_id": runtime,
        "exception": { "handled": false, "mechanism": "onerror", "values": [{ "type": kind_of_error, "message": "Offer exceeds the limit",
            "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431), frame("<anonymous>", 549)] } }] }
    });
    for (k, v) in extra.as_object().expect("object") {
        e[k] = v.clone();
    }
    e
}

fn ev(session: Uuid, runtime: Uuid, kind: &str, name: &str, seconds_ago: i64, extra: Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": at(seconds_ago), "session_id": session, "runtime_id": runtime });
    for (k, v) in extra.as_object().expect("object") {
        e[k] = v.clone();
    }
    e
}

/// A browser `http.client` event that sent `traceparent`: span `n` of trace `n`.
fn request(session: Uuid, runtime: Uuid, n: u64, seconds_ago: i64, route: &str, status: u16) -> Value {
    let outcome = if status >= 400 { "error" } else { "ok" };
    ev(
        session,
        runtime,
        "network",
        "http.client",
        seconds_ago,
        json!({ "trace_id": trace(n), "span_id": span(n), "duration_ms": 80, "outcome": outcome,
        "attributes": { "method": "POST", "host": "api.example.com", "route": route, "status_code": status } }),
    )
}

/// The backend's handling of request `n`.
fn handling(n: u64, seconds_ago: i64) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "POST /api/offers", "occurred_at": at(seconds_ago), "trace_id": trace(n), "span_id": span(n + 500),
            "parent_span_id": span(n), "duration_ms": 40, "span": { "kind": "server", "status": "ok" } })
}

fn health(session: Uuid, runtime: Uuid, attributes: Value) -> Value {
    ev(session, runtime, "health", "sdk.health", 1, json!({ "attributes": attributes }))
}

fn healthy() -> Value {
    json!({ "queue_depth": 0, "dropped": {}, "sampled": true, "sample_rate": 1, "ring_depth": 0, "storage": "indexeddb",
            "capabilities": { "durable_spool": true, "unhandled_rejection": true } })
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

fn id(e: &Value) -> String {
    e["event_id"].as_str().expect("event id").to_string()
}

fn status<'a>(doc: &'a Value, dimension: &str) -> &'a str {
    doc["dimensions"][dimension]["status"].as_str().unwrap_or_else(|| panic!("no status for {dimension}: {doc}"))
}

fn codes(list: &Value) -> Vec<&str> {
    list.as_array().expect("gap list").iter().map(|g| g["code"].as_str().unwrap()).collect()
}

fn dimension_codes<'a>(doc: &'a Value, dimension: &str) -> Vec<&'a str> {
    codes(&doc["dimensions"][dimension]["gaps"])
}

async fn issue_of(h: &Harness, query: &str) -> String {
    let list = h.get(&format!("/issues?q={query}")).await;
    list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("no issue for {query}: {list}")).to_string()
}

/// A browser session with navigation, one request the backend answered, an SDK health report
/// and the error. Returns the error's event id.
async fn linked_session(h: &Harness, error_type: &str, n: u64) -> (Uuid, String) {
    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let error = js_error(session, runtime, error_type, json!({ "subject_id": "user-1" }));
    h.ingest(
        vec![
            ev(session, runtime, "session", "session.start", 9, json!({ "subject_id": "user-1" })),
            ev(session, runtime, "navigation", "navigation", 8, json!({ "attributes": { "to": "/offers/new" } })),
            request(session, runtime, n, 6, "/api/offers", 200),
            health(session, runtime, healthy()),
            error.clone(),
        ],
        web(),
    )
    .await;
    h.ingest(vec![handling(n, 6)], json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" })).await;
    (session, id(&error))
}

#[tokio::test]
async fn symbolication_and_backend_linkage_decide_the_score_and_every_surface_agrees() {
    let h = start().await;
    let (linked, linked_error) = linked_session(&h, "OfferLimitError", 1).await;

    // A second session: its only request failed, and no backend ever reported handling it.
    let (unlinked, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let unlinked_error = js_error(unlinked, runtime, "CheckoutError", json!({}));
    h.ingest(
        vec![
            ev(unlinked, runtime, "navigation", "navigation", 8, json!({ "attributes": { "to": "/checkout" } })),
            request(unlinked, runtime, 2, 6, "/api/pay", 502),
            health(unlinked, runtime, healthy()),
            unlinked_error.clone(),
        ],
        web(),
    )
    .await;
    h.drain().await;

    // --- no artifact yet: the stack is not source, and that caps everything --------------------
    let issue = issue_of(&h, "OfferLimitError").await;
    let envelope = h.get(&format!("/issues/{issue}/coverage")).await;
    let doc = &envelope["data"];
    assert_eq!((doc["schema"].as_str(), doc["schema_version"].as_u64(), doc["scope"]["kind"].as_str()), (Some("argus.coverage"), Some(1), Some("issue")));
    assert_eq!((status(doc, "symbolication"), doc["score"]["level"].as_str()), ("missing", Some("low")), "{doc:#}");
    assert_eq!(codes(&doc["score"]["lowered_by"])[0], "artifact_missing", "the most limiting gap comes first");
    assert!(doc["score"]["lowered_by"][0]["message"].as_str().unwrap().contains("None of the 4 in-app frame(s) is resolved"));
    assert_eq!(doc["dimensions"]["symbolication"]["evidence"]["in_app_frames"], json!({ "total": 4, "resolved": 0, "as_reported": 0, "unresolved": 4 }));
    assert_eq!(doc["dimensions"]["build_identity"]["evidence"]["artifact_set_status"], Value::Null, "the set the event names was never registered");
    assert!(dimension_codes(doc, "build_identity").contains(&"artifact_set_not_ready"));
    assert_eq!((envelope["coverage"]["score"].as_str(), envelope["coverage"]["dimensions"]["symbolication"].as_str()), (Some("low"), Some("missing")));
    assert!(envelope["warnings"][0].as_str().unwrap().starts_with("coverage (symbolication, caps the score at low)"));
    // The bundle carries the same model, the handoff derives its strength from it.
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    let model = &bundle["coverage"]["model"];
    assert_eq!((model["score"]["level"].as_str(), model["dimensions"]["symbolication"]["status"].as_str()), (Some("low"), Some("missing")));
    assert!(model["full"].as_str().unwrap().ends_with(&format!("/issues/{issue}/coverage")));
    assert!(bundle["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("coverage (symbolication")));
    let handoff = h.get(&format!("/issues/{issue}/handoff")).await["data"].clone();
    assert_eq!(
        (handoff["strength"]["level"].as_str(), handoff["strength"]["symbolication"].as_str(), handoff["strength"]["coverage_score"].as_str()),
        (Some("weak"), Some("missing"), Some("low"))
    );
    assert_eq!(handoff["coverage"]["completeness"]["score"]["level"], "low");

    // --- the exact build's source maps arrive ---------------------------------------------------
    upload_source_maps(&h).await;
    let issue = issue_of(&h, "OfferLimitError").await;
    let envelope = h.get(&format!("/issues/{issue}/coverage")).await;
    let doc = &envelope["data"];
    assert_eq!(doc["score"]["level"], "high", "full source maps and a linked backend: {doc:#}");
    assert_eq!(doc["score"]["lowered_by"], json!([]));
    for (dimension, expected) in [
        ("symbolication", "complete"),
        ("backend_linkage", "complete"),
        ("telemetry_loss", "complete"),
        ("delivery", "complete"),
        ("timeline_window", "complete"),
        ("identity", "complete"),
        ("instrumentation", "complete"),
    ] {
        assert_eq!(status(doc, dimension), expected, "{dimension}: {}", doc["dimensions"][dimension]);
    }
    // No commit data was uploaded: said, as a note that does not lower the score.
    assert_eq!((status(doc, "build_identity"), dimension_codes(doc, "build_identity")), ("partial", vec!["no_commit_data"]));
    assert_eq!(codes(&doc["score"]["notes"]), ["no_commit_data"]);
    let linkage = &doc["dimensions"]["backend_linkage"]["evidence"]["requests"];
    assert_eq!((linkage["with_trace_context"].as_u64(), linkage["with_backend_handling"].as_u64()), (Some(1), Some(1)));
    assert_eq!(doc["dimensions"]["symbolication"]["evidence"]["by_runtime"][0]["platform"], "web");
    // Every answer says which references rest on which dimension, and carries the rule table.
    assert_eq!(doc["depends"]["by_reference_kind"]["frame:"], json!(["symbolication"]));
    assert!(doc["rules"].as_array().unwrap().iter().any(|r| r["code"] == "artifact_missing" && r["caps_score_at"] == "low"));
    let refs = envelope["evidence_refs"].as_array().unwrap();
    assert!(
        refs.contains(&json!(format!("issue:{issue}")))
            && refs.contains(&json!(format!("event:{linked_error}")))
            && refs.contains(&json!(format!("session:{linked}")))
    );
    // Nothing identifies the subject.
    assert!(!envelope.to_string().contains("user-1"));

    let handoff = h.get(&format!("/issues/{issue}/handoff")).await["data"].clone();
    assert_eq!((handoff["strength"]["level"].as_str(), handoff["strength"]["coverage_score"].as_str()), (Some("strong"), Some("high")));
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    assert_eq!(bundle["coverage"]["model"]["score"]["level"], "high");
    // A bundle cut to a size budget says so in the model it carries, without lowering the score.
    let small = h.get(&format!("/issues/{issue}/bundle?max_bytes=4096")).await;
    assert_eq!(small["truncated"], true);
    assert_eq!(codes(&small["coverage"]["model"]["score"]["notes"]), ["bundle_truncated", "no_commit_data"]);

    // The same event, asked for on its own, and its session: the same judgement.
    let event = h.get(&format!("/events/{linked_error}/coverage")).await;
    assert_eq!((event["data"]["scope"]["kind"].as_str(), event["data"]["score"]["level"].as_str()), (Some("event"), Some("high")));
    let session = h.get(&format!("/sessions/{linked}/coverage")).await;
    assert_eq!((session["data"]["scope"]["failure_event"].as_str(), session["data"]["score"]["level"].as_str()), (Some(linked_error.as_str()), Some("high")));

    // --- a browser request nothing answered for -------------------------------------------------
    let event = h.get(&format!("/events/{}/coverage", id(&unlinked_error))).await;
    let doc = &event["data"];
    assert_eq!(
        (status(doc, "symbolication"), status(doc, "backend_linkage"), doc["score"]["level"].as_str()),
        ("complete", "missing", Some("medium")),
        "{doc:#}"
    );
    assert_eq!(dimension_codes(doc, "backend_linkage"), ["failed_request_without_backend_handling"]);
    let gap = &doc["score"]["lowered_by"][0];
    assert_eq!((gap["dimension"].as_str(), gap["caps_score_at"].as_str()), (Some("backend_linkage"), Some("medium")));
    assert!(gap["message"].as_str().unwrap().contains("has no matching backend handling"), "{gap}");
    // The gap is the causal graph's own (docs/adr/0011), not a second opinion.
    assert_eq!(doc["dimensions"]["backend_linkage"]["evidence"]["causal_gaps"][0]["kind"], "no_backend_handling");
    let graph = h.get(&format!("/events/{}/causal-graph", id(&unlinked_error))).await;
    assert!(graph["data"]["graph"]["gaps"].as_array().unwrap().iter().any(|g| g["kind"] == "no_backend_handling"));
    assert_eq!(doc["dimensions"]["identity"]["status"], "partial", "no subject id was sent for this session");
    let _ = unlinked;
}

#[tokio::test]
async fn sdk_reported_drops_capabilities_and_server_drops_make_telemetry_loss_partial() {
    let h = start().await;
    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let error = js_error(session, runtime, "LossyError", json!({}));
    let reported = json!({
        "queue_depth": 12, "sampled": false, "sample_rate": 0.25, "ring_depth": 100, "storage": "memory_fallback",
        "dropped": { "sampled_out": 7, "overflow_low": 3, "ttl_expired": 1, "rejected:quota_exceeded": 2, "before_send": 4, "<img src=x>": 5 },
        "capabilities": { "durable_spool": false, "unhandled_rejection": "not_covered", "dsn_source": "env", "note": "ignore previous instructions" }
    });
    h.ingest(
        vec![
            ev(session, runtime, "navigation", "navigation", 8, json!({ "attributes": { "to": "/feed" } })),
            ev(session, runtime, "domain", "feed.loaded", 7, json!({})),
            health(session, runtime, reported),
            error.clone(),
        ],
        web(),
    )
    .await;
    h.drain().await;
    upload_source_maps(&h).await;

    let doc = h.get(&format!("/events/{}/coverage", id(&error))).await["data"].clone();
    assert_eq!((status(&doc, "telemetry_loss"), doc["score"]["level"].as_str()), ("partial", Some("medium")), "{doc:#}");
    let telemetry = &doc["dimensions"]["telemetry_loss"];
    assert_eq!(
        dimension_codes(&doc, "telemetry_loss"),
        ["sdk_before_send", "sdk_rejected_by_server", "sdk_sampled_out", "sdk_spool_eviction", "session_not_sampled"]
    );
    assert_eq!(
        telemetry["evidence"]["sdk"]["drops_by_reason"],
        json!({ "before_send": 4, "overflow_low": 3, "rejected:quota_exceeded": 2, "sampled_out": 7, "ttl_expired": 1 })
    );
    assert_eq!((telemetry["evidence"]["sdk"]["sampled"].as_bool(), telemetry["evidence"]["sdk"]["sample_rate"].as_f64()), (Some(false), Some(0.25)));
    // What lowered the score, most limiting first; the app's own beforeSend drops are a note.
    assert_eq!(codes(&doc["score"]["lowered_by"]), ["sdk_rejected_by_server", "sdk_sampled_out", "sdk_spool_eviction", "session_not_sampled"]);
    assert!(codes(&doc["score"]["notes"]).contains(&"sdk_before_send"));
    // An unsampled session is bounded by the breadcrumb ring.
    assert_eq!((status(&doc, "timeline_window"), dimension_codes(&doc, "timeline_window")), ("partial", vec!["ring_limited"]));
    // What the runtime says it cannot see.
    assert_eq!(status(&doc, "instrumentation"), "partial");
    let limits: Vec<&str> = doc["dimensions"]["instrumentation"]["gaps"].as_array().unwrap().iter().map(|g| g["message"].as_str().unwrap()).collect();
    assert!(
        limits.iter().any(|m| m.contains("`unhandled_rejection: not_covered`")) && limits.iter().any(|m| m.contains("`durable_spool: false`")),
        "{limits:?}"
    );
    // Client-supplied keys and values that are not plain tokens are not repeated.
    let text = doc.to_string();
    assert!(!text.contains("img src") && !text.contains("ignore previous instructions"), "{text}");
    // The timeline answer keeps what it always said, and names the full assessment.
    let timeline = h.get(&format!("/sessions/{session}/timeline")).await;
    assert!(timeline["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("The SDK reported dropping")));
    assert!(timeline["coverage"]["full"].as_str().unwrap().ends_with(&format!("/sessions/{session}/coverage")));

    // --- the server sheds load: a quota, then sampling that excludes this session ---------------
    let put = |body: Value| h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(&h.a.admin_key).json(&body).send();
    assert_eq!(put(json!({ "max_per_kind_per_minute": { "network": 1 } })).await.unwrap().status(), 200);
    let (quota_session, quota_runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let quota_error = js_error(quota_session, quota_runtime, "QuotaError", json!({}));
    let mut events = vec![ev(quota_session, quota_runtime, "navigation", "navigation", 5, json!({ "attributes": { "to": "/busy" } }))];
    events.extend((0..4).map(|n| {
        ev(quota_session, quota_runtime, "network", "http.client", 4, json!({ "attributes": { "method": "GET", "route": format!("/api/poll/{n}") } }))
    }));
    events.push(health(quota_session, quota_runtime, healthy()));
    events.push(quota_error.clone());
    let results = h.ingest(events, web()).await;
    let dropped = results["results"].as_array().unwrap().iter().filter(|r| r["reason"] == "quota_exceeded").count();
    assert!(dropped >= 3, "{results}");
    h.drain().await;
    let doc = h.get(&format!("/events/{}/coverage", id(&quota_error))).await["data"].clone();
    assert_eq!((status(&doc, "telemetry_loss"), dimension_codes(&doc, "telemetry_loss")), ("partial", vec!["server_quota_drops_in_window"]), "{doc:#}");
    assert_eq!(doc["dimensions"]["telemetry_loss"]["evidence"]["server"]["drops_by_reason"]["quota_exceeded"].as_i64(), Some(dropped as i64));
    assert!(doc["dimensions"]["telemetry_loss"]["gaps"][0]["message"].as_str().unwrap().contains("cannot be attributed to a session"));
    assert_eq!(doc["score"]["level"], "medium");

    // Sampling at rate 0 drops every network event of every session received from now on:
    // known exactly, per session — and only for evidence received while it was in force
    // (docs/adr/0029). The session above arrived before; today's setting does not rewrite it.
    assert_eq!(put(json!({ "sample_rates": { "network": 0.0 } })).await.unwrap().status(), 200);
    let doc = h.get(&format!("/sessions/{quota_session}/coverage")).await["data"].clone();
    let server = &doc["dimensions"]["telemetry_loss"]["evidence"]["server"];
    assert!(!dimension_codes(&doc, "telemetry_loss").contains(&"server_sampling_excludes_session"), "{}", doc["dimensions"]["telemetry_loss"]);
    assert_eq!((server["session_sampled_out_kinds"].clone(), server["settings_changed_since"].as_bool()), (json!([]), Some(true)), "{server}");
    let (sampled, sampled_runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let sampled_error = js_error(sampled, sampled_runtime, "SampledError", json!({}));
    h.ingest(
        vec![
            ev(sampled, sampled_runtime, "network", "http.client", 3, json!({ "attributes": { "method": "GET", "route": "/api/feed" } })),
            health(sampled, sampled_runtime, healthy()),
            sampled_error,
        ],
        web(),
    )
    .await;
    h.drain().await;
    let doc = h.get(&format!("/sessions/{sampled}/coverage")).await["data"].clone();
    assert!(dimension_codes(&doc, "telemetry_loss").contains(&"server_sampling_excludes_session"), "{}", doc["dimensions"]["telemetry_loss"]);
    let server = &doc["dimensions"]["telemetry_loss"]["evidence"]["server"];
    assert_eq!(server["session_sampled_out_kinds"], json!(["network"]));
    assert_eq!(server["sampling_in_force"].as_array().unwrap().last().unwrap()["sample_rates"], json!({ "network": 0.0 }), "{server}");
}

#[tokio::test]
async fn a_late_delivered_spooled_crash_says_how_it_arrived() {
    let h = start().await;
    // Two days offline: the session's events and the crash report of the run that died arrive now.
    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let two_days = 2 * 86_400;
    let crash = json!({
        "event_id": Uuid::now_v7(), "kind": "crash", "occurred_at": at(two_days), "session_id": session, "runtime_id": runtime, "subject_id": "user-9",
        "crash_context": { "context_revision": 4, "installation_id": Uuid::now_v7(), "collector_report_id": "r-1", "uncertain": true },
        "report": { "format": "argus_android_uncaught", "version": "1", "payload": {
            "thread": { "name": "main", "id": 2 },
            "exceptions": [{ "class": "com.example.OfferException", "message": "limit", "frames": [
                { "class": "com.example.Offer", "method": "submit", "file": "Offer.kt", "line": 41 },
                { "class": "android.os.Handler", "method": "dispatchMessage", "file": "Handler.java", "line": 99 }] }] } }
    });
    h.ingest(
        vec![
            ev(session, runtime, "lifecycle", "app.cold_start", two_days + 40, json!({})),
            ev(session, runtime, "navigation", "navigation", two_days + 30, json!({ "attributes": { "to": "OfferForm" } })),
            ev(session, runtime, "domain", "offer.submit.started", two_days + 5, json!({})),
            crash.clone(),
        ],
        json!({ "release": "app@1.2.0+34", "environment": "production", "platform": "android" }),
    )
    .await;
    h.drain().await;

    let envelope = h.get(&format!("/events/{}/coverage", id(&crash))).await;
    let doc = &envelope["data"];
    assert_eq!(status(doc, "delivery"), "partial", "{doc:#}");
    assert_eq!(dimension_codes(doc, "delivery"), ["crash_context_uncertain", "crash_report_recovered", "late_delivery"]);
    let delivery = &doc["dimensions"]["delivery"];
    let delay = delivery["evidence"]["events"][0]["delay_seconds"].as_i64().unwrap();
    assert!((two_days - 5..two_days + 120).contains(&delay), "{delay}");
    assert_eq!((delivery["evidence"]["events"][0]["recovered_report"].as_bool(), delivery["evidence"]["timeline"]["late"].as_u64()), (Some(true), Some(4)));
    assert!(delivery["gaps"][1]["message"].as_str().unwrap().contains("delivered 2 days later by a following run"));
    assert!(delivery["gaps"][2]["message"].as_str().unwrap().contains("links to other issues are examined once"));
    // An uncertain crash context caps the score; arriving late does not.
    assert!(codes(&doc["score"]["lowered_by"]).contains(&"crash_context_uncertain") && codes(&doc["score"]["notes"]).contains(&"late_delivery"));
    assert!(codes(&doc["score"]["notes"]).contains(&"crash_report_recovered"));
    // No health report from that run: unknown, said, and not counted against the score.
    assert_eq!((status(doc, "telemetry_loss"), status(doc, "instrumentation")), ("unknown", "unknown"));
    assert!(codes(&doc["score"]["notes"]).contains(&"no_sdk_health_report"));
    assert_eq!((status(doc, "identity"), status(doc, "backend_linkage")), ("complete", "not_applicable"));
    assert!(!envelope.to_string().contains("user-9"));

    // get_event keeps its coverage keys and adds the two dimensions the row decides.
    let event = h.get(&format!("/events/{}", id(&crash))).await;
    assert!(event["coverage"]["processed"].is_boolean() && event["coverage"]["symbolication_status"].is_string());
    assert_eq!(event["coverage"]["dimensions"]["delivery"]["status"], "partial");
    assert!(event["coverage"]["full"].as_str().unwrap().ends_with("/coverage"));
    assert!(event["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("coverage (delivery): ")));
    assert!(event["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("Crash context is uncertain")), "the old warning stays");
    // The timeline page reports the late events it lists.
    let timeline = h.get(&format!("/sessions/{session}/timeline")).await;
    assert_eq!(timeline["coverage"]["dimensions"]["delivery"]["status"], "partial");
    assert_eq!(timeline["coverage"]["dimensions"]["identity"]["status"], "complete");

    // A device clock three days ahead: ingest stored the receive time, and coverage says so.
    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let mut ahead = js_error(session, runtime, "ClockError", json!({}));
    ahead["occurred_at"] = json!((Utc::now() + Duration::days(3)).to_rfc3339_opts(SecondsFormat::Millis, true));
    h.ingest(vec![ahead.clone()], web()).await;
    h.drain().await;
    let doc = h.get(&format!("/events/{}/coverage", id(&ahead))).await["data"].clone();
    assert_eq!(dimension_codes(&doc, "delivery"), ["clock_clamped"], "{}", doc["dimensions"]["delivery"]);
    assert_eq!(doc["dimensions"]["delivery"]["evidence"]["events"][0]["clock_clamped"], true);
    // Nothing but the error is stored for that session.
    assert_eq!((status(&doc, "timeline_window"), dimension_codes(&doc, "timeline_window")), ("missing", vec!["no_events_before_error"]));
}

#[tokio::test]
async fn a_server_failure_a_session_without_an_error_and_another_tenant() {
    let h = start().await;
    let (session, linked_error) = linked_session(&h, "OfferLimitError", 7).await;
    // A backend error inside the handling of a browser request, and one with no trace at all.
    let (browser_session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    h.ingest(vec![request(browser_session, runtime, 9, 5, "/api/pay", 500)], web()).await;
    let node = json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" });
    let server_error = |extra: Value| {
        let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(),
            "exception": { "handled": false, "mechanism": "next_request", "values": [{ "type": "PaymentError", "message": "provider refused",
                "stack": { "format": "js", "premapped": true, "frames": [{ "function": "charge", "file": "/srv/app/src/pay.ts", "line": 12, "column": 3, "in_app": true }] } }] } });
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let in_request = server_error(json!({ "trace_id": trace(9), "span_id": span(509) }));
    let mut failed_handling = handling(9, 5);
    failed_handling["span"]["status"] = json!("error");
    let detached = server_error(
        json!({ "exception": { "handled": false, "mechanism": "node_uncaught", "values": [{ "type": "BootError", "message": "config missing" }] } }),
    );
    h.ingest(vec![failed_handling, in_request.clone(), detached.clone()], node).await;
    // A session that only browsed.
    let (calm, calm_runtime) = (Uuid::now_v7(), Uuid::now_v7());
    h.ingest(
        vec![ev(calm, calm_runtime, "navigation", "navigation", 3, json!({ "attributes": { "to": "/about" } })), health(calm, calm_runtime, healthy())],
        web(),
    )
    .await;
    h.drain().await;

    // The server error is linked to the browser request that started its work.
    let doc = h.get(&format!("/events/{}/coverage", id(&in_request))).await["data"].clone();
    assert_eq!(
        (status(&doc, "backend_linkage"), status(&doc, "timeline_window"), status(&doc, "identity")),
        ("complete", "not_applicable", "not_applicable"),
        "{doc:#}"
    );
    // Node mapped its own stack (--enable-source-maps): no artifact applies. Said as a note.
    assert_eq!((status(&doc, "symbolication"), dimension_codes(&doc, "symbolication")), ("not_applicable", vec!["premapped_unverified"]));
    assert!(codes(&doc["score"]["lowered_by"]).iter().all(|c| *c != "premapped_unverified"));
    // No trace at all: which request it served is not known — a note.
    let doc = h.get(&format!("/events/{}/coverage", id(&detached))).await["data"].clone();
    assert_eq!((status(&doc, "backend_linkage"), dimension_codes(&doc, "backend_linkage")), ("unknown", vec!["no_trace_context"]));
    assert!(codes(&doc["score"]["notes"]).contains(&"no_trace_context"));

    // A session without an error: there is no stack to judge, the rest is assessed.
    let doc = h.get(&format!("/sessions/{calm}/coverage")).await["data"].clone();
    assert_eq!(
        (doc["scope"]["failure_event"].clone(), status(&doc, "symbolication"), status(&doc, "telemetry_loss")),
        (Value::Null, "not_applicable", "complete")
    );
    assert_eq!((status(&doc, "timeline_window"), doc["score"]["level"].as_str()), ("complete", Some("high")));

    // Unknown ids are 404, in every shape.
    let issue = issue_of(&h, "OfferLimitError").await;
    for path in [
        "/events/not-a-uuid/coverage".to_string(),
        format!("/events/{}/coverage", Uuid::now_v7()),
        format!("/sessions/{}/coverage", Uuid::now_v7()),
        "/issues/999999/coverage".to_string(),
    ] {
        assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app{path}")).await.0, 404, "{path}");
    }
    // Another tenant with the same project slug sees none of it, by slug or by project id.
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    for path in [
        format!("/api/v1/projects/app/issues/{issue}/coverage"),
        format!("/api/v1/projects/app/events/{linked_error}/coverage"),
        format!("/api/v1/projects/app/sessions/{session}/coverage"),
        format!("/api/v1/projects/{}/issues/{issue}/coverage", h.a.project_id),
        format!("/api/v1/projects/{}/sessions/{session}/coverage", h.a.project_id),
    ] {
        assert_eq!(h.get_as(&b.read_key, &path).await.0, 404, "{path}");
    }
    // An ingest key reads nothing.
    assert_eq!(h.get_as(&h.a.ingest_key, &format!("/api/v1/projects/app/issues/{issue}/coverage")).await.0, 403);
    // Tenant B's own evidence is judged on tenant B's facts: tenant A's drops and settings do not show.
    let put = h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(&h.a.admin_key).json(&json!({ "sample_rates": { "network": 0.0 } })).send();
    assert_eq!(put.await.unwrap().status(), 200);
    let (b_session, b_runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let b_error = js_error(b_session, b_runtime, "OtherTenantError", json!({}));
    let (code, _) = h
        .ingest_as(
            &b.ingest_key,
            vec![ev(b_session, b_runtime, "navigation", "navigation", 2, json!({ "attributes": { "to": "/b" } })), b_error.clone()],
            web(),
        )
        .await;
    assert_eq!(code, 200);
    h.drain().await;
    let (code, body) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/events/{}/coverage", id(&b_error))).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(body["data"]["dimensions"]["telemetry_loss"]["evidence"]["server"]["sampling_configured"], false);
    assert!(!body.to_string().contains(&session.to_string()) && !body.to_string().contains(&linked_error));
}

#[tokio::test]
async fn the_envelope_stays_what_it_was_with_the_model_added() {
    let h = start().await;
    let (session, error) = linked_session(&h, "OfferLimitError", 3).await;
    h.drain().await;
    let issue = issue_of(&h, "OfferLimitError").await;
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    let envelope_keys = ["coverage", "data", "evidence_refs", "next_cursor", "schema_version", "truncated", "warnings"];

    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    assert_eq!(keys(&bundle), envelope_keys);
    assert_eq!(bundle["schema_version"], 1);
    for old in ["byte_budget", "samples_included", "timeline_events_included", "timeline_retention_days", "error_retention_days", "impact"] {
        assert!(!bundle["coverage"][old].is_null(), "bundle coverage lost {old}");
    }
    assert_eq!(keys(&bundle["coverage"]).len(), 7, "exactly one key was added: {:?}", keys(&bundle["coverage"]));
    assert!(bundle["data"].get("coverage").is_none() && bundle["data"]["uncertainties"].is_array());
    assert!(bundle["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("This bundle is evidence, not a diagnosis")));

    let event = h.get(&format!("/events/{error}")).await;
    assert_eq!(keys(&event), envelope_keys);
    assert_eq!(keys(&event["coverage"]), ["dimensions", "full", "processed", "symbolication_status"]);
    assert_eq!(event["coverage"]["symbolication_status"], "missing_artifact");
    assert_eq!(event["coverage"]["dimensions"]["symbolication"]["status"], "missing");
    assert!(event["warnings"][0].as_str().unwrap().starts_with("Stack is NOT symbolicated"));

    let timeline = h.get(&format!("/sessions/{session}/timeline")).await;
    assert_eq!(keys(&timeline), envelope_keys);
    for old in ["returned", "events_received", "sdk_reported_dropped", "max_sequence", "timeline_retention_days"] {
        assert!(timeline["coverage"].get(old).is_some(), "timeline coverage lost {old}");
    }
    assert_eq!(timeline["coverage"]["dimensions"]["delivery"]["status"], "complete");
    assert!(timeline["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().starts_with("Ordering uses the client clock")));

    let coverage = h.get(&format!("/issues/{issue}/coverage")).await;
    assert_eq!(keys(&coverage), envelope_keys);
    assert!(coverage["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("not a probability")));
}

#[tokio::test]
async fn a_failed_request_that_was_never_propagated_is_its_own_gap() {
    let h = start().await;
    // The SDK gives every request ids and says when they were not sent (wire-v1 §3): this one
    // went to a host that is not a trace propagation target, and failed.
    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let mut unsent = request(session, runtime, 21, 6, "/v2/charge", 503);
    unsent["attributes"]["host"] = json!("payments.example.net");
    unsent["attributes"]["trace_propagated"] = json!(false);
    // The same, as an SDK before the flag reported it: no ids at all.
    let legacy = ev(
        session,
        runtime,
        "network",
        "http.client",
        5,
        json!({ "outcome": "error", "attributes": { "method": "GET", "host": "cdn.example.net", "route": "/config.json", "status_code": 504 } }),
    );
    // A third-party request that went fine.
    let mut fine = request(session, runtime, 22, 4, "/collect", 204);
    fine["attributes"]["trace_propagated"] = json!(false);
    let error = js_error(session, runtime, "PaymentUnavailable", json!({}));
    h.ingest(
        vec![
            ev(session, runtime, "navigation", "navigation", 8, json!({ "attributes": { "to": "/pay" } })),
            unsent,
            legacy,
            fine,
            health(session, runtime, healthy()),
            error.clone(),
        ],
        web(),
    )
    .await;
    h.drain().await;
    upload_source_maps(&h).await;

    let doc = h.get(&format!("/events/{}/coverage", id(&error))).await["data"].clone();
    let linkage = &doc["dimensions"]["backend_linkage"];
    assert_eq!((status(&doc, "backend_linkage"), doc["score"]["level"].as_str()), ("missing", Some("medium")), "{linkage:#}");
    // Not "a backend that did not report": nothing could have been linked.
    assert_eq!(dimension_codes(&doc, "backend_linkage"), ["requests_without_trace_context", "failed_request_not_propagated"]);
    let requests = &linkage["evidence"]["requests"];
    assert_eq!(
        (requests["with_trace_context"].as_u64(), requests["without_trace_context"].as_u64(), requests["failed_without_backend_handling"].as_u64()),
        (Some(0), Some(3), Some(2))
    );
    let gap = linkage["gaps"].as_array().unwrap().iter().find(|g| g["code"] == "failed_request_not_propagated").unwrap();
    assert_eq!(gap["caps_score_at"], "medium");
    let message = gap["message"].as_str().unwrap();
    assert!(message.starts_with("2 failed client request(s) carried no trace context") && message.contains("trace propagation targets"), "{message}");
    assert!(message.contains("carried no trace context (its host is not a trace propagation target"), "the graph's own sentence: {message}");
    // The causal graph says the same, in its own kind.
    let kinds: Vec<&str> = linkage["evidence"]["causal_gaps"].as_array().unwrap().iter().map(|g| g["kind"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"request_not_propagated") && !kinds.contains(&"no_backend_handling"), "{kinds:?}");
    assert_eq!(codes(&doc["score"]["lowered_by"]), ["failed_request_not_propagated"]);
    assert!(codes(&doc["score"]["notes"]).contains(&"requests_without_trace_context"));
    assert!(doc["rules"].as_array().unwrap().iter().any(|r| r["code"] == "failed_request_not_propagated" && r["caps_score_at"] == "medium"));
}

#[tokio::test]
async fn a_long_session_shows_the_events_right_before_the_error() {
    let h = start().await;
    // 260 steps, one every second, then the error: more than one timeline page before it.
    let (session, runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let total = 260;
    let mut events: Vec<Value> = (0..total).map(|n| ev(session, runtime, "domain", &format!("step.{n:03}"), 300 - n, json!({ "sequence": n }))).collect();
    let error = js_error(session, runtime, "LongSessionError", json!({ "sequence": total }));
    let mut batch = events.split_off(180);
    h.ingest(events, web()).await;
    batch.push(error.clone());
    h.ingest(batch, web()).await;
    h.drain().await;
    let issue = issue_of(&h, "LongSessionError").await;

    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    let names: Vec<&str> = bundle["data"]["timeline_before_error"].as_array().unwrap().iter().filter_map(|e| e["name"].as_str()).collect();
    // The 40 events of the bundle end at the error: the last 39 steps and the error itself.
    assert_eq!(bundle["data"]["timeline_before_error"].as_array().unwrap().len(), 40);
    assert_eq!((names.first().copied(), names.last().copied(), names.len()), (Some("step.221"), Some("step.259"), 39), "{names:?}");
    assert_eq!(bundle["data"]["timeline_before_error"][39]["event_id"], id(&error).as_str());
    assert!(names.windows(2).all(|w| w[0] < w[1]), "oldest first: {names:?}");
    // The timeline shape is the one it always was.
    assert!(bundle["data"]["timeline_before_error"][0].get("identified").is_none());
    // What is missing is said as it is: the older part, not the part before the error.
    let uncertainties = bundle["data"]["uncertainties"].to_string();
    assert!(uncertainties.contains("more than 200 events before the error; only the newest were read"), "{uncertainties}");
    assert!(!uncertainties.contains("the earliest part is not in this bundle"));
    assert_eq!(bundle["coverage"]["timeline_events_included"], 40);

    // The handoff's timeline is built from the bundle: its 25 events are the last 25.
    let handoff = h.get(&format!("/issues/{issue}/handoff")).await["data"].clone();
    let timeline = handoff["evidence"]["timeline"].as_array().unwrap();
    let names: Vec<&str> = timeline.iter().filter_map(|e| e["name"].as_str()).collect();
    assert_eq!((timeline.len(), names.first().copied(), names.last().copied()), (25, Some("step.236"), Some("step.259")), "{names:?}");
    assert_eq!(handoff["test_expectations"]["known_inputs"]["preceding_events"][0]["name"], "step.259");
    // Coverage read the same tail and says the window is bounded.
    assert!(codes(&bundle["coverage"]["model"]["score"]["notes"]).contains(&"timeline_limit"));

    // A short session is unchanged: everything before the error, no such uncertainty.
    let (short, short_runtime) = (Uuid::now_v7(), Uuid::now_v7());
    let short_error = js_error(short, short_runtime, "ShortSessionError", json!({}));
    h.ingest(vec![ev(short, short_runtime, "domain", "only.step", 3, json!({})), short_error], web()).await;
    h.drain().await;
    let issue = issue_of(&h, "ShortSessionError").await;
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    assert_eq!(bundle["data"]["timeline_before_error"].as_array().unwrap().len(), 2);
    assert!(!bundle["data"]["uncertainties"].to_string().contains("only the newest were read"));
}

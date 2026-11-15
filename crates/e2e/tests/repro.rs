//! Reproduction recipe (P3 F9, docs/adr/0014, docs/protocol/repro-v1.md) end to end: real
//! ingest of browser and mobile sessions, the real worker, real Postgres under row level
//! security, the two endpoints in both formats, the checked-in JSON Schema, the handoff's link.

use argus_e2e::{Harness, fixtures, now_iso, schema};
use argus_server::ServerConfig;
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

const RELEASE: &str = "web@2.3.0";
const SET: &str = "web-build-0002";

async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

fn repro_schema() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/protocol/repro-v1.schema.json");
    serde_json::from_slice(&std::fs::read(path).expect("repro schema")).expect("repro schema is JSON")
}

fn assert_valid(doc: &Value) {
    let errors = schema::violations(&repro_schema(), doc);
    assert!(errors.is_empty(), "the recipe violates docs/protocol/repro-v1.schema.json:\n{}\n{doc:#}", errors.join("\n"));
}

fn web() -> Value {
    json!({ "release": RELEASE, "environment": "production", "platform": "web", "artifact_set_id": SET, "device": { "os": "macOS", "os_version": "26.1" } })
}

fn at(seconds_ago: i64) -> String {
    (Utc::now() - Duration::seconds(seconds_ago)).to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn id(e: &Value) -> String {
    e["event_id"].as_str().expect("event id").to_string()
}

/// One browser session as the SDK reports it.
struct Session {
    id: Uuid,
    runtime: Uuid,
    events: Vec<Value>,
    seq: i64,
}

impl Session {
    fn new() -> Session {
        Session { id: Uuid::now_v7(), runtime: Uuid::now_v7(), events: Vec::new(), seq: 0 }
    }

    fn push(&mut self, kind: &str, name: &str, seconds_ago: i64, extra: Value) -> String {
        self.seq += 1;
        let mut e = json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": at(seconds_ago), "session_id": self.id,
                            "runtime_id": self.runtime, "sequence": self.seq });
        for (k, v) in extra.as_object().expect("object") {
            e[k] = v.clone();
        }
        let event_id = id(&e);
        self.events.push(e);
        event_id
    }

    fn navigate(&mut self, seconds_ago: i64, from: Option<&str>, to: &str) -> String {
        self.push("navigation", "navigation", seconds_ago, json!({ "attributes": { "from": from, "to": to } }))
    }

    fn request(&mut self, seconds_ago: i64, method: &str, route: &str, status: u16, extra: Value) -> String {
        let mut body = json!({ "duration_ms": 60, "outcome": if status >= 400 { "error" } else { "ok" },
                               "attributes": { "method": method, "host": "api.example.com", "route": route, "status_code": status } });
        for (k, v) in extra.as_object().expect("object") {
            body[k] = v.clone();
        }
        self.push("network", "http.client", seconds_ago, body)
    }

    /// The minified fixture's real stack, thrown now.
    fn fail(&mut self, error_type: &str, message: &str, extra: Value) -> String {
        let frame =
            |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js?v=3", "line": 1, "column": column });
        let mut e = json!({
            "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": self.id, "runtime_id": self.runtime,
            "attributes": { "listing": "L-42", "password": "hunter2" },
            "exception": { "handled": false, "mechanism": "onerror", "values": [{ "type": error_type, "message": message,
                "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431), frame("<anonymous>", 549)] } }] }
        });
        for (k, v) in extra.as_object().expect("object") {
            e[k] = v.clone();
        }
        let event_id = id(&e);
        self.events.push(e);
        event_id
    }

    async fn send(&mut self, h: &Harness) {
        h.ingest(std::mem::take(&mut self.events), web()).await;
    }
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

async fn issue_of(h: &Harness, query: &str) -> String {
    let list = h.get(&format!("/issues?q={query}")).await;
    list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("no issue for {query}: {list}")).to_string()
}

fn actions(doc: &Value) -> Vec<&str> {
    doc["steps"].as_array().expect("steps").iter().map(|s| s["action"].as_str().unwrap()).collect()
}

/// Listing → offer form → two form steps → submit → the request fails → the error. With a
/// background poll the backend answered cleanly, and values no recipe may repeat.
async fn offer_session(h: &Harness, with_filter_step: bool, shift: i64) -> (Session, Vec<String>) {
    let mut s = Session::new();
    let op = Uuid::now_v7();
    let trace = format!("{:032x}", 0xabc0_0000_u64 + shift as u64);
    let mut refs = Vec::new();
    s.push("session", "session.start", shift + 30, json!({ "subject_id": "user-77" }));
    refs.push(s.navigate(shift + 29, None, "/listings"));
    if with_filter_step {
        refs.push(s.push("domain", "listings.filter_changed", shift + 27, json!({ "attributes": { "city": "Izmir" } })));
    }
    // A read the backend handled without a failure, outside any operation: provably unrelated.
    let poll = s.request(
        shift + 26,
        "GET",
        "/api/notifications",
        200,
        json!({ "trace_id": format!("{:032x}", 0xfeed_0000_u64 + shift as u64), "span_id": "1111111111111111" }),
    );
    refs.push(s.navigate(shift + 25, Some("/listings"), "/listings/88418841884/offer?ref=mail"));
    refs.push(s.push("domain", "offer.form.amount_entered", shift + 20, json!({ "attributes": { "amount": 9500007, "currency": "TRY" } })));
    refs.push(s.push(
        "domain",
        "offer.form.note_entered",
        shift + 15,
        json!({ "attributes": { "note": "call me on 0532 111 22 33", "apiToken": "tok_live_abcdef123456" } }),
    ));
    refs.push(s.push("domain", "offer.submit.started", shift + 10, json!({ "operation_id": op, "attributes": { "listing": "L-42", "critical": true } })));
    refs.push(s.request(
        shift + 9,
        "POST",
        "/api/listings/88418841884/offers",
        500,
        json!({ "trace_id": trace, "span_id": format!("{:016x}", 0xa000 + shift), "operation_id": op }),
    ));
    s.push("domain", "offer.submit.failed", shift + 8, json!({ "operation_id": op, "outcome": "error", "error_code": "OFFER_LIMIT" }));
    let error = s.fail(
        "OfferLimitError",
        "Offer for listing L-42 by ali@example.com exceeds the limit of 9500007",
        // The SDK proved which request this error came from and stamped it with that request's ids.
        json!({ "operation_id": op, "trace_id": trace, "span_id": format!("{:016x}", 0xa000 + shift), "subject_id": "user-77" }),
    );
    s.send(h).await;
    // The poll's backend handling: both sides saw it complete.
    h.ingest(
        vec![json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "GET /api/notifications", "occurred_at": at(shift + 26),
                     "trace_id": format!("{:032x}", 0xfeed_0000_u64 + shift as u64), "span_id": "2222222222222222", "parent_span_id": "1111111111111111",
                     "duration_ms": 12, "span": { "kind": "server", "status": "ok" } })],
        json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" }),
    )
    .await;
    refs.push(error);
    refs.push(poll);
    (s, refs)
}

#[tokio::test]
async fn a_browser_session_becomes_an_ordered_recipe_with_resolving_refs() {
    let h = start().await;
    let (session, refs) = offer_session(&h, false, 0).await;
    h.drain().await;
    upload_source_maps(&h).await;
    let issue = issue_of(&h, "OfferLimitError").await;
    let (error, poll) = (&refs[refs.len() - 2], &refs[refs.len() - 1]);

    let envelope = h.get(&format!("/issues/{issue}/repro")).await;
    let doc = &envelope["data"];
    assert_valid(doc);
    assert_eq!((doc["schema"].as_str(), doc["schema_version"].as_u64(), doc["status"].as_str()), (Some("argus.repro"), Some(1), Some("recipe")));
    assert_eq!(
        (doc["source"]["session_id"].as_str(), doc["source"]["failure_event_id"].as_str()),
        (Some(session.id.to_string().as_str()), Some(error.as_str()))
    );
    assert_eq!(doc["source"]["selected_by"], "richest_of_newest_failing_sessions");

    // Ordered steps, distilled: the failed result is folded into the operation, the poll is gone.
    assert_eq!(
        actions(doc),
        [
            "Open `/listings`",
            "Navigate from `/listings` to `/listings/:id/offer`",
            "Do what makes the app record `offer.form.amount_entered`",
            "Do what makes the app record `offer.form.note_entered`",
            "Start the operation `offer.submit`",
            "The app sends `POST /api/listings/:id/offers` on `api.example.com` — 500 (error)",
        ]
    );
    let steps = doc["steps"].as_array().unwrap();
    assert_eq!((steps[4]["outcome"].as_str(), steps[4]["detail"]["error_code"].as_str()), (Some("failed"), Some("OFFER_LIMIT")));
    assert_eq!(
        (steps[4]["relation_to_failure"].as_str(), steps[5]["relation_to_failure"].as_str(), steps[2]["relation_to_failure"].as_str()),
        (Some("linked_to_failure"), Some("linked_to_failure"), Some("not_linked_to_failure"))
    );
    // Every step names the event it came from, in order, and every ref resolves.
    let step_refs: Vec<String> = steps.iter().map(|s| s["evidence_ref"].as_str().unwrap().trim_start_matches("event:").to_string()).collect();
    assert_eq!(step_refs, refs[..6]);
    for reference in doc["evidence_refs"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|r| r.starts_with("event:")) {
        let (status, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/events/{}", reference.trim_start_matches("event:"))).await;
        assert_eq!(status, 200, "{reference} does not resolve");
    }
    assert!(envelope["evidence_refs"].as_array().unwrap().contains(&json!(format!("session:{}", session.id))));
    // The read both sides saw completing cleanly was dropped as provably unrelated — and listed.
    assert_eq!(doc["denoising"]["dropped"]["provably_unrelated_requests"], 1);
    assert_eq!(doc["denoising"]["dropped"]["provably_unrelated_refs"], json!([format!("event:{poll}")]));

    // The observed failure: resolved source location, the failed request, the operation.
    let failure = &doc["failure"];
    assert_eq!(
        (failure["exception_type"].as_str(), failure["at"]["resolution"].as_str(), failure["operation"].as_str()),
        (Some("OfferLimitError"), Some("resolved"), Some("offer.submit"))
    );
    assert!(failure["at"]["file"].as_str().unwrap().ends_with("offer.ts") && failure["at"]["line"].as_u64().is_some(), "{failure}");
    assert_eq!(
        (
            failure["request"]["status_code"].as_u64(),
            failure["request"]["linked_to_failure"].as_bool(),
            failure["request"]["backend_handling_observed"].as_bool()
        ),
        (Some(500), Some(true), Some(false))
    );
    // The error carries the trace and span id of that request: it is the request the error came
    // from by the SDK's own proof, not merely a failed request nearby.
    assert_eq!(failure["request"]["linked_by"], "error_span");
    assert_eq!(steps[5]["detail"]["source_of_failure"], true);
    assert_eq!(failure["message"], "Offer for listing ‹value› by [email] exceeds the limit of ‹value›");

    // Environment, preconditions, data requirements — abstract.
    let env = &doc["environment"];
    assert_eq!(
        (env["platform"].as_str(), env["runtime_class"].as_str(), env["release"].as_str(), env["os"]["name"].as_str()),
        (Some("web"), Some("browser"), Some(RELEASE), Some("macOS"))
    );
    assert_eq!(
        (env["build"]["artifact_set_id"].as_str(), env["build"]["artifact_set_status"].as_str(), env["build"]["git_sha"].as_str()),
        (Some(SET), Some("ready"), Some("784ad52a"))
    );
    assert_eq!(
        (env["feature_flags"]["status"].as_str(), env["locale"]["status"].as_str(), env["network_changes"]["status"].as_str()),
        (Some("not_captured"), Some("not_captured"), Some("not_captured"))
    );
    let pre = &doc["preconditions"];
    assert_eq!(
        (pre["authentication"].as_str(), pre["entry_route"].as_str(), pre["session_start_in_window"].as_bool()),
        (Some("signed_in"), Some("/listings"), Some(true))
    );
    assert_eq!(pre["prior_navigation"], json!(["/listings", "/listings/:id/offer"]));
    let needs = doc["data_requirements"].to_string();
    assert!(
        needs.contains("test account")
            && needs.contains("`:id` in `/listings/:id/offer`")
            && needs.contains("`amount`, `currency`")
            && needs.contains("`listing`"),
        "{needs}"
    );

    // Honest: single sample, backend unlinked, never "sufficient".
    let confidence = &doc["confidence"];
    assert_eq!((confidence["level"].as_str(), doc["variation"]["status"].as_str()), (Some("medium"), Some("single_sample")));
    let reasons = confidence["reasons"].to_string();
    assert!(reasons.contains("Single sample") && reasons.contains("backend_linkage"), "{reasons}");
    assert_eq!(confidence["coverage"]["dimensions"]["backend_linkage"]["status"], "partial", "the poll was answered, the failing request was not");
    assert!(doc["unknown"][0].as_str().unwrap().starts_with("Whether these steps are sufficient"));
    assert_eq!(doc["expected"]["status"], "not_derivable");
    assert_eq!(
        (envelope["coverage"]["status"].as_str(), envelope["coverage"]["confidence"].as_str(), envelope["coverage"]["steps"].as_u64()),
        (Some("recipe"), Some("medium"), Some(6))
    );

    // No value, id, subject, address or secret of the session entered the document.
    let text = envelope.to_string();
    for leaked in [
        "88418841884",
        "L-42",
        "9500007",
        "TRY",
        "Izmir",
        "111 22 33",
        "tok_live",
        "apiToken",
        "hunter2",
        "ali@example.com",
        "user-77",
        "ref=mail",
        h.a.read_key.as_str(),
    ] {
        assert!(!text.contains(leaked), "{leaked} is in the recipe: {text}");
    }

    // The skeleton: pseudocode with TODOs, every step a comment.
    let skeleton = doc["test_skeleton"]["text"].as_str().unwrap();
    assert_eq!(doc["test_skeleton"]["kind"], "playwright_pseudocode");
    assert!(
        skeleton.contains("NOT a runnable test")
            && skeleton.contains("// Step 5: Start the operation `offer.submit`")
            && skeleton.contains("// TODO: sign in with a test account"),
        "{skeleton}"
    );
    assert!(
        skeleton.lines().filter(|l| l.contains("offer") || l.contains("listings")).all(|l| l.trim_start().starts_with("//")),
        "captured text outside a comment:\n{skeleton}"
    );

    // Markdown: the same content.
    let res = h.http.get(h.url(&format!("/api/v1/projects/app/issues/{issue}/repro?format=markdown"))).bearer_auth(&h.a.read_key).send().await.unwrap();
    assert_eq!((res.status().as_u16(), res.headers()["content-type"].to_str().unwrap()), (200, "text/markdown; charset=utf-8"));
    let markdown = res.text().await.unwrap();
    assert!(
        markdown.starts_with("# Argus reproduction recipe: issue #") && markdown.contains("> **Not a replay.**") && markdown.contains("## Confidence: MEDIUM"),
        "{markdown}"
    );
    assert!(
        markdown.contains("5. Start the operation `offer.submit` — outcome failed · linked to failure") && markdown.contains("## What is not known"),
        "{markdown}"
    );
    assert!(!markdown.contains("L-42") && !markdown.contains("ali@example.com"));
    assert!(markdown.contains("the request the error came from: the error carries its trace and span id"), "{markdown}");
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue}/repro?format=pdf")).await.0, 400);

    // The session endpoint gives the same steps; the issue endpoint accepts the session by name.
    let by_session = h.get(&format!("/sessions/{}/repro", session.id)).await["data"].clone();
    assert_valid(&by_session);
    assert_eq!(
        (actions(&by_session), by_session["source"]["selected_by"].as_str(), by_session["source"]["issue_id"].clone()),
        (actions(doc), Some("session"), Value::Null)
    );
    let named = h.get(&format!("/issues/{issue}/repro?session={}", session.id)).await["data"].clone();
    assert_eq!((named["source"]["selected_by"].as_str(), actions(&named)), (Some("requested_session"), actions(doc)));
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues/{issue}/repro?session={}", Uuid::now_v7())).await.0, 404);

    // The handoff links to the recipe instead of repeating it.
    let handoff = h.get(&format!("/issues/{issue}/handoff")).await["data"].clone();
    let link = &handoff["test_expectations"]["reproduction"];
    assert_eq!((link["status"].as_str(), link["confidence"].as_str(), link["steps"].as_u64()), (Some("recipe"), Some("medium"), Some(6)));
    assert_eq!(link["ref"].as_str().unwrap(), format!("/api/v1/projects/app/issues/{issue}/repro"));
    assert!(
        handoff["test_expectations"]["reproduction"].get("data_requirements").is_none()
            && link["last_step"].as_str().unwrap().starts_with("The app sends `POST")
    );
    assert!(handoff["untrusted"]["fields"].as_array().unwrap().contains(&json!("test_expectations.reproduction.last_step")));
}

#[tokio::test]
async fn steps_common_to_three_failing_sessions_are_told_from_incidental_ones() {
    let h = start().await;
    // Three sessions fail the same way; only the newest also changed a filter first.
    let (_a, _) = offer_session(&h, false, 200).await;
    let (_b, _) = offer_session(&h, false, 100).await;
    let (richest, _) = offer_session(&h, true, 0).await;
    h.drain().await;
    let issue = issue_of(&h, "OfferLimitError").await;

    let doc = h.get(&format!("/issues/{issue}/repro")).await["data"].clone();
    assert_valid(&doc);
    // The session with the most to tell is the one distilled.
    assert_eq!(doc["source"]["session_id"].as_str(), Some(richest.id.to_string().as_str()));
    let variation = &doc["variation"];
    assert_eq!(
        (variation["status"].as_str(), variation["sessions_compared"].as_u64(), variation["sessions"].as_array().unwrap().len()),
        (Some("compared"), Some(3), 3)
    );
    let flags: Vec<(String, Option<bool>)> =
        doc["steps"].as_array().unwrap().iter().map(|s| (s["action"].as_str().unwrap().to_string(), s["in_all_compared_sessions"].as_bool())).collect();
    assert_eq!(flags.len(), 7, "{flags:?}");
    for (action, in_all) in &flags {
        assert_eq!(*in_all, Some(!action.contains("listings.filter_changed")), "{action}");
    }
    assert_eq!(variation["common_steps"].as_array().unwrap().len(), 6);
    assert_eq!(variation["incidental_steps"], json!([{ "n": 2, "action": "Do what makes the app record `listings.filter_changed`", "seen_in_sessions": 1 }]));
    assert_eq!(variation["only_in_other_sessions"], json!([]));
    // Agreement between sessions lifts the single-sample cap; coverage still decides the rest.
    let reasons = doc["confidence"]["reasons"].to_string();
    assert!(!reasons.contains("Single sample"), "{reasons}");
    assert!(variation["note"].as_str().unwrap().contains("Common is not necessary"));
    assert!(!doc.to_string().contains("Izmir"));
}

#[tokio::test]
async fn without_an_earlier_completion_the_expected_result_comes_from_the_flow_statistics() {
    let h = start().await;
    // Other users ran the same operation: 30 completed, 4 failed (the SDK's own events).
    let mut others = Vec::new();
    for i in 0..34 {
        let (session, op) = (Uuid::now_v7(), Uuid::now_v7());
        let result = if i < 30 { ("completed", "ok") } else { ("failed", "error") };
        others.push(json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "offer.submit.started", "occurred_at": at(60), "session_id": session,
                            "operation_id": op, "attributes": { "operation_event": "start" } }));
        others.push(json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": format!("offer.submit.{}", result.0), "occurred_at": at(59),
                            "session_id": session, "operation_id": op, "duration_ms": 800, "outcome": result.1, "attributes": { "operation_event": "result" } }));
    }
    h.ingest(others, web()).await;
    offer_session(&h, false, 0).await;
    h.drain().await;
    let issue = issue_of(&h, "OfferLimitError").await;
    let envelope = h.get(&format!("/issues/{issue}/repro")).await;
    let doc = &envelope["data"];
    assert_valid(doc);
    let e = &doc["expected"];
    assert_eq!((e["status"].as_str(), e["source"].as_str(), e["evidence_ref"].as_str()), (Some("derived"), Some("flow_statistics"), Some("flow:offer.submit")));
    // The failing session's own run is one of the settled runs.
    assert_eq!(
        (e["statistics"]["runs"]["completed"].as_i64(), e["statistics"]["runs"]["settled"].as_i64(), e["statistics"]["environment"].as_str()),
        (Some(30), Some(35), Some("production"))
    );
    assert!(e["statement"].as_str().unwrap().contains("30 of 35 settled runs of the flow in production / web"), "{e}");
    assert!(envelope["evidence_refs"].as_array().unwrap().iter().any(|r| r == "flow:offer.submit"));
    // The markdown says it too.
    let res = h.http.get(h.url(&format!("/api/v1/projects/app/issues/{issue}/repro?format=markdown"))).bearer_auth(&h.a.read_key).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let md = res.text().await.unwrap();
    assert!(md.contains("## Expected behaviour — derived") && md.contains("30 of 35 settled runs"), "{md}");
}

#[tokio::test]
async fn a_thin_timeline_a_server_error_and_a_calm_session_have_no_usable_recipe() {
    let h = start().await;
    // A browser session of which only the session start and the error arrived.
    let mut thin = Session::new();
    thin.push("session", "session.start", 5, json!({}));
    let thin_error = thin.fail("ThinError", "nothing before me", json!({}));
    thin.send(&h).await;
    // A backend error outside any session.
    let server = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(),
        "exception": { "handled": false, "mechanism": "node_uncaught", "values": [{ "type": "BootError", "message": "config missing" }] } });
    h.ingest(vec![server], json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" })).await;
    // A session without any error.
    let mut calm = Session::new();
    calm.navigate(4, None, "/about");
    calm.send(&h).await;
    h.drain().await;

    let issue = issue_of(&h, "ThinError").await;
    let envelope = h.get(&format!("/issues/{issue}/repro")).await;
    let doc = &envelope["data"];
    assert_valid(doc);
    assert_eq!((doc["status"].as_str(), doc["steps"].clone(), doc["test_skeleton"].clone()), (Some("no_usable_recipe"), json!([]), Value::Null));
    assert!(doc["reason"].as_str().unwrap().contains("there is no navigation, lifecycle, domain or network event to distil a step from"), "{}", doc["reason"]);
    assert_eq!(doc["confidence"]["level"], "low");
    // Coverage says the same thing in its own terms, and the failure is still described.
    assert_eq!(doc["confidence"]["coverage"]["dimensions"]["timeline_window"]["status"], "missing");
    assert_eq!(
        (doc["failure"]["exception_type"].as_str(), doc["failure"]["evidence_ref"].as_str()),
        (Some("ThinError"), Some(format!("event:{thin_error}").as_str()))
    );
    assert!(envelope["warnings"][0].as_str().unwrap().starts_with("NO USABLE RECIPE"));
    assert_eq!(envelope["coverage"]["status"], "no_usable_recipe");
    let markdown = h
        .http
        .get(h.url(&format!("/api/v1/projects/app/issues/{issue}/repro?format=markdown")))
        .bearer_auth(&h.a.read_key)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(markdown.contains("## No usable recipe") && !markdown.contains("## Steps"), "{markdown}");

    let issue = issue_of(&h, "BootError").await;
    let doc = h.get(&format!("/issues/{issue}/repro")).await["data"].clone();
    assert_valid(&doc);
    assert_eq!(
        (doc["status"].as_str(), doc["source"]["selected_by"].as_str(), doc["source"]["session_id"].clone()),
        (Some("no_usable_recipe"), Some("no_failing_session_available"), Value::Null)
    );
    assert!(doc["reason"].as_str().unwrap().contains("server runtime outside any session"));
    assert_eq!(doc["environment"]["runtime_class"], "server");

    let doc = h.get(&format!("/sessions/{}/repro", calm.id)).await["data"].clone();
    assert_valid(&doc);
    assert_eq!((doc["status"].as_str(), doc["failure"].clone()), (Some("no_usable_recipe"), Value::Null));
    assert!(doc["reason"].as_str().unwrap().starts_with("No error or crash is stored for this session"));
}

#[tokio::test]
async fn a_mobile_session_gets_a_checklist_and_another_tenant_gets_nothing() {
    let h = start().await;
    let (session, runtime, op_ok, op_bad) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let ev = |kind: &str, name: &str, seconds_ago: i64, extra: Value| {
        let mut e =
            json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": at(seconds_ago), "session_id": session, "runtime_id": runtime });
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let crash = json!({
        "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": session, "runtime_id": runtime, "operation_id": op_bad,
        "exception": { "handled": false, "fatal": true, "mechanism": "errorutils", "values": [{ "type": "TypeError", "message": "undefined is not a function",
            "stack": { "format": "hermes", "frames": [{ "function": "submitOffer", "file": "index.android.bundle", "line": 1, "column": 53211 }] } }] }
    });
    h.ingest(
        vec![
            ev("lifecycle", "app.cold_start", 60, json!({})),
            ev("navigation", "app_start", 59, json!({ "attributes": { "start_type": "cold", "route": "Home" } })),
            ev("navigation", "navigation", 58, json!({ "attributes": { "to": "Home" } })),
            ev("navigation", "navigation", 50, json!({ "attributes": { "from": "Home", "to": "ListingDetail" } })),
            ev("domain", "offer.submit.started", 45, json!({ "operation_id": op_ok })),
            ev("domain", "offer.submit.completed", 44, json!({ "operation_id": op_ok, "outcome": "ok" })),
            ev("lifecycle", "app.background", 30, json!({})),
            ev("lifecycle", "network.offline", 25, json!({})),
            ev("lifecycle", "app.foreground", 20, json!({})),
            ev("domain", "offer.submit.started", 5, json!({ "operation_id": op_bad })),
            crash.clone(),
        ],
        json!({ "release": "app@1.2.0+34", "environment": "production", "platform": "android", "artifact_set_id": "android-ota-9",
                "device": { "os": "Android", "os_version": "15", "model": "Pixel 9", "arch": "arm64-v8a", "api_level": 35 },
                "app": { "version": "1.2.0", "build": "34", "update_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", "is_embedded": false } }),
    )
    .await;
    h.drain().await;

    let envelope = h.get(&format!("/sessions/{session}/repro")).await;
    let doc = &envelope["data"];
    assert_valid(doc);
    assert_eq!(doc["status"], "recipe", "{doc:#}");
    assert_eq!(
        actions(doc),
        [
            "The app starts cold (new process / full page load)",
            "Open `Home`",
            "Navigate from `Home` to `ListingDetail`",
            "Start the operation `offer.submit`",
            "The app goes to the background (tab hidden)",
            "Network state changes: `network.offline`",
            "The app returns to the foreground",
            "Start the operation `offer.submit`",
        ]
    );
    let env = &doc["environment"];
    assert_eq!(
        (env["runtime_class"].as_str(), env["device_class"]["model"].as_str(), env["device_class"]["api_level"].as_u64(), env["os"]["version"].as_str()),
        (Some("mobile"), Some("Pixel 9"), Some(35), Some("15"))
    );
    assert_eq!(
        (env["app"]["build"].as_str(), env["app"]["is_embedded"].as_bool(), env["browser"]["status"].as_str()),
        (Some("34"), Some(false), Some("not_applicable"))
    );
    assert_eq!((env["build"]["artifact_set_id"].as_str(), env["build"]["artifact_set_status"].as_str()), (Some("android-ota-9"), Some("missing")));
    // A network state change is part of the environment when the app reports one.
    assert_eq!(
        (env["network_changes"]["status"].as_str(), env["network_changes"]["changes"][0]["state"].as_str()),
        (Some("captured"), Some("network.offline"))
    );
    assert_eq!(doc["preconditions"]["authentication"], "anonymous");
    // The same operation completed earlier in this session: that is the expected behaviour.
    assert_eq!((doc["expected"]["status"].as_str(), doc["failure"]["operation"].as_str()), (Some("derived"), Some("offer.submit")));
    assert!(doc["expected"]["statement"].as_str().unwrap().contains("`offer.submit` completes"));
    // No artifacts for the bundle: no source location is offered, and the recipe says how sure it is.
    assert_eq!((doc["failure"]["at"].clone(), doc["confidence"]["level"].as_str()), (Value::Null, Some("low")));
    assert!(doc["confidence"]["reasons"].to_string().contains("symbolication"));
    let checklist = &doc["test_skeleton"];
    assert_eq!(checklist["kind"], "manual_checklist");
    let text = checklist["text"].as_str().unwrap();
    assert!(
        text.contains("- [ ] 1. The app starts cold")
            && text.contains("- [ ] 6. Network state changes: `network.offline`")
            && text.contains("- [ ] Expect to observe: TypeError"),
        "{text}"
    );
    assert!(checklist["notice"].as_str().unwrap().contains("never executed"));

    // Tenant isolation: same slug, other tenant — and the wrong kind of key.
    let issue = issue_of(&h, "TypeError").await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    for path in [
        format!("/api/v1/projects/app/issues/{issue}/repro"),
        format!("/api/v1/projects/app/sessions/{session}/repro"),
        format!("/api/v1/projects/app/issues/{issue}/repro?session={session}"),
        format!("/api/v1/projects/{}/sessions/{session}/repro", h.a.project_id),
    ] {
        assert_eq!(h.get_as(&b.read_key, &path).await.0, 404, "{path}");
    }
    assert_eq!(h.get_as(&h.a.ingest_key, &format!("/api/v1/projects/app/issues/{issue}/repro")).await.0, 403);
    for path in ["/sessions/not-a-uuid/repro".to_string(), format!("/sessions/{}/repro", Uuid::now_v7()), "/issues/424242/repro".to_string()] {
        assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app{path}")).await.0, 404, "{path}");
    }
    // A session of tenant B with the same shape is distilled from tenant B's events only.
    let b_session = Uuid::now_v7();
    let b_events = vec![
        json!({ "event_id": Uuid::now_v7(), "kind": "navigation", "name": "navigation", "occurred_at": at(3), "session_id": b_session, "attributes": { "to": "OnlyInB" } }),
        json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": b_session,
                "exception": { "handled": false, "values": [{ "type": "TypeError", "message": "undefined is not a function" }] } }),
    ];
    assert_eq!(h.ingest_as(&b.ingest_key, b_events, json!({ "platform": "android", "release": "app@1.2.0+34" })).await.0, 200);
    h.drain().await;
    let (status, body) = h.get_as(&b.read_key, &format!("/api/v1/projects/app/sessions/{b_session}/repro")).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["steps"].as_array().unwrap().len(), 1);
    assert!(body.to_string().contains("OnlyInB") && !body.to_string().contains("ListingDetail") && !body.to_string().contains(&session.to_string()));
}

/// ADR 0042: the batch the React Native SDK sends (fixtures/wire-compat/react-native-interactions
/// .json, written by packages/sdk-react-native/test/interactions.test.ts) becomes a recipe whose
/// steps are taps and field changes by testID and label, a checklist a person can follow on a
/// phone, and a Maestro flow that is marked as not judged. Hostile mobile targets stay out.
#[tokio::test]
async fn a_react_native_session_becomes_taps_a_checklist_and_a_maestro_flow() {
    let h = start().await;
    let recorded: Value = serde_json::from_slice(&std::fs::read(fixtures().join("wire-compat/react-native-interactions.json")).unwrap()).unwrap();
    let mut batch = recorded["batches"][0].clone();
    batch["batch_id"] = json!(Uuid::now_v7());
    batch["sent_at"] = json!(now_iso());
    let session = Uuid::now_v7();
    batch["defaults"]["session_id"] = json!(session);
    batch["defaults"]["runtime_id"] = json!(Uuid::now_v7());
    // A hostile client's taps in the same session, before the error: a component name that is not
    // one, data where the wording belongs, a test id Maestro would evaluate.
    let cut = batch["events"].as_array().unwrap().iter().position(|e| e["kind"] == "error").unwrap();
    let seq = batch["events"][cut]["sequence"].as_i64().unwrap();
    batch["events"][cut]["sequence"] = json!(seq + 2);
    for (i, target) in [
        json!({ "tag": "Pressable<script>", "name": "Pay 950000 TL", "test_id": "row-88412" }),
        json!({ "tag": "Pressable", "test_id": "${output.x=1}", "name": "Kaydet" }),
    ]
    .into_iter()
    .enumerate()
    {
        let hostile =
            json!({ "kind": "domain", "name": "ui.click", "sequence": seq + i as i64, "attributes": { "argus_recorder": "interaction", "target": target } });
        batch["events"].as_array_mut().unwrap().insert(cut + i, hostile);
    }
    // Fresh ids; one second apart in the order the SDK numbered them, the error now.
    let last = seq + 2;
    for e in batch["events"].as_array_mut().unwrap() {
        e["event_id"] = json!(Uuid::now_v7());
        e["occurred_at"] = json!(at(last - e["sequence"].as_i64().unwrap()));
    }
    let res = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).json(&batch).send().await.unwrap();
    assert_eq!(res.status(), 200);
    h.drain().await;
    let issue = issue_of(&h, "TypeError").await;

    let doc = h.get(&format!("/issues/{issue}/repro")).await["data"].clone();
    assert_valid(&doc);
    assert_eq!(
        actions(&doc),
        [
            "Open `Home`",
            "Tap the button `SAVE`",
            "Navigate from `Home` to `Offer`",
            "Fill the textbox `E-posta` (testID `email`) with a `email` value (9-32 characters)",
            "Tap an unnamed `Pressable` (no testID or label: give it a `testID` to make this step findable)",
            "Tap the button `Send offer` (testID `offer-send`)",
            "Tap the Pressable `Kaydet` (testID `${output.x=1}`)",
        ],
        "{doc:#}"
    );
    // The first hostile tap has nothing that passes the grammar: dropped, not repaired.
    let text = doc.to_string();
    for leaked in ["950000", "88412", "<script>"] {
        assert!(!text.contains(leaked), "{leaked} entered the recipe");
    }
    let checklist = doc["test_skeleton"]["text"].as_str().unwrap();
    assert_eq!(doc["test_skeleton"]["kind"], "manual_checklist");
    assert!(checklist.contains("- [ ] 6. Tap the button `Send offer` (testID `offer-send`)"), "{checklist}");
    assert!(doc["unknown"].to_string().contains("recorded taps"), "{}", doc["unknown"]);

    // The Maestro flow: taps by testID or label, a placeholder for the field, nothing Maestro would evaluate.
    let tests = h.get(&format!("/issues/{issue}/repro/tests")).await["data"].clone();
    let manifest = &tests["manifest"];
    assert_eq!(
        (manifest["status"].as_str(), manifest["layers"][0]["framework"].as_str(), manifest["layers"][0]["judged"].as_bool()),
        (Some("generated"), Some("maestro"), Some(false)),
        "{manifest:#}"
    );
    assert_eq!(tests["test_sha256"], Value::Null, "nothing a run executes: no run can be reported against it");
    let flow = tests["files"].as_array().unwrap().iter().find(|f| f["role"] == "flow").unwrap()["text"].as_str().unwrap().to_string();
    assert!(flow.contains("- tapOn:\n    id: \"email\"\n- inputText: \"aaaa@example.com\""), "{flow}");
    assert!(flow.contains("- tapOn:\n    id: \"offer-send\"\n") && flow.contains("- tapOn: \"SAVE\"\n"), "{flow}");
    assert!(!flow.lines().any(|l| !l.starts_with('#') && l.contains("${output")), "{flow}");
    assert!(flow.contains("NOT judged by Argus"));
    // A test id Maestro would evaluate is never a selector: the tap falls back to its label.
    assert!(flow.contains("- tapOn: \"Kaydet\"\n"), "{flow}");
    assert_eq!(manifest["steps_not_driven"], 1, "the unnamed tap");
}

/// P4 G14: the reproduction context the browser SDK sends (locale, time zone, browser, connection
/// on `device`), from a batch the SDK itself produced (fixtures/wire-compat/browser-device-context
/// .json, written by packages/sdk-browser/test/device.test.ts), reaches the recipe as `captured`
/// with its value, in JSON and Markdown.
#[tokio::test]
async fn the_browser_reproduction_context_reaches_the_recipe() {
    let h = start().await;
    let recorded: Value = serde_json::from_slice(&std::fs::read(fixtures().join("wire-compat/browser-device-context.json")).unwrap()).unwrap();
    let mut batch = recorded["batches"][0].clone();
    batch["batch_id"] = json!(Uuid::now_v7());
    batch["sent_at"] = json!(now_iso());
    batch["defaults"]["session_id"] = json!(Uuid::now_v7());
    // A real browser also names itself and its connection (happy-dom, which recorded the batch, does not).
    batch["defaults"]["device"]["browser"] = json!("Firefox");
    batch["defaults"]["device"]["browser_version"] = json!("133");
    batch["defaults"]["device"]["connection"] = json!("3g");
    for e in batch["events"].as_array_mut().unwrap() {
        e["event_id"] = json!(Uuid::now_v7());
        e["occurred_at"] = json!(now_iso());
    }
    let res = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).json(&batch).send().await.unwrap();
    assert_eq!(res.status(), 200);
    h.drain().await;
    let issue = issue_of(&h, "TypeError").await;
    let envelope = h.get(&format!("/issues/{issue}/repro")).await;
    let doc = &envelope["data"];
    assert_valid(doc);
    let env = &doc["environment"];
    assert_eq!((env["locale"]["status"].as_str(), env["locale"]["value"].as_str()), (Some("captured"), Some("en-US")), "{env:#}");
    assert_eq!((env["timezone"]["status"].as_str(), env["timezone"]["value"].as_str()), (Some("captured"), Some("Europe/Istanbul")));
    assert_eq!((env["browser"]["name"].as_str(), env["browser"]["major_version"].as_str()), (Some("Firefox"), Some("133")));
    assert_eq!((env["connection"]["status"].as_str(), env["connection"]["value"].as_str()), (Some("captured"), Some("3g")));
    let unknown = doc["unknown"].as_array().unwrap().iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n");
    assert!(!unknown.contains("locale and timezone") && !unknown.contains("The browser and its version"), "{unknown}");
    let res = h.http.get(h.url(&format!("/api/v1/projects/app/issues/{issue}/repro?format=markdown"))).bearer_auth(&h.a.read_key).send().await.unwrap();
    let md = res.text().await.unwrap();
    assert!(md.contains("locale: `en-US`") && md.contains("timezone: `Europe/Istanbul`") && md.contains("connection: `3g`"), "{md}");
    assert!(md.contains("## Reproduced: not run"), "{md}");

    // --- the project's reproduction map turns the sketch into a test, and nothing claims a reproduction ---
    assert_eq!((doc["test_skeleton"]["kind"].as_str(), doc["reproduction"]["status"].as_str()), (Some("playwright_pseudocode"), Some("not_run")));
    let missing: Vec<String> = doc["test_skeleton"]["missing_keys"].as_array().unwrap().iter().filter_map(|k| k.as_str().map(str::to_string)).collect();
    assert!(missing.iter().any(|k| k.starts_with("failure:")) && missing.contains(&"failure_assertion".to_string()), "{missing:?}");
    let settings = |key: &str, body: Value| h.http.put(h.url("/api/v1/projects/app/settings/repro")).bearer_auth(key.to_string()).json(&body).send();
    assert_eq!(settings(&h.a.read_key, json!({})).await.unwrap().status(), 403);
    assert_eq!(settings(&h.a.admin_key, json!({ "actions": { "failure": "a\nb" } })).await.unwrap().status(), 400);
    let mut actions = serde_json::Map::new();
    for k in missing.iter().filter(|k| k.contains(':')) {
        actions.insert(k.clone(), json!(if k.starts_with("failure:") { "await page.click('#handled');" } else { "" }));
    }
    let map =
        json!({ "base_url": "http://127.0.0.1:5173", "actions": actions, "failure_assertion": "await page.waitForSelector('text=handled error captured');" });
    assert_eq!(settings(&h.a.admin_key, map).await.unwrap().status(), 200);
    let with_map = h.get(&format!("/issues/{issue}/repro")).await;
    let doc = &with_map["data"];
    assert_valid(doc);
    let t = &doc["test_skeleton"];
    assert_eq!((t["kind"].as_str(), t["missing_keys"].clone()), (Some("playwright_test"), json!([])), "{t:#}");
    let text = t["text"].as_str().unwrap();
    assert!(
        text.contains("const BASE_URL = process.env.BASE_URL ?? 'http://127.0.0.1:5173';") && text.contains("await page.click('#handled');  // key: failure:"),
        "{text}"
    );
    assert!(text.contains("Argus has NOT run it") && !text.contains("TODO"), "{text}");
    assert_eq!(doc["reproduction"]["status"], "not_run", "a runnable test is still not a reproduction");
}

/// ADR 0040: a session the browser SDK recorded with its interactions (fixtures/wire-compat/
/// browser-interactions.json, written by packages/sdk-browser/test/interactions.test.ts) becomes a
/// recipe whose click is a step, then a Playwright regression test and a manifest. A run report
/// is judged by grouping its observed failure like an occurrence: the issue's own failure is
/// `reproduced`, another one `failed_differently`, nothing `passed`, a step that could not be done
/// `blocked`, and only `reproduced` is ever called a reproduction. Hostile recorded text stays
/// data; "run again" is only ever queued for an allow-listed origin.
#[tokio::test]
async fn a_recorded_session_becomes_a_regression_test_and_only_its_own_failure_reproduces_it() {
    let h = start().await;
    let recorded: Value = serde_json::from_slice(&std::fs::read(fixtures().join("wire-compat/browser-interactions.json")).unwrap()).unwrap();
    let mut batch = recorded["batches"][0].clone();
    batch["batch_id"] = json!(Uuid::now_v7());
    batch["sent_at"] = json!(now_iso());
    let session = Uuid::now_v7();
    batch["defaults"]["session_id"] = json!(session);
    let mut failing = Value::Null;
    for e in batch["events"].as_array_mut().unwrap() {
        e["event_id"] = json!(Uuid::now_v7());
        e["occurred_at"] = json!(now_iso());
        if e["kind"] == "error" {
            failing = e.clone();
        }
    }
    // What the generated runtime reports: the SDK's own event with its batch defaults (platform, release, device).
    for (k, v) in batch["defaults"].as_object().unwrap() {
        if failing.get(k).is_none() {
            failing[k] = v.clone();
        }
    }
    // A hostile client's interaction in the same session: every target field made to break out.
    let hostile = json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "ui.click", "occurred_at": now_iso(), "attributes": {
        "argus_recorder": "interaction",
        "target": { "tag": "button", "role": "button", "name": "Pay'); process.exit(1); ('", "test_id": "a\u{2028}require('child_process')",
                    "selector": "#x'),process.exit(1),('" } } });
    let cut = batch["events"].as_array().unwrap().iter().position(|e| e["kind"] == "error").unwrap();
    batch["events"].as_array_mut().unwrap().insert(cut, hostile);
    let res = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).json(&batch).send().await.unwrap();
    assert_eq!(res.status(), 200);
    h.drain().await;
    let issue = issue_of(&h, "TypeError").await;

    // --- the recipe: the click is a step, by role, name, test id and selector -------------------
    let doc = h.get(&format!("/issues/{issue}/repro")).await["data"].clone();
    assert_valid(&doc);
    let clicks: Vec<&Value> = doc["steps"].as_array().unwrap().iter().filter(|s| s["kind"] == "interact").collect();
    assert_eq!(clicks.len(), 2, "{doc:#}");
    assert_eq!((clicks[0]["key"].as_str(), clicks[0]["action"].as_str()), (Some("click:testid=go"), Some("Click the button `Go`")));
    assert_eq!(clicks[0]["detail"]["target"], json!({ "tag": "button", "role": "button", "name": "Go", "test_id": "go", "selector": "[data-testid=\"go\"]" }));
    // The hostile one keeps what passes the grammar: a name that is plausible wording stays, as
    // data; a test id and a selector that are not in the SDK's shape are gone, not repaired.
    let t = &clicks[1]["detail"]["target"];
    assert_eq!((t["name"].as_str(), t["test_id"].clone(), t["selector"].clone()), (Some("Pay'); process.exit(1); ('"), Value::Null, Value::Null), "{t:#}");
    let text = doc.to_string();
    for leaked in ["child_process", "\u{2028}", "#x'),"] {
        assert!(!text.contains(leaked), "{leaked} entered the recipe");
    }
    assert_eq!(doc["reproduction"]["status"], "not_run");

    // --- the generated tests: data, a regression test that fails while the failure recurs --------
    let tests = h.get(&format!("/issues/{issue}/repro/tests")).await["data"].clone();
    let manifest = &tests["manifest"];
    assert_eq!(
        (manifest["schema"].as_str(), manifest["status"].as_str(), manifest["interactions_recorded"].as_u64()),
        (Some("argus.repro_manifest"), Some("generated"), Some(2))
    );
    let file = |role: &str| {
        tests["files"].as_array().unwrap().iter().find(|f| f["role"] == role).unwrap_or_else(|| panic!("no {role} file"))["text"].as_str().unwrap().to_string()
    };
    let (spec, steps, runtime) = (file("test"), file("steps"), file("runtime"));
    assert!(spec.contains("expect(result.recurrence, result.explain()).toBeNull()") && spec.contains("@playwright/test"), "{spec}");
    assert!(runtime.contains("export function session(") && !runtime.contains("eval("));
    // Every captured string is in the one JSON literal; outside it, only comments the generator wrote.
    let recipe_line = steps.lines().find(|l| l.starts_with("export const RECIPE = JSON.parse(")).expect("the recipe literal");
    let literal = recipe_line.trim_start_matches("export const RECIPE = JSON.parse(").trim_end_matches(");");
    let recipe: Value = serde_json::from_str(&serde_json::from_str::<String>(literal).expect("a JSON string literal")).expect("JSON in it");
    assert_eq!(recipe["failure"]["match"]["type"], "TypeError");
    assert!(recipe["steps"].as_array().unwrap().iter().any(|s| s["op"] == "click" && s["target"]["test_id"] == "go"));
    // Code lines: neither the recipe literal nor a comment. No captured text is among them.
    let code: String = steps.lines().filter(|l| !l.starts_with("export const RECIPE") && !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    assert!(code.contains("await s.click(R[") && code.contains("return s.run(async () => {"), "{code}");
    for leaked in ["process.exit", "Pay'", "child_process"] {
        assert!(!code.contains(leaked), "{leaked} reached the generated code: {code}");
    }
    for leaked in ["child_process", "\u{2028}", "\u{2029}"] {
        assert!(!steps.contains(leaked), "{leaked} reached the generated module");
    }
    if let Ok(out) =
        std::process::Command::new("node").arg("--input-type=module").arg("--check").arg("-").stdin(std::process::Stdio::piped()).spawn().and_then(|mut c| {
            use std::io::Write;
            c.stdin.take().unwrap().write_all(steps.replace("from './argus-repro-runtime.mjs'", "from 'node:fs'").as_bytes())?;
            c.wait_with_output()
        })
    {
        assert!(out.status.success(), "node --check rejects the generated module");
    }
    assert!(tests["test_sha256"].as_str().is_some_and(|d| d.len() == 64));

    // --- runs: the issue's own failure, another one, nothing, a blocked step ----------------------
    let report = |key: String, body: Value| {
        let url = h.url(&format!("/api/v1/projects/app/issues/{issue}/repro/runs"));
        let http = h.http.clone();
        async move {
            let res = http.post(url).bearer_auth(key).json(&body).send().await.unwrap();
            (res.status().as_u16(), res.json::<Value>().await.unwrap())
        }
    };
    let mut observed = failing.clone();
    observed["event_id"] = json!(Uuid::now_v7());
    let (status, run) = report(h.a.read_key.clone(), json!({ "result": "failed", "observed": { "errors": [observed] } })).await;
    assert_eq!(status, 403, "a read key cannot report a run: {run}");
    let (status, run) =
        report(h.a.admin_key.clone(), json!({ "result": "failed", "base_url": "http://127.0.0.1:5173/x?y=1", "observed": { "errors": [observed] } })).await;
    assert_eq!(status, 400, "a base URL is an origin: {run}");
    let (status, run) = report(h.a.admin_key.clone(), json!({ "result": "failed", "base_url": "http://127.0.0.1:5173", "observed": { "errors": [observed] },
                                                              "test_sha256": tests["test_sha256"], "steps": [{ "n": 4, "key": "click:testid=go", "how": "test id" }] })).await;
    assert_eq!((status, run["data"]["status"].as_str()), (200, Some("reproduced")), "{run:#}");
    assert!(run["data"]["evidence"]["observed"][0]["components"].as_array().is_some_and(|c| c.iter().any(|x| x == "type:TypeError")));
    let doc = h.get(&format!("/issues/{issue}/repro")).await["data"].clone();
    assert_valid(&doc);
    assert_eq!((doc["reproduction"]["status"].as_str(), doc["reproduction"]["run_id"].clone()), (Some("reproduced"), run["data"]["id"].clone()));

    let mut other = failing.clone();
    other["event_id"] = json!(Uuid::now_v7());
    other["exception"]["values"][0]["type"] = json!("RangeError");
    let (_, run) = report(h.a.admin_key.clone(), json!({ "result": "failed", "observed": { "errors": [other] } })).await;
    assert_eq!(run["data"]["status"], "failed_differently", "{run:#}");
    let (_, run) = report(h.a.admin_key.clone(), json!({ "result": "passed", "observed": { "errors": [] } })).await;
    assert_eq!(run["data"]["status"], "passed");
    let doc = h.get(&format!("/issues/{issue}/repro")).await["data"].clone();
    assert_eq!((doc["reproduction"]["status"].as_str(), doc["reproduction"]["last_reproduced"].is_object()), (Some("passed"), true));
    assert!(doc["reproduction"]["statement"].as_str().unwrap().starts_with("Not reproduced"));
    let (_, run) =
        report(h.a.admin_key.clone(), json!({ "result": "blocked", "blocked": { "reason": "selector", "step": 4, "detail": "no element matches" } })).await;
    assert_eq!((run["data"]["status"].as_str(), run["data"]["evidence"]["verdict"]["reason"].as_str()), (Some("blocked"), Some("selector")));
    let (_, run) = report(h.a.admin_key.clone(), json!({ "result": "passed", "ambiguous": [{ "n": 4, "key": "click:css=p > button", "matches": 8 }] })).await;
    assert_eq!(run["data"]["evidence"]["verdict"]["reason"], "path", "a pass on a path not followed is no pass");
    let runs = h.get(&format!("/issues/{issue}/repro/runs")).await["data"].clone();
    assert_eq!(runs["runs"].as_array().unwrap().len(), 5);
    let handoff = h.get(&format!("/issues/{issue}/handoff")).await["data"].clone();
    assert_eq!(handoff["test_expectations"]["reproduction"]["reproduction"]["status"], "blocked");

    // --- "run again": only an allow-listed origin, and only queued -----------------------------------
    let ask = |body: Value| {
        h.http.post(h.url(&format!("/api/v1/projects/app/issues/{issue}/repro/run-requests"))).bearer_auth(h.a.admin_key.clone()).json(&body).send()
    };
    assert_eq!(ask(json!({ "base_url": "http://169.254.169.254" })).await.unwrap().status(), 403);
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/repro"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "runner": { "allowed_base_urls": ["https://staging.example.com"] } }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(ask(json!({ "base_url": "https://evil.example.com" })).await.unwrap().status(), 403);
    let queued: Value = ask(json!({ "base_url": "https://staging.example.com/" })).await.unwrap().json().await.unwrap();
    assert_eq!((queued["data"]["state"].as_str(), queued["data"]["base_url"].as_str()), (Some("queued"), Some("https://staging.example.com")));
    let (status, waiting) = h.get_as(&h.a.read_key, "/api/v1/projects/app/repro/run-requests").await;
    assert_eq!(status, 403, "a runner's queue needs a fix or admin key: {waiting}");
    let waiting = h.get_as(&h.a.admin_key, "/api/v1/projects/app/repro/run-requests").await.1["data"].clone();
    assert_eq!(waiting.as_array().unwrap().len(), 1);
    // The build pipeline's one secret, the upload key, is a runner too (docs/adr/0038 §6): it reads
    // the queue and the generated tests and reports the run, like a fix key.
    let (status, by_upload) = h.get_as(&h.a.upload_key, "/api/v1/projects/app/repro/run-requests").await;
    assert_eq!((status, by_upload["data"].clone()), (200, waiting.clone()), "{by_upload}");
    let (status, tests) = h.get_as(&h.a.upload_key, &format!("/api/v1/projects/app/issues/{issue}/repro/tests")).await;
    assert_eq!(status, 200, "{tests}");
    let (_, done) = report(h.a.upload_key.clone(), json!({ "result": "passed", "request_id": queued["data"]["id"] })).await;
    assert_eq!((done["data"]["state"].as_str(), done["data"]["id"].clone()), (Some("done"), queued["data"]["id"].clone()));
    assert_eq!(h.get_as(&h.a.admin_key, "/api/v1/projects/app/repro/run-requests").await.1["data"], json!([]));
}

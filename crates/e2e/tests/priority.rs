//! Issue priority (docs/adr/0037) through real ingest and the worker: the list starts with what
//! matters most and says why in one sentence; filters; the same fields over MCP; a rise to
//! urgent is announced once through the alert rules; rules filter by priority; resolved issues
//! lose their priority; a fresh project has none; a trend only counts after later data
//! confirms it (the gate of ADR 0030).

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_storage_postgres::sqlx;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

async fn start() -> Harness {
    Harness::start_with_remote_mcp_config(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

fn ios() -> Value {
    json!({ "release": "app@1.4.2", "environment": "production", "platform": "ios" })
}

/// Runs the worker until nothing is left, failing on any job error.
async fn drain(h: &Harness) {
    loop {
        let o = h.drain().await;
        assert_eq!(o.failed + o.lost, 0, "worker failures: {o:?}");
        if o.completed == 0 {
            break;
        }
    }
}

async fn send(h: &Harness, events: Vec<Value>, defaults: Value) {
    for chunk in events.chunks(150) {
        let (status, body) = h.ingest_as(&h.a.ingest_key, chunk.to_vec(), defaults.clone()).await;
        assert_eq!(status, 200, "{body}");
    }
}

/// One user's run of the critical flow `offer.submit` that fails, with the error the app
/// captured inside it (what `withOperation` reports), as in scripts/release-scenarios.
fn failed_offer(user: &str) -> Vec<Value> {
    let (op, session) = (Uuid::now_v7(), Uuid::now_v7());
    let base = |name: &str| {
        json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": name, "occurred_at": now_iso(), "operation_id": op, "session_id": session,
                "subject_id": user, "attributes": { "critical": true } })
    };
    let mut result = base("offer.submit.failed");
    result["outcome"] = json!("error");
    result["error_code"] = json!("PRICE_STALE");
    result["duration_ms"] = json!(420.0);
    vec![
        base("offer.submit.started"),
        json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "operation_id": op, "session_id": session, "subject_id": user,
                "error_code": "PRICE_STALE",
                "exception": { "handled": true, "values": [{ "type": "AppError", "message": "PRICE_STALE while submitting the offer" }] } }),
        result,
    ]
}

fn error(kind: &str, message: &str, user: &str, level: &str, fatal: bool) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": Uuid::now_v7(), "subject_id": user, "level": level,
            "exception": { "handled": !fatal, "fatal": fatal, "values": [{ "type": kind, "message": message }] } })
}

fn by_title<'a>(list: &'a Value, needle: &str) -> &'a Value {
    list["data"].as_array().unwrap().iter().find(|i| i["title"].as_str().unwrap().contains(needle)).unwrap_or_else(|| panic!("no {needle} in {list}"))
}

fn titles(list: &Value) -> Vec<String> {
    list["data"].as_array().unwrap().iter().map(|i| i["title"].as_str().unwrap().split(':').next().unwrap().to_string()).collect()
}

/// One `tools/call` over the remote MCP endpoint; the envelope the tool answered with.
async fn mcp_call(h: &Harness, tool: &str, args: Value) -> Value {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let res = h
        .http
        .post(h.url("/mcp"))
        .bearer_auth(&h.a.read_key)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&body)
        .send()
        .await
        .unwrap();
    let text = res.text().await.unwrap();
    let json_text = text.lines().find_map(|l| l.strip_prefix("data:")).map(str::trim).unwrap_or(&text);
    let reply: Value = serde_json::from_str(json_text).unwrap_or_else(|_| panic!("MCP {tool}: {text}"));
    serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("MCP {tool}: {reply}"))).unwrap()
}

async fn rule(h: &Harness, body: Value) -> Arc<Mutex<Vec<(String, String)>>> {
    let (url, seen) = webhook_receiver(200).await;
    let mut body = body;
    body["webhook_url"] = json!(url);
    body["cooldown_secs"] = json!(60);
    let res = h.http.post(h.url("/api/v1/projects/app/alert-rules")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    seen
}

async fn payloads(seen: &Arc<Mutex<Vec<(String, String)>>>) -> Vec<Value> {
    seen.lock().await.iter().map(|(_, body)| serde_json::from_str(body).unwrap()).collect()
}

#[tokio::test]
async fn the_issue_list_starts_with_what_matters_most_and_says_why() {
    let h = start().await;
    // Recorded shape of the G13 "regression" scenario: users whose offer fails in a critical flow.
    let mut events: Vec<Value> = (1..=6).flat_map(|u| failed_offer(&format!("u-{u}"))).collect();
    // A native crash on Android for one user, an expected (warning) condition for twelve, a one-off.
    events.push(json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "session_id": Uuid::now_v7(), "subject_id": "u-90",
                        "platform": "android", "exception": { "handled": false, "fatal": true, "values": [{ "type": "NativeCrash", "message": "SIGSEGV in image decoder" }] } }));
    for u in 0..12 {
        events.push(error("CardDeclined", "the card was declined", &format!("u-{}", 20 + u), "warning", false));
    }
    events.push(error("TypeError", "x is undefined", "u-99", "error", false));
    send(&h, events, ios()).await;
    drain(&h).await;

    let list = h.get("/issues").await;
    assert_eq!(titles(&list), ["AppError", "NativeCrash", "CardDeclined", "TypeError"], "{list}");
    let levels: Vec<&str> = list["data"].as_array().unwrap().iter().map(|i| i["priority"]["level"].as_str().unwrap()).collect();
    assert_eq!(levels, ["urgent", "high", "medium", "low"]);
    let offer = by_title(&list, "AppError");
    let summary = offer["priority"]["summary"].as_str().unwrap();
    assert!(summary.starts_with("6 users could not finish offer.submit (a critical flow)"), "{summary}");
    let reasons = offer["priority"]["reasons"].as_array().unwrap();
    assert_eq!(reasons[0]["code"], "critical_flow_broken");
    assert_eq!(reasons[0]["value"]["users"], 6);
    assert!(reasons.iter().all(|r| r["code"].is_string() && r["text"].is_string()), "reasons are data: {reasons:?}");
    assert_eq!(offer["priority"]["facts"]["breaks_critical_flow"], true);
    assert_eq!(offer["priority"]["rule_version"], argus_domain::priority::RULE_VERSION);
    let crash = by_title(&list, "NativeCrash");
    assert!(crash["priority"]["summary"].as_str().unwrap().starts_with("Crash on Android for 1 user"), "{crash}");
    assert!(crash["priority"]["reasons"].as_array().unwrap().iter().any(|r| r["code"] == "little_data"));
    let expected = by_title(&list, "CardDeclined");
    assert!(expected["priority"]["reasons"].as_array().unwrap().iter().any(|r| r["code"] == "expected"), "{expected}");

    // Filters.
    let urgent = h.get("/issues?priority=urgent,high").await;
    assert_eq!(titles(&urgent), ["AppError", "NativeCrash"]);
    assert_eq!(titles(&h.get("/issues?breaks_flow=true").await), ["AppError"]);
    assert_eq!(titles(&h.get("/issues?platform=android").await), ["NativeCrash"]);
    assert_eq!(h.get("/issues?no_fix_attempt=true").await["data"].as_array().unwrap().len(), 4);
    assert_eq!(h.get("/issues?has_triage=true").await["data"].as_array().unwrap().len(), 0);
    let (status, _) = h.get_as(&h.a.read_key, "/api/v1/projects/app/issues?priority=loud").await;
    assert_eq!(status, 400);
    // The old order is still there, and both orders page with their own cursor.
    let page = h.get("/issues?limit=2").await;
    assert_eq!(titles(&page), ["AppError", "NativeCrash"]);
    let cursor = page["next_cursor"].as_str().unwrap().to_string();
    let rest = h.get(&format!("/issues?limit=2&cursor={}", urlencode(&cursor))).await;
    assert_eq!(titles(&rest), ["CardDeclined", "TypeError"]);
    let (status, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/issues?order=last_seen&cursor={}", urlencode(&cursor))).await;
    assert_eq!(status, 400, "a priority cursor is refused in the other order");
    let by_time = h.get("/issues?order=last_seen").await;
    assert_eq!(by_time["coverage"]["order"], "last_seen");
    assert_eq!(by_time["data"].as_array().unwrap().len(), 4);

    // The detail carries the same block.
    let detail = h.get(&format!("/issues/{}", offer["id"].as_str().unwrap())).await;
    assert_eq!(detail["data"]["priority"]["summary"], offer["priority"]["summary"]);

    // The "today" header.
    let today = h.get("/priorities").await;
    assert_eq!(today["data"]["counts"], json!({ "urgent": 1, "high": 1, "medium": 1, "low": 1, "not_assessed": 0 }));
    assert_eq!(today["data"]["urgent_since"], 1);
    assert!(today["data"]["rules"]["rules"].as_array().unwrap().len() >= 10);

    // "Which problems should I fix first", through the connector: the same fields.
    let mcp = mcp_call(&h, "search_issues", json!({ "priority": "urgent,high" })).await;
    assert_eq!(titles(&mcp), ["AppError", "NativeCrash"]);
    assert_eq!(mcp["data"][0]["priority"]["summary"], offer["priority"]["summary"]);
    assert_eq!(mcp["data"][0]["priority"]["reasons"], offer["priority"]["reasons"]);
}

fn urlencode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[tokio::test]
async fn a_rise_to_urgent_is_announced_once_and_rules_can_hear_only_high_priorities() {
    let h = start().await;
    let urgent = rule(&h, json!({ "name": "urgent", "trigger": "priority" })).await;
    let important_new = rule(&h, json!({ "name": "new and important", "trigger": "new_issue", "min_priority": "high" })).await;

    // Three users fail the critical flow: high, not urgent yet. A one-off error: low, not heard.
    let mut events: Vec<Value> = (1..=3).flat_map(|u| failed_offer(&format!("u-{u}"))).collect();
    events.push(error("TypeError", "x is undefined", "u-99", "error", false));
    send(&h, events, ios()).await;
    drain(&h).await;
    assert_eq!(by_title(&h.get("/issues").await, "AppError")["priority"]["level"], "high");
    assert!(payloads(&urgent).await.is_empty());
    assert!(payloads(&important_new).await.iter().all(|p| p["issue"]["title"].as_str().unwrap().starts_with("AppError")), "a low issue was announced");

    // Three more: urgent, announced once with its reasons.
    send(&h, (4..=6).flat_map(|u| failed_offer(&format!("u-{u}"))).collect(), ios()).await;
    drain(&h).await;
    let got = payloads(&urgent).await;
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0]["trigger"], "priority");
    assert_eq!(got[0]["priority"]["level"], "urgent");
    assert_eq!(got[0]["priority"]["from"], "high");
    // Announced by the first assessment that saw five users (the drain may assess between batches).
    let said = got[0]["priority"]["summary"].as_str().unwrap();
    assert!(said.contains("users could not finish offer.submit (a critical flow)"), "{}", got[0]);
    assert_eq!(got[0]["issue"]["priority"], "urgent");
    assert!(got[0]["text"].as_str().unwrap().starts_with("Urgent issue in app #"), "{}", got[0]["text"]);

    // More of the same, a sweep: still urgent, nothing new.
    send(&h, (7..=9).flat_map(|u| failed_offer(&format!("u-{u}"))).collect(), ios()).await;
    drain(&h).await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query("UPDATE priority_assessments SET swept_at = NULL").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    h.db.ensure_priority_assessments(0.0).await.unwrap();
    drain(&h).await;
    assert_eq!(payloads(&urgent).await.len(), 1, "a rise to urgent is announced once");

    // A crash is high from its first occurrence: the `min_priority: high` new-issue rule hears it.
    send(&h, vec![error("NativeCrash", "SIGSEGV", "u-50", "error", true)], ios()).await;
    drain(&h).await;
    assert!(payloads(&important_new).await.iter().any(|p| p["issue"]["title"].as_str().unwrap().starts_with("NativeCrash")));
    let rules = h.get("/alert-rules").await;
    assert!(rules["data"].as_array().unwrap().iter().any(|r| r["min_priority"] == "high"), "{rules}");
}

#[tokio::test]
async fn a_fresh_project_has_no_priorities_and_resolved_issues_lose_theirs() {
    let h = start().await;
    let today = h.get("/priorities").await;
    assert_eq!(today["data"]["counts"]["urgent"], 0);
    assert!(today["data"]["assessment"]["ran_at"].is_null());
    assert!(today["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("No priority assessment has run")), "{today}");
    assert_eq!(h.get("/issues").await["data"], json!([]));

    send(&h, vec![error("TypeError", "x is undefined", "u-1", "error", false), error("TypeError", "x is undefined", "u-2", "error", false)], ios()).await;
    drain(&h).await;
    let issue = h.get("/issues").await["data"][0].clone();
    assert_eq!(issue["priority"]["level"], "medium");
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/issues/{}", issue["id"].as_str().unwrap())))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "state": "resolved" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    drain(&h).await;
    let after = h.get("/issues").await["data"][0].clone();
    assert!(after["priority"]["level"].is_null(), "{after}");
    assert_eq!(h.get("/priorities").await["data"]["counts"]["medium"], 0);
}

#[tokio::test]
async fn growth_counts_only_after_later_data_confirms_it() {
    let h = start().await;
    let node = json!({ "release": "api@2.4.1", "environment": "production", "platform": "node" });
    // A backend job: no sessions, no subjects — affected units are occurrences, exposure is hours.
    let batch = |n: usize| {
        (0..n)
            .map(|_| {
                json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(),
                             "exception": { "handled": true, "values": [{ "type": "JobFailedError", "message": "import failed" }] } })
            })
            .collect::<Vec<_>>()
    };
    // Six occurrences three days ago …
    send(&h, batch(6), node.clone()).await;
    drain(&h).await;
    // … moved three days back, as if they had arrived then.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    for sql in [
        "UPDATE issue_occurrences SET received_at = received_at - interval '72 hours', occurred_at = occurred_at - interval '72 hours'",
        "UPDATE issues SET first_seen_at = first_seen_at - interval '72 hours', first_occurred_at = first_occurred_at - interval '72 hours'",
    ] {
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    // … and twelve today: four times the daily rate, not overwhelming (p ≈ 0.001 > 1e-6).
    send(&h, batch(12), node.clone()).await;
    drain(&h).await;
    let issue = h.get("/issues").await["data"][0].clone();
    assert_eq!(issue["priority"]["level"], "medium", "{issue}");
    assert!(issue["priority"]["reasons"].as_array().unwrap().iter().any(|r| r["code"] == "growth_unconfirmed"), "{issue}");
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let candidates: i64 =
        sqlx::query_scalar("SELECT count(*) FROM verdict_candidates WHERE kind = 'priority_growth' AND state = 'candidate'").fetch_one(&mut *tx).await.unwrap();
    assert_eq!(candidates, 1);

    // A day later the rise holds on data the first look never saw: confirmed, one level up.
    sqlx::query("UPDATE verdict_candidates SET since = since - interval '25 hours' WHERE kind = 'priority_growth'").execute(&mut *tx).await.unwrap();
    sqlx::query("UPDATE issue_occurrences SET received_at = received_at - interval '25 hours', occurred_at = occurred_at - interval '25 hours' WHERE received_at > now() - interval '1 hour'")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    send(&h, batch(12), node).await;
    drain(&h).await;
    let issue = h.get("/issues").await["data"][0].clone();
    assert_eq!(issue["priority"]["level"], "high", "{issue}");
    let growing = issue["priority"]["reasons"].as_array().unwrap().iter().find(|r| r["code"] == "growing").cloned();
    assert!(growing.is_some(), "{issue}");
    assert_eq!(issue["priority"]["facts"]["growth"], "confirmed");
}

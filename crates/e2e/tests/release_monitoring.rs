//! "Every release proves that monitoring works" (docs/adr/0038) end to end: real ingest, the real
//! worker (symbolication against the source-map fixture, grouping, the monitoring job, alert
//! delivery), real Postgres under row level security, the canary and monitoring routes, the
//! `monitoring_unproven` trigger, `GET …/alarms` and the MCP tool.
//!
//! One test per cause that keeps a release from being proven, the proven state, and one test per
//! place a canary must stay out of.

use argus_e2e::{Harness, Options, fixtures, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_server::triage::{Availability, PriceTable};
use argus_storage_postgres::sqlx::{self, Row};
use argus_worker::WorkerConfig;
use serde_json::{Value, json};
use uuid::Uuid;

const R: &str = "web@2.0.0";
const SET: &str = "web-build-2000";

async fn start() -> Harness {
    start_with(ServerConfig::default()).await
}

async fn start_with(config: ServerConfig) -> Harness {
    // No grace and no alarm delay: a test cannot wait 15 minutes.
    let monitoring = argus_server::monitoring::Config { delay_secs: 0.0, interval_secs: 60.0, grace_secs: 0, alarm_after_secs: 0 };
    Harness::start_options(Options {
        config: ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..config },
        worker: WorkerConfig { monitoring, ..Default::default() },
        remote_mcp: true,
        ..Default::default()
    })
    .await
}

fn web(release: &str, set: Option<&str>) -> Value {
    let mut d = json!({ "release": release, "environment": "production", "platform": "web" });
    if let Some(s) = set {
        d["artifact_set_id"] = json!(s);
    }
    d
}

/// The minified fixture's real stack (fixtures/js/dist/stack.json) with `message`.
fn js_error(message: &str, extra: Value) -> Value {
    let frame = |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js", "line": 1, "column": column });
    let mut e = json!({
        "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(),
        "exception": { "handled": false, "mechanism": "onerror", "values": [{ "type": "Error", "message": message,
            "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431)] } }] }
    });
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn ev(kind: &str, name: &str, extra: Value) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": now_iso() });
    for (k, v) in extra.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn health(capabilities: Value) -> Value {
    ev(
        "health",
        "sdk.health",
        json!({ "runtime_id": Uuid::now_v7(), "attributes": { "queue_depth": 0, "dropped": {}, "sampled": true, "sample_rate": 1, "storage": "indexeddb",
                "capabilities": capabilities } }),
    )
}

fn healthy() -> Value {
    health(json!({ "durable_spool": true }))
}

async fn upload_maps(h: &Harness, set: &str, release: &str) {
    let dist = fixtures().join("js/dist");
    let manifest = json!({
        "schema_version": 1, "artifact_set_id": set, "platform": "web", "release": release,
        "files": [{ "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": "", "size": 0 },
                  { "kind": "js_bundle", "name": "/assets/app.min.js", "sha256": "", "size": 0 }]
    });
    let files = [
        ("assets/app.min.js.map", std::fs::read(dist.join("app.min.js.map")).unwrap()),
        ("/assets/app.min.js", std::fs::read(dist.join("app.min.js")).unwrap()),
    ];
    h.upload_set(&h.a, manifest, &files).await;
}

async fn canary(h: &Harness, release: &str, platform: Option<&str>) -> (String, String) {
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/canaries"))
        .bearer_auth(&h.a.read_key)
        .json(&json!({ "release": release, "platform": platform, "environment": null, "ttl_seconds": 900 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let body: Value = res.json().await.unwrap();
    let token = body["data"]["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("argus-canary-") && token.len() == 45, "{token}");
    (body["data"]["id"].as_str().unwrap().to_string(), token)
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

async fn sql(h: &Harness, q: &str) {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(q.to_string())).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

async fn scalar(h: &Harness, q: &str) -> i64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(q.to_string())).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
}

/// Runs the check now (the worker's job, through the queue) and returns the release's apps.
async fn check(h: &Harness, release: &str) -> Vec<Value> {
    h.drain().await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    argus_storage_postgres::monitoring::request(&mut tx, h.a.tenant_id, h.a.project_id, 0.0).await.unwrap();
    tx.commit().await.unwrap();
    h.drain().await;
    let body = h.get(&format!("/releases/{release}/monitoring")).await;
    assert_eq!(body["data"]["schema"], "argus.release_monitoring");
    body["data"]["apps"].as_array().unwrap().clone()
}

fn app<'a>(apps: &'a [Value], platform: &str) -> &'a Value {
    apps.iter().find(|a| a["platform"] == platform).unwrap_or_else(|| panic!("no {platform} app in {apps:#?}"))
}

fn part<'a>(app: &'a Value, id: &str) -> &'a Value {
    app["parts"].as_array().unwrap().iter().find(|p| p["id"] == id).unwrap_or_else(|| panic!("no part {id} in {app:#}"))
}

fn says(app: &Value, id: &str) -> (String, String) {
    let p = part(app, id);
    (p["status"].as_str().unwrap().to_string(), format!("{} | {}", p["reason"].as_str().unwrap_or(""), p["fix"].as_str().unwrap_or("")))
}

#[tokio::test]
async fn a_release_with_its_canary_resolved_through_its_own_symbols_is_proven() {
    let h = start().await;
    upload_maps(&h, SET, R).await;
    let (id, token) = canary(&h, R, Some("web")).await;
    let session = Uuid::now_v7();
    h.ingest(
        vec![
            ev("session", "session.start", json!({ "session_id": session })),
            healthy(),
            js_error(&format!("Argus verification error (web) {token}"), json!({ "session_id": session })),
        ],
        web(R, Some(SET)),
    )
    .await;
    let apps = check(&h, R).await;
    let a = app(&apps, "web");
    assert_eq!(a["state"], "proven", "{a:#}");
    for p in ["events", "sdk_health", "symbols", "not_silenced", "canary"] {
        assert_eq!(part(a, p)["status"], "proven", "{p}: {a:#}");
    }
    for p in ["trace_link", "expected_kinds"] {
        assert_eq!(part(a, p)["status"], "not_applicable", "{p}: {a:#}");
    }
    assert!(a["since"].is_string() && a["live_since"].is_string());

    // The canary's own answer: stored, grouped into the canary issue, symbolicated top frame.
    let c = h.get(&format!("/canaries/{id}")).await["data"].clone();
    assert_eq!(c["state"], "arrived", "{c:#}");
    let arrival = &c["arrivals"][0];
    assert_eq!(arrival["canary_issue"], true);
    assert_eq!(arrival["grouping"], "canary");
    assert_eq!(arrival["symbolication_status"], "symbolicated", "{arrival:#}");
    assert!(arrival["top_frame"]["file"].as_str().unwrap().ends_with("offer.ts"), "the original source, not the bundle: {arrival:#}");
    let issue = h.get(&format!("/issues/{}", arrival["issue_id"].as_str().unwrap())).await["data"].clone();
    assert_eq!(issue["canary"], true, "{issue:#}");

    // The state keeps its `since` while it holds, and the list form shows it too.
    let again = check(&h, R).await;
    assert_eq!(app(&again, "web")["since"], a["since"]);
    let all = h.get("/monitoring").await;
    assert!(all["data"]["apps"].as_array().unwrap().iter().any(|x| x["release"] == R && x["state"] == "proven"), "{all:#}");

    // MCP returns it.
    let v = mcp_call(&h, "get_release_monitoring", json!({ "project": "app", "release": R })).await;
    assert_eq!(v["data"]["apps"][0]["state"], "proven", "{v:#}");

    // Another tenant sees nothing of it.
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    assert_eq!(h.get_as(&b.read_key, &format!("/api/v1/projects/app/canaries/{id}")).await.0, 404);
    assert_eq!(h.get_as(&b.read_key, &format!("/api/v1/projects/app/releases/{R}/monitoring")).await.0, 404);
}

#[tokio::test]
async fn a_canary_stays_out_of_alerts_triage_priority_release_health_flows_and_flood_caps() {
    let h = start_with(ServerConfig { triage: Availability { provider_configured: true, prices: PriceTable::default() }, ..Default::default() }).await;
    let (url, seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "new", "trigger": "new_issue", "channel": "webhook", "webhook_url": url }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/triage"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "enabled": true, "monthly_budget_usd_cents": 100 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());

    let (_, token) = canary(&h, R, None).await;
    let (session, operation) = (Uuid::now_v7(), Uuid::now_v7());
    let ev_id = Uuid::now_v7();
    let mut canary_error =
        js_error(&format!("Argus verification error {token}"), json!({ "session_id": session, "operation_id": operation, "subject_id": "ci" }));
    canary_error["event_id"] = json!(ev_id);
    let res = h.ingest(vec![canary_error], web(R, Some(SET))).await;
    assert_eq!(res["results"][0]["status"], "accepted");
    h.drain().await;
    let issue = h.event(&ev_id.to_string()).await["issue_id"].as_str().unwrap().to_string();

    // Stored and grouped, flagged.
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM issues WHERE id = '{issue}' AND canary")).await, 1);
    // Alerts: the new_issue rule matched nothing.
    assert_eq!(scalar(&h, "SELECT count(*) FROM alert_deliveries").await, 0, "a canary never alerts");
    // Triage: no automatic run.
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM triage_runs WHERE issue_id = '{issue}'")).await, 0, "a canary is never triaged");
    // Priority: none, and not counted.
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM issues WHERE id = '{issue}' AND priority IS NULL AND NOT priority_dirty")).await, 1);
    let pr = h.get("/priorities").await;
    assert_eq!(pr["data"]["counts"]["not_assessed"].as_i64().unwrap_or(0), 0, "{pr:#}");
    // Release health and release traffic: no scope, no release issue, no session error.
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM release_scopes WHERE release = '{R}'")).await, 0, "a canary is no release traffic");
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM release_issues WHERE issue_id = '{issue}'")).await, 0, "no verdict input");
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM sessions WHERE session_id = '{session}' AND (error_count > 0 OR crashed)")).await, 0);
    // Flows: no operation link.
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM issue_occurrences WHERE issue_id = '{issue}' AND operation_id IS NOT NULL")).await, 0);
    // Flood caps: the canary issue took no unit.
    assert_eq!(scalar(&h, "SELECT COALESCE(sum(new_issues), 0)::bigint FROM flood_windows").await, 0, "a canary takes no flood-cap unit");

    // A random token, or the token of this canary on another release, hides nothing: ordinary
    // errors, alerted and triaged.
    let fake = format!("Argus verification error argus-canary-{}", Uuid::new_v4().simple());
    let other_release = js_error(&format!("Argus verification error {token} again"), json!({}));
    h.ingest(vec![js_error(&fake, json!({ "fingerprint": ["fake"] }))], web(R, Some(SET))).await;
    h.ingest(
        vec![{
            let mut e = other_release;
            e["fingerprint"] = json!(["other-release"]);
            e
        }],
        web("web@9.9.9", Some(SET)),
    )
    .await;
    h.drain().await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM issues WHERE canary").await, 1);
    assert_eq!(scalar(&h, "SELECT count(*) FROM issues WHERE NOT canary").await, 2);
    assert_eq!(scalar(&h, "SELECT count(*) FROM alert_deliveries WHERE trigger = 'new_issue'").await, 2, "real errors alert");
    assert!(scalar(&h, "SELECT count(*) FROM triage_runs").await >= 2, "real errors are triaged");
    for _ in 0..100 {
        if seen.lock().await.len() >= 2 {
            break;
        }
        h.drain().await;
        tokio::task::yield_now().await;
    }
    // Capped: the 11th event with the same token is an ordinary error again.
    for _ in 0..10 {
        h.ingest(vec![js_error(&format!("Argus verification error {token}"), json!({}))], web(R, Some(SET))).await;
    }
    h.drain().await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM error_events WHERE canary_id IS NOT NULL").await, 10, "a canary relabels at most 10 events");
}

#[tokio::test]
async fn no_events_after_the_build_was_uploaded_is_not_proven() {
    let h = start().await;
    upload_maps(&h, SET, R).await;
    let apps = check(&h, R).await;
    let a = app(&apps, "web");
    assert_eq!(a["state"], "not_proven", "{a:#}");
    let (status, text) = says(a, "events");
    assert_eq!(status, "missing");
    assert!(
        text.contains("No event from this release has reached Argus")
            && text.contains("its build was uploaded")
            && text.contains("argus-build verify --release"),
        "{text}"
    );
    assert!(a["summary"].as_str().unwrap().starts_with("Not proven:"), "{a:#}");
}

#[tokio::test]
async fn an_sdk_with_consent_withheld_or_switched_off_is_not_proven() {
    let h = start().await;
    h.ingest(vec![ev("session", "session.start", json!({})), health(json!({ "consent": "withheld" }))], web(R, None)).await;
    let apps = check(&h, R).await;
    let a = app(&apps, "web");
    assert_eq!(a["state"], "not_proven", "{a:#}");
    let (status, text) = says(a, "not_silenced");
    assert_eq!(status, "missing");
    assert!(text.contains("consent withheld") && text.contains("setConsent"), "{text}");

    let h = start().await;
    h.ingest(vec![ev("session", "session.start", json!({})), health(json!({ "enabled": false }))], web(R, None)).await;
    let a = check(&h, R).await;
    let (status, text) = says(app(&a, "web"), "not_silenced");
    assert_eq!(status, "missing");
    assert!(text.contains("switched off") && text.contains("enabled: false"), "{text}");
}

#[tokio::test]
async fn errors_without_uploaded_symbols_are_not_proven() {
    let h = start().await;
    h.ingest(vec![healthy(), js_error("Offer exceeds the limit", json!({}))], web(R, Some(SET))).await;
    let a = check(&h, R).await;
    let a = app(&a, "web");
    assert_eq!(a["state"], "not_proven", "{a:#}");
    let (status, text) = says(a, "symbols");
    assert_eq!(status, "missing");
    assert!(text.contains(&format!("No symbols were uploaded for build `{SET}`")) && text.contains("argus-build upload"), "{text}");
}

#[tokio::test]
async fn a_wrong_build_id_is_named() {
    // The app names a build whose symbols belong to another release.
    let h = start().await;
    upload_maps(&h, "web-build-1000", "web@1.0.0").await;
    h.ingest(vec![healthy(), js_error("Offer exceeds the limit", json!({}))], web(R, Some("web-build-1000"))).await;
    let a = check(&h, R).await;
    let (status, text) = says(app(&a, "web"), "symbols");
    assert_eq!(status, "missing", "even though the old map resolved the frames");
    assert!(text.contains("belong to release `web@1.0.0`, not `web@2.0.0`"), "{text}");
    assert_eq!(app(&a, "web")["state"], "not_proven");

    // The app names one build id, this release's symbols were uploaded under another.
    let h = start().await;
    upload_maps(&h, SET, R).await;
    h.ingest(vec![healthy(), js_error("Offer exceeds the limit", json!({}))], web(R, Some("web-build-2001"))).await;
    let a = check(&h, R).await;
    let (status, text) = says(app(&a, "web"), "symbols");
    assert_eq!(status, "missing");
    assert!(text.contains("The app names build `web-build-2001`, but this release's symbols were uploaded as `web-build-2000`"), "{text}");
}

#[tokio::test]
async fn a_missing_trace_link_keeps_the_release_partly_proven() {
    let h = start().await;
    upload_maps(&h, SET, R).await;
    let (_, token) = canary(&h, R, Some("web")).await;
    // A backend sends to the project, but under other trace ids.
    h.ingest(
        vec![json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "POST /api/offers", "occurred_at": now_iso(), "trace_id": format!("{:032x}", 1),
                     "span_id": format!("{:016x}", 2), "duration_ms": 40, "span": { "kind": "server", "status": "ok" } })],
        json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" }),
    )
    .await;
    h.ingest(
        vec![
            healthy(),
            js_error(&format!("Argus verification error {token}"), json!({})),
            js_error("Offer exceeds the limit", json!({ "trace_id": format!("{:032x}", 99), "span_id": format!("{:016x}", 98) })),
        ],
        web(R, Some(SET)),
    )
    .await;
    let a = check(&h, R).await;
    let a = app(&a, "web");
    let (status, text) = says(a, "trace_link");
    assert_eq!(status, "missing", "{a:#}");
    assert!(text.contains("do not link to the backend"), "{text}");
    assert_eq!(a["state"], "partly", "a missing link is not a missing error: {a:#}");
    assert!(a["summary"].as_str().unwrap().contains("app errors link to the backend"), "{a:#}");
}

#[tokio::test]
async fn a_canary_that_never_arrives_is_not_proven_and_alarms_once() {
    let h = start().await;
    let (url, seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "proof", "trigger": "monitoring_unproven", "channel": "webhook", "webhook_url": url }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    upload_maps(&h, SET, R).await;
    let (id, _token) = canary(&h, R, Some("web")).await;
    // The release has traffic, but the test error never comes.
    h.ingest(vec![ev("session", "session.start", json!({})), healthy(), ev("navigation", "navigation", json!({}))], web(R, Some(SET))).await;
    let a = check(&h, R).await;
    assert_eq!(says(app(&a, "web"), "canary").0, "unknown", "waiting is not missing");
    assert_eq!(h.get(&format!("/canaries/{id}")).await["data"]["state"], "waiting");

    sql(&h, &format!("UPDATE canaries SET expires_at = now() - interval '1 second' WHERE id = '{id}'")).await;
    assert_eq!(h.get(&format!("/canaries/{id}")).await["data"]["state"], "expired");
    let a = check(&h, R).await;
    let a = app(&a, "web");
    assert_eq!(a["state"], "not_proven", "{a:#}");
    let (status, text) = says(a, "canary");
    assert_eq!(status, "missing");
    assert!(text.contains("never arrived") && text.contains("DSN and release name"), "{text}");

    // The alarm: one delivery per release × app, however often the check runs.
    check(&h, R).await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitoring_unproven'").await, 1);
    for _ in 0..200 {
        if !seen.lock().await.is_empty() {
            break;
        }
        h.drain().await;
        tokio::task::yield_now().await;
    }
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 1, "{got:?}");
    let payload: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!(payload["trigger"], "monitoring_unproven");
    assert!(payload["issue"].is_null());
    assert_eq!(payload["monitoring"]["release"], R);
    assert!(payload["text"].as_str().unwrap().contains("has been live for"), "{payload:#}");
    assert_eq!(payload["monitoring"]["missing"], json!(["canary"]), "{payload:#}");

    // `GET …/alarms` names it (admin key).
    let (status, alarms) = h.get_as(&h.a.admin_key, "/api/v1/projects/app/alarms").await;
    assert_eq!(status, 200);
    let m = alarms["data"]["alarms"].as_array().unwrap().iter().find(|x| x["check"].as_str().unwrap().starts_with("monitoring.")).cloned();
    let m = m.unwrap_or_else(|| panic!("{alarms:#}"));
    assert_eq!(m["level"], "alarm");
    assert!(m["summary"].as_str().unwrap().contains(R) && m["fix"].as_str().unwrap().contains("DSN"), "{m:#}");
    // Registering with a key of another kind than read / admin is refused; the token is never shown again.
    let res = h.http.post(h.url("/api/v1/projects/app/canaries")).bearer_auth(&h.a.ingest_key).json(&json!({ "release": R })).send().await.unwrap();
    assert_eq!(res.status(), 403);
    assert!(h.get(&format!("/canaries/{id}")).await["data"]["token"].is_null());
}

#[tokio::test]
async fn resolve_check_proves_a_frame_through_this_builds_map() {
    let h = start().await;
    upload_maps(&h, SET, R).await;
    let res = h
        .http
        .post(h.url(&format!("/api/v1/projects/app/artifact-sets/{SET}/resolve-check")))
        .bearer_auth(&h.a.read_key)
        .json(&json!({ "frames": [
            { "kind": "js", "file": "https://app.example.com/assets/app.min.js", "line": 1, "column": 316 },
            { "kind": "js", "file": "https://app.example.com/assets/app.min.js", "line": 9, "column": 5 },
            { "kind": "native", "file": "x", "line": 1 } ] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    let frames = body["data"]["frames"].as_array().unwrap();
    assert!(frames[0]["resolved"]["file"].as_str().unwrap().ends_with("offer.ts"), "{body:#}");
    assert!(frames[0]["resolved"]["line"].as_u64().unwrap() > 1);
    assert!(frames[1]["resolved"].is_null() && frames[1]["reason"].as_str().unwrap().contains("no mapping"), "{body:#}");
    assert!(frames[2]["reason"].as_str().unwrap().contains("not supported yet"), "{body:#}");
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/artifact-sets/nope/resolve-check"))
        .bearer_auth(&h.a.read_key)
        .json(&json!({ "frames": [{ "kind": "js", "file": "a.js", "line": 1, "column": 1 }] }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
}

/// A pipeline call with `key`: status and body.
async fn pipeline(h: &Harness, key: &str, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = h.http.request(method, h.url(&format!("/api/v1/projects/app{path}"))).bearer_auth(key);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_build_pipeline_proves_its_release_with_the_upload_key_alone() {
    // CI holds one secret, the upload key (docs/adr/0038 "The pipeline routes in the split
    // deployment"): symbol upload, canary, read-back, the monitoring state, resolve-check and the
    // fix-attempt report all take it; nothing of the issues or events does.
    let h = start().await;
    let up = h.a.upload_key.clone();
    let (get, post) = (reqwest::Method::GET, reqwest::Method::POST);
    upload_maps(&h, SET, R).await;
    let (status, reg) = pipeline(&h, &up, post.clone(), "/canaries", Some(json!({ "release": R, "platform": "web", "ttl_seconds": 900 }))).await;
    assert_eq!(status, 201, "{reg}");
    let (id, token) = (reg["data"]["id"].as_str().unwrap().to_string(), reg["data"]["token"].as_str().unwrap().to_string());
    let session = Uuid::now_v7();
    h.ingest(
        vec![
            ev("session", "session.start", json!({ "session_id": session })),
            healthy(),
            js_error(&format!("Argus verification error (web) {token}"), json!({ "session_id": session })),
        ],
        web(R, Some(SET)),
    )
    .await;
    check(&h, R).await;

    let (status, c) = pipeline(&h, &up, get.clone(), &format!("/canaries/{id}"), None).await;
    assert_eq!((status, c["data"]["state"].as_str()), (200, Some("arrived")), "{c:#}");
    let arrival = c["data"]["arrivals"][0].clone();
    assert_eq!((arrival["grouping"].as_str(), arrival["symbolication_status"].as_str()), (Some("canary"), Some("symbolicated")), "{arrival:#}");
    assert!(arrival["top_frame"]["file"].as_str().unwrap().ends_with("offer.ts"), "{arrival:#}");
    assert!(c["data"]["token"].is_null(), "the token is never shown again: {c:#}");

    let (status, m) = pipeline(&h, &up, get.clone(), &format!("/releases/{R}/monitoring"), None).await;
    assert_eq!(status, 200, "{m}");
    assert_eq!(app(m["data"]["apps"].as_array().unwrap(), "web")["state"], "proven", "{m:#}");

    let frame = json!({ "frames": [{ "kind": "js", "file": "https://app.example.com/assets/app.min.js", "line": 1, "column": 316 }] });
    let (status, rc) = pipeline(&h, &up, post.clone(), &format!("/artifact-sets/{SET}/resolve-check"), Some(frame)).await;
    assert_eq!(status, 200, "{rc}");
    assert!(rc["data"]["frames"][0]["resolved"]["file"].as_str().unwrap().ends_with("offer.ts"), "{rc:#}");

    // The canary's issue and event stay out of the upload key's reach, and so does everything
    // else the read API serves.
    let issue = arrival["issue_id"].as_str().unwrap();
    let event = arrival["event_id"].as_str().unwrap();
    for path in [format!("/issues/{issue}"), format!("/events/{event}"), "/issues".into(), "/monitoring".into(), "/diagnose".into()] {
        let (status, body) = pipeline(&h, &up, get.clone(), &path, None).await;
        assert_eq!(status, 403, "{path}: {body}");
    }

    // The fix-attempt report: an attempt registered by the fix runner (admin key here), the merge
    // reported by CI with the upload key. CI gets back what it reported, not the attempt's notes.
    h.ingest(vec![js_error("Checkout failed for cart C-1", json!({ "session_id": session }))], web(R, Some(SET))).await;
    h.drain().await;
    let list = h.get("/issues?q=Checkout%20failed").await;
    let ordinary = list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("{list}")).to_string();
    let pr = "https://example.com/acme/app/pull/77";
    let (status, created) = pipeline(
        &h,
        &h.a.admin_key,
        post.clone(),
        &format!("/issues/{ordinary}/fix-attempts"),
        Some(json!({ "pr_url": pr, "branch": "argus/fix-77", "agent": "fix-runner" })),
    )
    .await;
    assert!(status == 201 || status == 200, "{created}");
    let merge = "aa11bb22cc33dd44ee55ff6600112233445566ff";
    let report = json!({ "pr_url": pr, "state": "merged", "merge_commit_sha": merge });
    let (status, merged) = pipeline(&h, &up, post.clone(), "/fix-attempts/report", Some(report.clone())).await;
    assert_eq!((status, merged["data"]["matched"].as_u64()), (200, Some(1)), "{merged}");
    let attempt = &merged["data"]["results"][0]["attempt"];
    assert_eq!(
        (attempt["state"].as_str(), attempt["merge_commit_sha"].as_str(), attempt["issue_id"].as_str()),
        (Some("merged"), Some(merge), Some(ordinary.as_str())),
        "{merged:#}"
    );
    let mut keys: Vec<&str> = attempt.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["id", "issue_id", "merge_commit_sha", "pr_url", "release", "state"], "{attempt:#}");
    // The admin key's answer is the full attempt, as before.
    let (_, full) = pipeline(&h, &h.a.admin_key, post.clone(), "/fix-attempts/report", Some(report)).await;
    assert!(full["data"]["results"][0]["attempt"]["stage"].is_string(), "{full:#}");
    // No other fix-attempt route takes the upload key.
    let attempts = format!("/issues/{ordinary}/fix-attempts");
    assert_eq!(pipeline(&h, &up, get.clone(), &attempts, None).await.0, 403);
    assert_eq!(pipeline(&h, &up, post.clone(), &attempts, Some(json!({ "pr_url": pr }))).await.0, 403);

    // Another project's or another tenant's upload key reaches none of it.
    let other = h.db.create_project(h.a.tenant_id, "other", "other").await.unwrap();
    let other_up = h.db.create_api_key(h.a.tenant_id, Some(other.id), argus_storage_postgres::auth::KeyKind::Upload, "ci").await.unwrap();
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    let any_frame = json!({ "frames": [{ "kind": "js", "file": "a.js", "line": 1, "column": 1 }] });
    for key in [&other_up, &b.upload_key] {
        assert_eq!(pipeline(&h, key, get.clone(), &format!("/canaries/{id}"), None).await.0, 404);
        assert_eq!(pipeline(&h, key, get.clone(), &format!("/releases/{R}/monitoring"), None).await.0, 404);
        assert_eq!(pipeline(&h, key, post.clone(), &format!("/artifact-sets/{SET}/resolve-check"), Some(any_frame.clone())).await.0, 404);
        assert_eq!(pipeline(&h, key, post.clone(), "/canaries", Some(json!({ "release": R }))).await.0, 404);
    }
}

#[tokio::test]
async fn an_expected_kind_the_previous_release_sent_is_missing_only_after_the_two_stage_gate() {
    // The previous release of the same app sent navigation events (15 of 75, a share of 0.2); this
    // one sends none. 20 events predict 4: a candidate, not missing. 30 more predict 6 on data
    // counted after that look (≥ 5) while all 50 predict only 10 (< 14, the "at once" rule): the
    // gate, not one look, makes it missing (docs/adr/0038 §2, ADR 0030 §4).
    let h = start().await;
    const PREV: &str = "web@1.0.0";
    let sessions = |n: usize| (0..n).map(|_| ev("session", "session.start", json!({}))).collect::<Vec<_>>();
    let mut prev = sessions(60);
    prev.extend((0..15).map(|_| ev("navigation", "navigation", json!({}))));
    h.ingest(prev, web(PREV, None)).await;
    let first = check(&h, PREV).await;
    assert_eq!(says(app(&first, "web"), "expected_kinds").0, "not_applicable", "the first release has nothing to compare with");

    h.ingest(sessions(20), web(R, None)).await;
    let a = check(&h, R).await;
    let p = part(app(&a, "web"), "expected_kinds").clone();
    assert_eq!(p["status"], "unknown", "{p:#}");
    assert_eq!(p["reason"], "Still collecting enough events to compare with the previous release.");
    assert_eq!(p["evidence"]["checking"][0]["kind"], "navigation", "{p:#}");
    assert_eq!(p["evidence"]["previous_release"], PREV);
    let candidate_since = p["since"].clone();

    h.ingest(sessions(30), web(R, None)).await;
    let a = check(&h, R).await;
    let a = app(&a, "web");
    let p = part(a, "expected_kinds");
    assert_eq!(p["status"], "missing", "{p:#}");
    assert_eq!(
        p["reason"], "This release sent no `navigation` events, while release `web@1.0.0` of the same app sent 15 of 75 (20 %).",
        "the plain reason: {p:#}"
    );
    assert!(p["fix"].as_str().unwrap().contains("init option or integration may have been removed"), "{p:#}");
    assert_eq!(p["evidence"]["missing"][0]["expected_now"], 10.0, "below the at-once bound of 14: only the gate confirms it");
    assert!(p["since"].is_string() && p["since"] != candidate_since, "since = the evaluation at which it became missing: {p:#}");
    // Not critical: the release is partly proven, and nothing alarms.
    assert_eq!(a["state"], "partly", "{a:#}");
    assert!(a["summary"].as_str().unwrap().contains("the usual kinds of events arrive"), "{a:#}");
    assert!(a["alerted_at"].is_null(), "{a:#}");
    // Confirmed stays confirmed, with its `since`, however often the check runs.
    let again = check(&h, R).await;
    assert_eq!(part(app(&again, "web"), "expected_kinds")["status"], "missing");
    assert_eq!(part(app(&again, "web"), "expected_kinds")["since"], p["since"]);
}

#[tokio::test]
async fn a_browser_or_app_error_whose_trace_holds_a_backend_event_proves_the_trace_link() {
    let h = start().await;
    let (web_trace, ios_trace) = (format!("{:032x}", 0xabc1), format!("{:032x}", 0xabc2));
    // The backend's spans of both requests (the server continued the client's trace).
    let span = |trace: &str, n: u64| {
        json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "POST /api/offers", "occurred_at": now_iso(), "trace_id": trace,
                "span_id": format!("{:016x}", 0x100 + n), "parent_span_id": format!("{:016x}", 7), "duration_ms": 40,
                "span": { "kind": "server", "status": "error" } })
    };
    h.ingest(vec![span(&web_trace, 1), span(&ios_trace, 2)], json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" })).await;
    let in_trace = |trace: &str| json!({ "trace_id": trace, "span_id": format!("{:016x}", 5) });
    h.ingest(vec![healthy(), js_error("Offer exceeds the limit", in_trace(&web_trace))], web(R, Some(SET))).await;
    const IOS: &str = "ios@2.0.0";
    h.ingest(
        vec![healthy(), js_error("Offer exceeds the limit", in_trace(&ios_trace))],
        json!({ "release": IOS, "environment": "production", "platform": "ios" }),
    )
    .await;

    let a = check(&h, R).await;
    let p = part(app(&a, "web"), "trace_link");
    assert_eq!(p["status"], "proven", "{p:#}");
    assert!(p["reason"].is_null() && p["fix"].is_null(), "{p:#}");
    assert!(p["evidence"]["summary"].as_str().unwrap().contains("joined a server trace"), "{p:#}");
    assert!(p["since"].is_string());
    let i = check(&h, IOS).await;
    let p = part(app(&i, "ios"), "trace_link");
    assert_eq!(p["status"], "proven", "the mobile app's error joined the backend trace too: {p:#}");
    // The backend starts its own traces: the part does not apply to it.
    let api = check(&h, "api@1.0.0").await;
    assert_eq!(says(app(&api, "node"), "trace_link").0, "not_applicable");
}

/// Inserts a stored check of `release` × (production, `platform`) of `t`: live for `live_days`,
/// last evaluated `evaluated_days` ago.
async fn stored_check(h: &Harness, t: &argus_e2e::Tenant, platform: &str, release: &str, live_days: i32, evaluated_days: i32) {
    let mut tx = h.db.tenant_tx(t.tenant_id).await.unwrap();
    sqlx::query(
        "INSERT INTO release_monitoring (tenant_id, project_id, environment, platform, release, state, since, live_since, summary, kind_counts, evaluated_at)
         VALUES ($1, $2, 'production', $3, $4, 'proven', now(), now() - make_interval(days => $5), 'old', '{\"session\": 90}',
                 now() - make_interval(days => $6))",
    )
    .bind(t.tenant_id)
    .bind(t.project_id)
    .bind(platform)
    .bind(release)
    .bind(live_days)
    .bind(evaluated_days)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn count_in(h: &Harness, t: &argus_e2e::Tenant, q: &str) -> i64 {
    let mut tx = h.db.tenant_tx(t.tenant_id).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(q.to_string())).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
}

#[tokio::test]
async fn retention_removes_old_canaries_checks_and_queue_rows_keeps_recent_ones_and_each_apps_baseline() {
    use argus_storage_postgres::monitoring::{self as store, AppKey, Removed};
    let h = start().await;
    let retention = argus_storage_postgres::maintenance::Retention::default();
    // An old canary that arrived, and a recent one.
    let (old, token) = canary(&h, R, Some("web")).await;
    h.ingest(vec![js_error(&format!("Argus verification error (web) {token}"), json!({}))], web(R, Some(SET))).await;
    let apps = check(&h, R).await;
    assert!(apps.iter().any(|a| a["platform"] == "web"), "evaluated now: {apps:#?}");
    let (recent, _) = canary(&h, R, Some("web")).await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM canary_arrivals").await, 1);
    // Expired 31 days ago: past the error retention (30 days), when its error event goes too.
    sql(&h, &format!("UPDATE canaries SET expires_at = now() - interval '31 days' WHERE id = '{old}'")).await;
    // Stored checks: the web app's two old releases (R is its newest and current); the ios app's
    // releases are all old, and its newest is the next release's baseline for the expected kinds.
    stored_check(&h, &h.a, "web", "web@0.1.0", 60, 20).await;
    stored_check(&h, &h.a, "web", "web@0.2.0", 40, 15).await;
    stored_check(&h, &h.a, "ios", "ios@0.9.0", 60, 30).await;
    stored_check(&h, &h.a, "ios", "ios@1.0.0", 40, 20).await;
    // Evaluated within the timeline retention (14 days): kept although not the newest.
    stored_check(&h, &h.a, "web", "web@0.3.0", 30, 13).await;
    sql(&h, "UPDATE monitoring_runs SET ran_at = now() - interval '20 days', queued_at = NULL").await;

    // Another tenant with the same kind of old rows: untouched by tenant A's retention.
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/other/canaries"))
        .bearer_auth(&b.read_key)
        .json(&json!({ "release": R, "platform": "web", "ttl_seconds": 900 }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    stored_check(&h, &b, "web", "web@0.1.0", 60, 20).await;
    stored_check(&h, &b, "web", "web@0.2.0", 40, 15).await;
    {
        let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
        sqlx::query("UPDATE canaries SET expires_at = now() - interval '31 days'").execute(&mut *tx).await.unwrap();
        sqlx::query("UPDATE monitoring_runs SET ran_at = now() - interval '20 days', queued_at = NULL").execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(count_in(&h, &b, "SELECT count(*) FROM monitoring_runs").await, 1, "the canary registration queued B's evaluation");

    let r = h.db.retention_tenant(h.a.tenant_id, retention, chrono::Utc::now()).await.unwrap();
    assert_eq!(r.monitoring, Removed { canaries: 1, canary_arrivals: 1, checks: 3, runs: 1 }, "{r:?}");
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/canaries/{old}")).await.0, 404);
    assert_eq!(h.get(&format!("/canaries/{recent}")).await["data"]["state"], "waiting");
    assert_eq!(scalar(&h, "SELECT count(*) FROM canary_arrivals").await, 0);
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let mut left: Vec<String> = sqlx::query_scalar("SELECT platform || ':' || release FROM release_monitoring").fetch_all(&mut *tx).await.unwrap();
    left.sort();
    assert_eq!(left, ["ios:ios@1.0.0".to_string(), "web:web@0.3.0".into(), format!("web:{R}")]);
    // The baseline that stayed still serves the next release of its app.
    let next = AppKey { environment: "production".into(), platform: "ios".into(), release: "ios@1.1.0".into() };
    let prev = store::previous_profile(&mut tx, h.a.project_id, &next, chrono::Utc::now()).await.unwrap();
    assert_eq!(prev.map(|(r, _)| r).as_deref(), Some("ios@1.0.0"));
    tx.commit().await.unwrap();
    assert_eq!(scalar(&h, "SELECT count(*) FROM monitoring_runs").await, 0);
    // Tenant B's rows are all still there; its own retention removes them.
    assert_eq!(count_in(&h, &b, "SELECT count(*) FROM canaries").await, 1);
    assert_eq!(count_in(&h, &b, "SELECT count(*) FROM release_monitoring").await, 2);
    assert_eq!(count_in(&h, &b, "SELECT count(*) FROM monitoring_runs").await, 1);
    let rb = h.db.retention_tenant(b.tenant_id, retention, chrono::Utc::now()).await.unwrap();
    assert_eq!(rb.monitoring, Removed { canaries: 1, canary_arrivals: 0, checks: 1, runs: 1 }, "{rb:?}");
    // A second run finds nothing more; the next evaluation queues the project again.
    assert_eq!(h.db.retention_tenant(h.a.tenant_id, retention, chrono::Utc::now()).await.unwrap().monitoring.total(), 0);
    check(&h, R).await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM monitoring_runs").await, 1);
}

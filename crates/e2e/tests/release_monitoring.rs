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
use argus_storage_postgres::diagnosis::{self, Scope};
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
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
    upload_maps_to(h, &h.a, set, release, "web").await;
}

/// The fixture's map and bundle as build `set` of `release` and `platform`, into `t`'s project.
async fn upload_maps_to(h: &Harness, t: &argus_e2e::Tenant, set: &str, release: &str, platform: &str) {
    let dist = fixtures().join("js/dist");
    let manifest = json!({
        "schema_version": 1, "artifact_set_id": set, "platform": platform, "release": release,
        "files": [{ "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": "", "size": 0 },
                  { "kind": "js_bundle", "name": "/assets/app.min.js", "sha256": "", "size": 0 }]
    });
    let files = [
        ("assets/app.min.js.map", std::fs::read(dist.join("app.min.js.map")).unwrap()),
        ("/assets/app.min.js", std::fs::read(dist.join("app.min.js")).unwrap()),
    ];
    h.upload_set(t, manifest, &files).await;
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
    // Release 2 built and uploaded its own build, yet its app names the build of release 1: the
    // id baked into the app is not the build that was uploaded, so the old map prints wrong lines.
    // (Until 2026-11-15 this case was built without release 2's own upload — which is exactly a
    // later release legitimately running the build of an earlier one, and is now proven:
    // `a_later_release_running_the_build_of_an_earlier_one_is_proven_by_that_builds_symbols`.)
    let h = start().await;
    upload_maps(&h, "web-build-1000", "web@1.0.0").await;
    upload_maps(&h, SET, R).await;
    let e = js_error("Offer exceeds the limit", json!({}));
    let id = e["event_id"].as_str().unwrap().to_string();
    h.ingest(vec![healthy(), e], web(R, Some("web-build-1000"))).await;
    let a = check(&h, R).await;
    assert_eq!(h.event(&id).await["symbolication_status"], "symbolicated", "the old map resolved the frames");
    let (status, text) = says(app(&a, "web"), "symbols");
    assert_eq!(status, "missing", "even though the old map resolved the frames");
    assert!(text.contains("whose symbols belong to release `web@1.0.0`, but release `web@2.0.0` uploaded its own build as `web-build-2000`"), "{text}");
    assert_eq!(app(&a, "web")["state"], "not_proven");
    assert!(probe_verdict(app(&a, "web")).starts_with("fail symbols: The app says it is build `web-build-1000`"), "{}", probe_verdict(app(&a, "web")));

    // The app names one build id, this release's symbols were uploaded under another.
    let h = start().await;
    upload_maps(&h, SET, R).await;
    h.ingest(vec![healthy(), js_error("Offer exceeds the limit", json!({}))], web(R, Some("web-build-2001"))).await;
    let a = check(&h, R).await;
    let (status, text) = says(app(&a, "web"), "symbols");
    assert_eq!(status, "missing");
    assert!(text.contains("The app names build `web-build-2001`, but this release's symbols were uploaded as `web-build-2000`"), "{text}");

    // The web app names a build that was uploaded as the node side of an earlier release.
    let h = start().await;
    upload_maps_to(&h, &h.a, "web-build-1000-node", "web@1.0.0", "node").await;
    h.ingest(vec![healthy(), js_error("Offer exceeds the limit", json!({}))], web(R, Some("web-build-1000-node"))).await;
    let a = check(&h, R).await;
    let (status, text) = says(app(&a, "web"), "symbols");
    assert_eq!(status, "missing");
    assert!(text.contains("was uploaded as a `node` build (for release `web@1.0.0`), not as this `web` app"), "{text}");
}

/// Production (SNK, 2026-11-15): the deploy pipeline builds the web image once per content and
/// deploys the same image for a later commit that does not touch the web app. The release name is
/// the deploy commit, given to the app at runtime; the build id is fixed at build time.
const REL_A: &str = "52cd7489";
const REL_B: &str = "bc2425dc";
const BUILD: &str = "next-01a1df0a36277d55a0ffb2b389415d0a";

/// A canary of `release` sent with a session and a health report, naming `set`; its id.
async fn canary_through(h: &Harness, release: &str, set: &str) -> String {
    let (id, token) = canary(h, release, Some("web")).await;
    let session = Uuid::now_v7();
    h.ingest(
        vec![
            ev("session", "session.start", json!({ "session_id": session })),
            healthy(),
            js_error(&format!("Argus verification error (web) {token}"), json!({ "session_id": session })),
        ],
        web(release, Some(set)),
    )
    .await;
    id
}

#[tokio::test]
async fn a_later_release_running_the_build_of_an_earlier_one_is_proven_by_that_builds_symbols() {
    let h = start().await;
    // Release A builds and uploads its build; its errors resolve through it.
    upload_maps(&h, BUILD, REL_A).await;
    canary_through(&h, REL_A, BUILD).await;
    let a = check(&h, REL_A).await;
    let a = probe_reads(&a, "web", None).unwrap();
    assert_eq!((a["state"].as_str(), probe_verdict(a).as_str()), (Some("proven"), "pass"), "{a:#}");
    assert!(part(a, "symbols")["reason"].is_null(), "its own build: nothing to note: {a:#}");

    // Release B runs the same image: its errors name the same build, nothing new is uploaded.
    let canary_b = canary_through(&h, REL_B, BUILD).await;
    let b = check(&h, REL_B).await;
    let b = probe_reads(&b, "web", None).unwrap();
    assert_eq!(b["state"], "proven", "{b:#}");
    let symbols = part(b, "symbols");
    assert_eq!(symbols["status"], "proven", "{b:#}");
    assert!(
        symbols["reason"].as_str().unwrap().contains(&format!("runs build `{BUILD}`, whose symbols were first uploaded for release `{REL_A}`")),
        "{symbols:#}"
    );
    let first = &symbols["evidence"]["same_build_as"];
    assert_eq!((first[0]["artifact_set_id"].as_str(), first[0]["first_uploaded_for_release"].as_str()), (Some(BUILD), Some(REL_A)), "{symbols:#}");
    assert!(first[0]["uploaded_at"].is_string() && first.as_array().unwrap().len() == 1, "{symbols:#}");
    assert!(symbols["fix"].is_null());
    // What the published 0.8.1 `argus-build verify --release B` turns this into.
    assert_eq!(probe_verdict(b), "pass");
    // Its own canary resolved to the source line through that build (the probe's symbols step).
    let c = h.get(&format!("/canaries/{canary_b}")).await["data"].clone();
    assert_eq!(c["arrivals"][0]["symbolication_status"], "symbolicated", "{c:#}");
    assert!(c["arrivals"][0]["top_frame"]["file"].as_str().unwrap().ends_with("offer.ts"), "{c:#}");
    // The pipeline route the probe reads (upload key) and the MCP tool say the same.
    let (status, m) = pipeline(&h, &h.a.upload_key, reqwest::Method::GET, &format!("/releases/{REL_B}/monitoring"), None).await;
    assert_eq!(status, 200);
    assert_eq!(probe_verdict(probe_reads(m["data"]["apps"].as_array().unwrap(), "web", Some("production")).unwrap()), "pass", "{m:#}");
    let v = mcp_call(&h, "get_release_monitoring", json!({ "project": "app", "release": REL_B })).await;
    assert_eq!(v["data"]["apps"][0]["state"], "proven", "{v:#}");
    // The resolve-check the probe runs for a mobile build is keyed by the build alone.
    let (status, r) = pipeline(
        &h,
        &h.a.upload_key,
        reqwest::Method::POST,
        &format!("/artifact-sets/{BUILD}/resolve-check"),
        Some(json!({ "frames": [{ "kind": "js", "file": "https://app.example.com/assets/app.min.js", "line": 1, "column": 316 }] })),
    )
    .await;
    assert_eq!(status, 200, "{r:#}");
    assert!(r["data"]["frames"][0]["resolved"]["file"].as_str().unwrap().ends_with("offer.ts"), "{r:#}");
    // A stays proven: one build serves both.
    assert_eq!(app(&check(&h, REL_A).await, "web")["state"], "proven");
}

#[tokio::test]
async fn a_build_of_an_earlier_release_proves_nothing_when_it_is_gone_not_ready_or_not_this_projects() {
    // Evicted by the quota after it resolved A's errors: B's errors cannot be read.
    let h = start().await;
    upload_maps(&h, BUILD, REL_A).await;
    canary_through(&h, REL_A, BUILD).await;
    assert_eq!(app(&check(&h, REL_A).await, "web")["state"], "proven");
    sql(&h, &format!("UPDATE artifacts SET state = 'evicted' WHERE set_id = (SELECT id FROM artifact_sets WHERE artifact_set_id = '{BUILD}')")).await;
    sql(&h, &format!("UPDATE artifact_sets SET evicted_at = now(), evicted_reason = 'quota' WHERE artifact_set_id = '{BUILD}'")).await;
    canary_through(&h, REL_B, BUILD).await;
    let b = check(&h, REL_B).await;
    let (status, text) = says(app(&b, "web"), "symbols");
    assert_eq!(status, "missing", "{text}");
    assert!(text.contains(&format!("The symbols of build `{BUILD}` were removed by the project's artifact storage quota")), "{text}");
    assert!(probe_verdict(app(&b, "web")).starts_with("fail symbols:"));
    // A, whose errors resolved before the eviction, is no longer proven either: its next errors cannot be read.
    assert_eq!(says(app(&check(&h, REL_A).await, "web"), "symbols").0, "missing");

    // An upload of A's build that never finished: B's errors wait on it.
    let h = start().await;
    let manifest = json!({ "schema_version": 1, "artifact_set_id": BUILD, "platform": "web", "release": REL_A,
                           "files": [{ "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": "0".repeat(64), "size": 10 }] });
    let res = h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&manifest).send().await.unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    canary_through(&h, REL_B, BUILD).await;
    let b = check(&h, REL_B).await;
    let (status, text) = says(app(&b, "web"), "symbols");
    assert_eq!(status, "missing", "{text}");
    assert!(text.contains(&format!("The upload of build `{BUILD}` was started but never finished")), "{text}");

    // The same build id uploaded for release A by another project of the tenant and by another
    // tenant: neither counts for this project's release B (the facts join on the project).
    let h = start().await;
    use argus_storage_postgres::auth::KeyKind;
    let project = h.db.create_project(h.a.tenant_id, "other", "other").await.unwrap();
    let key = |kind| h.db.create_api_key(h.a.tenant_id, Some(project.id), kind, "ci");
    let other = argus_e2e::Tenant {
        tenant_id: h.a.tenant_id,
        project_id: project.id,
        slug: "other".into(),
        ingest_key: key(KeyKind::Ingest).await.unwrap(),
        upload_key: key(KeyKind::Upload).await.unwrap(),
        read_key: key(KeyKind::Read).await.unwrap(),
        admin_key: key(KeyKind::Admin).await.unwrap(),
    };
    let b_tenant = Harness::make_tenant(&h.db, "tenant-b", "elsewhere").await;
    upload_maps_to(&h, &other, BUILD, REL_A, "web").await;
    upload_maps_to(&h, &b_tenant, BUILD, REL_A, "web").await;
    canary_through(&h, REL_B, BUILD).await;
    let b = check(&h, REL_B).await;
    let a = app(&b, "web");
    let (status, text) = says(a, "symbols");
    assert_eq!(status, "missing", "{a:#}");
    assert!(text.contains(&format!("No symbols were uploaded for build `{BUILD}`")), "{text}");
    let named = &part(a, "symbols")["evidence"]["named"];
    assert!(named.as_array().unwrap().iter().all(|n| n["set_known"] != true && n["set_release"].is_null()), "{named:#}");
    assert!(part(a, "symbols")["evidence"].get("same_build_as").is_none());
    assert!(probe_verdict(a).starts_with("fail symbols: No symbols were uploaded"), "{}", probe_verdict(a));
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

/// The shape of the first real Android store build (2026-11-15): an app that sets
/// `tracePropagationTargets: []` on purpose, in a project whose backend sends to Argus. Its failed
/// requests are spans of their own (`trace_propagated: false`) and the error made from one carries
/// that request's trace id: no backend could have continued it, so the link is not applicable when
/// the SDK says propagation is off, unknown when an older SDK does not say, and still missing for an
/// app whose requests did send `traceparent` and do not join.
#[tokio::test]
async fn an_app_that_does_not_propagate_traces_has_no_link_to_prove() {
    let h = start().await;
    h.ingest(
        vec![json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "GET /api/hours", "occurred_at": now_iso(), "trace_id": format!("{:032x}", 1),
                     "span_id": format!("{:016x}", 2), "duration_ms": 40, "span": { "kind": "server", "status": "ok" } })],
        json!({ "platform": "node", "release": "api@1.0.0", "environment": "production" }),
    )
    .await;
    let request = |trace: &str, propagated: bool| {
        let mut attributes = json!({ "method": "GET", "host": "[external]", "status_code": 503, "initiator": "fetch" });
        if !propagated {
            attributes["trace_propagated"] = json!(false);
        }
        ev(
            "network",
            "http.client",
            json!({ "trace_id": trace, "span_id": format!("{:016x}", 3), "duration_ms": 120, "outcome": "error", "level": "warning", "attributes": attributes }),
        )
    };
    let error_of = |trace: &str| js_error("Request failed with status 503", json!({ "trace_id": trace, "span_id": format!("{:016x}", 3) }));
    let android = |release: &str| json!({ "release": release, "environment": "production", "platform": "android" });
    let cases = [
        // Each case its own release, trace ids and health report.
        ("android@1.0.0", Some("off"), false, "not_applicable", "does not propagate traces"),
        (
            "android@1.0.1",
            None,
            false,
            "unknown",
            "No request of this app has sent `traceparent` yet (1 of its errors came from requests that did not send it)",
        ),
        ("android@1.0.2", Some("targets"), true, "missing", "do not link to the backend"),
    ];
    for (n, (release, says_propagation, propagated, _, _)) in cases.iter().enumerate() {
        let trace = format!("{:032x}", 0xd000 + n);
        let caps = match says_propagation {
            Some(p) => json!({ "durable_spool": true, "trace_propagation": p }),
            None => json!({ "durable_spool": true }),
        };
        let mut hl = health(caps);
        hl["platform"] = json!("android");
        h.ingest(vec![hl, request(&trace, *propagated), error_of(&trace)], android(release)).await;
    }
    for (release, _, _, status, text) in cases {
        let a = check(&h, release).await;
        let (got, reason) = says(app(&a, "android"), "trace_link");
        assert_eq!(got, status, "{release}: {reason}");
        assert!(reason.contains(text), "{release}: {reason}");
    }
    // The diagnosis of the app says the same, without a failure or warning.
    let d = h.get("/diagnose?platform=android&release=android@1.0.0").await;
    let t = d["data"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == "trace_link").unwrap().clone();
    assert_eq!(t["status"], "unknown", "{t:#}");
    assert!(t["summary"].as_str().unwrap().contains("does not propagate traces"), "{t:#}");
}

/// Health reports and trace evidence need every event of the window: one read serves all apps.
#[tokio::test]
async fn the_evidence_of_one_more_app_does_not_read_the_window_again() {
    let h = start().await;
    let (tenant, project) = (h.a.tenant_id, h.a.project_id);
    // Of every four events: a request of web@1 that sent `traceparent` (one in 1,000 failed), one of
    // web@2 that did not, one without a trace, and a server span in the trace of the next web@1
    // request. Every second server span has a parent, so it continued a trace.
    sql(
        &h,
        &format!(
            "INSERT INTO events (tenant_id, project_id, event_id, received_at, occurred_at, kind, name, platform, release, trace_id, parent_span_id, outcome, payload)
             SELECT '{tenant}', '{project}', gen_random_uuid(), now() - g * interval '10 milliseconds', now(),
                    CASE g % 4 WHEN 0 THEN 'span' ELSE 'network' END, 'x', CASE g % 4 WHEN 0 THEN 'node' ELSE 'web' END,
                    CASE g % 4 WHEN 0 THEN 'api@1' WHEN 2 THEN 'web@2' ELSE 'web@1' END,
                    CASE g % 4 WHEN 0 THEN 't' || (g + 1) WHEN 3 THEN NULL ELSE 't' || g END,
                    CASE g % 8 WHEN 4 THEN 'p' END, CASE g % 1000 WHEN 1 THEN 'error' ELSE 'ok' END,
                    CASE g % 4 WHEN 0 THEN '{{\"span\":{{\"kind\":\"server\"}}}}'::jsonb WHEN 2 THEN '{{\"attributes\":{{\"trace_propagated\":false}}}}' ELSE '{{}}' END
             FROM generate_series(1, 60000) g"
        ),
    )
    .await;
    h.ingest(vec![healthy()], web("web@2", None)).await;
    let mut owner = PgConnection::connect(&h.owner_url).await.unwrap();
    sqlx::query("ANALYZE events").execute(&mut owner).await.unwrap();

    const READS: &str = "SELECT COALESCE(sum(pg_stat_get_xact_blocks_fetched(oid)), 0)::bigint FROM pg_class WHERE relname LIKE 'events\\_%'";
    let (from, to) = (chrono::Utc::now() - chrono::Duration::hours(24), chrono::Utc::now());
    let of = |release: &str| Scope { release: Some(release.into()), platform: None, environment: None, session_id: None };
    let mut tx = h.db.tenant_tx(tenant).await.unwrap();
    let window = diagnosis::read_window(&mut tx, project, from, to, None).await.unwrap();
    let one = diagnosis::trace_links(&mut tx, project, from, to, &of("web@1"), &window).await.unwrap();
    assert_eq!((&one["server_events_in_window"], &one["server_requests_with_inbound_trace"]), (&json!(15_000), &json!(7_500)), "{one:#}");
    let web = &one["by_platform"]["web"];
    assert_eq!((&web["requests_propagated"], &web["requests_not_propagated"]), (&json!(15_000), &json!(0)), "{one:#}");
    // Request 1 is the only failed one whose trace has no server span (there is no event 0).
    let requests = &one["requests"];
    assert_eq!((&requests["examined"], &requests["joined_server"], &requests["example_unjoined"]), (&json!(60), &json!(59), &json!("t1")), "{one:#}");

    let before: i64 = sqlx::query_scalar(READS).fetch_one(&mut *tx).await.unwrap();
    let two = diagnosis::trace_links(&mut tx, project, from, to, &of("web@2"), &window).await.unwrap();
    let health = diagnosis::health_reports(&mut tx, project, &of("web@2"), &window).await.unwrap();
    let read = sqlx::query_scalar::<_, i64>(READS).fetch_one(&mut *tx).await.unwrap() - before;
    let web = &two["by_platform"]["web"];
    assert_eq!((&web["requests_propagated"], &web["requests_not_propagated"]), (&json!(0), &json!(15_000)), "{two:#}");
    assert_eq!((&two["requests"]["examined"], &two["server_events_in_window"]), (&json!(0), &json!(15_000)), "{two:#}");
    assert!(health.len() == 1 && health[0]["attributes"]["capabilities"]["durable_spool"] == true, "{health:#?}");
    // Planning alone looks into every index of every partition: about 550 blocks. The window has 1,200.
    assert!(read < 1_000, "judging one more app read {read} blocks of events");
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

/* ------------------------------------------- the environment-less placeholder (ADR 0038 §3a) */

/// The worker's real timing (grace 15 min, alarm after 30 min); the tests move the clocks.
async fn start_timed() -> Harness {
    let monitoring = argus_server::monitoring::Config { delay_secs: 0.0, interval_secs: 60.0, grace_secs: 900, alarm_after_secs: 1800 };
    Harness::start_options(Options {
        config: ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() },
        worker: WorkerConfig { monitoring, ..Default::default() },
        remote_mcp: true,
        ..Default::default()
    })
    .await
}

/// `minutes` pass for everything that says when the release showed up: the build upload, the
/// canary (registration and expiry), its arrival, the first event of each scope, the stored
/// `live_since`. Counting windows stay, so no event is counted twice.
async fn age(h: &Harness, minutes: i32) {
    let i = format!("interval '{minutes} minutes'");
    sql(h, &format!("UPDATE artifact_sets SET created_at = created_at - {i}")).await;
    sql(h, &format!("UPDATE canaries SET created_at = created_at - {i}, expires_at = expires_at - {i}")).await;
    sql(h, &format!("UPDATE canary_arrivals SET received_at = received_at - {i}")).await;
    sql(h, &format!("UPDATE release_scopes SET first_seen_at = first_seen_at - {i}")).await;
    sql(h, &format!("UPDATE release_monitoring SET live_since = live_since - {i}, since = since - {i}")).await;
}

fn in_env(environment: &str) -> Value {
    json!({ "release": R, "environment": environment, "platform": "web", "artifact_set_id": SET })
}

/// The app row `argus-build verify --release` 0.8.0 reads for a platform, exactly as
/// packages/build-tools/src/setup/release-proof.ts `appOf` picks it: the platform's rows, the one
/// whose environment equals `--environment` (absent and null are equal), else the first.
fn probe_reads<'a>(apps: &'a [Value], platform: &str, environment: Option<&str>) -> Option<&'a Value> {
    let rows: Vec<&Value> = apps.iter().filter(|a| a["platform"] == platform).collect();
    rows.iter().find(|a| a["environment"].as_str() == environment).or(rows.first()).copied()
}

/// What 0.8.0 turns that row into (`checkMonitoring`): `pass` when proven, `skip` for no traffic
/// or when nothing is missing, else `fail` with each missing part (the first named here).
fn probe_verdict(app: &Value) -> String {
    match app["state"].as_str().unwrap() {
        "proven" => "pass".into(),
        "no_traffic" => "skip".into(),
        state => match app["parts"].as_array().unwrap().iter().find(|p| p["status"] == "missing") {
            Some(p) => format!("fail {}: {}", p["id"].as_str().unwrap(), p["reason"].as_str().unwrap_or("")),
            None if state == "not_proven" => "fail".into(),
            None => "skip".into(),
        },
    }
}

async fn monitoring_rule(h: &Harness) -> std::sync::Arc<tokio::sync::Mutex<Vec<(String, String)>>> {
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
    seen
}

async fn monitoring_alarms(h: &Harness) -> Vec<Value> {
    let (status, alarms) = h.get_as(&h.a.admin_key, "/api/v1/projects/app/alarms").await;
    assert_eq!(status, 200, "{alarms}");
    alarms["data"]["alarms"].as_array().unwrap().iter().filter(|x| x["check"].as_str().unwrap_or("").starts_with("monitoring.")).cloned().collect()
}

#[tokio::test]
async fn a_build_and_canary_without_environment_join_the_environment_the_events_come_from() {
    // Production (SNK, 2026-11-15): the build upload and the canary know the release and
    // platform but no environment, every event says `dev-server`. Before §3a the
    // environment-less row they created stayed beside the real one and, 15 minutes after the
    // upload, said "No event from this release has reached Argus" — and `argus-build verify`
    // read that row.
    let h = start_timed().await;
    let seen = monitoring_rule(&h).await;
    upload_maps(&h, SET, R).await;
    // The web probe registers its canary without platform and environment.
    let (id, token) = canary(&h, R, None).await;
    let apps = check(&h, R).await;
    assert_eq!(apps.len(), 1, "one placeholder for the release's web app, the canary joined it: {apps:#?}");
    assert!(apps[0]["environment"].is_null() && apps[0]["state"] == "no_traffic", "{apps:#?}");
    assert_eq!(probe_verdict(probe_reads(&apps, "web", None).unwrap()), "skip");

    let session = Uuid::now_v7();
    h.ingest(
        vec![
            ev("session", "session.start", json!({ "session_id": session })),
            healthy(),
            ev("navigation", "navigation", json!({ "session_id": session })),
            js_error(&format!("Argus verification error (web) {token}"), json!({ "session_id": session })),
        ],
        in_env("dev-server"),
    )
    .await;
    for minutes in [0, 21, 20] {
        age(&h, minutes).await;
        let apps = check(&h, R).await;
        assert_eq!(apps.len(), 1, "after {minutes} more minutes: one row per environment, none without: {apps:#?}");
        let a = &apps[0];
        assert_eq!(a["environment"], "dev-server", "{a:#}");
        assert_eq!(a["state"], "proven", "after {minutes} more minutes: {a:#}");
        let events = part(a, "events");
        assert_eq!(events["status"], "proven");
        let by: Vec<&str> = events["evidence"]["by_kind"].as_object().unwrap().keys().map(String::as_str).collect();
        assert!(by.contains(&"navigation") && by.contains(&"error"), "{events:#}");
        assert!(a["alerted_at"].is_null(), "{a:#}");
        // The unchanged 0.8.0 probe, without --environment and with it.
        assert_eq!(probe_verdict(probe_reads(&apps, "web", None).unwrap()), "pass");
        assert_eq!(probe_verdict(probe_reads(&apps, "web", Some("dev-server")).unwrap()), "pass");
    }
    assert_eq!(scalar(&h, &format!("SELECT count(*) FROM release_monitoring WHERE release = '{R}'")).await, 1, "the placeholder row is gone");
    // The build was uploaded 41 minutes ago: the row is live since then, and nothing alarms.
    assert_eq!(
        scalar(&h, &format!("SELECT count(*) FROM release_monitoring WHERE release = '{R}' AND live_since <= now() - interval '40 minutes'")).await,
        1,
        "the environment row took the build's time"
    );
    assert_eq!(scalar(&h, "SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitoring_unproven'").await, 0);
    assert!(monitoring_alarms(&h).await.is_empty());
    assert!(seen.lock().await.is_empty());
    // The project list, the MCP tool and the canary say the same.
    let all = h.get("/monitoring").await["data"]["apps"].as_array().unwrap().clone();
    assert_eq!(all.iter().filter(|x| x["release"] == R).count(), 1, "{all:#?}");
    let v = mcp_call(&h, "get_release_monitoring", json!({ "project": "app", "release": R })).await;
    let mcp_apps = v["data"]["apps"].as_array().unwrap();
    assert_eq!((mcp_apps.len(), mcp_apps[0]["environment"].as_str(), mcp_apps[0]["state"].as_str()), (1, Some("dev-server"), Some("proven")), "{v:#}");
    let c = h.get(&format!("/canaries/{id}")).await["data"].clone();
    assert_eq!(c["arrivals"][0]["environment"], "dev-server", "{c:#}");
}

#[tokio::test]
async fn a_build_and_canary_from_which_nothing_arrives_anywhere_stay_not_proven() {
    // The honest case §3a keeps: a build was uploaded, a canary registered, and nothing at all
    // arrives in any environment. The placeholder is the release's web app.
    let h = start_timed().await;
    let seen = monitoring_rule(&h).await;
    upload_maps(&h, SET, R).await;
    canary(&h, R, None).await;
    let apps = check(&h, R).await;
    assert_eq!((apps.len(), apps[0]["state"].as_str()), (1, Some("no_traffic")), "{apps:#?}");
    assert_eq!(probe_verdict(probe_reads(&apps, "web", None).unwrap()), "skip");

    age(&h, 21).await;
    let apps = check(&h, R).await;
    assert_eq!(apps.len(), 1, "{apps:#?}");
    let a = &apps[0];
    assert!(a["environment"].is_null() && a["platform"] == "web", "{a:#}");
    assert_eq!(a["state"], "not_proven", "{a:#}");
    let (status, text) = says(a, "events");
    assert_eq!(status, "missing");
    assert!(text.starts_with("No event from this release has reached Argus in the 21 minutes since its build was uploaded."), "{text}");
    let evidence = &part(a, "events")["evidence"];
    assert_eq!(evidence["events"], 0);
    let mut by: Vec<&str> = evidence["seen_by"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    by.sort_unstable();
    assert_eq!(by, ["build", "canary", "checked"], "{evidence:#}");
    let verdict = probe_verdict(probe_reads(&apps, "web", None).unwrap());
    assert!(verdict.starts_with("fail events: No event from this release has reached Argus"), "{verdict}");

    // Live for 41 minutes without any traffic: still not proven, and — as ADR 0038 §4 has it — no
    // `monitoring_unproven` alarm, which needs traffic (a build uploaded long before people get it,
    // a store build in review, must not alarm); `argus-build verify` failing in CI is the signal.
    age(&h, 20).await;
    let apps = check(&h, R).await;
    assert_eq!((apps.len(), apps[0]["state"].as_str()), (1, Some("not_proven")), "{apps:#?}");
    check(&h, R).await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitoring_unproven'").await, 0);
    assert!(seen.lock().await.is_empty());
}

#[tokio::test]
async fn two_environments_of_one_release_are_judged_each_on_its_own() {
    // dev and prod of the same build: both rows stay, the build and the canary join both, and the
    // canary that arrived from dev proves dev only.
    let h = start_timed().await;
    monitoring_rule(&h).await;
    upload_maps(&h, SET, R).await;
    let (_, token) = canary(&h, R, None).await;
    check(&h, R).await;
    h.ingest(
        vec![ev("session", "session.start", json!({})), healthy(), js_error(&format!("Argus verification error (web) {token}"), json!({}))],
        in_env("dev"),
    )
    .await;
    h.ingest(vec![ev("session", "session.start", json!({})), healthy(), ev("navigation", "navigation", json!({}))], in_env("prod")).await;
    age(&h, 21).await;
    let apps = check(&h, R).await;
    let mut envs: Vec<&str> = apps.iter().map(|a| a["environment"].as_str().unwrap_or("<none>")).collect();
    envs.sort_unstable();
    assert_eq!(envs, ["dev", "prod"], "{apps:#?}");
    let dev = apps.iter().find(|a| a["environment"] == "dev").unwrap();
    let prod = apps.iter().find(|a| a["environment"] == "prod").unwrap();
    assert_eq!(dev["state"], "proven", "{dev:#}");
    assert_eq!(prod["state"], "partly", "prod's errors have not been seen yet: {prod:#}");
    let (status, text) = says(prod, "canary");
    assert_eq!(status, "unknown", "{prod:#}");
    assert!(text.contains("arrived from environment `dev`, not from `prod`") && text.contains("--environment prod"), "{text}");
    assert_eq!(says(prod, "symbols").0, "unknown");
    for a in [dev, prod] {
        assert_eq!(says(a, "events").0, "proven", "{a:#}");
        assert!(a["alerted_at"].is_null(), "{a:#}");
    }
    // The 0.8.0 probe: --environment picks its row, none picks one of them — never a placeholder.
    assert_eq!(probe_verdict(probe_reads(&apps, "web", Some("dev")).unwrap()), "pass");
    assert_eq!(probe_verdict(probe_reads(&apps, "web", Some("prod")).unwrap()), "skip");
    assert!(probe_reads(&apps, "web", None).unwrap()["environment"].is_string());
    assert_eq!(scalar(&h, "SELECT count(*) FROM release_monitoring WHERE environment = ''").await, 0);
}

/// A stored check as a server before §3a wrote it.
async fn stored_row(h: &Harness, environment: &str, release: &str, state: &str, kind_counts: &str, evaluated_hours: i32) {
    let parts = json!([{ "id": "events", "status": if state == "proven" { "proven" } else { "missing" }, "since": now_iso(),
                         "reason": "No event from this release has reached Argus in the 21 minutes since its build was uploaded.", "fix": null,
                         "evidence": { "events": 0, "live_for_seconds": 1278, "seen_by": ["checked", "canary", "build"] } }]);
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query(
        "INSERT INTO release_monitoring (tenant_id, project_id, environment, platform, release, state, since, live_since, summary, parts, kind_counts, evaluated_at)
         VALUES ($1, $2, $3, 'web', $4, $5, now(), now() - interval '40 minutes', 'stored', $6, $7::jsonb, now() - make_interval(hours => $8))",
    )
    .bind(h.a.tenant_id)
    .bind(h.a.project_id)
    .bind(environment)
    .bind(release)
    .bind(state)
    .bind(parts)
    .bind(kind_counts)
    .bind(evaluated_hours)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_placeholder_row_already_stored_is_absorbed_by_the_read_the_evaluation_and_the_retention() {
    // A database that holds the production rows: a not_proven environment-less placeholder beside
    // the proven dev-server row of the same release.
    let h = start_timed().await;
    monitoring_rule(&h).await;
    stored_row(&h, "dev-server", R, "proven", r#"{"error": 3, "session": 238}"#, 0).await;
    stored_row(&h, "", R, "not_proven", "{}", 0).await;
    // A quiet release (checked 3 hours ago, nothing live now) with the same pair.
    const OLD: &str = "web@1.9.0";
    stored_row(&h, "dev-server", OLD, "proven", r#"{"session": 50}"#, 3).await;
    stored_row(&h, "", OLD, "not_proven", "{}", 3).await;
    // A release with nothing but its placeholder is the honest case: it stays.
    const LONE: &str = "web@1.8.0";
    stored_row(&h, "", LONE, "not_proven", "{}", 3).await;
    // Another row of the release last checked more than a day before the placeholder does not
    // absorb it: the evaluation looks back one day, so it would evaluate the placeholder again.
    const STALE: &str = "web@1.7.0";
    stored_row(&h, "dev-server", STALE, "proven", r#"{"session": 50}"#, 30).await;
    stored_row(&h, "", STALE, "not_proven", "{}", 3).await;

    // Read before any evaluation ran: the placeholder is not listed, the 0.8.0 probe reads dev-server.
    let apps = h.get(&format!("/releases/{R}/monitoring")).await["data"]["apps"].as_array().unwrap().clone();
    assert_eq!(apps.len(), 1, "{apps:#?}");
    assert_eq!(probe_verdict(probe_reads(&apps, "web", None).unwrap()), "pass");
    let v = mcp_call(&h, "get_release_monitoring", json!({ "project": "app", "release": R })).await;
    assert_eq!(v["data"]["apps"].as_array().unwrap().len(), 1, "{v:#}");
    let all = h.get("/monitoring").await["data"]["apps"].as_array().unwrap().clone();
    assert!(all.iter().all(|x| !(x["release"] == R && x["environment"].is_null())), "{all:#?}");
    assert_eq!(h.get(&format!("/releases/{LONE}/monitoring")).await["data"]["apps"].as_array().unwrap().len(), 1);
    assert_eq!(h.get(&format!("/releases/{STALE}/monitoring")).await["data"]["apps"].as_array().unwrap().len(), 2);

    // The release gets traffic again: the evaluation deletes the placeholders it no longer checks.
    h.ingest(vec![ev("session", "session.start", json!({}))], in_env("dev-server")).await;
    check(&h, R).await;
    let placeholders = |r: &str| format!("SELECT count(*) FROM release_monitoring WHERE environment = '' AND release = '{r}'");
    assert_eq!(scalar(&h, &placeholders(R)).await, 0, "the evaluation absorbed the live release's placeholder");
    assert_eq!(scalar(&h, &placeholders(OLD)).await, 0, "and every other one of the project that a checked app absorbs");
    assert_eq!(scalar(&h, &placeholders(LONE)).await, 1);
    assert_eq!(scalar(&h, &placeholders(STALE)).await, 1);
    assert_eq!(scalar(&h, "SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitoring_unproven'").await, 0);
    assert!(monitoring_alarms(&h).await.is_empty());

    // The retention takes one written later for a quiet release, whatever its age, and leaves the rest.
    stored_row(&h, "", OLD, "not_proven", "{}", 3).await;
    let r = h.db.retention_tenant(h.a.tenant_id, argus_storage_postgres::maintenance::Retention::default(), chrono::Utc::now()).await.unwrap();
    assert_eq!(r.monitoring.checks, 1, "{r:?}");
    assert_eq!(scalar(&h, &placeholders(OLD)).await, 0);
    assert_eq!(scalar(&h, &placeholders(LONE)).await, 1);
    assert_eq!(scalar(&h, "SELECT count(*) FROM release_monitoring WHERE environment = 'dev-server'").await, 3);
}

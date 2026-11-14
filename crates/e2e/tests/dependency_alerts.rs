//! Dependency alerts and the inspection view (P4 G10) end to end: `argus.dependency.stats`
//! events exactly as the Node SDK sends them (`packages/sdk-node/src/dependency.ts`) through real
//! ingest, the real worker (the fold into 5-minute windows, the `evaluate_dependencies` job, the
//! alert delivery), a `dependency` rule with a real webhook, the inspection routes, and another
//! tenant that must see none of it.

use argus_e2e::{Harness, webhook_receiver};
use argus_server::ServerConfig;
use argus_server::dependencies::model::fingerprint_of;
use argus_storage_postgres::sqlx;
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;
use uuid::Uuid;

const SHAPE: &str = "SELECT … FROM \"offers\" WHERE \"offers\".\"id\" = ? AND status = ?";

fn fp() -> String {
    fingerprint_of(&["postgresql", "select id , title from \"offers\" where \"offers\" . \"id\" = ? and status = ?"])
}

fn defaults() -> Value {
    json!({ "release": "api@3.0.0", "environment": "production", "platform": "node" })
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// One `argus.dependency.stats` event as `flushDependencyStats` emits it: `{ interval_ms, entries }`,
/// each entry `{ f, s, n, e, b }` with 16 duration buckets that add up to `n`.
fn stats(runtime: Uuid, seq: i64, calls: i64, errors: i64) -> Value {
    let mut b = vec![0i64; 16];
    // Mostly (2, 5] ms, the failures at the statement timeout (5–10 s).
    b[2] = calls - errors;
    b[12] = errors;
    json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "runtime_id": runtime, "sequence": seq,
            "kind": "health", "name": "argus.dependency.stats", "level": "info",
            "attributes": { "interval_ms": 60000, "entries": [{ "f": fp(), "s": "postgresql", "n": calls, "e": errors, "b": b }] } })
}

/// A request that failed after a statement timeout, as `@getargus/node/pg` reports it: puts the
/// statement in the catalog and an issue on its causal path.
fn failing_request(runtime: Uuid) -> Vec<Value> {
    let t = format!("{:032x}", 0xd7a1_u128 << 32 | 0x11);
    let at = now_iso();
    vec![
        json!({ "event_id": Uuid::now_v7(), "occurred_at": at, "runtime_id": runtime, "sequence": 1, "kind": "span", "name": "POST /api/offer",
                "trace_id": t, "span_id": "a000000000000001", "duration_ms": 5100, "outcome": "error", "span": { "kind": "server", "status": "error" } }),
        json!({ "event_id": Uuid::now_v7(), "occurred_at": at, "runtime_id": runtime, "sequence": 2, "kind": "span", "name": "postgresql SELECT offers",
                "trace_id": t, "span_id": "a000000000000002", "parent_span_id": "a000000000000001", "duration_ms": 5003, "outcome": "timeout",
                "error_code": "57014", "level": "warning", "span": { "kind": "client", "status": "error" },
                "attributes": { "db.system": "postgresql", "db.operation": "SELECT", "db.tables": ["offers"], "db.statement_shape": SHAPE,
                                "db.statement_fingerprint": fp(), "slow_threshold_ms": 500 } }),
        json!({ "event_id": Uuid::now_v7(), "occurred_at": at, "runtime_id": runtime, "sequence": 3, "kind": "error", "fingerprint": ["OfferLoadFailed"],
                "trace_id": t, "span_id": "a000000000000001",
                "exception": { "handled": false, "capture_id": Uuid::now_v7(), "values": [{ "type": "OfferLoadFailed", "message": "could not load the offer",
                    "stack": { "format": "js", "frames": [{ "function": "load", "file": "app:///src/offer.ts", "line": 3, "column": 1 }] } }] } }),
    ]
}

async fn drain_all(h: &Harness) {
    while h.drain().await != Default::default() {}
}

/// Makes the tenant's dependency evaluation (and the deliveries it queues) due and runs it.
async fn evaluate(h: &Harness) {
    sqlx::query("UPDATE jobs SET run_at = now() WHERE kind = 'evaluate_dependencies' AND state = 'queued'").execute(h.db.pool()).await.unwrap();
    drain_all(h).await;
}

async fn bodies(seen: &Arc<Mutex<Vec<(String, String)>>>) -> Vec<Value> {
    seen.lock().await.iter().map(|(_, b)| serde_json::from_str(b).unwrap()).collect()
}

#[tokio::test]
async fn an_error_rate_over_the_window_alerts_once_and_recovers_once() {
    let h = Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await;
    let (url, seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "offers db", "trigger": "dependency", "webhook_url": url, "environment": "production", "cooldown_secs": 604_800,
                       "dep_error_rate": 0.1, "dep_min_calls": 20, "dep_window_secs": 600, "dep_system": "postgresql", "notify_recovery": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    // The rule's evaluator is armed by the create itself.
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_dependencies'").await, 1);
    let rules = h.get("/alert-rules").await;
    let r = &rules["data"][0];
    assert_eq!(
        (r["trigger"].as_str(), r["dep_error_rate"].as_f64(), r["dep_min_calls"].as_i64(), r["dep_window_secs"].as_i64(), r["dep_system"].as_str()),
        (Some("dependency"), Some(0.1), Some(20), Some(600), Some("postgresql"))
    );

    let runtime = Uuid::now_v7();
    h.ingest(failing_request(runtime), defaults()).await;
    // Too few calls first: 10 of 10 failed, below min_calls — nothing fires.
    h.ingest(vec![stats(runtime, 4, 10, 10)], defaults()).await;
    drain_all(&h).await;
    evaluate(&h).await;
    assert!(seen.lock().await.is_empty(), "fired below min_calls");
    assert_eq!(h.count("SELECT count(*) FROM dependency_windows").await, 1);

    // 100 more calls, 35 failed: 45 of 110 = 41 % over the window.
    h.ingest(vec![stats(runtime, 5, 100, 35)], defaults()).await;
    drain_all(&h).await;
    evaluate(&h).await;
    let got = bodies(&seen).await;
    assert_eq!(got.len(), 1, "{got:#?}");
    let p = &got[0];
    assert_eq!(
        (p["type"].as_str(), p["trigger"].as_str(), p["text"].as_str().map(|t| t.starts_with("Dependency alert in app #"))),
        (Some("argus.alert"), Some("dependency"), Some(true))
    );
    let d = &p["dependency"];
    assert_eq!(
        (d["fingerprint"].as_str(), d["system"].as_str(), d["operation"].as_str(), d["target"].as_str()),
        (Some(fp().as_str()), Some("postgresql"), Some("SELECT"), Some("offers"))
    );
    assert_eq!(
        (d["calls"].as_i64(), d["errors"].as_i64(), d["error_rate"].as_f64(), d["window_secs"].as_i64()),
        (Some(110), Some(45), Some(0.4091), Some(600))
    );
    assert_eq!(d["thresholds"], json!({ "error_rate": 0.1, "p95_ms": null, "min_calls": 20 }));
    assert_eq!(d["breached"], json!(["error_rate"]));
    assert!(d["p95_ms"].as_f64().unwrap() > 1000.0);
    // Summary numbers only: no statement shape, no event payload.
    assert!(d.get("shape").is_none());
    let title = p["issue"]["title"].as_str().unwrap();
    assert_eq!(title, format!("Dependency postgresql {SHAPE}: error rate 40.9% ≥ 10% over 10 min"));
    let alert_issue = p["issue"]["id"].as_str().unwrap().to_string();

    // Still firing on the next runs: nothing more is said.
    evaluate(&h).await;
    evaluate(&h).await;
    assert_eq!(bodies(&seen).await.len(), 1);
    assert_eq!(h.count("SELECT count(*) FROM dependency_alert_states WHERE state = 'firing'").await, 1);

    // --- the inspection view ---
    let list = h.get("/dependencies").await;
    let rows = list["data"]["dependencies"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{list:#}");
    let row = &rows[0];
    assert_eq!((row["calls"].as_i64(), row["errors"].as_i64(), row["error_rate"].as_f64()), (Some(110), Some(45), Some(0.4091)));
    assert_eq!(
        (row["shape"].as_str(), row["target"].as_str(), row["firing"].as_bool(), row["issues"].as_i64()),
        (Some(SHAPE), Some("offers"), Some(true), Some(1))
    );
    assert_eq!(row["firing_rules"][0]["name"], "offers db");
    assert_eq!(row["alert_issue"]["id"].as_str(), Some(alert_issue.as_str()));
    assert_eq!((list["data"]["window"]["name"].as_str(), list["data"]["window"]["source"].as_str()), (Some("24h"), Some("five_minute_windows")));
    // The environment filter: production is the stats' environment, staging has none.
    assert_eq!(h.get("/dependencies?window=1h&environment=production").await["data"]["dependencies"].as_array().unwrap().len(), 1);
    assert_eq!(h.get("/dependencies?environment=staging").await["data"]["dependencies"].as_array().unwrap().len(), 0);
    let week = h.get("/dependencies?window=7d&environment=staging").await;
    assert_eq!((week["data"]["environment_applied"].as_bool(), week["data"]["dependencies"][0]["calls"].as_i64()), (Some(false), Some(110)));
    assert!(week["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("not split by environment")));

    let detail = h.get(&format!("/dependencies/{}", fp())).await;
    let dd = &detail["data"];
    assert_eq!(dd["totals"]["calls"], 110);
    let series = dd["series"].as_array().unwrap();
    assert_eq!(series.iter().map(|p| p["calls"].as_i64().unwrap()).sum::<i64>(), 110, "{series:?}");
    assert_eq!((dd["alerts"][0]["state"].as_str(), dd["alerts"][0]["rule_name"].as_str()), (Some("firing"), Some("offers db")));
    assert_eq!(dd["alert_issue"]["id"].as_str(), Some(alert_issue.as_str()));
    let issues = dd["issues"].as_array().unwrap();
    assert_eq!(issues.len(), 1, "{detail:#}");
    assert!(issues[0]["title"].as_str().unwrap().contains("OfferLoadFailed"));
    assert_eq!(issues[0]["occurrences"], 1);
    assert_eq!((dd["baseline"]["calls"].as_i64(), dd["baseline"]["by_release"][0]["release"].as_str()), (Some(110), Some("api@3.0.0")));
    assert!(dd["cannot_conclude"].as_array().is_some_and(|c| !c.is_empty()));
    // Malformed and unknown fingerprints.
    let (status, body) = h.get_as(&h.a.read_key, "/api/v1/projects/app/dependencies/dp1XYZ").await;
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("invalid_fingerprint")), "{body}");
    let unknown = format!("dp1{}", "a".repeat(32));
    assert_eq!(h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/dependencies/{unknown}")).await.0, 404);
    assert_eq!(h.get_as(&h.a.read_key, "/api/v1/projects/app/dependencies?window=30d").await.0, 400);

    // --- another tenant, same project slug: nothing ---
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    let (status, other) = h.get_as(&b.read_key, "/api/v1/projects/app/dependencies?window=7d").await;
    assert_eq!(status, 200);
    assert_eq!(other["data"]["dependencies"], json!([]), "{other}");
    assert_eq!(h.get_as(&b.read_key, &format!("/api/v1/projects/app/dependencies/{}", fp())).await.0, 404);
    let (status, _) = h.get_as(&b.read_key, &format!("/api/v1/projects/{}/dependencies", h.a.project_id)).await;
    assert!(status == 403 || status == 404, "{status}");
    let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
    for table in ["dependency_windows", "dependency_alert_states", "dependency_issues"] {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}"))).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(n, 0, "{table} visible to another tenant");
    }
    drop(tx);

    // --- recovery: 1,000 healthy calls bring the window to 45 of 1,110 = 4 % ---
    h.ingest(vec![stats(runtime, 6, 1000, 0)], defaults()).await;
    drain_all(&h).await;
    evaluate(&h).await;
    let got = bodies(&seen).await;
    assert_eq!(got.len(), 2, "{got:#?}");
    let rec = &got[1];
    assert_eq!((rec["trigger"].as_str(), rec["recovered"].as_bool()), (Some("dependency"), Some(true)));
    assert_eq!((rec["issue"]["state"].as_str(), rec["dependency"]["recovery"].as_str()), (Some("resolved"), Some("below_thresholds")));
    assert!(rec["text"].as_str().unwrap().starts_with("Dependency recovered in app #"));
    evaluate(&h).await;
    assert_eq!(bodies(&seen).await.len(), 2, "one recovered message per incident");
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'dependency_recovery'").await, 1);
    let list = h.get("/dependencies").await;
    assert_eq!(list["data"]["dependencies"][0]["firing"], false);
    assert_eq!(list["data"]["dependencies"][0]["alert_issue"]["state"], "resolved");

    // A rule edit is validated like a create; disabling the rule stops its evaluator chain.
    let rule_id = r["id"].as_str().unwrap();
    let patch = |body: Value| h.http.patch(h.url(&format!("/api/v1/projects/app/alert-rules/{rule_id}"))).bearer_auth(&h.a.admin_key).json(&body).send();
    assert_eq!(patch(json!({ "dep_error_rate": null })).await.unwrap().status(), 400, "the last threshold cannot be cleared");
    assert_eq!(patch(json!({ "dep_p95_ms": 2000, "dep_window_secs": 900 })).await.unwrap().status(), 200);
    assert_eq!(patch(json!({ "enabled": false })).await.unwrap().status(), 200);
    evaluate(&h).await;
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_dependencies'").await, 0, "no enabled rule: the chain ends");

    // Retention: the 5-minute windows go after two days, the daily baseline stays.
    let retention = argus_storage_postgres::maintenance::Retention::default();
    h.db.retention_tenant(h.a.tenant_id, retention, Utc::now() + chrono::Duration::hours(47)).await.unwrap();
    assert!(h.count("SELECT count(*) FROM dependency_windows").await > 0);
    h.db.retention_tenant(h.a.tenant_id, retention, Utc::now() + chrono::Duration::hours(49)).await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM dependency_windows").await, 0);
    assert!(h.count("SELECT count(*) FROM dependency_rollups").await > 0);
}

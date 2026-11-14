//! G17 flood caps (docs/adr/0034 §1): a public ingest key can no longer multiply issues and
//! alerts. Per subject and per project, per UTC hour of receipt: new issues and alerts are capped,
//! events over a cap are still stored and counted, exactly one `flood` alert says what tripped,
//! and the caps hold with several worker slots and several worker processes racing.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_worker::{Worker, WorkerConfig};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

fn error(fingerprint: &str, subject: Option<&str>) -> Value {
    let mut e = json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "fingerprint": [fingerprint],
                        "exception": { "handled": true, "values": [{ "type": "E", "message": format!("m {fingerprint}") }] } });
    if let Some(s) = subject {
        e["subject_id"] = json!(s);
    }
    e
}

async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

async fn rule(h: &Harness, url: &str) {
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "new", "trigger": "new_issue", "channel": "webhook", "webhook_url": url }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
}

async fn settings(h: &Harness, body: Value) -> Value {
    let res = h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
    let status = res.status();
    let body: Value = res.json().await.unwrap();
    assert_eq!(status, 200, "{body}");
    body
}

/// Several worker processes, each with several slots, drain the queue at the same time.
async fn drain_racing(h: &Harness, workers: usize, slots: usize) {
    let ws: Vec<Arc<Worker>> = (0..workers)
        .map(|i| {
            Worker::new(
                h.db.clone(),
                h.blobs.clone(),
                WorkerConfig {
                    owner: format!("racer-{i}"),
                    concurrency: slots,
                    allow_private_webhook_targets: true,
                    causal_link_delay_secs: 0.0,
                    ..Default::default()
                },
            )
        })
        .collect();
    loop {
        let runs: Vec<_> = ws.iter().cloned().map(|w| tokio::spawn(async move { w.drain(200).await })).collect();
        let mut busy = false;
        for r in runs {
            busy |= r.await.expect("worker task").expect("drain") != Default::default();
        }
        if !busy && h.drain().await == Default::default() {
            break;
        }
    }
}

async fn deliveries(h: &Harness, trigger: &str) -> i64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    argus_storage_postgres::sqlx::query_scalar::<_, i64>("SELECT count(*) FROM alert_deliveries WHERE trigger = $1")
        .bind(trigger)
        .fetch_one(&mut *tx)
        .await
        .unwrap()
}

/// The measured attack of `security_abuse.rs` (300 distinct anonymous fingerprints from the
/// public key), drained by three worker processes × six slots: the project's caps hold exactly.
#[tokio::test]
async fn an_anonymous_flood_stops_at_the_project_caps_exactly_under_concurrency() {
    let h = start().await;
    let (url, seen) = webhook_receiver(200).await;
    rule(&h, &url).await;
    for round in 0..2 {
        let events: Vec<Value> = (0..150).map(|i| error(&format!("flood-{round}-{i}"), None)).collect();
        let (status, body) = h.ingest_as(&h.a.ingest_key, events, json!({})).await;
        assert_eq!(status, 200, "{body}");
        assert!(body["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "every event is accepted: {body}");
    }
    drain_racing(&h, 3, 6).await;

    // Defaults (ADR 0034 §1): 200 new issues and 100 alerts per project and hour.
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 200);
    assert_eq!(deliveries(&h, "new_issue").await, 100);
    assert_eq!(deliveries(&h, "flood").await, 1, "exactly one flood alert per hour");
    // Nothing is lost: every event is stored, the 100 over the cap are held with their fingerprint.
    assert_eq!(h.count("SELECT count(*) FROM error_events").await, 300);
    assert_eq!(h.count("SELECT count(*) FROM error_events WHERE flood_window IS NOT NULL AND issue_id IS NULL AND fingerprint IS NOT NULL").await, 100);
    assert_eq!(h.count("SELECT new_issues::bigint FROM flood_windows WHERE subject_id = ''").await, 200);
    assert_eq!(h.count("SELECT alerts::bigint FROM flood_windows WHERE subject_id = ''").await, 100);
    assert_eq!(h.count("SELECT alerts_held::bigint FROM flood_windows WHERE subject_id = ''").await, 100);

    // The flood alert says which cap tripped first (the alert cap, at the 101st new issue), its
    // value, and reaches the rule's target; the issue cap that tripped later in the same hour is
    // recorded but sends nothing more.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let payload: Value =
        argus_storage_postgres::sqlx::query_scalar("SELECT payload FROM alert_deliveries WHERE trigger = 'flood'").fetch_one(&mut *tx).await.unwrap();
    drop(tx);
    assert_eq!(payload["flood"]["cap"], "project_alerts", "{payload}");
    assert_eq!(payload["flood"]["limit"], 100);
    assert!(payload["flood"]["top_subject"].is_null(), "anonymous events: no subject to name");
    assert!(payload["text"].as_str().unwrap().starts_with("Flood cap reached in app: 100 alerts this hour"), "{payload}");
    assert_eq!(h.count("SELECT count(*) FROM flood_windows WHERE subject_id = '' AND issues_tripped_at IS NOT NULL AND issue_cap = 200").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM flood_windows WHERE subject_id = '' AND alerts_tripped_at IS NOT NULL AND alert_cap = 100").await, 1);
    let bodies = seen.lock().await;
    assert_eq!(bodies.iter().filter(|(_, b)| b.contains("\"trigger\":\"flood\"")).count(), 1);
    assert_eq!(bodies.len(), 101, "100 new-issue alerts + 1 flood alert reached the webhook");
    drop(bodies);

    // Inspectable: the held errors by fingerprint with a sample event to open; diagnosis and alarms say so.
    let stats = h.get("/stats/flood").await;
    let w = &stats["data"]["windows"][0];
    assert_eq!((w["events_held"].as_i64(), w["new_issues"].as_i64(), w["alerts_held"].as_i64()), (Some(100), Some(200), Some(100)), "{w}");
    let sample = w["held_fingerprints"][0]["sample_event_id"].as_str().unwrap().to_string();
    let held = h.event(&sample).await;
    assert!(held["issue_id"].is_null(), "{held}");
    let diag = h.get("/diagnose").await;
    let check = diag["data"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == "flood").cloned().unwrap();
    assert_eq!(check["status"], "warn", "{check}");
    let (status, alarms) = h.get_as(&h.a.admin_key, "/api/v1/projects/app/alarms").await;
    assert_eq!(status, 200, "{alarms}");
    let flood = alarms["data"]["alarms"].as_array().unwrap().iter().find(|a| a["check"].as_str().is_some_and(|c| c.starts_with("flood."))).cloned();
    assert!(flood.as_ref().is_some_and(|a| a["level"] == "warn" && a["summary"].as_str().unwrap().contains("100 error(s) stored")), "{alarms}");
    // The held event's evidence names the limit.
    let cov = h.get(&format!("/events/{sample}/coverage")).await;
    assert!(cov.to_string().contains("flood_cap_held"), "{cov}");
}

/// Per account: one subject's events stop at the subject's caps; another subject of the same
/// project keeps opening issues and alerts; the one flood alert names the subject that tripped.
#[tokio::test]
async fn one_subject_stops_at_its_own_cap_and_the_others_keep_reporting() {
    let h = start().await;
    let (url, _seen) = webhook_receiver(200).await;
    rule(&h, &url).await;
    let events: Vec<Value> = (0..80).map(|i| error(&format!("acct-{i}"), Some("attacker-account"))).collect();
    h.ingest(events, json!({})).await;
    drain_racing(&h, 2, 6).await;
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 50, "default subject cap: 50 new issues per hour");
    assert_eq!(deliveries(&h, "new_issue").await, 50);
    assert_eq!(h.count("SELECT count(*) FROM error_events WHERE flood_window IS NOT NULL AND subject_id = 'attacker-account'").await, 30);

    let events: Vec<Value> = (0..3).map(|i| error(&format!("real-{i}"), Some("real-user"))).collect();
    h.ingest(events, json!({})).await;
    drain_racing(&h, 2, 6).await;
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 53, "the other subject's new issues open");
    assert_eq!(deliveries(&h, "new_issue").await, 53);
    assert_eq!(deliveries(&h, "flood").await, 1);
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let payload: Value =
        argus_storage_postgres::sqlx::query_scalar("SELECT payload FROM alert_deliveries WHERE trigger = 'flood'").fetch_one(&mut *tx).await.unwrap();
    assert_eq!((payload["flood"]["cap"].as_str(), payload["flood"]["subject"].as_str()), (Some("subject_new_issues"), Some("attacker-account")), "{payload}");
    assert!(payload["text"].as_str().unwrap().contains("subject attacker-account"), "{payload}");
}

/// A fingerprint held in a full hour opens its issue once there is room again, and the errors held
/// with it join that issue (one alert, for the issue, not one per held error). The caps are
/// project settings; the hour is judged with the cap in force then.
#[tokio::test]
async fn held_errors_join_the_issue_their_fingerprint_opens_later() {
    let h = start().await;
    let (url, _seen) = webhook_receiver(200).await;
    rule(&h, &url).await;
    let s = settings(&h, json!({ "flood": { "new_issues_per_hour": 2 } })).await;
    assert_eq!(s["data"]["flood_caps"]["new_issues_per_hour"], 2, "{s}");
    assert_eq!(s["data"]["flood_caps"]["alerts_per_hour"], 100, "absent fields keep the defaults");
    h.ingest(vec![error("a", None), error("b", None)], json!({})).await;
    h.drain().await;
    h.ingest(vec![error("c", None), error("c", None)], json!({})).await;
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 2);
    assert_eq!(h.count("SELECT count(*) FROM error_events WHERE flood_window IS NOT NULL").await, 2);
    assert_eq!(h.count("SELECT issue_cap::bigint FROM flood_windows WHERE subject_id = ''").await, 2);

    // The owner raises the cap: the next "c" opens its issue and the two held ones join it.
    settings(&h, json!({ "flood": { "new_issues_per_hour": 3 } })).await;
    h.ingest(vec![error("c", None)], json!({})).await;
    while h.drain().await != Default::default() {}
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 3);
    assert_eq!(h.count("SELECT count(*) FROM error_events WHERE flood_window IS NOT NULL").await, 0, "no error stays held");
    assert_eq!(h.count("SELECT max(occurrence_count)::bigint FROM issues").await, 3, "the held errors joined the issue");
    assert_eq!(deliveries(&h, "new_issue").await, 3, "one alert per issue");
    // History is judged by the cap in force then: the hour still records the cap of 2 that tripped.
    assert_eq!(h.count("SELECT issue_cap::bigint FROM flood_windows WHERE subject_id = ''").await, 2);
    assert_eq!(h.count("SELECT count(*) FROM ingest_settings_history").await, 2);

    // Refused values: 0 would silence every new issue; unknown fields are typos.
    for bad in [json!({ "flood": { "new_issues_per_hour": 0 } }), json!({ "flood": { "per_hour": 5 } })] {
        let res = h.http.put(h.url("/api/v1/projects/app/settings/ingest")).bearer_auth(&h.a.admin_key).json(&bad).send().await.unwrap();
        assert_eq!(res.status(), 400, "{bad}");
    }
}

/// Tenant isolation of the caps: another tenant's flood (same project slug) neither uses the
/// victim's caps nor shows in the victim's answers.
#[tokio::test]
async fn another_tenants_flood_does_not_touch_the_victims_caps() {
    let h = start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "app").await;
    let events: Vec<Value> = (0..200).map(|i| error(&format!("other-{i}"), None)).collect();
    let (status, _) = h.ingest_as(&b.ingest_key, events, json!({})).await;
    assert_eq!(status, 200);
    let events: Vec<Value> = (0..20).map(|i| error(&format!("other-extra-{i}"), None)).collect();
    h.ingest_as(&b.ingest_key, events, json!({})).await;
    while h.drain().await != Default::default() {}
    // The victim's first error still opens its issue.
    h.ingest(vec![error("victim-1", None)], json!({})).await;
    while h.drain().await != Default::default() {}
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 1);
    let stats = h.get("/stats/flood").await;
    assert_eq!(stats["data"]["windows"][0]["new_issues"], 1, "{stats}");
    assert!(stats["data"]["windows"][0]["flood_alert"].is_null(), "{stats}");
}

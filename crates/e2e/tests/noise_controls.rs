//! Noise and budget controls (docs/adr/0041) end to end: real ingest, real worker, real Postgres.
//! Every control is turned on through its route and its effect is read back through the API:
//! a muted issue stops alerting and nothing else; per-issue sampling keeps counts and people
//! exact and says so in the evidence limit; the event budget keeps errors and crashes and sheds
//! the timeline in the SDK's class order, counted; a digest / quiet hours rule sends once after the
//! window; automatic triage runs once per fingerprint group; canaries pass by every control.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_server::ServerConfig;
use argus_server::triage::fake::{self, FakeProvider};
use argus_server::triage::{Availability, PriceTable, TriageRuntime};
use argus_storage_postgres::sqlx::{self, Row};
use argus_worker::WorkerConfig;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const RELEASE: &str = "shop@1.0.0";

fn error(code: &str, subject: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "error_code": code, "subject_id": subject,
            "exception": { "handled": true, "values": [{ "type": "AppError", "message": format!("{code} failed") }] } })
}

fn defaults() -> Value {
    json!({ "release": RELEASE, "environment": "production", "platform": "web" })
}

async fn start() -> Harness {
    Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await
}

async fn call(h: &Harness, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut req =
        h.http.request(reqwest::Method::from_bytes(method.as_bytes()).unwrap(), h.url(&format!("/api/v1/projects/app{path}"))).bearer_auth(&h.a.admin_key);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

async fn ok(h: &Harness, method: &str, path: &str, body: Option<Value>) -> Value {
    let (status, res) = call(h, method, path, body).await;
    assert_eq!(status, 200, "{method} {path}: {res}");
    res
}

/// Applies an `undo` object as the API returned it.
async fn apply_undo(h: &Harness, undo: &Value) -> Value {
    let path = undo["path"].as_str().unwrap().trim_start_matches("projects/app").to_string();
    let body = (!undo["body"].is_null()).then(|| undo["body"].clone());
    ok(h, undo["method"].as_str().unwrap(), &path, body.or(if undo["method"] == "PUT" { Some(Value::Null) } else { None })).await
}

async fn send(h: &Harness, events: Vec<Value>) -> Value {
    let (status, body) = h.ingest_as(&h.a.ingest_key, events, defaults()).await;
    assert_eq!(status, 200, "{body}");
    body
}

async fn drain(h: &Harness) {
    while h.drain().await != Default::default() {}
}

async fn issue_of(h: &Harness, code: &str) -> String {
    let list = h.get(&format!("/issues?q={code}")).await;
    list["data"][0]["id"].as_str().unwrap_or_else(|| panic!("no issue for {code}: {list}")).to_string()
}

async fn rule(h: &Harness, name: &str, trigger: &str, url: &str) -> String {
    let res =
        ok(h, "POST", "/alert-rules", Some(json!({ "name": name, "trigger": trigger, "channel": "webhook", "webhook_url": url, "cooldown_secs": 60 }))).await;
    res["data"]["id"].as_str().unwrap().to_string()
}

async fn scalar(h: &Harness, sql: &str, bind: &str) -> i64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(sql.to_string())).bind(Uuid::parse_str(bind).unwrap()).fetch_one(&mut *tx).await.unwrap().get::<i64, _>(0)
}

async fn deliveries(h: &Harness, trigger: &str) -> i64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query_scalar("SELECT count(*) FROM alert_deliveries WHERE trigger = $1").bind(trigger).fetch_one(&mut *tx).await.unwrap()
}

async fn resolve(h: &Harness, issue: &str) {
    ok(h, "PATCH", &format!("/issues/{issue}"), Some(json!({ "state": "resolved" }))).await;
}

async fn canary_token(h: &Harness) -> String {
    let (status, body) = call(h, "POST", "/canaries", Some(json!({ "release": RELEASE, "platform": "web" }))).await;
    assert_eq!(status, 201, "{body}");
    body["data"]["token"].as_str().unwrap().to_string()
}

fn canary(token: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(),
            "exception": { "values": [{ "type": "Error", "message": format!("Argus verification error {token}") }] } })
}

#[tokio::test]
async fn a_muted_issue_stores_and_counts_everything_and_alerts_nobody_until_its_condition_is_met() {
    let h = start().await;
    let (url, seen) = webhook_receiver(200).await;
    rule(&h, "new", "new_issue", &url).await;
    rule(&h, "back", "regression", &url).await;
    send(&h, vec![error("MUTE", "u0")]).await;
    drain(&h).await;
    let issue = issue_of(&h, "MUTE").await;
    assert_eq!(deliveries(&h, "new_issue").await, 1);

    // Mute until 3 more people are affected; the reason is free text and is scrubbed.
    let muted = ok(&h, "PUT", &format!("/issues/{issue}/mute"), Some(json!({ "until_more_people": 3, "reason": "noisy retry, ask jane@example.com" }))).await;
    let m = &muted["data"]["mute"];
    assert_eq!((m["people_at_mute"].as_i64(), m["until_more_people"].as_i64()), (Some(1), Some(3)), "{muted}");
    assert!(!m["reason"].as_str().unwrap().contains("jane@example.com"), "{m}");
    assert!(m["lifts_when"].as_str().unwrap().contains("3 more people"));
    assert_eq!(muted["data"]["previous"], Value::Null);
    assert_eq!(muted["data"]["undo"]["method"], "DELETE");

    // Resolved and back: a regression, but the issue is muted — stored, counted, not announced.
    resolve(&h, &issue).await;
    send(&h, vec![error("MUTE", "u1"), error("MUTE", "u1")]).await;
    drain(&h).await;
    let detail = h.get(&format!("/issues/{issue}")).await;
    assert_eq!(detail["data"]["state"], "regressed", "{detail}");
    assert_eq!(detail["data"]["occurrence_count"], 3);
    assert_eq!(detail["data"]["subjects_affected"], 2, "people counts include the muted occurrences");
    assert!(detail["data"]["mute"].is_object(), "the detail shows the mute: {detail}");
    assert_eq!(scalar(&h, "SELECT count(*) FROM error_events WHERE issue_id = $1", &issue).await, 3, "every event is stored");
    // Release health counts the muted issue's occurrences in its release.
    assert_eq!(scalar(&h, "SELECT occurrences FROM release_issues WHERE issue_id = $1", &issue).await, 3);
    assert_eq!(deliveries(&h, "regression").await, 0, "a muted issue alerts nobody");

    // The list hides it only when asked.
    let ids = |v: &Value| v["data"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert!(ids(&h.get("/issues").await).contains(&issue), "default list includes muted issues");
    assert!(!ids(&h.get("/issues?muted=exclude").await).contains(&issue));
    assert_eq!(ids(&h.get("/issues?muted=only").await), vec![issue.clone()]);
    assert_eq!(call(&h, "GET", "/issues?muted=maybe", None).await.0, 400);

    // Two more people: 3 more than at the mute → the worker lifts it, and records the moment.
    send(&h, vec![error("MUTE", "u2"), error("MUTE", "u3")]).await;
    drain(&h).await;
    let state = h.get(&format!("/issues/{issue}/mute")).await;
    assert_eq!(state["data"]["muted"], false, "{state}");
    let last = &state["data"]["history"][0];
    assert_eq!((last["cause"].as_str(), last["actor"].as_str()), (Some("automatic"), Some("system")), "{state}");
    assert!(last["note"].as_str().unwrap().contains("3 more people"), "{last}");
    assert_eq!(state["data"]["history"][1]["cause"], "user");

    // Mute until it regresses: the regression lifts it first and is announced.
    ok(&h, "PUT", &format!("/issues/{issue}/mute"), Some(json!({ "until_regression": true }))).await;
    resolve(&h, &issue).await;
    send(&h, vec![error("MUTE", "u4")]).await;
    drain(&h).await;
    assert_eq!(deliveries(&h, "regression").await, 1, "the regression that lifts the mute is alerted");
    assert_eq!(h.get(&format!("/issues/{issue}/mute")).await["data"]["muted"], false);

    // A dated mute ends at its date even without new events (the sweep job), and undo restores.
    // Whole microseconds: what Postgres stores (a Linux clock has nanoseconds, and the answer is compared below).
    let until = (chrono::Utc::now() + chrono::Duration::seconds(2)).to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let set = ok(&h, "PUT", &format!("/issues/{issue}/mute"), Some(json!({ "until": until }))).await;
    let replaced = ok(&h, "PUT", &format!("/issues/{issue}/mute"), Some(json!({ "until_regression": true }))).await;
    assert_eq!(replaced["data"]["previous"]["until"].as_str().map(|s| s.parse::<chrono::DateTime<chrono::Utc>>().unwrap()), Some(until.parse().unwrap()));
    apply_undo(&h, &replaced["data"]["undo"]).await;
    assert!(h.get(&format!("/issues/{issue}/mute")).await["data"]["mute"]["until"].is_string(), "undo put the dated mute back");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        drain(&h).await;
        if h.get(&format!("/issues/{issue}/mute")).await["data"]["muted"] == false {
            break;
        }
        assert!(Instant::now() < deadline, "the dated mute was never lifted");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let state = h.get(&format!("/issues/{issue}/mute")).await;
    assert!(state["data"]["history"][0]["note"].as_str().unwrap().contains("date"), "{state}");
    let _ = set;
    assert_eq!(seen.lock().await.len(), 2, "one new issue and one regression reached the receiver");
}

#[tokio::test]
async fn sampling_keeps_counts_and_people_honest_and_shows_as_sampled_in_the_evidence_limit() {
    let h = start().await;
    send(&h, vec![error("HOT", "p0")]).await;
    drain(&h).await;
    let issue = issue_of(&h, "HOT").await;
    let set = ok(&h, "PUT", &format!("/issues/{issue}/sampling"), Some(json!({ "keep_per_hour": 2 }))).await;
    assert_eq!((set["data"]["previous"].clone(), set["data"]["undo"]["method"].clone()), (Value::Null, json!("DELETE")));
    assert_eq!(call(&h, "PUT", &format!("/issues/{issue}/sampling"), Some(json!({ "keep_per_hour": 0 }))).await.0, 400);

    // Six more events from six people: two are kept whole, four become counts.
    send(&h, (1..=6).map(|i| error("HOT", &format!("p{i}"))).collect()).await;
    drain(&h).await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM error_events WHERE issue_id = $1", &issue).await, 3, "the first event and two per hour kept whole");
    assert_eq!(scalar(&h, "SELECT count(*) FROM issue_occurrences WHERE issue_id = $1 AND sampled", &issue).await, 4);
    let detail = h.get(&format!("/issues/{issue}")).await;
    assert_eq!((detail["data"]["occurrence_count"].as_i64(), detail["data"]["subjects_affected"].as_i64()), (Some(7), Some(7)), "counts stay exact: {detail}");
    assert_eq!(detail["data"]["sampling"]["keep_per_hour"], 2);
    assert_eq!(scalar(&h, "SELECT occurrences FROM release_issues WHERE issue_id = $1", &issue).await, 7, "release health counts every occurrence");
    let sampling = h.get(&format!("/issues/{issue}/sampling")).await;
    let hour = &sampling["data"]["counts"]["hours"][0];
    assert_eq!((hour["kept"].as_i64(), hour["sampled"].as_i64(), hour["people_sampled"].as_i64()), (Some(2), Some(4), Some(4)), "{sampling}");
    assert_eq!(sampling["data"]["counts"]["sampled_events"], 4);
    let events = h.get(&format!("/issues/{issue}/events?limit=50")).await;
    assert_eq!(events["data"].as_array().unwrap().iter().filter(|e| e["sampled"] == true).count(), 4, "{events}");

    // The evidence limit says that full events are gone.
    let coverage = h.get(&format!("/issues/{issue}/coverage")).await;
    let gone: Vec<&str> = coverage["data"]["limits"]["evidence_gone"].as_array().unwrap().iter().filter_map(|g| g["code"].as_str()).collect();
    assert!(gone.contains(&"server_issue_sampled"), "{}", coverage["data"]["limits"]);

    // The event that brings the issue back is never sampled away.
    resolve(&h, &issue).await;
    send(&h, vec![error("HOT", "p9")]).await;
    drain(&h).await;
    assert_eq!(h.get(&format!("/issues/{issue}")).await["data"]["state"], "regressed");
    assert_eq!(scalar(&h, "SELECT count(*) FROM error_events WHERE issue_id = $1", &issue).await, 4);

    // Off again with the undo of the first change; nothing more is sampled.
    let off = ok(&h, "DELETE", &format!("/issues/{issue}/sampling"), None).await;
    assert_eq!(off["data"]["previous"], json!({ "keep_per_hour": 2 }));
    send(&h, (0..3).map(|i| error("HOT", &format!("q{i}"))).collect()).await;
    drain(&h).await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM error_events WHERE issue_id = $1", &issue).await, 7);
    let history = h.get(&format!("/issues/{issue}/sampling")).await["data"]["history"].clone();
    assert_eq!(history.as_array().unwrap().len(), 2, "{history}");
}

#[tokio::test]
async fn canaries_pass_by_sampling_and_the_budget() {
    let h = start().await;
    let token = canary_token(&h).await;
    send(&h, vec![canary(&token)]).await;
    drain(&h).await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let canary_issue: Uuid = sqlx::query_scalar("SELECT id FROM issues WHERE canary").fetch_one(&mut *tx).await.unwrap();
    drop(tx);
    ok(&h, "PUT", &format!("/issues/{canary_issue}/sampling"), Some(json!({ "keep_per_hour": 1 }))).await;
    ok(&h, "PUT", "/settings/event-budget", Some(json!({ "period": "day", "max_events": 1 }))).await;
    send(&h, vec![json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "warmup", "occurred_at": now_iso() })]).await;
    let res = send(&h, vec![canary(&token), canary(&token), canary(&token)]).await;
    assert!(res["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{res}");
    drain(&h).await;
    assert_eq!(scalar(&h, "SELECT count(*) FROM error_events WHERE issue_id = $1", &canary_issue.to_string()).await, 4, "no canary is sampled away");
    let budget = h.get("/settings/event-budget").await;
    assert_eq!(budget["data"]["usage"]["events"], 1, "canaries never count against the budget: {budget}");
}

#[tokio::test]
async fn the_budget_keeps_errors_and_crashes_and_drops_the_timeline_in_class_order_counted() {
    let h = start().await;
    let set = ok(&h, "PUT", "/settings/event-budget", Some(json!({ "period": "day", "max_events": 10 }))).await;
    assert_eq!((set["data"]["previous"].clone(), set["data"]["undo"]["method"].clone()), (Value::Null, json!("PUT")));
    assert_eq!(call(&h, "PUT", "/settings/event-budget", Some(json!({ "period": "week", "max_events": 10 }))).await.0, 400);
    let domain = |n: &str| json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": n, "occurred_at": now_iso() });
    let network = || json!({ "event_id": Uuid::now_v7(), "kind": "network", "name": "GET /api", "occurred_at": now_iso(), "attributes": { "status": 200 } });
    send(&h, (0..8).map(|i| domain(&format!("d{i}"))).collect()).await;
    // 8 of 10: the low class (network) goes, the normal class (domain) still fits.
    let r = send(&h, vec![network(), domain("d8"), domain("d9")]).await;
    let status = |r: &Value| r["results"].as_array().unwrap().iter().map(|x| x["status"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(status(&r), ["rejected", "accepted", "accepted"], "{r}");
    assert_eq!(r["results"][0]["reason"], "quota_exceeded");
    assert!(r["results"][0]["detail"].as_str().unwrap().contains("event budget"), "{r}");
    // 10 of 10: every timeline class goes; errors and crashes are always kept.
    let session = Uuid::now_v7();
    let r = send(
        &h,
        vec![
            domain("d10"),
            json!({ "event_id": Uuid::now_v7(), "kind": "span", "name": "db", "occurred_at": now_iso(), "trace_id": "0af7651916cd43dd8448eb211c80319c", "span_id": "b7ad6b7169203331", "duration_ms": 3.0 }),
            error("BUDGET", "b1"),
            json!({ "event_id": Uuid::now_v7(), "kind": "crash", "occurred_at": now_iso(), "exception": { "values": [{ "type": "SIGSEGV", "message": "crash" }] } }),
            json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": now_iso(), "session_id": session }),
            network(),
        ],
    )
    .await;
    assert_eq!(status(&r), ["rejected", "rejected", "accepted", "accepted", "accepted", "rejected"], "{r}");
    drain(&h).await;
    let drops = h.get("/stats/ingest-drops").await;
    assert_eq!(drops["data"]["by_reason"]["budget"], 4, "{drops}");
    let budget = h.get("/settings/event-budget").await;
    assert_eq!(
        (budget["data"]["usage"]["events"].as_i64(), budget["data"]["usage"]["stage"].as_str(), budget["data"]["dropped_in_period"].as_i64()),
        (Some(13), Some("timeline_off"), Some(4)),
        "{budget}"
    );
    let diagnose = h.get("/diagnose").await;
    let check = diagnose["data"]["checks"].as_array().unwrap().iter().find(|c| c["id"] == "ingest_drops").cloned().unwrap_or(Value::Null);
    assert!(check.to_string().contains("budget"), "the diagnosis names the budget: {check}");
    // The budget is part of the ingest settings and their history; undo removes it.
    assert_eq!(h.get("/settings/ingest").await["data"]["settings"]["event_budget"]["max_events"], 10);
    let off = apply_undo(&h, &set["data"]["undo"]).await;
    assert_eq!((off["data"]["budget"].clone(), off["data"]["previous"]["max_events"].clone()), (Value::Null, json!(10)));
    assert_eq!(status(&send(&h, vec![network()]).await), ["accepted"]);
    assert_eq!(h.get("/settings/event-budget").await["data"]["history"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn digest_and_quiet_hours_hold_alerts_and_deliver_once_after_the_window() {
    let h = start().await;
    let (url, seen) = webhook_receiver(200).await;
    let digest_rule = rule(&h, "digest", "new_issue", &url).await;
    let set = ok(&h, "PUT", &format!("/alert-rules/{digest_rule}/delivery"), Some(json!({ "digest_minutes": 5 }))).await;
    assert_eq!(set["data"]["previous"], json!({ "digest_minutes": null, "quiet_hours": null }));
    assert_eq!(
        call(
            &h,
            "PUT",
            &format!("/alert-rules/{digest_rule}/delivery"),
            Some(json!({ "quiet_hours": { "start": "22:00", "end": "07:00", "timezone": "Mars/Base" } }))
        )
        .await
        .0,
        400
    );
    send(&h, vec![error("D1", "x"), error("D2", "x"), error("D3", "x")]).await;
    drain(&h).await;
    assert_eq!(deliveries(&h, "new_issue").await, 3, "the alerts exist");
    assert!(seen.lock().await.is_empty(), "but are held for the digest window");
    let delivery = h.get(&format!("/alert-rules/{digest_rule}/delivery")).await;
    assert_eq!(delivery["data"]["held"]["count"], 3, "{delivery}");

    // The window ends (moved into the past instead of waiting five minutes).
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query("UPDATE alert_deliveries SET held_until = now() - interval '1 second' WHERE state = 'held'").execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE jobs SET run_at = now() WHERE kind = 'noise_sweep' AND state = 'queued'").execute(h.db.pool()).await.unwrap();
    drain(&h).await;
    drain(&h).await;
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 1, "one message for the window: {got:?}");
    let body: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!(
        (body["trigger"].as_str(), body["digest"]["count"].as_i64(), body["digest"]["reason"].as_str()),
        (Some("digest"), Some(3), Some("digest")),
        "{body}"
    );
    assert_eq!(body["digest"]["by_trigger"]["new_issue"], 3);
    assert_eq!(body["digest"]["issues"].as_array().unwrap().len(), 3);
    assert_eq!(deliveries(&h, "digest").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE state = 'digested'").await, 3);

    // Quiet hours around now in the rule's time zone: held until the window's end, then one digest.
    let quiet_rule = rule(&h, "quiet", "new_issue", &url).await;
    ok(&h, "PUT", &format!("/alert-rules/{digest_rule}/delivery"), Some(json!({}))).await;
    // Istanbul is UTC+3 all year: the rule's local clock is the UTC clock plus three hours.
    let local = chrono::Utc::now() + chrono::Duration::hours(3);
    let start = (local - chrono::Duration::hours(1)).format("%H:%M").to_string();
    let end = (local + chrono::Duration::hours(1)).format("%H:%M").to_string();
    ok(
        &h,
        "PUT",
        &format!("/alert-rules/{quiet_rule}/delivery"),
        Some(json!({ "quiet_hours": { "start": start, "end": end, "timezone": "Europe/Istanbul" } })),
    )
    .await;
    send(&h, vec![error("Q1", "x")]).await;
    drain(&h).await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let row = sqlx::query("SELECT hold_reason, held_until FROM alert_deliveries WHERE state = 'held' AND rule_id = $1")
        .bind(Uuid::parse_str(&quiet_rule).unwrap())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    drop(tx);
    let (reason, until): (String, chrono::DateTime<chrono::Utc>) = (row.get(0), row.get(1));
    assert_eq!(reason, "quiet_hours");
    let expected = chrono::Utc::now() + chrono::Duration::hours(1);
    assert!((until - expected).num_seconds().abs() <= 120, "held until the quiet window's end ({until}, expected about {expected})");
    assert_eq!(seen.lock().await.len(), 2, "the digest rule (now off) sent the new issue at once; the quiet rule held it");
}

#[tokio::test]
async fn the_quiet_window_is_computed_in_the_rules_time_zone_across_midnight_and_dst() {
    let h = start().await;
    let until = async |start: &str, end: &str, tz: &str, at: &str| -> Option<String> {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>("SELECT argus_quiet_until($1::text::time, $2::text::time, $3, $4::text::timestamptz)")
            .bind(start)
            .bind(end)
            .bind(tz)
            .bind(at)
            .fetch_one(&mut *tx)
            .await
            .unwrap()
            .map(|t| t.to_rfc3339())
    };
    // 23:30 Istanbul (UTC+3) inside 22:00–07:00 → 07:00 next morning local = 04:00 UTC.
    assert_eq!(until("22:00", "07:00", "Europe/Istanbul", "2026-11-14T20:30:00Z").await.as_deref(), Some("2026-11-15T04:00:00+00:00"));
    // 06:00 local, still inside → the same morning.
    assert_eq!(until("22:00", "07:00", "Europe/Istanbul", "2026-11-15T03:00:00Z").await.as_deref(), Some("2026-11-15T04:00:00+00:00"));
    // 12:00 local: outside.
    assert_eq!(until("22:00", "07:00", "Europe/Istanbul", "2026-11-15T09:00:00Z").await, None);
    // A window that does not wrap, and a DST night in Berlin (clocks back on 2026-10-25).
    assert_eq!(until("09:00", "17:00", "UTC", "2026-11-15T10:00:00Z").await.as_deref(), Some("2026-11-15T17:00:00+00:00"));
    assert_eq!(until("22:00", "07:00", "Europe/Berlin", "2026-10-24T21:00:00Z").await.as_deref(), Some("2026-10-25T06:00:00+00:00"));
}

fn triage_config() -> ServerConfig {
    ServerConfig {
        triage: Availability { provider_configured: true, prices: PriceTable::default() },
        ingest_rate_per_sec: 1e6,
        ingest_burst: 1e6,
        ..Default::default()
    }
}

#[tokio::test]
async fn automatic_triage_runs_once_per_fingerprint_group_and_manual_reruns_are_labelled() {
    let provider = FakeProvider::scripted(|req, _| Ok(fake::grounded_answer(req)));
    let h = Harness::start_custom(
        triage_config(),
        WorkerConfig { triage: Some(TriageRuntime::new(provider.clone(), PriceTable::default())), ..Default::default() },
    )
    .await;
    let put =
        ok(&h, "PUT", "/settings/triage", Some(json!({ "enabled": true, "monthly_budget_usd_cents": 500, "triggers": ["new_issue", "regression"] }))).await;
    assert_eq!(put["data"]["previous"], Value::Null);
    send(&h, vec![error("TRI", "t1")]).await;
    drain(&h).await;
    let issue = issue_of(&h, "TRI").await;
    let t = h.get(&format!("/issues/{issue}/triage")).await;
    assert_eq!(t["data"]["runs"].as_array().unwrap().len(), 1);
    assert_eq!(t["data"]["latest_run"]["run_kind"], "automatic");
    assert_eq!(t["data"]["automatic_run"]["issue_id"], issue.as_str());

    // A regression of the same issue: the group already had its automatic run.
    resolve(&h, &issue).await;
    send(&h, vec![error("TRI", "t2")]).await;
    drain(&h).await;
    assert_eq!(h.get(&format!("/issues/{issue}")).await["data"]["state"], "regressed");
    let t = h.get(&format!("/issues/{issue}/triage")).await;
    assert_eq!(t["data"]["runs"].as_array().unwrap().len(), 1, "no second automatic run: {t}");
    assert_eq!(provider.call_count(), 1);

    // A grouping-v2 successor of the issue shares the group: no automatic run for it either.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let successor: Uuid = sqlx::query_scalar(
        "INSERT INTO issues (id, tenant_id, project_id, short_id, title, level, grouping_version, first_seen_at, last_seen_at, first_occurred_at, last_occurred_at, predecessor_id)
         VALUES (gen_random_uuid(), $1, $2, 9000, 'successor', 'error', 2, now(), now(), now(), now(), $3) RETURNING id",
    )
    .bind(h.a.tenant_id)
    .bind(h.a.project_id)
    .bind(Uuid::parse_str(&issue).unwrap())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let queued = argus_server::triage::request_automatic(&mut tx, h.a.tenant_id, h.a.project_id, successor, "new_issue", "error", 0.0).await.unwrap();
    assert!(!queued, "the successor shares its predecessor's automatic run");
    // An unrelated new issue still gets its own.
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO issues (id, tenant_id, project_id, short_id, title, level, grouping_version, first_seen_at, last_seen_at, first_occurred_at, last_occurred_at)
         VALUES (gen_random_uuid(), $1, $2, 9001, 'other', 'error', 2, now(), now(), now(), now()) RETURNING id",
    )
    .bind(h.a.tenant_id)
    .bind(h.a.project_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert!(argus_server::triage::request_automatic(&mut tx, h.a.tenant_id, h.a.project_id, other, "new_issue", "error", 0.0).await.unwrap());
    // The database refuses a second automatic run of a group even past the code path.
    let dup = sqlx::query("INSERT INTO triage_runs (id, tenant_id, project_id, issue_id, trigger, requested_by, automatic_group) VALUES (gen_random_uuid(), $1, $2, $3, 'regression', 'test', $3)")
        .bind(h.a.tenant_id)
        .bind(h.a.project_id)
        .bind(Uuid::parse_str(&issue).unwrap())
        .execute(&mut *tx)
        .await;
    assert!(dup.is_err(), "unique index triage_runs_automatic_once");
    drop(tx);

    // A manual re-run is possible and labelled.
    let (status, queued) = call(&h, "POST", &format!("/issues/{issue}/triage"), None).await;
    assert_eq!(status, 202, "{queued}");
    drain(&h).await;
    let t = h.get(&format!("/issues/{issue}/triage")).await;
    let kinds: Vec<&str> = t["data"]["runs"].as_array().unwrap().iter().map(|r| r["run_kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["manual", "automatic"], "{t}");
    assert_eq!(t["data"]["result_run"]["run_kind"], "manual");
}

#[tokio::test]
async fn the_model_must_have_a_price_and_opus_5_5_with_a_150_usd_cap_is_enforced() {
    // Each call reports 20k input and 2k output tokens: 0.12 USD at Opus 5.5 prices (4 / 20 per MTok).
    let provider = FakeProvider::scripted(|req, _| {
        let mut answer = fake::grounded_answer(req);
        answer.usage = argus_server::triage::Usage { input_tokens: 20_000, output_tokens: 2_000, ..Default::default() };
        Ok(answer)
    });
    let h = Harness::start_custom(
        triage_config(),
        WorkerConfig { triage: Some(TriageRuntime::new(provider.clone(), PriceTable::default())), ..Default::default() },
    )
    .await;
    for model in ["claude-opus-9", "claude-haiku-4-5", "gpt-5"] {
        let (status, body) = call(&h, "PUT", "/settings/triage", Some(json!({ "enabled": false, "model": model }))).await;
        assert_eq!((status, body["error"]["code"].as_str()), (400, Some("unknown_model_price")), "{model}: {body}");
    }
    // Every model the table prices is accepted.
    let listed = h.get("/settings/triage").await;
    for model in listed["data"]["priced_models"].as_array().unwrap() {
        ok(&h, "PUT", "/settings/triage", Some(json!({ "model": model }))).await;
    }
    assert!(listed["data"]["prices_as_of"].as_str().unwrap().starts_with("2026-11-14"));
    // The owner's configuration.
    let put = ok(&h, "PUT", "/settings/triage", Some(json!({ "enabled": true, "model": "claude-opus-5-5", "monthly_budget_usd_cents": 15000 }))).await;
    assert_eq!((put["data"]["settings"]["model"].as_str(), put["data"]["budget"]["cap_micro_usd"].as_i64()), (Some("claude-opus-5-5"), Some(150_000_000)));
    send(&h, vec![error("OPUS", "o1")]).await;
    drain(&h).await;
    let issue = issue_of(&h, "OPUS").await;
    let t = h.get(&format!("/issues/{issue}/triage")).await;
    assert_eq!(
        (t["data"]["latest_run"]["model"].as_str(), t["data"]["latest_run"]["cost_micro_usd"].as_i64()),
        (Some("claude-opus-5-5"), Some(120_000)),
        "{t}"
    );

    // Spend this month up to just under the cap: the next call's worst case does not fit.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    sqlx::query("UPDATE triage_budget SET spent_micro_usd = 149_900_000 WHERE project_id = $1").bind(h.a.project_id).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let (status, queued) = call(&h, "POST", &format!("/issues/{issue}/triage"), None).await;
    assert_eq!(status, 202, "{queued}");
    drain(&h).await;
    let t = h.get(&format!("/issues/{issue}/triage")).await;
    assert_eq!(t["data"]["latest_run"]["outcome"], "budget_exhausted", "{t}");
    assert_eq!(provider.call_count(), 1, "the cap stopped the call before it was made");
    assert_eq!(t["data"]["budget"]["spent_micro_usd"], 149_900_000);
}

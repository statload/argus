//! Scheduled-job monitors (P2.5 C2, docs/adr/0006): check-ins through ordinary ingest, periodic
//! evaluation through the job queue, incidents through the existing alert rules.
//!
//! Time cannot be faked for the evaluation job (it uses the server clock), so tests move the
//! monitor's own timestamps into the past and re-arm the job instead of waiting.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use argus_storage_postgres::monitors;
use argus_storage_postgres::sqlx::{self, Row};
use argus_worker::{Worker, WorkerConfig};
use serde_json::{Value, json};
use uuid::Uuid;

fn check_in(slug: &str, status: &str, id: &str, schedule: Value) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "argus.monitor.checkin", "occurred_at": now_iso(),
            "platform": "node", "environment": "production", "duration_ms": 1500,
            "attributes": { "monitor": slug, "status": status, "check_in_id": id, "schedule": schedule } })
}

/// Statement inside tenant A (RLS applies), committed.
async fn exec(h: &Harness, sql: &'static str) -> u64 {
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let n = sqlx::query(sql).execute(&mut *tx).await.unwrap().rows_affected();
    tx.commit().await.unwrap();
    n
}

/// Makes the evaluation job (and any alert delivery) due now and runs the worker dry.
async fn evaluate_now(h: &Harness) {
    sqlx::query("UPDATE jobs SET run_at = now()").execute(h.db.pool()).await.unwrap();
    h.drain().await;
}

async fn rule(h: &Harness, name: &str, trigger: &str, url: &str) {
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({"name": name, "trigger": trigger, "webhook_url": url}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
}

/// A cooldown window this long cannot roll over while a test runs.
const WEEK: i32 = 604_800;

async fn create_rule(h: &Harness, body: Value) -> (u16, Value) {
    let res = h.http.post(h.url("/api/v1/projects/app/alert-rules")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
    (res.status().as_u16(), res.json().await.unwrap_or(Value::Null))
}

async fn monitor(h: &Harness, slug: &str) -> Value {
    h.get("/monitors").await["data"].as_array().unwrap().iter().find(|m| m["slug"] == slug).cloned().unwrap_or(Value::Null)
}

async fn post_monitor(h: &Harness, key: &str, body: Value) -> (u16, Value) {
    let res = h.http.post(h.url("/api/v1/projects/app/monitors")).bearer_auth(key).json(&body).send().await.unwrap();
    (res.status().as_u16(), res.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn check_ins_create_the_monitor_and_a_missed_run_alerts_once_then_recovers() {
    let h = Harness::start().await;
    let (monitor_url, monitor_seen) = webhook_receiver(200).await;
    let (new_url, new_seen) = webhook_receiver(200).await;
    let (regression_url, regression_seen) = webhook_receiver(200).await;
    rule(&h, "cron jobs", "monitor", &monitor_url).await;
    rule(&h, "new issues", "new_issue", &new_url).await;
    rule(&h, "regressions", "regression", &regression_url).await;

    // First run: in_progress + ok carrying the schedule. No API call created this monitor.
    // Yearly: "now" is never near a tick, so nothing below depends on when the test runs.
    let schedule = json!({"cron": "0 3 1 1 *", "timezone": "Europe/Istanbul", "grace_seconds": 30, "max_runtime_seconds": 120});
    let body = h
        .ingest(
            vec![check_in("nightly-report", "in_progress", "run-1", schedule.clone()), check_in("nightly-report", "ok", "run-1", schedule.clone())],
            json!({}),
        )
        .await;
    assert!(body["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{body}");
    h.drain().await;
    let m = monitor(&h, "nightly-report").await;
    assert_eq!(
        (m["state"].as_str(), m["last_check_in"]["status"].as_str(), m["last_check_in"]["duration_ms"].as_f64()),
        (Some("ok"), Some("ok"), Some(1500.0))
    );
    assert_eq!(m["schedule"], schedule);
    assert_eq!((m["created_by"].as_str(), m["in_progress_since"].is_null(), m["issue_id"].is_null()), (Some("sdk"), true, true));
    let next: chrono::DateTime<chrono::Utc> = m["next_expected_at"].as_str().unwrap().parse().unwrap();
    assert!(next > chrono::Utc::now() && next <= chrono::Utc::now() + chrono::Duration::days(366), "{next}");
    // The evaluation job armed itself and stays queued; nothing was due, nobody was contacted.
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_monitors' AND state = 'queued' AND run_at > now()").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries").await, 0);
    // A redelivered check-in (lost ACK) is a duplicate at ingest and changes nothing.
    assert_eq!(h.count("SELECT count(*) FROM processing_ledger WHERE processor = 'monitor'").await, 2);

    // The next run never checks in: schedule + grace pass.
    assert_eq!(exec(&h, "UPDATE monitors SET next_expected_at = now() - interval '10 minutes'").await, 1);
    evaluate_now(&h).await;
    let m = monitor(&h, "nightly-report").await;
    assert_eq!(m["state"], "missed");
    assert_eq!(m["next_expected_at"].as_str().unwrap().parse::<chrono::DateTime<chrono::Utc>>().unwrap(), next, "waiting for the next run again");
    let issue_id = m["issue_id"].as_str().unwrap().to_string();

    // ONE alertable signal: an issue, delivered through the existing rules.
    let got = monitor_seen.lock().await.clone();
    assert_eq!(got.len(), 1, "one alert for the incident");
    let payload: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!((payload["trigger"].as_str(), payload["issue"]["title"].as_str()), (Some("monitor"), Some("Monitor nightly-report: missed check-in")));
    assert_eq!(payload["text"], "Monitor alert in app #1: Monitor nightly-report: missed check-in");
    assert_eq!(payload["environment"], "production");
    assert!(got[0].0.to_ascii_lowercase().contains("x-argus-signature: sha256="));
    assert_eq!(new_seen.lock().await.len(), 1, "the first incident is also a new issue");
    assert_eq!(regression_seen.lock().await.len(), 0);
    let issue = h.get(&format!("/issues/{issue_id}")).await["data"].clone();
    assert_eq!(
        (issue["state"].as_str(), issue["occurrence_count"].as_i64(), issue["culprit"].as_str()),
        (Some("new"), Some(1), Some("cron 0 3 1 1 * (Europe/Istanbul)"))
    );
    assert_eq!(h.get("/issues").await["data"].as_array().unwrap().len(), 1);

    // Evaluating again before the next deadline says nothing new.
    evaluate_now(&h).await;
    // The run after that is missed too: same incident, counted on the issue, not announced again.
    exec(&h, "UPDATE monitors SET next_expected_at = now() - interval '10 minutes'").await;
    evaluate_now(&h).await;
    assert_eq!(monitor_seen.lock().await.len(), 1);
    assert_eq!(new_seen.lock().await.len(), 1);
    assert_eq!(h.get(&format!("/issues/{issue_id}")).await["data"]["occurrence_count"], 2);
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 1);

    // Recovery clears it.
    h.ingest(vec![check_in("nightly-report", "ok", "run-2", schedule.clone())], json!({})).await;
    h.drain().await;
    assert_eq!(monitor(&h, "nightly-report").await["state"], "ok");
    assert_eq!(h.get(&format!("/issues/{issue_id}")).await["data"]["state"], "resolved");

    // A later failure reopens the SAME issue as a regression.
    h.ingest(vec![check_in("nightly-report", "error", "run-3", schedule.clone())], json!({})).await;
    h.drain().await;
    let m = monitor(&h, "nightly-report").await;
    assert_eq!((m["state"].as_str(), m["issue_id"].as_str(), m["last_check_in"]["status"].as_str()), (Some("failed"), Some(issue_id.as_str()), Some("error")));
    let issue = h.get(&format!("/issues/{issue_id}")).await["data"].clone();
    assert_eq!(
        (issue["state"].as_str(), issue["title"].as_str(), issue["occurrence_count"].as_i64()),
        (Some("regressed"), Some("Monitor nightly-report: run failed"), Some(3))
    );
    let got = regression_seen.lock().await.clone();
    assert_eq!(got.len(), 1);
    assert!(got[0].1.contains("\"trigger\":\"regression\""));
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_monitors'").await, 1);
}

#[tokio::test]
async fn a_recovery_is_announced_once_per_announced_incident_on_every_channel_and_only_when_opted_in() {
    let (smtp_port, mails) = argus_e2e::smtp_sink().await;
    let smtp =
        argus_worker::email::SmtpConfig::from_parts(Some("127.0.0.1"), Some(smtp_port), None, None, Some("Argus <alerts@example.com>"), Some("none")).unwrap();
    let h = Harness::start_custom(
        argus_server::ServerConfig { email_enabled: true, ..Default::default() },
        WorkerConfig { public_url: Some("https://argus.example.com".into()), smtp, ..Default::default() },
    )
    .await;
    let (hook_url, hook_seen) = webhook_receiver(200).await;
    let (slack_url, slack_seen) = webhook_receiver(200).await;
    let (silent_url, silent_seen) = webhook_receiver(200).await;
    let create = |body: Value| create_rule(&h, body);
    // Only a monitor recovers: the flag is refused elsewhere instead of being silently inert.
    let (status, body) = create(json!({"name": "x", "trigger": "new_issue", "webhook_url": hook_url, "notify_recovery": true})).await;
    assert_eq!((status, body["error"]["code"].as_str()), (400, Some("invalid_rule")), "{body}");
    let (_, hook) = create(json!({"name": "hook", "trigger": "monitor", "webhook_url": hook_url, "cooldown_secs": WEEK, "notify_recovery": true})).await;
    let hook_id = hook["data"]["id"].as_str().unwrap().to_string();
    create(json!({"name": "slack", "trigger": "monitor", "channel": "slack", "webhook_url": slack_url, "cooldown_secs": WEEK, "notify_recovery": true})).await;
    create(json!({"name": "mail", "trigger": "monitor", "channel": "email", "email_to": ["ops@example.com"], "cooldown_secs": WEEK, "notify_recovery": true}))
        .await;
    // The default: a rule that did not opt in hears about incidents only.
    create(json!({"name": "silent", "trigger": "monitor", "webhook_url": silent_url, "cooldown_secs": WEEK})).await;
    let flags: Vec<bool> = h.get("/alert-rules").await["data"].as_array().unwrap().iter().map(|r| r["notify_recovery"].as_bool().unwrap()).collect();
    assert_eq!(flags, [true, true, true, false]);

    let schedule = json!({"every_seconds": 3600});
    h.ingest(vec![check_in("sync", "ok", "run-1", schedule.clone())], json!({})).await;
    h.drain().await;
    // A healthy check-in of a healthy monitor is not a recovery.
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries").await, 0);

    h.ingest(vec![check_in("sync", "error", "run-2", schedule.clone())], json!({})).await;
    h.drain().await;
    assert_eq!((hook_seen.lock().await.len(), slack_seen.lock().await.len(), mails.lock().await.len(), silent_seen.lock().await.len()), (1, 1, 1, 1));
    // Still failing: nothing new, and certainly no recovery.
    h.ingest(vec![check_in("sync", "error", "run-3", schedule.clone())], json!({})).await;
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitor_recovery'").await, 0);

    h.ingest(vec![check_in("sync", "ok", "run-4", schedule.clone())], json!({})).await;
    h.drain().await;
    assert_eq!(monitor(&h, "sync").await["state"], "ok");

    // Webhook: same signed envelope, same trigger, plus `recovered: true`; the issue is resolved.
    let got = hook_seen.lock().await.clone();
    assert_eq!(got.len(), 2, "one alert, one recovery");
    assert!(got[1].0.to_ascii_lowercase().contains("x-argus-signature: sha256="));
    let alert: Value = serde_json::from_str(&got[0].1).unwrap();
    let recovery: Value = serde_json::from_str(&got[1].1).unwrap();
    assert!(alert.get("recovered").is_none(), "incident payloads are unchanged");
    assert_eq!(
        (recovery["trigger"].as_str(), recovery["recovered"].as_bool(), recovery["issue"]["state"].as_str(), recovery["environment"].as_str()),
        (Some("monitor"), Some(true), Some("resolved"), Some("production"))
    );
    assert_eq!(recovery["text"], "Monitor recovered in app #1: Monitor sync: run failed");
    assert_eq!(recovery["issue"]["id"], alert["issue"]["id"]);
    // Slack and e-mail say it in words.
    let slack = slack_seen.lock().await.clone();
    assert_eq!(slack.len(), 2);
    let msg: Value = serde_json::from_str(&slack[1].1).unwrap();
    assert_eq!(msg["text"], "Monitor recovered in app: #1 Monitor sync: run failed");
    assert!(msg["blocks"][1]["elements"][0]["text"].as_str().unwrap().starts_with("checked in ok, incident resolved"), "{msg}");
    let sent = mails.lock().await.clone();
    assert_eq!(sent.len(), 2);
    for expected in ["Subject: [Argus] Monitor recovered in app: #1 Monitor sync: run failed", "The job checked in ok again; the incident above is resolved."] {
        assert!(sent[1].data.lines().any(|l| l == expected), "missing {expected:?} in\n{}", sent[1].data);
    }
    assert_eq!(silent_seen.lock().await.len(), 1, "not opted in: no recovery message");

    // Delivery records: the recovery is its own row, distinguishable by trigger.
    let (_, d) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/alert-rules/{hook_id}/deliveries")).await;
    let rows: Vec<(&str, &str, i64)> =
        d["data"].as_array().unwrap().iter().map(|r| (r["trigger"].as_str().unwrap(), r["state"].as_str().unwrap(), r["attempts"].as_i64().unwrap())).collect();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&("monitor", "sent", 1)) && rows.contains(&("monitor_recovery", "sent", 1)), "{rows:?}");

    // Healthy runs afterwards announce nothing.
    h.ingest(vec![check_in("sync", "ok", "run-5", schedule.clone())], json!({})).await;
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitor_recovery'").await, 3);

    // A second incident inside the rule's cooldown is not announced (ADR 0006), so its recovery
    // is not either: a "recovered" always answers an alert the receiver actually got.
    h.ingest(vec![check_in("sync", "error", "run-6", schedule.clone())], json!({})).await;
    h.drain().await;
    h.ingest(vec![check_in("sync", "ok", "run-6b", schedule.clone())], json!({})).await;
    h.drain().await;
    assert_eq!(monitor(&h, "sync").await["state"], "ok");
    assert_eq!((hook_seen.lock().await.len(), slack_seen.lock().await.len(), mails.lock().await.len()), (2, 2, 2));

    // Outside the cooldown the next incident is announced again, and so is its recovery — once,
    // even though both evaluators and check-ins could replay the transition.
    assert_eq!(exec(&h, "UPDATE alert_deliveries SET dedup_key = dedup_key || ':old' WHERE trigger = 'monitor'").await, 4);
    exec(&h, "UPDATE monitors SET next_expected_at = now() - interval '2 hours'").await;
    evaluate_now(&h).await;
    assert_eq!(monitor(&h, "sync").await["state"], "missed");
    assert_eq!(hook_seen.lock().await.len(), 3);
    h.ingest(vec![check_in("sync", "ok", "run-7", schedule.clone())], json!({})).await;
    h.drain().await;
    let got = hook_seen.lock().await.clone();
    assert_eq!(got.len(), 4);
    assert_eq!(serde_json::from_str::<Value>(&got[3].1).unwrap()["text"], "Monitor recovered in app #1: Monitor sync: missed check-in");
    assert_eq!((slack_seen.lock().await.len(), mails.lock().await.len(), silent_seen.lock().await.len()), (4, 4, 2));
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitor_recovery' AND state = 'sent'").await, 6);

    // Deleting a failing monitor resolves its issue but is not a recovery.
    h.ingest(vec![check_in("gone", "ok", "g-1", schedule.clone())], json!({})).await;
    h.drain().await;
    h.ingest(vec![check_in("gone", "error", "g-2", schedule.clone())], json!({})).await;
    h.drain().await;
    assert_eq!(hook_seen.lock().await.len(), 5);
    let res = h.http.delete(h.url("/api/v1/projects/app/monitors/gone")).bearer_auth(&h.a.admin_key).send().await.unwrap();
    assert_eq!(res.status(), 200);
    h.drain().await;
    assert_eq!(hook_seen.lock().await.len(), 5);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'monitor_recovery'").await, 6);
}

#[tokio::test]
async fn a_run_over_its_budget_times_out_and_a_declared_monitor_that_never_ran_is_missed() {
    let h = Harness::start().await;
    let (url, seen) = webhook_receiver(200).await;
    rule(&h, "cron jobs", "monitor", &url).await;

    // Declared up front through the API: the job has never run.
    assert_eq!(post_monitor(&h, &h.a.read_key, json!({"slug": "backup", "schedule": {"every_seconds": 3600}})).await.0, 403);
    for bad in [
        json!({"slug": "Bad Slug", "schedule": {"every_seconds": 60}}),
        json!({"slug": "backup", "schedule": {"cron": "every day at noon"}}),
        json!({"slug": "backup", "schedule": {"cron": "0 3 * * *", "timezone": "Mars/Olympus"}}),
        json!({"slug": "backup", "schedule": {"cron": "0 3 * * *", "every_seconds": 60}}),
        json!({"slug": "backup", "schedule": {}}),
    ] {
        let (status, body) = post_monitor(&h, &h.a.admin_key, bad.clone()).await;
        assert_eq!((status, body["error"]["code"].as_str()), (400, Some("invalid_monitor")), "{bad}");
    }
    let (status, created) = post_monitor(&h, &h.a.admin_key, json!({"slug": "backup", "schedule": {"cron": "0 3 1 1 *", "timezone": "Europe/Berlin"}})).await;
    assert_eq!((status, created["data"]["created"].as_bool()), (200, Some(true)), "{created}");
    let m = &created["data"]["monitor"];
    assert_eq!((m["state"].as_str(), m["last_check_in"].is_null()), (Some("pending"), true));
    assert_eq!(m["schedule"], json!({"cron": "0 3 1 1 *", "timezone": "Europe/Berlin", "grace_seconds": 60, "max_runtime_seconds": 1800}));
    // Posting again updates in place; only what was sent changes.
    let (_, again) =
        post_monitor(&h, &h.a.admin_key, json!({"slug": "backup", "schedule": {"cron": "0 3 1 1 *", "timezone": "Europe/Berlin", "grace_seconds": 300}})).await;
    assert_eq!((again["data"]["created"].as_bool(), again["data"]["monitor"]["schedule"]["grace_seconds"].as_i64()), (Some(false), Some(300)));
    assert_eq!(h.count("SELECT count(*) FROM monitors").await, 1);

    exec(&h, "UPDATE monitors SET next_expected_at = now() - interval '1 hour' WHERE slug = 'backup'").await;
    evaluate_now(&h).await;
    assert_eq!(monitor(&h, "backup").await["state"], "missed");
    assert_eq!(seen.lock().await.len(), 1);

    // A run that starts and never finishes.
    let schedule = json!({"every_seconds": 3600, "max_runtime_seconds": 60});
    h.ingest(vec![check_in("import", "in_progress", "run-1", schedule.clone())], json!({})).await;
    h.drain().await;
    let m = monitor(&h, "import").await;
    assert_eq!((m["state"].as_str(), m["in_progress_since"].is_string(), m["last_check_in"]["status"].as_str()), (Some("pending"), true, Some("in_progress")));
    evaluate_now(&h).await;
    assert_eq!(monitor(&h, "import").await["state"], "pending", "within its budget");
    exec(&h, "UPDATE monitors SET in_progress_since = now() - interval '5 minutes' WHERE slug = 'import'").await;
    evaluate_now(&h).await;
    let m = monitor(&h, "import").await;
    assert_eq!((m["state"].as_str(), m["in_progress_since"].is_null()), (Some("timed_out"), true));
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 2);
    assert!(got[1].1.contains("Monitor import: run exceeded 60 s"), "{}", got[1].1);
    evaluate_now(&h).await;
    assert_eq!(seen.lock().await.len(), 2, "a timeout is reported once");
    // It finishes after all: recovered, issue resolved.
    h.ingest(vec![check_in("import", "ok", "run-1", schedule)], json!({})).await;
    h.drain().await;
    assert_eq!(monitor(&h, "import").await["state"], "ok");
    assert_eq!(h.count("SELECT count(*) FROM issues WHERE state = 'resolved'").await, 1);

    // Disabled: visible, but neither evaluated nor alerting. Deleted: gone (its issue is kept, resolved).
    let (_, off) =
        post_monitor(&h, &h.a.admin_key, json!({"slug": "backup", "schedule": {"cron": "0 3 1 1 *", "timezone": "Europe/Berlin"}, "enabled": false})).await;
    assert_eq!((off["data"]["monitor"]["state"].as_str(), off["data"]["monitor"]["next_expected_at"].is_null()), (Some("disabled"), true));
    exec(&h, "UPDATE monitors SET next_expected_at = now() - interval '1 hour' WHERE slug = 'backup'").await;
    evaluate_now(&h).await;
    assert_eq!(seen.lock().await.len(), 2);
    let del = |key: String, slug: &'static str| h.http.delete(h.url(&format!("/api/v1/projects/app/monitors/{slug}"))).bearer_auth(key).send();
    assert_eq!(del(h.a.read_key.clone(), "backup").await.unwrap().status(), 403);
    assert_eq!(del(h.a.admin_key.clone(), "backup").await.unwrap().status(), 200);
    assert_eq!(del(h.a.admin_key.clone(), "backup").await.unwrap().status(), 404);
    assert_eq!(h.count("SELECT count(*) FROM monitors").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM issues WHERE state = 'resolved'").await, 2);
}

#[tokio::test]
async fn malformed_and_unknown_check_ins_are_bounded_and_tenants_are_isolated() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;

    // Malformed check-ins are rejected per event, where the SDK can see it.
    let body = h
        .ingest(
            vec![
                check_in("ok-one", "ok", "r1", json!({"every_seconds": 60})),
                check_in("bad-schedule", "ok", "r1", json!({"cron": "61 * * * *"})),
                check_in("Bad Slug", "ok", "r1", json!({"every_seconds": 60})),
                check_in("no-schedule", "ok", "r1", Value::Null),
            ],
            json!({}),
        )
        .await;
    let results: Vec<(&str, Option<&str>)> =
        body["results"].as_array().unwrap().iter().map(|r| (r["status"].as_str().unwrap(), r["reason"].as_str())).collect();
    assert_eq!(results, [("accepted", None), ("rejected", Some("invalid_schema")), ("rejected", Some("invalid_schema")), ("accepted", None)]);
    assert!(body["results"][1]["detail"].as_str().unwrap().starts_with("monitor check-in: attributes.schedule"), "{body}");
    h.drain().await;
    // A check-in without a schedule cannot create a monitor; it is stored as an event and ignored.
    let slugs: Vec<String> = h.get("/monitors").await["data"].as_array().unwrap().iter().map(|m| m["slug"].as_str().unwrap().to_string()).collect();
    assert_eq!(slugs, ["ok-one"]);
    // Check-ins share the `health` kind but are not SDK health reports.
    assert_eq!(h.get("/health/sdk").await["data"]["sdk"]["runtimes_reporting"], 0);

    // Another tenant sees none of it, by API and by row level security.
    let (status, other) = h.get_as(&b.read_key, "/api/v1/projects/other/monitors").await;
    assert_eq!((status, other["data"].as_array().unwrap().len()), (200, 0));
    assert_eq!(h.get_as(&b.read_key, "/api/v1/projects/app/monitors").await.0, 404);
    let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
    let visible: i64 = sqlx::query("SELECT count(*) FROM monitors").fetch_one(&mut *tx).await.unwrap().get(0);
    assert_eq!(visible, 0);
    assert_eq!(monitors::evaluate_due(&mut tx, b.tenant_id, chrono::Utc::now() + chrono::Duration::days(30)).await.unwrap(), 0);
    drop(tx);
    assert_eq!(monitor(&h, "ok-one").await["state"], "ok");
}

#[tokio::test]
async fn evaluation_is_safe_with_several_workers() {
    let h = Harness::start().await;
    let (url, _seen) = webhook_receiver(200).await;
    rule(&h, "cron jobs", "monitor", &url).await;
    rule(&h, "again", "regression", &url).await;
    const N: usize = 24;
    for i in 0..N {
        let (status, _) = post_monitor(&h, &h.a.admin_key, json!({"slug": format!("job-{i}"), "schedule": {"every_seconds": 600}})).await;
        assert_eq!(status, 200);
    }

    // The evaluation job is a singleton per tenant however often it is armed.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    monitors::ensure_evaluator(&mut tx, h.a.tenant_id).await.unwrap();
    monitors::ensure_evaluator(&mut tx, h.a.tenant_id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(h.db.ensure_monitor_evaluators().await.unwrap(), 0);
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_monitors'").await, 1);

    // Every monitor is overdue. Eight evaluators race, bypassing the singleton job on purpose:
    // the row locks alone must give each monitor exactly one transition and one alert.
    assert_eq!(exec(&h, "UPDATE monitors SET next_expected_at = now() - interval '1 hour'").await, N as u64);
    let now = chrono::Utc::now();
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (db, tenant) = (h.db.clone(), h.a.tenant_id);
        tasks.spawn(async move {
            let mut total = 0;
            // Rows locked by a racing evaluator are skipped, so go round until nothing is left.
            for _ in 0..3 {
                let mut tx = db.tenant_tx(tenant).await.unwrap();
                total += monitors::evaluate_due(&mut tx, tenant, now).await.unwrap();
                tx.commit().await.unwrap();
            }
            total
        });
    }
    let mut changed = 0;
    while let Some(n) = tasks.join_next().await {
        changed += n.unwrap();
    }
    assert_eq!(changed, N, "each monitor transitions exactly once across all evaluators");
    assert_eq!(h.count("SELECT count(*) FROM monitors WHERE status = 'missed'").await, N as i64);
    assert_eq!(h.count("SELECT count(*) FROM issues").await, N as i64);
    assert_eq!(h.count("SELECT count(DISTINCT short_id) FROM issues").await, N as i64);
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries").await, N as i64);
    assert_eq!(h.count("SELECT count(DISTINCT issue_id) FROM alert_deliveries").await, N as i64);

    // Through the queue: two workers compete for the one due job; a dead-lettered job is re-armed.
    exec(&h, "UPDATE monitors SET next_expected_at = now() - interval '1 hour', status = 'ok'").await;
    exec(&h, "UPDATE issues SET state = 'resolved'").await;
    sqlx::query("UPDATE jobs SET run_at = now() WHERE kind = 'evaluate_monitors'").execute(h.db.pool()).await.unwrap();
    let second =
        Worker::new(h.db.clone(), h.blobs.clone(), WorkerConfig { owner: "second-worker".into(), allow_private_webhook_targets: true, ..Default::default() });
    let (a, b) = tokio::join!(h.worker.drain(50), second.drain(50));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.failed + b.failed, a.lost + b.lost), (0, 0));
    assert_eq!(h.count("SELECT count(*) FROM monitors WHERE status = 'missed'").await, N as i64);
    // The second incident of each monitor is a regression of its issue: announced exactly once.
    assert_eq!(h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'regression'").await, N as i64);
    assert_eq!(h.count("SELECT count(DISTINCT issue_id) FROM alert_deliveries WHERE trigger = 'regression'").await, N as i64);
    assert_eq!(h.count("SELECT count(*) FROM issues WHERE state = 'regressed'").await, N as i64);
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_monitors'").await, 1);

    sqlx::query("UPDATE jobs SET state = 'dead' WHERE kind = 'evaluate_monitors'").execute(h.db.pool()).await.unwrap();
    assert_eq!(h.db.ensure_monitor_evaluators().await.unwrap(), 1);
    assert_eq!(h.count("SELECT count(*) FROM jobs WHERE kind = 'evaluate_monitors' AND state = 'queued'").await, 1);
}

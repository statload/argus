//! The API the G15 dashboard screens added: a test message of an alert rule (same worker path and
//! delivery record as an alert, no issue, rate-limited) and a project's share of `argus alarms`
//! (its own jobs and errors, never another project's or the installation's disk).

use argus_e2e::{Harness, now_iso, webhook_receiver};
use serde_json::{Value, json};
use uuid::Uuid;

async fn post(h: &Harness, key: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let mut req = h.http.post(h.url(path)).bearer_auth(key);
    if let Some(b) = body {
        req = req.json(&b);
    }
    let res = req.send().await.unwrap();
    let status = res.status().as_u16();
    (status, res.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_test_message_goes_through_the_rules_channel_once_a_minute_and_names_no_issue() {
    let (url, seen) = webhook_receiver(204).await;
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    let (status, created) = post(
        &h,
        &h.a.admin_key,
        "/api/v1/projects/app/alert-rules",
        Some(json!({ "name": "team hook", "trigger": "new_issue", "channel": "webhook", "webhook_url": url })),
    )
    .await;
    assert_eq!(status, 200, "{created}");
    let rule = created["data"]["id"].as_str().unwrap().to_string();
    let path = format!("/api/v1/projects/app/alert-rules/{rule}/test");

    // A read key cannot send one, another tenant's admin cannot see the rule at all.
    assert_eq!(post(&h, &h.a.read_key, &path, None).await.0, 403);
    assert_eq!(post(&h, &b.admin_key, &format!("/api/v1/projects/other/alert-rules/{rule}/test"), None).await.0, 404);

    let (status, queued) = post(&h, &h.a.admin_key, &path, None).await;
    assert_eq!(status, 200, "{queued}");
    assert_eq!(queued["data"]["state"], "pending");
    let (status, again) = post(&h, &h.a.admin_key, &path, None).await;
    assert_eq!((status, again["error"]["code"].as_str()), (409, Some("test_too_soon")), "one per rule and minute");

    h.drain().await;
    let posts = seen.lock().await.clone();
    assert_eq!(posts.len(), 1);
    let (head, body) = &posts[0];
    assert!(head.to_ascii_lowercase().contains("x-argus-signature: sha256="), "signed like an alert: {head}");
    let payload: Value = serde_json::from_str(body).unwrap();
    assert_eq!((payload["trigger"].as_str(), payload["test"].as_bool()), (Some("test"), Some(true)));
    assert!(payload["issue"].is_null() && payload["rule"]["name"] == "team hook" && payload["project"]["slug"] == "app", "{payload}");

    let (_, d) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/alert-rules/{rule}/deliveries")).await;
    let row = &d["data"][0];
    assert_eq!((row["trigger"].as_str(), row["state"].as_str(), row["response_status"].as_i64()), (Some("test"), Some("sent"), Some(204)));
    assert!(row["issue_id"].is_null());
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'alert_rule.test'").await, 1);

    // A disabled rule is refused by name: the worker would drop the delivery.
    let res = h
        .http
        .patch(h.url(&format!("/api/v1/projects/app/alert-rules/{rule}")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200);
    let (status, off) = post(&h, &h.a.admin_key, &path, None).await;
    assert_eq!((status, off["error"]["code"].as_str()), (409, Some("rule_disabled")));
    assert_eq!(post(&h, &h.a.admin_key, &format!("/api/v1/projects/app/alert-rules/{}/test", Uuid::now_v7()), None).await.0, 404);
}

fn unsymbolicated(set: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "platform": "web", "release": "web@1.0.0", "artifact_set_id": set,
            "exception": { "values": [{ "type": "TypeError", "message": "x is undefined",
                "stack": { "format": "js", "frames": [{ "function": "a", "file": "https://app.example.com/app.min.js", "line": 1, "column": 120 }] } }] } })
}

#[tokio::test]
async fn project_alarms_cover_the_projects_own_jobs_and_errors_only() {
    let h = Harness::start().await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    // Project b: 25 errors whose build was never uploaded (a `missing_artifacts` warning for b).
    let (status, _) = h.ingest_as(&b.ingest_key, (0..25).map(|_| unsymbolicated("never-uploaded")).collect(), json!({})).await;
    assert_eq!(status, 200);
    h.ingest(vec![unsymbolicated("a-set")], json!({})).await;
    h.drain().await;

    let (status, mine) = h.get_as(&h.a.admin_key, "/api/v1/projects/app/alarms").await;
    assert_eq!(status, 200, "{mine}");
    let checks: Vec<&str> = mine["data"]["alarms"].as_array().unwrap().iter().map(|a| a["check"].as_str().unwrap()).collect();
    assert!(checks.contains(&"worker_lag.event") && checks.contains(&"dead_letters"), "{checks:?}");
    assert!(!checks.contains(&"disk"), "the disk is the installation's: {checks:?}");
    let text = mine.to_string();
    assert!(!text.contains(&b.project_id.to_string()), "another project's errors leak: {text}");
    assert_eq!(mine["data"]["status"], "ok");
    assert!(mine["coverage"]["not_included"].as_array().unwrap().iter().any(|v| v == "disk"));

    let (_, theirs) = h.get_as(&b.admin_key, "/api/v1/projects/other/alarms").await;
    let warn = theirs["data"]["alarms"].as_array().unwrap().iter().find(|a| a["check"] == format!("missing_artifacts.{}", b.project_id)).cloned();
    assert_eq!(warn.as_ref().and_then(|a| a["level"].as_str()), Some("warn"), "{theirs}");

    // Queue numbers are for administrators: a read key is refused, another tenant cannot name the project.
    assert_eq!(h.get_as(&h.a.read_key, "/api/v1/projects/app/alarms").await.0, 403);
    assert_eq!(h.get_as(&b.admin_key, "/api/v1/projects/app/alarms").await.0, 404);
}

//! Every alert rule trigger the API accepts can be stored on a fully migrated database. Several
//! migrations redefine `alert_rules_trigger_check` (0005, 0022, 0030, 0031 release monitoring,
//! 0032 outcome expectations, 0034 noise controls); the last one must name every trigger, or a
//! rule kind added by an earlier one becomes impossible to create after a later one ran.

use argus_e2e::Harness;
use serde_json::{Value, json};

const TRIGGERS: [&str; 7] = ["new_issue", "regression", "monitor", "dependency", "priority", "outcome", "monitoring_unproven"];

#[tokio::test]
async fn a_rule_of_every_trigger_kind_can_be_created_on_a_fully_migrated_database() {
    let h = Harness::start().await;
    for trigger in TRIGGERS {
        let mut body = json!({ "name": format!("rule {trigger}"), "trigger": trigger, "channel": "webhook", "webhook_url": "https://hooks.example.com/argus" });
        if trigger == "dependency" {
            body["dep_error_rate"] = json!(0.5);
        }
        let res = h.http.post(h.url("/api/v1/projects/app/alert-rules")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
        let status = res.status().as_u16();
        let answer: Value = res.json().await.unwrap_or(Value::Null);
        assert_eq!(status, 200, "trigger {trigger}: {}", answer["error"]);
    }
    let (_, list) = h.get_as(&h.a.read_key, "/api/v1/projects/app/alert-rules").await;
    let mut stored: Vec<String> = list["data"].as_array().unwrap().iter().map(|r| r["trigger"].as_str().unwrap().to_string()).collect();
    stored.sort();
    let mut want: Vec<String> = TRIGGERS.iter().map(|t| t.to_string()).collect();
    want.sort();
    assert_eq!(stored, want);
    // And nothing else: an unknown trigger is refused by the API before it reaches the constraint.
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "x", "trigger": "everything", "channel": "webhook", "webhook_url": "https://hooks.example.com/argus" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 400);
}

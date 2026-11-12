//! Alert channels (P2.5 C3): Slack and e-mail next to the generic webhook, with the same
//! delivery records, retries and secrecy guarantees. The Slack endpoint and the SMTP relay are
//! local fakes; the harness enables the same private-target switch the webhook tests use.

use argus_e2e::{Harness, now_iso, smtp_sink, webhook_receiver};
use argus_server::ServerConfig;
use argus_storage_postgres::sqlx;
use argus_worker::WorkerConfig;
use argus_worker::email::SmtpConfig;
use serde_json::{Value, json};
use uuid::Uuid;

const SMTP_PASSWORD: &str = "smtp-pass-123";

fn error_event(code: &str, message: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "release": "app@1.4.0", "environment": "production",
            "platform": "node", "error_code": code, "subject_id": "user-secret-id",
            "exception": { "handled": true, "values": [{ "type": "TRPCError", "message": message }] } })
}

async fn create_rule(h: &Harness, body: Value) -> (u16, Value) {
    let res = h.http.post(h.url("/api/v1/projects/app/alert-rules")).bearer_auth(&h.a.admin_key).json(&body).send().await.unwrap();
    (res.status().as_u16(), res.json().await.unwrap_or(Value::Null))
}

async fn deliveries(h: &Harness, rule_id: String) -> Value {
    h.get_as(&h.a.read_key, &format!("/api/v1/projects/app/alert-rules/{rule_id}/deliveries")).await.1
}

#[tokio::test]
async fn slack_and_email_rules_deliver_once_with_records_and_masked_secrets() {
    let (smtp_port, mails) = smtp_sink().await;
    let (slack_url, slack_seen) = webhook_receiver(200).await;
    let smtp = SmtpConfig::from_parts(Some("127.0.0.1"), Some(smtp_port), Some("argus"), Some(SMTP_PASSWORD), Some("Argus <alerts@example.com>"), Some("none"))
        .unwrap();
    let h = Harness::start_custom(
        ServerConfig { email_enabled: true, ..Default::default() },
        WorkerConfig { public_url: Some("https://argus.example.com/".into()), smtp, ..Default::default() },
    )
    .await;

    // Creation validates the target per channel.
    assert_eq!(create_rule(&h, json!({"name": "s", "trigger": "new_issue", "channel": "slack", "webhook_url": "ftp://hooks.slack.com/x"})).await.0, 400);
    assert_eq!(create_rule(&h, json!({"name": "s", "trigger": "new_issue", "channel": "slack"})).await.0, 400);
    assert_eq!(create_rule(&h, json!({"name": "m", "trigger": "new_issue", "channel": "email", "email_to": ["not-an-address"]})).await.0, 400);
    assert_eq!(create_rule(&h, json!({"name": "m", "trigger": "new_issue", "channel": "pager", "webhook_url": slack_url})).await.0, 400);

    let (status, slack) = create_rule(&h, json!({"name": "to slack", "trigger": "new_issue", "channel": "slack", "webhook_url": slack_url})).await;
    assert_eq!(status, 200, "{slack}");
    assert_eq!(slack["data"]["channel"], "slack");
    assert!(slack["data"].get("signing_secret").is_none(), "only the generic webhook has a signing secret");
    let (status, mail) =
        create_rule(&h, json!({"name": "to ops", "trigger": "new_issue", "channel": "email", "email_to": ["ops@example.com", "dev@example.com"]})).await;
    assert_eq!(status, 200, "{mail}");
    let (_, bounce) = create_rule(&h, json!({"name": "bounces", "trigger": "new_issue", "channel": "email", "email_to": ["reject@example.com"]})).await;
    let rule = |v: &Value| v["data"]["id"].as_str().unwrap().to_string();

    // A storm of one new error: one message per rule, not one per event.
    h.ingest((0..10).map(|_| error_event("PAYMENT_DOWN", "payment <provider> down")).collect(), json!({})).await;
    h.drain().await;

    let posts = slack_seen.lock().await.clone();
    assert_eq!(posts.len(), 1, "one Slack message for the incident");
    let (head, body) = &posts[0];
    assert!(!head.to_ascii_lowercase().contains("x-argus-signature"));
    let msg: Value = serde_json::from_str(body).unwrap();
    assert_eq!(msg["text"], "New issue in app: #1 TRPCError: payment &lt;provider&gt; down");
    assert_eq!(
        msg["blocks"][0]["text"]["text"],
        "New issue in *app*\n*<https://argus.example.com/p/app/issues/1|#1 TRPCError: payment &lt;provider&gt; down>*"
    );
    let facts = msg["blocks"][1]["elements"][0]["text"].as_str().unwrap();
    assert!(facts.starts_with("level `error`") && facts.contains("release `app@1.4.0`") && facts.contains("env `production`"), "{facts}");
    assert!(!body.contains("user-secret-id") && !body.contains("frames"), "alerts carry a summary, not user data or stacks");

    let got = mails.lock().await.clone();
    assert_eq!(got.len(), 1, "one e-mail for the incident (the bouncing rule delivered nothing)");
    assert_eq!(got[0].recipients, ["dev@example.com", "ops@example.com"], "stored sorted and de-duplicated");
    assert!(got[0].auth.as_deref().is_some_and(|a| a.starts_with("AUTH PLAIN ")), "configured credentials are used");
    let data = &got[0].data;
    for expected in [
        "From: Argus <alerts@example.com>",
        "Subject: [Argus] New issue in app: #1 TRPCError: payment <provider> down",
        "Level:   error",
        "Release: app@1.4.0",
        "https://argus.example.com/p/app/issues/1",
    ] {
        assert!(data.lines().any(|l| l == expected), "missing {expected:?} in\n{data}");
    }
    assert!(data.contains("Message-ID: <") && !data.contains("user-secret-id"));

    // Delivery records: same table and fields as the webhook channel.
    let d = deliveries(&h, rule(&slack)).await;
    assert_eq!(
        (d["data"][0]["state"].as_str(), d["data"][0]["attempts"].as_i64(), d["data"][0]["response_status"].as_i64()),
        (Some("sent"), Some(1), Some(200))
    );
    let d = deliveries(&h, rule(&mail)).await;
    assert_eq!(
        (d["data"][0]["state"].as_str(), d["data"][0]["attempts"].as_i64(), d["data"][0]["response_status"].as_i64()),
        (Some("sent"), Some(1), Some(250))
    );
    // The refused recipient is retried through the job mechanism and ends up visibly dead.
    let d = deliveries(&h, rule(&bounce)).await;
    assert_eq!((d["data"][0]["state"].as_str(), d["data"][0]["response_status"].as_i64()), (Some("retry"), Some(550)));
    assert_eq!(d["data"][0]["last_error"], "smtp: rejected by the SMTP server");
    sqlx::query("UPDATE jobs SET run_at = now(), max_attempts = 2").execute(h.db.pool()).await.unwrap();
    h.drain().await;
    let d = deliveries(&h, rule(&bounce)).await;
    assert_eq!((d["data"][0]["state"].as_str(), d["data"][0]["attempts"].as_i64()), (Some("dead"), Some(2)));
    assert_eq!(h.count("SELECT count(*) FROM jobs").await, 0);
    assert_eq!(mails.lock().await.len(), 1);

    // Read APIs: channel is visible, the Slack URL is reduced to its host, recipients are masked,
    // and no SMTP credential exists anywhere a tenant can read.
    let (_, list) = h.get_as(&h.a.read_key, "/api/v1/projects/app/alert-rules").await;
    let rules = list["data"].as_array().unwrap();
    assert_eq!(rules.iter().map(|r| r["channel"].as_str().unwrap()).collect::<Vec<_>>(), ["slack", "email", "email"]);
    assert_eq!(rules[0]["webhook_host"], "127.0.0.1");
    assert_eq!(rules[1]["email_to"], json!(["d***@example.com", "o***@example.com"]));
    let text = format!("{list}{}", deliveries(&h, rule(&mail)).await);
    assert!(!text.contains("/hook") && !text.contains("ops@") && !text.contains(SMTP_PASSWORD), "{text}");
}

#[tokio::test]
async fn email_is_optional_rules_are_refused_without_smtp_and_other_channels_work() {
    // Default configuration: no SMTP anywhere. The server and worker start and work normally.
    let h = Harness::start().await;
    let (hook, seen) = webhook_receiver(200).await;

    let (status, body) = create_rule(&h, json!({"name": "m", "trigger": "new_issue", "channel": "email", "email_to": ["ops@example.com"]})).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "email_not_configured");
    assert!(body["error"]["message"].as_str().unwrap().contains("SMTP is not configured"), "{body}");
    assert_eq!(h.count("SELECT count(*) FROM alert_rules").await, 0);

    // Rules created before this change (no `channel`) keep meaning the signed generic webhook.
    let (status, created) = create_rule(&h, json!({"name": "hook", "trigger": "new_issue", "webhook_url": hook})).await;
    assert_eq!(status, 200);
    assert!(created["data"]["signing_secret"].as_str().unwrap().starts_with("whsec_"));
    h.ingest(vec![error_event("X", "boom")], json!({})).await;
    h.drain().await;
    let got = seen.lock().await.clone();
    assert_eq!(got.len(), 1);
    assert!(got[0].0.to_ascii_lowercase().contains("x-argus-signature: sha256="));
    let payload: Value = serde_json::from_str(&got[0].1).unwrap();
    assert_eq!(payload["issue"]["occurrence_count"], 1);
}

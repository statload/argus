//! Alert channels (P2.5 C3): Slack and e-mail next to the generic webhook, with the same
//! delivery records, retries and secrecy guarantees. The Slack endpoint and the SMTP relay are
//! local fakes; the harness enables the same private-target switch the webhook tests use.

use argus_e2e::{Harness, now_iso, smtp_sink, webhook_receiver};
use argus_server::ServerConfig;
use argus_storage_postgres::sqlx::{self, Row};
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

fn header(head: &str, name: &str) -> String {
    head.lines().find_map(|l| l.to_ascii_lowercase().starts_with(name).then(|| l.split_once(':').unwrap().1.trim().to_string())).unwrap()
}

/// `sha256=…` as the worker signs it: HMAC-SHA256 over `"{timestamp}.{body}"`.
fn signature(secret: &str, head: &str, body: &str) -> String {
    use sha2::{Digest, Sha256};
    let signed = format!("{}.{}", header(head, "x-argus-timestamp"), body);
    let mut block = [0u8; 64];
    // Secrets are longer than the block size, so HMAC hashes them first.
    block[..32].copy_from_slice(&Sha256::digest(secret.as_bytes()));
    let inner = Sha256::new().chain_update(block.map(|b| b ^ 0x36)).chain_update(signed.as_bytes()).finalize();
    format!("sha256={}", hex::encode(Sha256::new().chain_update(block.map(|b| b ^ 0x5c)).chain_update(inner).finalize()))
}

async fn patch_rule(h: &Harness, key: &str, rule_id: &str, body: Value) -> (u16, Value) {
    let res = h.http.patch(h.url(&format!("/api/v1/projects/app/alert-rules/{rule_id}"))).bearer_auth(key).json(&body).send().await.unwrap();
    (res.status().as_u16(), res.json().await.unwrap_or(Value::Null))
}

/// Logs a dashboard user in: `(cookie, csrf token)`.
async fn login(h: &Harness, email: &str) -> (String, String) {
    let res = h.http.post(h.url("/api/v1/auth/login")).json(&json!({"email": email, "password": "correct horse battery"})).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let cookie = res.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    (cookie, res.json::<Value>().await.unwrap()["csrf_token"].as_str().unwrap().to_string())
}

async fn patch_as_user(h: &Harness, (cookie, csrf): &(String, String), with_csrf: bool, rule_id: &str, body: Value) -> u16 {
    let mut r = h.http.patch(h.url(&format!("/api/v1/projects/app/alert-rules/{rule_id}"))).header("cookie", cookie).json(&body);
    if with_csrf {
        r = r.header("x-argus-csrf", csrf);
    }
    r.send().await.unwrap().status().as_u16()
}

/// One new issue at the given level, processed.
async fn incident(h: &Harness, code: &str, level: &str, environment: &str) {
    let mut e = error_event(code, &format!("{code} happened"));
    e["level"] = json!(level);
    e["environment"] = json!(environment);
    h.ingest(vec![e], json!({})).await;
    h.drain().await;
}

#[tokio::test]
async fn rules_can_be_edited_disabled_retargeted_and_their_secret_rotated() {
    let (smtp_port, mails) = smtp_sink().await;
    let smtp = SmtpConfig::from_parts(Some("127.0.0.1"), Some(smtp_port), None, None, Some("Argus <alerts@example.com>"), Some("none")).unwrap();
    let h = Harness::start_custom(ServerConfig { email_enabled: true, ..Default::default() }, WorkerConfig { smtp, ..Default::default() }).await;
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    let (first_url, first_seen) = webhook_receiver(200).await;
    let (second_url, second_seen) = webhook_receiver(200).await;
    let admin = h.a.admin_key.clone();

    let (_, created) = create_rule(&h, json!({"name": "hook", "trigger": "new_issue", "webhook_url": first_url})).await;
    let id = created["data"]["id"].as_str().unwrap().to_string();
    let old_secret = created["data"]["signing_secret"].as_str().unwrap().to_string();

    // Same authorization as creating a rule: admin key, or a non-viewer session with its CSRF token.
    assert_eq!(patch_rule(&h, &h.a.read_key, &id, json!({"enabled": false})).await.0, 403);
    assert_eq!(patch_rule(&h, &b.admin_key, &id, json!({"enabled": false})).await.0, 404, "another tenant's key");
    assert_eq!(patch_rule(&h, &admin, &Uuid::now_v7().to_string(), json!({"enabled": false})).await.0, 404);
    let hash = argus_server::session::hash_password("correct horse battery").unwrap();
    h.db.create_user(h.a.tenant_id, "owner@example.com", &hash, "owner").await.unwrap();
    h.db.create_user(h.a.tenant_id, "viewer@example.com", &hash, "viewer").await.unwrap();
    let (owner, viewer) = (login(&h, "owner@example.com").await, login(&h, "viewer@example.com").await);
    assert_eq!(patch_as_user(&h, &viewer, true, &id, json!({"enabled": false})).await, 403);
    assert_eq!(patch_as_user(&h, &owner, false, &id, json!({"enabled": false})).await, 403, "cookie alone cannot mutate");
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'alert_rule.update'").await, 0);
    assert_eq!(patch_as_user(&h, &owner, true, &id, json!({"name": "renamed by owner"})).await, 200);

    // Refused edits change nothing and say why.
    for bad in [
        json!({}),
        json!({"trigger": "regression"}),
        json!({"channel": "slack"}),
        json!({"webhook_url": "ftp://example.com/x"}),
        json!({"webhook_url": "https://user:pw@example.com/x"}),
        json!({"email_to": ["ops@example.com"]}),
        json!({"notify_recovery": true}),
        json!({"cooldown_secs": 5}),
        json!({"min_level": "loud"}),
    ] {
        let (status, body) = patch_rule(&h, &admin, &id, bad.clone()).await;
        assert_eq!((status, body["error"]["code"].as_str()), (400, Some("invalid_rule")), "{bad}: {body}");
    }

    // Disabled: no delivery is even created. Enabled again: it fires.
    let (status, off) = patch_rule(&h, &admin, &id, json!({"enabled": false})).await;
    assert_eq!((status, off["data"]["rule"]["enabled"].as_bool(), off["data"]["rule"]["name"].as_str()), (200, Some(false), Some("renamed by owner")), "{off}");
    incident(&h, "WHILE_OFF", "error", "production").await;
    assert_eq!((first_seen.lock().await.len(), h.count("SELECT count(*) FROM alert_deliveries").await), (0, 0));
    let (_, on) = patch_rule(&h, &admin, &id, json!({"enabled": true, "min_level": "fatal", "environment": "staging", "cooldown_secs": 120})).await;
    let rule = &on["data"]["rule"];
    assert_eq!(
        (rule["enabled"].as_bool(), rule["min_level"].as_str(), rule["environment"].as_str(), rule["cooldown_secs"].as_i64()),
        (Some(true), Some("fatal"), Some("staging"), Some(120))
    );
    assert!(on["data"].get("signing_secret").is_none(), "the secret is only returned by a rotation");
    incident(&h, "TOO_QUIET", "error", "staging").await;
    incident(&h, "WRONG_ENV", "fatal", "production").await;
    assert_eq!(first_seen.lock().await.len(), 0);
    incident(&h, "MATCHES", "fatal", "staging").await;
    let got = first_seen.lock().await.clone();
    assert_eq!(got.len(), 1);
    assert_eq!(header(&got[0].0, "x-argus-signature"), signature(&old_secret, &got[0].0, &got[0].1));
    // `null` clears the environment filter; absent fields keep their value.
    let (_, any) = patch_rule(&h, &admin, &id, json!({"environment": null, "min_level": "error"})).await;
    assert_eq!((any["data"]["rule"]["environment"].is_null(), any["data"]["rule"]["cooldown_secs"].as_i64()), (true, Some(120)));
    incident(&h, "ANY_ENV", "error", "production").await;
    assert_eq!(first_seen.lock().await.len(), 2);

    // New target + rotated secret: the next alert goes to the new URL, signed with the new secret
    // (returned once); nothing reaches the old receiver and the old secret no longer verifies.
    let (status, moved) = patch_rule(&h, &admin, &id, json!({"webhook_url": second_url, "rotate_signing_secret": true})).await;
    assert_eq!(status, 200, "{moved}");
    let new_secret = moved["data"]["signing_secret"].as_str().unwrap().to_string();
    assert!(new_secret.starts_with("whsec_") && new_secret != old_secret);
    assert!(moved["warnings"][0].as_str().unwrap().contains("shown once"), "{moved}");
    assert!(!moved["data"]["rule"].to_string().contains("whsec_") && !moved.to_string().contains("/hook"), "{moved}");
    incident(&h, "AFTER_MOVE", "error", "production").await;
    assert_eq!(first_seen.lock().await.len(), 2);
    let got = second_seen.lock().await.clone();
    assert_eq!(got.len(), 1);
    let sent = header(&got[0].0, "x-argus-signature");
    assert_eq!(sent, signature(&new_secret, &got[0].0, &got[0].1));
    assert_ne!(sent, signature(&old_secret, &got[0].0, &got[0].1));

    // E-mail rules: recipients are replaced (validated, sorted, masked in reads); a monitor rule
    // can be opted in to recovery messages after the fact.
    let (_, mail) = create_rule(&h, json!({"name": "mail", "trigger": "monitor", "channel": "email", "email_to": ["old@example.com"]})).await;
    let mail_id = mail["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(patch_rule(&h, &admin, &mail_id, json!({"email_to": ["not-an-address"]})).await.0, 400);
    assert_eq!(patch_rule(&h, &admin, &mail_id, json!({"webhook_url": second_url})).await.0, 400);
    assert_eq!(patch_rule(&h, &admin, &mail_id, json!({"rotate_signing_secret": true})).await.0, 400);
    let (status, edited) = patch_rule(&h, &admin, &mail_id, json!({"email_to": ["zoe@example.com", "new@example.com"], "notify_recovery": true})).await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(edited["data"]["rule"]["email_to"], json!(["n***@example.com", "z***@example.com"]));
    assert_eq!(edited["data"]["rule"]["notify_recovery"], true);
    let check_in = |status: &str| {
        json!({ "event_id": Uuid::now_v7(), "kind": "health", "name": "argus.monitor.checkin", "occurred_at": now_iso(), "platform": "node",
                "attributes": { "monitor": "job", "status": status, "schedule": {"every_seconds": 3600} } })
    };
    for status in ["error", "ok"] {
        h.ingest(vec![check_in(status)], json!({})).await;
        h.drain().await;
    }
    let got = mails.lock().await.clone();
    assert_eq!(got.len(), 2, "incident and recovery");
    assert!(got.iter().all(|m| m.recipients == ["new@example.com", "zoe@example.com"]), "{got:?}");
    assert!(got[1].data.contains("Subject: [Argus] Monitor recovered in app"), "{}", got[1].data);

    // Every applied edit is audited by field name; values (URL, secret, addresses) stay out of
    // the trail and out of every read.
    assert_eq!(h.count("SELECT count(*) FROM audit_log WHERE action = 'alert_rule.update'").await, 6);
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let trail: String = sqlx::query("SELECT string_agg(actor || ' ' || detail::text, E'\\n' ORDER BY id) FROM audit_log WHERE action = 'alert_rule.update'")
        .fetch_one(&mut *tx)
        .await
        .unwrap()
        .get(0);
    drop(tx);
    assert!(trail.starts_with("user:owner@example.com {\"fields\": [\"name\"]}"), "{trail}");
    assert!(trail.contains("[\"webhook_url\", \"signing_secret\"]") && trail.contains("[\"email_to\", \"notify_recovery\"]"), "{trail}");
    let (_, list) = h.get_as(&h.a.read_key, "/api/v1/projects/app/alert-rules").await;
    let text = format!("{trail}{list}");
    assert!(!text.contains("whsec_") && !text.contains("/hook") && !text.contains("zoe@") && !text.contains("new@"), "{text}");
    assert_eq!(list["data"][0]["webhook_host"], "127.0.0.1");
}

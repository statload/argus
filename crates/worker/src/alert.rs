//! Alert delivery (RFC §19): generic signed webhook, Slack incoming webhook, e-mail.
//!
//! * Free-form URLs are an SSRF vector: the host is resolved, every resolved address must be
//!   public, and the connection is pinned to the address that was checked (no DNS rebinding).
//!   Redirects are not followed. Slack URLs go through exactly the same check.
//! * Delivery is at-least-once: a timeout after the receiver accepted leads to a second POST.
//!   Receivers dedupe on the `X-Argus-Delivery` id (webhook) or the `Message-ID` (e-mail).
//! * The generic webhook body is signed with HMAC-SHA256 over `"{timestamp}.{body}"`.
//! * Every channel records its outcome on the same `alert_deliveries` row and retries through
//!   the same job; only the transport differs.

use anyhow::{Context, anyhow, bail};
use argus_storage_postgres::alerts;
use argus_storage_postgres::jobs::Job;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::time::Duration;
use uuid::Uuid;

use crate::Worker;

pub(crate) fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

pub(crate) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_documentation()
                || v4.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 carrier-grade NAT
                || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking
                || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 protocol assignments
                || (o[0] == 192 && o[1] == 88 && o[2] == 99) // 192.88.99.0/24 6to4 relay anycast
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let s = v6.segments();
            let embedded = |hi: u16, lo: u16| IpAddr::V4(std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8));
            // Forms that carry an IPv4 address a gateway may translate to: NAT64 (64:ff9b::/96 and the
            // local-use 64:ff9b:1::/48), IPv4-compatible (::a.b.c.d, deprecated) and 6to4 (2002::/16).
            if s[0] == 0x0064 && s[1] == 0xff9b {
                return false;
            }
            if s[..6] == [0; 6] {
                return false;
            }
            if s[0] == 0x2002 && !is_public(embedded(s[1], s[2])) {
                return false;
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link local
                || (s[0] & 0xffc0) == 0xfec0 // site local (deprecated, still routed by some stacks)
                || (s[0] == 0x2001 && s[1] == 0x0000) // Teredo: tunnels to an embedded IPv4 address
                || (s[0] == 0x0100 && s[1..4] == [0, 0, 0]) // 100::/64 discard
                || (s[0] == 0x2001 && s[1] == 0x0db8)) // documentation
        }
    }
}

#[derive(Deserialize)]
struct Payload {
    delivery_id: Uuid,
}

enum Attempt {
    Sent(u16),
    Failed { status: Option<u16>, error: String },
}

// ---------------------------------------------------------------------------------------------
// Message formatting (pure). Input is the stored delivery payload built by `alerts::fan_out`:
// an issue summary only, so no channel can leak stacks, attributes or subject ids.
// ---------------------------------------------------------------------------------------------

/// What every channel shows about an alert.
pub(crate) struct Summary {
    label: &'static str,
    /// A monitor's incident ended (`recovered: true` in the payload).
    recovered: bool,
    /// A test message asked for from the dashboard (`trigger: "test"`): no issue behind it.
    test: bool,
    /// The hour's flood-cap message (`trigger: "flood"`, docs/adr/0034 §1): no issue behind it.
    flood: bool,
    /// A release live with traffic whose monitoring is not proven (`trigger:
    /// "monitoring_unproven"`, docs/adr/0038): no issue behind it.
    monitoring: bool,
    /// Alerts a rule held for its digest window or quiet hours, in one message (`trigger:
    /// "digest"`, docs/adr/0041 §3): no single issue behind it.
    digest: bool,
    project: String,
    short_id: i64,
    title: String,
    level: String,
    count: i64,
    release: Option<String>,
    environment: Option<String>,
    /// Dashboard link; absent when the worker does not know the public URL.
    url: Option<String>,
}

/// Issue titles are application data: bounded and stripped of control characters before they
/// are placed in a Slack block or a mail subject.
fn clean_title(raw: &str) -> String {
    let mut out: String = raw.chars().map(|c| if c.is_control() { ' ' } else { c }).take(300).collect();
    if raw.chars().count() > 300 {
        out.push('…');
    }
    out
}

fn text_of(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

pub(crate) fn summarize(p: &Value, public_url: Option<&str>) -> Summary {
    let text = text_of;
    let project = text(&p["project"]["slug"]).unwrap_or_default();
    let short_id = p["issue"]["short_id"].as_i64().unwrap_or(0);
    let recovered = p["recovered"].as_bool().unwrap_or(false);
    let test = p["trigger"].as_str() == Some("test");
    // Project slugs are `[a-z0-9-]`, so the path needs no escaping. A test message links to the rules.
    let flood = p["trigger"].as_str() == Some("flood");
    let monitoring = p["trigger"].as_str() == Some("monitoring_unproven");
    let digest = p["trigger"].as_str() == Some("digest");
    let page = if digest {
        "issues".to_string()
    } else if test {
        "alerts".to_string()
    } else if monitoring || flood {
        // Data intake shows both what the flood caps held and each release's monitoring check.
        "intake".to_string()
    } else {
        format!("issues/{short_id}")
    };
    let url = public_url.map(|b| b.trim_end_matches('/')).filter(|b| !b.is_empty() && !project.is_empty()).map(|b| format!("{b}/p/{project}/{page}"));
    if test {
        let rule = text(&p["rule"]["name"]).unwrap_or_default();
        return Summary {
            label: "Test message",
            recovered: false,
            test: true,
            flood: false,
            monitoring: false,
            digest: false,
            project,
            short_id: 0,
            title: clean_title(&format!("Alert rule \"{rule}\" can reach this channel. No issue is affected.")),
            level: "info".into(),
            count: 0,
            release: None,
            environment: None,
            url,
        };
    }
    if monitoring {
        let text = p["text"].as_str().unwrap_or("Monitoring not proven");
        let after_slug = text.split_once(&format!("in {project}: ")).map_or(text, |(_, rest)| rest);
        return Summary {
            label: "Monitoring not proven",
            recovered: false,
            test: false,
            flood: false,
            monitoring: true,
            digest: false,
            short_id: 0,
            title: clean_title(after_slug),
            project,
            level: "warning".into(),
            count: 0,
            release: text_of(&p["monitoring"]["release"]),
            environment: text_of(&p["environment"]),
            url,
        };
    }
    if digest {
        // The stored text: how many alerts, of which rule, why they were held, per trigger.
        return Summary {
            label: "Alert digest",
            recovered: false,
            test: false,
            flood: false,
            monitoring: false,
            digest: true,
            short_id: 0,
            title: clean_title(p["text"].as_str().unwrap_or("Alerts held for this rule")),
            project,
            level: "info".into(),
            count: p["digest"]["count"].as_i64().unwrap_or(0),
            release: None,
            environment: None,
            url,
        };
    }
    if flood {
        // The stored text: which cap, its value, until when; the subject that tripped it.
        let text = p["text"].as_str().unwrap_or("Flood cap reached");
        let after_slug = text.split_once(&format!("in {project}: ")).map_or(text, |(_, rest)| rest);
        return Summary {
            label: "Flood cap reached",
            recovered: false,
            test: false,
            flood: true,
            monitoring: false,
            digest: false,
            short_id: 0,
            title: clean_title(after_slug),
            project,
            level: "warning".into(),
            count: 0,
            release: None,
            environment: None,
            url,
        };
    }
    Summary {
        label: match p["trigger"].as_str() {
            Some("regression") => "Regression",
            // The title still names the incident that ended; the label says it is over.
            Some("monitor") if recovered => "Monitor recovered",
            Some("monitor") => "Monitor alert",
            Some("dependency") if recovered => "Dependency recovered",
            Some("dependency") => "Dependency alert",
            Some("priority") => "Urgent issue",
            _ => "New issue",
        },
        recovered,
        test: false,
        flood: false,
        monitoring: false,
        digest: false,
        project,
        short_id,
        title: clean_title(p["issue"]["title"].as_str().unwrap_or("(untitled)")),
        level: text(&p["issue"]["level"]).unwrap_or_else(|| "error".into()),
        count: p["issue"]["occurrence_count"].as_i64().unwrap_or(1),
        release: text(&p["issue"]["last_release"]),
        environment: text(&p["environment"]),
        url,
    }
}

impl Summary {
    /// `#12 TypeError: …`; a test message has no issue number.
    fn heading(&self) -> String {
        if self.test || self.flood || self.monitoring || self.digest { self.title.clone() } else { format!("#{} {}", self.short_id, self.title) }
    }
}

/// Slack treats `&`, `<` and `>` as control characters in every text field.
fn slack_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Compact Block Kit message. `text` is the notification/fallback line Slack requires.
pub(crate) fn slack_message(s: &Summary) -> Value {
    let title = slack_escape(&s.heading());
    let headline = match &s.url {
        Some(url) => format!("*<{url}|{title}>*"),
        None => format!("*{title}*"),
    };
    let mut facts = if s.test {
        vec!["sent from the dashboard to check the channel".to_string()]
    } else if s.monitoring {
        vec!["errors are still stored".to_string(), "one message per release and app".to_string()]
    } else if s.flood {
        vec!["events are still stored".to_string(), "one such message per hour".to_string()]
    } else if s.digest {
        vec!["one message per digest window or quiet period".to_string(), "the issues list has each one".to_string()]
    } else {
        vec![format!("level `{}`", slack_escape(&s.level)), format!("{} event{}", s.count, if s.count == 1 { "" } else { "s" })]
    };
    if s.recovered {
        facts.insert(
            0,
            if s.label.starts_with("Dependency") { "back below the rule's thresholds, incident resolved" } else { "checked in ok, incident resolved" }.into(),
        );
    }
    // A backtick inside the value would end the code span early.
    if let Some(r) = &s.release {
        facts.push(format!("release `{}`", slack_escape(&r.replace('`', "'"))));
    }
    if let Some(e) = &s.environment {
        facts.push(format!("env `{}`", slack_escape(&e.replace('`', "'"))));
    }
    serde_json::json!({
        "text": format!("{} in {}: {}", s.label, slack_escape(&s.project), title),
        "blocks": [
            { "type": "section", "text": { "type": "mrkdwn", "text": format!("{} in *{}*\n{}", s.label, slack_escape(&s.project), headline) } },
            { "type": "context", "elements": [ { "type": "mrkdwn", "text": facts.join("  ·  ") } ] }
        ]
    })
}

/// Plain-text mail: `(subject, body)`.
pub(crate) fn email_message(s: &Summary) -> (String, String) {
    let subject: String = format!("[Argus] {} in {}: {}", s.label, s.project, s.heading()).chars().take(200).collect();
    let mut body = format!("{} in project {}\n\n{}\n\n", s.label, s.project, s.heading());
    if s.test {
        if let Some(url) = &s.url {
            body.push_str(&format!("{url}\n\n"));
        }
        body.push_str("Sent by an Argus alert rule on request, to check that messages arrive.\n");
        return (subject, body);
    }
    if s.monitoring {
        if let Some(url) = &s.url {
            body.push_str(&format!("{url}\n\n"));
        }
        body.push_str("Sent once per release and app by Argus when a release has been live with traffic but its monitoring check is not proven. GET …/releases/<release>/monitoring lists each part and what to do.\n");
        return (subject, body);
    }
    if s.digest {
        if let Some(url) = &s.url {
            body.push_str(&format!("{url}\n\n"));
        }
        body.push_str("Sent by an Argus alert rule with a digest window or quiet hours: the alerts it held are counted in this one message. The rule's delivery settings are on the Alerts page.\n");
        return (subject, body);
    }
    if s.flood {
        if let Some(url) = &s.url {
            body.push_str(&format!("{url}\n\n"));
        }
        body.push_str("Sent once per hour by Argus when a flood cap of the project holds new issues or alerts back. The events are stored; the caps are in the project's ingest settings.\n");
        return (subject, body);
    }
    if s.recovered {
        body.push_str(if s.label.starts_with("Dependency") {
            "The dependency is back below the rule's thresholds; the incident above is resolved.\n\n"
        } else {
            "The job checked in ok again; the incident above is resolved.\n\n"
        });
    }
    body.push_str(&format!("Level:   {}\nEvents:  {}\n", s.level, s.count));
    if let Some(r) = &s.release {
        body.push_str(&format!("Release: {r}\n"));
    }
    if let Some(e) = &s.environment {
        body.push_str(&format!("Env:     {e}\n"));
    }
    if let Some(url) = &s.url {
        body.push_str(&format!("\n{url}\n"));
    }
    body.push_str("\nSent by an Argus alert rule. The title is data captured from the application.\n");
    (subject, body)
}

// ---------------------------------------------------------------------------------------------
// Channels
// ---------------------------------------------------------------------------------------------

/// Resolves a tenant-supplied URL and returns a client pinned to the address that passed the
/// public-address check. Shared by the generic webhook and Slack.
async fn checked_client(worker: &Worker, raw: &str) -> anyhow::Result<(reqwest::Client, reqwest::Url)> {
    let url = reqwest::Url::parse(raw).context("stored webhook url does not parse")?;
    let allow_private = worker.config.allow_private_webhook_targets;
    if url.scheme() != "https" && !(allow_private && url.scheme() == "http") {
        bail!("webhook url must be https");
    }
    let host = url.host_str().ok_or_else(|| anyhow!("webhook url has no host"))?.to_string();
    let addrs = target_addrs(&url).await?;
    let Some(addr) = addrs.iter().find(|a| allow_private || is_public(a.ip())).copied() else {
        bail!("webhook host resolves only to non-public addresses; refusing to connect");
    };
    if !allow_private && addrs.iter().any(|a| !is_public(a.ip())) {
        // Mixed public/private answers are the signature of a rebinding attempt.
        bail!("webhook host resolves to a non-public address; refusing to connect");
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        // A proxy from the environment (HTTPS_PROXY) would resolve the host itself, after the
        // check: the pinned address would not be the one connected to.
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .resolve(&host, addr)
        .user_agent(concat!("argus-alerts/", env!("CARGO_PKG_VERSION")))
        .build()?;
    Ok((client, url))
}

/// The addresses a webhook URL connects to. An IP literal is its own address (the URL parser has
/// already turned decimal, octal and hex IPv4 forms into dotted quads); a name is resolved.
async fn target_addrs(url: &reqwest::Url) -> anyhow::Result<Vec<std::net::SocketAddr>> {
    let port = url.port_or_known_default().unwrap_or(443);
    let host = url.host_str().ok_or_else(|| anyhow!("webhook url has no host"))?;
    // IPv6 literals come bracketed; a resolver would not take them as an address.
    if let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() {
        return Ok(vec![(ip, port).into()]);
    }
    Ok(tokio::net::lookup_host((host, port)).await.context("webhook host does not resolve")?.collect())
}

fn http_outcome(res: Result<reqwest::Response, reqwest::Error>) -> Attempt {
    match res {
        Ok(r) if r.status().is_success() => Attempt::Sent(r.status().as_u16()),
        Ok(r) => Attempt::Failed { status: Some(r.status().as_u16()), error: format!("receiver answered HTTP {}", r.status().as_u16()) },
        // The error text of a transport failure can contain the URL (which embeds tokens).
        Err(e) => Attempt::Failed { status: None, error: if e.is_timeout() { "timeout".into() } else { "connection failed".into() } },
    }
}

async fn post_webhook(worker: &Worker, delivery_id: Uuid, d: &alerts::Delivery) -> anyhow::Result<Attempt> {
    let (client, url) = checked_client(worker, d.webhook_url.as_deref().ok_or_else(|| anyhow!("webhook rule without url"))?).await?;
    let secret = d.signing_secret.as_deref().ok_or_else(|| anyhow!("webhook rule without signing secret"))?;
    let body = serde_json::to_vec(&d.payload)?;
    let timestamp = chrono::Utc::now().timestamp().to_string();
    let mut signed = timestamp.clone().into_bytes();
    signed.push(b'.');
    signed.extend_from_slice(&body);
    let signature = argus_hex(&hmac_sha256(secret.as_bytes(), &signed));

    let res = client
        .post(url)
        .header("content-type", "application/json")
        .header("x-argus-delivery", delivery_id.to_string())
        .header("x-argus-timestamp", &timestamp)
        .header("x-argus-signature", format!("sha256={signature}"))
        .body(body)
        .send()
        .await;
    Ok(http_outcome(res))
}

/// Slack incoming webhooks authenticate by the URL itself, so there is nothing to sign.
async fn post_slack(worker: &Worker, d: &alerts::Delivery) -> anyhow::Result<Attempt> {
    let (client, url) = checked_client(worker, d.webhook_url.as_deref().ok_or_else(|| anyhow!("slack rule without url"))?).await?;
    let message = slack_message(&summarize(&d.payload, worker.config.public_url.as_deref()));
    Ok(http_outcome(client.post(url).json(&message).send().await))
}

async fn send_email(worker: &Worker, delivery_id: Uuid, d: &alerts::Delivery) -> Attempt {
    let Some(smtp) = &worker.config.smtp else {
        return Attempt::Failed { status: None, error: "smtp is not configured on this worker".into() };
    };
    let (subject, body) = email_message(&summarize(&d.payload, worker.config.public_url.as_deref()));
    let mail = crate::email::Mail { to: &d.email_to, subject: &subject, body: &body, message_id: format!("<{delivery_id}@argus>") };
    match crate::email::send(smtp, &mail).await {
        Ok(code) => Attempt::Sent(code),
        Err((status, error)) => Attempt::Failed { status, error },
    }
}

fn argus_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) async fn deliver(worker: &Worker, job: &Job) -> anyhow::Result<bool> {
    let p: Payload = serde_json::from_value(job.payload.clone()).context("deliver_alert payload")?;
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    let delivery = alerts::load_delivery(&mut tx, p.delivery_id).await?;
    tx.commit().await?;
    // Rule deleted/disabled or already delivered: nothing to do.
    let Some(delivery) = delivery.filter(|d| d.state != "sent" && d.state != "dead") else {
        let tx = worker.db.tenant_tx(job.tenant_id).await?;
        return crate::process::finish(tx, worker, job).await;
    };

    let attempt = match delivery.channel.as_str() {
        "slack" => post_slack(worker, &delivery).await,
        "email" => Ok(send_email(worker, p.delivery_id, &delivery).await),
        _ => post_webhook(worker, p.delivery_id, &delivery).await,
    };
    let attempt = match attempt {
        Ok(a) => a,
        Err(e) => Attempt::Failed { status: None, error: format!("{e:#}") },
    };
    let mut tx = worker.db.tenant_tx(job.tenant_id).await?;
    match attempt {
        Attempt::Sent(status) => {
            alerts::record_attempt(&mut tx, p.delivery_id, "sent", Some(i32::from(status)), None).await?;
            crate::process::finish(tx, worker, job).await
        }
        Attempt::Failed { status, error } => {
            let last = job.attempts >= job.max_attempts;
            alerts::record_attempt(&mut tx, p.delivery_id, if last { "dead" } else { "retry" }, status.map(i32::from), Some(&error)).await?;
            if last {
                // Terminal: visible as `dead` on the delivery; the job itself is done.
                return crate::process::finish(tx, worker, job).await;
            }
            tx.commit().await?;
            Err(anyhow!("alert delivery failed: {error}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_rfc4231_vector() {
        // RFC 4231 test case 2.
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(argus_hex(&mac), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    fn payload(title: &str) -> Value {
        serde_json::json!({
            "type": "argus.alert", "version": 1, "trigger": "new_issue", "environment": "production",
            "project": { "id": "p", "slug": "shop" },
            "issue": { "id": "i", "short_id": 12, "title": title, "level": "fatal", "occurrence_count": 3, "last_release": "shop@1.4.0" }
        })
    }

    #[test]
    fn slack_message_is_compact_linked_and_escaped() {
        let m = slack_message(&summarize(&payload("TypeError: <b>x</b> & y"), Some("https://argus.example.com/")));
        assert_eq!(m["text"], "New issue in shop: #12 TypeError: &lt;b&gt;x&lt;/b&gt; &amp; y");
        let section = m["blocks"][0]["text"]["text"].as_str().unwrap();
        assert_eq!(section, "New issue in *shop*\n*<https://argus.example.com/p/shop/issues/12|#12 TypeError: &lt;b&gt;x&lt;/b&gt; &amp; y>*");
        let facts = m["blocks"][1]["elements"][0]["text"].as_str().unwrap();
        assert_eq!(facts, "level `fatal`  ·  3 events  ·  release `shop@1.4.0`  ·  env `production`");
        assert_eq!(m["blocks"].as_array().unwrap().len(), 2);

        // Without a public URL there is no link, and optional facts are simply left out.
        let mut p = payload("boom");
        p["trigger"] = "regression".into();
        p["issue"]["occurrence_count"] = 1.into();
        p["issue"]["last_release"] = Value::Null;
        p["environment"] = Value::Null;
        let m = slack_message(&summarize(&p, None));
        assert_eq!(m["blocks"][0]["text"]["text"], "Regression in *shop*\n*#12 boom*");
        assert_eq!(m["blocks"][1]["elements"][0]["text"], "level `fatal`  ·  1 event");
    }

    #[test]
    fn a_test_message_names_the_rule_links_the_rules_page_and_claims_no_issue() {
        let p = serde_json::json!({ "type": "argus.alert", "version": 1, "trigger": "test", "test": true,
            "rule": { "id": "r", "name": "Team <hook>" }, "project": { "id": "p", "slug": "shop" }, "issue": null, "environment": null });
        let m = slack_message(&summarize(&p, Some("https://argus.example.com")));
        assert_eq!(m["text"], "Test message in shop: Alert rule \"Team &lt;hook&gt;\" can reach this channel. No issue is affected.");
        assert_eq!(
            m["blocks"][0]["text"]["text"],
            "Test message in *shop*\n*<https://argus.example.com/p/shop/alerts|Alert rule \"Team &lt;hook&gt;\" can reach this channel. No issue is affected.>*"
        );
        assert_eq!(m["blocks"][1]["elements"][0]["text"], "sent from the dashboard to check the channel");
        let (subject, body) = email_message(&summarize(&p, Some("https://argus.example.com")));
        assert_eq!(subject, "[Argus] Test message in shop: Alert rule \"Team <hook>\" can reach this channel. No issue is affected.");
        assert!(body.contains("https://argus.example.com/p/shop/alerts") && !body.contains('#') && !body.contains("Events:"), "{body}");
    }

    #[test]
    fn a_monitor_recovery_reads_as_recovered_in_slack_and_mail() {
        let mut p = payload("Monitor nightly-report: missed check-in");
        p["trigger"] = "monitor".into();
        let alert = slack_message(&summarize(&p, None));
        assert_eq!(alert["text"], "Monitor alert in shop: #12 Monitor nightly-report: missed check-in");
        assert!(!alert["blocks"][1]["elements"][0]["text"].as_str().unwrap().contains("resolved"));

        p["recovered"] = true.into();
        let s = summarize(&p, Some("https://argus.example.com"));
        let m = slack_message(&s);
        assert_eq!(m["text"], "Monitor recovered in shop: #12 Monitor nightly-report: missed check-in");
        assert!(m["blocks"][0]["text"]["text"].as_str().unwrap().starts_with("Monitor recovered in *shop*\n"));
        assert!(m["blocks"][1]["elements"][0]["text"].as_str().unwrap().starts_with("checked in ok, incident resolved  ·  level `fatal`"));
        let (subject, body) = email_message(&s);
        assert_eq!(subject, "[Argus] Monitor recovered in shop: #12 Monitor nightly-report: missed check-in");
        assert!(body.starts_with("Monitor recovered in project shop\n"), "{body}");
        assert!(body.lines().any(|l| l == "The job checked in ok again; the incident above is resolved."), "{body}");

        // The flag means nothing on other triggers.
        p["trigger"] = "regression".into();
        assert_eq!(slack_message(&summarize(&p, None))["text"], "Regression in shop: #12 Monitor nightly-report: missed check-in");
    }

    #[test]
    fn email_message_carries_the_summary_and_a_bounded_single_line_subject() {
        let (subject, body) = email_message(&summarize(&payload("Error: boom"), Some("https://argus.example.com")));
        assert_eq!(subject, "[Argus] New issue in shop: #12 Error: boom");
        for line in ["Level:   fatal", "Events:  3", "Release: shop@1.4.0", "Env:     production", "https://argus.example.com/p/shop/issues/12"] {
            assert!(body.lines().any(|l| l == line), "missing {line:?} in\n{body}");
        }
        let hostile = format!("x\r\nBcc: evil@example.com{}", "y".repeat(1000));
        let (subject, _) = email_message(&summarize(&payload(&hostile), None));
        assert!(!subject.contains(['\r', '\n']) && subject.chars().count() <= 200);
    }

    /// Encodings of loopback and metadata addresses in a URL reach the address check as the
    /// address they mean, and an IPv6 literal is checked as itself (not "does not resolve").
    #[tokio::test]
    async fn encoded_ip_literals_are_checked_as_the_address_they_name() {
        for raw in [
            "https://2130706433/hook",
            "https://0x7f.0.0.1/hook",
            "https://017700000001/hook",
            "https://127.1/hook",
            "https://0251.0376.0251.0376/hook",
            "https://[::1]/hook",
            "https://[::ffff:169.254.169.254]/hook",
            "https://[64:ff9b::a9fe:a9fe]/hook",
            "https://[fe80::1]:8443/hook",
        ] {
            let url = reqwest::Url::parse(raw).unwrap();
            let addrs = super::target_addrs(&url).await.unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert!(!addrs.is_empty() && addrs.iter().all(|a| !is_public(a.ip())), "{raw} → {addrs:?}");
        }
        let url = reqwest::Url::parse("https://[2606:4700:4700::1111]/hook").unwrap();
        assert!(super::target_addrs(&url).await.unwrap().iter().all(|a| is_public(a.ip())));
    }

    #[test]
    fn private_and_special_addresses_are_refused() {
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "::ffff:169.254.169.254",
            "255.255.255.255",
            // Forms that embed or translate to an IPv4 address, and leftovers (G17).
            "64:ff9b::a00:1",
            "64:ff9b::7f00:1",
            "64:ff9b:1::a9fe:a9fe",
            "::127.0.0.1",
            "::a9fe:a9fe",
            "2002:a00:1::1",
            "2002:7f00:1::",
            "2002:a9fe:a9fe::1",
            "fec0::1",
            "2001::a9fe:a9fe",
            "100::1",
            "192.0.0.170",
            "192.88.99.1",
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad} must not be reachable from alert webhooks");
        }
        for ok in ["1.1.1.1", "140.82.112.3", "2606:4700:4700::1111", "2002:808:808::1", "2a00:1450:4001::200e"] {
            assert!(is_public(ok.parse().unwrap()), "{ok}");
        }
    }
}

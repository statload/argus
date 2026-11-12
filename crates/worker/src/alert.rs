//! Webhook delivery for alerts (RFC §19).
//!
//! * Free-form URLs are an SSRF vector: the host is resolved, every resolved address must be
//!   public, and the connection is pinned to the address that was checked (no DNS rebinding).
//!   Redirects are not followed.
//! * Delivery is at-least-once: a timeout after the receiver accepted leads to a second POST.
//!   Receivers dedupe on the `X-Argus-Delivery` id.
//! * The body is signed with HMAC-SHA256 over `"{timestamp}.{body}"`.

use anyhow::{Context, anyhow, bail};
use argus_storage_postgres::alerts;
use argus_storage_postgres::jobs::Job;
use serde::Deserialize;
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
                || o[0] >= 240)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let s = v6.segments();
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link local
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

async fn post(worker: &Worker, delivery_id: Uuid, d: &alerts::Delivery) -> anyhow::Result<Attempt> {
    let url = reqwest::Url::parse(&d.webhook_url).context("stored webhook url does not parse")?;
    let allow_private = worker.config.allow_private_webhook_targets;
    if url.scheme() != "https" && !(allow_private && url.scheme() == "http") {
        bail!("webhook url must be https");
    }
    let host = url.host_str().ok_or_else(|| anyhow!("webhook url has no host"))?.to_string();
    let port = url.port_or_known_default().unwrap_or(443);
    let addrs: Vec<_> = tokio::net::lookup_host((host.as_str(), port)).await.context("webhook host does not resolve")?.collect();
    let Some(addr) = addrs.iter().find(|a| allow_private || is_public(a.ip())).copied() else {
        bail!("webhook host resolves only to non-public addresses; refusing to connect");
    };
    if !allow_private && addrs.iter().any(|a| !is_public(a.ip())) {
        // Mixed public/private answers are the signature of a rebinding attempt.
        bail!("webhook host resolves to a non-public address; refusing to connect");
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .resolve(&host, addr)
        .user_agent(concat!("argus-alerts/", env!("CARGO_PKG_VERSION")))
        .build()?;

    let body = serde_json::to_vec(&d.payload)?;
    let timestamp = chrono::Utc::now().timestamp().to_string();
    let mut signed = timestamp.clone().into_bytes();
    signed.push(b'.');
    signed.extend_from_slice(&body);
    let signature = argus_hex(&hmac_sha256(d.signing_secret.as_bytes(), &signed));

    let res = client
        .post(url)
        .header("content-type", "application/json")
        .header("x-argus-delivery", delivery_id.to_string())
        .header("x-argus-timestamp", &timestamp)
        .header("x-argus-signature", format!("sha256={signature}"))
        .body(body)
        .send()
        .await;
    Ok(match res {
        Ok(r) if r.status().is_success() => Attempt::Sent(r.status().as_u16()),
        Ok(r) => Attempt::Failed { status: Some(r.status().as_u16()), error: format!("receiver answered HTTP {}", r.status().as_u16()) },
        // The error text of a transport failure can contain the URL (which embeds tokens).
        Err(e) => Attempt::Failed { status: None, error: if e.is_timeout() { "timeout".into() } else { "connection failed".into() } },
    })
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

    let attempt = match post(worker, p.delivery_id, &delivery).await {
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
        ] {
            assert!(!is_public(bad.parse().unwrap()), "{bad} must not be reachable from alert webhooks");
        }
        for ok in ["1.1.1.1", "140.82.112.3", "2606:4700:4700::1111"] {
            assert!(is_public(ok.parse().unwrap()), "{ok}");
        }
    }
}

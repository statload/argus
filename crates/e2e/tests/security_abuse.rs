//! G17 — what a public ingest key lifted from an app bundle can do, with the default server
//! settings. The limits that hold are asserted as numbers; what an attacker can still multiply is
//! measured and pinned, so that a future cap shows up here as a deliberate change.

use argus_e2e::{Harness, now_iso, webhook_receiver};
use serde_json::{Value, json};
use uuid::Uuid;

fn error(fingerprint: &str) -> Value {
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "fingerprint": [fingerprint],
            "exception": { "handled": true, "values": [{ "type": "E", "message": "m" }] } })
}

async fn post(h: &Harness, body: Vec<u8>, gzip: bool) -> u16 {
    let mut req = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).header("content-type", "application/json");
    if gzip {
        req = req.header("content-encoding", "gzip");
    }
    req.body(body).send().await.unwrap().status().as_u16()
}

#[tokio::test]
async fn request_size_decompression_and_batch_limits_hold() {
    let h = Harness::start().await;
    // 1 MiB on the wire.
    let big = vec![b' '; 1024 * 1024 + 1];
    assert_eq!(post(&h, big, false).await, 413);
    // A gzip bomb: 1 MiB of zeros compresses to ~1 KiB; 6 MiB inflates past the 5 MiB limit.
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    std::io::Write::write_all(&mut enc, &vec![b' '; 6 * 1024 * 1024]).unwrap();
    let bomb = enc.finish().unwrap();
    assert!(bomb.len() < 64 * 1024, "{}", bomb.len());
    assert_eq!(post(&h, bomb, true).await, 413);
    // 201 events in one batch.
    let events: Vec<Value> = (0..201).map(|i| error(&format!("f{i}"))).collect();
    let (status, _) = h.ingest_as(&h.a.ingest_key, events, json!({})).await;
    assert_eq!(status, 413);
}

#[tokio::test]
async fn the_per_project_rate_limit_answers_429_after_the_burst() {
    let h = Harness::start().await;
    // Default: 2000 events burst, 200 / s sustained, per project and server process.
    let mut accepted = 0;
    let mut throttled = false;
    for round in 0..12 {
        let events: Vec<Value> = (0..200).map(|i| error(&format!("r{round}-{i}"))).collect();
        let (status, _) = h.ingest_as(&h.a.ingest_key, events, json!({})).await;
        match status {
            200 => accepted += 200,
            429 => {
                throttled = true;
                break;
            }
            other => panic!("unexpected {other}"),
        }
    }
    assert!(throttled, "no 429 after {accepted} events");
    assert!((1800..=2200).contains(&accepted), "burst let {accepted} events through");
}

/// `x-argus-probe` (the doctor's credential probe) only keeps a refusal out of the project's
/// diagnosis: it buys no exemption from the rate limit, and accepted events are stored as usual.
#[tokio::test]
async fn the_probe_header_does_not_lift_the_rate_limit() {
    let h = Harness::start().await;
    let mut accepted = 0;
    let mut throttled = false;
    for round in 0..12 {
        let events: Vec<Value> = (0..200).map(|i| error(&format!("p{round}-{i}"))).collect();
        let batch = json!({ "schema_version": 1, "batch_id": Uuid::now_v7(), "events": events });
        let res = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).header("x-argus-probe", "1").json(&batch).send().await.unwrap();
        match res.status().as_u16() {
            200 => accepted += 200,
            429 => {
                throttled = true;
                break;
            }
            other => panic!("unexpected {other}"),
        }
    }
    assert!(throttled && (1800..=2200).contains(&accepted), "probe requests passed {accepted} events, throttled: {throttled}");
}

/// Amplification a public key could cause: every distinct fingerprint was a new issue and every
/// new issue one alert delivery per matching rule (300 events → 300 issues → 300 deliveries,
/// measured before ADR 0034). The flood caps now stop it at the project's caps of the hour; the
/// events over them are stored. Pinned as measured: a change of the defaults shows up here.
#[tokio::test]
async fn distinct_fingerprints_from_a_public_key_stop_at_the_flood_caps() {
    let h = Harness::start().await;
    let (url, _seen) = webhook_receiver(200).await;
    let res = h
        .http
        .post(h.url("/api/v1/projects/app/alert-rules"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "name": "new", "trigger": "new_issue", "channel": "webhook", "webhook_url": url }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    for round in 0..2 {
        let events: Vec<Value> = (0..150).map(|i| error(&format!("abuse-{round}-{i}"))).collect();
        let (status, body) = h.ingest_as(&h.a.ingest_key, events, json!({})).await;
        assert_eq!(status, 200, "{body}");
    }
    while h.drain().await != Default::default() {}
    let issues = h.count("SELECT count(*) FROM issues").await;
    let deliveries = h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'new_issue'").await;
    let floods = h.count("SELECT count(*) FROM alert_deliveries WHERE trigger = 'flood'").await;
    let stored = h.count("SELECT count(*) FROM error_events").await;
    println!(
        "G17 measurement: 300 events with distinct fingerprints -> {issues} issues, {deliveries} new-issue deliveries, {floods} flood alert, {stored} errors stored"
    );
    assert_eq!((issues, deliveries, floods, stored), (200, 100, 1, 300), "flood cap defaults changed: update this measurement and docs/security.md");
}

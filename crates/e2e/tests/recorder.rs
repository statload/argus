//! The SDK flight recorder as the server sees it (P3 F7, docs/adr/0015, wire-v1 §3.1 / §9.1):
//! the entries an error flushed are ordinary events tagged with their record class, and the error
//! carries the recorder's own account of what it held and what it had evicted.

use argus_e2e::{Harness, now_iso};
use serde_json::{Value, json};
use uuid::Uuid;

fn entry(session: Uuid, kind: &str, name: &str, class: &str, seq: i64, ms_before: i64) -> Value {
    let at = (chrono::Utc::now() - chrono::Duration::milliseconds(ms_before)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "occurred_at": at, "session_id": session, "sequence": seq,
            "attributes": { "argus_recorder": class, "note": "typed ali@example.com" } })
}

#[tokio::test]
async fn an_errors_timeline_holds_the_recorder_entries_and_the_error_says_what_was_kept() {
    let h = Harness::start().await;
    let session = Uuid::now_v7();
    let error_id = Uuid::now_v7();
    let recorder = json!({ "window_ms": 41200, "scope": "process", "classes": {
        "state": { "count": 1, "bytes": 340, "evicted": 0 },
        "network": { "count": 2, "bytes": 900, "evicted": 340 },
        "breadcrumb": { "count": 1, "bytes": 410, "evicted": 0 } } });
    let started = (chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut events = vec![
        json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": started, "session_id": session, "sequence": 1 }),
        entry(session, "lifecycle", "network.offline", "state", 2, 4000),
        entry(session, "network", "http.client", "network", 3, 3000),
        entry(session, "network", "http.client", "network", 4, 2000),
        entry(session, "domain", "cart.opened", "breadcrumb", 5, 1000),
    ];
    events.push(json!({ "event_id": error_id, "kind": "error", "occurred_at": now_iso(), "session_id": session, "sequence": 6,
                        "recorder": recorder, "flags": { "checkout_v2": "on" },
                        "exception": { "handled": false, "values": [{ "type": "TypeError", "message": "pay is not a function" }] } }));
    let body = h.ingest(events, json!({ "release": "web@1.0.0", "environment": "production", "platform": "web" })).await;
    assert!(body["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"), "{body}");
    h.drain().await;

    let timeline = h.get(&format!("/sessions/{session}/timeline")).await;
    let rows = timeline["data"]["events"].as_array().unwrap_or_else(|| panic!("{timeline}"));
    // Creation order, the error last; each held entry says which record class it came from.
    let seen: Vec<(String, String)> = rows
        .iter()
        .map(|e| (e["name"].as_str().unwrap_or(e["kind"].as_str().unwrap()).to_string(), e["attributes"]["argus_recorder"].as_str().unwrap_or("-").to_string()))
        .collect();
    let expected = [
        ("session.start", "-"),
        ("network.offline", "state"),
        ("http.client", "network"),
        ("http.client", "network"),
        ("cart.opened", "breadcrumb"),
        ("error", "-"),
    ];
    assert_eq!(seen, expected.map(|(n, c)| (n.to_string(), c.to_string())));
    // Scrubbed like any event.
    assert_eq!(rows[1]["attributes"]["note"], "typed [email]");
    // The error row carries the account: 2 network entries kept, 340 older ones evicted.
    let error = rows.last().unwrap();
    assert_eq!(error["recorder"], recorder);
    assert_eq!(error["recorder"]["classes"]["network"], json!({ "count": 2, "bytes": 900, "evicted": 340 }));
    assert_eq!(error["flags"], json!({ "checkout_v2": "on" }));
    // The same on the event detail, and in the bundle's sample for whoever scores coverage.
    let detail = h.get(&format!("/events/{error_id}")).await;
    assert_eq!((detail["data"]["recorder"].clone(), detail["data"]["flags"].clone()), (recorder.clone(), json!({ "checkout_v2": "on" })));
    let issue = h.get("/issues?q=TypeError").await["data"][0]["id"].as_str().unwrap().to_string();
    let bundle = h.get(&format!("/issues/{issue}/bundle")).await;
    assert_eq!(bundle["data"]["samples"][0]["recorder"]["classes"]["network"]["evicted"], 340);
    let before: Vec<&str> =
        bundle["data"]["timeline_before_error"].as_array().unwrap().iter().filter_map(|e| e["attributes"]["argus_recorder"].as_str()).collect();
    assert_eq!(before, ["state", "network", "network", "breadcrumb"]);

    // Coverage (F8) reads the account instead of assuming a ring size: what was kept, what was
    // evicted, per class — and that every entry the SDK says it sent is stored.
    let coverage = h.get(&format!("/events/{error_id}/coverage")).await;
    let dims = &coverage["data"]["dimensions"];
    let codes =
        |dimension: &str| -> Vec<String> { dims[dimension]["gaps"].as_array().unwrap().iter().map(|g| g["code"].as_str().unwrap().to_string()).collect() };
    let message = |dimension: &str, code: &str| -> String {
        dims[dimension]["gaps"].as_array().unwrap().iter().find(|g| g["code"] == code).unwrap_or_else(|| panic!("{code}: {coverage}"))["message"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!((dims["timeline_window"]["status"].as_str(), codes("timeline_window")), (Some("partial"), vec!["recorder_evicted".to_string()]));
    let evicted = message("timeline_window", "recorder_evicted");
    assert!(
        evicted.contains("evicted 340 older entries")
            && evicted.contains("network: 2 kept, 340 evicted")
            && evicted.contains("starts 41200 ms before the failure"),
        "{evicted}"
    );
    assert_eq!(dims["timeline_window"]["evidence"]["recorder"]["classes"]["network"], json!({ "kept": 2, "evicted": 340 }));
    assert_eq!(dims["timeline_window"]["evidence"]["ring_size_default"], Value::Null, "no default is assumed when the SDK gave its own account");
    assert!(
        codes("telemetry_loss").contains(&"recorder_evicted_telemetry".to_string())
            && !codes("telemetry_loss").contains(&"recorder_entries_not_stored".to_string())
    );
    assert_eq!(dims["telemetry_loss"]["evidence"]["sdk"]["recorder"]["stored"], json!({ "breadcrumb": 1, "network": 2, "state": 1 }));

    // The reproduction recipe (F9) names the flags in effect and the network change the state mark recorded.
    let recipe = h.get(&format!("/sessions/{session}/repro")).await;
    let env = &recipe["data"]["environment"];
    assert_eq!(
        env["feature_flags"],
        json!({ "status": "captured", "flags": [{ "flag": "checkout_v2", "variant": "on" }], "note": env["feature_flags"]["note"] })
    );
    assert_eq!(
        (env["network_changes"]["status"].as_str(), env["network_changes"]["changes"][0]["state"].as_str()),
        (Some("captured"), Some("network.offline"))
    );
}

#[tokio::test]
async fn coverage_says_when_recorder_entries_the_sdk_sent_are_not_stored_and_when_a_crash_recovered_them() {
    let h = Harness::start().await;
    let (session, crashed) = (Uuid::now_v7(), Uuid::now_v7());
    let (error_id, crash_id) = (Uuid::now_v7(), Uuid::now_v7());
    let started = (chrono::Utc::now() - chrono::Duration::seconds(5)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let start =
        |s: Uuid| json!({ "event_id": Uuid::now_v7(), "kind": "session", "name": "session.start", "occurred_at": started, "session_id": s, "sequence": 1 });
    h.ingest(
        vec![
            // The SDK says it sent 5 network entries with the error; only 2 arrived.
            start(session),
            entry(session, "network", "http.client", "network", 2, 3000),
            entry(session, "network", "http.client", "network", 3, 2000),
            json!({ "event_id": error_id, "kind": "error", "occurred_at": now_iso(), "session_id": session, "sequence": 9,
                    "recorder": { "window_ms": 4000, "scope": "process", "classes": { "network": { "count": 5, "bytes": 2000, "evicted": 0 } } },
                    "exception": { "values": [{ "type": "Error", "message": "short" }] } }),
            // A native crash whose context the next launch read back from the device.
            start(crashed),
            entry(crashed, "domain", "cart.opened", "breadcrumb", 2, 1500),
            json!({ "event_id": crash_id, "kind": "crash", "occurred_at": now_iso(), "session_id": crashed,
                    "exception": { "values": [{ "type": "SIGSEGV", "message": "segfault" }] },
                    "recorder": { "window_ms": 1500, "scope": "process", "recovered": true, "classes": { "breadcrumb": { "count": 1, "bytes": 300, "evicted": 0 } } } }),
        ],
        json!({ "release": "web@1.0.0", "platform": "web" }),
    )
    .await;
    h.drain().await;
    let gaps = |doc: &Value, dimension: &str| -> Vec<(String, String)> {
        doc["data"]["dimensions"][dimension]["gaps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (g["code"].as_str().unwrap().to_string(), g["message"].as_str().unwrap().to_string()))
            .collect()
    };
    let short = h.get(&format!("/events/{error_id}/coverage")).await;
    let loss = gaps(&short, "telemetry_loss");
    let not_stored = loss.iter().find(|g| g.0 == "recorder_entries_not_stored").unwrap_or_else(|| panic!("{short}"));
    assert!(not_stored.1.contains("network: 2 of 5"), "{}", not_stored.1);
    assert!(short["data"]["score"]["lowered_by"].as_array().unwrap().iter().any(|g| g["code"] == "recorder_entries_not_stored"), "{}", short["data"]["score"]);
    // Nothing was evicted, so the window itself is not bounded by the recorder.
    assert!(gaps(&short, "timeline_window").iter().all(|g| !g.0.starts_with("recorder_")));

    let recovered = h.get(&format!("/events/{crash_id}/coverage")).await;
    let window = gaps(&recovered, "timeline_window");
    let gap = window.iter().find(|g| g.0 == "recorder_recovered").unwrap_or_else(|| panic!("{recovered}"));
    assert!(gap.1.contains("1 recorder entry") && gap.1.contains("last batch interval"), "{}", gap.1);
    assert_eq!(recovered["data"]["dimensions"]["timeline_window"]["evidence"]["recorder"]["recovered"], true);
    assert!(gaps(&recovered, "telemetry_loss").iter().all(|g| !g.0.starts_with("recorder_")));
}

#[tokio::test]
async fn a_recorder_account_is_stored_as_numbers_only_and_a_crash_keeps_its_recovered_context() {
    let h = Harness::start().await;
    let crash_id = Uuid::now_v7();
    let odd_id = Uuid::now_v7();
    let body = h
        .ingest(
            vec![
                // A native crash whose context was read back from the recorder store on the next launch.
                json!({ "event_id": crash_id, "kind": "crash", "occurred_at": now_iso(), "session_id": Uuid::now_v7(),
                        "exception": { "values": [{ "type": "SIGSEGV", "message": "segfault" }] },
                        "flags": { "new_nav": true },
                        "recorder": { "window_ms": 1200, "scope": "process", "recovered": true, "classes": { "breadcrumb": { "count": 3, "bytes": 700, "evicted": 2 } } } }),
                // Free text and unknown fields do not ride along in the account.
                json!({ "event_id": odd_id, "kind": "error", "occurred_at": now_iso(),
                        "exception": { "values": [{ "type": "Error", "message": "odd" }] },
                        "recorder": { "window_ms": "soon", "note": "ali@example.com", "classes": { "network": { "count": 2, "who": "ali@example.com" }, "Not A Class": { "count": 1 } } } }),
                json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "recorder": "everything",
                        "exception": { "values": [{ "type": "Error", "message": "bad" }] } }),
            ],
            json!({ "release": "app@1.0.0", "platform": "ios" }),
        )
        .await;
    let results = body["results"].as_array().unwrap();
    assert_eq!((results[0]["status"].as_str(), results[1]["status"].as_str()), (Some("accepted"), Some("accepted")));
    assert_eq!((results[2]["status"].as_str(), results[2]["detail"].as_str()), (Some("rejected"), Some("recorder must be an object")));
    h.drain().await;
    let crash = h.event(&crash_id.to_string()).await;
    assert_eq!(
        crash["recorder"],
        json!({ "window_ms": 1200, "scope": "process", "recovered": true, "classes": { "breadcrumb": { "count": 3, "bytes": 700, "evicted": 2 } } })
    );
    assert_eq!(crash["flags"], json!({ "new_nav": true }));
    let odd = h.event(&odd_id.to_string()).await;
    assert_eq!(odd["recorder"], json!({ "classes": { "network": { "count": 2, "bytes": 0, "evicted": 0 } } }));
    assert!(!odd["raw"].to_string().contains("ali@example.com"));
}

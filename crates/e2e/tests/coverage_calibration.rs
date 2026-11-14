//! Calibration of the coverage score against cases whose missing evidence is known (P4 G12,
//! docs/adr/0029). The cases are in `fixtures/calibration/coverage-cases.json`: batches recorded
//! from real SDKs, each with what a matrix cell, an SDK code path or a server setting is known to
//! have lost. Every case gets a project of its own (quota and sampling are per project), is
//! ingested and processed for real, and is assessed through `GET …/events/{id}/coverage`.
//!
//! Reported per case and in total:
//! * false high — the evidence is known to be incomplete and the score is `high`;
//! * presented as complete — known incomplete and the answer calls it complete (`limits.known_complete`;
//!   an answer without `limits`, from before this change, presents a `high` as complete);
//! * dimension false complete — the dimension that holds the missing evidence says `complete`.
//!
//! `ARGUS_CALIBRATION_SIDE=before` sends what the SDKs of e49be16 sent (`health.before`), to run
//! this file against the server of that commit; the default is this change's SDKs. With
//! `ARGUS_CALIBRATION_OUT=<file>` the results are written there as JSON.

use argus_e2e::{Harness, Tenant, fixtures};
use argus_server::ServerConfig;
use argus_storage_postgres::sqlx::{self, Connection, PgConnection};
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

const SET: &str = "cal-build-0001";
const RELEASE: &str = "cal@1.0.0";
/// Cases this change does not fix, with why. Anything else that is wrong fails the test.
const KNOWN_REMAINING: &[(&str, &str)] =
    &[("rn-ios-crash-report-destroyed", "KSCrash finds a destroyed report and counts nothing: no SDK can report a loss it does not see")];

fn web_stack() -> Value {
    let frame =
        |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js?v=3", "line": 1, "column": column });
    json!({ "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431), frame("<anonymous>", 549)] })
}

async fn upload_source_maps(h: &Harness, t: &Tenant) {
    let dist = fixtures().join("js/dist");
    let manifest = json!({
        "schema_version": 1, "artifact_set_id": SET, "platform": "web", "release": RELEASE, "git_sha": "784ad52a",
        "files": [{ "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": "", "size": 0 },
                  { "kind": "js_bundle", "name": "/assets/app.min.js", "sha256": "", "size": 0 }]
    });
    let files = [
        ("assets/app.min.js.map", std::fs::read(dist.join("app.min.js.map")).unwrap()),
        ("/assets/app.min.js", std::fs::read(dist.join("app.min.js")).unwrap()),
    ];
    h.upload_set(t, manifest, &files).await;
    h.drain().await;
}

async fn put_settings(h: &Harness, t: &Tenant, body: Value) {
    let res = h.http.put(h.url(&format!("/api/v1/projects/{}/settings/ingest", t.slug))).bearer_auth(&t.admin_key).json(&body).send().await.unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
}

fn iso(at: chrono::DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The case's batches: the recorded events with fresh ids, moved to now, changed as the case says.
fn batches(case: &Value, side: &str) -> Vec<(Vec<Value>, Value)> {
    let base: Value = serde_json::from_slice(&std::fs::read(fixtures().join("wire-compat").join(case["base"].as_str().unwrap())).unwrap()).unwrap();
    let session = case["session"].as_bool().unwrap_or(false).then(Uuid::now_v7);
    let web = case["stack"] == "web_fixture";
    let hours = case["occurred_hours_ago"].as_i64().unwrap_or(0);
    let mut out = Vec::new();
    let mut runtime: Option<Value> = None;
    let mut seq = 0i64;
    for b in base["batches"].as_array().unwrap() {
        let mut defaults = b["defaults"].clone();
        if defaults.is_null() {
            defaults = json!({});
        }
        if web {
            defaults["release"] = json!(RELEASE);
            defaults["artifact_set_id"] = json!(SET);
        }
        runtime = runtime.or_else(|| defaults.get("runtime_id").cloned());
        let mut events = Vec::new();
        for e in b["events"].as_array().unwrap() {
            let mut e = e.clone();
            seq += 1;
            e["event_id"] = json!(Uuid::now_v7());
            e["occurred_at"] = json!(iso(Utc::now() - Duration::hours(hours) - Duration::seconds(40) + Duration::milliseconds(seq * 10)));
            if let Some(s) = session {
                e["session_id"] = json!(s);
            }
            if web {
                e["release"] = json!(RELEASE);
                if e.get("exception").and_then(|x| x["values"][0].get("stack")).is_some() {
                    e["exception"]["values"][0]["stack"] = web_stack();
                }
            }
            if e["kind"] == "health"
                && let Some(h) = case.get("health")
            {
                match &h[side] {
                    Value::Null => continue,
                    dropped => e["attributes"]["dropped"] = dropped.clone(),
                }
            }
            if e["kind"] == "health"
                && let Some(storage) = case["storage"].as_str()
            {
                e["attributes"]["storage"] = json!(storage);
                e["attributes"]["capabilities"]["durable_spool"] = json!(false);
            }
            events.push(e);
        }
        out.push((events, defaults));
    }
    // The errors the scenario lost never reach the server.
    for _ in 0..case["drop_errors"].as_u64().unwrap_or(0) {
        if let Some((events, _)) = out.iter_mut().rev().find(|(ev, _)| ev.iter().any(|e| e["kind"] == "error")) {
            let at = events.iter().rposition(|e| e["kind"] == "error").unwrap();
            events.remove(at);
        }
    }
    let extra = |kind: &str, name: &str, n: u64, at_secs: i64, attributes: Value| -> Vec<Value> {
        (0..n)
            .map(|i| {
                let mut e = json!({ "event_id": Uuid::now_v7(), "kind": kind, "name": name, "attributes": attributes,
                                    "occurred_at": iso(Utc::now() - Duration::hours(hours) - Duration::seconds(at_secs - i as i64)) });
                if let Some(s) = session {
                    e["session_id"] = json!(s);
                }
                if let Some(r) = &runtime {
                    e["runtime_id"] = r.clone();
                }
                e
            })
            .collect()
    };
    let first = &mut out[0].0;
    let mut early = extra("navigation", "navigation", case["navigation_events"].as_u64().unwrap_or(0), 50, json!({ "to": "/home" }));
    early.extend(extra(
        "network",
        "http.client",
        case["network_events"].as_u64().unwrap_or(0),
        45,
        json!({ "method": "GET", "route": "/api/feed", "status_code": 200 }),
    ));
    early.append(first);
    *first = early;
    out
}

#[tokio::test]
async fn the_coverage_score_against_cases_with_known_missing_evidence() {
    let side = std::env::var("ARGUS_CALIBRATION_SIDE").unwrap_or_else(|_| "after".into());
    let h = Harness::start_with(ServerConfig { ingest_rate_per_sec: 1e6, ingest_burst: 1e6, ..Default::default() }).await;
    let set: Value = serde_json::from_slice(&std::fs::read(fixtures().join("calibration/coverage-cases.json")).unwrap()).unwrap();
    let mut rows = Vec::new();
    for (n, case) in set["cases"].as_array().unwrap().iter().enumerate() {
        let id = case["id"].as_str().unwrap();
        let t = Harness::make_tenant(&h.db, id, &format!("cal{n}")).await;
        if case["stack"] == "web_fixture" {
            upload_source_maps(&h, &t).await;
        }
        if let Some(rates) = case.get("sampling_while_received") {
            put_settings(&h, &t, json!({ "sample_rates": rates })).await;
        }
        if let Some(limits) = case.get("quota_while_received") {
            put_settings(&h, &t, json!({ "max_per_kind_per_minute": limits })).await;
        }
        let batches = batches(case, &side);
        for _ in 0..if case["repeat_batches"] == true { 2 } else { 1 } {
            for (events, defaults) in &batches {
                let (status, body) = h.ingest_as(&t.ingest_key, events.clone(), defaults.clone()).await;
                assert_eq!(status, 200, "{id}: {body}");
            }
        }
        h.drain().await;
        if let Some(rates) = case.get("sampling_after") {
            put_settings(&h, &t, json!({ "sample_rates": rates })).await;
        }
        let expire = case["expire_navigation"].as_i64().unwrap_or(0);
        if expire > 0 {
            let mut su = PgConnection::connect(&h.owner_url).await.unwrap();
            sqlx::query("DELETE FROM events WHERE event_id IN (SELECT event_id FROM events WHERE project_id = $1 AND kind = 'navigation' ORDER BY occurred_at LIMIT $2)")
                .bind(t.project_id)
                .bind(expire)
                .execute(&mut su)
                .await
                .unwrap();
        }
        let failure = batches.iter().flat_map(|(ev, _)| ev).find(|e| e["kind"] == "error" || e["kind"] == "crash").expect("a failure").clone();
        let path = format!("/api/v1/projects/{}/events/{}/coverage", t.slug, failure["event_id"].as_str().unwrap());
        let (status, doc) = h.get_as(&t.read_key, &path).await;
        assert_eq!(status, 200, "{id}: {doc}");
        let doc = &doc["data"];
        let level = doc["score"]["level"].as_str().unwrap().to_string();
        let known_complete = match doc.get("limits") {
            Some(l) => l["known_complete"].as_bool().unwrap(),
            None => level == "high",
        };
        let incomplete = case["truth"] == "incomplete";
        let dim = case["missing_in"].as_str();
        let dim_status = dim.map(|d| doc["dimensions"][d]["status"].as_str().unwrap().to_string());
        let lowered: Vec<String> = doc["score"]["lowered_by"].as_array().unwrap().iter().map(|g| g["code"].as_str().unwrap().to_string()).collect();
        rows.push(json!({
            "id": id, "truth": case["truth"], "missing_in": dim, "level": level, "known_complete": known_complete, "missing_dimension_status": dim_status,
            "lowered_by": lowered,
            "false_high": incomplete && level == "high",
            "presented_complete": incomplete && known_complete,
            "dimension_false_complete": incomplete && dim_status.as_deref() == Some("complete"),
            "false_low": !incomplete && level != "high",
        }));
    }
    let count = |key: &str| rows.iter().filter(|r| r[key] == true).count();
    let incomplete = rows.iter().filter(|r| r["truth"] == "incomplete").count();
    let complete = rows.len() - incomplete;
    let summary = json!({
        "side": side, "cases": rows.len(), "incomplete": incomplete, "complete": complete,
        "false_high": count("false_high"), "presented_complete": count("presented_complete"),
        "dimension_false_complete": count("dimension_false_complete"), "false_low": count("false_low"),
        "rows": rows,
    });
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    if let Ok(out) = std::env::var("ARGUS_CALIBRATION_OUT") {
        std::fs::write(out, serde_json::to_vec_pretty(&summary).unwrap()).unwrap();
    }
    if side == "after" {
        let wrong: Vec<&Value> = rows
            .iter()
            .filter(|r| (r["presented_complete"] == true || r["dimension_false_complete"] == true) && !KNOWN_REMAINING.iter().any(|(k, _)| r["id"] == *k))
            .collect();
        assert!(wrong.is_empty(), "cases with known missing evidence presented as complete: {wrong:#?}");
        for (k, why) in KNOWN_REMAINING {
            let r = rows.iter().find(|r| r["id"] == *k).unwrap_or_else(|| panic!("{k} is not in the set"));
            assert_eq!(r["dimension_false_complete"], true, "{k} is fixed now ({why}): take it off KNOWN_REMAINING");
        }
    }
}

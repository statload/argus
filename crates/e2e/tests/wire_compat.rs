//! SDK–server protocol compatibility (docs/VERIFICATION.md "Protocol compatibility"; data:
//! `fixtures/wire-compat/compat.json`). Every row with a fixture holds the batches a real SDK
//! version sent, recorded by `scripts/sdk-release/capture-wire-fixtures.mjs` from the npm package
//! (published versions) or the packed tarball (the version on `main`). They are posted unchanged
//! but for fresh ids and times, and must be accepted, processed by the worker and stored with
//! what the SDK sent.

use argus_e2e::{Harness, fixtures, now_iso};
use serde_json::{Value, json};
use uuid::Uuid;

fn read(name: &str) -> Value {
    let path = fixtures().join("wire-compat").join(name);
    serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap()
}

#[tokio::test]
async fn recorded_batches_of_every_listed_sdk_version_are_accepted_and_stored() {
    let h = Harness::start().await;
    let compat = read("compat.json");
    assert_eq!(compat["wire_schema_version"], 1);
    let mut versions = Vec::new();
    for row in compat["rows"].as_array().unwrap() {
        let Some(file) = row["fixture"].as_str() else { continue };
        assert_ne!(row["status"], "Unsupported", "{file}: a row with a fixture must be accepted");
        let rec = read(file);
        assert_eq!(rec["sdk"], row["sdk"], "{file}");
        assert_eq!(rec["version"], row["version"], "{file}");
        for batch in rec["batches"].as_array().unwrap() {
            assert_eq!(batch["sdk"]["version"], row["version"], "{file}: the batch names its SDK version");
            let mut batch = batch.clone();
            batch["batch_id"] = json!(Uuid::now_v7());
            if batch.get("sent_at").is_some() {
                batch["sent_at"] = json!(now_iso());
            }
            let mut sent = Vec::new();
            for e in batch["events"].as_array_mut().unwrap() {
                let id = Uuid::now_v7().to_string();
                e["event_id"] = json!(id);
                e["occurred_at"] = json!(now_iso());
                sent.push((id, e.clone()));
            }
            let res = h.http.post(h.url("/v1/events")).bearer_auth(&h.a.ingest_key).json(&batch).send().await.unwrap();
            assert_eq!(res.status().as_u16(), 200, "{file}");
            let body: Value = res.json().await.unwrap();
            let results = body["results"].as_array().unwrap();
            assert_eq!(results.len(), sent.len(), "{file}: {body}");
            for r in results {
                assert_eq!(r["status"], "accepted", "{file}: {r}");
            }
            h.drain().await;
            for (id, e) in &sent {
                let stored = h.event(id).await;
                assert_eq!(stored["kind"], e["kind"], "{file} {id}");
                if e["kind"] == "error" {
                    assert!(stored["issue_id"].is_string(), "{file}: error {id} was not grouped into an issue: {stored}");
                }
            }
        }
        versions.push(format!("{} {}", row["sdk"].as_str().unwrap(), row["version"].as_str().unwrap()));
    }
    assert!(versions.len() >= 4, "fixtures for {versions:?}");
}

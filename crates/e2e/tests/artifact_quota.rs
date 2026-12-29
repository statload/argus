//! G17 artifact storage quota (docs/adr/0034 §3): a project's uploaded artifacts take at most its
//! quota; an upload that would pass it evicts the oldest builds first — builds of releases with
//! events in the protected window only when nothing older can go —, the upload answer names what
//! went, the evicted build's events show "artifact missing" with the reason "evicted by quota",
//! and identical files are stored once per project (never across projects: security_isolation §0).

use argus_domain::artifact::Manifest;
use argus_e2e::{Harness, fixtures, now_iso, sha256};
use argus_storage_postgres::artifacts::{CreateOutcome, create_set};
use argus_storage_postgres::sqlx::{self, Connection, PgConnection};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

const MIB: usize = 1024 * 1024;

fn map_bytes() -> Vec<u8> {
    std::fs::read(fixtures().join("js/dist/app.min.js.map")).unwrap()
}

/// A distinct file of `size` bytes: what makes one build's artifacts differ from another's.
fn padding(tag: &str, size: usize) -> Vec<u8> {
    let mut v = format!("/* {tag} */").into_bytes();
    v.resize(size, b' ');
    v
}

fn manifest(set: &str, release: &str, pad: &[u8]) -> Value {
    json!({
        "schema_version": 1, "artifact_set_id": set, "platform": "web", "release": release,
        "files": [{ "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": sha256(&map_bytes()), "size": map_bytes().len() },
                  { "kind": "js_bundle", "name": "/assets/vendor.js", "sha256": sha256(pad), "size": pad.len() }]
    })
}

/// Registers the set and PUTs the files it still needs; returns (create answer, every PUT answer, finalize status).
async fn upload(h: &Harness, set: &str, release: &str, pad: &[u8]) -> (Value, Vec<(u16, Value)>, u16) {
    let created: Value =
        h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&manifest(set, release, pad)).send().await.unwrap().json().await.unwrap();
    let mut puts = Vec::new();
    for (bytes, name) in [(map_bytes(), "assets/app.min.js.map"), (pad.to_vec(), "/assets/vendor.js")] {
        let state = created["files"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap()["state"].clone();
        if state == "uploaded" {
            continue;
        }
        let res =
            h.http.put(h.url(&format!("/v1/artifact-sets/{set}/files/{}", sha256(&bytes)))).bearer_auth(&h.a.upload_key).body(bytes).send().await.unwrap();
        puts.push((res.status().as_u16(), res.json().await.unwrap()));
    }
    let fin = h.http.post(h.url(&format!("/v1/artifact-sets/{set}/finalize"))).bearer_auth(&h.a.upload_key).send().await.unwrap().status().as_u16();
    (created, puts, fin)
}

fn evicted(puts: &[(u16, Value)]) -> Vec<String> {
    puts.iter().flat_map(|(_, a)| a["evicted"].as_array().cloned().unwrap_or_default()).map(|e| e["artifact_set_id"].as_str().unwrap().to_string()).collect()
}

fn blob_files(dir: &Path) -> usize {
    fn walk(d: &Path, n: &mut usize) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, n);
            } else {
                *n += 1;
            }
        }
    }
    let mut n = 0;
    walk(&dir.join("blobs"), &mut n);
    n
}

fn js_error(set: &str, release: &str) -> Value {
    let frame = |function: &str, column: u32| json!({ "function": function, "file": "https://app.example.com/assets/app.min.js", "line": 1, "column": column });
    json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "release": release, "artifact_set_id": set, "platform": "web",
            "exception": { "handled": false, "values": [{ "type": "OfferLimitError", "message": "Offer exceeds the limit",
                "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397)] } }] } })
}

#[tokio::test]
async fn the_quota_evicts_the_oldest_builds_first_and_active_releases_last() {
    let h = Harness::start().await;
    // 2.5 MiB: two builds of 1 MiB each (their source map is the same file, stored once).
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/ingest"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "artifact_storage": { "quota_bytes": 5 * MIB / 2 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let (pa, pb, pc, pd) = (padding("a", MIB), padding("b", MIB), padding("c", MIB), padding("d", MIB));
    let (_, puts, fin) = upload(&h, "build-a", "old@1", &pa).await;
    assert_eq!((fin, evicted(&puts).len()), (200, 0));
    let (created, puts, fin) = upload(&h, "build-b", "active@1", &pb).await;
    assert_eq!(fin, 200);
    // Identical bytes are stored once per project: B's map is not sent again.
    let map_state = created["files"].as_array().unwrap().iter().find(|f| f["kind"] == "sourcemap").unwrap()["state"].clone();
    assert_eq!(map_state, "uploaded", "the map B shares with A is reused without sending it: {created}");
    assert_eq!(puts.len(), 1);
    assert_eq!(h.count("SELECT count(*) FROM blobs").await, 3, "map once + two paddings");
    assert_eq!(blob_files(&h.blob_dir), 3);

    // Release active@1 receives events: its build is protected while anything older can go.
    h.ingest(vec![json!({ "event_id": Uuid::now_v7(), "kind": "domain", "name": "screen.view", "occurred_at": now_iso() })], json!({ "release": "active@1" }))
        .await;
    while h.drain().await != Default::default() {}

    // C does not fit: the oldest build (A, release without events) goes.
    let (_, puts, fin) = upload(&h, "build-c", "new@1", &pc).await;
    assert_eq!((fin, evicted(&puts)), (200, vec!["build-a".to_string()]));
    let answer = &puts[0].1;
    assert!(answer["storage"]["used_bytes"].as_i64().unwrap() <= (5 * MIB / 2) as i64, "{answer}");
    assert_eq!(answer["evicted"][0]["release_active"], false);
    assert_eq!(h.count("SELECT count(*) FROM blobs").await, 3, "A's map stays: B and C still use it");
    assert_eq!(blob_files(&h.blob_dir), 3, "A's padding left the disk");

    // D: C goes before B although B is older — B's release is active.
    let (_, puts, _) = upload(&h, "build-d", "new@2", &pd).await;
    assert_eq!(evicted(&puts), vec!["build-c".to_string()]);

    // E needs 2 MiB: D goes, and then B too (nothing older left), flagged as an active release.
    let (_, puts, fin) = upload(&h, "build-e", "new@3", &padding("e", 2 * MIB)).await;
    assert_eq!((fin, evicted(&puts)), (200, vec!["build-d".to_string(), "build-b".to_string()]));
    assert_eq!(puts[0].1["evicted"][1]["release_active"], true);

    // A file that cannot fit even alone is refused; nothing is evicted for it.
    let (_, puts, fin) = upload(&h, "build-f", "new@4", &padding("f", 3 * MIB)).await;
    assert_eq!(puts.last().unwrap().0, 507, "{:?}", puts);
    assert_eq!(puts.last().unwrap().1["error"]["code"], "artifact_quota_exceeded");
    assert_eq!(fin, 409, "the set stays incomplete");
    let status = h.get("/artifact-sets/build-e").await;
    assert_eq!(status["data"]["status"], "ready", "E was not evicted for a file that could never fit: {status}");

    // An event of the evicted build A: "artifact missing", reason "evicted by quota".
    let ev = js_error("build-a", "old@1");
    let id = ev["event_id"].as_str().unwrap().to_string();
    h.ingest(vec![ev], json!({})).await;
    while h.drain().await != Default::default() {}
    assert_eq!(h.event(&id).await["symbolication_status"], "missing_artifact");
    let cov = h.get(&format!("/events/{id}/coverage")).await;
    assert!(cov.to_string().contains("evicted by quota"), "{cov}");
    let report = h.get(&format!("/events/{id}/symbolication")).await;
    assert!(report.to_string().contains("evicted_by_quota"), "{report}");

    // Uploading A again brings it back and its waiting event is symbolicated.
    let (_, puts, fin) = upload(&h, "build-a", "old@1", &pa).await;
    assert_eq!(fin, 200, "{puts:?}");
    while h.drain().await != Default::default() {}
    assert_eq!(h.event(&id).await["symbolication_status"], "symbolicated");
    let set = h.get("/artifact-sets/build-a").await;
    assert_eq!(set["data"]["status"], "ready");

    // Usage and recent evictions on the settings answer (the Data intake page).
    let s = h.get("/settings/ingest").await;
    let usage = &s["data"]["artifact_storage"];
    assert!(usage["usage"]["used_bytes"].as_i64().unwrap() <= (5 * MIB / 2) as i64, "{usage}");
    assert!(!usage["recent_evictions"].as_array().unwrap().is_empty(), "{usage}");
    let (_, alarms) = h.get_as(&h.a.admin_key, "/api/v1/projects/app/alarms").await;
    let storage =
        alarms["data"]["alarms"].as_array().unwrap().iter().find(|a| a["check"].as_str().is_some_and(|c| c.starts_with("artifact_storage."))).cloned();
    assert_eq!(storage.map(|a| a["level"].clone()), Some(json!("warn")), "{alarms}");
}

#[tokio::test]
async fn a_build_a_newer_release_still_runs_is_kept_like_the_build_of_an_active_release() {
    // The deploy pipeline built A once and deployed the same image for release a@2 (a commit that
    // did not touch the app): a@1, which the build was uploaded for, never sends again, but a@2's
    // errors name the build (docs/adr/0038 §10). It must not go as "the build of an old release".
    let h = Harness::start().await;
    let res = h
        .http
        .put(h.url("/api/v1/projects/app/settings/ingest"))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "artifact_storage": { "quota_bytes": 5 * MIB / 2 } }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let (_, _, fin) = upload(&h, "build-a", "a@1", &padding("a", MIB)).await;
    assert_eq!(fin, 200);
    let (_, _, fin) = upload(&h, "build-b", "b@1", &padding("b", MIB)).await;
    assert_eq!(fin, 200);
    let ev = js_error("build-a", "a@2");
    let id = ev["event_id"].as_str().unwrap().to_string();
    h.ingest(vec![ev], json!({})).await;
    while h.drain().await != Default::default() {}
    assert_eq!(h.event(&id).await["symbolication_status"], "symbolicated");
    assert_eq!(h.count("SELECT count(*) FROM artifact_sets WHERE artifact_set_id = 'build-a' AND last_named_at IS NOT NULL").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM releases WHERE release = 'a@1'").await, 0, "a@1 itself never sent anything");

    // C does not fit: B goes although A is older — a@2 runs A.
    let (_, puts, fin) = upload(&h, "build-c", "c@1", &padding("c", MIB)).await;
    assert_eq!((fin, evicted(&puts)), (200, vec!["build-b".to_string()]));
    assert_eq!(puts[0].1["evicted"][0]["release_active"], false);
    // When nothing else can go, A goes too, last and flagged as in use.
    let (_, puts, fin) = upload(&h, "build-d", "d@1", &padding("d", 2 * MIB)).await;
    assert_eq!(fin, 200);
    let gone = evicted(&puts);
    assert_eq!(gone.last().map(String::as_str), Some("build-a"), "the build in use goes last: {gone:?}");
    let a = puts.iter().flat_map(|(_, p)| p["evicted"].as_array().cloned().unwrap_or_default()).find(|e| e["artifact_set_id"] == "build-a").unwrap();
    assert_eq!(a["release_active"], true, "{a}");

    // A set of another tenant with the same id is never marked by this tenant's errors.
    let b = Harness::make_tenant(&h.db, "tenant-b", "other").await;
    let created = h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&b.upload_key).json(&manifest("build-x", "x@1", &padding("x", 10))).send().await.unwrap();
    assert!(created.status().is_success());
    h.ingest(vec![js_error("build-x", "x@2")], json!({})).await;
    while h.drain().await != Default::default() {}
    let mut tx = h.db.tenant_tx(b.tenant_id).await.unwrap();
    let named: Option<chrono::DateTime<chrono::Utc>> =
        argus_storage_postgres::sqlx::query_scalar("SELECT last_named_at FROM artifact_sets WHERE artifact_set_id = 'build-x'")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert!(named.is_none(), "tenant A's errors do not mark tenant B's build");
}

/// Registering a build looks up its own files; it does not read the files of every earlier build.
/// It once did: the answer took longer with every build the project had ever uploaded, until
/// uploads of a project with some hundred builds timed out before the first file was sent.
#[tokio::test]
async fn registering_a_build_does_not_read_the_projects_history() {
    let h = Harness::start().await;
    let (tenant, project) = (h.a.tenant_id, h.a.project_id);
    // 200 builds of 50 files: 45 files never change, 5 are new in every build.
    let mut tx = h.db.tenant_tx(tenant).await.unwrap();
    for sql in [
        "INSERT INTO artifact_sets (id, tenant_id, project_id, artifact_set_id, platform, manifest_sha256, status, ready_at)
         SELECT gen_random_uuid(), $1, $2, 'old-' || g, 'web', '-', 'ready', now() FROM generate_series(1, 200) g",
        "INSERT INTO artifacts (id, tenant_id, project_id, set_id, kind, name, sha256, size, state, uploaded_at)
         SELECT gen_random_uuid(), $1, $2, s.id, 'js_bundle', 'f' || f,
                encode(sha256(convert_to(CASE WHEN f > 45 THEN s.artifact_set_id ELSE 'same' END || f, 'UTF8')), 'hex'), 10, 'uploaded', now()
           FROM artifact_sets s, generate_series(1, 50) f WHERE s.tenant_id = $1 AND s.project_id = $2",
        "INSERT INTO blobs (tenant_id, project_id, sha256, size)
         SELECT DISTINCT $1::uuid, $2::uuid, sha256, size FROM artifacts WHERE project_id = $2",
    ] {
        sqlx::query(sql).bind(tenant).bind(project).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let mut owner = PgConnection::connect(&h.owner_url).await.unwrap();
    sqlx::query("ANALYZE artifacts").execute(&mut owner).await.unwrap();

    let files: Vec<Value> = (1..=50)
        .map(|f| {
            let bytes = if f > 45 { format!("new{f}") } else { format!("same{f}") };
            json!({ "kind": "js_bundle", "name": format!("f{f}"), "sha256": sha256(bytes.as_bytes()), "size": 10 })
        })
        .collect();
    let manifest: Manifest = serde_json::from_value(json!({ "schema_version": 1, "artifact_set_id": "new", "platform": "web", "files": files })).unwrap();
    let mut tx = h.db.tenant_tx(tenant).await.unwrap();
    let CreateOutcome::Created(set) = create_set(&mut tx, tenant, project, &manifest.normalize().unwrap()).await.unwrap() else { panic!("the set is new") };
    assert_eq!(set.files.iter().filter(|f| f.state == "uploaded").count(), 45, "the unchanged files are not sent again");
    // This transaction's own reads: a few per file of the new build, not the 10 000 files before it.
    let read: i64 =
        sqlx::query_scalar("SELECT (COALESCE(seq_tup_read, 0) + COALESCE(idx_tup_fetch, 0))::bigint FROM pg_stat_xact_user_tables WHERE relname = 'artifacts'")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert!(read < 1_000, "registering 50 files read {read} rows of artifacts");
}

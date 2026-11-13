//! G7: correctness fixtures with a known answer, and the artifact diagnosis report.
//!
//! * Hermes: real bytecode offsets from two OTA updates of one native build (fixtures/hermes):
//!   the SAME offset resolves to a different line in each update, and each event only through
//!   the map of its own artifact set.
//! * Missing / wrong / corrupt / wrong-platform artifacts never produce a source line; the
//!   report (`/events/{id}/symbolication`) says which identity was looked up and why it failed.
//! * An event that arrived before its native symbols is re-resolved when they are uploaded,
//!   once, and a second finalize does not queue it again.
//! * A native file the project already stored and verified is not uploaded again.

use argus_e2e::{Harness, fixtures, now_iso, sha256};
use serde_json::{Value, json};
use std::io::Read;
use uuid::Uuid;

fn hermes() -> Value {
    serde_json::from_slice(&std::fs::read(fixtures().join("hermes/stacks.json")).unwrap()).unwrap()
}

fn gunzip(name: &str) -> Vec<u8> {
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(std::fs::File::open(fixtures().join("hermes").join(name)).unwrap()).read_to_end(&mut out).unwrap();
    out
}

fn hermes_event(id: Uuid, set: Option<&str>, update: &Value, platform: &str) -> Value {
    let mut e = json!({
        "event_id": id, "kind": "error", "occurred_at": now_iso(), "platform": platform, "release": "argus-rn-example@1.0.0+1",
        "session_id": "0193b2c4-0000-7000-8000-00000000eeee", "sequence": 3,
        "exception": { "handled": true, "mechanism": "explicit", "values": [{
            "type": update["type"], "message": update["message"],
            "stack": { "format": "hermes", "frames": update["frames"] }
        }]}
    });
    if let Some(s) = set {
        e["artifact_set_id"] = json!(s);
    }
    e
}

fn ota_manifest(set: &str, platform: &str, parent: Option<&str>) -> Value {
    let mut m = json!({ "schema_version": 1, "artifact_set_id": set, "platform": platform, "release": "argus-rn-example@1.0.0+1", "is_embedded": false,
        "runtime_version": "1.0.0", "files": [{ "kind": "sourcemap", "name": "index.hbc.map", "bundle_name": "index.hbc", "sha256": "", "size": 0 }] });
    if let Some(p) = parent {
        m["parent_artifact_set_id"] = json!(p);
    }
    m
}

fn frames(ev: &Value) -> Vec<Value> {
    ev["derived"]["exceptions"][0]["frames"].as_array().cloned().unwrap_or_default()
}

async fn report(h: &Harness, id: Uuid) -> Value {
    h.get(&format!("/events/{id}/symbolication")).await["data"].clone()
}

fn reasons(r: &Value) -> Vec<String> {
    r["lookups"].as_array().unwrap().iter().map(|l| l["now"]["reason"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn hermes_ota_updates_on_one_native_build_each_resolve_with_their_own_map() {
    let h = Harness::start().await;
    let fx = hermes();
    let (u1, u2) = (&fx["updates"]["ota1"], &fx["updates"]["ota2"]);
    assert_eq!(u1["frames"][1]["column"], u2["frames"][1]["column"], "the fixture's point: identical bytecode offset in both updates");
    h.upload_set(&h.a, ota_manifest("android-ota-1", "android", None), &[("index.hbc.map", gunzip("ota1.hbc.map.gz"))]).await;
    h.upload_set(&h.a, ota_manifest("android-ota-2", "android", None), &[("index.hbc.map", gunzip("ota2.hbc.map.gz"))]).await;

    let cases = [(Uuid::now_v7(), "android-ota-1", u1, 95), (Uuid::now_v7(), "android-ota-2", u2, 100), (Uuid::now_v7(), "android-ota-1", u1, 95)];
    h.ingest(cases.iter().map(|(id, set, u, _)| hermes_event(*id, Some(set), u, "android")).collect(), json!({})).await;
    h.drain().await;
    for (id, set, _, line) in &cases {
        let ev = h.event(&id.to_string()).await;
        let f = &frames(&ev)[1];
        assert_eq!((f["function"].as_str(), f["file"].as_str(), f["line"].as_u64()), (Some("runScenario"), Some("/App.tsx"), Some(*line)), "{set}: {f}");
        assert_eq!(f["status"], "symbolicated");
        // Engine frames (native code, InternalBytecode.js) are not in-app and not mapped.
        assert_eq!(frames(&ev)[0]["status"], "not_applicable");
        let r = report(&h, *id).await;
        assert_eq!(reasons(&r), ["resolved"]);
        assert_eq!(r["lookups"][0]["now"]["found"]["artifact_set_id"], *set);
    }

    // The same stack without an artifact set id: no line is guessed, and the report says why.
    let bare = Uuid::now_v7();
    h.ingest(vec![hermes_event(bare, None, u2, "android")], json!({})).await;
    h.drain().await;
    let ev = h.event(&bare.to_string()).await;
    assert_ne!(ev["symbolication_status"], "symbolicated");
    assert!(frames(&ev).iter().all(|f| f["file"] != "/App.tsx"), "no source line without identity: {}", ev["derived"]);
    let r = report(&h, bare).await;
    assert_eq!(reasons(&r), ["no_artifact_set_id"]);
    assert!(r["lookups"][0]["fix"].as_str().unwrap().contains("eas-update"));
}

#[tokio::test]
async fn wrong_platform_corrupt_and_missing_artifacts_yield_no_line_and_a_reason() {
    let h = Harness::start().await;
    let fx = hermes();
    let u2 = &fx["updates"]["ota2"];
    // One id used for both platforms (the ARGUS_ARTIFACT_SET_ID-for-everything mistake): the
    // Android map must not resolve an iOS event, even though its bytes would map the offset.
    h.upload_set(&h.a, ota_manifest("shared-id-1", "android", None), &[("index.hbc.map", gunzip("ota2.hbc.map.gz"))]).await;
    let ios = Uuid::now_v7();
    h.ingest(vec![hermes_event(ios, Some("shared-id-1"), u2, "ios")], json!({})).await;

    // A corrupt map under a real set: rejected at upload, the set never becomes ready.
    let junk = b"{\"version\":3,\"mappings\":".to_vec();
    let mut m = ota_manifest("android-corrupt-1", "android", None);
    m["files"][0]["sha256"] = json!(sha256(&junk));
    m["files"][0]["size"] = json!(junk.len());
    assert_eq!(h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&m).send().await.unwrap().status(), 201);
    let put = h
        .http
        .put(h.url(&format!("/v1/artifact-sets/android-corrupt-1/files/{}", sha256(&junk))))
        .bearer_auth(&h.a.upload_key)
        .body(junk)
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), 422);
    let corrupt = Uuid::now_v7();
    let missing = Uuid::now_v7();
    h.ingest(
        vec![hermes_event(corrupt, Some("android-corrupt-1"), u2, "android"), hermes_event(missing, Some("android-never-uploaded"), u2, "android")],
        json!({}),
    )
    .await;
    h.drain().await;

    for (id, status, reason) in
        [(ios, "invalid_artifact", "wrong_platform"), (corrupt, "invalid_artifact", "corrupt"), (missing, "missing_artifact", "not_uploaded")]
    {
        let ev = h.event(&id.to_string()).await;
        assert_eq!(ev["symbolication_status"], status, "{reason}: {}", ev["derived"]);
        assert!(frames(&ev).iter().all(|f| f["file"] != "/App.tsx" && f["line"] != 100), "{reason}: a source line was produced: {}", ev["derived"]);
        let r = report(&h, id).await;
        assert_eq!(reasons(&r), [reason], "{r}");
        assert!(!r["lookups"][0]["fix"].as_str().unwrap().is_empty());
    }
    let r = report(&h, ios).await;
    assert_eq!(r["lookups"][0]["at_processing"]["resolution"], "invalid");
    assert!(r["lookups"][0]["now"]["detail"].as_str().unwrap().contains("is for android, the event is from ios"));
    let r = report(&h, corrupt).await;
    assert!(r["lookups"][0]["now"]["detail"].as_str().unwrap().contains("does not parse"), "{r}");
    let r = report(&h, missing).await;
    assert_eq!(r["reprocess"]["waiting_on"], json!(["set:android-never-uploaded"]));

    // Issue-level report: the issue's newest event.
    let ev = h.event(&missing.to_string()).await;
    let by_issue = h.get(&format!("/issues/{}/symbolication", ev["issue_id"].as_str().unwrap())).await;
    assert!(by_issue["data"]["issue_id"].is_string());
    assert!(by_issue["evidence_refs"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().starts_with("event:")));
}

fn native_expected() -> Value {
    serde_json::from_slice(&std::fs::read(fixtures().join("native/expected.json")).unwrap()).unwrap()
}

fn kscrash(id: Uuid, uuid: &str) -> Value {
    let exp = native_expected();
    let hex = |k: &str| u64::from_str_radix(exp[k].as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    let slide = 0x200_0000;
    let image = hex("load_address") + slide;
    json!({
        "event_id": id, "kind": "crash", "occurred_at": now_iso(), "platform": "ios", "release": "app@1.2.0+34",
        "session_id": "0193b2c4-0000-7000-8000-00000000ffff", "process_run_id": "0193b2c4-0000-7000-8000-00000000f0f0",
        "crash_context": { "context_revision": 1, "identity_epoch": 1, "collector_report_id": format!("R-{id}"), "installation_id": "I-9", "uncertain": false },
        "report": { "format": "kscrash_json", "version": "3.9.0", "payload": {
            "report": { "id": format!("R-{id}"), "version": "3.9.0", "type": "standard" },
            "system": { "CFBundleExecutable": "fixture" },
            "binary_images": [{ "cpu_type": 16777228u64, "cpu_subtype": 0, "image_addr": image, "image_size": 65536, "uuid": uuid,
                                "name": "/var/containers/Bundle/Application/9F2E/fixture.app/fixture" }],
            "crash": { "error": { "type": "mach", "address": 0, "mach": { "exception_name": "EXC_BAD_ACCESS", "code_name": "KERN_INVALID_ADDRESS" } },
                "threads": [{ "index": 0, "crashed": true, "backtrace": { "contents": [
                    { "instruction_addr": hex("crash_pc") + slide, "object_addr": image, "object_name": "fixture" },
                    { "instruction_addr": hex("return_address") + slide, "object_addr": image, "object_name": "fixture" }
                ]}}]
            }
        }}
    })
}

fn dsym_manifest(set: &str, uuid: &str) -> Value {
    json!({ "schema_version": 1, "artifact_set_id": set, "platform": "ios", "release": "app@1.2.0+34",
            "files": [{ "kind": "dsym", "name": "fixture.app.dSYM/Contents/Resources/DWARF/fixture", "sha256": "", "size": 0,
                        "debug_ids": [{ "debug_id": uuid, "arch": "arm64" }] }] })
}

#[tokio::test]
async fn a_crash_before_its_dsym_is_reresolved_once_when_the_dsym_arrives() {
    let h = Harness::start().await;
    let uuid = native_expected()["uuid"].as_str().unwrap().to_string();
    let dsym = std::fs::read(fixtures().join("native/fixture.dwarf")).unwrap();
    let id = Uuid::now_v7();
    h.ingest(vec![kscrash(id, &uuid)], json!({})).await;
    h.drain().await;

    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "missing_artifact");
    let r = report(&h, id).await;
    assert_eq!(reasons(&r), ["not_uploaded"]);
    assert_eq!(r["lookups"][0]["identity"]["type"], "macho_uuid");
    assert_eq!(r["lookups"][0]["identity"]["image"], "/var/containers/Bundle/Application/9F2E/fixture.app/fixture");
    let key = format!("debug:{}", uuid.replace('-', "").to_lowercase());
    assert_eq!(r["reprocess"]["waiting_on"], json!([key]));

    // The dSYM of exactly this build arrives (from a set the event never named: native symbols
    // are found by UUID project-wide).
    let done = h.upload_set(&h.a, dsym_manifest("ios-build-late", &uuid), &[("fixture.app.dSYM/Contents/Resources/DWARF/fixture", dsym.clone())]).await;
    assert_eq!(done["reprocess_queued"], 1);
    // Finalizing again before the worker ran adds no second job for the same event.
    let again = h.http.post(h.url("/v1/artifact-sets/ios-build-late/finalize")).bearer_auth(&h.a.upload_key).send().await.unwrap();
    assert_eq!(again.json::<Value>().await.unwrap()["reprocess_queued"], 0);
    assert_eq!(report(&h, id).await["reprocess"]["queued"], true);
    h.drain().await;
    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "symbolicated", "{}", ev["derived"]);
    let f = frames(&ev);
    assert_eq!((f[0]["function"].as_str(), f[0]["line"].as_u64()), (Some("read_through"), Some(5)));
    assert_eq!((f[2]["function"].as_str(), f[2]["line"].as_u64()), (Some("argus_fixture_caller"), Some(14)));
    assert_eq!(ev["derived_version"], 2);
    let r = report(&h, id).await;
    assert_eq!(reasons(&r), ["resolved"]);
    assert_eq!(r["reprocess"]["waiting_on"], json!([]));
    assert_eq!(h.count("SELECT count(*) FROM issue_occurrences").await, 1);

    // Idempotent: finalizing again queues nothing (the event no longer waits).
    let again = h.http.post(h.url("/v1/artifact-sets/ios-build-late/finalize")).bearer_auth(&h.a.upload_key).send().await.unwrap();
    assert_eq!(again.json::<Value>().await.unwrap()["reprocess_queued"], 0);

    // The same dSYM in the next build's set is not sent again: verified bytes are reused.
    let mut m = dsym_manifest("ios-build-next", &uuid);
    m["files"][0]["sha256"] = json!(sha256(&dsym));
    m["files"][0]["size"] = json!(dsym.len());
    let created: Value = h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&m).send().await.unwrap().json().await.unwrap();
    assert_eq!(created["files"][0]["state"], "uploaded", "{created}");
    let fin: Value = h.http.post(h.url("/v1/artifact-sets/ios-build-next/finalize")).bearer_auth(&h.a.upload_key).send().await.unwrap().json().await.unwrap();
    assert_eq!(fin["status"], "ready");
    assert_eq!(fin["files"][0]["debug_ids"][0]["debug_id"], uuid.replace('-', "").to_lowercase());
    // A manifest declaring an id the stored file does not contain is NOT reused.
    let mut lie = dsym_manifest("ios-build-lie", "11111111-2222-3333-4444-555555555555");
    lie["files"][0]["sha256"] = json!(sha256(&dsym));
    lie["files"][0]["size"] = json!(dsym.len());
    let created: Value = h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&lie).send().await.unwrap().json().await.unwrap();
    assert_eq!(created["files"][0]["state"], "missing");
}

#[tokio::test]
async fn a_crash_of_another_build_names_the_uploaded_dsym_as_a_rejected_candidate() {
    let h = Harness::start().await;
    let uuid = native_expected()["uuid"].as_str().unwrap().to_string();
    let dsym = std::fs::read(fixtures().join("native/fixture.dwarf")).unwrap();
    h.upload_set(&h.a, dsym_manifest("ios-build-34", &uuid), &[("fixture.app.dSYM/Contents/Resources/DWARF/fixture", dsym)]).await;
    let id = Uuid::now_v7();
    let other = "0a0b0c0d-1111-2222-3333-444455556666";
    h.ingest(vec![kscrash(id, other)], json!({})).await;
    h.drain().await;
    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "missing_artifact");
    assert!(frames(&ev)[0]["line"].is_null(), "never the nearest build: {}", frames(&ev)[0]);
    let r = report(&h, id).await;
    assert_eq!(reasons(&r), ["wrong_id"]);
    let cand = &r["lookups"][0]["now"]["candidates"][0];
    assert_eq!(cand["artifact_set_id"], "ios-build-34");
    assert_eq!(cand["debug_ids"], json!([uuid.replace('-', "").to_lowercase()]));
    assert!(r["lookups"][0]["fix"].as_str().unwrap().contains("another build"));
}

#[tokio::test]
async fn java_frames_of_an_ota_resolve_through_the_parent_build_or_say_no_mapping() {
    let h = Harness::start().await;
    let mapping = std::fs::read(fixtures().join("android/mapping.txt")).unwrap();
    h.upload_set(
        &h.a,
        json!({ "schema_version": 1, "artifact_set_id": "android-native-7", "platform": "android", "files": [{ "kind": "proguard", "name": "mapping.txt", "sha256": "", "size": 0 }] }),
        &[("mapping.txt", mapping)],
    )
    .await;
    let map = gunzip("ota1.hbc.map.gz");
    h.upload_set(&h.a, ota_manifest("android-ota-orphan", "android", None), &[("index.hbc.map", map.clone())]).await;
    h.upload_set(&h.a, ota_manifest("android-ota-child", "android", Some("android-native-7")), &[("index.hbc.map", map)]).await;
    let crash = |id: Uuid, set: &str| {
        json!({ "event_id": id, "kind": "crash", "occurred_at": now_iso(), "platform": "android", "artifact_set_id": set,
                "session_id": "0193b2c4-0000-7000-8000-00000000abab",
                "report": { "format": "argus_android_uncaught", "version": "1", "payload": { "thread": { "name": "main", "id": 2 },
                    "exceptions": [{ "class": "a.c", "message": "limit", "frames": [{ "class": "a.a", "method": "a", "file": "SourceFile", "line": 1 }] }] } } })
    };
    let (orphan, child) = (Uuid::now_v7(), Uuid::now_v7());
    h.ingest(vec![crash(orphan, "android-ota-orphan"), crash(child, "android-ota-child")], json!({})).await;
    h.drain().await;
    assert_eq!(reasons(&report(&h, orphan).await), ["no_mapping"]);
    assert!(report(&h, orphan).await["lookups"][0]["fix"].as_str().unwrap().contains("--android-parent-set-id"));
    let r = report(&h, child).await;
    assert_eq!(reasons(&r), ["resolved"]);
    assert_eq!(r["lookups"][0]["now"]["found"]["artifact_set_id"], "android-native-7");
}

/// A pathological artifact (here: a validator that never finishes, and one that dies, as an
/// OOM kill would) is cut off by the server's time limit in a child process; the upload fails with
/// a reason, the server keeps answering meanwhile, and the report later names the rejection.
#[tokio::test]
async fn a_hanging_or_dying_artifact_validation_is_isolated_and_reported() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let checker = dir.path().join("checker.sh");
    // argv: check-artifact --kind <k> --path <file>. Hangs for a file starting with "hang", dies otherwise.
    std::fs::write(&checker, "#!/bin/sh\ncase \"$(head -c 4 \"$5\")\" in hang) sleep 30 ;; *) kill -9 $$ ;; esac\n").unwrap();
    std::fs::set_permissions(&checker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let h = Harness::start_with(argus_server::ServerConfig { artifact_checker: Some(checker), artifact_check_timeout_secs: 2, ..Default::default() }).await;

    async fn put(h: &Harness, set: &str, body: &[u8]) -> (u16, Value) {
        let mut m = ota_manifest(set, "android", None);
        m["files"][0]["sha256"] = json!(sha256(body));
        m["files"][0]["size"] = json!(body.len());
        assert!(h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&m).send().await.unwrap().status().is_success());
        let res = h
            .http
            .put(h.url(&format!("/v1/artifact-sets/{set}/files/{}", sha256(body))))
            .bearer_auth(&h.a.upload_key)
            .body(body.to_vec())
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.json::<Value>().await.unwrap())
    }
    let started = std::time::Instant::now();
    let (hang, probe) = tokio::join!(put(&h, "android-hang-1", b"hang: a map that never validates"), async {
        // While the validator hangs, the server answers other requests at once.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let t = std::time::Instant::now();
        let (status, _) = h.get_as(&h.a.read_key, &format!("/api/v1/projects/{}/issues", h.a.slug)).await;
        (status, t.elapsed())
    });
    assert_eq!(probe.0, 200);
    assert!(probe.1 < std::time::Duration::from_secs(1), "server stalled behind a validation: {:?}", probe.1);
    assert_eq!(hang.0, 422);
    assert!(hang.1["error"]["message"].as_str().unwrap().contains("exceeded 2 s and was aborted"), "{}", hang.1);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let (dead, body) = put(&h, "android-dead-1", b"boom: the validator is killed").await;
    assert_eq!(dead, 422);
    assert!(body["error"]["message"].as_str().unwrap().contains("validation process failed"), "{body}");

    let fx = hermes();
    let id = Uuid::now_v7();
    h.ingest(vec![hermes_event(id, Some("android-hang-1"), &fx["updates"]["ota1"], "android")], json!({})).await;
    h.drain().await;
    let r = report(&h, id).await;
    assert_eq!(reasons(&r), ["timed_out"]);
    assert!(frames(&h.event(&id.to_string()).await).iter().all(|f| f["file"] != "/App.tsx"));
}

//! P0-A acceptance (RFC §23): controlled stack/report fixtures are accepted over HTTP, survive
//! retries and worker failure, resolve with the exact uploaded artifact, and never report a
//! false success with a missing or wrong artifact.

use argus_e2e::{Harness, fixtures, now_iso, sha256};
use argus_storage_postgres::sqlx;
use serde_json::{Value, json};
use uuid::Uuid;

const BUNDLE_URL: &str = "https://app.example.com/assets/app.min.js";

fn js_error(event_id: Uuid, set: &str) -> Value {
    // Coordinates are the real ones Node printed for the minified fixture (fixtures/js/dist/stack.json).
    let frame = |function: &str, column: u32| json!({ "function": function, "file": format!("{BUNDLE_URL}?v=3"), "line": 1, "column": column });
    json!({
        "event_id": event_id, "kind": "error", "occurred_at": now_iso(),
        "session_id": "0193b2c4-0000-7000-8000-00000000aaaa", "sequence": 7,
        "subject_id": "user-1", "release": "web@1.0.0", "platform": "web", "environment": "production",
        "artifact_set_id": set,
        "exception": { "handled": false, "mechanism": "onerror", "values": [{
            "type": "OfferLimitError",
            "message": "Offer for listing L-42 exceeds the limit (contact ali@example.com)",
            "stack": { "format": "js", "frames": [frame("s", 316), frame("a", 397), frame("c", 431), frame("<anonymous>", 549)] }
        }]}
    })
}

fn js_manifest(set: &str) -> Value {
    json!({
        "schema_version": 1, "artifact_set_id": set, "platform": "web", "release": "web@1.0.0", "git_sha": "784ad52a",
        "files": [
            { "kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js", "sha256": "", "size": 0 },
            { "kind": "js_bundle", "name": "/assets/app.min.js", "sha256": "", "size": 0 }
        ]
    })
}

fn js_files() -> Vec<(&'static str, Vec<u8>)> {
    let dist = fixtures().join("js/dist");
    vec![
        ("assets/app.min.js.map", std::fs::read(dist.join("app.min.js.map")).unwrap()),
        ("/assets/app.min.js", std::fs::read(dist.join("app.min.js")).unwrap()),
    ]
}

fn frames(event: &Value) -> Vec<Value> {
    event["derived"]["exceptions"][0]["frames"].as_array().cloned().unwrap_or_default()
}

#[tokio::test]
async fn js_event_before_artifact_then_reprocess() {
    let h = Harness::start().await;
    let id = Uuid::now_v7();
    let set = "web-build-0001";

    let ack = h.ingest(vec![js_error(id, set)], json!({})).await;
    assert_eq!(ack["results"][0]["status"], "accepted");
    h.drain().await;

    // --- missing artifact: explicit state, raw frames, no invented source lines ---------------
    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "missing_artifact");
    assert_eq!(ev["processed"], true);
    let f = frames(&ev);
    assert_eq!(f[0]["status"], "missing_artifact");
    assert_eq!(f[0]["function"], "s");
    assert_eq!(f[0]["line"], 1);
    assert_eq!(ev["provisional"], true);
    // Server-side scrubbing happened before the durable write.
    assert_eq!(ev["raw"]["exception"]["values"][0]["message"], "Offer for listing L-42 exceeds the limit (contact [email])");
    assert_eq!(ev["raw"]["exception"]["values"][0]["stack"]["frames"][0]["file"], BUNDLE_URL);
    let provisional_issue = ev["issue_id"].as_str().unwrap().to_string();

    let status = h.get(&format!("/artifact-sets/{set}")).await;
    assert_eq!(status["data"]["status"], "missing");

    // --- artifact arrives later: waiting event is reprocessed --------------------------------
    let done = h.upload_set(&h.a, js_manifest(set), &js_files()).await;
    assert_eq!(done["status"], "ready");
    assert_eq!(done["reprocess_queued"], 1);
    h.drain().await;

    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "symbolicated", "derived: {}", ev["derived"]);
    assert_eq!(ev["derived_version"], 2);
    let f = frames(&ev);
    // Golden: the throw is on line 16 of offer.ts, called from submitOffer (app.ts:4), from run (app.ts:10).
    assert_eq!((f[0]["file"].as_str(), f[0]["line"].as_u64(), f[0]["function"].as_str()), (Some("src/offer.ts"), Some(16), Some("validateOffer")));
    assert_eq!((f[1]["file"].as_str(), f[1]["line"].as_u64(), f[1]["function"].as_str()), (Some("src/app.ts"), Some(4), Some("submitOffer")));
    assert_eq!((f[2]["file"].as_str(), f[2]["line"].as_u64(), f[2]["function"].as_str()), (Some("src/app.ts"), Some(10), Some("run")));
    assert!(f[0]["context"]["line"].as_str().unwrap().contains("throw new OfferLimitError"));
    assert_eq!(f[0]["in_app"], true);
    // Evidence: the frame names the exact artifact that resolved it; raw frame is preserved.
    let map_sha = sha256(&js_files()[0].1);
    assert_eq!(f[0]["artifact"], map_sha.as_str());
    assert_eq!(f[0]["raw"]["column"], 316);
    assert_eq!(ev["derived"]["artifacts"][0]["resolution"], "resolved");

    // --- grouping reconciled: exactly one occurrence, moved to a non-provisional issue ---------
    assert_eq!(ev["provisional"], false);
    let issue = ev["issue_id"].as_str().unwrap().to_string();
    assert_ne!(issue, provisional_issue);
    let detail = h.get(&format!("/issues/{issue}")).await;
    assert_eq!(detail["data"]["occurrence_count"], 1);
    assert_eq!(detail["data"]["culprit"], "src/offer.ts#validateOffer");
    // The provisional issue's URL keeps working: it aliases to where its event went.
    let alias = h.get(&format!("/issues/{provisional_issue}")).await;
    assert_eq!(alias["data"]["id"], issue.as_str());
    assert_eq!(h.count("SELECT count(*) FROM issue_occurrences").await, 1);
    assert_eq!(h.count("SELECT count(*) FROM error_event_waits").await, 0);
    // The per-release rollup followed the move: nothing left on the provisional issue.
    assert_eq!(h.count("SELECT count(*) FROM release_issues WHERE occurrences = 1 AND sessions = 1").await, 1);
    assert_eq!(h.count("SELECT COALESCE(sum(occurrences) + sum(sessions), -1)::bigint FROM release_issues WHERE occurrences <> 1").await, 0);
    let list = h.get("/issues").await;
    assert_eq!(list["data"].as_array().unwrap().len(), 1);

    // Session rollup happened once despite two processing runs.
    assert_eq!(h.count("SELECT event_count FROM sessions").await, 1);
    assert_eq!(h.count("SELECT error_count FROM sessions").await, 1);
}

#[tokio::test]
async fn ack_loss_retry_creates_one_occurrence() {
    let h = Harness::start().await;
    let set = "web-build-0002";
    h.upload_set(&h.a, js_manifest(set), &js_files()).await;
    let (a, b) = (Uuid::now_v7(), Uuid::now_v7());

    // First attempt commits; pretend the ACK never reached the client.
    let first = h.ingest(vec![js_error(a, set), js_error(b, set)], json!({})).await;
    assert!(first["results"].as_array().unwrap().iter().all(|r| r["status"] == "accepted"));
    // Client retries the same events (plus a new one) before and after processing.
    let c = Uuid::now_v7();
    let retry = h.ingest(vec![js_error(a, set), js_error(b, set), js_error(c, set)], json!({})).await;
    let statuses: Vec<&str> = retry["results"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
    assert_eq!(statuses, ["duplicate", "duplicate", "accepted"]);
    h.drain().await;
    let again = h.ingest(vec![js_error(a, set)], json!({})).await;
    assert_eq!(again["results"][0]["status"], "duplicate");
    h.drain().await;

    assert_eq!(h.count("SELECT count(*) FROM events").await, 3);
    assert_eq!(h.count("SELECT count(*) FROM error_events").await, 3);
    assert_eq!(h.count("SELECT count(*) FROM issue_occurrences").await, 3);
    assert_eq!(h.count("SELECT count(*) FROM issues").await, 1);
    assert_eq!(h.count("SELECT occurrence_count FROM issues").await, 3);
    assert_eq!(h.count("SELECT count(*) FROM jobs").await, 0);
    assert_eq!(h.event(&a.to_string()).await["symbolication_status"], "symbolicated");
}

#[tokio::test]
async fn worker_crash_after_claim_is_recovered_without_double_effects() {
    let h = Harness::start().await;
    let set = "web-build-0003";
    h.upload_set(&h.a, js_manifest(set), &js_files()).await;
    let id = Uuid::now_v7();
    h.ingest(vec![js_error(id, set)], json!({})).await;

    // Worker A claims and "dies" before doing anything.
    let claimed = h.db.claim_jobs("worker-a-dead", 10, 30.0).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(h.drain().await.completed, 0, "a leased job must not be claimable by another worker");

    // Lease expires → recovery re-queues it → worker B completes it.
    sqlx::query("UPDATE jobs SET lease_expires_at = now() - interval '1 second'").execute(h.db.pool()).await.unwrap();
    assert_eq!(h.db.recover_stale_jobs().await.unwrap(), 1);
    // Three jobs: the event, then the release evaluation and the causal examination it queued.
    assert_eq!(h.drain().await.completed, 3);

    // Zombie worker A wakes up and tries to finish with its stale lease: refused, no effects.
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    let zombie_ok = argus_storage_postgres::jobs::complete_in_tx(&mut tx, &claimed[0], "worker-a-dead").await.unwrap();
    assert!(!zombie_ok);
    drop(tx);
    assert!(!h.db.fail_job(&claimed[0], "worker-a-dead", "late failure", 1.0).await.unwrap());

    assert_eq!(h.count("SELECT count(*) FROM issue_occurrences").await, 1);
    assert_eq!(h.count("SELECT occurrence_count FROM issues").await, 1);
    assert_eq!(h.count("SELECT event_count FROM sessions").await, 1);
    assert_eq!(h.event(&id.to_string()).await["symbolication_status"], "symbolicated");
}

#[tokio::test]
async fn poison_job_is_dead_lettered_and_does_not_block_others() {
    let h = Harness::start().await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    argus_storage_postgres::jobs::enqueue(&mut tx, h.a.tenant_id, Some(h.a.project_id), "process_event", json!({"garbage": true}), None).await.unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE jobs SET max_attempts = 2").execute(h.db.pool()).await.unwrap();

    let id = Uuid::now_v7();
    h.ingest(vec![json!({"event_id": id, "kind": "domain", "name": "offer.submit.started", "occurred_at": now_iso()})], json!({})).await;
    let first = h.drain().await;
    assert_eq!((first.completed, first.failed), (1, 1));
    // Retry is scheduled with backoff; force it due, fail again → dead.
    sqlx::query("UPDATE jobs SET run_at = now()").execute(h.db.pool()).await.unwrap();
    assert_eq!(h.drain().await.failed, 1);
    let q = h.db.queue_stats().await.unwrap();
    assert_eq!((q.queued, q.running, q.dead), (0, 0, 1));
}

// ---------------------------------------------------------------------------------------------
// Native (KSCrash report + dSYM)
// ---------------------------------------------------------------------------------------------

fn native_expected() -> Value {
    serde_json::from_slice(&std::fs::read(fixtures().join("native/expected.json")).unwrap()).unwrap()
}

fn hex_u64(s: &str) -> u64 {
    u64::from_str_radix(s.trim_start_matches("0x"), 16).unwrap()
}

/// A KSCrash 3.x report whose addresses are the fixture binary's, slid by an ASLR offset.
fn kscrash_event(event_id: Uuid, uuid: &str, slide: u64) -> Value {
    let exp = native_expected();
    let load = hex_u64(exp["load_address"].as_str().unwrap());
    let image = load + slide;
    let pc = hex_u64(exp["crash_pc"].as_str().unwrap()) + slide;
    let ret = hex_u64(exp["return_address"].as_str().unwrap()) + slide;
    json!({
        "event_id": event_id, "kind": "crash", "occurred_at": now_iso(), "platform": "ios", "release": "app@1.2.0+34",
        "session_id": "0193b2c4-0000-7000-8000-00000000bbbb", "process_run_id": "0193b2c4-0000-7000-8000-00000000cccc",
        "crash_context": { "context_revision": 17, "identity_epoch": 3, "collector_report_id": "R-1", "installation_id": "I-1", "uncertain": false },
        "report": { "format": "kscrash_json", "version": "3.9.0", "payload": {
            "report": { "id": "R-1", "version": "3.9.0", "type": "standard" },
            "system": { "CFBundleExecutable": "fixture" },
            "binary_images": [
                { "cpu_type": 16777228u64, "cpu_subtype": 0, "image_addr": image, "image_size": 65536, "uuid": uuid,
                  "name": "/var/containers/Bundle/Application/7B1C/fixture.app/fixture" },
                { "cpu_type": 16777228u64, "cpu_subtype": 2, "image_addr": 6_900_000_000u64, "image_size": 4096,
                  "uuid": "AAAAAAAA-0000-0000-0000-000000000001", "name": "/usr/lib/system/libsystem_kernel.dylib" }
            ],
            "crash": {
                "error": { "type": "mach", "address": 0, "mach": { "exception_name": "EXC_BAD_ACCESS", "code_name": "KERN_INVALID_ADDRESS" }, "signal": { "name": "SIGSEGV" } },
                "threads": [{ "index": 0, "crashed": true, "backtrace": { "contents": [
                    { "instruction_addr": pc, "object_addr": image, "object_name": "fixture" },
                    { "instruction_addr": ret, "object_addr": image, "object_name": "fixture" },
                    { "instruction_addr": 6_900_000_100u64, "object_addr": 6_900_000_000u64, "object_name": "libsystem_kernel.dylib", "symbol_name": "start" }
                ]}}]
            }
        }}
    })
}

fn dsym_manifest(set: &str, declared_uuid: &str) -> Value {
    json!({
        "schema_version": 1, "artifact_set_id": set, "platform": "ios", "release": "app@1.2.0+34",
        "files": [{ "kind": "dsym", "name": "fixture.app.dSYM/Contents/Resources/DWARF/fixture", "sha256": "", "size": 0,
                    "debug_ids": [{ "debug_id": declared_uuid, "arch": "arm64" }] }]
    })
}

fn dsym_bytes() -> Vec<u8> {
    std::fs::read(fixtures().join("native/fixture.dwarf")).unwrap()
}

#[tokio::test]
async fn kscrash_report_resolves_with_exact_dsym_including_inlines() {
    let h = Harness::start().await;
    let exp = native_expected();
    let uuid = exp["uuid"].as_str().unwrap();
    let dsym_name = "fixture.app.dSYM/Contents/Resources/DWARF/fixture";
    let done = h.upload_set(&h.a, dsym_manifest("ios-build-34", uuid), &[(dsym_name, dsym_bytes())]).await;
    assert_eq!(done["files"][0]["debug_ids"][0]["debug_id"], uuid.replace('-', "").to_lowercase());

    let id = Uuid::now_v7();
    // A realistic ASLR slide: the result must not depend on where the image was loaded.
    h.ingest(vec![kscrash_event(id, uuid, 0x4f0_0000)], json!({})).await;
    h.drain().await;

    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "symbolicated", "derived: {}", ev["derived"]);
    let f = frames(&ev);
    // Reference: `atos -i` (fixtures/native/expected.json):
    //   crash pc       → read_through (crash.c:5) inlined into argus_fixture_crash (crash.c:9)
    //   return addr -1 → argus_fixture_caller (crash.c:14)
    let got: Vec<(String, u64, bool)> =
        f.iter().take(3).map(|x| (x["function"].as_str().unwrap().to_string(), x["line"].as_u64().unwrap_or(0), x["inlined"] == true)).collect();
    assert_eq!(got, [("read_through".to_string(), 5, true), ("argus_fixture_crash".to_string(), 9, false), ("argus_fixture_caller".to_string(), 14, false)]);
    assert!(f[0]["file"].as_str().unwrap().ends_with("crash.c"));
    assert_eq!(f[0]["in_app"], true);
    // System frame: no dSYM expected, collector's symbol kept, not counted as missing.
    assert_eq!(f[3]["status"], "not_applicable");
    assert_eq!(f[3]["function"], "start");
    assert_eq!(ev["derived"]["crash"]["signal"], "SIGSEGV");
    assert_eq!(ev["derived"]["crash"]["classification"], "crash");
    assert_eq!(ev["derived"]["exceptions"][0]["type"], "EXC_BAD_ACCESS");

    let issue = h.get(&format!("/issues/{}", ev["issue_id"].as_str().unwrap())).await;
    assert_eq!(issue["data"]["level"], "fatal");
    assert_eq!(h.count("SELECT count(*) FROM sessions WHERE crashed").await, 1);
}

#[tokio::test]
async fn wrong_or_missing_dsym_never_yields_source_lines() {
    let h = Harness::start().await;
    let exp = native_expected();
    let real_uuid = exp["uuid"].as_str().unwrap();
    let other_uuid = "11111111-2222-3333-4444-555555555555";
    let dsym_name = "fixture.app.dSYM/Contents/Resources/DWARF/fixture";

    // Declaring a debug id the file does not contain is rejected at upload.
    let manifest = dsym_manifest("ios-build-wrong", other_uuid);
    let bytes = dsym_bytes();
    let mut m = manifest.clone();
    m["files"][0]["sha256"] = json!(sha256(&bytes));
    m["files"][0]["size"] = json!(bytes.len());
    let res = h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&m).send().await.unwrap();
    assert_eq!(res.status(), 201);
    let res = h
        .http
        .put(h.url(&format!("/v1/artifact-sets/ios-build-wrong/files/{}", sha256(&bytes))))
        .bearer_auth(&h.a.upload_key)
        .body(bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 422);
    assert_eq!(res.json::<Value>().await.unwrap()["error"]["code"], "debug_id_mismatch");
    let res = h.http.post(h.url("/v1/artifact-sets/ios-build-wrong/finalize")).bearer_auth(&h.a.upload_key).send().await.unwrap();
    assert_eq!(res.status(), 409);

    // The real dSYM is uploaded, but the crash comes from a different build (other UUID).
    h.upload_set(&h.a, dsym_manifest("ios-build-34", real_uuid), &[(dsym_name, bytes)]).await;
    let id = Uuid::now_v7();
    h.ingest(vec![kscrash_event(id, other_uuid, 0x4f0_0000)], json!({})).await;
    h.drain().await;
    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "missing_artifact");
    let f = frames(&ev);
    assert_eq!(f[0]["status"], "missing_artifact");
    assert!(f[0]["line"].is_null() && f[0]["file"].is_null(), "no source location may be invented: {}", f[0]);
    assert_eq!(ev["derived"]["waiting_on"][0], format!("debug:{}", other_uuid.replace('-', "")));

    // Corrupted body under the right hash claim is refused.
    let res =
        h.http.put(h.url(&format!("/v1/artifact-sets/ios-build-34/files/{}", "ab".repeat(32)))).bearer_auth(&h.a.upload_key).body("junk").send().await.unwrap();
    assert_eq!(res.status(), 404);
}

// ---------------------------------------------------------------------------------------------
// Android (uncaught handler record + R8 mapping, exit-info dedup)
// ---------------------------------------------------------------------------------------------

fn android_event(event_id: Uuid, set: &str, source_file: &str) -> Value {
    json!({
        "event_id": event_id, "kind": "crash", "occurred_at": now_iso(), "platform": "android", "release": "app@1.2.0+34",
        "artifact_set_id": set, "session_id": "0193b2c4-0000-7000-8000-00000000dddd",
        "report": { "format": "argus_android_uncaught", "version": "1", "payload": {
            "thread": { "name": "main", "id": 2 },
            "exceptions": [{ "class": "a.c", "message": "limit", "frames": [
                { "class": "a.a", "method": "a", "file": source_file, "line": 1 },
                { "class": "a.b", "method": "b", "file": source_file, "line": 2 },
                { "class": "android.os.Handler", "method": "dispatchMessage", "file": "Handler.java", "line": 99 }
            ]}]
        }}
    })
}

fn r8_manifest(set: &str) -> Value {
    json!({ "schema_version": 1, "artifact_set_id": set, "platform": "android", "release": "app@1.2.0+34",
            "files": [{ "kind": "proguard", "name": "mapping.txt", "sha256": "", "size": 0 }] })
}

#[tokio::test]
async fn android_r8_mapping_resolves_inline_frames() {
    let h = Harness::start().await;
    let mapping = std::fs::read(fixtures().join("android/mapping.txt")).unwrap();
    h.upload_set(&h.a, r8_manifest("android-build-34"), &[("mapping.txt", mapping.clone())]).await;

    let id = Uuid::now_v7();
    h.ingest(vec![android_event(id, "android-build-34", "SourceFile")], json!({})).await;
    h.drain().await;
    let ev = h.event(&id.to_string()).await;
    assert_eq!(ev["symbolication_status"], "symbolicated", "derived: {}", ev["derived"]);
    let f = frames(&ev);
    let got: Vec<(String, String, u64, bool)> = f
        .iter()
        .map(|x| {
            (x["module"].as_str().unwrap().to_string(), x["function"].as_str().unwrap().to_string(), x["line"].as_u64().unwrap_or(0), x["inlined"] == true)
        })
        .collect();
    assert_eq!(
        got,
        [
            ("com.example.offer.OfferRepository".to_string(), "validate".to_string(), 42, true),
            ("com.example.offer.OfferRepository".to_string(), "submit".to_string(), 27, false),
            ("com.example.offer.OfferViewModel".to_string(), "onSubmitClicked".to_string(), 16, false),
            ("android.os.Handler".to_string(), "dispatchMessage".to_string(), 99, false),
        ]
    );
    assert_eq!(f[0]["file"], "OfferRepository.kt");
    assert_eq!(f[3]["status"], "not_applicable");
    assert_eq!(ev["derived"]["exceptions"][0]["type"], "com.example.offer.OfferLimitException");

    // A frame that proves it was built with another mapping (r8-map-id) rejects this mapping.
    let other = Uuid::now_v7();
    h.ingest(vec![android_event(other, "android-build-34", "r8-map-id-deadbeef")], json!({})).await;
    h.drain().await;
    let ev = h.event(&other.to_string()).await;
    assert_eq!(ev["symbolication_status"], "invalid_artifact");
    assert_eq!(frames(&ev)[0]["module"], "a.a", "obfuscated names must be left as they are");

    // Garbage is not accepted as a mapping.
    let bad = b"this is not a mapping file\n".to_vec();
    let mut m = r8_manifest("android-build-bad");
    m["files"][0]["sha256"] = json!(sha256(&bad));
    m["files"][0]["size"] = json!(bad.len());
    h.http.post(h.url("/v1/artifact-sets")).bearer_auth(&h.a.upload_key).json(&m).send().await.unwrap();
    let res =
        h.http.put(h.url(&format!("/v1/artifact-sets/android-build-bad/files/{}", sha256(&bad)))).bearer_auth(&h.a.upload_key).body(bad).send().await.unwrap();
    assert_eq!(res.status(), 422);
    assert_eq!(res.json::<Value>().await.unwrap()["error"]["code"], "unsupported_mapping");
}

#[tokio::test]
async fn exit_info_for_an_already_captured_crash_is_not_a_second_occurrence() {
    let h = Harness::start().await;
    let crash = Uuid::now_v7();
    h.ingest(vec![android_event(crash, "android-build-none", "SourceFile")], json!({})).await;
    let exit = |id: Uuid, reason: &str, matched: Value| {
        json!({ "event_id": id, "kind": "crash", "occurred_at": now_iso(), "platform": "android",
                "session_id": "0193b2c4-0000-7000-8000-00000000dddd",
                "report": { "format": "android_exit_info", "version": "1", "payload": { "reason": reason, "pid": 1234, "matched_uncaught_event_id": matched } } })
    };
    let (dup, lowmem, anr) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    h.ingest(vec![exit(dup, "CRASH", json!(crash)), exit(lowmem, "LOW_MEMORY", Value::Null), exit(anr, "ANR", Value::Null)], json!({})).await;
    h.drain().await;

    // One crash occurrence + one ANR occurrence. The matched exit record and the low-memory kill
    // are observations: on the timeline, not issues, not "crashed".
    assert_eq!(h.count("SELECT count(*) FROM issue_occurrences").await, 2);
    assert!(h.event(&dup.to_string()).await["issue_id"].is_null());
    assert!(h.event(&lowmem.to_string()).await["issue_id"].is_null());
    assert_eq!(h.event(&lowmem.to_string()).await["derived"]["crash"]["classification"], "observation");
    assert!(h.event(&anr.to_string()).await["issue_id"].is_string());
    assert_eq!(h.count("SELECT count(*) FROM events").await, 4);
    assert_eq!(h.count("SELECT event_count FROM sessions").await, 4);
}

/// React Native reports a fatal JS error twice: the JS error event, and a native report that
/// only wraps it (iOS `RCTFatalException`, Android `JavascriptException`). One failure, one issue —
/// also when the native report was processed first and is reclassified on reprocess.
#[tokio::test]
async fn native_wrapper_of_a_fatal_js_error_is_not_a_second_issue() {
    let h = Harness::start().await;
    let run = "0193b2c4-0000-7000-8000-00000000f001";
    let wrapper = |id: Uuid, run: &str| {
        json!({ "event_id": id, "kind": "crash", "occurred_at": now_iso(), "platform": "android", "process_run_id": run,
                "report": { "format": "argus_android_uncaught", "version": "1", "payload": { "thread": { "name": "expo-updates-error-recovery" },
                    "exceptions": [{ "class": "com.facebook.react.common.JavascriptException", "message": "Error: boom", "frames": [] }] } } })
    };
    let js_fatal = |run: &str| {
        json!({ "event_id": Uuid::now_v7(), "kind": "error", "occurred_at": now_iso(), "platform": "android", "process_run_id": run,
                "exception": { "fatal": true, "mechanism": "errorutils", "values": [{ "type": "Error", "message": "boom" }] } })
    };
    // Native report arrives first (alone): it is the only record, so it counts.
    let first = Uuid::now_v7();
    h.ingest(vec![wrapper(first, run)], json!({})).await;
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM issue_occurrences").await, 1);
    // The JS event of the same run shows up; reprocessing takes the wrapper's occurrence back.
    h.ingest(vec![js_fatal(run)], json!({})).await;
    h.drain().await;
    let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
    argus_storage_postgres::errors::enqueue_reprocess_all(&mut tx, h.a.tenant_id, h.a.project_id, None).await.unwrap();
    tx.commit().await.unwrap();
    h.drain().await;
    assert_eq!(h.count("SELECT count(*) FROM issue_occurrences").await, 1);
    assert_eq!(h.get("/issues").await["data"].as_array().unwrap().len(), 1, "only the JS error remains an issue");
    assert_eq!(h.event(&first.to_string()).await["derived"]["crash"]["classification"], "observation");
    // A wrapper whose JS event never arrived (other run) stays a crash: the failure is not lost.
    let lonely = Uuid::now_v7();
    h.ingest(vec![wrapper(lonely, "0193b2c4-0000-7000-8000-00000000f002")], json!({})).await;
    h.drain().await;
    assert_eq!(h.event(&lonely.to_string()).await["derived"]["crash"]["classification"], "crash");
    assert_eq!(h.get("/issues").await["data"].as_array().unwrap().len(), 2);
}

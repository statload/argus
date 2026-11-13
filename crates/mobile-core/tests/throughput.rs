//! Cost of the JSON-in / JSON-out interface, measured (ADR 0009 quotes these numbers).
//! Not a pass/fail test:
//!
//! ```sh
//! cargo test -p argus-mobile-core --release --test throughput -- --ignored --nocapture
//! ```

use std::time::Instant;

use argus_core::api;
use argus_core::ops::{Status, op};

fn time(label: &str, bytes: usize, rounds: u32, mut f: impl FnMut()) {
    f(); // warm up: lazy pattern compilation is not part of the steady state
    let start = Instant::now();
    for _ in 0..rounds {
        f();
    }
    let per_call = start.elapsed() / rounds;
    let mb_s = bytes as f64 / per_call.as_secs_f64() / 1e6;
    println!("{label:<44} {:>9.1} µs/call  {bytes:>7} B  {mb_s:>7.1} MB/s", per_call.as_secs_f64() * 1e6);
}

fn typical_event() -> String {
    let frames: Vec<String> = (0..30)
        .map(|i| {
            format!(r#"{{"function":"component{i}","file":"https://app.example/_next/static/chunks/app-{i}.js?v=1","line":{i},"column":53211,"in_app":true}}"#)
        })
        .collect();
    format!(
        r#"{{"event_id":"00000000-0000-4000-8000-000000000001","kind":"error","occurred_at":"2026-11-12T10:00:00.000Z","session_id":"s","release":"app@1.2.0+34","platform":"ios","attributes":{{"route":"/offers/987654/edit","user":{{"email":"a@b.co","note":"call +90 532 123 45 67"}},"token":"secret","count":3,"url":"https://api.example.com/v1/users/42?x=1"}},"exception":{{"handled":false,"values":[{{"type":"TypeError","message":"undefined is not a function (GET https://api.example.com/v1/users/42)","stack":{{"format":"js","frames":[{}]}}}}]}}}}"#,
        frames.join(",")
    )
}

/// Shaped like a KSCrash report: threads with backtraces, binary images, registers.
fn crash_report(threads: usize) -> String {
    let frame = |i: usize| {
        format!(
            r#"{{"instruction_addr":{},"object_addr":4366434304,"object_name":"MyApp","symbol_addr":{},"symbol_name":"-[OfferViewController submit:]"}}"#,
            4_366_500_000u64 + i as u64 * 64,
            4_366_499_000u64 + i as u64
        )
    };
    let thread = |t: usize| {
        let frames: Vec<String> = (0..40).map(frame).collect();
        format!(
            r#"{{"index":{t},"crashed":{},"backtrace":{{"contents":[{}],"skipped":0}},"registers":{{"basic":{{"x0":0,"x1":4366434304,"pc":4366500000,"sp":6093385728}}}}}}"#,
            t == 0,
            frames.join(",")
        )
    };
    let threads: Vec<String> = (0..threads).map(thread).collect();
    let images: Vec<String> = (0..60).map(|i| format!(r#"{{"image_addr":{},"image_size":1234567,"name":"/private/var/containers/Bundle/Application/11111111-2222-3333-4444-555555555555/MyApp.app/Frameworks/Lib{i}.framework/Lib{i}","uuid":"E5B0A378-2F3D-3B6C-9D8E-0123456789AB","cpu_type":16777228}}"#, 4_366_434_304u64 + i as u64 * 0x10_0000)).collect();
    format!(
        r#"{{"event_id":"00000000-0000-4000-8000-000000000002","occurred_at":"2026-11-12T09:59:59.000Z","process_run_id":"run","platform":"ios","report":{{"format":"kscrash_json","version":"3.6.0","payload":{{"crash":{{"error":{{"type":"mach","mach":{{"exception_name":"EXC_BAD_ACCESS"}}}},"threads":[{}]}},"binary_images":[{}],"system":{{"system_version":"19.1","machine":"iPhone17,1"}},"user":{{"argus_process_run_id":"run"}}}}}},"crash_context":{{"collector_report_id":"r","installation_id":"i","uncertain":false}}}}"#,
        threads.join(","),
        images.join(",")
    )
}

#[test]
#[ignore = "measurement, run on demand"]
fn measure() {
    let event = typical_event();
    let request = format!(r#"{{"event":{event}}}"#);
    time("scrub: typical error event (30 frames)", request.len(), 2000, || {
        assert_eq!(api::invoke(op::SCRUB_EVENT, request.as_bytes()).0, Status::Ok);
    });
    time("  of which JSON parse + serialize only", request.len(), 2000, || {
        let v = argus_core::json::parse(&request).expect("json");
        assert!(!v.to_json().is_empty());
    });

    let dir = std::env::temp_dir().join(format!("argus-core-throughput-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let config = format!(r#"{{"sdk":{{"name":"t","version":"0"}},"path":"{}","sync":"never"}}"#, dir.join("queue.log").display());
    let (status, handle, out) = api::open(config.as_bytes());
    assert_eq!(status, Status::Ok, "{out}");

    // A new event id per call: re-putting one id would measure compaction of its dead copies.
    let mut n = 0u64;
    let mut fresh = |json: &str, id: &str| {
        n += 1;
        json.replace(id, &format!("00000000-0000-4000-9000-{n:012}"))
    };
    let enqueue = format!(r#"{{"event":{event},"now_ms":1794477600000,"mono_ms":1}}"#);
    time("scrub + fit + append to the log (no fsync)", enqueue.len(), 2000, || {
        let request = fresh(&enqueue, "00000000-0000-4000-8000-000000000001");
        assert_eq!(api::call(handle, op::ENQUEUE_EVENT, request.as_bytes()).0, Status::Ok);
    });
    for threads in [8, 60] {
        let report = crash_report(threads);
        let request = format!(r#"{{"report":{report},"now_ms":1794477600000,"mono_ms":1}}"#);
        time(&format!("crash report, {threads} threads: scrub + enqueue"), request.len(), 100, || {
            let request = fresh(&request, "00000000-0000-4000-8000-000000000002");
            let (status, out) = api::call(handle, op::ENQUEUE_CRASH_REPORT, request.as_bytes());
            assert_eq!(status, Status::Ok, "{out}");
            assert!(out.contains("queued"), "{out}");
        });
    }
    time("peek a 50 event batch", 0, 500, || {
        assert_eq!(api::call(handle, op::QUEUE_PEEK, br#"{"maxEvents":50,"maxBytes":262144}"#).0, Status::Ok);
    });
    assert_eq!(api::close(handle), Status::Ok);
    let _ = std::fs::remove_dir_all(&dir);
}

//! The C ABI under hostile input: whatever bytes, operation and handle a caller passes, every
//! entry point returns a status code — it never panics across the boundary, never aborts, and
//! never reports `ARGUS_PANIC` / `ARGUS_POISONED` (either would be a bug in the core).
//!
//! Inputs are generated from a fixed seed: random bytes, random JSON built from the request
//! vocabulary, and valid requests with bytes flipped, cut, inserted and duplicated.

use std::path::PathBuf;

use argus_core::ffi::{ArgusCoreBuffer, argus_core_abi_version, argus_core_buffer_free, argus_core_call, argus_core_close, argus_core_invoke, argus_core_open};
use argus_core::json;
use argus_core::ops::op;

const OK: i32 = 0;
const INVALID_ARGUMENT: i32 = 1;
const INVALID_HANDLE: i32 = 5;
const INPUT_TOO_LARGE: i32 = 8;
const POISONED: i32 = 9;

fn empty() -> ArgusCoreBuffer {
    ArgusCoreBuffer { ptr: std::ptr::null_mut(), len: 0, cap: 0 }
}

/// Copies the output out and returns the buffer to the core.
fn take(buffer: ArgusCoreBuffer) -> Option<String> {
    if buffer.ptr.is_null() {
        return None;
    }
    // SAFETY: a non-null buffer was written by the core and is freed exactly once, below.
    let text = unsafe { String::from_utf8(std::slice::from_raw_parts(buffer.ptr, buffer.len).to_vec()) }.expect("output is UTF-8");
    unsafe { argus_core_buffer_free(buffer) };
    Some(text)
}

fn invoke(operation: u32, input: &[u8]) -> (i32, Option<String>) {
    let mut out = empty();
    // SAFETY: `input` is a live slice and `out` a valid buffer slot.
    let status = unsafe { argus_core_invoke(operation, input.as_ptr(), input.len(), &mut out) };
    (status, take(out))
}

fn call(handle: u64, operation: u32, input: &[u8]) -> (i32, Option<String>) {
    let mut out = empty();
    // SAFETY: as in `invoke`.
    let status = unsafe { argus_core_call(handle, operation, input.as_ptr(), input.len(), &mut out) };
    (status, take(out))
}

fn open(config: &[u8]) -> (i32, u64, Option<String>) {
    let mut out = empty();
    let mut handle = 0u64;
    // SAFETY: as in `invoke`; `handle` is a valid slot.
    let status = unsafe { argus_core_open(config.as_ptr(), config.len(), &mut handle, &mut out) };
    (status, handle, take(out))
}

/// Every response, success or failure, is JSON; a failure carries `error`.
fn check(status: i32, out: Option<String>, what: &str) {
    assert!((OK..POISONED).contains(&status), "{what}: status {status} ({out:?})");
    match out {
        Some(text) => {
            let parsed = json::parse(&text).unwrap_or_else(|e| panic!("{what}: response is not JSON ({e}): {text}"));
            assert_eq!(parsed.get("error").is_some(), status != OK, "{what}: {text}");
        }
        None => assert_eq!(status, OK, "{what}: a failure without a message"),
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const WORDS: [&str; 44] = [
    "event",
    "report",
    "options",
    "events",
    "records",
    "ids",
    "outcome",
    "sdk",
    "event_id",
    "kind",
    "occurred_at",
    "name",
    "attributes",
    "exception",
    "values",
    "type",
    "message",
    "stack",
    "frames",
    "file",
    "raw",
    "component_stack",
    "payload",
    "now_ms",
    "mono_ms",
    "batch_id",
    "sent_at",
    "max_bytes",
    "maxEvents",
    "maxBytes",
    "now",
    "random",
    "status",
    "body",
    "retry_after",
    "timeout",
    "scrub",
    "ignore_backoff",
    "timer",
    "id",
    "priority",
    "bytes",
    "createdAt",
    "expiresAt",
];

const STRINGS: [&str; 22] = [
    "",
    "crash",
    "error",
    "domain",
    "response",
    "network_error",
    "2026-11-12T10:00:00.000Z",
    "a@b.co",
    "Bearer abcdefgh1234",
    "https://u:p@h/users/42?x=1",
    "4111 1111 1111 1111",
    "+90 532 123 45 67",
    "10000000146",
    "00000000-0000-4000-8000-000000000001",
    "eyJhbGci.eyJzdWIi.SflKxwRJ",
    "{\"results\":[{\"event_id\":\"e1\",\"status\":\"accepted\"}]}",
    "😀",
    "\u{feff}\u{a0}\u{2028}",
    "__proto__",
    "duplicate",
    "120",
    "Thu, 12 Nov 2026 10:00:30 GMT",
];

fn random_json(rng: &mut Rng, depth: usize, out: &mut String) {
    match rng.below(if depth > 5 { 6 } else { 10 }) {
        0 => out.push_str("null"),
        1 => out.push_str(rng.pick(&["true", "false"])),
        2 => out.push_str(rng.pick(&["0", "1", "-1", "3", "200", "413", "1e21", "1e999", "0.5", "1794477600000", "-0", "64", "1e300", "2.5e-9"])),
        3..=5 => json::write_string(&rng.pick(&STRINGS).repeat(*rng.pick(&[1, 1, 1, 3, 300])), out),
        6 | 7 => {
            out.push('[');
            for i in 0..rng.below(5) {
                if i > 0 {
                    out.push(',');
                }
                random_json(rng, depth + 1, out);
            }
            out.push(']');
        }
        _ => {
            out.push('{');
            for i in 0..rng.below(7) {
                if i > 0 {
                    out.push(',');
                }
                json::write_string(rng.pick(&WORDS), out);
                out.push(':');
                random_json(rng, depth + 1, out);
            }
            out.push('}');
        }
    }
}

/// Well-formed requests for every operation: the starting points for mutation.
fn valid_requests() -> Vec<(u32, String)> {
    let event = r#"{"event_id":"00000000-0000-4000-8000-000000000001","kind":"error","occurred_at":"2026-11-12T10:00:00.000Z","name":"n","trace_id":"4bf92f3577b34da6a3ce929d0e0e4736","attributes":{"password":"x","note":"a@b.co","deep":{"a":{"b":{"c":{"d":{"e":1}}}}}},"exception":{"values":[{"type":"E","message":"card 4111 1111 1111 1111","stack":{"format":"js","frames":[{"file":"a.js?v=1","line":1}],"raw":"at a (a.js:1:1)"}}],"component_stack":"at X"}}"#;
    let report = r#"{"event_id":"00000000-0000-4000-8000-000000000002","occurred_at":"2026-11-12T09:59:59.000Z","disposition":"duplicate","duplicate_of_event_id":"p","report":{"format":"android_exit_info","version":"1","payload":{"reason":"CRASH_NATIVE","token":"t"}}}"#;
    let record = format!(
        r#"{{"id":"00000000-0000-4000-8000-000000000001","kind":"error","priority":2,"bytes":100,"createdAt":1794477600000,"expiresAt":1794477700000,"event":{event}}}"#
    );
    vec![
        (op::SCRUB_EVENT, format!(r#"{{"event":{event},"options":{{"extraSensitiveKeys":["note"],"attributeAllowlist":{{"n":["note"]}}}}}}"#)),
        (op::FIT_EVENT, format!(r#"{{"event":{event},"max_bytes":200}}"#)),
        (op::CRASH_EVENT, format!(r#"{{"report":{report},"environment":"production"}}"#)),
        (op::BUILD_BATCH, format!(r#"{{"events":[{event},{event}],"batch_id":"b","sdk":{{"name":"t","version":"0"}},"sent_at":"2026-11-12T10:00:01.000Z"}}"#)),
        (op::ENQUEUE_EVENT, format!(r#"{{"event":{event},"now_ms":1794477600000,"mono_ms":10}}"#)),
        (op::ENQUEUE_CRASH_REPORT, format!(r#"{{"report":{report},"now_ms":1794477600000,"mono_ms":10}}"#)),
        (op::QUEUE_PUT, format!(r#"{{"records":[{record}]}}"#)),
        (op::QUEUE_PEEK, r#"{"maxEvents":50,"maxBytes":262144}"#.to_owned()),
        (op::QUEUE_REMOVE, r#"{"ids":["00000000-0000-4000-8000-000000000001","x"]}"#.to_owned()),
        (op::QUEUE_SIZE, "{}".to_owned()),
        (op::QUEUE_PRUNE, r#"{"now":1794477600000,"maxBytes":1000,"maxEvents":3}"#.to_owned()),
        (op::FLUSH_NEXT, r#"{"now_ms":1794477600000,"mono_ms":10,"batch_id":"b1","ignore_backoff":true,"timer":true}"#.to_owned()),
        (
            op::FLUSH_RESULT,
            r#"{"now_ms":1794477600000,"mono_ms":10,"random":0.5,"outcome":{"type":"response","status":200,"body":"{\"results\":[{\"event_id\":\"00000000-0000-4000-8000-000000000001\",\"status\":\"accepted\"}]}"}}"#.to_owned(),
        ),
        (op::FLUSH_RESULT, r#"{"now_ms":1794477600000,"mono_ms":10,"random":0.5,"outcome":{"type":"response","status":503,"retry_after":"2"}}"#.to_owned()),
        (op::FLUSH_RESULT, r#"{"now_ms":1794477600000,"mono_ms":10,"random":0.5,"outcome":{"type":"network_error","timeout":true}}"#.to_owned()),
        (op::NOTIFY_ONLINE, "{}".to_owned()),
        (op::HEALTH, r#"{"mono_ms":10}"#.to_owned()),
    ]
}

fn mutate(rng: &mut Rng, src: &[u8]) -> Vec<u8> {
    let mut bytes = src.to_vec();
    for _ in 0..1 + rng.below(4) {
        if bytes.is_empty() {
            break;
        }
        let at = rng.below(bytes.len());
        match rng.below(7) {
            0 => bytes[at] ^= 1 << rng.below(8),
            1 => bytes[at] = *rng.pick(b"{}[]\",:\\0e-. \x00\xff\xc3\xed"),
            2 => bytes.truncate(at),
            3 => {
                bytes.remove(at);
            }
            4 => bytes.insert(at, *rng.pick(b"{}[]\",:\\ue9\n\xf0")),
            5 => {
                let end = (at + rng.below(40)).min(bytes.len());
                let chunk = bytes[at..end].to_vec();
                bytes.splice(at..at, chunk);
            }
            _ => {
                let end = (at + rng.below(40)).min(bytes.len());
                bytes.drain(at..end);
            }
        }
    }
    bytes
}

/// Replaces or removes random parts of a request while keeping it valid JSON.
fn mutate_value(rng: &mut Rng, v: &json::Value) -> json::Value {
    if rng.below(14) == 0 {
        let mut s = String::new();
        random_json(rng, 3, &mut s);
        return json::parse(&s).expect("generated JSON");
    }
    match v {
        json::Value::Array(items) => {
            json::Value::Array(items.iter().filter(|_| rng.below(20) != 0).cloned().collect::<Vec<_>>().iter().map(|i| mutate_value(rng, i)).collect())
        }
        json::Value::Object(o) => {
            let mut out = json::Object::new();
            for (k, item) in o.iter() {
                if rng.below(20) != 0 {
                    out.set(k, mutate_value(rng, item));
                }
            }
            json::Value::Object(out)
        }
        other => other.clone(),
    }
}

fn any_op(rng: &mut Rng) -> u32 {
    match rng.below(10) {
        0 => rng.next() as u32,
        1 => rng.below(40) as u32,
        2..=4 => *rng.pick(&op::STATELESS),
        _ => *rng.pick(&op::STATEFUL),
    }
}

fn temp_file(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("argus-core-ffi-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir.join("queue.log")
}

#[test]
fn abi_version() {
    assert_eq!(argus_core_abi_version(), 1);
}

#[test]
fn valid_requests_succeed() {
    let (status, handle, out) = open(br#"{"sdk":{"name":"t","version":"0"},"environment":"production"}"#);
    assert_eq!((status, out.as_deref()), (OK, Some("{}")));
    for (operation, request) in valid_requests() {
        let (status, out) =
            if op::STATELESS.contains(&operation) { invoke(operation, request.as_bytes()) } else { call(handle, operation, request.as_bytes()) };
        assert_eq!(status, OK, "op {operation}: {out:?}");
        check(status, out, &format!("op {operation}"));
    }
    assert_eq!(argus_core_close(handle), OK);
}

#[test]
fn pointers_and_sizes() {
    let mut out = empty();
    // SAFETY: a NULL input with a non-zero length is exactly the case under test; it is refused
    // before anything is read.
    let status = unsafe { argus_core_invoke(op::SCRUB_EVENT, std::ptr::null(), 10, &mut out) };
    assert_eq!(status, INVALID_ARGUMENT);
    assert!(take(out).is_some_and(|m| m.contains("NULL")));
    // SAFETY: NULL with length 0 is an empty request; a NULL `out` means "no output wanted".
    unsafe {
        assert_eq!(argus_core_invoke(op::SCRUB_EVENT, std::ptr::null(), 0, std::ptr::null_mut()), 3);
        assert_eq!(argus_core_call(u64::MAX - 1, op::QUEUE_SIZE, std::ptr::null(), 0, std::ptr::null_mut()), INVALID_HANDLE);
        assert_eq!(argus_core_open(b"{}".as_ptr(), 2, std::ptr::null_mut(), std::ptr::null_mut()), INVALID_ARGUMENT);
        argus_core_buffer_free(empty());
    }
    let huge = vec![b' '; 2 * 1024 * 1024 + 1];
    assert_eq!(invoke(op::SCRUB_EVENT, &huge).0, INPUT_TOO_LARGE);
    assert_eq!(open(&huge).0, INPUT_TOO_LARGE);
    // Deep nesting is a parse error, not a stack overflow.
    for unit in ["[", "{\"a\":", "[{\"event\":"] {
        let deep = unit.repeat(200_000);
        assert_eq!(invoke(op::SCRUB_EVENT, deep.as_bytes()).0, 3, "{unit}");
    }
    assert_eq!(argus_core_close(0), INVALID_HANDLE);
    assert_eq!(argus_core_close(u64::MAX), INVALID_HANDLE);
}

#[test]
fn arbitrary_input_never_panics_or_aborts() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let path = temp_file("fuzz");
    let (_, memory, _) = open(br#"{"sdk":{"name":"t","version":"0"},"delivery":{"maxSpoolEvents":20,"maxSpoolBytes":20000,"flushAt":3}}"#);
    let config = format!(
        r#"{{"sdk":{{"name":"t","version":"0"}},"path":{},"sync":"never","delivery":{{"maxSpoolEvents":20}}}}"#,
        json::Value::from(path.to_str().expect("utf-8")).to_json()
    );
    let (status, durable, out) = open(config.as_bytes());
    assert_eq!(status, OK, "{out:?}");
    let templates = valid_requests();
    let mut ok = 0u32;
    for i in 0..40_000u32 {
        let (template_op, template) = rng.pick(&templates).clone();
        let (operation, input): (u32, Vec<u8>) = match rng.below(12) {
            0 => (any_op(&mut rng), (0..rng.below(300)).map(|_| rng.next() as u8).collect()),
            1 => {
                let mut s = String::new();
                random_json(&mut rng, 0, &mut s);
                (any_op(&mut rng), s.into_bytes())
            }
            2 => {
                // A request-shaped object: the right top-level keys with random values.
                let mut s = String::from("{");
                for k in 0..rng.below(8) {
                    if k > 0 {
                        s.push(',');
                    }
                    json::write_string(rng.pick(&WORDS), &mut s);
                    s.push(':');
                    random_json(&mut rng, 1, &mut s);
                }
                s.push('}');
                (template_op, s.into_bytes())
            }
            3..=5 => (template_op, mutate(&mut rng, template.as_bytes())),
            // Still JSON, with parts of the request replaced or removed.
            6..=9 => (template_op, mutate_value(&mut rng, &json::parse(&template).expect("template")).to_json().into_bytes()),
            10 => (any_op(&mut rng), template.into_bytes()),
            _ => (template_op, template.into_bytes()),
        };
        let what = format!("iteration {i}, op {operation}, input {:?}", String::from_utf8_lossy(&input[..input.len().min(300)]));
        let (status, out) = match rng.below(12) {
            0..=3 => invoke(operation, &input),
            4..=7 => call(memory, operation, &input),
            8..=9 => call(durable, operation, &input),
            10 => call(rng.next(), operation, &input),
            _ => {
                let (status, handle, out) = open(&input);
                if status == OK {
                    assert_ne!(handle, 0, "{what}");
                    assert_eq!(argus_core_close(handle), OK, "{what}");
                } else {
                    assert_eq!(handle, 0, "{what}");
                }
                (status, out)
            }
        };
        ok += u32::from(status == OK);
        check(status, out, &what);
    }
    // The generator is not just bouncing off the parser: a good share of the calls did real work.
    assert!(ok > 5_000, "only {ok} successful calls");
    // Both cores are still usable and consistent afterwards.
    for handle in [memory, durable] {
        let (status, out) = call(handle, op::QUEUE_SIZE, b"{}");
        assert_eq!(status, OK, "{out:?}");
        let (status, out) = call(handle, op::QUEUE_PEEK, br#"{"maxEvents":1000,"maxBytes":1e12}"#);
        assert_eq!(status, OK, "{out:?}");
        assert_eq!(argus_core_close(handle), OK);
    }
    // And what the durable one wrote can be read back.
    let (status, reopened, out) = open(config.as_bytes());
    assert_eq!(status, OK, "{out:?}");
    assert_eq!(call(reopened, op::QUEUE_PEEK, br#"{"maxEvents":1000,"maxBytes":1e12}"#).0, OK);
    assert_eq!(argus_core_close(reopened), OK);
}

#[test]
fn one_handle_from_many_threads() {
    let (_, handle, _) = open(br#"{"sdk":{"name":"t","version":"0"}}"#);
    let threads: Vec<_> = (0..8u32)
        .map(|t| {
            std::thread::spawn(move || {
                for i in 0..200u32 {
                    let id = format!("{t}-{i}");
                    let put = format!(r#"{{"records":[{{"id":"{id}","kind":"domain","priority":1,"bytes":10,"createdAt":1,"expiresAt":9e15,"event":{{"event_id":"{id}"}}}}]}}"#);
                    assert_eq!(call(handle, op::QUEUE_PUT, put.as_bytes()).0, OK);
                    assert_eq!(call(handle, op::QUEUE_PEEK, br#"{"maxEvents":5,"maxBytes":1000}"#).0, OK);
                    if i % 2 == 0 {
                        assert_eq!(call(handle, op::QUEUE_REMOVE, format!(r#"{{"ids":["{id}"]}}"#).as_bytes()).0, OK);
                    }
                }
            })
        })
        .collect();
    for t in threads {
        t.join().expect("thread");
    }
    assert_eq!(call(handle, op::QUEUE_SIZE, b"{}").1.as_deref(), Some(r#"{"count":800,"bytes":8000}"#));
    assert_eq!(argus_core_close(handle), OK);
    assert_eq!(call(handle, op::QUEUE_SIZE, b"{}").0, INVALID_HANDLE);
}

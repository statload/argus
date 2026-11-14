//! Replays `fixtures/conformance` — inputs and the answers of the TypeScript SDK — through the
//! core. The same files are regenerated and compared by the SDK's own test suites
//! (`packages/sdk-core/test/conformance.test.ts`), so a behaviour change on either side fails
//! until both agree again (ADR 0009).

use std::collections::VecDeque;
use std::path::PathBuf;

use argus_core::api;
use argus_core::delivery::DeliveryConfig;
use argus_core::fit::{fit_event, max_bytes_for, priority_of};
use argus_core::json::{self, Object, Value};
use argus_core::ops::{Status, op};
use argus_core::scrub::{self, ScrubOptions};
use argus_core::{batch, crash, limits, text, time};

fn corpus(name: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/conformance").join(format!("{name}.json"));
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let parsed = json::parse(&raw).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let cases = parsed.get("cases").and_then(Value::as_array).expect("cases").clone();
    assert!(!cases.is_empty(), "{name}: empty corpus");
    cases
}

/// The corpus' compact forms: `$repeat`, `$concat`, `$fill` (see `conformance-lib.ts`).
fn expand(v: &Value) -> Value {
    match v {
        Value::Array(items) => Value::Array(items.iter().map(expand).collect()),
        Value::Object(o) => {
            if o.len() == 1 {
                let (key, arg) = o.iter().next().expect("one entry");
                let args = arg.as_array();
                match (key, args) {
                    ("$repeat", Some(a)) => return Value::String(a[0].as_str().expect("unit").repeat(a[1].as_f64().expect("count") as usize)),
                    ("$concat", Some(a)) => return Value::String(a.iter().map(|p| expand(p).as_str().expect("part").to_owned()).collect()),
                    ("$fill", Some(a)) => return Value::Array(vec![expand(&a[0]); a[1].as_f64().expect("count") as usize]),
                    _ => {}
                }
            }
            let mut out = Object::new();
            for (k, item) in o.iter() {
                out.set(k, expand(item));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

fn fnv1a64(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

/// An expected output is stored verbatim, or as `{bytes, fnv1a64, head}` when it is large.
fn assert_stored(expected: &Value, actual: &str, what: &str) {
    match expected {
        Value::String(s) => assert_eq!(actual, s, "{what}"),
        Value::Object(o) => {
            let bytes = o.get("bytes").and_then(Value::as_f64).expect("bytes") as usize;
            let head: String = actual.chars().take(120).collect();
            assert_eq!(head, o.get("head").and_then(Value::as_str).expect("head"), "{what}: head");
            assert_eq!(actual.len(), bytes, "{what}: size");
            assert_eq!(fnv1a64(actual), o.get("fnv1a64").and_then(Value::as_str).expect("hash"), "{what}: content hash");
        }
        other => panic!("{what}: unexpected stored output {}", other.to_json()),
    }
}

fn str_of<'a>(c: &'a Value, key: &str) -> &'a str {
    c.get(key).and_then(Value::as_str).unwrap_or_else(|| panic!("`{key}` missing in {}", c.to_json()))
}

fn num_of(c: &Value, key: &str) -> f64 {
    c.get(key).and_then(Value::as_f64).unwrap_or_else(|| panic!("`{key}` missing in {}", c.to_json()))
}

fn throws(c: &Value) -> bool {
    c.get("throws").and_then(Value::as_bool).unwrap_or(false)
}

#[test]
fn limits_match_the_sdk() {
    let c = &corpus("limits")[0];
    let sdk = c.get("LIMITS").and_then(Value::as_object).expect("LIMITS");
    for (name, value) in limits::ALL {
        assert_eq!(sdk.get(name).and_then(Value::as_f64), Some(value as f64), "{name}");
    }
    // Limits of SDK features that have no counterpart in the core.
    let outside = ["BREADCRUMB_RING", "SESSION_TIMEOUT_MS"];
    for (name, _) in sdk.iter() {
        assert!(outside.contains(&name) || limits::ALL.iter().any(|(n, _)| *n == name), "the SDK has a limit the core does not know: {name}");
    }
    assert_eq!(DeliveryConfig::from_json(c.get("DEFAULT_DELIVERY_CONFIG")), DeliveryConfig::default());
    assert_eq!(c.get("DEFAULT_DELIVERY_CONFIG").and_then(Value::as_object).map(Object::len), Some(13), "a new delivery setting must be added to the core");
    let fields: Vec<&str> = c.get("DEFAULTABLE_FIELDS").and_then(Value::as_array).expect("fields").iter().filter_map(Value::as_str).collect();
    assert_eq!(fields, batch::DEFAULTABLE_FIELDS);
}

#[test]
fn json_round_trip() {
    for c in corpus("json") {
        let src = str_of(&c, "text");
        match json::parse(src) {
            Ok(v) => assert_eq!(v.to_json(), str_of(&c, "out"), "{src}"),
            Err(_) => assert!(throws(&c), "{src}: JSON.parse accepts it"),
        }
    }
}

#[test]
fn text_measures() {
    for c in corpus("text") {
        let s = str_of(&c, "s");
        match str_of(&c, "fn") {
            "utf8Length" => assert_eq!(s.len() as f64, num_of(&c, "out"), "{s}"),
            "truncateUtf8" => assert_eq!(text::truncate_utf8(s.to_owned(), num_of(&c, "max") as usize), str_of(&c, "out"), "{}", c.to_json()),
            "truncateChars" => assert_eq!(text::truncate_chars(s, num_of(&c, "max") as usize), str_of(&c, "out"), "{}", c.to_json()),
            other => panic!("unknown fn {other}"),
        }
    }
}

#[test]
fn time_functions() {
    for c in corpus("time") {
        let expected = c.get("out").expect("out");
        match str_of(&c, "fn") {
            "dateParse" => assert_eq!(time::parse_iso_ms(str_of(&c, "s")).map(|t| t as f64), expected.as_f64(), "{}", c.to_json()),
            "toISOString" => assert_eq!(time::iso_from_ms(num_of(&c, "ms") as i64).as_deref(), expected.as_str(), "{}", c.to_json()),
            "parseRetryAfter" => assert_eq!(time::parse_retry_after_ms(str_of(&c, "value"), num_of(&c, "now") as i64), expected.as_f64(), "{}", c.to_json()),
            other => panic!("unknown fn {other}"),
        }
    }
}

#[test]
fn scrubbing() {
    let cases = corpus("scrub");
    let mut events = 0;
    for c in &cases {
        let what = || c.to_json().chars().take(400).collect::<String>();
        let input = || expand(c.get("s").expect("s")).as_str().expect("string").to_owned();
        let expected = c.get("out");
        match str_of(c, "fn") {
            "keySegments" => {
                let want: Vec<&str> = expected.and_then(Value::as_array).expect("out").iter().filter_map(Value::as_str).collect();
                assert_eq!(scrub::key_segments(str_of(c, "key")), want, "{}", what());
            }
            "isSensitiveKey" => {
                let mut wrapped = Object::new();
                if let Some(extra) = c.get("extra") {
                    wrapped.set("extraSensitiveKeys", extra.clone());
                }
                let opts = ScrubOptions::from_json(Some(&Value::Object(wrapped)));
                assert_eq!(Some(scrub::is_sensitive_key(str_of(c, "key"), &opts.extra_sensitive_keys)), expected.and_then(Value::as_bool), "{}", what());
            }
            "isVersionKey" => assert_eq!(Some(scrub::is_version_key(str_of(c, "key"))), expected.and_then(Value::as_bool), "{}", what()),
            "scrubText" => assert_stored(expected.expect("out"), &scrub::scrub_text(&input()), &what()),
            "scrubCodeText" => assert_stored(expected.expect("out"), &scrub::scrub_code_text(&input()), &what()),
            "normalizeUrl" => assert_stored(expected.expect("out"), &scrub::normalize_url(&input()), &what()),
            "normalizePath" => assert_stored(expected.expect("out"), &scrub::normalize_path(&input()), &what()),
            "stripQuery" => assert_stored(expected.expect("out"), scrub::strip_query(&input()), &what()),
            "luhnOk" => {
                let digits: Vec<u8> = str_of(c, "s").bytes().map(|b| b - b'0').collect();
                assert_eq!(Some(scrub::luhn_ok(&digits)), expected.and_then(Value::as_bool), "{}", what());
            }
            "tcknOk" => assert_eq!(Some(scrub::tckn_ok(str_of(c, "s"))), expected.and_then(Value::as_bool), "{}", what()),
            "scrubValue" => {
                let value = expand(c.get("value").expect("value"));
                let opts = ScrubOptions::default();
                assert_stored(c.get("attributes").expect("attributes"), &scrub::scrub_attributes(&value, &opts).to_json(), &what());
                assert_stored(c.get("payload").expect("payload"), &scrub::scrub_report_payload(&value, &opts).to_json(), &what());
            }
            "scrubEvent" => {
                events += 1;
                let opts = ScrubOptions::from_json(c.get("options"));
                match scrub::scrub_event(expand(c.get("event").expect("event")), &opts) {
                    Ok(out) => {
                        assert!(!throws(c), "the SDK throws, the core answered {}", what());
                        assert_stored(expected.expect("out"), &out.to_json(), &what());
                    }
                    Err(e) => assert!(throws(c), "the core failed with `{e}` where the SDK answers: {}", what()),
                }
            }
            other => panic!("unknown fn {other}"),
        }
    }
    assert!(events > 200, "only {events} scrubEvent cases");
}

#[test]
fn fitting() {
    for c in corpus("fit") {
        let name = str_of(&c, "name");
        let Value::Object(event) = expand(c.get("event").expect("event")) else {
            panic!("{name}: event is not an object");
        };
        assert_eq!(f64::from(priority_of(&event)), num_of(&c, "priority"), "{name}: priority");
        assert_eq!(max_bytes_for(&event) as f64, num_of(&c, "maxBytesFor"), "{name}: maxBytesFor");
        let max = c.get("maxBytes").and_then(Value::as_f64).map_or(max_bytes_for(&event), |m| m as usize);
        match fit_event(event, max) {
            Err(e) => assert!(throws(&c), "{name}: the core failed with `{e}` where the SDK answers"),
            Ok(None) => assert!(matches!(c.get("out"), Some(Value::Null)), "{name}: the SDK fits this event"),
            Ok(Some(fitted)) => {
                assert!(!throws(&c), "{name}: the SDK throws");
                assert!(!matches!(c.get("out"), Some(Value::Null)), "{name}: the SDK cannot fit this event");
                assert_eq!(fitted.bytes as f64, num_of(&c, "bytes"), "{name}: bytes");
                assert_eq!(fitted.event.to_json(), fitted.json, "{name}: json is the event");
                assert_stored(c.get("out").expect("out"), &fitted.json, name);
            }
        }
    }
}

#[test]
fn batches() {
    for c in corpus("batch") {
        let name = str_of(&c, "name");
        let mut req = Object::new();
        req.set("events", c.get("events").expect("events").clone());
        req.set("batch_id", str_of(&c, "batchId"));
        req.set("sdk", c.get("sdk").expect("sdk").clone());
        req.set("sent_at", str_of(&c, "sentAt"));
        let (status, out) = api::invoke(op::BUILD_BATCH, req.to_json().as_bytes());
        assert_eq!(status, Status::Ok, "{name}: {out}");
        assert_eq!(out, str_of(&c, "out"), "{name}");
    }
}

#[test]
fn crash_events() {
    for c in corpus("crash-events") {
        let name = str_of(&c, "name");
        let event = crash::to_crash_event(c.get("report").expect("report"), c.get("environment").and_then(Value::as_str));
        match c.get("out") {
            Some(Value::String(want)) => assert_eq!(event.map(|e| e.to_json()).as_deref(), Some(want.as_str()), "{name}"),
            _ => assert!(event.is_none(), "{name}: the SDK refuses this report"),
        }
    }
}

/* ---------------------------------------------------------------------- queue */

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("argus-core-conformance-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(path: Option<&PathBuf>, delivery: Option<&Value>) -> u64 {
    let mut cfg = Object::new();
    cfg.set("sdk", json::parse(r#"{"name":"argus-rn","version":"0.5.0"}"#).expect("sdk"));
    if let Some(p) = path {
        cfg.set("path", p.to_str().expect("utf-8 path"));
        cfg.set("sync", "never");
    }
    if let Some(d) = delivery {
        cfg.set("delivery", d.clone());
    }
    let (status, handle, out) = api::open(cfg.to_json().as_bytes());
    assert_eq!(status, Status::Ok, "{out}");
    handle
}

fn call(handle: u64, operation: u32, req: &Object) -> Value {
    let (status, out) = api::call(handle, operation, req.to_json().as_bytes());
    assert_eq!(status, Status::Ok, "op {operation}: {out}");
    json::parse(&out).unwrap_or_else(|e| panic!("op {operation} answered invalid JSON ({e}): {out}"))
}

fn queued_ids(handle: u64) -> Vec<String> {
    let mut req = Object::new();
    req.set("maxEvents", 1e9);
    req.set("maxBytes", 1e300);
    let out = call(handle, op::QUEUE_PEEK, &req);
    out.get("records").and_then(Value::as_array).expect("records").iter().map(|r| str_of(r, "id").to_owned()).collect()
}

/// Every scenario runs against the in-memory queue and against the log file, the latter closed
/// and reopened after every step: what the file holds must be the whole truth.
fn queue_scenario(c: &Value, durable: bool) {
    let name = str_of(c, "name");
    let dir = TempDir::new(&format!("queue-{}", fnv1a64(name)));
    let path = durable.then(|| dir.0.join("queue.log"));
    let mut handle = open(path.as_ref(), None);
    for (i, step) in c.get("steps").and_then(Value::as_array).expect("steps").iter().enumerate() {
        let what = format!("{name} (durable: {durable}) step {i}: {}", step.to_json().chars().take(200).collect::<String>());
        let mut req = Object::new();
        for key in ["records", "maxEvents", "maxBytes", "ids", "now"] {
            if let Some(v) = step.get(key) {
                req.set(key, v.clone());
            }
        }
        let expected = step.get("result").expect("result");
        match str_of(step, "op") {
            "put" => {
                call(handle, op::QUEUE_PUT, &req);
            }
            "peek" => assert_eq!(call(handle, op::QUEUE_PEEK, &req).get("records").map(Value::to_json), Some(expected.to_json()), "{what}"),
            "remove" => {
                call(handle, op::QUEUE_REMOVE, &req);
            }
            "prune" => assert_eq!(call(handle, op::QUEUE_PRUNE, &req).to_json(), expected.to_json(), "{what}"),
            other => panic!("unknown op {other}"),
        }
        if durable {
            assert_eq!(api::close(handle), Status::Ok);
            handle = open(path.as_ref(), None);
        }
        assert_eq!(call(handle, op::QUEUE_SIZE, &Object::new()).to_json(), step.get("size").expect("size").to_json(), "{what}: size");
        let ids: Vec<&str> = step.get("queue").and_then(Value::as_array).expect("queue").iter().filter_map(Value::as_str).collect();
        assert_eq!(queued_ids(handle), ids, "{what}: order");
    }
    assert_eq!(api::close(handle), Status::Ok);
}

#[test]
fn queue_semantics() {
    for c in corpus("queue") {
        queue_scenario(&c, false);
        queue_scenario(&c, true);
    }
}

/* ------------------------------------------------------------------- delivery */

const START_MS: f64 = 1_794_477_600_000.0; // 2026-11-12T10:00:00.000Z, as in the generator

/// The platform side of the delivery contract, on virtual time: one timer armed for the core's
/// `wake_at`, and a scripted server.
///
/// The timer behaves like a JS timer (and like the fake timers the corpus was recorded with): the
/// delay is a whole number of milliseconds, rounded down, and a timer armed from inside a timer
/// callback waits at least 1 ms. A timer that fires early finds the core still blocked, is told
/// to wait and is armed again — the same thing a platform timer with coarse resolution does.
struct Sim {
    handle: u64,
    mono: f64,
    /// `wake_at` as last reported by the core.
    wake: Option<f64>,
    /// Virtual time at which the armed timer fires.
    fires_at: Option<f64>,
    in_timer: bool,
    random: f64,
    script: VecDeque<Value>,
    batches: u32,
    requests: Vec<(f64, String, String)>,
}

impl Sim {
    fn request(&self) -> Object {
        let mut req = Object::new();
        req.set("now_ms", START_MS + self.mono);
        req.set("mono_ms", self.mono);
        req
    }

    fn note_wake(&mut self, response: &Value) {
        let wake = response.get("wake_at_mono_ms").expect("wake_at_mono_ms").as_f64();
        if wake == self.wake {
            return; // the armed timer stays as it is
        }
        self.wake = wake;
        self.fires_at = wake.map(|due| {
            let delay = (due - self.mono).max(0.0).trunc();
            self.mono + if delay == 0.0 && self.in_timer { 1.0 } else { delay }
        });
    }

    fn response_body(item: &Value, batch_id: &str, ids: &[String]) -> String {
        let mut results = Vec::new();
        let specs: Vec<Value> = match str_of(item, "t") {
            "accept" => ids.iter().map(|_| Value::from("accepted")).collect(),
            _ => item.get("results").and_then(Value::as_array).expect("results").clone(),
        };
        for (i, spec) in specs.iter().enumerate() {
            match spec {
                Value::String(s) if s != "omit" && i < ids.len() => {
                    let mut result = Object::new();
                    result.set("event_id", ids[i].as_str());
                    match s.split_once(':') {
                        None => result.set("status", s.as_str()),
                        Some((status, reason)) => {
                            result.set("status", status);
                            result.set("reason", reason);
                        }
                    }
                    results.push(Value::Object(result));
                }
                Value::String(_) => {}
                other => results.push(other.get("raw").expect("raw").clone()),
            }
        }
        let mut body = Object::new();
        body.set("schema_version", 1.0);
        body.set("batch_id", batch_id);
        body.set("results", Value::Array(results));
        body.to_json()
    }

    fn outcome(&mut self, batch_id: &str, ids: &[String]) -> Object {
        let accept = json::parse(r#"{"t":"accept"}"#).expect("accept");
        let item = self.script.pop_front().unwrap_or(accept);
        let mut o = Object::new();
        match str_of(&item, "t") {
            "network" => {
                o.set("type", "network_error");
                o.set("timeout", item.get("timeout").and_then(Value::as_bool).unwrap_or(false));
            }
            "status" => {
                o.set("type", "response");
                o.set("status", num_of(&item, "status"));
                if let Some(h) = item.get("retryAfter") {
                    o.set("retry_after", h.clone());
                }
            }
            "body" => {
                o.set("type", "response");
                o.set("status", 200.0);
                o.set("body", str_of(&item, "body"));
            }
            _ => {
                o.set("type", "response");
                o.set("status", 200.0);
                o.set("body", Sim::response_body(&item, batch_id, ids));
            }
        }
        o
    }

    fn cycle(&mut self, timer: bool, ignore_backoff: bool) {
        let mut first = true;
        loop {
            let candidate = format!("batch-{}", self.batches + 1);
            let mut req = self.request();
            req.set("batch_id", candidate.as_str());
            req.set("ignore_backoff", ignore_backoff);
            req.set("timer", timer && first);
            first = false;
            let step = call(self.handle, op::FLUSH_NEXT, &req);
            if str_of(&step, "action") != "send" {
                self.note_wake(&step);
                return;
            }
            let batch_id = str_of(&step, "batch_id").to_owned();
            if batch_id == candidate {
                self.batches += 1;
            }
            assert_eq!(num_of(&step, "timeout_ms"), 15_000.0);
            let ids: Vec<String> =
                step.get("event_ids").and_then(Value::as_array).expect("event_ids").iter().filter_map(Value::as_str).map(str::to_owned).collect();
            self.requests.push((self.mono, batch_id.clone(), str_of(&step, "body").to_owned()));
            let mut req = self.request();
            req.set("random", self.random);
            let outcome = self.outcome(&batch_id, &ids);
            req.set("outcome", outcome);
            let result = call(self.handle, op::FLUSH_RESULT, &req);
            self.note_wake(&result);
            if result.get("continue").and_then(Value::as_bool) != Some(true) {
                return;
            }
        }
    }

    fn advance(&mut self, ms: f64) {
        let target = self.mono + ms;
        while let Some(t) = self.fires_at.filter(|t| *t <= target) {
            self.mono = t;
            self.wake = None;
            self.fires_at = None;
            self.in_timer = true;
            self.cycle(true, false);
            self.in_timer = false;
        }
        self.mono = target;
    }
}

fn delivery_scenario(c: &Value, durable: bool) {
    let name = str_of(c, "name");
    let dir = TempDir::new(&format!("delivery-{}", fnv1a64(name)));
    let path = durable.then(|| dir.0.join("queue.log"));
    let handle = open(path.as_ref(), c.get("config"));
    let script = c.get("script").and_then(Value::as_array).expect("script").iter().cloned().collect();
    let mut sim = Sim { handle, mono: 0.0, wake: None, fires_at: None, in_timer: false, random: num_of(c, "random"), script, batches: 0, requests: Vec::new() };
    let mut seen = 0;
    for (i, step) in c.get("steps").and_then(Value::as_array).expect("steps").iter().enumerate() {
        let what = format!("{name} (durable: {durable}) step {i} {}", str_of(step, "t"));
        match str_of(step, "t") {
            "enqueue" => {
                for event in step.get("events").and_then(Value::as_array).expect("events") {
                    let mut req = sim.request();
                    req.set("event", expand(event));
                    req.set("scrub", false); // the SDK's engine receives events that are scrubbed already
                    let out = call(handle, op::ENQUEUE_EVENT, &req);
                    sim.note_wake(&out);
                }
            }
            "advance" => sim.advance(num_of(step, "ms")),
            "flush" => sim.cycle(false, step.get("ignoreBackoff").and_then(Value::as_bool).unwrap_or(false)),
            "online" => {
                call(handle, op::NOTIFY_ONLINE, &Object::new());
                sim.cycle(false, true);
            }
            other => panic!("unknown step {other}"),
        }
        let expect = step.get("expect").expect("expect");
        let wanted = expect.get("requests").and_then(Value::as_array).expect("requests");
        let got = &sim.requests[seen..];
        assert_eq!(got.len(), wanted.len(), "{what}: number of requests");
        for (g, w) in got.iter().zip(wanted) {
            assert_eq!(g.0, num_of(w, "mono"), "{what}: time of the request");
            assert_eq!(g.1, str_of(w, "batch_id"), "{what}: batch id");
            assert_stored(w.get("body").expect("body"), &g.2, &format!("{what}: request body"));
        }
        seen = sim.requests.len();
        let ids: Vec<&str> = expect.get("queue").and_then(Value::as_array).expect("queue").iter().filter_map(Value::as_str).collect();
        assert_eq!(queued_ids(handle), ids, "{what}: queue");
        assert_eq!(
            call(handle, op::QUEUE_SIZE, &Object::new()).get("bytes").and_then(Value::as_f64),
            expect.get("bytes").and_then(Value::as_f64),
            "{what}: queue bytes"
        );
        assert_eq!(sim.wake, expect.get("timer").and_then(Value::as_f64), "{what}: timer");
        let mut req = Object::new();
        req.set("mono_ms", sim.mono);
        let health = call(handle, op::HEALTH, &req);
        // Counts per reason; the order the reasons first occurred in is not part of the contract
        // (the TypeScript engine writes a backlog in batches, so evictions of one batch are counted together).
        let counts = |v: Option<&Value>| {
            v.and_then(Value::as_object).map(|o| {
                let mut c: Vec<(String, String)> = o.iter().map(|(k, v)| (k.to_string(), v.to_json())).collect();
                c.sort();
                c
            })
        };
        assert_eq!(counts(health.get("dropped")), counts(expect.get("dropped")), "{what}: dropped");
        for key in ["delivered", "consecutive_failures", "sdk_errors"] {
            assert_eq!(health.get(key).and_then(Value::as_f64), expect.get(key).and_then(Value::as_f64), "{what}: {key}");
        }
        assert_eq!(health.get("last_failure").and_then(Value::as_str), expect.get("last_failure").and_then(Value::as_str), "{what}: last_failure");
        assert_eq!(
            health.get("circuit").and_then(Value::as_str) == Some("open"),
            expect.get("circuit_open").and_then(Value::as_bool) == Some(true),
            "{what}: circuit"
        );
    }
    assert_eq!(api::close(handle), Status::Ok);
}

#[test]
fn delivery_state_machine() {
    let cases = corpus("delivery");
    assert!(cases.len() >= 20);
    for c in &cases {
        delivery_scenario(c, false);
        delivery_scenario(c, true);
    }
}

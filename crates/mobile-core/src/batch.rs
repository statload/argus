//! Batch envelope (wire-v1 §2) — `buildBatch` of `packages/sdk-core/src/delivery.ts`.
#![forbid(unsafe_code)]

use crate::json::{Object, Value};

pub const SCHEMA_VERSION: f64 = 1.0;

/// Fields that may be hoisted into `defaults` when identical across a batch
/// (`DEFAULTABLE_FIELDS` in sdk-core `wire.ts`, same order).
pub const DEFAULTABLE_FIELDS: [&str; 11] =
    ["release", "dist", "environment", "platform", "artifact_set_id", "runtime_id", "process_run_id", "session_id", "subject_id", "device", "app"];

/// What the SDK compares with `===`: objects by their JSON text, primitives by value. `null` is
/// an object to `typeof`, so it compares as the text `null` — also against the string `"null"`.
#[derive(PartialEq)]
enum Identity {
    Text(String),
    Number(f64),
    Bool(bool),
}

fn identity(v: &Value) -> Identity {
    match v {
        Value::String(s) => Identity::Text(s.clone()),
        Value::Number(n) => Identity::Number(*n),
        Value::Bool(b) => Identity::Bool(*b),
        Value::Null | Value::Array(_) | Value::Object(_) => Identity::Text(v.to_json()),
    }
}

/// Builds the request envelope, hoisting fields that are identical in every event into
/// `defaults` (keeps batches small).
pub fn build_batch(events: Vec<Object>, batch_id: &str, sdk: &Object, sent_at: &str) -> Object {
    let mut batch = Object::new();
    batch.set("schema_version", SCHEMA_VERSION);
    batch.set("batch_id", batch_id);
    batch.set("sent_at", sent_at);
    batch.set("sdk", sdk.clone());
    let mut defaults = Object::new();
    if events.len() >= 2 {
        for field in DEFAULTABLE_FIELDS {
            let Some(first) = events[0].get(field) else {
                continue;
            };
            let reference = identity(first);
            if events[1..].iter().all(|e| e.get(field).is_some_and(|v| identity(v) == reference)) {
                defaults.set(field, first.clone());
            }
        }
    }
    if defaults.is_empty() {
        batch.set("events", Value::Array(events.into_iter().map(Value::Object).collect()));
        return batch;
    }
    let stripped = events.into_iter().map(|mut e| {
        for (field, _) in defaults.iter() {
            e.remove(field);
        }
        Value::Object(e)
    });
    // The SDK assigns `defaults` after `events`, and that is the order it serializes in.
    batch.set("events", Value::Array(stripped.collect()));
    batch.set("defaults", defaults);
    batch
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    fn objs(s: &str) -> Vec<Object> {
        parse(s).unwrap().as_array().unwrap().iter().map(|v| v.as_object().unwrap().clone()).collect()
    }

    #[test]
    fn hoists_identical_fields() {
        let sdk = parse(r#"{"name":"t","version":"0"}"#).unwrap().as_object().unwrap().clone();
        let one = build_batch(objs(r#"[{"event_id":"a","release":"r"}]"#), "b", &sdk, "t");
        assert_eq!(
            one.to_json(),
            r#"{"schema_version":1,"batch_id":"b","sent_at":"t","sdk":{"name":"t","version":"0"},"events":[{"event_id":"a","release":"r"}]}"#
        );
        let two = build_batch(
            objs(
                r#"[{"event_id":"a","release":"r","device":{"os":"iOS"},"dist":"1","app":null},{"event_id":"b","device":{"os":"iOS"},"release":"r","dist":"2","app":"null"}]"#,
            ),
            "b",
            &sdk,
            "t",
        );
        assert_eq!(
            two.to_json(),
            r#"{"schema_version":1,"batch_id":"b","sent_at":"t","sdk":{"name":"t","version":"0"},"events":[{"event_id":"a","dist":"1"},{"event_id":"b","dist":"2"}],"defaults":{"release":"r","device":{"os":"iOS"},"app":null}}"#
        );
    }
}

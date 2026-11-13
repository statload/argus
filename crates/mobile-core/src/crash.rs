//! Drained native report → wire-v1 `crash` event — `toCrashEvent` of
//! `packages/sdk-react-native/src/native.ts`.
#![forbid(unsafe_code)]

use crate::json::{Object, Value};

/// Every top-level wire-v1 event field a drained report may carry. Anything else is the native
/// module's bookkeeping (`disposition`, `uncertain_reasons`, `report_trimmed`, …) and is dropped.
const WIRE_FIELDS: [&str; 19] = [
    "event_id",
    "occurred_at",
    "name",
    "process_run_id",
    "session_id",
    "operation_id",
    "subject_id",
    "release",
    "dist",
    "environment",
    "platform",
    "artifact_set_id",
    "device",
    "app",
    "exception",
    "report",
    "crash_context",
    "flags",
    "recorder",
];

/// `{...value}` for something `typeof` calls an object.
fn spread(v: &Value) -> Option<Object> {
    match v {
        Value::Object(o) => Some(o.clone()),
        Value::Array(items) => {
            let mut o = Object::new();
            for (i, item) in items.iter().enumerate() {
                o.set(i.to_string(), item.clone());
            }
            Some(o)
        }
        _ => None,
    }
}

/// Every report is sent as `kind: "crash"`; the server decides what becomes an issue. Ids stay
/// those of the CRASHED run. `None` when the report cannot be an event (no id, no time, no body).
pub fn to_crash_event(report: &Value, environment: Option<&str>) -> Option<Object> {
    let fields = report.as_object()?;
    if !fields.get("event_id").and_then(Value::as_str).is_some_and(|id| !id.is_empty()) {
        return None;
    }
    fields.get("occurred_at").and_then(Value::as_str)?;
    let mut event = Object::new();
    event.set("kind", "crash");
    for field in WIRE_FIELDS {
        match fields.get(field) {
            None | Some(Value::Null) => {}
            Some(v) => event.set(field, v.clone()),
        }
    }
    if !event.contains("report") && !event.contains("exception") {
        return None;
    }
    // The exit-info companion of a shipped tombstone: native proved it is the same crash as
    // `duplicate_of_event_id` but the payload does not say so. Tell the server through the
    // payload, so one native crash is not counted twice (wire-v1 §5).
    let dup = fields.get("duplicate_of_event_id").and_then(Value::as_str).filter(|d| !d.is_empty());
    if let (Some("duplicate"), Some(dup)) = (fields.get("disposition").and_then(Value::as_str), dup)
        && let Some(Value::Object(body)) = event.get("report")
        && let Some(mut payload) = body.get("payload").and_then(spread)
        && matches!(payload.get("matched_uncaught_event_id"), None | Some(Value::Null))
    {
        payload.set("matched_event_id", dup);
        let mut body = body.clone();
        body.set("payload", payload);
        event.set("report", body);
    }
    // The environment is a property of the installed app, not of a run.
    if let Some(env) = environment.filter(|e| !e.is_empty())
        && !event.contains("environment")
    {
        event.set("environment", env);
    }
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    #[test]
    fn maps_and_strips() {
        let report = parse(
            r#"{"event_id":"e","occurred_at":"t","disposition":"duplicate","duplicate_of_event_id":"p","session_id":null,
                "report":{"format":"android_exit_info","payload":{"reason":"CRASH_NATIVE"}},"uncertain_reasons":[]}"#,
        )
        .unwrap();
        assert_eq!(
            to_crash_event(&report, Some("production")).unwrap().to_json(),
            r#"{"kind":"crash","event_id":"e","occurred_at":"t","report":{"format":"android_exit_info","payload":{"reason":"CRASH_NATIVE","matched_event_id":"p"}},"environment":"production"}"#
        );
        for bad in [r#"[]"#, r#"{"event_id":"","occurred_at":"t","report":{}}"#, r#"{"event_id":"e","report":{}}"#, r#"{"event_id":"e","occurred_at":"t"}"#] {
            assert!(to_crash_event(&parse(bad).unwrap(), None).is_none(), "{bad}");
        }
    }
}

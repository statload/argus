//! Drop priority and size fitting — `packages/sdk-core/src/fit.ts`, step for step.
#![forbid(unsafe_code)]

use crate::json::{Object, Value};
use crate::limits;
use crate::scrub::InvalidEvent;
use crate::text::{utf16_longer_than, utf16_prefix};

/// Drop class, lowest value is evicted first (wire-v1 §9 drop priority).
pub const PRIORITY_LOW: u8 = 0;
pub const PRIORITY_NORMAL: u8 = 1;
pub const PRIORITY_ERROR: u8 = 2;
pub const PRIORITY_CRASH: u8 = 3;

pub fn priority_of(event: &Object) -> u8 {
    match event.get("kind").and_then(Value::as_str) {
        Some("crash") => PRIORITY_CRASH,
        Some("error") => PRIORITY_ERROR,
        Some("network" | "navigation" | "lifecycle" | "health") => PRIORITY_LOW,
        _ => {
            if event.get("level").and_then(Value::as_str) == Some("debug") {
                PRIORITY_LOW
            } else {
                PRIORITY_NORMAL
            }
        }
    }
}

pub fn max_bytes_for(event: &Object) -> usize {
    if event.get("kind").and_then(Value::as_str) == Some("crash") { limits::MAX_CRASH_EVENT_BYTES } else { limits::MAX_EVENT_BYTES }
}

const KEEP_TOP: usize = 48;
const KEEP_BOTTOM: usize = 16;

pub struct Fitted {
    pub event: Object,
    /// UTF-8 size of `json`.
    pub bytes: usize,
    pub json: String,
}

fn measure(e: &Object, max_bytes: usize) -> Option<String> {
    let json = e.to_json();
    (json.len() <= max_bytes).then_some(json)
}

/// Runs `f` on every exception value that is an object.
fn each_value(e: &mut Object, mut f: impl FnMut(&mut Object) -> Result<(), InvalidEvent>) -> Result<(), InvalidEvent> {
    let Some(Value::Object(ex)) = e.get_mut("exception") else {
        return Ok(());
    };
    let Some(Value::Array(values)) = ex.get_mut("values") else {
        return Err(InvalidEvent("exception.values"));
    };
    for v in values {
        match v {
            Value::Object(v) => f(v)?,
            Value::Null => return Err(InvalidEvent("exception.values[]")),
            _ => {}
        }
    }
    Ok(())
}

fn stack_of(v: &mut Object) -> Result<Option<&mut Object>, InvalidEvent> {
    match v.get_mut("stack") {
        Some(Value::Object(stack)) => Ok(Some(stack)),
        Some(other) if other.is_truthy() => Err(InvalidEvent("exception.values[].stack")),
        _ => Ok(None),
    }
}

fn frames_of(stack: &mut Object) -> Result<&mut Vec<Value>, InvalidEvent> {
    match stack.get_mut("frames") {
        Some(Value::Array(frames)) => Ok(frames),
        _ => Err(InvalidEvent("exception.values[].stack.frames")),
    }
}

/// Makes an event fit the serialized size limit by progressively removing the least valuable
/// parts: raw stacks → middle frames → component stack → large attribute strings → attributes.
/// `Ok(None)` when it cannot fit (the caller counts a `too_large` drop).
pub fn fit_event(event: Object, max_bytes: usize) -> Result<Option<Fitted>, InvalidEvent> {
    if let Some(json) = measure(&event, max_bytes) {
        return Ok(Some(Fitted { bytes: json.len(), json, event }));
    }
    let mut e = event;
    let done = |e: Object, json: String| Ok(Some(Fitted { bytes: json.len(), json, event: e }));

    // mark(): `argus_truncated: true`, appended to the attributes (or to a new attributes object).
    let mut attrs = match e.get("attributes") {
        None | Some(Value::Null) => Object::new(),
        Some(Value::Object(o)) => o.clone(),
        Some(_) => return Err(InvalidEvent("attributes")),
    };
    attrs.set("argus_truncated", true);
    e.set("attributes", attrs);

    let has_exception = match e.get("exception") {
        Some(Value::Object(_)) => true,
        Some(other) if other.is_truthy() => return Err(InvalidEvent("exception")),
        _ => false,
    };
    if has_exception {
        each_value(&mut e, |v| {
            if let Some(stack) = stack_of(v)? {
                stack.remove("raw");
            }
            Ok(())
        })?;
        if let Some(json) = measure(&e, max_bytes) {
            return done(e, json);
        }
        each_value(&mut e, |v| {
            if let Some(stack) = stack_of(v)? {
                let frames = frames_of(stack)?;
                if frames.len() > KEEP_TOP + KEEP_BOTTOM {
                    frames.drain(KEEP_TOP..frames.len() - KEEP_BOTTOM);
                }
            }
            Ok(())
        })?;
        if let Some(json) = measure(&e, max_bytes) {
            return done(e, json);
        }
        let component_stack = match e.get("exception").and_then(|ex| ex.get("component_stack")) {
            Some(Value::String(cs)) => utf16_longer_than(cs, 1024).then(|| utf16_prefix(cs, 1024).to_owned()),
            _ => None,
        };
        if let Some(cut) = component_stack {
            if let Some(Value::Object(ex)) = e.get_mut("exception") {
                ex.set("component_stack", cut);
            }
            if let Some(json) = measure(&e, max_bytes) {
                return done(e, json);
            }
        }
    }
    for limit in [512, 128] {
        if let Some(attrs) = e.get_mut("attributes") {
            shrink_strings(attrs, limit);
        }
        if let Some(json) = measure(&e, max_bytes) {
            return done(e, json);
        }
    }
    let mut only_mark = Object::new();
    only_mark.set("argus_truncated", true);
    e.set("attributes", only_mark);
    if let Some(json) = measure(&e, max_bytes) {
        return done(e, json);
    }
    if has_exception {
        each_value(&mut e, |v| {
            if let Some(stack) = stack_of(v)? {
                frames_of(stack)?.truncate(16);
            }
            let cut = match v.get("message") {
                Some(Value::String(m)) => utf16_longer_than(m, 256).then(|| utf16_prefix(m, 256).to_owned()),
                _ => return Err(InvalidEvent("exception.values[].message")),
            };
            if let Some(cut) = cut {
                v.set("message", cut);
            }
            Ok(())
        })?;
        if let Some(Value::Object(ex)) = e.get_mut("exception") {
            ex.remove("component_stack");
        }
        if let Some(json) = measure(&e, max_bytes) {
            return done(e, json);
        }
    }
    Ok(None)
}

fn shrink_strings(value: &mut Value, limit: usize) {
    let shrink = |v: &mut Value| match v {
        Value::String(s) => {
            if utf16_longer_than(s, limit) {
                let mut cut = utf16_prefix(s, limit).to_owned();
                cut.push('…');
                *s = cut;
            }
        }
        other => shrink_strings(other, limit),
    };
    match value {
        Value::Array(items) => items.iter_mut().for_each(shrink),
        Value::Object(o) => o.values_mut().for_each(shrink),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    fn obj(s: &str) -> Object {
        match parse(s).unwrap() {
            Value::Object(o) => o,
            _ => panic!("not an object"),
        }
    }

    #[test]
    fn priorities() {
        assert_eq!(priority_of(&obj(r#"{"kind":"crash"}"#)), PRIORITY_CRASH);
        assert_eq!(priority_of(&obj(r#"{"kind":"error"}"#)), PRIORITY_ERROR);
        assert_eq!(priority_of(&obj(r#"{"kind":"health"}"#)), PRIORITY_LOW);
        assert_eq!(priority_of(&obj(r#"{"kind":"domain"}"#)), PRIORITY_NORMAL);
        assert_eq!(priority_of(&obj(r#"{"kind":"domain","level":"debug"}"#)), PRIORITY_LOW);
        assert_eq!(max_bytes_for(&obj(r#"{"kind":"crash"}"#)), 512 * 1024);
    }

    #[test]
    fn small_events_are_untouched() {
        let src = r#"{"event_id":"e","kind":"domain","attributes":{"a":"b"}}"#;
        let fitted = fit_event(obj(src), 1024).unwrap().unwrap();
        assert_eq!(fitted.json, src);
        assert_eq!(fitted.bytes, src.len());
    }

    #[test]
    fn shrinks_in_order_and_gives_up() {
        let big = "x".repeat(3000);
        let src = format!(r#"{{"event_id":"e","kind":"domain","attributes":{{"a":"{big}","n":[1,"{big}"]}}}}"#);
        let fitted = fit_event(obj(&src), 2048).unwrap().unwrap();
        assert!(fitted.json.contains(r#""argus_truncated":true"#));
        assert!(fitted.json.contains(&format!("\"{}…\"", "x".repeat(512))));
        let fitted = fit_event(obj(&src), 100).unwrap().unwrap();
        assert_eq!(fitted.json, r#"{"event_id":"e","kind":"domain","attributes":{"argus_truncated":true}}"#);
        assert!(fit_event(obj(&src), 40).unwrap().is_none());
    }
}

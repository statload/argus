//! User interactions as recipe steps (wire-v1 §9.2, docs/adr/0040).
//!
//! The one exception to "no attribute value enters a recipe": the browser SDK describes the target
//! of a click, submit, field change or named key by role, the wording the app's own code gave it,
//! its test id and a short selector, built to be value-free. The server does not trust that: every
//! field is checked against the grammar the SDK produces and the rule it applies (at most 48 / 64
//! characters, no run of three digits, nothing the scrubber would change), and what fails is left
//! out, never repaired. A typed value is never part of an interaction; a field change carries its
//! input kind and a length class only.

use argus_domain::scrub::{self, ScrubStats};
use serde_json::{Map, Value, json};

use super::sanitize;

const LENGTH_CLASSES: &[&str] = &["empty", "1-8", "9-32", "33-256", "257+"];
const KEYS: &[&str] = &["Enter", "Escape", "Tab", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"];

fn has_digit_run(s: &str) -> bool {
    let mut run = 0;
    for b in s.bytes() {
        run = if b.is_ascii_digit() { run + 1 } else { 0 };
        if run >= 3 {
            return true;
        }
    }
    false
}

/// Wording of the app: one line, at most `max` characters, no run of three digits, nothing that
/// could close a string or a markup context, and unchanged by the scrubber.
pub(crate) fn wording(s: &str, max: usize) -> Option<String> {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = !t.is_empty()
        && t.chars().count() <= max
        && !has_digit_run(&t)
        && !t.chars().any(|c| c.is_control() || matches!(c, '"' | '\\' | '`' | '<' | '>' | '\u{2028}' | '\u{2029}'));
    (plain && scrub::scrub_text(&t, &mut ScrubStats::default()) == t).then_some(t)
}

fn token(s: &str, max: usize) -> Option<String> {
    let ok = !s.is_empty()
        && s.len() <= max
        && s.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    (ok && !has_digit_run(s)).then(|| s.to_string())
}

fn lower_token(s: &str, max: usize) -> Option<String> {
    token(s, max).filter(|t| t.bytes().all(|b| !b.is_ascii_uppercase())).map(|t| t.to_string())
}

/// One part of the SDK's selector: `[attr="value"]`, `#id`, `tag`, `tag[name="x"]`, `tag[type="x"]`.
fn selector_part(p: &str) -> bool {
    if let Some(id) = p.strip_prefix('#') {
        return token(id, 64).is_some();
    }
    let attr = |s: &str| -> bool {
        let Some(inner) = s.strip_prefix('[').and_then(|s| s.strip_suffix("\"]")) else { return false };
        let Some((name, value)) = inner.split_once("=\"") else { return false };
        lower_token(name, 40).is_some() && wording(value, 64).is_some_and(|v| v == value && !value.contains(' '))
    };
    if p.starts_with('[') {
        return attr(p);
    }
    // A tag part may end in its place among same-tag siblings (1–99): structure, not content.
    let p = match p.rfind(":nth-of-type(") {
        Some(i) => {
            let n = p[i + 13..].strip_suffix(')').unwrap_or("x");
            if n.is_empty() || n.len() > 2 || !n.bytes().all(|b| b.is_ascii_digit()) || n.starts_with('0') {
                return false;
            }
            &p[..i]
        }
        None => p,
    };
    match p.find('[') {
        None => lower_token(p, 32).is_some(),
        Some(i) => lower_token(&p[..i], 32).is_some() && (p[i..].starts_with("[name=\"") || p[i..].starts_with("[type=\"")) && attr(&p[i..]),
    }
}

pub(crate) fn selector(s: &str) -> Option<String> {
    let parts: Vec<&str> = s.split(" > ").collect();
    (s.len() <= 240 && parts.len() <= 3 && parts.iter().all(|p| selector_part(p))).then(|| s.to_string())
}

/// The checked target, or `None` when nothing of it can be used to find the element again.
pub(crate) fn target(raw: &Value) -> Option<Value> {
    let mut out = Map::new();
    let str_of = |k: &str| raw[k].as_str();
    if let Some(tag) = str_of("tag").and_then(|t| lower_token(t, 32)) {
        out.insert("tag".into(), json!(tag));
    }
    if let Some(role) = str_of("role").and_then(|r| lower_token(r, 32)) {
        out.insert("role".into(), json!(role));
    }
    if let Some(name) = str_of("name").and_then(|n| wording(n, 48)) {
        out.insert("name".into(), json!(name));
    }
    if let Some(id) = str_of("test_id").and_then(|t| wording(t, 64)).filter(|t| !t.contains(' ')) {
        out.insert("test_id".into(), json!(id));
    }
    if let Some(sel) = str_of("selector").and_then(selector) {
        out.insert("selector".into(), json!(sel));
    }
    if let Some(href) = str_of("href").filter(|h| h.starts_with('/')) {
        out.insert("href".into(), json!(sanitize::route(href)));
    }
    let findable = ["test_id", "selector", "name"].iter().any(|k| out.contains_key(*k));
    findable.then_some(Value::Object(out))
}

/// How a step names its target, for keys and sentences: the test id, else role and name, else the selector.
pub(crate) fn target_key(t: &Value) -> String {
    if let Some(id) = t["test_id"].as_str() {
        return format!("testid={id}");
    }
    match (t["role"].as_str(), t["name"].as_str()) {
        (Some(role), Some(name)) => format!("role={role} name={name}"),
        (None, Some(name)) => format!("name={name}"),
        _ => format!("css={}", t["selector"].as_str().unwrap_or("?")),
    }
}

fn describe(t: &Value) -> String {
    let what = t["role"].as_str().filter(|r| !r.is_empty()).or(t["tag"].as_str()).unwrap_or("element");
    match (t["name"].as_str(), t["test_id"].as_str(), t["selector"].as_str()) {
        (Some(name), _, _) => format!("the {what} `{name}`"),
        (None, Some(id), _) => format!("the {what} with test id `{id}`"),
        (None, None, Some(sel)) => format!("the {what} `{sel}`"),
        _ => format!("the {what}"),
    }
}

pub(crate) struct Interaction {
    pub key: String,
    pub action: String,
    pub detail: Value,
    pub data_requirements: Vec<String>,
}

/// An interaction event (`ui.click` | `ui.submit` | `ui.input` | `ui.key`) as a step, or `None`
/// when it is not one the recipe can use.
pub(crate) fn step(name: &str, attrs: &Value) -> Option<Interaction> {
    let t = target(&attrs["target"])?;
    let tk = target_key(&t);
    let on = describe(&t);
    let href = t["href"].as_str().map(|h| format!(" (a link to `{h}`)")).unwrap_or_default();
    let (what, key, action, extra, needs) = match name {
        "ui.click" => ("click", format!("click:{tk}"), format!("Click {on}{href}"), json!({}), Vec::new()),
        "ui.submit" => ("submit", format!("submit:{tk}"), format!("Submit {on}"), json!({}), Vec::new()),
        "ui.input" => {
            let kind = attrs["input"]["kind"].as_str().and_then(|k| lower_token(k, 20)).unwrap_or_else(|| "text".into());
            let length = attrs["input"]["length"].as_str().filter(|l| LENGTH_CLASSES.contains(l));
            let size = length.map(|l| if l == "empty" { " (it was left empty)".to_string() } else { format!(" ({l} characters)") }).unwrap_or_default();
            let need = if length == Some("empty") {
                Vec::new()
            } else {
                vec![format!("A value for {on} (`{kind}` input{size}): the session's own value is never recorded.")]
            };
            ("input", format!("input:{tk}"), format!("Fill {on} with a `{kind}` value{size}"), json!({ "input": { "kind": kind, "length": length } }), need)
        }
        "ui.key" => {
            let k = attrs["key"].as_str().filter(|k| KEYS.contains(k))?;
            ("key", format!("key:{k} {tk}"), format!("Press `{k}` on {on}"), json!({ "key": k }), Vec::new())
        }
        _ => return None,
    };
    let mut detail = json!({ "interaction": what, "target": t, "target_key": tk });
    if let (Some(d), Some(e)) = (detail.as_object_mut(), extra.as_object()) {
        d.extend(e.clone());
    }
    // Every captured piece of `action` passed `wording` / `selector` / `route`: no backtick, no line break.
    Some(Interaction { key, action, detail, data_requirements: needs })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_is_kept_only_in_the_shape_the_sdk_produces() {
        let t = target(&json!({ "tag": "button", "role": "button", "name": "Send offer", "test_id": "offer-send",
                                "selector": "[data-testid=\"offer-form\"] > button[type=\"submit\"]", "href": "/listings/8841?x=1" }))
        .unwrap();
        assert_eq!(
            t,
            json!({ "tag": "button", "role": "button", "name": "Send offer", "test_id": "offer-send",
                    "selector": "[data-testid=\"offer-form\"] > button[type=\"submit\"]", "href": "/listings/:id" })
        );
        // Values that carry data, could leave a string, or that the scrubber would change: dropped, not repaired.
        let hostile = target(&json!({ "tag": "BUTTON<script>", "role": "button", "name": "Pay 950000 TL", "test_id": "row-88412",
                                      "selector": "#a'); process.exit(1); ('" }));
        assert_eq!(hostile, None, "nothing findable is left");
        for bad in ["ali@example.com", "a\"b", "`tick`", "Bearer abcdefghijklmnop", "a\\b", "x\u{7}y"] {
            assert_eq!(wording(bad, 48), None, "{bad:?}");
        }
        // Line breaks of any kind are white space: collapsed onto one line.
        assert_eq!(wording("line\nbreak\u{2028}here", 48).as_deref(), Some("line break here"));
        assert_eq!(wording("  Send   offer ", 48).as_deref(), Some("Send offer"));
        for bad in ["a > b > c > d", "div[onclick=\"x\"]", "[data-testid=\"a\" i]", "#1abc", "*", "a, b", "[data-testid=\"x\"]:has(y)"] {
            assert_eq!(selector(bad), None, "{bad}");
        }
        assert!(selector("form#offer > input[name=\"email\"]").is_none(), "the SDK never joins a tag and an id");
        assert_eq!(selector("#offer > input[name=\"email\"]").as_deref(), Some("#offer > input[name=\"email\"]"));
        assert!(selector("p:nth-of-type(2) > button:nth-of-type(4)").is_some());
        assert!(selector("button[type=\"submit\"]:nth-of-type(12)").is_some());
        for bad in
            ["button:nth-of-type(100)", "button:nth-of-type(0)", "button:nth-of-type()", "button:nth-of-type(2n+1)", "[data-testid=\"x\"]:nth-of-type(1)"]
        {
            assert_eq!(selector(bad), None, "{bad}");
        }
    }

    #[test]
    fn interactions_become_steps_without_values() {
        let s = step(
            "ui.input",
            &json!({ "target": { "tag": "input", "role": "textbox", "name": "E-mail", "selector": "#email" },
                                          "input": { "kind": "email", "length": "9-32", "value": "ali@example.com" } }),
        )
        .unwrap();
        assert_eq!(s.key, "input:role=textbox name=E-mail");
        assert_eq!(s.action, "Fill the textbox `E-mail` with a `email` value (9-32 characters)");
        assert_eq!(s.detail["input"], json!({ "kind": "email", "length": "9-32" }));
        assert!(!format!("{:?}", s.detail).contains("ali@"));
        assert_eq!(s.data_requirements.len(), 1);
        let k = step("ui.key", &json!({ "target": { "tag": "input", "selector": "input[name=\"q\"]" }, "key": "Enter" })).unwrap();
        assert_eq!(k.key, "key:Enter css=input[name=\"q\"]");
        assert!(step("ui.key", &json!({ "target": { "selector": "#q" }, "key": "a" })).is_none());
        assert!(step("ui.scroll", &json!({ "target": { "selector": "#q" } })).is_none());
        let c = step("ui.click", &json!({ "target": { "tag": "button", "test_id": "pay" } })).unwrap();
        assert_eq!((c.key.as_str(), c.action.as_str()), ("click:testid=pay", "Click the button with test id `pay`"));
    }
}

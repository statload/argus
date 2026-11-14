//! PII scrubbing, wire-v1 §10 — the same rules, in the same order, as
//! `packages/sdk-core/src/scrub.ts`. The conformance corpus (`fixtures/conformance`) is replayed
//! against both; a change here without the same change there fails one of the two suites.
//!
//! Where the TypeScript throws on a mistyped field (a number where the wire has a string, a stack
//! without `frames`), this returns `Err` — the event is not a wire-v1 event and is dropped by the
//! caller, exactly as the SDK drops it.
#![forbid(unsafe_code)]

use std::sync::LazyLock;

use regex_lite::Regex;
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

use crate::json::{Object, Value, js_string};
use crate::limits;
use crate::shapes;
use crate::text::{is_js_whitespace, truncate_chars, truncate_utf8, utf16_longer_than};

pub const REDACTED: &str = "[redacted]";
pub const TRUNCATED: &str = "[truncated]";

const SUBSTRING_KEYS: [&str; 14] = [
    "password",
    "passwd",
    "secret",
    "token",
    "authorization",
    "cookie",
    "api_key",
    "apikey",
    "sessionid",
    "session_id",
    "creditcard",
    "credit_card",
    "cardnumber",
    "card_number",
];
const WORD_KEYS: [&str; 8] = ["pin", "otp", "cvv", "cvc", "ssn", "tckn", "iban", "card"];
const MAX_ARRAY_LEN: usize = 64;

/// The event is not shaped like a wire-v1 event; the string names the offending field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidEvent(pub &'static str);

impl std::fmt::Display for InvalidEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid event: {}", self.0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct ScrubOptions {
    /// Extra case-insensitive substrings that mark a key as sensitive.
    pub extra_sensitive_keys: Vec<String>,
    /// Allowed top-level attribute keys per `domain` event name (`*` = any name).
    pub attribute_allowlist: Option<Vec<(String, Vec<String>)>>,
}

impl ScrubOptions {
    /// Reads `{ "extraSensitiveKeys": [...], "attributeAllowlist": { name: [...] } }`, the JSON
    /// form of the SDK's `ScrubOptions`. Anything of another type is ignored.
    pub fn from_json(v: Option<&Value>) -> Self {
        let mut out = ScrubOptions::default();
        let Some(o) = v.and_then(Value::as_object) else {
            return out;
        };
        if let Some(keys) = o.get("extraSensitiveKeys").and_then(Value::as_array) {
            out.extra_sensitive_keys = keys.iter().filter_map(Value::as_str).filter(|k| !k.is_empty()).map(str::to_lowercase).collect();
        }
        if let Some(allow) = o.get("attributeAllowlist").and_then(Value::as_object) {
            let lists = allow.iter().filter_map(|(name, keys)| {
                let keys = keys.as_array()?.iter().filter_map(Value::as_str).map(str::to_owned).collect();
                Some((name.to_owned(), keys))
            });
            out.attribute_allowlist = Some(lists.collect());
        }
        out
    }

    fn allowlist_for(&self, name: &str) -> Option<&[String]> {
        let lists = self.attribute_allowlist.as_ref()?;
        let find = |n: &str| lists.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_slice());
        find(name).or_else(|| find("*"))
    }
}

/* -------------------------------------------------------------------- keys */

fn char_string(c: char, f: impl Fn(char) -> String) -> (String, String) {
    (c.to_string(), f(c))
}

/// `c !== c.toLowerCase() && c === c.toUpperCase()` on one UTF-16 unit: a character outside the
/// BMP is two surrogates there and never has a case.
fn is_upper(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_uppercase();
    }
    if c.len_utf16() != 1 {
        return false;
    }
    let (s, lower) = char_string(c, |c| c.to_lowercase().collect());
    s != lower && s == c.to_uppercase().collect::<String>()
}

fn is_lower(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_lowercase();
    }
    if c.len_utf16() != 1 {
        return false;
    }
    let (s, upper) = char_string(c, |c| c.to_uppercase().collect());
    s != upper && s == c.to_lowercase().collect::<String>()
}

/// `\p{L}` or `\p{N}`.
fn is_letter_or_number(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_alphanumeric();
    }
    matches!(c.general_category_group(), GeneralCategoryGroup::Letter | GeneralCategoryGroup::Number)
}

/// Splits on non-alphanumerics and camelCase boundaries (`userPin`, `OTPCode`).
pub fn key_segments(key: &str) -> Vec<&str> {
    let chars: Vec<(usize, char)> = key.char_indices().collect();
    let mut bounds = vec![0usize];
    for i in 1..chars.len() {
        let (idx, cur) = chars[i];
        let prev = chars[i - 1].1;
        let next = chars.get(i + 1).map(|c| c.1);
        let lower_to_upper = (is_lower(prev) || prev.is_ascii_digit()) && is_upper(cur);
        let acronym_end = is_upper(prev) && is_upper(cur) && next.is_some_and(is_lower);
        if lower_to_upper || acronym_end {
            bounds.push(idx);
        }
    }
    bounds.push(key.len());
    let mut out = Vec::new();
    for w in bounds.windows(2) {
        out.extend(key[w[0]..w[1]].split(|c: char| !is_letter_or_number(c)).filter(|s| !s.is_empty()));
    }
    out
}

/// `extra_lower` must already be lowercased (see `ScrubOptions::from_json`).
pub fn is_sensitive_key(key: &str, extra_lower: &[String]) -> bool {
    let lower = key.to_lowercase();
    if SUBSTRING_KEYS.iter().any(|k| lower.contains(k)) {
        return true;
    }
    if extra_lower.iter().any(|k| !k.is_empty() && lower.contains(k.as_str())) {
        return true;
    }
    key_segments(key).iter().any(|seg| WORD_KEYS.contains(&seg.to_lowercase().as_str()))
}

/// A key one of whose word segments is `version` (`app_version`, `osVersion`, `min.version`): its
/// value is a version, so rule 8 does not read `1.2.3.4` there as an IP address (`isVersionKey`).
pub fn is_version_key(key: &str) -> bool {
    key_segments(key).iter().any(|seg| seg.to_lowercase() == "version")
}

/* ---------------------------------------------------------------- patterns */

// The JS patterns run without the `u` flag: `\d`, `\b` and `/i` are ASCII, `\s` is the JS
// whitespace set. regex-lite's `\d`, `\b` and `(?i)` are ASCII as well; `\s` is spelled out.
const JS_WS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

fn re(pattern: &str) -> Regex {
    // Constant patterns, compiled by the unit tests of this module.
    Regex::new(pattern).expect("static pattern")
}

static RE_JWT: LazyLock<Regex> = LazyLock::new(|| re(r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}"));
static RE_BEARER: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"(?i)\bbearer[{JS_WS}]+[A-Za-z0-9._~+/=-]{{8,}}")));
static RE_EMAIL: LazyLock<Regex> = LazyLock::new(|| re(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"));
static RE_URL: LazyLock<Regex> = LazyLock::new(|| re(&format!(r#"https?://[^{JS_WS}"'<>)]+"#)));
static RE_CARD: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:[0-9][ -]?){12,18}[0-9]\b"));
static RE_PHONE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:\+90|0090|\b0)[ -]?5[0-9]{2}[ -]?[0-9]{3}[ -]?[0-9]{2}[ -]?[0-9]{2}\b"));
static RE_TCKN: LazyLock<Regex> = LazyLock::new(|| re(r"\b[1-9][0-9]{10}\b"));
static RE_UUID_ANY: LazyLock<Regex> = LazyLock::new(|| re(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"));

pub fn luhn_ok(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    for (pos, d) in digits.iter().rev().enumerate() {
        let mut v = u32::from(*d);
        if pos % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum.is_multiple_of(10)
}

pub fn tckn_ok(s: &str) -> bool {
    let d: Vec<u32> = s.bytes().map(|b| u32::from(b.wrapping_sub(b'0'))).collect();
    if d.len() != 11 || d[0] == 0 || d.iter().any(|v| *v > 9) {
        return false;
    }
    let odd = d[0] + d[2] + d[4] + d[6] + d[8];
    let even = d[1] + d[3] + d[5] + d[7];
    let d10 = (odd * 7 + 100 - even) % 10; // +100 keeps the subtraction non-negative
    let d11 = d[..10].iter().sum::<u32>() % 10;
    d10 == d[9] && d11 == d[10]
}

fn is_uuid(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 36 && b.iter().enumerate().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { *c == b'-' } else { c.is_ascii_hexdigit() })
}

fn is_id_segment(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    seg.bytes().all(|b| b.is_ascii_digit())
        || is_uuid(seg)
        || (seg.len() >= 16 && seg.bytes().all(|b| b.is_ascii_hexdigit()))
        || seg.contains('@')
        || seg.contains("%40")
}

/// Removes query/fragment and replaces id-like segments with `:id`.
pub fn normalize_path(path: &str) -> String {
    let p = path.find(['?', '#']).map_or(path, |cut| &path[..cut]);
    p.split('/').map(|seg| if is_id_segment(seg) { ":id" } else { seg }).collect::<Vec<_>>().join("/")
}

/// `scheme://[userinfo@]host[:port]/path?query#frag` → no userinfo/query/fragment, ids → `:id`.
pub fn normalize_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return normalize_path(url);
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    format!("{scheme}://{host}{}", normalize_path(path))
}

/// Frame `file`: only query string and fragment are removed so hashed chunk names survive.
pub fn strip_query(file: &str) -> &str {
    file.find(['?', '#']).map_or(file, |cut| &file[..cut])
}

/// `String.prototype.replace` with a global pattern and a callback; `None` keeps the match.
fn replace_matches(re: &Regex, s: String, mut f: impl FnMut(&str, usize, usize) -> Option<String>) -> String {
    let mut out: Option<String> = None;
    let mut last = 0;
    for m in re.find_iter(&s) {
        if let Some(rep) = f(m.as_str(), m.start(), m.end()) {
            let o = out.get_or_insert_with(|| String::with_capacity(s.len()));
            o.push_str(&s[last..m.start()]);
            o.push_str(&rep);
            last = m.end();
        }
    }
    match out {
        None => s,
        Some(mut o) => {
            o.push_str(&s[last..]);
            o
        }
    }
}

/// Digit rules 9–11 never replace a match that overlaps a UUID-shaped token (wire-v1 §10): an
/// all-digit debug image UUID must survive for symbol matching.
fn replace_digits(re: &Regex, s: String, f: impl Fn(&str) -> Option<String>) -> String {
    if !re.is_match(&s) {
        return s;
    }
    let spans: Vec<(usize, usize)> = RE_UUID_ANY.find_iter(&s).map(|m| (m.start(), m.end())).collect();
    replace_matches(re, s, |m, start, end| if spans.iter().any(|(a, b)| start < *b && *a < end) { None } else { f(m) })
}

fn contains_ignore_ascii_case(haystack: &str, needle: &[u8]) -> bool {
    haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

/// `ips` false: the value is under a version key (rule 8 does not apply).
fn scrub_string(input: &str, with_urls: bool, ips: bool) -> String {
    let mut s = input.to_owned();
    let n = &mut 0;
    // The guards below only skip a pattern that cannot match; they never change a result.
    if s.contains("eyJ") {
        s = replace_matches(&RE_JWT, s, |_, _, _| Some("[jwt]".into()));
    }
    if contains_ignore_ascii_case(&s, b"bearer") {
        s = replace_matches(&RE_BEARER, s, |_, _, _| Some("Bearer [redacted]".into()));
    }
    s = shapes::mask_credentials(s, n);
    s = shapes::mask_named_secrets(s, n);
    if s.contains('@') {
        s = replace_matches(&RE_EMAIL, s, |_, _, _| Some("[email]".into()));
    }
    if with_urls && s.contains("://") {
        s = replace_matches(&RE_URL, s, |m, _, _| Some(normalize_url(m)));
    }
    s = shapes::mask_ibans(s, n);
    if ips {
        s = shapes::mask_ips(s, n);
    }
    let digits = s.bytes().filter(u8::is_ascii_digit).count();
    if digits >= 13 {
        s = replace_digits(&RE_CARD, s, |m| {
            let d: Vec<u8> = m.bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
            ((13..=19).contains(&d.len()) && luhn_ok(&d)).then(|| "[card]".into())
        });
    }
    if digits >= 11 {
        s = replace_digits(&RE_PHONE, s, |_| Some("[phone]".into()));
        s = replace_digits(&RE_TCKN, s, |m| tckn_ok(m).then(|| "[tckn]".into()));
    }
    s
}

/// All value rules including embedded URL normalization (messages, attribute strings).
pub fn scrub_text(input: &str) -> String {
    scrub_string(input, true, true)
}

/// Every rule but URL normalisation (6): for code-location text (raw stacks, component stacks, report leaves).
pub fn scrub_code_text(input: &str) -> String {
    scrub_string(input, false, true)
}

fn looks_like_path(s: &str) -> bool {
    s.starts_with('/') && !s.contains(is_js_whitespace)
}

/* ------------------------------------------------------------------- walks */

/// A top-level attribute key whose string value is a protocol identifier while it matches the grammar.
type IdentifierKey = (&'static str, fn(&str) -> bool);

fn slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let rest = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-');
    (1..=100).contains(&b.len()) && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(rest)
}

fn check_in_id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

const CHECK_IN_IDENTIFIERS: &[IdentifierKey] = &[("monitor", slug_ok), ("check_in_id", check_in_id_ok)];

/// Protocol identifiers inside `attributes` (wire-v1 §10; `IDENTIFIER_ATTRIBUTES` in
/// packages/sdk-core/src/scrub.ts, `identifier_attributes` in crates/domain/src/scrub.rs): the
/// server validates these values as identifiers, so rewriting one loses the event. The list is
/// closed and positional — event kind + name + top-level key — never a pattern on key names.
fn identifier_attributes(kind: Option<&Value>, name: Option<&Value>) -> &'static [IdentifierKey] {
    match (kind.and_then(Value::as_str), name.and_then(Value::as_str)) {
        (Some("health"), Some("argus.monitor.checkin")) => CHECK_IN_IDENTIFIERS,
        _ => &[],
    }
}

struct Walk<'a> {
    extra: &'a [String],
    /// true → attribute limits + URL rules; false → report payload (code text).
    bounded: bool,
    /// Identifier keys of the top-level object (depth 1) only.
    ids: &'static [IdentifierKey],
}

fn scrub_leaf_string(s: &str, w: &Walk, ips: bool) -> String {
    if !w.bounded {
        return scrub_string(s, false, ips);
    }
    let out = if looks_like_path(s) { scrub_string(&normalize_path(s), true, ips) } else { scrub_string(s, true, ips) };
    truncate_utf8(out, limits::MAX_ATTRIBUTE_STRING_BYTES)
}

fn scrub_any(value: &Value, depth: usize, w: &Walk, ips: bool) -> Value {
    match value {
        Value::String(s) => Value::String(scrub_leaf_string(s, w, ips)),
        Value::Number(n) => {
            if n.is_finite() {
                Value::Number(*n)
            } else {
                Value::Null
            }
        }
        Value::Bool(_) | Value::Null => value.clone(),
        Value::Array(_) | Value::Object(_) => {
            // Containers nested beyond the depth limit are replaced, never silently flattened.
            if w.bounded && depth >= limits::MAX_ATTRIBUTE_DEPTH - 1 {
                return TRUNCATED.into();
            }
            if !w.bounded && depth >= limits::MAX_JSON_DEPTH - 4 {
                return TRUNCATED.into();
            }
            match value {
                Value::Array(items) => {
                    let n = if w.bounded { items.len().min(MAX_ARRAY_LEN) } else { items.len() };
                    Value::Array(items[..n].iter().map(|v| scrub_any(v, depth + 1, w, ips)).collect())
                }
                Value::Object(o) => Value::Object(scrub_object(o, depth + 1, w, ips)),
                _ => Value::Null,
            }
        }
    }
}

fn scrub_object(obj: &Object, depth: usize, w: &Walk, ips: bool) -> Object {
    let mut out = Object::new();
    let mut count = 0;
    for (key, raw) in obj.iter() {
        if w.bounded {
            if count >= limits::MAX_ATTRIBUTE_KEYS {
                break;
            }
            if utf16_longer_than(key, limits::MAX_ATTRIBUTE_KEY_CHARS) {
                continue;
            }
        }
        let value = if is_sensitive_key(key, w.extra) {
            if raw.is_null() { Value::Null } else { REDACTED.into() }
        } else if depth == 1 && w.ids.iter().any(|(k, ok)| *k == key && raw.as_str().is_some_and(ok)) {
            raw.clone()
        } else {
            scrub_any(raw, depth, w, ips && !is_version_key(key))
        };
        count += 1;
        // In JS `out['__proto__'] = v` assigns the prototype, not a property: the key is counted
        // and then absent from the result. The same here, so both sides emit the same bytes.
        if key != "__proto__" {
            out.set(key, value);
        }
    }
    out
}

/// Recursive attribute scrubbing + structural bounds. Anything but an object gives `{}`.
pub fn scrub_attributes(attrs: &Value, opts: &ScrubOptions) -> Object {
    scrub_attributes_of(attrs, opts, &[])
}

/// [`scrub_attributes`] for the attributes of one event: its identifier positions are kept.
fn scrub_attributes_of(attrs: &Value, opts: &ScrubOptions, ids: &'static [IdentifierKey]) -> Object {
    match attrs {
        Value::Object(o) => scrub_object(o, 1, &Walk { extra: &opts.extra_sensitive_keys, bounded: true, ids }, true),
        _ => Object::new(),
    }
}

/// Report payloads: sensitive keys + code-text rules on string leaves.
pub fn scrub_report_payload(payload: &Value, opts: &ScrubOptions) -> Object {
    match payload {
        Value::Object(o) => scrub_object(o, 1, &Walk { extra: &opts.extra_sensitive_keys, bounded: false, ids: &[] }, true),
        _ => Object::new(),
    }
}

fn required_string<'a>(v: &'a Value, field: &'static str) -> Result<&'a str, InvalidEvent> {
    v.as_str().ok_or(InvalidEvent(field))
}

pub fn scrub_exception(ex: &Object) -> Result<Object, InvalidEvent> {
    let Some(Value::Array(values)) = ex.get("values") else {
        return Err(InvalidEvent("exception.values"));
    };
    let mut out_values = Vec::with_capacity(values.len().min(limits::MAX_CAUSE_CHAIN));
    let empty = Object::new();
    for v in values.iter().take(limits::MAX_CAUSE_CHAIN) {
        let v = match v {
            Value::Null => return Err(InvalidEvent("exception.values[]")),
            Value::Object(o) => o,
            _ => &empty, // a primitive has no `type`, `message` or `stack` in JS either
        };
        let mut value = Object::new();
        let ty = match v.get("type") {
            Some(t) if t.is_truthy() => js_string(t),
            _ => "Error".to_owned(),
        };
        value.set("type", truncate_chars(&ty, limits::MAX_NAME_CHARS));
        let message = match v.get("message") {
            None | Some(Value::Null) => String::new(),
            Some(m) => js_string(m),
        };
        value.set("message", truncate_utf8(scrub_text(&message), limits::MAX_MESSAGE_BYTES));
        if let Some(stack) = v.get("stack").filter(|s| s.is_truthy()) {
            let Value::Object(stack) = stack else {
                return Err(InvalidEvent("exception.values[].stack"));
            };
            let Some(Value::Array(frames)) = stack.get("frames") else {
                return Err(InvalidEvent("exception.values[].stack.frames"));
            };
            let mut out_frames = Vec::with_capacity(frames.len().min(limits::MAX_FRAMES));
            for f in frames.iter().take(limits::MAX_FRAMES) {
                match f {
                    Value::Null => return Err(InvalidEvent("exception.values[].stack.frames[]")),
                    Value::Object(frame) => match frame.get("file").filter(|file| file.is_truthy()) {
                        None => out_frames.push(f.clone()),
                        Some(file) => {
                            let file = required_string(file, "exception.values[].stack.frames[].file")?;
                            let mut frame = frame.clone();
                            frame.set("file", strip_query(file));
                            out_frames.push(Value::Object(frame));
                        }
                    },
                    _ => out_frames.push(f.clone()),
                }
            }
            let mut out_stack = stack.clone();
            out_stack.set("frames", Value::Array(out_frames));
            if let Some(raw) = stack.get("raw") {
                let raw = required_string(raw, "exception.values[].stack.raw")?;
                out_stack.set("raw", truncate_utf8(scrub_code_text(raw), limits::MAX_RAW_STACK_BYTES));
            }
            value.set("stack", out_stack);
        }
        out_values.push(Value::Object(value));
    }
    let mut out = ex.clone();
    out.set("values", Value::Array(out_values));
    if let Some(cs) = ex.get("component_stack") {
        let cs = required_string(cs, "exception.component_stack")?;
        out.set("component_stack", truncate_utf8(scrub_code_text(cs), limits::MAX_COMPONENT_STACK_BYTES));
    }
    Ok(out)
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn id_matches(v: Option<&Value>, len: usize) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| is_lower_hex(s, len))
}

/// `Object.prototype.hasOwnProperty.call(attrs, k) → attrs[k]` for an object or an array.
fn own_property(attrs: &Value, key: &str) -> Option<Value> {
    match attrs {
        Value::Object(o) => o.get(key).cloned(),
        Value::Array(items) => {
            if key == "length" {
                return Some(Value::Number(items.len() as f64));
            }
            let canonical = key == "0" || (!key.starts_with('0') && !key.is_empty() && key.bytes().all(|b| b.is_ascii_digit()));
            if canonical { key.parse::<usize>().ok().and_then(|i| items.get(i)).cloned() } else { None }
        }
        _ => None,
    }
}

/// The wire form of a flag set (wire-v1 §3.2) — `scrubFlags` of the SDK: at most `MAX_FLAGS`
/// entries in the given order, keys of 1 to `MAX_FLAG_KEY_CHARS` UTF-16 units, variants a string
/// (value rules, then cut to `MAX_FLAG_VARIANT_CHARS`), a boolean or a finite number. Anything
/// else is left out; `None` when nothing remains or `flags` is not an object.
///
/// Flag keys are not checked against the sensitive-key list: they are configuration names
/// (`new_token_flow`), and redacting the variant of one would hide what is being asked.
pub fn scrub_flags(flags: &Value) -> Option<Object> {
    let Value::Object(obj) = flags else {
        return None;
    };
    let mut out = Object::new();
    let mut count = 0;
    for (key, raw) in obj.iter() {
        if count >= limits::MAX_FLAGS {
            break;
        }
        // `__proto__` cannot be an ordinary property of a JS object: the SDK skips it, so does the core.
        if key.is_empty() || key == "__proto__" || utf16_longer_than(key, limits::MAX_FLAG_KEY_CHARS) {
            continue;
        }
        let variant = match raw {
            Value::String(s) => Value::String(truncate_chars(&scrub_string(s, true, !is_version_key(key)), limits::MAX_FLAG_VARIANT_CHARS).to_owned()),
            Value::Bool(_) => raw.clone(),
            Value::Number(n) if n.is_finite() => raw.clone(),
            _ => continue,
        };
        count += 1;
        out.set(key, variant);
    }
    (count > 0).then_some(out)
}

/// Applies the per-field rules of wire-v1 §10 and the field bounds of §3 (`scrubEvent`).
/// Identifier fields are validated, never pattern-scrubbed.
pub fn scrub_event(event: Value, opts: &ScrubOptions) -> Result<Value, InvalidEvent> {
    let Value::Object(mut e) = event else {
        return Err(InvalidEvent("event"));
    };
    if let Some(name) = e.get("name") {
        let name = truncate_chars(required_string(name, "name")?, limits::MAX_NAME_CHARS).to_owned();
        e.set("name", name);
    }
    if let Some(subject) = e.get("subject_id") {
        // An over-long subject is not truncated (that would alias another identity) — it is removed.
        if !subject.as_str().is_some_and(|s| !s.is_empty() && !utf16_longer_than(s, limits::MAX_SUBJECT_ID_CHARS)) {
            e.remove("subject_id");
        }
    }
    if let Some(request) = e.get("request_id")
        && !request.as_str().is_some_and(|s| !utf16_longer_than(s, limits::MAX_REQUEST_ID_CHARS))
    {
        e.remove("request_id");
    }
    if let Some(set) = e.get("artifact_set_id")
        && utf16_longer_than(required_string(set, "artifact_set_id")?, limits::MAX_ARTIFACT_SET_ID_CHARS)
    {
        e.remove("artifact_set_id");
    }
    if let Some(code) = e.get("error_code") {
        let code = truncate_chars(required_string(code, "error_code")?, limits::MAX_ERROR_CODE_CHARS).to_owned();
        e.set("error_code", code);
    }
    if e.contains("trace_id") && !id_matches(e.get("trace_id"), 32) {
        e.remove("trace_id");
        e.remove("span_id");
        e.remove("parent_span_id");
    }
    if e.contains("span_id") && !id_matches(e.get("span_id"), 16) {
        e.remove("span_id");
    }
    if e.contains("parent_span_id") && !id_matches(e.get("parent_span_id"), 16) {
        e.remove("parent_span_id");
    }

    if let Some(attrs) = e.get("attributes") {
        let is_domain = e.get("kind").and_then(Value::as_str) == Some("domain");
        let name = e.get("name").and_then(Value::as_str).unwrap_or("");
        let allow = if is_domain && matches!(attrs, Value::Object(_) | Value::Array(_)) { opts.allowlist_for(name) } else { None };
        let ids = identifier_attributes(e.get("kind"), e.get("name"));
        let scrubbed = match allow {
            None => scrub_attributes_of(attrs, opts, ids),
            Some(allow) => {
                let mut filtered = Object::new();
                for k in allow {
                    if let Some(v) = own_property(attrs, k)
                        && k != "__proto__"
                    {
                        filtered.set(k.as_str(), v);
                    }
                }
                scrub_attributes_of(&Value::Object(filtered), opts, ids)
            }
        };
        if scrubbed.is_empty() {
            e.remove("attributes");
        } else {
            e.set("attributes", scrubbed);
        }
    }
    if let Some(flags) = e.get("flags") {
        match scrub_flags(flags) {
            Some(flags) => e.set("flags", flags),
            None => {
                e.remove("flags");
            }
        }
    }
    if let Some(ex) = e.get("exception").filter(|ex| ex.is_truthy()) {
        let Value::Object(ex) = ex else {
            return Err(InvalidEvent("exception"));
        };
        let scrubbed = scrub_exception(ex)?;
        e.set("exception", scrubbed);
    }
    if let Some(Value::Object(report)) = e.get("report")
        && let Some(payload) = report.get("payload")
    {
        let payload = scrub_report_payload(payload, opts);
        let mut report = report.clone();
        report.set("payload", payload);
        e.set("report", report);
    }
    Ok(Value::Object(e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    #[test]
    fn patterns_compile() {
        for re in [&RE_JWT, &RE_BEARER, &RE_EMAIL, &RE_URL, &RE_CARD, &RE_PHONE, &RE_TCKN, &RE_UUID_ANY] {
            assert!(!re.is_match(""));
        }
    }

    #[test]
    fn sensitive_keys() {
        for k in [
            "password",
            "userPassword",
            "auth_token",
            "Authorization",
            "apiKey",
            "API_KEY",
            "pin",
            "userPin",
            "OTPCode",
            "otp_code",
            "card",
            "cardNumber",
            "iban",
            "session_id",
            "set-cookie",
        ] {
            assert!(is_sensitive_key(k, &[]), "{k} should be sensitive");
        }
        for k in ["shipping", "ping", "opinion", "hotpath", "session_count", "cardinality", "pinned", "duration_ms", "error_code", "route"] {
            assert!(!is_sensitive_key(k, &[]), "{k} should not be sensitive");
        }
        assert!(is_sensitive_key("myCustomerRef", &["customerref".to_owned()]));
        assert_eq!(key_segments("userPin2FA_code"), ["user", "Pin2", "FA", "code"]);
    }

    #[test]
    fn value_patterns() {
        assert_eq!(scrub_text("mail ali.veli+x@example.com.tr now"), "mail [email] now");
        assert_eq!(scrub_text("got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.abcdefghijk"), "got [jwt]");
        assert_eq!(scrub_text("Authorization: Bearer abcdef123456.xyz"), "Authorization: Bearer [redacted]");
        assert_eq!(scrub_text("card 4111 1111 1111 1111 declined"), "card [card] declined");
        assert_eq!(scrub_text("order 4111111111111112 ok"), "order 4111111111111112 ok");
        assert_eq!(scrub_text("ara +90 532 123 45 67"), "ara [phone]");
        assert_eq!(scrub_text("tel 05321234567."), "tel [phone].");
        assert_eq!(scrub_text("kimlik 10000000146"), "kimlik [tckn]");
        assert_eq!(scrub_text("id 12345678901"), "id 12345678901");
        assert_eq!(scrub_text("GET https://api.example.com/v1/users/42?email=a@b.co failed"), "GET https://api.example.com/v1/users/:id failed");
        let id = "40000000-0000-4111-8111-111111111111";
        assert_eq!(scrub_text(id), id);
    }

    #[test]
    fn event_rules() {
        let event = parse(
            r#"{"event_id":"e","kind":"error","occurred_at":"t","subject_id":"","trace_id":"nope","span_id":"0123456789abcdef",
                "attributes":{"password":"x","note":"a@b.co","path":"/offers/987654/edit?x=1","__proto__":{"a":1}},
                "exception":{"values":[{"type":"","message":"mail a@b.co","stack":{"format":"js","frames":[{"file":"a.js?v=1#x"}],"raw":"at a@b.co"}}]},
                "report":{"format":"kscrash_json","payload":{"token":"t","url":"https://a/b?c=1"}}}"#,
        )
        .unwrap();
        let out = scrub_event(event, &ScrubOptions::default()).unwrap().to_json();
        assert_eq!(
            out,
            concat!(
                r#"{"event_id":"e","kind":"error","occurred_at":"t","#,
                r#""attributes":{"password":"[redacted]","note":"[email]","path":"/offers/:id/edit"},"#,
                r#""exception":{"values":[{"type":"Error","message":"mail [email]","stack":{"format":"js","frames":[{"file":"a.js"}],"raw":"at [email]"}}]},"#,
                r#""report":{"format":"kscrash_json","payload":{"token":"[redacted]","url":"https://a/b?c=1"}}}"#
            )
        );
        for bad in [
            r#"[]"#,
            r#"{"name":5}"#,
            r#"{"exception":{"values":"x"}}"#,
            r#"{"exception":{"values":[null]}}"#,
            r#"{"exception":{"values":[{"stack":{}}]}}"#,
            r#"{"exception":7}"#,
        ] {
            assert!(scrub_event(parse(bad).unwrap(), &ScrubOptions::default()).is_err(), "{bad}");
        }
    }
}

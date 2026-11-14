//! PII scrubbing, wire-v1 §10. Runs in the server before anything is written durably.
//! The SDKs implement the same rules before spooling; this is the second line of defence.

use argus_scrub_shapes::{keys::is_version_key, shapes};
use regex::{Captures, Regex};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::sync::LazyLock;

use crate::limits;

pub const REDACTED: &str = "[redacted]";

#[derive(Debug, Default, Clone, Copy)]
pub struct ScrubStats {
    pub redactions: u32,
    pub truncations: u32,
}

const SUBSTRING_KEYS: &[&str] = &[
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
const WORD_KEYS: &[&str] = &["pin", "otp", "cvv", "cvc", "ssn", "tckn", "iban", "card"];

pub fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if SUBSTRING_KEYS.iter().any(|k| lower.contains(k)) {
        return true;
    }
    key_segments(key).any(|seg| WORD_KEYS.iter().any(|w| seg.eq_ignore_ascii_case(w)))
}

/// Splits on non-alphanumerics and camelCase boundaries (`userPin`, `OTPCode`).
fn key_segments(key: &str) -> impl Iterator<Item = &str> {
    let chars: Vec<(usize, char)> = key.char_indices().collect();
    let mut bounds = vec![0usize];
    for i in 1..chars.len() {
        let (idx, cur) = chars[i];
        let prev = chars[i - 1].1;
        let next = chars.get(i + 1).map(|c| c.1);
        let lower_to_upper = (prev.is_lowercase() || prev.is_ascii_digit()) && cur.is_uppercase();
        let acronym_end = prev.is_uppercase() && cur.is_uppercase() && next.is_some_and(|n| n.is_lowercase());
        if lower_to_upper || acronym_end {
            bounds.push(idx);
        }
    }
    bounds.push(key.len());
    let pieces: Vec<&str> = bounds.windows(2).map(|w| &key[w[0]..w[1]]).collect();
    pieces.into_iter().flat_map(|p| p.split(|c: char| !c.is_alphanumeric())).filter(|s| !s.is_empty())
}

static RE_JWT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}").unwrap());
static RE_BEARER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}").unwrap());
static RE_EMAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}").unwrap());
static RE_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https?://[^\s"'<>)]+"#).unwrap());
static RE_CARD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:\d[ -]?){12,18}\d\b").unwrap());
static RE_PHONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:\+90|0090|\b0)[ -]?5\d{2}[ -]?\d{3}[ -]?\d{2}[ -]?\d{2}\b").unwrap());
static RE_TCKN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[1-9]\d{10}\b").unwrap());
static RE_UUID_ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}").unwrap());
static RE_UUID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$").unwrap());

fn luhn_ok(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    for (i, d) in digits.iter().rev().enumerate() {
        let mut v = u32::from(*d);
        if i % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum.is_multiple_of(10)
}

fn tckn_ok(s: &str) -> bool {
    let d: Vec<u32> = s.bytes().map(|b| u32::from(b - b'0')).collect();
    if d.len() != 11 || d[0] == 0 {
        return false;
    }
    let odd = d[0] + d[2] + d[4] + d[6] + d[8];
    let even = d[1] + d[3] + d[5] + d[7];
    let d10 = (odd * 7 + 100 - even) % 10; // +100 keeps the subtraction non-negative
    let d11 = (d[..10].iter().sum::<u32>()) % 10;
    d10 == d[9] && d11 == d[10]
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// All value rules including embedded URL normalization.
    Full,
    /// Every rule but URL normalization (6): for code-location text (raw stacks, report payloads).
    NoUrl,
}

/// Byte ranges of UUID-shaped tokens. The digit rules (card, phone, identity number) must not
/// fire inside them: debug ids and event ids are identifiers, and mangling one silently breaks
/// artifact matching.
fn uuid_spans(s: &str) -> Vec<(usize, usize)> {
    RE_UUID_ANY.find_iter(s).map(|m| (m.start(), m.end())).collect()
}

fn replace_digits(re: &Regex, input: String, n: &mut u32, f: impl Fn(&Captures) -> Option<String>) -> String {
    if !re.is_match(&input) {
        return input;
    }
    let spans = uuid_spans(&input);
    re.replace_all(&input, |c: &Captures| {
        let m = c.get(0).expect("group 0");
        if spans.iter().any(|(a, b)| m.start() < *b && *a < m.end()) {
            return c[0].to_string();
        }
        match f(c) {
            Some(r) => {
                *n += 1;
                r
            }
            None => c[0].to_string(),
        }
    })
    .into_owned()
}

fn replace(re: &Regex, input: Cow<'_, str>, n: &mut u32, f: impl Fn(&Captures) -> Option<String>) -> String {
    if !re.is_match(&input) {
        return input.into_owned();
    }
    re.replace_all(&input, |c: &Captures| match f(c) {
        Some(r) => {
            *n += 1;
            r
        }
        None => c[0].to_string(),
    })
    .into_owned()
}

/// `ips` false: the value is under a version key (rule 8 does not apply).
fn scrub_str(input: &str, mode: Mode, ips: bool, stats: &mut ScrubStats) -> String {
    let n = &mut stats.redactions;
    let mut s = replace(&RE_JWT, Cow::Borrowed(input), n, |_| Some("[jwt]".into()));
    s = replace(&RE_BEARER, Cow::Owned(s), n, |_| Some("Bearer [redacted]".into()));
    // Rules 3, 4, 7 and 8 are the code the mobile core runs (crates/scrub-shapes): the SDKs and the server mask the same values.
    s = shapes::mask_credentials(s, n);
    s = shapes::mask_named_secrets(s, n);
    s = replace(&RE_EMAIL, Cow::Owned(s), n, |_| Some("[email]".into()));
    if mode == Mode::Full && RE_URL.is_match(&s) {
        // Not counted as a redaction unless something actually changed.
        s = RE_URL
            .replace_all(&s, |c: &Captures| {
                let norm = normalize_url(&c[0]);
                if norm != c[0] {
                    *n += 1;
                }
                norm
            })
            .into_owned();
    }
    s = shapes::mask_ibans(s, n);
    if ips {
        s = shapes::mask_ips(s, n);
    }
    s = replace_digits(&RE_CARD, s, n, |c| {
        let digits: Vec<u8> = c[0].bytes().filter(u8::is_ascii_digit).map(|b| b - b'0').collect();
        ((13..=19).contains(&digits.len()) && luhn_ok(&digits)).then(|| "[card]".into())
    });
    s = replace_digits(&RE_PHONE, s, n, |_| Some("[phone]".into()));
    s = replace_digits(&RE_TCKN, s, n, |c| tckn_ok(&c[0]).then(|| "[tckn]".into()));
    s
}

/// Full value scrubbing for free text (exception messages, attribute strings).
pub fn scrub_text(input: &str, stats: &mut ScrubStats) -> String {
    scrub_str(input, Mode::Full, true, stats)
}

/// [`scrub_text`] for the value of a key (flag variants): under a version key (`app_version`,
/// `os.version`) rule 8 does not read `1.2.3.4` as an IP address.
pub fn scrub_text_of(key: &str, input: &str, stats: &mut ScrubStats) -> String {
    scrub_str(input, Mode::Full, !is_version_key(key), stats)
}

/// Value scrubbing without URL normalization (raw stacks, component stacks, report leaves).
pub fn scrub_code_text(input: &str, stats: &mut ScrubStats) -> String {
    scrub_str(input, Mode::NoUrl, true, stats)
}

fn is_id_segment(seg: &str) -> bool {
    if seg.is_empty() {
        return false;
    }
    seg.bytes().all(|b| b.is_ascii_digit())
        || RE_UUID.is_match(seg)
        || (seg.len() >= 16 && seg.bytes().all(|b| b.is_ascii_hexdigit()))
        || seg.contains('@')
        || seg.contains("%40")
}

fn normalize_path(path: &str) -> String {
    let path = path.split(['?', '#']).next().unwrap_or("");
    path.split('/').map(|seg| if is_id_segment(seg) { ":id" } else { seg }).collect::<Vec<_>>().join("/")
}

/// `scheme://[userinfo@]host[:port]/path?query#frag` → without userinfo/query/fragment and with
/// id-like path segments replaced by `:id`.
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
    file.split(['?', '#']).next().unwrap_or(file)
}

fn truncate_utf8(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    true
}

/// Bounded copy of a string field; returns true when it was cut.
pub fn bound_string(s: &mut String, max: usize, stats: &mut ScrubStats) {
    if truncate_utf8(s, max) {
        stats.truncations += 1;
    }
}

fn looks_like_path(s: &str) -> bool {
    s.starts_with('/') && !s.contains(char::is_whitespace)
}

/// A top-level key whose string value is a protocol identifier while it matches the grammar.
pub type IdentifierKey = (&'static str, fn(&str) -> bool);

fn slug_ok(s: &str) -> bool {
    let b = s.as_bytes();
    let rest = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-');
    (1..=100).contains(&b.len()) && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) && b.iter().all(rest)
}

fn check_in_id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn build_id_ok(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'+' | b'-'))
}

const CHECK_IN_IDENTIFIERS: &[IdentifierKey] = &[("monitor", slug_ok), ("check_in_id", check_in_id_ok)];

/// Outcome signals (docs/adr/0039): the expectation's name and the key digest ingest computed.
/// The business key itself (`key`, kept only when the app asked) is scrubbed like any string.
const OUTCOME_IDENTIFIERS: &[IdentifierKey] = &[("outcome", crate::outcome::name_ok), ("outcome_event", slug_ok), ("key_digest", crate::outcome::digest_ok)];

/// Version and build identifiers of `app`. A build number is often a timestamp
/// (`20261113120000`), and one in ten of those passes the card checksum. Server only: the SDKs
/// take `app` from the platform and do not scrub it.
pub const APP_IDENTIFIERS: &[IdentifierKey] = &[("version", build_id_ok), ("build", build_id_ok), ("runtime_version", build_id_ok), ("update_id", build_id_ok)];

/// Protocol identifiers inside `attributes` (wire-v1 §10): the server validates these values as
/// identifiers and pairs events by them, so rewriting one (`[card]` for a run id that is a
/// 13-digit timestamp) loses the event. The list is closed and positional — event kind + name +
/// top-level key — never a pattern on key names: an application chooses its own attribute keys,
/// and a key it happens to call `check_in_id` on a domain event is still free text. A value
/// that does not match the identifier grammar is scrubbed like any other string.
pub fn identifier_attributes(kind: &str, name: Option<&str>) -> &'static [IdentifierKey] {
    match (kind, name) {
        ("health", Some("argus.monitor.checkin")) => CHECK_IN_IDENTIFIERS,
        ("health", Some(crate::outcome::OUTCOME_EVENT_NAME)) => OUTCOME_IDENTIFIERS,
        _ => &[],
    }
}

/// Recursive attribute scrubbing with structural bounds.
pub fn scrub_attributes(map: &mut Map<String, Value>, stats: &mut ScrubStats) {
    scrub_attributes_with(map, &[], stats);
}

/// [`scrub_attributes`], leaving the top-level `identifiers` of this position untouched.
pub fn scrub_attributes_with(map: &mut Map<String, Value>, identifiers: &[IdentifierKey], stats: &mut ScrubStats) {
    scrub_map(map, Mode::Full, 2, identifiers, true, stats);
}

/// Report payloads: sensitive keys + code-text rules, same structural depth cap as the request.
pub fn scrub_report_payload(value: &mut Value, stats: &mut ScrubStats) {
    scrub_value(value, Mode::NoUrl, 1, stats, false, true);
}

/// `identifiers` belong to this map only: nested maps are always walked with none.
fn scrub_map(map: &mut Map<String, Value>, mode: Mode, depth: usize, identifiers: &[IdentifierKey], ips: bool, stats: &mut ScrubStats) {
    let bounded = mode == Mode::Full;
    if bounded && map.len() > limits::MAX_ATTR_KEYS {
        let drop: Vec<String> = map.keys().skip(limits::MAX_ATTR_KEYS).cloned().collect();
        for k in drop {
            map.remove(&k);
        }
        stats.truncations += 1;
    }
    if bounded {
        let long: Vec<String> = map.keys().filter(|k| k.len() > limits::MAX_ATTR_KEY_LEN).cloned().collect();
        for k in long {
            map.remove(&k);
            stats.truncations += 1;
        }
    }
    for (key, value) in map.iter_mut() {
        if is_sensitive_key(key) {
            if !value.is_null() {
                *value = Value::String(REDACTED.into());
                stats.redactions += 1;
            }
            continue;
        }
        if identifiers.iter().any(|(k, ok)| k == key && value.as_str().is_some_and(ok)) {
            continue;
        }
        scrub_value(value, mode, depth, stats, bounded, ips && !is_version_key(key));
    }
}

fn scrub_value(value: &mut Value, mode: Mode, depth: usize, stats: &mut ScrubStats, bounded: bool, ips: bool) {
    match value {
        Value::String(s) => {
            let mut out = if mode == Mode::Full && looks_like_path(s) {
                let norm = normalize_path(s);
                if norm != *s {
                    stats.redactions += 1;
                }
                scrub_str(&norm, mode, ips, stats)
            } else {
                scrub_str(s, mode, ips, stats)
            };
            if bounded {
                bound_string(&mut out, limits::MAX_ATTR_STRING_BYTES, stats);
            }
            *s = out;
        }
        Value::Array(items) => {
            if bounded && depth >= limits::MAX_ATTR_DEPTH {
                *value = Value::String("[truncated]".into());
                stats.truncations += 1;
                return;
            }
            if bounded && items.len() > limits::MAX_ATTR_ARRAY_LEN {
                items.truncate(limits::MAX_ATTR_ARRAY_LEN);
                stats.truncations += 1;
            }
            for item in items {
                scrub_value(item, mode, depth + 1, stats, bounded, ips);
            }
        }
        Value::Object(map) => {
            if bounded && depth >= limits::MAX_ATTR_DEPTH {
                *value = Value::String("[truncated]".into());
                stats.truncations += 1;
                return;
            }
            scrub_map(map, mode, depth + 1, &[], ips, stats);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(s: &str) -> String {
        scrub_text(s, &mut ScrubStats::default())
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
            assert!(is_sensitive_key(k), "{k} should be sensitive");
        }
        for k in ["shipping", "ping", "opinion", "hotpath", "session_count", "cardinality", "pinned", "duration_ms", "error_code", "route"] {
            assert!(!is_sensitive_key(k), "{k} should not be sensitive");
        }
    }

    #[test]
    fn value_patterns() {
        assert_eq!(text("mail ali.veli+x@example.com.tr now"), "mail [email] now");
        assert_eq!(text("got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.abcdefghijk"), "got [jwt]");
        assert_eq!(text("Authorization: Bearer abcdef123456.xyz"), "Authorization: Bearer [redacted]");
        assert_eq!(text("card 4111 1111 1111 1111 declined"), "card [card] declined");
        assert_eq!(text("order 4111111111111112 ok"), "order 4111111111111112 ok"); // fails Luhn
        assert_eq!(text("ara +90 532 123 45 67"), "ara [phone]");
        assert_eq!(text("tel 05321234567."), "tel [phone].");
        assert_eq!(text("kimlik 10000000146"), "kimlik [tckn]");
        assert_eq!(text("id 12345678901"), "id 12345678901"); // bad checksum
    }

    #[test]
    fn identifiers_survive() {
        let uuid = "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f";
        assert_eq!(text(uuid), uuid);
        // All-digit UUIDs look like card/phone numbers to the digit rules; they must survive.
        for id in ["11111111-2222-3333-4444-555555555555", "40000000-0000-4111-8111-111111111111", "00000000-0000-0000-0000-053212345670"] {
            assert_eq!(text(id), id);
            assert_eq!(scrub_code_text(&format!("uuid {id} end"), &mut ScrubStats::default()), format!("uuid {id} end"));
        }
        let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
        assert_eq!(text(trace), trace);
    }

    #[test]
    fn urls() {
        assert_eq!(
            normalize_url("https://user:pw@api.example.com:8443/users/123/offers/0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f?token=abc#x"),
            "https://api.example.com:8443/users/:id/offers/:id"
        );
        assert_eq!(normalize_url("https://x.io/u/a%40b.com/p"), "https://x.io/u/:id/p");
        assert_eq!(text("GET https://api.example.com/v1/users/42?email=a@b.co failed"), "GET https://api.example.com/v1/users/:id failed");
        assert_eq!(strip_query("https://a/_next/static/0123456789abcdef0123/x.js?v=1#h"), "https://a/_next/static/0123456789abcdef0123/x.js");
    }

    #[test]
    fn nested_attributes() {
        let mut v = json!({
            "user": {"email": "a@b.co", "profile": {"password": "hunter2", "note": "tckn 10000000146"}},
            "path": "/offers/987654/edit?x=1",
            "list": ["ok", "Bearer abcdefghijkl"],
            "count": 3,
            "deep": {"a": {"b": {"c": {"d": {"e": {"f": 1}}}}}}
        });
        let mut stats = ScrubStats::default();
        scrub_attributes(v.as_object_mut().unwrap(), &mut stats);
        assert_eq!(v["user"]["email"], "[email]");
        assert_eq!(v["user"]["profile"]["password"], REDACTED);
        assert_eq!(v["user"]["profile"]["note"], "tckn [tckn]");
        assert_eq!(v["path"], "/offers/:id/edit");
        assert_eq!(v["list"][1], "Bearer [redacted]");
        assert_eq!(v["count"], 3);
        assert_eq!(v["deep"]["a"]["b"]["c"]["d"], "[truncated]");
        assert!(stats.redactions >= 5);
    }

    fn attrs(v: Value, identifiers: &[IdentifierKey]) -> Value {
        let mut v = v;
        scrub_attributes_with(v.as_object_mut().unwrap(), identifiers, &mut ScrubStats::default());
        v
    }

    // Mirrors "protocol identifiers" in packages/sdk-core/test/scrub.test.ts.
    #[test]
    fn protocol_identifiers_survive_at_their_position_and_nowhere_else() {
        let check_in = identifier_attributes("health", Some("argus.monitor.checkin"));
        // A run id that is a 13-digit timestamp passing the card checksum, one that is a valid
        // identity number, one that reads as a phone number; a slug made of digits.
        for id in ["1763028000000", "10000000146", "05321234567", "4111111111111111"] {
            assert_ne!(text(id), id, "{id} is rewritten as free text, or this test proves nothing");
            let out = attrs(json!({ "monitor": id, "status": "ok", "check_in_id": id, "note": id, "nested": { "check_in_id": id } }), check_in);
            assert_eq!((&out["check_in_id"], &out["monitor"]), (&json!(id), &json!(id)));
            // Free text next to it, and the same key one level down, are scrubbed as ever.
            assert_ne!(out["note"], json!(id));
            assert_ne!(out["nested"]["check_in_id"], json!(id));
            // The same key on any other event is an application attribute.
            for (kind, name) in [("domain", Some("argus.monitor.checkin")), ("health", Some("sdk.health")), ("health", None), ("error", None)] {
                assert!(identifier_attributes(kind, name).is_empty());
                assert_ne!(attrs(json!({ "check_in_id": id }), identifier_attributes(kind, name))["check_in_id"], json!(id));
            }
        }
        // A value outside the identifier grammar is not an identifier: scrubbed.
        let out = attrs(json!({ "check_in_id": "run 4111 1111 1111 1111", "monitor": "ali@example.com" }), check_in);
        assert_eq!((&out["check_in_id"], &out["monitor"]), (&json!("run [card]"), &json!("[email]")));
        let long = "1".repeat(65);
        assert_eq!(attrs(json!({ "check_in_id": long }), check_in)["check_in_id"].as_str().map(str::len), Some(65), "65 ones are not a card either way");
        // `app`: version and build identifiers only.
        let app = attrs(json!({ "version": "1.2.0", "build": "20261113120004", "update_id": "20261113120004", "note": "20261113120004" }), APP_IDENTIFIERS);
        assert_eq!((&app["build"], &app["update_id"], &app["note"]), (&json!("20261113120004"), &json!("20261113120004"), &json!("[card]")));
        assert_eq!(attrs(json!({ "build": "call 0532 123 45 67" }), APP_IDENTIFIERS)["build"], "call [phone]");
    }

    /// xorshift64*: the generated ids must be the same on every run.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
        fn string(&mut self, len: usize, alphabet: &[u8]) -> String {
            (0..len).map(|_| alphabet[self.below(alphabet.len() as u64) as usize] as char).collect()
        }
    }

    // Mirrors "generated identifiers" in packages/sdk-core/test/scrub.test.ts and
    // packages/sdk-node/test/identifiers.test.ts (which runs the real SDK code paths).
    #[test]
    fn identifiers_generated_the_way_the_sdks_do_are_never_rewritten() {
        let mut rng = Rng(0x00C0_FFEE_D00D_F00D);
        let untouched = |id: &str| {
            let mut stats = ScrubStats::default();
            let mut v = json!({ "capture_id": id, "execution_id": id, "digest": id, "list": [id], "inner": { "id": id } });
            scrub_attributes(v.as_object_mut().unwrap(), &mut stats);
            assert_eq!(v, json!({ "capture_id": id, "execution_id": id, "digest": id, "list": [id], "inner": { "id": id } }), "{id}");
            assert_eq!((scrub_code_text(id, &mut stats), stats.redactions), (id.to_string(), 0), "{id}");
        };
        let mut legacy_rewritten = 0;
        for _ in 0..4_000 {
            // UUIDs (event, session, runtime, process run, operation, capture, check-in ids). The
            // worst case for the digit rules is a UUID whose hex digits are all decimal.
            let digits_only = rng.below(2) == 0;
            let hex = |rng: &mut Rng, n: usize| rng.string(n, if digits_only { b"0123456789" } else { b"0123456789abcdef" });
            untouched(&format!("{}-{}-7{}-8{}-{}", hex(&mut rng, 8), hex(&mut rng, 4), hex(&mut rng, 3), hex(&mut rng, 3), hex(&mut rng, 12)));
            // BullMQ execution id (also the check-in id of a monitored repeatable job).
            untouched(&format!("ex1{}", rng.string(32, b"abcdefghijklmnop")));
            // A trace id is 32 hex chars: even all-decimal it is longer than any digit rule reaches.
            untouched(&rng.string(32, b"0123456789"));
            // Next.js digest: a 32-bit hash in decimal.
            untouched(&(rng.next() as u32).to_string());
            // What published SDKs before 0.6.0-rc.2 (`@getargus/node` up to 0.3.0) sent as the execution id,
            // for contrast: <job id>@<timestamp ms>.
            let old = format!("{}@{}", rng.below(100_000), 1_600_000_000_000 + rng.below(400_000_000_000));
            if text(&old) != old {
                legacy_rewritten += 1;
            }
        }
        // About one in ten: the defect the opaque format removes, visible in the same generator.
        assert!((200..=600).contains(&legacy_rewritten), "{legacy_rewritten} of 4000 legacy execution ids were rewritten");
        // A span id is 16 hex chars and is only ever sent in its own validated field. As free text
        // an all-decimal one IS a card-like number: the reason SDKs never write one into text.
        assert_eq!(text("4111111111111111"), "[card]");
    }

    /// The server's text rules give the SDK's answers: every `scrubText` / `scrubCodeText` case of
    /// the conformance corpus (generated by packages/sdk-core) whose input is ASCII. Rules 3, 4, 7 and 8
    /// are the code the mobile core runs (crates/scrub-shapes); this proves the rules around them agree as well. Non-ASCII input
    /// is left out: this crate's `regex` reads `\d`, `\s` and `\b` as Unicode, the SDK as ASCII.
    #[test]
    fn ascii_text_is_scrubbed_exactly_as_the_sdks_scrub_it() {
        fn expand(v: &Value) -> String {
            match v {
                Value::String(s) => s.clone(),
                Value::Object(o) if o.contains_key("$repeat") => {
                    let a = o["$repeat"].as_array().unwrap();
                    a[0].as_str().unwrap().repeat(a[1].as_u64().unwrap() as usize)
                }
                Value::Object(o) if o.contains_key("$concat") => o["$concat"].as_array().unwrap().iter().map(expand).collect(),
                other => panic!("unexpected input {other}"),
            }
        }
        fn fnv1a64(s: &str) -> String {
            let h = s.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
            format!("{h:016x}")
        }
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/conformance/scrub.json");
        let corpus: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut checked = 0;
        for c in corpus["cases"].as_array().unwrap() {
            let f = c["fn"].as_str().unwrap();
            if f != "scrubText" && f != "scrubCodeText" {
                continue;
            }
            let input = expand(&c["s"]);
            if !input.is_ascii() {
                continue;
            }
            let mut stats = ScrubStats::default();
            let out = if f == "scrubText" { scrub_text(&input, &mut stats) } else { scrub_code_text(&input, &mut stats) };
            match &c["out"] {
                Value::String(want) => assert_eq!(&out, want, "{f}({input:?})"),
                stored => {
                    assert_eq!(out.len() as u64, stored["bytes"].as_u64().unwrap(), "{f}({:?}…)", &input[..80]);
                    assert_eq!(fnv1a64(&out), stored["fnv1a64"].as_str().unwrap(), "{f}({:?}…)", &input[..80]);
                }
            }
            checked += 1;
        }
        assert!(checked > 1000, "only {checked} cases");
    }

    #[test]
    fn credentials_ibans_and_ips() {
        let mut stats = ScrubStats::default();
        let key = format!("sk_live_{}", "aB3dE6gH9k".repeat(3));
        assert_eq!(
            scrub_text(&format!("charge failed {key} for TR330006100519786457841326 from 203.0.113.42"), &mut stats),
            "charge failed [credential] for [iban] from 203.0.113.0"
        );
        assert_eq!(stats.redactions, 3);
        assert_eq!(scrub_text_of("app_version", "1.2.3.4", &mut stats), "1.2.3.4");
        assert_eq!(scrub_text_of("host", "1.2.3.4", &mut stats), "1.2.3.0");
        let mut v = json!({ "version": { "ios": "1.2.3.4" }, "os.version": "1.2.3.4", "peer": "2001:db8:85a3:8d3:1319:8a2e:370:7348" });
        scrub_attributes(v.as_object_mut().unwrap(), &mut stats);
        assert_eq!(v, json!({ "version": { "ios": "1.2.3.4" }, "os.version": "1.2.3.4", "peer": "2001:db8:85a3::" }));
    }

    #[test]
    fn code_text_keeps_urls() {
        let raw = "at f (https://app.example/_next/static/chunks/a.js?v=1:1:200)\n mail a@b.co";
        let out = scrub_code_text(raw, &mut ScrubStats::default());
        assert!(out.contains("a.js?v=1:1:200"));
        assert!(out.contains("[email]"));
    }
}

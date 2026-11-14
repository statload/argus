//! Outcome expectations (docs/adr/0039): "when X happened, Y must follow within T, with these
//! values — otherwise that is a failure", judged on the server. Pure rules: the wire form of the
//! explicit signal and what ingest makes of it (digests, never the raw key or values), the rules
//! a project configures over events it already sends, the check of a fulfilment against its
//! expectation, and the plain-language path of an unmet one. No I/O.
//!
//! One representation underneath both sources: an *instance* is one (expectation name,
//! environment, key digest). The SDK's `expect` / `fulfil` and a rule's trigger / fulfil matcher
//! produce the same two sides of it.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// The reserved `health` event of the explicit signal. A `health` event is never sampled and
/// never refused by a project quota (wire-v1 §12): a sampled-out fulfilment would read as an
/// unmet expectation.
pub const OUTCOME_EVENT_NAME: &str = "argus.outcome";
pub const MIN_WITHIN_MS: i64 = 1_000;
/// Seven days: the event dedup window and the longest wait an instance row is kept open for.
pub const MAX_WITHIN_MS: i64 = 7 * 86_400_000;
pub const MAX_KEY_LEN: usize = 256;
pub const MAX_VALUES: usize = 16;
pub const MAX_STATES: usize = 16;
pub const MAX_STATE_LEN: usize = 64;
pub const MAX_VALUE_STRING_LEN: usize = 256;
pub const MAX_FIELD_LEN: usize = 64;
/// Expectations (names) a project tracks; beyond it events are counted, not tracked: a name with
/// an id in it must not grow the tables without bound.
pub const MAX_EXPECTATIONS_PER_PROJECT: i64 = 200;
/// Rules a project configures over its existing events.
pub const MAX_RULES_PER_PROJECT: i64 = 50;
/// How long after its deadline an expectation without a fulfilment waits for evidence of lost
/// telemetry before it is judged: an SDK reports its drop counters with its next periodic health
/// report — every 5 minutes by default (`healthIntervalMs`), plus the batch's delivery delay —
/// and the server persists its own drop counters every 10 s. One default interval and a minute,
/// so a drop on the fulfilling side is known before an expectation is called unmet. Configurable
/// on the worker (`outcome_settle_secs`); a fulfilling worker that reports more often
/// (`healthIntervalMs: 60_000`) allows a shorter one. Measured in scripts/outcome-matrix: a
/// report sent 1 s after the drop arrived 5 s later.
pub const DEFAULT_SETTLE_SECS: f64 = 360.0;
/// A fulfilment that arrives before its expectation waits this long for it.
pub const ORPHAN_TTL_DAYS: i64 = 7;
/// Domain separation of the digests: a digest of a key never equals a digest of a value.
const KEY_CONTEXT: &[u8] = b"argus.outcome.key.v1";
const VALUE_CONTEXT: &[u8] = b"argus.outcome.value.v1";

/// `[A-Za-z0-9][A-Za-z0-9._:-]{0,99}`: an expectation name is a kind of outcome, never an id.
pub fn name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=100).contains(&b.len()) && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
}

fn field_ok(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=MAX_FIELD_LEN).contains(&b.len()) && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn state_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_STATE_LEN && s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Expect,
    Fulfil,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Expect => "expect",
            Side::Fulfil => "fulfil",
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Digests
// ---------------------------------------------------------------------------------------------

/// HMAC-SHA256 (RFC 2104) of `parts` joined by NUL, under the project's digest key, truncated to
/// 16 bytes, each nibble written as a letter `a`–`p` (as the BullMQ execution id): no digit run
/// for the scrubber's number rules to rewrite. Keyed so that what is stored cannot be reversed by
/// trying values without the key (it never leaves the server); truncated because it only has to
/// tell values apart.
pub fn digest(key: &[u8; 32], parts: &[&[u8]]) -> String {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for (i, k) in key.iter().enumerate() {
        ipad[i] ^= k;
        opad[i] ^= k;
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            inner.update([0u8]);
        }
        inner.update(p);
    }
    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner.finalize());
    letters(&outer.finalize()[..16])
}

fn letters(bytes: &[u8]) -> String {
    bytes.iter().flat_map(|b| [b >> 4, b & 15]).map(|n| (b'a' + n) as char).collect()
}

/// The shape of a digest: 32 letters `a`–`p`.
pub fn digest_ok(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|c| (b'a'..=b'p').contains(&c))
}

pub fn key_digest(key: &[u8; 32], name: &str, business_key: &str) -> String {
    digest(key, &[KEY_CONTEXT, name.as_bytes(), business_key.as_bytes()])
}

/// A decimal written as text, normalised: `-0012.500` → `-12.5`, `3.` is not one.
fn decimal_text(s: &str) -> Option<String> {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let (int, frac) = match digits.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (digits, None),
    };
    if int.is_empty() || !int.bytes().all(|c| c.is_ascii_digit()) || frac.is_some_and(|f| f.is_empty() || !f.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let int = int.trim_start_matches('0');
    let frac = frac.map(|f| f.trim_end_matches('0')).unwrap_or("");
    let int = if int.is_empty() { "0" } else { int };
    let body = if frac.is_empty() { int.to_string() } else { format!("{int}.{frac}") };
    Some(if neg && body != "0" { format!("-{body}") } else { body })
}

/// The canonical text of a compared value: numbers and decimal strings compare as numbers
/// (`120.5`, `"120.50"` and `120.500` are one value — an ORM's decimal arrives as text on one
/// side and as a number on the other), other strings exactly, booleans as such. `None` for a
/// value that cannot be compared (null, object, array, an over-long string).
pub fn canonical_value(v: &Value) -> Option<String> {
    match v {
        Value::Bool(b) => Some(format!("b:{b}")),
        Value::Number(n) => {
            let text = n.to_string();
            match decimal_text(&text) {
                Some(d) => Some(format!("n:{d}")),
                // 1e21 and the like: the float's shortest form.
                None => n.as_f64().filter(|f| f.is_finite()).map(|f| format!("n:{f}")),
            }
        }
        Value::String(s) if s.len() <= MAX_VALUE_STRING_LEN => Some(match decimal_text(s.trim()) {
            Some(d) => format!("n:{d}"),
            None => format!("s:{s}"),
        }),
        _ => None,
    }
}

pub fn value_digest(key: &[u8; 32], name: &str, field: &str, canonical: &str) -> String {
    digest(key, &[VALUE_CONTEXT, name.as_bytes(), field.as_bytes(), canonical.as_bytes()])
}

// ---------------------------------------------------------------------------------------------
// The explicit signal: what ingest receives and what it stores
// ---------------------------------------------------------------------------------------------

/// Whether a string carries a mark of the scrubber (an SDK's, before it was sent): such a key
/// would equal every other key the scrubber rewrote the same way, such a value every other.
pub fn scrubbed(s: &str) -> bool {
    const MARKS: [&str; 10] = ["[redacted]", "[card]", "[email]", "[phone]", "[tckn]", "[iban]", "[jwt]", "[credential]", "[private key]", "[truncated]"];
    s.contains('[') && MARKS.iter().any(|m| s.contains(m))
}

/// The business key as sent: a string, or an integer (an auto-increment id).
fn key_text(v: Option<&Value>) -> Result<String, String> {
    let s = match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => n.to_string(),
        _ => return Err("attributes.key must be a non-empty string or an integer".into()),
    };
    if s.is_empty() || s.len() > MAX_KEY_LEN {
        return Err(format!("attributes.key must be 1..{MAX_KEY_LEN} bytes"));
    }
    if scrubbed(&s) {
        return Err("attributes.key was rewritten by the scrubber (it looks like personal data): use an id that names the occurrence".into());
    }
    Ok(s)
}

/// Replaces the raw key and values of an `argus.outcome` event by their digests, before the
/// scrubber and before anything is stored (docs/adr/0039 §Privacy): the stored event carries
/// `key_digest` and `value_digests`, never the key or a value — unless the app asked to see its
/// keys (`show_key: true`), in which case the key also stays, scrubbed like any other string.
/// Validates the shape; an error is the batch result's `invalid_schema` detail.
pub fn seal(attrs: &mut Map<String, Value>, digest_key: &[u8; 32]) -> Result<(), String> {
    let name = attrs
        .get("outcome")
        .and_then(Value::as_str)
        .filter(|s| name_ok(s))
        .ok_or("attributes.outcome must match [A-Za-z0-9][A-Za-z0-9._:-]{0,99}")?
        .to_string();
    let side = match attrs.get("outcome_event").and_then(Value::as_str) {
        Some("expect") => Side::Expect,
        Some("fulfil") => Side::Fulfil,
        _ => return Err("attributes.outcome_event must be expect|fulfil".into()),
    };
    // A stored event carries the sealed form; sealing it again (a replayed fixture) keeps it.
    if attrs.contains_key("key_digest") && !attrs.contains_key("key") {
        return Ok(());
    }
    let business_key = key_text(attrs.get("key"))?;
    let show_key = match attrs.get("show_key") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("attributes.show_key must be a boolean".into()),
    };
    if side == Side::Expect {
        match attrs.get("within_ms").and_then(Value::as_f64) {
            Some(ms) if ms.is_finite() && (MIN_WITHIN_MS as f64..=MAX_WITHIN_MS as f64).contains(&ms) => {
                attrs.insert("within_ms".into(), json!(ms.round() as i64));
            }
            _ => return Err(format!("attributes.within_ms must be a number of milliseconds in {MIN_WITHIN_MS}..{MAX_WITHIN_MS}")),
        }
        match attrs.get("states") {
            None | Some(Value::Null) => {}
            Some(Value::Array(a)) if a.len() <= MAX_STATES && a.iter().all(|s| s.as_str().is_some_and(state_ok)) => {}
            Some(_) => return Err(format!("attributes.states must be up to {MAX_STATES} states of [A-Za-z0-9._:-]{{1,64}}")),
        }
        match attrs.get("critical") {
            None | Some(Value::Null) | Some(Value::Bool(_)) => {}
            Some(_) => return Err("attributes.critical must be a boolean".into()),
        }
    } else {
        attrs.remove("within_ms");
        attrs.remove("states");
        attrs.remove("critical");
        match attrs.get("state") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if state_ok(s) => {}
            Some(_) => return Err("attributes.state must match [A-Za-z0-9._:-]{1,64}".into()),
        }
    }
    // Stored as `[field, digest]` pairs, not as an object: a field the app calls `card` or `pin`
    // would make the scrubber's key rule redact its digest.
    let mut digests: Vec<Value> = Vec::new();
    match attrs.remove("values") {
        None | Some(Value::Null) => {}
        Some(Value::Object(values)) => {
            if values.len() > MAX_VALUES {
                return Err(format!("attributes.values holds at most {MAX_VALUES} fields"));
            }
            for (field, v) in &values {
                if !field_ok(field) {
                    return Err("attributes.values: field names are [A-Za-z0-9._-]{1,64}".into());
                }
                // Not compared: nothing, or a value the SDK's scrubber already rewrote.
                if v.is_null() || v.as_str().is_some_and(scrubbed) {
                    continue;
                }
                let canonical = canonical_value(v)
                    .ok_or_else(|| format!("attributes.values.{field} must be a string (≤ {MAX_VALUE_STRING_LEN} bytes), a number or a boolean"))?;
                digests.push(json!([field, value_digest(digest_key, &name, field, &canonical)]));
            }
        }
        Some(_) => return Err("attributes.values must be an object".into()),
    }
    attrs.insert("key_digest".into(), json!(key_digest(digest_key, &name, &business_key)));
    if !digests.is_empty() {
        attrs.insert("value_digests".into(), Value::Array(digests));
    }
    if show_key {
        attrs.insert("key".into(), json!(business_key));
    } else {
        attrs.remove("key");
    }
    Ok(())
}

/// One side of an instance, as the worker reads it back from a stored event (sealed explicit
/// signal) or derives it from a rule's matcher.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SideFacts {
    pub key_digest: String,
    /// Only when the app opted in (`show_key`) or a rule's project setting says so; scrubbed.
    pub key_text: Option<String>,
    pub within_ms: Option<i64>,
    pub value_digests: BTreeMap<String, String>,
    pub states: Vec<String>,
    pub state: Option<String>,
    pub critical: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Signal {
    pub name: String,
    pub side: Side,
    pub facts: SideFacts,
}

impl Signal {
    /// A stored (sealed) `argus.outcome` event's attributes. `None` when it does not parse — the
    /// shape was validated at ingest, so that is an event of an older or foreign writer.
    pub fn from_stored(attrs: Option<&Map<String, Value>>) -> Option<Signal> {
        let a = attrs?;
        let name = a.get("outcome").and_then(Value::as_str).filter(|s| name_ok(s))?.to_string();
        let side = match a.get("outcome_event").and_then(Value::as_str)? {
            "expect" => Side::Expect,
            "fulfil" => Side::Fulfil,
            _ => return None,
        };
        let key_digest = a.get("key_digest").and_then(Value::as_str).filter(|s| digest_ok(s))?.to_string();
        let value_digests = a
            .get("value_digests")
            .and_then(Value::as_array)
            .map(|pairs| {
                pairs
                    .iter()
                    .filter_map(|p| Some((p.get(0)?.as_str()?.to_string(), p.get(1)?.as_str().filter(|d| digest_ok(d))?.to_string())))
                    .take(MAX_VALUES)
                    .collect()
            })
            .unwrap_or_default();
        let facts = SideFacts {
            key_digest,
            key_text: a.get("key").and_then(Value::as_str).map(str::to_string),
            within_ms: a.get("within_ms").and_then(Value::as_i64).filter(|ms| (MIN_WITHIN_MS..=MAX_WITHIN_MS).contains(ms)),
            value_digests,
            states: a
                .get("states")
                .and_then(Value::as_array)
                .map(|s| s.iter().filter_map(|x| x.as_str().map(str::to_string)).take(MAX_STATES).collect())
                .unwrap_or_default(),
            state: a.get("state").and_then(Value::as_str).map(str::to_string),
            critical: a.get("critical").and_then(Value::as_bool).unwrap_or(false),
        };
        if side == Side::Expect && facts.within_ms.is_none() {
            return None;
        }
        Some(Signal { name, side, facts })
    }
}

// ---------------------------------------------------------------------------------------------
// Rules over events a project already sends
// ---------------------------------------------------------------------------------------------

/// Which stored events are one side of a rule's instances.
#[derive(Debug, Clone, PartialEq)]
pub struct Matcher {
    /// `domain` (an operation's start / result, `track`) or `span` (a backend route, a queue job).
    pub kind: String,
    pub name: String,
    /// The attribute (top level of `attributes`) whose value is the business key.
    pub key: String,
    /// The event's `outcome` (domain) or span status (span) must be this one, when set.
    pub status: Option<String>,
    /// Attributes that must have these values (strings, numbers, booleans).
    pub r#where: BTreeMap<String, Value>,
}

/// A value the fulfilment must report equal to the trigger's: `amount` on `payment.captured`
/// against `total` on `order.paid`.
#[derive(Debug, Clone, PartialEq)]
pub struct CompareRule {
    pub field: String,
    pub trigger: String,
    pub fulfil: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub trigger: Matcher,
    pub fulfil: Matcher,
    pub within_ms: i64,
    pub critical: bool,
    pub compare: Vec<CompareRule>,
    /// The fulfilment's attribute holding its state, and the states that are a correct result.
    pub state: Option<(String, Vec<String>)>,
}

fn matcher_from(v: &Value, what: &str) -> Result<Matcher, String> {
    let o = v.as_object().ok_or(format!("{what} must be an object"))?;
    let kind = match o.get("kind").and_then(Value::as_str).unwrap_or("domain") {
        k @ ("domain" | "span") => k.to_string(),
        _ => return Err(format!("{what}.kind must be domain|span")),
    };
    let name =
        o.get("name").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 200).ok_or(format!("{what}.name is required (≤ 200 chars)"))?.to_string();
    let key =
        o.get("key").and_then(Value::as_str).filter(|s| field_ok(s)).ok_or(format!("{what}.key must name an attribute ([A-Za-z0-9._-]{{1,64}})"))?.to_string();
    let status = match o.get("status") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if matches!(s.as_str(), "ok" | "error" | "cancelled" | "timeout") => Some(s.clone()),
        Some(_) => return Err(format!("{what}.status must be ok|error|cancelled|timeout")),
    };
    let mut r#where = BTreeMap::new();
    if let Some(w) = o.get("where") {
        let w = w.as_object().ok_or(format!("{what}.where must be an object"))?;
        if w.len() > 8 {
            return Err(format!("{what}.where holds at most 8 attributes"));
        }
        for (k, v) in w {
            if !field_ok(k) || canonical_value(v).is_none() {
                return Err(format!("{what}.where.{k}: attribute names are [A-Za-z0-9._-]{{1,64}}, values strings, numbers or booleans"));
            }
            r#where.insert(k.clone(), v.clone());
        }
    }
    Ok(Matcher { kind, name, key, status, r#where })
}

impl Rule {
    /// The rule of `PUT …/outcomes/{name}` (`{"trigger": {...}, "fulfil": {...}, "within_seconds": n, ...}`).
    pub fn from_json(v: &Value) -> Result<Rule, String> {
        let o = v.as_object().ok_or("rule must be an object")?;
        for k in o.keys() {
            if !matches!(k.as_str(), "trigger" | "fulfil" | "within_seconds" | "critical" | "compare" | "state") {
                return Err(format!("unknown rule field {k:?}"));
            }
        }
        let trigger = matcher_from(o.get("trigger").ok_or("rule.trigger is required")?, "trigger")?;
        let fulfil = matcher_from(o.get("fulfil").ok_or("rule.fulfil is required")?, "fulfil")?;
        if trigger.kind == fulfil.kind && trigger.name == fulfil.name && trigger.status == fulfil.status && trigger.r#where == fulfil.r#where {
            return Err("trigger and fulfil match the same events".into());
        }
        let within_ms = o
            .get("within_seconds")
            .and_then(Value::as_f64)
            .map(|s| (s * 1000.0).round() as i64)
            .filter(|ms| (MIN_WITHIN_MS..=MAX_WITHIN_MS).contains(ms))
            .ok_or(format!("within_seconds must be in {}..{}", MIN_WITHIN_MS / 1000, MAX_WITHIN_MS / 1000))?;
        let critical = o.get("critical").and_then(Value::as_bool).unwrap_or(false);
        let mut compare = Vec::new();
        if let Some(c) = o.get("compare") {
            let list = c.as_array().filter(|a| a.len() <= MAX_VALUES).ok_or(format!("compare must be a list of up to {MAX_VALUES}"))?;
            for item in list {
                let get = |k: &str| item.get(k).and_then(Value::as_str).filter(|s| field_ok(s)).map(str::to_string);
                match (get("field"), get("trigger"), get("fulfil")) {
                    (Some(field), Some(t), Some(f)) => compare.push(CompareRule { field, trigger: t, fulfil: f }),
                    (None, Some(t), Some(f)) => compare.push(CompareRule { field: f.clone(), trigger: t, fulfil: f }),
                    _ => return Err("compare entries are {\"trigger\": <attribute>, \"fulfil\": <attribute>, \"field\": <name>?}".into()),
                }
            }
        }
        let state = match o.get("state") {
            None | Some(Value::Null) => None,
            Some(s) => {
                let attribute = s.get("attribute").and_then(Value::as_str).filter(|a| field_ok(a)).ok_or("state.attribute must name an attribute")?;
                let allowed: Vec<String> = s
                    .get("allowed")
                    .and_then(Value::as_array)
                    .filter(|a| !a.is_empty() && a.len() <= MAX_STATES)
                    .ok_or("state.allowed must list 1..16 states")?
                    .iter()
                    .map(|x| x.as_str().filter(|x| state_ok(x)).map(str::to_string).ok_or("state.allowed: states are [A-Za-z0-9._:-]{1,64}"))
                    .collect::<Result<_, _>>()?;
                Some((attribute.to_string(), allowed))
            }
        };
        Ok(Rule { trigger, fulfil, within_ms, critical, compare, state })
    }

    pub fn to_json(&self) -> Value {
        let m = |m: &Matcher| json!({ "kind": m.kind, "name": m.name, "key": m.key, "status": m.status, "where": m.r#where });
        json!({
            "trigger": m(&self.trigger),
            "fulfil": m(&self.fulfil),
            "within_seconds": self.within_ms as f64 / 1000.0,
            "critical": self.critical,
            "compare": self.compare.iter().map(|c| json!({ "field": c.field, "trigger": c.trigger, "fulfil": c.fulfil })).collect::<Vec<_>>(),
            "state": self.state.as_ref().map(|(a, allowed)| json!({ "attribute": a, "allowed": allowed })),
        })
    }
}

/// What a rule needs to know of a stored event.
pub struct EventView<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    /// `outcome` of a domain event, `span.status` of a span.
    pub status: Option<&'a str>,
    pub attributes: Option<&'a Map<String, Value>>,
}

/// A stored attribute as a key: the scrubber's own marks (`[redacted]`, `[card]`, …) make
/// different keys equal, so a value that carries one is not a key.
fn usable_key(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        _ => return None,
    };
    (!s.is_empty() && s.len() <= MAX_KEY_LEN && !scrubbed(&s)).then_some(s)
}

/// `Some(Ok(key))` when the event is this side of the rule, `Some(Err(()))` when it is but its
/// key attribute is missing or was rewritten by the scrubber (counted, not tracked).
pub fn match_side(m: &Matcher, ev: &EventView<'_>) -> Option<Result<String, ()>> {
    if ev.kind != m.kind || ev.name != m.name {
        return None;
    }
    if m.status.as_deref().is_some_and(|s| ev.status != Some(s)) {
        return None;
    }
    for (k, want) in &m.r#where {
        let got = ev.attributes.and_then(|a| a.get(k));
        if got.and_then(canonical_value) != canonical_value(want) {
            return None;
        }
    }
    Some(ev.attributes.and_then(|a| a.get(&m.key)).and_then(usable_key).ok_or(()))
}

/// The facts of one side of a rule's instance, digested like the explicit signal's.
pub fn rule_facts(rule: &Rule, name: &str, side: Side, business_key: &str, ev: &EventView<'_>, digest_key: &[u8; 32]) -> SideFacts {
    let attr = |k: &str| ev.attributes.and_then(|a| a.get(k));
    let mut value_digests = BTreeMap::new();
    for c in &rule.compare {
        let source = if side == Side::Expect { &c.trigger } else { &c.fulfil };
        // A value the scrubber rewrote is not compared (its mark would equal any other).
        if let Some(canonical) = attr(source).and_then(canonical_value).filter(|v| !scrubbed(v)) {
            value_digests.insert(c.field.clone(), value_digest(digest_key, name, &c.field, &canonical));
        }
    }
    let (states, state) = match (&rule.state, side) {
        (Some((_, allowed)), Side::Expect) => (allowed.clone(), None),
        (Some((attribute, _)), Side::Fulfil) => (Vec::new(), attr(attribute).and_then(Value::as_str).map(str::to_string)),
        (None, _) => (Vec::new(), None),
    };
    SideFacts {
        key_digest: key_digest(digest_key, name, business_key),
        key_text: None,
        within_ms: (side == Side::Expect).then_some(rule.within_ms),
        value_digests,
        states,
        state,
        critical: side == Side::Expect && rule.critical,
    }
}

// ---------------------------------------------------------------------------------------------
// Verdicts
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Verdict {
    /// Expected, deadline not passed (or passed, evidence still settling).
    Pending,
    /// A fulfilment that arrived before its expectation; waits for it.
    Orphan,
    Met,
    /// Fulfilled correctly, after the deadline.
    Late,
    /// No fulfilment by the deadline, and nothing says one could have been lost.
    Unmet,
    /// Fulfilled with a value or state the expectation does not allow.
    Wrong,
    /// No fulfilment by the deadline, and telemetry that could have carried it was lost:
    /// never "broken" on missing evidence.
    Unknown,
}

impl Verdict {
    pub const ALL: [Verdict; 7] = [Verdict::Pending, Verdict::Orphan, Verdict::Met, Verdict::Late, Verdict::Unmet, Verdict::Wrong, Verdict::Unknown];

    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Pending => "pending",
            Verdict::Orphan => "orphan",
            Verdict::Met => "met",
            Verdict::Late => "late",
            Verdict::Unmet => "unmet",
            Verdict::Wrong => "wrong",
            Verdict::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Verdict> {
        Verdict::ALL.into_iter().find(|v| v.as_str() == s)
    }

    /// A failure of the outcome: what opens an issue and what the release's rate counts.
    pub fn is_failure(self) -> bool {
        matches!(self, Verdict::Unmet | Verdict::Wrong)
    }

    /// Counted in a rate's denominator (`unknown` is not: it is not a judgement).
    pub fn is_settled(self) -> bool {
        matches!(self, Verdict::Met | Verdict::Late | Verdict::Unmet | Verdict::Wrong)
    }

    /// The failure mode an issue groups by.
    pub fn mode(self) -> Option<&'static str> {
        match self {
            Verdict::Unmet => Some("unmet"),
            Verdict::Wrong => Some("wrong"),
            _ => None,
        }
    }
}

/// How a fulfilment compares with its expectation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Check {
    /// Fields the expectation declared whose fulfilment value differs.
    pub mismatched: Vec<String>,
    /// Fields the expectation declared that the fulfilment did not report: not compared, said.
    pub not_compared: Vec<String>,
    /// The fulfilment's state is not one the expectation allows.
    pub state_not_allowed: Option<String>,
    /// The expectation allows states and the fulfilment reported none.
    pub state_missing: bool,
}

impl Check {
    pub fn wrong(&self) -> bool {
        !self.mismatched.is_empty() || self.state_not_allowed.is_some()
    }

    pub fn to_json(&self) -> Value {
        json!({ "mismatched": self.mismatched, "not_compared": self.not_compared, "state_not_allowed": self.state_not_allowed,
                "state_missing": self.state_missing })
    }
}

/// Compares digests field by field. Values are never compared in the clear: neither side's value
/// is stored (docs/adr/0039 §Privacy), so a mismatch names the field, not the values.
pub fn check(expect: &SideFacts, fulfil: &SideFacts) -> Check {
    let mut c = Check::default();
    for (field, want) in &expect.value_digests {
        match fulfil.value_digests.get(field) {
            Some(got) if got == want => {}
            Some(_) => c.mismatched.push(field.clone()),
            None => c.not_compared.push(field.clone()),
        }
    }
    if !expect.states.is_empty() {
        match &fulfil.state {
            Some(s) if !expect.states.contains(s) => c.state_not_allowed = Some(s.clone()),
            Some(_) => {}
            None => c.state_missing = true,
        }
    }
    c
}

/// The verdict a fulfilment gives an expectation: wrong whenever its result is wrong, else met
/// or late by the deadline. Times are each side's own event time (clamped to when the server
/// received it), so a delivery delay of the telemetry does not make an outcome late.
pub fn verdict_on_fulfilment(check: &Check, fulfilled_at_ms: i64, deadline_ms: i64) -> Verdict {
    if check.wrong() {
        Verdict::Wrong
    } else if fulfilled_at_ms <= deadline_ms {
        Verdict::Met
    } else {
        Verdict::Late
    }
}

/// A verdict that a later fulfilment may still change. `met` / `wrong` / `late` are final: the
/// first fulfilment applied decides, every later one is a duplicate (counted).
pub fn open_to_fulfilment(v: Verdict) -> bool {
    matches!(v, Verdict::Pending | Verdict::Unmet | Verdict::Unknown)
}

// ---------------------------------------------------------------------------------------------
// Lost telemetry: when "missing" is "unknown"
// ---------------------------------------------------------------------------------------------

/// What could have carried the fulfilment away, over the instance's window (expected … judged).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loss {
    /// Drops the fulfilling side's SDKs reported for the window, by reason (only reasons that
    /// can lose a single event of the fulfilment's kind).
    pub sdk_dropped: BTreeMap<String, i64>,
    /// Fulfilment events of a rule refused by a project quota in the window.
    pub quota_refused: i64,
    /// Fulfilment events of a rule dropped by server-side sampling in the window (rules over
    /// `domain` / `span` events; the explicit signal is a `health` event and never sampled).
    pub server_sampled: i64,
    /// The fulfilling side's health reports could not all be read (too many runtimes): what is
    /// not assessed is not "nothing lost".
    pub not_assessed: bool,
    /// Fulfilment events of a rule that SDKs held back by `sampleRate` (sampled_out): a sampled-
    /// out fulfilment of another session reads as missing.
    pub sdk_sampled_out: i64,
}

impl Loss {
    pub fn possible(&self) -> bool {
        self.sdk_dropped.values().any(|n| *n > 0) || self.quota_refused > 0 || self.server_sampled > 0 || self.sdk_sampled_out > 0 || self.not_assessed
    }

    pub fn to_json(&self) -> Value {
        json!({ "sdk_dropped": self.sdk_dropped, "quota_refused": self.quota_refused, "server_sampled": self.server_sampled,
                "sdk_sampled_out": self.sdk_sampled_out, "not_assessed": self.not_assessed, "possible": self.possible(), "sentence": self.sentence() })
    }

    pub fn sentence(&self) -> Option<String> {
        if !self.possible() {
            return None;
        }
        let mut parts = Vec::new();
        let total: i64 = self.sdk_dropped.values().sum();
        if total > 0 {
            let reasons: Vec<&str> = self.sdk_dropped.iter().filter(|(_, n)| **n > 0).map(|(r, _)| r.as_str()).collect();
            parts.push(format!("the fulfilling side's SDK dropped {total} event(s) in this window ({})", reasons.join(", ")));
        }
        if self.quota_refused > 0 {
            parts.push(format!("a project quota refused {} event(s) of the fulfilling kind", self.quota_refused));
        }
        if self.server_sampled > 0 {
            parts.push(format!("server-side sampling dropped {} event(s) of the fulfilling kind", self.server_sampled));
        }
        if self.not_assessed {
            parts.push("the fulfilling side's health reports could not all be read".to_string());
        }
        if self.sdk_sampled_out > 0 {
            parts.push(format!("SDK sampling held back {} event(s)", self.sdk_sampled_out));
        }
        Some(format!("Unknown, not broken: {}; the fulfilment may have been one of them.", parts.join("; ")))
    }
}

/// Whether a drop reason a fulfilling runtime reported can have taken an outcome event away.
/// `health` events are never sampled by an SDK, and suppressed repeats are copies, so neither is
/// a loss for the explicit signal; for a rule over `domain` / `span` events SDK sampling is one
/// (`sampled_out` is counted separately, [`Loss::sdk_sampled_out`]).
pub fn loses_outcome_events(reason: &str) -> bool {
    !matches!(crate::drops::drop_class(reason), "sdk_sampled_out" | "sdk_repeats_suppressed")
}

/// The verdict of an expectation whose deadline (plus the settle time) passed without a
/// fulfilment.
pub fn verdict_when_missing(loss: &Loss) -> Verdict {
    if loss.possible() { Verdict::Unknown } else { Verdict::Unmet }
}

// ---------------------------------------------------------------------------------------------
// The path that did happen
// ---------------------------------------------------------------------------------------------

/// What the server saw after the expectation, in its trace and on the fulfilling side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PathFacts {
    /// The expectation carried a trace id.
    pub traced: bool,
    /// Queue job attempts (consumer spans) of the trace after the expectation, by status.
    pub jobs_ok: u32,
    pub jobs_failed: u32,
    /// Routes (`queue/job`) of those attempts, at most a few.
    pub job_routes: Vec<String>,
    /// Errors captured in the trace (or the expectation's operation) after it.
    pub errors: u32,
    /// Where earlier fulfilments of this expectation came from (`queue/job` or a span name),
    /// learned from met instances; `None` while none was learned.
    pub fulfilling_route: Option<String>,
    /// Whether that route ran at all, anywhere in the project, between the expectation and its
    /// judgement (the worker was alive).
    pub fulfilling_route_ran: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    NotTraced,
    WorkerFailed,
    CompletedWithoutFulfilment,
    WorkerSilent,
    NeverEnqueuedLikely,
    NoFollowUp,
    FailedInRequest,
}

impl PathKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PathKind::NotTraced => "not_traced",
            PathKind::WorkerFailed => "worker_failed",
            PathKind::CompletedWithoutFulfilment => "completed_without_fulfilment",
            PathKind::WorkerSilent => "worker_silent",
            PathKind::NeverEnqueuedLikely => "never_enqueued_likely",
            PathKind::NoFollowUp => "no_follow_up",
            PathKind::FailedInRequest => "failed_in_request",
        }
    }
}

/// One sentence of plain language for an unmet expectation: where the chain stopped. The
/// "likely" ones say so — they are read from what did NOT happen elsewhere.
pub fn explain_path(name: &str, f: &PathFacts) -> (PathKind, String) {
    let route = f.fulfilling_route.as_deref();
    if f.jobs_failed > 0 && f.jobs_ok == 0 {
        let r = f.job_routes.first().map(|r| format!(" ({r})")).unwrap_or_default();
        return (
            PathKind::WorkerFailed,
            format!("A job of this chain ran and failed{r} — {} failed attempt(s), none succeeded; {name} was never fulfilled.", f.jobs_failed),
        );
    }
    if f.jobs_ok > 0 {
        let r = f.job_routes.first().map(|r| format!(" ({r})")).unwrap_or_default();
        return (
            PathKind::CompletedWithoutFulfilment,
            format!(
                "The worker ran and completed{r}, but wrote nothing: no fulfilment of {name} followed. A job that completes is not the same as a correct result."
            ),
        );
    }
    if f.errors > 0 {
        return (PathKind::FailedInRequest, format!("{} error(s) were captured after the expectation in its own trace; nothing fulfilled {name}.", f.errors));
    }
    if !f.traced {
        return (PathKind::NotTraced, format!("The expectation carried no trace, so the path after it is not known; nothing fulfilled {name}."));
    }
    match (route, f.fulfilling_route_ran) {
        (Some(r), Some(false)) => {
            (PathKind::WorkerSilent, format!("No job of {r} ran anywhere since the expectation: the worker is down or its queue is stuck."))
        }
        (Some(r), Some(true)) => {
            (PathKind::NeverEnqueuedLikely, format!("{r} processed other jobs meanwhile, none in this chain's trace: the job was most likely never enqueued."))
        }
        _ => (PathKind::NoFollowUp, format!("Nothing followed the expectation in its trace; {name} was never fulfilled.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: [u8; 32] = [7u8; 32];

    fn expect_attrs(extra: Value) -> Map<String, Value> {
        let mut a = json!({ "outcome": "order.paid", "outcome_event": "expect", "key": "ord_123", "within_ms": 120000 });
        for (k, v) in extra.as_object().unwrap() {
            a[k] = v.clone();
        }
        a.as_object().unwrap().clone()
    }

    #[test]
    fn hmac_matches_an_independent_implementation() {
        // python3: hmac.new(b'\x07'*32, b'a\x00b', hashlib.sha256).hexdigest()[:32] = 6f6fbf3e…, as letters
        assert_eq!(digest(&K, &[b"a", b"b"]), "gpgplpdojbemjmkpgimljndphpljehkk");
        assert_ne!(digest(&K, &[b"a", b"b"]), digest(&K, &[b"ab"]));
        assert_ne!(digest(&K, &[b"a"]), digest(&[8u8; 32], &[b"a"]));
    }

    #[test]
    fn sealing_replaces_the_key_and_values_by_digests() {
        let mut a = expect_attrs(json!({ "values": { "amount": "120.50", "currency": "TRY" }, "states": ["paid"], "critical": true }));
        seal(&mut a, &K).unwrap();
        assert!(!a.contains_key("key") && !a.contains_key("values"), "{a:?}");
        assert_eq!(a["key_digest"].as_str().unwrap().len(), 32);
        let s = Signal::from_stored(Some(&a)).unwrap();
        assert_eq!((s.side, s.facts.within_ms, s.facts.critical, s.facts.states.clone()), (Side::Expect, Some(120000), true, vec!["paid".to_string()]));
        let mut f = json!({ "outcome": "order.paid", "outcome_event": "fulfil", "key": "ord_123", "values": { "amount": 120.5 }, "state": "paid" })
            .as_object()
            .unwrap()
            .clone();
        seal(&mut f, &K).unwrap();
        let g = Signal::from_stored(Some(&f)).unwrap();
        assert_eq!(g.facts.key_digest, s.facts.key_digest);
        // 120.5 (number) and "120.50" (text) are one amount; currency was not reported: said, not wrong.
        let c = check(&s.facts, &g.facts);
        assert_eq!((c.wrong(), c.not_compared.clone()), (false, vec!["currency".to_string()]));
        // The key is shown only when the app asked.
        let mut shown = expect_attrs(json!({ "show_key": true }));
        seal(&mut shown, &K).unwrap();
        assert_eq!(shown["key"], "ord_123");
        // Sealing a sealed event changes nothing.
        let before = a.clone();
        seal(&mut a, &K).unwrap();
        assert_eq!(a, before);
    }

    #[test]
    fn digests_depend_on_name_field_and_project_key() {
        assert_ne!(key_digest(&K, "order.paid", "1"), key_digest(&K, "invoice.issued", "1"));
        assert_ne!(key_digest(&K, "order.paid", "1"), key_digest(&[1u8; 32], "order.paid", "1"));
        assert_ne!(value_digest(&K, "x", "amount", "n:1"), value_digest(&K, "x", "total", "n:1"));
        // Integer keys and their text are the same key.
        let mut a = expect_attrs(json!({ "key": 42 }));
        seal(&mut a, &K).unwrap();
        assert_eq!(a["key_digest"], json!(key_digest(&K, "order.paid", "42")));
    }

    #[test]
    fn canonical_values() {
        for (a, b) in [(json!(120.5), json!("120.50")), (json!(1), json!("1.0")), (json!("-0.0"), json!(0)), (json!("007"), json!(7))] {
            assert_eq!(canonical_value(&a), canonical_value(&b), "{a} {b}");
        }
        for (a, b) in [(json!("TRY"), json!("try")), (json!(true), json!("true")), (json!(120.5), json!(120.51)), (json!("1.2.3"), json!("1.23"))] {
            assert_ne!(canonical_value(&a), canonical_value(&b), "{a} {b}");
        }
        assert_eq!(canonical_value(&json!(null)), None);
        assert_eq!(canonical_value(&json!({"a": 1})), None);
        assert_eq!(canonical_value(&json!("x".repeat(300))), None);
    }

    #[test]
    fn malformed_signals_are_refused_at_ingest() {
        let bad = [
            json!({ "within_ms": 10 }),
            json!({ "within_ms": "2m" }),
            json!({ "key": "" }),
            json!({ "key": { "id": 1 } }),
            json!({ "key": "[phone]" }),
            json!({ "outcome": "order paid" }),
            json!({ "outcome_event": "maybe" }),
            json!({ "values": { "amount": { "x": 1 } } }),
            json!({ "values": { "bad field": 1 } }),
            json!({ "states": ["ok", "has space"] }),
            json!({ "critical": "yes" }),
        ];
        for b in bad {
            let mut a = expect_attrs(b.clone());
            assert!(seal(&mut a, &K).is_err(), "{b}");
        }
        // A fulfilment needs no deadline; one it sends anyway is dropped.
        let mut f = json!({ "outcome": "x", "outcome_event": "fulfil", "key": "k", "within_ms": 5 }).as_object().unwrap().clone();
        seal(&mut f, &K).unwrap();
        assert!(!f.contains_key("within_ms"));
    }

    #[test]
    fn verdicts_and_their_order() {
        let e = SideFacts { value_digests: [("amount".to_string(), "a".to_string())].into(), states: vec!["issued".into()], ..Default::default() };
        let ok = SideFacts { value_digests: [("amount".to_string(), "a".to_string())].into(), state: Some("issued".into()), ..Default::default() };
        let wrong_amount = SideFacts { value_digests: [("amount".to_string(), "b".to_string())].into(), state: Some("issued".into()), ..Default::default() };
        let wrong_state = SideFacts { state: Some("draft".into()), ..ok.clone() };
        assert_eq!(verdict_on_fulfilment(&check(&e, &ok), 100, 100), Verdict::Met);
        assert_eq!(verdict_on_fulfilment(&check(&e, &ok), 101, 100), Verdict::Late);
        assert_eq!(verdict_on_fulfilment(&check(&e, &wrong_amount), 50, 100), Verdict::Wrong);
        assert_eq!(check(&e, &wrong_amount).mismatched, vec!["amount".to_string()]);
        assert_eq!(check(&e, &wrong_state).state_not_allowed.as_deref(), Some("draft"));
        // Late and wrong: wrong.
        assert_eq!(verdict_on_fulfilment(&check(&e, &wrong_state), 500, 100), Verdict::Wrong);
        assert!(open_to_fulfilment(Verdict::Unmet) && open_to_fulfilment(Verdict::Unknown) && !open_to_fulfilment(Verdict::Met));
        assert!(Verdict::Unmet.is_failure() && !Verdict::Unknown.is_failure() && !Verdict::Unknown.is_settled() && Verdict::Late.is_settled());
    }

    #[test]
    fn lost_telemetry_makes_a_missing_fulfilment_unknown() {
        assert_eq!(verdict_when_missing(&Loss::default()), Verdict::Unmet);
        let l = Loss { sdk_dropped: [("overflow_normal".to_string(), 3)].into(), ..Default::default() };
        assert_eq!(verdict_when_missing(&l), Verdict::Unknown);
        assert!(l.sentence().unwrap().starts_with("Unknown, not broken"));
        assert_eq!(verdict_when_missing(&Loss { server_sampled: 2, ..Default::default() }), Verdict::Unknown);
        for r in ["overflow_low", "ttl_expired", "consent", "before_send", "rejected:quota_exceeded", "spool_corrupt", "something_new"] {
            assert!(loses_outcome_events(r), "{r}");
        }
        for r in ["sampled_out", "throttled", "rejected:duplicate_in_batch"] {
            assert!(!loses_outcome_events(r), "{r}");
        }
    }

    #[test]
    fn rules_match_existing_events() {
        let rule = Rule::from_json(&json!({
            "trigger": { "kind": "domain", "name": "payment.capture.completed", "key": "order_id" },
            "fulfil": { "kind": "span", "name": "bullmq.orders.process", "key": "order_id", "status": "ok" },
            "within_seconds": 120,
            "compare": [{ "trigger": "amount", "fulfil": "total", "field": "amount" }],
            "state": { "attribute": "state", "allowed": ["paid"] }
        }))
        .unwrap();
        assert_eq!(Rule::from_json(&rule.to_json()).unwrap(), rule);
        let attrs = json!({ "order_id": "ord_1", "amount": "99.90" }).as_object().unwrap().clone();
        let ev = EventView { kind: "domain", name: "payment.capture.completed", status: Some("ok"), attributes: Some(&attrs) };
        assert_eq!(match_side(&rule.trigger, &ev), Some(Ok("ord_1".to_string())));
        assert_eq!(match_side(&rule.fulfil, &ev), None);
        let span_attrs = json!({ "order_id": "ord_1", "total": 99.9 }).as_object().unwrap().clone();
        let failed = EventView { kind: "span", name: "bullmq.orders.process", status: Some("error"), attributes: Some(&span_attrs) };
        assert_eq!(match_side(&rule.fulfil, &failed), None);
        let ok = EventView { status: Some("ok"), ..failed };
        assert_eq!(match_side(&rule.fulfil, &ok), Some(Ok("ord_1".to_string())));
        let e = rule_facts(&rule, "order.paid", Side::Expect, "ord_1", &ev, &K);
        let f = rule_facts(&rule, "order.paid", Side::Fulfil, "ord_1", &ok, &K);
        assert_eq!(e.key_digest, f.key_digest);
        let c = check(&e, &f);
        assert!(!c.wrong() && c.state_missing, "{c:?}");
        // A key the scrubber rewrote is no key.
        let red = json!({ "order_id": "[redacted]" }).as_object().unwrap().clone();
        let ev = EventView { kind: "domain", name: "payment.capture.completed", status: None, attributes: Some(&red) };
        assert_eq!(match_side(&rule.trigger, &ev), Some(Err(())));
        for bad in [
            json!({ "trigger": { "name": "a", "key": "k" }, "fulfil": { "name": "a", "key": "k" }, "within_seconds": 60 }),
            json!({ "trigger": { "name": "a", "key": "k" }, "fulfil": { "name": "b", "key": "k" }, "within_seconds": 0 }),
            json!({ "trigger": { "name": "a", "key": "k", "kind": "error" }, "fulfil": { "name": "b", "key": "k" }, "within_seconds": 60 }),
            json!({ "trigger": { "name": "a", "key": "k" }, "fulfil": { "name": "b", "key": "k" }, "within_seconds": 60, "extra": 1 }),
        ] {
            assert!(Rule::from_json(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_path_says_where_the_chain_stopped() {
        let base = PathFacts { traced: true, ..Default::default() };
        let k = |f: &PathFacts| explain_path("order.paid", f).0;
        assert_eq!(k(&PathFacts { traced: false, ..Default::default() }), PathKind::NotTraced);
        assert_eq!(k(&base), PathKind::NoFollowUp);
        assert_eq!(
            k(&PathFacts { fulfilling_route: Some("orders/process".into()), fulfilling_route_ran: Some(false), ..base.clone() }),
            PathKind::WorkerSilent
        );
        assert_eq!(
            k(&PathFacts { fulfilling_route: Some("orders/process".into()), fulfilling_route_ran: Some(true), ..base.clone() }),
            PathKind::NeverEnqueuedLikely
        );
        assert_eq!(k(&PathFacts { jobs_ok: 1, job_routes: vec!["orders/process".into()], ..base.clone() }), PathKind::CompletedWithoutFulfilment);
        assert_eq!(k(&PathFacts { jobs_failed: 3, ..base.clone() }), PathKind::WorkerFailed);
        assert_eq!(k(&PathFacts { errors: 1, ..base.clone() }), PathKind::FailedInRequest);
        assert!(explain_path("order.paid", &PathFacts { jobs_ok: 1, ..base }).1.contains("wrote nothing"));
    }
}

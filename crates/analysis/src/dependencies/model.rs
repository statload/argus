//! What a dependency call is, as the server reads it from a stored event (wire-v1 §3
//! "Dependency calls"). Pure: every field is validated and bounded here, and a value that does
//! not pass is left out — never repaired, never guessed.
//!
//! A statement shape is literal-free because the SDK builds it that way; that is the SDK's
//! promise, so it is checked again ([`literal_free`]) before a shape is shown or stored in the
//! catalog. A client that sends raw SQL in `db.statement_shape` gets its shape withheld.

use argus_storage_postgres::dependencies::{BUCKETS, StatEntry};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Upper bounds (ms, inclusive) of the duration histogram; bucket 15 holds everything above.
/// The same constants as `DURATION_BUCKETS_MS` in `packages/sdk-node/src/dependency.ts`.
pub const BUCKET_BOUNDS_MS: [f64; BUCKETS - 1] = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0, 30000.0, 60000.0];

const MAX_SHAPE_CHARS: usize = 400;
const MAX_TABLES: usize = 8;
const MAX_STAT_ENTRIES: usize = 64;
const MAX_CALLS_PER_ENTRY: i64 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum System {
    Postgresql,
    Redis,
    Http,
}

impl System {
    pub fn as_str(self) -> &'static str {
        match self {
            System::Postgresql => "postgresql",
            System::Redis => "redis",
            System::Http => "http",
        }
    }

    pub fn parse(s: &str) -> Option<System> {
        Some(match s {
            "postgresql" => System::Postgresql,
            "redis" => System::Redis,
            "http" => System::Http,
            _ => return None,
        })
    }
}

/// One dependency call, validated.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub event_id: Uuid,
    pub system: System,
    /// `dp1` + 32 letters `a`–`p`. The SDK's when it sent a well-formed one, else derived here
    /// from system, operation and target (`fingerprint_derived`).
    pub fingerprint: String,
    pub fingerprint_derived: bool,
    /// `SELECT`, `GET`, `POST`, …
    pub operation: Option<String>,
    /// Tables, a key pattern, or `host route`.
    pub target: Option<String>,
    pub shape: Option<String>,
    /// The event carried a statement shape that failed [`literal_free`].
    pub shape_withheld: bool,
    pub failed: bool,
    pub slow: bool,
    /// `57014 query_canceled`, `timeout`, `http_5xx`, … — a class, never a message.
    pub error_class: Option<String>,
    pub duration_ms: Option<f64>,
    pub release: Option<String>,
    pub trace_id: Option<String>,
    /// Small validated facts for display: rows, transaction, pool wait, constraint, status, retries.
    pub detail: Map<String, Value>,
}

/// The reference a claim cites a dependency call by.
pub fn reference(fingerprint: &str) -> String {
    format!("dep:{fingerprint}")
}

pub fn fingerprint_ok(s: &str) -> bool {
    s.len() == 35 && s.starts_with("dp1") && s.bytes().skip(3).all(|b| (b'a'..=b'p').contains(&b))
}

/// The SDKs' encoding (wire-v1 §10.1): the first 16 bytes of SHA-256 over the parts joined by
/// a newline, each nibble as a letter `a`–`p`.
pub fn fingerprint_of(parts: &[&str]) -> String {
    let digest = Sha256::digest(parts.join("\n").as_bytes());
    let mut out = String::from("dp1");
    for b in &digest[..16] {
        out.push((b'a' + (b >> 4)) as char);
        out.push((b'a' + (b & 15)) as char);
    }
    out
}

fn no_control(s: &str) -> bool {
    !s.chars().any(char::is_control)
}

fn token(s: &str, max: usize) -> bool {
    !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Does `shape` hold anything that could be a literal? Refused: a quote `'`, a dollar quote
/// (`$$`, `$tag$`), a number that is not part of an identifier, a control character, and
/// anything longer than a shape is ever sent. Inside a quoted identifier (`"…"`) only quotes
/// and control characters are looked at.
pub fn literal_free(shape: &str) -> bool {
    if shape.is_empty() || shape.chars().count() > MAX_SHAPE_CHARS || !no_control(shape) {
        return false;
    }
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut quoted = false;
    let mut prev = ' ';
    let mut chars = shape.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            quoted = !quoted;
        } else if c == '\'' {
            return false;
        } else if !quoted {
            // `$` only strictly inside an identifier (`a$b`): `$1` never appears in a shape
            // (placeholders are `?`), and `$$` / `$tag$` open a string.
            if c == '$' && !(ident(prev) && chars.peek().copied().is_some_and(ident)) {
                return false;
            }
            if c.is_ascii_digit() && !(ident(prev) || prev == '$') {
                return false;
            }
        }
        prev = c;
    }
    !quoted
}

/// Is `p` what the Node SDK's key reduction produces (wire-v1 §3, `reduceKey` / `hashKey` in
/// `packages/sdk-node/src/redis.ts`)? `*`; `#` + 8 letters `a`–`p` (`keyPattern: 'hash'`); one
/// word segment (a key without `:`); or one to three word segments followed by `:*`. A word is a
/// letter, then up to 31 letters, `_` or `-`, optionally in a `{…}` hash tag. So a pattern holds
/// no digit and never the last segment of a key with several: a client that sends the key
/// itself (`session:9f3a:data`, `user:alice`) gets no pattern shown or stored. The output of a
/// custom `keyPattern` function is shown only when it has this form.
pub fn key_pattern_ok(p: &str) -> bool {
    let word = |s: &str| {
        // The SDK's `^\{?[A-Za-z][A-Za-z_-]{0,31}\}?$`.
        let inner = s.strip_prefix('{').unwrap_or(s);
        let inner = inner.strip_suffix('}').unwrap_or(inner);
        let mut chars = inner.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic()) && inner.len() <= 32 && chars.all(|c| c.is_ascii_alphabetic() || c == '_' || c == '-')
    };
    if p == "*" || word(p) {
        return true;
    }
    if let Some(hash) = p.strip_prefix('#') {
        return hash.len() == 8 && hash.bytes().all(|b| (b'a'..=b'p').contains(&b));
    }
    let Some(prefix) = p.strip_suffix(":*") else { return false };
    let segments: Vec<&str> = prefix.split(':').collect();
    (1..=3).contains(&segments.len()) && segments.iter().all(|s| word(s))
}

/// Condition names of the SQLSTATE codes an application meets; any other code is named by its
/// class (PostgreSQL appendix A).
fn sqlstate_name(code: &str) -> &'static str {
    match code {
        "08000" => "connection_exception",
        "08003" => "connection_does_not_exist",
        "08006" => "connection_failure",
        "08P01" => "protocol_violation",
        "22001" => "string_data_right_truncation",
        "22003" => "numeric_value_out_of_range",
        "22007" => "invalid_datetime_format",
        "22012" => "division_by_zero",
        "22P02" => "invalid_text_representation",
        "23000" => "integrity_constraint_violation",
        "23001" => "restrict_violation",
        "23502" => "not_null_violation",
        "23503" => "foreign_key_violation",
        "23505" => "unique_violation",
        "23514" => "check_violation",
        "23P01" => "exclusion_violation",
        "25001" => "active_sql_transaction",
        "25006" => "read_only_sql_transaction",
        "25P02" => "in_failed_sql_transaction",
        "25P03" => "idle_in_transaction_session_timeout",
        "28000" => "invalid_authorization_specification",
        "28P01" => "invalid_password",
        "3D000" => "invalid_catalog_name",
        "40001" => "serialization_failure",
        "40P01" => "deadlock_detected",
        "42501" => "insufficient_privilege",
        "42601" => "syntax_error",
        "42703" => "undefined_column",
        "42704" => "undefined_object",
        "42883" => "undefined_function",
        "42P01" => "undefined_table",
        "42P07" => "duplicate_table",
        "53100" => "disk_full",
        "53200" => "out_of_memory",
        "53300" => "too_many_connections",
        "54000" => "program_limit_exceeded",
        "55006" => "object_in_use",
        "55P03" => "lock_not_available",
        "57014" => "query_canceled",
        "57P01" => "admin_shutdown",
        "57P02" => "crash_shutdown",
        "57P03" => "cannot_connect_now",
        "58030" => "io_error",
        "XX000" => "internal_error",
        _ => match &code[..2] {
            "08" => "connection_exception",
            "0A" => "feature_not_supported",
            "22" => "data_exception",
            "23" => "integrity_constraint_violation",
            "25" => "invalid_transaction_state",
            "28" => "invalid_authorization_specification",
            "40" => "transaction_rollback",
            "42" => "syntax_error_or_access_rule_violation",
            "53" => "insufficient_resources",
            "54" => "program_limit_exceeded",
            "55" => "object_not_in_prerequisite_state",
            "57" => "operator_intervention",
            "58" => "system_error",
            "P0" => "plpgsql_error",
            "XX" => "internal_error",
            _ => "sqlstate",
        },
    }
}

/// A five-character SQLSTATE; Node's `EPIPE`-style codes have the same length and are not one.
fn sqlstate(code: &str) -> bool {
    code.len() == 5
        && code.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
        && !(code.starts_with('E') && code.bytes().all(|b| b.is_ascii_uppercase()))
}

fn class_token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn number(attrs: &Map<String, Value>, key: &str, max: f64) -> Option<f64> {
    attrs.get(key).and_then(Value::as_f64).filter(|n| n.is_finite() && *n >= 0.0 && *n <= max)
}

/// Reads one row of `argus_storage_postgres::dependencies::calls_by_ids`. `None`: not a
/// dependency call, or not one this server can describe.
pub fn recognise(row: &Value) -> Option<Call> {
    let event_id = row["event_id"].as_str().and_then(|s| Uuid::parse_str(s).ok())?;
    let empty = Map::new();
    let attrs = row["attrs"].as_object().unwrap_or(&empty);
    let text = |key: &str| attrs.get(key).and_then(Value::as_str).filter(|s| !s.is_empty());
    let kind = row["kind"].as_str()?;
    let outcome = row["outcome"].as_str();
    let failed = row["span_status"].as_str() == Some("error") || matches!(outcome, Some("error" | "timeout"));
    let duration_ms = row["duration_ms"].as_f64().filter(|d| d.is_finite() && *d >= 0.0);
    let error_code = row["error_code"].as_str().filter(|c| token(c, 40));
    let error_type = text("error.type").filter(|t| class_token(t));
    let mut detail = Map::new();
    let mut shape_withheld = false;

    let (system, operation, target, shape, sent_fingerprint, error_class) = if kind == "span" {
        let system = System::parse(text("db.system")?).filter(|s| *s != System::Http)?;
        let operation = text("db.operation").filter(|o| token(o, 40)).map(str::to_ascii_uppercase);
        let (target, shape) = match system {
            System::Postgresql => {
                let tables: Vec<&str> = attrs
                    .get("db.tables")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|t| !t.is_empty() && t.chars().count() <= 64 && no_control(t))
                    .take(MAX_TABLES)
                    .collect();
                let shape = text("db.statement_shape");
                shape_withheld = shape.is_some_and(|s| !literal_free(s));
                ((!tables.is_empty()).then(|| tables.join(", ")), shape.filter(|s| literal_free(s)).map(str::to_string))
            }
            _ => {
                // The pattern is the SDK's reduction of a key; the shape is rebuilt from it. A
                // value that is not such a reduction (a whole key, a custom function's output)
                // is withheld like a shape with a literal.
                let sent = text("db.key_pattern");
                let pattern = sent.filter(|p| key_pattern_ok(p));
                shape_withheld = sent.is_some() && pattern.is_none();
                let shape = match (&operation, pattern) {
                    (Some(op), Some(p)) => Some(format!("{op} {p}")),
                    (Some(op), None) => Some(op.clone()),
                    _ => None,
                };
                (pattern.map(str::to_string), shape)
            }
        };
        let error_class = match (system, error_code, failed) {
            (System::Postgresql, Some(code), _) if sqlstate(code) => Some(format!("{code} {}", sqlstate_name(code))),
            (_, _, true) => Some(error_type.unwrap_or("error").to_string()),
            _ => None,
        };
        for (key, max) in [("db.rows", 1e12), ("db.pool_wait_ms", 86_400_000.0)] {
            if let Some(n) = number(attrs, key, max) {
                detail.insert(key.trim_start_matches("db.").into(), Value::from(n));
            }
        }
        if attrs.get("db.in_transaction") == Some(&Value::Bool(true)) {
            detail.insert("in_transaction".into(), Value::Bool(true));
        }
        if let Some(c) = text("db.constraint").filter(|c| c.len() <= 63 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')) {
            detail.insert("constraint".into(), Value::from(c));
        }
        (system, operation, target, shape, text("db.statement_fingerprint"), error_class)
    } else if kind == "network" && row["platform"].as_str() == Some("node") {
        let method = text("method").filter(|m| m.len() <= 12 && m.bytes().all(|b| b.is_ascii_uppercase()))?;
        let host = text("host").filter(|h| h.len() <= 200 && no_control(h) && !h.contains(char::is_whitespace))?;
        let route = text("route").filter(|r| r.starts_with('/') && r.len() <= 300 && no_control(r)).unwrap_or("/");
        let status = number(attrs, "status_code", 999.0).map(|s| s as i64).filter(|s| *s > 0);
        if let Some(s) = status {
            detail.insert("status_code".into(), Value::from(s));
        }
        if let Some(r) = number(attrs, "retry_count", 999.0) {
            detail.insert("retry_count".into(), Value::from(r as i64));
        }
        let error_class = if failed {
            Some(error_type.map(str::to_string).unwrap_or_else(|| if status.is_some_and(|s| s >= 500) { "http_5xx".into() } else { "error".into() }))
        } else {
            error_type.filter(|t| *t == "http_4xx").map(str::to_string)
        };
        (
            System::Http,
            Some(method.to_string()),
            Some(format!("{host} {route}")),
            Some(format!("{method} {host}{route}")),
            text("http.fingerprint"),
            error_class,
        )
    } else {
        return None;
    };

    let slow = match (number(attrs, "slow_threshold_ms", 86_400_000.0), duration_ms) {
        (Some(threshold), Some(d)) => d >= threshold,
        _ => false,
    };
    if let Some(t) = number(attrs, "slow_threshold_ms", 86_400_000.0).filter(|_| slow) {
        detail.insert("slow_threshold_ms".into(), Value::from(t));
    }
    let (fingerprint, fingerprint_derived) = match sent_fingerprint.filter(|f| fingerprint_ok(f)) {
        Some(f) => (f.to_string(), false),
        None => (fingerprint_of(&[system.as_str(), operation.as_deref().unwrap_or(""), target.as_deref().unwrap_or("")]), true),
    };
    Some(Call {
        event_id,
        system,
        fingerprint,
        fingerprint_derived,
        operation,
        target,
        shape,
        shape_withheld,
        failed,
        slow,
        error_class,
        duration_ms,
        release: row["release"].as_str().map(str::to_string),
        trace_id: row["trace_id"].as_str().map(str::to_string),
        detail,
    })
}

/// The histograms of one `argus.dependency.stats` event. An entry that is not exactly what the
/// protocol describes — a malformed fingerprint, counters that do not add up — is left out:
/// a baseline is only worth having if nothing can skew it.
pub fn parse_stats(attributes: &Value) -> Vec<StatEntry> {
    let mut out = Vec::new();
    for entry in attributes["entries"].as_array().into_iter().flatten().take(MAX_STAT_ENTRIES) {
        let (Some(f), Some(system)) = (entry["f"].as_str().filter(|f| fingerprint_ok(f)), entry["s"].as_str().and_then(System::parse)) else { continue };
        let (Some(calls), Some(errors)) = (entry["n"].as_i64(), entry["e"].as_i64()) else { continue };
        let Some(raw) = entry["b"].as_array().filter(|b| b.len() == BUCKETS) else { continue };
        let mut buckets = [0i64; BUCKETS];
        let mut ok = true;
        for (slot, v) in buckets.iter_mut().zip(raw) {
            match v.as_i64().filter(|n| (0..=MAX_CALLS_PER_ENTRY).contains(n)) {
                Some(n) => *slot = n,
                None => ok = false,
            }
        }
        if !ok || !(1..=MAX_CALLS_PER_ENTRY).contains(&calls) || !(0..=calls).contains(&errors) || buckets.iter().sum::<i64>() != calls {
            continue;
        }
        out.push(StatEntry { fingerprint: f.to_string(), system: system.as_str().to_string(), calls, errors, buckets });
    }
    out
}

/// The `q` quantile (0..1) of a histogram, interpolated linearly inside its bucket. `None` for
/// an empty histogram. A quantile in the overflow bucket is reported as its lower bound
/// (60 s): "at least".
pub fn quantile(buckets: &[i64], q: f64) -> Option<f64> {
    let total: i64 = buckets.iter().sum();
    if total <= 0 || buckets.len() != BUCKETS {
        return None;
    }
    let rank = (q.clamp(0.0, 1.0) * total as f64).max(1.0);
    let mut seen = 0.0;
    for (i, &n) in buckets.iter().enumerate() {
        if n <= 0 {
            continue;
        }
        if seen + n as f64 >= rank {
            let lower = if i == 0 { 0.0 } else { BUCKET_BOUNDS_MS[i - 1] };
            let Some(&upper) = BUCKET_BOUNDS_MS.get(i) else { return Some(lower) };
            return Some(lower + (upper - lower) * ((rank - seen) / n as f64));
        }
        seen += n as f64;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(kind: &str, extra: Value, attrs: Value) -> Value {
        let mut v = json!({ "event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", "kind": kind, "platform": "node", "trace_id": "0af7651916cd43dd8448eb211c80319c", "attrs": attrs });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    #[test]
    fn a_postgres_call_is_read_with_its_sqlstate_named() {
        let fp = fingerprint_of(&["postgresql", "select * from offers where id = ?"]);
        let call = recognise(&row(
            "span",
            json!({ "span_status": "error", "outcome": "timeout", "error_code": "57014", "duration_ms": 5003.0, "release": "api@2.0.0" }),
            json!({ "db.system": "postgresql", "db.operation": "select", "db.statement_shape": "SELECT * FROM offers WHERE id = ?", "db.statement_fingerprint": fp,
                    "db.tables": ["offers", "users"], "db.in_transaction": true, "db.pool_wait_ms": 12, "slow_threshold_ms": 500 }),
        ))
        .unwrap();
        assert_eq!((call.system, call.operation.as_deref(), call.target.as_deref()), (System::Postgresql, Some("SELECT"), Some("offers, users")));
        assert_eq!(call.shape.as_deref(), Some("SELECT * FROM offers WHERE id = ?"));
        assert_eq!((call.failed, call.slow, call.error_class.as_deref()), (true, true, Some("57014 query_canceled")));
        assert_eq!((call.fingerprint.as_str(), call.fingerprint_derived), (fp.as_str(), false));
        assert_eq!(call.detail, json!({ "in_transaction": true, "pool_wait_ms": 12.0, "slow_threshold_ms": 500.0 }).as_object().unwrap().clone());
        assert_eq!(reference(&call.fingerprint), format!("dep:{fp}"));
    }

    #[test]
    fn sqlstates_are_named_and_transport_codes_are_not_mistaken_for_one() {
        let class = |code: &str, error_type: Option<&str>| {
            let mut attrs = json!({ "db.system": "postgresql", "db.operation": "INSERT" });
            if let Some(t) = error_type {
                attrs["error.type"] = json!(t);
            }
            recognise(&row("span", json!({ "span_status": "error", "error_code": code }), attrs)).unwrap().error_class.unwrap()
        };
        assert_eq!(class("23505", None), "23505 unique_violation");
        assert_eq!(class("40001", None), "40001 serialization_failure");
        assert_eq!(class("55P03", None), "55P03 lock_not_available");
        assert_eq!(class("22999", None), "22999 data_exception");
        assert_eq!(class("ZZ123", None), "ZZ123 sqlstate");
        assert_eq!(class("EPIPE", Some("connection")), "connection");
        assert_eq!(class("ECONNREFUSED", Some("connection")), "connection");
        assert_eq!(class("ECONNREFUSED", Some("Not A Class")), "error");
        assert_eq!(class("ECONNREFUSED", None), "error");
    }

    #[test]
    fn a_shape_that_could_hold_a_literal_is_withheld() {
        for ok in [
            "SELECT * FROM offers WHERE id = ? AND status = ?",
            "SELECT … FROM \"offers\" WHERE \"offers\".\"id\" = ?",
            "INSERT INTO t1 (col_2, \"3rd\") VALUES (?)",
            "SELECT data -> ? ->> ?, tags @> ARRAY[?] FROM t WHERE a <> ? LIMIT ?",
            "UPDATE t SET a$b = ? WHERE x = ?",
            "SELECT \"weird \"\"col\"\"\" FROM \"My Table 2\"",
            "CONNECT",
            "SET …",
        ] {
            assert!(literal_free(ok), "{ok}");
        }
        for bad in [
            "SELECT * FROM users WHERE email = 'a@example.com'",
            "SELECT * FROM t WHERE id = 42",
            "SELECT * FROM t WHERE id IN (1, 2)",
            "SELECT $$secret$$",
            "SELECT $tag$secret$tag$",
            "SELECT * FROM t WHERE id = $1",
            "SELECT * FROM t LIMIT 10",
            "SELECT 1e10",
            "SELECT .5",
            "SELECT \"unterminated FROM t",
            "SELECT\u{0}",
            "",
        ] {
            assert!(!literal_free(bad), "{bad}");
        }
        assert!(!literal_free(&"a ".repeat(300)));
        let call = recognise(&row(
            "span",
            json!({}),
            json!({ "db.system": "postgresql", "db.operation": "SELECT", "db.statement_shape": "SELECT * FROM users WHERE email = 'a@example.com'", "db.tables": ["users"] }),
        ))
        .unwrap();
        assert_eq!((call.shape, call.shape_withheld, call.target.as_deref()), (None, true, Some("users")));
        // No fingerprint was sent: one is derived, and says so.
        assert!(call.fingerprint_derived && fingerprint_ok(&call.fingerprint));
        assert_eq!(call.fingerprint, fingerprint_of(&["postgresql", "SELECT", "users"]));
    }

    #[test]
    fn a_redis_key_sent_where_its_pattern_belongs_is_withheld() {
        // What the SDK's reduction produces.
        for ok in ["*", "config", "cart:*", "bull:mail:*", "a:b:c:*", "{tenant}:jobs:*", "user_profile-v:*", "#abcdefgh"] {
            assert!(key_pattern_ok(ok), "{ok}");
        }
        // A whole key, a key with an identifier, a hash of the wrong form, four kept segments.
        for bad in
            ["session:zqrkSecretValue", "cart:8812:items", "user:alice", "cart:8812:*", "a:b:c:d:*", "#abc", "#ABCDEFGH", "x y:*", "", ":*", "*:*", "cart2:*"]
        {
            assert!(!key_pattern_ok(bad), "{bad}");
        }
        let call = recognise(&row(
            "span",
            json!({ "span_status": "error" }),
            json!({ "db.system": "redis", "db.operation": "GET", "db.key_pattern": "session:zqrkSecretValue", "db.statement_shape": "GET session:zqrkSecretValue" }),
        ))
        .unwrap();
        assert_eq!((call.shape.as_deref(), call.target, call.shape_withheld), (Some("GET"), None, true));
        assert_eq!(call.fingerprint, fingerprint_of(&["redis", "GET", ""]), "derived from what was shown, never from the key");
    }

    #[test]
    fn redis_and_http_calls() {
        let redis = recognise(&row(
            "span",
            json!({ "span_status": "error", "outcome": "timeout", "duration_ms": 150.0 }),
            json!({ "db.system": "redis", "db.operation": "get", "db.key_pattern": "cart:*", "db.statement_shape": "GET cart:8812:items", "error.type": "timeout" }),
        ))
        .unwrap();
        // The shape is rebuilt from the validated parts: what the event called its shape is not trusted.
        assert_eq!((redis.shape.as_deref(), redis.target.as_deref(), redis.error_class.as_deref()), (Some("GET cart:*"), Some("cart:*"), Some("timeout")));
        assert!(redis.fingerprint_derived);

        let http = recognise(&row(
            "network",
            json!({ "outcome": "error", "error_code": "503", "duration_ms": 20.0 }),
            json!({ "method": "POST", "host": "payments.example.com:8443", "route": "/v1/charges/:id", "status_code": 503, "error.type": "http_5xx", "retry_count": 2,
                    "http.fingerprint": fingerprint_of(&["http", "POST", "payments.example.com:8443", "/v1/charges/:id"]) }),
        ))
        .unwrap();
        assert_eq!(http.system, System::Http);
        assert_eq!(http.target.as_deref(), Some("payments.example.com:8443 /v1/charges/:id"));
        assert_eq!((http.failed, http.error_class.as_deref(), http.fingerprint_derived), (true, Some("http_5xx"), false));
        assert_eq!(http.detail, json!({ "status_code": 503, "retry_count": 2 }).as_object().unwrap().clone());
        let not_found =
            recognise(&row("network", json!({}), json!({ "method": "GET", "host": "a.example", "route": "/x", "status_code": 404, "error.type": "http_4xx" })))
                .unwrap();
        assert_eq!((not_found.failed, not_found.error_class.as_deref()), (false, Some("http_4xx")));
    }

    #[test]
    fn what_is_not_a_dependency_call() {
        // A browser's request is the client side of the story, not a dependency of a server.
        let mut browser = row("network", json!({}), json!({ "method": "GET", "host": "api.example.com", "route": "/x" }));
        browser["platform"] = json!("web");
        assert!(recognise(&browser).is_none());
        assert!(recognise(&row("span", json!({}), json!({ "procedure_path": "offer.submit" }))).is_none());
        assert!(recognise(&row("span", json!({}), json!({ "db.system": "mongodb" }))).is_none());
        assert!(recognise(&row("span", json!({}), json!({ "db.system": "http" }))).is_none());
        assert!(recognise(&row("network", json!({}), json!({ "method": "get it", "host": "a" }))).is_none());
        assert!(recognise(&row("domain", json!({}), json!({ "db.system": "postgresql" }))).is_none());
        assert!(recognise(&json!({ "kind": "span", "attrs": { "db.system": "redis" } })).is_none(), "no event id");
    }

    #[test]
    fn fingerprints_match_the_sdk_encoding() {
        // packages/sdk-node/src/sql-normalize.ts `fingerprintOf(['postgresql', 'select 1'])`.
        let fp = fingerprint_of(&["postgresql", "select 1"]);
        assert_eq!(fp, "dp1aohoandnflmmeikoafiacdjlbidjhcde", "the same vector is asserted in packages/sdk-node/test/sql-normalize.test.ts");
        assert!(fingerprint_ok(&fp), "{fp}");
        assert_eq!(fp.len(), 35);
        for bad in
            ["", "dp1", "dp2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "dp1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaq", "dp1AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", &format!("{fp}a")]
        {
            assert!(!fingerprint_ok(bad), "{bad}");
        }
    }

    #[test]
    fn statistics_must_add_up() {
        let fp = fingerprint_of(&["redis", "GET cart:*"]);
        let mut b = vec![0; 16];
        b[2] = 7;
        b[9] = 3;
        let good = json!({ "f": fp, "s": "redis", "n": 10, "e": 1, "b": b });
        let parsed = parse_stats(&json!({ "entries": [good,
            { "f": "not-a-fingerprint", "s": "redis", "n": 10, "e": 0, "b": b },
            { "f": fp, "s": "mysql", "n": 10, "e": 0, "b": b },
            { "f": fp, "s": "redis", "n": 11, "e": 0, "b": b },
            { "f": fp, "s": "redis", "n": 10, "e": 11, "b": b },
            { "f": fp, "s": "redis", "n": 10, "e": 0, "b": [10] },
            { "f": fp, "s": "redis", "n": 10, "e": 0, "b": [-1, 11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0] },
            "junk"] }));
        assert_eq!(parsed.len(), 1);
        assert_eq!((parsed[0].calls, parsed[0].errors, parsed[0].buckets[2], parsed[0].buckets[9]), (10, 1, 7, 3));
        assert!(parse_stats(&json!({})).is_empty() && parse_stats(&json!({ "entries": "x" })).is_empty());
    }

    #[test]
    fn quantiles_from_a_histogram() {
        let mut b = [0i64; 16];
        assert_eq!(quantile(&b, 0.5), None);
        b[3] = 100; // (5, 10] ms
        assert_eq!(quantile(&b, 0.5), Some(7.5));
        assert_eq!(quantile(&b, 1.0), Some(10.0));
        b[8] = 5; // (200, 500] ms: the slow tail
        let p95 = quantile(&b, 0.95).unwrap();
        assert!((9.0..=10.0).contains(&p95), "{p95}");
        let p99 = quantile(&b, 0.99).unwrap();
        assert!((200.0..=500.0).contains(&p99), "{p99}");
        let mut over = [0i64; 16];
        over[15] = 3;
        assert_eq!(quantile(&over, 0.5), Some(60000.0));
        assert_eq!(quantile(&b[..4], 0.5), None);
    }
}

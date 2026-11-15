//! G17 — scrubbing on every output path.
//!
//! One corpus of sensitive values, each made unique per input position (so a leak names where it
//! came in), goes through every ingest field of the event kinds wire-v1 accepts. Then every output
//! is read: the query API routes, the MCP tools (remote endpoint, read key), the investigation
//! bundle at several budgets, handoff and repro (JSON + Markdown), the triage prompts and the
//! stored result (fake provider), webhook and e-mail alerts, the stored rows and the server +
//! worker logs.
//!
//! Asserted: what wire-v1 §10 promises to scrub at a position never appears on any output; the §10
//! identifier positions survive; every model-facing output labels captured text as untrusted.
//! Measured and printed (not asserted): value classes §10 does not cover.
//!
//! Credentials, secrets after their name, IBANs and IP addresses (rules 3, 4, 7 and 8, owner decision 2026-11-14) are promised
//! like the rest: the corpus carries each shape the rules name (OpenAI / Anthropic, GitHub, Slack,
//! AWS key id and secret, Stripe, Google, Argus keys, a PEM private key; Turkish and German IBANs,
//! compact and in groups of four; IPv4 and IPv6, alone and as the host of a URL), sent the way a
//! client without these rules (any SDK before 0.7.0-rc.1, any other client) sends them.
//!
//! Dependency calls (ADR 0016, P4 G10) add three classes §10 does not cover — a SQL string literal,
//! a bind parameter value, a whole Redis key — placed where a hostile or old client puts them in a
//! dependency span (raw SQL as the statement shape, the key as its pattern, an attribute named like
//! a bind parameter). Asserted: none of them is on a dependency output (the issue's dependency
//! context, `data.dependencies` of the event detail, the inspection routes, the dependency rule's
//! alert). Measured and printed: where they end up otherwise (raw event attributes, stored rows).

use argus_e2e::{Harness, now_iso, smtp_sink, webhook_receiver};
use argus_server::ServerConfig;
use argus_server::triage::fake::{self, FakeProvider};
use argus_server::triage::{Availability, PriceTable, TriageRuntime};
use argus_storage_postgres::sqlx::{self, Connection, PgConnection, Row};
use argus_worker::email::SmtpConfig;
use argus_worker::{Worker, WorkerConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

// ---------------------------------------------------------------------------------------------
// Corpus
// ---------------------------------------------------------------------------------------------

/// Deterministic digits from a tag.
fn digits(tag: &str, n: usize) -> String {
    let h = Sha256::digest(tag.as_bytes());
    h.iter().cycle().take(n).map(|b| char::from(b'0' + b % 10)).collect()
}

fn alnum(tag: &str, n: usize) -> String {
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let h = Sha256::digest(tag.as_bytes());
    h.iter().cycle().take(n).map(|b| char::from(A[*b as usize % A.len()])).collect()
}

/// Letters only: a Redis key segment the SDK's word rule would keep if it were not the last one.
fn letters(tag: &str, n: usize) -> String {
    alnum(tag, n * 3).chars().filter(char::is_ascii_alphabetic).chain(std::iter::repeat('q')).take(n).collect()
}

fn luhn_complete(body: &str) -> String {
    let sum: u32 = body
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            if i % 2 == 0 {
                let x = d * 2;
                if x > 9 { x - 9 } else { x }
            } else {
                d
            }
        })
        .sum();
    format!("{body}{}", (10 - sum % 10) % 10)
}

fn tckn(tag: &str) -> String {
    let mut d: Vec<u32> = digits(tag, 9).bytes().map(|b| u32::from(b - b'0')).collect();
    if d[0] == 0 {
        d[0] = 7;
    }
    let odd = d[0] + d[2] + d[4] + d[6] + d[8];
    let even = d[1] + d[3] + d[5] + d[7];
    let d10 = (odd * 7 + 100 - even) % 10;
    d.push(d10);
    let d11 = d.iter().sum::<u32>() % 10;
    d.push(d11);
    d.iter().map(|x| char::from(b'0' + *x as u8)).collect()
}

/// A valid IBAN of `country` whose BBAN is `bban_len` digits (TR: 22, the 26 characters of a
/// Turkish IBAN; DE: 18).
fn iban(country: &str, tag: &str, bban_len: usize) -> String {
    let bban = digits(tag, bban_len);
    let letters: String = country.bytes().map(|b| (u32::from(b - b'A') + 10).to_string()).collect();
    let numeric = format!("{bban}{letters}00");
    let rem = numeric.bytes().fold(0u64, |acc, b| (acc * 10 + u64::from(b - b'0')) % 97);
    format!("{country}{:02}{bban}", 98 - rem)
}

/// Value classes and whether wire-v1 §10 promises to remove them from (full-rule) free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Card,
    Email,
    PhoneTr,
    Tckn,
    Jwt,
    Bearer,
    UrlQuery,
    UrlUserinfo,
    // rules 3, 4, 7, 8 (G17, 2026-11-14)
    Iban,
    ApiKey,
    PasswordText,
    Ip,
    // not covered by §10
    PhoneIntl,
    Coordinates,
    Name,
    // dependency calls (not covered by §10)
    SqlLiteral,
    SqlBind,
    RedisKey,
}

impl Class {
    /// Promised by §10 in positions where "all string-value rules" apply.
    fn promised_full(self) -> bool {
        matches!(
            self,
            Class::Card
                | Class::Email
                | Class::PhoneTr
                | Class::Tckn
                | Class::Jwt
                | Class::Bearer
                | Class::UrlQuery
                | Class::UrlUserinfo
                | Class::Iban
                | Class::ApiKey
                | Class::PasswordText
                | Class::Ip
        )
    }
    /// Promised where every rule but URL normalization (6) applies (raw stack, component stack, report payload):
    /// URLs there are code locations.
    fn promised_code(self) -> bool {
        self.promised_full() && !matches!(self, Class::UrlQuery | Class::UrlUserinfo)
    }
}

/// The part of a value whose presence in an output means it leaked.
struct Probe {
    class: Class,
    /// Full text placed in the input.
    input: String,
    /// What must not appear (the secret part).
    secret: String,
}

fn corpus(tag: &str) -> Vec<Probe> {
    let p = |class, input: String, secret: String| Probe { class, input, secret };
    let card = luhn_complete(&format!("4{}", digits(&format!("{tag}card"), 14)));
    let card_spaced = card.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" ");
    let card2 = luhn_complete(&format!("5{}", digits(&format!("{tag}card2"), 14)));
    let card2_dashed = card2.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-");
    let ph = digits(&format!("{tag}ph"), 9);
    let email = format!("jane.{}@example.com", alnum(&format!("{tag}em"), 8).to_lowercase());
    let jwt = format!("eyJhbGciOiJIUzI1NiJ9.eyJ{}.{}", alnum(&format!("{tag}jw"), 12), alnum(&format!("{tag}js"), 16));
    let bearer = alnum(&format!("{tag}br"), 20);
    let q = alnum(&format!("{tag}q"), 14);
    let pw = alnum(&format!("{tag}pw"), 12);
    let ak = alnum(&format!("{tag}ak"), 20);
    let ip_n = u8::try_from(digits(&format!("{tag}ip"), 2).parse::<u32>().unwrap() + 100).unwrap();
    let coord = digits(&format!("{tag}co"), 4);
    let tr = iban("TR", &format!("{tag}trs"), 22);
    let spaced_tr = tr.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join(" ");
    vec![
        p(Class::Card, card_spaced.clone(), card_spaced),
        p(Class::Card, card2_dashed.clone(), card2_dashed),
        p(Class::Card, card.clone(), card),
        p(Class::Email, email.clone(), email),
        p(
            Class::PhoneTr,
            format!("+90 5{} {} {} {}", &ph[0..2], &ph[2..5], &ph[5..7], &ph[7..9]),
            format!("5{} {} {} {}", &ph[0..2], &ph[2..5], &ph[5..7], &ph[7..9]),
        ),
        p(Class::PhoneTr, format!("05{}{}", &ph[0..2], &ph[2..9]), format!("5{}{}", &ph[0..2], &ph[2..9])),
        p(Class::Tckn, tckn(tag), tckn(tag)),
        p(Class::Jwt, jwt.clone(), jwt),
        p(Class::Bearer, format!("Bearer {bearer}"), bearer),
        p(Class::UrlQuery, format!("https://api.example.com/reset?token={q}"), q.clone()),
        p(Class::UrlUserinfo, format!("https://bob:{pw}X@example.com/x"), format!("{pw}X")),
        p(Class::Iban, iban("TR", &format!("{tag}tr"), 22), iban("TR", &format!("{tag}tr"), 22)),
        p(Class::Iban, iban("DE", &format!("{tag}de"), 18), iban("DE", &format!("{tag}de"), 18)),
        p(Class::PhoneIntl, format!("+1 415 555 {}", &ph[0..4]), format!("415 555 {}", &ph[0..4])),
        p(Class::PhoneIntl, format!("+44 20 7946 {}", &ph[4..8]), format!("7946 {}", &ph[4..8])),
        p(Class::ApiKey, format!("sk_live_{ak}"), format!("sk_live_{ak}")),
        p(Class::ApiKey, format!("AKIA{}", ak[..16].to_uppercase()), format!("AKIA{}", ak[..16].to_uppercase())),
        p(Class::ApiKey, format!("ghp_{ak}{ak}"), format!("ghp_{ak}")),
        p(Class::ApiKey, format!("xoxb-{}-{ak}", &ph[0..6]), format!("xoxb-{}-{ak}", &ph[0..6])),
        p(Class::ApiKey, format!("argus_pk_{}", ak.to_lowercase()), format!("argus_pk_{}", ak.to_lowercase())),
        p(Class::PasswordText, format!("login with password={pw}Z failed"), format!("{pw}Z")),
        p(Class::Ip, format!("198.51.100.{ip_n}"), format!("198.51.100.{ip_n}")),
        p(Class::Ip, format!("2001:db8::{ip_n:x}a"), format!("2001:db8::{ip_n:x}a")),
        p(Class::Coordinates, format!("41.00{coord}, 28.97{coord}"), format!("41.00{coord}")),
        p(Class::Name, "Ayşe Yılmazoğlu".into(), "Yılmazoğlu".into()),
        p(
            Class::SqlLiteral,
            format!("SELECT * FROM users WHERE email = 'zqlit{lit}' AND id = 4711", lit = alnum(&format!("{tag}sl"), 12)),
            format!("zqlit{}", alnum(&format!("{tag}sl"), 12)),
        ),
        p(Class::SqlBind, format!("zqbind{}", alnum(&format!("{tag}sb"), 12)), format!("zqbind{}", alnum(&format!("{tag}sb"), 12))),
        p(Class::RedisKey, format!("sess:zqrk{}", letters(&format!("{tag}rk"), 12)), format!("zqrk{}", letters(&format!("{tag}rk"), 12))),
        // Appended (positions above are indexed): the rest of rules 3, 4, 7 and 8.
        p(Class::Iban, spaced_tr.clone(), spaced_tr),
        p(Class::ApiKey, format!("sk-ant-api03-{ak}{ak}"), format!("sk-ant-api03-{ak}")),
        p(Class::ApiKey, format!("sk-proj-{ak}{ak}"), format!("sk-proj-{ak}")),
        p(Class::ApiKey, format!("github_pat_{ak}_{ak}"), format!("github_pat_{ak}")),
        p(Class::ApiKey, format!("aws_secret_access_key={ak}{ak}"), format!("{ak}{ak}")),
        p(Class::ApiKey, format!("sk_test_{ak}"), format!("sk_test_{ak}")),
        p(Class::ApiKey, format!("whsec_{}{}", ak.to_lowercase(), ak.to_lowercase()), format!("whsec_{}", ak.to_lowercase())),
        p(Class::ApiKey, format!("AIza{ak}{}", &ak[..15]), format!("AIza{ak}")),
        p(Class::ApiKey, format!("-----BEGIN PRIVATE KEY----- MIIE{ak}{ak} -----END PRIVATE KEY-----"), format!("MIIE{ak}")),
        p(Class::Ip, format!("http://203.0.113.{ip_n}:8080/x"), format!("203.0.113.{ip_n}")),
        // Rule 4 in the forms the real-phone privacy scenario (scripts/fullstack-matrix) found stored.
        p(Class::PasswordText, format!("token tok_fs_{ak} rejected"), format!("tok_fs_{ak}")),
        p(Class::PasswordText, format!("password Hunter2-{pw}"), format!("Hunter2-{pw}")),
        p(Class::PasswordText, format!("{{\"client_secret\":\"{pw} {ak}\"}}"), format!("{pw} {ak}")),
        p(Class::PasswordText, format!("şifre: {pw}7"), format!("{pw}7")),
        p(Class::Ip, format!("2001:db8:85a3:{ip_n:x}:1319:8a2e:370:7348"), format!(":{ip_n:x}:1319:8a2e")),
    ]
}

fn joined(tag: &str) -> String {
    corpus(tag).iter().map(|p| p.input.as_str()).collect::<Vec<_>>().join(" | ")
}

/// Which §10 rules a position applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rules {
    /// all string-value rules (attributes, exception message, flags, device / app values).
    Full,
    /// every rule but URL normalization (6) (raw stack, component stack, report payload strings).
    Code,
    /// not scrubbed by §10 (identifiers, names, types, fingerprints, error codes, crash context ids, commit text).
    None,
    /// fields wire-v1 does not define (§3: ignored): dropped at ingest, so nothing of them on any output.
    Dropped,
    /// a dependency span's statement shape / key pattern / an attribute named like a bind parameter:
    /// attributes for §10 (full rules, which cover none of the dependency classes), and never on a
    /// dependency output (ADR 0016 §5: shapes re-checked, patterns validated, attributes not read).
    Dependency,
}

// ---------------------------------------------------------------------------------------------
// Log capture
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn logs() -> &'static Buffer {
    static LOGS: OnceLock<Buffer> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buffer = Buffer::default();
        let writer = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("debug,sqlx=info,hyper=info,reqwest=info,h2=info,rustls=info,tower=info,rmcp=info,lettre=info"))
            .with_writer(move || writer.clone())
            .finish();
        let _ = tracing::subscriber::set_global_default(subscriber);
        buffer
    })
}

// ---------------------------------------------------------------------------------------------
// Scenario
// ---------------------------------------------------------------------------------------------

const SUBJECT: &str = "subj-scrub-person";

struct Input {
    tag: &'static str,
    rules: Rules,
}

/// Every position the scenario fills, with the rules §10 applies there.
const POSITIONS: &[Input] = &[
    Input { tag: "msg", rules: Rules::Full },
    Input { tag: "attr", rules: Rules::Full },
    Input { tag: "attrdeep", rules: Rules::Full },
    Input { tag: "attrlist", rules: Rules::Full },
    Input { tag: "flag", rules: Rules::Full },
    Input { tag: "device", rules: Rules::Full },
    Input { tag: "app", rules: Rules::Full },
    Input { tag: "bc", rules: Rules::Full },
    Input { tag: "net", rules: Rules::Full },
    Input { tag: "nav", rules: Rules::Full },
    Input { tag: "spanattr", rules: Rules::Full },
    // tRPC (G9): what a procedure error carries — the TRPCError, the cause chain it wraps (a driver
    // error message can hold row values), the call's attributes, and the client error of that call.
    Input { tag: "trpcmsg", rules: Rules::Full },
    Input { tag: "trpccause", rules: Rules::Full },
    Input { tag: "trpcattr", rules: Rules::Full },
    Input { tag: "trpcclient", rules: Rules::Full },
    Input { tag: "raw", rules: Rules::Code },
    Input { tag: "cstack", rules: Rules::Code },
    Input { tag: "crashmsg", rules: Rules::Code },
    Input { tag: "crashreport", rules: Rules::Code },
    // §10 does not scrub these positions (validated / bounded only, or unknown fields).
    Input { tag: "type", rules: Rules::None },
    Input { tag: "fn", rules: Rules::None },
    Input { tag: "vars", rules: Rules::Dropped },
    Input { tag: "extra", rules: Rules::Dropped },
    Input { tag: "hdr", rules: Rules::Dropped },
    Input { tag: "ccx", rules: Rules::None },
    Input { tag: "spaninfo", rules: Rules::Dropped },
    Input { tag: "ename", rules: Rules::None },
    Input { tag: "code", rules: Rules::None },
    Input { tag: "commit", rules: Rules::None },
    Input { tag: "depshape", rules: Rules::Dependency },
    Input { tag: "depkey", rules: Rules::Dependency },
    Input { tag: "depbind", rules: Rules::Dependency },
    // Outcome signals (docs/adr/0039): a key the app asked to see is scrubbed like any string; the
    // compared values are never stored, only their digests.
    Input { tag: "outkey", rules: Rules::Full },
    Input { tag: "outval", rules: Rules::Dropped },
];

/// At most `max` bytes of `s`, cut at a character boundary.
fn bounded(s: String, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// The value of `class` from position `tag`.
fn value(tag: &str, class: Class) -> String {
    corpus(tag).into_iter().find(|p| p.class == class).map(|p| p.input).unwrap()
}

/// What the hostile client sent its dependency calls with (the SDK sends well-formed fingerprints).
fn dep_fingerprints() -> (String, String) {
    use argus_server::dependencies::model::fingerprint_of;
    (fingerprint_of(&["postgresql", "scrub users"]), fingerprint_of(&["redis", "scrub sess"]))
}

/// Short corpus for positions bounded to a few hundred bytes: the classes that fit.
fn short(tag: &str) -> String {
    let c = corpus(tag);
    [&c[0], &c[3], &c[4], &c[6], &c[7], &c[8]].iter().map(|p| p.input.as_str()).collect::<Vec<_>>().join(" ")
}

fn events(session: Uuid, trace: &str, operation: Uuid) -> (Vec<Value>, Vec<Value>, String) {
    let error_id = Uuid::now_v7();
    let t = |extra: Value| {
        let mut e = json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "session_id": session, "subject_id": SUBJECT });
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let flags: serde_json::Map<String, Value> =
        corpus("flag").iter().enumerate().filter(|(_, p)| p.input.chars().count() <= 64).map(|(i, p)| (format!("exp_{i}"), json!(p.input))).collect();
    let mut web = vec![
        t(json!({ "kind": "session", "name": "session.start" })),
        t(
            json!({ "kind": "domain", "name": "checkout.started", "operation_id": operation, "attributes": { "operation_event": "start", "note": joined("bc") } }),
        ),
        t(json!({ "kind": "network", "name": "http.client", "duration_ms": 120, "outcome": "error", "trace_id": trace,
                  "attributes": { "http.method": "POST", "http.status_code": 500, "http.url": corpus("net")[9].input, "note": joined("net") } })),
        t(json!({ "kind": "navigation", "name": "screen.view", "attributes": { "route": "/checkout", "from": joined("nav") } })),
        // User interactions (wire-v1 §9.2) as a client that does not follow the SDK's rules sends
        // them: the corpus in every target field and a typed value next to the input shape. The
        // recipe, the generated tests and their manifest must carry none of it (ADR 0040).
        t(json!({ "kind": "domain", "name": "ui.click", "attributes": { "argus_recorder": "interaction",
                  "target": { "tag": "button", "role": "button", "name": joined("uiname"), "test_id": joined("uitid"), "selector": joined("uisel"),
                              "href": corpus("uihref")[9].input } } })),
        t(json!({ "kind": "domain", "name": "ui.input", "attributes": { "argus_recorder": "interaction",
                  "target": { "tag": "input", "role": "textbox", "selector": "#email", "name": short("uifield") },
                  "input": { "kind": "email", "length": "9-32", "value": joined("uivalue") } } })),
        t(json!({
            "event_id": error_id, "kind": "error", "name": short("ename"), "error_code": short("code").chars().take(100).collect::<String>(),
            "operation_id": operation, "trace_id": trace, "flags": flags,
            "device": { "model": joined("device"), "password": "zqdevicepassword" },
            "app": { "version": "1.2.0", "build": "20261113123456", "note": joined("app") },
            "attributes": { "note": joined("attr"), "nested": { "deep": { "text": joined("attrdeep") } }, "list": [joined("attrlist")],
                            "password": "zqattrpassword", "api_key": "zqattrapikey", "userPin": "zqattrpin" },
            "exception": { "handled": false, "values": [{
                "type": short("type").chars().take(200).collect::<String>(),
                "message": joined("msg"),
                "stack": { "format": "js", "raw": joined("raw"), "frames": [{
                    "function": short("fn"), "file": "app:///src/pay.ts?token=zqfilequerytoken", "line": 3, "column": 1,
                    "vars": { "password": "zqvarspassword", "note": joined("vars") }, "context_line": short("vars") }] } }],
                "component_stack": joined("cstack") },
            // Not part of wire-v1 (§3: unknown fields are ignored): what a beforeSend hook or another SDK adds.
            "user": { "email": corpus("extra")[3].input, "ip_address": corpus("extra")[21].input },
            "request": { "headers": { "authorization": corpus("hdr")[8].input, "cookie": "zqcookievalue" } },
            "extra": joined("extra"),
        })),
        t(json!({ "kind": "domain", "name": "checkout.failed", "operation_id": operation, "outcome": "error", "duration_ms": 900,
                  "attributes": { "operation_event": "result" } })),
        t(json!({ "kind": "crash",
                  "exception": { "values": [{ "type": "SIGABRT", "message": joined("crashmsg") }] },
                  "crash_context": { "context_revision": 1, "installation_id": Uuid::now_v7(), "collector_report_id": short("ccx"), "uncertain": false },
                  "report": { "format": "argus_android_uncaught", "version": "1", "payload": {
                      "thread": { "name": "main", "id": 2 }, "password": "zqreportpassword",
                      "exceptions": [{ "class": "com.example.PayException", "message": joined("crashreport"),
                                       "frames": [{ "class": "com.example.Pay", "method": "run", "file": "Pay.kt", "line": 4 }] }] } } })),
    ];
    let (pg_fp, redis_fp) = dep_fingerprints();
    let mut server = vec![
        json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "span", "name": "POST /api/pay", "trace_id": trace,
                "span_id": "00000000000b0001", "duration_ms": 800, "outcome": "error",
                "span": { "kind": "server", "status": "error", "note": short("spaninfo") },
                "attributes": { "http.route": "/api/pay", "note": joined("spanattr") } }),
        // A client that sends raw SQL where the shape belongs, and its bind parameters as attributes.
        json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "span", "name": "postgresql SELECT users", "trace_id": trace,
                "span_id": "00000000000b0002", "parent_span_id": "00000000000b0001", "duration_ms": 30, "outcome": "error", "error_code": "23505",
                "span": { "kind": "client", "status": "error" },
                "attributes": { "db.system": "postgresql", "db.operation": "SELECT", "db.tables": ["users"],
                                "db.statement_shape": value("depshape", Class::SqlLiteral), "db.statement_fingerprint": pg_fp,
                                "db.bind.1": value("depbind", Class::SqlBind), "db.params": [value("depbind", Class::SqlBind)] } }),
        // …and the whole Redis key where its pattern belongs.
        json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "span", "name": "redis GET", "trace_id": trace,
                "span_id": "00000000000b0003", "parent_span_id": "00000000000b0001", "duration_ms": 120, "outcome": "timeout",
                "span": { "kind": "client", "status": "error" },
                "attributes": { "db.system": "redis", "db.operation": "GET", "db.key_pattern": value("depkey", Class::RedisKey),
                                "db.statement_shape": format!("GET {}", value("depkey", Class::RedisKey)), "db.statement_fingerprint": redis_fp,
                                "error.type": "timeout" } }),
    ];
    // A tRPC call of an HTTP batch as @getargus/node/trpc reports it: its span, and the error in it
    // with the wrapped cause chain. The client error of that call names it (procedure_path).
    server.push(json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "span", "name": "trpc.offer.submit", "trace_id": trace,
                        "span_id": "00000000000b0004", "parent_span_id": "00000000000b0001", "duration_ms": 40, "subject_id": SUBJECT,
                        "span": { "kind": "internal", "status": "error" },
                        "attributes": { "procedure_path": "offer.submit", "procedure_type": "mutation", "batch_index": 1, "trpc_code": "INTERNAL_SERVER_ERROR", "note": joined("trpcattr") } }));
    server.push(json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "error", "name": "trpc.offer.submit", "trace_id": trace,
                        "span_id": "00000000000b0004", "parent_span_id": "00000000000b0001", "subject_id": SUBJECT, "error_code": "INTERNAL_SERVER_ERROR",
                        "attributes": { "procedure_path": "offer.submit", "procedure_type": "mutation", "batch_index": 1, "trpc_code": "INTERNAL_SERVER_ERROR", "expected": false },
                        "exception": { "handled": false, "mechanism": "trpc", "values": [
                            { "type": "TRPCError", "message": joined("trpcmsg") },
                            { "type": "DrizzleQueryError", "message": joined("trpccause") }] } }));
    // An expectation that will be unmet, with a key the app asked to see and a compared value.
    server.push(
        json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "health", "name": "argus.outcome", "subject_id": SUBJECT, "trace_id": trace,
                        "attributes": { "outcome": "scrub.outcome", "outcome_event": "expect", "key": bounded(short("outkey"), 256), "show_key": true,
                                        "within_ms": 1000, "values": { "note": bounded(short("outval"), 256) } } }),
    );
    web.push(json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "error", "session_id": session, "subject_id": SUBJECT, "trace_id": trace,
                     "span_id": "00000000000a0001", "attributes": { "procedure_path": "offer.submit", "note": joined("trpcclient") },
                     "exception": { "handled": true, "values": [{ "type": "TRPCClientError", "message": joined("trpcclient") }] } }));
    (web, server, error_id.to_string())
}

fn sha40(label: &str) -> String {
    let hex: String = label.bytes().map(|b| format!("{b:02x}")).collect();
    format!("{hex:0<40}")
}

// ---------------------------------------------------------------------------------------------
// Outputs
// ---------------------------------------------------------------------------------------------

async fn text_as(h: &Harness, key: &str, path: &str) -> (u16, String) {
    let res = h.http.get(h.url(path)).bearer_auth(key).send().await.unwrap();
    (res.status().as_u16(), res.text().await.unwrap())
}

async fn mcp_call(h: &Harness, key: &str, tool: &str, args: Value) -> String {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let res = h
        .http
        .post(h.url("/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "MCP {tool}");
    let v: Value = res.json().await.unwrap();
    v["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("MCP {tool}: {v}")).to_string()
}

/// Rows of every table as text, as the cluster superuser (RLS hides nothing).
async fn database_text(owner_url: &str) -> BTreeMap<String, String> {
    let mut conn = PgConnection::connect(owner_url).await.unwrap();
    let tables: Vec<String> = sqlx::query(
        "SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap()
    .iter()
    .map(|r| r.get(0))
    .collect();
    let mut out = BTreeMap::new();
    for t in tables {
        let rows: Vec<String> =
            sqlx::query(sqlx::AssertSqlSafe(format!("SELECT x::text FROM {t} x"))).fetch_all(&mut conn).await.unwrap().iter().map(|r| r.get(0)).collect();
        out.insert(format!("db:{t}"), rows.join("\n"));
    }
    out
}

const UNTRUSTED: &[&str] = &["untrusted", "Untrusted"];

#[tokio::test]
async fn the_corpus_never_reaches_an_output_that_promises_to_scrub_it() {
    let logs = logs();
    let (smtp_port, mails) = smtp_sink().await;
    let (hook_url, hooks) = webhook_receiver(200).await;
    let (dep_hook_url, dep_hooks) = webhook_receiver(200).await;
    let server_config = ServerConfig {
        ingest_rate_per_sec: 1e6,
        ingest_burst: 1e6,
        email_enabled: true,
        triage: Availability { provider_configured: true, prices: PriceTable::default() },
        ..Default::default()
    };
    let h = Harness::start_with_remote_mcp_config(server_config).await;
    // The model reads the bundle, an event and the timeline through its tools, then answers
    // quoting what it read (a model repeats captured text: the stored result must still be clean).
    let provider = FakeProvider::scripted(|req, n| {
        let refs = fake::citable_refs(req);
        let event = refs.iter().find(|r| r.starts_with("event:")).cloned().unwrap_or_default();
        Ok(if n == 0 {
            fake::tool_calls(&[("get_event", json!({ "event_id": event.trim_start_matches("event:") })), ("get_issue_impact", json!({}))])
        } else {
            let quoted = format!("{:?}", req.turns);
            let quote: String = quoted.chars().take(1500).collect();
            fake::answer(
                &json!({ "outcome": "hypotheses", "summary": format!("Model quotes: {quote}"),
                         "hypotheses": [{ "statement": format!("It fails as in {quote}"), "confidence": "low", "supporting_evidence": [event] }] })
                .to_string(),
            )
        })
    });
    let smtp = SmtpConfig::from_parts(Some("127.0.0.1"), Some(smtp_port), None, None, Some("Argus <alerts@example.com>"), Some("none"))
        .unwrap()
        .expect("smtp configured");
    let worker = Worker::new(
        h.db.clone(),
        h.blobs.clone(),
        WorkerConfig {
            owner: "scrub-worker".into(),
            concurrency: 4,
            allow_private_webhook_targets: true,
            release_eval_delay_secs: 0.0,
            triage_delay_secs: 0.0,
            causal_link_delay_secs: 0.0,
            triage: Some(TriageRuntime::new(provider.clone(), PriceTable::default())),
            smtp: Some(smtp),
            ..Default::default()
        },
    );
    let drain = || async { while worker.drain(200).await.expect("drain") != Default::default() {} };
    let admin = |path: &str, body: Value| {
        let req = if path.contains("settings") { h.http.put(h.url(path)) } else { h.http.post(h.url(path)) };
        req.bearer_auth(&h.a.admin_key).json(&body).send()
    };
    for (path, body) in [
        ("/api/v1/projects/app/settings/triage", json!({ "enabled": true, "monthly_budget_usd_cents": 500 })),
        ("/api/v1/projects/app/alert-rules", json!({ "name": "hook", "trigger": "new_issue", "webhook_url": hook_url, "min_level": "debug" })),
        (
            "/api/v1/projects/app/alert-rules",
            json!({ "name": "mail", "trigger": "new_issue", "channel": "email", "email_to": ["oncall@example.com"], "min_level": "debug" }),
        ),
        (
            "/api/v1/projects/app/alert-rules",
            json!({ "name": "deps", "trigger": "dependency", "webhook_url": dep_hook_url, "dep_error_rate": 0.1, "dep_min_calls": 1, "notify_recovery": true }),
        ),
    ] {
        let res = admin(path, body).await.unwrap();
        assert_eq!(res.status(), 200, "{path}: {}", res.text().await.unwrap());
    }

    let (session, operation) = (Uuid::now_v7(), Uuid::now_v7());
    let trace = format!("{:032x}", 0x5c2b_u128 << 64 | 0x77);
    let (web, server, error_id) = events(session, &trace, operation);
    // A React Native session (ADR 0042): its interactions as a client that does not follow the
    // SDK's rules sends them — the corpus in every target field, a typed value next to the input
    // shape — then an error of its own issue. Its recipe, Maestro flow and manifest carry none of it.
    let mobile_session = Uuid::now_v7();
    let m = |extra: Value| {
        let mut e = json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "session_id": mobile_session, "subject_id": SUBJECT });
        for (k, v) in extra.as_object().unwrap() {
            e[k] = v.clone();
        }
        e
    };
    let mobile = vec![
        m(json!({ "kind": "navigation", "name": "navigation", "attributes": { "to": "Offer", "initial": true } })),
        m(json!({ "kind": "domain", "name": "ui.click", "attributes": { "argus_recorder": "interaction",
                  "target": { "tag": "Pressable", "role": "button", "name": joined("rnname"), "test_id": joined("rntid"), "href": corpus("rnhref")[9].input } } })),
        m(json!({ "kind": "domain", "name": "ui.click", "attributes": { "argus_recorder": "interaction", "target": { "tag": short("rntag") } } })),
        m(json!({ "kind": "domain", "name": "ui.input", "attributes": { "argus_recorder": "interaction",
                  "target": { "tag": "TextInput", "role": "textbox", "name": short("rnfield"), "test_id": "offer-email" },
                  "input": { "kind": "email", "length": "9-32", "value": joined("rnvalue"), "text": joined("rntext") } } })),
        m(json!({ "kind": "domain", "name": "ui.key", "attributes": { "argus_recorder": "interaction", "key": "Enter",
                  "target": { "tag": "TextInput", "test_id": short("rnkeytid"), "placeholder": joined("rnplaceholder") } } })),
        m(json!({ "kind": "error", "exception": { "handled": false, "mechanism": "errorutils",
                  "values": [{ "type": "RnScrubError", "message": joined("rnmsg") }] } })),
    ];
    for (evs, defaults) in [
        (web, json!({ "release": "web@1.0.0", "environment": "production", "platform": "web" })),
        (server, json!({ "release": "api@1.0.0", "environment": "production", "platform": "node" })),
        (mobile, json!({ "release": "app@1.0.0+1", "environment": "production", "platform": "android" })),
    ] {
        let body = h.ingest(evs, defaults).await;
        let refused: Vec<&Value> = body["results"].as_array().unwrap().iter().filter(|r| r["status"] != "accepted").collect();
        assert!(refused.is_empty(), "{refused:?}");
    }
    // Commit data a build uploads for the release (identity `name`: an e-mail sent anyway is dropped).
    let commit_body = json!({ "schema_version": 1, "head_sha": sha40("c1"), "base_sha": null, "platform": "web", "environment": "production", "path_prefix": "",
        "identity": "name", "range": { "complete": false, "reason": "shallow" },
        "commits": [{ "sha": sha40("c1"), "parents": [sha40("c0")], "author": { "name": "Dev One", "email": "dev.one.zqauthor@example.com" },
                      "committed_at": "2026-11-13T10:00:00Z", "subject": short("commit"), "files": [{ "path": "src/pay.ts", "change": "modified", "hunks": [[1, 3, 1, 3]] }] }] });
    let res = h.http.post(h.url("/v1/releases/web@1.0.0/commits")).bearer_auth(&h.a.upload_key).json(&commit_body).send().await.unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    drain().await;
    drain().await;
    // The SDK's statistics of both hostile calls: every call failed, so the dependency rule fires.
    let (pg_fp, redis_fp) = dep_fingerprints();
    let mut b = vec![0; 16];
    b[5] = 30;
    let stats = json!({ "event_id": Uuid::now_v7(), "occurred_at": now_iso(), "kind": "health", "name": "argus.dependency.stats", "level": "info",
                        "attributes": { "interval_ms": 60000, "entries": [{ "f": pg_fp, "s": "postgresql", "n": 30, "e": 30, "b": b },
                                                                           { "f": redis_fp, "s": "redis", "n": 30, "e": 30, "b": b }] } });
    h.ingest(vec![stats], json!({ "release": "api@1.0.0", "environment": "production", "platform": "node" })).await;
    drain().await;
    sqlx::query("UPDATE jobs SET run_at = now() WHERE kind = 'evaluate_dependencies' AND state = 'queued'").execute(h.db.pool()).await.unwrap();
    drain().await;
    // The expectation's deadline passes: it is unmet and opens its issue (an output of its own).
    {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        let n =
            sqlx::query("UPDATE outcome_instances SET deadline_at = now() - interval '10 minutes' WHERE verdict = 'pending'").execute(&mut *tx).await.unwrap();
        assert_eq!(n.rows_affected(), 1, "the outcome signal must have been accepted and tracked");
        tx.commit().await.unwrap();
    }
    sqlx::query("UPDATE jobs SET run_at = now() WHERE kind = 'sweep_outcomes'").execute(h.db.pool()).await.unwrap();
    drain().await;
    drain().await;

    // ---- read everything back -------------------------------------------------------------------
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    let issues: Value = serde_json::from_str(&text_as(&h, &h.a.read_key, "/api/v1/projects/app/issues").await.1).unwrap();
    let issue_ids: Vec<String> = issues["data"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap().to_string()).collect();
    assert!(!issue_ids.is_empty());
    let issue = issue_ids.iter().find(|_| true).cloned().unwrap();
    let error_issue = {
        let ev: Value = serde_json::from_str(&text_as(&h, &h.a.read_key, &format!("/api/v1/projects/app/events/{error_id}")).await.1).unwrap();
        ev["data"]["issue_id"].as_str().map(str::to_string).unwrap_or(issue)
    };
    // A mute reason is free text a person typed (docs/adr/0041): the corpus in it is scrubbed
    // before it is stored, in the mute and in the history of the change.
    let res = h
        .http
        .put(h.url(&format!("/api/v1/projects/app/issues/{error_issue}/mute")))
        .bearer_auth(&h.a.admin_key)
        .json(&json!({ "until_regression": true, "reason": joined("mute") }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.text().await.unwrap());
    let p = "/api/v1/projects/app";
    let mut paths: Vec<String> = vec![
        format!("{p}/issues"),
        format!("{p}/sessions"),
        format!("{p}/sessions?subject_id={SUBJECT}"),
        format!("{p}/sessions/{session}/timeline"),
        format!("{p}/traces/{trace}"),
        format!("{p}/operations/{operation}"),
        format!("{p}/releases"),
        format!("{p}/releases/compare?base=web@1.0.0&target=web@1.0.0"),
        format!("{p}/releases/web@1.0.0/regressions"),
        format!("{p}/releases/web@1.0.0/commits"),
        format!("{p}/releases/web@1.0.0/flow-impact"),
        format!("{p}/health/sdk"),
        format!("{p}/stats/errors"),
        format!("{p}/stats/flood"),
        format!("{p}/flows"),
        format!("{p}/flows/checkout"),
        format!("{p}/outcomes"),
        format!("{p}/outcomes/scrub.outcome"),
        format!("{p}/fix-verifications"),
        format!("{p}/sessions/{session}/coverage"),
        format!("{p}/sessions/{session}/repro"),
        format!("{p}/sessions/{session}/repro?format=markdown"),
        format!("{p}/sessions/{mobile_session}/repro"),
        format!("{p}/sessions/{mobile_session}/repro?format=markdown"),
        format!("{p}/events/{error_id}/causal-graph"),
        format!("{p}/events/{error_id}/coverage"),
        format!("{p}/jobs/dead"),
        format!("{p}/jobs/metrics?minutes=60"),
        format!("{p}/alert-rules"),
        // The "Noise and budget" view: issue titles, the mute reason in its history (docs/adr/0041).
        format!("{p}/noise"),
        format!("{p}/noise?days=30"),
        format!("{p}/dependencies"),
        format!("{p}/dependencies?window=1h"),
        format!("{p}/dependencies?window=7d"),
        format!("{p}/dependencies/{pg_fp}"),
        format!("{p}/dependencies/{redis_fp}"),
        format!("{p}/dependencies/{pg_fp}?window=7d"),
    ];
    for id in &issue_ids {
        for suffix in [
            "",
            "/events",
            "/bundle",
            "/bundle?max_bytes=2000",
            "/bundle?max_bytes=8000",
            "/bundle?max_bytes=60000",
            "/handoff",
            "/handoff?format=markdown",
            "/repro",
            "/repro?format=markdown",
            "/repro/tests",
            "/repro/runs",
            "/coverage",
            "/causal-graph",
            "/dependencies",
            "/flags",
            "/impact",
            "/fix-verification",
            "/suspect-commits",
            "/triage",
            "/flow-impact",
            "/outcome",
            "/mute",
            "/sampling",
        ] {
            paths.push(format!("{p}/issues/{id}{suffix}"));
        }
    }
    let event_ids: Vec<String> = {
        let mut tx = h.db.tenant_tx(h.a.tenant_id).await.unwrap();
        sqlx::query("SELECT event_id::text FROM events").fetch_all(&mut *tx).await.unwrap().iter().map(|r| r.get(0)).collect()
    };
    for e in &event_ids {
        paths.push(format!("{p}/events/{e}"));
    }
    for path in &paths {
        let key = if path.ends_with("/jobs/dead") || path.contains("/jobs/metrics") { &h.a.admin_key } else { &h.a.read_key };
        let (status, body) = text_as(&h, key, path).await;
        assert!(status == 200 || status == 404, "GET {path}: {status} {body}");
        // The dependency outputs, also under their own name: what ADR 0016 §5 promises for them.
        if path.contains("/dependencies") {
            out.insert(format!("dep:{path}"), body.clone());
        } else if path.contains("/events/") && !path.contains("/causal-graph") && !path.contains("/coverage") {
            let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            out.insert(format!("dep:{path}#data.dependencies"), v["data"]["dependencies"].to_string());
        }
        out.insert(format!("api:{path}"), body);
    }
    // The React Native session's issue did get its Maestro flow: the corpus was checked against it.
    assert!(
        out.iter().any(|(k, v)| k.ends_with("/repro/tests") && v.contains("argus-repro-") && v.contains(".maestro.yaml") && v.contains("tapOn")),
        "no Maestro flow among the generated tests"
    );
    // MCP: every tool, read key bound to the project.
    let iss = error_issue.as_str();
    for (tool, args) in [
        ("search_issues", json!({})),
        ("get_issue", json!({ "issue_id": iss })),
        ("get_event", json!({ "event_id": error_id })),
        ("get_session_timeline", json!({ "session_id": session })),
        ("get_trace", json!({ "trace_id": trace })),
        ("compare_releases", json!({ "base": "web@1.0.0", "target": "web@1.0.0" })),
        ("get_release_regressions", json!({ "release": "web@1.0.0" })),
        ("get_issue_impact", json!({ "issue_id": iss })),
        ("get_fix_verification", json!({ "issue_id": iss })),
        ("get_artifact_status", json!({ "artifact_set_id": "none" })),
        ("get_investigation_bundle", json!({ "issue_id": iss })),
        ("get_investigation_bundle", json!({ "issue_id": iss, "max_bytes": 3000 })),
        ("get_issue_triage", json!({ "issue_id": iss })),
        ("get_causal_graph", json!({ "issue_id": iss })),
        ("get_issue_handoff", json!({ "issue_id": iss })),
        ("get_suspect_commits", json!({ "issue_id": iss })),
        ("get_dependency_context", json!({ "issue_id": iss })),
        ("get_coverage", json!({ "issue_id": iss })),
        ("get_repro_recipe", json!({ "issue_id": iss })),
        ("get_issue_flags", json!({ "issue_id": iss })),
        ("list_flows", json!({})),
        ("get_flow_impact", json!({ "issue_id": iss })),
        ("list_outcomes", json!({})),
        ("get_outcome", json!({ "name": "scrub.outcome" })),
    ] {
        out.insert(format!("mcp:{tool}:{args}"), mcp_call(&h, &h.a.read_key, tool, args).await);
    }
    let calls = provider.calls();
    assert!(calls.len() >= 2, "triage must have run with a tool round: {} calls", calls.len());
    out.insert("triage:prompts".into(), format!("{calls:?}"));
    out.insert("alert:webhook".into(), hooks.lock().await.iter().map(|(h, b)| format!("{h}\n{b}")).collect::<Vec<_>>().join("\n"));
    assert!(!out["alert:webhook"].is_empty(), "the webhook alert must have been delivered");
    out.insert("alert:email".into(), mails.lock().await.iter().map(|m| m.data.clone()).collect::<Vec<_>>().join("\n"));
    assert!(!out["alert:email"].is_empty(), "the e-mail alert must have been delivered");
    let dep_alerts = dep_hooks.lock().await.iter().map(|(h, b)| format!("{h}\n{b}")).collect::<Vec<_>>().join("\n");
    assert!(dep_alerts.contains("\"trigger\":\"dependency\""), "the dependency rule must have fired: {dep_alerts}");
    out.insert("dep:alert:webhook".into(), dep_alerts);
    // Not vacuous: the hostile calls are on the dependency outputs, with their shape and pattern withheld.
    let ctx: Value = serde_json::from_str(&out[&format!("dep:{p}/issues/{error_issue}/dependencies")]).unwrap();
    let calls: Vec<Value> = ["on_causal_path", "in_same_trace"].iter().flat_map(|k| ctx["data"][*k].as_array().cloned().unwrap_or_default()).collect();
    for fp in [&pg_fp, &redis_fp] {
        let c = calls.iter().find(|c| c["fingerprint"] == fp.as_str()).unwrap_or_else(|| panic!("{fp} not in the dependency context: {ctx:#}"));
        // Raw SQL: no shape. A whole key: the command only, no pattern.
        assert!(c["shape"].is_null() || c["shape"] == "GET", "{c}");
        assert!(c["target"] == "users" || c["target"].is_null(), "{c}");
    }
    let list: Value = serde_json::from_str(&out[&format!("dep:{p}/dependencies")]).unwrap();
    assert_eq!(list["data"]["dependencies"].as_array().map(Vec::len), Some(2), "{list:#}");
    out.extend(database_text(&h.owner_url).await);
    out.insert("logs".into(), String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string());

    // ---- judge --------------------------------------------------------------------------------
    let mut broken: Vec<String> = Vec::new();
    let mut measured: BTreeMap<(Class, Rules), BTreeMap<String, usize>> = BTreeMap::new();
    let mut by_position: BTreeMap<&str, std::collections::BTreeSet<String>> = BTreeMap::new();
    for pos in POSITIONS {
        for probe in corpus(pos.tag) {
            let promised_everywhere = match pos.rules {
                Rules::Full => probe.class.promised_full(),
                Rules::Code => probe.class.promised_code(),
                Rules::None | Rules::Dependency => false,
                // The name is one fixed value for every position: it cannot tell where it came from.
                Rules::Dropped => probe.class != Class::Name,
            };
            for (output, text) in &out {
                let promised = promised_everywhere || (pos.rules == Rules::Dependency && output.starts_with("dep:"));
                if text.contains(&probe.secret) {
                    if promised {
                        broken.push(format!("{:?} from `{}` ({:?} rules) leaks into {output}: {}", probe.class, pos.tag, pos.rules, probe.secret));
                    } else {
                        let kind = output.split(':').next().unwrap_or("").to_string();
                        *measured.entry((probe.class, pos.rules)).or_default().entry(kind.clone()).or_default() += 1;
                        if pos.rules == Rules::None {
                            by_position.entry(pos.tag).or_default().insert(kind);
                        }
                    }
                }
            }
        }
    }
    // Sensitive keys: the value never survives anywhere.
    for secret in ["dev.one.zqauthor@example.com", "zqattrpassword", "zqattrapikey", "zqattrpin", "zqdevicepassword", "zqreportpassword", "zqfilequerytoken"] {
        for (output, text) in &out {
            if text.contains(secret) {
                broken.push(format!("sensitive value {secret} leaks into {output}"));
            }
        }
    }
    eprintln!("=== not promised by wire-v1 §10, found on outputs (class, position rules) -> output kind: occurrences ===");
    for ((class, rules), outputs) in &measured {
        eprintln!("{class:?} / {rules:?}: {outputs:?}");
    }
    eprintln!("=== positions §10 does not scrub -> output kinds that carry what was put there ===");
    for (tag, kinds) in &by_position {
        eprintln!("{tag}: {kinds:?}");
    }
    let captured: Vec<String> = POSITIONS.iter().flat_map(|p| corpus(p.tag)).map(|p| p.secret).collect();
    broken.sort();
    broken.dedup();
    assert!(broken.is_empty(), "{} promised scrubs broken:\n{}", broken.len(), broken.join("\n"));

    // Identifier positions (§10 exception list) survive: the build number is not a card.
    let ev: Value = serde_json::from_str(&out[&format!("api:{p}/events/{error_id}")]).unwrap();
    assert_eq!(ev["data"]["raw"]["app"]["build"], "20261113123456", "{}", ev["data"]["raw"]["app"]);
    assert_eq!(ev["data"]["raw"]["subject_id"], SUBJECT);

    // Every model-facing output says the captured text is untrusted.
    for (output, text) in &out {
        let model_facing = output.starts_with("mcp:")
            || output.contains("/bundle")
            || output.contains("/handoff")
            || output.contains("/repro")
            || output.contains("/events/")
            || output.contains("/timeline")
            || output == "triage:prompts";
        let carries_captured_text = captured.iter().any(|c| text.contains(c.as_str()));
        if model_facing && carries_captured_text && !UNTRUSTED.iter().any(|u| text.contains(u)) {
            broken.push(format!("{output} carries captured text without an untrusted label"));
        }
    }
    assert!(broken.is_empty(), "{}", broken.join("\n"));
}

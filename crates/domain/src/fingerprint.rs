//! Deterministic, versioned issue fingerprinting (RFC §16, docs/adr/0005, docs/adr/0035).
//!
//! Order: normalize exception chain → drop platform noise → pick in-app frames →
//! error type + message template + frame signatures → SHA-256.
//! Embeddings are never part of issue identity.
//!
//! Two rule sets live side by side, chosen per project (`project_grouping_versions`):
//! * **v1**: with a stack, the identity is the type and the frame signatures; the message joins
//!   only when there is no type. Frozen: the hashes of existing issues depend on it
//!   (`tests::v1_hashes_are_frozen`).
//! * **v2**: with a stack, the event's error code and the template of the innermost cause's
//!   message join too, and, when the frames cannot tell failures apart (no named in-app frame:
//!   library code, anonymous handlers), the procedure / route the error happened in. Different
//!   failures thrown at the same place are different issues (docs/adr/0035).
//!
//! What feeds the hash is `Fingerprint::components` only. `title` and `culprit` are what is shown;
//! they never feed the hash, so cleaning a title (subject deletion) does not move an issue.
//!
//! The hash is SHA-256 over a constant salt and the components. The salt is NOT the version:
//! components are self-describing (`type:`, `msg:`, `frame:` …), so two rule sets that produce
//! the same components for an event mean the same identity, and the event stays in the same issue
//! across the version change. Only events whose v2 components differ get a new hash.

use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

use crate::derived::{Derived, DerivedFrame, FrameStatus};
use crate::wire::Event;

/// The grouping version a project without a recorded choice uses: every new installation and
/// every new project. Existing projects keep what they were grouped with until switched.
pub const GROUPING_VERSION: i32 = 2;
/// Versions `compute_version` implements.
pub const SUPPORTED_GROUPING_VERSIONS: &[i32] = &[1, 2];
const MAX_FRAMES_IN_SIGNATURE: usize = 8;
/// Hash salt, fixed since version 1 (see the module doc: it is not the version).
const HASH_SALT: &str = "v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub hash: String,
    pub grouping_version: i32,
    /// Human readable components, stored for audit/debugging of grouping decisions. The hash is
    /// computed from exactly these.
    pub components: Vec<String>,
    /// Display only: never part of the hash.
    pub title: String,
    /// Display only: never part of the hash.
    pub culprit: Option<String>,
    pub error_type: Option<String>,
}

/// Grouping inputs outside the exception chain.
#[derive(Debug, Default, Clone)]
pub struct Hints<'a> {
    pub error_code: Option<&'a str>,
    pub name: Option<&'a str>,
    pub route: Option<&'a str>,
    pub platform: Option<&'a str>,
    /// Application-chosen grouping key. When present (and not blank) it IS the issue identity:
    /// alarms that must stay one issue whatever their message says, or must stay apart although
    /// their stacks agree. Scoped by platform like every other fingerprint.
    pub custom: Option<&'a [String]>,
    /// The RPC procedure the error happened in (`attributes.procedure_path`, tRPC), when the
    /// router knows it. v2 only: it tells failures of anonymous handlers apart.
    pub procedure: Option<&'a str>,
}

impl<'a> Hints<'a> {
    /// What the event says about itself, as the worker groups it. `platform` is the stored
    /// column (the event's platform after batch defaults).
    pub fn of_event(event: &'a Event, platform: Option<&'a str>) -> Self {
        let attributes = event.attributes.as_ref();
        let text = |key: &str| attributes.and_then(|a| a.get(key)).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty());
        let route = attributes.and_then(|a| a.get("route").or_else(|| a.get("procedure"))).and_then(|v| v.as_str());
        // An unknown procedure is text the client chose (a typo, a scanner): not an identity.
        let procedure = text("procedure_path").filter(|_| text("procedure_type") != Some("unknown"));
        Hints { error_code: event.error_code.as_deref(), name: event.name.as_deref(), route, platform, custom: event.fingerprint.as_deref(), procedure }
    }
}

static RE_UUID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b").unwrap());
static RE_HEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b0x[0-9a-fA-F]+\b|\b[0-9a-fA-F]{16,}\b").unwrap());
static RE_URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"https?://[^\s"'<>)]+"#).unwrap());
static RE_QUOTED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""[^"]{0,200}"|'[^']{0,200}'|`[^`]{0,200}`"#).unwrap());
// Long numbers are almost always ids/amounts/timestamps. Short ones (HTTP 404, "index 3")
// frequently distinguish different errors, so they are kept.
static RE_LONG_NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d{5,}(?:[.,]\d+)?").unwrap());
static RE_DECIMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d+[.,]\d+").unwrap());
static RE_WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static RE_SCRUB_TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(?:email|jwt|card|phone|tckn|redacted)\]|:id\b").unwrap());
// v2 stack template: the first pass's placeholders, then any token with a digit in it is one
// value (`ORD-77A`, `3f2a9c1e`, `#3`, `30000ms`, `12.5s`, `10.0.3.17:5432`).
static RE_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<(?:url|uuid|hex|pii|str|num)>").unwrap());
static RE_VALUE_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z0-9_\-./:#]*[0-9][A-Za-z0-9_\-./:#]*").unwrap());

/// Message → template. Dynamic values are replaced by placeholders; structure is kept.
/// v1's template (and v2's for errors without a stack).
pub fn normalize_message(msg: &str) -> String {
    let first_line = msg.lines().next().unwrap_or("");
    let s = RE_URL.replace_all(first_line, "<url>");
    let s = RE_UUID.replace_all(&s, "<uuid>");
    let s = RE_HEX.replace_all(&s, "<hex>");
    let s = RE_SCRUB_TAG.replace_all(&s, "<pii>");
    let s = RE_QUOTED.replace_all(&s, "<str>");
    let s = RE_DECIMAL.replace_all(&s, "<num>");
    let s = RE_LONG_NUM.replace_all(&s, "<num>");
    let s = RE_WS.replace_all(s.trim(), " ");
    s.chars().take(300).collect()
}

/// v2 template of a message that has frames: [`normalize_message`], then every value — what the
/// first pass replaced, and any token with a digit in it — becomes one `<v>`, whatever its kind.
/// The frames already say where the error was thrown; the message only has to say which failure
/// it was, so a counter, an id in any format, a duration with its unit or an address must not make
/// an issue per value or per kind of value. Cost (measured, docs/adr/0035): `answered 404` and
/// `answered 503` from the same frames stay one issue, as they were in v1.
pub fn stack_message_template(msg: &str) -> String {
    let s = normalize_message(msg);
    // A placeholder becomes a digit first, so that `ORD-<num>` and `<num>ms` are one token.
    let s = RE_PLACEHOLDER.replace_all(&s, "0");
    RE_VALUE_TOKEN.replace_all(&s, "<v>").into_owned()
}

/// JavaScript engine errors: the engine words the message, and the wording differs between V8,
/// JavaScriptCore, SpiderMonkey and Hermes for the same bug (`Cannot read properties of
/// undefined (reading 'x')` / `undefined is not an object (evaluating 'a.x')`). Their message
/// would split one bug per browser, so v2 leaves it out; the type and the frames identify them.
fn engine_worded(ty: Option<&str>) -> bool {
    matches!(ty, Some("TypeError" | "ReferenceError" | "RangeError" | "SyntaxError" | "URIError" | "EvalError" | "InternalError"))
}

static RE_CHUNK_HASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[-.][0-9a-f]{8,}(?:\.[a-z]+)?$|\.[0-9a-f]{8,}\.").unwrap());

fn file_tail(file: &str) -> String {
    // Keep the last two path segments: enough to be specific, stable across checkout roots.
    let clean = file.split(['?', '#']).next().unwrap_or(file);
    let clean = clean.trim_start_matches("webpack://").trim_start_matches("app:///");
    let parts: Vec<&str> = clean.rsplit('/').filter(|s| !s.is_empty() && *s != ".").take(2).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

fn normalize_function(f: &str) -> String {
    let f = f.trim();
    // Anonymous closures get compiler-assigned names that churn between builds.
    let f = f.trim_start_matches("async ").trim_start_matches("new ");
    let f = f.strip_prefix("Object.").unwrap_or(f);
    let lowered = f.to_ascii_lowercase();
    if f.is_empty() || lowered == "<anonymous>" || lowered == "anonymous" || lowered == "?" {
        return "<anon>".into();
    }
    // Kotlin/Java lambda + Swift closure counters.
    static RE_LAMBDA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\d+|lambda\$(\w+)\$\d+|closure #\d+").unwrap());
    RE_LAMBDA.replace_all(f, "$$n").into_owned()
}

/// A frame that names the code it ran: an in-app frame with a function name that is not an
/// anonymous one (`<anonymous>`, `Server.<anonymous>`, `?anon_0_x` from Hermes).
fn names_its_code(frame: &DerivedFrame) -> bool {
    frame.in_app && frame.function.as_deref().map(normalize_function).is_some_and(|f| f != "<anon>" && !f.ends_with("<anonymous>") && !f.starts_with("?anon_"))
}

// v2: a bundle file named only by a content hash (`.expo-internal/bd742e32…`, one per OTA update).
static RE_HASH_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(^|/)[0-9a-f]{16,}$").unwrap());

fn frame_signature(frame: &DerivedFrame, symbolicated: bool, version: i32) -> Option<String> {
    let func = frame.function.as_deref().map(normalize_function);
    if symbolicated {
        // Line numbers are deliberately excluded: unrelated edits above shift them.
        let module = frame.module.clone().or_else(|| frame.file.as_deref().map(file_tail));
        match (module, func) {
            (Some(m), Some(f)) => Some(format!("{m}#{f}")),
            (Some(m), None) => Some(m),
            (None, Some(f)) => Some(f),
            (None, None) => None,
        }
    } else {
        // Unsymbolicated: minified names and hashed chunk names are unstable across builds, so
        // the provisional signature is intentionally coarse (file without hash + function).
        let file = frame.file.as_deref().map(file_tail).map(|f| RE_CHUNK_HASH.replace(&f, ".").into_owned());
        // Every OTA update of a React Native app has its own bundle file name: one bug in two
        // updates is two provisional issues in v1 (measured in the replay); v2 names it `<bundle>`.
        let file = file.map(|f| if version >= 2 { RE_HASH_NAME.replace(&f, "$1<bundle>").into_owned() } else { f });
        match (file, func, &frame.raw.instruction_addr) {
            (Some(file), Some(f), _) => Some(format!("{file}#{f}")),
            (Some(file), None, _) => Some(file),
            (None, Some(f), _) => Some(f),
            // A bare address differs per build/ASLR slide and must not define an issue.
            (None, None, _) => None,
        }
    }
}

fn hash(components: &[String]) -> String {
    let mut h = Sha256::new();
    h.update(format!("{HASH_SALT}\n"));
    for c in components {
        h.update(c.as_bytes());
        h.update(b"\n");
    }
    hex::encode(&h.finalize()[..16])
}

fn title_of(ty: Option<&str>, msg: Option<&str>) -> String {
    let msg = msg.and_then(|m| m.lines().next()).unwrap_or("").trim();
    // `captureMessage` events carry the pseudo type "Message": the text itself is the title.
    let ty = ty.filter(|t| *t != "Message" || msg.is_empty());
    let t = match (ty, msg.is_empty()) {
        (Some(t), false) => format!("{t}: {msg}"),
        (Some(t), true) => t.to_string(),
        (None, false) => msg.to_string(),
        (None, true) => "Unknown error".to_string(),
    };
    t.chars().take(200).collect()
}

/// The fingerprint under the version new projects use ([`GROUPING_VERSION`]).
pub fn compute(derived: &Derived, hints: &Hints<'_>) -> (Fingerprint, bool) {
    compute_version(derived, hints, GROUPING_VERSION)
}

/// Computes the fingerprint for a processed error under one grouping version. Returns the
/// fingerprint and whether it is provisional (built from unsymbolicated frames). A version this
/// build does not know is grouped with the newest one it knows.
pub fn compute_version(derived: &Derived, hints: &Hints<'_>, version: i32) -> (Fingerprint, bool) {
    let version = if SUPPORTED_GROUPING_VERSIONS.contains(&version) { version } else { GROUPING_VERSION };
    // The innermost cause is where the failure started; wrappers are context. Prefer the deepest
    // exception that has an in-app frame, else the deepest with any frames, else values[0].
    let pick = derived
        .exceptions
        .iter()
        .rev()
        .find(|e| e.frames.iter().any(|f| f.in_app))
        .or_else(|| derived.exceptions.iter().rev().find(|e| !e.frames.is_empty()))
        .or_else(|| derived.exceptions.first());

    let outer = derived.exceptions.first();
    let error_type = pick.and_then(|e| e.ty.clone()).or_else(|| derived.crash.as_ref().and_then(|c| c.signal.clone()));
    let title = title_of(outer.and_then(|e| e.ty.as_deref()).or(error_type.as_deref()), outer.and_then(|e| e.message.as_deref()));

    let custom: Vec<&str> = hints.custom.unwrap_or(&[]).iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect();
    if !custom.is_empty() {
        // The same in every version: the application's key is the identity.
        let mut components: Vec<String> = custom.iter().map(|p| format!("custom:{p}")).collect();
        if let Some(p) = hints.platform {
            components.push(format!("platform:{p}"));
        }
        let culprit = Some(custom.join(" · "));
        // Chosen by the application, so never provisional: artifacts arriving later do not move it.
        return (Fingerprint { hash: hash(&components), grouping_version: version, components, title, culprit, error_type }, false);
    }

    let mut components = Vec::new();
    components.push(format!("type:{}", error_type.as_deref().unwrap_or("-")));

    let frames: Vec<&DerivedFrame> = pick.map(|e| e.frames.iter().collect()).unwrap_or_default();
    let in_app: Vec<&DerivedFrame> = frames.iter().copied().filter(|f| f.in_app).collect();
    let chosen = if in_app.is_empty() { frames } else { in_app };

    let all_symbolicated = !chosen.is_empty() && chosen.iter().all(|f| matches!(f.status, FrameStatus::Symbolicated | FrameStatus::NotApplicable));
    let mut culprit = None;
    let mut sigs = Vec::new();
    let mut discriminating = false;
    for frame in chosen.iter().take(MAX_FRAMES_IN_SIGNATURE) {
        let symbolicated = matches!(frame.status, FrameStatus::Symbolicated | FrameStatus::NotApplicable);
        if let Some(sig) = frame_signature(frame, symbolicated, version) {
            if culprit.is_none() {
                culprit = Some(sig.clone());
            }
            discriminating |= names_its_code(frame);
            sigs.push(sig);
        }
    }

    let provisional;
    if sigs.is_empty() {
        // Stackless: error code + route/operation name carry the identity, then the template.
        // The same in both versions.
        provisional = derived.status.is_provisional() && !derived.exceptions.is_empty();
        if let Some(code) = hints.error_code {
            components.push(format!("code:{code}"));
        }
        if let Some(route) = hints.route {
            components.push(format!("route:{route}"));
        }
        if let Some(name) = hints.name {
            components.push(format!("name:{name}"));
        }
        if let Some(msg) = pick.and_then(|e| e.message.as_deref()) {
            components.push(format!("msg:{}", normalize_message(msg)));
        }
        if let Some(c) = &derived.crash
            && let Some(r) = &c.exit_reason
        {
            components.push(format!("exit:{r}"));
        }
    } else {
        provisional = !all_symbolicated;
        if provisional {
            components.push("provisional".into());
        }
        if version == 1 {
            // With a stack, the message only contributes when there is no usable type: messages
            // carry far more dynamic data than frames do.
            if error_type.is_none()
                && let Some(msg) = pick.and_then(|e| e.message.as_deref())
            {
                components.push(format!("msg:{}", normalize_message(msg)));
            }
        } else {
            // v2: the frames say where; the error code and the message say which failure.
            if let Some(code) = hints.error_code.map(str::trim).filter(|c| !c.is_empty()) {
                components.push(format!("code:{code}"));
            }
            // The innermost cause that has text and words it itself: where the failure started
            // (a driver's own error under the ORM and tRPC wrappers that copy its text, maybe with
            // values added). Engine-worded JavaScript errors are skipped (`engine_worded`).
            // A wrapper that only copied an engine's text (tRPC's `TRPCError` around a
            // `TypeError`) is engine-worded too.
            let engine: Vec<&str> = derived.exceptions.iter().filter(|e| engine_worded(e.ty.as_deref())).filter_map(|e| e.message.as_deref()).collect();
            let msg = derived
                .exceptions
                .iter()
                .rev()
                .filter(|e| !engine_worded(e.ty.as_deref()))
                .filter_map(|e| e.message.as_deref().filter(|m| !m.trim().is_empty()))
                .find(|m| !engine.contains(m));
            if let Some(msg) = msg.map(stack_message_template).filter(|m| !m.is_empty()) {
                components.push(format!("msg:{msg}"));
            }
            if !discriminating {
                // No frame names the code (library frames, anonymous handlers): one handler's
                // failure must not merge with another's just because neither has a name.
                if let Some(p) = hints.procedure {
                    components.push(format!("procedure:{p}"));
                } else if let Some(route) = hints.route.map(str::trim).filter(|r| !r.is_empty()) {
                    components.push(format!("route:{route}"));
                }
            }
        }
        components.extend(sigs.into_iter().map(|s| format!("frame:{s}")));
    }
    if let Some(p) = hints.platform {
        // Same code on two platforms goes through different runtimes; keep issues apart.
        components.push(format!("platform:{p}"));
    }

    let fp = Fingerprint { hash: hash(&components), grouping_version: version, components, title, culprit, error_type };
    (fp, provisional)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derived::{DerivedException, SymbolicationStatus};
    use crate::wire::Frame;

    fn frame(function: &str, file: &str, line: u32, in_app: bool, status: FrameStatus) -> DerivedFrame {
        DerivedFrame {
            function: Some(function.into()),
            module: None,
            file: Some(file.into()),
            line: Some(line),
            column: None,
            in_app,
            status,
            inlined: false,
            artifact: None,
            context: None,
            raw: Frame::default(),
        }
    }

    fn derived(ty: &str, msg: &str, frames: Vec<DerivedFrame>, status: SymbolicationStatus) -> Derived {
        Derived {
            derived_version: 1,
            processor_version: 1,
            status,
            detail: None,
            exceptions: vec![DerivedException { ty: Some(ty.into()), message: Some(msg.into()), frames }],
            artifacts: vec![],
            crash: None,
            waiting_on: vec![],
        }
    }

    #[test]
    fn message_templates() {
        assert_eq!(
            normalize_message("Offer 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f for user 'ali' exceeded 1250.50 TL"),
            "Offer <uuid> for user <str> exceeded <num> TL"
        );
        // Short numbers stay: HTTP 404 and HTTP 500 are different problems.
        assert_ne!(normalize_message("Request failed with status 404"), normalize_message("Request failed with status 500"));
        assert_eq!(normalize_message("timeout after 30000ms\n  at x"), normalize_message("timeout after 45000ms"));
    }

    #[test]
    fn line_shift_does_not_split() {
        let s = FrameStatus::Symbolicated;
        let a = derived("TypeError", "x is undefined", vec![frame("submitOffer", "src/offer/submit.ts", 42, true, s)], SymbolicationStatus::Symbolicated);
        let b =
            derived("TypeError", "y is undefined", vec![frame("submitOffer", "/build/src/offer/submit.ts", 57, true, s)], SymbolicationStatus::Symbolicated);
        let (fa, pa) = compute(&a, &Hints::default());
        let (fb, _) = compute(&b, &Hints::default());
        assert_eq!(fa.hash, fb.hash);
        assert!(!pa);
        assert_eq!(fa.culprit.as_deref(), Some("offer/submit.ts#submitOffer"));
    }

    #[test]
    fn different_function_splits() {
        let s = FrameStatus::Symbolicated;
        let a = derived("TypeError", "m", vec![frame("submitOffer", "src/offer/submit.ts", 1, true, s)], SymbolicationStatus::Symbolicated);
        let b = derived("TypeError", "m", vec![frame("cancelOffer", "src/offer/submit.ts", 1, true, s)], SymbolicationStatus::Symbolicated);
        assert_ne!(compute(&a, &Hints::default()).0.hash, compute(&b, &Hints::default()).0.hash);
    }

    #[test]
    fn provisional_differs_from_symbolicated() {
        let raw = derived(
            "TypeError",
            "m",
            vec![frame("a", "https://x/_next/static/chunks/app-0123456789abcdef.js", 1, true, FrameStatus::MissingArtifact)],
            SymbolicationStatus::MissingArtifact,
        );
        let (fp, provisional) = compute(&raw, &Hints::default());
        assert!(provisional);
        assert!(fp.components.contains(&"provisional".to_string()));
        // Chunk hash churn between builds must not split the provisional issue.
        let raw2 = derived(
            "TypeError",
            "m",
            vec![frame("a", "https://x/_next/static/chunks/app-fedcba9876543210.js", 1, true, FrameStatus::MissingArtifact)],
            SymbolicationStatus::MissingArtifact,
        );
        assert_eq!(fp.hash, compute(&raw2, &Hints::default()).0.hash);
    }

    #[test]
    fn stackless_uses_code_and_route() {
        let d = derived("TRPCClientError", "Offer limit reached for 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", vec![], SymbolicationStatus::NotApplicable);
        let h1 = Hints { error_code: Some("OFFER_LIMIT"), route: Some("offer.submit"), ..Default::default() };
        let h2 = Hints { error_code: Some("FORBIDDEN"), route: Some("offer.submit"), ..Default::default() };
        let (f1, p) = compute(&d, &h1);
        assert!(!p);
        assert_ne!(f1.hash, compute(&d, &h2).0.hash);
    }

    #[test]
    fn message_events_are_titled_by_their_text() {
        let d = derived("Message", "kart mutabakat farki", vec![], SymbolicationStatus::NotApplicable);
        assert_eq!(compute(&d, &Hints::default()).0.title, "kart mutabakat farki");
    }

    #[test]
    fn custom_fingerprint_is_the_identity() {
        let s = FrameStatus::Symbolicated;
        let a = derived("Error", "amount mismatch 1250 vs 1300", vec![frame("check", "src/pay.ts", 1, true, s)], SymbolicationStatus::Symbolicated);
        let b = derived("TypeError", "something else entirely", vec![frame("other", "src/x.ts", 9, true, s)], SymbolicationStatus::MissingArtifact);
        let key = vec!["teklif-odeme-degismez".to_string(), "tutar".to_string()];
        let h = Hints { custom: Some(&key), ..Default::default() };
        let (fa, pa) = compute(&a, &h);
        let (fb, pb) = compute(&b, &h);
        assert_eq!(fa.hash, fb.hash, "same custom key → same issue whatever the stack or message");
        assert!(!pa && !pb, "never provisional");
        let other = vec!["kart-mutabakat".to_string()];
        assert_ne!(fa.hash, compute(&a, &Hints { custom: Some(&other), ..Default::default() }).0.hash);
        // Blank parts do not count: an empty override falls back to computed grouping.
        let blank = vec!["  ".to_string()];
        assert_eq!(compute(&a, &Hints { custom: Some(&blank), ..Default::default() }).0.hash, compute(&a, &Hints::default()).0.hash);
    }

    #[test]
    fn in_app_frames_win_over_library_frames() {
        let s = FrameStatus::Symbolicated;
        let a = derived(
            "Error",
            "m",
            vec![frame("invariant", "node_modules/react/index.js", 1, false, s), frame("Screen", "src/Screen.tsx", 9, true, s)],
            SymbolicationStatus::Symbolicated,
        );
        let b = derived(
            "Error",
            "m",
            vec![frame("warn", "node_modules/other/index.js", 1, false, s), frame("Screen", "src/Screen.tsx", 9, true, s)],
            SymbolicationStatus::Symbolicated,
        );
        assert_eq!(compute(&a, &Hints::default()).0.hash, compute(&b, &Hints::default()).0.hash);
    }

    fn v1(d: &Derived, h: &Hints<'_>) -> Fingerprint {
        compute_version(d, h, 1).0
    }

    fn v2(d: &Derived, h: &Hints<'_>) -> Fingerprint {
        compute_version(d, h, 2).0
    }

    fn untyped(msg: &str, frames: Vec<DerivedFrame>) -> Derived {
        let mut d = derived("x", msg, frames, SymbolicationStatus::Symbolicated);
        d.exceptions[0].ty = None;
        d
    }

    /// Existing issues are found by these hashes: version 1 must give them forever. Values
    /// computed by the version 1 code before version 2 was added (commit beee533).
    #[test]
    fn v1_hashes_are_frozen() {
        let s = FrameStatus::Symbolicated;
        let at = || vec![frame("submitOffer", "src/offer/submit.ts", 42, true, s)];
        let key = vec!["teklif-odeme-degismez".to_string(), "tutar".to_string()];
        let node = Hints { platform: Some("node"), error_code: Some("X"), name: Some("trpc.a"), procedure: Some("a"), ..Default::default() };
        let stackless_hints =
            Hints { error_code: Some("OFFER_LIMIT"), route: Some("offer.submit"), name: Some("n"), platform: Some("web"), ..Default::default() };
        let raw = vec![frame("a", "https://x/_next/static/chunks/app-0123456789abcdef.js", 1, true, FrameStatus::MissingArtifact)];
        let cases: Vec<(Derived, Hints, &str)> = vec![
            (derived("TypeError", "x is undefined", at(), SymbolicationStatus::Symbolicated), Hints::default(), "4132860b46d3afa1b19a609541c4275c"),
            (derived("TypeError", "x is undefined", at(), SymbolicationStatus::Symbolicated), node, "ef0ec191a47a21b81f291fb7dfb460fc"),
            (derived("TypeError", "m", raw, SymbolicationStatus::MissingArtifact), Hints::default(), "04a017077fd310211bbc4e59b824a4db"),
            (untyped("Offer 17 not found", at()), Hints::default(), "945b3149e363a9c322d9e90a8c77c1fe"),
            (
                derived("TRPCClientError", "Offer limit reached for 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", vec![], SymbolicationStatus::NotApplicable),
                stackless_hints,
                "6d29c35bb8f19d7261056770e399193c",
            ),
            (
                derived("Error", "amount", at(), SymbolicationStatus::Symbolicated),
                Hints { custom: Some(&key), ..Default::default() },
                "8289db477c014d67894b4ee096e8c118",
            ),
            (
                derived("Error", "amount", at(), SymbolicationStatus::Symbolicated),
                Hints { custom: Some(&key), platform: Some("node"), ..Default::default() },
                "d04e317f08636bdbe3a1d14e3a2c1c8d",
            ),
        ];
        for (d, h, expected) in &cases {
            let f = v1(d, h);
            assert_eq!(f.hash, *expected, "{:?}", f.components);
            assert_eq!(f.grouping_version, 1);
        }
    }

    /// Where v2 adds nothing (stackless errors, custom keys, engine errors without a code),
    /// its components and so its hash are v1's: the event stays in its issue across the switch.
    #[test]
    fn v2_keeps_the_v1_hash_where_it_adds_nothing() {
        let s = FrameStatus::Symbolicated;
        let key = vec!["k".to_string()];
        let same = [
            (
                derived(
                    "TypeError",
                    "Cannot read properties of undefined (reading 'x')",
                    vec![frame("f", "src/a.ts", 1, true, s)],
                    SymbolicationStatus::Symbolicated,
                ),
                Hints::default(),
            ),
            (
                derived("Error", "whatever", vec![frame("f", "src/a.ts", 1, true, s)], SymbolicationStatus::Symbolicated),
                Hints { custom: Some(&key), ..Default::default() },
            ),
            (
                derived("TRPCClientError", "Offer 17", vec![], SymbolicationStatus::NotApplicable),
                Hints { error_code: Some("E"), route: Some("r"), ..Default::default() },
            ),
        ];
        for (d, h) in &same {
            let (a, b) = (v1(d, h), v2(d, h));
            assert_eq!(a.hash, b.hash, "{:?} / {:?}", a.components, b.components);
            assert_eq!(b.grouping_version, 2);
        }
        let differs = derived("Error", "Offer limit reached", vec![frame("f", "src/a.ts", 1, true, s)], SymbolicationStatus::Symbolicated);
        assert_ne!(v1(&differs, &Hints::default()).hash, v2(&differs, &Hints::default()).hash);
    }

    #[test]
    fn v2_stack_message_template() {
        let t = stack_message_template;
        assert_eq!(t("flaky upstream (attempt 1)"), t("flaky upstream (attempt 3)"));
        assert_eq!(t("connect ECONNREFUSED 10.0.3.17:5432"), "connect ECONNREFUSED <v>");
        assert_eq!(t("Order ORD-77A not found"), t("Order ORD-9 not found"));
        assert_eq!(t("order 3f2a9c1e not found"), t("order 0b77aa10 not found"));
        assert_eq!(t("fs offline error #1"), t("fs offline error #5"));
        assert_eq!(t("listing 2 has 0 left"), "listing <v> has <v> left");
        // One id, four formats; one duration, three units.
        let ids = ["Order 8812 not found", "Order ORD-77A not found", "Order \"o_1\" not found", "Order 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f not found"];
        assert!(ids.iter().all(|m| t(m) == "Order <v> not found"), "{:?}", ids.map(t));
        assert_eq!(t("timeout after 30000ms"), t("timeout after 12.5s"));
        assert_eq!(t("timeout after 30000ms"), t("timeout after 4500ms"));
        assert_eq!(t(r#"duplicate key value violates unique constraint "a_key""#), t(r#"duplicate key value violates unique constraint "b_key""#));
        // What it cannot know: an unquoted word without digits is text (a name stays a split).
        assert_ne!(t("User ali not found"), t("User veli not found"));
        assert_ne!(t("canceling statement due to statement timeout"), t("terminating connection due to administrator command"));
        // Only the first line: stacks and JSON dumps below it are not the message.
        assert_eq!(t("Invalid input\nemail: invalid_format"), "Invalid input");
    }

    /// A tRPC error wrapping a driver error, as `@getargus/node` sends it (shape of the recorded
    /// batches in fixtures/grouping/backend-capture.json): values[0] the `TRPCError` copying the
    /// driver's text, values[1] the driver's error (pg names it `error`); the only in-app frame is
    /// the anonymous handler.
    fn trpc_wrapping_driver_error(wrapper_msg: &str, driver_type: &str, driver_msg: &str, procedure: &str) -> (Derived, String) {
        let s = FrameStatus::Symbolicated;
        let frames = || {
            vec![
                frame("", "/app/node_modules/pg/lib/client.js", 694, false, s),
                frame("", "file:///app/scripts/fullstack-matrix/backend.mjs", 156, true, s),
                frame("callRecursive", "/app/node_modules/@trpc/server/dist/initTRPC.cjs", 329, false, s),
            ]
        };
        let mut d = derived("TRPCError", wrapper_msg, frames(), SymbolicationStatus::Symbolicated);
        d.exceptions.push(DerivedException { ty: Some(driver_type.into()), message: Some(driver_msg.into()), frames: frames() });
        (d, procedure.to_string())
    }

    fn trpc_hints(procedure: &str) -> Hints<'_> {
        Hints { error_code: Some("INTERNAL_SERVER_ERROR"), name: None, route: None, platform: Some("node"), custom: None, procedure: Some(procedure) }
    }

    /// Motivating case 1 (full-stack matrix, `grouping`): a statement timeout (57014), a unique
    /// violation (23505) and a lost connection (57P01) shared one issue.
    #[test]
    fn three_postgres_failures_are_three_issues_in_v2_and_were_one_in_v1() {
        let timeout = "canceling statement due to statement timeout";
        let unique = r#"duplicate key value violates unique constraint "fs_accounts_email_key""#;
        let lost = "terminating connection due to administrator command";
        let cases = [
            trpc_wrapping_driver_error(timeout, "error", timeout, "db.x"),
            trpc_wrapping_driver_error(unique, "error", unique, "db.x"),
            trpc_wrapping_driver_error(lost, "error", lost, "db.x"),
        ];
        let one: Vec<Fingerprint> = cases.iter().map(|(d, p)| v1(d, &trpc_hints(p))).collect();
        assert!(one.iter().all(|f| f.hash == one[0].hash), "v1 merged them (the finding)");
        let two: Vec<Fingerprint> = cases.iter().map(|(d, p)| v2(d, &trpc_hints(p))).collect();
        assert_ne!(two[0].hash, two[1].hash);
        assert_ne!(two[0].hash, two[2].hash);
        assert_ne!(two[1].hash, two[2].hash);
        assert!(two[0].components.contains(&format!("msg:{timeout}")));
        assert!(two[0].components.contains(&"code:INTERNAL_SERVER_ERROR".to_string()));
        // Same place: the culprit (display) is the same.
        assert_eq!(two[0].culprit, two[1].culprit);
    }

    /// Anonymous handlers of different procedures: the frames cannot tell them apart, the
    /// procedure does (`flaky.ping` and `cache.read` shared one issue).
    #[test]
    fn anonymous_handlers_of_two_procedures_are_two_issues() {
        let (a, _) = trpc_wrapping_driver_error("boom", "Error", "boom", "");
        assert_eq!(v1(&a, &trpc_hints("flaky.ping")).hash, v1(&a, &trpc_hints("cache.read")).hash);
        assert_ne!(v2(&a, &trpc_hints("flaky.ping")).hash, v2(&a, &trpc_hints("cache.read")).hash);
        // A named in-app frame identifies the code: the procedure does not join (a shared helper
        // failing under ten procedures is one bug).
        let s = FrameStatus::Symbolicated;
        let named = derived("Error", "boom", vec![frame("requireUser", "src/auth.ts", 3, true, s)], SymbolicationStatus::Symbolicated);
        assert_eq!(v2(&named, &trpc_hints("a.b")).hash, v2(&named, &trpc_hints("c.d")).hash);
    }

    #[test]
    fn the_same_failure_with_different_data_is_one_issue() {
        // The wrapper copied a message with values (an ORM's statement and parameters); the
        // driver's own error, the innermost cause, is the same failure.
        let (a, p) = trpc_wrapping_driver_error(
            "Failed query: select * from offers where id = 'a1' params: 17,ali",
            "error",
            "canceling statement due to statement timeout",
            "db.x",
        );
        let (b, _) = trpc_wrapping_driver_error(
            "Failed query: select * from offers where id = 'b2' params: 93104,veli",
            "error",
            "canceling statement due to statement timeout",
            "db.x",
        );
        assert_eq!(v2(&a, &trpc_hints(&p)).hash, v2(&b, &trpc_hints(&p)).hash);
        let pairs = [
            (r#"invalid input syntax for type uuid: "abc""#, r#"invalid input syntax for type uuid: "?""#),
            ("connect ECONNREFUSED 10.0.3.17:5432", "connect ECONNREFUSED 10.0.3.18:6432"),
            ("Offer 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f not found", "Offer 0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e60 not found"),
            ("Offer 17 not found", "Offer 9312 not found"),
            ("Offer 1250000 exceeds limit 3.5", "Offer 990000 exceeds limit 12.75"),
            ("flaky upstream (attempt 1)", "flaky upstream (attempt 2)"),
        ];
        for (x, y) in pairs {
            let (dx, p) = trpc_wrapping_driver_error(x, "error", x, "db.x");
            let (dy, _) = trpc_wrapping_driver_error(y, "error", y, "db.x");
            assert_eq!(v2(&dx, &trpc_hints(&p)).hash, v2(&dy, &trpc_hints(&p)).hash, "{x} / {y}");
        }
    }

    /// Motivating case 2: different errors thrown in the same named function.
    #[test]
    fn two_different_errors_thrown_in_one_named_function_are_two_issues() {
        let s = FrameStatus::Symbolicated;
        let at = |line| vec![frame("submitOffer", "src/offer/submit.ts", line, true, s)];
        let a = derived("Error", "Offer limit reached", at(42), SymbolicationStatus::Symbolicated);
        let b = derived("Error", "Payment provider unavailable", at(42), SymbolicationStatus::Symbolicated);
        assert_eq!(v1(&a, &Hints::default()).hash, v1(&b, &Hints::default()).hash, "v1 merged them (the finding)");
        let (fa, fb) = (v2(&a, &Hints::default()), v2(&b, &Hints::default()));
        assert_ne!(fa.hash, fb.hash);
        assert_eq!(fa.culprit, fb.culprit);
        // The same error from the same function, another line (another release): one issue.
        let a2 = derived("Error", "Offer limit reached", at(57), SymbolicationStatus::Symbolicated);
        assert_eq!(fa.hash, v2(&a2, &Hints::default()).hash);
        // Different error codes from one function are different issues too.
        let not_found = Hints { error_code: Some("NOT_FOUND"), ..Default::default() };
        let forbidden = Hints { error_code: Some("FORBIDDEN"), ..Default::default() };
        assert_ne!(v2(&a, &not_found).hash, v2(&a, &forbidden).hash);
    }

    /// One bug in three browsers: the engines word the TypeError differently.
    #[test]
    fn engine_worded_messages_do_not_split_one_bug_per_browser() {
        let s = FrameStatus::Symbolicated;
        let at = || vec![frame("renderCart", "src/cart.ts", 12, true, s)];
        let msgs = [
            "Cannot read properties of undefined (reading 'price')",
            "undefined is not an object (evaluating 'item.price')",
            "can't access property \"price\", item is undefined",
        ];
        let hashes: Vec<String> = msgs.iter().map(|m| v2(&derived("TypeError", m, at(), SymbolicationStatus::Symbolicated), &Hints::default()).hash).collect();
        assert!(hashes.iter().all(|h| *h == hashes[0]));
        // An app error wrapping it keeps its own message.
        let mut wrapped = derived("CheckoutError", "cart could not be rendered", at(), SymbolicationStatus::Symbolicated);
        wrapped.exceptions.push(DerivedException { ty: Some("TypeError".into()), message: Some(msgs[0].into()), frames: at() });
        assert!(v2(&wrapped, &Hints::default()).components.contains(&"msg:cart could not be rendered".to_string()));
        // A wrapper that copied the engine's text adds nothing either.
        let mut copied = derived("TRPCError", msgs[0], at(), SymbolicationStatus::Symbolicated);
        copied.exceptions.push(DerivedException { ty: Some("TypeError".into()), message: Some(msgs[0].into()), frames: at() });
        assert!(!v2(&copied, &Hints::default()).components.iter().any(|c| c.starts_with("msg:")));
    }

    #[test]
    fn unknown_versions_group_with_the_newest() {
        let d = derived("Error", "m", vec![], SymbolicationStatus::NotApplicable);
        assert_eq!(compute_version(&d, &Hints::default(), 99).0.grouping_version, GROUPING_VERSION);
    }

    #[test]
    fn hints_of_an_event() {
        let ev: Event = serde_json::from_value(serde_json::json!({
            "event_id": "01a1daa6-9322-72bd-a2fc-c0e64c68eed7", "kind": "error", "occurred_at": "2026-11-14T10:00:00Z", "name": "trpc.db.timeout",
            "error_code": "INTERNAL_SERVER_ERROR", "attributes": { "procedure_path": "db.timeout", "procedure_type": "query", "route": "/trpc/[trpc]" }
        }))
        .unwrap();
        let h = Hints::of_event(&ev, Some("node"));
        assert_eq!((h.procedure, h.route, h.error_code, h.platform), (Some("db.timeout"), Some("/trpc/[trpc]"), Some("INTERNAL_SERVER_ERROR"), Some("node")));
        let unknown: Event = serde_json::from_value(serde_json::json!({
            "event_id": "01a1daa6-9322-72bd-a2fc-c0e64c68eed8", "kind": "error", "occurred_at": "2026-11-14T10:00:00Z",
            "attributes": { "procedure_path": "nope.missing0", "procedure_type": "unknown" }
        }))
        .unwrap();
        assert_eq!(Hints::of_event(&unknown, None).procedure, None, "a path the client made up is not an identity");
    }
}

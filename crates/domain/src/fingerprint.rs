//! Deterministic, versioned issue fingerprinting (RFC §16).
//!
//! Order: normalize exception chain → drop platform noise → pick in-app frames →
//! error type + message template + frame signatures → SHA-256.
//! Embeddings are never part of issue identity.

use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

use crate::derived::{Derived, DerivedFrame, FrameStatus};

pub const GROUPING_VERSION: i32 = 1;
const MAX_FRAMES_IN_SIGNATURE: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub hash: String,
    pub grouping_version: i32,
    /// Human readable components, stored for audit/debugging of grouping decisions.
    pub components: Vec<String>,
    pub title: String,
    pub culprit: Option<String>,
    pub error_type: Option<String>,
}

/// Stackless grouping inputs (domain/network style errors).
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

/// Message → template. Dynamic values are replaced by placeholders; structure is kept.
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

fn frame_signature(frame: &DerivedFrame, symbolicated: bool) -> Option<String> {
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
    h.update(format!("v{GROUPING_VERSION}\n"));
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

/// Computes the fingerprint for a processed error. Returns the fingerprint and whether it is
/// provisional (built from unsymbolicated frames).
pub fn compute(derived: &Derived, hints: &Hints<'_>) -> (Fingerprint, bool) {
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
        let mut components: Vec<String> = custom.iter().map(|p| format!("custom:{p}")).collect();
        if let Some(p) = hints.platform {
            components.push(format!("platform:{p}"));
        }
        let culprit = Some(custom.join(" · "));
        // Chosen by the application, so never provisional: artifacts arriving later do not move it.
        return (Fingerprint { hash: hash(&components), grouping_version: GROUPING_VERSION, components, title, culprit, error_type }, false);
    }

    let mut components = Vec::new();
    components.push(format!("type:{}", error_type.as_deref().unwrap_or("-")));

    let frames: Vec<&DerivedFrame> = pick.map(|e| e.frames.iter().collect()).unwrap_or_default();
    let in_app: Vec<&DerivedFrame> = frames.iter().copied().filter(|f| f.in_app).collect();
    let chosen = if in_app.is_empty() { frames } else { in_app };

    let all_symbolicated = !chosen.is_empty() && chosen.iter().all(|f| matches!(f.status, FrameStatus::Symbolicated | FrameStatus::NotApplicable));
    let mut culprit = None;
    let mut sigs = Vec::new();
    for frame in chosen.iter().take(MAX_FRAMES_IN_SIGNATURE) {
        let symbolicated = matches!(frame.status, FrameStatus::Symbolicated | FrameStatus::NotApplicable);
        if let Some(sig) = frame_signature(frame, symbolicated) {
            if culprit.is_none() {
                culprit = Some(sig.clone());
            }
            sigs.push(sig);
        }
    }

    let provisional;
    if sigs.is_empty() {
        // Stackless: error code + route/operation name carry the identity, then the template.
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
        // With a stack, the message only contributes when there is no usable type: messages
        // carry far more dynamic data than frames do.
        if error_type.is_none()
            && let Some(msg) = pick.and_then(|e| e.message.as_deref())
        {
            components.push(format!("msg:{}", normalize_message(msg)));
        }
        components.extend(sigs.into_iter().map(|s| format!("frame:{s}")));
    }
    if let Some(p) = hints.platform {
        // Same code on two platforms goes through different runtimes; keep issues apart.
        components.push(format!("platform:{p}"));
    }

    let fp = Fingerprint { hash: hash(&components), grouping_version: GROUPING_VERSION, components, title, culprit, error_type };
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
}

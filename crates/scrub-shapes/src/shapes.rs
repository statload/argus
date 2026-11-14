//! Value shapes the scrubber masks wherever it applies its value rules (wire-v1 §10, rules 3, 4, 7
//! and 8): credentials, secrets written after their name, IBANs, IP addresses — `packages/sdk-core/src/shapes.ts`, rule for rule.
//! The mobile core (`crates/mobile-core/src/scrub.rs`) and the server's scrubber
//! (`crates/domain/src/scrub.rs`) both call these functions, so the SDKs, the mobile core and the
//! server mask the same values; `fixtures/conformance/scrub.json` holds
//! the cases both languages replay.
//!
//! Every function takes the text and a counter of the replacements it made.
#![forbid(unsafe_code)]

use std::sync::LazyLock;

use regex_lite::Regex;

/// `CREDENTIAL_RULES` of shapes.ts, the same patterns in the same order.
pub const CREDENTIAL_RULES: [(&str, &str); 13] = [
    (r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|$)", "private key"),
    (r"\bsk-(?:(?:ant|proj|svcacct|admin)-[A-Za-z0-9_-]{20,}|[A-Za-z0-9]{32,})", "Anthropic / OpenAI API key"),
    (r"\bgh[pousr]_[A-Za-z0-9]{36,}", "GitHub token"),
    (r"\bgithub_pat_[A-Za-z0-9_]{40,}", "GitHub token"),
    (r"\bnpm_[A-Za-z0-9]{36}", "npm token"),
    (r"\bxox[abposr]-[A-Za-z0-9-]{10,}", "Slack token"),
    (r"hooks\.slack\.com/services/T[A-Za-z0-9]+/B[A-Za-z0-9]+/[A-Za-z0-9]+", "Slack webhook URL"),
    (r#"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b(?:[ \t]*[,:;=|][ \t]*["']?[A-Za-z0-9/+]{40})?"#, "AWS access key id"),
    (
        r#"\b(?:aws_secret_access_key|AWS_SECRET_ACCESS_KEY|aws_secret_key|AWS_SECRET_KEY|secretAccessKey|SecretAccessKey)["']?[ \t]*[:=][ \t]*["']?[A-Za-z0-9/+]{40}"#,
        "AWS secret access key",
    ),
    (r"\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}", "Stripe secret key"),
    (r"\bwhsec_[A-Za-z0-9+/=]{24,}", "webhook signing secret"),
    (r"\bAIza[0-9A-Za-z_-]{35}", "Google API key"),
    (r"\bargus_(?:pk|up|rk|ak|fk|mt|mr)_[0-9A-Za-z]{16,}", "Argus credential"),
];

pub const CREDENTIAL: &str = "[credential]";
pub const PRIVATE_KEY: &str = "[private key]";
pub const IBAN: &str = "[iban]";

fn re(pattern: &str) -> Regex {
    // Constant patterns, compiled by the unit tests of this module.
    Regex::new(pattern).expect("static pattern")
}

static RE_CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| re(&CREDENTIAL_RULES.iter().map(|r| r.0).collect::<Vec<_>>().join("|")));
static RE_IBAN_START: LazyLock<Regex> = LazyLock::new(|| re(r"\b[A-Z]{2}[0-9]{2}"));
static RE_IPV4: LazyLock<Regex> = LazyLock::new(|| re(r"[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}"));
// Bounded repetitions keep the scan linear on long hex text; the checks below reject a match
// that is only part of a longer run.
static RE_IPV6: LazyLock<Regex> = LazyLock::new(|| re(r"(?:[0-9A-Fa-f]{1,4})?(?::[0-9A-Fa-f]{0,4}){2,8}"));

/// `String.prototype.replace` with a global pattern and a callback that sees the whole text and
/// the match position; `None` keeps the match.
fn replace_with(re: &Regex, s: String, n: &mut u32, mut f: impl FnMut(&str, usize, usize) -> Option<String>) -> String {
    let mut out: Option<String> = None;
    let mut last = 0;
    for m in re.find_iter(&s) {
        if let Some(rep) = f(&s, m.start(), m.end()) {
            let o = out.get_or_insert_with(|| String::with_capacity(s.len()));
            o.push_str(&s[last..m.start()]);
            o.push_str(&rep);
            last = m.end();
            *n += 1;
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

fn is_word(b: Option<&u8>) -> bool {
    b.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

fn is_digit(b: Option<&u8>) -> bool {
    b.is_some_and(u8::is_ascii_digit)
}

// `mayHoldCredential` of shapes.ts: each shape has a `_` / `-` right after one of these prefixes, or
// one of the literals. Only skips the scan; never changes a result.
const BEFORE_UNDERSCORE: [&str; 13] = ["ghp", "gho", "ghu", "ghs", "ghr", "github", "npm", "aws", "AWS", "k_live", "k_test", "whsec", "argus"];
const BEFORE_DASH: [&str; 8] = ["PRIVATE KEY", "sk", "xoxa", "xoxb", "xoxp", "xoxo", "xoxs", "xoxr"];
const LITERALS: [&str; 5] = ["AKIA", "ASIA", "AIza", "ecretAccessKey", "hooks.slack.com"];

fn may_hold_credential(s: &str) -> bool {
    let preceded = |i: usize, prefixes: &[&str]| prefixes.iter().any(|p| s[..i].ends_with(p));
    s.match_indices('_').any(|(i, _)| preceded(i, &BEFORE_UNDERSCORE))
        || s.match_indices('-').any(|(i, _)| preceded(i, &BEFORE_DASH))
        || LITERALS.iter().any(|l| s.contains(l))
}

/// Rule 3: credential shapes → `[credential]`, PEM private key blocks → `[private key]`.
pub fn mask_credentials(s: String, n: &mut u32) -> String {
    if s.len() < 15 || !may_hold_credential(&s) {
        return s; // the shortest shape (`xoxb-` + 10) is 15 characters
    }
    replace_with(&RE_CREDENTIAL, s, n, |s, a, b| {
        let m = &s[a..b];
        let lower = m.get(..15).map(str::to_ascii_lowercase).unwrap_or_default();
        Some(if m.starts_with('-') {
            PRIVATE_KEY.to_owned()
        } else if lower.starts_with("aws_secret") || lower.starts_with("secretaccesskey") {
            // The AWS secret rule keeps the name in front of the value (`aws_secret_access_key=[credential]`).
            format!("{}{CREDENTIAL}", &m[..m.len() - 40])
        } else {
            CREDENTIAL.to_owned()
        })
    })
}

/* ------------------------------------------------------------------- secrets after their name */

/// `RE_NAMED_SECRET` of shapes.ts. Group 1 (kept): the name through the separator; group 2: the value.
static RE_NAMED_SECRET: LazyLock<Regex> = LazyLock::new(|| {
    re(concat!(
        r#"(?i)((?:password|passwd|passphrase|pwd|secret|token|api[ _-]?key|authorization|cookie|session[ _-]?id|[şŞsS]ifre|parola)"#,
        r#"(?:["']?[ \t]*[:=]|[ \t]+)[ \t]*(?:(?:basic|digest)[ \t]+)?)"#,
        r#"("[^"\r\n]*|'[^'\r\n]*|[^ \t\r\n"'`,;&(){}<>\[\]]+)"#,
    ))
});

fn ends_with_scheme(name: &str) -> bool {
    let t = name.trim_end_matches([' ', '\t']).to_ascii_lowercase();
    t.len() < name.len() && (t.ends_with("basic") || t.ends_with("digest"))
}

/// Rule 4: the value after a secret's name in free text → `[redacted]`, the name kept
/// (`maskNamedSecrets` of shapes.ts, with the same test for a bare value in a sentence).
pub fn mask_named_secrets(s: String, n: &mut u32) -> String {
    let mut out: Option<String> = None;
    let mut last = 0;
    for c in RE_NAMED_SECRET.captures_iter(&s) {
        let (Some(m), Some(name), Some(value)) = (c.get(0), c.get(1), c.get(2)) else { continue };
        let (name, value) = (name.as_str(), value.as_str());
        let vb = value.as_bytes();
        let mask = if vb[0] == b'"' || vb[0] == b'\'' {
            vb.len() > 1
        } else {
            // `namedSecretReplacement` of shapes.ts: an assignment with nothing between the name and
            // `=`, or a scheme, masks any value with a letter or digit; elsewhere (`key: value`,
            // `key value`, `key = value`: sentences and SQL) only a value that looks like one.
            let alnum = vb.iter().filter(|b| b.is_ascii_alphanumeric()).count();
            let digit = vb.iter().any(u8::is_ascii_digit);
            let nb = name.as_bytes();
            let tight = (nb.len() >= 2 && nb[nb.len() - 1] == b'=' && !matches!(nb[nb.len() - 2], b' ' | b'\t')) || ends_with_scheme(name);
            (tight && alnum > 0) || (digit && alnum >= 4) || alnum >= 20
        };
        if !mask {
            continue;
        }
        let quote = if vb[0] == b'"' || vb[0] == b'\'' { &value[..1] } else { "" };
        let o = out.get_or_insert_with(|| String::with_capacity(s.len()));
        o.push_str(&s[last..m.start()]);
        o.push_str(name);
        o.push_str(quote);
        o.push_str("[redacted]");
        last = m.end();
        *n += 1;
    }
    match out {
        None => s,
        Some(mut o) => {
            o.push_str(&s[last..]);
            o
        }
    }
}

/* ------------------------------------------------------------------- IBAN */

/// Country code + total length of every IBAN country of the SWIFT registry (`IBAN_COUNTRIES`).
const IBAN_COUNTRIES: &str = concat!(
    "AD24AE23AL28AT20AZ28BA20BE16BG22BH22BI27BR29BY28CH21CR22CY28CZ24DE22DJ27DK18DO28EE20EG29ES24FI18FK18FO18FR27",
    "GB22GE22GI23GL18GR27GT28HN28HR21HU28IE22IL23IQ23IS26IT27JO30KW30KZ20LB28LC32LI21LT20LU20LV21LY25MC27MD24ME22",
    "MK19MN20MR27MT31MU30NI28NL18NO15OM23PK24PL28PS29PT25QA29RO24RS22RU33SA24SC31SD18SE24SI19SK24SM27SO23ST25SV28",
    "TL23TN24TR26UA29VA22VG24XK20YE30",
);

pub fn iban_length(country: &[u8]) -> Option<usize> {
    IBAN_COUNTRIES.as_bytes().chunks(4).find(|c| &c[..2] == country).and_then(|c| std::str::from_utf8(&c[2..]).ok()?.parse().ok())
}

/// ISO 13616 check: country and check digits moved to the end, letters as 10–35, mod 97 = 1.
pub fn iban_checksum_ok(iban: &[u8]) -> bool {
    let mut m = 0u32;
    for k in 0..iban.len() {
        let c = iban[(k + 4) % iban.len()];
        m = match c {
            b'0'..=b'9' => (m * 10 + u32::from(c - b'0')) % 97,
            b'A'..=b'Z' => (m * 100 + u32::from(c - 55)) % 97,
            _ => return false,
        };
    }
    m == 1
}

fn is_iban_char(b: Option<&u8>) -> bool {
    b.is_some_and(|c| c.is_ascii_digit() || c.is_ascii_uppercase())
}

/// `ibanEnd` of shapes.ts: the end of the IBAN starting at `i`, if there is one.
fn iban_end(s: &[u8], i: usize, len: usize) -> Option<usize> {
    let mut compact = Vec::with_capacity(len);
    let mut j = i;
    while compact.len() < len {
        if s.get(j) == Some(&b' ') && compact.len() >= 4 {
            if !is_iban_char(s.get(j + 1)) {
                return None;
            }
            j += 1;
        }
        if !is_iban_char(s.get(j)) {
            return None;
        }
        compact.push(s[j]);
        j += 1;
    }
    if is_word(s.get(j)) {
        return None;
    }
    iban_checksum_ok(&compact).then_some(j)
}

/// Rule 7: an IBAN of any registry country, compact or in groups of four → `[iban]`.
pub fn mask_ibans(s: String, n: &mut u32) -> String {
    if s.len() < 15 {
        return s; // the shortest IBAN (Norway) has 15 characters
    }
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut last = 0;
    let mut pos = 0;
    while let Some(m) = RE_IBAN_START.find_at(&s, pos) {
        pos = m.end();
        let Some(len) = iban_length(&bytes[m.start()..m.start() + 2]) else { continue };
        let Some(end) = iban_end(bytes, m.start(), len) else { continue };
        out.push_str(&s[last..m.start()]);
        out.push_str(IBAN);
        last = end;
        pos = end;
        *n += 1;
    }
    if last == 0 {
        return s;
    }
    out.push_str(&s[last..]);
    out
}

/* ------------------------------------------------------------------- IP addresses */

fn octet_ok(o: &str) -> bool {
    (o.len() == 1 || !o.starts_with('0')) && o.parse::<u32>().is_ok_and(|v| v <= 255)
}

/// `dottedQuad` of shapes.ts: three dots in a row with digits around each. Only skips the scan.
fn dotted_quad(s: &[u8]) -> bool {
    let mut chain = 0;
    let mut i = 0;
    while i < s.len() {
        if s[i] != b'.' {
            i += 1;
            continue;
        }
        if !(i > 0 && s[i - 1].is_ascii_digit() && is_digit(s.get(i + 1))) {
            chain = 0;
            i += 1;
            continue;
        }
        chain += 1;
        if chain >= 3 {
            return true;
        }
        let mut j = i + 1;
        while is_digit(s.get(j)) {
            j += 1;
        }
        if s.get(j) != Some(&b'.') {
            chain = 0;
        }
        i = j;
    }
    false
}

/// `sevenColonRun` of shapes.ts: a run of hex digits and colons with 7 colons. Only skips the scan.
fn seven_colon_run(s: &[u8]) -> bool {
    let mut colons = 0;
    let mut i = 0;
    while i < s.len() {
        if s[i] != b':' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while s.get(j).is_some_and(u8::is_ascii_hexdigit) {
            j += 1;
        }
        if s.get(j) != Some(&b':') {
            colons = 0;
        } else {
            colons += 1;
            if colons >= 6 {
                return true;
            }
        }
        i = j;
    }
    false
}

/// `maskIpv4` of shapes.ts: last octet → 0; loopback and 0.0.0.0 kept.
fn mask_ipv4(s: String, n: &mut u32) -> String {
    if s.len() < 7 || !dotted_quad(s.as_bytes()) {
        return s;
    }
    replace_with(&RE_IPV4, s, n, |s, a, b| {
        let bytes = s.as_bytes();
        let before = a.checked_sub(1).and_then(|i| bytes.get(i));
        if is_word(before) || before == Some(&b'.') {
            return None;
        }
        let after = bytes.get(b);
        if is_word(after) || (after == Some(&b'.') && is_digit(bytes.get(b + 1))) {
            return None;
        }
        let m = &s[a..b];
        let o: Vec<&str> = m.split('.').collect();
        if !o.iter().all(|x| octet_ok(x)) || o[0] == "127" || m == "0.0.0.0" {
            return None;
        }
        let masked = format!("{}.{}.{}.0", o[0], o[1], o[2]);
        (masked != m).then_some(masked)
    })
}

/// `ipv6Prefix` of shapes.ts: the first 48 bits, or `None` when `c` is not an address worth a mask.
fn ipv6_prefix(c: &str) -> Option<Vec<u32>> {
    let dbl = c.find("::");
    if let Some(d) = dbl
        && c[d + 1..].contains("::")
    {
        return None;
    }
    let parts = |t: &str| -> Vec<String> { if t.is_empty() { Vec::new() } else { t.split(':').map(str::to_owned).collect() } };
    let (left, right) = match dbl {
        None => (parts(c), Vec::new()),
        Some(d) => (parts(&c[..d]), parts(&c[d + 2..])),
    };
    let count = left.len() + right.len();
    if (dbl.is_none() && count != 8) || (dbl.is_some() && count > 7) {
        return None;
    }
    if count < 2 || !c.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    if left.iter().chain(&right).any(|g| g.is_empty() || g.len() > 4) {
        return None;
    }
    let groups: Vec<&str> = left.iter().map(String::as_str).chain(std::iter::repeat_n("0", 8 - count)).chain(right.iter().map(String::as_str)).collect();
    groups[..3].iter().map(|g| u32::from_str_radix(g, 16).ok()).collect()
}

/// `maskIpv6` of shapes.ts: an address is cut to its first 48 bits (`2001:db8:85a3::`).
fn mask_ipv6(s: String, n: &mut u32) -> String {
    if !s.contains("::") && !seven_colon_run(s.as_bytes()) {
        return s;
    }
    replace_with(&RE_IPV6, s, n, |s, a, b| {
        let bytes = s.as_bytes();
        let after = bytes.get(b);
        if is_word(after) || after == Some(&b':') || (after == Some(&b'.') && is_digit(bytes.get(b + 1))) {
            return None;
        }
        let m = &s[a..b];
        let mb = m.as_bytes();
        // A single leading or trailing colon is punctuation (`ip:2001:db8::1`, `fe80::1: refused`).
        let lead = usize::from(mb[0] == b':' && mb.get(1) != Some(&b':'));
        if lead == 0 {
            let before = a.checked_sub(1).and_then(|i| bytes.get(i));
            if is_word(before) || before == Some(&b':') {
                return None;
            }
        }
        let trail = usize::from(mb[mb.len() - 1] == b':' && mb.len() >= 2 && mb[mb.len() - 2] != b':');
        let mut prefix = ipv6_prefix(&m[lead..m.len() - trail])?;
        while prefix.last() == Some(&0) {
            prefix.pop();
        }
        let groups: Vec<String> = prefix.iter().map(|g| format!("{g:x}")).collect();
        let masked = format!("{}{}::{}", &m[..lead], groups.join(":"), &m[m.len() - trail..]);
        (masked != m).then_some(masked)
    })
}

/// Rule 8: IPv4 → last octet 0, IPv6 → /48. Idempotent: a masked address masks to itself.
pub fn mask_ips(s: String, n: &mut u32) -> String {
    let s = mask_ipv4(s, n);
    mask_ipv6(s, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ips(s: &str) -> String {
        mask_ips(s.to_owned(), &mut 0)
    }

    #[test]
    fn patterns_compile() {
        for (source, _) in CREDENTIAL_RULES {
            re(source);
        }
        for r in [&RE_CREDENTIAL, &RE_NAMED_SECRET, &RE_IBAN_START, &RE_IPV4, &RE_IPV6] {
            assert!(!r.is_match(""));
        }
    }

    // The cases of packages/sdk-core/test/scrub-shapes.test.ts that need no scrubber around them.
    #[test]
    fn shapes() {
        let body = "aB3dE6gH9k".repeat(7);
        let mut n = 0;
        assert_eq!(mask_credentials(format!("token ghp_{}", &body[..36]), &mut n), "token [credential]");
        assert_eq!(mask_credentials(format!("aws_secret_access_key = {}", &body[..40]), &mut n), "aws_secret_access_key = [credential]");
        assert_eq!(mask_credentials(format!("k: -----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY----- end"), &mut n), "k: [private key] end");
        assert_eq!(n, 3);
        assert_eq!(mask_credentials("sk-fading-circle-loader-spinner-big".into(), &mut n), "sk-fading-circle-loader-spinner-big");
        assert_eq!(mask_ibans("IBAN TR33 0006 1005 1978 6457 8413 26 ve DE89370400440532013000.".into(), &mut n), "IBAN [iban] ve [iban].");
        for s in ["TR330006100519786457841327", "tr330006100519786457841326", "TR330006100519786457841326X", "be68539007547034"] {
            assert_eq!(mask_ibans(s.into(), &mut 0), s);
        }
        assert_eq!(
            ips("ECONNREFUSED 10.1.2.3:5432 [2001:db8:1:2::5]:443 fe80::1ff:fe23:4567:890a%eth0"),
            "ECONNREFUSED 10.1.2.0:5432 [2001:db8:1::]:443 fe80::%eth0"
        );
        assert_eq!(ips("::ffff:203.0.113.9 ip:2001:db8::1"), "::ffff:203.0.113.0 ip:2001:db8::");
        for s in ["v1.2.3.4", "1.2.3.4.5", "127.0.0.1", "::1", "fe80::", "std::fmt::Display", "a.js:10:20", "1:2:3:4:5:6:7:8:9", "2001:db8::"] {
            assert_eq!(ips(s), s);
        }
    }
}

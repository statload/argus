//! Key splitting of the scrubber (`keySegments` / `isVersionKey` of packages/sdk-core/src/scrub.ts),
//! with JavaScript's case rules on one UTF-16 unit. Used by the mobile core's sensitive-key rule and
//! by both scrubbers' version-key rule (wire-v1 §10 rule 8).
#![forbid(unsafe_code)]

use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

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

/// A key one of whose word segments is `version` (`app_version`, `osVersion`, `min.version`): its
/// value is a version, so rule 8 does not read `1.2.3.4` there as an IP address (`isVersionKey`).
pub fn is_version_key(key: &str) -> bool {
    key_segments(key).iter().any(|seg| seg.to_lowercase() == "version")
}

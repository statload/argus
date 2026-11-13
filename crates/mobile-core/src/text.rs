//! String measures of the TypeScript SDK on UTF-8 strings.
//!
//! The SDK's limits are written against JS strings: `.length` and `.slice` count UTF-16 code
//! units. The same limits are applied here by counting the units a `char` would occupy, so both
//! implementations cut at the same place. A cut never lands inside a surrogate pair (in either
//! implementation: a lone half is not valid on the wire).
#![forbid(unsafe_code)]

/// JS `s.length`.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// True when `s.length > max` without counting the whole string.
pub fn utf16_longer_than(s: &str, max: usize) -> bool {
    // Every char is at least one unit and at most one unit per byte.
    if s.len() <= max {
        return false;
    }
    let mut units = 0;
    for c in s.chars() {
        units += c.len_utf16();
        if units > max {
            return true;
        }
    }
    false
}

/// JS `s.slice(0, max)`, stopping before a character that would be split.
pub fn utf16_prefix(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut units = 0;
    for (i, c) in s.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &s[..i];
        }
    }
    s
}

/// `truncateChars` of sdk-core `util.ts`.
pub fn truncate_chars(s: &str, max: usize) -> &str {
    utf16_prefix(s, max)
}

/// `truncateUtf8` of sdk-core `util.ts`: at most `max_bytes` UTF-8 bytes, `…` appended when cut.
pub fn truncate_utf8(s: String, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s;
    }
    let budget = max_bytes.saturating_sub(3);
    let mut end = 0;
    for (i, c) in s.char_indices() {
        if i + c.len_utf8() > budget {
            break;
        }
        end = i + c.len_utf8();
    }
    let mut out = String::with_capacity(end + 3);
    out.push_str(&s[..end]);
    out.push('…');
    out
}

/// What the JS regex class `\s` matches (not the Unicode `White_Space` property: U+FEFF is in,
/// U+0085 is out).
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_measures() {
        assert_eq!(utf16_len("aé😀"), 4);
        assert!(utf16_longer_than("aé😀", 3));
        assert!(!utf16_longer_than("aé😀", 4));
        assert_eq!(utf16_prefix("aé😀b", 2), "aé");
        // A cut inside the pair backs off to before it.
        assert_eq!(utf16_prefix("aé😀b", 3), "aé");
        assert_eq!(utf16_prefix("aé😀b", 4), "aé😀");
        assert_eq!(utf16_prefix("abc", 10), "abc");
    }

    #[test]
    fn utf8_truncation() {
        assert_eq!(truncate_utf8("abcdef".into(), 6), "abcdef");
        assert_eq!(truncate_utf8("abcdefg".into(), 6), "abc…");
        assert_eq!(truncate_utf8("ééééé".into(), 8), "éé…");
        assert_eq!(truncate_utf8("😀😀😀".into(), 8), "😀…");
        assert_eq!(truncate_utf8("abcd".into(), 2), "…");
    }
}

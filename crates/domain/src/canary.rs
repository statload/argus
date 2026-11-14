//! Canary tokens (docs/adr/0038): `argus-canary-` followed by 32 lowercase hex digits, generated
//! by the server and carried in the message of a test error the app's real build throws.

/// Every canary token starts with this; ingest looks further only when a message contains it.
pub const TOKEN_PREFIX: &str = "argus-canary-";
/// Hex digits after the prefix.
pub const TOKEN_HEX: usize = 32;

/// The first well-formed token in `text`, if any. A prefix followed by anything else than
/// exactly 32 lowercase hex digits (and then a non-hex character or the end) is no token.
pub fn token_in(text: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(i) = text[from..].find(TOKEN_PREFIX) {
        let start = from + i;
        let hex_start = start + TOKEN_PREFIX.len();
        let rest = &text.as_bytes()[hex_start..];
        let n = rest.iter().take_while(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b)).count();
        if n == TOKEN_HEX && !rest.get(n).is_some_and(|b| b.is_ascii_hexdigit()) {
            return Some(&text[start..hex_start + n]);
        }
        from = hex_start;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_token_counts() {
        let t = "argus-canary-0123456789abcdef0123456789abcdef";
        assert_eq!(token_in(&format!("Argus verification error (server) {t}")), Some(t));
        assert_eq!(token_in(&format!("{t}.")), Some(t));
        assert_eq!(token_in("argus-canary-0123"), None);
        assert_eq!(token_in("argus-canary-0123456789abcdef0123456789abcdef0"), None);
        assert_eq!(token_in("argus-canary-0123456789ABCDEF0123456789abcdef"), None);
        assert_eq!(token_in(&format!("argus-canary-x {t}")), Some(t));
        assert_eq!(token_in("no token here"), None);
    }
}

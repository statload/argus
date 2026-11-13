//! JSON with JavaScript semantics.
//!
//! The core must produce byte-for-byte what `JSON.parse` → SDK logic → `JSON.stringify` produces in
//! the TypeScript SDK, because serialized size decides fitting, queue eviction and batch cuts. A
//! general-purpose JSON library differs in exactly the places that matter here:
//!   * object key order: JS lists canonical array-index keys first, ascending, then the others in
//!     insertion order;
//!   * numbers: every number is a double and prints by ECMAScript `Number::toString`
//!     (`1.0` → `1`, `1e21` → `1e+21`, non-finite → `null`);
//!   * a duplicate key keeps its first position and takes the last value.
//!
//! One deliberate difference: an unpaired surrogate escape (`"\ud83d"`) becomes U+FFFD. Rust strings
//! and the wire are UTF-8, and the server rejects a body with a lone surrogate outright.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;

/// Containers nested deeper than this are a parse error (the server accepts 16).
pub const MAX_DEPTH: usize = 128;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Value>),
    Object(Object),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// JS truthiness of a JSON value.
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::String(s) => !s.is_empty(),
            Value::Array(_) | Value::Object(_) => true,
        }
    }

    /// Looks a key up when the value is an object.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_object().and_then(|o| o.get(key))
    }

    pub fn to_json(&self) -> String {
        let mut out = String::new();
        write_value(self, &mut out);
        out
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_owned())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Self {
        Value::Number(n)
    }
}

impl From<Object> for Value {
    fn from(o: Object) -> Self {
        Value::Object(o)
    }
}

/// A JS object's own enumerable string-keyed properties, in `Object.keys` order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Object {
    entries: Vec<(String, Value)>,
}

/// A canonical array index (`"0"`, `"17"`, not `"01"`, at most 2^32 − 2): JS orders these first.
fn array_index(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.is_empty() || b.len() > 10 || (b.len() > 1 && b[0] == b'0') || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    if n <= 4_294_967_294 { Some(n as u32) } else { None }
}

impl Object {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Value> {
        self.entries.iter_mut().map(|(_, v)| v)
    }

    pub fn to_json(&self) -> String {
        let mut out = String::new();
        write_object(self, &mut out);
        out
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.entries.iter().position(|(k, _)| k == key)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.position(key).map(|i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.position(key).map(|i| &mut self.entries[i].1)
    }

    /// `delete obj[key]`.
    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.position(key).map(|i| self.entries.remove(i).1)
    }

    /// `obj[key] = value` for an own data property: an existing key keeps its position, a new
    /// array-index key is placed among the index keys, any other new key goes last.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        let key = key.into();
        let value = value.into();
        if let Some(i) = self.position(&key) {
            self.entries[i].1 = value;
            return;
        }
        match array_index(&key) {
            None => self.entries.push((key, value)),
            Some(n) => {
                let at = self.entries.iter().position(|(k, _)| array_index(k).is_none_or(|m| m > n)).unwrap_or(self.entries.len());
                self.entries.insert(at, (key, value));
            }
        }
    }

    /// Builds an object from properties in source order (what `JSON.parse` does).
    pub fn from_source_order(entries: Vec<(String, Value)>) -> Self {
        if entries.len() <= 8 {
            let mut o = Object::new();
            for (k, v) in entries {
                o.set(k, v);
            }
            return o;
        }
        // Large objects: the same result as repeated `set`, without the quadratic scans.
        let mut seen: HashMap<String, usize> = HashMap::with_capacity(entries.len());
        let mut unique: Vec<(String, Value)> = Vec::with_capacity(entries.len());
        for (k, v) in entries {
            match seen.get(&k) {
                Some(&i) => unique[i].1 = v,
                None => {
                    seen.insert(k.clone(), unique.len());
                    unique.push((k, v));
                }
            }
        }
        let mut indexed: Vec<(u32, (String, Value))> = Vec::new();
        let mut named: Vec<(String, Value)> = Vec::with_capacity(unique.len());
        for entry in unique {
            match array_index(&entry.0) {
                Some(n) => indexed.push((n, entry)),
                None => named.push(entry),
            }
        }
        indexed.sort_by_key(|(n, _)| *n);
        let mut out: Vec<(String, Value)> = indexed.into_iter().map(|(_, e)| e).collect();
        out.append(&mut named);
        Object { entries: out }
    }
}

/* ------------------------------------------------------------------ parse */

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub offset: usize,
    pub message: &'static str,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at byte {}", self.message, self.offset)
    }
}

pub fn parse(input: &str) -> Result<Value, ParseError> {
    let mut p = Parser { src: input, bytes: input.as_bytes(), pos: 0 };
    p.skip_ws();
    let v = p.value(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(p.err("trailing characters"));
    }
    Ok(v)
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn err(&self, message: &'static str) -> ParseError {
        ParseError { offset: self.pos, message }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    fn literal(&mut self, text: &'static str, v: Value) -> Result<Value, ParseError> {
        if self.bytes[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            Ok(v)
        } else {
            Err(self.err("invalid literal"))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, ParseError> {
        match self.peek() {
            None => Err(self.err("unexpected end of input")),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => self.string().map(Value::String),
            Some(b't') => self.literal("true", Value::Bool(true)),
            Some(b'f') => self.literal("false", Value::Bool(false)),
            Some(b'n') => self.literal("null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err("unexpected character")),
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, ParseError> {
        if depth >= MAX_DEPTH {
            return Err(self.err("nesting too deep"));
        }
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err(self.err("expected ',' or ']'")),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, ParseError> {
        if depth >= MAX_DEPTH {
            return Err(self.err("nesting too deep"));
        }
        self.pos += 1;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(Object::new()));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.err("expected a string key"));
            }
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':'"));
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.value(depth + 1)?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(Object::from_source_order(entries)));
                }
                _ => return Err(self.err("expected ',' or '}'")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, ParseError> {
        let Some(digits) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err(self.err("truncated \\u escape"));
        };
        let mut n = 0u32;
        for d in digits {
            let v = match d {
                b'0'..=b'9' => d - b'0',
                b'a'..=b'f' => d - b'a' + 10,
                b'A'..=b'F' => d - b'A' + 10,
                _ => return Err(self.err("invalid \\u escape")),
            };
            n = n * 16 + u32::from(v);
        }
        self.pos += 4;
        Ok(n)
    }

    fn string(&mut self) -> Result<String, ParseError> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        let mut run = self.pos;
        loop {
            let Some(b) = self.peek() else {
                return Err(self.err("unterminated string"));
            };
            match b {
                b'"' => {
                    // `run` and `pos` both sit on ASCII bytes, so the slice is on char boundaries.
                    out.push_str(&self.src[run..self.pos]);
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    out.push_str(&self.src[run..self.pos]);
                    self.pos += 1;
                    let Some(esc) = self.peek() else {
                        return Err(self.err("unterminated escape"));
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let unit = self.hex4()?;
                            out.push(self.finish_utf16(unit)?);
                        }
                        _ => {
                            self.pos -= 1;
                            return Err(self.err("invalid escape"));
                        }
                    }
                    run = self.pos;
                }
                0x00..=0x1f => return Err(self.err("control character in string")),
                _ => self.pos += 1,
            }
        }
    }

    /// Combines a surrogate pair written as two `\u` escapes; an unpaired half becomes U+FFFD.
    fn finish_utf16(&mut self, unit: u32) -> Result<char, ParseError> {
        if (0xd800..0xdc00).contains(&unit) {
            if self.bytes[self.pos..].starts_with(b"\\u") {
                let save = self.pos;
                self.pos += 2;
                let low = self.hex4()?;
                if (0xdc00..0xe000).contains(&low) {
                    let cp = 0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00);
                    return Ok(char::from_u32(cp).unwrap_or('\u{fffd}'));
                }
                self.pos = save; // not a low surrogate: it is parsed again on its own
            }
            return Ok('\u{fffd}');
        }
        Ok(char::from_u32(unit).unwrap_or('\u{fffd}'))
    }

    fn digits(&mut self) -> usize {
        let start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        self.pos - start
    }

    fn number(&mut self) -> Result<Value, ParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.digits();
            }
            _ => return Err(self.err("invalid number")),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if self.digits() == 0 {
                return Err(self.err("invalid number"));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.pos += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return Err(self.err("invalid number"));
            }
        }
        // Correctly rounded like JS; an overflow is ±Infinity there too (serialized as null).
        match self.src[start..self.pos].parse::<f64>() {
            Ok(n) => Ok(Value::Number(n)),
            Err(_) => Err(self.err("invalid number")),
        }
    }
}

/* -------------------------------------------------------------- serialize */

/// ECMAScript `Number::toString` for a finite double.
pub fn write_number(v: f64, out: &mut String) {
    if v == 0.0 {
        out.push('0'); // also -0
        return;
    }
    if v.fract() == 0.0 && v.abs() < 1e15 {
        let _ = write!(out, "{}", v as i64);
        return;
    }
    let mut v = v;
    if v < 0.0 {
        out.push('-');
        v = -v;
    }
    // `{:e}` prints the shortest digits that round-trip: `d[.ddd]e<exp>`.
    let sci = format!("{v:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let k = digits.len() as i32;
    let n = exp.parse::<i32>().unwrap_or(0) + 1;
    if k <= n && n <= 21 {
        out.push_str(&digits);
        for _ in 0..(n - k) {
            out.push('0');
        }
    } else if 0 < n && n <= 21 {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if -6 < n && n <= 0 {
        out.push_str("0.");
        for _ in 0..(-n) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        let e = n - 1;
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if e < 0 { '-' } else { '+' });
        let _ = write!(out, "{}", e.abs());
    }
}

pub fn write_string(s: &str, out: &mut String) {
    out.push('"');
    let mut run = 0;
    for (i, b) in s.bytes().enumerate() {
        let esc: &str = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x0c => "\\f",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x00..=0x1f => {
                out.push_str(&s[run..i]);
                let _ = write!(out, "\\u{b:04x}");
                run = i + 1;
                continue;
            }
            _ => continue,
        };
        out.push_str(&s[run..i]);
        out.push_str(esc);
        run = i + 1;
    }
    out.push_str(&s[run..]);
    out.push('"');
}

pub fn write_value(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) if n.is_finite() => write_number(*n, out),
        Value::Number(_) => out.push_str("null"),
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_value(item, out);
            }
            out.push(']');
        }
        Value::Object(o) => write_object(o, out),
    }
}

pub fn write_object(o: &Object, out: &mut String) {
    out.push('{');
    for (i, (k, item)) in o.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_string(k, out);
        out.push(':');
        write_value(item, out);
    }
    out.push('}');
}

/// JS `String(value)` for a JSON value (template literals, `${reason}`).
pub fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) if n.is_nan() => "NaN".into(),
        Value::Number(n) if n.is_infinite() => if *n > 0.0 { "Infinity" } else { "-Infinity" }.into(),
        Value::Number(n) => {
            let mut s = String::new();
            write_number(*n, &mut s);
            s
        }
        Value::String(s) => s.clone(),
        // Array.prototype.join: null elements print as nothing.
        Value::Array(items) => items.iter().map(|i| if i.is_null() { String::new() } else { js_string(i) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(s: &str) -> String {
        parse(s).unwrap().to_json()
    }

    #[test]
    fn key_order_is_javascript_order() {
        assert_eq!(round(r#"{"b":1,"10":2,"a":3,"2":4,"01":5,"4294967295":6,"0":7}"#), r#"{"0":7,"2":4,"10":2,"b":1,"a":3,"01":5,"4294967295":6}"#);
        // A duplicate keeps its first position and takes the last value.
        assert_eq!(round(r#"{"a":1,"b":2,"a":3}"#), r#"{"a":3,"b":2}"#);
        // The large-object path gives the same order as the small one.
        let mut src = String::from("{");
        for i in (0..40).rev() {
            src.push_str(&format!("\"k{i}\":{i},\"{i}\":{i},"));
        }
        src.push_str("\"k0\":\"last\"}");
        let big = parse(&src).unwrap();
        let keys: Vec<&str> = big.as_object().unwrap().iter().map(|(k, _)| k).collect();
        assert_eq!(&keys[..3], ["0", "1", "2"]);
        assert_eq!(keys[40], "k39");
        assert_eq!(big.get("k0"), Some(&Value::String("last".into())));
    }

    #[test]
    fn numbers_print_like_javascript() {
        for (src, want) in [
            ("1.0", "1"),
            ("-0", "0"),
            ("1e21", "1e+21"),
            ("123456789012345680000", "123456789012345680000"),
            ("12345678901234567890", "12345678901234567000"),
            ("0.000001", "0.000001"),
            ("1e-7", "1e-7"),
            ("1.5e-7", "1.5e-7"),
            ("0.1", "0.1"),
            ("-12.5", "-12.5"),
            ("1e999", "null"),
            ("5e-324", "5e-324"),
            ("1.7976931348623157e308", "1.7976931348623157e+308"),
            ("9007199254740993", "9007199254740992"),
            ("1234567890123456", "1234567890123456"),
            ("100", "100"),
            ("123e-20", "1.23e-18"),
        ] {
            assert_eq!(round(src), want, "{src}");
        }
    }

    #[test]
    fn strings_escape_like_javascript() {
        assert_eq!(round(r#""a\u0000\u001f\"\\\/\b\f\n\r\t\u007f\u2028é😀""#), "\"a\\u0000\\u001f\\\"\\\\/\\b\\f\\n\\r\\t\u{7f}\u{2028}é😀\"");
        assert_eq!(round(r#""\ud83d\ude00""#), "\"😀\"");
        // Unpaired halves cannot exist in UTF-8.
        assert_eq!(round(r#""a\ud83db""#), "\"a\u{fffd}b\"");
        assert_eq!(round(r#""\ude00\ud83d\u0041""#), "\"\u{fffd}\u{fffd}A\"");
    }

    #[test]
    fn rejects_what_json_parse_rejects() {
        for bad in [
            "",
            "{",
            "[1,]",
            "{\"a\":1,}",
            "01",
            "1.",
            ".5",
            "+1",
            "'a'",
            "\"a\nb\"",
            "nul",
            "[1 2]",
            "{\"a\" 1}",
            "{a:1}",
            "1 2",
            "\"\\x41\"",
            "\"\\u12\"",
            "NaN",
            "-",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        let deep = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert!(parse(&deep).is_err());
        let ok = "[".repeat(MAX_DEPTH) + &"]".repeat(MAX_DEPTH);
        assert!(parse(&ok).is_ok());
    }

    #[test]
    fn set_keeps_javascript_order() {
        let mut o = Object::new();
        o.set("b", 1.0);
        o.set("2", 2.0);
        o.set("a", 3.0);
        o.set("1", 4.0);
        o.set("b", 5.0);
        assert_eq!(Value::Object(o).to_json(), r#"{"1":4,"2":2,"b":5,"a":3}"#);
    }

    #[test]
    fn string_coercion() {
        assert_eq!(js_string(&parse(r#"[1,null,"a",[2,3],{"x":1},true]"#).unwrap()), "1,,a,2,3,[object Object],true");
        assert_eq!(js_string(&Value::Number(f64::INFINITY)), "Infinity");
    }
}

use std::collections::BTreeMap;

/// Maximum JSON container nesting depth accepted by the strict parser.
pub const MAX_NESTING_DEPTH: usize = 32;

/// Maximum decoded UTF-8 byte length of a single JSON string literal.
pub const MAX_STRING_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

impl Value {
    pub fn object<I, K>(entries: I) -> Self
    where
        I: IntoIterator<Item = (K, Value)>,
        K: Into<String>,
    {
        let mut map = BTreeMap::new();
        for (k, v) in entries {
            map.insert(k.into(), v);
        }
        Self::Object(map)
    }

    pub fn array<I>(items: I) -> Self
    where
        I: IntoIterator<Item = Value>,
    {
        Self::Array(items.into_iter().collect())
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, Value>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        self.as_u64().and_then(|v| u32::try_from(v).ok())
    }

    pub fn as_i32(&self) -> Option<i32> {
        self.as_i64().and_then(|v| i32::try_from(v).ok())
    }

    pub fn as_usize(&self) -> Option<usize> {
        self.as_u64().and_then(|v| usize::try_from(v).ok())
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }

    /// Serializes this value into compact, single-line UTF-8 JSON (no unescaped `\n` or `\r`).
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Int(n) => out.push_str(&n.to_string()),
            Self::Float(n) => {
                if n.is_finite() {
                    let s = n.to_string();
                    out.push_str(&s);
                    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                        out.push_str(".0");
                    }
                } else {
                    out.push_str("null");
                }
            }
            Self::Str(s) => write_escaped_str(out, s),
            Self::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (i, (k, v)) in map.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_escaped_str(out, k);
                    out.push(':');
                    v.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

pub fn write_escaped_str(out: &mut String, input: &str) {
    out.push('"');
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn escape_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    write_escaped_str(&mut out, input);
    out
}

pub fn parse(input: &str) -> Result<Value, String> {
    parse_with_limits(input, MAX_NESTING_DEPTH, MAX_STRING_BYTES)
}

pub fn parse_with_limits(
    input: &str,
    max_depth: usize,
    max_string_bytes: usize,
) -> Result<Value, String> {
    let mut parser = Parser {
        bytes: input.as_bytes(),
        pos: 0,
        max_depth,
        max_string_bytes,
    };
    parser.skip_ws();
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("trailing data after JSON value".into());
    }
    Ok(val)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
    max_string_bytes: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > self.max_depth {
            return Err(format!(
                "JSON nesting depth exceeds maximum of {}",
                self.max_depth
            ));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.parse_string().map(Value::Str),
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b't') => {
                self.expect_bytes(b"true")?;
                Ok(Value::Bool(true))
            }
            Some(b'f') => {
                self.expect_bytes(b"false")?;
                Ok(Value::Bool(false))
            }
            Some(b'n') => {
                self.expect_bytes(b"null")?;
                Ok(Value::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err("unexpected token in JSON".into()),
        }
    }

    fn expect_bytes(&mut self, lit: &[u8]) -> Result<(), String> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err("unexpected JSON literal".into())
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| "truncated \\u escape".to_string())?;
        if !slice.iter().all(u8::is_ascii_hexdigit) {
            return Err("invalid hex digit in \\u escape".into());
        }
        let s = std::str::from_utf8(slice).map_err(|_| "invalid \\u escape".to_string())?;
        let v = u16::from_str_radix(s, 16).map_err(|_| "invalid hex in \\u escape".to_string())?;
        self.pos += 4;
        Ok(v)
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected string".into());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| "unterminated escape in JSON string".to_string())?;
                self.pos += 1;
                let ch = match esc {
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    b'b' => '\u{08}',
                    b'f' => '\u{0c}',
                    b'n' => '\n',
                    b'r' => '\r',
                    b't' => '\t',
                    b'u' => {
                        let u1 = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&u1) {
                            self.expect_bytes(b"\\u")?;
                            let u2 = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&u2) {
                                return Err("invalid surrogate pair in JSON string".into());
                            }
                            let cp = 0x10000
                                + (((u32::from(u1) - 0xD800) << 10) | (u32::from(u2) - 0xDC00));
                            char::from_u32(cp)
                                .ok_or_else(|| "invalid unicode code point".to_string())?
                        } else if (0xDC00..=0xDFFF).contains(&u1) {
                            return Err("unpaired low surrogate in JSON string".into());
                        } else {
                            char::from_u32(u32::from(u1))
                                .ok_or_else(|| "invalid unicode scalar".to_string())?
                        }
                    }
                    _ => return Err("unknown escape sequence in JSON string".into()),
                };
                if out.len().saturating_add(ch.len_utf8()) > self.max_string_bytes {
                    return Err(format!(
                        "JSON string exceeds maximum length of {} bytes",
                        self.max_string_bytes
                    ));
                }
                out.push(ch);
            } else if b < 0x20 {
                return Err("unescaped control character in JSON string".into());
            } else if b < 0x80 {
                if out.len() + 1 > self.max_string_bytes {
                    return Err(format!(
                        "JSON string exceeds maximum length of {} bytes",
                        self.max_string_bytes
                    ));
                }
                out.push(b as char);
                self.pos += 1;
            } else {
                let end = (self.pos + 4).min(self.bytes.len());
                let window = &self.bytes[self.pos..end];
                let ch = match std::str::from_utf8(window) {
                    Ok(s) => s
                        .chars()
                        .next()
                        .ok_or_else(|| "invalid UTF-8 in JSON string".to_string())?,
                    Err(err) if err.valid_up_to() > 0 => {
                        std::str::from_utf8(&window[..err.valid_up_to()])
                            .map_err(|_| "invalid UTF-8 in JSON string".to_string())?
                            .chars()
                            .next()
                            .ok_or_else(|| "invalid UTF-8 in JSON string".to_string())?
                    }
                    Err(_) => return Err("invalid UTF-8 in JSON string".into()),
                };
                if out.len().saturating_add(ch.len_utf8()) > self.max_string_bytes {
                    return Err(format!(
                        "JSON string exceeds maximum length of {} bytes",
                        self.max_string_bytes
                    ));
                }
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err("leading zeros are not allowed in JSON numbers".into());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid JSON number".into()),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid JSON fraction".into());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid JSON exponent".into());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 in number".to_string())?;
        if !is_float && let Ok(i) = s.parse::<i64>() {
            return Ok(Value::Int(i));
        }
        let n = s
            .parse::<f64>()
            .map_err(|_| "number out of range".to_string())?;
        if !n.is_finite() {
            return Err("non-finite JSON number".into());
        }
        Ok(Value::Float(n))
    }

    fn parse_array(&mut self, depth: usize) -> Result<Value, String> {
        if depth > self.max_depth {
            return Err(format!(
                "JSON nesting depth exceeds maximum of {}",
                self.max_depth
            ));
        }
        self.pos += 1;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                _ => return Err("expected ',' or ']' in JSON array".into()),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Value, String> {
        if depth > self.max_depth {
            return Err(format!(
                "JSON nesting depth exceeds maximum of {}",
                self.max_depth
            ));
        }
        self.pos += 1;
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("expected ':' in JSON object".into());
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(map));
                }
                _ => return Err("expected ',' or '}' in JSON object".into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_primitives_objects_arrays_and_unicode() {
        let raw = r#"{"a":1,"b":-42,"c":1.25,"d":true,"e":false,"f":null,"g":[1,2,"hi\n\"\\"],"h":"\uD83D\uDE00"}"#;
        let val = parse(raw).unwrap();
        let obj = val.as_object().unwrap();
        assert_eq!(obj["a"], Value::Int(1));
        assert_eq!(obj["b"], Value::Int(-42));
        assert_eq!(obj["c"], Value::Float(1.25));
        assert_eq!(obj["d"], Value::Bool(true));
        assert_eq!(obj["e"], Value::Bool(false));
        assert_eq!(obj["f"], Value::Null);
        assert_eq!(obj["h"].as_str(), Some("😀"));
        let serialized = val.to_json();
        assert!(!serialized.contains('\n'));
        assert!(!serialized.contains('\r'));
        assert_eq!(parse(&serialized).unwrap(), val);
    }

    #[test]
    fn rejects_malformed_deep_and_oversized_json() {
        for bad in [
            "",
            "{",
            "{\"a\":1,}",
            "[1,2,]",
            "01",
            "-01",
            "1.",
            "1e",
            "1e999999",
            "\"unterminated",
            "\"raw\nnewline\"",
            "\"\\uD800\"",
            "\"\\uDC00\"",
            "\"\\uD800\\u0041\"",
            "\"\\x41\"",
            "{} trailing",
            "true false",
        ] {
            assert!(parse(bad).is_err(), "should reject: {bad}");
        }

        // Deep nesting above MAX_NESTING_DEPTH must be rejected.
        let deep = format!(
            "{}1{}",
            "[".repeat(MAX_NESTING_DEPTH + 1),
            "]".repeat(MAX_NESTING_DEPTH + 1)
        );
        assert!(parse(&deep).is_err());

        // Exact depth at MAX_NESTING_DEPTH succeeds.
        let ok_depth = format!(
            "{}1{}",
            "[".repeat(MAX_NESTING_DEPTH),
            "]".repeat(MAX_NESTING_DEPTH)
        );
        assert!(parse(&ok_depth).is_ok());

        // Oversized string rejected.
        let too_long = format!("\"{}\"", "a".repeat(128));
        assert!(parse_with_limits(&too_long, 32, 64).is_err());
    }

    #[test]
    fn non_ascii_large_strings_and_1mib_line_parse_in_linear_time() {
        use std::time::{Duration, Instant};

        // 512 KiB exact non-ASCII string (2-byte 'é' * 262_144 = 524_288 bytes == MAX_STRING_BYTES).
        let payload_2b = "é".repeat(MAX_STRING_BYTES / 2);
        let input_512k = format!("\"{payload_2b}\"");
        let t0 = Instant::now();
        let parsed = parse(&input_512k).expect("512 KiB non-ASCII string should parse");
        let elapsed_512k = t0.elapsed();
        assert_eq!(parsed.as_str().map(str::len), Some(MAX_STRING_BYTES));
        assert!(
            elapsed_512k < Duration::from_secs(1),
            "512 KiB non-ASCII string took {elapsed_512k:?} (expected < 1s)"
        );

        // Also check 3-byte ('中') and 4-byte ('😀') UTF-8 characters.
        let mixed = format!("\"{}{}\"", "中".repeat(50_000), "😀".repeat(50_000));
        let parsed_mixed = parse(&mixed).expect("3-byte and 4-byte UTF-8 should parse");
        assert_eq!(
            parsed_mixed.as_str().map(str::len),
            Some(50_000 * 3 + 50_000 * 4)
        );

        // ~1 MiB line (two ~500 KiB non-ASCII strings in an array, total 1,024,005 bytes < 1 MiB).
        let half = "é".repeat(256_000);
        let input_1m = format!("[\"{half}\",\"{half}\"]");
        assert!(input_1m.len() <= 1024 * 1024);
        let t1 = Instant::now();
        let parsed_1m = parse(&input_1m).expect("1 MiB non-ASCII JSON line should parse");
        let elapsed_1m = t1.elapsed();
        let arr = parsed_1m.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0].as_str().map(str::len), Some(512_000));
        assert_eq!(arr[1].as_str().map(str::len), Some(512_000));
        assert!(
            elapsed_1m < Duration::from_secs(1),
            "1 MiB non-ASCII JSON line took {elapsed_1m:?} (expected < 1s)"
        );
        eprintln!(
            "screenz-mcp json linear-time test: 512 KiB={elapsed_512k:?}, 1 MiB={elapsed_1m:?}"
        );
    }
}

use std::collections::BTreeMap;

/// Escapes a string as a JSON string literal (including surrounding double quotes).
pub fn escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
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
    out
}

pub fn format_scale(scale: Option<f64>) -> String {
    match scale {
        Some(s) if s.is_finite() => {
            let formatted = format!("{s:.2}");
            let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
            if trimmed.contains('.') {
                trimmed.to_string()
            } else {
                format!("{trimmed}.0")
            }
        }
        _ => "null".to_string(),
    }
}

pub fn format_origin(origin: Option<[i32; 2]>) -> String {
    match origin {
        Some([x, y]) => format!("[{x},{y}]"),
        None => "null".to_string(),
    }
}

pub fn format_opt_str(s: Option<&str>) -> String {
    match s {
        Some(v) => escape(v),
        None => "null".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

impl Value {
    pub fn as_object(&self) -> Option<&BTreeMap<String, Value>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Self::Number(n) if n.is_finite() && *n >= 0.0 && *n <= f64::from(u32::MAX) => {
                let v = *n as u32;
                (f64::from(v) == *n).then_some(v)
            }
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Number(n)
                if n.is_finite() && *n >= f64::from(i32::MIN) && *n <= f64::from(i32::MAX) =>
            {
                let v = *n as i32;
                (f64::from(v) == *n).then_some(v)
            }
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }
}

pub fn parse(input: &str) -> Result<Value, String> {
    let mut parser = Parser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("trailing bytes in JSON".into());
    }
    Ok(val)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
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
        if depth > 32 {
            return Err("JSON nesting too deep".into());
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
            Some(b'-' | b'0'..=b'9') => self.parse_number().map(Value::Number),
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
                    .ok_or_else(|| "unterminated escape".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let u1 = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&u1) {
                            self.expect_bytes(b"\\u")?;
                            let u2 = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&u2) {
                                return Err("invalid surrogate pair".into());
                            }
                            let cp = 0x10000
                                + (((u32::from(u1) - 0xD800) << 10) | (u32::from(u2) - 0xDC00));
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "invalid unicode code point".to_string())?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u32::from(u1))
                                .ok_or_else(|| "invalid unicode scalar".to_string())?;
                            out.push(ch);
                        }
                    }
                    _ => return Err("unknown JSON escape".into()),
                }
            } else if b < 0x20 {
                return Err("unescaped control character in JSON string".into());
            } else if b < 0x80 {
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
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_number(&mut self) -> Result<f64, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid JSON number".into()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("invalid JSON fraction".into());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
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
        let n = s
            .parse::<f64>()
            .map_err(|_| "number out of range".to_string())?;
        if !n.is_finite() {
            return Err("non-finite JSON number".into());
        }
        Ok(n)
    }

    fn parse_array(&mut self, depth: usize) -> Result<Value, String> {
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
    fn round_trips_objects_arrays_and_unicode_escapes() {
        let raw = r#"{"id":"agent-1","origin":[-1920,40],"width":1920,"height":1080,"scale":1.5,"source":"Doc \"A\" \\ \u001b \uD83D\uDE00","note":null}"#;
        let val = parse(raw).unwrap();
        let obj = val.as_object().unwrap();
        assert_eq!(obj["id"].as_str(), Some("agent-1"));
        assert_eq!(obj["width"].as_u32(), Some(1920));
        assert_eq!(obj["scale"].as_f64(), Some(1.5));
        assert_eq!(obj["origin"].as_array().unwrap()[0].as_i32(), Some(-1920));
        assert_eq!(obj["origin"].as_array().unwrap()[1].as_i32(), Some(40));
        assert_eq!(obj["source"].as_str(), Some("Doc \"A\" \\ \x1b 😀"));
        assert_eq!(obj["note"], Value::Null);
    }

    #[test]
    fn non_ascii_large_strings_and_1mib_line_parse_in_linear_time() {
        use std::time::{Duration, Instant};

        let payload_512k = "é".repeat(262_144);
        let input_512k = format!("\"{payload_512k}\"");
        let t0 = Instant::now();
        let parsed = parse(&input_512k).expect("512 KiB non-ASCII string should parse");
        let elapsed_512k = t0.elapsed();
        assert_eq!(parsed.as_str().map(str::len), Some(512 * 1024));
        assert!(
            elapsed_512k < Duration::from_secs(1),
            "512 KiB non-ASCII string took {elapsed_512k:?} (expected < 1s)"
        );

        let half = "é".repeat(256_000);
        let input_1m = format!("[\"{half}\",\"{half}\"]");
        let t1 = Instant::now();
        let parsed_1m = parse(&input_1m).expect("1 MiB non-ASCII line should parse");
        let elapsed_1m = t1.elapsed();
        assert_eq!(parsed_1m.as_array().unwrap().len(), 2);
        assert!(
            elapsed_1m < Duration::from_secs(1),
            "1 MiB non-ASCII line took {elapsed_1m:?} (expected < 1s)"
        );
        eprintln!(
            "screenz-cli json linear-time test: 512 KiB={elapsed_512k:?}, 1 MiB={elapsed_1m:?}"
        );
    }
}

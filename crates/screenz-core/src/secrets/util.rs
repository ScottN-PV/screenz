//! Shared byte-level helpers for secret scanning.

use super::SecretKind;

#[inline]
pub(crate) const fn is_ascii_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

#[inline]
pub(crate) const fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
pub(crate) const fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

#[inline]
pub(crate) const fn is_base64_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'+' || b == b'/'
}

#[inline]
pub(crate) const fn is_base64url_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

#[inline]
pub(crate) const fn is_bearer_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
}

#[inline]
pub(crate) const fn is_ascii_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

#[inline]
pub(crate) const fn is_upper_alnum(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

/// Returns `true` when byte index `pos` is immediately preceded by an escaped separator
/// (`\n`, `\r`, `\t`, `%XX`, `\uXXXX`) or by `_` not preceded by a base62 run of 20+ (N5).
/// Strictly O(1) (at most 20 bytes look-back).
#[inline]
pub(crate) fn has_escaped_or_underscore_boundary_before(bytes: &[u8], pos: usize) -> bool {
    if pos == 0 {
        return true;
    }
    let prev = bytes[pos - 1];
    // Literal `\n`, `\r`, `\t`
    if pos >= 2 && bytes[pos - 2] == b'\\' && matches!(prev, b'n' | b'r' | b't') {
        return true;
    }
    // Percent-encoded separator `%XX` (e.g. `%3D`, `%20`, `%22`)
    if pos >= 3
        && bytes[pos - 3] == b'%'
        && bytes[pos - 2].is_ascii_hexdigit()
        && prev.is_ascii_hexdigit()
    {
        return true;
    }
    // Unicode escape `\uXXXX` (e.g. `\u003d`)
    if pos >= 6
        && bytes[pos - 6] == b'\\'
        && bytes[pos - 5] == b'u'
        && bytes[pos - 4..pos].iter().all(|b| b.is_ascii_hexdigit())
    {
        return true;
    }
    // Underscore `_` when what precedes `_` is NOT a base62 run of 20+ (e.g. `_ghp_...`, `KEY_ghp_...`).
    if prev == b'_' {
        let mut run = 0usize;
        let mut i = pos - 1;
        while i > 0 && run < 20 && bytes[i - 1].is_ascii_alphanumeric() {
            run += 1;
            i -= 1;
        }
        return run < 20;
    }
    false
}

/// Returns true when byte index `pos` is not immediately preceded by `[A-Za-z0-9_]`,
/// or is preceded by a recognized escaped/underscore boundary (N5).
#[inline]
pub(crate) fn has_word_boundary_before(bytes: &[u8], pos: usize) -> bool {
    pos == 0
        || !is_word_char(bytes[pos - 1])
        || has_escaped_or_underscore_boundary_before(bytes, pos)
}

/// Returns true when byte index `pos` is not immediately followed by `[A-Za-z0-9_]`,
/// or is followed by a trailing `_` not continued by `[A-Za-z0-9]` (e.g., markdown `_KEY_`).
#[inline]
pub(crate) fn has_word_boundary_after(bytes: &[u8], pos: usize) -> bool {
    pos >= bytes.len()
        || !is_word_char(bytes[pos])
        || (bytes[pos] == b'_'
            && (pos + 1 >= bytes.len() || !bytes[pos + 1].is_ascii_alphanumeric()))
}

/// Returns true when byte index `pos` is not immediately preceded by `[A-Za-z0-9_-]`,
/// or is preceded by a recognized escaped/underscore boundary (N5).
#[inline]
pub(crate) fn has_token_boundary_before(bytes: &[u8], pos: usize) -> bool {
    pos == 0
        || !is_token_char(bytes[pos - 1])
        || has_escaped_or_underscore_boundary_before(bytes, pos)
}

/// Case-insensitive ASCII prefix match at `pos`.
#[inline]
pub(crate) fn starts_with_ignore_ascii_case(bytes: &[u8], pos: usize, needle: &[u8]) -> bool {
    if pos + needle.len() > bytes.len() {
        return false;
    }
    bytes[pos..pos + needle.len()].eq_ignore_ascii_case(needle)
}

/// Exact byte prefix match at `pos`.
#[inline]
pub(crate) fn starts_with_bytes(bytes: &[u8], pos: usize, needle: &[u8]) -> bool {
    pos + needle.len() <= bytes.len() && &bytes[pos..pos + needle.len()] == needle
}

/// Scans a contiguous run of bytes matching `pred` starting at `pos`, up to `max_len`.
#[inline]
pub(crate) fn scan_while(bytes: &[u8], pos: usize, max_len: usize, pred: fn(u8) -> bool) -> usize {
    let limit = bytes.len().min(pos.saturating_add(max_len));
    let mut i = pos;
    while i < limit && pred(bytes[i]) {
        i += 1;
    }
    i
}

/// Linear-time memoization for E1 unclosed quotes and E2 backslash-continued logical lines.
#[derive(Default)]
pub(crate) struct E1Memo {
    pub(crate) no_dq_until: usize,
    pub(crate) e2_start: usize,
    pub(crate) e2_end: usize,
    pub(crate) e2_trimmed_end: usize,
}

/// Counts consecutive bytes equal to `target` immediately before `pos`.
#[inline]
pub(crate) fn count_preceding(bytes: &[u8], pos: usize, target: u8) -> usize {
    let mut c = 0usize;
    let mut i = pos;
    while i > 0 && bytes[i - 1] == target {
        c += 1;
        i -= 1;
    }
    c
}

/// Rounds `pos` down to a valid UTF-8 character boundary within `text`.
#[inline]
pub(crate) fn floor_char_boundary(text: &str, mut pos: usize) -> usize {
    if pos >= text.len() {
        return text.len();
    }
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// Rule E1 closing-quote finder: scans from `quote_pos + 1` up to `limit` (stopping at
/// `\r`/`\n`) for a `"` preceded by an even number of backslashes and an even number of
/// backticks, not part of a doubled `""` escape inside a non-empty value, and followed by
/// `, } ] ) ;`, horizontal whitespace, or line/input end.
pub(crate) fn find_e1_close(bytes: &[u8], quote_pos: usize, limit: usize) -> Option<usize> {
    let val_start = quote_pos + 1;
    let end = bytes.len().min(limit);
    let mut p = val_start;
    while p < end {
        let c = bytes[p];
        if matches!(c, b'\r' | b'\n') {
            return None;
        }
        if c == b'"' {
            if count_preceding(bytes, p, b'\\') % 2 == 1 {
                p += 1;
                continue;
            }
            if count_preceding(bytes, p, b'`') % 2 == 1 {
                p += 1;
                continue;
            }
            if p > val_start && p + 1 < end && bytes[p + 1] == b'"' {
                p += 2;
                continue;
            }
            let next_ok = if p + 1 >= bytes.len() {
                true
            } else {
                match bytes[p + 1] {
                    b' ' | b'\t' | b'\r' | b'\n' => true,
                    b',' => {
                        p + 2 >= bytes.len()
                            || matches!(
                                bytes[p + 2],
                                b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'}' | b']' | b')'
                            )
                    }
                    b'}' | b']' | b')' | b';' => {
                        p + 2 >= bytes.len()
                            || matches!(
                                bytes[p + 2],
                                b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']' | b')' | b';'
                            )
                    }
                    _ => false,
                }
            };
            if next_ok {
                return Some(p);
            }
        }
        p += 1;
    }
    None
}

/// Rule E2 extent: scans from `val_start` to the end of the logical line (`\r`/`\n`/EOF),
/// following trailing backslash line continuations (`\\\n` or `\\\r\n`).
///
/// Uses `memo` to cache the most recently computed logical line `[e2_start..=e2_end]` so
/// multiple candidates inside the same backslash-continued logical line run in O(1) total
/// extra work across the buffer.
pub(crate) fn compute_e2_extent(
    bytes: &[u8],
    val_start: usize,
    memo: &mut E1Memo,
) -> (usize, usize) {
    if memo.e2_end > 0 && val_start >= memo.e2_start && val_start <= memo.e2_end {
        let mask_end = memo.e2_trimmed_end.max(val_start);
        return (mask_end, memo.e2_end);
    }
    let len = bytes.len();
    let mut p = val_start;
    while p < len {
        if memo.e2_end > 0 && p >= memo.e2_start && p <= memo.e2_end {
            memo.e2_start = val_start;
            let mask_end = memo.e2_trimmed_end.max(val_start);
            return (mask_end, memo.e2_end);
        }
        let c = bytes[p];
        if c == b'\\' {
            if p + 1 < len && bytes[p + 1] == b'\n' {
                p += 2;
                continue;
            }
            if p + 2 < len && bytes[p + 1] == b'\r' && bytes[p + 2] == b'\n' {
                p += 3;
                continue;
            }
        }
        if matches!(c, b'\r' | b'\n') {
            break;
        }
        p += 1;
    }
    let next_cursor = p;
    let mut mask_end = p;
    while mask_end > val_start && matches!(bytes[mask_end - 1], b' ' | b'\t') {
        mask_end -= 1;
    }
    memo.e2_start = val_start;
    memo.e2_end = next_cursor;
    memo.e2_trimmed_end = mask_end;
    (mask_end, next_cursor)
}

/// Computes the generic-secret mask extent `(mask_start, mask_end, next_cursor)` for an
/// accepted candidate starting at `val_start` on a line ending at `line_end`.
///
/// - **E1**: if `val_start` starts with a single `"` (not `"""`) and has a matching E1
///   closing quote on the same line, masks the content inside the quotes (`val_start+1..close_q`).
/// - **E2**: every other case (or an unclosed `"`) masks from `val_start` to the end of the
///   line (following backslash continuations, trailing whitespace trimmed).
pub(crate) fn compute_extent(
    bytes: &[u8],
    val_start: usize,
    line_end: usize,
    memo: &mut E1Memo,
) -> (usize, usize, usize) {
    let is_triple_dq = val_start + 2 < bytes.len()
        && bytes[val_start] == b'"'
        && bytes[val_start + 1] == b'"'
        && bytes[val_start + 2] == b'"';
    if val_start < bytes.len()
        && bytes[val_start] == b'"'
        && !is_triple_dq
        && val_start >= memo.no_dq_until
    {
        if let Some(close_q) = find_e1_close(bytes, val_start, line_end) {
            return (val_start + 1, close_q, close_q + 1);
        }
        memo.no_dq_until = memo.no_dq_until.max(line_end);
    }
    let (mask_end, next_cursor) = compute_e2_extent(bytes, val_start, memo);
    (val_start, mask_end, next_cursor)
}

/// Scans a contiguous run of bytes matching `pred` starting at `pos` with no length cap.
#[inline]
pub(crate) fn scan_while_unbounded(bytes: &[u8], pos: usize, pred: fn(u8) -> bool) -> usize {
    let mut i = pos;
    while i < bytes.len() && pred(bytes[i]) {
        i += 1;
    }
    i
}

/// Decodes a base64url segment (without padding) into `out`. Returns `false` if invalid.
pub(crate) fn decode_base64url(input: &[u8], out: &mut Vec<u8>) -> bool {
    if input.is_empty() || input.len() % 4 == 1 {
        return false;
    }
    out.clear();
    out.reserve((input.len() * 3) / 4);

    let mut i = 0;
    while i + 4 <= input.len() {
        let Some(a) = b64url_val(input[i]) else {
            return false;
        };
        let Some(b) = b64url_val(input[i + 1]) else {
            return false;
        };
        let Some(c) = b64url_val(input[i + 2]) else {
            return false;
        };
        let Some(d) = b64url_val(input[i + 3]) else {
            return false;
        };
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
        i += 4;
    }

    match input.len() - i {
        0 => true,
        2 => {
            let (Some(a), Some(b)) = (b64url_val(input[i]), b64url_val(input[i + 1])) else {
                return false;
            };
            out.push((a << 2) | (b >> 4));
            true
        }
        3 => {
            let (Some(a), Some(b), Some(c)) = (
                b64url_val(input[i]),
                b64url_val(input[i + 1]),
                b64url_val(input[i + 2]),
            ) else {
                return false;
            };
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            true
        }
        _ => false,
    }
}

#[inline]
const fn b64url_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

/// Validates that `bytes` is a JSON object containing a top-level `"alg"` string field,
/// and reports whether a non-empty `"enc"` string field (RFC 7516 JWE) is also present.
///
/// Runs in a single linear pass with bounded nesting depth.
pub(crate) fn json_header_flags(bytes: &[u8]) -> Option<(bool, bool)> {
    let mut i = skip_json_ws(bytes, 0);
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    i += 1;

    let mut found_alg = false;
    let mut found_enc = false;
    let mut expect_first = true;

    loop {
        i = skip_json_ws(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'}' {
            i = skip_json_ws(bytes, i + 1);
            return (i == bytes.len()).then_some((found_alg, found_enc));
        }
        if !expect_first {
            if bytes[i] != b',' {
                return None;
            }
            i = skip_json_ws(bytes, i + 1);
        }
        expect_first = false;

        let (key_start, key_end, next_i) = parse_json_string(bytes, i)?;
        i = skip_json_ws(bytes, next_i);
        if i >= bytes.len() || bytes[i] != b':' {
            return None;
        }
        i = skip_json_ws(bytes, i + 1);

        let key = &bytes[key_start..key_end];
        if key == b"alg" {
            let (val_start, val_end, val_next) = parse_json_string(bytes, i)?;
            if val_end > val_start {
                found_alg = true;
            }
            i = val_next;
        } else if key == b"enc" {
            let (val_start, val_end, val_next) = parse_json_string(bytes, i)?;
            if val_end > val_start {
                found_enc = true;
            }
            i = val_next;
        } else {
            i = skip_json_value(bytes, i, 0)?;
        }
    }
}

pub(crate) fn json_header_has_alg(bytes: &[u8]) -> bool {
    json_header_flags(bytes).is_some_and(|(alg, _)| alg)
}

#[inline]
fn skip_json_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn parse_json_string(bytes: &[u8], start: usize) -> Option<(usize, usize, usize)> {
    if start >= bytes.len() || bytes[start] != b'"' {
        return None;
    }
    let content_start = start + 1;
    let mut i = content_start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some((content_start, i, i + 1));
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return None;
            }
            if bytes[i] == b'u' {
                if i + 4 >= bytes.len() {
                    return None;
                }
                if !bytes[i + 1..i + 5].iter().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                i += 5;
                continue;
            }
            if !matches!(
                bytes[i],
                b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't'
            ) {
                return None;
            }
            i += 1;
            continue;
        }
        if b < 0x20 {
            return None;
        }
        i += 1;
    }
    None
}

fn skip_json_value(bytes: &[u8], start: usize, depth: usize) -> Option<usize> {
    if depth > 8 || start >= bytes.len() {
        return None;
    }
    match bytes[start] {
        b'"' => parse_json_string(bytes, start).map(|(_, _, next)| next),
        b'{' => {
            let mut i = start + 1;
            let mut first = true;
            loop {
                i = skip_json_ws(bytes, i);
                if i >= bytes.len() {
                    return None;
                }
                if bytes[i] == b'}' {
                    return Some(i + 1);
                }
                if !first {
                    if bytes[i] != b',' {
                        return None;
                    }
                    i = skip_json_ws(bytes, i + 1);
                }
                first = false;
                let (_, _, next) = parse_json_string(bytes, i)?;
                i = skip_json_ws(bytes, next);
                if i >= bytes.len() || bytes[i] != b':' {
                    return None;
                }
                i = skip_json_ws(bytes, i + 1);
                i = skip_json_value(bytes, i, depth + 1)?;
            }
        }
        b'[' => {
            let mut i = start + 1;
            let mut first = true;
            loop {
                i = skip_json_ws(bytes, i);
                if i >= bytes.len() {
                    return None;
                }
                if bytes[i] == b']' {
                    return Some(i + 1);
                }
                if !first {
                    if bytes[i] != b',' {
                        return None;
                    }
                    i = skip_json_ws(bytes, i + 1);
                }
                first = false;
                i = skip_json_value(bytes, i, depth + 1)?;
            }
        }
        b't' => starts_with_bytes(bytes, start, b"true").then_some(start + 4),
        b'f' => starts_with_bytes(bytes, start, b"false").then_some(start + 5),
        b'n' => starts_with_bytes(bytes, start, b"null").then_some(start + 4),
        b'-' | b'0'..=b'9' => {
            let mut i = start;
            if bytes[i] == b'-' {
                i += 1;
                if i >= bytes.len() || !bytes[i].is_ascii_digit() {
                    return None;
                }
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
                if i >= bytes.len() || !bytes[i].is_ascii_digit() {
                    return None;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
                i += 1;
                if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
                    i += 1;
                }
                if i >= bytes.len() || !bytes[i].is_ascii_digit() {
                    return None;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            Some(i)
        }
        _ => None,
    }
}

/// Returns true if `val` looks like an obvious placeholder, redacted marker, or template.
pub(crate) fn is_placeholder_value(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return true;
    }

    let bytes = trimmed.as_bytes();

    // Already-masked output from mask_secrets: must be EXACTLY one `[secret:<known_kind>]`.
    if is_masked_marker(bytes) {
        return true;
    }

    // Wrapped template or redacted markers: <...>, [...], {...}, ${...}, {{...}}, %...%, $(...)
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'<' && last == b'>') || (first == b'%' && last == b'%' && bytes.len() >= 3) {
            let inner = &bytes[1..bytes.len() - 1];
            if !inner.is_empty()
                && inner
                    .iter()
                    .all(|&b| is_word_char(b) || matches!(b, b'-' | b'.' | b':' | b' ' | b'/'))
            {
                return true;
            }
        }
        // Bracketed placeholders like `[redacted]` / `[REDACTED]` / `[your_key]`,
        // excluding `[secret:<unknown>]` so unknown markers do not suppress masking.
        if first == b'[' && last == b']' && !bytes.starts_with(b"[secret:") {
            let inner = &bytes[1..bytes.len() - 1];
            if inner.iter().all(|&b| {
                is_word_char(b) || matches!(b, b'-' | b'.' | b':' | b' ' | b'"' | b'\'' | b',')
            }) {
                return true;
            }
        }
        // Rust format-string template like `\n{}` or `\n{text}`.
        if bytes.starts_with(b"\\n{")
            && last == b'}'
            && bytes[3..bytes.len() - 1]
                .iter()
                .all(|&b| is_word_char(b) || matches!(b, b':' | b'?'))
        {
            return true;
        }
        if first == b'{'
            && last == b'}'
            && bytes.len() >= 3
            && bytes[1..bytes.len() - 1]
                .iter()
                .all(|&b| is_word_char(b) || matches!(b, b'-' | b'.' | b':' | b'?' | b' '))
        {
            return true;
        }
        if bytes.len() >= 4
            && ((bytes.starts_with(b"${") && last == b'}')
                || (bytes.starts_with(b"$(") && last == b')')
                || (bytes.starts_with(b"{{") && bytes.ends_with(b"}}")))
        {
            return true;
        }
    }

    // Bare environment variable reference like `$API_KEY` or `$DB_PASSWORD` (C19: only
    // when the complete value is all uppercase/digits/underscore, so `$uperSecret99` is
    // NOT mistaken for an env variable).
    if bytes.len() >= 2
        && bytes[0] == b'$'
        && (bytes[1].is_ascii_uppercase() || bytes[1] == b'_')
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return true;
    }

    // Single repeated character (e.g. "********", "xxxxxxxx", "00000000")
    // or all masking bullets/asterisks/x/question marks.
    if bytes.len() == 1 {
        return true;
    }
    let may_be_single_repeat = bytes[0] >= 0x80 || bytes[0] == bytes[1];
    if may_be_single_repeat {
        let mut chars = trimmed.chars();
        if let Some(first_ch) = chars.next()
            && chars.all(|c| c == first_ch)
        {
            return true;
        }
    }
    let may_be_mask_chars =
        bytes[0] >= 0x80 || matches!(bytes[0], b'*' | b'x' | b'X' | b'?' | b'.');
    if may_be_mask_chars
        && trimmed
            .chars()
            .all(|c| matches!(c, '*' | '•' | '●' | '∗' | 'x' | 'X' | '?' | '.'))
    {
        return true;
    }

    // Case-insensitive exact placeholder words and common prefixes/suffixes (all <= 128 bytes),
    // using a stack buffer to avoid heap allocation on hot paths.
    if bytes.len() > 128 {
        return false;
    }
    let mut lower_buf = [0u8; 128];
    let n = bytes.len();
    for i in 0..n {
        lower_buf[i] = bytes[i].to_ascii_lowercase();
    }
    let lower = &lower_buf[..n];

    let mut s_start = 0usize;
    let mut s_end = n;
    while s_start < s_end && matches!(lower[s_start], b'_' | b'-' | b' ') {
        s_start += 1;
    }
    while s_end > s_start && matches!(lower[s_end - 1], b'_' | b'-' | b' ') {
        s_end -= 1;
    }
    let stripped = &lower[s_start..s_end];

    if (3..=19).contains(&stripped.len())
        && stripped
            .iter()
            .all(|&b| b.is_ascii_lowercase() || matches!(b, b'_' | b'-'))
    {
        const EXACT_PLACEHOLDERS: &[&[u8]] = &[
            b"true",
            b"false",
            b"null",
            b"none",
            b"nil",
            b"nan",
            b"undefined",
            b"empty",
            b"blank",
            b"default",
            b"unknown",
            b"redacted",
            b"masked",
            b"hidden",
            b"omitted",
            b"stripped",
            b"removed",
            b"scrubbed",
            b"disabled",
            b"enabled",
            b"optional",
            b"required",
            b"value",
            b"password",
            b"passwd",
            b"pass",
            b"pwd",
            b"secret",
            b"token",
            b"apikey",
            b"api_key",
            b"api-key",
            b"access_key",
            b"access-key",
            b"private_key",
            b"private-key",
            b"client_secret",
            b"client-secret",
            b"changeme",
            b"change_me",
            b"change-me",
            b"replaceme",
            b"replace_me",
            b"replace-me",
            b"placeholder",
            b"example",
            b"sample",
            b"dummy",
            b"testing",
            b"test",
            b"test_value",
            b"test_token",
            b"test_secret",
            b"test_key",
            b"fake_token",
            b"fake_secret",
            b"fake_key",
            b"mock_token",
            b"not_set",
            b"not-set",
            b"todo",
            b"fixme",
            b"tbd",
            b"your_password",
            b"your-password",
            b"your_secret",
            b"your-secret",
            b"your_token",
            b"your-token",
            b"your_api_key",
            b"your-api-key",
            b"secret_key",
            b"secret-key",
            b"my_password",
            b"my-password",
            b"my_secret",
            b"my-secret",
            b"my_token",
            b"my-token",
            b"my_api_key",
            b"my-api-key",
        ];
        if EXACT_PLACEHOLDERS.contains(&stripped) {
            return true;
        }
    }

    if matches!(
        lower[0],
        b'y' | b'e' | b'i' | b'r' | b'p' | b'a' | b's' | b'f' | b'c' | b'd' | b'm'
    ) {
        const PREFIX_PLACEHOLDERS: &[&[u8]] = &[
            b"your_",
            b"your-",
            b"your ",
            b"enter_",
            b"enter-",
            b"enter ",
            b"insert_",
            b"insert-",
            b"insert ",
            b"replace_",
            b"replace-",
            b"replace ",
            b"put_your",
            b"put-your",
            b"add_your",
            b"add-your",
            b"set_your",
            b"set-your",
            b"fill_in",
            b"fill-in",
            b"changeme",
            b"change_me",
            b"change-me",
            b"placeholder",
            b"example_",
            b"example-",
            b"sample_",
            b"sample-",
            b"dummy_",
            b"dummy-",
            b"redacted",
            b"masked_",
            b"masked-",
        ];
        if PREFIX_PLACEHOLDERS.iter().any(|p| lower.starts_with(p)) {
            return true;
        }
    }

    if matches!(lower[n - 1], b'e' | b'r' | b'd') {
        const SUFFIX_PLACEHOLDERS: &[&[u8]] = &[
            b"_here",
            b"-here",
            b"_placeholder",
            b"-placeholder",
            b"_example",
            b"-example",
            b"_redacted",
            b"-redacted",
        ];
        if SUFFIX_PLACEHOLDERS.iter().any(|s| lower.ends_with(s)) {
            return true;
        }
    }
    false
}

/// Checks if `bytes` is exactly one `[secret:<known_kind>]` mask marker produced by
/// `mask_secrets`. A marker embedded inside a longer value or with an unknown kind
/// returns `false`.
pub(crate) fn is_masked_marker(bytes: &[u8]) -> bool {
    if bytes.len() <= 9 || !bytes.starts_with(b"[secret:") || bytes[bytes.len() - 1] != b']' {
        return false;
    }
    let Ok(kind_str) = core::str::from_utf8(&bytes[8..bytes.len() - 1]) else {
        return false;
    };
    SecretKind::from_name(kind_str).is_some()
}

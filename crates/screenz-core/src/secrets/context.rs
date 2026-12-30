//! Structured-context High/Medium secret detectors:
//! - PEM / PGP private key blocks and PuTTY `.ppk` files
//! - Azure Storage `AccountKey` (connection string & JSON/YAML), `SharedAccessKey`, and SAS `sig=`
//! - AWS `X-Amz-Signature=` presigned URL signatures
//! - URL passwords (`scheme://user:PASSWORD@host`)
//! - HTTP `(Proxy-)?Authorization` headers (multi-scheme, AWS4 SigV4, escaped JSON) and
//!   standalone Medium `Bearer <token>`

use super::util::{
    count_preceding, has_token_boundary_before, has_word_boundary_before, is_ascii_hex,
    is_base64_char, is_bearer_char, is_placeholder_value, is_word_char, scan_while,
    scan_while_unbounded, starts_with_bytes, starts_with_ignore_ascii_case,
};
use super::{Confidence, Finding, SecretKind};

/// Per-URL-token memo for Azure SAS `sig=` context (`?sv=`/`&sv=`/`?se=`/`&se=`/`?sp=`/`&sp=`).
/// Guarantees each URL token is scanned at most once across the entire input.
#[derive(Default)]
pub(crate) struct SasMemo {
    tok_start: usize,
    tok_end: usize,
    has_sas_ctx: bool,
}

/// PEM / PGP private key block: `-----BEGIN <label> PRIVATE KEY-----`
/// (including `PGP PRIVATE KEY BLOCK`).
///
/// Phase A searches up to 16 KiB for a matching `-----END ... PRIVATE KEY-----`
/// (stopping at any next `-----BEGIN `), covering all intermediate formatting
/// Single-pass PEM private key detector (D2 + N3):
///
/// After `-----BEGIN <LABEL>-----` (where `<LABEL>` contains `PRIVATE KEY`):
/// walks forward over the following logical lines in one pass while they stay key-like
/// (stopping at any `-----BEGIN `).
/// - A line is key-like when, after stripping up to 16 leading prefix bytes (whitespace,
///   `#`, `//`, `>`, `|`, `+`, `-`, `*`, `│`, line numbers `digits` + `:`/`|`/` `, quotes)
///   and trailing quote/comma/plus/backslash-n/box/`<br>` tokens, the remainder is pure
///   base64+padding (any length >= 1 once body started), or blank / `...` (max 2 in a row).
/// - Matching `-----END <SAME LABEL>-----` masks through the end of the END marker/line
///   when N3 body evidence holds (`strong 16+ run` or `2x 40+ runs`, and `>= 64` base64 bytes).
/// - Without END, masks through the last key-like line when body evidence holds.
/// - Always advances the scanner cursor past everything scanned so total work is strictly linear.
pub(crate) fn try_pem_private_key(
    bytes: &[u8],
    pos: usize,
    out: &mut Vec<Finding>,
) -> Option<usize> {
    const BEGIN: &[u8] = b"-----BEGIN ";
    if !starts_with_bytes(bytes, pos, BEGIN) {
        return None;
    }

    let label_start = pos + BEGIN.len();
    let label_limit = bytes.len().min(label_start + 48);
    let mut p = label_start;
    let mut header_end = None;
    while p < label_limit {
        let c = bytes[p];
        if c == b'-' && starts_with_bytes(bytes, p, b"-----") {
            header_end = Some((p, p + 5));
            break;
        }
        if !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == b' ' || c == b'-') {
            return Some(p.max(label_start));
        }
        p += 1;
    }

    let (label_end, after_header) = header_end?;
    let label = &bytes[label_start..label_end];
    if !contains_subslice(label, b"PRIVATE KEY") {
        return Some(after_header);
    }

    // Decide real-line mode vs escaped/single-line mode from what immediately follows `-----`.
    let (mut cursor, real_line_mode) = advance_past_pem_header(bytes, after_header);

    let mut armor_lines = 0usize;
    let mut saw_body = false;
    let mut has_strong_body = false;
    let mut runs_40 = 0usize;
    let mut total_b64 = 0usize;
    let mut blank_streak = 0usize;
    let mut last_body_end = after_header;

    // Optional armor headers (at most 8 lines before the first body line).
    while cursor < bytes.len() && armor_lines < 8 {
        let (line_end, next_line) = next_pem_line(bytes, cursor, real_line_mode);
        let line = &bytes[cursor..line_end];
        if contains_subslice(line, BEGIN) {
            return Some(cursor);
        }
        let core = strip_pem_affixes(line);
        if core.is_empty() {
            cursor = next_line;
            if next_line == line_end {
                break;
            }
            continue;
        }
        if is_pem_armor_header_line(core) {
            armor_lines += 1;
            cursor = next_line;
            if next_line == line_end {
                break;
            }
            continue;
        }
        break;
    }

    // Single forward pass over key-like body lines until matching END or non-key-like line.
    while cursor < bytes.len() {
        let (line_end, next_line) = next_pem_line(bytes, cursor, real_line_mode);
        let line = &bytes[cursor..line_end];
        if contains_subslice(line, BEGIN) {
            break;
        }

        // Check for matching `-----END <SAME LABEL>-----` on this line.
        if let Some(rel_end) = find_subslice(line, b"-----END ")
            && let Some(mut end_close) = parse_pem_end_marker(bytes, cursor + rel_end, label)
        {
            // If space-separated base64 preceded the END marker on the same line, collect it.
            if rel_end > 0 {
                collect_inline_pem_chunks(
                    &line[..rel_end],
                    &mut saw_body,
                    &mut has_strong_body,
                    &mut runs_40,
                    &mut total_b64,
                );
            }
            if saw_body && (has_strong_body || runs_40 >= 2) && total_b64 >= 64 {
                // Include trailing escaped `\n` / `\r\n` immediately before JSON `"`,
                // or include the rest of the END line in real-line mode (e.g. `-----END ...-----\n" +` / ` │`).
                if real_line_mode {
                    end_close = line_end;
                } else if starts_with_bytes(bytes, end_close, b"\\r\\n\"") {
                    end_close += 4;
                } else if starts_with_bytes(bytes, end_close, b"\\n\"") {
                    end_close += 2;
                }
                out.push(Finding {
                    kind: SecretKind::PrivateKey,
                    start: pos,
                    end: end_close,
                    confidence: Confidence::High,
                });
            }
            return Some(end_close.max(next_line.min(line_end)));
        }

        let core = strip_pem_affixes(line);
        if core.is_empty() || core == b"..." || core == "\u{2026}".as_bytes() {
            if saw_body && blank_streak < 2 && next_line > line_end {
                blank_streak += 1;
                cursor = next_line;
                continue;
            }
            break;
        }

        // Pure base64 (+ padding) line: any length >= 1 once body started (rejecting bare
        // short all-lowercase prose words like `tail`/`done`); strong 16+ or 40+ for first line.
        if core.iter().all(|&b| is_base64_char(b) || b == b'=') {
            let strong = is_strong_b64_run(core);
            let r40 = usize::from(core.len() >= 40);
            let non_prose = core.len() >= 16
                || core.ends_with(b"=")
                || core.iter().any(|&b| {
                    b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'+' | b'/')
                });
            if (saw_body && non_prose) || strong || r40 > 0 {
                saw_body = true;
                has_strong_body |= strong;
                runs_40 += r40;
                total_b64 += core.len();
                blank_streak = 0;
                last_body_end = line_end;
                cursor = next_line;
                if next_line == line_end {
                    break;
                }
                continue;
            }
            break;
        }

        // Single-line space-separated base64 chunks (e.g. `-----BEGIN PRIVATE KEY----- MIIE... MIIE...`).
        if !real_line_mode
            && let Some(rel_last) = collect_inline_pem_chunks(
                line,
                &mut saw_body,
                &mut has_strong_body,
                &mut runs_40,
                &mut total_b64,
            )
        {
            blank_streak = 0;
            last_body_end = cursor + rel_last;
            cursor = next_line;
            if next_line == line_end {
                break;
            }
            continue;
        }

        break;
    }

    // Truncated key without END: mask through the last key-like line when body evidence holds.
    if saw_body && (has_strong_body || (runs_40 >= 2 && total_b64 >= 64)) {
        out.push(Finding {
            kind: SecretKind::PrivateKey,
            start: pos,
            end: last_body_end,
            confidence: Confidence::High,
        });
        return Some(last_body_end);
    }

    Some(cursor.max(after_header))
}

/// Inspects the bytes immediately after `-----BEGIN <LABEL>-----` to decide whether the
/// PEM block spans real lines (`real_line_mode = true`) or single-line escaped breaks
/// (`\n`, `\r\n`, `<br>`, spaces; `real_line_mode = false`).
fn advance_past_pem_header(bytes: &[u8], after_header: usize) -> (usize, bool) {
    let len = bytes.len();
    if after_header >= len {
        return (after_header, false);
    }
    // Immediate real newline.
    if bytes[after_header] == b'\n' {
        return (after_header + 1, true);
    }
    if bytes[after_header] == b'\r' {
        let next = if after_header + 1 < len && bytes[after_header + 1] == b'\n' {
            after_header + 2
        } else {
            after_header + 1
        };
        return (next, true);
    }
    // Check if the remainder of the current physical line (<= 24 bytes) is only PEM header
    // join/box suffix (`\n" +`, `\n"`, `\n' \`, ` │`, `" +`, `',`, etc.) followed by a real newline.
    let lim = len.min(after_header + 24);
    let mut p = after_header;
    while p < lim && !matches!(bytes[p], b'\r' | b'\n') {
        p += 1;
    }
    if p < lim && matches!(bytes[p], b'\r' | b'\n') {
        let tail = &bytes[after_header..p];
        if is_pem_header_suffix(tail) {
            let next = if bytes[p] == b'\r' && p + 1 < len && bytes[p + 1] == b'\n' {
                p + 2
            } else {
                p + 1
            };
            return (next, true);
        }
    }
    // Otherwise escaped/single-line mode: skip an immediate `\n`, `\r\n`, `<br>`, or spaces.
    let next = skip_pem_escaped_sep(bytes, after_header, len);
    (next, false)
}

fn is_pem_header_suffix(tail: &[u8]) -> bool {
    let mut i = 0usize;
    while i < tail.len() {
        let b = tail[i];
        if matches!(
            b,
            b' ' | b'\t' | b'"' | b'\'' | b'`' | b'+' | b',' | b';' | b'\\' | b'|'
        ) {
            i += 1;
        } else if starts_with_bytes(tail, i, b"\\r\\n") {
            i += 4;
        } else if starts_with_bytes(tail, i, b"\\n") {
            i += 2;
        } else if starts_with_bytes(tail, i, "\u{2502}".as_bytes()) {
            i += 3;
        } else if starts_with_ignore_ascii_case(tail, i, b"<br/>") {
            i += 5;
        } else if starts_with_ignore_ascii_case(tail, i, b"<br>") {
            i += 4;
        } else if starts_with_bytes(tail, i, b"*/") {
            i += 2;
        } else {
            return false;
        }
    }
    true
}

fn skip_pem_escaped_sep(bytes: &[u8], pos: usize, bound: usize) -> usize {
    if pos >= bound {
        return pos;
    }
    if starts_with_bytes(bytes, pos, b"\\r\\n") {
        return pos + 4;
    }
    if starts_with_bytes(bytes, pos, b"\\n") {
        return pos + 2;
    }
    if starts_with_ignore_ascii_case(bytes, pos, b"<br />") {
        return pos + 6;
    }
    if starts_with_ignore_ascii_case(bytes, pos, b"<br/>") {
        return pos + 5;
    }
    if starts_with_ignore_ascii_case(bytes, pos, b"<br>") {
        return pos + 4;
    }
    let mut p = pos;
    while p < bound && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    p
}

/// Reads the next PEM logical line starting at `start` (stops at any `-----BEGIN `).
/// In `real_line_mode`, splits ONLY on real `\r`/`\n` (so `"<b64>\n" +` stays one line).
/// In escaped mode, also splits on literal `\n`, `\r\n`, and `<br>`.
fn next_pem_line(bytes: &[u8], start: usize, real_line_mode: bool) -> (usize, usize) {
    let len = bytes.len();
    let mut i = start;
    while i < len {
        match bytes[i] {
            b'-' if starts_with_bytes(bytes, i, b"-----BEGIN ") => return (i, i),
            b'\n' => return (i, i + 1),
            b'\r' => {
                let next = if i + 1 < len && bytes[i + 1] == b'\n' {
                    i + 2
                } else {
                    i + 1
                };
                return (i, next);
            }
            b'\\' if !real_line_mode => {
                if starts_with_bytes(bytes, i, b"\\r\\n") {
                    return (i, i + 4);
                }
                if starts_with_bytes(bytes, i, b"\\n") {
                    return (i, i + 2);
                }
            }
            b'<' if !real_line_mode => {
                if starts_with_ignore_ascii_case(bytes, i, b"<br />") {
                    return (i, i + 6);
                }
                if starts_with_ignore_ascii_case(bytes, i, b"<br/>") {
                    return (i, i + 5);
                }
                if starts_with_ignore_ascii_case(bytes, i, b"<br>") {
                    return (i, i + 4);
                }
            }
            _ => {}
        }
        i += 1;
    }
    (len, len)
}

/// Strips up to 16 leading prefix bytes (whitespace, `#`, `//`, `>`, `|`, `+`, `-`, `*`,
/// `│`, line numbers `digits` + `:`/`|`/` `, `"`, `'`) and trailing quote/comma/plus/
/// backslash/literal-`\n`/box/`<br>` suffix from a PEM line.
fn strip_pem_affixes(line: &[u8]) -> &[u8] {
    let max_pre = line.len().min(16);
    let mut s = 0usize;
    while s < max_pre {
        let b = line[s];
        if matches!(
            b,
            b' ' | b'\t' | b'#' | b'>' | b'|' | b'+' | b'-' | b'*' | b'"' | b'\''
        ) {
            s += 1;
        } else if b == b'/' && s + 1 < max_pre && line[s + 1] == b'/' {
            s += 2;
        } else if s + 3 <= max_pre && &line[s..s + 3] == "\u{2502}".as_bytes() {
            s += 3;
        } else if b.is_ascii_digit() {
            // Optional line number (`12 `, `12: `, `12| `) ONLY when followed by separator.
            let mut d = s;
            while d < max_pre && d - s < 6 && line[d].is_ascii_digit() {
                d += 1;
            }
            if d < line.len() && matches!(line[d], b' ' | b'\t' | b':' | b'|') {
                s = d + 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }

    let mut e = line.len();
    while e > s {
        let b = line[e - 1];
        if matches!(
            b,
            b' ' | b'\t' | b'+' | b',' | b';' | b'\\' | b'"' | b'\'' | b'|'
        ) {
            e -= 1;
        } else if e >= s + 4 && &line[e - 4..e] == b"\\r\\n" {
            e -= 4;
        } else if e >= s + 2 && &line[e - 2..e] == b"\\n" {
            e -= 2;
        } else if e >= s + 3 && &line[e - 3..e] == "\u{2502}".as_bytes() {
            e -= 3;
        } else if e >= s + 5 && line[e - 5..e].eq_ignore_ascii_case(b"<br/>") {
            e -= 5;
        } else if e >= s + 4 && line[e - 4..e].eq_ignore_ascii_case(b"<br>") {
            e -= 4;
        } else {
            break;
        }
    }
    &line[s..e]
}

fn collect_inline_pem_chunks(
    line: &[u8],
    saw_body: &mut bool,
    has_strong_body: &mut bool,
    runs_40: &mut usize,
    total_b64: &mut usize,
) -> Option<usize> {
    let mut best_end = None;
    let mut i = 0usize;
    while i < line.len() {
        if is_base64_char(line[i]) || line[i] == b'=' {
            let start = i;
            while i < line.len() && (is_base64_char(line[i]) || line[i] == b'=') {
                i += 1;
            }
            let seg = &line[start..i];
            let seg_strong = is_strong_b64_run(seg);
            let seg_r40 = seg.len() >= 40;
            let qualifies = if best_end.is_none() && !*saw_body {
                seg_strong || seg_r40
            } else {
                seg_strong
                    || seg_r40
                    || (best_end.is_some()
                        && (seg.len() >= 16
                            || seg.ends_with(b"=")
                            || seg.iter().any(|&b| {
                                b.is_ascii_uppercase()
                                    || b.is_ascii_digit()
                                    || matches!(b, b'+' | b'/')
                            })))
            };
            if qualifies {
                best_end = Some(i);
                *saw_body = true;
                *has_strong_body |= seg_strong;
                if seg_r40 {
                    *runs_40 += 1;
                }
                *total_b64 += seg.len();
            } else if best_end.is_some() {
                break;
            }
        } else {
            i += 1;
        }
    }
    best_end
}

/// PuTTY `.ppk` private key block: `Private-Lines: N` followed by `N` base64 lines.
pub(crate) fn try_putty_ppk(bytes: &[u8], pos: usize) -> Option<usize> {
    const PREFIX: &[u8] = b"Private-Lines:";
    if !starts_with_bytes(bytes, pos, PREFIX) {
        return None;
    }
    if pos > 0 && !matches!(bytes[pos - 1], b'\n' | b'\r' | b' ' | b'\t') {
        return None;
    }
    let mut p = pos + PREFIX.len();
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let num_start = p;
    while p < bytes.len() && bytes[p].is_ascii_digit() && p - num_start < 4 {
        p += 1;
    }
    if p == num_start {
        return None;
    }
    let mut count = 0usize;
    for &d in &bytes[num_start..p] {
        count = count * 10 + (d - b'0') as usize;
    }
    if !(1..=256).contains(&count) {
        return None;
    }
    while p < bytes.len() && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    let next = skip_pem_line_break(bytes, p, bytes.len());
    if next == p {
        return None;
    }
    p = next;

    let mut total_b64 = 0usize;
    let mut last_end = p;
    let mut lines_read = 0usize;
    while p < bytes.len() && lines_read < count {
        let (line_end, next_line) = next_pem_line(bytes, p, false);
        let trimmed = trim_ascii_ws(&bytes[p..line_end]);
        if trimmed.is_empty() || !trimmed.iter().all(|&b| is_base64_char(b) || b == b'=') {
            break;
        }
        total_b64 += trimmed.len();
        last_end = line_end;
        lines_read += 1;
        p = next_line;
        if next_line == line_end {
            break;
        }
    }

    if lines_read > 0 && total_b64 >= 16 {
        return Some(last_end);
    }
    None
}

fn skip_pem_line_break(bytes: &[u8], pos: usize, bound: usize) -> usize {
    if pos >= bound {
        return pos;
    }
    if bytes[pos] == b'\r' {
        if pos + 1 < bound && bytes[pos + 1] == b'\n' {
            return pos + 2;
        }
        return pos + 1;
    }
    if bytes[pos] == b'\n' {
        return pos + 1;
    }
    if bytes[pos] == b'\\' {
        if pos + 3 < bound && &bytes[pos..pos + 4] == b"\\r\\n" {
            return pos + 4;
        }
        if pos + 1 < bound && bytes[pos + 1] == b'n' {
            return pos + 2;
        }
    }
    pos
}

fn trim_ascii_ws(slice: &[u8]) -> &[u8] {
    let mut s = 0;
    let mut e = slice.len();
    while s < e && matches!(slice[s], b' ' | b'\t') {
        s += 1;
    }
    while e > s && matches!(slice[e - 1], b' ' | b'\t') {
        e -= 1;
    }
    &slice[s..e]
}

/// N3: checks whether a base64 run of 16+ characters has mixed case AND a digit or `+`/`/`.
#[inline]
fn is_strong_b64_run(run: &[u8]) -> bool {
    if run.len() < 16 {
        return false;
    }
    let mut has_upper = false;
    let mut has_lower = false;
    let mut has_digit_or_sym = false;
    for &b in run {
        if b.is_ascii_uppercase() {
            has_upper = true;
        } else if b.is_ascii_lowercase() {
            has_lower = true;
        } else if b.is_ascii_digit() || matches!(b, b'+' | b'/') {
            has_digit_or_sym = true;
        }
    }
    has_upper && has_lower && has_digit_or_sym
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_pem_end_marker(bytes: &[u8], pos: usize, expected_label: &[u8]) -> Option<usize> {
    const END_PREFIX: &[u8] = b"-----END ";
    let label_start = pos + END_PREFIX.len();
    let label_end = label_start + expected_label.len();
    if label_end + 5 > bytes.len() {
        return None;
    }
    if &bytes[label_start..label_end] == expected_label
        && starts_with_bytes(bytes, label_end, b"-----")
    {
        return Some(label_end + 5);
    }
    None
}

fn is_pem_armor_header_line(trimmed: &[u8]) -> bool {
    let Some(colon) = trimmed.iter().position(|&b| b == b':') else {
        return false;
    };
    if colon == 0 || colon > 32 {
        return false;
    }
    trimmed[0].is_ascii_alphabetic()
        && trimmed[..colon]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
}

pub(crate) fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    needle.len() <= haystack.len() && haystack.windows(needle.len()).any(|w| w == needle)
}

pub(crate) fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    needle.len() <= haystack.len()
        && haystack
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Checks whether `needle` (case-insensitive) appears on the same line within `±window` bytes.
pub(crate) fn has_same_line_keyword(
    bytes: &[u8],
    pos: usize,
    window: usize,
    needle: &[u8],
) -> bool {
    let left_bound = pos.saturating_sub(window);
    let right_bound = bytes.len().min(pos.saturating_add(window));
    let line_start = bytes[left_bound..pos]
        .iter()
        .rposition(|&b| b == b'\n' || b == b'\r')
        .map_or(left_bound, |idx| left_bound + idx + 1);
    let line_end = bytes[pos..right_bound]
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .map_or(right_bound, |off| pos + off);
    contains_ignore_ascii_case(&bytes[line_start..line_end], needle)
}

/// Azure Storage `AccountKey` in a connection string (`AccountKey=...`) or JSON/YAML
/// (`"AccountKey": "<88>"` / `AccountKey: <88>`). Returns `(value_start, value_end)`.
pub(crate) fn try_azure_storage_key(bytes: &[u8], pos: usize) -> Option<(usize, usize)> {
    const KEY: &[u8] = b"accountkey";
    if !starts_with_ignore_ascii_case(bytes, pos, KEY) || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let val_start = skip_kv_sep_after_key(bytes, pos + KEY.len())?;
    let val_end = scan_while(bytes, val_start, 93, |c| is_base64_char(c) || c == b'=');
    let val_len = val_end - val_start;
    if !(44..=92).contains(&val_len) {
        return None;
    }
    let val = &bytes[val_start..val_end];
    let is_standard_88 = val_len == 88
        && val[86] == b'='
        && val[87] == b'='
        && val[..86].iter().all(|&b| is_base64_char(b));

    if !is_standard_88
        && (!val_len.is_multiple_of(4)
            || !is_valid_padded_base64(val)
            || !has_azure_conn_context(bytes, pos))
    {
        return None;
    }

    Some((val_start, val_end))
}

/// Azure Service Bus / Event Hubs / IoT Hub `SharedAccessKey=<base64>` (or JSON/YAML form).
pub(crate) fn try_azure_shared_access_key(bytes: &[u8], pos: usize) -> Option<(usize, usize)> {
    const KEY: &[u8] = b"sharedaccesskey";
    if !starts_with_ignore_ascii_case(bytes, pos, KEY) || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let val_start = skip_kv_sep_after_key(bytes, pos + KEY.len())?;
    let val_end = scan_while(bytes, val_start, 93, |c| is_base64_char(c) || c == b'=');
    let val_len = val_end - val_start;
    if !(32..=92).contains(&val_len) {
        return None;
    }
    let val = &bytes[val_start..val_end];
    if !is_valid_padded_base64(val) || !has_two_char_classes(val) {
        return None;
    }
    Some((val_start, val_end))
}

/// Azure SAS URL `sig=<base64/url-encoded>` when `sv=`, `se=`, or `sp=` appears in the
/// same URL query token. Uses `SasMemo` so each URL token is scanned at most once in one pass.
pub(crate) fn try_azure_sas_sig(
    bytes: &[u8],
    pos: usize,
    memo: &mut SasMemo,
) -> Option<(usize, usize)> {
    if pos == 0 || !matches!(bytes[pos - 1], b'?' | b'&') {
        return None;
    }
    if !starts_with_ignore_ascii_case(bytes, pos, b"sig=") {
        return None;
    }
    if pos >= memo.tok_start && pos < memo.tok_end && !memo.has_sas_ctx {
        return None;
    }
    let val_start = pos + 4;
    let val_end = scan_while_unbounded(bytes, val_start, |c| {
        is_base64_char(c) || matches!(c, b'=' | b'%' | b'-' | b'_')
    });
    let val_len = val_end - val_start;
    if val_len < 24 || !has_two_char_classes(&bytes[val_start..val_end]) {
        return None;
    }

    let has_sas_param = if pos >= memo.tok_start && pos < memo.tok_end {
        memo.has_sas_ctx
    } else {
        // Locate enclosing whitespace/quote-delimited URL token once and check all three
        // SAS parameters (`sv=`, `se=`, `sp=`) in a single linear pass.
        let is_tok_delim =
            |b: u8| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b'<' | b'>');
        let mut tok_start = pos;
        while tok_start > 0 && !is_tok_delim(bytes[tok_start - 1]) {
            tok_start -= 1;
        }
        let mut tok_end = val_end;
        while tok_end < bytes.len() && !is_tok_delim(bytes[tok_end]) {
            tok_end += 1;
        }
        let mut found = false;
        let mut k = tok_start;
        while k + 3 < tok_end {
            if matches!(bytes[k], b'?' | b'&')
                && matches!(bytes[k + 1], b's' | b'S')
                && matches!(bytes[k + 2], b'v' | b'V' | b'e' | b'E' | b'p' | b'P')
                && bytes[k + 3] == b'='
            {
                found = true;
                break;
            }
            k += 1;
        }
        memo.tok_start = tok_start;
        memo.tok_end = tok_end;
        memo.has_sas_ctx = found;
        found
    };
    if !has_sas_param {
        return None;
    }
    Some((val_start, val_end))
}

/// AWS SigV4 presigned URL `X-Amz-Signature=<hex>` (Medium).
pub(crate) fn try_aws_amz_signature(bytes: &[u8], pos: usize) -> Option<(usize, usize)> {
    const KEY: &[u8] = b"x-amz-signature=";
    if !starts_with_ignore_ascii_case(bytes, pos, KEY) {
        return None;
    }
    if pos > 0 && is_word_char(bytes[pos - 1]) {
        return None;
    }
    let val_start = pos + KEY.len();
    let val_end = scan_while(bytes, val_start, 129, is_ascii_hex);
    let val_len = val_end - val_start;
    if !(32..=128).contains(&val_len) {
        return None;
    }
    Some((val_start, val_end))
}

/// Skips optional closing quote, whitespace, `=` or `:`, whitespace, and optional opening
/// quote (supporting `\"`, `"`, `'`) after a key name.
fn skip_kv_sep_after_key(bytes: &[u8], mut p: usize) -> Option<usize> {
    if p + 1 < bytes.len() && bytes[p] == b'\\' && bytes[p + 1] == b'"' {
        p += 2;
    } else if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
        p += 1;
    }
    let ws_lim1 = bytes.len().min(p + 64);
    while p < ws_lim1 && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= bytes.len() || !matches!(bytes[p], b'=' | b':') {
        return None;
    }
    p += 1;
    let ws_lim2 = bytes.len().min(p + 64);
    while p < ws_lim2 && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p + 1 < bytes.len() && bytes[p] == b'\\' && bytes[p + 1] == b'"' {
        p += 2;
    } else if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
        p += 1;
    }
    (p < bytes.len()).then_some(p)
}

pub(crate) fn is_valid_padded_base64(val: &[u8]) -> bool {
    let eq_pos = val.iter().position(|&b| b == b'=').unwrap_or(val.len());
    let pad_len = val.len() - eq_pos;
    pad_len <= 2
        && val[..eq_pos].iter().all(|&b| is_base64_char(b))
        && val[eq_pos..].iter().all(|&b| b == b'=')
}

fn has_azure_conn_context(bytes: &[u8], pos: usize) -> bool {
    // Clamp to pos ± 256 FIRST so line-end lookup stays strictly O(1).
    let left_bound = pos.saturating_sub(256);
    let right_bound = bytes.len().min(pos.saturating_add(256));
    let line_start = bytes[left_bound..pos]
        .iter()
        .rposition(|&b| b == b'\n' || b == b'\r')
        .map_or(left_bound, |idx| left_bound + idx + 1);
    let line_end = bytes[pos..right_bound]
        .iter()
        .position(|&b| b == b'\n' || b == b'\r')
        .map_or(right_bound, |off| pos + off);
    let window = &bytes[line_start..line_end];
    contains_ignore_ascii_case(window, b"accountname=")
        || contains_ignore_ascii_case(window, b"defaultendpointsprotocol=")
        || contains_ignore_ascii_case(window, b"endpointsuffix=")
        || contains_ignore_ascii_case(window, b"blobendpoint=")
}

/// Password inside a URL: `scheme://user:PASSWORD@host` (N2 + M2).
/// Emits the password byte range ONLY.
///
/// - For `http`, `https`, `ws`, `wss`, `ftp`, `docker`, `git`, `ssh`, and unknown schemes,
///   `@` must appear inside the authority (before the first `/`, `?`, `#`).
/// - For database/queue schemes (`postgres`, `postgresql`, `mysql`, `mariadb`, `mongodb`,
///   `mongodb+srv`, `redis`, `rediss`, `amqp`, `amqps`, `mssql`, `sqlserver`, `clickhouse`,
///   `nats`, `kafka`), the last-`@` rule stays so raw symbols (incl. `@`, `/`, `<`, `;`) in
///   passwords are covered completely.
/// - Host ends at the first non-host byte (handling backticks, `\"`, `\n`, `|`, `)`); if the
///   last `@` has no valid host, earlier `@` candidates in the same token are tried.
/// - Rejects `sha256:`/`sha512:` image-digest hosts and complete `${...}`/`{{...}}`/`%...%`
///   template passwords.
pub(crate) fn try_url_password(
    text: &str,
    bytes: &[u8],
    colon_pos: usize,
    no_url_at_until: &mut usize,
    out: &mut Vec<Finding>,
) -> Option<usize> {
    if !starts_with_bytes(bytes, colon_pos, b"://") {
        return None;
    }

    let scheme_limit = colon_pos.saturating_sub(20);
    let mut s = colon_pos;
    while s > scheme_limit
        && (bytes[s - 1].is_ascii_alphanumeric() || matches!(bytes[s - 1], b'+' | b'-' | b'.'))
    {
        s -= 1;
    }
    let scheme_len = colon_pos - s;
    if scheme_len < 2 || !bytes[s].is_ascii_alphabetic() {
        return None;
    }
    if s > 0 && is_word_char(bytes[s - 1]) {
        return None;
    }
    let scheme = &bytes[s..colon_pos];
    let is_db_scheme = is_database_or_queue_scheme(scheme);

    let auth_start = colon_pos + 3;
    if auth_start < *no_url_at_until {
        return None;
    }

    // Collect up to the last 8 `@` positions within the URL token (stack ring buffer, O(1)).
    let mut at_buf = [0usize; 8];
    let mut at_count = 0usize;
    let mut tok_end = auth_start;
    while tok_end < bytes.len() {
        let c = bytes[tok_end];
        if c == b'@' {
            if at_count < at_buf.len() {
                at_buf[at_count] = tok_end;
                at_count += 1;
            } else {
                at_buf.copy_within(1.., 0);
                at_buf[7] = tok_end;
            }
            tok_end += 1;
            continue;
        }
        if matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'`') {
            break;
        }
        // Literal `\n`, `\r`, `\"` terminate the URL token in escaped JSON/strings.
        if c == b'\\'
            && tok_end + 1 < bytes.len()
            && matches!(bytes[tok_end + 1], b'n' | b'r' | b'"')
        {
            break;
        }
        if !is_db_scheme && matches!(c, b'/' | b'?' | b'#' | b'\'' | b')' | b']' | b'}') {
            break;
        }
        tok_end += 1;
    }

    if at_count == 0 {
        *no_url_at_until = (*no_url_at_until).max(tok_end);
        return None;
    }

    // Try candidate `@` positions from rightmost backward; pick the first with a valid host
    // and a `:` separating user and password.
    let mut chosen: Option<(usize, usize, usize)> = None;
    for idx in (0..at_count).rev() {
        let at_pos = at_buf[idx];
        let host_start = at_pos + 1;
        let mut host_end = host_start;
        while host_end < tok_end && is_url_host_byte(bytes[host_end]) {
            host_end += 1;
        }
        let host = &bytes[host_start..host_end];
        let valid_host_end = host_end >= bytes.len()
            || matches!(
                bytes[host_end],
                b' ' | b'\t'
                    | b'\r'
                    | b'\n'
                    | b'/'
                    | b'?'
                    | b'#'
                    | b'"'
                    | b'\''
                    | b'`'
                    | b'\\'
                    | b'|'
                    | b')'
                    | b']'
                    | b'}'
                    | b','
                    | b';'
            );
        if !valid_host_end || !is_valid_url_host(host, is_db_scheme) {
            continue;
        }
        let userinfo = &bytes[auth_start..at_pos];
        if let Some(rel_colon) = userinfo.iter().position(|&b| b == b':') {
            chosen = Some((at_pos, host_end, rel_colon));
            break;
        }
    }

    let Some((at_pos, host_end, rel_colon)) = chosen else {
        *no_url_at_until = (*no_url_at_until).max(tok_end);
        return Some(tok_end);
    };

    // Mark `auth_start..host_end` scanned so repeated `://` inside one token never goes quadratic.
    *no_url_at_until = (*no_url_at_until).max(host_end.max(at_pos + 1));

    let userinfo = &bytes[auth_start..at_pos];
    let user = &userinfo[..rel_colon];
    let pass_start = auth_start + rel_colon + 1;
    let pass_end = at_pos;
    if pass_start >= pass_end {
        return Some(host_end);
    }

    if user.is_empty() {
        if bytes[pass_start..pass_end].len() < 4 {
            return Some(host_end);
        }
    } else if !user.iter().all(|&b| {
        b >= 0x80
            || b.is_ascii_alphanumeric()
            || matches!(b, b'.' | b'_' | b'-' | b'%' | b'+' | b'@' | b'!')
    }) {
        return Some(host_end);
    }

    // Reject `http://host:8080@backup` where the bytes after `:` are a TCP port number
    // on HTTP/WS schemes.
    let pass_bytes = &bytes[pass_start..pass_end];
    let port_cand = pass_bytes
        .iter()
        .position(|&b| b == b'/')
        .map_or(pass_bytes, |slash| &pass_bytes[..slash]);
    if !user.is_empty()
        && (1..=5).contains(&port_cand.len())
        && port_cand.iter().all(|b| b.is_ascii_digit())
        && (scheme.eq_ignore_ascii_case(b"http")
            || scheme.eq_ignore_ascii_case(b"https")
            || scheme.eq_ignore_ascii_case(b"ws")
            || scheme.eq_ignore_ascii_case(b"wss"))
    {
        let mut port = 0u32;
        for &d in port_cand {
            port = port * 10 + (d - b'0') as u32;
        }
        if (1..=65535).contains(&port) {
            return Some(host_end);
        }
    }

    // Reject complete `${...}`, `{{...}}`, or `%...%` template passwords (even with trailing `/`).
    if is_template_span(port_cand) || is_template_span(pass_bytes) {
        return Some(host_end);
    }

    if !text.is_char_boundary(pass_start) || !text.is_char_boundary(pass_end) {
        return Some(host_end);
    }
    let password_str = &text[pass_start..pass_end];
    if is_placeholder_value(password_str) {
        return Some(host_end);
    }

    out.push(Finding {
        kind: SecretKind::UrlPassword,
        start: pass_start,
        end: pass_end,
        confidence: Confidence::High,
    });
    if pass_end - pass_start > 512 {
        Some(host_end)
    } else {
        Some(pass_start)
    }
}

fn is_database_or_queue_scheme(scheme: &[u8]) -> bool {
    const DB_SCHEMES: &[&[u8]] = &[
        b"postgres",
        b"postgresql",
        b"mysql",
        b"mariadb",
        b"mongodb",
        b"mongodb+srv",
        b"redis",
        b"rediss",
        b"amqp",
        b"amqps",
        b"mssql",
        b"sqlserver",
        b"clickhouse",
        b"nats",
        b"kafka",
    ];
    DB_SCHEMES.iter().any(|&s| scheme.eq_ignore_ascii_case(s))
}

#[inline]
const fn is_url_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'.' | b'-' | b':' | b'[' | b']' | b'_' | b'$' | b'{' | b'}' | b','
        )
}

fn is_template_span(b: &[u8]) -> bool {
    (b.len() >= 4 && b.starts_with(b"${") && b.ends_with(b"}"))
        || (b.len() >= 5 && b.starts_with(b"{{") && b.ends_with(b"}}"))
        || (b.len() >= 3
            && b[0] == b'%'
            && b[b.len() - 1] == b'%'
            && !b[1..b.len() - 1].contains(&b'%'))
}

fn is_valid_url_host(host: &[u8], is_db_scheme: bool) -> bool {
    if host.is_empty() {
        return false;
    }
    if !(host[0].is_ascii_alphanumeric() || matches!(host[0], b'[' | b'$' | b'{')) {
        return false;
    }
    // Reject Docker / OCI image digest hosts: `sha256:<hex>` or `sha512:<hex>`.
    if (starts_with_ignore_ascii_case(host, 0, b"sha256:")
        && host.len() > 7
        && host[7..].iter().all(|&b| is_ascii_hex(b)))
        || (starts_with_ignore_ascii_case(host, 0, b"sha512:")
            && host.len() > 7
            && host[7..].iter().all(|&b| is_ascii_hex(b)))
    {
        return false;
    }
    // Require a plausible hostname/IP/template character (reject bare numbers like `@51`).
    if !host
        .iter()
        .any(|&b| b.is_ascii_alphabetic() || matches!(b, b'.' | b'[' | b'$' | b'{'))
    {
        return false;
    }
    // For non-DB URL schemes (`http`, `https`, `ws`, `wss`, `ftp`, `git`, `ssh`, `docker`),
    // require a real domain (`.` / `:port` / IPv6 `[...]` / template `${...}` / `localhost`)
    // so an unencoded `@xy/` inside a password is never mistaken for a host.
    if !is_db_scheme
        && !host
            .iter()
            .any(|&b| matches!(b, b'.' | b':' | b'[' | b'$' | b'{'))
        && !host.eq_ignore_ascii_case(b"localhost")
    {
        return false;
    }
    // Template hosts (`${HOST}`, `{{HOST}}`, `${HOST}:5432`) must contain a closed template
    // pair rather than bare unclosed `{`, `}`, or `$` characters.
    if host.iter().any(|&b| matches!(b, b'{' | b'}' | b'$'))
        && !(host.contains(&b'}')
            && (contains_subslice(host, b"${") || contains_subslice(host, b"{{")))
    {
        return false;
    }
    // Reject mid-host `[` (only valid as an IPv6 literal starting with `[` and containing `]`).
    if host[1..].contains(&b'[') || (host[0] == b'[' && !host.contains(&b']')) {
        return false;
    }
    // For non-IPv6 hosts with `:port`, each comma-separated host's port must be digits
    // (or a `${...}` template).
    if host[0] != b'[' {
        for part in host.split(|&b| b == b',') {
            if let Some(colon) = part.iter().position(|&b| b == b':') {
                let port = &part[colon + 1..];
                if port.is_empty()
                    || (!port.iter().all(|b| b.is_ascii_digit()) && !is_template_span(port))
                {
                    return false;
                }
            }
        }
    }
    host.iter().all(|&b| is_url_host_byte(b))
}

/// HTTP `(Proxy-)?Authorization` header values (N1):
/// - **High** ONLY for a known scheme word (`Bearer`, `Basic`, `Digest`, `Token`, `ApiKey`,
///   `Api-Key`, `Bot`, `Negotiate`, `NTLM`, `AWS4-HMAC-SHA256`, `OAuth`, `Hawk`, `SharedKey`,
///   `SharedAccessSignature`, …) followed by either exactly ONE credential token (8+ chars,
///   containing a digit or 20+ chars or padded base64) or the scheme's `key=value` list.
/// - **Medium** (when `include_medium`) for an unknown first word followed by exactly ONE
///   token of 16+ characters containing a digit.
/// - Unquoted `authorization = ...` / code declarations (`pub Authorization:`, type annotations,
///   `let`/`const`/`var` assignments from expressions) emit nothing unless the value is a quoted
///   string passing the token rule.
pub(crate) fn try_auth_header(
    text: &str,
    bytes: &[u8],
    pos: usize,
    include_medium: bool,
    auth_scanned_until: &mut usize,
) -> Option<(usize, usize, Confidence)> {
    if pos < *auth_scanned_until {
        return None;
    }
    let header_len = if starts_with_ignore_ascii_case(bytes, pos, b"authorization") {
        13
    } else if starts_with_ignore_ascii_case(bytes, pos, b"proxy-authorization") {
        19
    } else {
        return None;
    };

    if !has_token_boundary_before(bytes, pos) {
        return None;
    }

    // Check if the entire header sits inside quotes or markdown backticks, e.g.
    // `curl -H "Authorization: Bearer ..."` or `` `Authorization: Bearer <token>` ``.
    let outer_quote: Option<(u8, bool)> =
        if pos >= 2 && bytes[pos - 2] == b'\\' && bytes[pos - 1] == b'"' {
            Some((b'"', true))
        } else if pos >= 1 && matches!(bytes[pos - 1], b'"' | b'\'' | b'`') {
            Some((bytes[pos - 1], false))
        } else {
            None
        };

    let mut p = pos + header_len;
    let mut name_was_closed = false;
    if p + 1 < bytes.len() && bytes[p] == b'\\' && bytes[p + 1] == b'"' {
        p += 2;
        name_was_closed = true;
    } else if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
        p += 1;
        name_was_closed = true;
    }
    let ws_lim1 = bytes.len().min(p + 64);
    while p < ws_lim1 && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= bytes.len() || !matches!(bytes[p], b':' | b'=') {
        return None;
    }
    let delim = bytes[p];
    p += 1;
    let ws_lim2 = bytes.len().min(p + 64);
    while p < ws_lim2 && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }

    // Determine value quote terminator.
    let val_quote: Option<(u8, bool)> =
        if p + 1 < bytes.len() && bytes[p] == b'\\' && bytes[p + 1] == b'"' {
            p += 2;
            Some((b'"', true))
        } else if p < bytes.len() && matches!(bytes[p], b'"' | b'\'') {
            let q = bytes[p];
            p += 1;
            Some((q, false))
        } else if !name_was_closed {
            // Header started inside an outer quote like `-H "Authorization: Bearer <tok>"`.
            outer_quote
        } else {
            None
        };

    // N1: Unquoted `authorization = ...` in code requires a quoted value.
    if delim == b'=' && !name_was_closed && val_quote.is_none() {
        return None;
    }

    // N1: Reject unquoted code field/type declarations (`pub Authorization: unsafe extern ...`,
    // `authorization: string | undefined;`).
    if delim == b':'
        && !name_was_closed
        && val_quote.is_none()
        && is_preceded_by_code_kw(bytes, pos)
    {
        return None;
    }

    let ws_lim3 = bytes.len().min(p + 64);
    while p < ws_lim3 && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= bytes.len() || matches!(bytes[p], b'\r' | b'\n') {
        return None;
    }

    let raw_start = p;
    let mut raw_end = p;
    while raw_end < bytes.len() && !matches!(bytes[raw_end], b'\r' | b'\n') {
        if let Some((q, escaped)) = val_quote {
            if escaped {
                if bytes[raw_end] == q {
                    let bs = count_preceding(bytes, raw_end, b'\\');
                    if bs.is_multiple_of(2) {
                        break;
                    }
                    if bs % 4 == 1 {
                        raw_end -= 1;
                        break;
                    }
                }
            } else if bytes[raw_end] == q {
                if q == b'"' && count_preceding(bytes, raw_end, b'\\') % 2 == 1 {
                    raw_end += 1;
                    continue;
                }
                break;
            }
        }
        raw_end += 1;
    }
    while raw_end > raw_start && matches!(bytes[raw_end - 1], b' ' | b'\t') {
        raw_end -= 1;
    }
    // Mark `raw_start..raw_end` scanned so repeated `authorization:` on the same line
    // cannot trigger quadratic rescanning when `scan_high` resumes inside the value.
    *auth_scanned_until = (*auth_scanned_until).max(raw_end);
    if raw_end <= raw_start {
        return None;
    }

    let raw = &bytes[raw_start..raw_end];

    // Check for `<scheme_word> <rest>` where `<scheme_word>` is `[A-Za-z0-9_-]+`.
    if let Some(ws_rel) = raw.iter().position(|&b| matches!(b, b' ' | b'\t')) {
        let scheme = &raw[..ws_rel];
        if scheme.is_empty()
            || !scheme
                .iter()
                .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return None;
        }
        let mut rest_rel = ws_rel;
        while rest_rel < raw.len() && matches!(raw[rest_rel], b' ' | b'\t') {
            rest_rel += 1;
        }
        if rest_rel >= raw.len() {
            return None;
        }
        let val_start = raw_start + rest_rel;
        let val_end = raw_end;
        if !text.is_char_boundary(val_start) || !text.is_char_boundary(val_end) {
            return None;
        }
        let val_bytes = &bytes[val_start..val_end];
        let val_str = &text[val_start..val_end];

        if is_known_auth_scheme(scheme) {
            // AWS SigV4: cover the `Signature=` value, never the algorithm name alone.
            if scheme.eq_ignore_ascii_case(b"aws4-hmac-sha256") {
                let sig_rel = find_ignore_ascii_case(val_bytes, b"signature=")?;
                let sig_start = val_start + sig_rel + 10;
                let sig_end = scan_while_unbounded(bytes, sig_start, |c| {
                    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')
                })
                .min(val_end);
                if sig_end - sig_start >= 16 {
                    return Some((sig_start, sig_end, Confidence::High));
                }
                return None;
            }

            // Basic auth: exactly one token of valid padded base64 >= 4 chars (e.g. `YTpi`).
            if scheme.eq_ignore_ascii_case(b"basic") {
                if val_bytes.iter().any(|&b| matches!(b, b' ' | b'\t'))
                    || val_bytes.len() < 4
                    || !val_bytes.len().is_multiple_of(4)
                    || !is_valid_padded_base64(val_bytes)
                    || is_placeholder_value(val_str)
                {
                    return None;
                }
                return Some((val_start, val_end, Confidence::High));
            }

            // Key-value list schemes (`Digest`, `OAuth`, `Hawk`, `SharedAccessSignature`).
            if is_kv_auth_scheme(scheme) {
                if val_bytes.contains(&b'=')
                    && val_bytes.len() >= 8
                    && !is_placeholder_value(val_str)
                {
                    return Some((val_start, val_end, Confidence::High));
                }
                return None;
            }

            // Known single-token scheme (`Bearer`, `Token`, `ApiKey`, `Api-Key`, `Bot`, `Negotiate`,
            // `NTLM`, `SharedKey`, `DPoP`, …): MUST be exactly ONE credential token (no whitespace,
            // 8+ chars, digit OR 20+ chars OR padded base64, not placeholder).
            if val_bytes.iter().any(|&b| matches!(b, b' ' | b'\t')) {
                return None;
            }
            if val_str.len() < 8 || is_placeholder_value(val_str) {
                return None;
            }
            let has_digit = val_bytes.iter().any(|b| b.is_ascii_digit());
            let is_padded_b64 = val_bytes.ends_with(b"=") && is_valid_padded_base64(val_bytes);
            if has_digit || val_bytes.len() >= 20 || is_padded_b64 {
                return Some((val_start, val_end, Confidence::High));
            }
            return None;
        }

        // Unknown first word: Medium ONLY, and ONLY with exactly ONE following token
        // of 16+ characters that contains a digit (N1).
        if include_medium
            && !val_bytes.iter().any(|&b| matches!(b, b' ' | b'\t'))
            && val_bytes.len() >= 16
            && val_bytes.iter().any(|b| b.is_ascii_digit())
            && !is_placeholder_value(val_str)
        {
            return Some((val_start, val_end, Confidence::Medium));
        }
        return None;
    }

    // Raw `Authorization: <single_token>` without a scheme word.
    if raw.len() >= 16
        && raw.iter().all(|&b| is_bearer_char(b))
        && raw.iter().any(|b| b.is_ascii_digit())
        && has_two_char_classes(raw)
        && text.is_char_boundary(raw_start)
        && text.is_char_boundary(raw_end)
        && !is_placeholder_value(&text[raw_start..raw_end])
    {
        return Some((raw_start, raw_end, Confidence::High));
    }

    None
}

fn is_known_auth_scheme(scheme: &[u8]) -> bool {
    const KNOWN: &[&[u8]] = &[
        b"bearer",
        b"basic",
        b"digest",
        b"token",
        b"apikey",
        b"api-key",
        b"bot",
        b"negotiate",
        b"ntlm",
        b"aws4-hmac-sha256",
        b"oauth",
        b"hawk",
        b"sharedkey",
        b"sharedkeylite",
        b"sharedaccesssignature",
        b"hoba",
        b"mutual",
        b"scram-sha-256",
        b"vapid",
        b"dpop",
        b"hmac",
        b"ssws",
        b"jwt",
        b"pat",
        b"private-token",
    ];
    KNOWN.iter().any(|&s| scheme.eq_ignore_ascii_case(s))
}

fn is_kv_auth_scheme(scheme: &[u8]) -> bool {
    scheme.eq_ignore_ascii_case(b"digest")
        || scheme.eq_ignore_ascii_case(b"oauth")
        || scheme.eq_ignore_ascii_case(b"hawk")
        || scheme.eq_ignore_ascii_case(b"sharedaccesssignature")
}

/// Checks (within 16 bytes) whether `pos` is preceded by a code declaration keyword
/// (`pub`, `let`, `const`, `var`, `fn`).
fn is_preceded_by_code_kw(bytes: &[u8], pos: usize) -> bool {
    let mut end = pos;
    let lim = pos.saturating_sub(16);
    while end > lim && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    if end == pos || end == 0 {
        return false;
    }
    let mut start = end;
    while start > lim && bytes[start - 1].is_ascii_alphabetic() {
        start -= 1;
    }
    let w = &bytes[start..end];
    matches!(w, b"pub" | b"let" | b"const" | b"var" | b"fn" | b"mut")
}

/// Standalone `Bearer <token>` without an `Authorization:` header (Medium).
/// Requires token length >= 20 with at least two character classes.
pub(crate) fn try_standalone_bearer(
    text: &str,
    bytes: &[u8],
    pos: usize,
) -> Option<(usize, usize)> {
    if !starts_with_bytes(bytes, pos, b"Bearer") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let mut p = pos + 6;
    let ws_start = p;
    let ws_lim = bytes.len().min(p + 64);
    while p < ws_lim && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p == ws_start || p >= bytes.len() {
        return None;
    }
    let val_start = p;
    let val_end = scan_while_unbounded(bytes, val_start, is_bearer_char);
    let val = &bytes[val_start..val_end];
    if val.len() < 20 || !has_two_char_classes(val) {
        return None;
    }
    // Ensure clean token end.
    if val_end < bytes.len()
        && !matches!(
            bytes[val_end],
            b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')' | b'}' | b']' | b'\\'
        )
    {
        return None;
    }
    if is_placeholder_value(&text[val_start..val_end]) {
        return None;
    }
    Some((val_start, val_end))
}

fn find_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

pub(crate) fn has_two_char_classes(bytes: &[u8]) -> bool {
    let mut classes = 0u8;
    if bytes.iter().any(|b| b.is_ascii_lowercase()) {
        classes += 1;
    }
    if bytes.iter().any(|b| b.is_ascii_uppercase()) {
        classes += 1;
    }
    if bytes.iter().any(|b| b.is_ascii_digit()) {
        classes += 1;
    }
    if bytes.iter().any(|b| !b.is_ascii_alphanumeric()) {
        classes += 1;
    }
    classes >= 2
}

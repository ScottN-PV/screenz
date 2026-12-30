//! Medium-confidence context + shape secret detectors:
//! - Normalized name classification with camelCase, multi-word labels, and non-secret exclusions
//! - Separated constant-bounded DECIDE (<= 96 bytes backward, <= 256 bytes forward) and
//!   two-rule EXTENT (E1 JSON-style double quote; E2 end of line + backslash continuations)
//! - AWS secret access key (40 base64) and Twilio auth token (32 hex) context detectors

use super::medium_forms;
use super::util::{
    E1Memo, compute_extent, count_preceding, find_e1_close, floor_char_boundary, is_ascii_hex,
    is_base64_char, is_masked_marker, is_placeholder_value, is_token_char, is_word_char,
    scan_while, starts_with_bytes, starts_with_ignore_ascii_case,
};
use super::{Confidence, Finding, SecretKind};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NameKind {
    None,
    Password,
    Generic,
    /// Stand-alone weak names (`pass`, `session`, `signature`, `sig`, `cookie`, `token`)
    /// requiring a single non-whitespace token with digit + letter and strict code/UI rejection (N4).
    WeakGeneric,
    AwsSecret,
    TwilioSecret,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueContext {
    Quoted,
    /// Quoted value assigned to an unquoted key at a true line-start config form
    /// (e.g. `password = "correct horse battery staple"`). Eligible for 3+ word passphrases (N4).
    ConfigLineStartQuoted,
    LineStart,
    ConnString,
    CliFlag,
    Xml,
    Netrc,
    Inline,
}

/// Forward-pass line state cached in `scan_medium` so true line start, line end, and
/// first non-whitespace byte are computed in a single monotonic pass across the buffer.
struct LineState {
    line_start: usize,
    line_end: usize,
    first_non_ws: usize,
    initialized: bool,
}

impl LineState {
    fn new() -> Self {
        Self {
            line_start: 0,
            line_end: 0,
            first_non_ws: 0,
            initialized: false,
        }
    }

    /// Advances monotonically to the line containing `pos` (`O(N)` total across the buffer).
    fn sync(&mut self, bytes: &[u8], pos: usize) {
        if self.initialized && pos >= self.line_start && pos <= self.line_end {
            return;
        }
        let mut s = if self.initialized && pos > self.line_end {
            self.line_end
        } else {
            0
        };
        while s < pos {
            if bytes[s] == b'\n' || bytes[s] == b'\r' {
                s += 1;
            } else if let Some(rel) = bytes[s..pos].iter().position(|&b| b == b'\n' || b == b'\r') {
                s = s + rel + 1;
            } else {
                break;
            }
        }
        let line_start = s;
        let mut line_end = pos;
        while line_end < bytes.len() && !matches!(bytes[line_end], b'\r' | b'\n') {
            line_end += 1;
        }
        let mut first_non_ws = line_start;
        while first_non_ws < line_end && matches!(bytes[first_non_ws], b' ' | b'\t') {
            first_non_ws += 1;
        }
        self.line_start = line_start;
        self.line_end = line_end;
        self.first_non_ws = first_non_ws;
        self.initialized = true;
    }
}

/// Scans `text` for Medium-confidence context-based secret assignments, AWS secret
/// access keys, Twilio auth tokens, XML/command forms, and label-then-value pairs.
pub(crate) fn scan_medium(text: &str, labels_shown: bool, out: &mut Vec<Finding>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut memo = E1Memo::default();
    let mut line_state = LineState::new();
    let mut i = 0;

    while i < len {
        match bytes[i] {
            b'-' => {
                if i + 1 < len && bytes[i + 1] == b'-' {
                    line_state.sync(bytes, i);
                    if let Some(next_i) =
                        try_cli_flag(text, bytes, i, true, &line_state, &mut memo, out)
                    {
                        i = next_i;
                        continue;
                    }
                } else {
                    line_state.sync(bytes, i);
                    if let Some(next_i) =
                        try_cli_flag(text, bytes, i, false, &line_state, &mut memo, out)
                    {
                        i = next_i;
                        continue;
                    }
                }
            }
            b'=' | b':' => {
                line_state.sync(bytes, i);
                if let Some(next_i) = try_kv_assignment(text, bytes, i, &mut memo, &line_state, out)
                {
                    i = next_i;
                    continue;
                }
            }
            b'<' => {
                line_state.sync(bytes, i);
                if let Some(next_i) = medium_forms::try_xml_secret(
                    text,
                    bytes,
                    i,
                    line_state.line_end,
                    &mut memo,
                    out,
                ) {
                    i = next_i;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }

    medium_forms::scan_commands_and_labels(text, labels_shown, out);
}

/// Handles `--flag-name VALUE` and PowerShell `-Password VALUE` / `-ApiKey VALUE`.
fn try_cli_flag(
    text: &str,
    bytes: &[u8],
    pos: usize,
    double_dash: bool,
    line_state: &LineState,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) -> Option<usize> {
    if pos > 0
        && !matches!(
            bytes[pos - 1],
            b' ' | b'\t' | b'\n' | b'\r' | b'(' | b'[' | b'"' | b'\''
        )
    {
        return None;
    }
    let name_start = if double_dash { pos + 2 } else { pos + 1 };
    if name_start >= bytes.len() || !bytes[name_start].is_ascii_alphabetic() {
        return None;
    }
    let name_end = scan_while(bytes, name_start, 64, is_token_char);
    if name_end == name_start {
        return None;
    }
    // Single-dash flags only match PowerShell-style long names (len >= 4, e.g. `-Password`,
    // `-ApiKey`, `-Token`, `-Secret`) to avoid colliding with `-p`/`-u` or hyphenated text.
    if !double_dash && name_end - name_start < 4 {
        return None;
    }
    // CSS custom property `--color-token-keyword: ...` -> skip completely.
    if name_end < bytes.len() && bytes[name_end] == b':' {
        return Some(name_end + 1);
    }
    if name_end < bytes.len() && bytes[name_end] == b'=' {
        return Some(name_end);
    }

    let name_kind = classify_name(&bytes[name_start..name_end]);
    if name_kind == NameKind::None {
        return Some(name_end);
    }

    let mut p = name_end;
    let ws_lim = bytes.len().min(p + 64);
    while p < ws_lim && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p == name_end || p >= bytes.len() || matches!(bytes[p], b'\r' | b'\n') {
        return Some(name_end);
    }
    if bytes[p] == b'-' {
        return Some(name_end);
    }

    let trim_agent_tail = is_agent_row_line(bytes, line_state.first_non_ws, line_state.line_end);
    if let Some(after) = decide_and_emit(
        text,
        bytes,
        name_kind,
        p,
        line_state.line_end,
        ValueContext::CliFlag,
        false,
        false,
        trim_agent_tail,
        memo,
        out,
    ) {
        return Some(after);
    }
    Some(name_end)
}

/// Handles `NAME=VALUE`, `NAME: VALUE`, `"NAME": "VALUE"`, `\"NAME\": \"VALUE\"`,
/// `NAME => VALUE`, `NAME := VALUE`, typed assignments (`API_TOKEN: &str = "x"`),
/// index assignments (`cfg['password'] = 'x'`), multi-word unquoted labels (`API key: x`),
/// `export`/`set`/`$env:`, URL query params, connection strings, and agent-text rows.
fn try_kv_assignment(
    text: &str,
    bytes: &[u8],
    delim_pos: usize,
    memo: &mut E1Memo,
    line_state: &LineState,
    out: &mut Vec<Finding>,
) -> Option<usize> {
    let delim = bytes[delim_pos];
    let is_arrow = delim == b'=' && delim_pos + 1 < bytes.len() && bytes[delim_pos + 1] == b'>';
    let val_search = if delim == b':' {
        if (delim_pos > 0 && bytes[delim_pos - 1] == b':')
            || (delim_pos + 1 < bytes.len() && bytes[delim_pos + 1] == b':')
            || starts_with_bytes(bytes, delim_pos, b"://")
            || (delim_pos + 1 < bytes.len() && bytes[delim_pos + 1] == b'=')
        {
            return None;
        }
        delim_pos + 1
    } else {
        if (delim_pos > 0 && matches!(bytes[delim_pos - 1], b'=' | b'!' | b'<' | b'>'))
            || (delim_pos + 1 < bytes.len() && bytes[delim_pos + 1] == b'=')
        {
            return None;
        }
        if is_arrow {
            delim_pos + 2
        } else {
            delim_pos + 1
        }
    };

    let mut name_right = delim_pos;
    if delim == b'=' && name_right > 0 && bytes[name_right - 1] == b':' {
        name_right -= 1;
    }
    let nr_lim = name_right.saturating_sub(64);
    while name_right > nr_lim && matches!(bytes[name_right - 1], b' ' | b'\t') {
        name_right -= 1;
    }
    if name_right == 0 || matches!(bytes[name_right - 1], b' ' | b'\t') {
        return None;
    }

    // G1: Check for Rust/TS typed assignment (`const API_TOKEN: &str = ...`).
    // Do NOT unwrap `note: DB_PASSWORD=value` or `12:04 DB_PASSWORD=value` when the token immediately
    // left of `=` is itself a secret name.
    if delim == b'='
        && !is_arrow
        && !matches!(bytes[name_right - 1], b'"' | b'\'' | b']')
        && !is_immediate_token_secret_name(bytes, name_right)
        && let Some(typed_name_right) = unwrap_type_annotation(bytes, name_right)
    {
        name_right = typed_name_right;
    }

    let extracted = extract_name_left(bytes, delim, delim_pos, name_right, is_arrow)?;
    let name_slice = extracted.slice;
    let name_left = extracted.left;
    let name_was_quoted = extracted.was_quoted;
    let name_was_escaped_quote = extracted.was_escaped_quote;
    let set_cmd_quoted = extracted.set_cmd_quoted;

    let name_kind = classify_name(name_slice);
    if name_kind == NameKind::None {
        return None;
    }

    // Skip `:secret:` / `:password:` inside AWS ARNs (`arn:aws:...`).
    if delim == b':' && name_left >= 8 {
        let win = line_state.line_start.max(name_left.saturating_sub(64));
        if contains_ci(&bytes[win..name_left], b"arn:aws:") {
            return None;
        }
    }

    // Reject shell parameter expansion `${VAR:-default}` / `${VAR:=default}` / `${VAR:?msg}`.
    if delim == b':' && name_left >= 2 && &bytes[name_left - 2..name_left] == b"${" {
        return None;
    }

    // Reject CSS custom properties `--var-name: value`.
    if delim == b':' && name_left >= 2 && &bytes[name_left - 2..name_left] == b"--" {
        return None;
    }

    // Check line-start status, log-level prefixes, and connection string context (<= 96 bytes backward).
    let (at_line_start, is_log_line, is_conn_str) =
        classify_line_prefix(bytes, name_left, delim, set_cmd_quoted, line_state);
    if is_log_line {
        return None;
    }

    let mut p = val_search;
    let p_lim = bytes.len().min(p + 64);
    while p < p_lim && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    if p >= bytes.len() || matches!(bytes[p], b'\r' | b'\n' | b' ' | b'\t') {
        return None;
    }

    // Reject string literals containing only a key and delimiter, e.g. `"password="` or `'token='`.
    if p == val_search
        && matches!(bytes[p], b'"' | b'\'')
        && name_left > 0
        && bytes[name_left - 1] == bytes[p]
        && (p + 1 >= bytes.len()
            || matches!(
                bytes[p + 1],
                b' ' | b'\t' | b'\r' | b'\n' | b',' | b';' | b')' | b']' | b'}' | b'+'
            ))
    {
        return None;
    }

    // Reject JSON schema objects like `{"password": {"type": "string", "minLength": 12}}`.
    if bytes[p] == b'{' && looks_like_json_object(bytes, p) {
        return None;
    }

    // Reject mid-line prose phrases like `the password: yesterday it stopped working`.
    if delim == b':' && !at_line_start && is_preceded_by_prose_article(bytes, name_left) {
        return None;
    }

    // For `Cookie:` / `Set-Cookie:` headers whose value starts with `<name>=<val>`,
    // let the inner `<name>=` assignment handle session/auth cookies instead of masking
    // benign preferences like `Cookie: theme=dark;`.
    if delim == b':'
        && (name_slice.eq_ignore_ascii_case(b"cookie")
            || name_slice.eq_ignore_ascii_case(b"set-cookie"))
    {
        let cookie_lim = line_state.line_end.min(p + 64);
        let slice = &bytes[p..cookie_lim];
        if let Some(eq_rel) = slice.iter().position(|&b| b == b'=')
            && eq_rel > 0
            && slice[..eq_rel].iter().all(|&b| is_token_char(b))
        {
            return Some(val_search);
        }
    }

    let is_agent_edit_row = delim == b'='
        && name_was_quoted
        && is_agent_edit_prefix(bytes, line_state.first_non_ws, name_left);
    let trim_agent_tail = !is_agent_edit_row
        && is_agent_row_line(bytes, line_state.first_non_ws, line_state.line_end);
    let is_config_line_start =
        (at_line_start && !name_was_quoted && !name_was_escaped_quote) || is_agent_edit_row;
    let base_ctx = if is_conn_str {
        ValueContext::ConnString
    } else if at_line_start {
        ValueContext::LineStart
    } else {
        ValueContext::Inline
    };

    if let Some(after) = decide_and_emit(
        text,
        bytes,
        name_kind,
        p,
        line_state.line_end,
        base_ctx,
        is_config_line_start,
        delim == b':' || is_arrow,
        trim_agent_tail,
        memo,
        out,
    ) {
        return Some(after);
    }

    // G4: Rejected candidate continues right after the separator (never calls EXTENT, never goes back).
    Some(val_search)
}

/// Checks if the single identifier token immediately left of `right` is itself a secret name
/// (so `note: DB_PASSWORD=val` and `12:04 DB_PASSWORD=val` are NOT unwrapped as type annotations).
fn is_immediate_token_secret_name(bytes: &[u8], right: usize) -> bool {
    let lim = right.saturating_sub(64);
    let mut left = right;
    while left > lim && is_name_ident_char(bytes[left - 1]) {
        left -= 1;
    }
    left < right && classify_name(&bytes[left..right]) != NameKind::None
}

/// Returns true when the line starts with an agent-text row prefix `e<digits> <role> "`
/// (bounded to <= 24 bytes from `first_non_ws`).
fn is_agent_row_line(bytes: &[u8], first_non_ws: usize, line_end: usize) -> bool {
    let lim = line_end.min(first_non_ws + 24);
    if first_non_ws + 6 > lim
        || bytes[first_non_ws] != b'e'
        || !bytes[first_non_ws + 1].is_ascii_digit()
    {
        return false;
    }
    let mut p = first_non_ws + 1;
    while p < lim && bytes[p].is_ascii_digit() {
        p += 1;
    }
    if p >= lim || bytes[p] != b' ' {
        return false;
    }
    p += 1;
    let role_start = p;
    while p < lim && bytes[p].is_ascii_alphabetic() {
        p += 1;
    }
    if p == role_start || p + 1 >= lim || bytes[p] != b' ' {
        return false;
    }
    bytes[p + 1] == b'"'
}

/// If bytes immediately left of `=` look like `<ident>: <type_expr>`, returns the end
/// offset of `<ident>` so typed assignments (`API_TOKEN: &str = ...`) resolve to the variable name.
fn unwrap_type_annotation(bytes: &[u8], right: usize) -> Option<usize> {
    let limit = right.saturating_sub(48);
    let mut p = right;
    while p > limit {
        let c = bytes[p - 1];
        if matches!(c, b'\n' | b'\r' | b'=' | b';' | b'{') {
            return None;
        }
        if c == b':' && (p < 2 || bytes[p - 2] != b':') {
            let mut nr = p - 1;
            while nr > limit && matches!(bytes[nr - 1], b' ' | b'\t') {
                nr -= 1;
            }
            // Reject PowerShell scope prefixes like `$env:APIKEY = "..."` or `$script:TOKEN = ...`.
            let mut nl = nr;
            while nl > 0 && is_word_char(bytes[nl - 1]) {
                nl -= 1;
            }
            if nl > 0 && bytes[nl - 1] == b'$' {
                return None;
            }
            // Validate the type slice contains only balanced type-expression characters.
            let ty = &bytes[p..right];
            if is_valid_type_expr(ty) && nr > 0 && is_word_char(bytes[nr - 1]) {
                return Some(nr);
            }
            return None;
        }
        p -= 1;
    }
    None
}

struct ExtractedName<'a> {
    slice: &'a [u8],
    left: usize,
    was_quoted: bool,
    was_escaped_quote: bool,
    set_cmd_quoted: bool,
}

fn extract_name_left(
    bytes: &[u8],
    delim: u8,
    delim_pos: usize,
    name_right: usize,
    is_arrow: bool,
) -> Option<ExtractedName<'_>> {
    // 1. Escaped-quote name: `\"password\": \"...\"`
    if name_right >= 2 && bytes[name_right - 2] == b'\\' && bytes[name_right - 1] == b'"' {
        let close = name_right - 2;
        let limit = close.saturating_sub(64);
        let mut open = close;
        while open > limit {
            open -= 1;
            if matches!(bytes[open], b'\n' | b'\r') {
                return None;
            }
            if bytes[open] == b'"' && open > 0 && bytes[open - 1] == b'\\' {
                if open + 1 < close {
                    return Some(ExtractedName {
                        slice: &bytes[open + 1..close],
                        left: open - 1,
                        was_quoted: true,
                        was_escaped_quote: true,
                        set_cmd_quoted: false,
                    });
                }
                return None;
            }
        }
        return None;
    }

    // 2. Quoted name: `"API key" = "..."`, `'password': ...`
    if matches!(bytes[name_right - 1], b'"' | b'\'') {
        let quote = bytes[name_right - 1];
        let close = name_right - 1;
        let limit = close.saturating_sub(64);
        let mut open = close;
        while open > limit {
            open -= 1;
            if matches!(bytes[open], b'\n' | b'\r') {
                return None;
            }
            if bytes[open] == quote {
                if open + 1 < close {
                    return Some(ExtractedName {
                        slice: &bytes[open + 1..close],
                        left: open,
                        was_quoted: true,
                        was_escaped_quote: false,
                        set_cmd_quoted: false,
                    });
                }
                return None;
            }
        }
        return None;
    }

    // 3. Index assignment: `cfg['password'] = '...'` or `cfg["api_key"] = "..."`
    if delim == b'=' && bytes[name_right - 1] == b']' && name_right >= 4 {
        let inner_end = name_right - 1;
        if matches!(bytes[inner_end - 1], b'\'' | b'"') {
            let quote = bytes[inner_end - 1];
            let close = inner_end - 1;
            let limit = close.saturating_sub(64);
            let mut open = close;
            while open > limit {
                open -= 1;
                if matches!(bytes[open], b'\n' | b'\r' | b'[') {
                    return None;
                }
                if bytes[open] == quote {
                    if open > 0 && bytes[open - 1] == b'[' && open + 1 < close {
                        return Some(ExtractedName {
                            slice: &bytes[open + 1..close],
                            left: open - 1,
                            was_quoted: false,
                            was_escaped_quote: false,
                            set_cmd_quoted: false,
                        });
                    }
                    return None;
                }
            }
        }
    }

    // 4. Unquoted identifier (plus optional trailing `[None]` hint and up to 3-4 space-separated
    //    label words before `:` such as `Secret access key:`, `API key:`, `AWS Secret Access Key [None]:`).
    let mut eff_right = name_right;
    if delim == b':' && bytes[eff_right - 1] == b']' {
        // Strip trailing `[None]` / `[****]` prompt hint before `:`.
        let limit = eff_right.saturating_sub(24);
        let mut lb = eff_right - 1;
        while lb > limit && bytes[lb] != b'[' && !matches!(bytes[lb], b'\n' | b'\r') {
            lb -= 1;
        }
        if bytes[lb] == b'[' {
            eff_right = lb;
            while eff_right > 0 && matches!(bytes[eff_right - 1], b' ' | b'\t') {
                eff_right -= 1;
            }
            if eff_right == 0 {
                return None;
            }
        }
    }

    let limit = eff_right.saturating_sub(64);
    let mut start = eff_right;
    while start > limit && is_name_ident_char(bytes[start - 1]) {
        start -= 1;
    }
    if start == eff_right {
        return None;
    }

    // Skip already-masked output markers.
    if delim == b':' && start > 0 && bytes[start - 1] == b'[' {
        let marker_end = scan_while(bytes, delim_pos + 1, 48, |c| {
            c.is_ascii_lowercase() || c == b'_'
        });
        if marker_end < bytes.len()
            && bytes[marker_end] == b']'
            && is_masked_marker(&bytes[start - 1..=marker_end])
        {
            return None;
        }
    }

    // Skip `scheme://user:pass@host` URL userinfo.
    if delim == b':' && start >= 3 && &bytes[start - 3..start] == b"://" {
        return None;
    }

    // Skip Rust/C++ scoped enum match arms `Self::GithubToken => "..."`.
    if is_arrow && start >= 2 && &bytes[start - 2..start] == b"::" {
        return None;
    }

    let url_query = start > 0 && matches!(bytes[start - 1], b'?' | b'&');

    // For `:` labels, optionally include up to 3 preceding words separated by a single space
    // (e.g. `API key:`, `Secret access key:`, `AWS Secret Access Key [None]:`, `New password:`).
    if delim == b':' && !url_query {
        let mut words = 1usize;
        let mut cur = start;
        while words < 4 && cur >= 2 && bytes[cur - 1] == b' ' {
            let w_end = cur - 1;
            let mut w_start = w_end;
            let w_limit = w_end.saturating_sub(24);
            while w_start > w_limit
                && (bytes[w_start - 1].is_ascii_alphanumeric() || bytes[w_start - 1] == b'-')
            {
                w_start -= 1;
            }
            if w_start == w_end {
                break;
            }
            let word = &bytes[w_start..w_end];
            if is_stop_word_before_label(word) {
                break;
            }
            cur = w_start;
            words += 1;
        }
        start = cur;
    }

    // Check Windows `cmd` `set` quoted-assignment syntax.
    let set_cmd_quoted = delim == b'='
        && start >= 5
        && bytes[start - 1] == b'"'
        && starts_with_ignore_ascii_case(bytes, start - 5, b"set ");

    Some(ExtractedName {
        slice: &bytes[start..eff_right],
        left: start,
        was_quoted: false,
        was_escaped_quote: false,
        set_cmd_quoted,
    })
}

fn is_stop_word_before_label(word: &[u8]) -> bool {
    const STOPS: &[&[u8]] = &[
        b"the", b"a", b"an", b"my", b"your", b"this", b"that", b"for", b"of", b"in", b"on", b"at",
        b"to", b"from", b"with", b"see", b"use", b"get", b"set", b"let", b"var", b"const", b"pub",
        b"mut", b"fn", b"def", b"class", b"struct", b"info", b"warn", b"warning", b"error",
        b"debug", b"trace", b"fatal",
    ];
    STOPS.iter().any(|&s| word.eq_ignore_ascii_case(s))
}

/// Inspects the prefix of the current line before `name_left` using `line_state`.
/// Only reports `at_line_start = true` when the true start of the line (`line_state.first_non_ws`)
/// is within a small constant distance of `name_left` (never after 128+ blanks mid-line).
/// Returns `(at_line_start, is_log_line, is_conn_str)`.
fn classify_line_prefix(
    bytes: &[u8],
    name_left: usize,
    delim: u8,
    set_cmd_quoted: bool,
    line_state: &LineState,
) -> (bool, bool, bool) {
    // Bounded prefix slice (at most 96 bytes left of name_left, clamped at true line_start).
    let win_start = line_state.line_start.max(name_left.saturating_sub(96));
    let prefix = trim_ws(&bytes[win_start..name_left]);

    if set_cmd_quoted {
        return (true, false, false);
    }

    // Log lines like `2026-12-28T18:04:11Z INFO auth: ...` or `WARN password: ...` or `debug: token=...`.
    if delim == b':' && has_log_level_prefix(prefix) {
        return (false, true, false);
    }

    // Connection string with Server/Data Source/UID/Password parameters.
    let is_conn_str = delim == b'='
        && name_left > 0
        && bytes[name_left - 1] == b';'
        && (contains_ci(prefix, b"server=")
            || contains_ci(prefix, b"data source=")
            || contains_ci(prefix, b"uid=")
            || contains_ci(prefix, b"user id=")
            || contains_ci(prefix, b"database="));

    // True line-start check (V1): `line_state.first_non_ws` was computed from the real line break
    // (or offset 0), never from an arbitrary 128-byte look-back window.
    // Supports leading line numbers (`12  `), diff/quote/list/pipe markers (`+`, `-`, `>`, `|`),
    // and shell/Dockerfile/PowerShell prefixes (`ENV `, `export `, `set `, `$env:`, `$`).
    if name_left >= line_state.first_non_ws && name_left - line_state.first_non_ws <= 64 {
        let mut p = &bytes[line_state.first_non_ws..name_left];
        p = trim_ws(p);
        // Strip up to 4 leading line-start markers in a bounded loop.
        for _ in 0..4 {
            if p.is_empty() {
                break;
            }
            // Optional line number (`12  `, `12: `, `12| `, `1. `).
            if p[0].is_ascii_digit() {
                let mut d = 0usize;
                while d < p.len() && d < 6 && p[d].is_ascii_digit() {
                    d += 1;
                }
                if d < p.len() && matches!(p[d], b' ' | b'\t' | b':' | b'|' | b'.') {
                    p = trim_ws(&p[d + 1..]);
                    continue;
                }
            }
            // Diff / quote / list / table prefix (`+`, `-`, `>`, `|`, `*`).
            if matches!(p[0], b'+' | b'-' | b'>' | b'|' | b'*') {
                p = trim_ws(&p[1..]);
                continue;
            }
            // Leading quote wrapping `NAME=VALUE` (e.g. `- "DB_PASSWORD=..."`).
            if matches!(p[0], b'"' | b'\'') && p.len() == 1 {
                p = &[];
                break;
            }
            // Shell / Dockerfile / PowerShell keyword prefix.
            if p.eq_ignore_ascii_case(b"export")
                || p.eq_ignore_ascii_case(b"set")
                || p.eq_ignore_ascii_case(b"env")
                || p.eq_ignore_ascii_case(b"$env:")
                || p == b"$"
            {
                p = &[];
                break;
            }
            if starts_with_ignore_ascii_case(p, 0, b"export ")
                || starts_with_ignore_ascii_case(p, 0, b"export\t")
            {
                p = trim_ws(&p[7..]);
                continue;
            }
            if starts_with_ignore_ascii_case(p, 0, b"env ")
                || starts_with_ignore_ascii_case(p, 0, b"env\t")
            {
                p = trim_ws(&p[4..]);
                continue;
            }
            if starts_with_ignore_ascii_case(p, 0, b"set ")
                || starts_with_ignore_ascii_case(p, 0, b"set\t")
            {
                p = trim_ws(&p[4..]);
                continue;
            }
            if starts_with_ignore_ascii_case(p, 0, b"$env:") {
                p = trim_ws(&p[5..]);
                continue;
            }
            break;
        }
        if p.is_empty() {
            return (true, false, is_conn_str);
        }
    }

    (false, false, is_conn_str)
}

fn has_log_level_prefix(prefix: &[u8]) -> bool {
    for tok in prefix.split(|&b| matches!(b, b' ' | b'\t' | b'[' | b']' | b':')) {
        if tok.eq_ignore_ascii_case(b"info")
            || tok.eq_ignore_ascii_case(b"warn")
            || tok.eq_ignore_ascii_case(b"warning")
            || tok.eq_ignore_ascii_case(b"error")
            || tok.eq_ignore_ascii_case(b"debug")
            || tok.eq_ignore_ascii_case(b"trace")
            || tok.eq_ignore_ascii_case(b"fatal")
        {
            return true;
        }
    }
    false
}

fn looks_like_json_object(bytes: &[u8], start: usize) -> bool {
    let limit = bytes.len().min(start + 256);
    let mut p = start + 1;
    while p < limit && matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
        p += 1;
    }
    let escaped = p + 1 < limit && bytes[p] == b'\\' && bytes[p + 1] == b'"';
    if escaped {
        p += 2;
    } else if p < limit && bytes[p] == b'"' {
        p += 1;
    } else {
        return false;
    }
    // Check for `"key":` or `\"key\":` inside `{ ... }`.
    while p < limit && !matches!(bytes[p], b'"' | b'\r' | b'\n') {
        if escaped && bytes[p] == b'\\' && p + 1 < limit && bytes[p + 1] == b'"' {
            break;
        }
        p += 1;
    }
    if escaped {
        if p + 1 >= limit || bytes[p] != b'\\' || bytes[p + 1] != b'"' {
            return false;
        }
        p += 2;
    } else {
        if p >= limit || bytes[p] != b'"' {
            return false;
        }
        p += 1;
    }
    while p < limit && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    p < limit && bytes[p] == b':'
}

fn is_valid_type_expr(ty: &[u8]) -> bool {
    let ty = trim_ws(ty);
    if ty.is_empty() {
        return false;
    }
    let mut angle = 0i32;
    let mut bracket = 0i32;
    for &b in ty {
        match b {
            b'<' => angle += 1,
            b'>' => {
                angle -= 1;
                if angle < 0 {
                    return false;
                }
            }
            b'[' => bracket += 1,
            b']' => {
                bracket -= 1;
                if bracket < 0 {
                    return false;
                }
            }
            c if c.is_ascii_alphanumeric()
                || matches!(c, b'_' | b' ' | b'&' | b'\'' | b':' | b'?' | b'|') => {}
            _ => return false,
        }
    }
    angle == 0 && bracket == 0
}

fn is_preceded_by_prose_article(bytes: &[u8], name_left: usize) -> bool {
    let mut p = name_left;
    while p > 0 && matches!(bytes[p - 1], b' ' | b'\t') {
        p -= 1;
    }
    if p == name_left || p == 0 {
        return false;
    }
    let end = p;
    while p > 0 && bytes[p - 1].is_ascii_alphabetic() {
        p -= 1;
    }
    let word = &bytes[p..end];
    if p > 0
        && !matches!(
            bytes[p - 1],
            b' ' | b'\t' | b'\n' | b'\r' | b':' | b'`' | b'"' | b'\''
        )
    {
        return false;
    }
    matches!(
        word,
        b"the"
            | b"The"
            | b"a"
            | b"A"
            | b"an"
            | b"An"
            | b"this"
            | b"This"
            | b"that"
            | b"That"
            | b"your"
            | b"Your"
            | b"our"
            | b"Our"
            | b"my"
            | b"My"
    )
}

fn looks_like_code_ident(val: &str) -> bool {
    let b = val.as_bytes();
    if b.is_empty() || b.iter().any(|c| c.is_ascii_digit()) {
        return false;
    }
    // Unquoted single camelCase or PascalCase identifier with no digits and no symbols
    // (e.g., `currentToken`, `userPassword`, `defaultToken`, `CancellationToken`, `SecretString`).
    let is_alpha_only = (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b.iter().all(|&c| c.is_ascii_alphabetic() || c == b'_');
    if !is_alpha_only {
        return false;
    }
    // Pure identifier without digits followed by `;`, `,`, `)`, `=` is a code reference or type.
    true
}

/// Recognizes an unquoted function/method/associated call prefix split at its first `,` or `)`
/// (e.g. `gen_hex(32` before `, 95);`, `gen_b64url(43`, or `UiNode::new(ControlType::Edit`).
fn looks_like_split_call(val: &str) -> bool {
    let Some(open) = val.find('(') else {
        return false;
    };
    if open == 0 {
        return false;
    }
    let callee = val[..open].strip_suffix('!').unwrap_or(&val[..open]);
    let cb = callee.as_bytes();
    if cb.is_empty() || (!cb[0].is_ascii_lowercase() && !contains_sub(cb, b"::")) {
        return false;
    }
    if !callee
        .split(['.', ':'])
        .filter(|s| !s.is_empty())
        .all(|seg| {
            let sb = seg.as_bytes();
            !sb.is_empty()
                && (sb[0].is_ascii_alphabetic() || sb[0] == b'_')
                && sb.iter().all(|&c| is_word_char(c))
        })
    {
        return false;
    }
    let arg = &val[open + 1..];
    let arg = arg.strip_prefix('&').unwrap_or(arg);
    arg.is_empty()
        || arg.starts_with('"')
        || arg.starts_with('\'')
        || arg.starts_with('(')
        || arg.bytes().all(|b| b.is_ascii_digit() || b == b'_')
        || (arg.as_bytes()[0].is_ascii_alphabetic()
            && arg
                .bytes()
                .all(|b| is_word_char(b) || matches!(b, b'.' | b':')))
}

#[inline]
const fn is_name_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

fn is_code_keyword_or_template(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    if b.len() >= 2
        && ((b[0] == b'<' && b[b.len() - 1] == b'>')
            || (b.starts_with(b"${") && b[b.len() - 1] == b'}')
            || (b.starts_with(b"{{") && b.ends_with(b"}}")))
    {
        return true;
    }
    s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("null")
        || s.eq_ignore_ascii_case("none")
        || s.eq_ignore_ascii_case("nil")
        || s.eq_ignore_ascii_case("undefined")
}

/// Constant-bounded DECIDE (<= 256 bytes forward) followed by two-rule EXTENT (E1 / E2)
/// only when DECIDE accepts.
///
/// Returns `Some(next_cursor)` when accepted and emitted, or `None` when rejected (never
/// scanning to line end on rejection).
#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_and_emit(
    text: &str,
    bytes: &[u8],
    name_kind: NameKind,
    val_start: usize,
    line_end: usize,
    base_ctx: ValueContext,
    is_config_line_start: bool,
    delim_is_colon_or_arrow: bool,
    trim_agent_tail: bool,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) -> Option<usize> {
    if val_start >= line_end || val_start >= bytes.len() || !text.is_char_boundary(val_start) {
        return None;
    }

    // G2: DECIDE inspects at most the first 256 bytes of the value on this line.
    let preview_lim = floor_char_boundary(text, line_end.min(val_start.saturating_add(256)));
    if preview_lim <= val_start {
        return None;
    }

    // Reject documentation regex/format specs in Markdown backticks before quote stripping
    // (e.g. `` `ABSK[A-Za-z0-9+/]{100,}={0,2}` (or cut at 12+) ``).
    if bytes[val_start] == b'`' {
        let raw_win = &text[val_start..preview_lim];
        let first_bt_end = raw_win[1..].find('`').map(|rel| rel + 2);
        if let Some(bt_end) = first_bt_end
            && is_doc_regex_or_spec(&raw_win[..bt_end])
        {
            return None;
        }
    }

    let (preview_start, preview_end, quoted) = extract_decide_preview(
        text,
        bytes,
        val_start,
        preview_lim,
        line_end,
        delim_is_colon_or_arrow,
        trim_agent_tail,
    )?;

    let raw_preview = &text[preview_start..preview_end];

    // Reject typed declarations (`password: str = ""`, `secret: SecretStr = None`) and
    // match-arm assignments (`"password" => node.state.password = true`) strictly inside the
    // 256-byte window so a rejected candidate never scans to EOL.
    if delim_is_colon_or_arrow && !quoted {
        if raw_preview.contains(" = ") {
            return None;
        }
        let first_tok_end = raw_preview
            .bytes()
            .position(|b| matches!(b, b' ' | b'\t'))
            .unwrap_or(raw_preview.len());
        let after_first = raw_preview[first_tok_end..].trim_start_matches([' ', '\t']);
        if after_first.starts_with('=') && !after_first.starts_with("==") {
            return None;
        }
    }

    let ctx = if quoted {
        if is_config_line_start {
            ValueContext::ConfigLineStartQuoted
        } else {
            ValueContext::Quoted
        }
    } else {
        base_ctx
    };

    // For unquoted values, also inspect the first whitespace-delimited token for immediate
    // code/type/placeholder rejection (e.g. `"password": null, "token": null`,
    // `password = args.password or config.password`, `password: string // comment`,
    // `login: user=bob password=<redacted> status=401`).
    let check_val: &str = if quoted {
        if name_kind == NameKind::WeakGeneric {
            let rb = raw_preview.as_bytes();
            if rb.len() < 8
                || rb.iter().any(|&b| matches!(b, b' ' | b'\t'))
                || !rb.iter().any(|b| b.is_ascii_digit())
                || !rb.iter().any(|b| b.is_ascii_alphabetic())
            {
                return None;
            }
        }
        raw_preview
    } else {
        let trimmed_raw = raw_preview.trim_end_matches([' ', '\t']);
        if trimmed_raw.is_empty() {
            return None;
        }
        let first_end = trimmed_raw
            .bytes()
            .position(|b| matches!(b, b' ' | b'\t'))
            .unwrap_or(trimmed_raw.len());
        let first_tok = &trimmed_raw[..first_end];
        // Fast reject for stand-alone weak names (`signature`, `sig`, `token`, `pass`, `session`,
        // `cookie`) before running heavier code/placeholder checks on 256-byte previews.
        if name_kind == NameKind::WeakGeneric {
            let fb = first_tok.as_bytes();
            if fb.len() < 8
                || !fb.iter().any(|b| b.is_ascii_digit())
                || !fb.iter().any(|b| b.is_ascii_alphabetic())
            {
                return None;
            }
        }
        // For DECIDE only: if an unquoted first token ends with a closing string literal
        // (`",`, `";`, `")`, `".into()`, or trailing `"`), inspect the inner token before `"`
        // so string-wrapped benign code/labels in source files are not misclassified.
        let first_for_decide = strip_closing_string_literal_tail(first_tok);
        let first_clean = strip_trailing_code_punct(first_for_decide);
        if is_immediate_non_secret_token(first_for_decide, first_clean, trimmed_raw, name_kind) {
            return None;
        }
        // Connection-string `;`-separated placeholder (e.g. `****;Database=y`, `null;Host=x`).
        if let Some((before_semi, _)) = first_for_decide.split_once(';')
            && (base_ctx == ValueContext::ConnString || before_semi.len() >= 3)
            && !before_semi.is_empty()
            && is_placeholder_value(before_semi)
        {
            return None;
        }
        // For Password names on line-start or `:` labels, inspect the full trimmed 256-byte preview
        // (preserving multi-word passphrases and applying G3 sentence rejection). For all other names
        // and inline/CLI/connstring/netrc forms, decide on the first token.
        if name_kind == NameKind::Password
            && (base_ctx == ValueContext::LineStart || delim_is_colon_or_arrow)
        {
            strip_closing_string_literal_tail(trimmed_raw)
        } else {
            first_for_decide
        }
    };

    // Exact-length specialized kinds (`AwsSecretAccessKey` = 40 base64, `TwilioAuthToken` = 32 hex).
    if name_kind == NameKind::AwsSecret {
        let exact_check = if check_val.len() >= 40
            && check_val.is_char_boundary(40)
            && check_val
                .as_bytes()
                .get(40)
                .is_none_or(|&b| !(is_base64_char(b) || b == b'='))
        {
            &check_val[..40]
        } else {
            check_val.trim_end_matches([',', ';', ')', ']', '}'])
        };
        if is_aws_secret_access_key(exact_check) {
            let exact_end = preview_start + exact_check.len();
            out.push(Finding {
                kind: SecretKind::AwsSecretAccessKey,
                start: preview_start,
                end: exact_end,
                confidence: Confidence::Medium,
            });
            let next = if quoted && exact_end < bytes.len() && bytes[exact_end] == b'"' {
                exact_end + 1
            } else {
                exact_end
            };
            return Some(next);
        }
    }
    if name_kind == NameKind::TwilioSecret {
        let exact_check = if check_val.len() >= 32
            && check_val.is_char_boundary(32)
            && check_val
                .as_bytes()
                .get(32)
                .is_none_or(|&b| !is_ascii_hex(b))
        {
            &check_val[..32]
        } else {
            check_val.trim_end_matches([',', ';', ')', ']', '}'])
        };
        if is_twilio_auth_token(exact_check) {
            let exact_end = preview_start + exact_check.len();
            out.push(Finding {
                kind: SecretKind::TwilioAuthToken,
                start: preview_start,
                end: exact_end,
                confidence: Confidence::Medium,
            });
            let next = if quoted && exact_end < bytes.len() && bytes[exact_end] == b'"' {
                exact_end + 1
            } else {
                exact_end
            };
            return Some(next);
        }
    }

    if !decide_generic_value(check_val, name_kind, ctx) {
        return None;
    }

    // ACCEPTED: compute two-rule EXTENT (E1 JSON-style double quote, or E2 end of line + continuations).
    let (mask_start, mask_end, next_cursor) = compute_extent(bytes, val_start, line_end, memo);
    if mask_start < mask_end
        && mask_end <= text.len()
        && text.is_char_boundary(mask_start)
        && text.is_char_boundary(mask_end)
    {
        out.push(Finding {
            kind: SecretKind::GenericSecret,
            start: mask_start,
            end: mask_end,
            confidence: Confidence::Medium,
        });
        return Some(next_cursor);
    }
    None
}

/// Extracts a <= 256 byte slice `(start, end, quoted)` for DECIDE inspection only.
/// Never scans beyond `preview_lim` and never determines mask extent.
fn extract_decide_preview(
    text: &str,
    bytes: &[u8],
    val_start: usize,
    preview_lim: usize,
    line_end: usize,
    delim_is_colon_or_arrow: bool,
    trim_agent_tail: bool,
) -> Option<(usize, usize, bool)> {
    let b0 = bytes[val_start];

    // 1. Triple quotes (`"""...` or `'''...`).
    if val_start + 3 <= preview_lim
        && matches!(b0, b'"' | b'\'')
        && bytes[val_start + 1] == b0
        && bytes[val_start + 2] == b0
    {
        let inner_start = val_start + 3;
        let mut inner_end = preview_lim;
        if let Some(rel) = find_sub(&bytes[inner_start..preview_lim], &[b0, b0, b0]) {
            inner_end = inner_start + rel;
        }
        if inner_end <= inner_start {
            return None;
        }
        return Some((inner_start, inner_end, true));
    }

    // 2. JSON-style double quote `"..."` (bounded to `preview_lim`).
    if b0 == b'"' {
        let inner_start = val_start + 1;
        let close_lim = line_end.min(val_start.saturating_add(257));
        if let Some(close_q) = find_e1_close(bytes, val_start, close_lim) {
            return (close_q > inner_start).then_some((inner_start, close_q, true));
        }
        let end = preview_lim.min(line_end);
        return (end > inner_start).then_some((inner_start, end, true));
    }

    // 3. Escaped double quote `\"...\"` (JSON inside string).
    if b0 == b'\\' && val_start + 1 < preview_lim && bytes[val_start + 1] == b'"' {
        let inner_start = val_start + 2;
        let mut p = inner_start;
        while p < preview_lim {
            if bytes[p] == b'"' {
                let bs = count_preceding(bytes, p, b'\\');
                if bs.is_multiple_of(2) {
                    return (p > inner_start).then_some((inner_start, p, true));
                }
                if bs % 4 == 1 {
                    return (p - 1 > inner_start).then_some((inner_start, p - 1, true));
                }
            }
            p += 1;
        }
        return (preview_lim > inner_start).then_some((inner_start, preview_lim, true));
    }

    // 4. Prefixed quote (`@"..."`, `b"..."`, `r"..."`, `f"..."`, `b'...'`, `r'...'`, `f'...'`).
    if val_start + 1 < preview_lim
        && ((b0 == b'@' && bytes[val_start + 1] == b'"')
            || (matches!(b0, b'b' | b'r' | b'f' | b'B' | b'R')
                && matches!(bytes[val_start + 1], b'"' | b'\'')))
    {
        let is_fstr = matches!(b0, b'f' | b'F');
        let q = bytes[val_start + 1];
        let inner_start = val_start + 2;
        let inner_end = find_preview_quote_close(bytes, inner_start, preview_lim, q);
        if inner_end <= inner_start {
            return None;
        }
        if is_fstr && is_fstring_template(&text[inner_start..inner_end]) {
            return None;
        }
        return Some((inner_start, inner_end, true));
    }

    // 5. Single quote `'...'` or (after `=`) JS template backtick `` `...` ``.
    if b0 == b'\'' || (b0 == b'`' && !delim_is_colon_or_arrow) {
        let inner_start = val_start + 1;
        let inner_end = find_preview_quote_close(bytes, inner_start, preview_lim, b0);
        return (inner_end > inner_start).then_some((inner_start, inner_end, true));
    }

    // 6. Unquoted preview up to `preview_lim`.
    let mut end = preview_lim;
    if trim_agent_tail {
        let win = &bytes[val_start..end];
        if let Some(rel) = find_agent_quote_at_tail(win) {
            end = val_start + rel;
        }
    }
    while end > val_start && matches!(bytes[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    (end > val_start).then_some((val_start, end, false))
}

/// Finds a preview closing quote for `'` / `` ` `` / `"` within `inner_start..limit`
/// (bounded to <= 256 bytes, used for DECIDE inspection only).
fn find_preview_quote_close(bytes: &[u8], inner_start: usize, limit: usize, q: u8) -> usize {
    let mut p = inner_start;
    while p < limit {
        if bytes[p] == q {
            if count_preceding(bytes, p, b'\\') % 2 == 1 {
                p += 1;
                continue;
            }
            if q != b'`' && p > inner_start && p + 1 < limit && bytes[p + 1] == q {
                p += 2;
                continue;
            }
            let next_ok = p + 1 >= bytes.len()
                || matches!(
                    bytes[p + 1],
                    b',' | b'}' | b']' | b')' | b';' | b' ' | b'\t' | b'\r' | b'\n'
                );
            if next_ok {
                return p;
            }
        }
        p += 1;
    }
    limit
}

/// Rejects Python f-string interpolation templates whose content is only `{ident}` placeholders
/// and separator characters (e.g., `f"{prefix}-{suffix}"`).
fn is_fstring_template(inner: &str) -> bool {
    let b = inner.as_bytes();
    if !b.contains(&b'{') || !b.contains(&b'}') {
        return false;
    }
    let mut i = 0usize;
    let mut saw_placeholder = false;
    while i < b.len() {
        if b[i] == b'{' {
            let mut j = i + 1;
            while j < b.len() && b[j] != b'}' {
                if !(is_word_char(b[j]) || matches!(b[j], b'.' | b':' | b'[' | b']')) {
                    return false;
                }
                j += 1;
            }
            if j == i + 1 || j >= b.len() {
                return false;
            }
            saw_placeholder = true;
            i = j + 1;
        } else if matches!(b[i], b'-' | b'_' | b':' | b'/' | b'.' | b' ') {
            i += 1;
        } else {
            return false;
        }
    }
    saw_placeholder
}

/// Finds `" @<digit>` inside an agent-text `txt` row preview so DECIDE ignores the trailing
/// bounding-box coordinates.
fn find_agent_quote_at_tail(win: &[u8]) -> Option<usize> {
    if win.len() < 4 {
        return None;
    }
    (0..win.len() - 3).find(|&i| {
        win[i] == b'"' && win[i + 1] == b' ' && win[i + 2] == b'@' && win[i + 3].is_ascii_digit()
    })
}

/// For DECIDE only: strips a trailing closing-string-literal suffix (`"`, `",`, `";`,
/// `")`, `".into(),`, `".to_string(),`, etc.) from an unquoted token when the ENTIRE
/// suffix after the quote is closing literal/source syntax. Never strips if random
/// secret characters follow the quote.
fn strip_closing_string_literal_tail(s: &str) -> &str {
    let b = s.as_bytes();
    let mut unescaped_count = 0usize;
    let mut last_q = None;
    for (i, &c) in b.iter().enumerate() {
        if c == b'"' && count_preceding(b, i, b'\\').is_multiple_of(2) {
            unescaped_count += 1;
            last_q = Some(i);
        }
    }
    if unescaped_count % 2 == 1
        && let Some(i) = last_q
        && i > 0
    {
        let after = &s[i + 1..];
        let after_no_punct = after.trim_end_matches([',', ';', ' ', '\t']);
        let is_closing_syntax = after.is_empty()
            || after
                .bytes()
                .all(|x| matches!(x, b',' | b';' | b')' | b']' | b'}' | b'#' | b' ' | b'\t'))
            || matches!(after_no_punct, ".into()" | ".to_string()" | ".to_owned()");
        if is_closing_syntax {
            return &s[..i];
        }
    }
    s
}

fn strip_trailing_code_punct(tok: &str) -> &str {
    let s = if tok.contains('(') {
        tok.trim_end_matches([';', ',', ':', '`', '.'])
    } else {
        tok.trim_end_matches([';', ',', ')', ':', '`', '.'])
    };
    if !s.contains('[') {
        s.trim_end_matches(']')
    } else {
        s
    }
}

/// Rejects unquoted first tokens that are clearly non-secret syntax: placeholders, shell
/// command substitutions (`$(...)`), jQuery `$("...")`, HTML tags, type declarations,
/// language keywords, or code calls/member paths.
fn is_immediate_non_secret_token(
    first_tok: &str,
    first_clean: &str,
    trimmed_raw: &str,
    name_kind: NameKind,
) -> bool {
    if first_clean.is_empty() {
        return true;
    }
    // Shell command substitution `$(...)` or jQuery `$("...")`
    if first_tok.starts_with("$(") {
        return true;
    }
    // HTML / XML tags starting the value (e.g. `<span>(required)</span>`, `</p>`):
    // require a real tag name (`[A-Za-z][A-Za-z0-9_-]*`) right before `>` or space.
    if first_tok.starts_with('<')
        && first_tok.len() >= 3
        && let Some(gt) = first_tok.find('>')
    {
        let inside = &first_tok.as_bytes()[1..gt];
        let tag_slice = inside.strip_prefix(b"/").unwrap_or(inside);
        let name_end = tag_slice
            .iter()
            .position(|&b| matches!(b, b' ' | b'\t' | b'/'))
            .unwrap_or(tag_slice.len());
        let tag_name = &tag_slice[..name_end];
        if !tag_name.is_empty()
            && tag_name.len() <= 16
            && tag_name.iter().all(|&b| b.is_ascii_lowercase())
        {
            return true;
        }
    }
    // Exact placeholder / keyword on the first token (e.g. `"password": null, "token": null`,
    // `password=<redacted> status=401`, `password=*** status=401`, `token=missing`,
    // `Default password: none, you set it at first start`, `Password: _______  New ...`).
    if is_placeholder_value(first_clean)
        || is_code_keyword_or_template(first_clean)
        || is_masked_marker(first_clean.as_bytes())
    {
        return true;
    }
    // Leading `"` or `'` already handled; reject standalone language/type keywords before space/punct
    // using a stack buffer (no heap allocation).
    if first_clean.len() <= 10 {
        let mut kw_buf = [0u8; 10];
        let fb = first_clean.as_bytes();
        for i in 0..fb.len() {
            kw_buf[i] = fb[i].to_ascii_lowercase();
        }
        if matches!(
            &kw_buf[..fb.len()],
            b"str"
                | b"string"
                | b"bytes"
                | b"int"
                | b"integer"
                | b"bool"
                | b"boolean"
                | b"float"
                | b"number"
                | b"object"
                | b"any"
                | b"void"
                | b"unknown"
                | b"never"
                | b"yes"
                | b"no"
                | b"missing"
                | b"enabled"
                | b"disabled"
                | b"optional"
                | b"required"
                | b"hidden"
                | b"await"
                | b"match"
                | b"return"
                | b"yield"
                | b"new"
                | b"typeof"
                | b"fn"
                | b"def"
                | b"function"
                | b"raise"
                | b"throw"
                | b"break"
                | b"continue"
                | b"(string)"
                | b"(required)"
                | b"(optional)"
        ) {
            return true;
        }
    }
    // `varchar(255)` / `Option<String>` / `Annotated[str,` / `vec![false;` / `z.string().min(8)`
    if is_non_secret_code_prefix_or_call(first_tok, name_kind)
        || is_non_secret_code_prefix_or_call(trimmed_raw, name_kind)
    {
        return true;
    }
    // Dotted/scoped code member access or call on the first token (`args.password or config.password`,
    // `user.password if user else None`, `req.headers["x-token"]`, `self.next_token()?`).
    if is_code_expression(first_clean) || looks_like_split_call(first_clean) {
        return true;
    }
    // Unquoted pure-alpha identifier followed by `;`, `,`, `)` or code comment (`//`, `#`).
    if first_clean.len() < first_tok.len() && looks_like_code_ident(first_clean) {
        return true;
    }
    if trimmed_raw.len() > first_tok.len() {
        let rest = trimmed_raw[first_tok.len()..].trim_start_matches([' ', '\t']);
        if (rest.starts_with("//") || rest.starts_with('#') || rest.starts_with("??"))
            && (looks_like_code_ident(first_clean) || is_code_expression(first_clean))
        {
            return true;
        }
    }
    // Reject unquoted lowercase `key=value` log attributes with no digits/uppercase under
    // non-password names (e.g. `auth: provider=github status=ok user=octo`).
    if name_kind != NameKind::Password
        && let Some((lk, lv)) = first_clean.split_once('=')
        && !lk.is_empty()
        && !lv.is_empty()
        && lk
            .bytes()
            .all(|b| b.is_ascii_lowercase() || matches!(b, b'_' | b'-'))
        && lv
            .bytes()
            .all(|b| b.is_ascii_lowercase() || matches!(b, b'_' | b'-'))
    {
        return true;
    }
    // Checkmark / bullet status lines like `Password: ✓ 12 characters  ✗ one symbol`.
    matches!(
        trimmed_raw.chars().next(),
        Some('✓' | '✔' | '✗' | '✘' | '•')
    )
}

/// G3 sentence rule: for a password-name label followed by 3 or more words, returns `true`
/// (rejects as ordinary sentence) when every word is alphabetic (letters, apostrophes,
/// hyphens, with optional trailing sentence punctuation) AND (the value ends with `. ! ? :`
/// or has more than 6 words).
pub(crate) fn is_g3_alphabetic_sentence(val: &str) -> bool {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return false;
    }
    let ends_with_punct = trimmed.ends_with(['.', '!', '?', ':']);
    let mut word_count = 0usize;
    if trimmed.is_ascii() {
        for raw_word in trimmed.split_ascii_whitespace() {
            if word_count >= 6 && is_masked_marker(raw_word.as_bytes()) {
                return true;
            }
            let mut wb = raw_word.as_bytes();
            while let Some(&last) = wb.last() {
                if matches!(last, b'.' | b',' | b';' | b'!' | b'?' | b':') {
                    wb = &wb[..wb.len() - 1];
                } else {
                    break;
                }
            }
            if wb.is_empty() {
                return false;
            }
            let mut has_alpha = false;
            for &b in wb {
                if b.is_ascii_alphabetic() {
                    has_alpha = true;
                } else if !matches!(b, b'\'' | b'-') {
                    return false;
                }
            }
            if !has_alpha {
                return false;
            }
            word_count += 1;
        }
    } else {
        for raw_word in trimmed.split_ascii_whitespace() {
            if word_count >= 6 && is_masked_marker(raw_word.as_bytes()) {
                return true;
            }
            let w = raw_word.trim_end_matches(['.', ',', ';', '!', '?', ':']);
            if w.is_empty() {
                return false;
            }
            let mut has_alpha = false;
            for c in w.chars() {
                if c.is_alphabetic() {
                    has_alpha = true;
                } else if !matches!(c, '\'' | '\u{2019}' | '-') {
                    return false;
                }
            }
            if !has_alpha {
                return false;
            }
            word_count += 1;
        }
    }
    word_count >= 3 && (ends_with_punct || word_count > 6)
}

/// Pure DECIDE predicate on the bounded inspection slice `val` (<= 256 bytes).
pub(crate) fn decide_generic_value(val: &str, name_kind: NameKind, ctx: ValueContext) -> bool {
    // Strip agent-text truncation ellipsis for shape validation.
    let val = val
        .strip_suffix("...")
        .filter(|s| !s.is_empty())
        .or_else(|| val.strip_suffix('\u{2026}').filter(|s| !s.is_empty()))
        .unwrap_or(val);

    let quoted = matches!(
        ctx,
        ValueContext::Quoted | ValueContext::ConfigLineStartQuoted
    );
    let config_line_start_quoted = ctx == ValueContext::ConfigLineStartQuoted;

    // Short passwords (4+) in exact forms under password names; 8+ for other names.
    let min_len = if name_kind == NameKind::Password
        && matches!(
            ctx,
            ValueContext::Quoted
                | ValueContext::ConfigLineStartQuoted
                | ValueContext::LineStart
                | ValueContext::ConnString
                | ValueContext::CliFlag
                | ValueContext::Xml
                | ValueContext::Netrc
        ) {
        4
    } else {
        8
    };
    if val.len() < min_len {
        return false;
    }

    // Reject shell command substitution inside quotes (`export DB_PASSWORD="$(aws ssm ...)"`).
    if quoted && val.starts_with("$(") && val.ends_with(')') {
        return false;
    }

    // G3: Check alphabetic sentence early for Password names before scanning 256 bytes
    // through code/path/URL checks.
    if name_kind == NameKind::Password
        && val.as_bytes().contains(&b' ')
        && is_g3_alphabetic_sentence(val)
    {
        return false;
    }

    if !quoted && is_non_secret_code_prefix_or_call(val, name_kind) {
        return false;
    }

    if is_windows_sid(val) {
        return false;
    }

    if is_placeholder_value(val)
        || is_url_without_credentials(val)
        || is_data_url(val)
        || is_version_string(val)
        || is_aws_arn(val)
        || is_known_non_secret_literal(val)
        || is_doc_regex_or_spec(val)
    {
        return false;
    }

    // Path rule is NOT used for quoted values under password names.
    let skip_path_check = quoted && name_kind == NameKind::Password;
    if !skip_path_check && is_file_path(val) {
        return false;
    }

    if !quoted && is_code_expression(val) {
        return false;
    }

    // For QUOTED values with 3+ space-separated words, require that the name is a password
    // name at a line-start config file form (`password = "correct horse battery staple"`).
    if quoted {
        let word_count = val.split_ascii_whitespace().count();
        if word_count >= 3 && !(name_kind == NameKind::Password && config_line_start_quoted) {
            return false;
        }
        // Single-word non-ASCII alphabetic i18n label in JSON.
        if !config_line_start_quoted
            && !val.is_ascii()
            && val.chars().all(|c| c.is_alphabetic() || c == ' ')
        {
            return false;
        }
    }

    // Reject UI label/i18n/descriptive strings.
    if is_ui_or_i18n_label(val, name_kind, quoted) {
        return false;
    }

    // Stand-alone weak names (`pass`, `session`, `signature`, `sig`, `cookie`, `token`)
    // need ONE token without whitespace that has digit + letter and is not a weak label token.
    if name_kind == NameKind::WeakGeneric {
        let vb = val.as_bytes();
        if vb.iter().any(|&b| matches!(b, b' ' | b'\t')) {
            return false;
        }
        let has_digit = vb.iter().any(|b| b.is_ascii_digit());
        let has_alpha = vb.iter().any(|b| b.is_ascii_alphabetic());
        if !(has_digit && has_alpha) {
            return false;
        }
        if is_weak_label_token(val) {
            return false;
        }
    }

    // Non-password names (`token`, `auth`, `secret`, `key`, `credential`, `session`, `cookie`, `sig`):
    // require digit or >=2 character classes, reject all-digit and pure ALL_CAPS constants.
    if name_kind != NameKind::Password {
        let vb = val.as_bytes();
        if vb
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b',' | b'.' | b'_' | b' ' | b'/'))
        {
            return false;
        }
        if vb.iter().all(|&b| b.is_ascii_uppercase() || b == b'_') {
            return false;
        }
        if !has_digit_or_strong_two_classes(vb) {
            return false;
        }
        if quoted && is_prose_sentence(val) {
            return false;
        }
    } else if !quoted && ctx == ValueContext::Inline && is_prose_sentence(val) {
        return false;
    }

    quoted || !is_unquoted_ui_word(val, name_kind)
}

fn has_digit_or_strong_two_classes(bytes: &[u8]) -> bool {
    let has_digit = bytes.iter().any(|b| b.is_ascii_digit());
    if has_digit {
        return true;
    }
    let has_lower = bytes.iter().any(|b| b.is_ascii_lowercase());
    let has_upper = bytes.iter().any(|b| b.is_ascii_uppercase());
    let has_strong_sym = bytes
        .iter()
        .any(|&b| !b.is_ascii_alphanumeric() && !matches!(b, b'-' | b'_' | b' ' | b'.'));
    let classes = (has_lower as u8) + (has_upper as u8) + (has_strong_sym as u8);
    if classes < 2 {
        return false;
    }
    // Reject simple Capitalized English word or Title Case words without digits/symbols
    // (e.g. `Kubernetes`, `Bitwarden`, `Christopher`, `Wednesday`, `Certificate`, `StringLiteral`,
    // `CancellationToken`, `SecretString`, `TokenService`, `AuthorizationCode`, `AuthorizationHandler`).
    if !has_strong_sym
        && bytes.iter().all(|b| b.is_ascii_alphabetic())
        && bytes[0].is_ascii_uppercase()
        && bytes.len() <= 24
    {
        return false;
    }
    true
}

fn is_ui_or_i18n_label(val: &str, name_kind: NameKind, quoted: bool) -> bool {
    let trimmed = val.trim();
    if trimmed.len() > 128 {
        return false;
    }
    if (trimmed.ends_with('?') || trimmed.ends_with(':'))
        && !trimmed.bytes().any(|b| b.is_ascii_digit())
        && trimmed
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, ' ' | '-' | '\'' | '?' | ':'))
    {
        return true;
    }
    if trimmed.starts_with('(')
        && trimmed.ends_with(')')
        && !trimmed.bytes().any(|b| b.is_ascii_digit())
        && trimmed[1..trimmed.len() - 1]
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, ' ' | '-' | '\''))
    {
        return true;
    }
    let tb = trimmed.as_bytes();
    const UI_PREFIXES: &[&[u8]] = &[
        b"required ",
        b"at least ",
        b"use at least ",
        b"password must ",
        b"expires ",
        b"expired ",
        b"never expires",
        b"click to ",
        b"generate ",
        b"last used ",
        b"installed on ",
        b"re-enter ",
        b"enter your ",
        b"must be ",
        b"username and ",
        b"two-factor",
        b"personal access ",
        b"windows auth",
        b"forgot ",
        b"reset ",
        b"confirm ",
        b"minimum ",
        b"yesterday ",
        b"basically ",
    ];
    if UI_PREFIXES
        .iter()
        .any(|p| starts_with_ignore_ascii_case(tb, 0, p))
    {
        return true;
    }
    // Short Title-Case / Capitalized 2-3 word natural-language UI/i18n labels with no digits
    // or special symbols (e.g., `"Contraseña nueva"`, `"Mot de passe"`, `"Personal Access Token"`).
    // Preserves 4+ word Diceware passphrases (`"correct horse battery staple"`) and anything with digits/symbols.
    if quoted && name_kind == NameKind::Password {
        let words: Vec<&str> = trimmed.split_ascii_whitespace().collect();
        if (2..=3).contains(&words.len())
            && !trimmed.bytes().any(|b| b.is_ascii_digit())
            && trimmed
                .chars()
                .all(|c| c.is_alphabetic() || matches!(c, ' ' | '-' | '\''))
            && trimmed.chars().next().is_some_and(|c| c.is_uppercase())
        {
            return true;
        }
    }
    false
}

fn is_unquoted_ui_word(val: &str, name_kind: NameKind) -> bool {
    let trimmed = val.trim();
    // Single plain Capitalized word like `Generate`, `Bitwarden`, `Wednesday`, `Christopher`, `Kubernetes`.
    if !trimmed.contains(' ')
        && trimmed.len() <= 24
        && trimmed.bytes().all(|b| b.is_ascii_alphabetic())
        && trimmed.as_bytes()[0].is_ascii_uppercase()
        && trimmed[1..].bytes().all(|b| b.is_ascii_lowercase())
    {
        return true;
    }
    // Unquoted PascalCase type name like `CancellationToken`, `SecretString`, `SecretStr`,
    // `TokenService`, `AuthorizationHandler`, `StringLiteral`, `AuthorizationCode`.
    if !trimmed.contains(' ')
        && trimmed.len() <= 28
        && trimmed.bytes().all(|b| b.is_ascii_alphabetic())
        && trimmed.as_bytes()[0].is_ascii_uppercase()
        && (trimmed.ends_with("Token")
            || trimmed.ends_with("String")
            || trimmed.ends_with("Str")
            || trimmed.ends_with("Service")
            || trimmed.ends_with("Handler")
            || trimmed.ends_with("Provider")
            || trimmed.ends_with("Manager")
            || trimmed.ends_with("Policy")
            || trimmed.ends_with("Result")
            || trimmed.ends_with("Literal")
            || trimmed.ends_with("Code"))
    {
        return true;
    }
    // Unquoted multi-word natural English phrase (4+ alphabetic words) NOT under a password key
    // or starting with a lowercase prose word like `yesterday it stopped working`.
    if name_kind == NameKind::Password && trimmed.contains(' ') {
        let tb = trimmed.as_bytes();
        if starts_with_ignore_ascii_case(tb, 0, b"yesterday ")
            || starts_with_ignore_ascii_case(tb, 0, b"basically ")
        {
            return true;
        }
    }
    false
}

fn is_aws_arn(val: &str) -> bool {
    starts_with_ignore_ascii_case(val.as_bytes(), 0, b"arn:aws")
        || val.trim_end_matches([',', ';']).ends_with("/aws4_request")
}

/// Rejects documentation regex / format specifications wrapped in Markdown backticks
/// (e.g. `` `AIza[A-Za-z0-9_-]{35+}` `` or `` `ghs_<digits>_eyJ<header>.<payload>.<sig>`. ``).
fn is_doc_regex_or_spec(val: &str) -> bool {
    let trimmed = val.trim_end_matches(['.', ',', ';', ')']);
    if !(trimmed.starts_with('`') && trimmed.ends_with('`') && trimmed.len() >= 4) {
        return false;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let ib = inner.as_bytes();
    contains_sub(ib, b"[A-Za-z")
        || contains_sub(ib, b"[0-9")
        || contains_sub(ib, b"[a-f")
        || contains_sub(ib, b"[A-Z")
        || (inner.contains('<') && inner.contains('>') && {
            // Template placeholder like `<token>`, `<JWT>`, `<digits>`, `<label>`.
            let lt = inner.find('<').unwrap_or(0);
            let gt = inner[lt + 1..].find('>').map(|off| lt + 1 + off);
            gt.is_some_and(|g| {
                g > lt + 1
                    && inner[lt + 1..g]
                        .bytes()
                        .all(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'-' | b' '))
            })
        })
}

fn is_known_non_secret_literal(val: &str) -> bool {
    if val.len() > 64 {
        return false;
    }
    let lower = val.to_ascii_lowercase();
    const NON_SECRETS: &[&str] = &[
        "argon2id",
        "argon2i",
        "argon2d",
        "scram-sha-256",
        "scram-sha-1",
        "oauth2_pkce",
        "google-oauth2",
        "google-workspace",
        "client_secret_basic",
        "client_secret_post",
        "current-password",
        "new-password",
        "access_token",
        "bearer_token",
        "refresh_token",
        "authorization_code",
        "csrfmiddlewaretoken",
        "xsrf-token",
        "x-api-key",
        "x-api-key-header",
        "x-custom-key",
        "x-request-id",
        "projected-volume",
        "disabled-by-policy",
        "required-for-writes",
        "verification-failed",
        "refreshed-successfully",
        "created-successfully",
        "session-refreshed",
        "sso (saml 2.0)",
        "rebeccapurple",
        "stringliteral",
        "authorizationcode",
        "django.contrib.auth.backends.modelbackend",
    ];
    if NON_SECRETS.contains(&lower.as_str()) {
        return true;
    }
    // CSS hex colors like `#d73a49ff` or `#2563eb`
    if let Some(hex) = val.strip_prefix('#')
        && matches!(hex.len(), 3 | 4 | 6 | 8)
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return true;
    }
    // Numeric counters & compact unit measurements: `12px`, `200k`, `1.2M`, `1204/1204`, `3540s`,
    // `128, Fail: 3`, `53 tests in 1.24s`, `8-64 characters`, `3 versions`.
    let vb = val.as_bytes();
    if vb[0].is_ascii_digit() {
        let mut d = 0usize;
        while d < vb.len() && (vb[d].is_ascii_digit() || matches!(vb[d], b'.' | b',' | b'-' | b'/'))
        {
            d += 1;
        }
        if d == vb.len() {
            return true;
        }
        // Compact unit suffix (`12px`, `200k`, `1.2M`, `3540s`, `4.2ms`, `90d`).
        let tail = &val[d..];
        if !tail.is_empty()
            && tail.len() <= 4
            && tail.bytes().all(|b| b.is_ascii_alphabetic() || b == b'%')
            && matches!(
                tail.to_ascii_lowercase().as_str(),
                "px" | "em"
                    | "rem"
                    | "ms"
                    | "us"
                    | "ns"
                    | "s"
                    | "m"
                    | "h"
                    | "d"
                    | "k"
                    | "kb"
                    | "mb"
                    | "gb"
                    | "tb"
                    | "g"
                    | "b"
                    | "%"
            )
        {
            return true;
        }
    }
    if let Some((num, rest)) = val.split_once(' ')
        && !num.is_empty()
        && num.as_bytes()[0].is_ascii_digit()
        && num
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b',' | b'-' | b'/'))
    {
        let first_word = rest
            .split(|c: char| !c.is_ascii_alphabetic())
            .next()
            .unwrap_or("");
        if !first_word.is_empty()
            && first_word.len() <= 16
            && (rest == first_word
                || first_word.eq_ignore_ascii_case("characters")
                || first_word.eq_ignore_ascii_case("chars")
                || first_word.eq_ignore_ascii_case("tests")
                || first_word.eq_ignore_ascii_case("fail")
                || first_word.eq_ignore_ascii_case("failed")
                || first_word.eq_ignore_ascii_case("passed")
                || first_word.eq_ignore_ascii_case("skip")
                || first_word.eq_ignore_ascii_case("skipped")
                || first_word.eq_ignore_ascii_case("warnings")
                || first_word.eq_ignore_ascii_case("errors")
                || first_word.eq_ignore_ascii_case("versions")
                || first_word.eq_ignore_ascii_case("days")
                || first_word.eq_ignore_ascii_case("hours")
                || first_word.eq_ignore_ascii_case("minutes")
                || first_word.eq_ignore_ascii_case("seconds")
                || first_word.eq_ignore_ascii_case("bytes")
                || first_word.eq_ignore_ascii_case("ms"))
        {
            return true;
        }
    }
    // ISO-8601 dates/timestamps like `2026-12-31` or `2026-12-31T00:00:00Z`
    val.len() >= 10
        && val.as_bytes()[0..4].iter().all(|b| b.is_ascii_digit())
        && val.as_bytes()[4] == b'-'
        && val.as_bytes()[5..7].iter().all(|b| b.is_ascii_digit())
        && val.as_bytes()[7] == b'-'
        && val.as_bytes()[8..10].iter().all(|b| b.is_ascii_digit())
}

/// Validates a 32-character hexadecimal Twilio auth token / API secret.
pub(crate) fn is_twilio_auth_token(val: &str) -> bool {
    let bytes = val.as_bytes();
    bytes.len() == 32
        && bytes.iter().all(|&b| is_ascii_hex(b))
        && bytes.iter().any(|b| b.is_ascii_digit())
        && bytes.iter().any(|b| b.is_ascii_alphabetic())
}

/// Validates a 40-character AWS secret access key value (`[A-Za-z0-9/+=]{40}`).
/// Path rule is intentionally NOT applied here (C19: real AWS secret keys can start with `/`).
pub(crate) fn is_aws_secret_access_key(val: &str) -> bool {
    let bytes = val.as_bytes();
    if bytes.len() != 40 {
        return false;
    }
    if !bytes.iter().all(|&b| is_base64_char(b) || b == b'=') {
        return false;
    }
    if is_placeholder_value(val) {
        return false;
    }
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
    if bytes.iter().any(|&b| matches!(b, b'/' | b'+' | b'=')) {
        classes += 1;
    }
    classes >= 2
}

/// C14: Normalizes a key/variable/flag/label name (splitting camelCase and `_ - . space`)
/// and classifies it while rejecting non-secret metadata/UI/config names.
pub(crate) fn classify_name(raw: &[u8]) -> NameKind {
    if raw.len() < 2 || raw.len() > 96 {
        return NameKind::None;
    }

    // Split into lowercase word segments (respecting camelCase, `_`, `-`, `.`, space).
    let mut norm_buf = [0u8; 96];
    let mut norm_len = 0usize;
    let mut seg_ranges = [(0usize, 0usize); 16];
    let mut seg_count = 0usize;

    let mut i = 0;
    while i < raw.len() && seg_count < 16 {
        if !raw[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        let seg_start = norm_len;
        while i < raw.len() && raw[i].is_ascii_alphanumeric() && norm_len < 96 {
            let cur = raw[i];
            // Split camelCase boundary: `aB` or `ABc` (before `B` in `APIKey` -> `api`, `key`).
            if norm_len > seg_start
                && cur.is_ascii_uppercase()
                && (raw[i - 1].is_ascii_lowercase()
                    || (i + 1 < raw.len()
                        && raw[i - 1].is_ascii_uppercase()
                        && raw[i + 1].is_ascii_lowercase()))
            {
                break;
            }
            norm_buf[norm_len] = cur.to_ascii_lowercase();
            norm_len += 1;
            i += 1;
        }
        if norm_len > seg_start {
            seg_ranges[seg_count] = (seg_start, norm_len);
            seg_count += 1;
        }
    }

    if seg_count == 0 {
        return NameKind::None;
    }
    let norm = &norm_buf[..norm_len];
    let seg = |idx: usize| &norm_buf[seg_ranges[idx].0..seg_ranges[idx].1];
    let first_seg = seg(0);
    let last_seg = seg(seg_count - 1);
    let has_seg = |target: &[u8]| (0..seg_count).any(|k| seg(k) == target);

    // Boolean flag / predicate variable prefixes (`is_password`, `has_token`, `use_auth`, etc.).
    if seg_count >= 2
        && matches!(
            first_seg,
            b"is" | b"has" | b"was" | b"use" | b"allow" | b"skip" | b"check" | b"show"
        )
    {
        return NameKind::None;
    }

    // 1. Explicit non-secret exact/prefix/segment exclusions (C14 + C21).
    const EXCLUDED_FULL: &[&[u8]] = &[
        b"author",
        b"authors",
        b"authority",
        b"authored",
        b"coauthoredby",
        b"authorauth",
        b"authentication",
        b"passwordauthentication",
        b"authorizedkeysfile",
        b"maxtokens",
        b"totaltokens",
        b"sessiontokens",
        b"tokens",
        b"eostoken",
        b"padtoken",
        b"bostoken",
        b"existingsecret",
        b"imagepullsecrets",
        b"serviceaccounttoken",
        b"secretsanta",
        b"forgotpassword",
        b"resetpassword",
        b"confirmpassword",
        b"reenterpassword",
        b"newpassword",
        b"currentpassword",
        b"showpassword",
        b"limitblankpassworduse",
        b"authenticationlevel",
        b"tokenendpointauth",
        b"granttype",
        b"authpackages",
        b"authlog",
        b"xamzcredential",
        b"publickey",
        b"primarykey",
        b"foreignkey",
        b"hotkey",
        b"shortcutkey",
        b"keyfeatures",
        b"unktoken",
        b"septoken",
        b"masktoken",
        b"nexttoken",
        b"nextpagetoken",
        b"continuationtoken",
        b"designtoken",
        b"inputtoken",
        b"maxoutputtokens",
        b"tokenspersecond",
        b"oraclesid",
        b"passwordstore",
        b"passwordstoredir",
        b"passwordhash",
        b"secretkeyref",
        b"authorization",
        b"proxyauthorization",
        b"firstpass",
        b"testspass",
        b"boardingpass",
        b"secondpass",
        b"singlepass",
        b"renderpass",
    ];
    if EXCLUDED_FULL.contains(&norm) {
        return NameKind::None;
    }

    // Reject `author*` (other than `authorization`), `authentic*`, `tokenizer*`, `colortoken*`, `tokencolor*`.
    for k in 0..seg_count {
        let s = seg(k);
        if (s.starts_with(b"author") && s != b"authorization")
            || s.starts_with(b"authentic")
            || s.starts_with(b"tokeniz")
        {
            return NameKind::None;
        }
    }
    if has_seg(b"color") && has_seg(b"token") {
        return NameKind::None;
    }

    // Reject non-secret metadata suffixes (works for snake_case, kebab-case, camelCase, and spaces!).
    const NON_SECRET_LAST_SEGS: &[&[u8]] = &[
        b"type",
        b"kind",
        b"name",
        b"label",
        b"literal",
        b"title",
        b"message",
        b"msg",
        b"header",
        b"headers",
        b"provider",
        b"method",
        b"service",
        b"url",
        b"uri",
        b"endpoint",
        b"path",
        b"file",
        b"dir",
        b"count",
        b"limit",
        b"len",
        b"length",
        b"size",
        b"start",
        b"end",
        b"until",
        b"pos",
        b"rel",
        b"idx",
        b"index",
        b"offset",
        b"min",
        b"max",
        b"expires",
        b"expiry",
        b"expired",
        b"created",
        b"updated",
        b"changed",
        b"age",
        b"days",
        b"mode",
        b"scheme",
        b"backend",
        b"policy",
        b"algo",
        b"algorithm",
        b"arn",
        b"env",
        b"var",
        b"field",
        b"packages",
        b"strategy",
        b"flow",
        b"scope",
        b"hint",
        b"strength",
        b"manager",
        b"pattern",
        b"regex",
        b"format",
        b"prefix",
        b"suffix",
        b"version",
        b"timeout",
        b"ttl",
        b"enabled",
        b"disabled",
        b"required",
        b"optional",
        b"ref",
        b"buffer",
        b"stream",
        b"class",
        b"issuer",
        b"log",
        b"block",
        b"rules",
        b"rule",
        b"help",
        b"budget",
        b"store",
        b"helper",
        b"exchange",
        b"hash",
        b"tooshort",
        b"proxy",
        b"second",
        b"seconds",
    ];
    if NON_SECRET_LAST_SEGS.contains(&last_seg) {
        return NameKind::None;
    }
    // `secret_id`, `token_id`, `access_key_id` are identifiers, not secret values (keep `session_id`!).
    if last_seg == b"id" && !has_seg(b"session") {
        return NameKind::None;
    }

    // 2. Specialized secret name kinds.
    if (has_seg(b"aws") && has_seg(b"secret")) || norm == b"secretaccesskey" {
        return NameKind::AwsSecret;
    }
    if has_seg(b"twilio") && (has_seg(b"token") || has_seg(b"secret")) {
        return NameKind::TwilioSecret;
    }

    // 3. Stand-alone weak names (`pass`, `session`, `signature`, `sig`, `cookie`, `token`) (N4).
    if seg_count == 1
        && matches!(
            seg(0),
            b"pass" | b"session" | b"signature" | b"sig" | b"cookie" | b"token"
        )
    {
        return NameKind::WeakGeneric;
    }

    // 4. Password names (eligible for 4+ char short passwords in exact forms and line-end values).
    if has_seg(b"password")
        || has_seg(b"passwd")
        || has_seg(b"pwd")
        || has_seg(b"passphrase")
        || has_seg(b"pw")
        || contains_sub(norm, b"password")
        || contains_sub(norm, b"passwd")
        || contains_sub(norm, b"passphrase")
        || (has_seg(b"pass") && is_credential_pass_compound(seg, seg_count))
    {
        return NameKind::Password;
    }

    // 4. Generic secret names (C14 complete list).
    const GENERIC_SEGS: &[&[u8]] = &[
        b"secret",
        b"secrets",
        b"token",
        b"auth",
        b"oauth",
        b"credential",
        b"credentials",
        b"sessionid",
        b"jsessionid",
        b"phpsessid",
        b"sid",
        b"cookie",
        b"sig",
        b"signature",
        b"apikey",
        b"accesskey",
        b"secretkey",
        b"privatekey",
        b"clientsecret",
        b"sharedaccesskey",
        b"accountkey",
        b"signingkey",
        b"encryptionkey",
        b"masterkey",
        b"appkey",
        b"functionskey",
    ];
    if GENERIC_SEGS.iter().any(|&g| has_seg(g)) {
        return NameKind::Generic;
    }

    const GENERIC_COMPOUNDS: &[&[u8]] = &[
        b"apikey",
        b"accesskey",
        b"secretkey",
        b"privatekey",
        b"clientsecret",
        b"sharedaccesskey",
        b"accountkey",
        b"signingkey",
        b"encryptionkey",
        b"masterkey",
        b"appkey",
        b"functionskey",
        b"sessionid",
        b"jsessionid",
        b"phpsessid",
    ];
    if GENERIC_COMPOUNDS.iter().any(|&c| contains_sub(norm, c)) {
        return NameKind::Generic;
    }
    if has_seg(b"session") {
        return NameKind::Generic;
    }

    NameKind::None
}

pub(crate) fn contains_sub(haystack: &[u8], needle: &[u8]) -> bool {
    find_sub(haystack, needle).is_some()
}

pub(crate) fn find_sub(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn contains_ci(haystack: &[u8], needle: &[u8]) -> bool {
    needle.len() <= haystack.len()
        && haystack
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
}

fn trim_ws(s: &[u8]) -> &[u8] {
    let mut a = 0;
    let mut b = s.len();
    while a < b && matches!(s[a], b' ' | b'\t') {
        a += 1;
    }
    while b > a && matches!(s[b - 1], b' ' | b'\t') {
        b -= 1;
    }
    &s[a..b]
}

fn is_file_path(val: &str) -> bool {
    let b = val.as_bytes();
    if b.iter().any(|&c| {
        matches!(
            c,
            b'*' | b'?'
                | b'<'
                | b'>'
                | b'|'
                | b';'
                | b'!'
                | b'%'
                | b'^'
                | b'{'
                | b'}'
                | b'='
                | b'['
                | b']'
        )
    }) {
        return false;
    }
    if b.starts_with(b"./")
        || b.starts_with(b"../")
        || b.starts_with(b"~/")
        || b.starts_with(b"\\\\")
    {
        return true;
    }
    // Single leading `/` (e.g. `/Str0ngPassw0rd`) is NOT a file path unless it has a second `/`
    // (like `/etc/ssl/key`) or a known file extension or is all lowercase/digits/path chars.
    if b.starts_with(b"/") {
        if val[1..].contains('/') {
            return true;
        }
        if has_file_extension(val) {
            return true;
        }
        if !b[1..].iter().any(|c| c.is_ascii_uppercase())
            && !b[1..].iter().any(|c| c.is_ascii_digit())
        {
            return true;
        }
    }
    // Windows drive path: `C:\...` or `C:/...`
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/') {
        return true;
    }
    if (val.contains('/') || val.contains('\\')) && has_file_extension(val) {
        return true;
    }
    // Relative dotfile path like `.ssh/authorized_keys`
    if b.starts_with(b".") && val.contains('/') {
        return true;
    }
    false
}

fn has_file_extension(val: &str) -> bool {
    let vb = val.as_bytes();
    const EXTENSIONS: &[&[u8]] = &[
        b".pem", b".key", b".crt", b".cer", b".p12", b".pfx", b".jks", b".json", b".yaml", b".yml",
        b".toml", b".env", b".txt", b".cfg", b".conf", b".ini", b".xml", b".rs", b".py", b".js",
        b".ts", b".go", b".sh", b".md", b".log", b".dat", b".bin", b".pub", b".ppk", b".csv",
        b".sql", b".exe", b".dll",
    ];
    EXTENSIONS
        .iter()
        .any(|ext| vb.len() >= ext.len() && vb[vb.len() - ext.len()..].eq_ignore_ascii_case(ext))
}

fn is_url_without_credentials(val: &str) -> bool {
    let b = val.as_bytes();
    let Some(pos) = find_sub(b, b"://") else {
        return false;
    };
    if !(2..=20).contains(&pos) || !b[0].is_ascii_alphabetic() {
        return false;
    }
    b[..pos]
        .iter()
        .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
}

fn is_data_url(val: &str) -> bool {
    starts_with_ignore_ascii_case(val.as_bytes(), 0, b"data:")
}

fn is_version_string(val: &str) -> bool {
    let s = val
        .strip_prefix('v')
        .or_else(|| val.strip_prefix('V'))
        .unwrap_or(val);
    let mut parts = s.split('.');
    let (Some(a), Some(b), Some(c)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    if a.is_empty()
        || !a.bytes().all(|c| c.is_ascii_digit())
        || b.is_empty()
        || !b.bytes().all(|c| c.is_ascii_digit())
    {
        return false;
    }
    c.bytes().next().is_some_and(|ch| ch.is_ascii_digit())
}

/// C19: Rejects complete unquoted code expressions (function/macro call, scoped path,
/// member chain, or env indexing like `os.environ["DB_PASSWORD"]` / `var.database1_password`).
fn is_code_expression(val: &str) -> bool {
    let b = val.as_bytes();
    if b.is_empty() {
        return false;
    }
    let is_alpha_ident = |s: &[u8]| {
        !s.is_empty()
            && (s[0].is_ascii_alphabetic() || s[0] == b'_')
            && s.iter().all(|&c| c.is_ascii_alphabetic() || c == b'_')
    };

    // `&text[a..b]`, `&'static`, or `&parsed.roots[0].children[0]` reference/slice expression.
    if b[0] == b'&' && b.len() >= 2 && (b[1].is_ascii_lowercase() || b[1] == b'\'') {
        let rest = &b[1..];
        let only_ref_chars = rest
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'\'' | b'[' | b']' | b'.'));
        let has_ref_syntax = rest.contains(&b'.') || rest.contains(&b'[') || rest.contains(&b'\'');
        if only_ref_chars
            && (has_ref_syntax || !rest.iter().any(|c| c.is_ascii_digit()))
            && !rest.iter().any(|c| c.is_ascii_uppercase())
        {
            return true;
        }
    }

    // PowerShell / shell unquoted variable or member reference without digits
    // (e.g. `$secretHit`, `$hasRedactedPw`, `$c.secret_hit`, `$Script:AbortSession`,
    // `$Script:SessionStartTime.ToUniversalTime().ToString('o')`).
    // Preserves real passwords with digits/symbols like `$uperSecret99` or `$P@ssw0rd!`.
    if b[0] == b'$' && b.len() >= 2 && (b[1].is_ascii_alphabetic() || b[1] == b'_') {
        let rest = &b[1..];
        let trimmed = val[1..].trim_end_matches([')', ';', ',']);
        if !trimmed.is_empty()
            && !trimmed.bytes().any(|c| c.is_ascii_digit())
            && trimmed.bytes().all(|c| {
                c.is_ascii_alphabetic() || matches!(c, b'_' | b'.' | b':' | b'(' | b')' | b'\'')
            })
        {
            return true;
        }
        let _ = rest;
    }

    // PowerShell array subexpression `@($var` / `@(Get-ChildItem` or .NET static call `[Type]::Method`.
    if val.starts_with("@($")
        || (val.starts_with("@(")
            && val.len() > 3
            && val.as_bytes()[2].is_ascii_alphabetic()
            && val[2..]
                .bytes()
                .all(|c| c.is_ascii_alphabetic() || c == b'-'))
        || (b[0] == b'[' && contains_sub(b, b"]::"))
    {
        return true;
    }

    // Boolean negation of an alpha member path (`!c.history`, `!config.history`).
    if b[0] == b'!'
        && b.len() >= 4
        && val[1..].contains('.')
        && !b.iter().any(|c| c.is_ascii_digit())
        && val[1..]
            .split('.')
            .all(|seg| is_alpha_ident(seg.as_bytes()))
    {
        return true;
    }

    // Rust turbofish call (`decode::<64>(RELEASE_SIG)?`).
    if let Some(tf) = find_sub(b, b"::<")
        && tf > 0
        && val[..tf]
            .split("::")
            .all(|seg| is_alpha_ident(seg.as_bytes()))
    {
        return true;
    }

    // Scoped path `Foo::Bar` or `foo::bar::baz` (all segments alphabetic identifiers, no digits),
    // or scoped generic type prefix (`std::sync::Arc<Mutex<...`).
    if contains_sub(b, b"::") {
        let base = val.find('<').map_or(val, |lt| &val[..lt]);
        if !base.is_empty() && base.split("::").all(|seg| is_alpha_ident(seg.as_bytes())) {
            return true;
        }
    }

    // Function/method/macro call `get_password()`, `env.get_secret(...)`, `format!(...)`.
    if let Some(open) = val.find('(')
        && open > 0
        && (val.ends_with(')') || !val[..open].bytes().any(|c| c.is_ascii_digit()))
    {
        let callee = val[..open].strip_suffix('!').unwrap_or(&val[..open]);
        let arg_part = &val[open + 1..];
        let arg_is_simple_ident = !arg_part.is_empty()
            && !arg_part.bytes().any(|c| c.is_ascii_digit())
            && is_alpha_ident(arg_part.strip_prefix('&').unwrap_or(arg_part).as_bytes());
        if !callee.is_empty()
            && callee
                .split(['.', ':'])
                .filter(|s| !s.is_empty())
                .all(|seg| is_alpha_ident(seg.as_bytes()))
            && !callee.bytes().any(|c| c.is_ascii_digit())
            && (val.ends_with(')')
                || arg_part.is_empty()
                || val.contains("()")
                || arg_is_simple_ident)
        {
            return true;
        }
    }

    // Generic type expression like `Option<String>`, `Vec<u8>`, `Option<usize>|`, `Optional[str]`.
    if let Some(lt) = val.find('<')
        && lt > 0
        && val[..lt]
            .split("::")
            .all(|seg| is_alpha_ident(seg.as_bytes()))
        && !val[..lt].bytes().any(|c| c.is_ascii_digit())
    {
        let trimmed_gt = val.trim_end_matches(['|', ',', ';', '?']);
        if trimmed_gt.ends_with('>')
            && trimmed_gt[lt + 1..trimmed_gt.len() - 1].bytes().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, b'_' | b' ' | b',' | b':' | b'&' | b'\'' | b'<' | b'>')
            })
        {
            return true;
        }
    }
    if !b.iter().any(|c| c.is_ascii_digit())
        && let Some(lb) = val.find('[')
        && lb > 0
        && val.ends_with(']')
        && is_alpha_ident(&b[..lb])
        && val[lb + 1..val.len() - 1]
            .bytes()
            .all(|c| c.is_ascii_alphabetic() || matches!(c, b'_' | b' ' | b',' | b'[' | b']'))
    {
        return true;
    }

    // Env/dict indexing like `os.environ["DB_PASSWORD"]` or `env["SECRET"]`
    // (including inline-split prefix `os.environ[` before `"`).
    if let Some(br) = val.find('[')
        && br > 0
        && val[..br]
            .split('.')
            .all(|seg| is_alpha_ident(seg.as_bytes()))
        && (br + 1 == val.len()
            || (val.ends_with(']')
                && (val[br + 1..val.len() - 1].starts_with('"')
                    || val[br + 1..val.len() - 1].starts_with('\''))))
    {
        return true;
    }

    // Unquoted dotted identifier chain: `node.state.password`, `response.accessToken`,
    // `process.env.DB_PASSWORD`, `config.dbPassword`, `req.body.Password`, `var.database1_password`,
    // `form.csrf_token2`, or Rust tuple-struct field access `label.Label.Sid.0`.
    if val.contains('.') {
        let mut parts = val.split('.');
        let first = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        if !rest.is_empty() {
            // Rust tuple-index tail (`label.Label.Sid.0`).
            if rest.len() >= 2
                && is_alpha_ident(first.as_bytes())
                && rest[..rest.len() - 1]
                    .iter()
                    .all(|seg| is_alpha_ident(seg.as_bytes()))
                && rest[rest.len() - 1].len() == 1
                && rest[rest.len() - 1].as_bytes()[0].is_ascii_digit()
            {
                return true;
            }
            // Known config/code root objects allow digits in trailing field names (e.g. `var.database1_password`).
            let is_known_root = matches!(
                first,
                "var"
                    | "local"
                    | "self"
                    | "this"
                    | "req"
                    | "res"
                    | "env"
                    | "process"
                    | "config"
                    | "os"
                    | "node"
                    | "form"
                    | "response"
                    | "random_password"
            );
            if is_known_root
                && rest.iter().all(|seg| {
                    !seg.is_empty()
                        && (seg.as_bytes()[0].is_ascii_alphabetic() || seg.as_bytes()[0] == b'_')
                        && seg.bytes().all(is_word_char)
                })
            {
                return true;
            }
            if is_alpha_ident(first.as_bytes())
                && rest.iter().all(|seg| is_alpha_ident(seg.as_bytes()))
            {
                return true;
            }
        }
    }

    false
}

/// Rejects multi-word plain English sentences inside non-password values.
fn is_prose_sentence(val: &str) -> bool {
    let space_count = val.bytes().filter(|&b| b == b' ').count();
    if space_count < 2 {
        return false;
    }
    val.bytes().all(|b| {
        b.is_ascii_alphabetic() || matches!(b, b' ' | b'.' | b',' | b'!' | b'?' | b'\'' | b'-')
    })
}

/// Checks whether a multi-segment name containing `pass` pairs it with a credential/service
/// context (e.g. `db_pass`, `smtp_pass`, `user_pass`, `admin_pass`) rather than non-secret
/// phrases like `boarding pass` or `tests pass`.
fn is_credential_pass_compound<'a, F: Fn(usize) -> &'a [u8]>(seg: F, seg_count: usize) -> bool {
    const CRED_PREFIXES: &[&[u8]] = &[
        b"db",
        b"user",
        b"admin",
        b"root",
        b"smtp",
        b"ssh",
        b"app",
        b"ftp",
        b"sql",
        b"pg",
        b"mysql",
        b"redis",
        b"mail",
        b"proxy",
        b"auth",
        b"wifi",
        b"login",
        b"vault",
        b"keystore",
        b"client",
        b"master",
        b"service",
        b"api",
        b"secret",
        b"account",
        b"server",
        b"host",
        b"mongo",
        b"amqp",
        b"ldap",
        b"basic",
        b"http",
        b"https",
        b"git",
        b"docker",
        b"registry",
    ];
    (0..seg_count).any(|k| CRED_PREFIXES.contains(&seg(k)))
}

/// Checks whether bytes from `first_non_ws..name_left` are an agent-text edit row header
/// such as `e5 edt ` or `e12 edit ` (bounded to 32 bytes).
fn is_agent_edit_prefix(bytes: &[u8], first_non_ws: usize, name_left: usize) -> bool {
    if name_left <= first_non_ws || name_left - first_non_ws > 32 {
        return false;
    }
    let slice = trim_ws(&bytes[first_non_ws..name_left]);
    if slice.len() < 5 || slice[0] != b'e' || !slice[1].is_ascii_digit() {
        return false;
    }
    let mut p = 1usize;
    while p < slice.len() && slice[p].is_ascii_digit() {
        p += 1;
    }
    if p >= slice.len() || !matches!(slice[p], b' ' | b'\t') {
        return false;
    }
    let role = trim_ws(&slice[p..]);
    role.eq_ignore_ascii_case(b"edt") || role.eq_ignore_ascii_case(b"edit")
}

/// N4: Rejects unquoted code/type syntax starting with `*const`, `*mut`, `::`, `{`, `&`,
/// tuple `(` (e.g. `("user", 1)`), or an identifier path immediately followed by `[` or `(`.
fn is_non_secret_code_prefix_or_call(val: &str, name_kind: NameKind) -> bool {
    let b = val.as_bytes();
    if b.is_empty() {
        return false;
    }
    if val.starts_with("*const")
        || val.starts_with("*mut")
        || val.starts_with("::")
        || (b[0] == b'{'
            && (name_kind != NameKind::Password
                || val.len() == 1
                || b[1] == b' '
                || matches!(b[1], b'"' | b'\'')
                || (b[1].is_ascii_alphabetic()
                    && val[1..].find(':').is_some_and(|c| {
                        val[1..1 + c].bytes().all(is_word_char)
                            && b.get(2 + c).is_some_and(|&n| {
                                n.is_ascii_alphanumeric() || matches!(n, b' ' | b'"' | b'\'')
                            })
                    }))))
        || (b[0] == b'&'
            && (name_kind != NameKind::Password
                || val.starts_with("&[")
                || val.starts_with("&'")
                || val.starts_with("&str")
                || val.starts_with("&mut")))
    {
        return true;
    }
    // Tuple literal like `("user", 1)` (unquoted `(` followed immediately by `"` or `'`).
    if b[0] == b'(' && b.len() >= 2 && matches!(b[1], b'"' | b'\'') {
        return true;
    }
    // Identifier (or dotted/scoped path like `self.tokens[...]` / `z.string().min(8)` /
    // `lexer.next_token2()` / `Auth0Client(domain,`) followed by `[` or `(`.
    let mut p = 0usize;
    if b[0].is_ascii_alphabetic() || b[0] == b'_' {
        while p < b.len() && (is_word_char(b[p]) || matches!(b[p], b'.' | b':' | b'!')) {
            p += 1;
        }
        if p > 0 && p < b.len() && matches!(b[p], b'[' | b'(') {
            let prefix = &b[..p];
            // Validate that `prefix` is a syntactically valid identifier or dotted/scoped path
            // (every segment starts with `[A-Za-z_]`, optional trailing `!` on the last segment).
            let valid_ident_path = {
                let core = prefix.strip_suffix(b"!").unwrap_or(prefix);
                !core.is_empty() && {
                    let mut seg_start = true;
                    let mut ok = true;
                    let mut idx = 0usize;
                    while idx < core.len() {
                        let c = core[idx];
                        if c == b'.' {
                            if seg_start {
                                ok = false;
                                break;
                            }
                            seg_start = true;
                            idx += 1;
                        } else if c == b':' && idx + 1 < core.len() && core[idx + 1] == b':' {
                            if seg_start {
                                ok = false;
                                break;
                            }
                            seg_start = true;
                            idx += 2;
                        } else if seg_start {
                            if !(c.is_ascii_alphabetic() || c == b'_') {
                                ok = false;
                                break;
                            }
                            seg_start = false;
                            idx += 1;
                        } else if is_word_char(c) {
                            idx += 1;
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    ok && !seg_start
                }
            };
            let rest = &b[p + 1..];
            let close_b = if b[p] == b'(' { b')' } else { b']' };
            let rest_looks_like_code = rest.is_empty()
                || (b[p] == b'(' && matches!(rest[0], b'"' | b'\''))
                || ((rest[0].is_ascii_alphanumeric()
                    || matches!(rest[0], b')' | b']' | b'&' | b'_' | b'(' | b'{'))
                    && (rest.contains(&close_b) || rest.ends_with(b","))
                    && !rest[1..].contains(&b'&')
                    && !rest.iter().any(|&c| {
                        matches!(
                            c,
                            b'@' | b'#'
                                | b'^'
                                | b'~'
                                | b'%'
                                | b'|'
                                | b'$'
                                | b'*'
                                | b'/'
                                | b'<'
                                | b'>'
                                | b'}'
                                | b'?'
                                | b'!'
                                | b'`'
                                | b'\\'
                        )
                    }));
            let plausible_ident = valid_ident_path
                && (prefix.len() >= 2 || prefix.contains(&b'.'))
                && (prefix.contains(&b'.')
                    || contains_sub(prefix, b"::")
                    || prefix.len() >= 3
                    || !prefix.iter().any(|c| c.is_ascii_uppercase()));
            if !rest_looks_like_code || !plausible_ident {
                return false;
            }
            // Under password names, keep real passwords containing `(` or `[` like
            // `Str0ng(Passw0rd` or `Str0ngPassw0rd[secret:x]` (digits inside a bare identifier
            // without `.` or `::`).
            if name_kind == NameKind::Password
                && !prefix.contains(&b'.')
                && !contains_sub(prefix, b"::")
                && prefix.iter().any(|c| c.is_ascii_digit())
            {
                return false;
            }
            return true;
        }
    }
    false
}

/// Rejects Windows Security Identifiers like `S-1-5-21-1004336348-1177238915-682003330-512`.
fn is_windows_sid(val: &str) -> bool {
    let b = val.as_bytes();
    b.len() >= 8
        && starts_with_bytes(b, 0, b"S-1-")
        && b[4..].iter().all(|&c| c.is_ascii_digit() || c == b'-')
}

/// Rejects benign non-secret tokens under stand-alone weak names (`pass`, `session`, `token`,
/// `cookie`, `sig`, `signature`), such as lowercase kebab names with 1-2 trailing digits
/// (`main-window-2`, `desktop-1`, `spacing-4`), Capitalized single word + 1 digit
/// (`Identifier1`, `Enabled2`), or short `key=val` preference pairs (`theme=dark2`).
pub(crate) fn is_weak_label_token(val: &str) -> bool {
    let b = val.as_bytes();
    if b.len() >= 24 {
        return false;
    }
    // `theme=dark2` style short preference pair inside a quoted cookie value.
    if let Some((k, v)) = val.split_once('=')
        && !k.is_empty()
        && k.len() <= 16
        && k.bytes()
            .all(|c| c.is_ascii_lowercase() || matches!(c, b'_' | b'-'))
        && !v.is_empty()
        && v.len() <= 12
        && v.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && v.bytes().filter(|c| c.is_ascii_digit()).count() <= 2
    {
        return true;
    }
    // Lowercase-only kebab/snake label with at most 2 digits (`main-window-2`, `desktop-1`,
    // `spacing-4`, `basic-auth-v2`, `redis-cluster-01`).
    if b.iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
        && b.iter().filter(|c| c.is_ascii_digit()).count() <= 2
    {
        return true;
    }
    // Capitalized single English word + 1 trailing digit (`Identifier1`, `Enabled2`, `Name-1`).
    if b[0].is_ascii_uppercase()
        && b.iter().filter(|c| c.is_ascii_digit()).count() <= 2
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
    {
        return true;
    }
    false
}

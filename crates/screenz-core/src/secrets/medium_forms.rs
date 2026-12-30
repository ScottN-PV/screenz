//! Extended Medium-confidence secret forms using separated DECIDE (<= 256 bytes) and
//! two-rule EXTENT (E1 JSON-style double quote; E2 end of line + continuations):
//! - XML elements (`<password>x</password>`) and attribute pairs (`key="ApiSecret" value="x"`,
//!   `<input type="password" value="x">`)
//! - Label-then-value tables (tab cells, next non-empty line, CSV header -> next row,
//!   agent-text 2-row, YAML Kubernetes `- name: X_PASSWORD` / `value: ...`)
//! - Command forms (`curl -u`/`--user`, `docker login -p`/`--password`, `sshpass -p`,
//!   PowerShell `ConvertTo-SecureString`, `.netrc` `password x`)

use super::medium::{
    NameKind, ValueContext, classify_name, decide_and_emit, decide_generic_value,
    is_aws_secret_access_key, is_g3_alphabetic_sentence, is_weak_label_token,
};
use super::util::{
    E1Memo, compute_e2_extent, compute_extent, find_e1_close, floor_char_boundary,
    has_word_boundary_before, is_placeholder_value, is_token_char, is_word_char, scan_while,
    starts_with_bytes, starts_with_ignore_ascii_case,
};
use super::{Confidence, Finding, SecretKind};

/// Handles XML elements (`<password>x</password>`) and XML/HTML tags with `key="Secret" value="x"`
/// or `type="password" value="x"` starting at `<` (`pos`).
pub(crate) fn try_xml_secret(
    text: &str,
    bytes: &[u8],
    pos: usize,
    line_end: usize,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) -> Option<usize> {
    if pos + 4 >= bytes.len() || bytes[pos] != b'<' || !bytes[pos + 1].is_ascii_alphabetic() {
        return None;
    }
    let tag_start = pos + 1;
    let tag_end = scan_while(bytes, tag_start, 48, |c| is_token_char(c) || c == b':');
    if tag_end == tag_start || tag_end >= bytes.len() {
        return None;
    }
    let tag_name = &bytes[tag_start..tag_end];

    // Case 1: `<password>value</password>` (simple element with no attributes).
    // Search up to 512 bytes on the same line for `</tag_name>` (allowing raw `<` inside value).
    if bytes[tag_end] == b'>' {
        let name_kind = classify_name(tag_name);
        if name_kind == NameKind::None {
            return None;
        }
        let val_start = tag_end + 1;
        let search_lim = line_end.min(val_start.saturating_add(512));
        let close_pos = find_xml_close_tag(bytes, val_start, search_lim, tag_name)?;
        if close_pos <= val_start {
            return None;
        }
        // DECIDE on at most the first 256 bytes of the element body.
        let preview_end = floor_char_boundary(text, close_pos.min(val_start.saturating_add(256)));
        if preview_end <= val_start || !text.is_char_boundary(val_start) {
            return None;
        }
        let val_preview = &text[val_start..preview_end];
        if name_kind == NameKind::AwsSecret && is_aws_secret_access_key(val_preview) {
            out.push(Finding {
                kind: SecretKind::AwsSecretAccessKey,
                start: val_start,
                end: close_pos,
                confidence: Confidence::Medium,
            });
            return Some(close_pos + 3 + tag_name.len());
        }
        if !decide_generic_value(val_preview, name_kind, ValueContext::Xml) {
            return None;
        }
        // Accepted: rule E2 masks to the end of the line (covering any embedded `<` cleanly).
        let (mask_end, next_cursor) = compute_e2_extent(bytes, val_start, memo);
        if mask_end > val_start
            && mask_end <= text.len()
            && text.is_char_boundary(val_start)
            && text.is_char_boundary(mask_end)
        {
            out.push(Finding {
                kind: SecretKind::GenericSecret,
                start: val_start,
                end: mask_end,
                confidence: Confidence::Medium,
            });
            return Some(next_cursor);
        }
        return None;
    }

    // Case 2: `<add key="ApiSecret" value="x" />` or `<input type="password" value="x">`.
    if !matches!(bytes[tag_end], b' ' | b'\t') {
        return None;
    }
    let tag_limit = line_end.min(tag_end.saturating_add(512));
    let mut close_gt = tag_end;
    while close_gt < tag_limit && !matches!(bytes[close_gt], b'>' | b'<' | b'\r' | b'\n') {
        close_gt += 1;
    }
    if close_gt >= tag_limit || bytes[close_gt] != b'>' {
        return None;
    }
    let attrs = &bytes[tag_end..close_gt];
    let key_attr = find_xml_attr(attrs, b"key")
        .or_else(|| find_xml_attr(attrs, b"name"))
        .or_else(|| {
            find_xml_attr(attrs, b"type")
                .filter(|(s, e)| attrs[*s..*e].eq_ignore_ascii_case(b"password"))
        });
    let (ks, ke) = key_attr?;
    let name_kind = classify_name(&attrs[ks..ke]);
    if name_kind == NameKind::None {
        return None;
    }
    let (vs, ve) = find_xml_attr(attrs, b"value")?;
    let abs_start = tag_end + vs;
    let abs_end = tag_end + ve;
    let preview_end = floor_char_boundary(text, abs_end.min(abs_start.saturating_add(256)));
    if preview_end <= abs_start || !text.is_char_boundary(abs_start) {
        return Some(close_gt + 1);
    }
    let val_preview = &text[abs_start..preview_end];
    if name_kind == NameKind::AwsSecret && is_aws_secret_access_key(val_preview) {
        out.push(Finding {
            kind: SecretKind::AwsSecretAccessKey,
            start: abs_start,
            end: abs_end,
            confidence: Confidence::Medium,
        });
        return Some(close_gt + 1);
    }
    if decide_generic_value(val_preview, name_kind, ValueContext::Xml) {
        out.push(Finding {
            kind: SecretKind::GenericSecret,
            start: abs_start,
            end: abs_end,
            confidence: Confidence::Medium,
        });
    }
    Some(close_gt + 1)
}

fn find_xml_close_tag(bytes: &[u8], start: usize, limit: usize, tag_name: &[u8]) -> Option<usize> {
    let need = 3 + tag_name.len();
    if start + need > limit {
        return None;
    }
    let mut p = start;
    while p + need <= limit {
        if bytes[p] == b'<'
            && bytes[p + 1] == b'/'
            && bytes[p + 2..p + 2 + tag_name.len()].eq_ignore_ascii_case(tag_name)
            && bytes[p + 2 + tag_name.len()] == b'>'
        {
            return Some(p);
        }
        p += 1;
    }
    None
}

fn find_xml_attr(attrs: &[u8], attr_name: &[u8]) -> Option<(usize, usize)> {
    let q_pos = find_xml_attr_start(attrs, attr_name)?;
    let q = attrs[q_pos];
    let val_start = q_pos + 1;
    let rel = attrs[val_start..].iter().position(|&b| b == q)?;
    Some((val_start, val_start + rel))
}

fn find_xml_attr_start(attrs: &[u8], attr_name: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i + attr_name.len() + 3 <= attrs.len() {
        if attrs[i..i + attr_name.len()].eq_ignore_ascii_case(attr_name)
            && (i == 0 || matches!(attrs[i - 1], b' ' | b'\t'))
        {
            let mut p = i + attr_name.len();
            while p < attrs.len() && matches!(attrs[p], b' ' | b'\t') {
                p += 1;
            }
            if p < attrs.len() && attrs[p] == b'=' {
                p += 1;
                while p < attrs.len() && matches!(attrs[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < attrs.len() && matches!(attrs[p], b'"' | b'\'') {
                    return Some(p);
                }
            }
        }
        i += 1;
    }
    None
}

/// Runs a single linear pass over lines for label-then-value forms and command forms.
pub(crate) fn scan_commands_and_labels(text: &str, labels_shown: bool, out: &mut Vec<Finding>) {
    // Spans the other detectors already masked, merged and sorted (a label line inside one is hidden).
    let mut spans: Vec<(usize, usize)> = out.iter().map(|f| (f.start, f.end)).collect();
    spans.sort_unstable();
    let mut earlier: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (s, e) in spans {
        match earlier.last_mut() {
            Some(l) if s <= l.1 => l.1 = l.1.max(e),
            _ => earlier.push((s, e)),
        }
    }
    let mut ei = 0usize;
    // Highest end of the findings of this function; one can start on an earlier line.
    let mut seen = out.len();
    let mut masked_to = 0usize;
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut prev_label: Option<(NameKind, bool, usize, usize)> = None; // (kind, was_agent_row, label_start, label_end)
    let mut prev_csv_col: Option<(usize, NameKind)> = None;
    let mut memo = E1Memo::default();
    let mut line_start = 0usize;

    while line_start < len {
        // Single fused pass over the line: finds line_end, trimmed bounds, structural flags,
        // and command-keyword triggers without reading the line bytes twice.
        let mut p = line_start;
        let mut first_non_ws = usize::MAX;
        let mut last_non_ws = line_start;
        let mut has_tab = false;
        let mut has_comma = false;
        let mut has_at = false;
        let mut has_eq = false;
        let mut has_space = false;
        let mut cmd_mask: u8 = 0; // bit 0: curl, 1: docker/sshpass, 2: convertto, 3: machine

        while p < len {
            let b = bytes[p];
            if matches!(b, b'\r' | b'\n') {
                break;
            }
            match b {
                b' ' => has_space = true,
                b'\t' => has_tab = true,
                _ => {
                    if first_non_ws == usize::MAX {
                        first_non_ws = p;
                    }
                    last_non_ws = p + 1;
                    match b {
                        b',' => has_comma = true,
                        b'@' => has_at = true,
                        b'=' => has_eq = true,
                        b'c' | b'C' if p + 3 < len => {
                            let n = bytes[p + 1];
                            if matches!(n, b'u' | b'U') {
                                cmd_mask |= 1;
                            } else if matches!(n, b'o' | b'O') && p + 21 < len {
                                cmd_mask |= 4;
                            }
                        }
                        b'd' | b'D' if p + 5 < len && matches!(bytes[p + 1], b'o' | b'O') => {
                            cmd_mask |= 2;
                        }
                        b's' | b'S' if p + 6 < len && matches!(bytes[p + 1], b's' | b'S') => {
                            cmd_mask |= 2;
                        }
                        b'm' | b'M' if p + 6 < len && matches!(bytes[p + 1], b'a' | b'A') => {
                            cmd_mask |= 8;
                        }
                        _ => {}
                    }
                }
            }
            p += 1;
        }
        let line_end = p;
        let next_line = if line_end < len {
            if bytes[line_end] == b'\r' && line_end + 1 < len && bytes[line_end + 1] == b'\n' {
                line_end + 2
            } else {
                line_end + 1
            }
        } else {
            len
        };

        if first_non_ws < last_non_ws {
            let line = &bytes[line_start..line_end];
            let trimmed = &bytes[first_non_ws..last_non_ws];
            let tlen = trimmed.len();

            // 1. Command forms on this line.
            if (has_space || has_tab) && cmd_mask != 0 && line.len() >= 10 {
                scan_line_commands(text, bytes, line_start, line_end, cmd_mask, &mut memo, out);
            }

            // 2. Tab-separated cells on this line: `<label>\t<value>`.
            if has_tab {
                scan_tab_cells(text, bytes, line_start, line_end, &mut memo, out);
            }

            // 3. CSV header -> next line column value.
            if let Some((col_idx, kind)) = prev_csv_col.take()
                && has_comma
                && let Some(cell_start) = nth_csv_cell_start(bytes, line_start, line_end, col_idx)
            {
                emit_csv_cell_value(text, bytes, kind, cell_start, line_end, &mut memo, out);
            }
            if has_comma && !has_at && !has_eq && tlen <= 200 {
                prev_csv_col = detect_csv_secret_header(bytes, line_start, line_end);
            }

            // 4. Consume pending label from previous non-empty line.
            if let Some((kind, was_agent_row, label_start, label_end)) = prev_label.take() {
                let label_raw = if label_start < label_end
                    && text.is_char_boundary(label_start)
                    && text.is_char_boundary(label_end)
                {
                    &text[label_start..label_end]
                } else {
                    ""
                };
                while earlier.get(ei).is_some_and(|f| f.1 <= label_start) {
                    ei += 1;
                }
                let label_raw = if !labels_shown || earlier.get(ei).is_some_and(|f| f.0 < label_end)
                {
                    ""
                } else {
                    label_raw
                };
                if was_agent_row {
                    if let Some(val_start) =
                        find_agent_text_row_value_start(bytes, line_start, line_end)
                    {
                        emit_label_value(
                            text,
                            bytes,
                            kind,
                            val_start,
                            last_non_ws,
                            line_end,
                            label_raw,
                            true,
                            &mut memo,
                            out,
                        );
                    }
                } else if let Some(val_start) = find_yaml_value_start(bytes, line_start, line_end) {
                    decide_and_emit(
                        text,
                        bytes,
                        kind,
                        val_start,
                        line_end,
                        ValueContext::LineStart,
                        true,
                        false,
                        false,
                        &mut memo,
                        out,
                    );
                } else {
                    let (ts, te) = trim_ws_span(bytes, line_start, line_end);
                    if ts < te {
                        emit_label_value(
                            text, bytes, kind, ts, te, line_end, label_raw, false, &mut memo, out,
                        );
                    }
                }
            }

            // 5. Check if THIS line establishes a label for the next non-empty line.
            if let Some(kind) = detect_yaml_name_line(trimmed) {
                prev_label = Some((kind, false, 0, 0));
            } else if !has_eq
                && tlen >= 10
                && trimmed[0] == b'e'
                && trimmed[1].is_ascii_digit()
                && let Some((kind, ls, le)) = detect_agent_label_row(trimmed)
            {
                prev_label = Some((kind, true, first_non_ws + ls, first_non_ws + le));
            } else if tlen <= 64
                && !has_eq
                && !has_at
                && let Some(kind) = detect_standalone_label(trimmed)
            {
                prev_label = Some((kind, false, first_non_ws, last_non_ws));
            }

            // Equal text is harmless only while the label line itself stays readable.
            for f in &out[seen..] {
                masked_to = masked_to.max(f.end);
            }
            seen = out.len();
            if let Some(l) = prev_label.as_mut()
                && masked_to > l.2
            {
                (l.2, l.3) = (0, 0);
            }
        }

        line_start = next_line;
    }
}

fn scan_tab_cells(
    text: &str,
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) {
    let mut cell_start = line_start;
    let mut prev_cell_kind = NameKind::None;

    while cell_start <= line_end {
        let mut cell_end = cell_start;
        while cell_end < line_end && bytes[cell_end] != b'\t' {
            cell_end += 1;
        }
        let (ts, te) = trim_ws_span(bytes, cell_start, cell_end);
        if prev_cell_kind != NameKind::None && ts < te {
            // If the cell starts with `:` or `=`, it is an assignment delimiter (`name\t:val`),
            // not a table value cell; let the assignment scanner handle it.
            if !matches!(bytes[ts], b':' | b'=')
                && emit_label_cell_value(text, bytes, prev_cell_kind, ts, te, line_end, memo, out)
            {
                return;
            }
            prev_cell_kind = NameKind::None;
        } else if ts < te {
            prev_cell_kind = detect_standalone_label(&bytes[ts..te]).unwrap_or(NameKind::None);
        } else {
            prev_cell_kind = NameKind::None;
        }
        if cell_end == line_end {
            break;
        }
        cell_start = cell_end + 1;
    }
}

fn detect_standalone_label(trimmed: &[u8]) -> Option<NameKind> {
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    let mut slice = trimmed;
    if slice.ends_with(b":") {
        slice = trim_ws(&slice[..slice.len() - 1]);
    }
    if slice.len() >= 2
        && ((slice[0] == b'"' && slice[slice.len() - 1] == b'"')
            || (slice[0] == b'\'' && slice[slice.len() - 1] == b'\''))
    {
        slice = &slice[1..slice.len() - 1];
    }
    if slice.is_empty() || slice.len() > 48 {
        return None;
    }
    if !slice
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'-'))
    {
        return None;
    }
    let word_count = slice
        .split(|&b| b == b' ')
        .filter(|w| !w.is_empty())
        .count();
    if word_count == 0 || word_count > 4 {
        return None;
    }
    if starts_with_ignore_ascii_case(slice, 0, b"set ")
        || starts_with_ignore_ascii_case(slice, 0, b"export ")
        || starts_with_ignore_ascii_case(slice, 0, b"let ")
        || starts_with_ignore_ascii_case(slice, 0, b"const ")
        || starts_with_ignore_ascii_case(slice, 0, b"var ")
    {
        return None;
    }
    let kind = classify_name(slice);
    (kind != NameKind::None).then_some(kind)
}

fn detect_yaml_name_line(trimmed: &[u8]) -> Option<NameKind> {
    let rest = if let Some(r) = trimmed.strip_prefix(b"-") {
        trim_ws(r)
    } else {
        trimmed
    };
    if !starts_with_ignore_ascii_case(rest, 0, b"name:") {
        return None;
    }
    let val = trim_ws(&rest[5..]);
    let val = strip_quotes(val);
    let kind = classify_name(val);
    (kind != NameKind::None).then_some(kind)
}

fn find_yaml_value_start(bytes: &[u8], line_start: usize, line_end: usize) -> Option<usize> {
    let (ts, te) = trim_ws_span(bytes, line_start, line_end);
    let slice = &bytes[ts..te];
    if !starts_with_ignore_ascii_case(slice, 0, b"value:") {
        return None;
    }
    let (vs, ve) = trim_ws_span(bytes, ts + 6, te);
    (vs < ve).then_some(vs)
}

/// Finds the closing `"` of a string formatted by `push_quoted` (which escapes only `\\` and `\"`).
fn find_push_quoted_close(bytes: &[u8], open_q: usize, line_end: usize) -> Option<usize> {
    let mut i = open_q + 1;
    while i < line_end {
        if bytes[i] == b'\\' {
            i = (i + 2).min(line_end);
            continue;
        }
        if bytes[i] == b'"' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn detect_agent_label_row(trimmed: &[u8]) -> Option<(NameKind, usize, usize)> {
    if trimmed.len() < 10 || trimmed[0] != b'e' || !trimmed[1].is_ascii_digit() {
        return None;
    }
    if trimmed.contains(&b'=') {
        return None;
    }
    let mut r = 1usize;
    while r < trimmed.len() && trimmed[r].is_ascii_digit() {
        r += 1;
    }
    while r < trimmed.len() && matches!(trimmed[r], b' ' | b'\t') {
        r += 1;
    }
    let role_start = r;
    while r < trimmed.len() && trimmed[r].is_ascii_alphabetic() {
        r += 1;
    }
    if r == role_start || matches!(&trimmed[role_start..r], b"win" | b"doc") {
        return None;
    }
    let q1 = trimmed[r..].iter().position(|&b| b == b'"')? + r;
    let q2 = find_push_quoted_close(trimmed, q1, trimmed.len())?;
    let kind = detect_standalone_label(&trimmed[q1 + 1..q2])?;
    Some((kind, q1 + 1, q2))
}

/// Locates the opening `"` of the value string on an agent-text second row:
/// `e2 txt "value" @1,2,3,4` or `e2 edit "" = "value" @1,2,3,4`.
fn find_agent_text_row_value_start(
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
) -> Option<usize> {
    let (ts, te) = trim_ws_span(bytes, line_start, line_end);
    let line = &bytes[ts..te];
    if line.len() < 8 || line[0] != b'e' || !line[1].is_ascii_digit() {
        return None;
    }
    let mut r = 1usize;
    while r < line.len() && line[r].is_ascii_digit() {
        r += 1;
    }
    while r < line.len() && matches!(line[r], b' ' | b'\t') {
        r += 1;
    }
    let role_start = r;
    while r < line.len() && line[r].is_ascii_alphabetic() {
        r += 1;
    }
    let role = &line[role_start..r];
    if matches!(
        role,
        b"win"
            | b"dlg"
            | b"btn"
            | b"tab"
            | b"chk"
            | b"rad"
            | b"lnk"
            | b"mnu"
            | b"mitem"
            | b"hdr"
            | b"grp"
            | b"sld"
            | b"img"
    ) {
        return None;
    }
    let q1_rel = line.iter().position(|&b| b == b'"')?;
    let q1 = ts + q1_rel;
    if let Some(close1) = find_push_quoted_close(bytes, q1, line_end) {
        let mut p = close1 + 1;
        while p < line_end && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if p < line_end && bytes[p] == b'=' {
            p += 1;
            while p < line_end && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            if p < line_end && bytes[p] == b'"' {
                return Some(p);
            }
            // Control already has a non-quoted value (`= <redacted>` or `= 42 [0..100]`);
            // do not treat its label (`q1`) as a secret value.
            return None;
        }
    }
    Some(q1)
}

/// DECIDE (<= 256 bytes, incl. G3 sentence check) + EXTENT (E1/E2) for tab next-cell values.
#[allow(clippy::too_many_arguments)]
fn emit_label_cell_value(
    text: &str,
    bytes: &[u8],
    kind: NameKind,
    cell_start: usize,
    cell_end: usize,
    line_end: usize,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) -> bool {
    let preview_end = floor_char_boundary(text, cell_end.min(cell_start.saturating_add(256)));
    if preview_end <= cell_start || !text.is_char_boundary(cell_start) {
        return false;
    }
    let cell_preview = &text[cell_start..preview_end];
    let (check_val, quoted) = if bytes[cell_start] == b'"' {
        if let Some(cq) = find_e1_close(bytes, cell_start, preview_end) {
            (&text[cell_start + 1..cq], true)
        } else {
            (&text[cell_start + 1..preview_end], true)
        }
    } else {
        (cell_preview, false)
    };
    if !decide_label_slot_value(check_val, kind, quoted) {
        return false;
    }
    if kind == NameKind::AwsSecret && is_aws_secret_access_key(check_val) {
        let s = if quoted { cell_start + 1 } else { cell_start };
        out.push(Finding {
            kind: SecretKind::AwsSecretAccessKey,
            start: s,
            end: s + 40,
            confidence: Confidence::Medium,
        });
        return true;
    }
    let (mask_start, mask_end, _) = compute_extent(bytes, cell_start, line_end, memo);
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
        return true;
    }
    false
}

struct NormLabelChars<'a> {
    chars: core::str::Chars<'a>,
    unescape_quoted: bool,
    pending_space: bool,
    started: bool,
    lower: Option<core::char::ToLowercase>,
    queued: Option<char>,
}

impl<'a> NormLabelChars<'a> {
    fn new(s: &'a str, unescape_quoted: bool) -> Self {
        Self {
            chars: s.chars(),
            unescape_quoted,
            pending_space: false,
            started: false,
            lower: None,
            queued: None,
        }
    }
}

impl Iterator for NormLabelChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        loop {
            if let Some(lc) = self.lower.as_mut() {
                if let Some(c) = lc.next() {
                    return Some(c);
                }
                self.lower = None;
            }
            if let Some(ch) = self.queued.take() {
                let mut lc = ch.to_lowercase();
                let first = lc.next();
                self.lower = Some(lc);
                return first;
            }
            let mut ch = self.chars.next()?;
            if self.unescape_quoted && ch == '\\' {
                let mut peek = self.chars.clone();
                if let Some(next @ ('\\' | '"')) = peek.next() {
                    self.chars = peek;
                    ch = next;
                }
            }
            if ch.is_whitespace() || ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                self.pending_space = true;
                continue;
            }
            if self.pending_space {
                self.pending_space = false;
                if self.started {
                    self.queued = Some(ch);
                    return Some(' ');
                }
            }
            self.started = true;
            let mut lc = ch.to_lowercase();
            let first = lc.next();
            self.lower = Some(lc);
            return first;
        }
    }
}

/// Returns `true` when `a` and `b` are equal after trim, Unicode lowercase fold, and collapse of
/// internal whitespace/control runs to a single space.
fn equal_normalized_label_text(a: &str, b: &str, unescape_quoted: bool) -> bool {
    NormLabelChars::new(a, unescape_quoted).eq(NormLabelChars::new(b, unescape_quoted))
}

/// DECIDE (<= 256 bytes, incl. G3 sentence check) + EXTENT (E1/E2) for next-line and agent 2-row values.
#[allow(clippy::too_many_arguments)]
fn emit_label_value(
    text: &str,
    bytes: &[u8],
    kind: NameKind,
    val_start: usize,
    line_last_non_ws: usize,
    line_end: usize,
    label_raw: &str,
    is_agent_row: bool,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) {
    let preview_end = floor_char_boundary(text, line_end.min(val_start.saturating_add(256)));
    if preview_end <= val_start || !text.is_char_boundary(val_start) {
        return;
    }

    // Equal text after trim, case fold, and whitespace collapse is not a secret from label pairing.
    if !label_raw.is_empty() {
        if is_agent_row && bytes[val_start] == b'"' {
            let close_lim = line_end.min(val_start.saturating_add(257));
            if let Some(cq) = find_push_quoted_close(bytes, val_start, close_lim)
                && text.is_char_boundary(cq)
                && equal_normalized_label_text(label_raw, &text[val_start + 1..cq], true)
            {
                return;
            }
        } else if !is_agent_row
            && line_last_non_ws > val_start
            && line_last_non_ws - val_start <= 256
            && text.is_char_boundary(line_last_non_ws)
            && equal_normalized_label_text(label_raw, &text[val_start..line_last_non_ws], false)
        {
            return;
        }
    }

    let (check_val, quoted) = if bytes[val_start] == b'"' {
        let close_lim = line_end.min(val_start.saturating_add(257));
        if let Some(cq) = find_e1_close(bytes, val_start, close_lim) {
            (&text[val_start + 1..cq], true)
        } else {
            (&text[val_start + 1..preview_end], true)
        }
    } else if bytes[val_start] == b'\'' {
        let inner = &text[val_start + 1..preview_end];
        let trimmed = inner.strip_suffix('\'').unwrap_or(inner);
        (trimmed, true)
    } else {
        let mut s = &text[val_start..preview_end];
        s = s.trim_end_matches([' ', '\t']);
        if s.ends_with(',') && s.len() > 1 {
            s = &s[..s.len() - 1];
        }
        (s, false)
    };

    if check_val.is_empty() {
        return;
    }
    if kind == NameKind::AwsSecret && is_aws_secret_access_key(check_val) {
        let s = if quoted { val_start + 1 } else { val_start };
        out.push(Finding {
            kind: SecretKind::AwsSecretAccessKey,
            start: s,
            end: s + 40,
            confidence: Confidence::Medium,
        });
        return;
    }

    if !decide_label_slot_value(check_val, kind, quoted || is_agent_row) {
        return;
    }

    let (mask_start, mask_end, _) = compute_extent(bytes, val_start, line_end, memo);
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
    }
}

/// Shared DECIDE predicate for next-line, tab-cell, CSV, and agent 2-row label slots (G2 + G3).
fn decide_label_slot_value(val: &str, kind: NameKind, quoted: bool) -> bool {
    if val.is_empty() {
        return false;
    }
    if kind == NameKind::AwsSecret && is_aws_secret_access_key(val) {
        return true;
    }
    if !quoted && val.bytes().any(|b| matches!(b, b' ' | b'\t')) {
        return false;
    }
    // G3: sentence rule for password labels on two-row and next-cell forms.
    if kind == NameKind::Password && is_g3_alphabetic_sentence(val) {
        return false;
    }
    let min_len = if quoted && kind == NameKind::Password {
        4
    } else {
        8
    };
    if val.len() < min_len || is_placeholder_value(val) {
        return false;
    }
    let vb = val.as_bytes();
    let mut classes = 0u8;
    if vb.iter().any(|b| b.is_ascii_lowercase()) {
        classes += 1;
    }
    if vb.iter().any(|b| b.is_ascii_uppercase()) {
        classes += 1;
    }
    if vb.iter().any(|b| b.is_ascii_digit()) {
        classes += 1;
    }
    if vb
        .iter()
        .any(|&b| !b.is_ascii_alphanumeric() && !matches!(b, b'-' | b'_' | b':'))
    {
        classes += 1;
    }
    if classes < 2 {
        return false;
    }
    if !vb.iter().any(|b| b.is_ascii_digit())
        && vb.iter().all(|b| b.is_ascii_alphabetic())
        && vb[0].is_ascii_uppercase()
        && vb.len() <= 24
    {
        return false;
    }
    if is_table_metadata_cell(val) || (kind == NameKind::WeakGeneric && is_weak_label_token(val)) {
        return false;
    }
    let ctx = if quoted {
        ValueContext::Quoted
    } else {
        ValueContext::LineStart
    };
    decide_generic_value(val, kind, ctx)
}

fn is_table_metadata_cell(val: &str) -> bool {
    let vb = val.as_bytes();
    const META_PREFIXES: &[&[u8]] = &[
        b"created-",
        b"created ",
        b"updated-",
        b"updated ",
        b"expires-",
        b"expires ",
        b"lastchanged",
        b"sign-in",
        b"enabled",
        b"disabled",
        b"room",
        b"name-",
        b"_ga_",
    ];
    if META_PREFIXES
        .iter()
        .any(|p| starts_with_ignore_ascii_case(vb, 0, p))
    {
        return true;
    }
    vb.len() >= 7
        && vb[0..4].iter().all(|b| b.is_ascii_digit())
        && vb[4] == b'-'
        && matches!(vb[5], b'q' | b'Q' | b'0'..=b'1')
}

/// Simple CSV header detector: splits the short header line (`<= 200` bytes) on `,`.
fn detect_csv_secret_header(
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
) -> Option<(usize, NameKind)> {
    let mut col = 0usize;
    let mut non_empty_cols = 0usize;
    let mut matched: Option<(usize, NameKind)> = None;
    let mut pos = line_start;
    while pos <= line_end {
        let mut end = pos;
        while end < line_end && bytes[end] != b',' {
            end += 1;
        }
        let cell = trim_ws(&bytes[pos..end]);
        if !cell.is_empty() {
            non_empty_cols += 1;
            if matched.is_none()
                && let Some(kind) = detect_standalone_label(cell)
                && matches!(kind, NameKind::AwsSecret | NameKind::Password)
            {
                matched = Some((col, kind));
            }
        }
        if end == line_end {
            break;
        }
        pos = end + 1;
        col += 1;
    }
    if non_empty_cols >= 2 { matched } else { None }
}

/// Locates the start byte of column `target_col` on a CSV data line (skipping preceding
/// columns in a single forward pass; does NOT parse the target cell's extent).
fn nth_csv_cell_start(
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
    target_col: usize,
) -> Option<usize> {
    let mut col = 0usize;
    let mut p = line_start;
    while col < target_col {
        let mut in_q = false;
        while p < line_end {
            let b = bytes[p];
            if b == b'"' {
                in_q = !in_q;
            } else if b == b',' && !in_q {
                p += 1;
                break;
            }
            p += 1;
        }
        if p >= line_end {
            return None;
        }
        col += 1;
    }
    while p < line_end && matches!(bytes[p], b' ' | b'\t') {
        p += 1;
    }
    (p < line_end).then_some(p)
}

fn emit_csv_cell_value(
    text: &str,
    bytes: &[u8],
    kind: NameKind,
    cell_start: usize,
    line_end: usize,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) {
    let preview_lim = floor_char_boundary(text, line_end.min(cell_start.saturating_add(256)));
    if preview_lim <= cell_start || !text.is_char_boundary(cell_start) {
        return;
    }
    let (check_val, quoted) = if bytes[cell_start] == b'"' {
        let close_lim = line_end.min(cell_start.saturating_add(257));
        if let Some(cq) = find_e1_close(bytes, cell_start, close_lim) {
            (&text[cell_start + 1..cq], true)
        } else {
            (&text[cell_start + 1..preview_lim], true)
        }
    } else {
        let mut end = cell_start;
        while end < preview_lim && bytes[end] != b',' {
            end += 1;
        }
        let (_, te) = trim_ws_span(bytes, cell_start, end);
        (&text[cell_start..te], false)
    };

    if kind == NameKind::AwsSecret && is_aws_secret_access_key(check_val) {
        let s = if quoted { cell_start + 1 } else { cell_start };
        out.push(Finding {
            kind: SecretKind::AwsSecretAccessKey,
            start: s,
            end: s + 40,
            confidence: Confidence::Medium,
        });
        return;
    }

    if !decide_label_slot_value(check_val, kind, quoted) {
        return;
    }

    // D1 E2: CSV cells always mask to end of line so RFC 4180 `""` + `\` cannot cause partial masks.
    let (mask_end, _) = compute_e2_extent(bytes, cell_start, memo);
    if cell_start < mask_end
        && mask_end <= text.len()
        && text.is_char_boundary(cell_start)
        && text.is_char_boundary(mask_end)
    {
        out.push(Finding {
            kind: SecretKind::GenericSecret,
            start: cell_start,
            end: mask_end,
            confidence: Confidence::Medium,
        });
    }
}

/// Command forms (`curl -u`/`--user`, `docker login -p`, `sshpass -p`,
/// PowerShell `ConvertTo-SecureString`, `.netrc` `password x`) using DECIDE + E1/E2 EXTENT.
fn scan_line_commands(
    text: &str,
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
    cmd_mask: u8,
    memo: &mut E1Memo,
    out: &mut Vec<Finding>,
) {
    let line = &bytes[line_start..line_end];

    // 1. `curl ... -u user:pass` or `--user user:pass`
    if (cmd_mask & 1) != 0
        && let Some(rel) = find_word_ci(line, b"curl")
    {
        let mut p = line_start + rel + 4;
        while p < line_end {
            if (starts_with_bytes(bytes, p, b" -u ") || starts_with_bytes(bytes, p, b"\t-u "))
                || (starts_with_bytes(bytes, p, b" --user ")
                    || starts_with_bytes(bytes, p, b"\t--user "))
            {
                let flag_len = if starts_with_bytes(bytes, p + 1, b"-u") {
                    4
                } else {
                    8
                };
                p += flag_len;
                while p < line_end && matches!(bytes[p], b' ' | b'\t') {
                    p += 1;
                }
                if p < line_end {
                    let arg_is_dq = bytes[p] == b'"';
                    let search_start = if arg_is_dq || bytes[p] == b'\'' {
                        p + 1
                    } else {
                        p
                    };
                    // Find `:` separating user and password within 128 bytes.
                    let colon_lim = line_end.min(search_start.saturating_add(128));
                    let mut cpos = search_start;
                    while cpos < colon_lim && !matches!(bytes[cpos], b':' | b' ' | b'\t') {
                        cpos += 1;
                    }
                    if cpos < colon_lim && bytes[cpos] == b':' && cpos + 1 < line_end {
                        let pass_start = cpos + 1;
                        let preview_end =
                            floor_char_boundary(text, line_end.min(pass_start.saturating_add(256)));
                        if preview_end > pass_start && text.is_char_boundary(pass_start) {
                            let check_str = if arg_is_dq {
                                if let Some(cq) =
                                    find_e1_close(bytes, p, line_end.min(p.saturating_add(257)))
                                {
                                    if cq > pass_start {
                                        &text[pass_start..cq]
                                    } else {
                                        ""
                                    }
                                } else {
                                    &text[pass_start..preview_end]
                                }
                            } else {
                                let raw = &text[pass_start..preview_end];
                                let tok_end = raw
                                    .bytes()
                                    .position(|b| matches!(b, b' ' | b'\t'))
                                    .unwrap_or(raw.len());
                                raw[..tok_end].trim_end_matches(['\'', '"', '`'])
                            };
                            if !check_str.is_empty()
                                && decide_generic_value(
                                    check_str,
                                    NameKind::Password,
                                    if arg_is_dq {
                                        ValueContext::Quoted
                                    } else {
                                        ValueContext::CliFlag
                                    },
                                )
                            {
                                // EXTENT: E1 (inside the opening `"`) or E2 (to EOL).
                                let (mask_end, next_cursor) = if arg_is_dq && p >= memo.no_dq_until
                                {
                                    if let Some(cq) = find_e1_close(bytes, p, line_end) {
                                        (cq, cq + 1)
                                    } else {
                                        memo.no_dq_until = memo.no_dq_until.max(line_end);
                                        compute_e2_extent(bytes, pass_start, memo)
                                    }
                                } else {
                                    compute_e2_extent(bytes, pass_start, memo)
                                };
                                if mask_end > pass_start
                                    && mask_end <= text.len()
                                    && text.is_char_boundary(mask_end)
                                {
                                    out.push(Finding {
                                        kind: SecretKind::GenericSecret,
                                        start: pass_start,
                                        end: mask_end,
                                        confidence: Confidence::Medium,
                                    });
                                    p = next_cursor.min(line_end);
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            p += 1;
        }
    }

    // 2. `docker login ... -p <pass>` or `sshpass -p <pass>`
    if (cmd_mask & 2) != 0 {
        let docker_rel =
            find_word_ci(line, b"docker").filter(|_| find_word_ci(line, b"login").is_some());
        let sshpass_rel = find_word_ci(line, b"sshpass");
        if docker_rel.is_some() || sshpass_rel.is_some() {
            let mut p = line_start;
            while p + 4 < line_end {
                if starts_with_bytes(bytes, p, b" -p ") || starts_with_bytes(bytes, p, b"\t-p ") {
                    p += 4;
                    while p < line_end && matches!(bytes[p], b' ' | b'\t') {
                        p += 1;
                    }
                    if p < line_end
                        && let Some(after) = decide_and_emit(
                            text,
                            bytes,
                            NameKind::Password,
                            p,
                            line_end,
                            ValueContext::CliFlag,
                            false,
                            false,
                            false,
                            memo,
                            out,
                        )
                    {
                        p = after.min(line_end);
                        continue;
                    }
                }
                p += 1;
            }
        }
    }

    // 3. PowerShell ConvertTo-SecureString with quoted value.
    if (cmd_mask & 4) != 0
        && let Some(rel) = find_word_ci(line, b"convertto-securestring")
    {
        let mut p = line_start + rel + 22;
        while p < line_end && matches!(bytes[p], b' ' | b'\t') {
            p += 1;
        }
        if starts_with_ignore_ascii_case(bytes, p, b"-string") {
            p += 7;
            while p < line_end && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
        }
        if p < line_end && matches!(bytes[p], b'"' | b'\'') {
            decide_and_emit(
                text,
                bytes,
                NameKind::Password,
                p,
                line_end,
                ValueContext::Quoted,
                false,
                false,
                false,
                memo,
                out,
            );
        }
    }

    // 4. `.netrc`: `machine <host> ... password <pass>`
    if (cmd_mask & 8) != 0
        && find_word_ci(line, b"machine").is_some()
        && let Some(rel) = find_word_ci(line, b"password")
    {
        let mut p = line_start + rel + 8;
        if p < line_end && matches!(bytes[p], b' ' | b'\t') {
            while p < line_end && matches!(bytes[p], b' ' | b'\t') {
                p += 1;
            }
            if p < line_end {
                decide_and_emit(
                    text,
                    bytes,
                    NameKind::Password,
                    p,
                    line_end,
                    ValueContext::Netrc,
                    false,
                    false,
                    false,
                    memo,
                    out,
                );
            }
        }
    }
}

fn find_word_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }
    for i in 0..=haystack.len() - needle.len() {
        if haystack[i..i + needle.len()].eq_ignore_ascii_case(needle)
            && has_word_boundary_before(haystack, i)
            && (i + needle.len() == haystack.len() || !is_word_char(haystack[i + needle.len()]))
        {
            return Some(i);
        }
    }
    None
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

fn trim_ws_span(bytes: &[u8], mut s: usize, mut e: usize) -> (usize, usize) {
    while s < e && matches!(bytes[s], b' ' | b'\t') {
        s += 1;
    }
    while e > s && matches!(bytes[e - 1], b' ' | b'\t') {
        e -= 1;
    }
    (s, e)
}

fn strip_quotes(s: &[u8]) -> &[u8] {
    if s.len() >= 2
        && ((s[0] == b'"' && s[s.len() - 1] == b'"') || (s[0] == b'\'' && s[s.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

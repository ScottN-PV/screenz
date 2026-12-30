//! Opt-in personal identifier detectors (only active when `Options::personal` is true):
//! - Email addresses (`<local>` + `@` + `<domain>.<tld>`)
//! - Payment card numbers (13-19 digits, optional single space or hyphen grouping,
//!   known issuer IIN/BIN prefix and length, Luhn valid).

use super::util::{is_word_char, starts_with_bytes};
use super::{Confidence, Finding, SecretKind};

/// Scans `text` for email addresses and Luhn-valid payment card numbers.
pub(crate) fn scan_personal(text: &str, out: &mut Vec<Finding>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let b = bytes[i];
        if b == b'@' {
            if let Some((start, end)) = try_email(bytes, i) {
                out.push(Finding {
                    kind: SecretKind::EmailAddress,
                    start,
                    end,
                    confidence: Confidence::High,
                });
                i = end;
                continue;
            }
        } else if matches!(b, b'2'..=b'6')
            && let Some((end, next_i)) = try_payment_card(bytes, i)
        {
            if let Some(match_end) = end {
                out.push(Finding {
                    kind: SecretKind::PaymentCard,
                    start: i,
                    end: match_end,
                    confidence: Confidence::High,
                });
            }
            i = next_i;
            continue;
        }
        i += 1;
    }
}

#[inline]
const fn is_email_local_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

#[inline]
const fn is_domain_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'-'
}

/// Scans an email address anchored at `@` (`at_pos`).
fn try_email(bytes: &[u8], at_pos: usize) -> Option<(usize, usize)> {
    if at_pos == 0 || at_pos + 4 >= bytes.len() {
        return None;
    }

    // Scan local part backward (max 64 bytes).
    let local_limit = at_pos.saturating_sub(64);
    let mut local_start = at_pos;
    while local_start > local_limit && is_email_local_char(bytes[local_start - 1]) {
        local_start -= 1;
    }
    // If local part is longer than 64 bytes, reject.
    if local_start > 0 && is_email_local_char(bytes[local_start - 1]) {
        return None;
    }
    let local = &bytes[local_start..at_pos];
    if local.is_empty()
        || !local[0].is_ascii_alphanumeric()
        || !local[local.len() - 1].is_ascii_alphanumeric()
        || local.windows(2).any(|w| w == b"..")
    {
        return None;
    }

    // Skip URL authorities like `https://user@host.com` or `https://user:pass@host.com`.
    if is_inside_url_authority(bytes, local_start) {
        return None;
    }

    // Scan domain part forward (max 253 bytes).
    let dom_start = at_pos + 1;
    let dom_limit = bytes.len().min(dom_start + 253);
    let mut dom_end = dom_start;
    while dom_end < dom_limit && is_domain_char(bytes[dom_end]) {
        dom_end += 1;
    }
    // Trim trailing sentence period at the end of a domain.
    while dom_end > dom_start && bytes[dom_end - 1] == b'.' {
        dom_end -= 1;
    }
    let dom = &bytes[dom_start..dom_end];
    if dom.len() < 4 || !is_valid_email_domain(dom) {
        return None;
    }

    // Reject `git@host:path` / `user@host:path` SSH/SCP forms where `:` immediately
    // precedes a non-whitespace path character (while allowing colon + space after an address).
    if dom_end < bytes.len()
        && bytes[dom_end] == b':'
        && dom_end + 1 < bytes.len()
        && !matches!(bytes[dom_end + 1], b' ' | b'\t' | b'\r' | b'\n')
    {
        return None;
    }

    // Check right boundary.
    if dom_end < bytes.len() && is_word_char(bytes[dom_end]) {
        return None;
    }

    Some((local_start, dom_end))
}

fn is_inside_url_authority(bytes: &[u8], local_start: usize) -> bool {
    if local_start < 3 {
        return false;
    }
    if starts_with_bytes(bytes, local_start - 3, b"://") {
        return true;
    }
    // Check `scheme://user:<local>@host` (walk back at most one `:` and username up to 64 bytes).
    if bytes[local_start - 1] == b':' {
        let mut p = local_start - 1;
        let limit = p.saturating_sub(64);
        while p > limit && (is_email_local_char(bytes[p - 1]) || bytes[p - 1] == b'@') {
            p -= 1;
        }
        if p >= 3 && starts_with_bytes(bytes, p - 3, b"://") {
            return true;
        }
    }
    false
}

fn is_valid_email_domain(dom: &[u8]) -> bool {
    let mut label_count = 0usize;
    let mut non_tld_all_numeric = true;
    let mut last_label: &[u8] = b"";

    for label in dom.split(|&b| b == b'.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if !label[0].is_ascii_alphanumeric() || !label[label.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if label_count > 0 && !last_label.iter().all(|b| b.is_ascii_digit()) {
            non_tld_all_numeric = false;
        }
        label_count += 1;
        last_label = label;
    }

    if label_count < 2 {
        return false;
    }
    // Reject version-number domains like `react@18.2.0.tgz` or `pkg@1.2.3.alpha` where
    // every label before the final label is purely numeric.
    if non_tld_all_numeric {
        return false;
    }
    // Final TLD label must be 2..=24 ASCII letters and not a common file extension
    // (rejects `icon@2x.png`, `bundle@1.0.js`, `archive@v2.tgz`, etc.).
    if !(2..=24).contains(&last_label.len()) || !last_label.iter().all(|b| b.is_ascii_alphabetic())
    {
        return false;
    }
    !is_file_extension_tld(last_label)
}

fn is_file_extension_tld(tld: &[u8]) -> bool {
    let mut buf = [0u8; 24];
    for (dst, &src) in buf.iter_mut().zip(tld.iter()) {
        *dst = src.to_ascii_lowercase();
    }
    let lower = &buf[..tld.len()];
    const EXTENSIONS: &[&[u8]] = &[
        b"png", b"jpg", b"jpeg", b"gif", b"svg", b"webp", b"ico", b"bmp", b"tiff", b"avif", b"pdf",
        b"zip", b"gz", b"tgz", b"tar", b"bz", b"xz", b"rar", b"js", b"mjs", b"cjs", b"ts", b"tsx",
        b"jsx", b"css", b"scss", b"less", b"html", b"htm", b"json", b"yaml", b"yml", b"toml",
        b"xml", b"rs", b"py", b"rb", b"php", b"java", b"kt", b"swift", b"cpp", b"hpp", b"cs",
        b"txt", b"log", b"csv", b"sql", b"bat", b"cmd", b"exe", b"dll", b"dylib", b"bin", b"pem",
        b"key", b"crt", b"cer", b"pub", b"ppk", b"bak", b"tmp", b"lock", b"map", b"wasm", b"min",
        b"doc", b"docx", b"xls", b"xlsx", b"ppt", b"pptx", b"wav", b"mov", b"avi", b"mkv", b"dmg",
        b"pkg", b"deb", b"rpm", b"apk", b"ipa", b"jar", b"war", b"class", b"pyc", b"whl", b"egg",
        b"gem", b"crate", b"nupkg", b"woff", b"ttf", b"otf", b"eot", b"ini", b"cfg", b"conf",
        b"env",
    ];
    EXTENSIONS.contains(&lower)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardSep {
    Space,
    Hyphen,
    Nbsp,
}

/// Scans a potential payment card number starting at digit `pos`.
///
/// Returns `Some((Some(match_end), next_pos))` on a match, or `Some((None, skip_pos))`
/// to skip past a non-matching run linearly, or `None` to advance by 1.
fn try_payment_card(bytes: &[u8], pos: usize) -> Option<(Option<usize>, usize)> {
    // Left boundary check: must be a non-digit / non-word boundary; reject `.`, `/`,
    // `<digit>-`, and `<digit>:` (while allowing `:` after a non-digit such as
    // `{"pan":4111...}` or `card:4111 ...`).
    if pos > 0 {
        let prev = bytes[pos - 1];
        if is_word_char(prev) || matches!(prev, b'.' | b'/') {
            return None;
        }
        if prev == b':' && pos >= 2 && bytes[pos - 2].is_ascii_digit() {
            return None;
        }
        if prev == b'-' && pos >= 2 && bytes[pos - 2].is_ascii_digit() {
            return None;
        }
    }

    let mut digits = [0u8; 20];
    let mut digit_len = 0usize;
    let mut sep: Option<CardSep> = None;
    let mut sep_count = 0usize;
    let mut cur_group_len = 0usize;
    let mut first_group_end = pos;
    let mut best_match_end: Option<usize> = None;
    let mut p = pos;

    while p < bytes.len() {
        let c = bytes[p];
        if c.is_ascii_digit() {
            if digit_len >= 19 {
                // Exceeded 19 digits: if contiguous or hyphen-joined, reject entire chain.
                if !matches!(sep, Some(CardSep::Space | CardSep::Nbsp)) {
                    let skip = skip_digit_chain(bytes, p, sep);
                    return Some((None, skip));
                }
                // For space/NBSP-separated groups, stop here and use any complete match found before.
                break;
            }
            digits[digit_len] = c - b'0';
            digit_len += 1;
            cur_group_len += 1;
            p += 1;
            if sep.is_none() {
                first_group_end = p;
            }

            if (13..=19).contains(&digit_len)
                && is_card_right_boundary(bytes, p, sep)
                && is_known_issuer(&digits[..digit_len])
                && passes_luhn(&digits[..digit_len])
            {
                best_match_end = Some(p);
            }
        } else if let Some((cand_sep, sep_len)) = match_card_sep(bytes, p)
            && cur_group_len >= 2
            && sep_count < 4
            && p + sep_len < bytes.len()
            && bytes[p + sep_len].is_ascii_digit()
        {
            if let Some(existing) = sep {
                if existing != cand_sep {
                    break;
                }
            } else {
                sep = Some(cand_sep);
            }
            sep_count += 1;
            cur_group_len = 0;
            p += sep_len;
        } else {
            break;
        }
    }

    if let Some(end) = best_match_end {
        return Some((Some(end), end));
    }

    // Advance past the first digit group so hostile `"digits and spaces"` runs linearly.
    if first_group_end > pos {
        return Some((None, first_group_end));
    }
    None
}

#[inline]
fn match_card_sep(bytes: &[u8], pos: usize) -> Option<(CardSep, usize)> {
    match bytes[pos] {
        b' ' => Some((CardSep::Space, 1)),
        b'-' => Some((CardSep::Hyphen, 1)),
        0xC2 if pos + 1 < bytes.len() && bytes[pos + 1] == 0xA0 => Some((CardSep::Nbsp, 2)),
        _ => None,
    }
}

fn is_card_right_boundary(bytes: &[u8], end: usize, sep: Option<CardSep>) -> bool {
    if end >= bytes.len() {
        return true;
    }
    let next = bytes[end];
    if is_word_char(next) || matches!(next, b'/' | b':') {
        return false;
    }
    // Reject decimal numbers like `4532147036925814.5`, but allow sentence-ending `.`.
    if next == b'.' && end + 1 < bytes.len() && bytes[end + 1].is_ascii_digit() {
        return false;
    }
    // If hyphen-separated and followed by `-<digit>`, the hyphenated token continues.
    if next == b'-'
        && sep == Some(CardSep::Hyphen)
        && end + 1 < bytes.len()
        && bytes[end + 1].is_ascii_digit()
    {
        return false;
    }
    true
}

fn skip_digit_chain(bytes: &[u8], mut p: usize, sep: Option<CardSep>) -> usize {
    while p < bytes.len()
        && (bytes[p].is_ascii_digit() || (sep == Some(CardSep::Hyphen) && bytes[p] == b'-'))
    {
        p += 1;
    }
    p
}

/// Checks known payment card IIN/BIN prefix and length ranges (ISO/IEC 7812):
/// - Visa: `4`, len 13, 16, or 19
/// - Mastercard: `51..=55` or `2221..=2720`, len 16
/// - American Express: `34` or `37`, len 15
/// - Discover: `6011`, `65`, `644..=649`, or `622126..=622925`, len 16..=19
/// - JCB: `3528..=3589`, len 16..=19
/// - Diners Club: `300..=305`, `3095`, `36`, or `38..=39`, len 14..=19
fn is_known_issuer(d: &[u8]) -> bool {
    let len = d.len();
    if !(13..=19).contains(&len) {
        return false;
    }
    let p1 = d[0];
    let p2 = d[0] as u32 * 10 + d[1] as u32;
    let p3 = p2 * 10 + d[2] as u32;
    let p4 = p3 * 10 + d[3] as u32;
    let p6 = p4 * 100 + d[4] as u32 * 10 + d[5] as u32;

    if p1 == 4 && matches!(len, 13 | 16 | 19) {
        return true;
    }
    if ((51..=55).contains(&p2) || (2221..=2720).contains(&p4)) && len == 16 {
        return true;
    }
    if (p2 == 34 || p2 == 37) && len == 15 {
        return true;
    }
    if (p4 == 6011 || p2 == 65 || (644..=649).contains(&p3) || (622126..=622925).contains(&p6))
        && (16..=19).contains(&len)
    {
        return true;
    }
    if (3528..=3589).contains(&p4) && (16..=19).contains(&len) {
        return true;
    }
    if ((300..=305).contains(&p3) || p4 == 3095 || p2 == 36 || p2 == 38 || p2 == 39)
        && (14..=19).contains(&len)
    {
        return true;
    }
    false
}

/// Standard Luhn mod-10 checksum over decimal digits `0..=9`.
fn passes_luhn(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut v = d as u32;
        if double {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
        double = !double;
    }
    sum.is_multiple_of(10)
}

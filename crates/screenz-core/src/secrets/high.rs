//! Fixed-structure vendor secret detectors and single-pass High/structured dispatcher.

use super::context::{
    SasMemo, has_same_line_keyword, try_auth_header, try_aws_amz_signature, try_azure_sas_sig,
    try_azure_shared_access_key, try_azure_storage_key, try_pem_private_key, try_putty_ppk,
    try_standalone_bearer, try_url_password,
};
use super::util::{
    decode_base64url, has_token_boundary_before, has_word_boundary_after, has_word_boundary_before,
    is_ascii_alnum, is_ascii_hex, is_base64_char, is_base64url_char, is_token_char, is_upper_alnum,
    is_word_char, json_header_flags, json_header_has_alg, scan_while, scan_while_unbounded,
    starts_with_bytes,
};
use super::{Confidence, Finding, Options, SecretKind};

const HIGH_TRIGGERS: [u8; 256] = {
    let mut table = [0u8; 256];
    table[b'A' as usize] = 1;
    table[b'a' as usize] = 1;
    table[b'B' as usize] = 1;
    table[b'G' as usize] = 1;
    table[b'g' as usize] = 1;
    table[b'h' as usize] = 1;
    table[b'n' as usize] = 1;
    table[b'p' as usize] = 1;
    table[b'P' as usize] = 1;
    table[b'r' as usize] = 1;
    table[b's' as usize] = 1;
    table[b'S' as usize] = 1;
    table[b'w' as usize] = 1;
    table[b'x' as usize] = 1;
    table[b'X' as usize] = 1;
    table[b'y' as usize] = 1;
    table[b'e' as usize] = 1;
    table[b'-' as usize] = 1;
    table[b':' as usize] = 1;
    table[b'~' as usize] = 1;
    table
};

/// Scans `text` in a single pass for all fixed-structure High-confidence secrets and
/// structured-context secrets (plus Medium variants when `options.medium` is enabled).
pub(crate) fn scan_high(text: &str, options: &Options, out: &mut Vec<Finding>) {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut jwt_buf = Vec::new();
    let mut no_url_at_until = 0usize;
    let mut auth_scanned_until = 0usize;
    let mut sas_memo = SasMemo::default();
    let mut i = 0;

    while i < len {
        if HIGH_TRIGGERS[bytes[i] as usize] == 0 {
            i += 1;
            continue;
        }

        match bytes[i] {
            b'A' => {
                if let Some((end, conf)) = try_aws_access_key_id(bytes, i, options.medium) {
                    out.push(Finding {
                        kind: SecretKind::AwsAccessKeyId,
                        start: i,
                        end,
                        confidence: conf,
                    });
                    i = end;
                    continue;
                }
                if let Some(end) = try_aws_bedrock_key(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::AwsBedrockApiKey,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
                if let Some(end) = try_google_api_key(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::GoogleApiKey,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
                if let Some((start, end)) = try_azure_storage_key(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::AzureStorageKey,
                        start,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
                if let Some((start, end, conf)) =
                    try_auth_header(text, bytes, i, options.medium, &mut auth_scanned_until)
                {
                    out.push(Finding {
                        kind: SecretKind::AuthHeader,
                        start,
                        end,
                        confidence: conf,
                    });
                    i = start;
                    continue;
                }
            }
            b'a' => {
                if i + 1 < len {
                    match bytes[i + 1] {
                        b'c' | b'C' => {
                            if let Some((start, end)) = try_azure_storage_key(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::AzureStorageKey,
                                    start,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        b'u' | b'U' => {
                            if let Some((start, end, conf)) = try_auth_header(
                                text,
                                bytes,
                                i,
                                options.medium,
                                &mut auth_scanned_until,
                            ) {
                                out.push(Finding {
                                    kind: SecretKind::AuthHeader,
                                    start,
                                    end,
                                    confidence: conf,
                                });
                                i = start;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
            }
            b'B' => {
                if options.medium
                    && let Some((start, end)) = try_standalone_bearer(text, bytes, i)
                {
                    out.push(Finding {
                        kind: SecretKind::AuthHeader,
                        start,
                        end,
                        confidence: Confidence::Medium,
                    });
                    i = start;
                    continue;
                }
            }
            b'G' => {
                if let Some(end) = try_google_oauth_client_secret(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::GoogleOAuthToken,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
            }
            b'g' => {
                if i + 1 < len {
                    match bytes[i + 1] {
                        b'h' | b'i' => {
                            if let Some(end) = try_github_token(bytes, i, &mut jwt_buf) {
                                out.push(Finding {
                                    kind: SecretKind::GithubToken,
                                    start: i,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        b'l' => {
                            if let Some(end) = try_gitlab_token(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::GitlabToken,
                                    start: i,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
            }
            b'h' => {
                if i + 1 < len {
                    match bytes[i + 1] {
                        b't' => {
                            if let Some(end) = try_slack_webhook(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::SlackWebhook,
                                    start: i,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        b'f' => {
                            if let Some(end) = try_huggingface_token(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::HuggingFaceToken,
                                    start: i,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
            }
            b'n' => {
                if i + 1 < len
                    && bytes[i + 1] == b'p'
                    && let Some(end) = try_npm_token(bytes, i)
                {
                    out.push(Finding {
                        kind: SecretKind::NpmToken,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
            }
            b'p' => {
                if i + 1 < len {
                    match bytes[i + 1] {
                        b'y' => {
                            if let Some(end) = try_pypi_token(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::PypiToken,
                                    start: i,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        b'r' | b'R' => {
                            if let Some((start, end, conf)) = try_auth_header(
                                text,
                                bytes,
                                i,
                                options.medium,
                                &mut auth_scanned_until,
                            ) {
                                out.push(Finding {
                                    kind: SecretKind::AuthHeader,
                                    start,
                                    end,
                                    confidence: conf,
                                });
                                i = start;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
            }
            b'P' => {
                if let Some(end) = try_putty_ppk(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::PrivateKey,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
                if let Some((start, end, conf)) =
                    try_auth_header(text, bytes, i, options.medium, &mut auth_scanned_until)
                {
                    out.push(Finding {
                        kind: SecretKind::AuthHeader,
                        start,
                        end,
                        confidence: conf,
                    });
                    i = start;
                    continue;
                }
            }
            b'r' => {
                if let Some((end, conf)) = try_stripe_key(bytes, i, options.medium) {
                    out.push(Finding {
                        kind: SecretKind::StripeKey,
                        start: i,
                        end,
                        confidence: conf,
                    });
                    i = end;
                    continue;
                }
            }
            b's' => {
                if i + 1 < len {
                    match bytes[i + 1] {
                        b'k' => {
                            if let Some((end, conf)) = try_stripe_key(bytes, i, options.medium) {
                                out.push(Finding {
                                    kind: SecretKind::StripeKey,
                                    start: i,
                                    end,
                                    confidence: conf,
                                });
                                i = end;
                                continue;
                            }
                            if let Some(end) = try_anthropic_key(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::AnthropicApiKey,
                                    start: i,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                            if let Some(end) = try_openai_key(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::OpenAiApiKey,
                                    start: i,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        b'h' | b'H' => {
                            if let Some((start, end)) = try_azure_shared_access_key(bytes, i) {
                                out.push(Finding {
                                    kind: SecretKind::AzureStorageKey,
                                    start,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        b'i' | b'I' => {
                            if let Some((start, end)) = try_azure_sas_sig(bytes, i, &mut sas_memo) {
                                out.push(Finding {
                                    kind: SecretKind::AzureStorageKey,
                                    start,
                                    end,
                                    confidence: Confidence::High,
                                });
                                i = end;
                                continue;
                            }
                        }
                        _ => {}
                    }
                }
            }
            b'S' => {
                if let Some(end) = try_sendgrid_key(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::SendGridApiKey,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
                if options.medium
                    && let Some(end) = try_twilio_sid(bytes, i)
                {
                    out.push(Finding {
                        kind: SecretKind::TwilioApiKey,
                        start: i,
                        end,
                        confidence: Confidence::Medium,
                    });
                    i = end;
                    continue;
                }
                if let Some((start, end)) = try_azure_shared_access_key(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::AzureStorageKey,
                        start,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
                if let Some((start, end)) = try_azure_sas_sig(bytes, i, &mut sas_memo) {
                    out.push(Finding {
                        kind: SecretKind::AzureStorageKey,
                        start,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
            }
            b'w' => {
                if i + 1 < len
                    && bytes[i + 1] == b'h'
                    && let Some(end) = try_stripe_webhook_secret(bytes, i)
                {
                    out.push(Finding {
                        kind: SecretKind::StripeKey,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
            }
            b'x' => {
                if let Some(end) = try_slack_token(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::SlackToken,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
                if options.medium
                    && let Some((start, end)) = try_aws_amz_signature(bytes, i)
                {
                    out.push(Finding {
                        kind: SecretKind::GenericSecret,
                        start,
                        end,
                        confidence: Confidence::Medium,
                    });
                    i = end;
                    continue;
                }
            }
            b'X' => {
                if options.medium
                    && let Some((start, end)) = try_aws_amz_signature(bytes, i)
                {
                    out.push(Finding {
                        kind: SecretKind::GenericSecret,
                        start,
                        end,
                        confidence: Confidence::Medium,
                    });
                    i = end;
                    continue;
                }
            }
            b'y' => {
                if i + 1 < len
                    && bytes[i + 1] == b'a'
                    && let Some(end) = try_google_oauth_access_token(bytes, i)
                {
                    out.push(Finding {
                        kind: SecretKind::GoogleOAuthToken,
                        start: i,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
            }
            b'e' => {
                if i + 2 < len
                    && bytes[i + 1] == b'y'
                    && bytes[i + 2] == b'J'
                    && let Some(step) = try_jwt_or_jwe(bytes, i, &mut jwt_buf, out)
                {
                    i = step;
                    continue;
                }
            }
            b'-' => {
                if i + 1 < len
                    && bytes[i + 1] == b'-'
                    && let Some(step) = try_pem_private_key(bytes, i, out)
                {
                    i = step;
                    continue;
                }
            }
            b':' => {
                if i + 2 < len
                    && bytes[i + 1] == b'/'
                    && bytes[i + 2] == b'/'
                    && let Some(step) = try_url_password(text, bytes, i, &mut no_url_at_until, out)
                {
                    i = step;
                    continue;
                }
            }
            b'~' => {
                if let Some((start, end)) = try_azure_ad_client_secret(bytes, i) {
                    out.push(Finding {
                        kind: SecretKind::AzureAdClientSecret,
                        start,
                        end,
                        confidence: Confidence::High,
                    });
                    i = end;
                    continue;
                }
            }
            _ => {}
        }

        i += 1;
    }
}

#[inline]
fn is_cut_ellipsis_at(bytes: &[u8], pos: usize) -> bool {
    starts_with_bytes(bytes, pos, b"...") || starts_with_bytes(bytes, pos, "\u{2026}".as_bytes())
}

#[inline]
const fn is_aws_base32(b: u8) -> bool {
    b.is_ascii_uppercase() || matches!(b, b'2'..=b'7')
}

/// Validates a single 20-byte AWS access key ID at `pos` and returns `Some(has_digit)`.
#[inline]
fn check_single_aws_key_id(bytes: &[u8], pos: usize) -> Option<bool> {
    if pos + 20 > bytes.len() {
        return None;
    }
    let valid_prefix = matches!(&bytes[pos..pos + 4], b"AKIA" | b"ASIA" | b"ABIA" | b"ACCA")
        || (&bytes[pos..pos + 3] == b"A3T" && is_upper_alnum(bytes[pos + 3]));
    if !valid_prefix {
        return None;
    }
    let body = &bytes[pos + 4..pos + 20];
    if body == b"IOSFODNN7EXAMPLE" {
        return None;
    }
    let mut has_digit = false;
    for &b in body {
        if !is_aws_base32(b) {
            return None;
        }
        if b.is_ascii_digit() {
            has_digit = true;
        }
    }
    Some(has_digit)
}

/// AWS access key ID: `(AKIA|ASIA|ABIA|ACCA|A3T[A-Z0-9])[A-Z2-7]{16}` (exact 20 chars,
/// or two+ directly joined AWS key IDs covered as one run).
/// Confidence is High when the 16-char body contains a digit (`2-7`), Medium when all letters.
/// Excludes AWS's canonical documentation example `AKIAIOSFODNN7EXAMPLE`.
fn try_aws_access_key_id(
    bytes: &[u8],
    pos: usize,
    include_medium: bool,
) -> Option<(usize, Confidence)> {
    if !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let mut has_digit = check_single_aws_key_id(bytes, pos)?;
    let mut end = pos + 20;
    while !has_word_boundary_after(bytes, end) {
        let next_digit = check_single_aws_key_id(bytes, end)?;
        has_digit |= next_digit;
        end += 20;
    }
    if has_digit {
        Some((end, Confidence::High))
    } else if include_medium {
        Some((end, Confidence::Medium))
    } else {
        None
    }
}

/// Amazon Bedrock long-lived API key: `ABSK[A-Za-z0-9+/]{100,}={0,2}` (or cut at 12+ with `...`/`…`).
fn try_aws_bedrock_key(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"ABSK") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 4;
    let body_end = scan_while_unbounded(bytes, body_start, is_base64_char);
    let body_len = body_end - body_start;
    if body_len >= 12 && is_cut_ellipsis_at(bytes, body_end) {
        return Some(body_end);
    }
    if body_len < 100 {
        return None;
    }
    let mut end = body_end;
    let mut eq = 0;
    while end < bytes.len() && bytes[end] == b'=' && eq < 2 {
        end += 1;
        eq += 1;
    }
    Some(end)
}

/// Microsoft Entra ID (Azure AD) client secret anchored on `~`:
/// `[A-Za-z0-9_~.]{3}[0-9]Q~[A-Za-z0-9_~.-]{31,}`.
fn try_azure_ad_client_secret(bytes: &[u8], tilde_pos: usize) -> Option<(usize, usize)> {
    if tilde_pos < 5 || bytes[tilde_pos - 1] != b'Q' || !bytes[tilde_pos - 2].is_ascii_digit() {
        return None;
    }
    let start = tilde_pos - 5;
    if !bytes[start..tilde_pos - 2]
        .iter()
        .all(|&b| is_word_char(b) || matches!(b, b'~' | b'.'))
    {
        return None;
    }
    if start > 0
        && (!has_word_boundary_before(bytes, start) || matches!(bytes[start - 1], b'-' | b'~'))
    {
        return None;
    }
    let after = tilde_pos + 1;
    let mut end = scan_while_unbounded(bytes, after, |c| {
        is_token_char(c) || matches!(c, b'~' | b'.')
    });
    // Trim trailing sentence period if length still meets minimum.
    while end > after + 31 && bytes[end - 1] == b'.' {
        end -= 1;
    }
    if end - after < 31 {
        return None;
    }
    Some((start, end))
}

/// GitHub tokens:
/// - Classic & App: `gh[pousr]_[A-Za-z0-9]{36+}`
/// - Stateless GitHub App installation token: `ghs_[0-9]{1,20}_<JWT>`
/// - Fine-grained PAT: `github_pat_[A-Za-z0-9]{22}_[A-Za-z0-9]{59+}`
fn try_github_token(bytes: &[u8], pos: usize, decode_buf: &mut Vec<u8>) -> Option<usize> {
    if !has_word_boundary_before(bytes, pos) {
        return None;
    }
    if pos + 4 <= bytes.len() && bytes[pos + 1] == b'h' && bytes[pos + 3] == b'_' {
        let kind_byte = bytes[pos + 2];
        if !matches!(kind_byte, b'p' | b'o' | b'u' | b's' | b'r') {
            return None;
        }
        let body_start = pos + 4;

        // Stateless GitHub App installation token: `ghs_<digits>_eyJ<header>.<payload>.<sig>`.
        if kind_byte == b's' {
            let digits_end = scan_while(bytes, body_start, 20, |c| c.is_ascii_digit());
            if digits_end > body_start
                && digits_end + 4 < bytes.len()
                && bytes[digits_end] == b'_'
                && starts_with_bytes(bytes, digits_end + 1, b"eyJ")
                && let Some(jwt_end) = parse_jwt_span(bytes, digits_end + 1, decode_buf, false)
            {
                return Some(jwt_end);
            }
        }

        let body_end = scan_while_unbounded(bytes, body_start, is_ascii_alnum);
        let body_len = body_end - body_start;
        if body_len >= 36 {
            return Some(scan_while_unbounded(bytes, body_end, is_word_char));
        }
        if body_len >= 12 && is_cut_ellipsis_at(bytes, body_end) {
            return Some(body_end);
        }
        return None;
    }
    if starts_with_bytes(bytes, pos, b"github_pat_") {
        let p1_start = pos + 11;
        let cut_end = scan_while_unbounded(bytes, p1_start, is_word_char);
        if cut_end - p1_start >= 12 && is_cut_ellipsis_at(bytes, cut_end) {
            return Some(cut_end);
        }
        let total = 11 + 22 + 1 + 59; // 93
        if pos + total > bytes.len() {
            return None;
        }
        if !bytes[p1_start..p1_start + 22]
            .iter()
            .all(|&b| is_ascii_alnum(b))
            || bytes[p1_start + 22] != b'_'
        {
            return None;
        }
        let p2_start = p1_start + 23;
        if !bytes[p2_start..p2_start + 59]
            .iter()
            .all(|&b| is_ascii_alnum(b))
        {
            return None;
        }
        return Some(scan_while_unbounded(bytes, pos + total, is_word_char));
    }
    None
}

/// GitLab tokens: all 12 documented `gl*-` prefixes (`glpat-`, `gldt-`, `glrt-`, `glrtr-`,
/// `glcbt-`, `glptt-`, `gloas-`, `glft-`, `glimt-`, `glagent-`, `glsoat-`, `glffct-`),
/// with optional one or two dot-separated routable segments.
fn try_gitlab_token(bytes: &[u8], pos: usize) -> Option<usize> {
    if pos + 5 >= bytes.len() || bytes[pos + 1] != b'l' || !has_token_boundary_before(bytes, pos) {
        return None;
    }
    const PREFIXES: &[&[u8]] = &[
        b"glpat-",
        b"gldt-",
        b"glrtr-",
        b"glrt-",
        b"glcbt-",
        b"glptt-",
        b"gloas-",
        b"glft-",
        b"glimt-",
        b"glagent-",
        b"glsoat-",
        b"glffct-",
    ];
    let plen = PREFIXES
        .iter()
        .find(|&&p| starts_with_bytes(bytes, pos, p))
        .map(|p| p.len())?;

    let body_start = pos + plen;
    let part1_end = scan_while_unbounded(bytes, body_start, is_token_char);
    let part1_len = part1_end - body_start;
    if part1_len >= 12 && is_cut_ellipsis_at(bytes, part1_end) {
        return Some(part1_end);
    }
    if part1_len < 20 {
        return None;
    }
    let mut end = part1_end;
    while end < bytes.len() && bytes[end] == b'.' {
        let next_start = end + 1;
        let next_end = scan_while_unbounded(bytes, next_start, is_token_char);
        if next_end - next_start >= 2 {
            end = next_end;
            continue;
        }
        break;
    }
    Some(end)
}

/// Slack tokens: `xoxe.xox[bpars]-...`, `xox[baprsce]-...`, `xoxd-...`, and `xapp-...`.
fn try_slack_token(bytes: &[u8], pos: usize) -> Option<usize> {
    if !has_token_boundary_before(bytes, pos) {
        return None;
    }

    // `xoxe.xox[bpars]-...` rotating token (range starts at `xoxe.`).
    if pos + 10 <= bytes.len()
        && starts_with_bytes(bytes, pos, b"xoxe.xox")
        && matches!(bytes[pos + 8], b'b' | b'p' | b'a' | b'r' | b's')
        && bytes[pos + 9] == b'-'
    {
        let body_start = pos + 10;
        let body_end = scan_while_unbounded(bytes, body_start, is_token_char);
        let body = &bytes[body_start..body_end];
        if body.len() >= 10 && body.iter().any(|b| b.is_ascii_digit()) {
            return Some(body_end);
        }
        return None;
    }

    // `xoxd-...` browser cookie token (may contain URL-encoded `%` and base64 `+`/`/`/`=`).
    if starts_with_bytes(bytes, pos, b"xoxd-") {
        let body_start = pos + 5;
        let body_end = scan_while_unbounded(bytes, body_start, |c| {
            is_token_char(c) || matches!(c, b'%' | b'+' | b'/' | b'=')
        });
        if body_end - body_start >= 20 {
            return Some(body_end);
        }
        return None;
    }

    // `xox[baprsce]-...` access, bot, client, and refresh tokens.
    if pos + 5 <= bytes.len()
        && bytes[pos + 1] == b'o'
        && bytes[pos + 2] == b'x'
        && matches!(
            bytes[pos + 3],
            b'b' | b'p' | b'a' | b'r' | b's' | b'e' | b'c'
        )
        && bytes[pos + 4] == b'-'
    {
        let min_len = if bytes[pos + 3] == b'c' { 20 } else { 10 };
        let body_start = pos + 5;
        let body_end = scan_while_unbounded(bytes, body_start, is_token_char);
        let body = &bytes[body_start..body_end];
        if body.len() >= min_len
            && is_ascii_alnum(body[0])
            && body.iter().any(|b| b.is_ascii_digit())
        {
            return Some(body_end);
        }
        return None;
    }

    if starts_with_bytes(bytes, pos, b"xapp-") {
        let mut p = pos + 5;
        if p + 2 >= bytes.len() || !bytes[p].is_ascii_digit() || bytes[p + 1] != b'-' {
            return None;
        }
        p += 2;
        let s2_start = p;
        p = scan_while(bytes, p, 32, is_ascii_alnum);
        if p == s2_start || p >= bytes.len() || bytes[p] != b'-' {
            return None;
        }
        p += 1;
        let s3_start = p;
        p = scan_while(bytes, p, 32, |c| c.is_ascii_digit());
        if p == s3_start || p >= bytes.len() || bytes[p] != b'-' {
            return None;
        }
        p += 1;
        let s4_start = p;
        p = scan_while_unbounded(bytes, p, is_token_char);
        if p - s4_start >= 16 {
            return Some(p);
        }
    }
    None
}

/// Slack webhook URLs: `/services/T.../B|A.../...`, `/workflows/T.../...`, `/triggers/T.../...`.
fn try_slack_webhook(bytes: &[u8], pos: usize) -> Option<usize> {
    const HOST: &[u8] = b"https://hooks.slack.com/";
    if !starts_with_bytes(bytes, pos, HOST) || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let after_host = pos + HOST.len();
    let (is_services, mut p) = if starts_with_bytes(bytes, after_host, b"services/") {
        (true, after_host + 9)
    } else if starts_with_bytes(bytes, after_host, b"workflows/") {
        (false, after_host + 10)
    } else if starts_with_bytes(bytes, after_host, b"triggers/") {
        (false, after_host + 9)
    } else {
        return None;
    };

    if p >= bytes.len() || bytes[p] != b'T' {
        return None;
    }
    p += 1;
    let t_start = p;
    p = scan_while(bytes, p, 16, is_ascii_alnum);
    if !(8..=15).contains(&(p - t_start)) || p >= bytes.len() || bytes[p] != b'/' {
        return None;
    }
    p += 1;

    if is_services {
        if p >= bytes.len() || !matches!(bytes[p], b'B' | b'A') {
            return None;
        }
        p += 1;
        let b_start = p;
        p = scan_while(bytes, p, 16, is_ascii_alnum);
        if !(8..=15).contains(&(p - b_start)) || p >= bytes.len() || bytes[p] != b'/' {
            return None;
        }
        p += 1;
        let s_start = p;
        p = scan_while_unbounded(bytes, p, is_ascii_alnum);
        if p - s_start >= 24 {
            return Some(p);
        }
        return None;
    }

    // `/workflows/T.../<seg>/<seg>[/<seg>]` and `/triggers/T.../<seg>/<secret>`
    let mut last_seg_len = 0usize;
    let mut segs = 0usize;
    while segs < 3 && p < bytes.len() {
        let s_start = p;
        p = scan_while_unbounded(bytes, p, is_token_char);
        let len = p - s_start;
        if len < 4 {
            break;
        }
        last_seg_len = len;
        segs += 1;
        if p < bytes.len() && bytes[p] == b'/' {
            p += 1;
        } else {
            break;
        }
    }
    if segs >= 2 && last_seg_len >= 20 {
        return Some(p);
    }
    None
}

/// Stripe secret/restricted keys: `(sk|rk)_live_[A-Za-z0-9]{24+}` (High) and
/// `(sk|rk)_test_[A-Za-z0-9]{24+}` (Medium, only when `include_medium`).
fn try_stripe_key(bytes: &[u8], pos: usize, include_medium: bool) -> Option<(usize, Confidence)> {
    if pos + 8 > bytes.len() || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let conf = match &bytes[pos..pos + 8] {
        b"sk_live_" | b"rk_live_" => Confidence::High,
        b"sk_test_" | b"rk_test_" if include_medium => Confidence::Medium,
        _ => return None,
    };
    let body_start = pos + 8;
    let body_end = scan_while_unbounded(bytes, body_start, is_ascii_alnum);
    let body_len = body_end - body_start;
    if body_len >= 24 {
        return Some((scan_while_unbounded(bytes, body_end, is_word_char), conf));
    }
    if body_len >= 12 && is_cut_ellipsis_at(bytes, body_end) {
        return Some((body_end, conf));
    }
    None
}

/// Stripe / Standard Webhooks signing secret: `whsec_[A-Za-z0-9+/_-]{24+}={0,2}`
/// (or cut at 12+ with `...`/`…`).
fn try_stripe_webhook_secret(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"whsec_") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 6;
    let body_end = scan_while_unbounded(bytes, body_start, |c| {
        is_base64_char(c) || matches!(c, b'_' | b'-')
    });
    let mut end = body_end;
    let mut eq = 0;
    while end < bytes.len() && bytes[end] == b'=' && eq < 2 {
        end += 1;
        eq += 1;
    }
    let body_len = end - body_start;
    if body_len >= 12 {
        let body = &bytes[body_start..end];
        // When the body contains `_` (e.g. a snake_case identifier), require an uppercase
        // letter or `+`/`/`/`=` so code identifiers never trigger High.
        if body.contains(&b'_')
            && !body
                .iter()
                .any(|&b| b.is_ascii_uppercase() || matches!(b, b'+' | b'/' | b'='))
        {
            return None;
        }
        if body_len >= 24 || is_cut_ellipsis_at(bytes, end) {
            return Some(end);
        }
    }
    None
}

/// Google API key: `AIza[A-Za-z0-9_-]{35+}` (or cut at 12+ with `...`/`…`).
fn try_google_api_key(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"AIza") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 4;
    let body_end = scan_while_unbounded(bytes, body_start, is_token_char);
    let body_len = body_end - body_start;
    if body_len >= 35 || (body_len >= 12 && is_cut_ellipsis_at(bytes, body_end)) {
        return Some(body_end);
    }
    None
}

/// Google OAuth 2.0 client secret: `GOCSPX-[A-Za-z0-9_-]{28+}` (or cut at 12+ with `...`/`…`).
fn try_google_oauth_client_secret(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"GOCSPX-") || !has_token_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 7;
    let body_end = scan_while_unbounded(bytes, body_start, is_token_char);
    let body_len = body_end - body_start;
    if body_len >= 28 || (body_len >= 12 && is_cut_ellipsis_at(bytes, body_end)) {
        return Some(body_end);
    }
    None
}

/// Google OAuth 2.0 access token: `ya29\.[A-Za-z0-9_-]{20+}` (or cut at 12+ with `...`/`…`).
fn try_google_oauth_access_token(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"ya29.") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 5;
    let body_end = scan_while_unbounded(bytes, body_start, |c| is_token_char(c) || c == b'.');
    let mut end = body_end;
    while end > body_start && bytes[end - 1] == b'.' {
        end -= 1;
    }
    let body_len = end - body_start;
    if body_len >= 20 || (body_len >= 12 && is_cut_ellipsis_at(bytes, end)) {
        return Some(end);
    }
    None
}

/// Anthropic API key: `sk-ant-[A-Za-z0-9_-]{20+}` (or cut at 12+ with `...`/`…`).
fn try_anthropic_key(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"sk-ant-") || !has_token_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 7;
    let body_end = scan_while_unbounded(bytes, body_start, is_token_char);
    let body_len = body_end - body_start;
    if body_len >= 20 || (body_len >= 12 && is_cut_ellipsis_at(bytes, body_end)) {
        return Some(body_end);
    }
    None
}

/// OpenAI API key: `sk-(proj|svcacct|admin)-[A-Za-z0-9_-]{20+}` (or cut at 12+ with `...`/`…`)
/// or legacy `sk-[A-Za-z0-9]{20}T3BlbkFJ[A-Za-z0-9]{20+}`.
fn try_openai_key(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"sk-") || !has_token_boundary_before(bytes, pos) {
        return None;
    }
    let scoped_prefix_len = if starts_with_bytes(bytes, pos + 3, b"proj-") {
        Some(8)
    } else if starts_with_bytes(bytes, pos + 3, b"svcacct-") {
        Some(11)
    } else if starts_with_bytes(bytes, pos + 3, b"admin-") {
        Some(9)
    } else {
        None
    };

    if let Some(plen) = scoped_prefix_len {
        let body_start = pos + plen;
        let body_end = scan_while_unbounded(bytes, body_start, is_token_char);
        let body_len = body_end - body_start;
        if body_len >= 20 || (body_len >= 12 && is_cut_ellipsis_at(bytes, body_end)) {
            return Some(body_end);
        }
        return None;
    }

    if pos + 51 <= bytes.len()
        && starts_with_bytes(bytes, pos + 23, b"T3BlbkFJ")
        && bytes[pos + 3..pos + 23].iter().all(|&b| is_ascii_alnum(b))
        && bytes[pos + 31..pos + 51].iter().all(|&b| is_ascii_alnum(b))
    {
        return Some(scan_while_unbounded(bytes, pos + 51, is_token_char));
    }
    None
}

/// Hugging Face access token: `hf_[A-Za-z0-9]{34+}` (or cut at 12+ with `...`/`…`).
fn try_huggingface_token(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"hf_") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 3;
    let body_end = scan_while_unbounded(bytes, body_start, is_ascii_alnum);
    let body_len = body_end - body_start;
    if body_len >= 34 {
        return Some(scan_while_unbounded(bytes, body_end, is_word_char));
    }
    if body_len >= 12 && is_cut_ellipsis_at(bytes, body_end) {
        return Some(body_end);
    }
    None
}

/// npm access token: `npm_[A-Za-z0-9]{36+}` (or cut at 12+ with `...`/`…`).
fn try_npm_token(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"npm_") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let body_start = pos + 4;
    let body_end = scan_while_unbounded(bytes, body_start, is_ascii_alnum);
    let body_len = body_end - body_start;
    if body_len >= 36 {
        return Some(scan_while_unbounded(bytes, body_end, is_word_char));
    }
    if body_len >= 12 && is_cut_ellipsis_at(bytes, body_end) {
        return Some(body_end);
    }
    None
}

/// PyPI upload token: `pypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50+}` or
/// `pypi-AgENdGVzdC5weXBpLm9yZw[A-Za-z0-9_-]{50+}` (or cut at 12+ with `...`/`…`).
fn try_pypi_token(bytes: &[u8], pos: usize) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"pypi-AgE") || !has_token_boundary_before(bytes, pos) {
        return None;
    }
    let prefix_len = if starts_with_bytes(bytes, pos, b"pypi-AgEIcHlwaS5vcmc") {
        20
    } else if starts_with_bytes(bytes, pos, b"pypi-AgENdGVzdC5weXBpLm9yZw") {
        27
    } else {
        return None;
    };
    let body_start = pos + prefix_len;
    let body_end = scan_while_unbounded(bytes, body_start, is_token_char);
    let body_len = body_end - body_start;
    if body_len >= 50 || (body_len >= 12 && is_cut_ellipsis_at(bytes, body_end)) {
        return Some(body_end);
    }
    None
}

/// SendGrid API key: `SG\.[A-Za-z0-9_-]{22}\.[A-Za-z0-9_-]{43+}`.
fn try_sendgrid_key(bytes: &[u8], pos: usize) -> Option<usize> {
    if pos + 69 > bytes.len()
        || !starts_with_bytes(bytes, pos, b"SG.")
        || !has_word_boundary_before(bytes, pos)
        || (pos > 0 && bytes[pos - 1] == b'.')
    {
        return None;
    }
    let p1_start = pos + 3;
    if !bytes[p1_start..p1_start + 22]
        .iter()
        .all(|&b| is_token_char(b))
        || bytes[p1_start + 22] != b'.'
    {
        return None;
    }
    let p2_start = p1_start + 23;
    if !bytes[p2_start..p2_start + 43]
        .iter()
        .all(|&b| is_token_char(b))
    {
        return None;
    }
    let mut end = scan_while_unbounded(bytes, pos + 69, is_token_char);
    while end + 1 < bytes.len() && bytes[end] == b'.' && is_token_char(bytes[end + 1]) {
        end = scan_while_unbounded(bytes, end + 1, is_token_char);
    }
    Some(end)
}

/// Twilio API Key SID: `SK[0-9a-fA-F]{32}` (exact 34 chars, mixed hex).
/// Medium only, and only when `"twilio"` appears on the same line (case-insensitive).
fn try_twilio_sid(bytes: &[u8], pos: usize) -> Option<usize> {
    if pos + 34 > bytes.len() || bytes[pos + 1] != b'K' || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    let body = &bytes[pos + 2..pos + 34];
    let mut has_digit = false;
    let mut has_alpha = false;
    for &c in body {
        if !is_ascii_hex(c) {
            return None;
        }
        if c.is_ascii_digit() {
            has_digit = true;
        } else {
            has_alpha = true;
        }
    }
    if !(has_digit && has_alpha) {
        return None;
    }
    let end = pos + 34;
    if !has_word_boundary_after(bytes, end) {
        return None;
    }
    if !has_same_line_keyword(bytes, pos, 256, b"twilio") {
        return None;
    }
    Some(end)
}

/// Parses a 3-part JWS (`header.payload.sig`) or (when `allow_jwe`) 5-part JWE
/// (`header.enc_key.iv.ciphertext.tag`) starting at `pos` (`eyJ...`).
fn parse_jwt_span(
    bytes: &[u8],
    pos: usize,
    decode_buf: &mut Vec<u8>,
    allow_jwe: bool,
) -> Option<usize> {
    let s1_end = scan_while(bytes, pos, 2049, is_base64url_char);
    let s1_len = s1_end - pos;
    if !(12..=2048).contains(&s1_len) || s1_end >= bytes.len() || bytes[s1_end] != b'.' {
        return None;
    }
    if !decode_base64url(&bytes[pos..s1_end], decode_buf) {
        return None;
    }
    let (has_alg, has_enc) = if allow_jwe {
        json_header_flags(decode_buf)?
    } else {
        (json_header_has_alg(decode_buf), false)
    };
    if !has_alg {
        return None;
    }

    let s2_start = s1_end + 1;
    let s2_end = scan_while_unbounded(bytes, s2_start, is_base64url_char);
    let s2_len = s2_end - s2_start;
    if s2_end >= bytes.len() || bytes[s2_end] != b'.' {
        return None;
    }

    let s3_start = s2_end + 1;
    let s3_end = scan_while_unbounded(bytes, s3_start, is_base64url_char);
    let s3_len = s3_end - s3_start;

    // 5-part JWE (RFC 7516): header has both "alg" and "enc"; encrypted_key (`s2`) may be empty.
    if allow_jwe && has_enc && s3_end < bytes.len() && bytes[s3_end] == b'.' {
        let s4_start = s3_end + 1;
        let s4_end = scan_while_unbounded(bytes, s4_start, is_base64url_char);
        if s4_end < bytes.len() && bytes[s4_end] == b'.' {
            let s5_start = s4_end + 1;
            let s5_end = scan_while_unbounded(bytes, s5_start, is_base64url_char);
            let s5_len = s5_end - s5_start;
            let has_more = s5_end + 1 < bytes.len()
                && bytes[s5_end] == b'.'
                && is_base64url_char(bytes[s5_end + 1]);
            if !has_more && s3_len + (s4_end - s4_start) >= 4 && s5_len >= 8 {
                return Some(s5_end);
            }
        }
        return None;
    }

    // 3-part JWS (RFC 7519), extending across any attached `.extra` segment so a 4-part
    // token is covered completely rather than dropped or left with a tail.
    if s2_len < 2 || s3_len < 8 {
        return None;
    }
    let mut end = s3_end;
    if allow_jwe {
        while end + 1 < bytes.len() && bytes[end] == b'.' && is_base64url_char(bytes[end + 1]) {
            end = scan_while_unbounded(bytes, end + 1, is_base64url_char);
        }
    }
    Some(end)
}

/// JSON Web Token (3-part JWS) or JSON Web Encryption (5-part JWE).
fn try_jwt_or_jwe(
    bytes: &[u8],
    pos: usize,
    decode_buf: &mut Vec<u8>,
    out: &mut Vec<Finding>,
) -> Option<usize> {
    if !starts_with_bytes(bytes, pos, b"eyJ") || !has_word_boundary_before(bytes, pos) {
        return None;
    }
    if pos >= 2 && bytes[pos - 1] == b'.' && is_base64url_char(bytes[pos - 2]) {
        return None;
    }

    if let Some(end) = parse_jwt_span(bytes, pos, decode_buf, true) {
        out.push(Finding {
            kind: SecretKind::Jwt,
            start: pos,
            end,
            confidence: Confidence::High,
        });
        return Some(end);
    }

    // Linearly skip past the first base64url segment (or invalid multi-dot chain).
    let s1_end = scan_while(bytes, pos, 2049, is_base64url_char);
    Some(s1_end.max(pos + 3))
}

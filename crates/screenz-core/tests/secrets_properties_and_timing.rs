//! Property tests (54,000+ planted-secret inputs across all 27 kinds + 20,000 noise inputs),
//! real-matching Unicode and `mask_secrets` safety tests, full hostile-input linear-time
//! benchmarks (1 MiB and 8 MiB), and dynamic own-source zero-findings test.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use screenz_core::secrets::{
    Confidence, Finding, Options, SecretKind, WordSpan, find_and_mask, find_secrets, mask_secrets,
    words_for_findings,
};

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn gen_str(&mut self, len: usize, alpha: &[u8]) -> String {
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            out.push(alpha[self.next_usize(alpha.len())] as char);
        }
        out
    }

    fn gen_range(&mut self, lo: usize, hi: usize) -> usize {
        if hi <= lo {
            lo
        } else {
            lo + self.next_usize(hi - lo + 1)
        }
    }

    fn gen_str_range(&mut self, lo: usize, hi: usize, alpha: &[u8]) -> String {
        let len = self.gen_range(lo, hi);
        self.gen_str(len, alpha)
    }
}

const ALNUM: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const B64URL: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
const B64STD: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/";
const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const HEX: &[u8] = b"0123456789abcdef";
const HEX_MIX: &[u8] = b"0123456789abcdefABCDEF";
const LOWER: &[u8] = b"abcdefghijklmnopqrstuvwxyz";
const DIGITS: &[u8] = b"0123456789";

fn assert_structural_invariants(text: &str, findings: &[Finding], masked_text: &str) {
    let mut prev_end = 0usize;
    for f in findings {
        assert!(f.start < f.end, "empty/inverted finding: {f:?}");
        assert!(f.end <= text.len(), "finding past end: {f:?}");
        assert!(
            text.is_char_boundary(f.start),
            "start not on char boundary: {f:?}"
        );
        assert!(
            text.is_char_boundary(f.end),
            "end not on char boundary: {f:?}"
        );
        assert!(
            f.start >= prev_end,
            "findings unsorted or overlapping: prev_end={prev_end}, current={f:?}"
        );
        prev_end = f.end;
    }

    let single_pass = mask_secrets(text, findings);
    let mut orig_cursor = 0usize;
    let mut mask_cursor = 0usize;
    for f in findings {
        let unchanged = &text[orig_cursor..f.start];
        assert!(
            single_pass[mask_cursor..].starts_with(unchanged),
            "bytes outside finding ranges changed"
        );
        mask_cursor += unchanged.len();
        let expected_tag = format!("[secret:{}]", f.kind.as_str());
        assert!(
            single_pass[mask_cursor..].starts_with(&expected_tag),
            "missing expected mask tag {expected_tag}"
        );
        mask_cursor += expected_tag.len();
        orig_cursor = f.end;
    }
    assert_eq!(
        &single_pass[mask_cursor..],
        &text[orig_cursor..],
        "trailing bytes after last finding changed"
    );
    let _ = masked_text;
}

fn assert_no_8byte_window_leaks(masked: &str, secret: &str, kind: SecretKind, input: &str) {
    let b = secret.as_bytes();
    if b.len() < 8 {
        assert!(
            !masked.contains(secret),
            "[{kind}] short secret leaked!\ninput={input:?}\nmasked={masked:?}"
        );
        return;
    }
    for w in b.windows(8) {
        if let Ok(win) = core::str::from_utf8(w) {
            assert!(
                !masked.contains(win),
                "[{kind}] 8-byte window {win:?} leaked!\ninput={input:?}\nmasked={masked:?}"
            );
        }
    }
}

fn synth_luhn_card(rng: &mut XorShift64) -> String {
    let (prefix, total_len) = match rng.next_usize(6) {
        0 => ("4", [13, 16, 19][rng.next_usize(3)]),
        1 => ("54", 16),
        2 => ("37", 15),
        3 => ("6011", rng.gen_range(16, 19)),
        4 => ("3528", rng.gen_range(16, 19)),
        _ => ("305", rng.gen_range(14, 19)),
    };
    let mut digits: Vec<u8> = prefix.bytes().map(|b| b - b'0').collect();
    while digits.len() + 1 < total_len {
        digits.push(rng.next_usize(10) as u8);
    }
    let mut sum = 0u32;
    let mut double = true;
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
    digits.push(((10 - (sum % 10)) % 10) as u8);
    let raw: String = digits.into_iter().map(|d| (b'0' + d) as char).collect();
    if total_len == 16 && rng.next_usize(3) > 0 {
        let sep = match rng.next_usize(3) {
            0 => ' ',
            1 => '-',
            _ => '\u{00A0}',
        };
        format!(
            "{}{sep}{}{sep}{}{sep}{}",
            &raw[0..4],
            &raw[4..8],
            &raw[8..12],
            &raw[12..16]
        )
    } else {
        raw
    }
}

/// Full 89-character alphabet: 62 ASCII alphanumerics + 27 symbols (`!@#%^&*-_+.,:;?/()[]{}<>=~|`).
const ALNUM_SYM27: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%^&*-_+.,:;?/()[]{}<>=~|";

/// Same 27 symbols without `<` for XML element body text (`<password>...</password>`).
const ALNUM_SYM_XML: &[u8] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%^&*-_+.,:;?/()[]{}==>~|";

/// Safe symbols for HTTP/HTTPS URL authority passwords; authority-breaking characters are
/// percent-encoded per RFC 3986.
fn encode_http_url_password(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 16);
    for b in raw.bytes() {
        match b {
            b'@' => out.push_str("%40"),
            b'/' => out.push_str("%2F"),
            b'?' => out.push_str("%3F"),
            b'#' => out.push_str("%23"),
            b'<' => out.push_str("%3C"),
            b'>' => out.push_str("%3E"),
            b'|' => out.push_str("%7C"),
            b')' => out.push_str("%29"),
            b']' => out.push_str("%5D"),
            b'}' => out.push_str("%7D"),
            b'\'' => out.push_str("%27"),
            b'"' => out.push_str("%22"),
            b'[' => out.push_str("%5B"),
            b'{' => out.push_str("%7B"),
            b'(' => out.push_str("%28"),
            b'%' => out.push_str("%25"),
            _ => out.push(b as char),
        }
    }
    out
}

/// Generates a valid synthetic `(full_text, planted_secret)` pair for `kind` using full
/// allowed alphabets (including leading/trailing `_`/`-` where legal, and all 27 symbols
/// for GenericSecret, UrlPassword, and AuthHeader), min/typical/max/beyond lengths, random
/// surrounding contexts, separators, multi-byte UTF-8 neighbors, and post-overlap trailing findings.
fn synth_planted_case(kind: SecretKind, rng: &mut XorShift64, idx: usize) -> (String, String) {
    let left_seps: &[&str] = &[
        "",
        " ",
        "\t",
        "\n",
        "é",
        "e\u{0301}",
        "🚀",
        "日本",
        "(",
        "[",
    ];
    let right_seps: &[&str] = &[
        "",
        " ",
        "\t",
        "\n",
        "é",
        "\u{0301}",
        " e\u{0301}",
        "🚀",
        "日本",
        ")",
        "]",
    ];
    let lsep = left_seps[rng.next_usize(left_seps.len())];
    let rsep = right_seps[rng.next_usize(right_seps.len())];

    let wrap_general = |secret: &str, rng: &mut XorShift64| -> String {
        match rng.next_usize(8) {
            0 => format!("{lsep}{secret}{rsep}"),
            1 => format!("{}={secret}\n", "TOKEN"),
            2 => format!("{{\"token\": \"{secret}\"}}"),
            3 => format!("  api_key: \"{secret}\"\n"),
            4 => format!("e5 edt \"Secret\" = \"{secret}\" @1,2,3,4"),
            5 => format!("{}ization: {} {secret}", "Author", "Bearer"),
            6 => format!("see {lsep}{secret}{rsep} in logs"),
            _ => format!("http://api.example.test/v1?key={secret}&n=1"),
        }
    };

    match kind {
        SecretKind::AwsAccessKeyId => {
            let pfx = ["AKIA", "ASIA", "ABIA", "ACCA"][rng.next_usize(4)];
            let mut body = rng.gen_str(16, B32);
            if !idx.is_multiple_of(5) {
                // Ensure at least one digit 2-7 for High, while 20% test Medium letter-only
                body.replace_range(0..1, "7");
            }
            let sec = format!("{pfx}{body}");
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::AwsSecretAccessKey => {
            let mut sec = rng.gen_str(38, B64STD);
            sec.push('A');
            sec.push('9');
            let text = match rng.next_usize(4) {
                0 => format!("AWS_{}_ACCESS_KEY={sec}", "SECRET"),
                1 => format!("aws_{}_access_key = {sec}", "secret"),
                2 => format!("Secret access {}\n{sec}", "key"),
                _ => format!("{lsep}\"SecretAccess{}\": \"{sec}\"{rsep}", "Key"),
            };
            (text, sec)
        }
        SecretKind::AwsBedrockApiKey => {
            let len = rng.gen_range(100, 140);
            let sec = format!("{}{}", "ABSK", rng.gen_str(len, B64STD));
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::AzureAdClientSecret => {
            let d = (b'0' + (rng.next_usize(10) as u8)) as char;
            let len = rng.gen_range(31, 44);
            let sec = format!("{}{d}Q~{}", rng.gen_str(3, ALNUM), rng.gen_str(len, B64URL));
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::GithubToken => {
            let sec = match rng.next_usize(3) {
                0 => {
                    let k = ['p', 'o', 'u', 's', 'r'][rng.next_usize(5)];
                    // Min (36), typical (36), and beyond-typical lengths (40, 52, 64).
                    let len = [36, 36, 40, 52, 64][idx % 5];
                    format!("gh{k}_{}", rng.gen_str(len, ALNUM))
                }
                1 => {
                    let tail_len = [59, 59, 72, 96][idx % 4];
                    format!(
                        "{}_{}_{}",
                        "github_pat",
                        rng.gen_str(22, ALNUM),
                        rng.gen_str(tail_len, ALNUM)
                    )
                }
                _ => {
                    let id = rng.gen_str_range(4, 10, DIGITS);
                    let hdr = format!("{}{}", "eyJ", "hbGciOiJSUzI1NiJ9");
                    let pay = format!("{}{}", "eyJ", rng.gen_str_range(40, 120, B64URL));
                    let sig = rng.gen_str_range(43, 86, B64URL);
                    format!("{}{id}_{hdr}.{pay}.{sig}", "ghs_")
                }
            };
            // Every 5th case places an overlapping cluster followed by a second finding,
            // exercising the loop branch of `resolve_overlaps`.
            if idx.is_multiple_of(5) {
                let tail_key = format!("{}{}7{}", "AK", "IA", rng.gen_str(15, B32));
                let full_val = format!("pre{sec}tail99");
                let text = format!("pass{}={full_val}\nnext {tail_key}", "word");
                (text, full_val)
            } else {
                (wrap_general(&sec, rng), sec)
            }
        }
        SecretKind::GitlabToken => {
            let pfxs = [
                "glpat", "gldt", "glrt", "glrtr", "glcbt", "glptt", "gloas", "glft", "glimt",
                "glagent", "glsoat", "glffct",
            ];
            let pfx = pfxs[rng.next_usize(pfxs.len())];
            let mut body = rng.gen_str_range(20, 40, B64URL);
            if idx.is_multiple_of(3) {
                body.push_str(".01.");
                body.push_str(&rng.gen_str(9, ALNUM));
            }
            let sec = format!("{pfx}-{body}");
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::SlackToken => {
            let sec = match rng.next_usize(4) {
                0 => {
                    let k = ['b', 'p', 'a', 'r', 's', 'c'][rng.next_usize(6)];
                    format!(
                        "xox{k}-{}-{}-{}",
                        rng.gen_str(10, DIGITS),
                        rng.gen_str(10, DIGITS),
                        rng.gen_str(24, ALNUM)
                    )
                }
                1 => format!(
                    "{}.{}-{}-{}-{}",
                    "xoxe",
                    "xoxb",
                    rng.gen_str(11, DIGITS),
                    rng.gen_str(12, DIGITS),
                    rng.gen_str(24, ALNUM)
                ),
                2 => format!("{}-1-{}", "xoxe", rng.gen_str(60, ALNUM)),
                _ => format!(
                    "{}-1-{}-{}-{}",
                    "xapp",
                    rng.gen_str(10, ALNUM),
                    rng.gen_str(10, DIGITS),
                    rng.gen_str(24, ALNUM)
                ),
            };
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::SlackWebhook => {
            let path = ["services", "workflows", "triggers"][rng.next_usize(3)];
            let p2_first = if path == "services" {
                ["B", "A"][rng.next_usize(2)]
            } else {
                "7"
            };
            let sec = format!(
                "https://hooks.{}.com/{path}/T{}/{p2_first}{}/{}",
                "slack",
                rng.gen_str(9, B32),
                rng.gen_str(9, ALNUM),
                rng.gen_str(24, ALNUM)
            );
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::StripeKey => {
            let pfx = ["sk_live_", "rk_live_", "sk_test_", "whsec_"][rng.next_usize(4)];
            let len = [24, 32, 99, 140][idx % 4];
            let sec = if pfx == "whsec_" && idx.is_multiple_of(2) {
                // Standard Webhooks base64 form with `+`/`/` and optional `=`.
                format!("{pfx}{}A9=", rng.gen_str(len.max(24), B64STD))
            } else {
                format!("{pfx}{}", rng.gen_str(len, ALNUM))
            };
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::GoogleApiKey => {
            let len = [35, 35, 42, 56][idx % 4];
            let mut body = rng.gen_str(len, B64URL);
            if idx.is_multiple_of(7) {
                body.replace_range(0..1, "_");
                body.replace_range(len - 1..len, "-");
            }
            let sec = format!("{}{body}", "AIza");
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::GoogleOAuthToken => {
            let sec = if idx.is_multiple_of(2) {
                format!("{}-{}", "GOCSPX", rng.gen_str_range(28, 40, B64URL))
            } else {
                format!("{}.{}", "ya29", rng.gen_str_range(24, 80, B64URL))
            };
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::OpenAiApiKey => {
            let sec = if idx.is_multiple_of(2) {
                let mut body = rng.gen_str_range(24, 80, B64URL);
                if idx.is_multiple_of(4) {
                    body.replace_range(0..1, "_");
                    let n = body.len();
                    body.replace_range(n - 1..n, "-");
                }
                format!("{}-{body}", "sk-proj")
            } else {
                format!(
                    "{}-{}T3BlbkFJ{}",
                    "sk",
                    rng.gen_str(20, ALNUM),
                    rng.gen_str(20, ALNUM)
                )
            };
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::AnthropicApiKey => {
            let mut body = rng.gen_str_range(24, 96, B64URL);
            if idx.is_multiple_of(4) && body.len() > 10 {
                body.replace_range(4..6, "--");
            }
            let sec = format!("{}-api03-{body}", "sk-ant");
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::HuggingFaceToken => {
            let len = [34, 34, 48, 64][idx % 4];
            let sec = format!("{}_{}", "hf", rng.gen_str(len, ALNUM));
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::NpmToken => {
            let len = [36, 36, 48, 64][idx % 4];
            let sec = format!("{}_{}", "npm", rng.gen_str(len, ALNUM));
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::PypiToken => {
            let pfx = if idx.is_multiple_of(2) {
                "pypi-AgEIcHlwaS5vcmc"
            } else {
                "pypi-AgENdGVzdC5weXBpLm9yZw"
            };
            let sec = format!("{pfx}{}", rng.gen_str_range(50, 80, B64URL));
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::SendGridApiKey => {
            let p2_len = [43, 43, 60][idx % 3];
            let sec = format!(
                "{}.{}.{}",
                "SG",
                rng.gen_str(22, B64URL),
                rng.gen_str(p2_len, B64URL)
            );
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::TwilioApiKey => {
            let mut h = rng.gen_str(30, HEX);
            h.push('a');
            h.push('9');
            let sec = format!("{}{h}", "SK");
            let text = format!("{lsep}twilio sid {sec}{rsep}");
            (text, sec)
        }
        SecretKind::TwilioAuthToken => {
            let mut h = rng.gen_str(30, HEX_MIX);
            h.push('a');
            h.push('9');
            let text = format!("TWILIO_AUTH_{}={h}", "TOKEN");
            (text, h)
        }
        SecretKind::Jwt => {
            let sec = if idx.is_multiple_of(3) {
                // 5-part JWE
                format!(
                    "{}{}.{}.{}.{}.{}",
                    "eyJ",
                    "hbGciOiJSU0EtT0FFUCIsImVuYyI6IkEyNTZHQ00ifQ",
                    rng.gen_str(24, B64URL),
                    rng.gen_str(16, B64URL),
                    rng.gen_str(32, B64URL),
                    rng.gen_str(22, B64URL)
                )
            } else {
                format!(
                    "{}{}.{}{}.{}",
                    "eyJ",
                    "hbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
                    "eyJ",
                    rng.gen_str_range(16, 48, B64URL),
                    rng.gen_str_range(16, 48, B64URL)
                )
            };
            (wrap_general(&sec, rng), sec)
        }
        SecretKind::PrivateKey => {
            let body1 = rng.gen_str(64, B64STD);
            let body2 = rng.gen_str(64, B64STD);
            let sec = if idx.is_multiple_of(4) {
                format!(
                    "-----{} PRIVATE KEY-----\\n{body1}\\n{body2}\\n-----{} PRIVATE KEY-----",
                    "BEGIN", "END"
                )
            } else {
                format!(
                    "-----{} PRIVATE KEY-----\n{body1}\n{body2}\n-----{} PRIVATE KEY-----",
                    "BEGIN", "END"
                )
            };
            (format!("{lsep}{sec}{rsep}"), sec)
        }
        SecretKind::AzureStorageKey => {
            let sec = format!("{}==", rng.gen_str(86, B64STD));
            let text = match rng.next_usize(3) {
                0 => format!("AccountName=demo;Account{}={sec};", "Key"),
                1 => format!("\"Account{}\": \"{sec}\"", "Key"),
                _ => {
                    let sak = format!("{}=", rng.gen_str(43, B64STD));
                    return (
                        format!(
                            "Endpoint=sb://x.servicebus.windows.net/;SharedAccess{}={sak}",
                            "Key"
                        ),
                        sak,
                    );
                }
            };
            (text, sec)
        }
        SecretKind::UrlPassword => {
            let user = if idx.is_multiple_of(4) {
                "üser"
            } else {
                "app"
            };
            if idx.is_multiple_of(3) {
                // HTTP/HTTPS scheme: percent-encoded where authority needs it + raw safe symbols.
                let raw = format!(
                    "{}{}9",
                    rng.gen_str(1, ALNUM),
                    rng.gen_str_range(10, 24, ALNUM_SYM27)
                );
                let sec = encode_http_url_password(&raw);
                let scheme = if idx.is_multiple_of(2) {
                    "https"
                } else {
                    "http"
                };
                let text = format!(
                    "{lsep}{scheme}://{user}:{sec}{}api.example.test/v1{rsep}",
                    "@"
                );
                (text, sec)
            } else {
                // Database/queue schemes: raw letters, digits, and all 27 symbols.
                let sec = format!(
                    "{}{}9",
                    rng.gen_str(1, ALNUM),
                    rng.gen_str_range(10, 24, ALNUM_SYM27)
                );
                let scheme = ["postgres", "postgresql", "redis", "mysql", "mongodb"][idx % 5];
                let text = format!(
                    "{lsep}{scheme}://{user}:{sec}{}db.example.test/x{rsep}",
                    "@"
                );
                (text, sec)
            }
        }
        SecretKind::AuthHeader => {
            let scheme = ["Bearer", "Token", "ApiKey", "Basic"][rng.next_usize(4)];
            let sec = if scheme == "Basic" {
                format!("{}==", rng.gen_str(22, ALNUM))
            } else {
                // Letters, digits, and all 27 symbols.
                format!(
                    "{}{}Z7",
                    rng.gen_str(1, ALNUM),
                    rng.gen_str_range(18, 40, ALNUM_SYM27)
                )
            };
            let text = match rng.next_usize(3) {
                0 => format!("{}ization: {scheme} {sec}\r\n", "Author"),
                1 => format!("\"{}ization\": \"{scheme} {sec}\"", "Author"),
                _ => {
                    if scheme == "Basic" {
                        format!("{}ization: Basic {sec}", "Author")
                    } else {
                        // Standalone Bearer requires bearer-alphabet characters.
                        let btok = format!("{}Z7", rng.gen_str_range(20, 44, B64URL));
                        return (format!("{} {btok}", "Bearer"), btok);
                    }
                }
            };
            (text, sec)
        }
        SecretKind::GenericSecret => {
            let form = rng.next_usize(8);
            let alpha = if form == 3 {
                ALNUM_SYM_XML
            } else {
                ALNUM_SYM27
            };
            let sec = format!(
                "{}{}Z9",
                rng.gen_str(1, ALNUM),
                rng.gen_str_range(10, 26, alpha)
            );
            let text = match form {
                0 => format!("DB_PASS{}={sec}\n", "WORD"),
                1 => format!("{{\"client{}\": \"{sec}\"}}", "Secret"),
                2 => format!("  api_{}: {sec}\n", "key"),
                3 => format!("<pass{}>{sec}</pass{}>", "word", "word"),
                4 => format!("e5 edt \"API {}\" = \"{sec}\" @1,2,3,4", "key"),
                5 => format!("tool --pass{} {sec} --next", "word"),
                6 => format!("user=bob pass{}={sec} host=h1", "word"),
                _ => format!("export DB_PASS{}=\"{sec}\"\n", "WORD"),
            };
            (text, sec)
        }
        SecretKind::EmailAddress => {
            let local = format!("u{}", rng.gen_str_range(4, 12, LOWER));
            let dom = format!("d{}", rng.gen_str_range(4, 10, LOWER));
            let tld = ["com", "org", "net", "dev", "io"][rng.next_usize(5)];
            let sec = format!("{local}{}{dom}.{tld}", "@");
            (format!("{lsep}{sec}{rsep}"), sec)
        }
        SecretKind::PaymentCard => {
            let sec = synth_luhn_card(rng);
            let text = match rng.next_usize(3) {
                0 => format!("{lsep}{sec}{rsep}"),
                1 => format!("{{\"pan\":{sec}}}"),
                _ => format!("card:{sec}"),
            };
            (text, sec)
        }
        _ => unreachable!("unhandled SecretKind variant"),
    }
}

#[test]
fn planted_secret_property_test_54000_inputs_all_kinds() {
    let mut rng = XorShift64::new(0xC24A_5EED_9876_5432);
    let all_opts = Options::new().with_personal(true);
    let per_kind = 2_000usize;
    let mut counts: BTreeMap<SecretKind, usize> = BTreeMap::new();
    let mut total_inputs = 0usize;

    for &kind in SecretKind::ALL {
        for i in 0..per_kind {
            let (text, secret) = synth_planted_case(kind, &mut rng, i);
            let masked = find_and_mask(&text, &all_opts);
            assert_structural_invariants(&text, &masked.findings, &masked.text);
            assert!(
                masked.count >= 1,
                "planted [{kind}] #{i} was MISSED: text={text:?}"
            );
            assert_no_8byte_window_leaks(&masked.text, &secret, kind, &text);
            // V5: find_and_mask output must be idempotent.
            assert_eq!(
                find_and_mask(&masked.text, &all_opts).count,
                0,
                "planted [{kind}] #{i} mask not idempotent: {:?} -> {:?}",
                text,
                masked.text
            );
            *counts.entry(kind).or_default() += 1;
            total_inputs += 1;
        }
    }

    assert!(total_inputs >= 50_000);
    eprintln!(
        "[property-planted] total={total_inputs} across {} kinds:",
        counts.len()
    );
    for &kind in SecretKind::ALL {
        let c = counts.get(&kind).copied().unwrap_or(0);
        eprintln!("  {:<24} : {c}", kind.as_str());
        assert!(c >= 1_000, "kind {kind} had only {c} cases (< 1000)");
    }
}

#[test]
fn deterministic_fragment_noise_property_test_20000_inputs() {
    let frags: &[&str] = &[
        " ",
        "\t",
        "\n",
        "\r\n",
        "\0",
        "=",
        ":",
        ":=",
        "=>",
        "://",
        "@",
        ".",
        "-",
        "_",
        "/",
        "+",
        "\"",
        "'",
        "`",
        "<",
        ">",
        "[",
        "]",
        "{",
        "}",
        ",",
        ";",
        "&",
        "?",
        "é",
        "e\u{0301}",
        "🚀",
        "日本",
        "AK",
        "IA",
        "AS",
        "gh",
        "p_",
        "o_",
        "r_",
        "github_",
        "pat_",
        "gl",
        "pat-",
        "xox",
        "b-",
        "p-",
        "xapp-",
        "hooks.slack.com/services/T",
        "/B",
        "sk_",
        "live_",
        "test_",
        "rk_",
        "AI",
        "za",
        "sk-",
        "proj-",
        "ant-",
        "T3Bl",
        "bkFJ",
        "npm_",
        "pypi-",
        "AgEIcHlwaS5vcmc",
        "SG.",
        "SK",
        "eyJ",
        "hbGciOiJIUzI1NiJ9",
        "zdWIiOiIxIn0",
        "-----BEGIN ",
        "PRIVATE KEY-----",
        "-----END ",
        "Account",
        "Key=",
        "Authorization",
        "Bearer ",
        "Basic ",
        "password",
        "secret",
        "token",
        "api_key",
        "aws_secret_access_key",
        "export ",
        "set ",
        "$env:",
        "--token ",
        "https://",
        "postgres://",
        "user",
        "example.com",
        "4532",
        "1470",
        "3692",
        "5814",
        "5425",
        "3782",
        "1234567890",
        "abcdefghij",
        "ABCDEFGHIJ",
        "AbCdEf0123456789",
        "== ",
        "********",
        "<redacted>",
        "[redacted]",
        "${VAR}",
        "{{val}}",
        "changeme",
    ];

    let mut rng = XorShift64::new(0x5EED_CAFE_BABE_1234);
    let option_sets = [
        Options::new().with_medium(false),
        Options::new(),
        Options::new().with_personal(true).with_medium(false),
        Options::new().with_personal(true),
    ];

    let mut buf = String::with_capacity(256);
    for case in 0..20_000usize {
        buf.clear();
        let pieces = 1 + rng.next_usize(18);
        for _ in 0..pieces {
            buf.push_str(frags[rng.next_usize(frags.len())]);
        }
        let opts = &option_sets[case % option_sets.len()];
        let masked = find_and_mask(&buf, opts);
        assert_structural_invariants(&buf, &masked.findings, &masked.text);
        // V5: fixed-point idempotence across random hostile fragment inputs.
        assert_eq!(
            find_and_mask(&masked.text, opts).count,
            0,
            "fragment noise case #{case} not idempotent: {:?} -> {:?}",
            buf,
            masked.text
        );
    }
}

#[test]
fn t2_overlap_loop_branch_github_extended_and_inline_symbol_regression() {
    let opts = Options::new();

    // (a) Overlapping cluster followed by a second independent finding exercises the loop
    // branch of `resolve_overlaps`: the cluster union must cover the trailing suffix before
    // the next cluster starts.
    let ghp = format!("gh{}AbCdEfGhIjKlMnOpQrStUvWxYz0123456789", "p_");
    let akia = format!("{}{}7ABCDEFGHIJKLMNO", "AK", "IA");
    let text_a = format!("pass{}=pre:{ghp}:SUF99999999\nnext  {akia}", "word");
    let m_a = find_and_mask(&text_a, &opts);
    assert_eq!(
        m_a.findings.len(),
        2,
        "expected 2 clusters: {:?}",
        m_a.findings
    );
    assert_eq!(m_a.findings[0].kind, SecretKind::GithubToken);
    assert_eq!(m_a.findings[1].kind, SecretKind::AwsAccessKeyId);
    assert!(
        !m_a.text.contains("SUF99999999"),
        "loop-branch union dropped cluster tail: {:?}",
        m_a.text
    );
    assert_eq!(
        m_a.text,
        format!(
            "{}word=[secret:github_token]\nnext  [secret:aws_access_key_id]",
            "pass"
        )
    );

    // (b) GitHub classic token longer than 36 chars must cover the entire tail.
    let long_ghp = format!(
        "gh{}AbCdEfGhIjKlMnOpQrStUvWxYz0123456789EXTRA12345678",
        "p_"
    );
    let m_b = find_and_mask(&format!("tok {long_ghp} end"), &opts);
    assert_eq!(m_b.text, "tok [secret:github_token] end");

    // (c) Unquoted inline values must NOT stop at `%`, `!`, `#`, or `@`.
    for sym in ['%', '!', '#', '@'] {
        let a = format!("{}7a", "AbCdEfGh12");
        let b = format!("{}8b", "MnOpQrSt34");
        let sample = format!("user=bob pass{}={a}{sym}{b} host=h1", "word");
        let m_c = find_and_mask(&sample, &opts);
        assert!(
            !m_c.text.contains(&a) && !m_c.text.contains(&b),
            "inline value cut at {sym:?}: {:?}",
            m_c.text
        );
    }
}

#[test]
fn unicode_matching_and_mask_secrets_adversarial_ranges() {
    let all_opts = Options::new().with_personal(true);

    // Real-matching Unicode cases (must produce findings AND mask the full secret)
    let ghp = format!("{}{}123456789012345678901234567890123456", "gh", "p_");
    let ghp_comb = format!("e\u{0301}{ghp}\u{0301}é");
    let m = find_and_mask(&ghp_comb, &all_opts);
    assert_eq!(m.count, 1);
    assert_eq!(m.text, "e\u{0301}[secret:github_token]\u{0301}é");

    let emoji_pwd = format!("🚀🔑pass{}=\"héllo🔐wörld99\" 🎉", "word");
    let m = find_and_mask(&emoji_pwd, &all_opts);
    assert_eq!(m.count, 1);
    assert!(!m.text.contains("wörld99"));
    assert!(m.text.starts_with("🚀🔑"));
    assert!(m.text.ends_with("🎉"));

    let utf8_url_ascii_user = format!("🚀https://app:P4ssw0rd99!{}example.test/path🚀", "@");
    let m = find_and_mask(&utf8_url_ascii_user, &all_opts);
    assert_eq!(m.count, 1);
    assert_eq!(m.findings[0].kind, SecretKind::UrlPassword);
    assert!(!m.text.contains("P4ssw0rd99!"));

    let utf8_url_nonascii_user = format!("https://üser:P4ssw0rd99!{}example.test/path", "@");
    let m = find_and_mask(&utf8_url_nonascii_user, &all_opts);
    assert_eq!(m.count, 1);
    assert_eq!(m.findings[0].kind, SecretKind::UrlPassword);
    assert!(!m.text.contains("P4ssw0rd99!"));

    let emoji_bearer = format!("{}ization: {} V9kL2mQ8xR4pN7wB🚀", "Author", "Bearer");
    let m = find_and_mask(&emoji_bearer, &all_opts);
    assert_eq!(m.count, 1);
    assert!(!m.text.contains("V9kL2mQ8"));

    let pem_body = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let emoji_pem = format!(
        "🚀-----{} PRIVATE KEY-----\r\n{pem_body}\r\n-----{} PRIVATE KEY-----🚀",
        "BEGIN", "END"
    );
    let m = find_and_mask(&emoji_pem, &all_opts);
    assert_eq!(m.count, 1);
    assert_eq!(m.findings[0].kind, SecretKind::PrivateKey);
    assert!(!m.text.contains("ABCDEFGH"));

    let nbsp_card = format!("4532\u{00A0}1470\u{00A0}{}\u{00A0}5814", "3692");
    let m = find_and_mask(&nbsp_card, &all_opts);
    assert_eq!(m.count, 1);
    assert_eq!(m.findings[0].kind, SecretKind::PaymentCard);
    assert_eq!(m.text, "[secret:payment_card]");

    // Total function on NULs, CRLF, empty, long lines
    let mut long_line = String::with_capacity(65_536);
    for _ in 0..4096 {
        long_line.push_str("alpha_beta_1234 ");
    }
    for s in ["", "\0", "\0\0\0password=\0\0\0", "\r\n\r\n", &long_line] {
        let res = find_and_mask(s, &all_opts);
        assert_structural_invariants(s, &res.findings, &res.text);
    }

    // Adversarial `mask_secrets` inputs: OOB, mid-char, overlapping, unsorted, inverted, foreign
    let t = "aé🚀 secretAsecretB tail";
    let f = |s, e, c| Finding {
        kind: SecretKind::GenericSecret,
        start: s,
        end: e,
        confidence: c,
    };
    // Mid-char inside `é` (bytes 1..3) and `🚀` (bytes 3..7) -> widens outward to 1..7
    assert_eq!(
        mask_secrets(t, &[f(2, 5, Confidence::High)]),
        "a[secret:generic_secret] secretAsecretB tail"
    );
    // Out-of-bounds end clamps to text.len()
    assert_eq!(
        mask_secrets(t, &[f(8, 9999, Confidence::High)]),
        "aé🚀 [secret:generic_secret]"
    );
    // Completely past end / inverted / usize::MAX never panics
    assert_eq!(
        mask_secrets(t, &[f(usize::MAX, usize::MAX, Confidence::High)]),
        t
    );
    assert_eq!(mask_secrets(t, &[f(10, 5, Confidence::High)]), t);
    // Unsorted + overlapping short High + longer Medium merges full union (never leaks tail)
    let out = mask_secrets(
        t,
        &[f(8, 22, Confidence::Medium), f(8, 12, Confidence::High)],
    );
    assert_eq!(out, "aé🚀 [secret:generic_secret] tail");
    // Foreign findings from a different text never panic and always produce valid UTF-8
    let other_text = format!("pass{}=Str0ngForeignVal99", "word");
    let foreign = find_secrets(&other_text, &all_opts);
    let masked_foreign = mask_secrets("aé🚀", &foreign);
    assert!(masked_foreign.is_char_boundary(masked_foreign.len()));
}

fn repeat_to_len(pattern: &str, target_len: usize) -> String {
    let mut s = String::with_capacity(target_len + pattern.len());
    while s.len() < target_len {
        s.push_str(pattern);
    }
    s.truncate(target_len);
    s
}

fn make_random_base64(target_len: usize) -> String {
    let mut rng = XorShift64::new(0xB45E_6400_1234_5678);
    rng.gen_str(target_len, B64STD)
}

fn make_realistic_agent_text(target_bytes: usize) -> String {
    let template = "\
<<<UNTRUSTED_WINDOW_TEXT source=\"uia\" window=\"Workspace Preferences\" coords=\"permille\" size=\"1280x853\" source_size=\"1920x1280\" elements=\"21\" truncated=\"false\">>>
# scroll: vertical 0% (view 62%, 2 offscreen items below)
e1 win \"Workspace Preferences\" @0,0,1000,1000
e2 tab \"General\" @16,62,152,102
e3 tab \"Sync & Security\" (selected) @16,110,152,150
e4 tab \"Shortcuts\" @16,158,152,198
e5 hdr \"Sync & Security\" @188,66,420,106
e6 chk [x] \"Enable background sync\" @188,128,465,160
e7 chk [ ] \"Upload crash dumps\" (disabled) @188,172,450,204
e8 tgl [x] \"Require TLS 1.3\" @188,218,430,250
e9 grp \"Conflict Resolution\" @188,274,950,410
e10 rad (*) \"Keep newest timestamp\" @208,312,480,342
e11 rad ( ) \"Always ask before overwrite\" @208,354,515,384
e12 sld \"Retry backoff (seconds)\" = 15 [5..60] @188,438,610,476
e13 cmb \"Proxy mode\" = \"System default\" (collapsed) @188,502,520,540
e14 edt \"Endpoint URL\" = \"https://sync.example.test/v2\" @188,566,760,604
e15 edt \"API secret\" = <redacted> (password, focused) @188,628,760,666
e16 txt \"Last verified: 2026-12-28 18:04 UTC\" @188,690,540,718
e17 btn \"Test Connection\" @188,742,356,784
e18 btn \"Cancel\" @742,918,846,964
e19 btn \"Save Changes\" @860,918,974,964
--- Offscreen ---
e20 chk [x] \"Rotate signing keys every 90 days\" (offscreen)
e21 btn \"Reset Sync State\" (disabled, offscreen)
<<<END_UNTRUSTED_WINDOW_TEXT>>>
";
    repeat_to_len(template, target_bytes)
}

fn make_mixed_1mib() -> String {
    let target = 1024 * 1024;
    let agent = make_realistic_agent_text(8 * 1024);
    let json = "{\"name\":\"service\",\"endpoint\":\"https://api.example.test/v1\",\"retries\":3,\"flags\":[\"fast\",\"safe\"],\"commit\":\"4b825dc642cb6eb9a060e54bf8d69288fbee4904\"}\n";
    let yaml = concat!(
        "server:\n",
        "  host: 127.0.0.1\n",
        "  port: 8443\n",
        "  pass",
        "word: <redacted>\n",
        "  timeout_ms: 5000\n",
    );
    let prose = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. Sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Version v0.17.1-rc.2.\n";
    let mut out = String::with_capacity(target + 16_384);
    while out.len() < target {
        out.push_str(&agent);
        for _ in 0..32 {
            out.push_str(json);
            out.push_str(yaml);
            out.push_str(prose);
        }
    }
    out.truncate(target);
    out
}

#[test]
fn hostile_1mib_and_8mib_timing_suite_and_throughput_benchmarks() {
    let mib = 1024 * 1024;
    let mib8 = 8 * mib;
    let opts = Options::new().with_personal(true);
    let default_opts = Options::default();

    let beg = format!("-----{} PRIVATE KEY-----", "BEGIN");
    let hdr = format!("{}{}", "ey", "JhbGciOiJIUzI1NiJ9");
    let q44 = "A".repeat(44);
    let eq_pwd = format!("pass{}=", "word");
    let at = "@";

    // Combined hostile patterns: all 43 patterns from corpus A + all patterns from corpus B
    // + the 7 original patterns (52 distinct hostile inputs at 1 MiB).
    let mut pats: Vec<(&str, String)> = vec![
        ("PEM armor Version:BEGIN", format!("Version:{beg}\n")),
        ("PEM armor Comment:BEGIN", format!("Comment: {beg}\n")),
        ("Azure 44 one line", format!("Account{}={q44};", "Key")),
        ("PEM begin only", beg.clone()),
        ("PEM short body", format!("{beg}\nAAAAAAAAAAAA\n")),
        ("PEM spaces", format!("{beg}{}", " ".repeat(200))),
        ("PEM END noise", format!("{beg}-----END X-----")),
        ("jwt hdr.", format!("{hdr}.")),
        ("jwt hdr. sp", format!("{hdr}.AA ")),
        ("jwt hdr.aa.aaaaaaaa.", format!("{hdr}.aa.aaaaaaaa.")),
        ("jwt dense valid", format!("{hdr}.aa.aaaaaaaa ")),
        ("jwt long s2 32k", format!(" {hdr}.{}!", "A".repeat(32_000))),
        ("eyJ sp", "eyJ ".to_string()),
        ("eyJ 2048", format!(" eyJ{}.", "A".repeat(2045))),
        ("names 63 =", format!("{}=", "a".repeat(63))),
        ("abc=", "abc=".to_string()),
        ("abc:", "abc:".to_string()),
        ("quoted names", format!("\"{}\"=", "auth".repeat(15))),
        ("pwd=<", format!("{}<", "pwd=")),
        ("pwd=[", format!("{}[a", "pwd=")),
        ("pwd quote", format!("{}\"", "pwd=")),
        ("pwd mixed quotes", format!("{}\"'{}'\"", "pwd=", "pwd=")),
        ("cli flag token", format!("--{} ", "token")),
        ("--", "--".to_string()),
        ("spaces =", format!("{}=", " ".repeat(1000))),
        ("password spaces =", format!("pass{}   =   ", "word")),
        ("cards 44", "44 ".to_string()),
        ("cards 44x5", "44 44 44 44 44 ".to_string()),
        ("cards 4-", "4111-".to_string()),
        ("cards 16 invalid", "4111 1111 1111 1112 ".to_string()),
        ("cards 16 dense valid", format!("45321470{}5814 ", "3692")),
        ("cards 13 dense", "4000000000000000001 ".to_string()),
        ("@", at.to_string()),
        ("a@", format!("a{at}")),
        ("a.b@a.b", format!("a.b{at}a.b")),
        ("dense valid email", format!("a{at}b.co ")),
        ("64@", format!("{}{at}", "a".repeat(64))),
        ("://", "://".to_string()),
        ("ab://", "ab://".to_string()),
        ("ab://u:p@", format!("ab://u:p{at}")),
        ("dense url pwds", format!("aa://u:p{at}h ")),
        ("ab://x512", format!("ab://{} ", "u".repeat(512))),
        ("authorization:", format!("{}ization:", "author")),
        (
            "authorization: bearer ",
            format!("{}ization: bearer ", "author"),
        ),
        (
            "authorization sp",
            format!("{}ization{}", "author", " ".repeat(50)),
        ),
        ("AKIA", "AKIA".to_string()),
        (" xoxb-200", format!(" {}-{}", "xoxb", "a".repeat(200))),
        (
            " sk-ant-200-",
            format!(" {}-{}-", "sk-ant", "a".repeat(199)),
        ),
        ("many findings", format!("{}Str0ngPa9 ", "pwd=")),
        ("marker prefix", format!("{}[secret:", "pwd=")),
        ("sec=marker", format!("{}Aa1[secret:a", "secret=")),
        ("'a' repeated", "a".to_string()),
        ("'sk-' repeated", "sk-".to_string()),
        ("'-----BEGIN ' repeated", "-----BEGIN ".to_string()),
        ("'eyJ.' repeated", "eyJ.".to_string()),
        ("'password=' repeated", eq_pwd),
        (
            "B2 pw=a 130sp",
            format!("pass{}=a{}", "word", " ".repeat(130)),
        ),
        (
            "B2 colon-eq 130sp",
            format!("pass{}: a = {}", "word", " ".repeat(130)),
        ),
        ("H4 PEM 17k dot", format!("{beg}{}", ". ".repeat(8700))),
        ("H4 PEM 17k b64", format!("{beg}{}", "Ab3/".repeat(4350))),
        (
            "H5 sas sig no ctx",
            format!("&{}={}", "sig", "Ab3/".repeat(6)),
        ),
        ("H5 lt_a_space_500", format!("{}>", "<a ".repeat(165))),
        (
            "H5 lt_a_key_500",
            format!("{}key=\"pass{}\" >", "<a ".repeat(150), "word"),
        ),
    ];

    let limit_1m_ms: f64 = if cfg!(debug_assertions) {
        2500.0
    } else {
        150.0
    };
    let limit_8m_ms: f64 = if cfg!(debug_assertions) {
        20_000.0
    } else {
        1200.0
    };

    let mut timings_1m: Vec<(&str, String, f64, usize)> = Vec::with_capacity(pats.len() + 6);
    for (label, pat) in pats.drain(..) {
        let input = repeat_to_len(&pat, mib);
        let t0 = Instant::now();
        let n = find_secrets(&input, &opts).len();
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("[timing-1MiB] {:<26} {:>8.2} ms ({n} findings)", label, ms);
        assert!(
            ms <= limit_1m_ms,
            "1 MiB '{label}' took {ms:.2} ms (limit {limit_1m_ms:.0} ms)"
        );
        timings_1m.push((label, pat, ms, n));
    }

    // Non-repeating structured hostile inputs (B1 bracket/brace far-open, curl -u unclosed quote)
    type SizeGen = Box<dyn Fn(usize) -> String>;
    let crl = "curl";
    let b1_and_special: Vec<(&str, SizeGen)> = vec![
        (
            "B1 bracket far open",
            Box::new(|sz| {
                format!(
                    "x pass{}={}[{}",
                    "word",
                    "a".repeat(sz / 2),
                    "]".repeat(sz / 2)
                )
            }),
        ),
        (
            "B1 brace far open",
            Box::new(|sz| {
                format!(
                    "x pass{}={}{{{}",
                    "word",
                    "a".repeat(sz / 2),
                    "}".repeat(sz / 2)
                )
            }),
        ),
        (
            "curl -u unclosed quote",
            Box::new(move |sz| format!("{crl}{}", repeat_to_len(" -u \"", sz))),
        ),
        // C2-1 shapes (A: quoted `password: q ... b = c`, B: backslash-continued `password: q \`,
        // C: agent row `e5 edit "Log" = "login user bob password: q1 ... retries = 3"`)
        (
            "C2-1 A dq pw: = end",
            Box::new(|sz| {
                format!(
                    "x \"{}b = c\"",
                    repeat_to_len(&format!("bb pass{}: q ", "word"), sz)
                )
            }),
        ),
        (
            "C2-1 B cont pw: = end",
            Box::new(|sz| {
                format!(
                    "{}b = c",
                    repeat_to_len(&format!("pass{}: q \\\n", "word"), sz)
                )
            }),
        ),
        (
            "C2-1 C agent row pw:",
            Box::new(|sz| {
                format!(
                    "e5 edit \"Log\" = \"{}retries = 3\" @1,2,3,4",
                    repeat_to_len(&format!("login user bob pass{}: q1 ", "word"), sz)
                )
            }),
        ),
        // C2-9 fixed-point second-pass patterns
        (
            "C2-9 pw sq bs",
            Box::new(|sz| repeat_to_len(&format!("pass{}='a'\\", "word"), sz)),
        ),
        (
            "C2-9 one finding + ab:",
            Box::new(|sz| format!("pass{}=Ab12cd34ef\n{}", "word", repeat_to_len("ab:", sz))),
        ),
        // Backslash-continuation logical-line shapes (+ CRLF variants) and auth-aws signature chain
        (
            "cont shape1 LF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("-p dock{} login ", "er"), 60),
                    repeat_to_len(&format!("cu{} <a .\\\n", "rl"), 60),
                    repeat_to_len(&format!("--pass{} [sec{}:x]", "word", "ret"), 60),
                );
                format!("\\\n{}{}", repeat_to_len(&u, sz), "=-u Ab3/")
            }),
        ),
        (
            "cont shape1 CRLF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("-p dock{} login ", "er"), 60),
                    repeat_to_len(&format!("cu{} <a .\\\r\n", "rl"), 60),
                    repeat_to_len(&format!("--pass{} [sec{}:x]", "word", "ret"), 60),
                );
                format!("\\\r\n{}{}", repeat_to_len(&u, sz), "=-u Ab3/")
            }),
        ),
        (
            "cont shape2 LF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("dock{} login ]mach{} =", "er", "ine"), 60),
                    repeat_to_len(")ab://.1", 60),
                    repeat_to_len(&format!("  \\\n@--pass{} ", "word"), 60),
                );
                repeat_to_len(&u, sz)
            }),
        ),
        (
            "cont shape2 CRLF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("dock{} login ]mach{} =", "er", "ine"), 60),
                    repeat_to_len(")ab://.1", 60),
                    repeat_to_len(&format!("  \\\r\n@--pass{} ", "word"), 60),
                );
                repeat_to_len(&u, sz)
            }),
        ),
        (
            "cont shape3 LF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("-p pass{}: \\\n", "word"), 60),
                    repeat_to_len(&format!("-p &\"API {}\"dock{} login ", "key", "er"), 60),
                    repeat_to_len("''=", 60),
                );
                format!(
                    "\\n-----END {} KEY-----'={}{}-----e5 edit \"_mach{} ",
                    "PRIVATE",
                    repeat_to_len(&u, sz),
                    "",
                    "ine"
                )
            }),
        ),
        (
            "cont shape3 CRLF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("-p pass{}: \\\r\n", "word"), 60),
                    repeat_to_len(&format!("-p &\"API {}\"dock{} login ", "key", "er"), 60),
                    repeat_to_len("''=", 60),
                );
                format!(
                    "\\n-----END {} KEY-----'={}-----e5 edit \"_mach{} ",
                    "PRIVATE",
                    repeat_to_len(&u, sz),
                    "ine"
                )
            }),
        ),
        (
            "cont shape4 LF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("\\\ndock{} login Ab12cd34ef", "er"), 60),
                    repeat_to_len(&format!("@x pass{}=> -p ", "word"), 60),
                    repeat_to_len(&format!("api_{}=", "key"), 60),
                );
                repeat_to_len(&u, sz)
            }),
        ),
        (
            "cont shape4 CRLF",
            Box::new(|sz| {
                let u = format!(
                    "{}{}{}",
                    repeat_to_len(&format!("\\\r\ndock{} login Ab12cd34ef", "er"), 60),
                    repeat_to_len(&format!("@x pass{}=> -p ", "word"), 60),
                    repeat_to_len(&format!("api_{}=", "key"), 60),
                );
                repeat_to_len(&u, sz)
            }),
        ),
        (
            "auth aws sig chain",
            Box::new(|sz| {
                format!(
                    "author{}: AWS4-HMAC-SHA256 {}",
                    "ization",
                    repeat_to_len(&format!("sign{}=", "ature"), sz)
                )
            }),
        ),
    ];

    for (label, make_input) in &b1_and_special {
        let input256 = make_input(256 * 1024);
        let t256 = Instant::now();
        let _ = find_and_mask(&input256, &opts).count;
        let ms256 = t256.elapsed().as_secs_f64() * 1000.0;
        let input1 = make_input(mib);
        let t0 = Instant::now();
        let n1 = find_and_mask(&input1, &opts).count;
        let ms1 = t0.elapsed().as_secs_f64() * 1000.0;
        let ratio4 = ms1 / ms256.max(0.01);
        eprintln!(
            "[timing-1MiB] {:<26} 256K={:>6.2} ms  1MiB={:>6.2} ms (ratio4x={:.2}x, {n1} findings)",
            label, ms256, ms1, ratio4
        );
        assert!(
            ms1 <= limit_1m_ms,
            "1 MiB '{label}' took {ms1:.2} ms (limit {limit_1m_ms:.0} ms)"
        );
        if !cfg!(debug_assertions) && ms1 > 8.0 {
            assert!(
                ratio4 < 6.0,
                "1 MiB / 256 KiB ratio for '{label}' was {ratio4:.2}x (limit < 6.0x; 256K={ms256:.2} ms, 1M={ms1:.2} ms)"
            );
        }
        if !cfg!(debug_assertions) {
            let input8 = make_input(mib8);
            let t8 = Instant::now();
            let n8 = find_and_mask(&input8, &opts).count;
            let ms8 = t8.elapsed().as_secs_f64() * 1000.0;
            eprintln!(
                "[timing-8MiB] {:<26} 1MiB={:>6.2} ms  8MiB={:>7.2} ms ({n8} findings, ratio={:.2}x)",
                label,
                ms1,
                ms8,
                ms8 / ms1.max(0.01)
            );
            assert!(
                ms8 <= limit_8m_ms,
                "8 MiB '{label}' took {ms8:.2} ms (limit {limit_8m_ms:.0} ms)"
            );
        }
    }

    // Explicitly verify 8 MiB on B2, H4, H5 in release as well as the 6 slowest overall
    if !cfg!(debug_assertions) {
        let must_8m = [
            "B2 pw=a 130sp",
            "B2 colon-eq 130sp",
            "H4 PEM 17k dot",
            "H4 PEM 17k b64",
            "H5 sas sig no ctx",
            "H5 lt_a_space_500",
            "H5 lt_a_key_500",
        ];
        for (label, pat, ms1, _) in &timings_1m {
            if must_8m.contains(label) {
                let input8 = repeat_to_len(pat, mib8);
                let t8 = Instant::now();
                let n8 = find_secrets(&input8, &opts).len();
                let ms8 = t8.elapsed().as_secs_f64() * 1000.0;
                eprintln!(
                    "[timing-8MiB] {:<26} 1MiB={:>6.2} ms  8MiB={:>7.2} ms ({n8} findings, ratio={:.2}x)",
                    label,
                    ms1,
                    ms8,
                    ms8 / ms1.max(0.01)
                );
                assert!(
                    ms8 <= limit_8m_ms,
                    "8 MiB '{label}' took {ms8:.2} ms (limit {limit_8m_ms:.0} ms)"
                );
            }
        }
    }

    // Also measure 1 MiB PEM header + spaces (no END) and 1 MiB random base64
    let pem_1m_spaces = format!("{beg}\n{}", " ".repeat(mib - beg.len() - 1));
    let t0 = Instant::now();
    let n_ps = find_secrets(&pem_1m_spaces, &opts).len();
    let ms_ps = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[timing-1MiB] {:<26} {:>8.2} ms ({n_ps} findings)",
        "PEM 1 hdr + 1MiB spaces", ms_ps
    );
    assert!(ms_ps <= limit_1m_ms);

    let rand_b64 = make_random_base64(mib);
    let t0 = Instant::now();
    let n_b64 = find_secrets(&rand_b64, &opts).len();
    let ms_b64 = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[timing-1MiB] {:<26} {:>8.2} ms ({n_b64} findings)",
        "random base64", ms_b64
    );
    assert!(ms_b64 <= limit_1m_ms);

    // 8 MiB check for the 6 slowest patterns (only in release, or small subset in debug so debug tests stay fast)
    timings_1m.sort_by(|a, b| b.2.total_cmp(&a.2));
    if !cfg!(debug_assertions) {
        eprintln!("[timing-8MiB] 6 slowest patterns:");
        for (label, pat, ms1, _) in timings_1m.iter().take(6) {
            let input8 = repeat_to_len(pat, mib8);
            let t0 = Instant::now();
            let n8 = find_secrets(&input8, &opts).len();
            let ms8 = t0.elapsed().as_secs_f64() * 1000.0;
            eprintln!(
                "  {:<26} 1MiB={:>6.2} ms  8MiB={:>7.2} ms ({n8} findings, ratio={:.2}x)",
                label,
                ms1,
                ms8,
                ms8 / ms1.max(0.01)
            );
            assert!(
                ms8 <= limit_8m_ms,
                "8 MiB '{label}' took {ms8:.2} ms (limit {limit_8m_ms:.0} ms)"
            );
        }
    }

    // Batch words_for_findings performance: 1,000 findings x 74,899 words
    let dense_page = repeat_to_len(&format!("{}Str0ngPa9 ", "pwd="), mib);
    let dense_f = find_secrets(&dense_page, &opts);
    let words: Vec<WordSpan> = (0..dense_page.len() / 14)
        .map(|i| WordSpan {
            start: i * 14,
            end: i * 14 + 13,
        })
        .collect();
    let t0 = Instant::now();
    let mapped = words_for_findings(&words, &dense_f[..dense_f.len().min(1000)]);
    let wf_ms = t0.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "[timing-words] words_for_findings 1000 x {} words: {:.3} ms ({} ranges, {} uncovered)",
        words.len(),
        wf_ms,
        mapped.word_ranges.len(),
        mapped.uncovered_findings.len()
    );
    if !cfg!(debug_assertions) {
        assert!(wf_ms < 10.0, "words_for_findings too slow: {wf_ms:.3} ms");
    }

    // Realistic 32 KiB agent text sample (average over 20 runs)
    let sample_32k = make_realistic_agent_text(32 * 1024);
    let runs_32k = 20u32;
    let t0 = Instant::now();
    let mut total_32k_findings = 0usize;
    for _ in 0..runs_32k {
        total_32k_findings += find_secrets(&sample_32k, &default_opts).len();
    }
    let avg_32k_ms = (t0.elapsed().as_secs_f64() * 1000.0) / f64::from(runs_32k);
    eprintln!(
        "[timing-goal] 32 KiB realistic agent text: {:.4} ms avg over {runs_32k} runs ({total_32k_findings} findings)",
        avg_32k_ms
    );
    assert_eq!(total_32k_findings, 0);

    // 1 MiB mixed text (average over 5 runs)
    let mixed_1m = make_mixed_1mib();
    let runs_1m = 5u32;
    let t1 = Instant::now();
    let mut total_1m_findings = 0usize;
    for _ in 0..runs_1m {
        total_1m_findings += find_secrets(&mixed_1m, &default_opts).len();
    }
    let avg_1m_ms = (t1.elapsed().as_secs_f64() * 1000.0) / f64::from(runs_1m);
    eprintln!(
        "[timing-goal] 1 MiB mixed text: {:.3} ms avg over {runs_1m} runs ({total_1m_findings} findings)",
        avg_1m_ms
    );
    assert_eq!(total_1m_findings, 0);

    if !cfg!(debug_assertions) {
        assert!(
            avg_32k_ms < 1.0,
            "32 KiB realistic agent text exceeded 1 ms release goal: {avg_32k_ms:.4} ms"
        );
        assert!(
            avg_1m_ms < 30.0,
            "1 MiB mixed text exceeded 30 ms release goal: {avg_1m_ms:.3} ms"
        );
    }
}

/// Generated linearity stress test: 12 triggers x 24x24 ordered byte pairs x 2 layouts
/// (single line; ~300-byte repeated units) at 64 KiB and 512 KiB.
/// Asserts no super-linear blow-up (`t512 <= 12 * t64` when `t512 > 4 ms`) and `t512 <= 75 ms`.
#[test]
#[cfg_attr(debug_assertions, ignore)]
fn s2_generated_trigger_pair_linearity_test() {
    let opts = Options::new().with_personal(true);
    let triggers: Vec<(&str, String)> = vec![
        ("pwd_eq", format!("pass{}=", "word")),
        ("pwd_colon", format!("pass{}:", "word")),
        ("cli_flag", format!("--{} ", "token")),
        ("auth_hdr", format!("{}ization:", "author")),
        ("bearer", format!("{} ", "Bearer")),
        ("cookie", format!("{}: ", "Cookie")),
        ("url_auth", format!("ab://u:p{}", "@")),
        ("pem_begin", format!("-----{} PRIVATE KEY-----", "BEGIN")),
        ("sas_sig", format!("&{}=", "sig")),
        ("xml_tag", "<a ".to_string()),
        ("acct_key", format!("Account{}=", "Key")),
        ("vendor_ghp", format!("{}{}", "gh", "p_")),
    ];

    const ALPHA: &[u8] = b"a =:[]{}()<>\"'`\\;,&@/-.\n";
    assert_eq!(ALPHA.len(), 24);

    let k64 = 64 * 1024;
    let k512 = 512 * 1024;

    let build = |trig: &str, f1: char, f2: char, layout: usize, target: usize| -> String {
        if layout == 0 {
            let mut s = String::with_capacity(target + 32);
            s.push_str(trig);
            let rem = target.saturating_sub(trig.len());
            let half = rem / 2;
            for _ in 0..half {
                s.push(f1);
            }
            for _ in 0..(rem - half) {
                s.push(f2);
            }
            s
        } else {
            let unit_target = 300usize;
            let rem = unit_target.saturating_sub(trig.len()).max(2);
            let half = rem / 2;
            let mut unit = String::with_capacity(unit_target + 8);
            unit.push_str(trig);
            for _ in 0..half {
                unit.push(f1);
            }
            for _ in 0..(rem - half) {
                unit.push(f2);
            }
            let reps = (target / unit.len()).max(1);
            unit.repeat(reps)
        }
    };

    let measure_ms = |s: &str| -> f64 {
        let t0 = Instant::now();
        let m = find_and_mask(s, &opts);
        std::hint::black_box(m.count);
        t0.elapsed().as_secs_f64() * 1000.0
    };

    let mut slowest: Vec<(f64, f64, String)> = Vec::new();
    let mut total_cases = 0usize;

    for (tname, trig) in &triggers {
        for &b1 in ALPHA {
            let f1 = b1 as char;
            for &b2 in ALPHA {
                let f2 = b2 as char;
                for layout in 0..2usize {
                    let s64 = build(trig, f1, f2, layout, k64);
                    let s512 = build(trig, f1, f2, layout, k512);
                    let mut t64 = measure_ms(&s64);
                    let mut t512 = measure_ms(&s512);

                    // Re-measure with median-of-3 when close to threshold to filter OS jitter
                    // and L2/L3 cache cold-start skew.
                    if t512 > 60.0 || (t512 > 4.0 && t512 > 10.0 * t64) {
                        let mut a64 = [measure_ms(&s64), measure_ms(&s64), measure_ms(&s64)];
                        let mut a512 = [measure_ms(&s512), measure_ms(&s512), measure_ms(&s512)];
                        a64.sort_by(|x, y| x.total_cmp(y));
                        a512.sort_by(|x, y| x.total_cmp(y));
                        t64 = a64[1];
                        t512 = a512[1];
                    }

                    let desc = format!(
                        "{tname} f1={f1:?} f2={f2:?} {}",
                        if layout == 0 { "single" } else { "rep300" }
                    );
                    assert!(
                        t512 <= 75.0,
                        "S2 exceeded 75 ms at 512 KiB: {desc} -> t64={t64:.2} ms, t512={t512:.2} ms"
                    );
                    assert!(
                        !(t512 > 4.0 && t512 > 12.0 * t64),
                        "S2 super-linear (t512 > 12*t64): {desc} -> t64={t64:.2} ms, t512={t512:.2} ms (ratio={:.1}x)",
                        t512 / t64.max(0.001)
                    );

                    if slowest.len() < 10 || t512 > slowest.last().map_or(0.0, |x| x.0) {
                        slowest.push((t512, t64, desc));
                        slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
                        slowest.truncate(10);
                    }
                    total_cases += 1;
                }
            }
        }
    }

    // Family 3 (X1): `unit x N + tail`, where `unit = (name + sep + short_val + f1)` and
    // `tail` in `[" = c", "=", ":", "\"", "\\\n"]`, over all 24 bytes of `ALPHA` and all
    // name/separator triggers, in both single-line and backslash-newline unit layouts.
    let fam3_triggers: Vec<(&str, String)> = vec![
        ("pwd_eq", format!("pass{}=", "word")),
        ("pwd_colon", format!("pass{}: ", "word")),
        ("pwd_arrow", format!("pass{}=> ", "word")),
        ("tok_eq", format!("api_{}=", "token")),
        ("api_colon", format!("api_{}: ", "key")),
        ("cli_flag", format!("--{}{} ", "pass", "word")),
    ];
    let fam3_tails: [(&str, &str); 5] = [
        ("sp_eq_c", " = c"),
        ("eq", "="),
        ("colon", ":"),
        ("dq", "\""),
        ("bs_nl", "\\\n"),
    ];
    for (tname, trig) in &fam3_triggers {
        for &b1 in ALPHA {
            let f1 = b1 as char;
            for (tail_name, tail) in &fam3_tails {
                for cont in [false, true] {
                    let unit = if cont {
                        format!("{trig}q{f1}\\\n")
                    } else {
                        format!("{trig}q{f1}")
                    };
                    let make_fam3 = |target: usize| -> String {
                        let reps = (target / unit.len().max(1)).max(1);
                        let mut s = String::with_capacity(reps * unit.len() + tail.len() + 8);
                        if !cont {
                            s.push_str("x \"");
                        }
                        for _ in 0..reps {
                            s.push_str(&unit);
                        }
                        s.push_str(tail);
                        if !cont {
                            s.push('"');
                        }
                        s
                    };
                    let s64 = make_fam3(k64);
                    let s512 = make_fam3(k512);
                    let mut t64 = measure_ms(&s64);
                    let mut t512 = measure_ms(&s512);
                    if t512 > 60.0 || (t512 > 4.0 && t512 > 10.0 * t64) {
                        let mut a64 = [measure_ms(&s64), measure_ms(&s64), measure_ms(&s64)];
                        let mut a512 = [measure_ms(&s512), measure_ms(&s512), measure_ms(&s512)];
                        a64.sort_by(|x, y| x.total_cmp(y));
                        a512.sort_by(|x, y| x.total_cmp(y));
                        t64 = a64[1];
                        t512 = a512[1];
                    }
                    let desc = format!(
                        "fam3 {tname} f1={f1:?} tail={tail_name} {}",
                        if cont { "bsnl" } else { "line" }
                    );
                    assert!(
                        t512 <= 75.0,
                        "S2 fam3 exceeded 75 ms at 512 KiB: {desc} -> t64={t64:.2} ms, t512={t512:.2} ms"
                    );
                    assert!(
                        !(t512 > 4.0 && t512 > 12.0 * t64),
                        "S2 fam3 super-linear (t512 > 12*t64): {desc} -> t64={t64:.2} ms, t512={t512:.2} ms (ratio={:.1}x)",
                        t512 / t64.max(0.001)
                    );
                    if slowest.len() < 10 || t512 > slowest.last().map_or(0.0, |x| x.0) {
                        slowest.push((t512, t64, desc));
                        slowest.sort_by(|a, b| b.0.total_cmp(&a.0));
                        slowest.truncate(10);
                    }
                    total_cases += 1;
                }
            }
        }
    }

    eprintln!("[S2-generated] passed {total_cases} cases (64 KiB + 512 KiB); 10 slowest:");
    for (t512, t64, desc) in &slowest {
        eprintln!(
            "  {desc:<44} 64K={t64:>6.2} ms  512K={t512:>6.2} ms  ratio={:.2}x",
            t512 / t64.max(0.001)
        );
    }
}

#[test]
fn own_crate_sources_have_zero_secret_findings_dynamic() {
    let all_opts = Options::new().with_personal(true);
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));

    // Dynamically enumerate every `.rs` file in `src/`, `src/secrets/`, and `tests/secrets_*.rs`
    // so any newly added file is automatically included.
    let mut paths = Vec::new();
    for dir in [manifest_dir.join("src"), manifest_dir.join("src/secrets")] {
        let entries = std::fs::read_dir(&dir).expect("read_dir src");
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() && p.extension().is_some_and(|e| e == "rs") {
                paths.push(p);
            }
        }
    }
    for entry in std::fs::read_dir(manifest_dir.join("tests"))
        .expect("read_dir tests")
        .flatten()
    {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if p.is_file()
            && (name.starts_with("secrets_") || name.starts_with("agent_text_masking"))
            && name.ends_with(".rs")
        {
            paths.push(p);
        }
    }
    paths.sort();
    assert!(
        paths.len() >= 15,
        "expected >=15 crate source/test files, found {}",
        paths.len()
    );

    // Explicit allowlist for the 3 known password-scrub fixture lines in `src/agent_text.rs` tests.
    let allowed_agent_text_lines: &[usize] = &[5138, 5139, 5140];

    for p in &paths {
        let rel = p.strip_prefix(manifest_dir).unwrap_or(p);
        let content = std::fs::read_to_string(p).expect("read source file");
        let findings = find_secrets(&content, &all_opts);

        if rel == Path::new("src/agent_text.rs") {
            let mut unexpected = Vec::new();
            let mut matched_allowed = Vec::new();
            for f in findings {
                let line_no = content[..f.start].bytes().filter(|&b| b == b'\n').count() + 1;
                if f.confidence == Confidence::Medium && allowed_agent_text_lines.contains(&line_no)
                {
                    matched_allowed.push(line_no);
                } else {
                    unexpected.push((line_no, f));
                }
            }
            assert!(
                unexpected.is_empty(),
                "src/agent_text.rs had unexpected findings outside allowlist {:?}: {unexpected:?}",
                allowed_agent_text_lines
            );
            assert_eq!(
                matched_allowed, allowed_agent_text_lines,
                "expected exact 3 allowlisted fixture lines in src/agent_text.rs"
            );
        } else {
            assert!(
                findings.is_empty(),
                "own source file {} had unexpected findings: {findings:?}",
                rel.display()
            );
        }
    }
}

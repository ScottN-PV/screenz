//! Pure URL builders for the Settings > Help links ("Open help page" and "Report a bug").
//!
//! Only the Screenz package version and a short, sanitized Windows/display summary may ever be
//! placed into the bug report URL. No user name, machine name, paths, window titles, capture data,
//! settings, log lines, locale, or hardware identifiers are accepted or emitted.

/// Exact help page URL opened by "Open help page" in Settings > Help.
pub const HELP_PAGE_URL: &str = "https://github.com/ScottN-PV/screenz/blob/main/SUPPORT.md";

/// Fixed HTTPS base URL for the GitHub bug report form.
pub const BUG_REPORT_BASE_URL: &str =
    "https://github.com/ScottN-PV/screenz/issues/new?template=bug_report.yml";

/// Form field identifier in `.github/ISSUE_TEMPLATE/bug_report.yml` for the Screenz version.
pub const BUG_REPORT_FIELD_VERSION: &str = "version";

/// Form field identifier in `.github/ISSUE_TEMPLATE/bug_report.yml` for the OS/display summary.
pub const BUG_REPORT_FIELD_OS: &str = "os";

/// Maximum number of Unicode scalar values kept from the `os` summary before percent-encoding.
pub const MAX_OS_CHARS: usize = 200;

const MAX_VERSION_CHARS: usize = 64;

/// Physical pixel resolution and DPI scaling percentage for one display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplaySpec {
    pub width: u32,
    pub height: u32,
    pub scale_percent: u32,
}

/// Strict RFC 3986 unreserved percent-encoding: encodes every byte except
/// `A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`.
pub fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn sanitize_and_cut(input: &str, max_chars: usize) -> String {
    let cleaned: String = input.chars().filter(|c| !c.is_control()).collect();
    cleaned.trim().chars().take(max_chars).collect()
}

fn valid_display_version(input: &str) -> Option<&str> {
    let s = input.trim();
    if (1..=16).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        Some(s)
    } else {
        None
    }
}

fn parse_build_number(input: &str) -> Option<u32> {
    let s = input.trim();
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse::<u32>().ok()
    } else {
        None
    }
}

/// Formats a single-line Windows version and display summary suitable for the `os` field.
///
/// No raw registry text is emitted: the OS name is derived strictly from the numeric build
/// (`"Windows 11"` for build >= 22000, `"Windows 10"` for build >= 10240, otherwise `"Windows"`),
/// `display_version` is kept only when it is 1–16 characters of `[A-Za-z0-9._-]`, and the build
/// suffix is emitted only when `current_build` parses as a base-10 integer. Returns `None` when
/// neither Windows version data nor display data is available.
pub fn format_os_summary(
    _product_name: Option<&str>,
    display_version: Option<&str>,
    current_build: Option<&str>,
    ubr: Option<u32>,
    displays: &[DisplaySpec],
) -> Option<String> {
    let build_num = current_build.and_then(parse_build_number);
    let disp_ver = display_version.and_then(valid_display_version);

    let mut os_part = String::new();
    if build_num.is_some() || disp_ver.is_some() {
        let name = match build_num {
            Some(n) if n >= 22000 => "Windows 11",
            Some(n) if n >= 10240 => "Windows 10",
            _ => "Windows",
        };
        os_part.push_str(name);
        if let Some(dv) = disp_ver {
            os_part.push(' ');
            os_part.push_str(dv);
        }
        if let Some(n) = build_num {
            os_part.push_str(&format!(" (build {n}"));
            if let Some(u) = ubr {
                os_part.push_str(&format!(".{u}"));
            }
            os_part.push(')');
        }
    }

    let valid_displays: Vec<&DisplaySpec> = displays
        .iter()
        .filter(|d| d.width > 0 && d.height > 0 && d.scale_percent > 0)
        .collect();

    let mut display_part = String::new();
    if !valid_displays.is_empty() {
        let noun = if valid_displays.len() == 1 {
            "display"
        } else {
            "displays"
        };
        display_part.push_str(&format!("{} {noun}: ", valid_displays.len()));
        for (i, d) in valid_displays.iter().enumerate() {
            if i > 0 {
                display_part.push_str(", ");
            }
            display_part.push_str(&format!("{}x{} at {}%", d.width, d.height, d.scale_percent));
        }
    }

    let combined = match (os_part.is_empty(), display_part.is_empty()) {
        (true, true) => return None,
        (false, true) => os_part,
        (true, false) => display_part,
        (false, false) => format!("{os_part}, {display_part}"),
    };
    let trimmed = sanitize_and_cut(&combined, MAX_OS_CHARS);
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Builds the GitHub bug report URL with `version` and optional `os` query parameters.
///
/// Control characters are stripped, `os` is cut to [`MAX_OS_CHARS`] characters on a UTF-8 char
/// boundary before encoding, and both parameter values are strictly percent-encoded. If `os` is
/// `None` or empty after sanitization, the `os` parameter is omitted.
pub fn build_bug_report_url(version: &str, os: Option<&str>) -> String {
    let ver = sanitize_and_cut(version, MAX_VERSION_CHARS);
    let mut url = format!(
        "{BUG_REPORT_BASE_URL}&{BUG_REPORT_FIELD_VERSION}={}",
        percent_encode(&ver)
    );
    if let Some(raw_os) = os {
        let clean_os = sanitize_and_cut(raw_os, MAX_OS_CHARS);
        if !clean_os.is_empty() {
            url.push('&');
            url.push_str(BUG_REPORT_FIELD_OS);
            url.push('=');
            url.push_str(&percent_encode(&clean_os));
        }
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_safe_bug_report_url(url: &str) {
        assert!(
            url.starts_with(BUG_REPORT_BASE_URL),
            "URL must start with fixed HTTPS base: {url}"
        );
        assert!(url.is_ascii(), "encoded URL must be pure ASCII: {url}");
        assert_eq!(
            url.matches('?').count(),
            1,
            "URL must not contain a second '?': {url}"
        );
        for forbidden in [' ', '"', '\'', '<', '>', '#', '\r', '\n', '\t', '\0'] {
            assert!(
                !url.contains(forbidden),
                "URL contains forbidden raw character {forbidden:?}: {url}"
            );
        }
        // Every '%' must be followed by two uppercase hex digits.
        let bytes = url.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                assert!(i + 2 < bytes.len(), "truncated percent escape in {url}");
                assert!(
                    bytes[i + 1].is_ascii_hexdigit() && bytes[i + 2].is_ascii_hexdigit(),
                    "invalid percent escape in {url}"
                );
                i += 3;
            } else {
                i += 1;
            }
        }
    }

    #[test]
    fn help_and_bug_report_urls_match_exact_specification() {
        assert_eq!(
            HELP_PAGE_URL,
            "https://github.com/ScottN-PV/screenz/blob/main/SUPPORT.md"
        );

        let os = format_os_summary(
            Some("Windows 10 Pro"),
            Some("24H2"),
            Some("26100"),
            Some(2605),
            &[
                DisplaySpec {
                    width: 2560,
                    height: 1440,
                    scale_percent: 125,
                },
                DisplaySpec {
                    width: 1920,
                    height: 1080,
                    scale_percent: 100,
                },
            ],
        )
        .unwrap();
        assert_eq!(
            os,
            "Windows 11 24H2 (build 26100.2605), 2 displays: 2560x1440 at 125%, 1920x1080 at 100%"
        );

        let url = build_bug_report_url("0.17.1", Some(&os));
        assert_safe_bug_report_url(&url);
        assert_eq!(
            url,
            "https://github.com/ScottN-PV/screenz/issues/new?template=bug_report.yml&version=0.17.1&os=Windows%2011%2024H2%20%28build%2026100.2605%29%2C%202%20displays%3A%202560x1440%20at%20125%25%2C%201920x1080%20at%20100%25"
        );

        // Fallback when system data cannot be read: version alone, no &os= parameter.
        let version_only = build_bug_report_url("0.17.1", None);
        assert_safe_bug_report_url(&version_only);
        assert_eq!(
            version_only,
            "https://github.com/ScottN-PV/screenz/issues/new?template=bug_report.yml&version=0.17.1"
        );
        assert!(!version_only.contains("&os="));

        // Empty or control-only os also falls back to version alone.
        assert_eq!(
            build_bug_report_url("0.17.1", Some("\0\r\n\t  ")),
            version_only
        );
    }

    #[test]
    fn hostile_inputs_are_strictly_encoded_bounded_and_sanitized() {
        let long_ascii = "A".repeat(10_000);
        let long_multibyte = "é日本語🚀".repeat(200);
        let hostile_cases = [
            ("0.17.1", "\"'<>#?&=% /\\"),
            (
                "0.17.1\0\r\n&evil=1",
                "Win\x0011\r\n#frag?q=1&body=injected",
            ),
            ("0.17.1", "https://evil.example/?x=1#y"),
            ("0.17.1", long_ascii.as_str()),
            ("0.17.1", long_multibyte.as_str()),
            ("1.0\"<>#?\r\n", "\x01\x02\x1f\x7f\u{0085}Windows 11 24H2"),
            ("0.17.1", "%20%2F%00%%"),
        ];

        for (ver, os) in hostile_cases {
            let url = build_bug_report_url(ver, Some(os));
            assert_safe_bug_report_url(&url);

            // Verify os parameter was cut to at most MAX_OS_CHARS scalar values before encoding.
            if let Some((_, encoded_os)) = url.split_once("&os=") {
                // Percent-encoding expands each UTF-8 byte by at most 3x and each char is at most 4 bytes.
                assert!(encoded_os.len() <= MAX_OS_CHARS * 4 * 3);
                // Decode percent-escapes back to UTF-8 and confirm char count <= MAX_OS_CHARS and no controls.
                let mut raw = Vec::new();
                let b = encoded_os.as_bytes();
                let mut i = 0;
                while i < b.len() {
                    if b[i] == b'%' {
                        let hi = (b[i + 1] as char).to_digit(16).unwrap() as u8;
                        let lo = (b[i + 2] as char).to_digit(16).unwrap() as u8;
                        raw.push((hi << 4) | lo);
                        i += 3;
                    } else {
                        raw.push(b[i]);
                        i += 1;
                    }
                }
                let decoded = String::from_utf8(raw).expect("valid UTF-8 cut on char boundary");
                assert!(
                    decoded.chars().count() <= MAX_OS_CHARS,
                    "decoded os exceeds {MAX_OS_CHARS} chars: {}",
                    decoded.chars().count()
                );
                assert!(
                    !decoded.chars().any(char::is_control),
                    "decoded os must have no control chars: {decoded:?}"
                );
            }
        }

        // Exact 200-char boundary check on multibyte text.
        let cut_url = build_bug_report_url("0.17.1", Some(&long_multibyte));
        let expected_200: String = long_multibyte.chars().take(MAX_OS_CHARS).collect();
        assert!(cut_url.ends_with(&format!("&os={}", percent_encode(&expected_200))));
    }

    #[test]
    fn format_os_summary_handles_windows_10_11_single_display_and_missing_fields() {
        assert_eq!(
            format_os_summary(
                Some("Windows 10 Home"),
                Some("22H2"),
                Some("19045"),
                Some(5000),
                &[DisplaySpec {
                    width: 1920,
                    height: 1080,
                    scale_percent: 100,
                }],
            )
            .as_deref(),
            Some("Windows 10 22H2 (build 19045.5000), 1 display: 1920x1080 at 100%")
        );
        assert_eq!(
            format_os_summary(Some("Windows 8.1 Pro"), None, Some("9600"), None, &[]).as_deref(),
            Some("Windows (build 9600)"),
            "builds below 10240 must emit generic 'Windows', never raw ProductName"
        );
        assert_eq!(
            format_os_summary(None, None, None, None, &[]),
            None,
            "missing OS and displays must return None"
        );

        // Hostile ProductName, DisplayVersion, and CurrentBuildNumber strings must never appear.
        let hostile_cases = [
            (
                Some("SECRET_PRODUCT_NAME"),
                Some("bad version with spaces"),
                Some("not_a_number"),
            ),
            (
                Some("Corp-Build-Box"),
                Some("12345678901234567"), // 17 chars > 16 limit
                Some("+26100"),            // leading '+' rejected
            ),
            (
                Some("OEM_LEAK"),
                Some("24H2/evil?x=1#y"),
                Some("26100;secret"),
            ),
            (Some("HOSTILE_NAME"), Some("é24H2"), Some("99999999999999")),
        ];
        for (prod, dv, build) in hostile_cases {
            let summary = format_os_summary(prod, dv, build, Some(99), &[]);
            assert_eq!(
                summary, None,
                "invalid registry values without displays must produce None, got {summary:?}"
            );
            let with_disp = format_os_summary(
                prod,
                dv,
                build,
                Some(99),
                &[DisplaySpec {
                    width: 1920,
                    height: 1080,
                    scale_percent: 100,
                }],
            )
            .unwrap();
            assert_eq!(with_disp, "1 display: 1920x1080 at 100%");
            let url = build_bug_report_url("0.17.1", Some(&with_disp));
            assert_safe_bug_report_url(&url);
            for raw in [prod, dv, build].into_iter().flatten() {
                assert!(
                    !url.contains(raw) && !url.contains(&percent_encode(raw)),
                    "hostile registry string {raw:?} leaked into URL: {url}"
                );
            }
        }

        // Valid 16-char DisplayVersion with [A-Za-z0-9._-] is accepted, while raw ProductName is ignored.
        let valid_16 = format_os_summary(
            Some("SECRET_EDITION_NAME"),
            Some("24H2_Rev-1.0"),
            Some("26100"),
            Some(2605),
            &[],
        )
        .unwrap();
        assert_eq!(valid_16, "Windows 11 24H2_Rev-1.0 (build 26100.2605)");
        assert!(!valid_16.contains("SECRET"));
    }

    #[test]
    fn bug_report_issue_template_contains_version_and_os_field_ids() {
        let template_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join(".github")
            .join("ISSUE_TEMPLATE")
            .join("bug_report.yml");
        let text = std::fs::read_to_string(&template_path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", template_path.display()));
        let ids: Vec<&str> = text
            .lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                trimmed
                    .strip_prefix("id:")
                    .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\''))
            })
            .collect();
        assert!(
            ids.contains(&BUG_REPORT_FIELD_VERSION),
            "bug_report.yml missing field id '{BUG_REPORT_FIELD_VERSION}': found {ids:?}"
        );
        assert!(
            ids.contains(&BUG_REPORT_FIELD_OS),
            "bug_report.yml missing field id '{BUG_REPORT_FIELD_OS}': found {ids:?}"
        );
    }
}

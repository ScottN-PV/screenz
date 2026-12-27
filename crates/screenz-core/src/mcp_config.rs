/// Maximum `config.txt` byte length accepted when reading `mcp_enabled` (256 KiB).
pub const MAX_MCP_CONFIG_BYTES: usize = 256 * 1024;

/// Parses `mcp_enabled` from `config.txt` text using the single shared rule used by both
/// the Screenz GUI and `screenz-cli mcp`.
///
/// Fails closed (`false`) if the text exceeds `MAX_MCP_CONFIG_BYTES`, is empty or whitespace-only,
/// contains any NUL byte, or has a final `mcp_enabled` entry whose value is anything other than
/// `"on"` (including a bare `mcp_enabled` line with no `=`).
pub fn parse_mcp_enabled(text: &str) -> bool {
    if text.len() > MAX_MCP_CONFIG_BYTES {
        return false;
    }
    let body = text.trim_start_matches('\u{feff}');
    if body.trim().is_empty() || text.contains('\0') {
        return false;
    }
    let mut enabled = false;
    for line in body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let (k, v) = line
            .split_once('=')
            .unwrap_or_else(|| (line.split_whitespace().next().unwrap_or(""), ""));
        if k.trim() == "mcp_enabled" {
            enabled = v.trim() == "on";
        }
    }
    enabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_test_mcp_enabled_parsing_rules() {
        let cases: &[(&str, &str, bool)] = &[
            ("simple on", "mcp_enabled=on\n", true),
            ("simple off", "mcp_enabled=off\n", false),
            ("missing key", "history=on\nedge=Top\n", false),
            ("empty", "", false),
            ("whitespace only", "   \r\n\t ", false),
            ("bom only", "\u{feff}  \r\n", false),
            ("bom + on", "\u{feff}mcp_enabled=on\n", true),
            ("crlf + spaces", "  mcp_enabled = on  \r\n", true),
            ("crlf + off", "mcp_enabled=off\r\n", false),
            ("case sensitive ON", "mcp_enabled=ON\n", false),
            ("boolean true rejected", "mcp_enabled=true\n", false),
            ("numeric 1 rejected", "mcp_enabled=1\n", false),
            ("commented on ignored", "# mcp_enabled=on\n", false),
            (
                "duplicate off then on",
                "mcp_enabled=off\nmcp_enabled=on\n",
                true,
            ),
            (
                "duplicate on then off",
                "mcp_enabled=on\nmcp_enabled=off\n",
                false,
            ),
            (
                "bare key after on resets to off",
                "mcp_enabled=on\nmcp_enabled\n",
                false,
            ),
            (
                "bare key with trailing tokens after on resets to off",
                "mcp_enabled=on\nmcp_enabled on\n",
                false,
            ),
            (
                "empty value after on resets to off",
                "mcp_enabled=on\nmcp_enabled=\n",
                false,
            ),
            (
                "on after bare key turns on",
                "mcp_enabled\nmcp_enabled=on\n",
                true,
            ),
            ("nul anywhere fails closed", "mcp_enabled=on\n\0", false),
            (
                "nul on earlier line fails closed",
                "\0\nmcp_enabled=on\n",
                false,
            ),
        ];

        for &(label, input, expected) in cases {
            assert_eq!(
                parse_mcp_enabled(input),
                expected,
                "case '{label}' failed for input {input:?}"
            );
        }

        // Exact cap passes; 1 byte over cap fails closed.
        let prefix = "mcp_enabled=on\n";
        let at_cap = format!(
            "{prefix}{}",
            "#".repeat(MAX_MCP_CONFIG_BYTES - prefix.len())
        );
        assert_eq!(at_cap.len(), MAX_MCP_CONFIG_BYTES);
        assert!(parse_mcp_enabled(&at_cap));

        let over_cap = format!("{at_cap}#");
        assert_eq!(over_cap.len(), MAX_MCP_CONFIG_BYTES + 1);
        assert!(!parse_mcp_enabled(&over_cap));
    }
}

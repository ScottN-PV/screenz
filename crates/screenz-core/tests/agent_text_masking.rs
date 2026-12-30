use screenz_core::agent_text::{
    CaptureGeometry, ControlType, DEFAULT_MAX_OUTPUT_BYTES, ENVELOPE_END, ENVELOPE_START_PREFIX,
    FormatCaps, FormattedText, MIN_OUTPUT_BYTES, TextSnapshot, TextSource, TruncationReason,
    UiNode, format_container_more_items_note, format_ocr_document, format_ocr_document_with_caps,
    format_snapshot, format_snapshot_with_caps,
};
use screenz_core::ocr::{OcrDocument, OcrWord};
use screenz_core::secrets::{Options as SecretOptions, SecretKind, find_secrets, mask_secrets};
use std::collections::BTreeMap;
use std::time::Instant;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }

    fn gen_from(&mut self, alphabet: &[u8], len: usize) -> String {
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            out.push(alphabet[self.range(alphabet.len())] as char);
        }
        out
    }

    fn gen_alnum(&mut self, len: usize) -> String {
        const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut s = self.gen_from(ALNUM, len);
        if len >= 3 {
            // Ensure at least one upper, one lower, one digit so synthetic values always satisfy shape rules.
            let bytes = unsafe_free_mix(&s);
            s = bytes;
        }
        s
    }
}

fn unsafe_free_mix(s: &str) -> String {
    let mut b = s.as_bytes().to_vec();
    if b.len() >= 3 {
        b[0] = b'K';
        b[1] = b'q';
        b[2] = b'7';
    }
    String::from_utf8(b).expect("ascii")
}

fn synth_ghp(rng: &mut Rng) -> String {
    const BASE62: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    format!("{}{}_{}", "g", "hp", rng.gen_from(BASE62, 36))
}

fn synth_akia(rng: &mut Rng) -> String {
    const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut body = rng.gen_from(B32, 16);
    if !body.bytes().any(|b| b.is_ascii_digit()) {
        body.replace_range(0..1, "7");
    }
    format!("{}{}{body}", "AK", "IA")
}

fn synth_stripe_live(rng: &mut Rng) -> String {
    const BASE62: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    format!("{}{}_{}", "sk_", "live", rng.gen_from(BASE62, 24))
}

fn synth_slack_bot(rng: &mut Rng) -> String {
    const DIG: &[u8] = b"0123456789";
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    format!(
        "{}{}-{}-{}-{}",
        "xo",
        "xb",
        rng.gen_from(DIG, 11),
        rng.gen_from(DIG, 12),
        rng.gen_from(ALNUM, 24)
    )
}

fn synth_openai_proj(rng: &mut Rng) -> String {
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
    format!("{}{}-{}", "sk-", "proj", rng.gen_from(ALNUM, 48))
}

fn synth_bearer(rng: &mut Rng) -> String {
    let tok = rng.gen_alnum(32);
    format!("{}{}: {}{} {tok}", "Author", "ization", "Bea", "rer")
}

fn synth_pem_lines(rng: &mut Rng, include_end: bool) -> (Vec<String>, Vec<String>) {
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let hdr = format!("-----BEGIN {} KEY-----", "PRIVATE");
    let ftr = format!("-----END {} KEY-----", "PRIVATE");
    let mut body = Vec::new();
    for _ in 0..3 {
        let mut line = rng.gen_from(B64, 64);
        line.replace_range(0..4, "M9+a");
        body.push(line);
    }
    let mut all = Vec::with_capacity(5);
    all.push(hdr);
    all.extend(body.iter().cloned());
    if include_end {
        all.push(ftr);
    }
    (all, body)
}

fn synth_secret_value(rng: &mut Rng, len: usize) -> String {
    const CHARS: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*-_=+";
    let mut s = rng.gen_from(CHARS, len);
    if len >= 4 {
        let mut b = s.into_bytes();
        b[0] = b'Z';
        b[1] = b'k';
        b[2] = b'7';
        b[3] = b'!';
        s = String::from_utf8(b).expect("ascii");
    }
    s
}

/// Asserts that NO 8-byte sliding window of `secret` appears in `output`.
fn assert_no_8byte_window(output: &str, secret: &str, label: &str) {
    let sb = secret.as_bytes();
    if sb.len() < 8 {
        assert!(
            !output.contains(secret),
            "[{label}] short secret leaked in output:\n{output}"
        );
        return;
    }
    for w in sb.windows(8) {
        if let Ok(ws) = core::str::from_utf8(w) {
            assert!(
                !output.contains(ws),
                "[{label}] 8-byte secret window leaked in output (output len={})",
                output.len()
            );
        }
    }
}

/// Extracts all quoted content spans `(start, end)` from an element or header line, asserting
/// strictly valid `push_quoted` escaping (every `\` inside quotes is followed by `\` or `"`,
/// no unescaped `"` inside quotes, balanced quote pairs).
fn parse_quoted_spans_strict(line: &str, context: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let start = i + 1;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    assert!(
                        i + 1 < bytes.len() && matches!(bytes[i + 1], b'\\' | b'"'),
                        "[{context}] invalid backslash escape at byte {i} in line: {line}"
                    );
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    spans.push((start, i));
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            assert!(closed, "[{context}] unbalanced quote in line: {line}");
        } else {
            i += 1;
        }
    }
    spans
}

const VALID_ROLES: &[&str] = &[
    "win", "dlg", "btn", "tgl", "chk", "rad", "edt", "cmb", "sld", "spn", "lnk", "tab", "mitem",
    "titem", "item", "hdr", "txt", "doc", "prg", "cell", "row", "img", "ocr", "grp",
];

fn match_secret_marker_at(bytes: &[u8], start: usize) -> Option<usize> {
    if start + 10 > bytes.len() || !bytes[start..].starts_with(b"[secret:") {
        return None;
    }
    let lim = bytes.len().min(start + 64);
    let mut p = start + 8;
    while p < lim && (bytes[p].is_ascii_lowercase() || bytes[p] == b'_') {
        p += 1;
    }
    if p > start + 8 && p < lim && bytes[p] == b']' {
        let kind = core::str::from_utf8(&bytes[start + 8..p]).ok()?;
        if kind.parse::<SecretKind>().is_ok() {
            return Some(p + 1);
        }
    }
    None
}

fn is_only_secret_markers(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0usize;
    let mut saw = false;
    while i < b.len() {
        if matches!(b[i], b' ' | b'\t') {
            i += 1;
            continue;
        }
        if let Some(end) = match_secret_marker_at(b, i) {
            saw = true;
            i = end;
            continue;
        }
        return false;
    }
    saw
}

/// Validates complete envelope structure, header attributes, strict escaping on every line,
/// valid element grammar (`e<N> <role> ... [@l,t,r,b]`), and B3 idempotence.
fn assert_valid_structure_and_idempotent(out: &FormattedText, expect_boxes: bool, context: &str) {
    let lines: Vec<&str> = out.text.split('\n').collect();
    assert!(
        lines.len() >= 2,
        "[{context}] expected at least header + footer"
    );
    let header = lines[0];
    assert!(
        header.starts_with(ENVELOPE_START_PREFIX) && header.ends_with(">>>"),
        "[{context}] broken header: {header}"
    );
    assert_eq!(
        lines[lines.len() - 1],
        ENVELOPE_END,
        "[{context}] broken end fence"
    );

    // Header quotes must balance and escape cleanly.
    let header_spans = parse_quoted_spans_strict(header, context);
    assert!(
        header.contains(&format!("elements=\"{}\"", out.elements)),
        "[{context}] header elements mismatch: {header}"
    );
    assert!(
        header.contains(&format!("truncated=\"{}\"", out.truncated)),
        "[{context}] header truncated mismatch: {header}"
    );
    if out.secrets_masked > 0 {
        let expected_attr = format!(
            "truncated=\"{}\" secrets_masked=\"{}\">>>",
            out.truncated, out.secrets_masked
        );
        assert!(
            header.ends_with(&expected_attr),
            "[{context}] missing or misplaced secrets_masked header attribute: {header}"
        );
    } else {
        assert!(
            !header.contains("secrets_masked="),
            "[{context}] unexpected secrets_masked attribute when count == 0: {header}"
        );
    }

    // Track absolute content spans across header (window title) and body lines for B3 check.
    let mut line_abs_spans: Vec<(usize, usize)> = Vec::new();
    // Window title is the second quoted string in the header (`source="..." window="..."`).
    if header_spans.len() >= 2 && header_spans[1].0 < header_spans[1].1 {
        line_abs_spans.push(header_spans[1]);
    }

    let mut elem_count = 0usize;
    let mut in_offscreen = false;
    let mut abs_offset = header.len() + 1;
    for &line in &lines[1..lines.len() - 1] {
        if line == "--- Offscreen ---" {
            in_offscreen = true;
        } else if line.starts_with('#') {
            if line.starts_with("# ... (+") {
                assert!(
                    line.ends_with(')'),
                    "[{context}] broken container note closing paren: {line}"
                );
            }
            let qspans = parse_quoted_spans_strict(line, context);
            if !qspans.is_empty() {
                for (s, e) in qspans {
                    line_abs_spans.push((abs_offset + s, abs_offset + e));
                }
            } else if let Some(rest) = line.strip_prefix("# note: ")
                && !rest.is_empty()
            {
                line_abs_spans.push((abs_offset + 8, abs_offset + line.len()));
            }
        } else {
            elem_count += 1;
            let mut parts = line.splitn(3, ' ');
            let id_tok = parts.next().unwrap_or("");
            let role_tok = parts.next().unwrap_or("");
            assert!(
                id_tok.starts_with('e')
                    && id_tok.len() >= 2
                    && id_tok[1..].bytes().all(|b| b.is_ascii_digit()),
                "[{context}] bad element id in line: {line}"
            );
            assert!(
                VALID_ROLES.contains(&role_tok),
                "[{context}] bad role `{role_tok}` in line: {line}"
            );
            if line.starts_with("# ... (+") {
                assert!(
                    line.ends_with(')'),
                    "[{context}] broken container note closing paren: {line}"
                );
            }
            let qspans = parse_quoted_spans_strict(line, context);
            for (s, e) in qspans {
                line_abs_spans.push((abs_offset + s, abs_offset + e));
            }
            if expect_boxes && !in_offscreen && !line.contains("(not-in-picture") {
                let last_tok = line.rsplit(' ').next().unwrap_or("");
                assert!(
                    last_tok.starts_with('@')
                        && last_tok[1..].split(',').count() == 4
                        && last_tok[1..]
                            .split(',')
                            .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
                    "[{context}] missing or broken @box at end of line: {line}"
                );
            }
        }
        abs_offset += line.len() + 1;
    }
    assert_eq!(
        elem_count, out.elements,
        "[{context}] element line count mismatch"
    );

    // B3 idempotence: scanning formatted output again must find no secret intersecting a
    // content span unless that intersection consists solely of already-written markers.
    let rescan = find_secrets(&out.text, &SecretOptions::new());
    for f in rescan {
        for &(cs, ce) in &line_abs_spans {
            let ov_s = f.start.max(cs);
            let ov_e = f.end.min(ce);
            if ov_s < ov_e {
                let slice = &out.text[ov_s..ov_e];
                assert!(
                    is_only_secret_markers(slice),
                    "[{context}] non-idempotent finding {f:?} intersected non-marker content span"
                );
            }
        }
    }
}

fn geom_std() -> CaptureGeometry {
    CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000])
}

#[test]
fn b9a_all_row_forms_mask_secrets_and_preserve_structure() {
    let mut rng = Rng::new(0x5A17_0001);
    let geom = geom_std();

    // 1a. Value row (edit) under a password-like label row.
    {
        let sec = synth_secret_value(&mut rng, 18);
        let root = UiNode::new(ControlType::Window, "Settings")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Text, format!("{}{}", "Pass", "word"))
                    .with_rect(10, 10, 200, 40),
            )
            .with_child(
                UiNode::new(ControlType::Edit, "")
                    .with_value(sec.clone())
                    .with_rect(10, 50, 400, 80),
            );
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Settings", geom, root));
        assert_no_8byte_window(&out.text, &sec, "1a-label-edit");
        assert_eq!(out.elements, 3);
        assert_eq!(out.secrets_masked, 1);
        assert!(out.text.contains("[secret:generic_secret]"));
        assert_valid_structure_and_idempotent(&out, true, "1a-label-edit");
    }

    // 1b. Value row (text) under an API key label row.
    {
        let sec = synth_secret_value(&mut rng, 20);
        let root = UiNode::new(ControlType::Window, "Keys")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Text, format!("{}{}", "API ", "key"))
                    .with_rect(10, 10, 200, 40),
            )
            .with_child(UiNode::new(ControlType::Text, sec.clone()).with_rect(10, 50, 400, 80));
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Keys", geom, root));
        assert_no_8byte_window(&out.text, &sec, "1b-label-txt");
        assert_eq!(out.elements, 3);
        assert_eq!(out.secrets_masked, 1);
        assert_valid_structure_and_idempotent(&out, true, "1b-label-txt");
    }

    // 2. Label and value in one element name (E2 runs to EOL, must leave closing quote & @box).
    {
        let sec = synth_secret_value(&mut rng, 18);
        let name = format!("DB_{}{}={sec} extra context", "PASS", "WORD");
        let root = UiNode::new(ControlType::Window, "Terminal")
            .with_rect(0, 0, 1000, 1000)
            .with_child(UiNode::new(ControlType::Text, name).with_rect(10, 10, 600, 40));
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Terminal", geom, root));
        assert_no_8byte_window(&out.text, &sec, "2-label-val-one-name");
        assert_eq!(out.elements, 2);
        assert_eq!(out.secrets_masked, 1);
        assert!(out.text.contains("@10,10,600,40"));
        assert_valid_structure_and_idempotent(&out, true, "2-label-val-one-name");
    }

    // 3. Command line in an edit value: CLI flag form and env form.
    {
        let sec1 = synth_secret_value(&mut rng, 16);
        let sec2 = synth_secret_value(&mut rng, 16);
        let cmd1 = format!("tool --{}{} {sec1} --host prod", "pass", "word");
        let cmd2 = format!("export API_{}{}={sec2} && ./run", "TOK", "EN");
        let root = UiNode::new(ControlType::Window, "Shell")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Edit, "Command 1")
                    .with_value(cmd1)
                    .with_rect(10, 10, 800, 40),
            )
            .with_child(
                UiNode::new(ControlType::Edit, "Command 2")
                    .with_value(cmd2)
                    .with_rect(10, 50, 800, 80),
            );
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Shell", geom, root));
        assert_no_8byte_window(&out.text, &sec1, "3-cli-flag");
        assert_no_8byte_window(&out.text, &sec2, "3-cli-env");
        assert_eq!(out.elements, 3);
        assert_eq!(out.secrets_masked, 2);
        assert_valid_structure_and_idempotent(&out, true, "3-cli-forms");
    }

    // 4. JSON body in an edit value.
    {
        let sec = synth_secret_value(&mut rng, 18);
        let json_val = format!(
            "{{\"user\": \"alice\", \"{}{}\": \"{sec}\"}}",
            "pass", "word"
        );
        let root = UiNode::new(ControlType::Window, "Config")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Edit, "Payload")
                    .with_value(json_val)
                    .with_rect(10, 10, 800, 60),
            );
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Config", geom, root));
        assert_no_8byte_window(&out.text, &sec, "4-json-body");
        assert_eq!(out.elements, 2);
        assert_eq!(out.secrets_masked, 1);
        assert_valid_structure_and_idempotent(&out, true, "4-json-body");
    }

    // 5. Bearer header in document text.
    {
        let hdr = synth_bearer(&mut rng);
        let tok_only = hdr.rsplit(' ').next().unwrap().to_string();
        let doc_text = format!("Request headers: {hdr} and Accept: application/json");
        let root = UiNode::new(ControlType::Window, "Inspector")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Document, "HTTP Log")
                    .with_value(doc_text)
                    .with_rect(10, 10, 900, 400),
            );
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Inspector", geom, root));
        assert_no_8byte_window(&out.text, &tok_only, "5-bearer-doc");
        assert_eq!(out.elements, 2);
        assert_eq!(out.secrets_masked, 1);
        assert!(out.text.contains("[secret:auth_header]"));
        assert_valid_structure_and_idempotent(&out, true, "5-bearer-doc");
    }

    // 6. URL with password in a hyperlink name.
    {
        let pw = rng.gen_alnum(18);
        let url = format!("https://deploy:{pw}@registry.example.test/v2/repo");
        let root = UiNode::new(ControlType::Window, "Docs")
            .with_rect(0, 0, 1000, 1000)
            .with_child(UiNode::new(ControlType::Hyperlink, url).with_rect(10, 10, 700, 40));
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Docs", geom, root));
        assert_no_8byte_window(&out.text, &pw, "6-url-hyperlink");
        assert_eq!(out.elements, 2);
        assert_eq!(out.secrets_masked, 1);
        assert!(out.text.contains("[secret:url_password]"));
        assert!(out.text.contains("registry.example.test/v2/repo"));
        assert_valid_structure_and_idempotent(&out, true, "6-url-hyperlink");
    }

    // 7. High vendor token inside a longer name (and in window title).
    {
        let ghp = synth_ghp(&mut rng);
        let akia = synth_akia(&mut rng);
        let stripe = synth_stripe_live(&mut rng);
        let slack = synth_slack_bot(&mut rng);
        let openai = synth_openai_proj(&mut rng);
        let root = UiNode::new(ControlType::Window, format!("Workspace {akia}"))
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Text, format!("Copied {ghp} for deploy"))
                    .with_rect(10, 10, 800, 40),
            )
            .with_child(
                UiNode::new(ControlType::Text, format!("Billing {stripe} and {slack}"))
                    .with_rect(10, 50, 800, 80),
            )
            .with_child(
                UiNode::new(ControlType::Text, format!("Model key {openai} ready"))
                    .with_rect(10, 90, 800, 120),
            );
        let out = format_snapshot(&TextSnapshot::new(
            TextSource::Uia,
            format!("Workspace {akia}"),
            geom,
            root,
        ));
        for (name, val) in [
            ("ghp", &ghp),
            ("akia", &akia),
            ("stripe", &stripe),
            ("slack", &slack),
            ("openai", &openai),
        ] {
            assert_no_8byte_window(&out.text, val, name);
        }
        assert_eq!(out.elements, 4);
        assert_eq!(out.secrets_masked, 6); // title + e1 win + 4 tokens in 3 txt elements
        assert!(out.text.contains("[secret:github_token]"));
        assert!(out.text.contains("[secret:aws_access_key_id]"));
        assert!(out.text.contains("[secret:stripe_key]"));
        assert!(out.text.contains("[secret:slack_token]"));
        assert!(out.text.contains("[secret:openai_api_key]"));
        assert_valid_structure_and_idempotent(&out, true, "7-vendor-tokens");
    }

    // 8. PEM private key split across several text elements (with END and truncated without END).
    for include_end in [true, false] {
        let (pem_lines, body_lines) = synth_pem_lines(&mut rng, include_end);
        let expected_elements = 1 + pem_lines.len() + 1;
        let mut root = UiNode::new(ControlType::Window, "Editor").with_rect(0, 0, 1000, 1000);
        for (idx, line) in pem_lines.iter().enumerate() {
            let y = 10 + (idx as i32) * 30;
            root.children
                .push(UiNode::new(ControlType::Text, line.clone()).with_rect(10, y, 900, y + 24));
        }
        root.children.push(
            UiNode::new(ControlType::Text, "Tail notes stay visible").with_rect(10, 300, 500, 330),
        );
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Editor", geom, root));
        for b in &body_lines {
            assert_no_8byte_window(&out.text, b, "8-pem-multi-element");
        }
        assert_eq!(out.elements, expected_elements);
        assert_eq!(out.secrets_masked, pem_lines.len());
        assert!(out.text.contains("Tail notes stay visible"));
        assert!(out.text.contains("[secret:private_key]"));
        assert_valid_structure_and_idempotent(&out, true, "8-pem-multi-element");
    }

    // 9a. OCR lines: label + value on one line.
    {
        let sec = synth_secret_value(&mut rng, 18);
        let line_text = format!("{}{}: {sec}", "Pass", "word");
        let doc = make_ocr_doc(&[(10, 10, 500, 24, &line_text), (10, 60, 200, 24, "Submit")]);
        let out = format_ocr_document(&doc, "Login", geom, None);
        assert_no_8byte_window(&out.text, &sec, "9a-ocr-single-line");
        assert_eq!(out.elements, 2);
        assert_eq!(out.secrets_masked, 1);
        assert!(out.text.contains("Submit"));
        assert_valid_structure_and_idempotent(&out, true, "9a-ocr-single-line");
    }

    // 9b. OCR lines: label on line 1, secret on line 2.
    {
        let sec = synth_secret_value(&mut rng, 18);
        let label = format!("{}{}", "Pass", "word");
        let doc = make_ocr_doc(&[
            (10, 10, 180, 24, &label),
            (10, 50, 380, 24, &sec),
            (10, 100, 120, 24, "Continue"),
        ]);
        let out = format_ocr_document_with_caps(&doc, "Login", geom, None, FormatCaps::default());
        assert_no_8byte_window(&out.text, &sec, "9b-ocr-two-lines");
        assert_eq!(out.elements, 3);
        assert_eq!(out.secrets_masked, 1);
        assert!(out.text.contains("Continue"));
        assert_valid_structure_and_idempotent(&out, true, "9b-ocr-two-lines");
    }

    // 10. Existing password control redaction stays first (B7) and never counts as secrets_masked.
    {
        let sec = synth_ghp(&mut rng);
        let root = UiNode::new(ControlType::Window, "Vault")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Edit, "Master key")
                    .with_value(sec.clone())
                    .password()
                    .with_rect(10, 10, 400, 40),
            );
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Vault", geom, root));
        assert_no_8byte_window(&out.text, &sec, "10-password-redacted");
        assert_eq!(out.secrets_masked, 0);
        assert!(!out.text.contains("secrets_masked="));
        assert!(out.text.contains("= <redacted> (password)"));
        assert_valid_structure_and_idempotent(&out, true, "10-password-redacted");
    }
}

fn make_ocr_doc(lines: &[(u32, u32, u32, u32, &str)]) -> OcrDocument {
    let mut text = String::new();
    let mut words = Vec::new();
    for &(x, y, w, h, line) in lines {
        let mut cur_x = x;
        for word in line.split(' ') {
            if word.is_empty() {
                continue;
            }
            let off = text.len() as u32;
            text.push_str(word);
            let len = word.len() as u32;
            let ww = (word.len() as u32 * 8).max(12).min(w);
            words.push(OcrWord {
                x: cur_x,
                y,
                w: ww,
                h,
                text_off: off,
                text_len: len,
            });
            cur_x = cur_x.saturating_add(ww + 6);
        }
    }
    OcrDocument {
        width: 1000,
        height: 1000,
        words,
        text,
        partial: false,
        failed: false,
    }
}

#[test]
fn b9d_byte_cap_enforced_after_mask_expansion_and_tiny_title_cap() {
    let geom = geom_std();

    // Short 4-char passwords expand by +19 bytes each (`[secret:generic_secret]`), plus
    // ` secrets_masked="N"` in the header. Pick a tight cap where unmasked lines fit,
    // forcing B5 to drop trailing elements and set ByteCap cleanly.
    let mut root = UiNode::new(ControlType::Window, "Vault").with_rect(0, 0, 1000, 1000);
    for i in 0..12 {
        let y = 10 + i * 30;
        root.children.push(
            UiNode::new(ControlType::Edit, format!("{}{}", "Pass", "word"))
                .with_value(format!("p@{}1", (b'a' + (i as u8)) as char))
                .with_rect(10, y, 400, y + 24),
        );
    }
    let snap = TextSnapshot::new(TextSource::Uia, "Vault", geom, root);
    let full = format_snapshot(&snap);
    assert_eq!(full.elements, 13);
    assert_eq!(full.secrets_masked, 12);

    // Sweep caps around the unmasked and masked sizes.
    for cap in [256usize, 320, 400, 500, 620, 750, 900] {
        let out = format_snapshot_with_caps(
            &snap,
            FormatCaps {
                max_output_bytes: cap,
                ..Default::default()
            },
        );
        let eff_cap = cap.max(MIN_OUTPUT_BYTES);
        assert!(
            out.text.len() <= eff_cap,
            "cap={cap} exceeded: len={}\n{}",
            out.text.len(),
            out.text
        );
        assert!(out.truncated);
        assert_eq!(out.truncation_reason, Some(TruncationReason::ByteCap));
        assert!(out.text.contains("# truncated: byte_cap"));
        assert_valid_structure_and_idempotent(&out, true, &format!("cap-{cap}"));
    }

    // Offscreen separator must be removed if B5 drops all offscreen elements.
    let mut root_off = UiNode::new(ControlType::Window, "App").with_rect(0, 0, 1000, 1000);
    for i in 0..4 {
        let y = 10 + i * 30;
        root_off.children.push(
            UiNode::new(ControlType::Edit, format!("{}{}", "Pass", "word"))
                .with_value(format!("a@{}1", (b'b' + (i as u8)) as char))
                .with_rect(10, y, 300, y + 24),
        );
    }
    root_off.children.push(
        UiNode::new(ControlType::Edit, format!("{}{}", "Pass", "word"))
            .with_value("z@9k")
            .offscreen(),
    );
    let snap_off = TextSnapshot::new(TextSource::Uia, "App", geom, root_off);
    let uncapped_off = format_snapshot(&snap_off);
    assert!(uncapped_off.text.contains("--- Offscreen ---"));
    let tight_cap = uncapped_off.text.len() - 10;
    let capped_off = format_snapshot_with_caps(
        &snap_off,
        FormatCaps {
            max_output_bytes: tight_cap,
            ..Default::default()
        },
    );
    assert!(capped_off.text.len() <= tight_cap);
    assert_eq!(capped_off.offscreen_elements, 0);
    assert!(
        !capped_off.text.contains("--- Offscreen ---"),
        "orphaned offscreen separator remained:\n{}",
        capped_off.text
    );
    assert_valid_structure_and_idempotent(&capped_off, true, "cap-offscreen-sep");

    // Tiny cap (256 B) with a secret inside a long window title.
    let mut rng = Rng::new(0xB5_0001);
    let ghp = synth_ghp(&mut rng);
    let title = format!("Title {} {ghp} {}", "x".repeat(40), "y".repeat(40));
    let out_title = format_snapshot_with_caps(
        &TextSnapshot::empty(TextSource::Uia, title, geom),
        FormatCaps {
            max_output_bytes: MIN_OUTPUT_BYTES,
            ..Default::default()
        },
    );
    assert!(out_title.text.len() <= MIN_OUTPUT_BYTES);
    assert_no_8byte_window(&out_title.text, &ghp, "cap-256-title");
    assert_valid_structure_and_idempotent(&out_title, false, "cap-256-title");
}

#[test]
fn b9e_escape_edge_values_preserve_valid_escaping_around_markers() {
    let mut rng = Rng::new(0xB4_E5C0);
    let geom = geom_std();
    let ghp = synth_ghp(&mut rng);
    let sec = synth_secret_value(&mut rng, 16);

    // Every edge combination with `\"`, `\\`, literal `\n`, and `\\\"` adjacent to secrets.
    let cases: Vec<(&str, String)> = vec![
        ("quote-before-ghp", format!("prefix\"{ghp}")),
        ("quote-after-ghp", format!("{ghp}\"suffix")),
        ("quote-both-ghp", format!("a\"{ghp}\"b")),
        ("bs-before-ghp", format!("path\\{ghp}")),
        ("bs-after-ghp", format!("{ghp}\\tail")),
        ("bs-both-ghp", format!("a\\{ghp}\\b")),
        ("lit-nl-before-ghp", format!("line1\\n{ghp}")),
        ("lit-nl-after-ghp", format!("{ghp}\\nline2")),
        ("bs-quote-before-ghp", format!("x\\\"{ghp}\\\"y")),
        ("double-bs-before-ghp", format!("x\\\\{ghp}\\\\y")),
        (
            "json-escaped-pw",
            format!("{{\"{}{}\": \"{sec}\\\"{sec}\"}}", "pass", "word"),
        ),
        (
            "kv-bs-nl-edges",
            format!("{}{}=\\n{sec}\\\"\\tail", "pass", "word"),
        ),
        (
            "kv-quote-edges",
            format!("{}{}=\"{sec}\\\"after\"", "pass", "word"),
        ),
        ("kv-raw-bs-edges", format!("{}{}={sec}\\\\", "pass", "word")),
    ];

    for (label, val) in cases {
        let root = UiNode::new(ControlType::Window, "EscTest")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Edit, "Field")
                    .with_value(val.clone())
                    .with_rect(10, 10, 700, 40),
            )
            .with_child(UiNode::new(ControlType::Text, val).with_rect(10, 50, 700, 80));
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "EscTest", geom, root));
        assert_no_8byte_window(&out.text, &ghp, label);
        assert_no_8byte_window(&out.text, &sec, label);
        assert!(
            out.secrets_masked >= 2,
            "[{label}] expected >=2 masked spans, got {}\n{}",
            out.secrets_masked,
            out.text
        );
        assert!(
            out.text.contains("[secret:"),
            "[{label}] missing marker:\n{}",
            out.text
        );
        // Every `[secret:` marker must be preceded by an even number of backslashes (never escaped).
        let ob = out.text.as_bytes();
        for (pos, _) in out.text.match_indices("[secret:") {
            let mut bs = 0usize;
            let mut k = pos;
            while k > 0 && ob[k - 1] == b'\\' {
                bs += 1;
                k -= 1;
            }
            assert!(
                bs.is_multiple_of(2),
                "[{label}] odd number of backslashes ({bs}) before marker at {pos}:\n{}",
                out.text
            );
        }
        assert!(
            !out.text.contains("[secret:\\"),
            "[{label}] marker was damaged by escaping:\n{}",
            out.text
        );
        assert_valid_structure_and_idempotent(&out, true, label);
    }
}

/// Generates a synthetic secret for each of the 26 active (non-personal) [`SecretKind`]s.
/// Returns `(kind_name, raw_text_to_place, secret_value_to_verify_absent)`.
fn synth_active_kind(rng: &mut Rng, kind_idx: usize) -> (&'static str, String, String) {
    const BASE62: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    const B64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
    const B64STD: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    const HEX: &[u8] = b"0123456789abcdef";
    const DIG: &[u8] = b"0123456789";
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    match kind_idx % 26 {
        0 => {
            let v = synth_akia(rng);
            ("aws_access_key_id", v.clone(), v)
        }
        1 => {
            let mut val = rng.gen_from(B64STD, 40);
            val.replace_range(0..4, "K9+a");
            let raw = format!("aws_{}{}_access_key={val}", "sec", "ret");
            ("aws_secret_access_key", raw, val)
        }
        2 => {
            let body = rng.gen_from(B64STD, 64);
            let v = format!("{}{}{body}", "AB", "SK");
            ("aws_bedrock_api_key", v.clone(), v)
        }
        3 => {
            let hex = rng.gen_from(HEX, 64);
            let raw = format!(
                "https://bkt.s3.amazonaws.com/k?X-Amz-{}{}={hex}",
                "Signa", "ture"
            );
            ("aws_presigned_signature", raw, hex)
        }
        4 => {
            let v = match rng.range(3) {
                0 => synth_ghp(rng),
                1 => format!(
                    "{}{}_{}_{}",
                    "github_",
                    "pat",
                    rng.gen_from(BASE62, 22),
                    rng.gen_from(BASE62, 59)
                ),
                _ => {
                    let hdr = format!("{}{}", "eyJhbGciOiJSUzI1NiIsInR5cCI6", "IkpXVCJ9");
                    let pay = format!("{}{}", "eyJzdWIiOiIxMjM0NTY3OCJ9", "");
                    format!(
                        "{}{}_{}_{hdr}.{pay}.{}",
                        "g",
                        "hs",
                        rng.gen_from(DIG, 8),
                        rng.gen_from(B64URL, 43)
                    )
                }
            };
            ("github_token", v.clone(), v)
        }
        5 => {
            let pfx = match rng.range(3) {
                0 => format!("{}{}-", "gl", "pat"),
                1 => format!("{}{}-", "gl", "rt"),
                _ => format!("{}{}-", "gl", "oas"),
            };
            let v = format!("{pfx}{}", rng.gen_from(B64URL, 24));
            ("gitlab_token", v.clone(), v)
        }
        6 => {
            let v = match rng.range(3) {
                0 => synth_slack_bot(rng),
                1 => format!(
                    "{}{}-1-A{}-{}-{}",
                    "xa",
                    "pp",
                    rng.gen_from(BASE62, 10),
                    rng.gen_from(DIG, 13),
                    rng.gen_from(HEX, 64)
                ),
                _ => format!(
                    "{}{}.{}{}-{}-{}-{}",
                    "xo",
                    "xe",
                    "xo",
                    "xp",
                    rng.gen_from(DIG, 11),
                    rng.gen_from(DIG, 12),
                    rng.gen_from(BASE62, 24)
                ),
            };
            ("slack_token", v.clone(), v)
        }
        7 => {
            let tail = rng.gen_from(BASE62, 24);
            let v = format!(
                "https://hooks.{}.com/services/T{}/B{}/{tail}",
                "slack",
                rng.gen_from(B32, 10),
                rng.gen_from(B32, 10)
            );
            ("slack_webhook", v.clone(), tail)
        }
        8 => {
            let v = match rng.range(3) {
                0 => synth_stripe_live(rng),
                1 => format!("{}{}_{}", "sk_", "test", rng.gen_from(BASE62, 26)),
                _ => format!("{}{}_{}", "wh", "sec", rng.gen_from(B64STD, 32)),
            };
            ("stripe_key", v.clone(), v)
        }
        9 => {
            let v = format!("{}{}{}", "AI", "za", rng.gen_from(B64URL, 35));
            ("google_api_key", v.clone(), v)
        }
        10 => {
            let v = format!("{}{}-{}", "GOC", "SPX", rng.gen_from(B64URL, 28));
            ("google_oauth_secret", v.clone(), v)
        }
        11 => {
            let v = format!("{}{}.{}", "ya", "29", rng.gen_from(B64URL, 48));
            ("google_oauth_access_token", v.clone(), v)
        }
        12 => {
            let v = synth_openai_proj(rng);
            ("openai_api_key", v.clone(), v)
        }
        13 => {
            let v = format!("{}{}-{}", "sk-ant-", "api03", rng.gen_from(B64URL, 48));
            ("anthropic_api_key", v.clone(), v)
        }
        14 => {
            let v = format!("{}{}_{}", "np", "m", rng.gen_from(BASE62, 36));
            ("npm_token", v.clone(), v)
        }
        15 => {
            let v = format!(
                "{}{}cHlwaS5vcmc{}",
                "pypi-",
                "AgEI",
                rng.gen_from(B64URL, 60)
            );
            ("pypi_token", v.clone(), v)
        }
        16 => {
            let v = format!(
                "{}{}.{}.{}",
                "S",
                "G",
                rng.gen_from(B64URL, 22),
                rng.gen_from(B64URL, 43)
            );
            ("sendgrid_api_key", v.clone(), v)
        }
        17 => {
            let hex = rng.gen_from(HEX, 32);
            let raw = format!("{}{}_auth_{}{}={hex}", "twi", "lio", "tok", "en");
            ("twilio_api_key", raw, hex)
        }
        18 => {
            let v = format!("{}{}_{}", "h", "f", rng.gen_from(ALPHA, 34));
            ("huggingface_token", v.clone(), v)
        }
        19 => {
            let v = format!("{}8Q~{}", rng.gen_from(BASE62, 3), rng.gen_from(B64URL, 31));
            ("entra_client_secret", v.clone(), v)
        }
        20 => {
            if rng.range(2) == 0 {
                let hdr = format!("{}{}", "eyJhbGciOiJIUzI1NiIsInR5cCI6", "IkpXVCJ9");
                let pay = format!(
                    "{}{}",
                    "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IlN5bnRoZXRpYyJ9", ""
                );
                let tail = rng.gen_from(B64URL, 43);
                let v = format!("{hdr}.{pay}.{tail}");
                ("jwt", v, tail)
            } else {
                let hdr = format!("{}{}", "eyJhbGciOiJSU0EtT0FFUCIsImVuYyI6", "IkEyNTZHQ00ifQ");
                let ek = rng.gen_from(B64URL, 32);
                let iv = rng.gen_from(B64URL, 16);
                let ct = rng.gen_from(B64URL, 48);
                let tag = rng.gen_from(B64URL, 22);
                let v = format!("{hdr}.{ek}.{iv}.{ct}.{tag}");
                ("jwt", v, ct)
            }
        }
        21 => {
            let with_end = rng.range(2) == 0;
            let (lines, body) = synth_pem_lines(rng, with_end);
            ("private_key", lines.join("\n"), body[0].clone())
        }
        22 => {
            let mut key = rng.gen_from(B64STD, 86);
            key.push_str("==");
            let raw = format!(
                "DefaultEndpointsProtocol=https;AccountName=acct;{}{}={key};EndpointSuffix=core.windows.net",
                "Account", "Key"
            );
            ("azure_storage_key", raw, key)
        }
        23 => {
            let pw = rng.gen_alnum(16);
            let raw = if rng.range(2) == 0 {
                format!("https://deploy:{pw}@registry.example.test/v2")
            } else {
                format!("postgres://admin:{pw}@db.example.test:5432/app")
            };
            ("url_password", raw, pw)
        }
        24 => {
            let tok = rng.gen_alnum(32);
            let raw = format!("{}{}: {}{} {tok}", "Author", "ization", "Bea", "rer");
            ("auth_header", raw, tok)
        }
        _ => {
            let val = synth_secret_value(rng, 16);
            let raw = format!("{}{}={val}", "pass", "word");
            ("generic_secret", raw, val)
        }
    }
}

fn count_written_markers(text: &str) -> usize {
    let b = text.as_bytes();
    let mut i = 0usize;
    let mut count = 0usize;
    while i < b.len() {
        if let Some(end) = match_secret_marker_at(b, i) {
            count += 1;
            i = end;
        } else {
            i += 1;
        }
    }
    count
}

/// Returns `true` when `text` contains any 8-byte sliding window of `secret` (or the full
/// `secret` when shorter than 8 bytes).
fn contains_8byte_window(text: &str, secret: &str) -> bool {
    let sb = secret.as_bytes();
    if sb.len() < 8 {
        return text.contains(secret);
    }
    sb.windows(8)
        .filter_map(|w| core::str::from_utf8(w).ok())
        .any(|ws| text.contains(ws))
}

/// Returns `true` when `find_secrets(raw, opts)` masks the placed `secret` itself (so no 8-byte
/// window of `secret` remains after `mask_secrets`), rather than merely finding something else.
fn raw_finds_placed_secret(raw: &str, secret: &str, opts: &SecretOptions) -> bool {
    let findings = find_secrets(raw, opts);
    if findings.is_empty() {
        return false;
    }
    let masked = mask_secrets(raw, &findings);
    !contains_8byte_window(&masked, secret)
}

#[test]
fn t2_property_test_20000_ui_trees_and_2000_ocr_docs() {
    let mut rng = Rng::new(0xC0DE_2000_0002);
    let geom = geom_std();
    let opts = SecretOptions::new();

    let raw_prefixes = [
        "",
        "prefix ",
        "a\"b\t",
        "c\\d\n",
        "r\r\n",
        "back`tick ",
        "émoji 🎉 ",
        "中文\u{200b} ",
        "hdr: ",
    ];
    let raw_suffixes = [
        "",
        " suffix",
        "\tcol2",
        "\nnext line",
        "\r\ncrlf",
        "\"tail",
        "\\tail",
        "`end",
        " 🎉",
    ];
    let pw_labels = [
        format!("{}{}", "Pass", "word"),
        format!("{}{}", "API ", "key"),
        format!("DB_{}{}", "PASS", "WORD"),
        format!("{}_{}", "client", "secret"),
    ];
    let label_roles = [
        ControlType::Text,
        ControlType::RadioButton,
        ControlType::CheckBox,
        ControlType::TreeItem,
        ControlType::Button,
        ControlType::Hyperlink,
        ControlType::ListItem,
        ControlType::Cell,
    ];
    // Neighbour pieces that can interact with joined scans (key header lines, `word: text`
    // headers, lines ending with a backslash, open quotes, and `Private-Lines:` headers).
    let hostile_neighbors = [
        format!("-----BEGIN RSA {}-----", "PRIVATE KEY"),
        "Accept: */*".to_string(),
        "Content-Type: application/json".to_string(),
        "note: trailing backslash \\".to_string(),
        "\"unclosed quote prefix".to_string(),
        format!("{}{}: 2", "Private", "-Lines"),
    ];

    let mut per_kind_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut checked_cases = 0usize;
    let mut skipped_unrecognized = 0usize;

    // Part A: 20,000 random UI trees across all 26 active kinds, all placements, hostile
    // neighbours, and display/window-end cuts.
    let ui_total = 20_000usize;
    for case_idx in 0..ui_total {
        let kind_idx = case_idx % 26;
        let (kind_name, raw_tok, secret_val) = synth_active_kind(&mut rng, kind_idx);
        *per_kind_counts.entry(kind_name).or_insert(0) += 1;

        let pre = raw_prefixes[rng.range(raw_prefixes.len())];
        let suf = raw_suffixes[rng.range(raw_suffixes.len())];
        let inject_literal_marker = rng.range(25) == 0;
        let lit_tag = if inject_literal_marker {
            format!(" {}{}jwt] ", "[sec", "ret:")
        } else {
            String::new()
        };

        let mut cap = DEFAULT_MAX_OUTPUT_BYTES;
        let mut title = format!("Window {case_idx}{lit_tag}");
        let mut root = UiNode::new(ControlType::Window, title.clone()).with_rect(0, 0, 1000, 1000);
        let mut notes: Vec<String> = Vec::new();
        let raw_check_text: String;
        let mut verify_secrets: Vec<String> = Vec::new();

        // Inject a hostile neighbour element before single-piece placements on half of cases
        // so joined scans are continuously exercised against interfering neighbours.
        let add_hostile_before = |root: &mut UiNode, r: &mut Rng| {
            let neigh = hostile_neighbors[r.range(hostile_neighbors.len())].clone();
            if r.range(2) == 0 {
                root.children.push(
                    UiNode::new(ControlType::Edit, "")
                        .with_value(neigh)
                        .with_rect(10, 1, 800, 18),
                );
            } else {
                root.children
                    .push(UiNode::new(ControlType::Text, neigh).with_rect(10, 1, 800, 18));
            }
        };

        // Rotate placements:
        // 0..3: (i) inside one piece (text, edit value, document value, title/note) + hostile neighbours
        // 4:    (ii) across name/value of one element
        // 5..7: (iii) across neighbour elements (label/value roles, CSV/K8s, PEM/PuTTY in values/names)
        // 8:    (iv-a) crossing display cuts (name 200, value 256, doc 8192) AND window ends
        //              (name 200+2048, value 256+2048, doc 8192+8192) at random offsets
        // 9:    (iv-b) tight byte cap / title cut with planted secret
        match case_idx % 10 {
            0 => {
                if rng.range(2) == 0 {
                    add_hostile_before(&mut root, &mut rng);
                }
                let s = format!("{pre}{raw_tok}{suf}");
                raw_check_text = s.clone();
                verify_secrets.push(secret_val);
                root.children
                    .push(UiNode::new(ControlType::Text, s).with_rect(10, 25, 800, 50));
            }
            1 => {
                if rng.range(2) == 0 {
                    add_hostile_before(&mut root, &mut rng);
                }
                let s = format!("{pre}{raw_tok}{suf}");
                raw_check_text = s.clone();
                verify_secrets.push(secret_val);
                root.children.push(
                    UiNode::new(ControlType::Edit, format!("Field {case_idx}"))
                        .with_value(s)
                        .with_rect(10, 25, 800, 50),
                );
            }
            2 => {
                if rng.range(2) == 0 {
                    add_hostile_before(&mut root, &mut rng);
                }
                let s = format!("Log entry:\n{pre}{raw_tok}{suf}\nDone.");
                raw_check_text = s.clone();
                verify_secrets.push(secret_val);
                root.children.push(
                    UiNode::new(ControlType::Document, "Doc")
                        .with_value(s)
                        .document_text()
                        .with_rect(10, 25, 900, 400),
                );
            }
            3 => {
                let single_line_tok = raw_tok.replace('\n', " ");
                if kind_name == "private_key" {
                    raw_check_text = raw_tok.clone();
                    verify_secrets.push(secret_val);
                    root.children.push(
                        UiNode::new(ControlType::Document, "KeyDoc")
                            .with_value(raw_tok)
                            .document_text()
                            .with_rect(10, 10, 900, 300),
                    );
                } else if rng.range(2) == 0 {
                    title = format!("Title {single_line_tok}{lit_tag}");
                    root.name = title.clone();
                    raw_check_text = title.clone();
                    verify_secrets.push(secret_val);
                } else {
                    let ntext = format_container_more_items_note(3, &single_line_tok, 200);
                    raw_check_text = single_line_tok;
                    verify_secrets.push(secret_val);
                    notes.push(ntext);
                }
            }
            4 => {
                // (ii) across name/value of one element
                if rng.range(3) == 0 {
                    add_hostile_before(&mut root, &mut rng);
                }
                let val = synth_secret_value(&mut rng, 16);
                let lbl = &pw_labels[rng.range(pw_labels.len())];
                raw_check_text = format!("{lbl}\n{val}");
                verify_secrets.push(val.clone());
                root.children.push(
                    UiNode::new(ControlType::Edit, lbl.clone())
                        .with_value(val)
                        .with_rect(10, 25, 800, 50),
                );
            }
            5 => {
                // (iii-a) label row + value row across diverse roles (incl. backtick name)
                let val = synth_secret_value(&mut rng, 16);
                let lbl = &pw_labels[rng.range(pw_labels.len())];
                let lrole = label_roles[rng.range(label_roles.len())];
                raw_check_text = format!("{lbl}\n{val}");
                verify_secrets.push(val.clone());
                root.children
                    .push(UiNode::new(lrole, lbl.clone()).with_rect(10, 10, 200, 30));
                if rng.range(2) == 0 {
                    root.children.push(
                        UiNode::new(ControlType::Edit, "Input`")
                            .with_value(val)
                            .with_rect(10, 40, 800, 65),
                    );
                } else {
                    root.children
                        .push(UiNode::new(ControlType::TreeItem, val).with_rect(10, 40, 800, 65));
                }
            }
            6 => {
                // (iii-b) CSV or Kubernetes pair across two neighbour elements
                let val = synth_secret_value(&mut rng, 16);
                if rng.range(2) == 0 {
                    let h = format!("user,{}{}", "pass", "word");
                    let r = format!("alice,{val}");
                    raw_check_text = format!("{h}\n{r}");
                    verify_secrets.push(val);
                    root.children
                        .push(UiNode::new(ControlType::Text, h).with_rect(10, 10, 500, 30));
                    root.children
                        .push(UiNode::new(ControlType::Text, r).with_rect(10, 40, 500, 60));
                } else {
                    let l1 = format!("- name: DB_{}{}", "PASS", "WORD");
                    let l2 = format!("  value: {val}");
                    raw_check_text = format!("{l1}\n{l2}");
                    verify_secrets.push(val);
                    root.children
                        .push(UiNode::new(ControlType::Text, l1).with_rect(10, 10, 500, 30));
                    root.children
                        .push(UiNode::new(ControlType::Text, l2).with_rect(10, 40, 500, 60));
                }
            }
            7 => {
                // (iii-c) PEM or PuTTY split across named Edit values or Text names
                if rng.range(2) == 0 {
                    let with_end = rng.range(2) == 0;
                    let (pem, body) = synth_pem_lines(&mut rng, with_end);
                    raw_check_text = pem.join("\n");
                    verify_secrets.extend(body);
                    let in_values = rng.range(2) == 0;
                    for (k, pl) in pem.into_iter().enumerate() {
                        let y = 10 + (k as i32) * 20;
                        if in_values {
                            root.children.push(
                                UiNode::new(ControlType::Edit, format!("Line {}", k + 1))
                                    .with_value(pl)
                                    .with_rect(10, y, 800, y + 18),
                            );
                        } else {
                            let mut n = UiNode::new(ControlType::Text, pl);
                            if k == 0 && rng.range(3) == 0 {
                                n = n.offscreen();
                            } else {
                                n = n.with_rect(10, y, 800, y + 18);
                            }
                            root.children.push(n);
                        }
                    }
                } else {
                    let p1 = format!(
                        "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
                        rng.gen_alnum(18)
                    );
                    let p2 = format!(
                        "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
                        rng.gen_alnum(18)
                    );
                    let lines = vec![
                        format!("{}{}: 2", "Private", "-Lines"),
                        p1.clone(),
                        p2.clone(),
                    ];
                    raw_check_text = lines.join("\n");
                    verify_secrets.push(p1);
                    verify_secrets.push(p2);
                    for (k, pl) in lines.into_iter().enumerate() {
                        let y = 10 + (k as i32) * 20;
                        root.children.push(
                            UiNode::new(ControlType::Edit, pl)
                                .with_value(format!("v{k}"))
                                .with_rect(10, y, 800, y + 18),
                        );
                    }
                }
            }
            8 => {
                // (iv-a) Crossing display cuts (200, 256, 8192) AND scan window ends
                // (name 2248, value 2304, document 16384) at random offsets.
                let cut_mode = rng.range(8);
                let single_tok = if kind_name == "private_key" {
                    raw_tok.clone()
                } else {
                    raw_tok.replace('\n', " ")
                };
                match cut_mode {
                    0 => {
                        let pad = 175 + rng.range(24);
                        let s = format!("{} {single_tok}", "a".repeat(pad));
                        raw_check_text = s.clone();
                        verify_secrets.push(secret_val);
                        root.children
                            .push(UiNode::new(ControlType::Text, s).with_rect(10, 10, 800, 35));
                    }
                    1 => {
                        let pad = 230 + rng.range(25);
                        let s = format!("{} {single_tok}", "b".repeat(pad));
                        raw_check_text = s.clone();
                        verify_secrets.push(secret_val);
                        root.children.push(
                            UiNode::new(ControlType::Edit, "Cfg")
                                .with_value(s)
                                .with_rect(10, 10, 800, 35),
                        );
                    }
                    2 => {
                        let pad = 8165 + rng.range(26);
                        let s = format!("{} {single_tok}", "c".repeat(pad));
                        raw_check_text = s.clone();
                        verify_secrets.push(secret_val);
                        root.children.push(
                            UiNode::new(ControlType::Document, "LongDoc")
                                .with_value(s)
                                .document_text()
                                .with_rect(10, 10, 900, 400),
                        );
                    }
                    3 | 4 => {
                        // Name window end (200 + 2048 = 2248) with collapsed newlines
                        let off = 4 + rng.range(56);
                        let s = format!("h {}{raw_tok}\ntail", "\n".repeat(2_248 - 2 - off));
                        raw_check_text = s.clone();
                        verify_secrets.push(secret_val);
                        root.children
                            .push(UiNode::new(ControlType::Text, s).with_rect(10, 10, 800, 35));
                    }
                    5 | 6 => {
                        // Value window end (256 + 2048 = 2304) with collapsed newlines
                        let off = 4 + rng.range(56);
                        let s = format!("h {}{raw_tok}\ntail", "\n".repeat(2_304 - 2 - off));
                        raw_check_text = s.clone();
                        verify_secrets.push(secret_val);
                        root.children.push(
                            UiNode::new(ControlType::Edit, "Cfg")
                                .with_value(s)
                                .with_rect(10, 10, 800, 35),
                        );
                    }
                    _ => {
                        // Document window end (8192 + 8192 = 16384) with collapsed newlines
                        let off = 4 + rng.range(56);
                        let s = format!("h {}{raw_tok}\ntail", "\n".repeat(16_384 - 2 - off));
                        raw_check_text = s.clone();
                        verify_secrets.push(secret_val);
                        root.children.push(
                            UiNode::new(ControlType::Document, "WinDoc")
                                .with_value(s)
                                .document_text()
                                .with_rect(10, 10, 900, 400),
                        );
                    }
                }
            }
            _ => {
                // (iv-b) Tight byte cap / title cut with planted secret
                cap = MIN_OUTPUT_BYTES + rng.range(900);
                let single_tok = raw_tok.replace('\n', " ");
                if rng.range(2) == 0 && kind_name != "private_key" {
                    let pad = 20 + rng.range(80);
                    title = format!("{} {single_tok}{lit_tag}", "t".repeat(pad));
                    root.name = title.clone();
                    raw_check_text = title.clone();
                    verify_secrets.push(secret_val);
                } else {
                    let s = format!("{} {raw_tok}", "x".repeat(40 + rng.range(120)));
                    raw_check_text = s.clone();
                    verify_secrets.push(secret_val);
                    root.children.push(
                        UiNode::new(ControlType::Document, "Doc")
                            .with_value(s)
                            .document_text()
                            .with_rect(10, 10, 900, 400),
                    );
                }
            }
        }

        let mut snap = TextSnapshot::new(TextSource::Uia, title, geom, root);
        snap.notes = notes;
        let out = format_snapshot_with_caps(
            &snap,
            FormatCaps {
                max_output_bytes: cap,
                ..Default::default()
            },
        );
        let eff_cap = cap.max(MIN_OUTPUT_BYTES);
        assert!(
            out.text.len() <= eff_cap,
            "ui case {case_idx} exceeded cap {eff_cap}: len={}",
            out.text.len()
        );

        // Verify raw find_secrets masks EVERY placed secret itself (not merely some other span).
        checked_cases += 1;
        let all_placed_found = verify_secrets
            .iter()
            .all(|s| raw_finds_placed_secret(&raw_check_text, s, &opts));
        if all_placed_found {
            for s in &verify_secrets {
                assert_no_8byte_window(
                    &out.text,
                    s,
                    &format!("ui-{case_idx}-{kind_name}-trunc={}", out.truncated),
                );
            }
        } else {
            skipped_unrecognized += 1;
        }

        if !inject_literal_marker {
            let actual_markers = count_written_markers(&out.text);
            assert_eq!(
                out.secrets_masked, actual_markers,
                "ui case {case_idx} D6 count mismatch: secrets_masked={} actual_markers={actual_markers}\n{}",
                out.secrets_masked, out.text
            );
        }
        assert_valid_structure_and_idempotent(&out, true, &format!("ui-{case_idx}"));
    }

    // Part B: 2,000 random OCR documents across all 26 active kinds, multi-line forms, and cuts.
    let ocr_total = 2_000usize;
    for case_idx in 0..ocr_total {
        let kind_idx = case_idx % 26;
        let (kind_name, raw_tok, secret_val) = synth_active_kind(&mut rng, kind_idx);
        *per_kind_counts.entry(kind_name).or_insert(0) += 1;

        let cap = if rng.range(6) == 0 {
            MIN_OUTPUT_BYTES + rng.range(600)
        } else {
            DEFAULT_MAX_OUTPUT_BYTES
        };

        let mut ocr_lines: Vec<String> = Vec::new();
        let raw_check_text: String;
        let mut verify_secrets: Vec<String> = Vec::new();

        match case_idx % 5 {
            0 => {
                // Single OCR line with secret + multi-byte / quote neighbours.
                if kind_name == "private_key" {
                    for l in raw_tok.lines() {
                        ocr_lines.push(l.to_string());
                    }
                    raw_check_text = raw_tok;
                } else {
                    let line = format!("émoji \"item\" {raw_tok} tail");
                    raw_check_text = line.clone();
                    ocr_lines.push(line);
                }
                verify_secrets.push(secret_val);
            }
            1 => {
                // Two OCR lines: label on line 1, secret on line 2.
                let val = synth_secret_value(&mut rng, 16);
                let lbl = &pw_labels[rng.range(pw_labels.len())];
                ocr_lines.push(lbl.clone());
                ocr_lines.push(val.clone());
                raw_check_text = format!("{lbl}\n{val}");
                verify_secrets.push(val);
            }
            2 => {
                // OCR line crossing 200-char max_name_chars cut.
                let pad = 175 + rng.range(24);
                let single = raw_tok.replace('\n', " ");
                if kind_name == "private_key" {
                    for l in raw_tok.lines() {
                        ocr_lines.push(l.to_string());
                    }
                    raw_check_text = raw_tok;
                } else {
                    let line = format!("{} {single}", "a".repeat(pad));
                    raw_check_text = line.clone();
                    ocr_lines.push(line);
                }
                verify_secrets.push(secret_val);
            }
            3 => {
                // Multi-line K8s or CSV across OCR lines.
                let val = synth_secret_value(&mut rng, 16);
                if rng.range(2) == 0 {
                    let l1 = format!("- name: API_{}{}", "TOK", "EN");
                    let l2 = format!("value: {val}");
                    raw_check_text = format!("{l1}\n{l2}");
                    ocr_lines.push(l1);
                    ocr_lines.push(l2);
                } else {
                    let l1 = format!("user,{}{}", "pass", "word");
                    let l2 = format!("bob,{val}");
                    raw_check_text = format!("{l1}\n{l2}");
                    ocr_lines.push(l1);
                    ocr_lines.push(l2);
                }
                verify_secrets.push(val);
            }
            _ => {
                // Multi-line PEM across OCR lines.
                let with_end = rng.range(2) == 0;
                let (pem, body) = synth_pem_lines(&mut rng, with_end);
                raw_check_text = pem.join("\n");
                verify_secrets.extend(body);
                ocr_lines.extend(pem);
            }
        }
        ocr_lines.push("Status: ready".to_string());

        let specs: Vec<(u32, u32, u32, u32, &str)> = ocr_lines
            .iter()
            .enumerate()
            .map(|(idx, s)| (10, 10 + (idx as u32) * 32, 900, 20, s.as_str()))
            .collect();
        let doc = make_ocr_doc(&specs);
        let out = format_ocr_document_with_caps(
            &doc,
            format!("OCR {case_idx}"),
            geom,
            None,
            FormatCaps {
                max_output_bytes: cap,
                ..Default::default()
            },
        );
        let eff_cap = cap.max(MIN_OUTPUT_BYTES);
        assert!(
            out.text.len() <= eff_cap,
            "ocr case {case_idx} exceeded cap {eff_cap}: len={}",
            out.text.len()
        );
        checked_cases += 1;
        let all_placed_found = verify_secrets
            .iter()
            .all(|s| raw_finds_placed_secret(&raw_check_text, s, &opts));
        if all_placed_found {
            for s in &verify_secrets {
                assert_no_8byte_window(
                    &out.text,
                    s,
                    &format!("ocr-{case_idx}-{kind_name}-trunc={}", out.truncated),
                );
            }
        } else {
            skipped_unrecognized += 1;
        }
        let actual_markers = count_written_markers(&out.text);
        assert_eq!(
            out.secrets_masked, actual_markers,
            "ocr case {case_idx} D6 count mismatch"
        );
        assert_valid_structure_and_idempotent(&out, true, &format!("ocr-{case_idx}"));
    }

    let skipped_pct = (skipped_unrecognized as f64) * 100.0 / (checked_cases as f64);
    eprintln!(
        "[T2-property] passed {ui_total} UI trees + {ocr_total} OCR docs ({checked_cases} checked, {skipped_unrecognized} skipped = {skipped_pct:.2}%, {} active kinds)",
        per_kind_counts.len()
    );
    assert_eq!(per_kind_counts.len(), 26, "expected all 26 active kinds");
    assert!(
        skipped_unrecognized * 100 < checked_cases * 3,
        "skipped rate {skipped_pct:.2}% >= 3% ({skipped_unrecognized}/{checked_cases})"
    );
}

/// Independent unmasked reference sanitizer matching pre-masking formatting rules for T3.
fn ref_sanitize_field(raw: &str, max_chars: usize) -> (String, bool) {
    let mut cleaned = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        let cp = ch as u32;
        if matches!(
            cp,
            0x00AD
                | 0x061C
                | 0x180E
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x206F
                | 0xFEFF
                | 0xE0000..=0xE007F
        ) {
            continue;
        }
        if ch.is_control() || ch.is_whitespace() || matches!(ch, '\u{2028}' | '\u{2029}') {
            pending_space = true;
            continue;
        }
        if pending_space {
            if !cleaned.is_empty() {
                cleaned.push(' ');
            }
            pending_space = false;
        }
        cleaned.push(ch);
    }
    let trimmed = cleaned.as_str();
    let mut neu = String::with_capacity(trimmed.len());
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '<' || ch == '>' {
            let mut cnt = 1usize;
            while chars.peek() == Some(&ch) {
                chars.next();
                cnt += 1;
            }
            if cnt >= 3 {
                for k in 0..cnt {
                    if k > 0 {
                        neu.push(' ');
                    }
                    neu.push(ch);
                }
            } else {
                for _ in 0..cnt {
                    neu.push(ch);
                }
            }
        } else {
            neu.push(ch);
        }
    }
    if max_chars == 0 {
        return (String::new(), !neu.is_empty());
    }
    let total = neu.chars().count();
    if total <= max_chars {
        return (neu, false);
    }
    let ell = if max_chars <= 3 { "" } else { "..." };
    let budget = max_chars - ell.len();
    let mut out = String::new();
    for (i, ch) in neu.chars().enumerate() {
        if i >= budget {
            break;
        }
        out.push(ch);
    }
    out.push_str(ell);
    (out, true)
}

fn ref_push_quoted(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out.push('"');
}

/// Minimal independent unmasked reference formatter for flat non-secret snapshots (T3).
fn ref_format_flat_unmasked(
    source: &str,
    title: &str,
    geom: CaptureGeometry,
    nodes: &[(&'static str, &str, Option<&str>, [u32; 4])],
    notes: &[&str],
) -> String {
    let caps = FormatCaps::default();
    let (clean_title, _) = ref_sanitize_field(title, caps.max_name_chars);
    let mut header = format!("{ENVELOPE_START_PREFIX}source=\"{source}\" window=");
    ref_push_quoted(&mut header, &clean_title);
    header.push_str(&format!(
        " coords=\"permille\" size=\"{}x{}\" source_size=\"{}x{}\" elements=\"{}\" truncated=\"false\">>>",
        geom.overview_size[0],
        geom.overview_size[1],
        geom.source_size[0],
        geom.source_size[1],
        nodes.len()
    ));

    let mut out = header;
    for raw_note in notes {
        let (cn, _) = ref_sanitize_field(raw_note, caps.max_value_chars);
        if cn.is_empty() {
            continue;
        }
        out.push('\n');
        if cn.starts_with("note: ") || cn.starts_with("scroll: ") || cn.starts_with("... (+") {
            out.push_str("# ");
            out.push_str(&cn);
        } else {
            out.push_str("# note: ");
            out.push_str(&cn);
        }
    }
    for (idx, &(role, raw_name, raw_val, b)) in nodes.iter().enumerate() {
        out.push('\n');
        out.push_str(&format!("e{} {role}", idx + 1));
        let (cn, _) = ref_sanitize_field(raw_name, caps.max_name_chars);
        if !cn.is_empty() {
            out.push(' ');
            ref_push_quoted(&mut out, &cn);
        }
        if let Some(rv) = raw_val {
            let (cv, _) = ref_sanitize_field(rv, caps.max_value_chars);
            if !cv.is_empty() && cv != cn {
                out.push_str(" = ");
                ref_push_quoted(&mut out, &cv);
            }
        }
        out.push_str(&format!(" @{},{},{},{}", b[0], b[1], b[2], b[3]));
    }
    out.push('\n');
    out.push_str(ENVELOPE_END);
    out
}

#[test]
fn t3_differential_non_secret_trees_and_ocr_are_byte_identical_to_unmasked_baseline() {
    let mut rng = Rng::new(0xD1FF_222C_5720);
    let geom = geom_std();
    let opts = SecretOptions::new();

    let safe_words = [
        "Settings",
        "Preferences",
        "Display",
        "Resolution",
        "Save",
        "Cancel",
        "Apply",
        "History",
        "Export",
        "Folder",
        "Notes",
        "Status",
        "Connected",
        "Ready",
        "Workspace",
        "Theme",
        "Light",
        "Dark",
        "Window",
        "Panel",
        "\"quoted\"",
        "path\\dir",
        "<<<tag>>>",
        "line1\nline2",
        "tab\tcell",
        "café",
        "日本語",
        "🎉",
        "v1.2.3",
        "100%",
    ];
    let gen_safe = |r: &mut Rng, max_words: usize| -> String {
        let n = 1 + r.range(max_words);
        let mut s = String::new();
        for i in 0..n {
            if i > 0 {
                s.push(' ');
            }
            s.push_str(safe_words[r.range(safe_words.len())]);
        }
        s
    };

    // 2,000 random non-secret UI trees.
    let mut ui_checked = 0usize;
    for case_idx in 0..2_000usize {
        let title = gen_safe(&mut rng, 4);
        let count = 1 + rng.range(6);
        let mut root = UiNode::new(ControlType::Window, title.clone()).with_rect(0, 0, 1000, 1000);
        let mut ref_nodes: Vec<(&'static str, String, Option<String>, [u32; 4])> =
            vec![("win", title.clone(), None, [0, 0, 1000, 1000])];
        let mut joined_raw = title.clone();

        for i in 0..count {
            let y = 10 + (i as i32) * 30;
            let name = gen_safe(&mut rng, 5);
            let (ct, role, val) = match rng.range(4) {
                0 => (ControlType::Text, "txt", None),
                1 => (ControlType::Button, "btn", None),
                2 => (ControlType::Edit, "edt", Some(gen_safe(&mut rng, 5))),
                _ => (ControlType::Hyperlink, "lnk", None),
            };
            joined_raw.push('\n');
            joined_raw.push_str(&name);
            let mut node = UiNode::new(ct, name.clone()).with_rect(10, y, 900, y + 20);
            if let Some(ref v) = val {
                joined_raw.push('\n');
                joined_raw.push_str(v);
                node = node.with_value(v.clone());
            }
            root.children.push(node);
            ref_nodes.push((role, name, val, [10, y as u32, 900, (y + 20) as u32]));
        }

        let mut notes: Vec<String> = Vec::new();
        if rng.range(3) == 0 {
            let n = gen_safe(&mut rng, 4);
            joined_raw.push('\n');
            joined_raw.push_str(&n);
            notes.push(n);
        }
        if rng.range(4) == 0 {
            let cn = format_container_more_items_note(5, &gen_safe(&mut rng, 3), 200);
            joined_raw.push('\n');
            joined_raw.push_str(&cn);
            notes.push(cn);
        }

        if !find_secrets(&joined_raw, &opts).is_empty() {
            continue;
        }
        let mut snap = TextSnapshot::new(TextSource::Uia, title.clone(), geom, root);
        snap.notes = notes.clone();
        let actual = format_snapshot(&snap);
        let ref_node_refs: Vec<(&'static str, &str, Option<&str>, [u32; 4])> = ref_nodes
            .iter()
            .map(|(r, n, v, b)| (*r, n.as_str(), v.as_deref(), *b))
            .collect();
        let note_refs: Vec<&str> = notes.iter().map(String::as_str).collect();
        let expected = ref_format_flat_unmasked("uia", &title, geom, &ref_node_refs, &note_refs);

        assert_eq!(
            actual.secrets_masked, 0,
            "case {case_idx} unexpectedly masked"
        );
        assert_eq!(
            actual.text, expected,
            "case {case_idx} diverged from unmasked baseline"
        );
        ui_checked += 1;
    }
    assert!(ui_checked >= 1_900, "ui_checked={ui_checked}");

    // 500 random non-secret OCR documents.
    let mut ocr_checked = 0usize;
    for case_idx in 0..500usize {
        let title = format!("Doc {case_idx}");
        let n_lines = 1 + rng.range(6);
        let mut lines: Vec<String> = Vec::new();
        for _ in 0..n_lines {
            let line = format!(
                "{} {} {}",
                safe_words[rng.range(18)],
                safe_words[rng.range(18)],
                safe_words[rng.range(18)]
            );
            lines.push(line);
        }
        let joined = lines.join("\n");
        if !find_secrets(&joined, &opts).is_empty() {
            continue;
        }
        let specs: Vec<(u32, u32, u32, u32, &str)> = lines
            .iter()
            .enumerate()
            .map(|(i, s)| (10, 10 + (i as u32) * 35, 900, 20, s.as_str()))
            .collect();
        let doc = make_ocr_doc(&specs);
        let actual = format_ocr_document(&doc, &title, geom, None);
        assert_eq!(
            actual.secrets_masked, 0,
            "ocr {case_idx} unexpectedly masked"
        );
        assert!(!actual.text.contains("secrets_masked="));
        assert_eq!(actual.elements, lines.len());
        ocr_checked += 1;
    }
    assert!(ocr_checked >= 490, "ocr_checked={ocr_checked}");

    // 500 additional UI trees with runs of spaces, tabs, NBSP, and outer whitespace:
    // byte-identical to the K2-collapsed baseline and free of any run of 2+ spaces.
    let ws_words = [
        "  Settings  ",
        "col1    col2",
        "line1   \n   line2",
        "tab\t\tcell",
        "nbsp\u{00A0}\u{00A0}gap",
        "   leading",
        "trailing   ",
        "normal",
        "<<<tag>>>",
        "\"quoted   val\"",
    ];
    let mut ws_checked = 0usize;
    for case_idx in 0..500usize {
        let pick_ws = |r: &mut Rng, max_w: usize| -> String {
            let n = 1 + r.range(max_w);
            let mut s = String::new();
            for i in 0..n {
                if i > 0 {
                    s.push_str(if r.range(2) == 0 { "   " } else { " " });
                }
                s.push_str(ws_words[r.range(ws_words.len())]);
            }
            s
        };
        let title = pick_ws(&mut rng, 3);
        let count = 1 + rng.range(5);
        let mut root = UiNode::new(ControlType::Window, title.clone()).with_rect(0, 0, 1000, 1000);
        let mut ref_nodes: Vec<(&'static str, String, Option<String>, [u32; 4])> =
            vec![("win", title.clone(), None, [0, 0, 1000, 1000])];
        let mut joined_raw = title.clone();
        for i in 0..count {
            let y = 10 + (i as i32) * 30;
            let name = pick_ws(&mut rng, 4);
            let (ct, role, val) = match rng.range(3) {
                0 => (ControlType::Text, "txt", None),
                1 => (ControlType::Edit, "edt", Some(pick_ws(&mut rng, 4))),
                _ => (ControlType::Button, "btn", None),
            };
            joined_raw.push('\n');
            joined_raw.push_str(&name);
            let mut node = UiNode::new(ct, name.clone()).with_rect(10, y, 900, y + 20);
            if let Some(ref v) = val {
                joined_raw.push('\n');
                joined_raw.push_str(v);
                node = node.with_value(v.clone());
            }
            root.children.push(node);
            ref_nodes.push((role, name, val, [10, y as u32, 900, (y + 20) as u32]));
        }
        if !find_secrets(&joined_raw, &opts).is_empty() {
            continue;
        }
        let snap = TextSnapshot::new(TextSource::Uia, title.clone(), geom, root);
        let actual = format_snapshot(&snap);
        let ref_node_refs: Vec<(&'static str, &str, Option<&str>, [u32; 4])> = ref_nodes
            .iter()
            .map(|(r, n, v, b)| (*r, n.as_str(), v.as_deref(), *b))
            .collect();
        let expected = ref_format_flat_unmasked("uia", &title, geom, &ref_node_refs, &[]);
        assert_eq!(actual.secrets_masked, 0, "ws case {case_idx} masked");
        assert!(
            !actual.text.contains("  "),
            "ws case {case_idx} kept double space"
        );
        assert_eq!(
            actual.text, expected,
            "ws case {case_idx} diverged from K2-collapsed baseline"
        );
        ws_checked += 1;
    }
    assert!(ws_checked >= 490, "ws_checked={ws_checked}");
    eprintln!(
        "[T3-differential] byte-identical on {ui_checked} UI trees + {ws_checked} whitespace-run UI trees + {ocr_checked} OCR docs"
    );
}

#[test]
#[ignore]
fn t4_timing_d4_and_d7_benchmarks() {
    let mut rng = Rng::new(0x714E_0002);
    let geom = geom_std();

    // 1. D4 goal: default caps, 32 KiB output with 200 secrets (< 5 ms in release).
    let mut root_32k = UiNode::new(ControlType::Window, "Secret Bench").with_rect(0, 0, 1000, 1000);
    for i in 0..200 {
        let y = (i % 40) * 20;
        let line = match i % 4 {
            0 => format!("Entry {i:03} token {}", synth_ghp(&mut rng)),
            1 => format!("Entry {i:03} key {}", synth_stripe_live(&mut rng)),
            2 => format!(
                "Entry {i:03} {}{}={}",
                "pass",
                "word",
                synth_secret_value(&mut rng, 18)
            ),
            _ => format!("Entry {i:03} https://u:{}@h.example/v1", rng.gen_alnum(18)),
        };
        let filler = "Workspace panel context entry with ordinary labels and status notes - ";
        let padded = format!("{filler}{line}");
        root_32k
            .children
            .push(UiNode::new(ControlType::Text, padded).with_rect(10, y, 900, y + 18));
    }
    let snap_32k = TextSnapshot::new(TextSource::Uia, "Secret Bench", geom, root_32k);
    let caps_default = FormatCaps::default();
    let warmup = format_snapshot_with_caps(&snap_32k, caps_default);
    assert!(
        warmup.secrets_masked >= 200,
        "masked={}",
        warmup.secrets_masked
    );
    assert!(
        warmup.text.len() >= 25_000 && warmup.text.len() <= DEFAULT_MAX_OUTPUT_BYTES,
        "expected near-32KiB output, got {}",
        warmup.text.len()
    );
    let runs = 20usize;
    let t0 = Instant::now();
    for _ in 0..runs {
        let out = format_snapshot_with_caps(&snap_32k, caps_default);
        std::hint::black_box(out.secrets_masked);
    }
    let avg_32k_200 = t0.elapsed().as_secs_f64() * 1000.0 / (runs as f64);
    eprintln!(
        "[T4-D4] 32 KiB / 200 secrets: {avg_32k_200:.3} ms avg (len={}, masked={})",
        warmup.text.len(),
        warmup.secrets_masked
    );
    if !cfg!(debug_assertions) {
        assert!(
            avg_32k_200 < 5.0,
            "32 KiB with 200 secrets took {avg_32k_200:.3} ms (goal < 5.0 ms)"
        );
    }

    // 2. E5 real 500-element benchmarks in nested Pane groups of 200 (so max_children_per_container=500
    //    keeps all 500 elements and the Document is present in the output).
    //    Names = 200 + 2_048 + 1 = 2_249 chars, Values = 256 + 2_048 + 1 = 2_305 chars,
    //    Document = 8_192 + 8_192 + 1 = 16_385 chars.
    let fill_unit = |unit: &str, len: usize| -> String {
        let mut s = String::with_capacity(len + unit.len());
        while s.len() < len {
            s.push_str(unit);
        }
        s.truncate(len);
        s
    };
    let build_grouped_snap =
        |total_elements: usize, unit: &str, half_offscreen: bool| -> TextSnapshot {
            assert!(total_elements >= 2);
            let n_edits = total_elements - 2; // 1 win + 1 doc + n_edits = total_elements
            let name_s = fill_unit(unit, 200 + 2_048 + 1);
            let val_s = fill_unit(unit, 256 + 2_048 + 1);
            let doc_s = fill_unit(unit, 8_192 + 8_192 + 1);
            let mut items: Vec<UiNode> = Vec::with_capacity(n_edits + 1);
            items.push(
                UiNode::new(ControlType::Document, "MainDoc")
                    .with_value(doc_s)
                    .document_text()
                    .with_rect(10, 10, 900, 400),
            );
            for i in 0..n_edits {
                let y = ((i % 40) * 20) as i32;
                let node = UiNode::new(ControlType::Edit, name_s.clone()).with_value(val_s.clone());
                items.push(if half_offscreen && i % 2 == 0 {
                    node.offscreen()
                } else {
                    node.with_rect(10, y, 900, y + 18)
                });
            }
            let mut root = UiNode::new(ControlType::Window, "BenchWin").with_rect(0, 0, 1000, 1000);
            let mut it = items.into_iter().peekable();
            while it.peek().is_some() {
                let mut pane = UiNode::new(ControlType::Pane, "");
                pane.children = it.by_ref().take(200).collect();
                root.children.push(pane);
            }
            TextSnapshot::new(TextSource::Uia, "BenchWin", geom, root)
        };

    let caps_500_full = FormatCaps {
        max_output_bytes: 512 * 1024,
        ..Default::default()
    };

    let pw_q14_unit = format!("{}{}=\"{}\" ", "pass", "word", rng.gen_alnum(14));
    let tok8 = format!("{}{}", "aB3x", "9kQ7");
    let pw_q8_unit = format!("{}{}=\"{tok8}\" ", "pass", "word");
    let label_nl_unit = format!("{}{}\n{tok8}\n", "pass", "word");
    let yaml_nv_unit = format!("- name: {}{}\n  value: {tok8}\n", "TOK", "EN");
    let url_unit = format!("https://{}:{}@h.co ", "u", "p1");
    let e5_cases: [(&str, &str, bool); 6] = [
        ("plain", "lorem ipsum ", true),
        ("password_quoted_14", &pw_q14_unit, false),
        ("password_quoted_8", &pw_q8_unit, false),
        ("label_next_line", &label_nl_unit, false),
        ("yaml_name_value", &yaml_nv_unit, false),
        ("url_passwords", &url_unit, false),
    ];

    let mut e5_results: Vec<(&str, f64, f64, f64, f64, bool)> = Vec::new();
    for &(label, unit, is_plain) in &e5_cases {
        let snap_250 = build_grouped_snap(250, unit, false);
        let snap_500_vis = build_grouped_snap(500, unit, false);
        let snap_500_off = build_grouped_snap(500, unit, true);

        let check_out = format_snapshot_with_caps(&snap_500_vis, caps_500_full);
        assert_eq!(
            check_out.elements, 500,
            "E5 {label} benchmark must emit all 500 elements"
        );
        assert!(
            check_out.text.contains(" doc \"MainDoc\""),
            "E5 {label} benchmark must include the Document element in output"
        );
        if !is_plain {
            assert!(
                check_out.secrets_masked > 0,
                "E5 {label} benchmark must actually mask secrets"
            );
        }
        let check_def = format_snapshot_with_caps(&snap_500_vis, caps_default);
        assert!(
            check_def.text.contains(" doc \"MainDoc\""),
            "E5 {label} default-cap output must contain Document"
        );

        let measure_best = |sn: &TextSnapshot| -> f64 {
            let mut best = f64::MAX;
            for _ in 0..5 {
                let t0 = Instant::now();
                let o = format_snapshot_with_caps(sn, caps_500_full);
                std::hint::black_box(o.secrets_masked);
                best = best.min(t0.elapsed().as_secs_f64() * 1000.0);
            }
            best
        };
        let ms_250 = measure_best(&snap_250);
        let ms_500_vis = measure_best(&snap_500_vis);
        let ms_500_off = measure_best(&snap_500_off);
        let ratio_2x = ms_500_vis / ms_250.max(0.1);
        eprintln!(
            "[T4-E5] {label:<18} 250vis={ms_250:>6.2} ms  500vis={ms_500_vis:>6.2} ms  500off={ms_500_off:>6.2} ms  ratio2x={ratio_2x:.2}x (elements={}, masked={})",
            check_out.elements, check_out.secrets_masked
        );
        e5_results.push((label, ms_250, ms_500_vis, ms_500_off, ratio_2x, is_plain));
    }

    // (b) Largest OCR caller input (`MAX_OCR_TEXT_BYTES` = 512 KiB / `MAX_OCR_WORDS` = 50,000
    //     from `crates/screenz-core/src/ocr.rs`) with distinct visual lines and default caps.
    let dense_unit = format!("ab=cd ef:gh {}{}=x ", "pass", "word");
    let ocr_line = fill_unit(&dense_unit, 180);
    let n_ocr_lines = (512 * 1024) / (ocr_line.len() + 1);
    let mut ocr_text = String::with_capacity(512 * 1024 + 256);
    let mut ocr_words = Vec::new();
    'outer: for li in 0..n_ocr_lines {
        let y = (li as u32) * 18;
        let mut x = 10u32;
        for w in ocr_line.split(' ') {
            if w.is_empty() {
                continue;
            }
            if ocr_words.len() >= 50_000 {
                break 'outer;
            }
            let off = ocr_text.len() as u32;
            ocr_text.push_str(w);
            ocr_words.push(OcrWord {
                x,
                y,
                w: 20,
                h: 14,
                text_off: off,
                text_len: w.len() as u32,
            });
            x = x.saturating_add(24);
        }
    }
    let big_ocr = OcrDocument {
        width: 1000,
        height: (n_ocr_lines as u32) * 18 + 32,
        words: ocr_words,
        text: ocr_text,
        partial: false,
        failed: false,
    };
    let big_ocr_geom = CaptureGeometry::new(
        [0, 0],
        [big_ocr.width, big_ocr.height],
        [big_ocr.width, big_ocr.height],
    );
    let _ = format_ocr_document_with_caps(&big_ocr, "BigOcr", big_ocr_geom, None, caps_default);
    let t0 = Instant::now();
    for _ in 0..5 {
        let out =
            format_ocr_document_with_caps(&big_ocr, "BigOcr", big_ocr_geom, None, caps_default);
        std::hint::black_box(out.secrets_masked);
    }
    let ms_ocr_512k = t0.elapsed().as_secs_f64() * 1000.0 / 5.0;
    eprintln!(
        "[T4-D4] OCR max caller input ({} B, {} words, default caps): {ms_ocr_512k:.3} ms avg",
        big_ocr.text.len(),
        big_ocr.words.len()
    );

    // 3. D7 linearity: single 1 MiB span with 20,000 findings (256 KiB vs 1 MiB, ratio < 6).
    let measure_span = |n_findings: usize| -> (f64, usize) {
        let pad_unit = format!(
            "http://{}:{}@host.example.test/api/v1/item/00000 ",
            "u", "p1"
        );
        let mut s = String::with_capacity(n_findings * pad_unit.len() + 64);
        for _ in 0..n_findings {
            s.push_str(&pad_unit);
        }
        let len = s.len();
        let root = UiNode::new(ControlType::Window, "Span")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Document, "Doc")
                    .with_value(s)
                    .document_text()
                    .with_rect(10, 10, 900, 900),
            );
        let snap = TextSnapshot::new(TextSource::Uia, "Span", geom, root);
        let caps = FormatCaps {
            max_document_text_chars: len * 2 + 1024,
            max_output_bytes: len * 3 + 64 * 1024,
            ..Default::default()
        };
        let t0 = Instant::now();
        let out = format_snapshot_with_caps(&snap, caps);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        (ms, out.secrets_masked)
    };
    let (ms_5k, m_5k) = measure_span(5_000);
    let (ms_20k, m_20k) = measure_span(20_000);
    let ratio_span = ms_20k / ms_5k.max(0.1);
    eprintln!(
        "[T4-D7] Single 1 MiB span (5k vs 20k findings): 5k={ms_5k:.2} ms (masked={m_5k}), 20k={ms_20k:.2} ms (masked={m_20k}), ratio4x={ratio_span:.2}x"
    );
    assert_eq!(m_20k, 20_000);
    assert!(
        ratio_span < 6.0,
        "1 MiB span 20k findings super-linear: ratio4x={ratio_span:.2}x"
    );

    // 4. D7 linearity: 16,000-line cap drop (4,000 vs 16,000 lines, ratio < 6).
    let measure_drop = |n_lines: usize| -> (f64, usize) {
        let mut root = UiNode::new(ControlType::Window, "Vault").with_rect(0, 0, 1000, 1000);
        let lbl = format!("{}{}", "Pass", "word");
        for i in 0..n_lines {
            let y = ((i % 40) * 20) as i32;
            root.children.push(
                UiNode::new(ControlType::Edit, lbl.clone())
                    .with_value("p@a1")
                    .with_rect(10, y, 300, y + 18),
            );
        }
        let snap = TextSnapshot::new(TextSource::Uia, "Vault", geom, root);
        let caps = FormatCaps {
            max_visited_nodes: n_lines + 16,
            max_children_per_container: n_lines + 16,
            max_emitted_elements: n_lines + 16,
            max_output_bytes: n_lines * 42,
            ..Default::default()
        };
        let t0 = Instant::now();
        let out = format_snapshot_with_caps(&snap, caps);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        (ms, out.elements)
    };
    let (ms_4k, e_4k) = measure_drop(4_000);
    let (ms_16k, e_16k) = measure_drop(16_000);
    let ratio_drop = ms_16k / ms_4k.max(0.1);
    eprintln!(
        "[T4-D7] 16k-line cap drop (4k vs 16k): 4k={ms_4k:.2} ms (kept={e_4k}), 16k={ms_16k:.2} ms (kept={e_16k}), ratio4x={ratio_drop:.2}x"
    );
    assert!(
        ratio_drop < 6.0,
        "16k-line cap drop super-linear: ratio4x={ratio_drop:.2}x"
    );

    // 5. D3: normal 450-element window with 0 findings (averaged over 50 runs).
    let mut norm_items: Vec<UiNode> = Vec::with_capacity(449);
    for i in 0..449usize {
        let y = ((i % 45) * 20) as i32;
        let node = match i % 3 {
            0 => UiNode::new(
                ControlType::Text,
                format!("Workspace item {i:03} status ready"),
            ),
            1 => UiNode::new(ControlType::Edit, format!("Field label {i:03}"))
                .with_value(format!("ordinary value {i:03} for panel")),
            _ => UiNode::new(ControlType::Button, format!("Action button {i:03}")),
        }
        .with_rect(10, y, 900, y + 18);
        norm_items.push(node);
    }
    let mut norm_root = UiNode::new(ControlType::Window, "Normal App").with_rect(0, 0, 1000, 1000);
    let mut it = norm_items.into_iter().peekable();
    while it.peek().is_some() {
        let mut pane = UiNode::new(ControlType::Pane, "");
        pane.children = it.by_ref().take(200).collect();
        norm_root.children.push(pane);
    }
    let norm_snap = TextSnapshot::new(TextSource::Uia, "Normal App", geom, norm_root);
    let norm_caps = FormatCaps {
        max_output_bytes: 256 * 1024,
        ..Default::default()
    };
    let norm_warm = format_snapshot_with_caps(&norm_snap, norm_caps);
    assert_eq!(norm_warm.elements, 450);
    assert_eq!(norm_warm.secrets_masked, 0);
    let norm_runs = 50usize;
    let t_norm = Instant::now();
    for _ in 0..norm_runs {
        let out = format_snapshot_with_caps(&norm_snap, norm_caps);
        std::hint::black_box(out.text.len());
    }
    let avg_norm_450 = t_norm.elapsed().as_secs_f64() * 1000.0 / (norm_runs as f64);
    eprintln!(
        "[T4-D3] normal 450 elements (0 findings): {avg_norm_450:.3} ms avg (len={})",
        norm_warm.text.len()
    );

    if !cfg!(debug_assertions) {
        for (label, ms_250, ms_500_vis, ms_500_off, ratio_2x, is_plain) in e5_results {
            let lim = if is_plain { 25.0 } else { 300.0 };
            assert!(
                ms_500_vis <= lim,
                "E5 {label} 500vis took {ms_500_vis:.2} ms (limit <= {lim:.1} ms)"
            );
            assert!(
                ms_500_off <= 300.0,
                "E5 {label} 500off took {ms_500_off:.2} ms (limit <= 300.0 ms)"
            );
            assert!(
                ratio_2x < 3.0,
                "E5 {label} 2x scaling super-linear: 250vis={ms_250:.2} ms, 500vis={ms_500_vis:.2} ms (ratio2x={ratio_2x:.2}x >= 3.0)"
            );
        }
    }
}

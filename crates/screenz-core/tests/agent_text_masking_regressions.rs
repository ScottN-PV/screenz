use screenz_core::agent_text::{
    CaptureGeometry, ControlType, FormatCaps, MIN_OUTPUT_BYTES, TextSnapshot, TextSource, UiNode,
    format_container_more_items_note, format_ocr_document, format_snapshot,
    format_snapshot_with_caps, raw_container_more_items_note,
};
use screenz_core::ocr::{OcrDocument, OcrWord};
use screenz_core::secrets::{Options as SecretOptions, find_and_mask};
use std::time::Instant;

fn geom_std() -> CaptureGeometry {
    CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000])
}

fn format_doc_only(v: String) -> String {
    let g = geom_std();
    let root = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "Body")
                .with_value(v)
                .document_text()
                .with_rect(1, 1, 900, 900),
        );
    format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root)).text
}

fn assert_no_8byte_window(output: &str, secret: &str, label: &str) {
    let sb = secret.as_bytes();
    if sb.len() < 8 {
        assert!(!output.contains(secret), "[{label}] short secret leaked");
        return;
    }
    for w in sb.windows(8) {
        if let Ok(ws) = core::str::from_utf8(w) {
            assert!(
                !output.contains(ws),
                "[{label}] 8-byte secret window leaked in output (len={})",
                output.len()
            );
        }
    }
}

fn synth_ghp(tag: &str) -> String {
    let mut body = format!("{tag}Ab12Cd34Ef56Gh78Ij90Kl12Mn34Op56Qr78");
    body.truncate(36);
    format!("{}{}_{body}", "g", "hp")
}

fn synth_jwt_710() -> String {
    // Valid base64url header {"alg":"RS256","typ":"JWT"} + long payload + signature (~710 chars).
    let hdr = format!("{}{}", "eyJhbGciOiJSUzI1NiIsInR5cCI6", "IkpXVCJ9");
    let pay = format!(
        "{}{}",
        "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IlN5bnRoZXRpYyBVc2VyIiwi",
        "c2NvcGUiOiJhZG1pbiB3cml0ZSByZWFkIiwi".repeat(12)
    );
    let tail_part = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-".repeat(5);
    format!("{hdr}.{pay}.{tail_part}")
}

fn synth_pem_parts() -> (String, Vec<String>, String) {
    let hdr = format!("-----BEGIN {} KEY-----", "PRIVATE");
    let ftr = format!("-----END {} KEY-----", "PRIVATE");
    let body = vec![
        format!(
            "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
            "WWh55sZFPEWsNub3rBxAh"
        ),
        format!(
            "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
            "ksUzs6R4rKfiwsxijm6C+Z"
        ),
        format!(
            "L7+c{}9wcx8WV/Wl3v1pHiepYGdH7",
            "W+ECNgPZxKOijCuahRPWUddgVSeeeqHxuPjQG"
        ),
        format!(
            "P6+d{}8tY2nB5vC9xZ1mQ4wE7rT0yU3iO6pA9sD2fG5hJ",
            "kL8mN0pQ2rS4tU6vW8xY0z"
        ),
    ];
    (hdr, body, ftr)
}

fn synth_putty_ppk() -> (String, Vec<String>) {
    let p1 = format!(
        "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
        "WWh55sZFPEWsNub3rBxAh"
    );
    let p2 = format!(
        "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
        "ksUzs6R4rKfiwsxijm6C+Z"
    );
    let text = format!(
        "PuTTY-User-Key-{}: ssh-rsa\nEncryption: none\nComment: synth\nPublic-Lines: 1\nAAAAB3NzaC1yc2EAAAABJQAAAQEA\nPrivate-Lines: 2\n{p1}\n{p2}\nPrivate-MAC: 0123456789abcdef0123456789abcdef01234567",
        "File-2"
    );
    (text, vec![p1, p2])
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
fn t1_minimal_multiline_label_value_in_document() {
    let s = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let out = format_doc_only(format!("User name\nbob\n{}{}\n{s}\nNotes", "Pass", "word"));
    assert_no_8byte_window(&out, &s, "minimal-multiline");
}

#[test]
fn t1_minimal_url_password_crossing_document_char_cap() {
    let s = format!("{}{}", "K8x7QwErTy12", "zzAbCdEfGh34");
    let head = 8189 - ("postgres://app:".len() + s.len());
    let pad = "lorem ipsum ".repeat(900);
    let out = format_doc_only(format!(
        "{}postgres://app:{s}@db.example.test/x and more",
        &pad[..head]
    ));
    assert_no_8byte_window(&out, &s, "minimal-url-doc-cut");
}

#[test]
fn t1_raw_multiline_and_tab_forms_in_document_and_edit() {
    let s = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let (ppk, ppk_lines) = synth_putty_ppk();
    let cases: Vec<(&str, String, Vec<String>)> = vec![
        (
            "next-line-label",
            format!("User name\nbob\n{}{}\n{s}\nNotes\nhello", "Pass", "word"),
            vec![s.clone()],
        ),
        (
            "csv-two-lines",
            format!("user,{}{}\nalice,{s}", "pass", "word"),
            vec![s.clone()],
        ),
        (
            "k8s-name-value",
            format!("- name: DB_{}{}\n  value: {s}", "PASS", "WORD"),
            vec![s.clone()],
        ),
        (
            "tab-cell",
            format!("{}{}\t{s}", "Pass", "word"),
            vec![s.clone()],
        ),
        ("putty-ppk", ppk, ppk_lines),
    ];

    for (label, raw, secrets) in cases {
        let out_doc = format_doc_only(raw.clone());
        for sec in &secrets {
            assert_no_8byte_window(&out_doc, sec, &format!("doc-{label}"));
        }
        let g = geom_std();
        let root = UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Edit, "Editor")
                    .with_value(raw)
                    .with_rect(10, 10, 800, 40),
            );
        let out_edt = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root)).text;
        for sec in &secrets {
            assert_no_8byte_window(&out_edt, sec, &format!("edt-{label}"));
        }
    }
}

#[test]
fn t1_secrets_crossing_name_value_document_and_byte_cuts() {
    let g = geom_std();
    let jwt = synth_jwt_710();
    let ghp = synth_ghp("CutA");
    let url_pw = format!("{}{}", "Zk7Qzn7njlsh", "99AbCdEfGh");

    // 1. 710-char RS256 JWT in Text name (200 cap) and Edit value (256 cap).
    let root_jwt = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(UiNode::new(ControlType::Text, jwt.clone()).with_rect(10, 10, 800, 40))
        .with_child(
            UiNode::new(ControlType::Edit, "JWT")
                .with_value(jwt.clone())
                .with_rect(10, 50, 800, 80),
        );
    let out_jwt = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root_jwt));
    assert_no_8byte_window(&out_jwt.text, &jwt, "jwt-name-and-value");

    // 2. ghp token crossing name cap (200).
    let name_cut = format!("{} {ghp} tail", "a".repeat(184));
    let root_ghp = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(UiNode::new(ControlType::Text, name_cut).with_rect(10, 10, 800, 40));
    let out_ghp = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root_ghp));
    assert_no_8byte_window(&out_ghp.text, &ghp, "ghp-name-cut");

    // 3. URL password crossing max_name_chars (200) before @host.
    let url_name = format!(
        "{}https://deploy:{url_pw}@registry.example.test/repo",
        "a ".repeat(85)
    );
    let root_url = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(UiNode::new(ControlType::Hyperlink, url_name).with_rect(10, 10, 800, 40));
    let out_url = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root_url));
    assert_no_8byte_window(&out_url.text, &url_pw, "url-name-cut");
}

#[test]
fn t1_cross_element_non_pem_forms_and_offscreen_pem_header_tree_order() {
    let g = geom_std();
    let s = format!("{}{}", "K8x7QwEr", "Ty12zzAb");

    // 1. Kubernetes name/value across two OCR lines.
    let k8s_l1 = format!("- name: DB_{}{}", "PASS", "WORD");
    let k8s_l2 = format!("value: {s}");
    let doc_k8s = make_ocr_doc(&[(10, 10, 400, 24, &k8s_l1), (10, 50, 400, 24, &k8s_l2)]);
    let out_k8s = format_ocr_document(&doc_k8s, "K8s", g, None);
    assert_no_8byte_window(&out_k8s.text, &s, "ocr-k8s-two-lines");

    // 2. CSV header and row across two Text elements.
    let csv_h = format!("name,{}{},mail", "pass", "word");
    let csv_r = format!("bob,{s},x");
    let root_csv = UiNode::new(ControlType::Window, "Sheet")
        .with_rect(0, 0, 1000, 1000)
        .with_child(UiNode::new(ControlType::Text, csv_h).with_rect(10, 10, 500, 35))
        .with_child(UiNode::new(ControlType::Text, csv_r).with_rect(10, 45, 500, 70));
    let out_csv = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Sheet", g, root_csv));
    assert_no_8byte_window(&out_csv.text, &s, "txt-csv-two-elements");

    // 3. PEM header line off-screen, 4 body lines visible (tree order has header first).
    let (hdr, body, _ftr) = synth_pem_parts();
    let mut root_pem = UiNode::new(ControlType::Window, "Viewer").with_rect(0, 0, 1000, 1000);
    root_pem
        .children
        .push(UiNode::new(ControlType::Text, hdr).offscreen());
    for (i, line) in body.iter().enumerate() {
        let y = 10 + (i as i32) * 30;
        root_pem
            .children
            .push(UiNode::new(ControlType::Text, line.clone()).with_rect(10, y, 900, y + 24));
    }
    let out_pem = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Viewer", g, root_pem));
    for b in &body {
        assert_no_8byte_window(&out_pem.text, b, "offscreen-pem-header-tree-order");
    }
}

#[test]
fn t1_label_rows_across_radio_checkbox_button_treeitem_link_dialog() {
    let g = geom_std();
    let label = format!("{}{}", "Pass", "word");
    let roles = [
        ControlType::RadioButton,
        ControlType::CheckBox,
        ControlType::Button,
        ControlType::TreeItem,
        ControlType::Hyperlink,
        ControlType::Window, // Dialog when is_dialog=true
    ];
    for (idx, ct) in roles.into_iter().enumerate() {
        let sec = format!("{}{idx}9!XyZ", "K8x7QwEr");
        let mut lbl_node = UiNode::new(ct, label.clone()).with_rect(10, 10, 300, 35);
        if ct == ControlType::Window {
            lbl_node.state.is_dialog = true;
        }
        let val_node = UiNode::new(ControlType::Edit, "")
            .with_value(sec.clone())
            .with_rect(10, 45, 500, 75);
        let root = UiNode::new(ControlType::Window, "Form")
            .with_rect(0, 0, 1000, 1000)
            .with_child(lbl_node)
            .with_child(val_node);
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Form", g, root));
        assert_no_8byte_window(&out.text, &sec, &format!("label-role-{ct:?}"));
    }
}

#[test]
fn t1_window_title_single_quoted_password_containing_double_quote() {
    let g = geom_std();
    let sec = format!("{}defGHJ23", "Kq7abcXYZ\"");
    let title = format!("{}{}='{sec}'", "pass", "word");
    let snap = TextSnapshot::empty(TextSource::Uia, title, g);
    let out = format_snapshot(&snap);
    assert_no_8byte_window(&out.text, "Kq7abcXYZ", "title-sq-with-dq-left");
    assert_no_8byte_window(&out.text, "defGHJ23", "title-sq-with-dq-right");
    assert!(out.secrets_masked >= 1);
}

#[test]
fn t1_walker_container_more_items_note_preserves_closing_quote_and_paren() {
    let g = geom_std();
    let sec = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let parent_name = format!("{}{}={sec}", "pass", "word");
    let note = format_container_more_items_note(4, &parent_name, 200);
    let mut snap = TextSnapshot::empty(TextSource::Uia, "Main", g);
    snap.notes.push(note);
    let out = format_snapshot(&snap);
    assert_no_8byte_window(&out.text, &sec, "walker-container-note");
    let note_line = out
        .text
        .lines()
        .find(|l| l.starts_with("# ... (+4 more items in "))
        .expect("container note line present");
    assert!(
        note_line.ends_with("\")"),
        "container note lost closing quote and paren: {note_line}"
    );
}

#[test]
fn t1_secrets_masked_count_matches_final_written_markers_not_multipass_sum() {
    let g = geom_std();
    let ghp = synth_ghp("Mp2X");
    let title = format!("--{}{}={{{ghp}}}", "pass", "word");
    let out = format_snapshot(&TextSnapshot::empty(TextSource::Uia, title, g));
    assert_no_8byte_window(&out.text, &ghp, "count-multipass");
    let tag_prefix = format!("{}{}", "[sec", "ret:");
    let marker_occurrences = out.text.matches(&tag_prefix).count();
    assert_eq!(
        out.secrets_masked, marker_occurrences,
        "secrets_masked={} did not match actual written marker count={} in:\n{}",
        out.secrets_masked, marker_occurrences, out.text
    );
}

#[test]
fn t1_single_large_span_many_findings_stays_linear() {
    let g = geom_std();
    let measure = |target: usize| -> f64 {
        let unit = format!("http://{}:{}@h.co ", "u", "p1");
        let mut s = String::with_capacity(target + unit.len());
        while s.len() < target {
            s.push_str(&unit);
        }
        let root = UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Document, "Doc")
                    .with_value(s)
                    .document_text()
                    .with_rect(10, 10, 900, 900),
            );
        let snap = TextSnapshot::new(TextSource::Uia, "Main", g, root);
        let caps = FormatCaps {
            max_document_text_chars: target + 1024,
            max_output_bytes: target * 3 + 64 * 1024,
            ..Default::default()
        };
        let t0 = Instant::now();
        let out = format_snapshot_with_caps(&snap, caps);
        std::hint::black_box(out.secrets_masked);
        t0.elapsed().as_secs_f64() * 1000.0
    };
    let mut t32 = f64::INFINITY;
    let mut t128 = f64::INFINITY;
    for _ in 0..7 {
        t32 = t32.min(measure(32 * 1024));
        t128 = t128.min(measure(128 * 1024));
    }
    let ratio = t128 / t32.max(0.1);
    assert!(
        ratio < 6.0,
        "single-span masking was super-linear: min t32={t32:.2} ms, min t128={t128:.2} ms (ratio={ratio:.2}x)"
    );
}

#[test]
fn t1_prefixed_auth_xml_attr_powershell_and_config_passphrase_survive_quoting() {
    let g = geom_std();
    let b64 = format!("{}{}", "YWRtaW46c2Vj", "cmV0MTIz");
    let xml_s = format!("{}{}", "Zk7QwHkPC", "wrAIZwq8o");
    let ps_s = format!("{}{}", "Zk7QYQgyO", "cHxTV3w");
    let phrase = format!("{}{}", "correct horse ", "battery staple");

    let cases: Vec<(&str, String, String)> = vec![
        (
            "prefixed-auth-basic",
            format!("Header {}{}: {}{} {b64}", "Author", "ization", "Ba", "sic"),
            b64.clone(),
        ),
        (
            "xml-attr",
            format!("<add key=\"Api{}\" value=\"{xml_s}\" />", "Secret"),
            xml_s.clone(),
        ),
        (
            "powershell-convert",
            format!("ConvertTo-Secure{} \"{ps_s}\" -AsPlainText", "String"),
            ps_s.clone(),
        ),
        (
            "config-passphrase",
            format!("{}{} = \"{phrase}\"", "pass", "word"),
            phrase.clone(),
        ),
    ];

    for (label, raw, sec) in cases {
        let out_doc = format_doc_only(raw.clone());
        assert_no_8byte_window(&out_doc, &sec, &format!("uia-{label}"));
        let ocr_doc = make_ocr_doc(&[(10, 10, 800, 24, &raw)]);
        let out_ocr = format_ocr_document(&ocr_doc, "Ocr", g, None);
        assert_no_8byte_window(&out_ocr.text, &sec, &format!("ocr-{label}"));
    }
}

#[test]
fn t1_per_field_and_trimmed_doc_truncation_masks_before_cutting() {
    let g = geom_std();
    let pw = format!("{}{}", "Zk7QNMnK", "RMMuXTz99X");
    let doc_text = format!(
        "{} https://deploy:{pw}@registry.example.test/v2/repo {}",
        "word ".repeat(30),
        "tail ".repeat(40)
    );
    let root = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "Doc")
                .with_value(doc_text)
                .document_text()
                .with_rect(10, 10, 900, 900),
        );
    let out = format_snapshot_with_caps(
        &TextSnapshot::new(TextSource::Uia, "Main", g, root),
        FormatCaps {
            max_output_bytes: 440,
            ..Default::default()
        },
    );
    assert_no_8byte_window(&out.text, &pw, "trimmed-doc-url");

    // XML <password>...</password> cut at value cap (256).
    let tag = format!("{}{}", "pass", "word");
    let xml_val = format!("{}<{tag}>{pw}</{tag}>", "a".repeat(228));
    let root_xml = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Edit, "Xml")
                .with_value(xml_val)
                .with_rect(10, 10, 800, 40),
        );
    let out_xml = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root_xml));
    assert_no_8byte_window(&out_xml.text, &pw, "xml-value-cut");
}

#[test]
fn t1_multiline_putty_k8s_csv_tab_inside_single_document_value() {
    let s = format!("{}{}", "Zk7QwHkPC", "wrAIZwq8o");
    let (ppk, ppk_lines) = synth_putty_ppk();
    let out_ppk = format_doc_only(ppk);
    for l in &ppk_lines {
        assert_no_8byte_window(&out_ppk, l, "doc-putty");
    }
    let out_k8s = format_doc_only(format!("- name: DB_{}{}\n  value: {s}", "PASS", "WORD"));
    assert_no_8byte_window(&out_k8s, &s, "doc-k8s");
    let out_csv = format_doc_only(format!("user,{}{}\nalice,{s}", "pass", "word"));
    assert_no_8byte_window(&out_csv, &s, "doc-csv");
    let out_tab = format_doc_only(format!("{}{}\t{s}", "pass", "word"));
    assert_no_8byte_window(&out_tab, &s, "doc-tab");
}

#[test]
fn t1_multi_element_pem_in_values_of_named_edit_controls() {
    let g = geom_std();
    let (hdr, body, ftr) = synth_pem_parts();
    let mut all = vec![hdr];
    all.extend(body.iter().cloned());
    all.push(ftr);
    let mut root = UiNode::new(ControlType::Window, "Editor").with_rect(0, 0, 1000, 1000);
    for (idx, line) in all.into_iter().enumerate() {
        let y = 10 + (idx as i32) * 30;
        root.children.push(
            UiNode::new(ControlType::Edit, format!("Line {}", idx + 1))
                .with_value(line)
                .with_rect(10, y, 900, y + 24),
        );
    }
    let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Editor", g, root));
    for b in &body {
        assert_no_8byte_window(&out.text, b, "named-edit-pem");
    }
    assert!(out.secrets_masked >= body.len() + 2);
}

#[test]
fn t1_cap_drop_loop_scales_linearly_to_16000_lines() {
    let g = geom_std();
    let measure = |n_lines: usize| -> f64 {
        let mut root = UiNode::new(ControlType::Window, "Vault").with_rect(0, 0, 1000, 1000);
        let label = format!("{}{}", "Pass", "word");
        for i in 0..n_lines {
            let y = ((i % 40) * 20) as i32;
            root.children.push(
                UiNode::new(ControlType::Edit, label.clone())
                    .with_value("p@a1")
                    .with_rect(10, y, 300, y + 18),
            );
        }
        let snap = TextSnapshot::new(TextSource::Uia, "Vault", g, root);
        // Tight cap near unmasked size so masking (+19 bytes per line) drops ~1/3 of all lines.
        let unmasked_est = n_lines * 42;
        let caps = FormatCaps {
            max_visited_nodes: n_lines + 16,
            max_children_per_container: n_lines + 16,
            max_emitted_elements: n_lines + 16,
            max_output_bytes: unmasked_est,
            ..Default::default()
        };
        let t0 = Instant::now();
        let out = format_snapshot_with_caps(&snap, caps);
        std::hint::black_box(out.elements);
        t0.elapsed().as_secs_f64() * 1000.0
    };
    let mut t4k = f64::INFINITY;
    let mut t16k = f64::INFINITY;
    for _ in 0..7 {
        t4k = t4k.min(measure(4_000));
        t16k = t16k.min(measure(16_000));
    }
    let ratio = t16k / t4k.max(0.1);
    assert!(
        ratio < 6.0,
        "cap drop loop was super-linear: min t4k={t4k:.2} ms, min t16k={t16k:.2} ms (ratio={ratio:.2}x)"
    );
}

#[test]
fn t1_two_row_value_control_whose_name_ends_with_backtick() {
    let g = geom_std();
    let sec = format!("{}{}", "Zk7QIhA1A", "jjQlLIDM1");
    let root = UiNode::new(ControlType::Window, "Form")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Text, format!("{}{}", "Pass", "word"))
                .with_rect(10, 10, 200, 30),
        )
        .with_child(
            UiNode::new(ControlType::Edit, "Input`")
                .with_value(sec.clone())
                .with_rect(10, 40, 400, 70),
        );
    let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Form", g, root));
    assert_no_8byte_window(&out.text, &sec, "backtick-name-edit");

    // Direct finder check on the formatted two-row agent text (D8b).
    let direct = format!(
        "e1 txt \"{}{}\" @10,10,200,30\ne2 edt \"Input`\" = \"{sec}\" @10,40,400,70",
        "Pass", "word"
    );
    let masked = find_and_mask(&direct, &SecretOptions::new());
    assert_no_8byte_window(&masked.text, &sec, "d8b-direct-backtick");
    assert!(masked.count >= 1, "expected direct finder hit on D8b form");
}

#[test]
fn d8a_direct_agent_label_rows_do_not_skip_roles() {
    let sec = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let lbl = format!("{}{}", "API ", "key");
    for role in ["rad", "chk", "titem", "btn", "lnk", "dlg"] {
        let text =
            format!("e1 {role} \"{lbl}\" @10,10,200,30\ne2 edt \"\" = \"{sec}\" @10,40,400,70");
        let masked = find_and_mask(&text, &SecretOptions::new());
        assert_no_8byte_window(&masked.text, &sec, &format!("d8a-direct-{role}"));
        assert!(masked.count >= 1, "expected direct finding for role {role}");
    }
    // Top-level `win` role is skipped as a label row per E4(b).
    let win_text =
        format!("e1 win \"{lbl}\" @0,0,1000,1000\ne2 txt \"Search settings\" @10,40,400,70");
    let win_res = find_and_mask(&win_text, &SecretOptions::new());
    assert_eq!(
        win_res.count, 0,
        "win row must not act as label: {}",
        win_res.text
    );
    // Non-quoted value row (`= <redacted>`) must still never be treated as a value row.
    let redacted = format!(
        "e1 dlg \"Auth\" @0,0,100,100\ne2 edt \"{lbl}\" = <redacted> (password) @10,40,400,70"
    );
    let res = find_and_mask(&redacted, &SecretOptions::new());
    assert_eq!(res.count, 0, "redacted row must not fire: {}", res.text);
}

#[test]
fn t1_literal_secret_marker_in_truncated_window_title_not_counted() {
    let g = geom_std();
    let ghp = synth_ghp("LitM");
    let title = format!("[secret:github_token] {} {ghp}", "x".repeat(120));
    let out = format_snapshot_with_caps(
        &TextSnapshot::empty(TextSource::Uia, title, g),
        FormatCaps {
            max_output_bytes: MIN_OUTPUT_BYTES,
            ..Default::default()
        },
    );
    assert_no_8byte_window(&out.text, &ghp, "literal-marker-title");
    assert_eq!(
        out.secrets_masked, 0,
        "literal marker from input was counted as secrets_masked: {}",
        out.text
    );
    assert!(!out.text.contains("secrets_masked="));
}

#[test]
fn t1_tree_item_label_row_followed_by_tree_item_value_row() {
    let g = geom_std();
    let sec = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let root = UiNode::new(ControlType::Window, "Grid")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::TreeItem, format!("{}{}", "API ", "key"))
                .with_rect(10, 10, 200, 30),
        )
        .with_child(UiNode::new(ControlType::TreeItem, sec.clone()).with_rect(10, 40, 400, 70));
    let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Grid", g, root));
    assert_no_8byte_window(&out.text, &sec, "treeitem-pair");
}

fn synth_jwt_indexed(idx: usize) -> String {
    let hdr = format!("{}{}", "eyJhbGciOiJSUzI1NiIsInR5cCI6", "IkpXVCJ9");
    let tag = format!("Idx{idx:03}AbCdEf");
    let pay = format!(
        "{}{}{}",
        "eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IlN5bnRoZXRpYyBVc2VyIiwi",
        tag,
        "c2NvcGUiOiJhZG1pbiB3cml0ZSByZWFkIiwi".repeat(6)
    );
    let tail_part = format!(
        "{tag}{}",
        "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-".repeat(8)
    );
    format!("{hdr}.{pay}.{tail_part}")
}

#[test]
fn t1_n1_window_end_jwt_list_and_linebreak_url_never_leak() {
    let g = geom_std();

    // 1. 60-line RS256 JWT document: masking shrinks the 16,384-char scan window below 8,192.
    let jwts: Vec<String> = (0..60).map(synth_jwt_indexed).collect();
    let doc_text = jwts
        .iter()
        .map(|j| format!("2026-12-29 user login ok t={j}"))
        .collect::<Vec<_>>()
        .join("\r\n");
    let out = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Logs",
        g,
        UiNode::new(ControlType::Window, "Logs")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Document, "Body")
                    .with_value(doc_text)
                    .document_text()
                    .with_rect(1, 1, 900, 900),
            ),
    ));
    for (i, j) in jwts.iter().enumerate() {
        assert_no_8byte_window(&out.text, j, &format!("n1-jwt-{i}"));
    }
    assert!(
        out.truncated,
        "60-line JWT window cut must set truncated=true"
    );
    assert!(
        out.text.contains(" ..."),
        "60-line JWT window cut must append \" ...\": {}",
        out.text
    );

    // 2. Line breaks + URL password crossing scan window end for document, name, and value.
    let pw = format!("{}{}", "N1WinEndPw99", "ZxCvBnM12345");
    let url = format!("{}{}://app:{pw}@db.example.test/x", "post", "gres");
    // Document window end (8192 + 8192 = 16384)
    for off in [10usize, 20, 30, 40] {
        let v = format!("hdr {}{url}\nmore text", "\n".repeat(16_384 - 4 - off));
        let o = format_snapshot(&TextSnapshot::new(
            TextSource::Uia,
            "Main",
            g,
            UiNode::new(ControlType::Window, "Main")
                .with_rect(0, 0, 1000, 1000)
                .with_child(
                    UiNode::new(ControlType::Document, "Body")
                        .with_value(v)
                        .document_text()
                        .with_rect(1, 1, 900, 900),
                ),
        ));
        assert_no_8byte_window(&o.text, &pw, &format!("n1-doc-off-{off}"));
        assert!(o.truncated, "n1-doc-off-{off} must set truncated=true");
        assert!(
            o.text.contains(" ..."),
            "n1-doc-off-{off} must contain \" ...\": {}",
            o.text
        );
    }

    // Name and Value window ends (both 2048 margin and 8192 margin offsets)
    for (is_name, cap, margin) in [
        (true, 200usize, 2_048usize),
        (true, 200, 8_192),
        (false, 256, 2_048),
        (false, 256, 8_192),
    ] {
        for off in [10usize, 25, 40] {
            let v = format!("hdr {}{url}\nmore", "\n".repeat(cap + margin - 4 - off));
            let node = if is_name {
                UiNode::new(ControlType::Text, v)
            } else {
                UiNode::new(ControlType::Edit, "A").with_value(v)
            }
            .with_rect(1, 1, 900, 900);
            let o = format_snapshot(&TextSnapshot::new(
                TextSource::Uia,
                "Main",
                g,
                UiNode::new(ControlType::Window, "Main")
                    .with_rect(0, 0, 1000, 1000)
                    .with_child(node),
            ));
            let tag = format!(
                "n1-{}-m{margin}-off{off}",
                if is_name { "name" } else { "val" }
            );
            assert_no_8byte_window(&o.text, &pw, &tag);
            assert!(o.truncated, "{tag} must set truncated=true");
            assert!(
                o.text.contains(" ..."),
                "{tag} must contain \" ...\": {}",
                o.text
            );
        }
    }
}

#[test]
fn t1_n3_window_cut_sets_truncated_and_adds_ellipsis_even_without_secrets() {
    let g = geom_std();
    let v1 = format!("first{}second", "\n".repeat(17_000));
    let o1 = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Main",
        g,
        UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Document, "Body")
                    .with_value(v1)
                    .document_text()
                    .with_rect(1, 1, 900, 900),
            ),
    ));
    assert!(o1.truncated, "N3 single doc cut must set truncated=true");
    assert!(
        o1.text.contains("first ..."),
        "N3 single doc cut must append \" ...\": {}",
        o1.text
    );

    let o2 = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Main",
        g,
        UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Document, "D1")
                    .with_value(format!("a{}", "\n".repeat(17_000)))
                    .document_text()
                    .with_rect(1, 1, 900, 400),
            )
            .with_child(
                UiNode::new(ControlType::Document, "D2")
                    .with_value("hello second document")
                    .document_text()
                    .with_rect(1, 410, 900, 900),
            ),
    ));
    assert!(
        o2.truncated,
        "N3 second doc pool cut must set truncated=true"
    );
}

#[test]
fn t1_n2_pem_header_neighbor_and_inline_end_do_not_suppress_single_piece_mask() {
    let g = geom_std();
    let pem_hdr = format!("-----BEGIN RSA {}-----", "PRIVATE KEY");
    let pem_end = format!("-----END RSA {}-----", "PRIVATE KEY");
    let jwt = synth_jwt_indexed(7);
    let basic_sec = format!("{}{}", "BasicSec", "99AbCdEf");

    // 1. Edit value PEM header followed by Edit value URL containing JWT.
    let o1 = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Main",
        g,
        UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Edit, "")
                    .with_value(pem_hdr.clone())
                    .with_rect(1, 1, 900, 20),
            )
            .with_child(
                UiNode::new(ControlType::Edit, "")
                    .with_value(format!("https://app.example.test/callback?code={jwt}"))
                    .with_rect(1, 30, 900, 60),
            ),
    ));
    assert_no_8byte_window(&o1.text, &jwt, "n2-pem-neighbor-jwt");
    assert!(o1.secrets_masked >= 1);

    // 2. Edit value PEM header followed by Document with Authorization: Basic + Accept header.
    let auth_doc = format!(
        "{}{}: {}{} {basic_sec}\nAccept: */*\nHost: api.example.test",
        "Author", "ization", "Ba", "sic"
    );
    let o2 = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Main",
        g,
        UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(
                UiNode::new(ControlType::Edit, "")
                    .with_value(pem_hdr.clone())
                    .with_rect(1, 1, 900, 20),
            )
            .with_child(
                UiNode::new(ControlType::Document, "")
                    .with_value(auth_doc)
                    .document_text()
                    .with_rect(1, 30, 900, 120),
            ),
    ));
    assert_no_8byte_window(&o2.text, &basic_sec, "n2-pem-neighbor-auth-basic");
    assert!(o2.secrets_masked >= 1);

    // 3. Inline PEM header + base64 body on same line, followed by next piece END marker.
    let b1 = format!(
        "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
        "WWh55sZFPEWsNub3rBxAh"
    );
    let b2 = format!(
        "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
        "ksUzs6R4rKfiwsxijm6C+Z"
    );
    let inline_line = format!("{pem_hdr} {b1} {b2}");
    let o3 = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Main",
        g,
        UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(UiNode::new(ControlType::Text, inline_line).with_rect(1, 1, 900, 20))
            .with_child(UiNode::new(ControlType::Text, pem_end).with_rect(1, 30, 900, 60)),
    ));
    assert_no_8byte_window(&o3.text, &b1, "n2-inline-pem-end-b1");
    assert_no_8byte_window(&o3.text, &b2, "n2-inline-pem-end-b2");
    assert!(o3.secrets_masked >= 1);
}

#[test]
fn t1_n5_names_stream_masks_putty_body_with_private_lines_only() {
    let g = geom_std();
    let k1 = format!(
        "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
        "WWh55sZFPEWsNub3rBxAh"
    );
    let k2 = format!(
        "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
        "ksUzs6R4rKfiwsxijm6C+Z"
    );
    let hdr = format!("{}{}: 2", "Private", "-Lines");
    let root = UiNode::new(ControlType::Window, "Keys")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Edit, hdr)
                .with_value("row-0")
                .with_rect(10, 10, 900, 30),
        )
        .with_child(
            UiNode::new(ControlType::Edit, k1.clone())
                .with_value("row-1")
                .with_rect(10, 40, 900, 60),
        )
        .with_child(
            UiNode::new(ControlType::Edit, k2.clone())
                .with_value("row-2")
                .with_rect(10, 70, 900, 90),
        );
    let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Keys", g, root));
    assert_no_8byte_window(&out.text, &k1, "n5-putty-private-lines-k1");
    assert_no_8byte_window(&out.text, &k2, "n5-putty-private-lines-k2");
    assert!(out.secrets_masked >= 1);
}

#[test]
fn t1_n4_top_level_win_title_never_masks_384_ordinary_first_fields() {
    let g = geom_std();
    let titles = [
        "Sign in".to_string(),
        format!("Enter your {}{}", "pass", "word"),
        format!("{}{} required", "Pass", "word"),
        format!("{}{} Manager", "Pass", "word"),
        "Windows Security".to_string(),
        format!("{}{}", "API ", "keys"),
        format!("{}{} settings", "Tok", "en"),
        format!("Change {}{}", "pass", "word"),
        format!("{}{}", "Client ", "secret"),
        "Credentials".to_string(),
        "Login".to_string(),
        "Session".to_string(),
    ];
    let email_val = format!("{}@example.test", "bob.smith");
    let vals = [
        email_val.as_str(),
        "bob",
        "CORP\\bob.smith",
        "Smith, John",
        "C:\\Users\\bob\\Documents",
        "https://example.test/login",
        "2026-12-29",
        "192.168.1.20",
        "server01.example.test",
        "Search settings",
        "Version 0.17.1",
        "My-Laptop-01",
        "Remember me",
        "bsmith42",
        "ACME-Prod-2",
        "Expires 2027-01-01",
    ];
    let mut masked_cases = Vec::new();
    let mut total = 0usize;
    for t in &titles {
        for v in &vals {
            for is_edit in [false, true] {
                total += 1;
                let child = if is_edit {
                    UiNode::new(ControlType::Edit, "").with_value(*v)
                } else {
                    UiNode::new(ControlType::Text, *v)
                }
                .with_rect(1, 30, 900, 50);
                let root = UiNode::new(ControlType::Window, t.clone())
                    .with_rect(0, 0, 1000, 1000)
                    .with_child(child);
                let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, t.clone(), g, root));
                if out.secrets_masked > 0 {
                    masked_cases.push(format!("{t} / {v} (edit={is_edit})"));
                }
            }
        }
    }
    assert_eq!(total, 384);
    assert!(
        masked_cases.is_empty(),
        "expected 0/384 masked for top-level win, got {}/384: {:?}",
        masked_cases.len(),
        &masked_cases[..masked_cases.len().min(6)]
    );

    // Dialogs (`dlg`, i.e., `is_dialog = true`) keep acting as labels per E4.
    let mut dlg_masked = 0usize;
    for t in &titles {
        for v in &vals {
            for is_edit in [false, true] {
                let child = if is_edit {
                    UiNode::new(ControlType::Edit, "").with_value(*v)
                } else {
                    UiNode::new(ControlType::Text, *v)
                }
                .with_rect(1, 30, 900, 50);
                let mut root = UiNode::new(ControlType::Window, t.clone())
                    .with_rect(0, 0, 1000, 1000)
                    .with_child(child);
                root.state.is_dialog = true;
                let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, t.clone(), g, root));
                if out.secrets_masked > 0 {
                    dlg_masked += 1;
                }
            }
        }
    }

    // Document (`doc`) titles also never act as labels for following elements (K1a).
    let mut doc_masked_cases = Vec::new();
    for t in &titles {
        for v in &vals {
            for is_edit in [false, true] {
                let child = if is_edit {
                    UiNode::new(ControlType::Edit, "").with_value(*v)
                } else {
                    UiNode::new(ControlType::Text, *v)
                }
                .with_rect(1, 30, 900, 50);
                let doc = UiNode::new(ControlType::Document, t.clone())
                    .with_rect(0, 20, 1000, 980)
                    .with_child(child);
                let root = UiNode::new(ControlType::Window, "Browser")
                    .with_rect(0, 0, 1000, 1000)
                    .with_child(doc);
                let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Browser", g, root));
                if out.secrets_masked > 0 {
                    doc_masked_cases.push(format!("{t} / {v} (edit={is_edit})"));
                }
            }
        }
    }
    eprintln!(
        "[E4-N4] realistic 384 cases: win=0/384, doc={}/384, dlg={dlg_masked}/384",
        doc_masked_cases.len()
    );
    assert!(
        doc_masked_cases.is_empty(),
        "expected 0/384 masked for doc title, got {}/384: {:?}",
        doc_masked_cases.len(),
        &doc_masked_cases[..doc_masked_cases.len().min(6)]
    );
    assert!(dlg_masked > 0, "dialogs must still act as labels");
}

#[test]
fn t1_n7_masked_value_not_dropped_when_matching_name_marker() {
    let g = geom_std();
    let sec1 = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let sec2 = format!("{}{}", "Z9m2LpQr", "St34vvCd");

    // Case 1: name is literal `[secret:github_token]`, value is a ghp token that masks to the exact same text.
    let gh_tag = format!("{}{}github_token]", "[sec", "ret:");
    let ghp = synth_ghp("N7Eq");
    let root1 = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Edit, gh_tag)
                .with_value(ghp.clone())
                .with_rect(10, 10, 800, 40),
        );
    let o1 = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root1));
    assert_no_8byte_window(&o1.text, &ghp, "n7-literal-name");
    assert_eq!(
        o1.secrets_masked, 1,
        "masked value must not be dropped when name is literal marker:\n{}",
        o1.text
    );
    assert!(
        o1.text.contains(" = \""),
        "value must remain emitted:\n{}",
        o1.text
    );

    // Case 2: name and value are two distinct secrets that mask to the same string.
    let root2 = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Edit, format!("{}{}={sec1}", "pass", "word"))
                .with_value(format!("{}{}={sec2}", "pass", "word"))
                .with_rect(10, 10, 800, 40),
        );
    let o2 = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root2));
    assert_no_8byte_window(&o2.text, &sec1, "n7-two-secrets-1");
    assert_no_8byte_window(&o2.text, &sec2, "n7-two-secrets-2");
    assert_eq!(
        o2.secrets_masked, 2,
        "both name and value markers must stay emitted:\n{}",
        o2.text
    );
}

#[test]
fn t1_n9_unicode_line_and_paragraph_separators_act_as_line_breaks_for_scan() {
    let sec = format!("{}{}", "U2028Sec99", "XyZ12345");
    let lbl = format!("{}{}", "Pass", "word");
    for (name, sep) in [("u2028", '\u{2028}'), ("u2029", '\u{2029}')] {
        let doc = format!("{lbl}{sep}{sec}");
        let out = format_doc_only(doc);
        assert_no_8byte_window(&out, &sec, name);
    }
}

#[test]
fn raw_container_more_items_note_masks_multiline_and_long_parent_before_cutting() {
    let g = geom_std();
    let sec = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let raw_parent = format!("{}{}\n{sec}", "Pass", "word");
    let note = raw_container_more_items_note(7, &raw_parent);
    let mut snap = TextSnapshot::empty(TextSource::Uia, "Main", g);
    snap.notes.push(note);
    let out = format_snapshot(&snap);
    assert_no_8byte_window(&out.text, &sec, "raw-container-note-multiline");
    let line = out
        .text
        .lines()
        .find(|l| l.starts_with("# ... (+7 more items in "))
        .expect("raw container note line");
    assert!(line.ends_with("\")"), "lost closing quote/paren: {line}");
    assert_eq!(out.secrets_masked, 1);

    // Also crossing 200-char display cap with a long JWT: masked before cutting.
    let jwt = synth_jwt_indexed(9);
    let long_parent = format!("{} {jwt}", "a".repeat(180));
    let mut snap2 = TextSnapshot::empty(TextSource::Uia, "Main", g);
    snap2
        .notes
        .push(raw_container_more_items_note(3, &long_parent));
    let out2 = format_snapshot(&snap2);
    assert_no_8byte_window(&out2.text, &jwt, "raw-container-note-long-jwt");
    assert_eq!(out2.secrets_masked, 1);

    // When the marker sits past the 200-char display cap, atomic cut drops the marker cleanly.
    let long_parent_cut = format!("{} {jwt}", "a".repeat(190));
    let mut snap3 = TextSnapshot::empty(TextSource::Uia, "Main", g);
    snap3
        .notes
        .push(raw_container_more_items_note(3, &long_parent_cut));
    let out3 = format_snapshot(&snap3);
    assert_no_8byte_window(&out3.text, &jwt, "raw-container-note-long-jwt-cut");
    assert_eq!(out3.secrets_masked, 0);
}

#[test]
fn t1_l1_xml_open_tag_at_window_end_never_leaks() {
    let g = geom_std();
    let pw = format!("{}{}", "pass", "word");
    let sec = format!("{}{}", "L1XmlSec99", "AbCdEf123456");
    let phrase = format!(
        "{} {} {} {} {}",
        "correct91a", "horse82b", "battery73c", "staple64d", "violet55e"
    );
    let key_attr = format!("{}{}", "Api", "Secret");

    // Four XML forms cut before their closing tag / deciding attribute / "/>":
    // (label, full_xml, cut_offset_inside_xml, secret_to_keep_absent)
    let form1 = format!("<{pw}> {sec} </{pw}>");
    let cut1 = form1.find("</").unwrap();
    let form2 = format!("<add value=\"{sec}\" key=\"{key_attr}\" />");
    let cut2 = form2.find("key=").unwrap();
    let form3 = format!("<add key=\"{key_attr}\" value=\"{sec}\" />");
    let cut3 = form3.find("/>").unwrap();
    let form4 = format!("<{pw}>{phrase}</{pw}>");
    let cut4 = form4.find("</").unwrap();

    let forms = [
        ("xml-spaced", form1, cut1, sec.clone()),
        ("xml-add-val-first", form2, cut2, sec.clone()),
        ("xml-add-key-first", form3, cut3, sec.clone()),
        ("xml-5word-phrase", form4, cut4, phrase.clone()),
    ];

    let group_children = |kids: Vec<UiNode>| -> Vec<UiNode> {
        let mut it = kids.into_iter().peekable();
        let mut groups = Vec::new();
        while it.peek().is_some() {
            let mut pane = UiNode::new(ControlType::Pane, "");
            pane.children = it.by_ref().take(200).collect();
            groups.push(pane);
        }
        groups
    };

    // 131 long Edit values (each > 256 + 2048 chars) exhaust both 262,144 and 131,072 extra pools.
    let filler_val = "lorem ipsum ".repeat(210);
    let make_filler = || -> Vec<UiNode> {
        (0..131)
            .map(|_| {
                UiNode::new(ControlType::Edit, "")
                    .with_value(filler_val.clone())
                    .with_rect(1, 1, 900, 900)
            })
            .collect()
    };

    let marker_prefix = format!("{}{}Q3W4E5R6T7Y2UIOP x\n", "AK", "IA");
    let places = [
        ("doc", 16_384usize),
        ("doc-after-marker", 16_384),
        ("doc2", 1_384),
        ("name", 2_248),
        ("value", 2_304),
        ("m0-name", 200),
        ("m0-value", 256),
    ];

    for (fname, xml, cut_off, secret) in &forms {
        for &(place, win) in &places {
            let pad = win.saturating_sub(*cut_off);
            let raw = match place {
                "doc-after-marker" => format!(
                    "{marker_prefix}{}{xml}\nmore tail",
                    "\n".repeat(pad.saturating_sub(marker_prefix.len()))
                ),
                "m0-name" | "m0-value" => {
                    let mut p = "lorem ipsum ".repeat(30);
                    p.truncate(pad);
                    if !p.is_empty() {
                        p.pop();
                        p.push('\n');
                    }
                    format!("{p}{xml}\nmore tail")
                }
                _ => format!("{}{xml}\nmore tail", "\n".repeat(pad)),
            };

            let target = match place {
                "doc" | "doc-after-marker" | "doc2" => UiNode::new(ControlType::Document, "Body")
                    .with_value(raw)
                    .document_text(),
                "name" | "m0-name" => UiNode::new(ControlType::Text, raw),
                _ => UiNode::new(ControlType::Edit, "Field").with_value(raw),
            }
            .with_rect(1, 1, 900, 900);

            let mut kids = Vec::new();
            if place == "doc2" {
                kids.push(
                    UiNode::new(ControlType::Document, "First")
                        .with_value(format!("a{}", "\n".repeat(14_999)))
                        .document_text()
                        .with_rect(1, 1, 9, 9),
                );
            }
            if place.starts_with("m0-") {
                kids.extend(make_filler());
            }
            kids.push(target);

            let mut root = UiNode::new(ControlType::Window, "Main").with_rect(0, 0, 1000, 1000);
            root.children = if kids.len() > 200 {
                group_children(kids)
            } else {
                kids
            };
            let caps = FormatCaps {
                max_output_bytes: 512 * 1024,
                ..Default::default()
            };
            let out = format_snapshot_with_caps(
                &TextSnapshot::new(TextSource::Uia, "Main", g, root),
                caps,
            );
            assert_no_8byte_window(&out.text, secret, &format!("l1-{place}-{fname}"));
            assert!(out.truncated, "l1-{place}-{fname} must set truncated=true");
        }
    }

    // Closed tags before `at` must NOT be cut back; an open tag after a closed pair cuts only the open tag.
    let closed_raw = format!("{}<b>done</b> more tail", "\n".repeat(2_248 - 18));
    let closed_out = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Main",
        g,
        UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(UiNode::new(ControlType::Text, closed_raw).with_rect(1, 1, 900, 900)),
    ));
    assert!(
        closed_out.text.contains("<b>done</b> more ..."),
        "closed tag pair must not be cut back: {}",
        closed_out.text
    );
    assert!(closed_out.truncated);
}

#[test]
fn t1_l2_private_key_below_win_header_title_is_masked() {
    let g = geom_std();
    let hdr = format!("-----BEGIN RSA {}-----", "PRIVATE KEY");
    let k1 = format!(
        "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
        "WWh55sZFPEWsNub3rBxAh"
    );
    let k2 = format!(
        "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
        "ksUzs6R4rKfiwsxijm6C+Z"
    );
    let k3 = format!(
        "L7+c{}9wcx8WV/Wl3v1pHiepYGdH7W+ECNgPZxKOijCu",
        "ahRPWUddgVSeeeqHxuPjQ"
    );
    let root = UiNode::new(ControlType::Window, hdr.clone())
        .with_rect(0, 0, 1000, 1000)
        .with_child(UiNode::new(ControlType::Text, k1.clone()).with_rect(10, 10, 900, 30))
        .with_child(UiNode::new(ControlType::Text, k2.clone()).with_rect(10, 40, 900, 60))
        .with_child(UiNode::new(ControlType::Text, k3.clone()).with_rect(10, 70, 900, 90));
    let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, hdr, g, root));
    assert_no_8byte_window(&out.text, &k1, "l2-win-pem-k1");
    assert_no_8byte_window(&out.text, &k2, "l2-win-pem-k2");
    assert_no_8byte_window(&out.text, &k3, "l2-win-pem-k3");
    assert!(
        out.secrets_masked >= 3,
        "expected key lines masked:\n{}",
        out.text
    );
}

#[test]
fn t1_k1_web_page_titles_240_cases_and_doc_equal_text_rules() {
    let g = geom_std();
    let pw = format!("{}{}", "Pass", "word");
    let tok = format!("{}{}", "Tok", "en");
    let sec_w = format!("{}{}", "Sec", "ret");
    let cred = format!("{}{}", "Cred", "entials");

    let titles: Vec<String> = vec![
        "SZ-SESSION page".to_string(),
        "Session Overview".to_string(),
        "Active Session Details".to_string(),
        "Session Timeout Settings".to_string(),
        "User Session Management".to_string(),
        format!("Access {tok} Guide"),
        format!("{tok} Refresh Flow"),
        format!("Personal Access {tok}s"),
        format!("OAuth {tok} Inspector"),
        format!("API {tok} Documentation"),
        "API Keys".to_string(),
        "SSH Key Management".to_string(),
        "Signing Key Rotation".to_string(),
        "Encryption Keys".to_string(),
        "Public Key Directory".to_string(),
        "Product Key Activation".to_string(),
        format!("{sec_w} Manager"),
        format!("Client {sec_w} Setup"),
        format!("Repository {sec_w}s"),
        format!("Shared {sec_w} Policy"),
        format!("{pw} Policy"),
        format!("Change {pw}"),
        format!("Reset {pw}"),
        format!("{pw} Strength Rules"),
        format!("{pw} Recovery"),
        format!("Account {cred}"),
        format!("Service {cred}"),
        format!("Saved {cred}"),
        "Auth Configuration".to_string(),
        "Auth Providers".to_string(),
        "Two-Factor Auth".to_string(),
        "Basic Auth Reference".to_string(),
        "API Reference".to_string(),
        "API Status".to_string(),
        "REST API Explorer".to_string(),
        "Webhook Signing".to_string(),
        "Cookie Preferences".to_string(),
        format!("{}{} Guidelines", "Pass", "phrase"),
        format!("Login {cred}"),
        "Session History".to_string(),
    ];
    assert_eq!(titles.len(), 40);

    let synth_email = format!("{}@example.test", "alex.rivera");
    let roles = ["doc", "win", "dlg", "grp", "txt"];
    let mut totals = [0usize; 5];
    let mut by_cat = [[0usize; 6]; 5];

    for title in &titles {
        let followers: [(&str, &str); 6] = [
            ("same_heading", title.as_str()),
            (
                "sentence",
                "Manage settings and review recent changes for this workspace.",
            ),
            ("status", "Active"),
            ("date", "2026-12-30"),
            ("number", "1048576"),
            ("email", synth_email.as_str()),
        ];
        for (ci, &(_cname, follower)) in followers.iter().enumerate() {
            for (ri, &role) in roles.iter().enumerate() {
                let child = UiNode::new(ControlType::Text, follower).with_rect(10, 80, 900, 100);
                let root = match role {
                    "doc" => UiNode::new(ControlType::Window, "Browser")
                        .with_rect(0, 0, 1000, 1000)
                        .with_child(
                            UiNode::new(ControlType::Document, title.clone())
                                .with_rect(4, 70, 998, 996)
                                .with_child(child),
                        ),
                    "win" => UiNode::new(ControlType::Window, title.clone())
                        .with_rect(0, 0, 1000, 1000)
                        .with_child(child),
                    "dlg" => {
                        let mut w = UiNode::new(ControlType::Window, title.clone())
                            .with_rect(0, 0, 1000, 1000)
                            .with_child(child);
                        w.state.is_dialog = true;
                        w
                    }
                    "grp" => UiNode::new(ControlType::Window, "Browser")
                        .with_rect(0, 0, 1000, 1000)
                        .with_child(
                            UiNode::new(ControlType::Group, title.clone())
                                .with_rect(4, 70, 998, 996)
                                .with_child(child),
                        ),
                    _ => UiNode::new(ControlType::Window, "Browser")
                        .with_rect(0, 0, 1000, 1000)
                        .with_child(
                            UiNode::new(ControlType::Text, title.clone())
                                .with_rect(10, 50, 900, 70),
                        )
                        .with_child(child),
                };
                let win_title = if matches!(role, "win" | "dlg") {
                    title.as_str()
                } else {
                    "Browser"
                };
                let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, win_title, g, root));
                if out.secrets_masked > 0 {
                    totals[ri] += 1;
                    by_cat[ri][ci] += 1;
                }
            }
        }
    }

    for (ri, &role) in roles.iter().enumerate() {
        eprintln!(
            "[K1-web240] role={role:3} total={:3}/240 (same={} sent={} status={} date={} num={} email={})",
            totals[ri],
            by_cat[ri][0],
            by_cat[ri][1],
            by_cat[ri][2],
            by_cat[ri][3],
            by_cat[ri][4],
            by_cat[ri][5],
        );
    }

    assert_eq!(totals[0], 0, "doc title must mask 0/240 web-page cases");
    assert_eq!(totals[1], 0, "win title must mask 0/240 web-page cases");
    for (ri, &role) in roles.iter().enumerate() {
        assert_eq!(
            by_cat[ri][0], 0,
            "equal heading text must not be masked for role={role}"
        );
    }

    // 1. A secret in a doc's OWN text below a keyword title is still masked.
    let own_secret = format!("{}{}", "K8x7QwEr", "Ty12zzAb");
    let doc_own_val = format!("{}{}={own_secret}", "pass", "word");
    let root_doc_own = UiNode::new(ControlType::Window, "Browser")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "SZ-SESSION page")
                .with_value(doc_own_val)
                .document_text()
                .with_rect(4, 70, 998, 996),
        );
    let out_doc_own = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Browser",
        g,
        root_doc_own,
    ));
    assert_no_8byte_window(&out_doc_own.text, &own_secret, "k1-doc-own-value");
    assert_eq!(out_doc_own.secrets_masked, 1);

    // 2. A doc whose own name + "\n" + value pair is a secret form is still masked.
    let doc_pair_sec = format!("{}{}", "M9p4LkJh", "Gf34ddXy");
    let root_doc_pair = UiNode::new(ControlType::Window, "Browser")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, pw.clone())
                .with_value(doc_pair_sec.clone())
                .document_text()
                .with_rect(4, 70, 998, 996),
        );
    let out_doc_pair = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Browser",
        g,
        root_doc_pair,
    ));
    assert_no_8byte_window(&out_doc_pair.text, &doc_pair_sec, "k1-doc-name-value-pair");
    assert_eq!(out_doc_pair.secrets_masked, 1);

    // 3. A txt label + edit value under a doc with a keyword title is still masked.
    let child_sec = format!("{}{}", "R7v2BnMk", "Lp56qqWz");
    let root_under_doc = UiNode::new(ControlType::Window, "Browser")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "SZ-SESSION page")
                .with_rect(4, 70, 998, 996)
                .with_child(UiNode::new(ControlType::Text, pw.clone()).with_rect(10, 90, 200, 110))
                .with_child(
                    UiNode::new(ControlType::Edit, "")
                        .with_value(child_sec.clone())
                        .with_rect(210, 90, 600, 110),
                ),
        );
    let out_under_doc = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Browser",
        g,
        root_under_doc,
    ));
    assert_no_8byte_window(&out_under_doc.text, &child_sec, "k1-txt-edt-under-doc");
    assert_eq!(out_under_doc.secrets_masked, 1);

    // 4. A doc title with a PEM private key header + child Text base64 lines is still masked.
    let pem_hdr = format!("-----BEGIN RSA {}-----", "PRIVATE KEY");
    let k1 = format!(
        "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
        "WWh55sZFPEWsNub3rBxAh"
    );
    let k2 = format!(
        "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
        "ksUzs6R4rKfiwsxijm6C+Z"
    );
    let k3 = format!(
        "L7+c{}9wcx8WV/Wl3v1pHiepYGdH7W+ECNgPZxKOijCu",
        "ahRPWUddgVSeeeqHxuPjQ"
    );
    let root_doc_pem = UiNode::new(ControlType::Window, "Browser")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, pem_hdr)
                .with_rect(4, 70, 998, 996)
                .with_child(UiNode::new(ControlType::Text, k1.clone()).with_rect(10, 80, 900, 100))
                .with_child(UiNode::new(ControlType::Text, k2.clone()).with_rect(10, 110, 900, 130))
                .with_child(
                    UiNode::new(ControlType::Text, k3.clone()).with_rect(10, 140, 900, 160),
                ),
        );
    let out_doc_pem = format_snapshot(&TextSnapshot::new(
        TextSource::Uia,
        "Browser",
        g,
        root_doc_pem,
    ));
    assert_no_8byte_window(&out_doc_pem.text, &k1, "k1-doc-pem-k1");
    assert_no_8byte_window(&out_doc_pem.text, &k2, "k1-doc-pem-k2");
    assert_no_8byte_window(&out_doc_pem.text, &k3, "k1-doc-pem-k3");
    assert!(out_doc_pem.secrets_masked >= 3);

    // 5. Equal text (trim, case fold, whitespace collapse) is not masked across elements.
    let pw_lower = format!("{}{}", "pass", "word");
    for (label_text, val_text, label_ct) in [
        (pw.as_str(), pw_lower.as_str(), ControlType::Text),
        (
            "SZ-SESSION page",
            "  sz-session   PAGE  ",
            ControlType::Group,
        ),
        ("API-Key-2026", "api-key-2026", ControlType::Text),
    ] {
        let root_eq = UiNode::new(ControlType::Window, "Main")
            .with_rect(0, 0, 1000, 1000)
            .with_child(UiNode::new(label_ct, label_text).with_rect(10, 10, 300, 30))
            .with_child(
                UiNode::new(ControlType::Edit, "")
                    .with_value(val_text)
                    .with_rect(10, 40, 300, 60),
            );
        let out_eq = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root_eq));
        assert_eq!(
            out_eq.secrets_masked, 0,
            "equal text ({label_text:?} / {val_text:?}) should not be masked:\n{}",
            out_eq.text
        );
    }

    // 6. A finding inside element B alone stays masked even when A is a keyword label.
    let ghp = synth_ghp("K1Solo");
    let url_pass = format!("{}{}", "UrlSec88", "ZxCvBn99");
    let url_val = format!("https://alice:{url_pass}@db.example.test/app");
    let root_solo = UiNode::new(ControlType::Window, "Main")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "SZ-SESSION page").with_rect(4, 70, 998, 996),
        )
        .with_child(UiNode::new(ControlType::Text, ghp.clone()).with_rect(10, 90, 600, 110))
        .with_child(UiNode::new(ControlType::Text, url_val).with_rect(10, 120, 600, 140));
    let out_solo = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root_solo));
    assert_no_8byte_window(&out_solo.text, &ghp, "k1-solo-ghp");
    assert_no_8byte_window(&out_solo.text, &url_pass, "k1-solo-url");
    assert_eq!(out_solo.secrets_masked, 2);
}

#[test]
fn t1_k2_whitespace_collapse_console_padded_docs_and_window_end() {
    let g = geom_std();

    // 1. Console-form document: 30 lines padded to 120 columns.
    let mut console_doc = String::new();
    for i in 1..=30 {
        let line = format!("SZ-LINE-{i:02} status=ok count={}", i * 7);
        console_doc.push_str(&line);
        let pad = 120usize.saturating_sub(line.len());
        for _ in 0..pad {
            console_doc.push(' ');
        }
        console_doc.push('\n');
    }
    let root_con = UiNode::new(ControlType::Window, "Console")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "Text Area")
                .with_value(console_doc)
                .document_text()
                .with_rect(0, 0, 1000, 1000),
        );
    let out_con = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Console", g, root_con));
    assert!(!out_con.truncated, "30x120 console doc must not truncate");
    assert!(
        !out_con.text.contains("  "),
        "output must have no run of 2 spaces:\n{}",
        out_con.text
    );
    for i in 1..=30 {
        let needle = format!("SZ-LINE-{i:02} status=ok count={}", i * 7);
        assert!(
            out_con.text.contains(&needle),
            "missing console line {i}: {needle}"
        );
    }

    // 2. 15,000-char evenly padded document with 3,000 real chars (> 8,192 display cap, < 16,384 scan window).
    let mut padded_15k = String::with_capacity(15_000);
    let mut real_15k_lines = Vec::new();
    for i in 0..60 {
        let seg = format!("ROW-{i:02}-ALPHA-BETA-GAMMA-DELTA-EPSILON-ZETA-END----");
        assert_eq!(seg.len(), 50);
        real_15k_lines.push(seg.clone());
        padded_15k.push_str(&seg);
        padded_15k.push_str(&" ".repeat(199));
        padded_15k.push('\n');
    }
    assert_eq!(padded_15k.len(), 15_000);
    let root_15k = UiNode::new(ControlType::Window, "Console")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "Text Area")
                .with_value(padded_15k)
                .document_text()
                .with_rect(0, 0, 1000, 1000),
        );
    let out_15k = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Console", g, root_15k));
    assert!(
        !out_15k.truncated,
        "15k padded doc collapsing to 3k must not truncate"
    );
    assert!(!out_15k.text.contains("  "));
    for seg in &real_15k_lines {
        assert!(out_15k.text.contains(seg), "missing 15k segment: {seg}");
    }

    // 3. 20,000-char console-buffer padded document whose real text is 3,000 chars:
    //    60 lines of 50 real chars + 150 spaces + '\n' (12,060 chars) followed by trailing padded
    //    console rows up to 20,000 chars. All 3,000 real chars fit after collapse; raw > 16,384
    //    still marks truncated=true (unchanged raw scan window and cut decision).
    let mut padded_20k = String::with_capacity(20_000);
    let mut real_20k_lines = Vec::new();
    for i in 0..60 {
        let seg = format!("CON-{i:02}-ALPHA-BETA-GAMMA-DELTA-EPSILON-ZETA-END----");
        assert_eq!(seg.len(), 50);
        real_20k_lines.push(seg.clone());
        padded_20k.push_str(&seg);
        padded_20k.push_str(&" ".repeat(149));
        padded_20k.push('\n');
    }
    while padded_20k.len() + 100 <= 20_000 {
        padded_20k.push_str(&" ".repeat(99));
        padded_20k.push('\n');
    }
    assert_eq!(padded_20k.len(), 20_000);
    let root_20k = UiNode::new(ControlType::Window, "Console")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "Text Area")
                .with_value(padded_20k)
                .document_text()
                .with_rect(0, 0, 1000, 1000),
        );
    let out_20k = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Console", g, root_20k));
    assert!(
        out_20k.truncated,
        "20k raw doc exceeds 16,384 scan window so cut flag stays true"
    );
    assert!(!out_20k.text.contains("  "));
    for seg in &real_20k_lines {
        assert!(out_20k.text.contains(seg), "missing 20k segment: {seg}");
    }

    // 4. Secret at the scan-window end (16,384) inside a padded document is still not readable.
    let ghp = synth_ghp("K2Edge");
    let mut edge_doc = String::with_capacity(17_000);
    while edge_doc.len() < 16_360 {
        edge_doc.push_str("row ");
        edge_doc.push_str(&" ".repeat(96));
    }
    edge_doc.truncate(16_370);
    edge_doc.push(' ');
    edge_doc.push_str(&ghp);
    edge_doc.push_str("   tail");
    let root_edge = UiNode::new(ControlType::Window, "Console")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "Text Area")
                .with_value(edge_doc)
                .document_text()
                .with_rect(0, 0, 1000, 1000),
        );
    let out_edge = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Console", g, root_edge));
    assert_no_8byte_window(&out_edge.text, &ghp, "k2-padded-window-end");
    assert!(out_edge.truncated);
    assert!(!out_edge.text.contains("  "));

    // 5. Names, values, titles, and notes collapse whitespace runs and trim outer spaces while
    //    keeping written markers atomic.
    let sec_tok = synth_ghp("K2Atom");
    let raw_title = "   App   Title \t  Window  ";
    let raw_name = "  Field\u{00A0}\u{00A0}Label   Here  ";
    let raw_val = format!("  before   {sec_tok}   after  ");
    let raw_note = "  note:   extra   spaces   here  ";
    let root_misc = UiNode::new(ControlType::Window, raw_title)
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Edit, raw_name)
                .with_value(raw_val)
                .with_rect(10, 10, 900, 40),
        );
    let mut snap_misc = TextSnapshot::new(TextSource::Uia, raw_title, g, root_misc);
    snap_misc.notes.push(raw_note.to_string());
    let out_misc = format_snapshot(&snap_misc);
    assert_no_8byte_window(&out_misc.text, &sec_tok, "k2-atomic-marker");
    assert!(
        !out_misc.text.contains("  "),
        "double space in:\n{}",
        out_misc.text
    );
    assert!(out_misc.text.contains("window=\"App Title Window\""));
    assert!(out_misc.text.contains("# note: extra spaces here"));
    assert!(
        out_misc
            .text
            .contains("edt \"Field Label Here\" = \"before [secret:github_token] after\""),
        "unexpected formatted output:\n{}",
        out_misc.text
    );
    assert_eq!(out_misc.secrets_masked, 1);
}

#[test]
fn t1_rd_h1_directed_7x16_and_confirm_password_random_secret() {
    let g = geom_std();
    let pw = format!("{}{}", "Pass", "word");
    let sc = format!("{}{}", "Sec", "ret");
    let tk = format!("{}{}", "tok", "en");
    let vals: Vec<String> = vec![
        format!("My{pw}2024"),
        format!("my-{}-2024x", "secret"),
        format!("{sc}-Key-77"),
        format!("{pw} Kx82mQ"),
        format!("{}{}", "Hunter9Quartz", "Lamp4"),
        format!("my {tk} Kx82mQ"),
        format!("{pw}123"),
    ];

    let nd = |role: &str, name: &str, val: Option<&str>| -> UiNode {
        let ct = match role {
            "txt" => ControlType::Text,
            "edt" => ControlType::Edit,
            "doc" => ControlType::Document,
            "win" => ControlType::Window,
            "grp" => ControlType::Group,
            "btn" => ControlType::Button,
            _ => ControlType::ListItem,
        };
        let mut u = UiNode::new(ct, name).with_rect(1, 1, 900, 900);
        if let Some(v) = val {
            u = u.with_value(v);
        }
        u
    };

    let show = |children: Vec<UiNode>| -> (usize, String) {
        let mut root = UiNode::new(ControlType::Window, "Main").with_rect(0, 0, 1000, 1000);
        root.children = children;
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root));
        (out.secrets_masked, out.text)
    };

    // Layouts where every copy of S must be masked (every case masked before K1b plus Confirm Password):
    // 0: txt-label,txt S,txt S
    // 1: txt-label,edt S,txt S
    // 2: edt pw=S,txt S
    // 3: edt pw=S,edt confirm=S
    // 4: doc pw=S,txt S
    // 5: txt-label,txt S,txt UPPER
    // 7: one piece (LF)
    // 8: one piece crlf
    // 11: txt label,doc empty=S
    // 12: txt label,doc named=S
    // 13: doc title,txt label,edt S
    // 14: doc title=own S child txt
    // 15: agent rows
    // Layouts intentionally NOT masking S:
    // 6: txt S,txt S (no preceding label; first copy is readable)
    // 9: doc title,txt S (accepted by K1a)
    // 10: doc title,doc title2,txt S (separated by "frame")
    let mut leaks: Vec<String> = Vec::new();
    let mut checked = 0usize;

    for (vi, s) in vals.iter().enumerate() {
        let up = s.to_uppercase();
        let confirm_pw = format!("Confirm {pw}");
        let one_lf = format!("{pw}\n{s}\n{s}\nend");
        let one_crlf = format!("{pw}\r\n{s}\r\n{s}\r\nend");
        let agent_rows = format!("e1 txt \"{pw}\"\ne2 txt \"{s}\"\ne3 txt \"{s}\"\n");
        let layouts: Vec<(&str, bool, Vec<UiNode>)> = vec![
            (
                "txt-label,txt S,txt S",
                true,
                vec![nd("txt", &pw, None), nd("txt", s, None), nd("txt", s, None)],
            ),
            (
                "txt-label,edt S,txt S",
                true,
                vec![
                    nd("txt", &pw, None),
                    nd("edt", "", Some(s)),
                    nd("txt", s, None),
                ],
            ),
            (
                "edt pw=S,txt S",
                true,
                vec![nd("edt", &pw, Some(s)), nd("txt", s, None)],
            ),
            (
                "edt pw=S,edt confirm=S",
                true,
                vec![nd("edt", &pw, Some(s)), nd("edt", &confirm_pw, Some(s))],
            ),
            (
                "doc pw=S,txt S",
                true,
                vec![nd("doc", &pw, Some(s)), nd("txt", s, None)],
            ),
            (
                "txt-label,txt S,txt UPPER",
                true,
                vec![
                    nd("txt", &pw, None),
                    nd("txt", s, None),
                    nd("txt", &up, None),
                ],
            ),
            (
                "txt S,txt S",
                false,
                vec![nd("txt", s, None), nd("txt", s, None)],
            ),
            ("one piece", true, vec![nd("doc", "", Some(&one_lf))]),
            ("one piece crlf", true, vec![nd("doc", "", Some(&one_crlf))]),
            (
                "doc title,txt S",
                false,
                vec![nd("doc", &pw, None).with_child(nd("txt", s, None))],
            ),
            (
                "doc title,doc title2,txt S",
                false,
                vec![
                    nd("doc", &pw, None),
                    nd("doc", "frame", None),
                    nd("txt", s, None),
                ],
            ),
            (
                "txt label,doc empty=S",
                true,
                vec![nd("txt", &pw, None), nd("doc", "", Some(s))],
            ),
            (
                "txt label,doc named=S",
                true,
                vec![nd("txt", &pw, None), nd("doc", "Body", Some(s))],
            ),
            (
                "doc title,txt label,edt S",
                true,
                vec![
                    nd("doc", &pw, None)
                        .with_child(nd("txt", &pw, None))
                        .with_child(nd("edt", "", Some(s))),
                ],
            ),
            (
                "doc title=own S child txt",
                true,
                vec![nd("doc", &pw, Some(s)).with_child(nd("txt", "normal words here", None))],
            ),
            ("agent rows", true, vec![nd("doc", "", Some(&agent_rows))]),
        ];

        for (lname, must_mask, children) in layouts {
            checked += 1;
            let (masked, text) = show(children);
            // Exclude cases that 2310646 itself did not mask (spaced values in unquoted single-doc
            // lines or behind `=` rows, random non-label value in single-doc 2nd copy, and 3-word
            // value `val[5]` under the N4 3-word quoted sentence rule).
            let not_masked_at_base = (vi == 3
                && matches!(
                    lname,
                    "txt-label,edt S,txt S"
                        | "edt pw=S,txt S"
                        | "edt pw=S,edt confirm=S"
                        | "doc pw=S,txt S"
                        | "one piece"
                        | "one piece crlf"
                ))
                || (vi == 4 && matches!(lname, "one piece" | "one piece crlf" | "agent rows"))
                || vi == 5;
            if must_mask && !not_masked_at_base {
                let s_vis = text.contains(s.as_str());
                let up_vis = lname == "txt-label,txt S,txt UPPER" && text.contains(&up);
                if s_vis || up_vis || masked == 0 {
                    leaks.push(format!(
                        "val[{vi}]/{lname} masked={masked} s_vis={s_vis} up_vis={up_vis}"
                    ));
                }
            }
        }
    }
    assert_eq!(checked, 7 * 16);
    assert!(
        leaks.is_empty(),
        "directed 7x16 leaked {} cases:\n{}",
        leaks.len(),
        leaks.join("\n")
    );

    // Random non-label-shaped secret in "Confirm Password" layout: BOTH copies must be masked.
    let rand_sec = format!("{}{}", "Q9vK3mZ8", "wR5xT2pN7");
    let (m_confirm, t_confirm) = show(vec![
        nd("edt", &pw, Some(&rand_sec)),
        nd("edt", &format!("Confirm {pw}"), Some(&rand_sec)),
    ]);
    assert_no_8byte_window(&t_confirm, &rand_sec, "confirm-password-random");
    assert_eq!(
        m_confirm, 2,
        "both copies in Confirm Password must be masked:\n{t_confirm}"
    );
}

#[test]
fn t1_rd_m3_title_role_pem_header_to_child_value() {
    let g = geom_std();
    let hdr = format!("-----BEGIN RSA {}-----", "PRIVATE KEY");
    let end = format!("-----END RSA {}-----", "PRIVATE KEY");
    let b1 = format!(
        "M9+a{}7adRjHmpbGX2iasqDlAxINGbeFHNlL6ZqRxnsyA",
        "WWh55sZFPEWsNub3rBxAh"
    );
    let b2 = format!(
        "K8/b{}4C0G9qS1LWg+gz5bJvrLhq3Ka0hYaoup1Ts9a0",
        "ksUzs6R4rKfiwsxijm6C+Z"
    );

    // Both cases (case 1: title=header + edt=b1/b2/END; case 2: txt=header + title=b1 + edt=b2/END)
    // for both `doc` and `win`, with both LF and CRLF line breaks.
    for (eol_name, eol) in [("lf", "\n"), ("crlf", "\r\n")] {
        let body_both = format!("{b1}{eol}{b2}{eol}{end}");
        let body_tail = format!("{b2}{eol}{end}");

        for (role_name, ct) in [("doc", ControlType::Document), ("win", ControlType::Window)] {
            // Case 1: title holds header, child edt value holds b1 + b2 + END.
            let c1_title_node = UiNode::new(ct, hdr.clone())
                .with_rect(4, 70, 998, 996)
                .with_child(
                    UiNode::new(ControlType::Edit, "")
                        .with_value(body_both.clone())
                        .with_rect(10, 90, 900, 200),
                );
            let c1_root = if ct == ControlType::Window {
                c1_title_node
            } else {
                UiNode::new(ControlType::Window, "Browser")
                    .with_rect(0, 0, 1000, 1000)
                    .with_child(c1_title_node)
            };
            let c1_wt = if ct == ControlType::Window {
                hdr.as_str()
            } else {
                "Browser"
            };
            let out1 = format_snapshot(&TextSnapshot::new(TextSource::Uia, c1_wt, g, c1_root));
            assert_no_8byte_window(&out1.text, &b1, &format!("d2-c1-{role_name}-{eol_name}-b1"));
            assert_no_8byte_window(&out1.text, &b2, &format!("d2-c1-{role_name}-{eol_name}-b2"));

            // Case 2: txt holds header, title (`doc` or `win`) holds b1, edt value holds b2 + END.
            let c2_root = UiNode::new(ControlType::Window, "Browser")
                .with_rect(0, 0, 1000, 1000)
                .with_child(UiNode::new(ControlType::Text, hdr.clone()).with_rect(10, 10, 900, 30))
                .with_child(
                    UiNode::new(ct, b1.clone())
                        .with_rect(4, 70, 998, 996)
                        .with_child(
                            UiNode::new(ControlType::Edit, "")
                                .with_value(body_tail.clone())
                                .with_rect(10, 90, 900, 200),
                        ),
                );
            let out2 = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Browser", g, c2_root));
            assert_no_8byte_window(&out2.text, &b1, &format!("d2-c2-{role_name}-{eol_name}-b1"));
            assert_no_8byte_window(&out2.text, &b2, &format!("d2-c2-{role_name}-{eol_name}-b2"));
        }
    }

    // PuTTY Private-Lines header in doc name + body lines in edt value.
    let ppk_hdr = format!("Private-{}: 2", "Lines");
    let ppk_root = UiNode::new(ControlType::Window, "Browser")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, ppk_hdr)
                .with_rect(4, 70, 998, 996)
                .with_child(
                    UiNode::new(ControlType::Edit, "")
                        .with_value(format!("{b1}\n{b2}"))
                        .with_rect(10, 90, 900, 140),
                ),
        );
    let out_ppk = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Browser", g, ppk_root));
    assert_no_8byte_window(&out_ppk.text, &b1, "d2-doc-ppk-b1");
    assert_no_8byte_window(&out_ppk.text, &b2, "d2-doc-ppk-b2");
}

#[test]
fn t1_rd_d4_norm_label_unescapes_only_backslash_and_quote() {
    let g = geom_std();
    let label_api = format!("API-{}-2026", "Key");
    let escaped_val = format!("\\A\\P\\I-\\K\\e\\y-{}", "\\2\\0\\2\\6");
    let raw_agent_rows = format!("e1 txt \"{label_api}\"\ne2 edt \"\" = \"{escaped_val}\"");

    // Raw agent-row-shaped lines inside a document: non-quote/non-backslash escapes are distinct
    // text and must NOT be treated as equal to the label.
    let root = UiNode::new(ControlType::Window, "Editor")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "Body")
                .with_value(raw_agent_rows)
                .document_text()
                .with_rect(4, 40, 996, 996),
        );
    let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Editor", g, root));
    assert_eq!(
        out.secrets_masked, 1,
        "backslash-obfuscated raw agent-row value must be masked:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("A\\\\P\\\\I"),
        "obfuscated value leaked:\n{}",
        out.text
    );
}

#[test]
fn t1_rd_rule2_spread_on_60_realistic_pages() {
    let g = geom_std();
    let pw = format!("{}{}", "Pass", "word");
    let tok = format!("{}{}", "Tok", "en");
    let sec = format!("{}{}", "Sec", "ret");
    let cred = format!("{}{}", "Cred", "entials");
    let labels = [
        pw.clone(),
        format!("API {tok}"),
        format!("Client {sec}"),
        cred,
        format!("Access {pw}"),
        "Auth".to_string(),
        "Session".to_string(),
        "API key".to_string(),
        format!("Reset {pw}"),
        format!("Service {sec}"),
    ];
    let mail = format!("{}@example.test", "alex.rivera");
    let normal_vals: Vec<String> = vec![
        mail,
        "CORP\\bob.smith".to_string(),
        "server01.example.test".to_string(),
        "ACME-Prod-2".to_string(),
        "basic-auth-v2".to_string(),
        "Version 0.18.0".to_string(),
    ];
    assert_eq!(labels.len() * normal_vals.len(), 60);

    let mut total_pages = 0usize;
    let mut masked_first_only = 0usize;
    let mut spread_to_second = 0usize;
    let mut masked_none = 0usize;

    for lbl in &labels {
        for val in &normal_vals {
            total_pages += 1;
            // Realistic page: label + normal value (which may be masked today), unrelated
            // content in between, and the SAME normal value shown again in a footer/status row.
            let root = UiNode::new(ControlType::Window, "Account Settings")
                .with_rect(0, 0, 1000, 1000)
                .with_child(UiNode::new(ControlType::Text, lbl.clone()).with_rect(10, 40, 200, 60))
                .with_child(
                    UiNode::new(ControlType::Edit, "")
                        .with_value(val.clone())
                        .with_rect(210, 40, 600, 60),
                )
                .with_child(
                    UiNode::new(ControlType::Text, "Workspace summary")
                        .with_rect(10, 100, 400, 120),
                )
                .with_child(
                    UiNode::new(ControlType::Text, val.clone()).with_rect(10, 900, 400, 920),
                );
            let out = format_snapshot(&TextSnapshot::new(
                TextSource::Uia,
                "Account Settings",
                g,
                root,
            ));
            match out.secrets_masked {
                0 => masked_none += 1,
                1 => masked_first_only += 1,
                _ => spread_to_second += 1,
            }
        }
    }
    eprintln!(
        "[RD-spread60] pages={total_pages} masked_none={masked_none} first_only={masked_first_only} spread_to_second={spread_to_second}"
    );
    assert_eq!(total_pages, 60);
}

#[test]
fn t1_rf_n1_named_fields_quoted_multiline_and_continuation_forms() {
    let g = geom_std();
    let pw = format!("{}{}", "Pass", "word");
    let pw_low = format!("{}{}", "pass", "word");
    let confirm_pw = format!("Confirm {pw}");
    let s1 = format!("My{pw}2024");
    let s2 = format!("{}{}-Key-7731", "Sec", "ret");
    let s_rand = format!("{}{}", "Zx9QwErTy7", "UiOp12");

    let run = |children: Vec<UiNode>| -> (usize, String) {
        let mut root = UiNode::new(ControlType::Window, "Main").with_rect(0, 0, 1000, 1000);
        root.children = children;
        let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Main", g, root));
        (out.secrets_masked, out.text)
    };

    for (tag, s) in [("label1", &s1), ("label2", &s2)] {
        // Row 1: txt "Password" ; edt "Enter value" = S ; txt "Confirm Password" ; edt "Repeat value" = S
        let (m1, t1) = run(vec![
            UiNode::new(ControlType::Text, pw.clone()).with_rect(10, 10, 200, 30),
            UiNode::new(ControlType::Edit, "Enter value")
                .with_value(s.clone())
                .with_rect(210, 10, 500, 30),
            UiNode::new(ControlType::Text, confirm_pw.clone()).with_rect(10, 50, 200, 70),
            UiNode::new(ControlType::Edit, "Repeat value")
                .with_value(s.clone())
                .with_rect(210, 50, 500, 70),
        ]);
        assert!(!t1.contains(s.as_str()), "row1-{tag} leaked:\n{t1}");
        assert_eq!(m1, 2, "row1-{tag} expected 2 masks:\n{t1}");

        // Row 2: txt "Password" ; edt "Enter value" = S ; edt "Repeat value" = S
        let (m2, t2) = run(vec![
            UiNode::new(ControlType::Text, pw.clone()).with_rect(10, 10, 200, 30),
            UiNode::new(ControlType::Edit, "Enter value")
                .with_value(s.clone())
                .with_rect(210, 10, 500, 30),
            UiNode::new(ControlType::Edit, "Repeat value")
                .with_value(s.clone())
                .with_rect(210, 50, 500, 70),
        ]);
        assert!(!t2.contains(s.as_str()), "row2-{tag} leaked:\n{t2}");
        assert_eq!(m2, 2, "row2-{tag} expected 2 masks:\n{t2}");

        // Row 3: txt "Password" ; edt "Enter value" = S ; txt S
        let (m3, t3) = run(vec![
            UiNode::new(ControlType::Text, pw.clone()).with_rect(10, 10, 200, 30),
            UiNode::new(ControlType::Edit, "Enter value")
                .with_value(s.clone())
                .with_rect(210, 10, 500, 30),
            UiNode::new(ControlType::Text, s.clone()).with_rect(10, 50, 500, 70),
        ]);
        assert!(!t3.contains(s.as_str()), "row3-{tag} leaked:\n{t3}");
        assert_eq!(m3, 2, "row3-{tag} expected 2 masks:\n{t3}");

        // Row 4: quoted value in primary and confirm edit fields.
        let quoted_s = format!("\"{s}\"");
        let (m4, t4) = run(vec![
            UiNode::new(ControlType::Edit, pw.clone())
                .with_value(quoted_s.clone())
                .with_rect(10, 10, 500, 30),
            UiNode::new(ControlType::Edit, confirm_pw.clone())
                .with_value(quoted_s)
                .with_rect(10, 50, 500, 70),
        ]);
        assert!(!t4.contains(s.as_str()), "row4-{tag} leaked:\n{t4}");
        assert_eq!(m4, 2, "row4-{tag} expected 2 masks:\n{t4}");

        // Row 5: two-line repeated value in primary and confirm edit fields.
        let two_s = format!("{s}\n{s}");
        let (m5, t5) = run(vec![
            UiNode::new(ControlType::Edit, pw.clone())
                .with_value(two_s.clone())
                .with_rect(10, 10, 500, 30),
            UiNode::new(ControlType::Edit, confirm_pw.clone())
                .with_value(two_s)
                .with_rect(10, 50, 500, 70),
        ]);
        assert!(!t5.contains(s.as_str()), "row5-{tag} leaked:\n{t5}");
        assert_eq!(m5, 4, "row5-{tag} expected 4 masks:\n{t5}");

        // Row 6: one document with label, backslash continuation, and two secret lines.
        let cont_doc = format!("{pw}\n{pw_low}=\\\n{s}\n{s}\n");
        let (m6, t6) = run(vec![
            UiNode::new(ControlType::Document, "")
                .with_value(cont_doc.clone())
                .document_text()
                .with_rect(10, 10, 900, 900),
        ]);
        assert!(!t6.contains(s.as_str()), "row6-doc-{tag} leaked:\n{t6}");
        assert!(m6 >= 2, "row6-doc-{tag} expected >=2 masks:\n{t6}");

        let direct = find_and_mask(&cont_doc, &SecretOptions::new());
        assert!(
            !direct.text.contains(s.as_str()),
            "row6-direct-{tag} leaked:\n{}",
            direct.text
        );
        assert!(direct.count >= 2);
    }

    // Random non-label secret in named fields (rows 1-3) also masks both copies.
    let (mr, tr) = run(vec![
        UiNode::new(ControlType::Text, pw.clone()).with_rect(10, 10, 200, 30),
        UiNode::new(ControlType::Edit, "Enter value")
            .with_value(s_rand.clone())
            .with_rect(210, 10, 500, 30),
        UiNode::new(ControlType::Text, confirm_pw).with_rect(10, 50, 200, 70),
        UiNode::new(ControlType::Edit, "Repeat value")
            .with_value(s_rand.clone())
            .with_rect(210, 50, 500, 70),
    ]);
    assert!(!tr.contains(&s_rand), "row1-random leaked:\n{tr}");
    assert_eq!(mr, 2, "row1-random expected 2 masks:\n{tr}");
}

#[test]
fn t1_rf_doc_with_file_url_and_equal_heading_stays_readable() {
    let g = geom_std();
    let file_url = "file:///C:/Users/demo/AppData/Local/Temp/page/index.html";
    let root = UiNode::new(ControlType::Window, "Browser")
        .with_rect(0, 0, 1000, 1000)
        .with_child(
            UiNode::new(ControlType::Document, "SZ-SESSION page")
                .with_value(file_url)
                .document_text()
                .with_rect(4, 70, 998, 996)
                .with_child(
                    UiNode::new(ControlType::Text, "SZ-SESSION page").with_rect(11, 79, 104, 99),
                ),
        );
    let out = format_snapshot(&TextSnapshot::new(TextSource::Uia, "Browser", g, root));
    assert_eq!(
        out.secrets_masked, 0,
        "doc title with file URL and equal heading must not mask:\n{}",
        out.text
    );
    assert!(
        out.text.contains("txt \"SZ-SESSION page\""),
        "heading must stay readable:\n{}",
        out.text
    );
}

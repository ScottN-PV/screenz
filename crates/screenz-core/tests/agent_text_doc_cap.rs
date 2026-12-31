use std::time::Instant;

use screenz_core::agent_text::{
    CaptureGeometry, ControlType, FormatCaps, TextFormat, TextSnapshot, TextSource, UiNode,
    format_snapshot, format_snapshot_with_caps, format_snapshot_with_caps_and_format,
    format_snapshot_with_format,
};

fn synth_random_secret(mut seed: u64, len: usize) -> String {
    const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
    const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
    const DIGIT: &[u8] = b"23456789";
    const SYM: &[u8] = b"!@#%^&*";
    let mut next = || {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize
    };
    let mut out = String::with_capacity(len);
    out.push(UPPER[next() % UPPER.len()] as char);
    out.push(LOWER[next() % LOWER.len()] as char);
    out.push(DIGIT[next() % DIGIT.len()] as char);
    out.push(SYM[next() % SYM.len()] as char);
    const ALL: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    while out.len() < len {
        out.push(ALL[next() % ALL.len()] as char);
    }
    out
}

fn synth_ghp(mut seed: u64) -> String {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::from("gh");
    out.push_str("p_");
    for _ in 0..36 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        out.push(ALPHA[((seed >> 33) as usize) % ALPHA.len()] as char);
    }
    out
}

fn count_valid_secret_markers(text: &str) -> usize {
    let bytes = text.as_bytes();
    let needle = b"[secret:";
    let mut count = 0usize;
    let mut i = 0usize;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let mut j = i + needle.len();
            while j < bytes.len() && (bytes[j].is_ascii_lowercase() || bytes[j] == b'_') {
                j += 1;
            }
            assert!(
                j > i + needle.len() && j < bytes.len() && bytes[j] == b']',
                "cut or malformed secret marker at byte {i}: {:?}",
                &text[i..text.len().min(i + 32)]
            );
            count += 1;
            i = j + 1;
        } else {
            i += 1;
        }
    }
    // Also verify no partial "[secret" prefix was cut before the colon.
    let mut k = 0usize;
    while let Some(pos) = text[k..].find("[secret") {
        let abs = k + pos;
        assert!(
            text[abs..].starts_with("[secret:"),
            "cut marker prefix at byte {abs}: {:?}",
            &text[abs..text.len().min(abs + 24)]
        );
        k = abs + 7;
    }
    count
}

fn assert_valid_quoted_escapes(text: &str, label: &str) {
    for line in text.lines() {
        if line.starts_with("<<<") || line.starts_with("# rows: ") || line == "--- Offscreen ---" {
            continue;
        }
        let bytes = line.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                i += 1;
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        assert!(
                            i + 1 < bytes.len() && matches!(bytes[i + 1], b'\\' | b'"'),
                            "[{label}] dangling escape at {i} in line: {line}"
                        );
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        closed = true;
                        break;
                    }
                    i += 1;
                }
                assert!(closed, "[{label}] unbalanced quote in line: {line}");
            } else {
                i += 1;
            }
        }
    }
}

fn extract_doc_escaped_value<'a>(text: &'a str, marker: &str) -> Option<&'a str> {
    let start = text.find(marker)? + marker.len();
    let rest = &text[start..];
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some(&rest[..i]);
        }
        i += 1;
    }
    None
}

fn assert_no_8char_secret_window(text: &str, secrets: &[String], label: &str) {
    for sec in secrets {
        let chars: Vec<char> = sec.chars().collect();
        if chars.len() < 8 {
            continue;
        }
        for w in chars.windows(8) {
            let sub: String = w.iter().collect();
            assert!(
                !text.contains(&sub),
                "[{label}] leaked 8-char secret window {sub:?}"
            );
        }
    }
}

#[test]
fn d1_regression_9000_four_byte_doc_with_masked_secret_keeps_document_in_both_forms() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    let default_cap = FormatCaps::default().max_output_bytes;
    let doc_text = "😀".repeat(9_000);
    let pw_label = format!("{}{}", "Pass", "word");
    let pw_val = synth_random_secret(101, 20);
    let ghp_val = synth_ghp(202);

    let mut clean_root = UiNode::new(ControlType::Window, "DocWin").with_rect(0, 0, 1000, 1000);
    clean_root.children.push(
        UiNode::new(ControlType::Document, "MainDoc")
            .with_value(doc_text.clone())
            .with_rect(10, 120, 990, 990),
    );
    let clean_snap = TextSnapshot::new(TextSource::Uia, "DocWin", geom, clean_root);
    let clean_elem = format_snapshot(&clean_snap);
    let clean_rows = format_snapshot_with_format(&clean_snap, TextFormat::Rows);
    println!(
        "D1[clean]: elements={}B (el={}, stub={}) | rows={}B (el={}, stub={})",
        clean_elem.text.len(),
        clean_elem.elements,
        clean_elem.is_stub_tree(geom.source_size),
        clean_rows.text.len(),
        clean_rows.elements,
        clean_rows.is_stub_tree(geom.source_size),
    );

    // Variant A: Document of 9,000 four-byte chars + one masked password Edit field.
    let mut pw_root = UiNode::new(ControlType::Window, "DocWin").with_rect(0, 0, 1000, 1000);
    pw_root.children.push(
        UiNode::new(ControlType::Edit, pw_label)
            .with_value(pw_val.clone())
            .with_rect(10, 20, 400, 50),
    );
    pw_root.children.push(
        UiNode::new(ControlType::Document, "MainDoc")
            .with_value(doc_text.clone())
            .with_rect(10, 120, 990, 990),
    );
    let pw_snap = TextSnapshot::new(TextSource::Uia, "DocWin", geom, pw_root);

    // Variant B: Document of 9,000 four-byte chars + one masked token in a Text element.
    let mut tok_root = UiNode::new(ControlType::Window, "DocWin").with_rect(0, 0, 1000, 1000);
    tok_root.children.push(
        UiNode::new(ControlType::Text, format!("Token {ghp_val}")).with_rect(10, 20, 600, 50),
    );
    tok_root.children.push(
        UiNode::new(ControlType::Document, "MainDoc")
            .with_value(doc_text)
            .with_rect(10, 120, 990, 990),
    );
    let tok_snap = TextSnapshot::new(TextSource::Uia, "DocWin", geom, tok_root);

    let variants: &[(&str, &TextSnapshot, &str)] = &[
        ("masked-password-field", &pw_snap, &pw_val),
        ("masked-token-text", &tok_snap, &ghp_val),
    ];

    for &(label, snap, secret) in variants {
        let elem = format_snapshot_with_caps(snap, FormatCaps::default());
        let rows =
            format_snapshot_with_caps_and_format(snap, FormatCaps::default(), TextFormat::Rows);
        println!(
            "D1[{label}]: elements={}B (el={}, stub={}, masked={}) | rows={}B (el={}, stub={}, masked={})",
            elem.text.len(),
            elem.elements,
            elem.is_stub_tree(geom.source_size),
            elem.secrets_masked,
            rows.text.len(),
            rows.elements,
            rows.is_stub_tree(geom.source_size),
            rows.secrets_masked,
        );

        for (fmt_name, out, needle) in [
            ("elements", &elem, "doc \"MainDoc\" = \""),
            ("rows", &rows, "doc: \"MainDoc\" = \""),
        ] {
            assert!(
                out.text.len() <= default_cap,
                "[{label}/{fmt_name}] len {} > cap {}",
                out.text.len(),
                default_cap
            );
            assert!(
                out.text.contains(needle),
                "[{label}/{fmt_name}] document missing (len={}, el={}, stub={})",
                out.text.len(),
                out.elements,
                out.is_stub_tree(geom.source_size)
            );
            assert!(
                out.truncated,
                "[{label}/{fmt_name}] expected truncated=true"
            );
            assert_eq!(
                out.truncation_reason, clean_elem.truncation_reason,
                "[{label}/{fmt_name}] truncation_reason mismatch"
            );
            assert_eq!(
                out.secrets_masked, 1,
                "[{label}/{fmt_name}] expected secrets_masked=1"
            );
            assert!(
                !out.is_stub_tree(geom.source_size),
                "[{label}/{fmt_name}] expected is_stub_tree=false"
            );
            assert!(
                !out.text.contains(&secret[..8]),
                "[{label}/{fmt_name}] secret leaked"
            );
            assert_eq!(
                count_valid_secret_markers(&out.text),
                out.secrets_masked,
                "[{label}/{fmt_name}] marker count mismatch"
            );
            assert_valid_quoted_escapes(&out.text, label);
        }
    }
}

#[test]
fn d2_sweep_buttons_secrets_caps_encodings_and_both_forms() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    let pw_label = format!("{}{}", "Pass", "word");
    let button_counts: &[usize] = &[1, 3, 8, 20];
    let secret_counts: &[usize] = &[1, 9, 10, 99, 100];
    let encodings: &[(&str, &str, usize)] = &[
        ("ascii", "a\"b\\c", 140),
        ("cjk", "漢\"字\\", 80),
        ("4byte", "😀\"🚀\\", 65),
    ];

    let mut total_evals = 0usize;
    let mut seed_counter = 1_000u64;

    for &n_btns in button_counts {
        for &n_secrets in secret_counts {
            for &(enc_name, unit, reps) in encodings {
                seed_counter += 1;
                let mut root =
                    UiNode::new(ControlType::Window, "SweepWin").with_rect(0, 0, 1000, 1000);
                for b in 0..n_btns {
                    let y = 10 + (b as i32) * 18;
                    root.children.push(
                        UiNode::new(ControlType::Button, format!("B{b}")).with_rect(
                            10,
                            y,
                            110,
                            y + 14,
                        ),
                    );
                }
                let mut secrets = Vec::with_capacity(n_secrets);
                // Put n_secrets - 1 secrets in preceding elements and 1 secret inside the Document
                // near its tail so cutting also exercises secret-count drops (e.g. 100->99, 10->9).
                for s in 0..(n_secrets - 1) {
                    let y = 10 + ((s % 40) as i32) * 20;
                    let x = 130 + ((s / 40) as i32) * 150;
                    let sec = if s % 2 == 0 {
                        synth_ghp(seed_counter * 1000 + s as u64)
                    } else {
                        synth_random_secret(seed_counter * 1000 + s as u64, 18)
                    };
                    if s % 2 == 0 {
                        root.children.push(
                            UiNode::new(ControlType::Text, format!("T{s} {sec}")).with_rect(
                                x,
                                y,
                                x + 140,
                                y + 16,
                            ),
                        );
                    } else {
                        root.children.push(
                            UiNode::new(ControlType::Edit, pw_label.clone())
                                .with_value(sec.clone())
                                .with_rect(x, y, x + 140, y + 16),
                        );
                    }
                    secrets.push(sec);
                }
                let doc_secret = synth_ghp(seed_counter * 1000 + 999);
                let doc_val = format!("{} {doc_secret} {}", unit.repeat(reps), unit.repeat(12));
                secrets.push(doc_secret);
                root.children.push(
                    UiNode::new(ControlType::Document, "MainDoc")
                        .with_value(doc_val)
                        .with_rect(10, 820, 990, 990),
                );

                let snap = TextSnapshot::new(TextSource::Uia, "SweepWin", geom, root);
                let full_elem = format_snapshot(&snap);
                assert!(
                    !full_elem.truncated,
                    "full_elem must fit untrimmed for ({n_btns}b,{n_secrets}s,{enc_name}): len={}",
                    full_elem.text.len()
                );
                assert_eq!(full_elem.secrets_masked, n_secrets);
                let full_doc_escaped =
                    extract_doc_escaped_value(&full_elem.text, "doc \"MainDoc\" = \"")
                        .expect("full elements output must contain MainDoc");
                let elem_size = full_elem.text.len();

                for cap in (elem_size - 5)..=(elem_size + 90) {
                    let caps = FormatCaps {
                        max_output_bytes: cap,
                        ..FormatCaps::default()
                    };
                    for (fmt, fmt_name, marker) in [
                        (TextFormat::Elements, "elements", "doc \"MainDoc\" = \""),
                        (TextFormat::Rows, "rows", "doc: \"MainDoc\" = \""),
                    ] {
                        let out = format_snapshot_with_caps_and_format(&snap, caps, fmt);
                        total_evals += 1;
                        let tag = format!("{n_btns}b/{n_secrets}s/{enc_name}/cap={cap}/{fmt_name}");

                        assert!(
                            out.text.len() <= cap,
                            "[{tag}] len {} > cap {cap}",
                            out.text.len()
                        );
                        let cut_doc = extract_doc_escaped_value(&out.text, marker).unwrap_or_else(
                            || {
                                panic!(
                                    "[{tag}] document missing (len={}, el={}, full_elem={elem_size})",
                                    out.text.len(),
                                    out.elements
                                )
                            },
                        );
                        // Prefix of full masked document text (allowing trailing "..." when cut).
                        let prefix = if cut_doc == full_doc_escaped {
                            cut_doc
                        } else {
                            cut_doc.strip_suffix("...").unwrap_or(cut_doc)
                        };
                        assert!(
                            full_doc_escaped.starts_with(prefix),
                            "[{tag}] cut document is not a prefix of full masked document"
                        );
                        assert_no_8char_secret_window(&out.text, &secrets, &tag);
                        assert_eq!(
                            count_valid_secret_markers(&out.text),
                            out.secrets_masked,
                            "[{tag}] marker count != secrets_masked"
                        );
                        assert_valid_quoted_escapes(&out.text, &tag);
                    }
                }
            }
        }
    }

    assert_eq!(total_evals, 4 * 5 * 3 * 96 * 2);
    println!("D2[sweep]: total_evals={total_evals} (all passed)");
}

#[test]
fn d5_retry_time_for_9000_four_byte_doc_stays_under_8x_plus_5ms() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    // 9,000 four-byte chars fits within the raw doc scan window (16,384 chars, so cut=false)
    // and fills the 32 KiB output byte cap so masked retries actually execute.
    let doc_9k = "😀".repeat(9_000);
    let pw_label = format!("{}{}", "Pass", "word");
    let pw_val = synth_random_secret(555, 20);

    // 1-pass baseline: 9,000-char 4-byte document + plain non-secret Edit.
    let mut root_1p = UiNode::new(ControlType::Window, "PerfWin").with_rect(0, 0, 1000, 1000);
    root_1p.children.push(
        UiNode::new(ControlType::Edit, "Username")
            .with_value("alice")
            .with_rect(10, 20, 400, 50),
    );
    root_1p.children.push(
        UiNode::new(ControlType::Document, "MainDoc")
            .with_value(doc_9k.clone())
            .with_rect(10, 120, 990, 990),
    );
    let snap_1p = TextSnapshot::new(TextSource::Uia, "PerfWin", geom, root_1p);

    // Masked retry case: 9,000-char 4-byte document + 1 masked Password Edit.
    // Elements runs 2 passes; rows runs 4 passes (2 at full cap + 2 at reduced cap).
    let mut root_masked = UiNode::new(ControlType::Window, "PerfWin").with_rect(0, 0, 1000, 1000);
    root_masked.children.push(
        UiNode::new(ControlType::Edit, pw_label)
            .with_value(pw_val)
            .with_rect(10, 20, 400, 50),
    );
    root_masked.children.push(
        UiNode::new(ControlType::Document, "MainDoc")
            .with_value(doc_9k)
            .with_rect(10, 120, 990, 990),
    );
    let snap_masked = TextSnapshot::new(TextSource::Uia, "PerfWin", geom, root_masked);

    // Warmup and content verification (proves the document was kept near cap, not "...").
    let out1 = format_snapshot(&snap_1p);
    let out2 = format_snapshot(&snap_masked);
    let out_rows = format_snapshot_with_format(&snap_masked, TextFormat::Rows);
    let doc1_chars = extract_doc_escaped_value(&out1.text, "doc \"MainDoc\" = \"")
        .expect("clean baseline must contain MainDoc")
        .chars()
        .count();
    let doc2_chars = extract_doc_escaped_value(&out2.text, "doc \"MainDoc\" = \"")
        .expect("masked elements output must contain MainDoc")
        .chars()
        .count();
    let doc_rows_chars = extract_doc_escaped_value(&out_rows.text, "doc: \"MainDoc\" = \"")
        .expect("masked rows output must contain MainDoc")
        .chars()
        .count();
    assert!(
        doc1_chars > 7_000,
        "clean doc too short ({doc1_chars} chars)"
    );
    assert!(
        doc2_chars > 7_000,
        "masked elements doc too short ({doc2_chars} chars)"
    );
    assert!(
        doc_rows_chars > 7_000,
        "masked rows doc too short ({doc_rows_chars} chars)"
    );
    assert_eq!(out1.secrets_masked, 0);
    assert_eq!(out2.secrets_masked, 1);
    assert_eq!(out_rows.secrets_masked, 1);

    let rounds = 15usize;
    let mut t1_ms = Vec::with_capacity(rounds);
    let mut t2_el_ms = Vec::with_capacity(rounds);
    let mut t4_rows_ms = Vec::with_capacity(rounds);
    for _ in 0..rounds {
        let a = Instant::now();
        std::hint::black_box(format_snapshot(&snap_1p));
        t1_ms.push(a.elapsed().as_secs_f64() * 1000.0);

        let b = Instant::now();
        std::hint::black_box(format_snapshot(&snap_masked));
        t2_el_ms.push(b.elapsed().as_secs_f64() * 1000.0);

        let c = Instant::now();
        std::hint::black_box(format_snapshot_with_format(&snap_masked, TextFormat::Rows));
        t4_rows_ms.push(c.elapsed().as_secs_f64() * 1000.0);
    }
    t1_ms.sort_by(f64::total_cmp);
    t2_el_ms.sort_by(f64::total_cmp);
    t4_rows_ms.sort_by(f64::total_cmp);
    let med1 = t1_ms[rounds / 2];
    let med_el = t2_el_ms[rounds / 2];
    let med_rows = t4_rows_ms[rounds / 2];
    let limit = 8.0 * med1 + 5.0;
    println!(
        "D5[9k-4byte-doc]: doc_chars=({doc1_chars},{doc2_chars},{doc_rows_chars}) | 1-pass median={med1:.3}ms (min={:.3}ms) | elements-2pass median={med_el:.3}ms ({:.2}x) | rows-4pass median={med_rows:.3}ms ({:.2}x) | limit(8x+5ms)={limit:.3}ms",
        t1_ms[0],
        med_el / med1.max(0.001),
        med_rows / med1.max(0.001),
    );
    assert!(
        med_el <= limit,
        "elements 2-pass median {med_el:.3} ms exceeded 8x + 5ms ({limit:.3} ms)"
    );
    assert!(
        med_rows <= limit,
        "rows 4-pass median {med_rows:.3} ms exceeded 8x + 5ms ({limit:.3} ms)"
    );
}

#[test]
fn f1_short_offscreen_doc_after_large_offscreen_doc_never_loses_big_doc() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    let default_cap = FormatCaps::default().max_output_bytes;
    let pw_label = format!("{}{}", "Pass", "word");
    let pw_val = synth_random_secret(8102, 20);

    // 1-byte sweep over 12 sizes around 8,102 four-byte chars + 3 ASCII letters.
    // Base length = 8,102 * 4 + 3 = 32,411 bytes; sweep 32,405..=32,416 bytes (12 sizes).
    for extra_bytes in 0usize..12 {
        let total_bytes = 8_102 * 4 + 3 - 6 + extra_bytes;
        let four_byte_chars = total_bytes / 4;
        let rem_ascii = total_bytes % 4;
        let big_val = format!("{}{}", "😀".repeat(four_byte_chars), "a".repeat(rem_ascii));
        assert_eq!(big_val.len(), total_bytes);

        let mut root = UiNode::new(ControlType::Window, "Win").with_rect(0, 0, 1000, 1000);
        root.children.push(
            UiNode::new(ControlType::Edit, pw_label.clone())
                .with_value(pw_val.clone())
                .with_rect(10, 20, 400, 50),
        );
        root.children.push(
            UiNode::new(ControlType::Document, "Big")
                .with_value(big_val)
                .offscreen(),
        );
        root.children.push(
            UiNode::new(ControlType::Document, "D")
                .with_value("x")
                .offscreen(),
        );
        let snap = TextSnapshot::new(TextSource::Uia, "Win", geom, root);
        let out = format_snapshot(&snap);
        println!(
            "F1[bytes={total_bytes} ({four_byte_chars}x4+{rem_ascii})]: len={}B, el={}, stub={}, has_Big={}",
            out.text.len(),
            out.elements,
            out.is_stub_tree(geom.source_size),
            out.text.contains("doc \"Big\" = \""),
        );
        assert!(out.text.len() <= default_cap);
        assert!(
            out.elements >= 3,
            "[bytes={total_bytes}] expected >= 3 elements (Big kept), got {} (len={}, stub={})",
            out.elements,
            out.text.len(),
            out.is_stub_tree(geom.source_size)
        );
        assert!(
            out.text.contains("doc \"Big\" = \""),
            "[bytes={total_bytes}] offscreen document Big must stay present"
        );
        assert!(
            !out.is_stub_tree(geom.source_size),
            "[bytes={total_bytes}] must not become a stub tree"
        );
        assert!(!out.text.contains(&pw_val[..8]));
    }
}

#[test]
fn f2_rows_concrete_inputs_never_drop_or_cut_doc1_compared_to_baseline() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    let default_cap = FormatCaps::default().max_output_bytes;
    let tok = synth_ghp(8077);

    // Input (1) and filler sweep 8,074..=8,077 at default 32 KiB cap.
    for filler_chars in 8_074usize..=8_077 {
        let mut root = UiNode::new(ControlType::Window, "Win32K").with_rect(0, 0, 1000, 1000);
        root.children.push(
            UiNode::new(ControlType::Document, "FillerDoc")
                .with_value("😀".repeat(filler_chars))
                .with_rect(10, 10, 990, 200),
        );
        root.children
            .push(UiNode::new(ControlType::Button, "ImportantBtn").with_rect(10, 210, 180, 240));
        root.children.push(
            UiNode::new(ControlType::Document, "Doc1")
                .with_value("short doc text!!")
                .with_rect(10, 250, 990, 300),
        );
        root.children
            .push(UiNode::new(ControlType::Text, tok.clone()).with_rect(10, 310, 600, 340));
        root.children.push(
            UiNode::new(ControlType::Document, "Doc2")
                .with_value("b".repeat(200))
                .with_rect(10, 350, 990, 500),
        );
        let snap = TextSnapshot::new(TextSource::Uia, "Win32K", geom, root);
        let elem = format_snapshot(&snap);
        let rows = format_snapshot_with_format(&snap, TextFormat::Rows);
        println!(
            "F2[filler={filler_chars}]: elem={}B (el={}, masked={}) | rows={}B (el={}, masked={}, has_full_Doc1={})",
            elem.text.len(),
            elem.elements,
            elem.secrets_masked,
            rows.text.len(),
            rows.elements,
            rows.secrets_masked,
            rows.text.contains("doc: \"Doc1\" = \"short doc text!!\""),
        );
        assert!(elem.text.len() <= default_cap);
        assert!(rows.text.len() <= default_cap);
        assert!(
            rows.elements >= 4,
            "[filler={filler_chars}] rows dropped below 4 elements: {} (len={})",
            rows.elements,
            rows.text.len()
        );
        assert!(
            rows.text.contains("doc: \"Doc1\" = \"short doc text!!\""),
            "[filler={filler_chars}] rows must keep Doc1 complete:\n{}",
            &rows.text[rows.text.len().saturating_sub(400)..]
        );
        assert!(!rows.text.contains(&tok[..8]));
    }

    // Input (2): cap = 416, ReproWin with KeepMe, Doc1 (20x'a'), token text, Doc2 (200x'b').
    let mut root2 = UiNode::new(ControlType::Window, "ReproWin").with_rect(0, 0, 1000, 1000);
    root2
        .children
        .push(UiNode::new(ControlType::Button, "KeepMe").with_rect(10, 10, 120, 40));
    root2.children.push(
        UiNode::new(ControlType::Document, "Doc1")
            .with_value("a".repeat(20))
            .with_rect(10, 50, 990, 100),
    );
    root2
        .children
        .push(UiNode::new(ControlType::Text, tok.clone()).with_rect(10, 110, 600, 140));
    root2.children.push(
        UiNode::new(ControlType::Document, "Doc2")
            .with_value("b".repeat(200))
            .with_rect(10, 150, 990, 300),
    );
    let snap2 = TextSnapshot::new(TextSource::Uia, "ReproWin", geom, root2);
    let caps416 = FormatCaps {
        max_output_bytes: 416,
        ..FormatCaps::default()
    };
    let elem2 = format_snapshot_with_caps(&snap2, caps416);
    let rows2 = format_snapshot_with_caps_and_format(&snap2, caps416, TextFormat::Rows);
    println!(
        "F2[ReproWin@416]: elem={}B (el={}, masked={}) | rows={}B (el={}, masked={}, has_Doc1={})",
        elem2.text.len(),
        elem2.elements,
        elem2.secrets_masked,
        rows2.text.len(),
        rows2.elements,
        rows2.secrets_masked,
        rows2
            .text
            .contains("doc: \"Doc1\" = \"aaaaaaaaaaaaaaaaaaaa\""),
    );
    assert!(elem2.text.len() <= 416);
    assert!(rows2.text.len() <= 416);
    assert!(
        rows2.elements >= 3,
        "ReproWin@416 rows dropped below 3 elements: {} (len={})",
        rows2.elements,
        rows2.text.len()
    );
    assert!(
        rows2
            .text
            .contains("doc: \"Doc1\" = \"aaaaaaaaaaaaaaaaaaaa\""),
        "ReproWin@416 rows must keep Doc1 intact:\n{}",
        rows2.text
    );
    assert!(!rows2.text.contains(&tok[..8]));
}

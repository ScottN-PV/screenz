//! Pure-Rust fake-tree tests for the UIA tree walk, state mapping, caps, password scrubbing,
//! owned popups, and watchdog abandonment cap.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use screenz_core::{
    Bgra8Image,
    agent_text::{
        CaptureGeometry, ControlType, ExpandCollapseState, FormatCaps, ROWS_GRAMMAR_NOTE,
        RangeValue, ScreenRect, TextFormat, TextSnapshot, TextSource, ToggleState,
        TruncationReason, UiNode, format_snapshot,
    },
    ocr::{OcrDocument, OcrWord},
    secrets::{Options as SecretOptions, find_secrets},
};
use windows::Win32::Foundation::{E_ACCESSDENIED, HANDLE, HWND};

use super::{
    BROWSER_CONTENT_NOT_READY_NOTE, BROWSER_CONTENT_NOT_READY_REASON, CapturedPixels,
    ChildScanProps, DecodedField, DirectChildren, INTERACTIVE_OCR_WATCHDOG_TIMEOUT,
    MAX_ABANDONED_OCR_WORKERS, MAX_KEPT_DOC_VALUE_CHARS, MAX_KEPT_NAME_CHARS, MAX_KEPT_VALUE_CHARS,
    MAX_RAW_BSTR_UNITS, MSAA_STATE_SYSTEM_PROTECTED, OCR_LESS_TEXT_KEPT_UIA_NOTE, OcrRequest,
    OcrWatchdog, OcrWorkerHandle, OcrWorkerResult, OpenRoots, RawElementProps,
    TEXT_PATTERN_MAX_UNITS, TextExtractError, TextExtractor, TextMode, TreeBackend,
    UIA_WALK_TIMEOUT, UIA_WATCHDOG_TIMEOUT, UiaRequest, UiaWalkOutcome, UiaWatchdog,
    UiaWorkerHandle, WindowPrecheck, check_special_window, check_target_pid,
    classify_open_root_hresult, count_uia_non_whitespace_chars, decode_bstr_bounded,
    decode_utf16_kept_bounded, is_access_denied_hresult, is_target_process_elevated,
    is_timeout_hresult, parse_mandatory_label_high_il, resolve_root_class_name,
    token_is_elevated_or_high_il, walk_tree, walk_tree_detailed,
};
use crate::ocr::{OcrAvailability, OcrBudget};

#[derive(Clone)]
struct FakeNode {
    props: RawElementProps,
    value: Option<String>,
    range: Option<RangeValue>,
    doc_text: Option<String>,
    children: Vec<usize>,
    delay_on_children: Duration,
    fail_children: bool,
    failed_child_reads: usize,
    fail_password_search: bool,
}

impl FakeNode {
    fn new(ct: ControlType, name: &str) -> Self {
        Self {
            props: RawElementProps {
                control_type: ct,
                name: name.to_string(),
                enabled: true,
                ..RawElementProps::default()
            },
            value: None,
            range: None,
            doc_text: None,
            children: Vec::new(),
            delay_on_children: Duration::ZERO,
            fail_children: false,
            failed_child_reads: 0,
            fail_password_search: false,
        }
    }

    fn with_rect(mut self, l: i32, t: i32, r: i32, b: i32) -> Self {
        self.props.rect = Some(ScreenRect::new(l, t, r, b));
        self
    }

    fn with_value(mut self, v: &str) -> Self {
        self.value = Some(v.to_string());
        self
    }

    fn with_doc(mut self, d: &str) -> Self {
        self.doc_text = Some(d.to_string());
        self
    }

    fn with_range(mut self, value: f64, min: f64, max: f64) -> Self {
        self.range = Some(RangeValue { value, min, max });
        self
    }

    fn with_class_name(mut self, cls: &str) -> Self {
        self.props.class_name = Some(cls.to_string());
        self
    }
}

struct FakeBackend {
    nodes: Vec<FakeNode>,
    roots: Vec<(usize, bool)>,
    allowed_popups: HashSet<usize>,
    hwnd_roots: HashMap<usize, usize>,
    protected_root_hwnds: HashSet<usize>,
    skipped_popups: usize,
    unreadable_popups: usize,
    scan_reads: AtomicUsize,
    base_reads: AtomicUsize,
    value_reads: AtomicUsize,
    doc_reads: AtomicUsize,
    password_checks: AtomicUsize,
    children_reads: AtomicUsize,
    protected_checks: AtomicUsize,
    last_get_text_unit_limit: AtomicUsize,
    use_decode_bounds: bool,
    delay_per_base_read: Duration,
}

impl FakeBackend {
    fn new(nodes: Vec<FakeNode>, roots: Vec<(usize, bool)>) -> Self {
        let allowed_popups = roots
            .iter()
            .filter_map(|&(idx, is_popup)| {
                if is_popup {
                    let h = nodes.get(idx).map_or(0, |n| n.props.native_hwnd);
                    (h != 0).then_some(h)
                } else {
                    None
                }
            })
            .collect();
        Self {
            nodes,
            roots,
            allowed_popups,
            hwnd_roots: HashMap::new(),
            protected_root_hwnds: HashSet::new(),
            skipped_popups: 0,
            unreadable_popups: 0,
            scan_reads: AtomicUsize::new(0),
            base_reads: AtomicUsize::new(0),
            value_reads: AtomicUsize::new(0),
            doc_reads: AtomicUsize::new(0),
            password_checks: AtomicUsize::new(0),
            children_reads: AtomicUsize::new(0),
            protected_checks: AtomicUsize::new(0),
            last_get_text_unit_limit: AtomicUsize::new(0),
            use_decode_bounds: false,
            delay_per_base_read: Duration::ZERO,
        }
    }

    fn with_decode_bounds(mut self) -> Self {
        self.use_decode_bounds = true;
        self
    }

    fn with_base_read_delay(mut self, delay: Duration) -> Self {
        self.delay_per_base_read = delay;
        self
    }
}

fn decode_utf16_kept_str(
    raw: &str,
    max_kept_chars: usize,
    max_raw_units: usize,
    source_may_have_more: bool,
) -> DecodedField {
    let units: Vec<u16> = raw.encode_utf16().collect();
    if source_may_have_more {
        let take = units.len().min(max_raw_units);
        decode_utf16_kept_bounded(&units[..take], max_kept_chars, max_raw_units, true)
    } else {
        decode_utf16_kept_bounded(&units, max_kept_chars, max_raw_units, false)
    }
}

impl TreeBackend for FakeBackend {
    type Elem = usize;

    fn open_roots(&self, _target_hwnd: usize) -> Result<OpenRoots<Self::Elem>, TextExtractError> {
        Ok(OpenRoots {
            roots: self.roots.clone(),
            allowed_popups: self.allowed_popups.clone(),
            skipped_popups: self.skipped_popups,
            unreadable_popups: self.unreadable_popups,
        })
    }

    fn read_scan_props(&self, elem: &Self::Elem) -> ChildScanProps {
        self.scan_reads.fetch_add(1, Ordering::Relaxed);
        let p = &self.nodes[*elem].props;
        ChildScanProps {
            control_type: p.control_type,
            rect: p.rect,
            offscreen: p.offscreen,
            native_hwnd: p.native_hwnd,
            is_protected_window: p.is_protected_window,
        }
    }

    fn read_base_props(
        &self,
        elem: &Self::Elem,
        _scan: Option<&ChildScanProps>,
    ) -> RawElementProps {
        self.base_reads.fetch_add(1, Ordering::Relaxed);
        if !self.delay_per_base_read.is_zero() {
            thread::sleep(self.delay_per_base_read);
        }
        let mut p = self.nodes[*elem].props.clone();
        if self.use_decode_bounds {
            match decode_utf16_kept_str(&p.name, MAX_KEPT_NAME_CHARS, MAX_RAW_BSTR_UNITS, false) {
                DecodedField::Complete(s) | DecodedField::ReachedBound { text: s, .. } => {
                    p.name = s;
                    p.name_raw_truncated = false;
                }
                DecodedField::RawLimitTruncated => {
                    p.name.clear();
                    p.name_raw_truncated = true;
                }
            }
        }
        p
    }

    fn read_value_and_range(
        &self,
        elem: &Self::Elem,
        doc_max_kept_chars: Option<usize>,
    ) -> (Option<DecodedField>, Option<RangeValue>) {
        self.value_reads.fetch_add(1, Ordering::Relaxed);
        let max_kept = doc_max_kept_chars.unwrap_or(MAX_KEPT_VALUE_CHARS);
        let val = self.nodes[*elem].value.as_ref().and_then(|v| {
            let decoded = if self.use_decode_bounds {
                decode_utf16_kept_str(v, max_kept, MAX_RAW_BSTR_UNITS, false)
            } else {
                decode_utf16_kept_str(v, max_kept, usize::MAX / 2, false)
            };
            match decoded {
                DecodedField::Complete(s) if s.is_empty() => None,
                other => Some(other),
            }
        });
        (val, self.nodes[*elem].range)
    }

    fn read_document_text(&self, elem: &Self::Elem, max_kept_chars: usize) -> Option<DecodedField> {
        self.doc_reads.fetch_add(1, Ordering::Relaxed);
        self.last_get_text_unit_limit
            .store(TEXT_PATTERN_MAX_UNITS, Ordering::Relaxed);
        self.nodes[*elem].doc_text.as_deref().and_then(|s| {
            let decoded = if self.use_decode_bounds {
                decode_utf16_kept_str(s, max_kept_chars, TEXT_PATTERN_MAX_UNITS, true)
            } else {
                decode_utf16_kept_str(s, max_kept_chars, usize::MAX / 2, false)
            };
            match decoded {
                DecodedField::Complete(t) if t.is_empty() => None,
                other => Some(other),
            }
        })
    }

    fn has_password_descendant(&self, elem: &Self::Elem) -> Result<bool, TextExtractError> {
        self.password_checks.fetch_add(1, Ordering::Relaxed);
        if self.nodes[*elem].fail_password_search {
            return Err(TextExtractError::UiaUnavailable(
                "simulated password descendant search failure".into(),
            ));
        }
        // Traverse all strict descendants (including beneath leaf control types like Text/Image).
        let mut stack: Vec<usize> = self.nodes[*elem].children.clone();
        while let Some(idx) = stack.pop() {
            let p = &self.nodes[idx].props;
            let is_pw = p.uia_is_password
                || p.edit_es_password
                || (p.legacy_state & MSAA_STATE_SYSTEM_PROTECTED) != 0;
            if is_pw {
                return Ok(true);
            }
            stack.extend_from_slice(&self.nodes[idx].children);
        }
        Ok(false)
    }

    fn root_hwnd_for(&self, hwnd: usize) -> usize {
        if hwnd == 0 {
            0
        } else {
            *self.hwnd_roots.get(&hwnd).unwrap_or(&hwnd)
        }
    }

    fn is_root_hwnd_protected(&self, root_hwnd: usize) -> bool {
        self.protected_checks.fetch_add(1, Ordering::Relaxed);
        self.protected_root_hwnds.contains(&root_hwnd)
    }

    fn direct_children(
        &self,
        elem: &Self::Elem,
        _children_already_cached: bool,
        max_raw: usize,
        _deadline: Instant,
    ) -> Result<DirectChildren<Self::Elem>, TextExtractError> {
        self.children_reads.fetch_add(1, Ordering::Relaxed);
        let d = self.nodes[*elem].delay_on_children;
        if !d.is_zero() {
            thread::sleep(d);
        }
        if self.nodes[*elem].fail_children {
            return Err(TextExtractError::UiaUnavailable(
                "simulated BuildUpdatedCache failure".into(),
            ));
        }
        let all = &self.nodes[*elem].children;
        let take = all.len().min(max_raw);
        Ok(DirectChildren {
            elems: all[..take].to_vec(),
            omitted_raw: all.len().saturating_sub(take),
            failed_reads: self.nodes[*elem].failed_child_reads,
        })
    }
}

#[test]
fn unsupported_properties_do_not_produce_synthetic_off_or_collapsed_states() {
    let mut root = FakeNode::new(ControlType::Window, "Plain Form").with_rect(0, 0, 800, 600);
    root.children = vec![1, 2, 3];
    // Regular push button with toggle=None, expand_collapse=None, selected=false.
    let btn = FakeNode::new(ControlType::Button, "Apply").with_rect(20, 20, 120, 52);
    // Checkbox with explicit Indeterminate toggle state.
    let mut chk = FakeNode::new(ControlType::CheckBox, "Mixed Option").with_rect(20, 64, 180, 92);
    chk.props.toggle = Some(ToggleState::Indeterminate);
    // ComboBox with explicit Collapsed state.
    let mut cmb = FakeNode::new(ControlType::ComboBox, "Theme")
        .with_rect(20, 108, 220, 140)
        .with_value("Dark");
    cmb.props.expand_collapse = Some(ExpandCollapseState::Collapsed);

    let backend = FakeBackend::new(vec![root, btn, chk, cmb], vec![(0, false)]);
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let snap = walk_tree(
        &backend,
        1,
        "Plain Form",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(
        out.text.contains("btn \"Apply\" @"),
        "regular button must not gain toggle/expand flags:\n{}",
        out.text
    );
    assert!(!out.text.contains("tgl \"Apply\""));
    assert!(!out.text.contains("\"Apply\" (collapsed)"));
    assert!(out.text.contains("chk [-] \"Mixed Option\""));
    assert!(out.text.contains("cmb \"Theme\" = \"Dark\" (collapsed)"));
}

#[test]
fn password_signals_skip_value_doc_and_descendants() {
    let mut root = FakeNode::new(ControlType::Window, "Login").with_rect(0, 0, 600, 400);
    root.children = vec![1, 2, 3];

    // Signal 1: UIA IsPassword=true with nested Text child holding plaintext.
    let mut pw1 = FakeNode::new(ControlType::Edit, "Pass 1")
        .with_rect(20, 20, 300, 50)
        .with_value("SecretOne!")
        .with_doc("DocSecretOne!");
    pw1.props.uia_is_password = true;
    pw1.props.is_multiline_edit = true;
    pw1.children = vec![4];

    // Signal 2: Win32 ES_PASSWORD on edit.
    let mut pw2 = FakeNode::new(ControlType::Edit, "Pass 2")
        .with_rect(20, 60, 300, 90)
        .with_value("SecretTwo!");
    pw2.props.edit_es_password = true;

    // Signal 3: MSAA STATE_SYSTEM_PROTECTED.
    let mut pw3 = FakeNode::new(ControlType::Edit, "Pass 3")
        .with_rect(20, 100, 300, 130)
        .with_value("SecretThree!");
    pw3.props.legacy_state = MSAA_STATE_SYSTEM_PROTECTED;

    let leaked_child =
        FakeNode::new(ControlType::Text, "ChildSecretLeaked!").with_rect(22, 22, 290, 48);

    let backend = FakeBackend::new(vec![root, pw1, pw2, pw3, leaked_child], vec![(0, false)]);
    let geom = CaptureGeometry::new([0, 0], [600, 400], [600, 400]);
    let snap = walk_tree(
        &backend,
        1,
        "Login",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();

    // Only the root window should have had `read_value_and_range` called; none of the 3 passwords.
    assert_eq!(backend.value_reads.load(Ordering::Relaxed), 1);
    assert_eq!(backend.doc_reads.load(Ordering::Relaxed), 0);

    let out = format_snapshot(&snap);
    for secret in [
        "SecretOne!",
        "DocSecretOne!",
        "SecretTwo!",
        "SecretThree!",
        "ChildSecretLeaked!",
    ] {
        assert!(
            !out.text.contains(secret),
            "password secret '{secret}' leaked into formatted text:\n{}",
            out.text
        );
    }
    assert!(out.text.contains("edt \"Pass 1\" = <redacted> (password)"));
    assert!(out.text.contains("edt \"Pass 2\" = <redacted> (password)"));
    assert!(out.text.contains("edt \"Pass 3\" = <redacted> (password)"));
}

#[test]
fn huge_wide_deep_and_visited_caps_hold_with_onscreen_priority() {
    let geom = CaptureGeometry::new([0, 0], [1000, 800], [1000, 800]);

    // 1. Wide container with 600 children (350 offscreen first, 250 visible last) -> cap 500
    //    must prefer all 250 visible children ahead of offscreen ones.
    let mut wide_nodes = Vec::with_capacity(601);
    let mut root = FakeNode::new(ControlType::Window, "Wide Grid").with_rect(0, 0, 1000, 800);
    root.children = (1..=600).collect();
    wide_nodes.push(root);
    for i in 0..350 {
        let mut n = FakeNode::new(ControlType::ListItem, &format!("Off-{i}")).with_rect(
            10,
            2000 + i * 20,
            200,
            2018 + i * 20,
        );
        n.props.offscreen = true;
        wide_nodes.push(n);
    }
    for i in 0..250 {
        wide_nodes.push(
            FakeNode::new(ControlType::ListItem, &format!("Vis-{i}")).with_rect(
                10,
                20 + (i % 30) * 20,
                200,
                38 + (i % 30) * 20,
            ),
        );
    }
    let wide_backend = FakeBackend::new(wide_nodes, vec![(0, false)]);
    let wide_snap = walk_tree(
        &wide_backend,
        1,
        "Wide Grid",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(wide_snap.upstream_truncated);
    assert_eq!(
        wide_snap.upstream_truncation_reason,
        Some(TruncationReason::ChildrenCap)
    );
    assert_eq!(wide_snap.roots[0].children.len(), 500);
    assert!(
        wide_snap.roots[0]
            .children
            .iter()
            .any(|c| c.name == "Vis-249"),
        "on-screen child Vis-249 must survive ChildrenCap ahead of offscreen siblings"
    );
    assert!(
        wide_snap
            .notes
            .iter()
            .any(|n| n.contains("+100 more items")),
        "expected +100 note, got {:?}",
        wide_snap.notes
    );

    // 2. Deep chain of depth 40 -> capped at max_depth (24).
    let mut deep_nodes = Vec::with_capacity(41);
    for d in 0..=40 {
        let mut n =
            FakeNode::new(ControlType::Group, &format!("Level-{d}")).with_rect(10, 10, 500, 400);
        if d < 40 {
            n.children = vec![d + 1];
        }
        deep_nodes.push(n);
    }
    let deep_backend = FakeBackend::new(deep_nodes, vec![(0, false)]);
    let deep_snap = walk_tree(
        &deep_backend,
        1,
        "Deep",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(deep_snap.upstream_truncated);
    assert_eq!(
        deep_snap.upstream_truncation_reason,
        Some(TruncationReason::DepthCap)
    );

    // 3. Visited cap: 25 containers x 200 items = 5,026 nodes -> capped at 4,000.
    let mut big_nodes = Vec::new();
    let mut big_root = FakeNode::new(ControlType::Window, "Huge").with_rect(0, 0, 1000, 800);
    let mut group_ids = Vec::new();
    big_nodes.push(big_root.clone());
    for g in 0..25 {
        let g_idx = big_nodes.len();
        group_ids.push(g_idx);
        big_nodes
            .push(FakeNode::new(ControlType::Group, &format!("G-{g}")).with_rect(0, 0, 1000, 800));
        let mut c_ids = Vec::with_capacity(200);
        for c in 0..200 {
            let c_idx = big_nodes.len();
            c_ids.push(c_idx);
            big_nodes.push(
                FakeNode::new(ControlType::Button, &format!("B-{g}-{c}")).with_rect(10, 10, 90, 30),
            );
        }
        big_nodes[g_idx].children = c_ids;
    }
    big_root.children = group_ids;
    big_nodes[0] = big_root;
    let big_backend = FakeBackend::new(big_nodes, vec![(0, false)]);
    let big_snap = walk_tree(
        &big_backend,
        1,
        "Huge",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(big_snap.upstream_truncated);
    assert_eq!(
        big_snap.upstream_truncation_reason,
        Some(TruncationReason::VisitedCap)
    );
}

#[test]
fn owned_popups_bounded_doc_text_and_slow_element_deadline() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    let mut main_win = FakeNode::new(ControlType::Window, "Main App").with_rect(0, 0, 800, 600);
    main_win.children = vec![1];
    let doc = FakeNode::new(ControlType::Document, "Editor")
        .with_rect(10, 40, 780, 560)
        .with_doc(&"A".repeat(10_000));
    let mut popup =
        FakeNode::new(ControlType::Window, "Confirm Popup").with_rect(200, 200, 500, 360);
    popup.children = vec![3];
    let ok_btn = FakeNode::new(ControlType::Button, "Confirm").with_rect(380, 310, 480, 345);

    let backend = FakeBackend::new(
        vec![main_win, doc, popup, ok_btn],
        vec![(0, false), (2, true)],
    );
    let snap = walk_tree(
        &backend,
        1,
        "Main App",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(snap.roots.len(), 2);
    assert!(!snap.roots[0].state.is_dialog);
    assert!(snap.roots[1].state.is_dialog);
    assert_eq!(
        snap.roots[0].children[0]
            .value
            .as_deref()
            .map(|s| s.chars().count()),
        Some(10_000)
    );
    let formatted = format_snapshot(&snap);
    assert!(formatted.truncated);
    assert_eq!(
        formatted.truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );
    assert!(formatted.text.contains("dlg \"Confirm Popup\""));
    assert!(formatted.text.contains("btn \"Confirm\""));

    // Protected nested popup window is skipped (neither emitted nor descended into),
    // and an owned popup already nested inside the main window is not duplicated.
    let mut main2 = FakeNode::new(ControlType::Window, "Owner").with_rect(0, 0, 800, 600);
    main2.props.native_hwnd = 100;
    main2.children = vec![1, 3];
    let mut nested_ok =
        FakeNode::new(ControlType::Window, "Nested Popup").with_rect(50, 50, 300, 200);
    nested_ok.props.native_hwnd = 200;
    nested_ok.children = vec![2];
    let nested_ok_btn = FakeNode::new(ControlType::Button, "Allow").with_rect(60, 80, 140, 110);
    let mut nested_prot =
        FakeNode::new(ControlType::Window, "Protected Popup").with_rect(60, 60, 320, 220);
    nested_prot.props.native_hwnd = 300;
    nested_prot.props.is_protected_window = true;
    nested_prot.children = vec![4];
    let nested_prot_secret =
        FakeNode::new(ControlType::Button, "Protected Secret").with_rect(70, 90, 180, 120);

    let dedup_backend = FakeBackend::new(
        vec![
            main2,
            nested_ok,
            nested_ok_btn,
            nested_prot,
            nested_prot_secret,
        ],
        vec![(0, false), (1, true)],
    );
    let dedup_snap = walk_tree(
        &dedup_backend,
        100,
        "Owner",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let dedup_text = format_snapshot(&dedup_snap).text;
    assert_eq!(
        dedup_text.matches("Nested Popup").count(),
        1,
        "owned popup must not be duplicated:\n{dedup_text}"
    );
    assert!(dedup_text.contains("dlg \"Nested Popup\""));
    assert!(dedup_text.contains("btn \"Allow\""));
    assert!(!dedup_text.contains("Protected Popup"));
    assert!(!dedup_text.contains("Protected Secret"));

    // Slow element inside walk triggers Timeout truncation cleanly.
    let mut slow_root = FakeNode::new(ControlType::Window, "Slow App").with_rect(0, 0, 800, 600);
    slow_root.children = vec![1, 2];
    let mut slow_group = FakeNode::new(ControlType::Group, "Stall").with_rect(10, 10, 200, 200);
    slow_group.delay_on_children = Duration::from_millis(80);
    slow_group.children = vec![3];
    let after_group = FakeNode::new(ControlType::Group, "After").with_rect(210, 10, 400, 200);
    let leaf = FakeNode::new(ControlType::Button, "Inside").with_rect(20, 20, 100, 50);

    let slow_backend = FakeBackend::new(
        vec![slow_root, slow_group, after_group, leaf],
        vec![(0, false)],
    );
    let slow_snap = walk_tree(
        &slow_backend,
        1,
        "Slow App",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_millis(40),
    )
    .unwrap();
    assert!(slow_snap.upstream_truncated);
    assert_eq!(
        slow_snap.upstream_truncation_reason,
        Some(TruncationReason::Timeout)
    );
}

#[test]
fn watchdog_abandons_hung_workers_and_refuses_uia_at_cap_while_ocr_still_works() {
    let spawns = Arc::new(AtomicUsize::new(0));
    let spawns_ref = spawns.clone();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let wd = UiaWatchdog::new_with_spawner(
        Duration::from_millis(60),
        Duration::from_millis(80),
        2,
        Box::new(move || {
            let n = spawns_ref.fetch_add(1, Ordering::SeqCst);
            let rel = release_rx.clone();
            let (tx, rx) = mpsc::channel::<UiaRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    if req.hwnd_raw == 999 {
                        // Simulate a truly stuck provider until the test releases it.
                        let _ = rel.lock().unwrap().recv_timeout(Duration::from_secs(5));
                    }
                    let snap = TextSnapshot::empty(TextSource::Uia, format!("w{n}"), req.geometry);
                    if req.reply.send(Ok(UiaWalkOutcome::ready(snap))).is_err() {
                        break;
                    }
                }
            });
            Ok(UiaWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );

    let mut extractor = TextExtractor::new_with_watchdogs(
        wd,
        OcrWatchdog::new_win(INTERACTIVE_OCR_WATCHDOG_TIMEOUT),
    );
    let geom = CaptureGeometry::new([0, 0], [400, 300], [400, 300]);
    let pre_ok = WindowPrecheck { elevated: false };

    // 1st hang: unblocks at ~80 ms, abandons worker #1 (count = 1 < 2).
    let t0 = Instant::now();
    let err1 = extractor
        .extract_window_text_with_precheck(
            999,
            pre_ok,
            "Hung 1",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap_err();
    assert!(matches!(err1, TextExtractError::Timeout(_)));
    assert!(t0.elapsed() < Duration::from_millis(250));
    assert_eq!(extractor.abandoned_uia_workers(), 1);
    assert!(!extractor.is_uia_refused());

    // Subsequent healthy call immediately spawns fresh worker #2 and succeeds without sticking.
    let ok = extractor
        .extract_window_text_with_precheck(
            1,
            pre_ok,
            "Healthy",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap();
    assert!(ok.formatted.text.contains("window=\"w1\""));

    // 2nd hang: abandons worker #2 -> reaches cap (2), refusing UIA while both are stuck.
    let err2 = extractor
        .extract_window_text_with_precheck(
            999,
            pre_ok,
            "Hung 2",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap_err();
    assert!(matches!(err2, TextExtractError::Timeout(_)));
    assert_eq!(extractor.abandoned_uia_workers(), 2);
    assert!(extractor.is_uia_refused());

    // 3rd call is refused immediately (no new spawn) with a clear error mentioning OCR.
    let t2 = Instant::now();
    let err3 = extractor
        .extract_window_text_with_precheck(
            1,
            pre_ok,
            "Refused",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap_err();
    assert!(matches!(err3, TextExtractError::UiaUnavailable(_)));
    assert!(err3.to_string().contains("OCR"));
    assert!(t2.elapsed() < Duration::from_millis(50));
    assert_eq!(spawns.load(Ordering::SeqCst), 2);

    // Separate OCR worker on the SAME extractor whose UIA is disabled keeps working cleanly!
    let blank = Bgra8Image::new_zeroed(64, 32).unwrap();
    let ocr_res = extractor.extract_pixels_ocr("Blank", geom, &blank, Some("test"), None);
    assert!(
        ocr_res.is_ok(),
        "OCR on the same extractor must succeed even when UIA is disabled: {ocr_res:?}"
    );
    assert!(extractor.is_uia_refused());

    // Release stuck test threads cleanly before leaving the test.
    drop(release_tx);
    drop(extractor);

    assert!(is_access_denied_hresult(E_ACCESSDENIED.0));
    assert!(!is_access_denied_hresult(0));
}

#[test]
fn foreign_nested_top_level_hwnd_dropped_while_allowed_popup_and_child_hwnd_kept() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    let mut root = FakeNode::new(ControlType::Window, "Host App").with_rect(0, 0, 800, 600);
    root.props.native_hwnd = 100;
    root.children = vec![1, 3, 5];

    // Listed owned popup (top-level, in allowed_popups): MUST be kept.
    let mut allowed =
        FakeNode::new(ControlType::Window, "Allowed Popup").with_rect(40, 40, 260, 160);
    allowed.props.native_hwnd = 200;
    allowed.children = vec![2];
    let allowed_btn =
        FakeNode::new(ControlType::Button, "Allowed Action").with_rect(50, 80, 160, 110);

    // Foreign top-level window NOT in allowed_popups: MUST be dropped along with its whole subtree.
    let mut foreign =
        FakeNode::new(ControlType::Window, "Foreign Window").with_rect(80, 80, 340, 240);
    foreign.props.native_hwnd = 999;
    foreign.children = vec![4];
    let foreign_secret = FakeNode::new(ControlType::Edit, "Foreign Secret")
        .with_rect(90, 110, 300, 140)
        .with_value("LeakMe");

    // Cross-process WS_CHILD host (like WebView2/ApplicationFrameHost): MUST be kept.
    let mut webview_child =
        FakeNode::new(ControlType::Pane, "WebView Host").with_rect(10, 200, 780, 560);
    webview_child.props.native_hwnd = 777;
    webview_child.children = vec![6];
    let webview_btn = FakeNode::new(ControlType::Button, "Web Button").with_rect(20, 220, 140, 250);

    let mut backend = FakeBackend::new(
        vec![
            root,
            allowed,
            allowed_btn,
            foreign,
            foreign_secret,
            webview_child,
            webview_btn,
        ],
        vec![(0, false), (1, true)],
    );
    // WebView2/ApplicationFrameHost WS_CHILD HWND whose GA_ROOT ancestor is the target window.
    backend.hwnd_roots.insert(777, 100);
    let snap = walk_tree(
        &backend,
        100,
        "Host App",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(out.text.contains("Allowed Popup"));
    assert!(out.text.contains("Allowed Action"));
    assert!(out.text.contains("Web Button"));
    assert!(!out.text.contains("Foreign Window"));
    assert!(!out.text.contains("Foreign Secret"));
    assert!(!out.text.contains("LeakMe"));
}

#[test]
fn document_text_omitted_when_subtree_has_password_or_is_incomplete() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    // 1. Document with a password Edit child must NOT read document text.
    let mut root = FakeNode::new(ControlType::Window, "Auth Page").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let mut doc = FakeNode::new(ControlType::Document, "Login Form")
        .with_rect(10, 10, 780, 580)
        .with_doc("User bob Password hunter2");
    doc.children = vec![2, 3];
    let user = FakeNode::new(ControlType::Edit, "User")
        .with_rect(20, 40, 300, 70)
        .with_value("bob");
    let mut pass = FakeNode::new(ControlType::Edit, "Password")
        .with_rect(20, 80, 300, 110)
        .with_value("hunter2");
    pass.props.uia_is_password = true;

    let backend = FakeBackend::new(vec![root, doc, user, pass], vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Auth Page",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert_eq!(
        backend.doc_reads.load(Ordering::Relaxed),
        0,
        "read_document_text must not be called when subtree contains a password node"
    );
    assert!(
        !out.text.contains("hunter2"),
        "password leaked via document text:\n{}",
        out.text
    );
    assert!(
        out.text.contains("document text omitted"),
        "expected omission note line:\n{}",
        out.text
    );

    // 2. Document whose subtree hit depth cap must also omit document text with a note.
    let mut cap_nodes = Vec::new();
    let mut cap_root = FakeNode::new(ControlType::Window, "Deep Doc").with_rect(0, 0, 800, 600);
    cap_root.children = vec![1];
    cap_nodes.push(cap_root);
    let mut deep_doc = FakeNode::new(ControlType::Document, "Form")
        .with_rect(10, 10, 780, 580)
        .with_doc("Might contain hidden password");
    deep_doc.children = vec![2];
    cap_nodes.push(deep_doc);
    for i in 2..=6 {
        let mut g = FakeNode::new(ControlType::Group, &format!("G{i}")).with_rect(10, 10, 400, 400);
        if i < 6 {
            g.children = vec![i + 1];
        }
        cap_nodes.push(g);
    }
    let cap_backend = FakeBackend::new(cap_nodes, vec![(0, false)]);
    let caps = FormatCaps {
        max_depth: 3,
        ..FormatCaps::default()
    };
    let cap_snap = walk_tree(
        &cap_backend,
        1,
        "Deep Doc",
        geom,
        caps,
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let cap_out = format_snapshot(&cap_snap);
    assert_eq!(cap_backend.doc_reads.load(Ordering::Relaxed), 0);
    assert!(!cap_out.text.contains("Might contain hidden password"));
    assert!(cap_out.text.contains("document text omitted"));
}

#[test]
fn popups_beyond_limit_record_truncation_reason_and_note() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let root = FakeNode::new(ControlType::Window, "Many Popups").with_rect(0, 0, 800, 600);
    let mut backend = FakeBackend::new(vec![root], vec![(0, false)]);
    backend.skipped_popups = 3;

    let snap = walk_tree(
        &backend,
        1,
        "Many Popups",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::PopupCap)
    );
    let out = format_snapshot(&snap);
    assert!(out.truncated);
    assert_eq!(out.truncation_reason, Some(TruncationReason::PopupCap));
    assert!(out.text.contains("3 additional owned popups skipped"));
    assert!(out.text.contains("# truncated: popup_cap"));
}

#[test]
fn precondition_helpers_refuse_desktop_shell_pid_zero_and_fail_closed_on_unknown_elevation() {
    let desk = HWND(0x1111 as *mut core::ffi::c_void);
    let shell = HWND(0x2222 as *mut core::ffi::c_void);
    let normal = HWND(0x3333 as *mut core::ffi::c_void);

    assert!(matches!(
        check_special_window(desk, desk, shell),
        Err(TextExtractError::InvalidWindow(_))
    ));
    assert!(matches!(
        check_special_window(shell, desk, shell),
        Err(TextExtractError::InvalidWindow(_))
    ));
    assert!(check_special_window(normal, desk, shell).is_ok());
    assert!(matches!(
        check_target_pid(0),
        Err(TextExtractError::InvalidWindow(_))
    ));
    assert!(check_target_pid(1234).is_ok());

    // Null HWND has target_pid == 0 -> is_target_process_elevated must fail closed (true).
    assert!(is_target_process_elevated(HWND(std::ptr::null_mut())));
    // Invalid token handle -> token_is_elevated_or_high_il returns None (unknown -> fail closed).
    assert_eq!(token_is_elevated_or_high_il(HANDLE::default()), None);
}

#[test]
fn slow_fake_tree_returns_partial_timeout_10_of_10_and_finished_workers_do_not_disable_uia() {
    assert!(
        UIA_WALK_TIMEOUT < UIA_WATCHDOG_TIMEOUT,
        "walk deadline must be shorter than caller watchdog"
    );

    // 1. Combined test: 240 containers x 10 ms = 2,400 ms > 1,200 ms walk deadline.
    //    With walk=1,200 ms and watchdog=1,500 ms, all 10 runs must return a partial tree
    //    with TruncationReason::Timeout rather than abandoning the worker.
    let mut nodes = Vec::with_capacity(241);
    let mut root = FakeNode::new(ControlType::Window, "Slow Tree").with_rect(0, 0, 800, 600);
    root.children = (1..=240).collect();
    nodes.push(root);
    for i in 1..=240 {
        let mut g =
            FakeNode::new(ControlType::Group, &format!("Panel-{i}")).with_rect(10, 10, 780, 580);
        g.delay_on_children = Duration::from_millis(10);
        nodes.push(g);
    }
    let shared_nodes = Arc::new(nodes);
    let mut wd = UiaWatchdog::new_with_spawner(
        UIA_WALK_TIMEOUT,
        UIA_WATCHDOG_TIMEOUT,
        2,
        Box::new(move || {
            let nodes_clone = shared_nodes.clone();
            let (tx, rx) = mpsc::channel::<UiaRequest>();
            let join = thread::spawn(move || {
                let backend = FakeBackend::new((*nodes_clone).clone(), vec![(0, false)]);
                while let Ok(req) = rx.recv() {
                    let res = walk_tree_detailed(
                        &backend,
                        req.hwnd_raw,
                        &req.window_title,
                        req.geometry,
                        req.caps,
                        req.deadline,
                    );
                    if req.reply.send(res).is_err() {
                        break;
                    }
                }
            });
            Ok(UiaWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );

    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    for run_idx in 0..10 {
        let snap = wd
            .run(1, "Slow Tree", geom, FormatCaps::default())
            .unwrap_or_else(|e| {
                panic!("run {run_idx} failed instead of returning partial tree: {e}")
            })
            .snapshot;
        assert!(
            snap.upstream_truncated,
            "run {run_idx} expected truncated partial result"
        );
        assert_eq!(
            snap.upstream_truncation_reason,
            Some(TruncationReason::Timeout),
            "run {run_idx} expected TruncationReason::Timeout"
        );
        assert_eq!(
            wd.abandoned_count(),
            0,
            "run {run_idx} should not abandon a cooperative worker"
        );
    }

    // 2. Three slow-but-alive calls that exceed the watchdog and then finish must NOT disable UIA.
    let mut alive_wd = UiaWatchdog::new_with_spawner(
        Duration::from_millis(30),
        Duration::from_millis(40),
        2,
        Box::new(move || {
            let (tx, rx) = mpsc::channel::<UiaRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    if req.hwnd_raw == 555 {
                        thread::sleep(Duration::from_millis(75));
                    }
                    let snap = TextSnapshot::empty(TextSource::Uia, "Alive", req.geometry);
                    if req.reply.send(Ok(UiaWalkOutcome::ready(snap))).is_err() {
                        break;
                    }
                }
            });
            Ok(UiaWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );

    for i in 0..3 {
        let err = alive_wd
            .run(555, "Slow Alive", geom, FormatCaps::default())
            .unwrap_err();
        assert!(
            matches!(err, TextExtractError::Timeout(_)),
            "slow call {i} should time out"
        );
        // Wait for the slow-but-alive worker to exit cleanly.
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while alive_wd.abandoned_count() > 0 && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            alive_wd.abandoned_count(),
            0,
            "finished worker {i} must no longer count as abandoned"
        );
        assert!(!alive_wd.is_refused());
    }
    let ok = alive_wd
        .run(1, "Recovered", geom, FormatCaps::default())
        .expect("UIA must still work after 3 slow-but-alive calls");
    assert_eq!(ok.snapshot.window_title, "Alive");
}

#[test]
fn uia_timeout_hresult_maps_to_timeout_not_unavailable() {
    let hr_timeout = 0x8013_1505u32 as i32;
    assert!(is_timeout_hresult(hr_timeout));
    assert!(!is_timeout_hresult(0));
    assert!(matches!(
        classify_open_root_hresult(hr_timeout),
        TextExtractError::Timeout(_)
    ));
    assert!(matches!(
        classify_open_root_hresult(E_ACCESSDENIED.0),
        TextExtractError::ElevatedWindow(_)
    ));
    assert!(matches!(
        classify_open_root_hresult(0x8000_4005u32 as i32),
        TextExtractError::UiaUnavailable(_)
    ));
}

#[test]
fn failed_direct_children_records_subtree_unreadable_and_omits_document_text() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let mut root = FakeNode::new(ControlType::Window, "Broken Subtree").with_rect(0, 0, 800, 600);
    root.children = vec![1, 2];
    let mut broken_doc = FakeNode::new(ControlType::Document, "Unreadable Doc")
        .with_rect(10, 10, 400, 300)
        .with_doc("Possibly secret text");
    broken_doc.fail_children = true;
    let healthy_btn =
        FakeNode::new(ControlType::Button, "Still Visible").with_rect(10, 320, 140, 350);

    let backend = FakeBackend::new(vec![root, broken_doc, healthy_btn], vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Broken Subtree",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::SubtreeUnreadable)
    );
    assert_eq!(backend.doc_reads.load(Ordering::Relaxed), 0);

    let out = format_snapshot(&snap);
    assert!(out.truncated);
    assert_eq!(
        out.truncation_reason,
        Some(TruncationReason::SubtreeUnreadable)
    );
    assert!(out.text.contains("truncated=\"true\""));
    assert!(out.text.contains("# truncated: subtree_unreadable"));
    assert!(out.text.contains("Still Visible"));
    assert!(!out.text.contains("Possibly secret text"));
}

#[test]
fn huge_100k_child_container_bounds_property_reads_and_visited_cap_stops_before_direct_children() {
    let geom = CaptureGeometry::new([0, 0], [1000, 800], [1000, 800]);

    // 1. 100,000-child container: cheap scan reads <= 4,001; full/expensive reads (name/states,
    //    value/range, document text) <= 501.
    let mut nodes = Vec::with_capacity(100_001);
    let mut root = FakeNode::new(ControlType::Window, "Giant List").with_rect(0, 0, 1000, 800);
    root.children = (1..=100_000).collect();
    nodes.push(root);
    for i in 0..100_000 {
        nodes.push(
            FakeNode::new(ControlType::ListItem, &format!("Row-{i}"))
                .with_rect(10, 20 + (i % 30) * 20, 200, 38 + (i % 30) * 20)
                .with_value(&format!("Val-{i}")),
        );
    }
    let backend = FakeBackend::new(nodes, vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Giant List",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::ChildrenCap)
    );
    assert_eq!(snap.roots[0].children.len(), 500);
    assert!(
        backend.scan_reads.load(Ordering::Relaxed) <= 4_001,
        "scan_reads was {}, expected <= 4001",
        backend.scan_reads.load(Ordering::Relaxed)
    );
    assert!(
        backend.base_reads.load(Ordering::Relaxed) <= 501,
        "base_reads was {}, expected <= 501",
        backend.base_reads.load(Ordering::Relaxed)
    );
    assert!(
        backend.value_reads.load(Ordering::Relaxed) <= 501,
        "value_reads was {}, expected <= 501",
        backend.value_reads.load(Ordering::Relaxed)
    );
    assert!(
        backend.doc_reads.load(Ordering::Relaxed) <= 501,
        "doc_reads was {}, expected <= 501",
        backend.doc_reads.load(Ordering::Relaxed)
    );
    assert!(
        snap.notes.iter().any(|n| n.contains("+99500 more items")),
        "expected +99500 note, got {:?}",
        snap.notes
    );

    // 2. When arena.len() == max_visited before popping remaining containers, stop BEFORE
    //    calling direct_children (zero extra cross-process calls, no spurious ChildrenCap note).
    let mut vnodes = Vec::new();
    let mut vroot = FakeNode::new(ControlType::Window, "Exact Cap").with_rect(0, 0, 800, 600);
    vroot.children = vec![1, 2];
    vnodes.push(vroot);
    let mut g1 = FakeNode::new(ControlType::Group, "G1").with_rect(0, 0, 400, 400);
    g1.children = vec![3, 4];
    vnodes.push(g1);
    let mut g2 = FakeNode::new(ControlType::Group, "G2").with_rect(400, 0, 800, 400);
    g2.children = (5..20).collect(); // Would trigger ChildrenCap if read!
    vnodes.push(g2);
    for i in 3..20 {
        vnodes.push(FakeNode::new(ControlType::Button, &format!("B{i}")).with_rect(10, 10, 50, 30));
    }
    let vbackend = FakeBackend::new(vnodes, vec![(0, false)]);
    let vcaps = FormatCaps {
        max_visited_nodes: 5, // root + G1 + G2 + B3 + B4 = 5 exactly
        max_children_per_container: 4,
        ..FormatCaps::default()
    };
    let vsnap = walk_tree(
        &vbackend,
        1,
        "Exact Cap",
        geom,
        vcaps,
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(vsnap.upstream_truncated);
    assert_eq!(
        vsnap.upstream_truncation_reason,
        Some(TruncationReason::VisitedCap)
    );
    // Only root and G1 should have had direct_children called; G2 must NOT be queried.
    assert_eq!(vbackend.children_reads.load(Ordering::Relaxed), 2);
    assert!(
        !vsnap.notes.iter().any(|n| n.contains("more items")),
        "no spurious ChildrenCap note allowed: {:?}",
        vsnap.notes
    );

    // 3. Bounded UTF-16 decode trims huge strings cleanly without splitting surrogate pairs.
    let mut wide: Vec<u16> = vec![b'A' as u16; 10];
    wide.push(0xD83D); // High surrogate of U+1F600
    wide.push(0xDE00); // Low surrogate
    let cut_mid_surrogate = decode_bstr_bounded(&wide, 11);
    assert_eq!(cut_mid_surrogate, "AAAAAAAAAA");
    let full = decode_bstr_bounded(&wide, 12);
    assert_eq!(full, "AAAAAAAAAA\u{1F600}");
}

#[test]
fn ocr_watchdog_distinguishes_disconnect_reaps_finished_and_caps_stuck_workers() {
    let blank = Bgra8Image::new_zeroed(32, 16).unwrap();
    let budget = OcrBudget::default();

    // 1. Disconnected worker -> OcrFailed ("worker ended"), NOT Timeout.
    let mut disc_wd = OcrWatchdog::new_with_spawner(
        Duration::from_millis(100),
        MAX_ABANDONED_OCR_WORKERS,
        Box::new(|| {
            let (tx, rx) = mpsc::channel::<OcrRequest>();
            let join = thread::spawn(move || {
                if let Ok(req) = rx.recv() {
                    drop(req.reply);
                }
            });
            Ok(OcrWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );
    let disc_err = disc_wd.run(blank.clone(), budget).err().unwrap();
    assert!(
        matches!(disc_err, TextExtractError::OcrFailed(ref m) if m.contains("worker ended")),
        "expected OcrFailed('worker ended'), got {disc_err:?}"
    );
    assert_eq!(disc_wd.abandoned_count(), 0);

    // 2. Three slow-but-alive OCR workers that finish after timeout do NOT disable OCR.
    let mut alive_wd = OcrWatchdog::new_with_spawner(
        Duration::from_millis(40),
        MAX_ABANDONED_OCR_WORKERS,
        Box::new(|| {
            let (tx, rx) = mpsc::channel::<OcrRequest>();
            let join = thread::spawn(move || {
                if let Ok(req) = rx.recv() {
                    thread::sleep(Duration::from_millis(75));
                    let _ = req.reply.send(OcrWorkerResult::Failed("late".into()));
                }
            });
            Ok(OcrWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );
    for i in 0..3 {
        let err = alive_wd.run(blank.clone(), budget).err().unwrap();
        assert!(
            matches!(err, TextExtractError::Timeout(_)),
            "slow OCR call {i} should time out"
        );
        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while alive_wd.abandoned_count() > 0 && Instant::now() < wait_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(alive_wd.abandoned_count(), 0);
        assert!(!alive_wd.is_refused());
    }

    // 3. Two truly stuck OCR workers disable OCR on the 3rd call without spawning a 3rd worker.
    let spawns = Arc::new(AtomicUsize::new(0));
    let spawns_ref = spawns.clone();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let mut stuck_wd = OcrWatchdog::new_with_spawner(
        Duration::from_millis(40),
        MAX_ABANDONED_OCR_WORKERS,
        Box::new(move || {
            spawns_ref.fetch_add(1, Ordering::SeqCst);
            let rel = release_rx.clone();
            let (tx, rx) = mpsc::channel::<OcrRequest>();
            let join = thread::spawn(move || {
                if let Ok(_req) = rx.recv() {
                    let _ = rel.lock().unwrap().recv_timeout(Duration::from_secs(5));
                }
            });
            Ok(OcrWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );

    assert!(matches!(
        stuck_wd.run(blank.clone(), budget).err().unwrap(),
        TextExtractError::Timeout(_)
    ));
    assert_eq!(stuck_wd.abandoned_count(), 1);
    assert!(matches!(
        stuck_wd.run(blank.clone(), budget).err().unwrap(),
        TextExtractError::Timeout(_)
    ));
    assert_eq!(stuck_wd.abandoned_count(), 2);
    assert!(stuck_wd.is_refused());

    let refused = stuck_wd.run(blank, budget).err().unwrap();
    assert!(
        matches!(refused, TextExtractError::OcrFailed(ref m) if m.contains("disabled")),
        "expected OcrFailed disabled message, got {refused:?}"
    );
    assert_eq!(spawns.load(Ordering::SeqCst), 2);

    drop(release_tx);
    drop(stuck_wd);
}

#[test]
fn document_50k_chars_and_second_document_at_zero_budget_set_document_cap() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let mut root = FakeNode::new(ControlType::Window, "Docs").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let doc = FakeNode::new(ControlType::Document, "Long Doc")
        .with_rect(10, 40, 780, 560)
        .with_doc(&"A".repeat(50_000));

    let backend = FakeBackend::new(vec![root, doc], vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Docs",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );
    assert_eq!(
        snap.roots[0].children[0]
            .value
            .as_deref()
            .map(|s| s.chars().count()),
        Some(16_385)
    );
    let out = format_snapshot(&snap);
    assert!(out.truncated);
    assert_eq!(
        out.truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );

    // Exact 16,385-char first doc + second eligible doc skipped because raw pool is 0 -> DocumentTextCap.
    let mut root2 = FakeNode::new(ControlType::Window, "Two Docs").with_rect(0, 0, 800, 600);
    root2.children = vec![1, 2];
    let doc1 = FakeNode::new(ControlType::Document, "First")
        .with_rect(10, 40, 780, 260)
        .with_doc(&"B".repeat(16_385));
    let doc2 = FakeNode::new(ControlType::Document, "Second")
        .with_rect(10, 280, 780, 560)
        .with_doc("Remainder");
    let backend2 = FakeBackend::new(vec![root2, doc1, doc2], vec![(0, false)]);
    let snap2 = walk_tree(
        &backend2,
        1,
        "Two Docs",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap2.upstream_truncated);
    assert_eq!(
        snap2.upstream_truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );
    assert_eq!(backend2.doc_reads.load(Ordering::Relaxed), 1);
}

#[test]
fn multiline_edit_9000_chars_uses_document_budget_and_sets_document_cap() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let mut root = FakeNode::new(ControlType::Window, "Editor").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let mut edit = FakeNode::new(ControlType::Edit, "Notes")
        .with_rect(10, 40, 780, 560)
        .with_doc(&"M".repeat(9_000));
    edit.props.is_multiline_edit = true;

    let backend = FakeBackend::new(vec![root, edit], vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Editor",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap.roots[0].children[0].state.is_document_text);
    assert!(
        !snap.upstream_truncated,
        "9,000 chars fits inside raw scan pool; core sets DocumentTextCap when cutting to display cap"
    );
    assert_eq!(
        snap.roots[0].children[0]
            .value
            .as_deref()
            .map(|s| s.chars().count()),
        Some(9_000)
    );
    let out = format_snapshot(&snap);
    assert!(out.truncated);
    assert_eq!(
        out.truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );
    let line = out
        .text
        .lines()
        .find(|l| l.contains("edt \"Notes\""))
        .unwrap();
    assert!(
        line.len() > 8_000,
        "multiline edit formatted line must keep 8,192 chars, got {}",
        line.len()
    );
}

#[test]
fn stub_tree_keeps_uia_result_when_ocr_is_unavailable_fails_or_times_out() {
    let geom = CaptureGeometry::new([0, 0], [500, 300], [500, 300]);
    let blank = Bgra8Image::new_zeroed(500, 300).unwrap();

    #[derive(Clone, Copy)]
    enum OcrBehavior {
        Unavailable,
        Failed,
        Timeout,
    }

    for (behavior, expected_substr) in [
        (OcrBehavior::Unavailable, "unavailable"),
        (OcrBehavior::Failed, "failed"),
        (OcrBehavior::Timeout, "timed out"),
    ] {
        let uia = UiaWatchdog::new_with_spawner(
            Duration::from_millis(200),
            Duration::from_millis(400),
            2,
            Box::new(|| {
                let (tx, rx) = mpsc::channel::<UiaRequest>();
                let join = thread::spawn(move || {
                    while let Ok(req) = rx.recv() {
                        let root = UiNode::new(ControlType::Window, "Sparse App")
                            .with_rect(0, 0, 500, 300)
                            .with_child(
                                UiNode::new(ControlType::Button, "Go").with_rect(10, 10, 60, 40),
                            );
                        let snap = TextSnapshot::new(
                            TextSource::Uia,
                            &req.window_title,
                            req.geometry,
                            root,
                        );
                        if req.reply.send(Ok(UiaWalkOutcome::ready(snap))).is_err() {
                            break;
                        }
                    }
                });
                Ok(UiaWorkerHandle {
                    tx,
                    join: Some(join),
                })
            }),
        );
        let ocr = OcrWatchdog::new_with_spawner(
            Duration::from_millis(40),
            2,
            Box::new(move || {
                let (tx, rx) = mpsc::channel::<OcrRequest>();
                let join = thread::spawn(move || {
                    if let Ok(req) = rx.recv() {
                        match behavior {
                            OcrBehavior::Unavailable => {
                                let _ = req.reply.send(OcrWorkerResult::Unavailable(
                                    OcrAvailability::NoLanguage,
                                ));
                            }
                            OcrBehavior::Failed => {
                                let _ = req
                                    .reply
                                    .send(OcrWorkerResult::Failed("simulated failure".into()));
                            }
                            OcrBehavior::Timeout => {
                                thread::sleep(Duration::from_millis(90));
                                let _ = req.reply.send(OcrWorkerResult::Failed("late".into()));
                            }
                        }
                    }
                });
                Ok(OcrWorkerHandle {
                    tx,
                    join: Some(join),
                })
            }),
        );

        let mut ext = TextExtractor::new_with_watchdogs(uia, ocr);
        let res = ext
            .extract_window_text_with_precheck(
                1,
                WindowPrecheck { elevated: false },
                "Sparse App",
                geom,
                Some(&blank),
                TextMode::Auto,
                || unreachable!(),
            )
            .expect("must return UIA result when OCR fallback cannot succeed");
        assert_eq!(res.formatted.source, TextSource::Uia);
        assert!(res.formatted.text.contains("btn \"Go\""));
        assert!(
            res.formatted.text.to_lowercase().contains(expected_substr),
            "expected note containing '{expected_substr}', got:\n{}",
            res.formatted.text
        );
    }
}

#[test]
fn fallback_ocr_uses_captured_image_geometry_not_stale_metadata() {
    let stale_geom = CaptureGeometry::new([10, 20], [200, 100], [200, 100]);
    let uia = UiaWatchdog::new_with_spawner(
        Duration::from_millis(200),
        Duration::from_millis(400),
        2,
        Box::new(|| {
            let (tx, rx) = mpsc::channel::<UiaRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    let root =
                        UiNode::new(ControlType::Window, "Canvas").with_rect(10, 20, 210, 120);
                    let snap =
                        TextSnapshot::new(TextSource::Uia, &req.window_title, req.geometry, root);
                    if req.reply.send(Ok(UiaWalkOutcome::ready(snap))).is_err() {
                        break;
                    }
                }
            });
            Ok(UiaWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );
    let ocr = OcrWatchdog::new_with_spawner(
        Duration::from_millis(500),
        2,
        Box::new(|| {
            let (tx, rx) = mpsc::channel::<OcrRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    let doc = OcrDocument {
                        width: req.image.width(),
                        height: req.image.height(),
                        partial: false,
                        failed: false,
                        text: "TARGET".into(),
                        words: vec![OcrWord {
                            x: 250,
                            y: 120,
                            w: 100,
                            h: 20,
                            text_off: 0,
                            text_len: 6,
                        }],
                    };
                    if req.reply.send(OcrWorkerResult::Ok(doc)).is_err() {
                        break;
                    }
                }
            });
            Ok(OcrWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );

    let mut ext = TextExtractor::new_with_watchdogs(uia, ocr);
    let res = ext
        .extract_window_text_with_precheck(
            1,
            WindowPrecheck { elevated: false },
            "Canvas",
            stale_geom,
            None,
            TextMode::Auto,
            || {
                Ok(CapturedPixels {
                    image: Bgra8Image::new_zeroed(400, 200).unwrap(),
                    origin: Some([50, 60]),
                })
            },
        )
        .expect("OCR fallback with fresh 400x200 image");

    assert_eq!(res.formatted.source, TextSource::Ocr);
    assert_eq!(res.geometry.source_size, [400, 200]);
    assert_eq!(res.geometry.overview_size, [400, 200]);
    assert_eq!(res.geometry.origin, [50, 60]);
    assert!(res.formatted.text.contains("source_size=\"400x200\""));
    let word_line = res
        .formatted
        .text
        .lines()
        .find(|l| l.contains("\"TARGET\""))
        .expect("TARGET line present");
    assert!(
        word_line.contains("@625,600,875,700"),
        "expected exact permille box @625,600,875,700, got: {word_line}"
    );
    assert!(
        !word_line.contains("offscreen"),
        "word inside 400x200 image must not be flagged offscreen: {word_line}"
    );
}

#[test]
fn walk_tree_container_note_escapes_quotes_and_backslashes_without_note_prefix() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let mut nodes = Vec::new();
    let mut root = FakeNode::new(ControlType::Window, r#"Folder "A\B""#).with_rect(0, 0, 800, 600);
    root.children = (1..=10).collect();
    nodes.push(root);
    for i in 1..=10 {
        nodes.push(
            FakeNode::new(ControlType::ListItem, &format!("Item-{i}")).with_rect(
                10,
                20 + i * 20,
                200,
                38 + i * 20,
            ),
        );
    }
    let backend = FakeBackend::new(nodes, vec![(0, false)]);
    let caps = FormatCaps {
        max_children_per_container: 4,
        ..FormatCaps::default()
    };
    let snap = walk_tree(
        &backend,
        1,
        r#"Folder "A\B""#,
        geom,
        caps,
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);
    assert!(
        out.text
            .contains(r#"# ... (+6 more items in "Folder \"A\\B\"")"#),
        "expected escaped container note without note: prefix:\n{}",
        out.text
    );
    assert!(!out.text.contains("# note: ... (+"));
}

#[test]
fn walk_tree_popup_nodes_carry_not_in_picture_and_omit_boxes() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let mut main = FakeNode::new(ControlType::Window, "Main").with_rect(0, 0, 800, 600);
    main.props.native_hwnd = 100;
    main.children = vec![1];
    let main_btn = FakeNode::new(ControlType::Button, "Host").with_rect(20, 20, 120, 50);

    let mut popup = FakeNode::new(ControlType::Window, "Menu Popup").with_rect(100, 100, 300, 240);
    popup.props.native_hwnd = 200;
    popup.children = vec![3];
    let popup_btn = FakeNode::new(ControlType::Button, "Choice").with_rect(110, 130, 220, 160);

    let backend = FakeBackend::new(
        vec![main, main_btn, popup, popup_btn],
        vec![(0, false), (2, true)],
    );
    let snap = walk_tree(
        &backend,
        100,
        "Main",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);
    let popup_line = out.text.lines().find(|l| l.contains("Menu Popup")).unwrap();
    assert!(popup_line.contains("(not-in-picture)"));
    assert!(!popup_line.contains(" @"));
    let choice_line = out.text.lines().find(|l| l.contains("Choice")).unwrap();
    assert!(!choice_line.contains(" @"));
    let host_line = out.text.lines().find(|l| l.contains("Host")).unwrap();
    assert!(host_line.contains(" @"));
}

#[test]
fn mandatory_label_parser_checks_alignment_ret_len_and_sid_bounds_fail_closed() {
    use windows::Win32::Security::{PSID, SID_AND_ATTRIBUTES, TOKEN_MANDATORY_LABEL};

    // Build an aligned buffer containing a TOKEN_MANDATORY_LABEL followed by a 1-subauthority SID.
    let label_size = size_of::<TOKEN_MANDATORY_LABEL>();
    let sid_off = label_size;
    let total_bytes = sid_off + 12; // 8-byte SID header + 1 u32 RID
    let word_len = total_bytes.div_ceil(size_of::<usize>());

    let make_buf = |sub_count: u8, rid: u32, sid_ptr_override: Option<usize>| -> Vec<usize> {
        let mut buf = vec![0usize; word_len];
        let base = buf.as_mut_ptr() as *mut u8;
        let sid_addr = sid_ptr_override.unwrap_or_else(|| (base as usize) + sid_off);
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: PSID(sid_addr as *mut core::ffi::c_void),
                Attributes: 0,
            },
        };
        unsafe {
            std::ptr::write_unaligned(base.cast::<TOKEN_MANDATORY_LABEL>(), label);
            let sid_bytes = base.add(sid_off);
            *sid_bytes = 1; // Revision = 1
            *sid_bytes.add(1) = sub_count;
            // IdentifierAuthority = SECURITY_MANDATORY_LABEL_AUTHORITY (0,0,0,0,0,16)
            *sid_bytes.add(7) = 16;
            std::ptr::write_unaligned(sid_bytes.add(8).cast::<u32>(), rid);
        }
        buf
    };

    // Valid medium integrity (0x2000) -> Some(false).
    let med = make_buf(1, 0x2000, None);
    assert_eq!(
        parse_mandatory_label_high_il(&med, total_bytes),
        Some(false)
    );

    // Valid high integrity (0x3000) -> Some(true).
    let high = make_buf(1, 0x3000, None);
    assert_eq!(
        parse_mandatory_label_high_il(&high, total_bytes),
        Some(true)
    );

    // Short ret_len (< size_of::<TOKEN_MANDATORY_LABEL>()) -> None (fail closed).
    assert_eq!(parse_mandatory_label_high_il(&med, label_size - 1), None);
    // ret_len exceeding buffer -> None.
    assert_eq!(
        parse_mandatory_label_high_il(&med, word_len * size_of::<usize>() + 8),
        None
    );
    // ret_len truncating the SID sub-authority -> None.
    assert_eq!(parse_mandatory_label_high_il(&med, sid_off + 10), None);
    // SID sub-authority count == 0 -> None.
    let zero_sub = make_buf(0, 0x2000, None);
    assert_eq!(parse_mandatory_label_high_il(&zero_sub, total_bytes), None);
    // SID claiming 4 sub-authorities when buffer only holds 1 -> None.
    let oob_sub = make_buf(4, 0x2000, None);
    assert_eq!(parse_mandatory_label_high_il(&oob_sub, total_bytes), None);
    // SID pointer pointing outside buffer -> None.
    let bad_ptr = make_buf(1, 0x2000, Some(0x1000));
    assert_eq!(parse_mandatory_label_high_il(&bad_ptr, total_bytes), None);
}

#[test]
fn elevated_target_precheck_refuses_uia_and_falls_back_to_ocr_in_auto_mode() {
    let uia_calls = Arc::new(AtomicUsize::new(0));
    let uia_calls_ref = uia_calls.clone();
    let uia = UiaWatchdog::new_with_spawner(
        Duration::from_millis(200),
        Duration::from_millis(400),
        2,
        Box::new(move || {
            uia_calls_ref.fetch_add(1, Ordering::SeqCst);
            panic!("UIA worker must never be spawned for an elevated target");
        }),
    );
    let ocr = OcrWatchdog::new_with_spawner(
        Duration::from_millis(500),
        2,
        Box::new(|| {
            let (tx, rx) = mpsc::channel::<OcrRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    let doc = OcrDocument {
                        width: req.image.width(),
                        height: req.image.height(),
                        partial: false,
                        failed: false,
                        text: "ADMIN".into(),
                        words: vec![OcrWord {
                            x: 20,
                            y: 20,
                            w: 80,
                            h: 20,
                            text_off: 0,
                            text_len: 5,
                        }],
                    };
                    if req.reply.send(OcrWorkerResult::Ok(doc)).is_err() {
                        break;
                    }
                }
            });
            Ok(OcrWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );

    let mut ext = TextExtractor::new_with_watchdogs(uia, ocr);
    let geom = CaptureGeometry::new([0, 0], [320, 200], [320, 200]);
    let img = Bgra8Image::new_zeroed(320, 200).unwrap();
    let elevated = WindowPrecheck { elevated: true };

    // TextMode::Uia -> ElevatedWindow error without touching UIA.
    let uia_err = ext
        .extract_window_text_with_precheck(
            42,
            elevated,
            "Elevated App",
            geom,
            Some(&img),
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap_err();
    assert!(matches!(uia_err, TextExtractError::ElevatedWindow(_)));
    assert_eq!(uia_calls.load(Ordering::SeqCst), 0);

    // TextMode::Auto -> OCR of captured pixels with fallback_reason = "elevated_target".
    let auto_res = ext
        .extract_window_text_with_precheck(
            42,
            elevated,
            "Elevated App",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .expect("Auto mode on elevated target must use OCR");
    assert_eq!(auto_res.formatted.source, TextSource::Ocr);
    assert_eq!(auto_res.fallback_reason.as_deref(), Some("elevated_target"));
    assert!(auto_res.formatted.text.contains("\"ADMIN\""));
    assert_eq!(uia_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn nested_allowed_popup_of_any_control_type_is_marked_not_in_picture_with_no_boxes() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let cases = [
        (ControlType::Pane, "Pane Popup"),
        (ControlType::Menu, "Menu Popup"),
        (ControlType::List, "List Popup"),
        (ControlType::Unknown, "Unknown Popup"),
        (ControlType::Window, "Window Popup"),
    ];

    for (ct, popup_name) in cases {
        let mut root = FakeNode::new(ControlType::Window, "Host App").with_rect(0, 0, 800, 600);
        root.props.native_hwnd = 100;
        root.children = vec![1, 2];

        let host_btn = FakeNode::new(ControlType::Button, "Host Button").with_rect(20, 20, 140, 50);

        // Popup nested strictly BELOW the owner (NOT listed as a separate root in open.roots).
        let mut nested_popup = FakeNode::new(ct, popup_name).with_rect(40, 40, 280, 200);
        nested_popup.props.native_hwnd = 200;
        nested_popup.children = vec![3];

        let mut popup_item =
            FakeNode::new(ControlType::Button, "Popup Child Item").with_rect(50, 60, 220, 96);
        popup_item.props.native_hwnd = 201;

        let mut backend = FakeBackend::new(
            vec![root, host_btn, nested_popup, popup_item],
            vec![(0, false)],
        );
        backend.allowed_popups.insert(200);
        backend.hwnd_roots.insert(201, 200);

        let snap = walk_tree(
            &backend,
            100,
            "Host App",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);

        let host_line = out
            .text
            .lines()
            .find(|l| l.contains("\"Host Button\""))
            .unwrap_or_else(|| panic!("missing Host Button for {ct:?}:\n{}", out.text));
        assert!(
            host_line.contains(" @"),
            "target-window button must keep @box for {ct:?}:\n{host_line}"
        );

        let popup_line = out
            .text
            .lines()
            .find(|l| l.contains(popup_name))
            .unwrap_or_else(|| panic!("missing nested popup line for {ct:?}:\n{}", out.text));
        assert!(
            popup_line.contains("not-in-picture"),
            "nested popup of type {ct:?} must have (not-in-picture):\n{popup_line}\nfull:\n{}",
            out.text
        );
        assert!(
            !popup_line.contains(" @"),
            "nested popup of type {ct:?} must NOT have @box:\n{popup_line}"
        );

        let child_line = out
            .text
            .lines()
            .find(|l| l.contains("\"Popup Child Item\""))
            .unwrap_or_else(|| panic!("missing popup child for {ct:?}:\n{}", out.text));
        assert!(
            !child_line.contains(" @"),
            "descendant of nested popup ({ct:?}) must NOT have @box:\n{child_line}"
        );
        assert!(
            !child_line.contains("not-in-picture"),
            "popup child should not repeat (not-in-picture) from its popup parent:\n{child_line}"
        );
    }
}

#[test]
fn ga_root_scope_drops_foreign_child_hwnd_subtree_and_keeps_target_and_popup_children() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    let mut root = FakeNode::new(ControlType::Window, "Host App").with_rect(0, 0, 800, 600);
    root.props.native_hwnd = 100;
    root.children = vec![1, 3, 6];

    // Child HWND (WS_CHILD, different process e.g. WebView2) whose GA_ROOT is target (100): KEPT.
    let mut webview_child =
        FakeNode::new(ControlType::Pane, "WebView Host").with_rect(10, 10, 400, 200);
    webview_child.props.native_hwnd = 701;
    webview_child.children = vec![2];
    let webview_btn = FakeNode::new(ControlType::Button, "WebView OK").with_rect(20, 20, 120, 50);

    // Non-top-level child HWND (WS_CHILD) whose GA_ROOT is foreign window 999: DROPPED with subtree
    // including HWND-less descendants.
    let mut foreign_child =
        FakeNode::new(ControlType::Pane, "Foreign Embedded Pane").with_rect(10, 220, 400, 380);
    foreign_child.props.native_hwnd = 888;
    foreign_child.children = vec![4];
    let mut foreign_no_hwnd =
        FakeNode::new(ControlType::Group, "Foreign NoHwnd Group").with_rect(20, 230, 380, 360);
    foreign_no_hwnd.children = vec![5];
    let foreign_secret = FakeNode::new(ControlType::Edit, "Foreign Secret")
        .with_rect(30, 250, 300, 280)
        .with_value("ForeignChildLeak");

    // HWND-less container under target holding a child HWND whose GA_ROOT is an allowed popup (200): KEPT.
    let mut wrapper = FakeNode::new(ControlType::Group, "Wrapper").with_rect(0, 0, 800, 600);
    wrapper.children = vec![7];
    let mut popup_child =
        FakeNode::new(ControlType::Button, "Allowed Popup Child").with_rect(50, 400, 220, 440);
    popup_child.props.native_hwnd = 205;

    let mut backend = FakeBackend::new(
        vec![
            root,
            webview_child,
            webview_btn,
            foreign_child,
            foreign_no_hwnd,
            foreign_secret,
            wrapper,
            popup_child,
        ],
        vec![(0, false)],
    );
    backend.allowed_popups.insert(200);
    backend.hwnd_roots.insert(701, 100);
    backend.hwnd_roots.insert(888, 999);
    backend.hwnd_roots.insert(205, 200);

    let snap = walk_tree(
        &backend,
        100,
        "Host App",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(out.text.contains("WebView OK"));
    assert!(out.text.contains("Allowed Popup Child"));
    assert!(
        !out.text.contains("Foreign Embedded Pane"),
        "foreign GA_ROOT child HWND must be dropped:\n{}",
        out.text
    );
    assert!(!out.text.contains("Foreign NoHwnd Group"));
    assert!(!out.text.contains("Foreign Secret"));
    assert!(!out.text.contains("ForeignChildLeak"));
}

#[test]
fn document_and_multiline_edit_value_and_leaf_hidden_password_are_omitted_fail_closed() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    // 1. Document with Value "User bob Password hunter2" + password Edit child -> omitted.
    {
        let mut root =
            FakeNode::new(ControlType::Window, "Auth Value Doc").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let mut doc = FakeNode::new(ControlType::Document, "Login Doc")
            .with_rect(10, 10, 780, 580)
            .with_value("User bob Password hunter2");
        doc.children = vec![2, 3];
        let user = FakeNode::new(ControlType::Edit, "User")
            .with_rect(20, 40, 300, 70)
            .with_value("bob");
        let mut pass = FakeNode::new(ControlType::Edit, "Password")
            .with_rect(20, 80, 300, 110)
            .with_value("hunter2");
        pass.props.uia_is_password = true;

        let backend = FakeBackend::new(vec![root, doc, user, pass], vec![(0, false)]);
        let snap = walk_tree(
            &backend,
            1,
            "Auth Value Doc",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert!(
            !out.text.contains("hunter2"),
            "Document Value leaked password:\n{}",
            out.text
        );
        assert!(
            out.text.contains("document text omitted"),
            "expected omission note:\n{}",
            out.text
        );
    }

    // 2. Multiline Edit with Value "User bob Password hunter2" + password child -> omitted.
    {
        let mut root =
            FakeNode::new(ControlType::Window, "Auth Multi Edit").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let mut edit = FakeNode::new(ControlType::Edit, "Rich Form")
            .with_rect(10, 10, 780, 580)
            .with_value("User bob Password hunter2");
        edit.props.is_multiline_edit = true;
        edit.children = vec![2];
        let mut pass = FakeNode::new(ControlType::Edit, "Nested Secret")
            .with_rect(20, 80, 300, 110)
            .with_value("hunter2");
        pass.props.uia_is_password = true;

        let backend = FakeBackend::new(vec![root, edit, pass], vec![(0, false)]);
        let snap = walk_tree(
            &backend,
            1,
            "Auth Multi Edit",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert!(
            !out.text.contains("hunter2"),
            "Multiline Edit Value leaked password:\n{}",
            out.text
        );
        assert!(
            out.text.contains("document text omitted"),
            "expected omission note:\n{}",
            out.text
        );
    }

    // 3. Document -> Text label (leaf type, not expanded during walk) -> password Edit ->
    //    caught by has_password_descendant; omitted from both Value and TextPattern.
    {
        let mut root =
            FakeNode::new(ControlType::Window, "Leaf Hidden PW").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let mut doc = FakeNode::new(ControlType::Document, "Wrapped Form")
            .with_rect(10, 10, 780, 580)
            .with_value("User bob Password hunter2")
            .with_doc("User bob Password hunter2");
        doc.children = vec![2];
        let mut label = FakeNode::new(ControlType::Text, "Password:").with_rect(20, 40, 200, 70);
        label.children = vec![3];
        let mut pass = FakeNode::new(ControlType::Edit, "Password")
            .with_rect(20, 80, 300, 110)
            .with_value("hunter2");
        pass.props.uia_is_password = true;

        let backend = FakeBackend::new(vec![root, doc, label, pass], vec![(0, false)]);
        let snap = walk_tree(
            &backend,
            1,
            "Leaf Hidden PW",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_eq!(backend.password_checks.load(Ordering::Relaxed), 1);
        assert_eq!(backend.doc_reads.load(Ordering::Relaxed), 0);
        assert!(
            !out.text.contains("hunter2"),
            "Leaf-nested password leaked via Document:\n{}",
            out.text
        );
        assert!(
            out.text.contains("document text omitted"),
            "expected omission note for leaf-nested password:\n{}",
            out.text
        );
    }

    // 4. Descendant password search returns error -> fail closed, omit document text with note.
    {
        let mut root =
            FakeNode::new(ControlType::Window, "Search Error Doc").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let mut doc = FakeNode::new(ControlType::Document, "Unverifiable Doc")
            .with_rect(10, 10, 780, 580)
            .with_value("User bob Password hunter2")
            .with_doc("User bob Password hunter2");
        doc.fail_password_search = true;

        let backend = FakeBackend::new(vec![root, doc], vec![(0, false)]);
        let snap = walk_tree(
            &backend,
            1,
            "Search Error Doc",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_eq!(backend.password_checks.load(Ordering::Relaxed), 1);
        assert_eq!(backend.doc_reads.load(Ordering::Relaxed), 0);
        assert!(
            !out.text.contains("hunter2"),
            "Document text leaked when password search failed:\n{}",
            out.text
        );
        assert!(
            out.text.contains("document text omitted"),
            "expected omission note on search failure:\n{}",
            out.text
        );
    }

    // 5. Completely walked leaf-free document still runs the descendant password search before
    //    emitting document text.
    {
        let mut root =
            FakeNode::new(ControlType::Window, "Complete Walk Doc").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let mut doc = FakeNode::new(ControlType::Document, "Plain Notes")
            .with_rect(10, 10, 780, 580)
            .with_doc("Safe completely walked document body");
        doc.children = vec![2];
        let mut grp = FakeNode::new(ControlType::Group, "Section").with_rect(20, 20, 400, 200);
        grp.children = vec![3];
        let normal_edit = FakeNode::new(ControlType::Edit, "Title")
            .with_rect(30, 30, 200, 60)
            .with_value("Hello");

        let backend = FakeBackend::new(vec![root, doc, grp, normal_edit], vec![(0, false)]);
        let snap = walk_tree(
            &backend,
            1,
            "Complete Walk Doc",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_eq!(
            backend.password_checks.load(Ordering::Relaxed),
            1,
            "FindFirst must run even for a completely walked leaf-free document"
        );
        assert!(
            out.text.contains("Safe completely walked document body"),
            "completely walked password-free document text must be emitted:\n{}",
            out.text
        );
    }
}

#[test]
fn scrolled_2000_row_list_keeps_all_100_visible_tail_rows() {
    let geom = CaptureGeometry::new([0, 0], [1000, 800], [1000, 800]);
    let mut nodes = Vec::with_capacity(2_002);
    let mut root = FakeNode::new(ControlType::Window, "Scrolled App").with_rect(0, 0, 1000, 800);
    root.children = vec![1];
    nodes.push(root);

    let mut list = FakeNode::new(ControlType::List, "Long List").with_rect(0, 0, 1000, 800);
    list.children = (2..=2_001).collect();
    nodes.push(list);

    // Rows 1..=1900 are offscreen (scrolled above viewport); rows 1901..=2000 are visible.
    for row in 1..=2_000usize {
        let mut item = FakeNode::new(ControlType::ListItem, &format!("Row {row}"))
            .with_value(&format!("Val {row}"));
        if row <= 1_900 {
            item.props.offscreen = true;
            item.props.rect = Some(ScreenRect::new(10, -200, 300, -180));
        } else {
            let rel = (row - 1_901) as i32;
            let y = 20 + (rel % 25) * 28;
            item.props.offscreen = false;
            item.props.rect = Some(ScreenRect::new(10, y, 300, y + 24));
        }
        nodes.push(item);
    }

    let backend = FakeBackend::new(nodes, vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Scrolled App",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(out.truncated);
    assert_eq!(out.truncation_reason, Some(TruncationReason::ChildrenCap));
    assert!(
        backend.scan_reads.load(Ordering::Relaxed) <= 2_001,
        "expected cheap scan reads <= 2001, got {}",
        backend.scan_reads.load(Ordering::Relaxed)
    );
    assert!(
        backend.base_reads.load(Ordering::Relaxed) <= 502,
        "expected full base reads <= 502 (root + list + 500 picked), got {}",
        backend.base_reads.load(Ordering::Relaxed)
    );
    assert!(
        backend.value_reads.load(Ordering::Relaxed) <= 502,
        "expected value reads <= 502, got {}",
        backend.value_reads.load(Ordering::Relaxed)
    );
    for row in 1_901..=2_000usize {
        let needle = format!("\"Row {row}\"");
        assert!(
            out.text.contains(&needle),
            "missing visible tail row {needle} in output"
        );
    }
}

#[test]
fn unreadable_popup_and_failed_get_element_record_subtree_unreadable() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    // 1. An owned popup root that failed to open records SubtreeUnreadable + note.
    {
        let root =
            FakeNode::new(ControlType::Window, "Popup Failure Host").with_rect(0, 0, 800, 600);
        let mut backend = FakeBackend::new(vec![root], vec![(0, false)]);
        backend.unreadable_popups = 1;
        let snap = walk_tree(
            &backend,
            1,
            "Popup Failure Host",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert!(snap.upstream_truncated);
        assert_eq!(
            snap.upstream_truncation_reason,
            Some(TruncationReason::SubtreeUnreadable)
        );
        let out = format_snapshot(&snap);
        assert!(out.truncated);
        assert!(out.text.contains("truncated=\"true\""));
        assert!(out.text.contains("subtree_unreadable"));
        assert!(out.text.contains("owned popup could not be read"));
    }

    // 2. A container whose direct_children had GetElement failures records SubtreeUnreadable
    //    and marks the container incomplete (so document text on it is omitted).
    {
        let mut root =
            FakeNode::new(ControlType::Window, "Partial GetElement").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let mut doc = FakeNode::new(ControlType::Document, "Partial Doc")
            .with_rect(10, 10, 780, 580)
            .with_doc("May hide password");
        doc.children = vec![2];
        doc.failed_child_reads = 2;
        let ok_btn =
            FakeNode::new(ControlType::Button, "Surviving Button").with_rect(20, 20, 140, 50);

        let backend = FakeBackend::new(vec![root, doc, ok_btn], vec![(0, false)]);
        let snap = walk_tree(
            &backend,
            1,
            "Partial GetElement",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert!(snap.upstream_truncated);
        assert_eq!(
            snap.upstream_truncation_reason,
            Some(TruncationReason::SubtreeUnreadable)
        );
        let out = format_snapshot(&snap);
        assert!(out.truncated);
        assert!(out.text.contains("subtree_unreadable"));
        assert!(out.text.contains("Surviving Button"));
        assert!(!out.text.contains("May hide password"));
        assert!(out.text.contains("document text omitted"));
    }
}

#[test]
fn sparse_tree_rechecks_protection_before_returning_uia_after_ocr_failure() {
    let geom = CaptureGeometry::new([0, 0], [500, 300], [500, 300]);
    let blank = Bgra8Image::new_zeroed(500, 300).unwrap();

    let make_extractor = || {
        let uia = UiaWatchdog::new_with_spawner(
            Duration::from_millis(200),
            Duration::from_millis(400),
            2,
            Box::new(|| {
                let (tx, rx) = mpsc::channel::<UiaRequest>();
                let join = thread::spawn(move || {
                    while let Ok(req) = rx.recv() {
                        let root = UiNode::new(ControlType::Window, "Protected Race")
                            .with_rect(0, 0, 500, 300)
                            .with_child(
                                UiNode::new(ControlType::Button, "SecretBtn")
                                    .with_rect(10, 10, 80, 40),
                            );
                        let snap = TextSnapshot::new(
                            TextSource::Uia,
                            &req.window_title,
                            req.geometry,
                            root,
                        );
                        if req.reply.send(Ok(UiaWalkOutcome::ready(snap))).is_err() {
                            break;
                        }
                    }
                });
                Ok(UiaWorkerHandle {
                    tx,
                    join: Some(join),
                })
            }),
        );
        let ocr = OcrWatchdog::new_with_spawner(
            Duration::from_millis(200),
            2,
            Box::new(|| {
                let (tx, rx) = mpsc::channel::<OcrRequest>();
                let join = thread::spawn(move || {
                    while let Ok(req) = rx.recv() {
                        if req
                            .reply
                            .send(OcrWorkerResult::Failed("simulated ocr failure".into()))
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                Ok(OcrWorkerHandle {
                    tx,
                    join: Some(join),
                })
            }),
        );
        TextExtractor::new_with_watchdogs(uia, ocr)
    };

    // 1. Text-only path (image=None) where capture_pixels fails/refuses and recheck reports protected.
    let mut ext1 = make_extractor();
    let err1 = ext1
        .extract_window_text_with_precheck_and_guard(
            1,
            WindowPrecheck { elevated: false },
            "Protected Race",
            geom,
            None,
            TextMode::Auto,
            || Err("capture refused (protected)".into()),
            || true,
        )
        .unwrap_err();
    assert!(
        matches!(err1, TextExtractError::ProtectedWindow(_)),
        "expected ProtectedWindow when recheck returns true after capture failure, got {err1:?}"
    );

    // 2. OCR failure path where recheck reports protected -> ProtectedWindow, zero text.
    let mut ext2 = make_extractor();
    let err2 = ext2
        .extract_window_text_with_precheck_and_guard(
            1,
            WindowPrecheck { elevated: false },
            "Protected Race",
            geom,
            Some(&blank),
            TextMode::Auto,
            || unreachable!(),
            || true,
        )
        .unwrap_err();
    assert!(
        matches!(err2, TextExtractError::ProtectedWindow(_)),
        "expected ProtectedWindow when recheck returns true after OCR failure, got {err2:?}"
    );
}

#[test]
fn protected_child_root_hwnd_is_dropped_via_per_walk_cache_and_marks_parent_incomplete() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    let mut root = FakeNode::new(ControlType::Window, "Host Window").with_rect(0, 0, 800, 600);
    root.props.native_hwnd = 1;
    root.children = vec![1];

    let mut doc = FakeNode::new(ControlType::Document, "Doc Container")
        .with_rect(10, 10, 780, 580)
        .with_doc("Should be omitted because protected child dropped");
    doc.children = vec![2, 3, 4];

    // Two distinct child HWNDs sharing the same protected root HWND 500.
    let mut protected_a =
        FakeNode::new(ControlType::Button, "Protected Secret A").with_rect(20, 20, 180, 60);
    protected_a.props.native_hwnd = 501;

    let mut protected_b =
        FakeNode::new(ControlType::Button, "Protected Secret B").with_rect(20, 70, 180, 110);
    protected_b.props.native_hwnd = 502;

    let mut safe_btn =
        FakeNode::new(ControlType::Button, "Safe Sibling").with_rect(20, 120, 180, 160);
    safe_btn.props.native_hwnd = 101;

    let mut backend = FakeBackend::new(
        vec![root, doc, protected_a, protected_b, safe_btn],
        vec![(0, false)],
    );
    backend.allowed_popups.insert(500);
    backend.hwnd_roots.insert(501, 500);
    backend.hwnd_roots.insert(502, 500);
    backend.hwnd_roots.insert(101, 1);
    backend.protected_root_hwnds.insert(500);

    let snap = walk_tree(
        &backend,
        1,
        "Host Window",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(
        !out.text.contains("Protected Secret A") && !out.text.contains("Protected Secret B"),
        "children under protected root HWND must be dropped:\n{}",
        out.text
    );
    assert!(
        !out.text
            .contains("Should be omitted because protected child dropped"),
        "parent document with dropped protected child must be marked incomplete:\n{}",
        out.text
    );
    assert!(
        out.text
            .contains("document text omitted: subtree was not completely walked"),
        "expected incomplete-subtree document omission note:\n{}",
        out.text
    );
    assert!(
        out.text.contains("Safe Sibling"),
        "unprotected sibling must still be emitted:\n{}",
        out.text
    );
    assert_eq!(
        backend.protected_checks.load(Ordering::Relaxed),
        2,
        "per-walk cache must query is_root_hwnd_protected once for root 1 and once for root 500"
    );
}

#[test]
fn target_becoming_protected_during_walk_returns_error_in_uia_and_auto() {
    use std::sync::atomic::AtomicBool;

    let geom = CaptureGeometry::new([0, 0], [600, 400], [600, 400]);

    for mode in [TextMode::Uia, TextMode::Auto] {
        let became_protected = Arc::new(AtomicBool::new(false));
        let flag_for_worker = Arc::clone(&became_protected);
        let uia = UiaWatchdog::new_with_spawner(
            Duration::from_millis(200),
            Duration::from_millis(400),
            2,
            Box::new(move || {
                let flag = Arc::clone(&flag_for_worker);
                let (tx, rx) = mpsc::channel::<UiaRequest>();
                let join = thread::spawn(move || {
                    while let Ok(req) = rx.recv() {
                        // Simulate the target enabling display affinity mid-walk.
                        flag.store(true, Ordering::Release);
                        let root = UiNode::new(ControlType::Window, "Mid-Walk Protected")
                            .with_rect(0, 0, 600, 400)
                            .with_child(
                                UiNode::new(ControlType::Button, "Sensitive One")
                                    .with_rect(10, 10, 120, 40),
                            )
                            .with_child(
                                UiNode::new(ControlType::Button, "Sensitive Two")
                                    .with_rect(10, 50, 120, 80),
                            )
                            .with_child(
                                UiNode::new(ControlType::Button, "Sensitive Three")
                                    .with_rect(10, 90, 120, 120),
                            );
                        let snap = TextSnapshot::new(
                            TextSource::Uia,
                            &req.window_title,
                            req.geometry,
                            root,
                        );
                        if req.reply.send(Ok(UiaWalkOutcome::ready(snap))).is_err() {
                            break;
                        }
                    }
                });
                Ok(UiaWorkerHandle {
                    tx,
                    join: Some(join),
                })
            }),
        );
        let ocr = OcrWatchdog::new_with_spawner(
            Duration::from_millis(200),
            2,
            Box::new(|| unreachable!("OCR must not run for a non-stub UIA tree")),
        );
        let mut ext = TextExtractor::new_with_watchdogs(uia, ocr);

        let flag_for_recheck = Arc::clone(&became_protected);
        let res = ext.extract_window_text_with_precheck_and_guard(
            1,
            WindowPrecheck { elevated: false },
            "Mid-Walk Protected",
            geom,
            None,
            mode,
            || unreachable!("capture_pixels must not run"),
            move || flag_for_recheck.load(Ordering::Acquire),
        );
        assert!(
            matches!(res, Err(TextExtractError::ProtectedWindow(_))),
            "expected ProtectedWindow in {mode:?} when target becomes protected during walk, got {res:?}"
        );
    }
}

fn synth_alnum_40(seed: u64) -> String {
    const ALNUM: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut x = seed.max(1);
    let mut out = String::with_capacity(40);
    for i in 0..40usize {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let ch = match i {
            0 => 'K',
            1 => 'q',
            2 => '7',
            _ => ALNUM[(x as usize) % ALNUM.len()] as char,
        };
        out.push(ch);
    }
    out
}

fn synth_ghp_token(seed: u64) -> String {
    let body = synth_alnum_40(seed);
    format!("{}{}_{}", "g", "hp", &body[..36])
}

fn synth_jwt_token(seed: u64) -> (String, String) {
    let hdr = format!("{}{}", "eyJ", "hbGciOiJIUzI1NiJ9");
    let pay = format!("{}{}", "eyJ", "zdWIiOiJ1c2VyMTIzNCJ9");
    let sig = synth_alnum_40(seed);
    let full = format!("{hdr}.{pay}.{sig}");
    (full, sig)
}

fn synth_kw_secret(seed: u64) -> (String, String) {
    let body = synth_alnum_40(seed);
    let full = format!("{}_{}={body}", "api", "token");
    (full, body)
}

fn assert_no_8char_window(output: &str, secret: &str, label: &str) {
    let chars: Vec<char> = secret.chars().collect();
    assert!(chars.len() >= 8);
    for w in chars.windows(8) {
        let needle: String = w.iter().collect();
        assert!(
            !output.contains(&needle),
            "[{label}] 8-char secret window '{needle}' leaked in output"
        );
    }
}

#[test]
fn masking_a_edit_value_secret_at_char_230_of_400_is_masked() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let (kw_full, kw_body) = synth_kw_secret(101);
    let ghp = synth_ghp_token(102);
    let (jwt_full, jwt_sig) = synth_jwt_token(103);

    // Case 1a: 400-char Edit value with 242 non-BMP prefix chars (484 UTF-16 units) + ' ' +
    // 40-char token at kept chars 243..283 (UTF-16 units 485..525). Crosses BOTH the old
    // 514-unit decode cut (leaving 29 truncated token chars, 10 of which fit inside 253)
    // and the old 256-char display cap.
    let mut utf16_242 = "\u{1F4C4}".repeat(242);
    utf16_242.push(' ');
    utf16_242.push_str(&ghp);
    let rem_242 = 400usize.saturating_sub(utf16_242.chars().count());
    utf16_242.push_str(&"x".repeat(rem_242));
    assert_eq!(utf16_242.chars().count(), 400);
    assert!(utf16_242.encode_utf16().count() > 514);

    // Case 1b: 245 non-BMP prefix chars (490 UTF-16 units) + ' ' + 40-char token at units
    // 491..531 (kept chars 246..286).
    let mut utf16_245 = "\u{1F4C4}".repeat(245);
    utf16_245.push(' ');
    utf16_245.push_str(&ghp);
    let rem_245 = 400usize.saturating_sub(utf16_245.chars().count());
    utf16_245.push_str(&"x".repeat(rem_245));
    assert_eq!(utf16_245.chars().count(), 400);

    // Case 1c: 229 non-BMP prefix chars (458 UTF-16 units) + ' ' + 84-char JWT at units
    // 459..543 (crosses old 514-unit cut and 256-char cap; `[secret:jwt]` fits inside 253).
    let mut utf16_jwt = "\u{1F4C4}".repeat(229);
    utf16_jwt.push(' ');
    utf16_jwt.push_str(&jwt_full);
    let rem_jwt = 400usize.saturating_sub(utf16_jwt.chars().count());
    utf16_jwt.push_str(&"x".repeat(rem_jwt));
    assert_eq!(utf16_jwt.chars().count(), 400);
    assert!(utf16_jwt.encode_utf16().count() > 514);

    // Case 2a: 400-char ASCII Edit value with token at chars 230..270 (crosses 256 display cap;
    // its 21-char marker fits inside 253 so secrets_masked >= 1 is directly observable).
    let mut ascii_230 = "a".repeat(229);
    ascii_230.push(' ');
    ascii_230.push_str(&ghp);
    let rem2 = 400usize.saturating_sub(ascii_230.chars().count());
    ascii_230.push_str(&"z".repeat(rem2));
    assert_eq!(ascii_230.chars().count(), 400);

    // Case 2b: 400-char ASCII Edit value with token at chars 250..290 (crosses 256 display cap).
    let mut ascii_250 = "a".repeat(249);
    ascii_250.push(' ');
    ascii_250.push_str(&ghp);
    let rem2b = 400usize.saturating_sub(ascii_250.chars().count());
    ascii_250.push_str(&"z".repeat(rem2b));
    assert_eq!(ascii_250.chars().count(), 400);

    // Case 3: 400-char ASCII Edit value with keyword=40-alnum starting at char 230 (crosses 256).
    let mut ascii_kw = "a".repeat(229);
    ascii_kw.push(' ');
    ascii_kw.push_str(&kw_full);
    let rem3 = 400usize.saturating_sub(ascii_kw.chars().count());
    ascii_kw.push_str(&"z".repeat(rem3));
    assert_eq!(ascii_kw.chars().count(), 400);

    for (label, val, secret_body, expect_visible_marker) in [
        ("utf16-242-cross-514", utf16_242, ghp.as_str(), false),
        ("utf16-245-cross-514", utf16_245, ghp.as_str(), false),
        ("utf16-229-jwt-cross-514", utf16_jwt, jwt_sig.as_str(), true),
        ("ascii-230-token", ascii_230, ghp.as_str(), true),
        ("ascii-250-token", ascii_250, ghp.as_str(), false),
        ("ascii-230-kw", ascii_kw, kw_body.as_str(), false),
    ] {
        let mut root = FakeNode::new(ControlType::Window, "ValMask").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let edit = FakeNode::new(ControlType::Edit, "Field")
            .with_rect(10, 40, 700, 80)
            .with_value(&val);
        let backend = FakeBackend::new(vec![root, edit], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "ValMask",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, secret_body, label);
        if expect_visible_marker {
            assert!(
                out.secrets_masked >= 1,
                "[{label}] expected secrets_masked >= 1, got {}:\n{}",
                out.secrets_masked,
                out.text
            );
        }
    }
}

#[test]
fn masking_b_name_secret_at_char_180_of_300_is_masked() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let (kw_full, kw_body) = synth_kw_secret(201);
    let (jwt_full, jwt_sig) = synth_jwt_token(202);
    let ghp = synth_ghp_token(203);

    // Case 1: 300-char Name with 179 non-BMP prefix chars (358 UTF-16 units) + ' ' + JWT starting
    // at char 180 (marker `[secret:jwt]` is 12 chars so 180+12 <= 197 fits inside 200-char cap).
    let mut utf16_name = "\u{1F4C4}".repeat(179);
    utf16_name.push(' ');
    utf16_name.push_str(&jwt_full);
    let rem = 300usize.saturating_sub(utf16_name.chars().count());
    utf16_name.push_str(&"y".repeat(rem));
    assert_eq!(utf16_name.chars().count(), 300);

    // Case 2: 300-char ASCII Name with JWT starting at char 180.
    let mut ascii_jwt = "n".repeat(179);
    ascii_jwt.push(' ');
    ascii_jwt.push_str(&jwt_full);
    let rem2 = 300usize.saturating_sub(ascii_jwt.chars().count());
    ascii_jwt.push_str(&"m".repeat(rem2));
    assert_eq!(ascii_jwt.chars().count(), 300);

    // Case 3: 300-char ASCII Name with keyword=40-alnum and ghp starting at char 180.
    let mut ascii_kw = "n".repeat(179);
    ascii_kw.push(' ');
    ascii_kw.push_str(&kw_full);
    let rem3 = 300usize.saturating_sub(ascii_kw.chars().count());
    ascii_kw.push_str(&"m".repeat(rem3));
    assert_eq!(ascii_kw.chars().count(), 300);

    let mut ascii_ghp = "\u{1F4C4}".repeat(179);
    ascii_ghp.push(' ');
    ascii_ghp.push_str(&ghp);
    let rem4 = 300usize.saturating_sub(ascii_ghp.chars().count());
    ascii_ghp.push_str(&"y".repeat(rem4));
    assert_eq!(ascii_ghp.chars().count(), 300);

    for (label, name, secret_body, expect_visible_marker) in [
        ("utf16-300-jwt", utf16_name, jwt_sig.as_str(), true),
        ("ascii-300-jwt", ascii_jwt, jwt_sig.as_str(), true),
        ("ascii-300-kw", ascii_kw, kw_body.as_str(), false),
        ("utf16-300-ghp", ascii_ghp, ghp.as_str(), false),
    ] {
        let mut root = FakeNode::new(ControlType::Window, "NameMask").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let btn = FakeNode::new(ControlType::Button, &name).with_rect(10, 40, 700, 80);
        let backend = FakeBackend::new(vec![root, btn], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "NameMask",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, secret_body, label);
        if expect_visible_marker {
            assert!(
                out.secrets_masked >= 1,
                "[{label}] expected secrets_masked >= 1, got {}:\n{}",
                out.secrets_masked,
                out.text
            );
        }
    }
}

#[test]
fn masking_c_document_12000_chars_secret_crossing_8192_is_masked_and_truncated() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(301);
    // Token starts at char 8,168 and ends at 8,208 (crossing 8,192); its 21-char marker fits
    // inside 8,189 (8,192 - 3) so both masking and marker count are directly observable.
    let mut doc = "d".repeat(8_167);
    doc.push(' ');
    doc.push_str(&ghp);
    let rem = 12_000usize.saturating_sub(doc.chars().count());
    doc.push(' ');
    doc.push_str(&"q".repeat(rem.saturating_sub(1)));
    assert_eq!(doc.chars().count(), 12_000);

    let mut root = FakeNode::new(ControlType::Window, "DocMask").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let body = FakeNode::new(ControlType::Document, "Body")
        .with_rect(10, 40, 780, 560)
        .with_doc(&doc);
    let backend = FakeBackend::new(vec![root, body], vec![(0, false)]).with_decode_bounds();
    let snap = walk_tree(
        &backend,
        1,
        "DocMask",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);
    assert_no_8char_window(&out.text, &ghp, "doc-12k-cross-8192");
    assert!(out.truncated, "12k doc must be truncated");
    assert!(
        out.secrets_masked >= 1,
        "secret crossing 8192 must be masked, not chopped in half:\n{}",
        out.text
    );
}

#[test]
fn masking_d_document_20000_chars_without_secret_ends_with_ellipsis_and_blocks_second_doc() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    assert_eq!(MAX_KEPT_NAME_CHARS, 2_249);
    assert_eq!(MAX_KEPT_VALUE_CHARS, 2_305);
    assert_eq!(MAX_KEPT_DOC_VALUE_CHARS, 16_385);
    assert_eq!(MAX_RAW_BSTR_UNITS, 1_048_576);
    assert_eq!(TEXT_PATTERN_MAX_UNITS, 131_080);

    // 1. 20,000-character document without a secret + a second document after it.
    //    Put a word boundary right at char 8,189 (4 + 5 * 1,637 = 8,189) so display-cap
    //    truncation ends with " ..."; also check an unspaced tail case where the core's
    //    window-cut rule itself emits " ...".
    let doc1_text = format!("pre {}x", "word ".repeat(3_999));
    assert_eq!(doc1_text.chars().count(), 20_000);
    let doc2_text = "Second document paragraph that must not be emitted.";

    let mut root = FakeNode::new(ControlType::Window, "LongDocs").with_rect(0, 0, 800, 600);
    root.children = vec![1, 2];
    let doc1 = FakeNode::new(ControlType::Document, "First Doc")
        .with_rect(10, 40, 780, 280)
        .with_doc(&doc1_text);
    let doc2 = FakeNode::new(ControlType::Document, "Second Doc")
        .with_rect(10, 300, 780, 560)
        .with_doc(doc2_text);

    let backend = FakeBackend::new(vec![root, doc1, doc2], vec![(0, false)]).with_decode_bounds();
    let snap = walk_tree(
        &backend,
        1,
        "LongDocs",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );
    assert_eq!(
        snap.roots[0].children[0]
            .value
            .as_deref()
            .map(|s| s.chars().count()),
        Some(16_385)
    );
    assert!(
        snap.roots[0].children[1].value.is_none(),
        "second document after exhausted raw pool must get no text"
    );
    assert_eq!(backend.doc_reads.load(Ordering::Relaxed), 1);

    let out = format_snapshot(&snap);
    assert!(out.truncated);
    assert_eq!(
        out.truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );
    assert_eq!(out.secrets_masked, 0);
    let first_line = out
        .text
        .lines()
        .find(|l| l.contains("doc \"First Doc\""))
        .expect("First Doc line present");
    let (_, after_eq) = first_line
        .split_once(" = \"")
        .expect("First Doc must have quoted text value");
    let (val_inner, _) = after_eq
        .rsplit_once("\" @")
        .expect("First Doc value must end before @box");
    assert!(
        val_inner.ends_with(" ..."),
        "20k doc value must end with ' ...', tail={:?}",
        &val_inner[val_inner.len().saturating_sub(24)..]
    );
    assert!(
        val_inner.chars().count() <= 8_192,
        "displayed doc text must stay within display cap, got {}",
        val_inner.chars().count()
    );
    let second_line = out
        .text
        .lines()
        .find(|l| l.contains("doc \"Second Doc\""))
        .expect("Second Doc line present");
    assert!(
        !second_line.contains(" = \""),
        "second document must have no text value: {second_line}"
    );
    assert!(!out.text.contains(doc2_text));

    // 2. Unspaced 20,000-character document after a short lead-in triggers the core tail rule
    //    directly and produces "intro ...".
    let unspaced_doc = format!("intro {}", "a".repeat(19_994));
    assert_eq!(unspaced_doc.chars().count(), 20_000);
    let mut r2 = FakeNode::new(ControlType::Window, "TailDoc").with_rect(0, 0, 800, 600);
    r2.children = vec![1];
    let d_tail = FakeNode::new(ControlType::Document, "Tail")
        .with_rect(10, 40, 780, 560)
        .with_doc(&unspaced_doc);
    let b2 = FakeBackend::new(vec![r2, d_tail], vec![(0, false)]).with_decode_bounds();
    let s2 = walk_tree(
        &b2,
        1,
        "TailDoc",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let o2 = format_snapshot(&s2);
    assert!(o2.truncated);
    assert!(
        o2.text.contains("doc \"Tail\" = \"intro ...\""),
        "expected tail-trimmed doc output:\n{}",
        o2.text
    );
}

#[test]
fn masking_e_value_2305_plus_no_whitespace_triggers_tail_rule() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let token = synth_alnum_40(501);
    // Unspaced 2,340-char value with secret-like body starting before char 256 (at char 200)
    // and no whitespace anywhere. With the 2,305 kept-char bound, the core receives > 2,304 chars
    // (cut = true) and removes the unspaced tail back to the start.
    let mut val = "p".repeat(200);
    val.push_str(&token);
    val.push_str(&"r".repeat(2_100));
    assert!(val.chars().count() >= 2_305);

    let mut root = FakeNode::new(ControlType::Window, "TailRule").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let edit = FakeNode::new(ControlType::Edit, "Blob")
        .with_rect(10, 40, 700, 80)
        .with_value(&val);
    let backend = FakeBackend::new(vec![root, edit], vec![(0, false)]).with_decode_bounds();
    let snap = walk_tree(
        &backend,
        1,
        "TailRule",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);
    assert_no_8char_window(&out.text, &token, "value-2305-tail-rule");
    assert!(
        out.truncated,
        "value exceeding scan window must set truncated=true"
    );
}

#[test]
fn masking_f_container_note_parent_with_linebreak_and_secret_is_masked_one_line() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(601);
    let pass = synth_alnum_40(602);
    let pw_label = format!("{}{}", "Pass", "word");

    // Case 1: 184 chars + '\n' + 40-char token = 225 chars (crosses the 200-char name cap).
    // Cutting to 200 before the core chops the token to 12 chars so it is not recognized and leaks.
    let long_parent = format!("{}\n{}", "Section ".repeat(23), ghp);
    assert!(long_parent.chars().count() > 200);

    // Case 2: Short multiline parent with label-on-previous-line password (`Password\n<value>`).
    // Flattening '\n' to ' ' before the core breaks the multiline label rule.
    let multiline_parent = format!("Account\n{pw_label}\n{pass}");

    for (label, parent_name, secret, expect_marker_in_note) in [
        (
            "container-note-cross-200",
            long_parent.as_str(),
            ghp.as_str(),
            false,
        ),
        (
            "container-note-multiline-pw",
            multiline_parent.as_str(),
            pass.as_str(),
            true,
        ),
    ] {
        let mut nodes = Vec::with_capacity(551);
        let mut root = FakeNode::new(ControlType::Window, parent_name).with_rect(0, 0, 800, 600);
        root.children = (1..=550).collect();
        nodes.push(root);
        for i in 1..=550 {
            nodes.push(
                FakeNode::new(ControlType::ListItem, &format!("Row {i}")).with_rect(
                    10,
                    20 + (i % 500),
                    300,
                    38 + (i % 500),
                ),
            );
        }
        let backend = FakeBackend::new(nodes, vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "ListWin",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, secret, label);
        let note_lines: Vec<&str> = out
            .text
            .lines()
            .filter(|l| l.starts_with("# ... (+50 more items in "))
            .collect();
        assert_eq!(
            note_lines.len(),
            1,
            "[{label}] expected single-line container note:\n{}",
            out.text
        );
        assert!(note_lines[0].ends_with("\")"));
        if expect_marker_in_note {
            assert!(
                note_lines[0].contains("[secret:"),
                "[{label}] expected secret marker inside container note line: {}",
                note_lines[0]
            );
            assert!(out.secrets_masked >= 1);
        }
    }
}

fn synth_url_with_password(seed: u64) -> (String, String) {
    let pass = synth_alnum_40(seed);
    let url = format!("https://alice:{pass}@internal.example.test/api");
    (url, pass)
}

#[test]
fn masking_h_value_with_4500_zwsp_and_url_password_across_bound_60_offsets() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let (url, pass) = synth_url_with_password(801);
    let url_len = url.chars().count();

    // 1. 4,500 ZWSPs mixed between normal words and line breaks, then a URL with a password
    //    crossing kept character 2,304 across 60 offsets around the bound.
    for offset in 0..60usize {
        // Place the URL start so the password crosses kept char 2,304 across the 60 offsets.
        let target_prefix_kept = 2_304usize.saturating_sub(url_len).saturating_add(offset);
        let mut val = String::with_capacity(target_prefix_kept + 4_500 * 3 + url.len() + 64);
        let mut kept = 0usize;
        let mut zwsp_inserted = 0usize;
        let mut word_idx = 0usize;
        while kept < target_prefix_kept {
            let chunk = if word_idx % 8 == 7 { "line\n" } else { "word " };
            for ch in chunk.chars() {
                if kept >= target_prefix_kept {
                    break;
                }
                val.push(ch);
                kept += 1;
                if zwsp_inserted < 4_500 {
                    let add = if kept == target_prefix_kept {
                        4_500 - zwsp_inserted
                    } else {
                        2.min(4_500 - zwsp_inserted)
                    };
                    for _ in 0..add {
                        val.push('\u{200B}');
                    }
                    zwsp_inserted += add;
                }
            }
            word_idx += 1;
        }
        assert_eq!(zwsp_inserted, 4_500);
        val.push_str(&url);
        val.push_str(" trailing_words_past_bound");

        let mut root = FakeNode::new(ControlType::Window, "ZwspVal").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let edit = FakeNode::new(ControlType::Edit, "Input")
            .with_rect(10, 40, 700, 80)
            .with_value(&val);
        let backend = FakeBackend::new(vec![root, edit], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "ZwspVal",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, &pass, &format!("zwsp-val-bound-offset-{offset}"));
        assert!(
            out.truncated,
            "[zwsp-val-bound-offset-{offset}] expected truncated=true when kept chars > 2,304"
        );
    }

    // 2. Also verify 4,500 ZWSPs followed by a URL crossing unit 4,610 (around kept char 110,
    //    well inside the 256-char display cap) does not leak a partial password.
    for offset in 0..60usize {
        let mut val = "\u{200B}".repeat(4_500);
        let pad = 65 + offset;
        for i in 0..pad {
            val.push(if i % 6 == 5 { ' ' } else { 'w' });
        }
        val.push_str(&url);
        val.push_str(" tail");

        let mut root = FakeNode::new(ControlType::Window, "ZwspValEarly").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let edit = FakeNode::new(ControlType::Edit, "Input")
            .with_rect(10, 40, 700, 80)
            .with_value(&val);
        let backend = FakeBackend::new(vec![root, edit], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "ZwspValEarly",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, &pass, &format!("zwsp-val-early-offset-{offset}"));
        assert!(out.secrets_masked >= 1);
    }
}

#[test]
fn masking_i_document_with_18000_zwsp_and_secret_across_bounds_60_offsets() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(901);
    let secret_len = ghp.chars().count();

    // 1. 18,000 ZWSPs (>= 17,000) interleaved with kept text so a secret crosses kept char
    //    16,384 (total > 34,380 UTF-16 units, well past a plain 32,770-unit bound) across 60 offsets.
    const ZWSP_BOUND_COUNT: usize = 18_000;
    for offset in 0..60usize {
        let target_prefix_kept = 16_384usize
            .saturating_sub(secret_len + 10)
            .saturating_add(offset);
        let mut doc =
            String::with_capacity(target_prefix_kept + ZWSP_BOUND_COUNT * 3 + ghp.len() + 64);
        let mut kept = 0usize;
        let mut zwsp_inserted = 0usize;
        while kept < target_prefix_kept {
            let chunk = "note ";
            for ch in chunk.chars() {
                if kept >= target_prefix_kept {
                    break;
                }
                doc.push(ch);
                kept += 1;
                if zwsp_inserted < ZWSP_BOUND_COUNT {
                    let add = if kept == target_prefix_kept {
                        ZWSP_BOUND_COUNT - zwsp_inserted
                    } else {
                        2.min(ZWSP_BOUND_COUNT - zwsp_inserted)
                    };
                    for _ in 0..add {
                        doc.push('\u{200B}');
                    }
                    zwsp_inserted += add;
                }
            }
        }
        assert_eq!(zwsp_inserted, ZWSP_BOUND_COUNT);
        doc.push_str(&ghp);
        doc.push_str(" suffix_past_16384");

        let mut root = FakeNode::new(ControlType::Window, "ZwspDoc").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let body = FakeNode::new(ControlType::Document, "Body")
            .with_rect(10, 40, 780, 560)
            .with_doc(&doc);
        let backend = FakeBackend::new(vec![root, body], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "ZwspDoc",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, &ghp, &format!("zwsp-doc-bound-offset-{offset}"));
        assert!(
            out.truncated,
            "[zwsp-doc-bound-offset-{offset}] expected truncated=true when kept chars > 16,384"
        );
    }

    // 2. 25,000 ZWSPs (>= 17,000) + text so a secret URL crosses UTF-16 unit 32,770 while
    //    sitting at kept chars ~7,720..7,820 (inside the 8,192 display cap). A plain 32,770-unit
    //    bound chops the URL mid-password and leaves a partial secret with truncated=false.
    const ZWSP_EARLY_COUNT: usize = 25_000;
    let (url, pass) = synth_url_with_password(902);
    for offset in 0..60usize {
        let mut doc = "\u{200B}".repeat(ZWSP_EARLY_COUNT);
        let pad = 7_720 + offset;
        for i in 0..pad {
            doc.push(if i % 5 == 4 { ' ' } else { 'd' });
        }
        doc.push_str(&url);
        doc.push_str(" tail");

        let mut root = FakeNode::new(ControlType::Window, "ZwspDocEarly").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let body = FakeNode::new(ControlType::Document, "Body")
            .with_rect(10, 40, 780, 560)
            .with_doc(&doc);
        let backend = FakeBackend::new(vec![root, body], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "ZwspDocEarly",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, &pass, &format!("zwsp-doc-early-offset-{offset}"));
        assert!(out.secrets_masked >= 1);
    }
}

#[test]
fn masking_j_document_4000_emoji_and_secret_near_display_cap_not_cut_by_unit_limit() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1001);
    // 4,000 emoji (8,000 UTF-16 code units, 4,000 kept chars) + 4,167 BMP chars + ' ' + 40-char
    // token starting at kept char 8,168 (crossing 8,192) + 1,000 trailing chars -> 9,208 kept
    // chars (13,208 UTF-16 units), well inside both the kept-char bound and TEXT_PATTERN_MAX_UNITS.
    let mut doc = "\u{1F4C4}".repeat(4_000);
    doc.push_str(&"a".repeat(4_167));
    doc.push(' ');
    doc.push_str(&ghp);
    doc.push(' ');
    doc.push_str(&"z".repeat(1_000));
    let expected_kept = doc.chars().count();
    assert!(expected_kept > 9_000 && expected_kept < MAX_KEPT_DOC_VALUE_CHARS);

    let mut root = FakeNode::new(ControlType::Window, "EmojiDoc").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let body = FakeNode::new(ControlType::Document, "Body")
        .with_rect(10, 40, 780, 560)
        .with_doc(&doc);
    let backend = FakeBackend::new(vec![root, body], vec![(0, false)]).with_decode_bounds();
    let snap = walk_tree(
        &backend,
        1,
        "EmojiDoc",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(
        !snap.upstream_truncated,
        "4,000 emoji + text (< 16,385 kept chars) must not be cut by any unit limit"
    );
    assert_eq!(
        snap.roots[0].children[0]
            .value
            .as_deref()
            .map(|s| s.chars().count()),
        Some(expected_kept)
    );
    let out = format_snapshot(&snap);
    assert_no_8char_window(&out.text, &ghp, "emoji-doc-near-display-cap");
    assert!(out.secrets_masked >= 1);
    assert!(out.truncated);
}

#[test]
fn masking_k_raw_bstr_safety_limit_1_1m_zwsp_fails_closed_under_20ms() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1101);
    let mut val = "\u{200B}".repeat(1_100_000);
    val.push_str(&ghp);

    // Measure pure UTF-16 decode time directly (must stay under 20 ms).
    let units: Vec<u16> = val.encode_utf16().collect();
    assert!(units.len() > MAX_RAW_BSTR_UNITS);
    let t0 = Instant::now();
    let decoded =
        decode_utf16_kept_bounded(&units, MAX_KEPT_VALUE_CHARS, MAX_RAW_BSTR_UNITS, false);
    let decode_elapsed = t0.elapsed();
    println!(
        "decode_utf16_kept_bounded(1,100,040 units): {:.3} ms",
        decode_elapsed.as_secs_f64() * 1000.0
    );
    assert_eq!(decoded, DecodedField::RawLimitTruncated);
    assert!(
        decode_elapsed < Duration::from_millis(20),
        "decode of 1.1M ZWSP units took {:.3} ms (limit < 20 ms)",
        decode_elapsed.as_secs_f64() * 1000.0
    );

    // End-to-end through walk_tree for an Edit value: no text for the piece, upstream truncation
    // set (ByteCap), no secret readable.
    let mut root = FakeNode::new(ControlType::Window, "HugeZwspVal").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let edit = FakeNode::new(ControlType::Edit, "Field")
        .with_rect(10, 40, 700, 80)
        .with_value(&val);
    let backend = FakeBackend::new(vec![root, edit], vec![(0, false)]).with_decode_bounds();
    let snap = walk_tree(
        &backend,
        1,
        "HugeZwspVal",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(snap.roots[0].children[0].value.is_none());
    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::ByteCap)
    );
    let out = format_snapshot(&snap);
    assert!(out.truncated);
    assert_no_8char_window(&out.text, &ghp, "raw-limit-val-1.1m-zwsp");

    // Same fail-closed rule for a Name and its container note parent name.
    let mut nodes = Vec::with_capacity(551);
    let mut big_root = FakeNode::new(ControlType::Window, &val).with_rect(0, 0, 800, 600);
    big_root.children = (1..=550).collect();
    nodes.push(big_root);
    for i in 1..=550 {
        nodes.push(
            FakeNode::new(ControlType::ListItem, &format!("Item {i}")).with_rect(
                10,
                20 + (i % 500),
                200,
                38 + (i % 500),
            ),
        );
    }
    let name_backend = FakeBackend::new(nodes, vec![(0, false)]).with_decode_bounds();
    let name_snap = walk_tree(
        &name_backend,
        1,
        "HugeZwspName",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(name_snap.roots[0].name.is_empty());
    assert!(name_snap.upstream_truncated);
    assert_eq!(
        name_snap.upstream_truncation_reason,
        Some(TruncationReason::ByteCap)
    );
    let more_notes: Vec<&str> = name_snap
        .notes
        .iter()
        .map(String::as_str)
        .filter(|n| n.contains("+50 more items"))
        .collect();
    assert_eq!(
        more_notes.len(),
        1,
        "expected one '+50 more items' container note, got {:?}",
        name_snap.notes
    );
    assert!(
        !more_notes[0].contains(" in \""),
        "container note for fail-closed parent name must omit parent name, got {:?}",
        more_notes[0]
    );
    let name_out = format_snapshot(&name_snap);
    assert!(name_out.truncated);
    assert!(
        name_out.text.contains("# ... (+50 more items)"),
        "expected formatted '+50 more items' note without parent name:\n{}",
        name_out.text
    );
    assert!(
        !name_out.text.contains("+50 more items in \""),
        "formatted container note must not carry parent name:\n{}",
        name_out.text
    );
    assert_no_8char_window(&name_out.text, &ghp, "raw-limit-name-1.1m-zwsp");
}

#[test]
fn masking_l_exact_bound_minus_1_bound_and_bound_plus_1_for_name_value_and_document() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);

    // 1. Name: core scan window = 2,248 (walker kept bound = 2,249).
    //    Core sets truncated=true ONLY at >= 2,249 (bound + 1), where the window-cut tail rule runs.
    for (len, expect_truncated, expect_tail_trimmed) in [
        (2_247usize, false, false),
        (2_248usize, false, false),
        (2_249usize, true, true),
    ] {
        let name = format!("head {}", "a".repeat(len - 5));
        assert_eq!(name.chars().count(), len);
        let mut root = FakeNode::new(ControlType::Window, "BoundName").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let btn = FakeNode::new(ControlType::Button, &name).with_rect(10, 40, 700, 80);
        let backend = FakeBackend::new(vec![root, btn], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "BoundName",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert!(
            !snap.upstream_truncated,
            "name len={len} must not set upstream_truncated"
        );
        let out = format_snapshot(&snap);
        assert_eq!(
            out.truncated, expect_truncated,
            "name len={len}: expected truncated={expect_truncated}, got {}",
            out.truncated
        );
        if expect_tail_trimmed {
            assert!(
                out.text.contains("btn \"head ...\""),
                "name len={len}: expected tail rule output:\n{}",
                out.text
            );
        } else {
            assert!(
                out.text.contains("btn \"head aaaa"),
                "name len={len}: expected untrimmed display-cap prefix:\n{}",
                out.text
            );
        }
    }

    // 2. Value: core scan window = 2,304 (walker kept bound = 2,305).
    //    Core sets truncated=true ONLY at >= 2,305 (bound + 1).
    for (len, expect_truncated, expect_tail_trimmed) in [
        (2_303usize, false, false),
        (2_304usize, false, false),
        (2_305usize, true, true),
    ] {
        let val = format!("head {}", "b".repeat(len - 5));
        assert_eq!(val.chars().count(), len);
        let mut root = FakeNode::new(ControlType::Window, "BoundVal").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let edit = FakeNode::new(ControlType::Edit, "Input")
            .with_rect(10, 40, 700, 80)
            .with_value(&val);
        let backend = FakeBackend::new(vec![root, edit], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "BoundVal",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert!(
            !snap.upstream_truncated,
            "value len={len} must not set upstream_truncated"
        );
        let out = format_snapshot(&snap);
        assert_eq!(
            out.truncated, expect_truncated,
            "value len={len}: expected truncated={expect_truncated}, got {}",
            out.truncated
        );
        if expect_tail_trimmed {
            assert!(
                out.text.contains("edt \"Input\" = \"head ...\""),
                "value len={len}: expected tail rule output:\n{}",
                out.text
            );
        } else {
            assert!(
                out.text.contains("edt \"Input\" = \"head bbbb"),
                "value len={len}: expected untrimmed display-cap prefix:\n{}",
                out.text
            );
        }
    }

    // 3. Document: core scan window = 16,384 (walker kept bound = 16,385).
    //    All lengths > 8,192 set out.truncated=true (display cap); the window-cut tail rule
    //    runs ONLY at >= 16,385 (bound + 1), and upstream_truncated is set ONLY at >= 16,386.
    for (len, expect_upstream, expect_tail_trimmed) in [
        (16_383usize, false, false),
        (16_384usize, false, false),
        (16_385usize, false, true),
        (16_386usize, true, true),
    ] {
        let doc = format!("head {}", "c".repeat(len - 5));
        assert_eq!(doc.chars().count(), len);
        let mut root = FakeNode::new(ControlType::Window, "BoundDoc").with_rect(0, 0, 800, 600);
        root.children = vec![1];
        let body = FakeNode::new(ControlType::Document, "Body")
            .with_rect(10, 40, 780, 560)
            .with_doc(&doc);
        let backend = FakeBackend::new(vec![root, body], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "BoundDoc",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            snap.upstream_truncated, expect_upstream,
            "doc len={len}: expected upstream_truncated={expect_upstream}"
        );
        let out = format_snapshot(&snap);
        assert!(
            out.truncated,
            "doc len={len} > 8,192 must set truncated=true"
        );
        assert_eq!(
            out.truncation_reason,
            Some(TruncationReason::DocumentTextCap)
        );
        if expect_tail_trimmed {
            assert!(
                out.text.contains("doc \"Body\" = \"head ...\""),
                "doc len={len}: expected core tail rule output:\n{}",
                out.text
            );
        } else {
            assert!(
                out.text.contains("doc \"Body\" = \"head cccc"),
                "doc len={len}: expected display-cap prefix without tail trim:\n{}",
                out.text
            );
        }
    }
}

#[test]
fn masking_text_pattern_passes_131080_unit_limit_and_fails_closed_when_exhausted() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1201);

    // 1. Normal read records TEXT_PATTERN_MAX_UNITS (4 * 32,770 = 131,080) as the GetText limit.
    let mut root = FakeNode::new(ControlType::Window, "TpLimit").with_rect(0, 0, 800, 600);
    root.children = vec![1];
    let body = FakeNode::new(ControlType::Document, "Doc")
        .with_rect(10, 40, 780, 560)
        .with_doc("Short document paragraph.");
    let backend = FakeBackend::new(vec![root, body], vec![(0, false)]).with_decode_bounds();
    let snap = walk_tree(
        &backend,
        1,
        "TpLimit",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(
        backend.last_get_text_unit_limit.load(Ordering::Relaxed),
        131_080
    );
    assert!(!snap.upstream_truncated);

    // 2. GetText returns 131,080 units of ZWSP before reaching kept bound -> fail closed:
    //    no document text, upstream_truncated=true (DocumentTextCap), no secret leaked.
    let mut zwsp_doc = "\u{200B}".repeat(TEXT_PATTERN_MAX_UNITS);
    zwsp_doc.push_str(&ghp);
    let mut r2 = FakeNode::new(ControlType::Window, "TpExhausted").with_rect(0, 0, 800, 600);
    r2.children = vec![1];
    let b2_node = FakeNode::new(ControlType::Document, "Doc")
        .with_rect(10, 40, 780, 560)
        .with_doc(&zwsp_doc);
    let b2 = FakeBackend::new(vec![r2, b2_node], vec![(0, false)]).with_decode_bounds();
    let s2 = walk_tree(
        &b2,
        1,
        "TpExhausted",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(b2.last_get_text_unit_limit.load(Ordering::Relaxed), 131_080);
    assert!(s2.roots[0].children[0].value.is_none());
    assert!(s2.upstream_truncated);
    assert_eq!(
        s2.upstream_truncation_reason,
        Some(TruncationReason::DocumentTextCap)
    );
    let o2 = format_snapshot(&s2);
    assert!(o2.truncated);
    assert_no_8char_window(&o2.text, &ghp, "text-pattern-131080-exhausted");
}

#[test]
fn decode_utf16_kept_bounded_empty_input_with_small_raw_cap_is_complete() {
    assert_eq!(
        decode_utf16_kept_bounded(&[], 10, 1, true),
        DecodedField::Complete(String::new())
    );
    assert_eq!(
        decode_utf16_kept_bounded(&[], 10, 0, true),
        DecodedField::Complete(String::new())
    );
    assert_eq!(
        decode_utf16_kept_bounded(&[], 10, 1, false),
        DecodedField::Complete(String::new())
    );
}

fn build_doc_crossing_offset(cut_kept: usize, offset: usize, token: &str) -> String {
    // Place `token` (40 chars) after a newline so it crosses `cut_kept` across offsets 0..60,
    // followed by another newline and 9,000 more plain characters.
    let prefix_len = cut_kept.saturating_sub(45).saturating_add(offset);
    let mut s = String::with_capacity(prefix_len + 1 + token.len() + 1 + 9_000);
    for i in 0..prefix_len {
        s.push(if i % 6 == 5 { ' ' } else { 'p' });
    }
    s.push('\n');
    s.push_str(token);
    s.push('\n');
    s.push_str(&"q".repeat(9_000));
    s
}

#[test]
fn masking_doc_pool_bfs_vs_preorder_mismatch_a1() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1301);

    for doc_a_len in [12_000usize, 16_000usize] {
        let doc_a_text = "word ".repeat(doc_a_len / 5);
        assert_eq!(doc_a_text.chars().count(), doc_a_len);
        let old_rest = MAX_KEPT_DOC_VALUE_CHARS - doc_a_len;

        for offset in 0..60usize {
            let doc_b_text = build_doc_crossing_offset(old_rest, offset, &ghp);

            // Window -> [Pane -> [Document B], Document A]
            // BFS visits Document A before Document B; pre-order formats Document B first.
            let mut root = FakeNode::new(ControlType::Window, "BfsOrder").with_rect(0, 0, 800, 600);
            root.children = vec![1, 2];
            let mut pane = FakeNode::new(ControlType::Pane, "Container").with_rect(0, 0, 400, 600);
            pane.children = vec![3];
            let doc_a = FakeNode::new(ControlType::Document, "DocA")
                .with_rect(400, 0, 800, 600)
                .with_doc(&doc_a_text);
            let doc_b = FakeNode::new(ControlType::Document, "DocB")
                .with_rect(10, 10, 380, 580)
                .with_doc(&doc_b_text);

            let backend = FakeBackend::new(vec![root, pane, doc_a, doc_b], vec![(0, false)])
                .with_decode_bounds();
            let snap = walk_tree(
                &backend,
                1,
                "BfsOrder",
                geom,
                FormatCaps::default(),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap();
            let out = format_snapshot(&snap);
            assert_no_8char_window(
                &out.text,
                &ghp,
                &format!("a1-docA-{doc_a_len}-offset-{offset}"),
            );
        }
    }
}

#[test]
fn masking_doc_pool_range_value_first_doc_a2() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1302);
    let doc1_text = "word ".repeat(2_400);
    assert_eq!(doc1_text.chars().count(), 12_000);
    let old_rest = MAX_KEPT_DOC_VALUE_CHARS - 12_000;

    for offset in 0..60usize {
        let doc2_text = build_doc_crossing_offset(old_rest, offset, &ghp);

        let mut root = FakeNode::new(ControlType::Window, "RangeFirst").with_rect(0, 0, 800, 600);
        root.children = vec![1, 2];
        let doc1 = FakeNode::new(ControlType::Document, "RangeDoc")
            .with_rect(10, 10, 780, 280)
            .with_doc(&doc1_text)
            .with_range(50.0, 0.0, 100.0);
        let doc2 = FakeNode::new(ControlType::Document, "SecondDoc")
            .with_rect(10, 300, 780, 580)
            .with_doc(&doc2_text);

        let backend =
            FakeBackend::new(vec![root, doc1, doc2], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "RangeFirst",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, &ghp, &format!("a2-range-offset-{offset}"));
    }
}

#[test]
fn masking_doc_pool_blank_lines_first_doc_a3() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1303);
    let doc1_text = "   \n".repeat(3_000);
    assert_eq!(doc1_text.chars().count(), 12_000);
    let old_rest = MAX_KEPT_DOC_VALUE_CHARS - 12_000;

    for offset in 0..60usize {
        let doc2_text = build_doc_crossing_offset(old_rest, offset, &ghp);

        let mut root = FakeNode::new(ControlType::Window, "BlankFirst").with_rect(0, 0, 800, 600);
        root.children = vec![1, 2];
        let doc1 = FakeNode::new(ControlType::Document, "BlankDoc")
            .with_rect(10, 10, 780, 280)
            .with_doc(&doc1_text);
        let doc2 = FakeNode::new(ControlType::Document, "SecondDoc")
            .with_rect(10, 300, 780, 580)
            .with_doc(&doc2_text);

        let backend =
            FakeBackend::new(vec![root, doc1, doc2], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "BlankFirst",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, &ghp, &format!("a3-blank-offset-{offset}"));
    }
}

#[test]
fn masking_doc_pool_name_equals_value_first_doc_a4() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1304);
    let doc1_name = "RepeatedDocTitle";
    let doc1_text = format!("{doc1_name}{}", " ".repeat(12_000));
    let old_rest = MAX_KEPT_DOC_VALUE_CHARS - doc1_text.chars().count();

    for offset in 0..60usize {
        let doc2_text = build_doc_crossing_offset(old_rest, offset, &ghp);

        let mut root = FakeNode::new(ControlType::Window, "DupFirst").with_rect(0, 0, 800, 600);
        root.children = vec![1, 2];
        let doc1 = FakeNode::new(ControlType::Document, doc1_name)
            .with_rect(10, 10, 780, 280)
            .with_doc(&doc1_text);
        let doc2 = FakeNode::new(ControlType::Document, "SecondDoc")
            .with_rect(10, 300, 780, 580)
            .with_doc(&doc2_text);

        let backend =
            FakeBackend::new(vec![root, doc1, doc2], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "DupFirst",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(&out.text, &ghp, &format!("a4-dup-offset-{offset}"));
    }
}

#[test]
fn masking_doc_pool_two_kept_docs_same_order_control() {
    let geom = CaptureGeometry::new([0, 0], [800, 600], [800, 600]);
    let ghp = synth_ghp_token(1305);
    let doc1_text = "alpha ".repeat(500);
    assert_eq!(doc1_text.chars().count(), 3_000);

    for offset in 0..60usize {
        // Cross the remaining display cap (8,192 - 3,000 = 5,192) and keep total > 16,385.
        let doc2_text = build_doc_crossing_offset(5_192, offset, &ghp);

        let mut root = FakeNode::new(ControlType::Window, "TwoKept").with_rect(0, 0, 800, 600);
        root.children = vec![1, 2];
        let doc1 = FakeNode::new(ControlType::Document, "FirstKept")
            .with_rect(10, 10, 780, 280)
            .with_doc(&doc1_text);
        let doc2 = FakeNode::new(ControlType::Document, "SecondKept")
            .with_rect(10, 300, 780, 580)
            .with_doc(&doc2_text);

        let backend =
            FakeBackend::new(vec![root, doc1, doc2], vec![(0, false)]).with_decode_bounds();
        let snap = walk_tree(
            &backend,
            1,
            "TwoKept",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let out = format_snapshot(&snap);
        assert_no_8char_window(
            &out.text,
            &ghp,
            &format!("control-two-kept-offset-{offset}"),
        );
        assert!(out.text.contains("doc \"FirstKept\" = \"alpha "));
        assert!(out.text.contains("doc \"SecondKept\" = \""));
    }
}

#[test]
fn masking_uia_sources_contain_zero_literal_secret_findings() {
    let opts = SecretOptions::new().with_personal(true);
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

    let uia_src =
        std::fs::read_to_string(manifest_dir.join("src/uia.rs")).expect("read src/uia.rs");
    let uia_findings = find_secrets(&uia_src, &opts);
    assert!(
        uia_findings.is_empty(),
        "unexpected secret detector finding(s) in src/uia.rs: {uia_findings:?}"
    );

    let walk_src = std::fs::read_to_string(manifest_dir.join("src/uia_walk_tests.rs"))
        .expect("read src/uia_walk_tests.rs");
    let walk_start = walk_src
        .find("fn synth_alnum_40(")
        .expect("masking test section start present");
    let walk_findings = find_secrets(&walk_src[walk_start..], &opts);
    assert!(
        walk_findings.is_empty(),
        "unexpected secret detector finding(s) in masking tests of src/uia_walk_tests.rs: {walk_findings:?}"
    );

    let uia_tests_src = std::fs::read_to_string(manifest_dir.join("tests/uia_tests.rs"))
        .expect("read tests/uia_tests.rs");
    let probe_start = uia_tests_src
        .find("fn private_desktop_text_pattern_get_text_unit_vs_codepoint_probe(")
        .expect("probe test start present");
    let probe_findings = find_secrets(&uia_tests_src[probe_start..], &opts);
    assert!(
        probe_findings.is_empty(),
        "unexpected secret detector finding(s) in new test of tests/uia_tests.rs: {probe_findings:?}"
    );
}

#[test]
fn timing_normal_500_elements_and_worst_case_bounds() {
    let geom = CaptureGeometry::new([0, 0], [1920, 1080], [1920, 1080]);
    // 1. Normal window: 450 elements (< 500) with short names/values.
    let mut normal_nodes = Vec::with_capacity(451);
    let mut root = FakeNode::new(ControlType::Window, "Normal App").with_rect(0, 0, 1920, 1080);
    root.children = vec![1, 2];
    normal_nodes.push(root);
    let mut pane1 = FakeNode::new(ControlType::Pane, "Sidebar").with_rect(0, 0, 400, 1080);
    pane1.children = (3..=226).collect();
    normal_nodes.push(pane1);
    let mut pane2 = FakeNode::new(ControlType::Pane, "Content").with_rect(400, 0, 1920, 1080);
    pane2.children = (227..=450).collect();
    normal_nodes.push(pane2);
    for i in 3..=450 {
        normal_nodes.push(
            FakeNode::new(ControlType::Button, &format!("Action item {i}")).with_rect(
                10,
                i * 2,
                200,
                i * 2 + 18,
            ),
        );
    }
    let normal_backend = FakeBackend::new(normal_nodes, vec![(0, false)]).with_decode_bounds();
    let mut normal_us = Vec::with_capacity(20);
    for _ in 0..20 {
        let t0 = Instant::now();
        let snap = walk_tree(
            &normal_backend,
            1,
            "Normal App",
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let _out = format_snapshot(&snap);
        normal_us.push(t0.elapsed().as_micros());
    }
    normal_us.sort_unstable();
    let normal_median_ms = normal_us[10] as f64 / 1000.0;
    println!("normal-450-elements walk+format median: {normal_median_ms:.3} ms");

    // 2. Worst case at new bounds: 500 elements with 2,249-char names, 2,305-char values,
    //    and one 16,385-char document.
    let long_name = "NameWord ".repeat(250);
    let long_name: String = long_name.chars().take(2_249).collect();
    let long_val = "ValueWord ".repeat(231);
    let long_val: String = long_val.chars().take(2_305).collect();
    let long_doc = "DocumentText ".repeat(1_261);
    let long_doc: String = long_doc.chars().take(16_385).collect();

    let mut worst_nodes = Vec::with_capacity(503);
    let mut wroot = FakeNode::new(ControlType::Window, &long_name).with_rect(0, 0, 1920, 1080);
    wroot.children = vec![1, 2, 3];
    worst_nodes.push(wroot);
    let mut wp1 = FakeNode::new(ControlType::Pane, &long_name).with_rect(0, 0, 600, 1080);
    wp1.children = (4..=253).collect();
    worst_nodes.push(wp1);
    let mut wp2 = FakeNode::new(ControlType::Pane, &long_name).with_rect(600, 0, 1200, 1080);
    wp2.children = (254..=501).collect();
    worst_nodes.push(wp2);
    let wdoc = FakeNode::new(ControlType::Document, &long_name)
        .with_rect(1200, 0, 1920, 1080)
        .with_doc(&long_doc);
    worst_nodes.push(wdoc);
    for i in 4..=501 {
        worst_nodes.push(
            FakeNode::new(ControlType::Edit, &long_name)
                .with_rect(10, i * 2, 500, i * 2 + 18)
                .with_value(&long_val),
        );
    }
    let worst_backend = FakeBackend::new(worst_nodes, vec![(0, false)]).with_decode_bounds();
    let mut worst_us = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = Instant::now();
        let snap = walk_tree(
            &worst_backend,
            1,
            &long_name,
            geom,
            FormatCaps::default(),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        let _out = format_snapshot(&snap);
        worst_us.push(t0.elapsed().as_micros());
    }
    worst_us.sort_unstable();
    let worst_median_ms = worst_us[2] as f64 / 1000.0;
    println!("worst-500-elements+16385-doc walk+format median: {worst_median_ms:.3} ms");
}

fn make_chromium_chrome_only_nodes(root_class: &str) -> Vec<FakeNode> {
    let mut root = FakeNode::new(ControlType::Window, "Sample Page - Microsoft Edge")
        .with_class_name(root_class)
        .with_rect(0, 0, 1280, 900);
    root.props.native_hwnd = 1;
    root.children = vec![1, 2, 3, 4];

    let mut toolbar = FakeNode::new(ControlType::ToolBar, "App bar").with_rect(0, 40, 1280, 80);
    toolbar.children = vec![5, 6];

    let tab_bar = FakeNode::new(ControlType::Tab, "Tab bar").with_rect(0, 0, 1100, 40);
    let min_btn = FakeNode::new(ControlType::Button, "Minimize").with_rect(1120, 0, 1170, 36);
    let close_btn = FakeNode::new(ControlType::Button, "Close").with_rect(1230, 0, 1280, 36);
    let back_btn = FakeNode::new(ControlType::Button, "Back").with_rect(8, 44, 36, 72);
    let addr = FakeNode::new(ControlType::Edit, "Address and search bar")
        .with_rect(80, 44, 1000, 72)
        .with_value("https://example.test/page");

    vec![root, toolbar, tab_bar, min_btn, close_btn, back_btn, addr]
}

fn make_chromium_ready_nodes(root_class: &str, with_child: bool, with_text: bool) -> Vec<FakeNode> {
    let mut nodes = make_chromium_chrome_only_nodes(root_class);
    let doc_idx = nodes.len();
    let mut doc = FakeNode::new(ControlType::Document, "Sample Page").with_rect(4, 82, 1276, 896);
    if with_text {
        doc = doc.with_doc("Loaded synthetic document text");
    }
    if with_child {
        doc.children = vec![doc_idx + 1];
    }
    nodes[0].children.push(doc_idx);
    nodes.push(doc);
    if with_child {
        nodes.push(
            FakeNode::new(ControlType::Text, "Loaded Page Heading").with_rect(20, 100, 400, 130),
        );
    }
    nodes
}

fn make_sequence_extractor(
    sequence: Vec<Vec<FakeNode>>,
    ocr_text: Option<&str>,
) -> (TextExtractor, Arc<AtomicUsize>) {
    let walk_count = Arc::new(AtomicUsize::new(0));
    let count_for_worker = Arc::clone(&walk_count);
    let seq = Arc::new(sequence);
    let ocr_text = ocr_text.map(str::to_string);
    let uia = UiaWatchdog::new_with_spawner(
        UIA_WALK_TIMEOUT,
        UIA_WATCHDOG_TIMEOUT,
        2,
        Box::new(move || {
            let counter = Arc::clone(&count_for_worker);
            let seq_clone = Arc::clone(&seq);
            let (tx, rx) = mpsc::channel::<UiaRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    let idx = counter.fetch_add(1, Ordering::SeqCst);
                    let nodes = seq_clone
                        .get(idx)
                        .unwrap_or_else(|| seq_clone.last().expect("non-empty sequence"))
                        .clone();
                    let backend = FakeBackend::new(nodes, vec![(0, false)]);
                    let res = walk_tree_detailed(
                        &backend,
                        req.hwnd_raw,
                        &req.window_title,
                        req.geometry,
                        req.caps,
                        req.deadline,
                    );
                    if req.reply.send(res).is_err() {
                        break;
                    }
                }
            });
            Ok(UiaWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );
    let ocr = OcrWatchdog::new_with_spawner(
        Duration::from_millis(500),
        2,
        Box::new(move || {
            let text = ocr_text.clone();
            let (tx, rx) = mpsc::channel::<OcrRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    let res = match &text {
                        Some(t) => OcrWorkerResult::Ok(OcrDocument {
                            width: req.image.width(),
                            height: req.image.height(),
                            partial: false,
                            failed: false,
                            text: t.clone(),
                            words: vec![OcrWord {
                                x: 40,
                                y: 120,
                                w: 180,
                                h: 24,
                                text_off: 0,
                                text_len: t.len() as u32,
                            }],
                        }),
                        None => OcrWorkerResult::Failed("simulated ocr failure".into()),
                    };
                    if req.reply.send(res).is_err() {
                        break;
                    }
                }
            });
            Ok(OcrWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );
    (TextExtractor::new_with_watchdogs(uia, ocr), walk_count)
}

#[test]
fn chromium_lazy_tree_retries_until_document_appears_within_budget() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    for mode in [TextMode::Auto, TextMode::Uia] {
        let seq = vec![
            make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
            make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
            make_chromium_ready_nodes("Chrome_WidgetWin_1", true, false),
        ];
        let (mut ext, walks) = make_sequence_extractor(seq, None);
        let t0 = Instant::now();
        let res = ext
            .extract_window_text_with_precheck(
                1,
                pre,
                "Sample Page - Microsoft Edge",
                geom,
                None,
                mode,
                || panic!("OCR pixel capture must not run when retry succeeds"),
            )
            .expect("retry should recover web content");
        let elapsed = t0.elapsed();

        assert_eq!(walks.load(Ordering::SeqCst), 3, "mode={mode:?}");
        assert_eq!(res.formatted.source, TextSource::Uia, "mode={mode:?}");
        assert_eq!(res.fallback_reason, None, "mode={mode:?}");
        assert!(
            res.formatted.text.contains("Loaded Page Heading"),
            "mode={mode:?} expected recovered document content:\n{}",
            res.formatted.text
        );
        assert!(
            !res.formatted.text.contains(BROWSER_CONTENT_NOT_READY_NOTE),
            "mode={mode:?} must not emit missing-content note after recovery:\n{}",
            res.formatted.text
        );
        assert!(
            elapsed < Duration::from_millis(1_200),
            "mode={mode:?} retry exceeded 1,200 ms budget: {elapsed:?}"
        );
    }
}

#[test]
fn chromium_lazy_tree_exhausted_falls_back_to_ocr_in_auto_and_adds_note_in_uia() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };
    let img = Bgra8Image::new_zeroed(1280, 900).unwrap();
    // 1. Auto mode with working OCR: 4 walks (initial + 3 retries), then OCR fallback with reason.
    let seq = vec![
        make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
        make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
        make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
        make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
    ];
    let (mut ext_auto, walks_auto) = make_sequence_extractor(seq.clone(), Some("RecoveredViaOCR"));
    let t0 = Instant::now();
    let res_auto = ext_auto
        .extract_window_text_with_precheck(
            1,
            pre,
            "Cold Edge",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .expect("auto mode must fall back to OCR");
    let elapsed_auto = t0.elapsed();

    assert_eq!(walks_auto.load(Ordering::SeqCst), 4);
    assert_eq!(res_auto.formatted.source, TextSource::Ocr);
    assert_eq!(
        res_auto.fallback_reason.as_deref(),
        Some(BROWSER_CONTENT_NOT_READY_REASON)
    );
    assert!(res_auto.formatted.text.contains("RecoveredViaOCR"));
    assert!(
        res_auto
            .formatted
            .text
            .contains(BROWSER_CONTENT_NOT_READY_NOTE),
        "OCR fallback envelope should note browser content was unavailable:\n{}",
        res_auto.formatted.text
    );
    assert!(
        elapsed_auto < Duration::from_millis(1_500),
        "auto retry + OCR exceeded budget: {elapsed_auto:?}"
    );

    // 2. Auto mode when OCR fails: UIA snapshot still carries the missing-content note.
    let (mut ext_auto_no_ocr, walks_auto_no_ocr) = make_sequence_extractor(seq.clone(), None);
    let res_auto_no_ocr = ext_auto_no_ocr
        .extract_window_text_with_precheck(
            1,
            pre,
            "Cold Edge",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .expect("auto mode returns UIA with note when OCR fails");
    assert_eq!(walks_auto_no_ocr.load(Ordering::SeqCst), 4);
    assert_eq!(res_auto_no_ocr.formatted.source, TextSource::Uia);
    assert!(
        res_auto_no_ocr
            .formatted
            .text
            .contains(BROWSER_CONTENT_NOT_READY_NOTE),
        "UIA fallback after failed OCR must still carry missing-content note:\n{}",
        res_auto_no_ocr.formatted.text
    );

    // 3. UIA mode: 4 walks, returns chrome-only tree with the required note (zero OCR calls).
    let (mut ext_uia, walks_uia) = make_sequence_extractor(seq, None);
    let t1 = Instant::now();
    let res_uia = ext_uia
        .extract_window_text_with_precheck(1, pre, "Cold Edge", geom, None, TextMode::Uia, || {
            panic!("UIA mode must not invoke pixel capture")
        })
        .expect("uia mode returns chrome tree with note");
    let elapsed_uia = t1.elapsed();

    assert_eq!(walks_uia.load(Ordering::SeqCst), 4);
    assert_eq!(res_uia.formatted.source, TextSource::Uia);
    assert_eq!(res_uia.fallback_reason, None);
    assert!(res_uia.formatted.text.contains("Address and search bar"));
    assert!(
        res_uia
            .formatted
            .text
            .contains(BROWSER_CONTENT_NOT_READY_NOTE),
        "UIA mode must include the missing-content note:\n{}",
        res_uia.formatted.text
    );
    assert!(
        elapsed_uia < Duration::from_millis(1_500),
        "uia retry exceeded budget: {elapsed_uia:?}"
    );
}

#[test]
fn normal_win32_window_and_ready_chromium_window_run_exactly_one_walk() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    // 1. Normal Win32 dialog without any Document element -> 1 walk, no browser retry, no note.
    let win32_nodes = make_chromium_chrome_only_nodes("#32770");
    for mode in [TextMode::Auto, TextMode::Uia] {
        let (mut ext, walks) = make_sequence_extractor(vec![win32_nodes.clone()], None);
        let t0 = Instant::now();
        let res = ext
            .extract_window_text_with_precheck(
                1,
                pre,
                "Classic Win32 Dialog",
                geom,
                None,
                mode,
                || panic!("normal Win32 dialog should not fall back to OCR"),
            )
            .unwrap();
        assert_eq!(walks.load(Ordering::SeqCst), 1, "mode={mode:?}");
        assert_eq!(res.formatted.source, TextSource::Uia);
        assert_eq!(res.fallback_reason, None);
        assert!(!res.formatted.text.contains(BROWSER_CONTENT_NOT_READY_NOTE));
        assert!(t0.elapsed() < Duration::from_millis(100));
    }

    // 2. Ready Chromium window (Document with child, and Document with text only) -> 1 walk.
    for (label, nodes) in [
        (
            "doc_with_child",
            make_chromium_ready_nodes("Chrome_WidgetWin_1", true, false),
        ),
        (
            "doc_with_text_only",
            make_chromium_ready_nodes("Chrome_WidgetWin_1", false, true),
        ),
    ] {
        let (mut ext, walks) = make_sequence_extractor(vec![nodes], None);
        let t0 = Instant::now();
        let res = ext
            .extract_window_text_with_precheck(
                1,
                pre,
                "Ready Edge",
                geom,
                None,
                TextMode::Auto,
                || panic!("ready Chromium window must not fall back to OCR"),
            )
            .unwrap();
        assert_eq!(walks.load(Ordering::SeqCst), 1, "case={label}");
        assert_eq!(res.formatted.source, TextSource::Uia, "case={label}");
        assert_eq!(res.fallback_reason, None, "case={label}");
        assert!(!res.formatted.text.contains(BROWSER_CONTENT_NOT_READY_NOTE));
        assert!(t0.elapsed() < Duration::from_millis(100));
    }
}

#[test]
fn webview2_render_widget_class_and_empty_document_trigger_retry_and_respect_protection() {
    use std::sync::atomic::AtomicBool;

    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    // 1. Non-Chromium host containing Chrome_RenderWidgetHostHWND -> detected and retried.
    let mut host_cold = make_chromium_chrome_only_nodes("MyNativeHostWindow");
    let rw_idx = host_cold.len();
    host_cold[0].children.push(rw_idx);
    host_cold.push(
        FakeNode::new(ControlType::Pane, "WebView Host")
            .with_class_name("Chrome_RenderWidgetHostHWND")
            .with_rect(0, 80, 1280, 900),
    );
    let mut host_ready = host_cold.clone();
    let doc_idx = host_ready.len();
    host_ready[rw_idx].children.push(doc_idx);
    let mut doc =
        FakeNode::new(ControlType::Document, "Embedded WebView").with_rect(0, 80, 1280, 900);
    doc.children = vec![doc_idx + 1];
    host_ready.push(doc);
    host_ready.push(
        FakeNode::new(ControlType::Text, "Embedded WebView Body").with_rect(20, 100, 300, 130),
    );

    let (mut ext_wv2, walks_wv2) = make_sequence_extractor(vec![host_cold, host_ready], None);
    let res_wv2 = ext_wv2
        .extract_window_text_with_precheck(1, pre, "Host App", geom, None, TextMode::Auto, || {
            panic!("WebView2 retry should succeed without OCR")
        })
        .unwrap();
    assert_eq!(walks_wv2.load(Ordering::SeqCst), 2);
    assert!(res_wv2.formatted.text.contains("Embedded WebView Body"));

    // 2. Empty Document (no child, no text) still triggers retry until content arrives.
    let empty_doc = make_chromium_ready_nodes("Chrome_WidgetWin_1", false, false);
    let filled_doc = make_chromium_ready_nodes("Chrome_WidgetWin_1", true, false);
    let (mut ext_empty, walks_empty) = make_sequence_extractor(vec![empty_doc, filled_doc], None);
    let res_empty = ext_empty
        .extract_window_text_with_precheck(
            1,
            pre,
            "Edge Empty Doc",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(walks_empty.load(Ordering::SeqCst), 2);
    assert!(res_empty.formatted.text.contains("Loaded Page Heading"));

    // 3. Window becoming protected before retry fails closed with ProtectedWindow and 1 walk.
    let protected_flag = Arc::new(AtomicBool::new(false));
    let flag_for_guard = Arc::clone(&protected_flag);
    let seq = vec![
        make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
        make_chromium_ready_nodes("Chrome_WidgetWin_1", true, false),
    ];
    let (mut ext_prot, walks_prot) = make_sequence_extractor(seq, None);
    let err = ext_prot
        .extract_window_text_with_precheck_and_guard(
            1,
            pre,
            "Protected During Retry",
            geom,
            None,
            TextMode::Auto,
            || panic!("protected window must not capture pixels"),
            move || {
                // First recheck occurs right after the first retry sleep -> report protected.
                flag_for_guard.store(true, Ordering::SeqCst);
                true
            },
        )
        .unwrap_err();
    assert!(matches!(err, TextExtractError::ProtectedWindow(_)));
    assert_eq!(walks_prot.load(Ordering::SeqCst), 1);
    assert!(protected_flag.load(Ordering::SeqCst));
}

#[test]
fn native_host_with_filled_native_doc_and_cold_web_pane_retries_and_keeps_native_tree_with_note() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    let mut host_cold = make_chromium_chrome_only_nodes("NativeRichHostWindow");
    let native_doc_idx = host_cold.len();
    host_cold[0].children.push(native_doc_idx);
    host_cold.push(
        FakeNode::new(ControlType::Document, "Native RichEdit")
            .with_rect(10, 90, 600, 880)
            .with_doc("Filled native editor paragraph"),
    );
    let rw_idx = host_cold.len();
    host_cold[0].children.push(rw_idx);
    host_cold.push(
        FakeNode::new(ControlType::Pane, "Embedded Web Pane")
            .with_class_name("Chrome_RenderWidgetHostHWND")
            .with_rect(620, 90, 1260, 880),
    );

    // 1. Cold web pane stays empty across all walks: both UIA and Auto retry (4 walks),
    //    and Auto keeps the native UIA tree with the missing-content note (zero OCR calls).
    let stay_cold = vec![
        host_cold.clone(),
        host_cold.clone(),
        host_cold.clone(),
        host_cold.clone(),
    ];
    for mode in [TextMode::Uia, TextMode::Auto] {
        let (mut ext, walks) = make_sequence_extractor(stay_cold.clone(), Some("ShouldNotUseOcr"));
        let res = ext
            .extract_window_text_with_precheck(1, pre, "Native Host", geom, None, mode, || {
                panic!("native host with cold web pane must not capture pixels in {mode:?}")
            })
            .expect("native host should return native tree with note");
        assert_eq!(walks.load(Ordering::SeqCst), 4, "mode={mode:?}");
        assert_eq!(res.formatted.source, TextSource::Uia, "mode={mode:?}");
        assert_eq!(res.fallback_reason, None, "mode={mode:?}");
        assert!(
            res.formatted
                .text
                .contains("Filled native editor paragraph"),
            "mode={mode:?} must keep native document:\n{}",
            res.formatted.text
        );
        assert!(
            res.formatted.text.contains(BROWSER_CONTENT_NOT_READY_NOTE),
            "mode={mode:?} must include missing-content note:\n{}",
            res.formatted.text
        );
    }

    // 2. When a populated Document appears inside Chrome_RenderWidgetHostHWND on walk 2,
    //    retry stops immediately with no missing-content note.
    let mut host_ready = host_cold.clone();
    let web_doc_idx = host_ready.len();
    host_ready[rw_idx].children.push(web_doc_idx);
    let mut web_doc =
        FakeNode::new(ControlType::Document, "Web Pane Doc").with_rect(620, 90, 1260, 880);
    web_doc.children = vec![web_doc_idx + 1];
    host_ready.push(web_doc);
    host_ready.push(
        FakeNode::new(ControlType::Text, "Loaded Embedded Web Content")
            .with_rect(640, 120, 900, 150),
    );
    let (mut ext_rec, walks_rec) = make_sequence_extractor(vec![host_cold, host_ready], None);
    let res_rec = ext_rec
        .extract_window_text_with_precheck(
            1,
            pre,
            "Native Host",
            geom,
            None,
            TextMode::Auto,
            || panic!("OCR must not run"),
        )
        .unwrap();
    assert_eq!(walks_rec.load(Ordering::SeqCst), 2);
    assert!(
        res_rec
            .formatted
            .text
            .contains("Loaded Embedded Web Content")
    );
    assert!(
        !res_rec
            .formatted
            .text
            .contains(BROWSER_CONTENT_NOT_READY_NOTE)
    );
}

#[test]
fn retry_ready_with_timeout_truncation_runs_full_walk_and_keeps_ready_result_if_full_walk_fails() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    let make_custom_ext = |full_walk_succeeds: bool| {
        let walk_count = Arc::new(AtomicUsize::new(0));
        let count_for_worker = Arc::clone(&walk_count);
        let uia = UiaWatchdog::new_with_spawner(
            UIA_WALK_TIMEOUT,
            UIA_WATCHDOG_TIMEOUT,
            2,
            Box::new(move || {
                let counter = Arc::clone(&count_for_worker);
                let (tx, rx) = mpsc::channel::<UiaRequest>();
                let join = thread::spawn(move || {
                    while let Ok(req) = rx.recv() {
                        let idx = counter.fetch_add(1, Ordering::SeqCst);
                        let res = match idx {
                            0 => {
                                let snap = TextSnapshot::new(
                                    TextSource::Uia,
                                    &req.window_title,
                                    req.geometry,
                                    UiNode::new(ControlType::Window, "Cold Browser")
                                        .with_rect(0, 0, 1280, 900),
                                );
                                Ok(UiaWalkOutcome {
                                    snapshot: snap,
                                    browser_content_missing: true,
                                    top_is_chromium: true,
                                })
                            }
                            1 => {
                                let mut snap = TextSnapshot::new(
                                    TextSource::Uia,
                                    &req.window_title,
                                    req.geometry,
                                    UiNode::new(ControlType::Window, "Cold Browser")
                                        .with_rect(0, 0, 1280, 900)
                                        .with_child(
                                            UiNode::new(ControlType::Document, "Page")
                                                .with_rect(0, 80, 1280, 900)
                                                .with_child(
                                                    UiNode::new(
                                                        ControlType::Text,
                                                        "Partial Ready Body",
                                                    )
                                                    .with_rect(20, 100, 300, 130),
                                                ),
                                        ),
                                );
                                snap.upstream_truncated = true;
                                snap.upstream_truncation_reason = Some(TruncationReason::Timeout);
                                Ok(UiaWalkOutcome {
                                    snapshot: snap,
                                    browser_content_missing: false,
                                    top_is_chromium: true,
                                })
                            }
                            _ => {
                                if full_walk_succeeds {
                                    let snap = TextSnapshot::new(
                                        TextSource::Uia,
                                        &req.window_title,
                                        req.geometry,
                                        UiNode::new(ControlType::Window, "Cold Browser")
                                            .with_rect(0, 0, 1280, 900)
                                            .with_child(
                                                UiNode::new(ControlType::Document, "Page")
                                                    .with_rect(0, 80, 1280, 900)
                                                    .with_child(
                                                        UiNode::new(
                                                            ControlType::Text,
                                                            "Full Complete Page Body",
                                                        )
                                                        .with_rect(20, 100, 400, 130),
                                                    ),
                                            ),
                                    );
                                    Ok(UiaWalkOutcome {
                                        snapshot: snap,
                                        browser_content_missing: false,
                                        top_is_chromium: true,
                                    })
                                } else {
                                    Err(TextExtractError::Timeout(
                                        "simulated full walk timeout".into(),
                                    ))
                                }
                            }
                        };
                        if req.reply.send(res).is_err() {
                            break;
                        }
                    }
                });
                Ok(UiaWorkerHandle {
                    tx,
                    join: Some(join),
                })
            }),
        );
        let ocr = OcrWatchdog::new_with_spawner(
            Duration::from_millis(200),
            2,
            Box::new(|| unreachable!("OCR must not run")),
        );
        (TextExtractor::new_with_watchdogs(uia, ocr), walk_count)
    };

    // 1. Full walk succeeds -> returns untruncated full result.
    let (mut ext_ok, walks_ok) = make_custom_ext(true);
    let res_ok = ext_ok
        .extract_window_text_with_precheck(
            1,
            pre,
            "Cold Browser",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(walks_ok.load(Ordering::SeqCst), 3);
    assert!(!res_ok.formatted.truncated);
    assert!(res_ok.formatted.text.contains("Full Complete Page Body"));

    // 2. Full walk fails -> keeps the first ready (partial) result.
    let (mut ext_fb, walks_fb) = make_custom_ext(false);
    let res_fb = ext_fb
        .extract_window_text_with_precheck(
            1,
            pre,
            "Cold Browser",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(walks_fb.load(Ordering::SeqCst), 3);
    assert!(res_fb.formatted.truncated);
    assert_eq!(
        res_fb.formatted.truncation_reason,
        Some(TruncationReason::Timeout)
    );
    assert!(res_fb.formatted.text.contains("Partial Ready Body"));
}

#[test]
fn extract_uia_snapshot_pushes_missing_content_note_and_root_class_prefers_win32() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    let cold = make_chromium_chrome_only_nodes("Chrome_WidgetWin_1");
    let (mut ext, walks) =
        make_sequence_extractor(vec![cold.clone(), cold.clone(), cold.clone(), cold], None);
    let snap = ext
        .extract_uia_snapshot_with_guard(1, pre, "Cold Edge", geom, || false)
        .expect("extract_uia_snapshot returns snapshot with note");
    assert_eq!(walks.load(Ordering::SeqCst), 4);
    assert!(
        snap.notes
            .iter()
            .any(|n| n == BROWSER_CONTENT_NOT_READY_NOTE),
        "extract_uia_snapshot must include missing-content note: {:?}",
        snap.notes
    );

    // Win32 GetClassNameW takes precedence over UIA CachedClassName on root; UIA is fallback.
    assert_eq!(
        resolve_root_class_name(
            Some("Chrome_WidgetWin_1".into()),
            Some("SpoofedUiaClass".into())
        )
        .as_deref(),
        Some("Chrome_WidgetWin_1")
    );
    assert_eq!(
        resolve_root_class_name(None, Some("Chrome_WidgetWin_1".into())).as_deref(),
        Some("Chrome_WidgetWin_1")
    );
    assert_eq!(
        resolve_root_class_name(Some(String::new()), Some("Chrome_WidgetWin_1".into())).as_deref(),
        Some("Chrome_WidgetWin_1")
    );
    assert_eq!(resolve_root_class_name(None, None), None);
}

#[test]
fn auto_text_only_rechecks_protection_before_capture_pixels_on_browser_and_stub_fallback() {
    use std::sync::atomic::AtomicBool;

    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    // 1. Browser retry exhaustion in Auto --text-only: becomes protected during the final walk,
    //    before capture_pixels -> must return ProtectedWindow without calling capture_pixels.
    let protected_browser = Arc::new(AtomicBool::new(false));
    let prot_for_worker = Arc::clone(&protected_browser);
    let walks_b = Arc::new(AtomicUsize::new(0));
    let walks_b_worker = Arc::clone(&walks_b);
    let uia_b = UiaWatchdog::new_with_spawner(
        UIA_WALK_TIMEOUT,
        UIA_WATCHDOG_TIMEOUT,
        2,
        Box::new(move || {
            let prot = Arc::clone(&prot_for_worker);
            let counter = Arc::clone(&walks_b_worker);
            let (tx, rx) = mpsc::channel::<UiaRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    let idx = counter.fetch_add(1, Ordering::SeqCst);
                    if idx == 3 {
                        // Turn on display affinity during the last retry walk.
                        prot.store(true, Ordering::Release);
                    }
                    let backend = FakeBackend::new(
                        make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
                        vec![(0, false)],
                    );
                    let res = walk_tree_detailed(
                        &backend,
                        req.hwnd_raw,
                        &req.window_title,
                        req.geometry,
                        req.caps,
                        req.deadline,
                    );
                    if req.reply.send(res).is_err() {
                        break;
                    }
                }
            });
            Ok(UiaWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );
    let ocr_b = OcrWatchdog::new_with_spawner(
        Duration::from_millis(200),
        2,
        Box::new(|| unreachable!("OCR must not run when protected")),
    );
    let mut ext_b = TextExtractor::new_with_watchdogs(uia_b, ocr_b);
    let prot_check_b = Arc::clone(&protected_browser);
    let err_b = ext_b
        .extract_window_text_with_precheck_and_guard(
            1,
            pre,
            "Cold Edge Protected Late",
            geom,
            None,
            TextMode::Auto,
            || panic!("capture_pixels must not run after target became protected"),
            move || prot_check_b.load(Ordering::Acquire),
        )
        .unwrap_err();
    assert!(matches!(err_b, TextExtractError::ProtectedWindow(_)));
    assert_eq!(walks_b.load(Ordering::SeqCst), 4);

    // 2. Older stub-tree fallback in Auto --text-only: becomes protected during the walk,
    //    before capture_pixels -> must return ProtectedWindow without calling capture_pixels.
    let protected_stub = Arc::new(AtomicBool::new(false));
    let prot_stub_worker = Arc::clone(&protected_stub);
    let uia_s = UiaWatchdog::new_with_spawner(
        UIA_WALK_TIMEOUT,
        UIA_WATCHDOG_TIMEOUT,
        2,
        Box::new(move || {
            let prot = Arc::clone(&prot_stub_worker);
            let (tx, rx) = mpsc::channel::<UiaRequest>();
            let join = thread::spawn(move || {
                while let Ok(req) = rx.recv() {
                    prot.store(true, Ordering::Release);
                    let root = UiNode::new(ControlType::Window, "Sparse Protected")
                        .with_rect(0, 0, 1280, 900);
                    let snap =
                        TextSnapshot::new(TextSource::Uia, &req.window_title, req.geometry, root);
                    if req.reply.send(Ok(UiaWalkOutcome::ready(snap))).is_err() {
                        break;
                    }
                }
            });
            Ok(UiaWorkerHandle {
                tx,
                join: Some(join),
            })
        }),
    );
    let ocr_s = OcrWatchdog::new_with_spawner(
        Duration::from_millis(200),
        2,
        Box::new(|| unreachable!("OCR must not run when protected")),
    );
    let mut ext_s = TextExtractor::new_with_watchdogs(uia_s, ocr_s);
    let prot_check_s = Arc::clone(&protected_stub);
    let err_s = ext_s
        .extract_window_text_with_precheck_and_guard(
            1,
            pre,
            "Sparse Protected",
            geom,
            None,
            TextMode::Auto,
            || panic!("capture_pixels must not run on stub-tree fallback after protection"),
            move || prot_check_s.load(Ordering::Acquire),
        )
        .unwrap_err();
    assert!(matches!(err_s, TextExtractError::ProtectedWindow(_)));
}

#[test]
fn whitespace_only_document_triggers_retry_and_retry_error_preserves_missing_sign() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    // 1. Document containing only whitespace does NOT count as web content -> retries.
    let mut ws_nodes = make_chromium_chrome_only_nodes("Chrome_WidgetWin_1");
    let ws_doc_idx = ws_nodes.len();
    ws_nodes[0].children.push(ws_doc_idx);
    ws_nodes.push(
        FakeNode::new(ControlType::Document, "Blank Doc")
            .with_rect(4, 82, 1276, 896)
            .with_doc("   \t\r\n   "),
    );
    let ready_nodes = make_chromium_ready_nodes("Chrome_WidgetWin_1", false, true);
    let (mut ext_ws, walks_ws) = make_sequence_extractor(vec![ws_nodes, ready_nodes], None);
    let res_ws = ext_ws
        .extract_window_text_with_precheck(
            1,
            pre,
            "Blank Edge",
            geom,
            None,
            TextMode::Uia,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(walks_ws.load(Ordering::SeqCst), 2);
    assert!(
        res_ws
            .formatted
            .text
            .contains("Loaded synthetic document text")
    );
    assert!(
        !res_ws
            .formatted
            .text
            .contains(BROWSER_CONTENT_NOT_READY_NOTE)
    );

    // 2. Retry walk ending with Timeout or UiaUnavailable keeps the earlier missing-content sign.
    for (label, retry_err) in [
        (
            "timeout",
            TextExtractError::Timeout("retry timed out".into()),
        ),
        (
            "unavailable",
            TextExtractError::UiaUnavailable("uia lost".into()),
        ),
    ] {
        let walks = Arc::new(AtomicUsize::new(0));
        let walks_w = Arc::clone(&walks);
        let err_clone = retry_err.clone();
        let uia = UiaWatchdog::new_with_spawner(
            UIA_WALK_TIMEOUT,
            UIA_WATCHDOG_TIMEOUT,
            2,
            Box::new(move || {
                let counter = Arc::clone(&walks_w);
                let err_for_retry = err_clone.clone();
                let (tx, rx) = mpsc::channel::<UiaRequest>();
                let join = thread::spawn(move || {
                    while let Ok(req) = rx.recv() {
                        let idx = counter.fetch_add(1, Ordering::SeqCst);
                        let res = if idx == 0 {
                            let backend = FakeBackend::new(
                                make_chromium_chrome_only_nodes("Chrome_WidgetWin_1"),
                                vec![(0, false)],
                            );
                            walk_tree_detailed(
                                &backend,
                                req.hwnd_raw,
                                &req.window_title,
                                req.geometry,
                                req.caps,
                                req.deadline,
                            )
                        } else {
                            Err(err_for_retry.clone())
                        };
                        if req.reply.send(res).is_err() {
                            break;
                        }
                    }
                });
                Ok(UiaWorkerHandle {
                    tx,
                    join: Some(join),
                })
            }),
        );
        let ocr = OcrWatchdog::new_with_spawner(
            Duration::from_millis(200),
            2,
            Box::new(|| unreachable!("OCR must not run in UIA mode")),
        );
        let mut ext = TextExtractor::new_with_watchdogs(uia, ocr);
        let res = ext
            .extract_window_text_with_precheck(
                1,
                pre,
                "Cold Edge Err",
                geom,
                None,
                TextMode::Uia,
                || unreachable!(),
            )
            .expect("retry error should return earlier tree with missing-content note");
        assert_eq!(walks.load(Ordering::SeqCst), 2, "case={label}");
        assert!(
            res.formatted.text.contains(BROWSER_CONTENT_NOT_READY_NOTE),
            "case={label} must preserve missing-content note:\n{}",
            res.formatted.text
        );
    }
}

#[test]
fn stub_tree_fallback_keeps_uia_when_ocr_has_less_text_and_keeps_ocr_on_canvas() {
    let geom = CaptureGeometry::new([0, 0], [1103, 639], [1103, 639]);
    let pre = WindowPrecheck { elevated: false };
    let img = Bgra8Image::new_zeroed(1103, 639).unwrap();

    // 1. Console form: matches real conhost.exe (ScrollBar + TitleBar chrome + 1 Document
    //    "Text Area" = "SZ-SESSION line"), so is_stub_tree() is true; OCR garbles to "1 ine"
    //    (fewer non-whitespace chars than UIA without window title) -> UIA kept with note.
    let mut con_root =
        FakeNode::new(ControlType::Window, "SZ-SESSION console").with_rect(0, 0, 1103, 639);
    con_root.props.native_hwnd = 1;
    con_root.children = vec![1, 2, 7];
    let mut con_titlebar = FakeNode::new(ControlType::TitleBar, "").with_rect(0, 0, 1103, 60);
    con_titlebar.children = vec![3, 4, 5, 6];
    let mut con_menubar = FakeNode::new(ControlType::MenuBar, "System").with_rect(0, 9, 30, 37);
    con_menubar.children = vec![8];
    let con_nodes = vec![
        con_root,
        FakeNode::new(ControlType::ScrollBar, "Vertical").with_rect(1080, 38, 1103, 638),
        con_titlebar,
        con_menubar,
        FakeNode::new(ControlType::Button, "Minimize").with_rect(923, 1, 985, 38),
        FakeNode::new(ControlType::Button, "Maximize").with_rect(984, 1, 1043, 38),
        FakeNode::new(ControlType::Button, "Close").with_rect(1042, 1, 1103, 38),
        FakeNode::new(ControlType::Document, "Text Area")
            .with_rect(0, 0, 1103, 639)
            .with_doc("SZ-SESSION line"),
        FakeNode::new(ControlType::MenuItem, "System").with_rect(0, 9, 30, 37),
    ];
    let pre_snap = walk_tree(
        &FakeBackend::new(con_nodes.clone(), vec![(0, false)]),
        1,
        "SZ-SESSION console",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(
        format_snapshot(&pre_snap).is_stub_tree(geom.source_size),
        "console fixture must trigger stub-tree fallback"
    );
    let (mut ext_con, _) = make_sequence_extractor(vec![con_nodes], Some("1 ine"));
    let res_con = ext_con
        .extract_window_text_with_precheck(
            1,
            pre,
            "SZ-SESSION console",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(res_con.formatted.source, TextSource::Uia);
    assert_eq!(res_con.fallback_reason, None);
    assert!(
        res_con.formatted.text.contains("SZ-SESSION line"),
        "console UIA text must be kept:\n{}",
        res_con.formatted.text
    );
    assert!(
        res_con.formatted.text.contains(OCR_LESS_TEXT_KEPT_UIA_NOTE),
        "expected kept-UIA note:\n{}",
        res_con.formatted.text
    );

    // 2. Canvas form with 4 frame elements (Window + TitleBar with Minimize/Maximize/Close)
    //    and richer OCR text -> stub tree triggers and OCR is kept.
    let mut canvas_root =
        FakeNode::new(ControlType::Window, "Canvas Studio").with_rect(0, 0, 1103, 639);
    canvas_root.props.native_hwnd = 1;
    canvas_root.children = vec![1];
    let mut canvas_tb = FakeNode::new(ControlType::TitleBar, "").with_rect(0, 0, 1103, 40);
    canvas_tb.children = vec![2, 3, 4];
    let canvas_nodes = vec![
        canvas_root,
        canvas_tb,
        FakeNode::new(ControlType::Button, "Minimize").with_rect(923, 1, 985, 38),
        FakeNode::new(ControlType::Button, "Maximize").with_rect(984, 1, 1043, 38),
        FakeNode::new(ControlType::Button, "Close").with_rect(1042, 1, 1103, 38),
    ];
    let canvas_snap = walk_tree(
        &FakeBackend::new(canvas_nodes.clone(), vec![(0, false)]),
        1,
        "Canvas Studio",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(
        format_snapshot(&canvas_snap).is_stub_tree(geom.source_size),
        "canvas fixture must trigger stub-tree fallback"
    );
    let (mut ext_canvas, _) = make_sequence_extractor(
        vec![canvas_nodes],
        Some("Quarterly Revenue Chart Q1 Q2 Q3 Q4"),
    );
    let res_canvas = ext_canvas
        .extract_window_text_with_precheck(
            1,
            pre,
            "Canvas Studio",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(res_canvas.formatted.source, TextSource::Ocr);
    assert_eq!(res_canvas.fallback_reason.as_deref(), Some("uia_stub_tree"));
    assert!(
        res_canvas
            .formatted
            .text
            .contains("Quarterly Revenue Chart Q1 Q2 Q3 Q4")
    );
    assert!(
        !res_canvas
            .formatted
            .text
            .contains(OCR_LESS_TEXT_KEPT_UIA_NOTE)
    );

    // 3. browser_content_not_ready fallback is NOT affected by the stub-tree comparison.
    let cold_browser = make_chromium_chrome_only_nodes("Chrome_WidgetWin_1");
    let (mut ext_br, _) = make_sequence_extractor(
        vec![
            cold_browser.clone(),
            cold_browser.clone(),
            cold_browser.clone(),
            cold_browser,
        ],
        Some("Short"),
    );
    let res_br = ext_br
        .extract_window_text_with_precheck(
            1,
            pre,
            "Cold Edge",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .unwrap();
    assert_eq!(res_br.formatted.source, TextSource::Ocr);
    assert_eq!(
        res_br.fallback_reason.as_deref(),
        Some(BROWSER_CONTENT_NOT_READY_REASON)
    );
}

#[test]
fn native_host_stub_tree_with_empty_web_pane_falls_back_to_ocr_and_respects_guards() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };
    let img = Bgra8Image::new_zeroed(1280, 900).unwrap();

    // Native host window with only TitleBar frame buttons and an empty Chromium web pane
    // is a stub tree: Auto mode falls back to OCR with browser_content_not_ready.
    let mut root = FakeNode::new(ControlType::Window, "Native Stub Host")
        .with_class_name("NativeStubHostClass")
        .with_rect(0, 0, 1280, 900);
    root.props.native_hwnd = 1;
    root.children = vec![1, 6];
    let mut tb = FakeNode::new(ControlType::TitleBar, "").with_rect(0, 0, 1280, 40);
    tb.children = vec![2, 3, 4, 5];
    let mut sys_bar = FakeNode::new(ControlType::MenuBar, "System").with_rect(0, 4, 30, 36);
    sys_bar.children = vec![7];
    let stub_host = vec![
        root,
        tb,
        sys_bar,
        FakeNode::new(ControlType::Button, "Minimize").with_rect(1120, 0, 1170, 40),
        FakeNode::new(ControlType::Button, "Maximize").with_rect(1170, 0, 1220, 40),
        FakeNode::new(ControlType::Button, "Close").with_rect(1220, 0, 1280, 40),
        FakeNode::new(ControlType::Pane, "")
            .with_class_name("Chrome_RenderWidgetHostHWND")
            .with_rect(0, 40, 1280, 900),
        FakeNode::new(ControlType::MenuItem, "System").with_rect(0, 4, 30, 36),
    ];

    let pre_outcome = walk_tree_detailed(
        &FakeBackend::new(stub_host.clone(), vec![(0, false)]),
        1,
        "Native Stub Host",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(pre_outcome.browser_content_missing);
    assert!(!pre_outcome.top_is_chromium);
    assert!(format_snapshot(&pre_outcome.snapshot).is_stub_tree(geom.source_size));

    // 1. Auto mode falls back to OCR with fallback_reason = browser_content_not_ready.
    let stay_cold = vec![
        stub_host.clone(),
        stub_host.clone(),
        stub_host.clone(),
        stub_host.clone(),
    ];
    let (mut ext_ocr, walks_ocr) =
        make_sequence_extractor(stay_cold.clone(), Some("Embedded Web Page Loaded"));
    let res_ocr = ext_ocr
        .extract_window_text_with_precheck(
            1,
            pre,
            "Native Stub Host",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .expect("stub native host must fall back to OCR");
    assert_eq!(walks_ocr.load(Ordering::SeqCst), 4);
    assert_eq!(res_ocr.formatted.source, TextSource::Ocr);
    assert_eq!(
        res_ocr.fallback_reason.as_deref(),
        Some(BROWSER_CONTENT_NOT_READY_REASON)
    );
    assert!(
        res_ocr.formatted.text.contains("Embedded Web Page Loaded"),
        "expected OCR text:\n{}",
        res_ocr.formatted.text
    );
    assert!(
        res_ocr
            .formatted
            .text
            .contains(BROWSER_CONTENT_NOT_READY_NOTE),
        "expected missing-content note:\n{}",
        res_ocr.formatted.text
    );

    // 2. Keeping UIA when OCR yields fewer non-whitespace characters stays in force on this path.
    let mut stub_with_label = stub_host.clone();
    let label_idx = stub_with_label.len();
    stub_with_label[0].children.push(label_idx);
    stub_with_label.push(
        FakeNode::new(ControlType::Text, "Native status line ready").with_rect(20, 44, 300, 68),
    );
    let pre_label = walk_tree_detailed(
        &FakeBackend::new(stub_with_label.clone(), vec![(0, false)]),
        1,
        "Native Stub Host",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(pre_label.browser_content_missing && !pre_label.top_is_chromium);
    assert!(format_snapshot(&pre_label.snapshot).is_stub_tree(geom.source_size));
    let (mut ext_keep, _) = make_sequence_extractor(
        vec![
            stub_with_label.clone(),
            stub_with_label.clone(),
            stub_with_label.clone(),
            stub_with_label,
        ],
        Some("ab"),
    );
    let res_keep = ext_keep
        .extract_window_text_with_precheck(
            1,
            pre,
            "Native Stub Host",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .expect("fewer-char OCR should keep UIA with notes");
    assert_eq!(res_keep.formatted.source, TextSource::Uia);
    assert_eq!(res_keep.fallback_reason, None);
    assert!(res_keep.formatted.text.contains("Native status line ready"));
    assert!(
        res_keep
            .formatted
            .text
            .contains(OCR_LESS_TEXT_KEPT_UIA_NOTE)
    );
    assert!(
        res_keep
            .formatted
            .text
            .contains(BROWSER_CONTENT_NOT_READY_NOTE)
    );

    // 3. Protection re-check before capture_pixels blocks pixel capture when protected after walk.
    let (mut ext_prot_cap, _) =
        make_sequence_extractor(stay_cold.clone(), Some("MustNeverBeReturned"));
    let recheck_calls = Arc::new(AtomicUsize::new(0));
    let recheck_for_cap = Arc::clone(&recheck_calls);
    let cap_called = Arc::new(AtomicBool::new(false));
    let cap_called_inner = Arc::clone(&cap_called);
    let err_cap = ext_prot_cap
        .extract_window_text_with_precheck_and_guard(
            1,
            pre,
            "Native Stub Host",
            geom,
            None,
            TextMode::Auto,
            move || {
                cap_called_inner.store(true, Ordering::SeqCst);
                Ok(CapturedPixels {
                    image: Bgra8Image::new_zeroed(1280, 900).unwrap(),
                    origin: None,
                })
            },
            move || {
                // 3 retries call recheck_protected once each; 4th call is right before capture_pixels.
                recheck_for_cap.fetch_add(1, Ordering::SeqCst) >= 3
            },
        )
        .expect_err("protection before capture_pixels must fail closed");
    assert!(matches!(err_cap, TextExtractError::ProtectedWindow(_)));
    assert!(
        !cap_called.load(Ordering::SeqCst),
        "capture_pixels must not run when protected"
    );

    // 4. Protection re-check after OCR blocks returning OCR text.
    let (mut ext_prot_ocr, _) =
        make_sequence_extractor(stay_cold, Some("MustNeverBeReturnedAfterOcr"));
    let recheck_ocr = Arc::new(AtomicUsize::new(0));
    let recheck_ocr_inner = Arc::clone(&recheck_ocr);
    let err_ocr = ext_prot_ocr
        .extract_window_text_with_precheck_and_guard(
            1,
            pre,
            "Native Stub Host",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
            move || {
                // Calls 0..=2: retry sleeps; call 3: before capture/OCR; call 4: before OCR return.
                recheck_ocr_inner.fetch_add(1, Ordering::SeqCst) >= 4
            },
        )
        .expect_err("protection before OCR return must fail closed");
    assert!(matches!(err_ocr, TextExtractError::ProtectedWindow(_)));
}

#[test]
fn native_host_with_real_native_controls_and_empty_web_pane_keeps_uia_with_note() {
    let geom = CaptureGeometry::new([0, 0], [1280, 900], [1280, 900]);
    let pre = WindowPrecheck { elevated: false };

    let mut root = FakeNode::new(ControlType::Window, "Native Controls Host")
        .with_class_name("NativeControlsHostClass")
        .with_rect(0, 0, 1280, 900);
    root.props.native_hwnd = 1;
    root.children = vec![1, 5, 6, 7, 8];
    let mut tb = FakeNode::new(ControlType::TitleBar, "").with_rect(0, 0, 1280, 40);
    tb.children = vec![2, 3, 4];
    let host_nodes = vec![
        root,
        tb,
        FakeNode::new(ControlType::Button, "Minimize").with_rect(1120, 0, 1170, 40),
        FakeNode::new(ControlType::Button, "Maximize").with_rect(1170, 0, 1220, 40),
        FakeNode::new(ControlType::Button, "Close").with_rect(1220, 0, 1280, 40),
        FakeNode::new(ControlType::Button, "Save Report").with_rect(20, 60, 140, 95),
        FakeNode::new(ControlType::Button, "Export CSV").with_rect(150, 60, 270, 95),
        FakeNode::new(ControlType::Edit, "Filter entries")
            .with_rect(280, 60, 540, 95)
            .with_value("active"),
        FakeNode::new(ControlType::Pane, "")
            .with_class_name("Chrome_RenderWidgetHostHWND")
            .with_rect(0, 110, 1280, 900),
    ];

    let pre_outcome = walk_tree_detailed(
        &FakeBackend::new(host_nodes.clone(), vec![(0, false)]),
        1,
        "Native Controls Host",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(pre_outcome.browser_content_missing);
    assert!(!pre_outcome.top_is_chromium);
    assert!(!format_snapshot(&pre_outcome.snapshot).is_stub_tree(geom.source_size));

    let (mut ext, walks) = make_sequence_extractor(
        vec![
            host_nodes.clone(),
            host_nodes.clone(),
            host_nodes.clone(),
            host_nodes,
        ],
        Some("ShouldNotUseOcr"),
    );
    let res = ext
        .extract_window_text_with_precheck(
            1,
            pre,
            "Native Controls Host",
            geom,
            None,
            TextMode::Auto,
            || panic!("native host with real controls must not capture pixels"),
        )
        .expect("native host with real controls should keep UIA with note");
    assert_eq!(walks.load(Ordering::SeqCst), 4);
    assert_eq!(res.formatted.source, TextSource::Uia);
    assert_eq!(res.fallback_reason, None);
    assert!(res.formatted.text.contains("Save Report"));
    assert!(res.formatted.text.contains("Export CSV"));
    assert!(res.formatted.text.contains("Filter entries"));
    assert!(
        res.formatted.text.contains(BROWSER_CONTENT_NOT_READY_NOTE),
        "expected missing-content note:\n{}",
        res.formatted.text
    );
}

#[test]
fn stub_tree_char_count_skips_title_bar_subtree_so_short_ocr_wins() {
    let geom = CaptureGeometry::new([0, 0], [1103, 639], [1103, 639]);
    let pre = WindowPrecheck { elevated: false };
    let img = Bgra8Image::new_zeroed(1103, 639).unwrap();

    // Frame-only tree: Window + TitleBar containing System menu and Minimize/Maximize/Close
    // (34 non-whitespace chars inside TitleBar). Skipping the TitleBar subtree gives 0 UIA chars,
    // so a 10-character OCR string wins over the frame-only UIA tree.
    let mut root = FakeNode::new(ControlType::Window, "Frame Canvas").with_rect(0, 0, 1103, 639);
    root.props.native_hwnd = 1;
    root.children = vec![1];
    let mut tb = FakeNode::new(ControlType::TitleBar, "").with_rect(0, 0, 1103, 40);
    tb.children = vec![2, 3, 4, 5];
    let mut sys_bar = FakeNode::new(ControlType::MenuBar, "System").with_rect(0, 9, 30, 37);
    sys_bar.children = vec![6];
    let frame_nodes = vec![
        root,
        tb,
        sys_bar,
        FakeNode::new(ControlType::Button, "Minimize").with_rect(923, 1, 985, 38),
        FakeNode::new(ControlType::Button, "Maximize").with_rect(984, 1, 1043, 38),
        FakeNode::new(ControlType::Button, "Close").with_rect(1042, 1, 1103, 38),
        FakeNode::new(ControlType::MenuItem, "System").with_rect(0, 9, 30, 37),
    ];

    let snap = walk_tree(
        &FakeBackend::new(frame_nodes.clone(), vec![(0, false)]),
        1,
        "Frame Canvas",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert!(format_snapshot(&snap).is_stub_tree(geom.source_size));
    assert_eq!(count_uia_non_whitespace_chars(&snap), 0);

    let (mut ext, _) = make_sequence_extractor(vec![frame_nodes], Some("HelloWorld"));
    let res = ext
        .extract_window_text_with_precheck(
            1,
            pre,
            "Frame Canvas",
            geom,
            Some(&img),
            TextMode::Auto,
            || unreachable!(),
        )
        .expect("10-char OCR should win over frame-only UIA tree");
    assert_eq!(res.formatted.source, TextSource::Ocr);
    assert_eq!(res.fallback_reason.as_deref(), Some("uia_stub_tree"));
    assert!(res.formatted.text.contains("HelloWorld"));
    assert!(!res.formatted.text.contains(OCR_LESS_TEXT_KEPT_UIA_NOTE));
}

#[test]
fn flat_document_with_300_visible_children_is_complete_without_truncation() {
    let geom = CaptureGeometry::new([0, 0], [1000, 800], [1000, 800]);
    let mut nodes = Vec::with_capacity(302);
    let mut root = FakeNode::new(ControlType::Window, "Flat Browser").with_rect(0, 0, 1000, 800);
    root.children = vec![1];
    nodes.push(root);

    let mut doc = FakeNode::new(ControlType::Document, "Long Page")
        .with_rect(0, 40, 1000, 800)
        .with_doc("Document summary text preserved when walk completes.");
    doc.children = (2..=301).collect();
    nodes.push(doc);

    for i in 1..=300 {
        nodes.push(
            FakeNode::new(ControlType::Text, &format!("Section-{i:03}")).with_rect(
                16,
                50 + ((i - 1) % 30) * 24,
                400,
                70 + ((i - 1) % 30) * 24,
            ),
        );
    }

    let backend = FakeBackend::new(nodes, vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Flat Browser",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(!snap.upstream_truncated);
    assert_eq!(snap.upstream_truncation_reason, None);
    assert!(!out.truncated);
    assert_eq!(out.truncation_reason, None);
    assert_eq!(out.elements, 302);
    for i in 1..=300 {
        let needle = format!("\"Section-{i:03}\"");
        assert!(
            out.text.contains(&needle),
            "missing child {needle} in formatted output"
        );
    }
    assert!(
        !out.text.contains("more items"),
        "unexpected more-items note:\n{}",
        out.text
    );
    assert!(
        !out.text.contains("document text omitted"),
        "unexpected document-text-omitted note:\n{}",
        out.text
    );
    assert!(
        out.text
            .contains("Document summary text preserved when walk completes."),
        "expected document text to be kept:\n{}",
        out.text
    );
}

#[test]
fn flat_container_with_600_children_caps_at_500_with_visible_priority_and_drop_note() {
    let geom = CaptureGeometry::new([0, 0], [1000, 800], [1000, 800]);
    let mut nodes = Vec::with_capacity(602);
    let mut root = FakeNode::new(ControlType::Window, "Large List App").with_rect(0, 0, 1000, 800);
    root.children = vec![1];
    nodes.push(root);

    let mut list = FakeNode::new(ControlType::List, "Entries").with_rect(0, 40, 1000, 800);
    list.children = (2..=601).collect();
    nodes.push(list);

    for i in 0..200 {
        let mut n = FakeNode::new(ControlType::ListItem, &format!("Hidden-{i:03}")).with_rect(
            10,
            2000 + i * 20,
            300,
            2018 + i * 20,
        );
        n.props.offscreen = true;
        nodes.push(n);
    }
    for i in 0..400 {
        nodes.push(
            FakeNode::new(ControlType::ListItem, &format!("Shown-{i:03}")).with_rect(
                10,
                50 + (i % 30) * 22,
                300,
                70 + (i % 30) * 22,
            ),
        );
    }

    let backend = FakeBackend::new(nodes, vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Large List App",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::ChildrenCap)
    );
    assert_eq!(snap.roots[0].children[0].children.len(), 500);
    assert!(out.truncated);
    assert_eq!(out.elements, 500);
    assert!(
        out.text.contains("# ... (+100 more items in \"Entries\")"),
        "expected +100 drop note:\n{}",
        out.text
    );
    let offscreen_pos = out
        .text
        .find("--- Offscreen ---")
        .expect("expected Offscreen section for remaining picked offscreen rows");
    for i in 0..400 {
        let needle = format!("\"Shown-{i:03}\"");
        let pos = out
            .text
            .find(&needle)
            .unwrap_or_else(|| panic!("missing visible child {needle}"));
        assert!(
            pos < offscreen_pos,
            "visible child {needle} must appear ahead of Offscreen section"
        );
    }
}

#[test]
fn password_field_between_children_251_and_300_stays_redacted_without_reading_children() {
    let geom = CaptureGeometry::new([0, 0], [1000, 800], [1000, 800]);
    let mut nodes = Vec::with_capacity(303);
    let mut root = FakeNode::new(ControlType::Window, "Vault Page").with_rect(0, 0, 1000, 800);
    root.children = vec![1];
    nodes.push(root);

    let mut doc = FakeNode::new(ControlType::Document, "Form")
        .with_rect(0, 40, 1000, 800)
        .with_doc("Document body that must be omitted because a password exists");
    doc.children = (2..=301).collect();
    nodes.push(doc);

    let hidden_child_idx = 302;
    for i in 1..=300i32 {
        if i == 275 {
            let mut pwd = FakeNode::new(ControlType::Edit, "API Passphrase")
                .with_rect(20, 300, 400, 330)
                .with_value("TopSecretPass275");
            pwd.props.uia_is_password = true;
            pwd.children = vec![hidden_child_idx];
            nodes.push(pwd);
        } else {
            nodes.push(
                FakeNode::new(ControlType::Text, &format!("Row-{i:03}")).with_rect(
                    16,
                    50 + ((i - 1) % 30) * 24,
                    400,
                    70 + ((i - 1) % 30) * 24,
                ),
            );
        }
    }
    nodes.push(
        FakeNode::new(ControlType::Text, "HiddenPwdChild")
            .with_rect(22, 302, 390, 326)
            .with_value("InnerSecretValue"),
    );

    let backend = FakeBackend::new(nodes, vec![(0, false)]);
    let snap = walk_tree(
        &backend,
        1,
        "Vault Page",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    let out = format_snapshot(&snap);

    assert!(
        out.text
            .contains("edt \"API Passphrase\" = <redacted> (password)"),
        "expected redacted password field at child 275:\n{}",
        out.text
    );
    assert!(!out.text.contains("TopSecretPass275"));
    assert!(!out.text.contains("HiddenPwdChild"));
    assert!(!out.text.contains("InnerSecretValue"));
    assert!(!out.text.contains("Document body that must be omitted"));
    // Children of the password field must never be queried: only root + doc are expanded.
    assert_eq!(backend.children_reads.load(Ordering::Relaxed), 2);
}

#[test]
fn walk_deadline_stops_large_container_traversal() {
    let geom = CaptureGeometry::new([0, 0], [1000, 800], [1000, 800]);
    let mut nodes = Vec::with_capacity(452);
    let mut root = FakeNode::new(ControlType::Window, "Slow App").with_rect(0, 0, 1000, 800);
    root.children = vec![1];
    nodes.push(root);

    let mut list = FakeNode::new(ControlType::List, "Slow List").with_rect(0, 40, 1000, 800);
    list.children = (2..=451).collect();
    nodes.push(list);

    for i in 1..=450 {
        nodes.push(
            FakeNode::new(ControlType::ListItem, &format!("Slow-{i:03}")).with_rect(
                10,
                50 + ((i - 1) % 30) * 22,
                300,
                70 + ((i - 1) % 30) * 22,
            ),
        );
    }

    let backend =
        FakeBackend::new(nodes, vec![(0, false)]).with_base_read_delay(Duration::from_millis(2));
    let snap = walk_tree(
        &backend,
        1,
        "Slow App",
        geom,
        FormatCaps::default(),
        Instant::now() + Duration::from_millis(40),
    )
    .unwrap();

    assert!(snap.upstream_truncated);
    assert_eq!(
        snap.upstream_truncation_reason,
        Some(TruncationReason::Timeout)
    );
    let reads = backend.base_reads.load(Ordering::Relaxed);
    assert!(
        reads < 450,
        "deadline must stop traversal before reading all 450 children, got {reads} base reads"
    );
}

#[test]
fn extractor_honors_rows_format_across_uia_ocr_and_auto_fallback() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    let pre = WindowPrecheck { elevated: false };
    let img = Bgra8Image::new_zeroed(1000, 1000).unwrap();

    // 1. UIA + Auto (non-stub tree): two buttons on same row band group into one rows line.
    let mut root = FakeNode::new(ControlType::Window, "ToolbarWin").with_rect(0, 0, 1000, 1000);
    root.children = vec![1, 2, 3];
    let nodes = vec![
        root,
        FakeNode::new(ControlType::Button, "Minimize").with_rect(887, 0, 926, 35),
        FakeNode::new(ControlType::Button, "Maximize").with_rect(925, 0, 963, 35),
        FakeNode::new(
            ControlType::Text,
            "Plenty of visible non-chrome body content so auto stays on UIA",
        )
        .with_rect(20, 100, 800, 130),
    ];

    for mode in [TextMode::Uia, TextMode::Auto] {
        let (mut ext, _) = make_sequence_extractor(vec![nodes.clone()], Some("OCR Unused"));
        let res = ext
            .extract_window_text_with_precheck_and_format(
                1,
                pre,
                "ToolbarWin",
                geom,
                Some(&img),
                mode,
                TextFormat::Rows,
                || unreachable!(),
            )
            .expect("UIA/Auto extraction in rows format must succeed");
        assert_eq!(res.formatted.source, TextSource::Uia);
        let lines: Vec<&str> = res.formatted.text.lines().collect();
        assert!(lines[0].contains("format=\"rows\" coords=\"permille\""));
        assert_eq!(lines[1], ROWS_GRAMMAR_NOTE);
        assert!(lines.contains(&r#"0-35 btn: "Minimize" 887-926 | "Maximize" 925-963"#));
        assert!(lines.contains(
            &r#"100-130: "Plenty of visible non-chrome body content so auto stays on UIA" 20-800"#
        ));
    }

    // 2. Explicit OCR mode in rows format: source="ocr", format="rows", no "ocr" role token.
    {
        let (mut ext, _) = make_sequence_extractor(vec![], Some("VisibleOCRLine"));
        let res = ext
            .extract_window_text_with_precheck_and_format(
                1,
                pre,
                "CanvasWin",
                geom,
                Some(&img),
                TextMode::Ocr,
                TextFormat::Rows,
                || unreachable!(),
            )
            .expect("OCR mode in rows format must succeed");
        assert_eq!(res.formatted.source, TextSource::Ocr);
        let lines: Vec<&str> = res.formatted.text.lines().collect();
        assert!(
            lines[0].contains(
                "source=\"ocr\" window=\"CanvasWin\" format=\"rows\" coords=\"permille\""
            )
        );
        assert_eq!(lines[1], ROWS_GRAMMAR_NOTE);
        assert!(res.formatted.text.contains("VisibleOCRLine"));
        assert!(!res.formatted.text.contains(" ocr:"));
        assert!(!res.formatted.text.contains(" ocr "));
    }

    // 3. Auto fallback on stub tree in rows format: OCR fallback output uses rows format too.
    {
        let stub_nodes =
            vec![FakeNode::new(ControlType::Window, "CanvasWin").with_rect(0, 0, 1000, 1000)];
        let (mut ext, _) = make_sequence_extractor(vec![stub_nodes], Some("FallbackOCRText"));
        let res = ext
            .extract_window_text_with_precheck_and_format(
                1,
                pre,
                "CanvasWin",
                geom,
                Some(&img),
                TextMode::Auto,
                TextFormat::Rows,
                || unreachable!(),
            )
            .expect("Auto OCR fallback in rows format must succeed");
        assert_eq!(res.formatted.source, TextSource::Ocr);
        assert_eq!(res.fallback_reason.as_deref(), Some("uia_stub_tree"));
        let lines: Vec<&str> = res.formatted.text.lines().collect();
        assert!(
            lines[0].contains(
                "source=\"ocr\" window=\"CanvasWin\" format=\"rows\" coords=\"permille\""
            )
        );
        assert_eq!(lines[1], ROWS_GRAMMAR_NOTE);
        assert!(res.formatted.text.contains("FallbackOCRText"));
    }
}

#[test]
fn c1_auto_mode_source_decision_is_identical_for_elements_and_rows_on_near_cap_document() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    let pre = WindowPrecheck { elevated: false };
    let img = Bgra8Image::new_zeroed(1000, 1000).unwrap();

    // Window + 3 buttons + 9,000-char 4-byte UTF-8 document (fills the 32 KiB cap).
    let mut root = FakeNode::new(ControlType::Window, "EmojiDocWin").with_rect(0, 0, 1000, 1000);
    root.children = vec![1, 2, 3, 4];
    let nodes = vec![
        root,
        FakeNode::new(ControlType::Button, "B1").with_rect(10, 10, 60, 30),
        FakeNode::new(ControlType::Button, "B2").with_rect(70, 10, 120, 30),
        FakeNode::new(ControlType::Button, "B3").with_rect(130, 10, 180, 30),
        FakeNode::new(ControlType::Document, "MainDoc")
            .with_rect(10, 50, 990, 990)
            .with_doc(&"😀".repeat(9_000)),
    ];

    let (mut ext_el, _) = make_sequence_extractor(vec![nodes.clone()], Some("UnusedFallbackOCR"));
    let res_el = ext_el
        .extract_window_text_with_precheck_and_format(
            1,
            pre,
            "EmojiDocWin",
            geom,
            Some(&img),
            TextMode::Auto,
            TextFormat::Elements,
            || unreachable!(),
        )
        .expect("elements auto extraction must succeed");

    let (mut ext_rows, _) = make_sequence_extractor(vec![nodes], Some("UnusedFallbackOCR"));
    let res_rows = ext_rows
        .extract_window_text_with_precheck_and_format(
            1,
            pre,
            "EmojiDocWin",
            geom,
            Some(&img),
            TextMode::Auto,
            TextFormat::Rows,
            || unreachable!(),
        )
        .expect("rows auto extraction must succeed");

    assert_eq!(res_el.formatted.source, TextSource::Uia);
    assert_eq!(res_rows.formatted.source, TextSource::Uia);
    assert_eq!(res_el.fallback_reason, None);
    assert_eq!(res_rows.fallback_reason, None);
    assert_eq!(res_rows.formatted.elements, res_el.formatted.elements);
    assert!(res_rows.formatted.text.contains("doc: \"MainDoc\" = \""));
    assert!(res_rows.formatted.text.len() > 30_000);
    assert!(res_rows.formatted.text.len() <= 32 * 1024);
}

#[test]
fn d4_auto_mode_keeps_uia_without_stub_fallback_on_long_doc_with_masked_password() {
    let geom = CaptureGeometry::new([0, 0], [1000, 1000], [1000, 1000]);
    let pre = WindowPrecheck { elevated: false };
    let img = Bgra8Image::new_zeroed(1000, 1000).unwrap();

    let pw_label = format!("{}{}", "Pass", "word");
    let pw_val = format!("A{}9!{}", &synth_alnum_40(707)[..8], "kQ7m");
    let mut root =
        FakeNode::new(ControlType::Window, "DocWithSecretWin").with_rect(0, 0, 1000, 1000);
    root.children = vec![1, 2];
    let nodes = vec![
        root,
        FakeNode::new(ControlType::Edit, &pw_label)
            .with_rect(10, 20, 400, 50)
            .with_value(&pw_val),
        FakeNode::new(ControlType::Document, "MainDoc")
            .with_rect(10, 120, 990, 990)
            .with_doc(&"😀".repeat(9_000)),
    ];

    for (fmt, doc_needle) in [
        (TextFormat::Elements, "doc \"MainDoc\" = \""),
        (TextFormat::Rows, "doc: \"MainDoc\" = \""),
    ] {
        let (mut ext, _) = make_sequence_extractor(vec![nodes.clone()], Some("UnusedFallbackOCR"));
        let res = ext
            .extract_window_text_with_precheck_and_format(
                1,
                pre,
                "DocWithSecretWin",
                geom,
                Some(&img),
                TextMode::Auto,
                fmt,
                || unreachable!(),
            )
            .expect("auto extraction must succeed");

        assert_eq!(res.formatted.source, TextSource::Uia);
        assert_eq!(res.fallback_reason, None);
        assert_eq!(res.formatted.secrets_masked, 1);
        assert!(!res.formatted.is_stub_tree(geom.source_size));
        assert!(res.formatted.text.len() > 30_000);
        assert!(res.formatted.text.len() <= 32 * 1024);
        assert!(res.formatted.text.contains(doc_needle));
        assert!(!res.formatted.text.contains(&pw_val[..8]));
    }
}

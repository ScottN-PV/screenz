use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use screenz_mcp::json;

#[cfg(feature = "setup-test")]
const IDENTITY_NAME: &str = "Screenz Test";
#[cfg(not(feature = "setup-test"))]
const IDENTITY_NAME: &str = "Screenz";

/// Longest JSON string accepted in a server reply. A reply can carry an inline PNG as base64,
/// which is longer than the limit that the server sets for one request string.
const RESPONSE_STRING_BYTES: usize = 64 * 1024 * 1024;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "screenz-mcp-e2e-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn round_trip(
    stdin: &mut impl Write,
    reader: &mut BufReader<impl std::io::Read>,
    request: &str,
) -> screenz_mcp::Value {
    writeln!(stdin, "{request}").expect("write request");
    stdin.flush().expect("flush request");
    let mut line = String::new();
    let n = reader.read_line(&mut line).expect("read response line");
    assert!(n > 0, "unexpected EOF waiting for response to: {request}");
    json::parse_with_limits(
        line.trim_end(),
        json::MAX_NESTING_DEPTH,
        RESPONSE_STRING_BYTES,
    )
    .expect("response must be valid JSON")
}

#[test]
fn mcp_child_process_end_to_end_capture_last_and_crop() {
    let tmp = TempDir::new();
    let local_app_data = tmp.0.join("local");
    let roaming_app_data = tmp.0.join("roaming");
    fs::create_dir_all(&local_app_data).unwrap();
    fs::create_dir_all(&roaming_app_data).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
        .arg("mcp")
        .env("LOCALAPPDATA", &local_app_data)
        .env("APPDATA", &roaming_app_data)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn screenz-cli mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    // 1. initialize (legacy handshake)
    let init = round_trip(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"e2e-test","version":"1.0"}}}"#,
    );
    let init_res = init.as_object().unwrap()["result"].as_object().unwrap();
    assert_eq!(init_res["protocolVersion"].as_str(), Some("2025-11-25"));
    assert!(
        init_res["instructions"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("untrusted")
    );

    // Send notifications/initialized (no reply expected).
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    stdin.flush().unwrap();

    // 2. tools/list works even while MCP switch is off.
    let list = round_trip(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
    );
    let tools = list.as_object().unwrap()["result"].as_object().unwrap()["tools"]
        .as_array()
        .unwrap();
    let tool_names: Vec<&str> = tools
        .iter()
        .map(|t| t.as_object().unwrap()["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "screenz_capture",
            "screenz_last",
            "screenz_list",
            "screenz_crop",
            "screenz_pages",
        ]
    );

    // 2b. Verify fail-closed while config.txt is missing.
    let off_call = round_trip(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"screenz_list","arguments":{"store":"agent"}}}"#,
    );
    let off_res = off_call.as_object().unwrap()["result"].as_object().unwrap();
    assert_eq!(off_res["isError"].as_bool(), Some(true));
    assert_eq!(
        off_res["content"].as_array().unwrap()[0]
            .as_object()
            .unwrap()["text"]
            .as_str(),
        Some("The Screenz MCP server is off. Turn it on in Screenz > Settings > AI agents.")
    );

    // Turn on the switch in the isolated temp APPDATA\Screenz\config.txt.
    let cfg_dir = roaming_app_data.join(IDENTITY_NAME);
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(cfg_dir.join("config.txt"), "mcp_enabled=on\n").unwrap();

    // 3. screenz_capture monitor 1 (default max_dim 1280).
    let cap = round_trip(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"screenz_capture","arguments":{"monitor":1}}}"#,
    );
    let cap_res = cap.as_object().unwrap()["result"].as_object().unwrap();
    assert_eq!(
        cap_res["isError"].as_bool(),
        Some(false),
        "capture failed: {cap:?}"
    );
    let cap_content = cap_res["content"].as_array().unwrap();
    assert!(!cap_content.is_empty());
    let cap_meta_text = cap_content[0].as_object().unwrap()["text"]
        .as_str()
        .unwrap();
    let cap_meta = json::parse(cap_meta_text).unwrap();
    let cap_obj = cap_meta.as_object().unwrap();
    let ov_id = cap_obj["id"].as_str().unwrap().to_string();
    let source_id = cap_obj["source_id"].as_str().unwrap().to_string();
    let ov_w = cap_obj["width"].as_u32().unwrap();
    let ov_h = cap_obj["height"].as_u32().unwrap();
    let src_w = cap_obj["source_width"].as_u32().unwrap();
    let src_h = cap_obj["source_height"].as_u32().unwrap();
    assert!(
        ov_w <= 1280 && ov_h <= 1280,
        "overview {ov_w}x{ov_h} exceeded 1280"
    );
    assert!(src_w > 0 && src_h > 0);
    assert!(
        cap_obj["path"]
            .as_str()
            .unwrap()
            .starts_with(&*local_app_data.to_string_lossy()),
        "capture wrote outside isolated temp LOCALAPPDATA!"
    );
    if cap_content.len() == 2 {
        let img = cap_content[1].as_object().unwrap();
        assert_eq!(img["type"].as_str(), Some("image"));
        assert_eq!(img["mimeType"].as_str(), Some("image/png"));
        assert!(img["data"].as_str().unwrap().starts_with("iVBORw0KGgo"));
    }

    // 4. screenz_last store agent.
    let last = round_trip(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"screenz_last","arguments":{"store":"agent"}}}"#,
    );
    let last_res = last.as_object().unwrap()["result"].as_object().unwrap();
    assert_eq!(last_res["isError"].as_bool(), Some(false));
    let last_content = last_res["content"].as_array().unwrap();
    let last_meta_text = last_content[0].as_object().unwrap()["text"]
        .as_str()
        .unwrap();
    let last_meta = json::parse(last_meta_text).unwrap();
    assert_eq!(
        last_meta.as_object().unwrap()["id"].as_str(),
        Some(ov_id.as_str())
    );

    // 5. screenz_crop on the full-resolution source_id.
    let crop_req = format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"screenz_crop","arguments":{{"id":"{source_id}","boxes":[{{"top":0.0,"left":0.0,"bottom":0.25,"right":0.25}}],"units":"unit"}}}}}}"#
    );
    let crop = round_trip(&mut stdin, &mut reader, &crop_req);
    let crop_res = crop.as_object().unwrap()["result"].as_object().unwrap();
    assert_eq!(
        crop_res["isError"].as_bool(),
        Some(false),
        "crop failed: {crop:?}"
    );
    let crop_content = crop_res["content"].as_array().unwrap();
    let crop_meta_text = crop_content[0].as_object().unwrap()["text"]
        .as_str()
        .unwrap();
    let crop_meta = json::parse(crop_meta_text).unwrap();
    let crop_obj = crop_meta.as_object().unwrap();
    assert_eq!(crop_obj["source_width"].as_u32(), Some(src_w));
    assert_eq!(crop_obj["source_height"].as_u32(), Some(src_h));
    assert_eq!(
        crop_obj["width"].as_u32(),
        Some((src_w as f64 * 0.25).ceil() as u32)
    );
    assert_eq!(
        crop_obj["height"].as_u32(),
        Some((src_h as f64 * 0.25).ceil() as u32)
    );
    assert_eq!(
        crop_content.len(),
        2,
        "small quarter crop should include inline PNG"
    );
    assert!(
        crop_content[1].as_object().unwrap()["data"]
            .as_str()
            .unwrap()
            .starts_with("iVBORw0KGgo")
    );

    // 6. Modern 2026-07-28 server/discover on the same dual-era server.
    let disc = round_trip(
        &mut stdin,
        &mut reader,
        r#"{"jsonrpc":"2.0","id":"d1","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#,
    );
    let disc_res = disc.as_object().unwrap()["result"].as_object().unwrap();
    assert_eq!(disc_res["resultType"].as_str(), Some("complete"));

    // Close stdin -> server must exit cleanly with status 0.
    drop(stdin);
    let output = child.wait_with_output().expect("wait child");
    assert!(
        output.status.success(),
        "screenz-cli mcp exited with {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    // History directory must never have been created or modified.
    assert!(!local_app_data.join(IDENTITY_NAME).join("history").exists());

    println!(
        "E2E OK: init=2025-11-25, tools={}, capture={} ({}x{}, source={} {}x{}, blocks={}), last={}, crop={} ({}x{}, blocks={}), discover=2026-07-28",
        tool_names.len(),
        ov_id,
        ov_w,
        ov_h,
        source_id,
        src_w,
        src_h,
        cap_content.len(),
        last_meta.as_object().unwrap()["id"].as_str().unwrap(),
        crop_obj["id"].as_str().unwrap(),
        crop_obj["width"].as_u32().unwrap(),
        crop_obj["height"].as_u32().unwrap(),
        crop_content.len(),
    );
}

#[test]
fn mcp_help_flags_print_help_and_exit_zero() {
    for flag in ["--help", "-h"] {
        let out = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
            .args(["mcp", flag])
            .output()
            .expect("spawn screenz-cli mcp --help");
        assert!(
            out.status.success(),
            "screenz-cli mcp {flag} exited with {:?}",
            out.status
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("screenz-cli mcp"),
            "help output missing mcp usage for {flag}"
        );
    }
}

mod cloaked_text_e2e {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};
    use windows::{
        Win32::{
            Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
            Graphics::{
                Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
                Gdi::{
                    BeginPaint, CreateFontW, CreateSolidBrush, DT_LEFT, DT_SINGLELINE,
                    DeleteObject, DrawTextW, EndPaint, FONT_CHARSET, FONT_CLIP_PRECISION,
                    FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_BOLD, FillRect, PAINTSTRUCT,
                    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
                },
            },
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
                GetMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE,
                SetWindowDisplayAffinity, ShowWindow, TranslateMessage, WDA_EXCLUDEFROMCAPTURE,
                WINDOW_EX_STYLE, WM_APP, WM_DESTROY, WM_PAINT, WNDCLASSW, WS_POPUP,
            },
        },
        core::{HSTRING, PCWSTR, w},
    };

    const WM_STOP_E2E_WIN: u32 = WM_APP + 91;

    unsafe extern "system" fn e2e_gdi_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let mut rc = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut rc) };
                let bg = unsafe { CreateSolidBrush(COLORREF(0x00FF_FFFF)) };
                let _ = unsafe { FillRect(hdc, &rc, bg) };
                let _ = unsafe { DeleteObject(bg.into()) };

                let font = unsafe {
                    CreateFontW(
                        -36,
                        0,
                        0,
                        0,
                        FW_BOLD.0 as i32,
                        0,
                        0,
                        0,
                        FONT_CHARSET(0),
                        FONT_OUTPUT_PRECISION(0),
                        FONT_CLIP_PRECISION(0),
                        FONT_QUALITY(0),
                        0,
                        w!("Segoe UI"),
                    )
                };
                let old_font = unsafe { SelectObject(hdc, font.into()) };
                unsafe {
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(0x0010_1010));
                }
                for (y, line) in [(32, "SYNTHETIC E2E TEXT"), (108, "STATUS READY 99")] {
                    let mut draw_rc = RECT {
                        left: 24,
                        top: y,
                        right: rc.right - 20,
                        bottom: y + 60,
                    };
                    let mut wide: Vec<u16> = line.encode_utf16().collect();
                    unsafe {
                        let _ = DrawTextW(hdc, &mut wide, &mut draw_rc, DT_LEFT | DT_SINGLELINE);
                    }
                }
                unsafe {
                    let _ = SelectObject(hdc, old_font);
                    let _ = DeleteObject(font.into());
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_STOP_E2E_WIN => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    struct CloakedGdiWindow {
        hwnd_raw: usize,
        join: Option<thread::JoinHandle<()>>,
    }

    impl CloakedGdiWindow {
        fn spawn(title: &str) -> Self {
            let title_owned = title.to_string();
            let (tx, rx) = mpsc::channel::<usize>();
            let join = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!(
                    "ScreenzCliE2eGdi_{}_{}",
                    std::process::id(),
                    title_owned.len()
                ));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(e2e_gdi_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };
                let hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        &HSTRING::from(title_owned),
                        WS_POPUP,
                        100,
                        100,
                        480,
                        220,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                let cloak: u32 = 1;
                unsafe {
                    DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_CLOAK,
                        (&raw const cloak).cast(),
                        size_of::<u32>() as u32,
                    )
                    .unwrap();
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                let _ = tx.send(hwnd.0 as usize);

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });
            let hwnd_raw = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            Self {
                hwnd_raw,
                join: Some(join),
            }
        }

        fn hwnd(&self) -> HWND {
            HWND(self.hwnd_raw as *mut core::ffi::c_void)
        }
    }

    impl Drop for CloakedGdiWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd()), WM_STOP_E2E_WIN, WPARAM(0), LPARAM(0));
            }
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    fn count_files_in(dir: &std::path::Path) -> usize {
        if !dir.exists() {
            return 0;
        }
        fs::read_dir(dir).map(|rd| rd.count()).unwrap_or(0)
    }

    #[test]
    fn cli_and_mcp_text_extraction_default_invariance_text_only_and_protected_refusal() {
        let tmp = TempDir::new();
        let local_app_data = tmp.0.join("local");
        let roaming_app_data = tmp.0.join("roaming");
        fs::create_dir_all(&local_app_data).unwrap();
        fs::create_dir_all(&roaming_app_data).unwrap();
        let agent_dir = local_app_data.join(IDENTITY_NAME).join("agent");
        let history_dir = local_app_data.join(IDENTITY_NAME).join("history");

        let win = CloakedGdiWindow::spawn("Cloaked E2E Window");
        let hwnd_str = format!("0x{:x}", win.hwnd_raw);

        // 1. CLI --text-only (plain & --json) writes ZERO files to Agent Store or History.
        let plain_out = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
            .args(["capture", "--hwnd", &hwnd_str, "--text-only"])
            .env("LOCALAPPDATA", &local_app_data)
            .env("APPDATA", &roaming_app_data)
            .output()
            .expect("cli --text-only");
        assert!(
            plain_out.status.success(),
            "cli --text-only failed: {}",
            String::from_utf8_lossy(&plain_out.stderr)
        );
        let plain_text = String::from_utf8_lossy(&plain_out.stdout);
        assert!(plain_text.starts_with("<<<UNTRUSTED_WINDOW_TEXT "));
        assert!(
            plain_text
                .trim_end()
                .ends_with("<<<END_UNTRUSTED_WINDOW_TEXT>>>")
        );
        assert_eq!(
            count_files_in(&agent_dir),
            0,
            "--text-only must write zero agent files"
        );
        assert!(!history_dir.exists());

        let json_to_out = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
            .args(["capture", "--hwnd", &hwnd_str, "--text-only", "--json"])
            .env("LOCALAPPDATA", &local_app_data)
            .env("APPDATA", &roaming_app_data)
            .output()
            .expect("cli --text-only --json");
        assert!(
            json_to_out.status.success(),
            "cli --text-only --json failed: {}",
            String::from_utf8_lossy(&json_to_out.stderr)
        );
        let to_val = json::parse(String::from_utf8_lossy(&json_to_out.stdout).trim()).unwrap();
        let to_obj = to_val.as_object().unwrap();
        assert_eq!(to_obj["id"], screenz_mcp::Value::Null);
        assert_eq!(to_obj["path"], screenz_mcp::Value::Null);
        assert_eq!(to_obj["expires"], screenz_mcp::Value::Null);
        let to_meta = to_obj["text_meta"].as_object().unwrap();
        assert_eq!(to_meta["coords"].as_str(), Some("permille"));
        assert_eq!(to_meta["untrusted_data"].as_bool(), Some(true));
        assert_eq!(to_meta["fallback_reason"].as_str(), Some("uia_stub_tree"));
        let to_text = to_obj["text"].as_str().unwrap();
        assert!(to_text.starts_with("<<<UNTRUSTED_WINDOW_TEXT "));
        assert!(to_text.ends_with("<<<END_UNTRUSTED_WINDOW_TEXT>>>"));
        let require_ocr = std::env::var("SCREENZ_REQUIRE_OCR").as_deref() == Ok("1");
        if require_ocr || to_meta["source"].as_str() == Some("ocr") {
            assert_eq!(to_meta["source"].as_str(), Some("ocr"));
            assert!(
                to_text.to_uppercase().contains("SYNTHETIC"),
                "OCR fallback missed GDI text:\n{to_text}"
            );
        }
        assert_eq!(
            count_files_in(&agent_dir),
            0,
            "--text-only --json must write zero agent files"
        );

        // 2. CLI default capture WITHOUT --text is byte-identical in schema (no text/text_meta).
        let def_out = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
            .args(["capture", "--hwnd", &hwnd_str, "--json"])
            .env("LOCALAPPDATA", &local_app_data)
            .env("APPDATA", &roaming_app_data)
            .output()
            .expect("cli default capture");
        assert!(def_out.status.success());
        let def_raw = String::from_utf8_lossy(&def_out.stdout);
        let def_val = json::parse(def_raw.trim()).unwrap();
        let def_obj = def_val.as_object().unwrap();
        assert!(!def_obj.contains_key("text"));
        assert!(!def_obj.contains_key("text_meta"));
        let keys: Vec<&str> = def_obj.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "expires", "height", "id", "origin", "path", "scale", "source", "time", "width"
            ]
        );

        // 3. CLI hybrid --text --json saves PNG (no .txt/.ocr files) and returns text_meta + text.
        let hyb_out = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
            .args([
                "capture",
                "--hwnd",
                &hwnd_str,
                "--max-dim",
                "320",
                "--text",
                "--json",
            ])
            .env("LOCALAPPDATA", &local_app_data)
            .env("APPDATA", &roaming_app_data)
            .output()
            .expect("cli hybrid capture");
        assert!(
            hyb_out.status.success(),
            "cli hybrid failed: {}",
            String::from_utf8_lossy(&hyb_out.stderr)
        );
        let hyb_val = json::parse(String::from_utf8_lossy(&hyb_out.stdout).trim()).unwrap();
        let hyb_obj = hyb_val.as_object().unwrap();
        assert!(hyb_obj["id"].as_str().is_some());
        assert!(hyb_obj["source_id"].as_str().is_some());
        assert!(hyb_obj["text_meta"].as_object().is_some());
        assert!(hyb_obj["text"].as_str().unwrap().contains("size=\"320x"));
        for entry in fs::read_dir(&agent_dir).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().to_lowercase();
            assert!(
                !name.ends_with(".txt") && !name.ends_with(".ocr"),
                "no plaintext/ocr file may be written to Agent Store: {name}"
            );
        }

        // 4. MCP stdio end-to-end: default invariance, text+image, text-only (0 files), errors.
        let mcp_local = tmp.0.join("mcp_local");
        let mcp_agent = mcp_local.join(IDENTITY_NAME).join("agent");
        fs::create_dir_all(&mcp_local).unwrap();
        let cfg_dir = roaming_app_data.join(IDENTITY_NAME);
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(cfg_dir.join("config.txt"), "mcp_enabled=on\n").unwrap();

        let mut child = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
            .arg("mcp")
            .env("LOCALAPPDATA", &mcp_local)
            .env("APPDATA", &roaming_app_data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mcp");
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());

        let init = round_trip(
            &mut stdin,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{}}}"#,
        );
        let instr = init.as_object().unwrap()["result"].as_object().unwrap()["instructions"]
            .as_str()
            .unwrap()
            .to_lowercase();
        assert!(instr.contains("untrusted") && instr.contains("offscreen"));

        // 4a. MCP include_image: false, text: "auto" -> 2 Text blocks, ZERO files in agent/.
        let req_text_only = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"screenz_capture","arguments":{{"hwnd":"{hwnd_str}","text":"auto","include_image":false}}}}}}"#
        );
        let rep_to = round_trip(&mut stdin, &mut reader, &req_text_only);
        let res_to = rep_to.as_object().unwrap()["result"].as_object().unwrap();
        assert_eq!(
            res_to["isError"].as_bool(),
            Some(false),
            "mcp text-only failed: {rep_to:?}"
        );
        let blocks_to = res_to["content"].as_array().unwrap();
        assert_eq!(
            blocks_to.len(),
            2,
            "text-only MCP must return [Text(meta), Text(envelope)]"
        );
        let meta_to =
            json::parse(blocks_to[0].as_object().unwrap()["text"].as_str().unwrap()).unwrap();
        let meta_to_obj = meta_to.as_object().unwrap();
        assert_eq!(meta_to_obj["id"], screenz_mcp::Value::Null);
        assert_eq!(meta_to_obj["path"], screenz_mcp::Value::Null);
        assert!(meta_to_obj["text_meta"].as_object().is_some());
        assert!(
            !meta_to_obj.contains_key("text"),
            "MCP JSON must not duplicate fenced text"
        );
        let env_to = blocks_to[1].as_object().unwrap()["text"].as_str().unwrap();
        assert!(env_to.starts_with("<<<UNTRUSTED_WINDOW_TEXT "));
        assert!(env_to.ends_with("<<<END_UNTRUSTED_WINDOW_TEXT>>>"));
        assert_eq!(
            count_files_in(&mcp_agent),
            0,
            "MCP include_image=false must write zero files"
        );

        // 4b. MCP default call without text/include_image -> byte-identical 2 blocks [Text(meta), Image].
        let req_def = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"screenz_capture","arguments":{{"hwnd":"{hwnd_str}"}}}}}}"#
        );
        let rep_def = round_trip(&mut stdin, &mut reader, &req_def);
        let res_def = rep_def.as_object().unwrap()["result"].as_object().unwrap();
        assert_eq!(res_def["isError"].as_bool(), Some(false));
        let blocks_def = res_def["content"].as_array().unwrap();
        assert_eq!(blocks_def.len(), 2);
        let meta_def =
            json::parse(blocks_def[0].as_object().unwrap()["text"].as_str().unwrap()).unwrap();
        assert!(!meta_def.as_object().unwrap().contains_key("text_meta"));
        assert!(!meta_def.as_object().unwrap().contains_key("text"));
        assert_eq!(
            blocks_def[1].as_object().unwrap()["type"].as_str(),
            Some("image")
        );

        // 4c. MCP hybrid text: "ocr", include_image: true -> 3 blocks [Text(meta), Text(env), Image].
        let req_hyb = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"screenz_capture","arguments":{{"hwnd":"{hwnd_str}","text":"ocr","include_image":true}}}}}}"#
        );
        let rep_hyb = round_trip(&mut stdin, &mut reader, &req_hyb);
        let res_hyb = rep_hyb.as_object().unwrap()["result"].as_object().unwrap();
        assert_eq!(res_hyb["isError"].as_bool(), Some(false));
        let blocks_hyb = res_hyb["content"].as_array().unwrap();
        assert_eq!(blocks_hyb.len(), 3);
        let meta_hyb =
            json::parse(blocks_hyb[0].as_object().unwrap()["text"].as_str().unwrap()).unwrap();
        assert!(
            meta_hyb.as_object().unwrap()["text_meta"]
                .as_object()
                .is_some()
        );
        assert!(
            blocks_hyb[1].as_object().unwrap()["text"]
                .as_str()
                .unwrap()
                .starts_with("<<<UNTRUSTED_WINDOW_TEXT ")
        );
        assert_eq!(
            blocks_hyb[2].as_object().unwrap()["type"].as_str(),
            Some("image")
        );

        // 4d. MCP argument validation errors.
        let bad1 = round_trip(
            &mut stdin,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"screenz_capture","arguments":{"monitor":1,"text":"uia"}}}"#,
        );
        assert_eq!(
            bad1.as_object().unwrap()["result"].as_object().unwrap()["isError"].as_bool(),
            Some(true)
        );
        let bad_region_uia = round_trip(
            &mut stdin,
            &mut reader,
            r#"{"jsonrpc":"2.0","id":50,"method":"tools/call","params":{"name":"screenz_capture","arguments":{"region":{"x":0,"y":0,"width":100,"height":100},"text":"uia"}}}"#,
        );
        assert_eq!(
            bad_region_uia.as_object().unwrap()["result"]
                .as_object()
                .unwrap()["isError"]
                .as_bool(),
            Some(true)
        );
        let bad2 = round_trip(
            &mut stdin,
            &mut reader,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"screenz_capture","arguments":{{"hwnd":"{hwnd_str}","include_image":false}}}}}}"#
            ),
        );
        assert_eq!(
            bad2.as_object().unwrap()["result"].as_object().unwrap()["isError"].as_bool(),
            Some(true)
        );

        // 5. Protected window (WDA_EXCLUDEFROMCAPTURE) fails closed in both CLI (exit 1) and MCP (isError: true).
        unsafe {
            SetWindowDisplayAffinity(win.hwnd(), WDA_EXCLUDEFROMCAPTURE).unwrap();
        }
        let prot_cli = Command::new(env!("CARGO_BIN_EXE_screenz-cli"))
            .args(["capture", "--hwnd", &hwnd_str, "--text-only"])
            .env("LOCALAPPDATA", &local_app_data)
            .env("APPDATA", &roaming_app_data)
            .output()
            .expect("cli protected");
        assert_eq!(prot_cli.status.code(), Some(1));
        assert!(prot_cli.stdout.is_empty());

        let prot_mcp = round_trip(
            &mut stdin,
            &mut reader,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"screenz_capture","arguments":{{"hwnd":"{hwnd_str}","text":"auto","include_image":false}}}}}}"#
            ),
        );
        assert_eq!(
            prot_mcp.as_object().unwrap()["result"].as_object().unwrap()["isError"].as_bool(),
            Some(true)
        );

        // 6. MCP off-switch fails closed for text-only capture too.
        fs::write(cfg_dir.join("config.txt"), "mcp_enabled=off\n").unwrap();
        let off_mcp = round_trip(
            &mut stdin,
            &mut reader,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"screenz_capture","arguments":{{"hwnd":"{hwnd_str}","text":"auto","include_image":false}}}}}}"#
            ),
        );
        assert_eq!(
            off_mcp.as_object().unwrap()["result"].as_object().unwrap()["isError"].as_bool(),
            Some(true)
        );

        drop(stdin);
        let status = child.wait().expect("wait mcp");
        assert!(status.success());
    }
}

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

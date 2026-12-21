use super::*;
use crate::clipboard::{FakeGuardedClipboard, GuardedTextClipboard, ShareCopyOutcome};
use crate::share::{
    crypto::{SecretString, dpapi_protect, dpapi_unprotect, hex_lower, random_id, sha256},
    html::{SCREENZ_DOWNLOAD_URL, ViewerHtml, render_viewer_html},
    s3::{
        Credentials, MAX_UPLOAD_BYTES, ParsedUrl, delete_shared, test_connection, upload_capture,
    },
    sigv4::{SignInput, sign},
    worker::{clear_creds_at, handle_request_json, has_creds_at, load_creds_at, save_creds_at},
};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

#[test]
fn sigv4_matches_official_aws_test_vectors() -> Result<()> {
    // AWS SigV4 Test Suite: get-vanilla
    let empty_hash = hex_lower(&sha256(b"")?);
    assert_eq!(
        empty_hash,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let out = sign(&SignInput {
        method: "GET",
        path: "/",
        query: "",
        headers: &[
            ("Host".into(), "example.amazonaws.com".into()),
            ("X-Amz-Date".into(), "20150830T123600Z".into()),
        ],
        payload_sha256: &empty_hash,
        access_key: "AKIDEXAMPLE",
        secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        region: "us-east-1",
        service: "service",
        amz_date: "20150830T123600Z",
        date_stamp: "20150830",
    })?;
    assert_eq!(
        out.signature,
        "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );
    assert_eq!(
        out.authorization,
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, SignedHeaders=host;x-amz-date, Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );

    // AWS SigV4 Test Suite: get-vanilla-query-order-key-case
    let out_q = sign(&SignInput {
        method: "GET",
        path: "/",
        query: "Param2=value2&Param1=value1",
        headers: &[
            ("Host".into(), "example.amazonaws.com".into()),
            ("X-Amz-Date".into(), "20150830T123600Z".into()),
        ],
        payload_sha256: &empty_hash,
        access_key: "AKIDEXAMPLE",
        secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        region: "us-east-1",
        service: "service",
        amz_date: "20150830T123600Z",
        date_stamp: "20150830",
    })?;
    assert_eq!(
        out_q.signature,
        "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500"
    );

    // AWS S3 Docs Example 1: GET /test.txt
    let s3_get = sign(&SignInput {
        method: "GET",
        path: "/test.txt",
        query: "",
        headers: &[
            ("Host".into(), "examplebucket.s3.amazonaws.com".into()),
            ("Range".into(), "bytes=0-9".into()),
            ("x-amz-content-sha256".into(), empty_hash.clone()),
            ("x-amz-date".into(), "20130524T000000Z".into()),
        ],
        payload_sha256: &empty_hash,
        access_key: "AKIAIOSFODNN7EXAMPLE",
        secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        region: "us-east-1",
        service: "s3",
        amz_date: "20130524T000000Z",
        date_stamp: "20130524",
    })?;
    assert_eq!(
        s3_get.signature,
        "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
    );

    // AWS S3 Docs Example 2: PUT /test$file.text
    let put_hash = hex_lower(&sha256(b"Welcome to Amazon S3.")?);
    assert_eq!(
        put_hash,
        "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072"
    );
    let s3_put = sign(&SignInput {
        method: "PUT",
        path: "/test$file.text",
        query: "",
        headers: &[
            ("Host".into(), "examplebucket.s3.amazonaws.com".into()),
            ("Date".into(), "Fri, 24 May 2013 00:00:00 GMT".into()),
            ("x-amz-content-sha256".into(), put_hash.clone()),
            ("x-amz-date".into(), "20130524T000000Z".into()),
            ("x-amz-storage-class".into(), "REDUCED_REDUNDANCY".into()),
        ],
        payload_sha256: &put_hash,
        access_key: "AKIAIOSFODNN7EXAMPLE",
        secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
        region: "us-east-1",
        service: "s3",
        amz_date: "20130524T000000Z",
        date_stamp: "20130524",
    })?;
    assert_eq!(
        s3_put.signature,
        "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
    );

    // Header whitespace trimming preserves quoted internal spaces and collapses unquoted runs.
    let (canon_h, signed_h) = sigv4::canonical_headers(&[
        ("My-Header2".into(), "  \"a   b   c\"  ".into()),
        ("My-Header1".into(), "  value1   value2  ".into()),
    ]);
    assert_eq!(signed_h, "my-header1;my-header2");
    assert_eq!(
        canon_h,
        "my-header1:value1 value2\nmy-header2:\"a   b   c\"\n"
    );
    Ok(())
}

#[test]
fn random_ids_are_128_bit_url_safe_and_unique() -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..64 {
        let id = random_id()?;
        assert_eq!(id.len(), 22);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert!(seen.insert(id));
    }
    Ok(())
}

#[test]
fn dpapi_round_trip_and_creds_file_never_store_plaintext() -> Result<()> {
    let secret = b"super-secret-r2-key-value-123456";
    let protected = dpapi_protect(secret)?;
    assert_ne!(protected.as_slice(), secret);
    assert!(
        !protected.windows(secret.len()).any(|w| w == secret),
        "DPAPI ciphertext must not contain plaintext"
    );
    let decrypted = dpapi_unprotect(&protected)?;
    assert_eq!(decrypted.as_slice(), secret);

    let mut tampered = protected.clone();
    tampered[0] ^= 0xff;
    assert!(dpapi_unprotect(&tampered).is_err());

    let tmp = crate::history::files::Temp::new();
    let creds_file = tmp.0.join("share-creds.dpapi");
    let creds = Credentials {
        access_key_id: "AKIA1234567890TEST".into(),
        secret_access_key: SecretString::new("very-secret-access-key-xyz".into()),
    };
    save_creds_at(&creds_file, &creds)?;
    let raw_on_disk = std::fs::read(&creds_file)?;
    assert!(
        !String::from_utf8_lossy(&raw_on_disk).contains("very-secret-access-key-xyz"),
        "credentials file on disk must be DPAPI-encrypted"
    );
    assert_eq!(has_creds_at(&creds_file).as_deref(), Some("AKIA…TEST"));
    let loaded = load_creds_at(&creds_file)?;
    assert_eq!(loaded.access_key_id, creds.access_key_id);
    assert_eq!(
        loaded.secret_access_key.as_str(),
        "very-secret-access-key-xyz"
    );
    assert_eq!(format!("{:?}", loaded.secret_access_key), "[REDACTED]");

    clear_creds_at(&creds_file)?;
    assert!(!creds_file.exists());
    assert!(has_creds_at(&creds_file).is_none());
    Ok(())
}

#[test]
fn viewer_html_escapes_enforces_no_referrer_and_toggles_footer_without_share_id() {
    let share_id = "AbCdEfGhIjKlMnOpQrStUv";
    let with_footer = render_viewer_html(&ViewerHtml {
        image_filename: &format!("{share_id}\"><script>alert(1)</script>.png"),
        og_image_url: &format!("https://img.example.com/{share_id}&x=<bad>.png"),
        width: 1440,
        height: 4200,
        show_footer: true,
    });
    assert!(with_footer.contains(r#"<meta name="referrer" content="no-referrer">"#));
    assert!(with_footer.contains("og:image"));
    assert!(with_footer.contains("Copy image"));
    assert!(with_footer.contains("Download"));
    assert!(!with_footer.contains("<script>alert(1)</script>"));
    assert!(with_footer.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(with_footer.contains("&amp;x=&lt;bad&gt;.png"));
    assert!(with_footer.contains("Shared with Screenz"));
    assert!(with_footer.contains(SCREENZ_DOWNLOAD_URL));

    // Verify the Screenz download link contains NO share ID.
    let footer_start = with_footer.find("<footer>").expect("footer present");
    let footer_slice = &with_footer[footer_start..];
    assert!(
        !footer_slice.contains(share_id),
        "Screenz download footer must never include the share ID"
    );

    let without_footer = render_viewer_html(&ViewerHtml {
        image_filename: &format!("{share_id}.png"),
        og_image_url: &format!("https://img.example.com/{share_id}.png"),
        width: 800,
        height: 600,
        show_footer: false,
    });
    assert!(!without_footer.contains("<footer>"));
    assert!(!without_footer.contains("Shared with Screenz"));
    assert!(without_footer.contains(r#"<meta name="referrer" content="no-referrer">"#));

    // Verify viewer HTML UX polish: inline data favicon, 130px footer headroom,
    // flex-start alignment on 1:1 zoom, and tall-capture initial fit class.
    assert!(without_footer.contains(r#"<link rel="icon" href="data:,">"#));
    assert!(without_footer.contains("max-height:calc(100vh - 130px)"));
    assert!(
        without_footer.contains("main.actual{justify-content:flex-start;align-items:flex-start;}")
    );
    assert!(without_footer.contains(
        "main.fit.tall img{max-height:none;max-width:min(100%,1100px);width:auto;height:auto;}"
    ));

    let tall = render_viewer_html(&ViewerHtml {
        image_filename: "tall.png",
        og_image_url: "https://img.example.com/tall.png",
        width: 1200,
        height: 6000,
        show_footer: true,
    });
    assert!(tall.contains(r#"<main id="stage" class="fit tall">"#));

    let normal = render_viewer_html(&ViewerHtml {
        image_filename: "normal.png",
        og_image_url: "https://img.example.com/normal.png",
        width: 1440,
        height: 900,
        show_footer: true,
    });
    assert!(normal.contains(r#"<main id="stage" class="fit">"#));

    // Edge cases: zero-width and u32::MAX width never panic or overflow.
    let zero_both = render_viewer_html(&ViewerHtml {
        image_filename: "zero.png",
        og_image_url: "https://img.example.com/zero.png",
        width: 0,
        height: 0,
        show_footer: false,
    });
    assert!(zero_both.contains(r#"<main id="stage" class="fit">"#));

    let zero_w = render_viewer_html(&ViewerHtml {
        image_filename: "zerow.png",
        og_image_url: "https://img.example.com/zerow.png",
        width: 0,
        height: 100,
        show_footer: false,
    });
    assert!(zero_w.contains(r#"<main id="stage" class="fit tall">"#));

    let max_w = render_viewer_html(&ViewerHtml {
        image_filename: "maxw.png",
        og_image_url: "https://img.example.com/maxw.png",
        width: u32::MAX,
        height: 100,
        show_footer: false,
    });
    assert!(max_w.contains(r#"<main id="stage" class="fit">"#));
}

#[test]
fn config_share_defaults_off_and_round_trips_without_secrets() {
    let def = crate::config::Config::default();
    assert!(!def.share.enabled);
    assert!(!def.share.capture_and_share);
    assert!(!def.share.is_confirmed());
    assert!(!def.share.is_auto_share_confirmed());
    assert!(def.share.viewer_html);
    assert!(def.share.footer);
    assert!(def.share.path_style);
    assert_eq!(def.share.region, "auto");

    let mut cfg = def.clone();
    cfg.share.enabled = true;
    cfg.share.endpoint = "https://abc.r2.cloudflarestorage.com".into();
    cfg.share.region = "auto".into();
    cfg.share.bucket = "my-shots".into();
    cfg.share.prefix = "captures/".into();
    cfg.share.public_url = "https://shots.example.com".into();
    cfg.share.viewer_html = true;
    cfg.share.footer = false;
    cfg.share.capture_and_share = true;
    cfg.share.capture_share_key = "Ctrl+Shift+U".into();
    cfg.share.mark_confirmed();
    cfg.share.mark_auto_share_confirmed();

    let tmp = crate::history::files::Temp::new();
    let file = tmp.0.join("config.txt");
    cfg.persist(&file, &def, false).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("secret_access_key"));
    assert!(!text.contains("access_key_id"));
    let reloaded = crate::config::Config::parse(&text);
    assert_eq!(reloaded.share, cfg.share);
    assert!(reloaded.share.is_confirmed());
    assert!(reloaded.share.is_auto_share_confirmed());

    // Non-loopback HTTP endpoint must be rejected even in test builds.
    assert!(ParsedUrl::parse("http://example.com", "Endpoint URL").is_err());
    assert!(ParsedUrl::parse("https://abc.r2.cloudflarestorage.com", "Endpoint URL").is_ok());

    // First-use confirmation text discloses destination and HTML viewer page.
    let prompt = first_use_confirmation_text(&cfg.share);
    assert!(prompt.contains("https://abc.r2.cloudflarestorage.com"));
    assert!(prompt.contains("my-shots"));
    assert!(prompt.contains("static HTML viewer page"));
}

#[derive(Default)]
struct MockS3State {
    objects: HashMap<String, (String, Vec<u8>)>,
    last_auth: Option<String>,
    last_sha256: Option<String>,
    public_list_enabled: bool,
    fail_put: bool,
    put_count: usize,
    delete_count: usize,
}

struct MockS3Server {
    endpoint: String,
    state: Arc<Mutex<MockS3State>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl MockS3Server {
    fn start(public_list_enabled: bool) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let state = Arc::new(Mutex::new(MockS3State {
            public_list_enabled,
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let st = state.clone();
        let st_stop = stop.clone();
        let handle = thread::spawn(move || {
            while !st_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = handle_mock_conn(&mut stream, &st);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            endpoint: format!("http://127.0.0.1:{}", addr.port()),
            state,
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for MockS3Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_mock_conn(
    stream: &mut std::net::TcpStream,
    state: &Arc<Mutex<MockS3State>>,
) -> Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = parts[0];
    let target = parts[1];
    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };

    let (status, ct, resp_body): (&str, String, Vec<u8>) = match method {
        "PUT" => {
            let auth = headers.get("authorization").cloned().unwrap_or_default();
            let sha = headers
                .get("x-amz-content-sha256")
                .cloned()
                .unwrap_or_default();
            let actual_sha = hex_lower(&sha256(&body)?);
            let ct = headers
                .get("content-type")
                .cloned()
                .unwrap_or_else(|| "application/octet-stream".into());
            if !auth.starts_with("AWS4-HMAC-SHA256 Credential=") || sha != actual_sha {
                ("403 Forbidden", "text/plain".into(), b"bad sigv4".to_vec())
            } else {
                let mut s = state.lock().unwrap();
                s.last_auth = Some(auth);
                s.last_sha256 = Some(sha);
                s.put_count += 1;
                if s.fail_put {
                    (
                        "500 Internal Server Error",
                        "text/plain".into(),
                        b"simulated put error".to_vec(),
                    )
                } else {
                    s.objects.insert(path.to_owned(), (ct, body));
                    ("200 OK", "text/plain".into(), Vec::new())
                }
            }
        }
        "DELETE" => {
            let auth = headers.get("authorization").cloned().unwrap_or_default();
            if !auth.starts_with("AWS4-HMAC-SHA256 Credential=") {
                ("403 Forbidden", "text/plain".into(), b"bad sigv4".to_vec())
            } else {
                let mut s = state.lock().unwrap();
                s.delete_count += 1;
                s.objects.remove(path);
                ("204 No Content", "text/plain".into(), Vec::new())
            }
        }
        "GET" if query.contains("list-type=2") => {
            let s = state.lock().unwrap();
            if s.public_list_enabled {
                (
                    "200 OK",
                    "application/xml".into(),
                    b"<ListBucketResult><Name>shots</Name></ListBucketResult>".to_vec(),
                )
            } else {
                (
                    "403 Forbidden",
                    "application/xml".into(),
                    b"<Error><Code>AccessDenied</Code></Error>".to_vec(),
                )
            }
        }
        "GET" => {
            let s = state.lock().unwrap();
            if let Some((ct, data)) = s.objects.get(path) {
                ("200 OK", ct.clone(), data.clone())
            } else {
                ("404 Not Found", "text/plain".into(), b"missing".to_vec())
            }
        }
        _ => ("405 Method Not Allowed", "text/plain".into(), Vec::new()),
    };

    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(&resp_body)?;
    stream.flush()?;
    Ok(())
}

#[test]
fn loopback_mock_s3_upload_html_cap_preflight_delete_and_clipboard_guard() -> Result<()> {
    let server = MockS3Server::start(false)?;
    let creds = Credentials {
        access_key_id: "AKIA1234567890LOOP".into(),
        secret_access_key: SecretString::new("loopback-secret-key-0123456789".into()),
    };
    let mut cfg = ShareConfig {
        enabled: true,
        endpoint: server.endpoint.clone(),
        region: "auto".into(),
        bucket: "shots".into(),
        prefix: "snaps/".into(),
        path_style: true,
        public_url: format!("{}/shots", server.endpoint),
        viewer_html: true,
        footer: true,
        capture_and_share: false,
        capture_share_key: String::new(),
        confirmed_endpoint: server.endpoint.clone(),
        confirmed_bucket: "shots".into(),
        auto_share_confirmed_endpoint: String::new(),
        auto_share_confirmed_bucket: String::new(),
    };

    // 1. Pre-flight connection test on private-list bucket (403 on list-type=2):
    // uploads probe, verifies public read, deletes probe, returns no warning.
    let probe = test_connection(&cfg, &creds)?;
    assert!(
        probe.warning.is_none(),
        "unexpected warning: {:?}",
        probe.warning
    );
    assert!(
        server.state.lock().unwrap().objects.is_empty(),
        "probe object must be deleted after pre-flight test"
    );

    // 2. Upload PNG + static viewer HTML and verify SigV4 headers & stored objects.
    let png = b"\x89PNG\r\n\x1a\nfake-png-payload-for-loopback-test";
    let up = upload_capture(&cfg, &creds, png, 1280, 720)?;
    assert_eq!(up.id.len(), 22);
    assert!(up.url.ends_with(&format!("/snaps/{}.html", up.id)));
    assert_eq!(up.image_key, format!("snaps/{}.png", up.id));
    assert_eq!(
        up.html_key.as_deref(),
        Some(format!("snaps/{}.html", up.id).as_str())
    );

    {
        let st = server.state.lock().unwrap();
        assert!(
            st.last_auth
                .as_deref()
                .unwrap()
                .contains("/auto/s3/aws4_request")
        );
        let (png_ct, png_stored) = st
            .objects
            .get(&format!("/shots/snaps/{}.png", up.id))
            .expect("PNG stored in mock S3");
        assert_eq!(png_ct, "image/png");
        assert_eq!(png_stored.as_slice(), png);
        let (html_ct, html_stored) = st
            .objects
            .get(&format!("/shots/snaps/{}.html", up.id))
            .expect("HTML viewer stored in mock S3");
        assert!(html_ct.starts_with("text/html"));
        let html_text = std::str::from_utf8(html_stored)?;
        assert!(html_text.contains("no-referrer"));
        assert!(html_text.contains(&format!("{}.png", up.id)));
    }

    // 3. Clipboard sequence-number guard:
    // - Copies link as plain text when sequence is unchanged.
    // - Skips overwrite when user copied something newer while upload ran.
    let mut clip = FakeGuardedClipboard {
        seq: 42,
        writes: Vec::new(),
    };
    assert_eq!(
        clip.write_text_if_unchanged(&up.url, 42)?,
        ShareCopyOutcome::Copied
    );
    assert_eq!(clip.writes, vec![up.url.clone()]);
    assert_eq!(clip.sequence_number(), 43);
    // Simulate user copying newer content (seq advances to 44) while upload was running with expected 43.
    clip.seq = 44;
    assert_eq!(
        clip.write_text_if_unchanged("https://stale.example/link", 43)?,
        ShareCopyOutcome::SkippedNewerContent
    );
    assert_eq!(clip.writes.len(), 1);

    // 4. DELETE / Undo removes BOTH PNG and HTML.
    delete_shared(&cfg, &creds, &up.image_key, up.html_key.as_deref())?;
    assert!(
        server.state.lock().unwrap().objects.is_empty(),
        "DELETE/Undo must remove both PNG and HTML objects"
    );

    // 5. 25 MiB cap rejection BEFORE any network PUT.
    let puts_before = server.state.lock().unwrap().put_count;
    let mut oversized = vec![0u8; MAX_UPLOAD_BYTES + 1];
    oversized[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    let cap_err = upload_capture(&cfg, &creds, &oversized, 4000, 4000).unwrap_err();
    assert!(cap_err.to_string().contains("25 MiB"));
    assert_eq!(server.state.lock().unwrap().put_count, puts_before);

    // 6. Worker JSON protocol end-to-end with DPAPI creds file (upload + delete).
    let tmp = crate::history::files::Temp::new();
    let creds_file = tmp.0.join("share-creds.dpapi");
    let png_file = tmp.0.join("capture.png");
    std::fs::write(&png_file, png)?;
    let save_resp = handle_request_json(
        r#"{"op":"save_creds","access_key_id":"AKIA1234567890LOOP","secret_access_key":"loopback-secret-key-0123456789"}"#,
        &creds_file,
    );
    assert!(save_resp.contains(r#""ok":true"#), "save_resp={save_resp}");

    cfg.viewer_html = false;
    let up_req = format!(
        r#"{{"op":"upload","png_path":"{}","width":640,"height":480,"config":{{"endpoint":"{}","region":"auto","bucket":"shots","prefix":"","path_style":true,"public_url":"","viewer_html":false,"footer":true}}}}"#,
        png_file.to_string_lossy().replace('\\', "\\\\"),
        server.endpoint
    );
    let up_resp = handle_request_json(&up_req, &creds_file);
    let up_map = json::parse_object(&up_resp)?;
    assert_eq!(
        json::get_bool(&up_map, "ok"),
        Some(true),
        "up_resp={up_resp}"
    );
    let img_key = json::get_str(&up_map, "image_key").unwrap().to_owned();
    assert!(img_key.ends_with(".png"));
    assert!(json::get_str(&up_map, "html_key").is_none());

    let del_req = format!(
        r#"{{"op":"delete","image_key":"{img_key}","config":{{"endpoint":"{}","region":"auto","bucket":"shots","prefix":"","path_style":true,"public_url":"","viewer_html":false,"footer":true}}}}"#,
        server.endpoint
    );
    let del_resp = handle_request_json(&del_req, &creds_file);
    assert!(del_resp.contains(r#""ok":true"#), "del_resp={del_resp}");
    assert!(server.state.lock().unwrap().objects.is_empty());

    // 7. Public directory listing warning detection (GET ?list-type=2 returns 200 ListBucketResult).
    let public_server = MockS3Server::start(true)?;
    let pub_cfg = ShareConfig {
        enabled: true,
        endpoint: public_server.endpoint.clone(),
        region: "auto".into(),
        bucket: "shots".into(),
        prefix: String::new(),
        path_style: true,
        public_url: String::new(),
        viewer_html: true,
        footer: true,
        capture_and_share: false,
        capture_share_key: String::new(),
        confirmed_endpoint: public_server.endpoint.clone(),
        confirmed_bucket: "shots".into(),
        auto_share_confirmed_endpoint: String::new(),
        auto_share_confirmed_bucket: String::new(),
    };
    let pub_probe = test_connection(&pub_cfg, &creds)?;
    let warning = pub_probe
        .warning
        .expect("public ListBucket must produce a clear warning");
    assert!(
        warning.contains("public directory listing"),
        "unexpected warning text: {warning}"
    );
    assert!(
        public_server.state.lock().unwrap().objects.is_empty(),
        "probe object must still be deleted on public-list bucket"
    );

    Ok(())
}

#[test]
fn history_retention_preserves_active_share_handles_and_surfaces_ledger_errors() -> Result<()> {
    use crate::history::{
        Limits,
        files::{Folder, Key, Temp},
    };
    let tmp = Temp::new();
    let hist_dir = tmp.0.join("history");
    let ledger_path = tmp.0.join("share-state.json");
    let folder = Folder::open(&hist_dir)?;

    let k1 = Key {
        ticks: 100_000_000_000_000_001,
        width: 100,
        height: 80,
    };
    let k2 = Key {
        ticks: 100_000_000_000_000_002,
        width: 100,
        height: 80,
    };
    std::fs::write(folder.path(k1, false), b"\x89PNG\r\n\x1a\nold")?;
    std::fs::write(folder.path(k1, true), b"\x89PNG\r\n\x1a\nold-t")?;
    std::fs::write(folder.path(k2, false), b"\x89PNG\r\n\x1a\nnew")?;
    std::fs::write(folder.path(k2, true), b"\x89PNG\r\n\x1a\nnew-t")?;

    let rec = ShareRecord {
        id: "KeepMeHandle1234567890".into(),
        url: "https://shots.example.com/KeepMeHandle1234567890.html".into(),
        image_key: "KeepMeHandle1234567890.png".into(),
        html_key: Some("KeepMeHandle1234567890.html".into()),
        endpoint: "https://abc.r2.cloudflarestorage.com".into(),
        bucket: "shots".into(),
        deleted: false,
    };
    rec.save(&folder, k1)?;

    // Retain only 1 item: k1 is evicted from History, but its active share handle must survive
    // in share-state.json so the link can still be revoked.
    folder.retain_approved_with_ledger(
        Limits {
            items: 1,
            bytes: 1 << 30,
        },
        &Mutex::new(None),
        None,
        None,
        Some(&ledger_path),
        true,
    )?;
    assert!(!folder.path(k1, false).exists());
    assert!(!folder.share_path(k1).exists());
    assert!(folder.path(k2, false).exists());

    let active = active_ledger_at(&ledger_path)?;
    assert_eq!(active, vec![rec.clone()]);

    mark_ledger_deleted_at(&ledger_path, &rec.id, &rec.image_key)?;
    assert!(active_ledger_at(&ledger_path)?.is_empty());

    // Failing to write share-state.json must surface an Err instead of being ignored.
    let bad_ledger_dir = tmp.0.join("not-a-file-dir");
    std::fs::create_dir_all(&bad_ledger_dir)?;
    let persist_res =
        crate::library::actions::persist_share_record(&folder, k2, &rec, Some(&bad_ledger_dir));
    assert!(
        persist_res.is_err(),
        "failed ledger write must be surfaced as an error"
    );

    use windows::Win32::UI::WindowsAndMessaging::{IDCANCEL, IDNO, IDYES};
    assert_eq!(
        delete_shared_choice_from_dialog(IDYES),
        DeleteSharedChoice::DeleteRemoteAndLocal
    );
    assert_eq!(
        delete_shared_choice_from_dialog(IDNO),
        DeleteSharedChoice::KeepRemoteDeleteLocal
    );
    assert_eq!(
        delete_shared_choice_from_dialog(IDCANCEL),
        DeleteSharedChoice::Cancel
    );
    Ok(())
}

#[test]
fn hung_worker_process_is_killed_at_deadline() -> Result<()> {
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::Threading::CREATE_NO_WINDOW;

    let mut cmd = std::process::Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
        .creation_flags(CREATE_NO_WINDOW.0);
    let started = std::time::Instant::now();
    let err = worker::invoke_command_with_timeout(
        cmd,
        r#"{"op":"has_creds"}"#.into(),
        Duration::from_millis(300),
    )
    .unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        err.to_string().contains("timed out"),
        "expected timeout error, got: {err}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "hung worker should be killed promptly at deadline, took {elapsed:?}"
    );
    Ok(())
}

#[test]
fn destination_bound_and_auto_share_confirmations_invalidate_on_change() {
    let mut cfg = ShareConfig {
        enabled: true,
        endpoint: "https://acct1.r2.cloudflarestorage.com".into(),
        bucket: "bucket-a".into(),
        ..ShareConfig::default()
    };
    assert!(!cfg.is_confirmed());
    assert!(!cfg.is_auto_share_confirmed());

    // Matching destination confirms single-shot share only (not auto-share).
    assert!(apply_confirmed_destination(
        &mut cfg,
        "https://acct1.r2.cloudflarestorage.com",
        "bucket-a"
    ));
    assert!(cfg.is_confirmed());
    assert!(!cfg.is_auto_share_confirmed());

    // Auto-share confirmation is separate and clearly states every capture uploads.
    let auto_prompt = auto_share_confirmation_text(&cfg);
    assert!(auto_prompt.contains("EVERY capture"));
    assert!(auto_prompt.contains("bucket-a"));
    cfg.mark_auto_share_confirmed();
    assert!(cfg.is_auto_share_confirmed());

    // Changing bucket or endpoint immediately invalidates BOTH confirmations.
    cfg.bucket = "bucket-b".into();
    assert!(!cfg.is_confirmed());
    assert!(!cfg.is_auto_share_confirmed());

    // Stale History confirmation for old bucket-a must be rejected when Settings moved to bucket-b.
    assert!(!apply_confirmed_destination(
        &mut cfg,
        "https://acct1.r2.cloudflarestorage.com",
        "bucket-a"
    ));
    assert!(!cfg.is_confirmed());
}

#[test]
fn public_url_percent_encodes_segments_and_prefix_rejects_bad_segments() -> Result<()> {
    assert_eq!(s3::normalize_prefix("")?, "");
    assert_eq!(s3::normalize_prefix("/")?, "");
    assert_eq!(s3::normalize_prefix("shots")?, "shots/");
    assert_eq!(
        s3::normalize_prefix("/team shots/2026/")?,
        "team shots/2026/"
    );

    for bad in [
        "a//b", "//", ".", "..", "a/./b", "a/../b", "a\\b", "a?b", "a#b",
    ] {
        assert!(
            s3::normalize_prefix(bad).is_err(),
            "expected normalize_prefix({bad:?}) to fail"
        );
    }

    let cfg = ShareConfig {
        enabled: true,
        endpoint: "https://s3.us-east-1.amazonaws.com".into(),
        region: "us-east-1".into(),
        bucket: "my-bucket".into(),
        prefix: "my folder/100% shots/".into(),
        path_style: true,
        public_url: "https://cdn.example.com/root".into(),
        ..ShareConfig::default()
    };
    let target = s3::S3Target::from_config(&cfg)?;
    let url = target.public_url_for("my folder/100% shots/file #1.png");
    assert_eq!(
        url,
        "https://cdn.example.com/root/my%20folder/100%25%20shots/file%20%231.png"
    );
    Ok(())
}

#[test]
fn r2_missing_public_url_warning_and_public_base_listing_and_put_error_cleanup() -> Result<()> {
    // R2 endpoint without Public base URL must warn clearly.
    let mut r2_cfg = ShareConfig {
        enabled: true,
        endpoint: "https://0123456789abcdef.r2.cloudflarestorage.com".into(),
        region: "auto".into(),
        bucket: "shots".into(),
        public_url: String::new(),
        ..ShareConfig::default()
    };
    assert!(s3::is_r2_api_host(
        "0123456789abcdef.r2.cloudflarestorage.com"
    ));
    assert!(r2_cfg.r2_missing_public_url());
    r2_cfg.public_url = "https://shots.example.com".into();
    assert!(!r2_cfg.r2_missing_public_url());

    // Distinct public base URL returning 200 ListBucketResult must trigger public listing warning
    // even when the S3 API endpoint itself returns 403.
    let api_server = MockS3Server::start(false)?;
    let public_list_server = MockS3Server::start(true)?;
    let creds = Credentials {
        access_key_id: "AKIA1234567890TEST".into(),
        secret_access_key: SecretString::new("secret-key-for-public-base-probe".into()),
    };
    let cfg = ShareConfig {
        enabled: true,
        endpoint: api_server.endpoint.clone(),
        region: "auto".into(),
        bucket: "shots".into(),
        prefix: String::new(),
        path_style: true,
        public_url: public_list_server.endpoint.clone(),
        viewer_html: true,
        footer: true,
        capture_and_share: false,
        capture_share_key: String::new(),
        confirmed_endpoint: api_server.endpoint.clone(),
        confirmed_bucket: "shots".into(),
        auto_share_confirmed_endpoint: String::new(),
        auto_share_confirmed_bucket: String::new(),
    };
    let outcome = test_connection(&cfg, &creds)?;
    let warn = outcome
        .warning
        .expect("public listing on distinct public_url must warn");
    assert!(
        warn.contains("public directory listing"),
        "expected public listing warning, got: {warn}"
    );
    assert!(api_server.state.lock().unwrap().objects.is_empty());

    // PUT error during test_connection must still attempt cleanup DELETE of the probe key.
    api_server.state.lock().unwrap().fail_put = true;
    let deletes_before = api_server.state.lock().unwrap().delete_count;
    assert!(test_connection(&cfg, &creds).is_err());
    assert_eq!(
        api_server.state.lock().unwrap().delete_count,
        deletes_before + 1,
        "test_connection must attempt probe DELETE even when PUT fails"
    );

    // json::zeroize_map clears all entries cleanly.
    let mut m = json::obj();
    m.insert(
        "secret_access_key".into(),
        json::Value::Str("top-secret".into()),
    );
    json::zeroize_map(&mut m);
    assert!(m.is_empty());

    Ok(())
}

#[test]
fn upload_timeout_scales_with_payload_and_send_http_caps_response_body() -> Result<()> {
    // Upload worker timeout scales with payload size and caps at 600 s.
    assert_eq!(
        worker::upload_timeout_for_bytes(0),
        std::time::Duration::from_secs(120)
    );
    assert_eq!(
        worker::upload_timeout_for_bytes(1 << 20),
        std::time::Duration::from_secs(130)
    );
    assert_eq!(
        worker::upload_timeout_for_bytes(25 << 20),
        std::time::Duration::from_secs(370)
    );
    assert_eq!(
        worker::upload_timeout_for_bytes(100 << 20),
        std::time::Duration::from_secs(600)
    );

    // send_http stops reading once MAX_RESPONSE_BYTES (64 KiB) is reached.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let server = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0u8; 2048];
            let _ = stream.read(&mut req_buf);
            let body = vec![b'A'; s3::MAX_RESPONSE_BYTES * 2 + 4096];
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    let target = s3::ParsedUrl::parse(&format!("http://127.0.0.1:{port}"), "Endpoint")?;
    let resp = s3::send_http(&target, "GET", "/oversized", &[], &[], false)?;
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body.len(), s3::MAX_RESPONSE_BYTES);
    assert!(resp.body.iter().all(|&b| b == b'A'));

    let _ = server.join();
    Ok(())
}

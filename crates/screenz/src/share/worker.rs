use super::{
    ShareConfig,
    crypto::{SecretString, dpapi_protect, dpapi_unprotect, zeroize_bytes, zeroize_string},
    json::{self, Value},
    s3::{
        Credentials, MAX_UPLOAD_BYTES, UploadResult, delete_shared, test_connection, upload_capture,
    },
};
use crate::Result;
use std::{
    fs,
    io::{Read, Write},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW},
};

pub const CREDS_FILE: &str = "share-creds.dpapi";
const MAX_CREDS_BYTES: usize = 64 * 1024;
const MAX_IPC_BYTES: usize = 256 * 1024;
#[cfg(not(test))]
const CREDS_TIMEOUT: Duration = Duration::from_secs(15);
const NETWORK_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_UPLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const UPLOAD_TIMEOUT_SECS_PER_MIB: u64 = 10;

pub(crate) fn upload_timeout_for_bytes(size_bytes: u64) -> Duration {
    let mib = size_bytes.div_ceil(1 << 20);
    let extra = mib.saturating_mul(UPLOAD_TIMEOUT_SECS_PER_MIB);
    Duration::from_secs(NETWORK_TIMEOUT.as_secs().saturating_add(extra)).min(MAX_UPLOAD_TIMEOUT)
}

pub fn creds_path() -> Result<PathBuf> {
    Ok(crate::config::path("LOCALAPPDATA", CREDS_FILE)?)
}

fn check_regular_file(path: &Path) -> Result<fs::Metadata> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err("refusing non-regular or reparse-point file".into());
    }
    Ok(meta)
}

pub fn save_creds_at(path: &Path, creds: &Credentials) -> Result<()> {
    creds.validate()?;
    let mut map = json::obj();
    map.insert(
        "access_key_id".into(),
        Value::Str(creds.access_key_id.trim().to_owned()),
    );
    map.insert(
        "secret_access_key".into(),
        Value::Str(creds.secret_access_key.as_str().trim().to_owned()),
    );
    let mut obj = Value::Object(map);
    let mut plaintext = json::stringify(&obj);
    json::zeroize_value(&mut obj);
    let protected = dpapi_protect(plaintext.as_bytes());
    zeroize_string(&mut plaintext);
    let protected = protected?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!("{CREDS_FILE}.{}.tmp", std::process::id()));
    drop(crate::history::files::atomic_write(
        &tmp, path, &protected, true,
    )?);
    Ok(())
}

pub fn load_creds_at(path: &Path) -> Result<Credentials> {
    let meta = check_regular_file(path)?;
    if meta.len() > MAX_CREDS_BYTES as u64 {
        return Err("credentials file exceeds size limit".into());
    }
    let encrypted = fs::read(path)?;
    let mut raw = dpapi_unprotect(&encrypted)?;
    let parsed = std::str::from_utf8(&raw)
        .map_err(|e| -> Box<dyn std::error::Error> { e.into() })
        .and_then(json::parse_object);
    zeroize_bytes(&mut raw);
    let mut map = parsed?;
    let res = (|| -> Result<Credentials> {
        let access_key_id = json::get_str(&map, "access_key_id")
            .ok_or("missing access_key_id")?
            .to_owned();
        let secret_access_key = SecretString::new(
            json::get_str(&map, "secret_access_key")
                .ok_or("missing secret_access_key")?
                .to_owned(),
        );
        let creds = Credentials {
            access_key_id,
            secret_access_key,
        };
        creds.validate()?;
        Ok(creds)
    })();
    json::zeroize_map(&mut map);
    res
}

pub fn clear_creds_at(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                return Err("refusing to remove non-regular credentials file".into());
            }
            fs::remove_file(path)?;
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub fn has_creds_at(path: &Path) -> Option<String> {
    load_creds_at(path).ok().map(|c| c.hint())
}

fn config_to_json(cfg: &ShareConfig) -> Value {
    let mut m = json::obj();
    m.insert("endpoint".into(), Value::Str(cfg.endpoint.clone()));
    m.insert("region".into(), Value::Str(cfg.region.clone()));
    m.insert("bucket".into(), Value::Str(cfg.bucket.clone()));
    m.insert("prefix".into(), Value::Str(cfg.prefix.clone()));
    m.insert("path_style".into(), Value::Bool(cfg.path_style));
    m.insert("public_url".into(), Value::Str(cfg.public_url.clone()));
    m.insert("viewer_html".into(), Value::Bool(cfg.viewer_html));
    m.insert("footer".into(), Value::Bool(cfg.footer));
    Value::Object(m)
}

fn config_from_json(map: &std::collections::BTreeMap<String, Value>) -> Result<ShareConfig> {
    let cfg_obj = map
        .get("config")
        .and_then(Value::as_object)
        .ok_or("missing config object")?;
    Ok(ShareConfig {
        enabled: true,
        endpoint: json::get_str(cfg_obj, "endpoint")
            .unwrap_or_default()
            .to_owned(),
        region: json::get_str(cfg_obj, "region")
            .unwrap_or("auto")
            .to_owned(),
        bucket: json::get_str(cfg_obj, "bucket")
            .unwrap_or_default()
            .to_owned(),
        prefix: json::get_str(cfg_obj, "prefix")
            .unwrap_or_default()
            .to_owned(),
        path_style: json::get_bool(cfg_obj, "path_style").unwrap_or(true),
        public_url: json::get_str(cfg_obj, "public_url")
            .unwrap_or_default()
            .to_owned(),
        viewer_html: json::get_bool(cfg_obj, "viewer_html").unwrap_or(true),
        footer: json::get_bool(cfg_obj, "footer").unwrap_or(true),
        ..ShareConfig::default()
    })
}

fn read_png_capped(path: &Path) -> Result<Vec<u8>> {
    let meta = check_regular_file(path)?;
    if meta.len() > MAX_UPLOAD_BYTES as u64 {
        return Err("Capture exceeds 25 MiB share limit. Use Save as instead.".into());
    }
    let file = fs::File::open(path)?;
    let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_UPLOAD_BYTES));
    file.take(MAX_UPLOAD_BYTES as u64 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > MAX_UPLOAD_BYTES {
        return Err("Capture exceeds 25 MiB share limit. Use Save as instead.".into());
    }
    Ok(buf)
}

fn ok_response(mut map: std::collections::BTreeMap<String, Value>) -> String {
    map.insert("ok".into(), Value::Bool(true));
    json::stringify(&Value::Object(map))
}

fn err_response(msg: impl std::fmt::Display) -> String {
    let mut map = json::obj();
    map.insert("ok".into(), Value::Bool(false));
    map.insert("error".into(), Value::Str(msg.to_string()));
    json::stringify(&Value::Object(map))
}

pub fn handle_request_json(input: &str, creds_file: &Path) -> String {
    let mut map = match json::parse_object(input) {
        Ok(m) => m,
        Err(e) => return err_response(e),
    };
    let response = handle_request_map(&map, creds_file);
    json::zeroize_map(&mut map);
    response
}

fn handle_request_map(
    map: &std::collections::BTreeMap<String, Value>,
    creds_file: &Path,
) -> String {
    let op = match json::get_str(map, "op") {
        Some(op) => op,
        None => return err_response("missing op"),
    };
    match op {
        "has_creds" => {
            let mut out = json::obj();
            match has_creds_at(creds_file) {
                Some(hint) => {
                    out.insert("has_creds".into(), Value::Bool(true));
                    out.insert("hint".into(), Value::Str(hint));
                }
                None => {
                    out.insert("has_creds".into(), Value::Bool(false));
                }
            }
            ok_response(out)
        }
        "save_creds" => {
            let ak = json::get_str(map, "access_key_id").unwrap_or_default();
            let sk = json::get_str(map, "secret_access_key").unwrap_or_default();
            let creds = Credentials {
                access_key_id: ak.to_owned(),
                secret_access_key: SecretString::new(sk.to_owned()),
            };
            match save_creds_at(creds_file, &creds) {
                Ok(()) => {
                    let mut out = json::obj();
                    out.insert("hint".into(), Value::Str(creds.hint()));
                    ok_response(out)
                }
                Err(e) => err_response(e),
            }
        }
        "clear_creds" => match clear_creds_at(creds_file) {
            Ok(()) => ok_response(json::obj()),
            Err(e) => err_response(e),
        },
        "test_connection" => {
            if crate::policy::current().disable_sharing {
                return err_response(crate::policy::SHARING_DISABLED_MESSAGE);
            }
            let cfg = match config_from_json(map) {
                Ok(c) => c,
                Err(e) => return err_response(e),
            };
            let creds = match load_creds_at(creds_file) {
                Ok(c) => c,
                Err(_) => return err_response("Save your access keys first."),
            };
            match test_connection(&cfg, &creds) {
                Ok(res) => {
                    let mut out = json::obj();
                    out.insert("message".into(), Value::Str(res.message));
                    if let Some(w) = res.warning {
                        out.insert("warning".into(), Value::Str(w));
                    }
                    ok_response(out)
                }
                Err(e) => err_response(e),
            }
        }
        "upload" => {
            if crate::policy::current().disable_sharing {
                return err_response(crate::policy::SHARING_DISABLED_MESSAGE);
            }
            let cfg = match config_from_json(map) {
                Ok(c) => c,
                Err(e) => return err_response(e),
            };
            let png_path = match json::get_str(map, "png_path") {
                Some(p) if !p.is_empty() => PathBuf::from(p),
                _ => return err_response("missing png_path"),
            };
            let width = json::get_u64(map, "width").unwrap_or(0) as u32;
            let height = json::get_u64(map, "height").unwrap_or(0) as u32;
            let creds = match load_creds_at(creds_file) {
                Ok(c) => c,
                Err(_) => return err_response("Save your access keys in Settings > Sharing."),
            };
            let png = match read_png_capped(&png_path) {
                Ok(b) => b,
                Err(e) => return err_response(e),
            };
            // Re-check policy immediately before the first network byte leaves the worker.
            if crate::policy::current().disable_sharing {
                return err_response(crate::policy::SHARING_DISABLED_MESSAGE);
            }
            match upload_capture(&cfg, &creds, &png, width, height) {
                Ok(res) => {
                    let mut out = json::obj();
                    out.insert("id".into(), Value::Str(res.id));
                    out.insert("url".into(), Value::Str(res.url));
                    out.insert("image_key".into(), Value::Str(res.image_key));
                    if let Some(hk) = res.html_key {
                        out.insert("html_key".into(), Value::Str(hk));
                    }
                    ok_response(out)
                }
                Err(e) => err_response(e),
            }
        }
        "delete" => {
            let cfg = match config_from_json(map) {
                Ok(c) => c,
                Err(e) => return err_response(e),
            };
            let image_key = match json::get_str(map, "image_key") {
                Some(k) if !k.is_empty() => k,
                _ => return err_response("missing image_key"),
            };
            let html_key = json::get_str(map, "html_key").filter(|s| !s.is_empty());
            let creds = match load_creds_at(creds_file) {
                Ok(c) => c,
                Err(_) => return err_response("Save your access keys in Settings > Sharing."),
            };
            match delete_shared(&cfg, &creds, image_key, html_key) {
                Ok(()) => ok_response(json::obj()),
                Err(e) => err_response(e),
            }
        }
        _ => err_response("unknown share worker operation"),
    }
}

/// Entry point for isolated `screenz.exe --share-worker` helper process.
pub fn run_worker() -> Result<()> {
    let mut raw = Vec::new();
    std::io::stdin()
        .take(MAX_IPC_BYTES as u64 + 1)
        .read_to_end(&mut raw)?;
    if raw.len() > MAX_IPC_BYTES {
        zeroize_bytes(&mut raw);
        let resp = err_response("request exceeded limit");
        let _ = std::io::stdout().write_all(resp.as_bytes());
        return Ok(());
    }
    let creds = creds_path()?;
    let response = match std::str::from_utf8(&raw) {
        Ok(text) => handle_request_json(text, &creds),
        Err(_) => err_response("invalid UTF-8 request"),
    };
    zeroize_bytes(&mut raw);
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(response.as_bytes())?;
    stdout.flush()?;
    Ok(())
}

fn system32_dir() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32"))
}

struct ZeroizeStringGuard(String);

impl Drop for ZeroizeStringGuard {
    fn drop(&mut self) {
        zeroize_string(&mut self.0);
    }
}

pub(crate) fn invoke_command_with_timeout(
    mut cmd: Command,
    request_json: String,
    timeout: Duration,
) -> Result<Vec<u8>> {
    let req_guard = ZeroizeStringGuard(request_json);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let writer = std::thread::Builder::new()
        .name("Screenz share stdin".into())
        .spawn(move || {
            let req = req_guard;
            if let Some(mut pipe) = stdin {
                let _ = pipe.write_all(req.0.as_bytes());
                let _ = pipe.flush();
            }
        })?;
    let (tx, rx) = mpsc::channel::<std::io::Result<Vec<u8>>>();
    let reader = std::thread::Builder::new()
        .name("Screenz share stdout".into())
        .spawn(move || {
            let mut out = Vec::new();
            let res = if let Some(pipe) = stdout {
                pipe.take(MAX_IPC_BYTES as u64 + 1)
                    .read_to_end(&mut out)
                    .map(|_| out)
            } else {
                Ok(out)
            };
            let _ = tx.send(res);
        })?;

    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = writer.join();
            let _ = reader.join();
            return Err("Share worker timed out.".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let _ = writer.join();
    let remaining = deadline.saturating_duration_since(Instant::now());
    let out = match rx.recv_timeout(remaining.max(Duration::from_millis(250))) {
        Ok(res) => res?,
        Err(_) => {
            let _ = reader.join();
            return Err("Share worker timed out reading response.".into());
        }
    };
    let _ = reader.join();
    if out.len() > MAX_IPC_BYTES {
        return Err("share worker response exceeded limit".into());
    }
    if out.is_empty() {
        return Err(format!("share worker exited without output ({status})").into());
    }
    Ok(out)
}

fn invoke_worker(
    request_json: String,
    timeout: Duration,
) -> Result<std::collections::BTreeMap<String, Value>> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--share-worker")
        .current_dir(system32_dir())
        .creation_flags(CREATE_NO_WINDOW.0 | BELOW_NORMAL_PRIORITY_CLASS.0);
    let out = invoke_command_with_timeout(cmd, request_json, timeout)?;
    let map = json::parse_object(std::str::from_utf8(&out)?)?;
    if json::get_bool(&map, "ok") == Some(true) {
        Ok(map)
    } else {
        Err(json::get_str(&map, "error")
            .unwrap_or("Share operation failed.")
            .into())
    }
}

#[cfg(not(test))]
pub fn client_has_creds() -> Result<Option<String>> {
    let mut req = json::obj();
    req.insert("op".into(), Value::Str("has_creds".into()));
    let resp = invoke_worker(json::stringify(&Value::Object(req)), CREDS_TIMEOUT)?;
    if json::get_bool(&resp, "has_creds") == Some(true) {
        Ok(Some(
            json::get_str(&resp, "hint").unwrap_or("••••").to_owned(),
        ))
    } else {
        Ok(None)
    }
}

#[cfg(not(test))]
pub fn client_save_creds(access_key_id: &str, secret_access_key: &str) -> Result<String> {
    let mut req = json::obj();
    req.insert("op".into(), Value::Str("save_creds".into()));
    req.insert(
        "access_key_id".into(),
        Value::Str(access_key_id.trim().to_owned()),
    );
    req.insert(
        "secret_access_key".into(),
        Value::Str(secret_access_key.trim().to_owned()),
    );
    let mut obj = Value::Object(req);
    let body = json::stringify(&obj);
    json::zeroize_value(&mut obj);
    let resp = invoke_worker(body, CREDS_TIMEOUT)?;
    Ok(json::get_str(&resp, "hint").unwrap_or("••••").to_owned())
}

#[cfg(not(test))]
pub fn client_clear_creds() -> Result<()> {
    let mut req = json::obj();
    req.insert("op".into(), Value::Str("clear_creds".into()));
    let _ = invoke_worker(json::stringify(&Value::Object(req)), CREDS_TIMEOUT)?;
    Ok(())
}

#[cfg(not(test))]
pub fn client_test_connection(cfg: &ShareConfig) -> Result<super::s3::TestOutcome> {
    if crate::policy::current().disable_sharing {
        return Err(crate::policy::SHARING_DISABLED_MESSAGE.into());
    }
    let mut req = json::obj();
    req.insert("op".into(), Value::Str("test_connection".into()));
    req.insert("config".into(), config_to_json(cfg));
    let resp = invoke_worker(json::stringify(&Value::Object(req)), NETWORK_TIMEOUT)?;
    Ok(super::s3::TestOutcome {
        message: json::get_str(&resp, "message")
            .unwrap_or("Connection verified.")
            .to_owned(),
        warning: json::get_str(&resp, "warning").map(ToOwned::to_owned),
    })
}

pub fn client_upload(
    cfg: &ShareConfig,
    png_path: &Path,
    width: u32,
    height: u32,
) -> Result<UploadResult> {
    if crate::policy::current().disable_sharing {
        return Err(crate::policy::SHARING_DISABLED_MESSAGE.into());
    }
    let mut req = json::obj();
    req.insert("op".into(), Value::Str("upload".into()));
    req.insert("config".into(), config_to_json(cfg));
    req.insert(
        "png_path".into(),
        Value::Str(png_path.to_string_lossy().into_owned()),
    );
    req.insert("width".into(), Value::Uint(u64::from(width)));
    req.insert("height".into(), Value::Uint(u64::from(height)));
    let file_bytes = fs::metadata(png_path).map(|m| m.len()).unwrap_or(0);
    let resp = invoke_worker(
        json::stringify(&Value::Object(req)),
        upload_timeout_for_bytes(file_bytes),
    )?;
    Ok(UploadResult {
        id: json::get_str(&resp, "id")
            .ok_or("missing upload id")?
            .to_owned(),
        url: json::get_str(&resp, "url")
            .ok_or("missing upload url")?
            .to_owned(),
        image_key: json::get_str(&resp, "image_key")
            .ok_or("missing image_key")?
            .to_owned(),
        html_key: json::get_str(&resp, "html_key").map(ToOwned::to_owned),
    })
}

pub fn client_delete(cfg: &ShareConfig, image_key: &str, html_key: Option<&str>) -> Result<()> {
    let mut req = json::obj();
    req.insert("op".into(), Value::Str("delete".into()));
    req.insert("config".into(), config_to_json(cfg));
    req.insert("image_key".into(), Value::Str(image_key.to_owned()));
    if let Some(hk) = html_key {
        req.insert("html_key".into(), Value::Str(hk.to_owned()));
    }
    let _ = invoke_worker(json::stringify(&Value::Object(req)), NETWORK_TIMEOUT)?;
    Ok(())
}

#[cfg(test)]
mod policy_tests {
    use super::*;
    use crate::history::files::{Folder, Key, Temp};
    use crate::policy::{PolicyHive, SHARING_DISABLED_MESSAGE, test_support::TestPolicyGuard};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::thread;

    struct FakeS3Server {
        port: u16,
        requests: Arc<AtomicUsize>,
        bytes_received: Arc<AtomicUsize>,
        last_method: Arc<std::sync::Mutex<String>>,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl FakeS3Server {
        fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let requests = Arc::new(AtomicUsize::new(0));
            let bytes_received = Arc::new(AtomicUsize::new(0));
            let last_method = Arc::new(std::sync::Mutex::new(String::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let r = Arc::clone(&requests);
            let b = Arc::clone(&bytes_received);
            let m = Arc::clone(&last_method);
            let s = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !s.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                            let mut buf = [0u8; 8192];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            r.fetch_add(1, Ordering::AcqRel);
                            b.fetch_add(n, Ordering::AcqRel);
                            if n > 0 {
                                let head = String::from_utf8_lossy(&buf[..n]);
                                if let Some(first) = head.lines().next()
                                    && let Some(method) = first.split_whitespace().next()
                                {
                                    *m.lock().unwrap() = method.to_owned();
                                }
                            }
                            let _ = stream.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                requests,
                bytes_received,
                last_method,
                stop,
                handle: Some(handle),
            }
        }

        fn reset_counts(&self) {
            self.requests.store(0, Ordering::Release);
            self.bytes_received.store(0, Ordering::Release);
            self.last_method.lock().unwrap().clear();
        }
    }

    impl Drop for FakeS3Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn share_policy_blocks_all_upload_entry_points_and_keeps_delete_allowed() {
        let guard = TestPolicyGuard::new();
        let server = FakeS3Server::start();
        let tmp = Temp::new();
        let creds_file = tmp.0.join("creds.bin");
        let creds = Credentials {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: SecretString::new("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into()),
        };
        save_creds_at(&creds_file, &creds).expect("save synthetic creds");

        let folder = Folder::open(&tmp.0).expect("open temp folder");
        let codec = crate::history::codec::Codec::new().expect("codec");
        let key = Key {
            ticks: crate::history::files::utc_now(),
            width: 8,
            height: 8,
        };
        let img = screenz_core::Bgra8Image::new_zeroed(8, 8).unwrap();
        folder.save(key, &img, &codec, u64::MAX).expect("save png");
        let png_path = folder.path(key, false);
        let png_bytes = fs::read(&png_path).expect("read png");

        let cfg = ShareConfig {
            enabled: true,
            endpoint: format!("http://127.0.0.1:{}", server.port),
            region: "auto".into(),
            bucket: "test-bucket".into(),
            path_style: true,
            viewer_html: true,
            capture_share_key: "Ctrl+Shift+Alt+F12".into(),
            ..Default::default()
        };

        // Build a queued upload request BEFORE the policy turns on.
        let mut upload_req_map = json::obj();
        upload_req_map.insert("op".into(), Value::Str("upload".into()));
        upload_req_map.insert("config".into(), config_to_json(&cfg));
        upload_req_map.insert(
            "png_path".into(),
            Value::Str(png_path.to_string_lossy().into_owned()),
        );
        upload_req_map.insert("width".into(), Value::Uint(8));
        upload_req_map.insert("height".into(), Value::Uint(8));
        let queued_upload_json = json::stringify(&Value::Object(upload_req_map));

        // Phase 1: policy off -> upload (PNG + viewer HTML) reaches fake endpoint (2 PUTs).
        let uploaded =
            upload_capture(&cfg, &creds, &png_bytes, 8, 8).expect("upload with policy off");
        assert!(
            uploaded.html_key.is_some(),
            "viewer_html must be uploaded when policy is off"
        );
        assert_eq!(server.requests.load(Ordering::Acquire), 2);

        // Phase 2: turn on DisableSharing = 1; reset fake server counters.
        guard.set_dword(PolicyHive::Hkcu, "DisableSharing", 1);
        server.reset_counts();

        // Direct S3 upload & test_connection refuse with zero network bytes.
        let err =
            upload_capture(&cfg, &creds, &png_bytes, 8, 8).expect_err("upload_capture must refuse");
        assert!(err.to_string().contains(SHARING_DISABLED_MESSAGE));
        let err = test_connection(&cfg, &creds).expect_err("test_connection must refuse");
        assert!(err.to_string().contains(SHARING_DISABLED_MESSAGE));

        // Queued worker upload job built before policy arrived refuses with zero network bytes.
        let resp_line = handle_request_json(&queued_upload_json, &creds_file);
        let resp = json::parse_object(&resp_line).expect("json response");
        assert_eq!(json::get_bool(&resp, "ok"), Some(false));
        assert_eq!(
            json::get_str(&resp, "error"),
            Some(SHARING_DISABLED_MESSAGE)
        );

        // Worker test_connection refuses with zero network bytes.
        let mut tc_map = json::obj();
        tc_map.insert("op".into(), Value::Str("test_connection".into()));
        tc_map.insert("config".into(), config_to_json(&cfg));
        let tc_line = handle_request_json(&json::stringify(&Value::Object(tc_map)), &creds_file);
        let tc_resp = json::parse_object(&tc_line).expect("json response");
        assert_eq!(json::get_bool(&tc_resp, "ok"), Some(false));
        assert_eq!(
            json::get_str(&tc_resp, "error"),
            Some(SHARING_DISABLED_MESSAGE)
        );

        // History share action refuses with zero network bytes.
        let action_err = crate::library::actions::share(
            windows::Win32::Foundation::HWND::default(),
            &folder,
            key,
            crate::library::actions::Source::default(),
            &cfg,
            0,
        )
        .expect_err("actions::share must refuse");
        assert!(action_err.to_string().contains(SHARING_DISABLED_MESSAGE));

        // Zero bytes reached the fake server from all upload / probe entry points (PNG + viewer HTML).
        assert_eq!(server.requests.load(Ordering::Acquire), 0);
        assert_eq!(server.bytes_received.load(Ordering::Acquire), 0);

        // Deleting an EXISTING shared link (PNG + viewer HTML) MUST still work under DisableSharing=1.
        let mut del_map = json::obj();
        del_map.insert("op".into(), Value::Str("delete".into()));
        del_map.insert("config".into(), config_to_json(&cfg));
        del_map.insert("image_key".into(), Value::Str(uploaded.image_key));
        if let Some(hk) = uploaded.html_key {
            del_map.insert("html_key".into(), Value::Str(hk));
        }
        let del_line = handle_request_json(&json::stringify(&Value::Object(del_map)), &creds_file);
        let del_resp = json::parse_object(&del_line).expect("delete json response");
        assert_eq!(json::get_bool(&del_resp, "ok"), Some(true));
        assert_eq!(server.requests.load(Ordering::Acquire), 2);
        assert_eq!(*server.last_method.lock().unwrap(), "DELETE");
    }
}

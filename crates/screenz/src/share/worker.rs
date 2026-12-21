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

pub mod crypto;
pub mod html;
pub mod json;
pub mod s3;
pub mod sigv4;
pub mod worker;

use crate::Result;
use crate::history::files::{Folder, Key};
use json::Value;
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    UI::WindowsAndMessaging::PostMessageW,
};

pub const STATE_FILE: &str = "share-state.json";
/// Upper bound on `share-state.json` size (16 MiB, ~50,000 share records).
/// Active (`deleted: false`) handles are never pruned during History retention;
/// only deleted entries are bounded to `MAX_DELETED_LEDGER_ENTRIES`.
const MAX_STATE_BYTES: u64 = 16 << 20;
const MAX_DELETED_LEDGER_ENTRIES: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareConfig {
    pub enabled: bool,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub path_style: bool,
    pub public_url: String,
    pub viewer_html: bool,
    pub footer: bool,
    pub capture_and_share: bool,
    pub capture_share_key: String,
    pub confirmed_endpoint: String,
    pub confirmed_bucket: String,
    pub auto_share_confirmed_endpoint: String,
    pub auto_share_confirmed_bucket: String,
}

impl Default for ShareConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: String::new(),
            region: "auto".into(),
            bucket: String::new(),
            prefix: String::new(),
            path_style: true,
            public_url: String::new(),
            viewer_html: true,
            footer: true,
            capture_and_share: false,
            capture_share_key: String::new(),
            confirmed_endpoint: String::new(),
            confirmed_bucket: String::new(),
            auto_share_confirmed_endpoint: String::new(),
            auto_share_confirmed_bucket: String::new(),
        }
    }
}

impl ShareConfig {
    pub fn configured(&self) -> bool {
        self.enabled && !self.endpoint.trim().is_empty() && !self.bucket.trim().is_empty()
    }

    pub fn is_confirmed(&self) -> bool {
        let ep = self.endpoint.trim();
        let b = self.bucket.trim();
        !ep.is_empty()
            && !b.is_empty()
            && self.confirmed_endpoint.trim() == ep
            && self.confirmed_bucket.trim() == b
    }

    pub fn mark_confirmed(&mut self) {
        self.confirmed_endpoint = self.endpoint.trim().to_owned();
        self.confirmed_bucket = self.bucket.trim().to_owned();
    }

    pub fn is_auto_share_confirmed(&self) -> bool {
        let ep = self.endpoint.trim();
        let b = self.bucket.trim();
        !ep.is_empty()
            && !b.is_empty()
            && self.auto_share_confirmed_endpoint.trim() == ep
            && self.auto_share_confirmed_bucket.trim() == b
    }

    pub fn mark_auto_share_confirmed(&mut self) {
        self.auto_share_confirmed_endpoint = self.endpoint.trim().to_owned();
        self.auto_share_confirmed_bucket = self.bucket.trim().to_owned();
    }

    pub fn matches_destination(&self, endpoint: &str, bucket: &str) -> bool {
        self.endpoint.trim() == endpoint.trim() && self.bucket.trim() == bucket.trim()
    }

    pub fn destination_summary(&self) -> String {
        let ep = self.endpoint.trim();
        let b = self.bucket.trim();
        if ep.is_empty() || b.is_empty() {
            "your configured S3 / R2 bucket".to_owned()
        } else {
            format!("{ep} (bucket \"{b}\")")
        }
    }

    pub fn r2_missing_public_url(&self) -> bool {
        self.public_url.trim().is_empty()
            && s3::ParsedUrl::parse(&self.endpoint, "Endpoint URL")
                .is_ok_and(|u| s3::is_r2_api_host(&u.host))
    }
}

/// Share metadata persisted alongside a History capture as `{png}.share`
/// and in the durable ledger `%LOCALAPPDATA%\Screenz\share-state.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareRecord {
    pub id: String,
    pub url: String,
    pub image_key: String,
    pub html_key: Option<String>,
    pub endpoint: String,
    pub bucket: String,
    pub deleted: bool,
}

impl ShareRecord {
    pub fn to_json_value(&self) -> Value {
        let mut m = json::obj();
        m.insert("id".into(), Value::Str(self.id.clone()));
        m.insert("url".into(), Value::Str(self.url.clone()));
        m.insert("image_key".into(), Value::Str(self.image_key.clone()));
        if let Some(hk) = &self.html_key {
            m.insert("html_key".into(), Value::Str(hk.clone()));
        }
        m.insert("endpoint".into(), Value::Str(self.endpoint.clone()));
        m.insert("bucket".into(), Value::Str(self.bucket.clone()));
        m.insert("deleted".into(), Value::Bool(self.deleted));
        Value::Object(m)
    }

    pub fn from_json_map(map: &std::collections::BTreeMap<String, Value>) -> Result<Self> {
        Ok(Self {
            id: json::get_str(map, "id").ok_or("missing id")?.to_owned(),
            url: json::get_str(map, "url").ok_or("missing url")?.to_owned(),
            image_key: json::get_str(map, "image_key")
                .ok_or("missing image_key")?
                .to_owned(),
            html_key: json::get_str(map, "html_key")
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned),
            endpoint: json::get_str(map, "endpoint")
                .unwrap_or_default()
                .to_owned(),
            bucket: json::get_str(map, "bucket").unwrap_or_default().to_owned(),
            deleted: json::get_bool(map, "deleted").unwrap_or(false),
        })
    }

    pub fn to_json_bytes(&self) -> Vec<u8> {
        json::stringify(&self.to_json_value()).into_bytes()
    }

    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self> {
        let map = json::parse_object(std::str::from_utf8(bytes)?)?;
        Self::from_json_map(&map)
    }

    pub fn load(folder: &Folder, key: Key) -> Option<Self> {
        let bytes = folder.read_share(key).ok()?;
        Self::from_json_bytes(&bytes).ok()
    }

    pub fn save(&self, folder: &Folder, key: Key) -> Result<()> {
        folder.write_share(key, &self.to_json_bytes())
    }
}

static LEDGER_LOCK: Mutex<()> = Mutex::new(());

pub fn state_path() -> Result<PathBuf> {
    Ok(crate::config::path("LOCALAPPDATA", STATE_FILE)?)
}

fn read_ledger_unlocked(path: &Path) -> Result<Vec<ShareRecord>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
        Ok(meta) => {
            if !meta.is_file()
                || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                || meta.len() > MAX_STATE_BYTES
            {
                return Err("invalid share-state.json".into());
            }
        }
    }
    let text = fs::read_to_string(path)?;
    let map = json::parse_object(&text)?;
    let arr = map
        .get("shares")
        .and_then(Value::as_array)
        .ok_or("missing shares array in share-state.json")?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(obj) = item.as_object() {
            out.push(ShareRecord::from_json_map(obj)?);
        }
    }
    Ok(out)
}

fn write_ledger_unlocked(path: &Path, entries: &[ShareRecord]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Never prune active (`deleted == false`) handles; bound only deleted entries.
    let mut kept: Vec<&ShareRecord> = Vec::with_capacity(entries.len());
    let mut deleted_count = 0usize;
    for rec in entries.iter().rev() {
        if !rec.deleted {
            kept.push(rec);
        } else if deleted_count < MAX_DELETED_LEDGER_ENTRIES {
            deleted_count += 1;
            kept.push(rec);
        }
    }
    kept.reverse();
    let arr = kept.into_iter().map(ShareRecord::to_json_value).collect();
    let mut root = json::obj();
    root.insert("shares".into(), Value::Array(arr));
    let bytes = json::stringify(&Value::Object(root)).into_bytes();

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_file_name(format!(
        "{STATE_FILE}.{}.{}.part",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    drop(crate::history::files::atomic_write(
        &tmp, path, &bytes, true,
    )?);
    Ok(())
}

/// Durable upsert of a share handle into `share-state.json` (unpruned by History retention).
pub fn record_ledger_at(path: &Path, record: &ShareRecord) -> Result<()> {
    let _guard = LEDGER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = read_ledger_unlocked(path)?;
    if let Some(existing) = entries
        .iter_mut()
        .find(|e| e.id == record.id && e.image_key == record.image_key)
    {
        *existing = record.clone();
    } else {
        entries.push(record.clone());
    }
    write_ledger_unlocked(path, &entries)
}

pub fn record_ledger(record: &ShareRecord) -> Result<()> {
    record_ledger_at(&state_path()?, record)
}

pub fn mark_ledger_deleted_at(path: &Path, id: &str, image_key: &str) -> Result<()> {
    let _guard = LEDGER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut entries = read_ledger_unlocked(path)?;
    for entry in &mut entries {
        if entry.id == id && entry.image_key == image_key {
            entry.deleted = true;
        }
    }
    write_ledger_unlocked(path, &entries)
}

pub fn mark_ledger_deleted(id: &str, image_key: &str) -> Result<()> {
    mark_ledger_deleted_at(&state_path()?, id, image_key)
}

#[cfg(test)]
pub fn active_ledger_at(path: &Path) -> Result<Vec<ShareRecord>> {
    let _guard = LEDGER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Ok(read_ledger_unlocked(path)?
        .into_iter()
        .filter(|r| !r.deleted)
        .collect())
}

/// Live copy of the active `ShareConfig` shared between the resident app and History/Editor window.
static ACTIVE_CONFIG: Mutex<Option<ShareConfig>> = Mutex::new(None);

pub fn set_active_config(cfg: ShareConfig) {
    *ACTIVE_CONFIG.lock().unwrap_or_else(|e| e.into_inner()) = Some(cfg);
}

pub fn active_config() -> ShareConfig {
    ACTIVE_CONFIG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

/// Pending destination confirmation sent from History to the resident app so confirmation is
/// verified against the resident app's live config and never races with Settings.
static PENDING_CONFIRM: Mutex<Option<(String, String)>> = Mutex::new(None);

pub fn request_confirm_destination(tab_hwnd: HWND, endpoint: &str, bucket: &str) {
    *PENDING_CONFIRM.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((endpoint.trim().to_owned(), bucket.trim().to_owned()));
    if !tab_hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(
                Some(tab_hwnd),
                crate::tab::SHARE_CONFIRM,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub fn take_pending_confirm() -> Option<(String, String)> {
    PENDING_CONFIRM
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Validates and applies a destination confirmation only if the config's current endpoint and
/// bucket still match the exact destination shown to the user.
pub fn apply_confirmed_destination(
    cfg: &mut ShareConfig,
    shown_endpoint: &str,
    shown_bucket: &str,
) -> bool {
    if !cfg.matches_destination(shown_endpoint, shown_bucket) {
        return false;
    }
    cfg.mark_confirmed();
    true
}

/// Latest visible status notice from background share operations, displayed by the resident tab/tray.
static SHARE_NOTICE_TEXT: Mutex<String> = Mutex::new(String::new());

pub fn post_notice(tab_hwnd: HWND, text: impl Into<String>) {
    *SHARE_NOTICE_TEXT.lock().unwrap_or_else(|e| e.into_inner()) = text.into();
    if !tab_hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(
                Some(tab_hwnd),
                crate::tab::SHARE_NOTICE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

pub fn notice_text() -> String {
    SHARE_NOTICE_TEXT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// First-use confirmation message displayed before a one-off upload to an S3/R2 destination.
pub fn first_use_confirmation_text(cfg: &ShareConfig) -> String {
    let extra = if cfg.viewer_html {
        " and a static HTML viewer page"
    } else {
        ""
    };
    format!(
        "Upload this screenshot{extra} to {}?\n\n\
         Anyone with the link will be able to view it until you delete it. \
         Screenz only uploads captures when you choose to share them.",
        cfg.destination_summary()
    )
}

/// Separate confirmation message displayed before enabling automatic Capture-and-share mode.
pub fn auto_share_confirmation_text(cfg: &ShareConfig) -> String {
    format!(
        "Enable automatic Capture and share to {}?\n\n\
         While this is on, EVERY capture you take will upload automatically to this bucket \
         and anyone with the link can view it until you delete it.",
        cfg.destination_summary()
    )
}

pub fn confirm_first_use(owner: HWND, cfg: &ShareConfig) -> bool {
    if cfg.is_confirmed() {
        return true;
    }
    #[cfg(test)]
    {
        let _ = owner;
        false
    }
    #[cfg(not(test))]
    {
        use windows::{Win32::UI::WindowsAndMessaging::*, core::HSTRING};
        let text = HSTRING::from(first_use_confirmation_text(cfg));
        let res = unsafe {
            MessageBoxW(
                Some(owner),
                &text,
                crate::identity::TITLE,
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
            )
        };
        res == IDYES
    }
}

pub fn confirm_auto_share(owner: HWND, cfg: &ShareConfig) -> bool {
    if cfg.is_auto_share_confirmed() {
        return true;
    }
    #[cfg(test)]
    {
        let _ = owner;
        false
    }
    #[cfg(not(test))]
    {
        use windows::{Win32::UI::WindowsAndMessaging::*, core::HSTRING};
        let text = HSTRING::from(auto_share_confirmation_text(cfg));
        let res = unsafe {
            MessageBoxW(
                Some(owner),
                &text,
                crate::identity::TITLE,
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
            )
        };
        res == IDYES
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteSharedChoice {
    DeleteRemoteAndLocal,
    KeepRemoteDeleteLocal,
    Cancel,
}

pub(crate) fn delete_shared_choice_from_dialog(
    res: windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT,
) -> DeleteSharedChoice {
    use windows::Win32::UI::WindowsAndMessaging::{IDNO, IDYES};
    match res {
        IDYES => DeleteSharedChoice::DeleteRemoteAndLocal,
        IDNO => DeleteSharedChoice::KeepRemoteDeleteLocal,
        _ => DeleteSharedChoice::Cancel,
    }
}

pub fn confirm_delete_shared_link(owner: HWND, record: &ShareRecord) -> DeleteSharedChoice {
    #[cfg(test)]
    {
        let _ = (owner, record);
        DeleteSharedChoice::KeepRemoteDeleteLocal
    }
    #[cfg(not(test))]
    {
        use windows::{Win32::UI::WindowsAndMessaging::*, core::HSTRING};
        let prompt = format!(
            "Also delete the shared link?\n\n{}\n\n\
             Yes: delete the shared link from your bucket and recycle the local file.\n\
             No: keep the shared link online (its delete handle stays saved) and recycle the local file.",
            record.url
        );
        let text = HSTRING::from(prompt);
        let res = unsafe {
            MessageBoxW(
                Some(owner),
                &text,
                crate::identity::TITLE,
                MB_YESNOCANCEL | MB_DEFBUTTON2 | MB_ICONQUESTION,
            )
        };
        delete_shared_choice_from_dialog(res)
    }
}

pub fn run_worker() -> Result<()> {
    worker::run_worker()
}

#[cfg(test)]
mod tests;

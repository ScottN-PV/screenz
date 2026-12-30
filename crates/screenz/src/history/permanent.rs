//! Irreversible redaction ("Make edits permanent") and crash-safe startup recovery.
//!
//! Renders the edited capture to a clean unedited PNG (no `szMk` chunk), flushes and validates
//! it, writes and flushes `permanent-pending-<ticks>.v1` BEFORE committing the replacement,
//! permanently removes all original/sidecar files without using the Recycle Bin, re-binds any
//! active `.share` sidecar to the new key, cleans up derived Agent Store items, and recovers
//! cleanly from crashes or locked files on the next startup.

use super::{
    Shared,
    codec::{Codec, Format},
    files::{Folder, Key},
};
use crate::{Result, library::editor, log};
use screenz_core::history_edits::{
    MAX_FLAT_PNG_BYTES, NewFileState, PermanentPendingRecord, ProbeState, RecoveryDecision,
    decide_permanent_recovery, sha256, validate_clean_png_bytes,
};
use std::{
    collections::{HashMap, HashSet},
    fmt, fs,
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Com::COINIT_APARTMENTTHREADED,
};

/// User-facing error when a pre-commit failure leaves the capture and folder untouched.
pub const PERMANENT_FAILED_UNCHANGED: &str =
    "Could not make the edits permanent. Nothing was changed.";
/// User-facing error when a pre-commit failure left the capture unchanged but could not remove the pending marker.
pub const PERMANENT_FAILED_PENDING_CLEANUP: &str = "Could not make the edits permanent. The capture is unchanged; Screenz will finish cleaning up at the next start.";
/// User-facing notice when the replacement committed but one or more old files were locked.
pub const PERMANENT_PENDING_CLEANUP_NOTICE: &str =
    "Edits are permanent. Some old files could not be deleted yet; Screenz will try again.";
/// User-facing notice when the permanent edit and all cleanup completed immediately.
pub const PERMANENT_COMPLETED_NOTICE: &str = "Edits are now permanent";

#[derive(Debug)]
pub struct PermanentError {
    pub notice: &'static str,
    pub detail: String,
}

impl PermanentError {
    fn unchanged(detail: impl Into<String>) -> Self {
        Self {
            notice: PERMANENT_FAILED_UNCHANGED,
            detail: detail.into(),
        }
    }

    fn pending_cleanup(detail: impl Into<String>) -> Self {
        Self {
            notice: PERMANENT_FAILED_PENDING_CLEANUP,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for PermanentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for PermanentError {}

impl From<Box<dyn std::error::Error>> for PermanentError {
    fn from(e: Box<dyn std::error::Error>) -> Self {
        Self::unchanged(e.to_string())
    }
}

impl From<io::Error> for PermanentError {
    fn from(e: io::Error) -> Self {
        Self::unchanged(e.to_string())
    }
}

impl From<&str> for PermanentError {
    fn from(s: &str) -> Self {
        Self::unchanged(s)
    }
}

impl From<String> for PermanentError {
    fn from(s: String) -> Self {
        Self::unchanged(s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermanentOutcome {
    Completed {
        old_key: Key,
        new_key: Key,
        agent_removed: usize,
    },
    CompletedWithPendingCleanup {
        old_key: Key,
        new_key: Key,
        remaining: usize,
        agent_removed: usize,
    },
}

impl PermanentOutcome {
    #[cfg(test)]
    pub const fn new_key(self) -> Key {
        match self {
            Self::Completed { new_key, .. } | Self::CompletedWithPendingCleanup { new_key, .. } => {
                new_key
            }
        }
    }

    pub const fn notice(self) -> &'static str {
        match self {
            Self::Completed { .. } => PERMANENT_COMPLETED_NOTICE,
            Self::CompletedWithPendingCleanup { .. } => PERMANENT_PENDING_CLEANUP_NOTICE,
        }
    }
}

/// Coordination state on `history::Shared` for in-flight permanent-edit jobs.
#[derive(Default)]
pub struct PermanentState {
    active_ticks: Mutex<HashSet<u64>>,
    wake: Condvar,
}

pub struct PermanentGuard<'a> {
    state: &'a PermanentState,
    ticks: u64,
}

impl Drop for PermanentGuard<'_> {
    fn drop(&mut self) {
        let mut active = self
            .state
            .active_ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        active.remove(&self.ticks);
        self.state.wake.notify_all();
    }
}

impl PermanentState {
    pub fn begin(&self, ticks: u64) -> Option<PermanentGuard<'_>> {
        let mut active = self.active_ticks.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains(&ticks) {
            return None;
        }
        active.insert(ticks);
        Some(PermanentGuard { state: self, ticks })
    }

    pub fn is_active(&self, ticks: u64) -> bool {
        self.active_ticks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&ticks)
    }

    pub fn wait_until_idle(&self, ticks: u64, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut active = self.active_ticks.lock().unwrap_or_else(|e| e.into_inner());
        while active.contains(&ticks) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if rem.is_zero() {
                return false;
            }
            let (guard, res) = self
                .wake
                .wait_timeout(active, rem)
                .unwrap_or_else(|e| e.into_inner());
            active = guard;
            if res.timed_out() {
                break;
            }
        }
        !active.contains(&ticks)
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailPoint {
    Render,
    WritePart,
    Validate,
    Commit,
}

#[cfg(test)]
pub(crate) type BeforeCommitHook = Box<dyn FnMut(&Folder, u64)>;

#[cfg(test)]
thread_local! {
    static FAIL_POINT: std::cell::Cell<Option<FailPoint>> = const { std::cell::Cell::new(None) };
    static BEFORE_COMMIT_HOOK: std::cell::RefCell<Option<BeforeCommitHook>> =
        const { std::cell::RefCell::new(None) };
    static AFTER_RECOVERY_PROBES_HOOK: std::cell::RefCell<Option<BeforeCommitHook>> =
        const { std::cell::RefCell::new(None) };
    static BEFORE_MARKER_REREAD_HOOK: std::cell::RefCell<Option<BeforeCommitHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub fn set_fail_point(point: Option<FailPoint>) {
    FAIL_POINT.with(|p| p.set(point));
}

#[cfg(test)]
pub(crate) fn set_before_commit_hook(hook: Option<BeforeCommitHook>) {
    BEFORE_COMMIT_HOOK.with(|h| *h.borrow_mut() = hook);
}

#[cfg(test)]
fn run_before_commit_hook(folder: &Folder, ticks: u64) {
    BEFORE_COMMIT_HOOK.with(|h| {
        if let Some(cb) = h.borrow_mut().as_mut() {
            cb(folder, ticks);
        }
    });
}

#[cfg(test)]
fn set_after_recovery_probes_hook(hook: Option<BeforeCommitHook>) {
    AFTER_RECOVERY_PROBES_HOOK.with(|h| *h.borrow_mut() = hook);
}

#[cfg(test)]
fn run_after_recovery_probes_hook(folder: &Folder, ticks: u64) {
    AFTER_RECOVERY_PROBES_HOOK.with(|h| {
        if let Some(cb) = h.borrow_mut().as_mut() {
            cb(folder, ticks);
        }
    });
}

#[cfg(test)]
fn set_before_marker_reread_hook(hook: Option<BeforeCommitHook>) {
    BEFORE_MARKER_REREAD_HOOK.with(|h| *h.borrow_mut() = hook);
}

#[cfg(test)]
fn run_before_marker_reread_hook(folder: &Folder, ticks: u64) {
    BEFORE_MARKER_REREAD_HOOK.with(|h| {
        if let Some(cb) = h.borrow_mut().as_mut() {
            cb(folder, ticks);
        }
    });
}

#[cfg(test)]
fn check_fail_point(point: FailPoint) -> Result<()> {
    let hit = FAIL_POINT.with(|p| {
        if p.get() == Some(point) {
            p.set(None);
            true
        } else {
            false
        }
    });
    if hit {
        Err(format!("injected permanent-edit failure at {point:?}").into())
    } else {
        Ok(())
    }
}

fn is_transient_busy(err: &(dyn std::error::Error + 'static)) -> bool {
    let code = err
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error())
        .or_else(|| {
            err.downcast_ref::<windows::core::Error>()
                .map(|e| e.code().0 & 0xffff)
        });
    matches!(code, Some(5 | 32 | 33))
}

fn delete_permanently_with_retry(folder: &Folder, path: &Path) -> Result<()> {
    for wait in [15u64, 35, 75, 0] {
        match folder.delete_path_permanently(path) {
            Ok(()) => return Ok(()),
            Err(e) if wait != 0 && is_transient_busy(e.as_ref()) => {
                thread::sleep(Duration::from_millis(wait));
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn key_from_core(k: screenz_core::history_edits::CaptureKey) -> Key {
    Key {
        ticks: k.ticks,
        width: k.width,
        height: k.height,
    }
}

fn default_agent_dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        std::env::var_os("LOCALAPPDATA").map(|local| {
            PathBuf::from(local)
                .join(crate::identity::NAME)
                .join("agent")
        })
    }
}

/// Deletes every canonical Agent Store item whose `source` traces back (directly or transitively
/// via `source` / `source_id`) to the History capture with `ticks`, plus any readable canonical
/// sidecar that cannot be parsed or lacks a usable `source` string (fail-safe for short-lived
/// derived items).
///
/// Deletes each item's `.png` FIRST (with retry on transient lock) and removes its `.json`
/// sidecar ONLY after the `.png` is confirmed gone so locked items remain discoverable on retry.
/// Returns `(removed, failed)`.
pub fn remove_agent_store_derivatives(agent_dir: &Path, ticks: u64) -> (usize, usize) {
    let meta = match fs::symlink_metadata(agent_dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (0, 0),
        Err(e) => {
            log::recovered(format!("permanent agent store probe failed: {e}"));
            return (0, 1);
        }
    };
    if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        log::recovered("permanent agent store path is not a regular directory".into());
        return (0, 1);
    }
    let entries = match fs::read_dir(agent_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return (0, 0),
        Err(e) => {
            log::recovered(format!("permanent agent store read_dir failed: {e}"));
            return (0, 1);
        }
    };

    let delete_regular_with_retry = |path: &Path| -> Result<()> {
        let dummy_folder = Folder::open(agent_dir)?;
        delete_permanently_with_retry(&dummy_folder, path)
    };

    let history_needle = format!("screenz-{ticks:018}-");
    // Map lowercase canonical id -> (actual stem on disk, parsed (source_lower, source_id_lower) or None if unparsable/missing source)
    struct AgentCandidate {
        stem: String,
        parsed: Option<(String, Option<String>)>,
    }
    let mut items: HashMap<String, AgentCandidate> = HashMap::new();
    let mut failed = 0usize;

    for entry_res in entries {
        let Ok(entry) = entry_res else {
            failed += 1;
            continue;
        };
        let fname = entry.file_name();
        let Some(name_str) = fname.to_str() else {
            continue;
        };
        let lower_name = name_str.to_ascii_lowercase();
        let Some(id_lower) = lower_name.strip_suffix(".json") else {
            continue;
        };
        if !is_canonical_agent_id(id_lower) {
            continue;
        }
        let stem = name_str[..name_str.len() - 5].to_owned();
        let path = entry.path();
        let raw_meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                failed += 1;
                continue;
            }
        };
        if !raw_meta.is_file() || (raw_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
        {
            failed += 1;
            continue;
        }
        if raw_meta.len() > 64 * 1024 {
            // Oversized canonical sidecar: treat as unparsable/derived and delete with its PNG.
            items.insert(id_lower.to_owned(), AgentCandidate { stem, parsed: None });
            continue;
        }
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                // Readable/parse errors vs lock/I/O errors: UTF-8 InvalidData is readable-but-unparsable;
                // sharing violation / permission denied is a read failure -> retry next start.
                if e.kind() == io::ErrorKind::InvalidData {
                    items.insert(id_lower.to_owned(), AgentCandidate { stem, parsed: None });
                } else {
                    failed += 1;
                }
                continue;
            }
        };
        let parsed = crate::share::json::parse_object(&text)
            .ok()
            .and_then(|obj| {
                let source = crate::share::json::get_str(&obj, "source")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())?
                    .to_ascii_lowercase();
                let source_id = crate::share::json::get_str(&obj, "source_id")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase);
                Some((source, source_id))
            });
        items.insert(id_lower.to_owned(), AgentCandidate { stem, parsed });
    }

    // Seed with items whose `source` directly references `screenz-<18-digit-ticks>-`
    // OR whose readable sidecar was unparsable / lacked a usable `source` field,
    // then expand transitively (ASCII-case-insensitive) to any derived Agent Store items.
    let mut to_delete: HashSet<String> = HashSet::new();
    for (id_lower, cand) in &items {
        let hit = match &cand.parsed {
            None => true,
            Some((source_lower, _)) => source_lower.contains(&history_needle),
        };
        if hit {
            to_delete.insert(id_lower.clone());
        }
    }
    loop {
        let mut added = false;
        for (id_lower, cand) in &items {
            if to_delete.contains(id_lower) {
                continue;
            }
            if let Some((source_lower, source_id_lower)) = &cand.parsed {
                let derived = source_id_lower
                    .as_ref()
                    .is_some_and(|sid| to_delete.contains(sid))
                    || to_delete.iter().any(|victim| source_lower.contains(victim));
                if derived {
                    to_delete.insert(id_lower.clone());
                    added = true;
                }
            }
        }
        if !added {
            break;
        }
    }

    let mut removed = 0usize;
    for id_lower in to_delete {
        let Some(cand) = items.get(&id_lower) else {
            continue;
        };
        let png = agent_dir.join(format!("{}.png", cand.stem));
        let json = agent_dir.join(format!("{}.json", cand.stem));
        // Delete PNG FIRST; if PNG stays (e.g. locked), KEEP the sidecar so recovery finds it again.
        if let Err(e) = delete_regular_with_retry(&png) {
            log::recovered(format!(
                "permanent agent store png delete deferred ({}.png): {e}",
                cand.stem
            ));
            failed += 1;
            continue;
        }
        if let Err(e) = delete_regular_with_retry(&json) {
            log::recovered(format!(
                "permanent agent store sidecar delete deferred ({}.json): {e}",
                cand.stem
            ));
            failed += 1;
            continue;
        }
        removed += 1;
    }
    (removed, failed)
}

fn is_canonical_agent_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("agent-") else {
        return false;
    };
    let Some((stamp, dims)) = rest.split_once('-') else {
        return false;
    };
    if stamp.len() != 18 || !stamp.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Some((w, h)) = dims.split_once('x') else {
        return false;
    };
    w.parse::<u32>().is_ok_and(|n| n > 0) && h.parse::<u32>().is_ok_and(|n| n > 0)
}

struct UncommittedPartGuard<'a> {
    folder: &'a Folder,
    part_path: Option<PathBuf>,
    pending_ticks: Option<u64>,
}

impl UncommittedPartGuard<'_> {
    /// Rolls back an uncommitted job: deletes the pending MARKER first (with retry) and
    /// deletes the `.part` file ONLY after the marker is confirmed gone. Returns `false` if
    /// the marker could not be deleted (leaving `.part` in place so next startup decides by hash).
    fn rollback(&mut self) -> bool {
        if let Some(ticks) = self.pending_ticks.take() {
            let marker = self.folder.permanent_pending_path(ticks);
            if delete_permanently_with_retry(self.folder, &marker).is_err() {
                // Keep `.part` on disk when marker deletion fails.
                self.part_path = None;
                return false;
            }
        }
        if let Some(part) = self.part_path.take() {
            let _ = delete_permanently_with_retry(self.folder, &part);
        }
        true
    }
}

impl Drop for UncommittedPartGuard<'_> {
    fn drop(&mut self) {
        let _ = self.rollback();
    }
}

fn probe_regular_file(path: &Path) -> ProbeState {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => ProbeState::NotFound,
        Err(_) => ProbeState::Error,
        Ok(meta) => {
            if meta.is_file() && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0 {
                ProbeState::Present
            } else {
                ProbeState::Error
            }
        }
    }
}

fn probe_new_file_hash(path: &Path, expected_len: u64, expected_sha256: &[u8; 32]) -> NewFileState {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return NewFileState::NotFound,
        Err(_) => return NewFileState::Error,
    };
    let Ok(meta) = file.metadata() else {
        return NewFileState::Error;
    };
    if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
        return NewFileState::Error;
    }
    if meta.len() != expected_len {
        return NewFileState::DiffersHash;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(expected_len).unwrap_or(0));
    if file
        .take(expected_len.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
    {
        return NewFileState::Error;
    }
    if bytes.len() as u64 != expected_len {
        return NewFileState::DiffersHash;
    }
    if sha256(&bytes) == *expected_sha256 {
        NewFileState::MatchesHash
    } else {
        NewFileState::DiffersHash
    }
}

/// Computes the exact post-commit deletion order:
/// 1. `old_key` original PNG (when `delete_old_original && new_key != old_key`) FIRST
/// 2. `.ocr` and `.ocr.busy`
/// 3. `.flat.png`
/// 4. old `.thumb.png` (always when `new_key != old_key`; for same-key only while `delete_old_thumb` is true)
/// 5. old `.share` (only when `delete_old_share` is true, i.e., after rebind succeeded)
/// 6. extra `.part` files for `old_key.ticks`
/// 7. `.marks` LAST; callers probe and skip deleting `.marks` whenever the old original
///    could not be deleted or is still present/unreadable.
fn ordered_cleanup_names(
    folder: &Folder,
    old_key: Key,
    new_key: Key,
    delete_old_original: bool,
    delete_old_thumb: bool,
    delete_old_share: bool,
) -> Vec<String> {
    let old_core = old_key.core_key();
    let new_core = new_key.core_key();
    let mut names = Vec::with_capacity(10);
    if delete_old_original && new_key != old_key {
        names.push(old_core.original_name());
    }
    names.push(old_core.ocr_name());
    names.push(old_core.ocr_busy_name());
    names.push(old_core.flat_name());
    if new_key != old_key || delete_old_thumb {
        names.push(old_core.thumb_name());
    }
    if new_key != old_key && delete_old_share {
        names.push(old_core.share_name());
    }
    for extra_part in folder
        .list_capture_part_names(old_key.ticks)
        .unwrap_or_default()
    {
        if extra_part != old_core.original_name()
            && extra_part != new_core.original_name()
            && !names.contains(&extra_part)
        {
            names.push(extra_part);
        }
    }
    names.push(old_core.marks_name());
    names
}

/// Replaces `key` with its rendered edited picture and permanently deletes the original picture,
/// marks, flat file, old thumbnail, old OCR files, and derived Agent Store items.
///
/// Must run on a background worker thread, never on the UI or capture thread.
pub fn make_edits_permanent(
    shared: &Arc<Shared>,
    folder: &Folder,
    key: Key,
    agent_dir_override: Option<&Path>,
) -> std::result::Result<PermanentOutcome, PermanentError> {
    if folder.has_session(key) {
        return Err(PermanentError::unchanged(
            "cannot make edits permanent on a session-only capture",
        ));
    }
    // Fail closed if a pending marker already exists or cannot be probed (never overwrite or delete it).
    if folder.has_permanent_pending(key.ticks) {
        return Err(PermanentError::unchanged(
            "permanent edit cleanup is already pending for this capture",
        ));
    }
    let Some(job_guard) = shared.permanent.begin(key.ticks) else {
        return Err(PermanentError::unchanged(
            "permanent edit already in progress for this capture",
        ));
    };
    let result = make_edits_permanent_inner(shared, folder, key, agent_dir_override);
    drop(job_guard);
    match &result {
        Ok(
            PermanentOutcome::Completed { new_key, .. }
            | PermanentOutcome::CompletedWithPendingCleanup { new_key, .. },
        ) => {
            if shared.ocr.enabled() {
                shared.ocr.enqueue(*new_key);
            }
        }
        Err(_) => {
            if shared.ocr.enabled()
                && !folder.has_permanent_pending(key.ticks)
                && folder.path(key, false).is_file()
            {
                shared.ocr.enqueue(key);
            }
        }
    }
    result
}

fn make_edits_permanent_inner(
    shared: &Arc<Shared>,
    folder: &Folder,
    key: Key,
    agent_dir_override: Option<&Path>,
) -> std::result::Result<PermanentOutcome, PermanentError> {
    // Step 1: cancel and await any live flat job for this capture, then read current marks.
    shared.flat.cancel_live(key);
    if !shared.flat.wait_for_key(key, Duration::from_secs(5)) {
        return Err(PermanentError::unchanged("flat writer busy"));
    }

    let marks_bytes = editor::with_edit_write_lock(|| folder.read_marks(key))?
        .ok_or("capture has no saved edits")?;
    let loaded = editor::decode_validated(key, &marks_bytes).ok_or("edits are unreadable")?;
    if loaded.doc.0.is_empty() {
        return Err(PermanentError::unchanged("capture has no saved edits"));
    }

    #[cfg(test)]
    check_fail_point(FailPoint::Render)?;

    let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
    let orig_img = editor::original(&codec, folder, key)?;
    let render = editor::render::Render::new(&orig_img, &loaded.doc)?;
    let (new_w, new_h) = (render.region.w as u32, render.region.h as u32);
    let new_key = Key {
        ticks: key.ticks,
        width: new_w,
        height: new_h,
    };
    let thumb_png = codec.encode(&render.thumbnail()?, Format::Png, false)?;

    // Step 2: encode clean unedited PNG (no szMk chunk) to a .part file, flush, hash, and validate.
    let mut rollback = UncommittedPartGuard {
        folder,
        part_path: None,
        pending_ticks: None,
    };
    let (part_path, new_len, new_sha256) = {
        let (part_path, mut part_file) = folder.open_permanent_part(new_key)?;
        rollback.part_path = Some(part_path.clone());

        #[cfg(test)]
        check_fail_point(FailPoint::WritePart)?;

        codec.write_edit(&part_file, Format::Png, &render)?;
        part_file.sync_all()?;

        #[cfg(test)]
        check_fail_point(FailPoint::Validate)?;

        part_file.seek(SeekFrom::Start(0))?;
        let mut staged_bytes = Vec::new();
        part_file
            .by_ref()
            .take(MAX_FLAT_PNG_BYTES.saturating_add(1))
            .read_to_end(&mut staged_bytes)?;
        validate_clean_png_bytes(
            &staged_bytes,
            (new_key.width, new_key.height),
            MAX_FLAT_PNG_BYTES,
        )
        .map_err(|r| format!("staged permanent PNG failed validation: {}", r.diagnostic()))?;
        let verified_img = codec.decode(&staged_bytes, false)?;
        if verified_img.width() != new_key.width || verified_img.height() != new_key.height {
            return Err(PermanentError::unchanged(
                "staged permanent PNG dimensions mismatch",
            ));
        }
        let len = staged_bytes.len() as u64;
        let digest = sha256(&staged_bytes);
        (part_path, len, digest)
    };

    let part_name = part_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("invalid staged part filename")?
        .to_owned();

    let old_core = key.core_key();
    let new_core = new_key.core_key();

    // Step 3: write and flush pending-cleanup record (create-new) BEFORE commit, then commit under edit lock.
    let commit_res = editor::with_edit_write_lock(|| -> Result<Option<Vec<u8>>> {
        if folder.has_permanent_pending(key.ticks) {
            return Err("permanent edit cleanup is already pending for this capture".into());
        }
        let current_marks = folder.read_marks(key)?;
        if current_marks.as_deref() != Some(&marks_bytes[..]) {
            return Err("edits changed while preparing permanent capture".into());
        }
        if !folder.path(key, false).is_file() {
            return Err("original capture is no longer present".into());
        }
        let share_bytes = if new_key != key {
            match folder.read_share(key) {
                Ok(b) => Some(b),
                Err(e)
                    if e.downcast_ref::<io::Error>()
                        .is_some_and(|ioe| ioe.kind() == io::ErrorKind::NotFound) =>
                {
                    None
                }
                Err(e) => return Err(format!("could not read share sidecar: {e}").into()),
            }
        } else {
            None
        };

        let pending_record = PermanentPendingRecord {
            old_key: old_core,
            new_key: new_core,
            part_name: Some(part_name.clone()),
            new_len,
            new_sha256,
            needs_thumb: true,
            needs_agent_cleanup: true,
            needs_share_rebind: share_bytes.is_some(),
        };
        let encoded_marker = pending_record.encode();
        if PermanentPendingRecord::decode(key.ticks, &encoded_marker).as_ref()
            != Some(&pending_record)
        {
            return Err("permanent pending marker failed self-check".into());
        }

        // Arm rollback marker deletion BEFORE calling create-new write (in case write fails after rename).
        rollback.pending_ticks = Some(key.ticks);
        folder.write_permanent_pending_create_new(key.ticks, &encoded_marker)?;

        #[cfg(test)]
        run_before_commit_hook(folder, key.ticks);

        #[cfg(test)]
        check_fail_point(FailPoint::Commit)?;

        let dest = folder.path(new_key, false);
        folder.rename_replace_permanent(&part_path, &dest, new_key == key)?;

        // Commit succeeded: disarm pre-commit rollback.
        rollback.part_path = None;
        rollback.pending_ticks = None;
        Ok(share_bytes)
    });

    let share_bytes_for_rebind = match commit_res {
        Ok(sb) => sb,
        Err(e) => {
            let clean = rollback.rollback();
            return if clean {
                Err(PermanentError::unchanged(e.to_string()))
            } else {
                Err(PermanentError::pending_cleanup(e.to_string()))
            };
        }
    };

    // Step 5: re-bind .share sidecar to new key when key changed (never upload or delete remote).
    let mut needs_share_rebind = share_bytes_for_rebind.is_some();
    if let Some(share_bytes) = share_bytes_for_rebind
        && new_key != key
    {
        match folder.write_share(new_key, &share_bytes) {
            Ok(()) => needs_share_rebind = false,
            Err(e) => log::recovered(format!("permanent edit share rebind deferred: {e}")),
        }
    }

    // Step 4: permanent deletion in strict order (old original first, marks LAST; never Recycle Bin).
    // If deleting the old original fails or a re-probe before deleting .marks does not see NotFound
    // (new_key != key), keep .marks on disk until a later pass confirms the old original is gone.
    let delete_names = ordered_cleanup_names(
        folder,
        key,
        new_key,
        new_key != key,
        true,
        new_key != key && !needs_share_rebind,
    );
    let old_orig_name = (new_key != key).then(|| old_core.original_name());
    let old_marks_name = old_core.marks_name();
    let mut old_orig_failed = false;
    let mut remaining = Vec::new();
    {
        let _ocr_gate = shared.ocr.lock_write_gate();
        shared.ocr.forget_key(key);
        if new_key != key {
            shared.ocr.forget_key(new_key);
        }
        for name in &delete_names {
            if name == &old_marks_name
                && (old_orig_failed
                    || (new_key != key
                        && probe_regular_file(&folder.path(key, false)) != ProbeState::NotFound))
            {
                log::recovered(format!(
                    "permanent edit cleanup deferred ({name}): old original still present or unreadable"
                ));
                remaining.push(name.clone());
                continue;
            }
            let p = folder.path_root().join(name);
            if let Err(e) = delete_permanently_with_retry(folder, &p) {
                log::recovered(format!("permanent edit cleanup deferred ({name}): {e}"));
                if old_orig_name.as_deref() == Some(name.as_str()) {
                    old_orig_failed = true;
                }
                remaining.push(name.clone());
            }
        }
    }

    let mut needs_thumb = true;
    let new_thumb_name = new_core.thumb_name();
    if !remaining.contains(&new_thumb_name) {
        match folder.write_thumbnail(new_key, &thumb_png) {
            Ok(()) => needs_thumb = false,
            Err(e) => log::recovered(format!("permanent edit thumbnail deferred: {e}")),
        }
    }

    // Step 6: delete Agent Store crops/pages derived from this capture.
    let resolved_agent_dir = agent_dir_override
        .map(Path::to_path_buf)
        .or_else(default_agent_dir);
    let (agent_removed, agent_failed) = resolved_agent_dir.as_deref().map_or((0, 0), |adir| {
        remove_agent_store_derivatives(adir, key.ticks)
    });
    let needs_agent_cleanup = agent_failed > 0;

    // Finalize or persist remaining cleanup state. A failed delete of the marker is NOT Completed.
    if remaining.is_empty() && !needs_thumb && !needs_share_rebind && !needs_agent_cleanup {
        match delete_permanently_with_retry(folder, &folder.permanent_pending_path(key.ticks)) {
            Ok(()) => Ok(PermanentOutcome::Completed {
                old_key: key,
                new_key,
                agent_removed,
            }),
            Err(e) => {
                log::recovered(format!("permanent edit marker delete deferred: {e}"));
                let updated = PermanentPendingRecord {
                    old_key: old_core,
                    new_key: new_core,
                    part_name: None,
                    new_len,
                    new_sha256,
                    needs_thumb: false,
                    needs_agent_cleanup: false,
                    needs_share_rebind: false,
                };
                let _ = folder.write_permanent_pending_replace(key.ticks, &updated.encode());
                Ok(PermanentOutcome::CompletedWithPendingCleanup {
                    old_key: key,
                    new_key,
                    remaining: 1,
                    agent_removed,
                })
            }
        }
    } else {
        let updated = PermanentPendingRecord {
            old_key: old_core,
            new_key: new_core,
            part_name: None,
            new_len,
            new_sha256,
            needs_thumb,
            needs_agent_cleanup,
            needs_share_rebind,
        };
        if let Err(e) = folder.write_permanent_pending_replace(key.ticks, &updated.encode()) {
            log::recovered(format!("permanent edit pending update: {e}"));
        }
        Ok(PermanentOutcome::CompletedWithPendingCleanup {
            old_key: key,
            new_key,
            remaining: remaining.len()
                + usize::from(needs_thumb)
                + usize::from(needs_share_rebind)
                + usize::from(needs_agent_cleanup),
            agent_removed,
        })
    }
}

/// Attempts recovery for a single capture's `permanent-pending-<ticks>.v1` marker.
/// Returns `Ok(true)` if the marker was resolved and deleted, `Ok(false)` if it remains.
fn recover_one_pending(
    shared: &Arc<Shared>,
    folder: &Folder,
    ticks: u64,
    agent_dir_override: Option<&Path>,
    codec: &mut Option<Codec>,
) -> Result<bool> {
    let Some(job_guard) = shared.permanent.begin(ticks) else {
        return Ok(false);
    };
    let Some(raw) = folder.read_permanent_pending(ticks)? else {
        return Ok(false);
    };
    let Some(rec) = PermanentPendingRecord::decode(ticks, &raw) else {
        log::recovered(format!(
            "permanent edit recovery: invalid pending marker for ticks={ticks}; keeping fail-closed"
        ));
        return Ok(false);
    };
    let old_key = key_from_core(rec.old_key);
    let new_key = key_from_core(rec.new_key);
    let same_key = old_key == new_key;

    let new_state = probe_new_file_hash(&folder.path(new_key, false), rec.new_len, &rec.new_sha256);
    let part_state = match rec.part_name.as_deref() {
        Some(p) => probe_regular_file(&folder.path_root().join(p)),
        None => ProbeState::NotFound,
    };
    let old_state = probe_regular_file(&folder.path(old_key, false));

    match decide_permanent_recovery(rec.part_name.is_some(), new_state, part_state, old_state) {
        RecoveryDecision::UnknownKeepMarker => {
            log::recovered(format!(
                "permanent edit recovery: state unknown for ticks={ticks} (new={new_state:?}, part={part_state:?}, old={old_state:?}); keeping fail-closed"
            ));
            return Ok(false);
        }
        RecoveryDecision::NotCommittedRollback => {
            // Delete MARKER FIRST (with retry); delete `.part` ONLY after marker is confirmed gone.
            if let Err(e) =
                delete_permanently_with_retry(folder, &folder.permanent_pending_path(ticks))
            {
                log::recovered(format!(
                    "permanent edit rollback marker delete deferred for ticks={ticks}: {e}"
                ));
                return Ok(false);
            }
            if let Some(ref part_name) = rec.part_name {
                let _ = delete_permanently_with_retry(folder, &folder.path_root().join(part_name));
            }
            drop(job_guard);
            if shared.ocr.enabled() && folder.path(old_key, false).is_file() {
                shared.ocr.enqueue(old_key);
            }
            shared
                .changed
                .store(true, std::sync::atomic::Ordering::Release);
            let _ = shared.post(&shared.window, crate::library::CHANGED);
            return Ok(true);
        }
        RecoveryDecision::Committed => {}
    }

    let all_not_found = rec.part_name.is_some()
        && new_state == NewFileState::NotFound
        && part_state == ProbeState::NotFound
        && old_state == ProbeState::NotFound;
    if all_not_found {
        #[cfg(test)]
        run_before_marker_reread_hook(folder, ticks);
        match folder.read_permanent_pending(ticks) {
            Ok(Some(raw_again)) if raw_again == raw => {}
            _ => {
                log::recovered(format!(
                    "permanent edit recovery: marker changed or unreadable after probes for ticks={ticks}; keeping fail-closed"
                ));
                return Ok(false);
            }
        }
        #[cfg(test)]
        run_after_recovery_probes_hook(folder, ticks);
    }

    // Commit already succeeded: finish share rebind, old-file cleanup, thumbnail, and Agent Store cleanup.
    let mut needs_share_rebind = rec.needs_share_rebind;
    if !same_key {
        match folder.read_share(old_key) {
            Ok(share_bytes) => {
                if !folder.share_path(new_key).is_file() {
                    match folder.write_share(new_key, &share_bytes) {
                        Ok(()) => needs_share_rebind = false,
                        Err(e) => {
                            needs_share_rebind = true;
                            log::recovered(format!("permanent recovery share rebind: {e}"));
                        }
                    }
                } else {
                    needs_share_rebind = false;
                }
            }
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|ioe| ioe.kind() == io::ErrorKind::NotFound) =>
            {
                if folder.share_path(new_key).is_file() || !needs_share_rebind {
                    needs_share_rebind = false;
                }
            }
            Err(e) => {
                needs_share_rebind = true;
                log::recovered(format!("permanent recovery share read: {e}"));
            }
        }
    } else {
        needs_share_rebind = false;
    }

    let delete_old_share = !same_key && !needs_share_rebind;
    let delete_old_original = !same_key && !all_not_found;
    let mut delete_names = ordered_cleanup_names(
        folder,
        old_key,
        new_key,
        delete_old_original,
        rec.needs_thumb,
        delete_old_share,
    );
    if let Some(ref part_name) = rec.part_name
        && part_name != &rec.old_key.original_name()
        && part_name != &rec.new_key.original_name()
        && !delete_names.contains(part_name)
    {
        // Delete leftover staged part before marks.
        let insert_at = delete_names.len().saturating_sub(1);
        delete_names.insert(insert_at, part_name.clone());
    }

    let old_orig_name = delete_old_original.then(|| rec.old_key.original_name());
    let old_marks_name = rec.old_key.marks_name();
    let mut old_orig_failed = false;
    let mut remaining = Vec::new();
    {
        let _ocr_gate = shared.ocr.lock_write_gate();
        shared.ocr.forget_key(old_key);
        if !same_key {
            shared.ocr.forget_key(new_key);
        }
        for name in &delete_names {
            if name == &old_marks_name
                && (old_orig_failed
                    || ((!same_key || all_not_found)
                        && probe_regular_file(&folder.path(old_key, false))
                            != ProbeState::NotFound))
            {
                log::recovered(format!(
                    "permanent recovery cleanup deferred ({name}): old original still present or unreadable"
                ));
                remaining.push(name.clone());
                continue;
            }
            let p = folder.path_root().join(name);
            if let Err(e) = delete_permanently_with_retry(folder, &p) {
                log::recovered(format!("permanent recovery cleanup deferred ({name}): {e}"));
                if old_orig_name.as_deref() == Some(name.as_str()) {
                    old_orig_failed = true;
                }
                remaining.push(name.clone());
            }
        }
    }

    let mut needs_thumb = rec.needs_thumb;
    let new_thumb_name = rec.new_key.thumb_name();
    if needs_thumb && !remaining.contains(&new_thumb_name) {
        if new_state == NewFileState::NotFound {
            // New capture was already removed externally; do not block old-file cleanup forever.
            needs_thumb = false;
        } else {
            let c = match codec.as_ref() {
                Some(c) => c,
                None => {
                    *codec = Some(Codec::with_mode(COINIT_APARTMENTTHREADED)?);
                    codec.as_ref().unwrap()
                }
            };
            match editor::original(c, folder, new_key)
                .and_then(|img| c.encode(&img, Format::Png, true))
                .and_then(|thumb| folder.write_thumbnail(new_key, &thumb))
            {
                Ok(()) => needs_thumb = false,
                Err(e) => log::recovered(format!("permanent recovery thumbnail deferred: {e}")),
            }
        }
    }

    let mut needs_agent_cleanup = rec.needs_agent_cleanup;
    if needs_agent_cleanup {
        let resolved_agent_dir = agent_dir_override
            .map(Path::to_path_buf)
            .or_else(default_agent_dir);
        let (_, agent_failed) = resolved_agent_dir
            .as_deref()
            .map_or((0, 0), |adir| remove_agent_store_derivatives(adir, ticks));
        needs_agent_cleanup = agent_failed > 0;
    }

    if remaining.is_empty() && !needs_thumb && !needs_share_rebind && !needs_agent_cleanup {
        match delete_permanently_with_retry(folder, &folder.permanent_pending_path(ticks)) {
            Ok(()) => {
                drop(job_guard);
                if shared.ocr.enabled() && new_state != NewFileState::NotFound {
                    shared.ocr.enqueue(new_key);
                }
                shared
                    .changed
                    .store(true, std::sync::atomic::Ordering::Release);
                let _ = shared.post(&shared.window, crate::library::CHANGED);
                Ok(true)
            }
            Err(e) => {
                log::recovered(format!("permanent recovery marker delete deferred: {e}"));
                let updated = PermanentPendingRecord {
                    old_key: rec.old_key,
                    new_key: rec.new_key,
                    part_name: if all_not_found { rec.part_name } else { None },
                    new_len: rec.new_len,
                    new_sha256: rec.new_sha256,
                    needs_thumb: false,
                    needs_agent_cleanup: false,
                    needs_share_rebind: false,
                };
                let _ = folder.write_permanent_pending_replace(ticks, &updated.encode());
                Ok(false)
            }
        }
    } else {
        // Never promote an all-NotFound marker to part_name = None: if the folder came back
        // online with an uncommitted original, keeping part_name preserves safe rollback.
        let updated = PermanentPendingRecord {
            old_key: rec.old_key,
            new_key: rec.new_key,
            part_name: if all_not_found { rec.part_name } else { None },
            new_len: rec.new_len,
            new_sha256: rec.new_sha256,
            needs_thumb,
            needs_agent_cleanup,
            needs_share_rebind,
        };
        if let Err(e) = folder.write_permanent_pending_replace(ticks, &updated.encode()) {
            log::recovered(format!("permanent recovery pending update: {e}"));
        }
        Ok(false)
    }
}

/// Attempts recovery for a single capture's pending marker (used before user delete).
pub fn recover_permanent_pending_for_ticks(
    shared: &Arc<Shared>,
    folder: &Folder,
    ticks: u64,
    agent_dir_override: Option<&Path>,
) -> bool {
    let mut codec: Option<Codec> = None;
    match recover_one_pending(shared, folder, ticks, agent_dir_override, &mut codec) {
        Ok(resolved) => resolved,
        Err(e) => {
            log::recovered(format!(
                "permanent edit recovery failed for ticks={ticks}: {e}"
            ));
            false
        }
    }
}

/// Processes any `permanent-pending-<ticks>.v1` crash/retry markers left in `folder`.
/// One unreadable or invalid marker is logged and skipped so other captures still recover.
pub fn recover_permanent_pending(shared: &Arc<Shared>, folder: &Folder) -> Result<usize> {
    recover_permanent_pending_with_agent_dir(shared, folder, None)
}

pub fn recover_permanent_pending_with_agent_dir(
    shared: &Arc<Shared>,
    folder: &Folder,
    agent_dir_override: Option<&Path>,
) -> Result<usize> {
    let ticks_list = folder.list_permanent_pending_ticks()?;
    if ticks_list.is_empty() {
        return Ok(0);
    }
    let mut codec: Option<Codec> = None;
    let mut recovered_count = 0usize;

    for ticks in ticks_list {
        match recover_one_pending(shared, folder, ticks, agent_dir_override, &mut codec) {
            Ok(true) => recovered_count += 1,
            Ok(false) => {}
            Err(e) => {
                log::recovered(format!(
                    "permanent edit recovery error for ticks={ticks}: {e}; continuing"
                ));
            }
        }
    }

    Ok(recovered_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{files::Temp, flat};
    use crate::library::editor::{Doc, Mark, Style, Tool};
    use screenz_core::{
        Bgra8Image,
        history_edits::{
            CaptureBytesDecision, CaptureDecision, FsHistoryReader, RefuseReason, decide_capture,
            decide_capture_with_bytes,
        },
        ocr::encode as encode_ocr,
    };
    use std::collections::BTreeMap;
    use std::os::windows::fs::OpenOptionsExt;

    /// Builds a synthetic image containing a distinct 64-byte BGRA pixel pattern in `secret_rect`.
    fn make_image_with_secret_pattern(
        w: u32,
        h: u32,
        secret_rect: (u32, u32, u32, u32),
    ) -> (Bgra8Image, [u8; 64]) {
        let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
        // Neutral background.
        for px in img.pixels_mut().as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[240, 240, 240, 255]);
        }
        // Build a unique 64-byte sequence (16 distinct BGRA pixels).
        let mut pattern = [0u8; 64];
        for i in 0..16usize {
            pattern[i * 4] = (31 + i * 13) as u8;
            pattern[i * 4 + 1] = (17 + i * 11) as u8;
            pattern[i * 4 + 2] = (200usize.wrapping_sub(i * 9)) as u8;
            pattern[i * 4 + 3] = 255;
        }
        let (sx, sy, sw, sh) = secret_rect;
        let stride = (w as usize) * 4;
        let pixels = img.pixels_mut();
        for y in sy..(sy + sh).min(h) {
            let row = &mut pixels[(y as usize) * stride..(y as usize + 1) * stride];
            for x in sx..(sx + sw).min(w) {
                let pi = ((x - sx) as usize % 16) * 4;
                let off = (x as usize) * 4;
                row[off..off + 4].copy_from_slice(&pattern[pi..pi + 4]);
            }
        }
        (img, pattern)
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    fn folder_snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut map = BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.metadata().unwrap().is_file() {
                map.insert(name, fs::read(entry.path()).unwrap());
            }
        }
        map
    }

    fn seed_capture(folder: &Folder, ticks: u64, img: &Bgra8Image, codec: &Codec) -> Key {
        let key = Key {
            ticks,
            width: img.width(),
            height: img.height(),
        };
        folder.save(key, img, codec, u64::MAX).unwrap()
    }

    #[test]
    fn t1_same_key_and_new_key_permanent_edits_scrub_secret_pixels_and_skip_recycle_bin()
    -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let recycle_before = crate::library::actions::recycle_call_count_for_test();

        // --- Case 1: Same-key (blur + text + arrow) ---
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, secret_64) = make_image_with_secret_pattern(160, 120, (20, 20, 64, 32));
            assert!(contains_bytes(img.pixels(), &secret_64));
            let key = seed_capture(&folder, 133_900_000_000_001_001, &img, &codec);

            let mut text_mark =
                Mark::new(Tool::Text, (10, 66), (150, 114), Style::default_for(key));
            text_mark.text = "OK".into();
            let doc = Doc(vec![
                Mark::new(Tool::Blur, (16, 16), (92, 58), Style::default_for(key)),
                text_mark,
                Mark::new(Tool::Arrow, (100, 20), (140, 60), Style::default_for(key)),
            ]);
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            let old_flat_pixels = codec.decode(&fs::read(folder.flat_path(key))?, false)?;

            let shared = Arc::new(Shared::default());
            let outcome = make_edits_permanent(&shared, &folder, key, None)?;
            assert_eq!(
                outcome,
                PermanentOutcome::Completed {
                    old_key: key,
                    new_key: key,
                    agent_removed: 0,
                }
            );

            // Folder holds ONLY new original + its thumbnail.
            let files: Vec<String> = folder_snapshot(&temp.0).into_keys().collect();
            assert_eq!(files, vec![key.name(false), key.name(true)]);

            // No file in the folder (raw or decoded) contains the 64-byte secret pattern.
            for (name, bytes) in folder_snapshot(&temp.0) {
                assert!(
                    !contains_bytes(&bytes, &secret_64),
                    "raw bytes of {name} still contain secret pattern"
                );
                let decoded = codec.decode(&bytes, false)?;
                assert!(
                    !contains_bytes(decoded.pixels(), &secret_64),
                    "decoded pixels of {name} still contain secret pattern"
                );
            }

            // New original PNG has no szMk chunk and matches old flat pixels bit-for-bit.
            let new_png = fs::read(folder.path(key, false))?;
            validate_clean_png_bytes(&new_png, (key.width, key.height), MAX_FLAT_PNG_BYTES)
                .expect("new original must be clean unedited PNG without szMk");
            let new_pixels = codec.decode(&new_png, false)?;
            assert_eq!(new_pixels.width(), old_flat_pixels.width());
            assert_eq!(new_pixels.height(), old_flat_pixels.height());
            assert_eq!(new_pixels.pixels(), old_flat_pixels.pixels());
        }

        // --- Case 2: New-key (crop + blur) ---
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            // Put secret pattern outside the crop (top-left) AND inside a blurred sub-region.
            let (img, secret_64) = make_image_with_secret_pattern(200, 160, (10, 10, 80, 32));
            let key = seed_capture(&folder, 133_900_000_000_001_002, &img, &codec);

            let doc = Doc(vec![
                Mark::new(Tool::Crop, (100, 60), (190, 140), Style::default_for(key)),
                Mark::new(Tool::Blur, (110, 70), (160, 110), Style::default_for(key)),
            ]);
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            let old_flat_pixels = codec.decode(&fs::read(folder.flat_path(key))?, false)?;
            let expected_new_key = Key {
                ticks: key.ticks,
                width: old_flat_pixels.width(),
                height: old_flat_pixels.height(),
            };
            assert_ne!(expected_new_key, key);

            let shared = Arc::new(Shared::default());
            let outcome = make_edits_permanent(&shared, &folder, key, None)?;
            assert_eq!(
                outcome,
                PermanentOutcome::Completed {
                    old_key: key,
                    new_key: expected_new_key,
                    agent_removed: 0,
                }
            );

            // Folder holds ONLY new_key original + new_key thumbnail; no old-key files, marks, flat, or parts.
            let files: Vec<String> = folder_snapshot(&temp.0).into_keys().collect();
            assert_eq!(
                files,
                vec![expected_new_key.name(false), expected_new_key.name(true)]
            );
            for (_name, bytes) in folder_snapshot(&temp.0) {
                assert!(!contains_bytes(&bytes, &secret_64));
                let decoded = codec.decode(&bytes, false)?;
                assert!(!contains_bytes(decoded.pixels(), &secret_64));
            }
            let new_pixels =
                codec.decode(&fs::read(folder.path(expected_new_key, false))?, false)?;
            assert_eq!(new_pixels.pixels(), old_flat_pixels.pixels());
        }

        assert_eq!(
            crate::library::actions::recycle_call_count_for_test(),
            recycle_before,
            "permanent edits must never call the Recycle Bin API"
        );
        Ok(())
    }

    #[test]
    fn t2_ocr_file_and_queues_cleared_and_new_ocr_enqueued() -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let (img, _) = make_image_with_secret_pattern(160, 120, (20, 20, 64, 32));
        let key = seed_capture(&folder, 133_900_000_000_002_001, &img, &codec);

        // Seed an OCR sidecar containing a synthetic marker word and busy marker.
        let word = "CONFIDENTIAL_MARKER_9911";
        let ocr_doc = screenz_core::ocr::OcrDocument {
            width: key.width,
            height: key.height,
            partial: false,
            failed: false,
            text: word.into(),
            words: vec![screenz_core::ocr::OcrWord {
                text_off: 0,
                text_len: word.len() as u32,
                x: 20,
                y: 20,
                w: 40,
                h: 12,
            }],
        };
        folder.write_ocr(
            key,
            &encode_ocr(key.ticks, &ocr_doc).ok_or("encode ocr failed")?,
        )?;
        folder.write_ocr_busy(key, 1)?;
        assert!(folder.ocr_path(key).is_file());
        assert!(folder.ocr_busy_path(key).is_file());

        let doc = Doc(vec![Mark::new(
            Tool::Crop,
            (80, 40),
            (150, 110),
            Style::default_for(key),
        )]);
        editor::save_returning_marks(&folder, key, &doc, Some(&img))?;

        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        shared.ocr.record_failed_key(key);

        let outcome = make_edits_permanent(&shared, &folder, key, None)?;
        let new_key = outcome.new_key();
        assert_ne!(new_key, key);

        // Old .ocr and .ocr.busy are gone from disk; marker word is nowhere in any file.
        assert!(!folder.ocr_path(key).exists());
        assert!(!folder.ocr_busy_path(key).exists());
        for bytes in folder_snapshot(&temp.0).values() {
            assert!(!contains_bytes(bytes, b"CONFIDENTIAL_MARKER_9911"));
        }
        // Old key removed from failed set; new key queued for OCR.
        assert_eq!(shared.ocr.unread_errors_in(&[key]), 0);
        assert_eq!(shared.ocr.take_priority_for_test(), Some(new_key));
        Ok(())
    }

    #[test]
    fn t3_failure_injection_preserves_folder_and_locked_cleanup_blocks_agents_until_recovery()
    -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // 1. Pre-commit failures at each stage -> folder is byte-identical to before.
        for point in [
            FailPoint::Render,
            FailPoint::WritePart,
            FailPoint::Validate,
            FailPoint::Commit,
        ] {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 40, 20));
            let key = seed_capture(&folder, 133_900_000_000_003_001, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(key),
            )]);
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);

            let before = folder_snapshot(&temp.0);
            set_fail_point(Some(point));
            let err = make_edits_permanent(&shared, &folder, key, None);
            set_fail_point(None);
            assert!(err.is_err(), "expected failure at {point:?}");
            assert_eq!(
                folder_snapshot(&temp.0),
                before,
                "folder must be byte-identical after pre-commit failure at {point:?}"
            );
        }

        // 2. Post-commit locked files (locked .ocr, locked old original in new-key case, locked thumb)
        //    -> pending marker written, agent readers refuse, restart recovery finishes once unlocked.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(160, 120, (10, 10, 40, 20));
            let key = seed_capture(&folder, 133_900_000_000_003_002, &img, &codec);
            let ocr_doc = screenz_core::ocr::OcrDocument {
                width: key.width,
                height: key.height,
                partial: false,
                failed: false,
                text: "LOCKED_OCR_WORD".into(),
                words: vec![],
            };
            folder.write_ocr(
                key,
                &encode_ocr(key.ticks, &ocr_doc).ok_or("encode ocr failed")?,
            )?;
            let doc = Doc(vec![Mark::new(
                Tool::Crop,
                (60, 40),
                (150, 110),
                Style::default_for(key),
            )]);
            editor::save_returning_marks(&folder, key, &doc, Some(&img))?;

            // Hold non-delete-sharing handles on old original, old thumb, and old .ocr.
            let lock_orig = fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // FILE_SHARE_READ only (blocks DELETE)
                .open(folder.path(key, false))?;
            let lock_thumb = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(folder.path(key, true))?;
            let lock_ocr = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(folder.ocr_path(key))?;

            let outcome = make_edits_permanent(&shared, &folder, key, None)?;
            let new_key = match outcome {
                PermanentOutcome::CompletedWithPendingCleanup {
                    new_key, remaining, ..
                } => {
                    // old original, old thumb, old ocr, AND marks (kept because old original stayed).
                    assert_eq!(remaining, 4);
                    new_key
                }
                other => panic!("expected CompletedWithPendingCleanup, got {other:?}"),
            };
            assert!(folder.permanent_pending_path(key.ticks).is_file());
            assert!(
                folder.marks_path(key).is_file(),
                "marks must stay on disk while old original could not be deleted"
            );

            // While pending marker exists, FsHistoryReader refuses BOTH old_key and new_key.
            let mut reader = FsHistoryReader;
            for k in [key.core_key(), new_key.core_key()] {
                assert_eq!(
                    decide_capture(&mut reader, &temp.0, k, MAX_FLAT_PNG_BYTES),
                    CaptureDecision::Refuse(RefuseReason::PermanentPending)
                );
                assert_eq!(
                    decide_capture_with_bytes(&mut reader, &temp.0, k, MAX_FLAT_PNG_BYTES),
                    CaptureBytesDecision::Refuse(RefuseReason::PermanentPending)
                );
            }

            // Release locks and run startup recovery -> completes cleanup and removes pending marker.
            drop(lock_orig);
            drop(lock_thumb);
            drop(lock_ocr);
            let recovered = recover_permanent_pending(&shared, &folder)?;
            assert_eq!(recovered, 1);
            assert!(!folder.permanent_pending_path(key.ticks).exists());
            let files: Vec<String> = folder_snapshot(&temp.0).into_keys().collect();
            assert_eq!(files, vec![new_key.name(false), new_key.name(true)]);
            assert_eq!(
                decide_capture(&mut reader, &temp.0, new_key.core_key(), MAX_FLAT_PNG_BYTES),
                CaptureDecision::Original
            );
        }
        Ok(())
    }

    #[test]
    fn t4_crash_recovery_handles_every_half_done_state_and_never_deletes_only_copy() -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // Helper to seed an edited capture and return (temp, folder, old_key, new_key, clean_new_png).
        let setup_crop = |ticks: u64| -> Result<(Temp, Folder, Key, Key, Vec<u8>)> {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(160, 120, (10, 10, 40, 20));
            let old_key = seed_capture(&folder, ticks, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Crop,
                (60, 40),
                (150, 110),
                Style::default_for(old_key),
            )]);
            let marks = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                old_key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            let render = editor::render::Render::new(&img, &doc)?;
            let (nw, nh) = (render.region.w as u32, render.region.h as u32);
            let new_key = Key {
                ticks,
                width: nw,
                height: nh,
            };
            let mut clean_png = Vec::new();
            let (tp, mut tf) = folder.open_permanent_part(new_key)?;
            codec.write_edit(&tf, Format::Png, &render)?;
            tf.seek(SeekFrom::Start(0))?;
            tf.read_to_end(&mut clean_png)?;
            drop(tf);
            folder.delete_path_permanently(&tp)?;
            Ok((temp, folder, old_key, new_key, clean_png))
        };

        // State 1: Crash with uncommitted new .part only (new-key case) -> reverts cleanly, keeps original pixels.
        {
            let (temp, folder, old_key, new_key, clean_png) = setup_crop(133_900_000_000_004_001)?;
            let orig_decoded = codec.decode(&fs::read(folder.path(old_key, false))?, false)?;
            let part_name = format!("{}.9999.1.part", new_key.name(false));
            fs::write(temp.0.join(&part_name), &clean_png)?;
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: Some(part_name.clone()),
                new_len: clean_png.len() as u64,
                new_sha256: sha256(&clean_png),
                needs_thumb: true,
                needs_agent_cleanup: true,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;

            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(!temp.0.join(&part_name).exists());
            assert!(!folder.permanent_pending_path(old_key.ticks).exists());
            let after_decoded = codec.decode(&fs::read(folder.path(old_key, false))?, false)?;
            assert_eq!(after_decoded.pixels(), orig_decoded.pixels());
            assert!(folder.marks_path(old_key).is_file());
            assert!(folder.flat_path(old_key).is_file());
        }

        // State 2: Crash directly after new-key commit (part_name=Some, part gone, new_key matches hash) -> completes to flat pixels.
        {
            let (temp, folder, old_key, new_key, clean_png) = setup_crop(133_900_000_000_004_002)?;
            let expected_decoded = codec.decode(&clean_png, false)?;
            fs::write(folder.path(new_key, false), &clean_png)?;
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: Some(format!("{}.9999.2.part", new_key.name(false))),
                new_len: clean_png.len() as u64,
                new_sha256: sha256(&clean_png),
                needs_thumb: true,
                needs_agent_cleanup: true,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;

            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            let files: Vec<String> = folder_snapshot(&temp.0).into_keys().collect();
            assert_eq!(files, vec![new_key.name(false), new_key.name(true)]);
            let after_decoded = codec.decode(&fs::read(folder.path(new_key, false))?, false)?;
            assert_eq!(after_decoded.pixels(), expected_decoded.pixels());
        }

        // State 3a: Same-key crash AFTER commit (new PNG matches hash, old marks & flat remain) -> completes to edited pixels.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 40, 20));
            let key = seed_capture(&folder, 133_900_000_000_004_003, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(key),
            )]);
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            // Render the real clean edited PNG and commit it in place (simulating post-commit crash).
            let render = editor::render::Render::new(&img, &doc)?;
            let mut clean_png = Vec::new();
            let (tp, mut tf) = folder.open_permanent_part(key)?;
            codec.write_edit(&tf, Format::Png, &render)?;
            tf.seek(SeekFrom::Start(0))?;
            tf.read_to_end(&mut clean_png)?;
            drop(tf);
            folder.delete_path_permanently(&tp)?;
            let expected_decoded = codec.decode(&clean_png, false)?;
            fs::write(folder.path(key, false), &clean_png)?;

            let rec = PermanentPendingRecord {
                old_key: key.core_key(),
                new_key: key.core_key(),
                part_name: Some(format!("{}.9999.2.part", key.name(false))),
                new_len: clean_png.len() as u64,
                new_sha256: sha256(&clean_png),
                needs_thumb: true,
                needs_agent_cleanup: true,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(key.ticks, &rec.encode())?;

            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            let files: Vec<String> = folder_snapshot(&temp.0).into_keys().collect();
            assert_eq!(files, vec![key.name(false), key.name(true)]);
            let after_decoded = codec.decode(&fs::read(folder.path(key, false))?, false)?;
            assert_eq!(after_decoded.pixels(), expected_decoded.pixels());
        }

        // State 3b (interrupted rollback regression): Same-key marker present, .part GONE,
        // original still UNEDITED (hash differs!) -> MUST rollback, KEEP marks/flat/unedited pixels, remove marker.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 40, 20));
            let key = seed_capture(&folder, 133_900_000_000_004_005, &img, &codec);
            let orig_decoded = codec.decode(&fs::read(folder.path(key, false))?, false)?;
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(key),
            )]);
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            let render = editor::render::Render::new(&img, &doc)?;
            let mut edited_png = Vec::new();
            let (tp, mut tf) = folder.open_permanent_part(key)?;
            codec.write_edit(&tf, Format::Png, &render)?;
            tf.seek(SeekFrom::Start(0))?;
            tf.read_to_end(&mut edited_png)?;
            drop(tf);
            folder.delete_path_permanently(&tp)?;

            // Marker has hash of edited_png, .part is gone, disk still has UNEDITED original.
            let rec = PermanentPendingRecord {
                old_key: key.core_key(),
                new_key: key.core_key(),
                part_name: Some(format!("{}.9999.5.part", key.name(false))),
                new_len: edited_png.len() as u64,
                new_sha256: sha256(&edited_png),
                needs_thumb: true,
                needs_agent_cleanup: true,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(key.ticks, &rec.encode())?;

            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(!folder.permanent_pending_path(key.ticks).exists());
            assert!(folder.marks_path(key).is_file(), "marks must be kept");
            assert!(folder.flat_path(key).is_file(), "flat must be kept");
            let after_decoded = codec.decode(&fs::read(folder.path(key, false))?, false)?;
            assert_eq!(after_decoded.pixels(), orig_decoded.pixels());
        }

        // State 4: Same-key crash BEFORE commit (part still present) -> deletes marker first, then part; keeps original/marks/flat.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 40, 20));
            let key = seed_capture(&folder, 133_900_000_000_004_004, &img, &codec);
            let orig_decoded = codec.decode(&fs::read(folder.path(key, false))?, false)?;
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(key),
            )]);
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            let part_name = format!("{}.9999.3.part", key.name(false));
            fs::write(temp.0.join(&part_name), b"partial")?;
            let rec = PermanentPendingRecord {
                old_key: key.core_key(),
                new_key: key.core_key(),
                part_name: Some(part_name.clone()),
                new_len: 9999,
                new_sha256: [0x55; 32],
                needs_thumb: true,
                needs_agent_cleanup: true,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(key.ticks, &rec.encode())?;

            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(!temp.0.join(&part_name).exists());
            assert!(!folder.permanent_pending_path(key.ticks).exists());
            let after_decoded = codec.decode(&fs::read(folder.path(key, false))?, false)?;
            assert_eq!(after_decoded.pixels(), orig_decoded.pixels());
            assert!(folder.marks_path(key).is_file());
            assert!(folder.flat_path(key).is_file());
        }

        Ok(())
    }

    #[test]
    fn t5_races_with_flat_backfill_retention_save_delete_and_external_reader() -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // 5a. Concurrent live flat writer + backfill pass racing against permanent edit.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 48, 28));
            let key = seed_capture(&folder, 133_900_000_000_005_001, &img, &codec);
            let doc = Doc(vec![
                Mark::new(Tool::Blur, (14, 14), (72, 52), Style::default_for(key)),
                Mark::new(Tool::Crop, (8, 8), (120, 104), Style::default_for(key)),
            ]);
            let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img))?;
            // Queue both a live flat job and a backfill pass immediately before permanent edit.
            shared.flat.enqueue_live(&shared, temp.0.clone(), key, None);
            shared
                .flat
                .request_backfill(&shared, temp.0.clone(), Duration::ZERO);

            let outcome = make_edits_permanent(&shared, &folder, key, None)?;
            let new_key = outcome.new_key();
            assert_ne!(new_key, key);
            assert!(matches!(outcome, PermanentOutcome::Completed { .. }));
            // Wait for flat worker to drain; neither old flat nor new flat may exist afterwards.
            shared.flat.wait_for_key(key, Duration::from_secs(5));
            assert!(!folder.flat_path(key).exists());
            assert!(!folder.marks_path(key).exists());
            assert!(!folder.path(key, false).exists());
            assert!(folder.path(new_key, false).is_file());
            assert!(!folder.flat_path(new_key).exists());
            assert!(!folder.marks_path(new_key).exists());
            // History total_bytes equals exact on-disk sum of new capture + thumbnail.
            let expected_bytes = fs::metadata(folder.path(new_key, false))?.len()
                + fs::metadata(folder.path(new_key, true))?.len();
            assert_eq!(folder.total_bytes()?, expected_bytes);
        }

        // 5b. Retention eviction racing against an active permanent job skips the capture,
        // and once complete treats the new capture as a normal capture with the original ticks.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 36, 20));
            let old_cap = seed_capture(&folder, 133_900_000_000_005_010, &img, &codec);
            let newer_cap = seed_capture(&folder, 133_900_000_000_005_020, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(old_cap),
            )]);
            let _ = editor::save_returning_marks(&folder, old_cap, &doc, Some(&img))?;

            // Hold active permanent guard for old_cap: retention with items=1 must skip old_cap.
            let guard = shared.permanent.begin(old_cap.ticks).unwrap();
            folder.retain_with_permanent(
                crate::history::Limits {
                    items: 1,
                    bytes: u64::MAX,
                },
                &shared.pinned,
                Some(newer_cap),
                None,
                &shared.permanent,
            )?;
            assert!(folder.path(old_cap, false).is_file());
            drop(guard);

            // Now complete the permanent edit; original ticks stay older than newer_cap.
            let outcome = make_edits_permanent(&shared, &folder, old_cap, None)?;
            assert!(matches!(outcome, PermanentOutcome::Completed { .. }));
            assert_eq!(outcome.new_key().ticks, old_cap.ticks);
            // Retention now evicts the permanently edited capture normally by its original ticks.
            folder.retain_with_permanent(
                crate::history::Limits {
                    items: 1,
                    bytes: u64::MAX,
                },
                &shared.pinned,
                Some(newer_cap),
                None,
                &shared.permanent,
            )?;
            assert!(!folder.path(outcome.new_key(), false).exists());
            assert!(folder.path(newer_cap, false).is_file());
        }

        // 5c. Concurrent editor save while a permanent pending marker is present is refused
        // under the edit lock, and a concurrent delete waits until permanent job finishes.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 36, 20));
            let key = seed_capture(&folder, 133_900_000_000_005_030, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(key),
            )]);
            let rec = PermanentPendingRecord {
                old_key: key.core_key(),
                new_key: key.core_key(),
                part_name: None,
                new_len: 128,
                new_sha256: [0x33; 32],
                needs_thumb: false,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(key.ticks, &rec.encode())?;
            assert!(editor::save_returning_marks(&folder, key, &doc, None).is_err());
            let _ = folder.delete_path_permanently(&folder.permanent_pending_path(key.ticks));

            // Delete waits for active permanent job on another thread (no deadlock, runs after).
            let shared_bg = Arc::clone(&shared);
            let folder_bg = Folder::open(&temp.0)?;
            let active = shared.permanent.begin(key.ticks).unwrap();
            let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag_bg = Arc::clone(&flag);
            let h = thread::spawn(move || {
                crate::library::actions::run_delete_with_cancel(&shared_bg, &folder_bg, key, || {
                    assert!(!shared_bg.permanent.is_active(key.ticks));
                    flag_bg.store(true, std::sync::atomic::Ordering::Release);
                    Ok("Deleted")
                })
                .unwrap()
            });
            thread::sleep(Duration::from_millis(40));
            assert!(!flag.load(std::sync::atomic::Ordering::Acquire));
            drop(active);
            assert_eq!(h.join().unwrap(), "Deleted");
            assert!(flag.load(std::sync::atomic::Ordering::Acquire));
        }

        // 5d. External reader holding original PNG open without FILE_SHARE_DELETE:
        // same-key replacement fails pre-commit cleanly and leaves folder intact.
        {
            use std::os::windows::fs::OpenOptionsExt;
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 36, 20));
            let key = seed_capture(&folder, 133_900_000_000_005_040, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(key),
            )]);
            let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img))?;
            let before = folder_snapshot(&temp.0);
            let lock = fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // FILE_SHARE_READ only, no delete/write
                .open(folder.path(key, false))?;
            assert!(make_edits_permanent(&shared, &folder, key, None).is_err());
            drop(lock);
            assert_eq!(folder_snapshot(&temp.0), before);
        }

        shared.flat.stop_and_join(Duration::from_secs(5));
        Ok(())
    }

    #[test]
    fn t6_share_rebind_and_agent_store_derivatives_cleanup() -> Result<()> {
        let temp_root = Temp::new();
        let history_dir = temp_root.0.join("history");
        let agent_dir = temp_root.0.join("agent");
        fs::create_dir_all(&history_dir)?;
        fs::create_dir_all(&agent_dir)?;

        let folder = Folder::open(&history_dir)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        let (img, _) = make_image_with_secret_pattern(160, 120, (20, 20, 48, 24));
        let key = seed_capture(&folder, 133_900_000_000_006_001, &img, &codec);
        let doc = Doc(vec![
            Mark::new(Tool::Blur, (18, 18), (74, 50), Style::default_for(key)),
            Mark::new(Tool::Crop, (10, 10), (130, 106), Style::default_for(key)),
        ]);
        let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
        assert!(flat::write_flat_sync(
            &folder,
            key,
            &doc,
            &marks,
            Some(&img),
            &codec
        )?);

        // Seed an active .share sidecar + share-state.json ledger entry.
        let share_rec = crate::share::ShareRecord {
            id: "share-id-6001".into(),
            url: "https://example.invalid/s/share-id-6001".into(),
            image_key: "uploads/share-id-6001.png".into(),
            html_key: Some("uploads/share-id-6001.html".into()),
            endpoint: "https://example.invalid".into(),
            bucket: "screenz-test".into(),
            deleted: false,
        };
        share_rec.save(&folder, key)?;
        let ledger_path = temp_root.0.join(crate::share::STATE_FILE);
        crate::share::record_ledger_at(&ledger_path, &share_rec)?;
        let ledger_before = fs::read(&ledger_path)?;

        // Seed Agent Store:
        // 1. Direct crop of the History capture (by original name)
        // 2. Direct page of the History capture (by flat name)
        // 3. Transitive crop derived from #1 (via source_id)
        // 4. Unrelated Agent Store item (different History ticks) — must NOT be deleted!
        let write_agent_item = |id: &str, source: &str, source_id: Option<&str>| -> Result<()> {
            fs::write(agent_dir.join(format!("{id}.png")), b"fake-png")?;
            let sid = source_id
                .map(|s| format!(",\"source_id\":\"{s}\""))
                .unwrap_or_default();
            fs::write(
                agent_dir.join(format!("{id}.json")),
                format!("{{\"id\":\"{id}\",\"source\":\"{source}\"{sid}}}"),
            )?;
            Ok(())
        };
        let d1 = "agent-133900000000006001-40x40";
        let d2 = "agent-133900000000006002-120x60";
        let d3 = "agent-133900000000006003-20x20";
        let unrelated = "agent-133900000000009999-80x80";
        write_agent_item(
            d1,
            &format!("crop C:\\\\temp\\\\{} (10,10)-(50,50)", key.name(false)),
            None,
        )?;
        write_agent_item(d2, &format!("page 1 of C:\\\\temp\\\\{}", key.flat()), None)?;
        write_agent_item(d3, &format!("crop {d1} (0,0)-(20,20)"), Some(d1))?;
        write_agent_item(
            unrelated,
            "crop C:\\\\temp\\\\screenz-133900000000009999-100x100.png (0,0)-(80,80)",
            None,
        )?;

        let outcome = make_edits_permanent(&shared, &folder, key, Some(&agent_dir))?;
        let (new_key, agent_removed) = match outcome {
            PermanentOutcome::Completed {
                old_key,
                new_key,
                agent_removed,
            } => {
                assert_eq!(old_key, key);
                (new_key, agent_removed)
            }
            other => panic!("expected Completed, got {other:?}"),
        };
        assert_ne!(new_key, key);
        assert_eq!(agent_removed, 3);

        // Share sidecar re-bound to new_key, old sidecar deleted, ledger untouched.
        assert!(!folder.share_path(key).exists());
        assert!(folder.share_path(new_key).is_file());
        assert_eq!(
            crate::share::ShareRecord::load(&folder, new_key),
            Some(share_rec)
        );
        assert_eq!(fs::read(&ledger_path)?, ledger_before);

        // All 3 derived Agent Store items deleted; unrelated item intact.
        for victim in [d1, d2, d3] {
            assert!(!agent_dir.join(format!("{victim}.png")).exists());
            assert!(!agent_dir.join(format!("{victim}.json")).exists());
        }
        assert!(agent_dir.join(format!("{unrelated}.png")).is_file());
        assert!(agent_dir.join(format!("{unrelated}.json")).is_file());

        Ok(())
    }

    #[test]
    #[ignore = "synthetic permanent-edit and hotkey-to-overlay release measurements run on demand"]
    fn measure_permanent_edit_and_hotkey_to_overlay() -> Result<()> {
        use screenz_core::summarize;
        use screenz_win::{
            CaptureEngine, EngineConfig, MessagePump, OverlayConfig, OverlayScene, OverlaySurface,
            PumpStatus, QpcClock,
        };

        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // 1. 1920x1080 permanent edit job time (blur + crop, 3 runs median).
        let (img_hd, _) = make_image_with_secret_pattern(1920, 1080, (120, 120, 320, 140));
        let mut hd_times = Vec::new();
        for i in 0..3u64 {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let key = seed_capture(&folder, 133_900_000_000_080_000 + i, &img_hd, &codec);
            let doc = Doc(vec![
                Mark::new(Tool::Blur, (100, 100), (500, 350), Style::default_for(key)),
                Mark::new(Tool::Crop, (40, 40), (1840, 1020), Style::default_for(key)),
            ]);
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img_hd))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img_hd),
                &codec
            )?);
            let t0 = Instant::now();
            let outcome = make_edits_permanent(&shared, &folder, key, None)?;
            hd_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            assert!(matches!(outcome, PermanentOutcome::Completed { .. }));
        }

        // 2. 1400x20000 scrolling capture permanent edit job time (blur + crop, 3 runs median).
        let mut img_scroll = Bgra8Image::new_zeroed(1400, 20_000).unwrap();
        for y in 0..20_000usize {
            let band = ((y / 64) % 255) as u8;
            let row = &mut img_scroll.pixels_mut()[y * 1400 * 4..(y + 1) * 1400 * 4];
            for px in row.as_chunks_mut::<4>().0 {
                px[0] = band;
                px[1] = band.wrapping_add(40);
                px[2] = band.wrapping_add(90);
                px[3] = 255;
            }
        }
        let mut scroll_times = Vec::new();
        let mut scroll_hash_times = Vec::new();
        for i in 0..3u64 {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let key = Key {
                ticks: 133_900_000_000_081_000 + i,
                width: 1400,
                height: 20_000,
            };
            let key = folder.save(key, &img_scroll, &codec, 1 << 30)?;
            let doc = Doc(vec![
                Mark::new(Tool::Blur, (100, 200), (600, 800), Style::default_for(key)),
                Mark::new(
                    Tool::Crop,
                    (20, 20),
                    (1360, 19_800),
                    Style::default_for(key),
                ),
            ]);
            let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img_scroll))?.unwrap();
            let t0 = Instant::now();
            let outcome = make_edits_permanent(&shared, &folder, key, None)?;
            scroll_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            assert!(matches!(outcome, PermanentOutcome::Completed { .. }));
            let new_bytes = fs::read(folder.path(outcome.new_key(), false))?;
            let th = Instant::now();
            let _ = sha256(&new_bytes);
            scroll_hash_times.push(th.elapsed().as_secs_f64() * 1000.0);
        }

        // 3. UI-thread job spawn time (10 runs median, goal < 1 ms).
        let mut ui_spawn_times = Vec::new();
        for i in 0..10u64 {
            let temp = Temp::new();
            let folder = Arc::new(Folder::open(&temp.0)?);
            let key = seed_capture(&folder, 133_900_000_000_082_000 + i, &img_hd, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (100, 100),
                (500, 350),
                Style::default_for(key),
            )]);
            let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img_hd))?.unwrap();
            let state = Arc::clone(&shared);
            let dir = Arc::clone(&folder);
            let (tx, rx) = std::sync::mpsc::channel();
            let t0 = Instant::now();
            shared.spawn("Screenz permanent bench", move || {
                let res = make_edits_permanent(&state, &dir, key, None);
                let _ = tx.send(res.is_ok());
            })?;
            ui_spawn_times.push(t0.elapsed().as_secs_f64() * 1000.0);
            assert!(rx.recv_timeout(Duration::from_secs(30)).unwrap());
        }

        // 4. Hotkey-to-overlay offscreen median (20 runs each): idle baseline vs right after
        //    spawning a background 1400x20000 permanent job.
        let clock = QpcClock::new()?;
        let mut engine = CaptureEngine::new(EngineConfig::default())?;
        let mut pump = MessagePump::new()?;
        let wait_end = Instant::now() + Duration::from_secs(5);
        while !engine.all_displays_ready() {
            assert!(Instant::now() < wait_end);
            assert_ne!(
                pump.step(&mut engine, Duration::from_micros(250))?,
                PumpStatus::Quit
            );
        }
        let display = engine
            .displays()
            .into_iter()
            .find(|d| d.is_primary)
            .ok_or("no primary display")?;
        let overlay = engine.create_overlay(
            &display.device_name,
            OverlayConfig {
                surface: OverlaySurface::Offscreen,
                measure_draw_completion: true,
                ..OverlayConfig::default()
            },
        )?;
        let measure_20 = |engine: &mut CaptureEngine, pump: &mut MessagePump| -> Result<Vec<f64>> {
            let mut out = Vec::with_capacity(20);
            for n in 0..23 {
                let start = clock.now();
                let id = engine.trigger_desktop(&display.device_name)?;
                let dl = Instant::now() + Duration::from_secs(3);
                while !engine.stage_overlay(overlay, id, &OverlayScene::default())? {
                    assert!(Instant::now() < dl);
                    pump.step(engine, Duration::from_micros(250))?;
                }
                while !engine.overlay_draw_completed(overlay)? {
                    assert!(Instant::now() < dl);
                    pump.step(engine, Duration::from_micros(250))?;
                }
                let elapsed = clock.since_ms(start);
                engine.end_capture(id)?;
                if n >= 3 {
                    out.push(elapsed);
                }
            }
            Ok(out)
        };
        let baseline_overlay = measure_20(&mut engine, &mut pump)?;

        // Spawn an actual background 1400x20000 permanent edit job during after_overlay!
        let bg_temp = Temp::new();
        let bg_folder = Arc::new(Folder::open(&bg_temp.0)?);
        let bg_key = bg_folder.save(
            Key {
                ticks: 133_900_000_000_083_000,
                width: 1400,
                height: 20_000,
            },
            &img_scroll,
            &codec,
            1 << 30,
        )?;
        let bg_doc = Doc(vec![Mark::new(
            Tool::Blur,
            (100, 200),
            (600, 800),
            Style::default_for(bg_key),
        )]);
        let _ = editor::save_returning_marks(&bg_folder, bg_key, &bg_doc, Some(&img_scroll))?;
        let bg_state = Arc::clone(&shared);
        let bg_dir = Arc::clone(&bg_folder);
        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        shared.spawn("Screenz permanent overlay bench", move || {
            let res = make_edits_permanent(&bg_state, &bg_dir, bg_key, None);
            let _ = bg_tx.send(res.is_ok());
        })?;
        let after_overlay = measure_20(&mut engine, &mut pump)?;
        assert!(bg_rx.recv_timeout(Duration::from_secs(30)).unwrap());

        let hd_sum = summarize(&hd_times).unwrap();
        let scroll_sum = summarize(&scroll_times).unwrap();
        let scroll_hash_sum = summarize(&scroll_hash_times).unwrap();
        let spawn_sum = summarize(&ui_spawn_times).unwrap();
        let base_sum = summarize(&baseline_overlay).unwrap();
        let after_sum = summarize(&after_overlay).unwrap();
        eprintln!(
            "MEASURE_PERMANENT hd_median_ms={:.2} hd_min_ms={:.2} hd_max_ms={:.2}",
            hd_sum.median, hd_sum.min, hd_sum.max
        );
        eprintln!(
            "MEASURE_PERMANENT scroll_median_ms={:.2} scroll_min_ms={:.2} scroll_max_ms={:.2} scroll_sha256_median_ms={:.2}",
            scroll_sum.median, scroll_sum.min, scroll_sum.max, scroll_hash_sum.median
        );
        eprintln!(
            "MEASURE_PERMANENT ui_spawn_median_ms={:.3} ui_spawn_max_ms={:.3}",
            spawn_sum.median, spawn_sum.max
        );
        eprintln!(
            "MEASURE_PERMANENT overlay_base_median_ms={:.2} overlay_after_median_ms={:.2}",
            base_sum.median, after_sum.median
        );
        Ok(())
    }

    #[test]
    fn t_a_recovery_table_and_l1_isolation_verify_decoded_pixels() -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // Row 1: part_name = None -> Committed unconditionally; verifies decoded pixels == flat render.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (20, 20, 48, 24));
            let old_key = seed_capture(&folder, 133_900_000_000_090_001, &img, &codec);
            let doc = Doc(vec![
                Mark::new(Tool::Blur, (18, 18), (76, 52), Style::default_for(old_key)),
                Mark::new(
                    Tool::Crop,
                    (10, 10),
                    (120, 100),
                    Style::default_for(old_key),
                ),
            ]);
            let marks = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?.unwrap();
            assert!(flat::write_flat_sync(
                &folder,
                old_key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            let render = editor::render::Render::new(&img, &doc)?;
            let new_key = Key {
                ticks: old_key.ticks,
                width: render.region.w as u32,
                height: render.region.h as u32,
            };
            let (tp, mut tf) = folder.open_permanent_part(new_key)?;
            codec.write_edit(&tf, Format::Png, &render)?;
            tf.seek(SeekFrom::Start(0))?;
            let mut clean_png = Vec::new();
            tf.read_to_end(&mut clean_png)?;
            drop(tf);
            folder.delete_path_permanently(&tp)?;
            let expected_decoded = codec.decode(&clean_png, false)?;
            fs::write(folder.path(new_key, false), &clean_png)?;

            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: None,
                new_len: clean_png.len() as u64,
                new_sha256: sha256(&clean_png),
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;

            // Also place a corrupt/truncated marker for ANOTHER capture (L1: must NOT stop recovery of old_key!).
            let bad_ticks = 133_900_000_000_090_000u64;
            fs::write(
                folder.permanent_pending_path(bad_ticks),
                b"SZP1\nold=screenz-133900000000090000-10x10.png\n", // missing `end`
            )?;

            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(
                folder.has_permanent_pending(bad_ticks),
                "invalid marker must stay fail-closed"
            );
            assert!(!folder.has_permanent_pending(old_key.ticks));
            assert!(!folder.path(old_key, false).exists());
            assert!(!folder.marks_path(old_key).exists());
            assert!(!folder.flat_path(old_key).exists());
            let decoded_after = codec.decode(&fs::read(folder.path(new_key, false))?, false)?;
            assert_eq!(decoded_after.pixels(), expected_decoded.pixels());
        }

        // Row 5: part_name = Some, new_key absent, part absent, old_original absent -> Committed cleanup
        // removes the stale marker (and any leftover companion files).
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let old_key = Key {
                ticks: 133_900_000_000_090_005,
                width: 100,
                height: 80,
            };
            let new_key = Key {
                ticks: old_key.ticks,
                width: 60,
                height: 50,
            };
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: Some(format!("{}.9999.1.part", new_key.name(false))),
                new_len: 512,
                new_sha256: [0x77; 32],
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;
            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(
                !folder.has_permanent_pending(old_key.ticks),
                "all-NotFound recovery must clean up and remove marker"
            );
        }

        Ok(())
    }

    #[test]
    fn t_b_failed_marker_delete_in_rollback_keeps_agents_refused_until_next_start() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        let (img, _) = make_image_with_secret_pattern(120, 100, (16, 16, 40, 24));
        let key = seed_capture(&folder, 133_900_000_000_091_001, &img, &codec);
        let orig_decoded = codec.decode(&fs::read(folder.path(key, false))?, false)?;
        let doc = Doc(vec![Mark::new(
            Tool::Blur,
            (12, 12),
            (64, 48),
            Style::default_for(key),
        )]);
        let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
        assert!(flat::write_flat_sync(
            &folder,
            key,
            &doc,
            &marks,
            Some(&img),
            &codec
        )?);

        // Lock the marker inside the before-commit hook without FILE_SHARE_DELETE, then fail commit!
        let held_lock: Arc<Mutex<Option<fs::File>>> = Arc::new(Mutex::new(None));
        let lock_slot = Arc::clone(&held_lock);
        set_before_commit_hook(Some(Box::new(move |f, ticks| {
            let file = fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // FILE_SHARE_READ only, no DELETE
                .open(f.permanent_pending_path(ticks))
                .unwrap();
            *lock_slot.lock().unwrap() = Some(file);
        })));
        set_fail_point(Some(FailPoint::Commit));

        let err = make_edits_permanent(&shared, &folder, key, None)
            .expect_err("commit fail with locked marker must fail");
        set_before_commit_hook(None);
        assert_eq!(
            err.notice, PERMANENT_FAILED_PENDING_CLEANUP,
            "must NOT claim 'Nothing was changed.' when marker remains"
        );
        // Marker and .part BOTH remain on disk; agents are refused fail-closed.
        assert!(folder.has_permanent_pending(key.ticks));
        assert!(
            !folder.list_capture_part_names(key.ticks)?.is_empty(),
            ".part must stay when marker delete fails"
        );
        let mut reader = FsHistoryReader;
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Refuse(RefuseReason::PermanentPending)
        );
        assert_eq!(
            decide_capture_with_bytes(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureBytesDecision::Refuse(RefuseReason::PermanentPending)
        );

        // Unlock marker -> next startup recovery decides by hash -> rolls back cleanly!
        held_lock.lock().unwrap().take();
        assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
        assert!(!folder.has_permanent_pending(key.ticks));
        assert!(folder.list_capture_part_names(key.ticks)?.is_empty());
        assert!(folder.marks_path(key).is_file());
        assert!(folder.flat_path(key).is_file());
        let after_decoded = codec.decode(&fs::read(folder.path(key, false))?, false)?;
        assert_eq!(after_decoded.pixels(), orig_decoded.pixels());
        assert!(matches!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat { .. }
        ));
        Ok(())
    }

    #[test]
    fn t_c_unreadable_or_missing_new_picture_and_user_delete_with_pending_marker() -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // 1. part_name = Some, new_key locked exclusively -> UnknownKeepMarker; old_key refused by decide_capture.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
            let old_key = seed_capture(&folder, 133_900_000_000_092_001, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Crop,
                (10, 10),
                (110, 90),
                Style::default_for(old_key),
            )]);
            let _ = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?;
            let render = editor::render::Render::new(&img, &doc)?;
            let new_key = Key {
                ticks: old_key.ticks,
                width: render.region.w as u32,
                height: render.region.h as u32,
            };
            let (tp, mut tf) = folder.open_permanent_part(new_key)?;
            codec.write_edit(&tf, Format::Png, &render)?;
            tf.seek(SeekFrom::Start(0))?;
            let mut valid_new_png = Vec::new();
            tf.read_to_end(&mut valid_new_png)?;
            drop(tf);
            folder.delete_path_permanently(&tp)?;
            let expected_new = codec.decode(&valid_new_png, false)?;
            fs::write(folder.path(new_key, false), &valid_new_png)?;
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: Some(format!("{}.9999.1.part", new_key.name(false))),
                new_len: valid_new_png.len() as u64,
                new_sha256: sha256(&valid_new_png),
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;

            let lock = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0) // exclusive lock -> probe_new_file_hash returns Error
                .open(folder.path(new_key, false))?;
            assert_eq!(recover_permanent_pending(&shared, &folder)?, 0);
            assert!(folder.has_permanent_pending(old_key.ticks));
            let mut reader = FsHistoryReader;
            assert_eq!(
                decide_capture(&mut reader, &temp.0, old_key.core_key(), MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::PermanentPending)
            );
            drop(lock);
            // Unlocking lets recovery prove commit by hash, finish cleanup, and keep exact edited pixels.
            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(!folder.has_permanent_pending(old_key.ticks));
            assert!(!folder.path(old_key, false).exists());
            let recovered_new = codec.decode(&fs::read(folder.path(new_key, false))?, false)?;
            assert_eq!(recovered_new.pixels(), expected_new.pixels());
        }

        // 1b. Undecodable/corrupt new_key file (wrong bytes/hash):
        //     - with old_key absent and .part absent -> UnknownKeepMarker (never accepts corrupt new_key).
        //     - with old_key present -> NotCommittedRollback (keeps original + marks intact).
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
            let old_key = seed_capture(&folder, 133_900_000_000_092_011, &img, &codec);
            let orig_decoded = codec.decode(&fs::read(folder.path(old_key, false))?, false)?;
            let doc = Doc(vec![Mark::new(
                Tool::Crop,
                (10, 10),
                (110, 90),
                Style::default_for(old_key),
            )]);
            let _ = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?;
            let new_key = Key {
                ticks: old_key.ticks,
                width: 100,
                height: 80,
            };
            fs::write(folder.path(new_key, false), b"corrupt-not-a-valid-png")?;
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: Some(format!("{}.9999.11.part", new_key.name(false))),
                new_len: 512,
                new_sha256: [0x5a; 32],
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;
            // With old_key present, hash mismatch rolls back safely and keeps original pixels + marks.
            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(!folder.has_permanent_pending(old_key.ticks));
            assert!(folder.marks_path(old_key).is_file());
            let after_orig = codec.decode(&fs::read(folder.path(old_key, false))?, false)?;
            assert_eq!(after_orig.pixels(), orig_decoded.pixels());

            // Now remove old_key and re-write the same marker against the corrupt new_key -> UnknownKeepMarker.
            folder.delete_path_permanently(&folder.path(old_key, false))?;
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;
            assert_eq!(recover_permanent_pending(&shared, &folder)?, 0);
            assert!(folder.has_permanent_pending(old_key.ticks));
            let mut reader = FsHistoryReader;
            assert_eq!(
                decide_capture(&mut reader, &temp.0, new_key.core_key(), MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::PermanentPending)
            );
        }

        // 2. part_name = None, new_key already absent while old_key + marks remain -> committed cleanup
        //    deletes old_key original FIRST and marks LAST, never leaving old original without marks.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
            let old_key = seed_capture(&folder, 133_900_000_000_092_002, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Crop,
                (10, 10),
                (110, 90),
                Style::default_for(old_key),
            )]);
            let _ = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?;
            let new_key = Key {
                ticks: old_key.ticks,
                width: 100,
                height: 80,
            };
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: None,
                new_len: 128,
                new_sha256: [0x12; 32],
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;

            // Lock old_key original: recovery fails to delete old_key original, keeps marker, AND
            // user delete of new_key is refused without touching Recycle Bin!
            let lock_old = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(folder.path(old_key, false))?;
            let recycle_called = std::sync::atomic::AtomicBool::new(false);
            let msg =
                crate::library::actions::run_delete_with_cancel(&shared, &folder, new_key, || {
                    recycle_called.store(true, std::sync::atomic::Ordering::Release);
                    Ok("Moved to Recycle Bin")
                })?;
            assert_eq!(
                msg,
                "Screenz is still removing old files of this capture. Try again later."
            );
            assert!(!recycle_called.load(std::sync::atomic::Ordering::Acquire));
            assert!(folder.has_permanent_pending(old_key.ticks));
            let mut reader = FsHistoryReader;
            assert_eq!(
                decide_capture(&mut reader, &temp.0, old_key.core_key(), MAX_FLAT_PNG_BYTES),
                CaptureDecision::Refuse(RefuseReason::PermanentPending)
            );

            // Release lock: user delete now runs pending cleanup permanently first, deleting old_key + marks + marker.
            drop(lock_old);
            let msg2 =
                crate::library::actions::run_delete_with_cancel(&shared, &folder, new_key, || {
                    Ok("Deleted")
                })?;
            assert_eq!(msg2, "Deleted");
            assert!(!folder.has_permanent_pending(old_key.ticks));
            assert!(!folder.path(old_key, false).exists());
            assert!(!folder.marks_path(old_key).exists());
        }

        Ok(())
    }

    #[test]
    fn locked_old_original_keeps_marks_until_unlocked_and_verifies_pixels() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        let secret = (24u32, 20u32, 48u32, 24u32);
        let (img, _) = make_image_with_secret_pattern(160, 120, secret);
        let old_key = seed_capture(&folder, 133_900_000_000_095_001, &img, &codec);
        let doc = Doc(vec![
            Mark::new(Tool::Blur, (20, 16), (76, 48), Style::default_for(old_key)),
            Mark::new(
                Tool::Crop,
                (10, 10),
                (130, 100),
                Style::default_for(old_key),
            ),
        ]);
        let _ = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?;
        let expected_render = editor::render::Render::new(&img, &doc)?;
        let expected_new_key = Key {
            ticks: old_key.ticks,
            width: expected_render.region.w as u32,
            height: expected_render.region.h as u32,
        };
        let (ep, mut ef) = folder.open_permanent_part(expected_new_key)?;
        codec.write_edit(&ef, Format::Png, &expected_render)?;
        ef.seek(SeekFrom::Start(0))?;
        let mut expected_bytes = Vec::new();
        ef.read_to_end(&mut expected_bytes)?;
        drop(ef);
        folder.delete_path_permanently(&ep)?;
        let expected_decoded = codec.decode(&expected_bytes, false)?;

        // Lock ONLY the old original without delete sharing: old original fails to delete, so
        // .marks MUST stay on disk (never leave old original without its .marks).
        let lock_old = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(folder.path(old_key, false))?;
        let outcome = make_edits_permanent(&shared, &folder, old_key, None)?;
        let new_key = match outcome {
            PermanentOutcome::CompletedWithPendingCleanup {
                new_key, remaining, ..
            } => {
                assert_eq!(remaining, 2, "expected old original + marks remaining");
                new_key
            }
            other => panic!("expected CompletedWithPendingCleanup, got {other:?}"),
        };
        assert_eq!(new_key, expected_new_key);
        assert!(folder.path(old_key, false).is_file());
        assert!(
            folder.marks_path(old_key).is_file(),
            "marks must remain while old original is locked"
        );
        assert!(folder.has_permanent_pending(old_key.ticks));

        // Recovery while still locked must ALSO keep .marks on disk and keep the marker.
        assert_eq!(recover_permanent_pending(&shared, &folder)?, 0);
        assert!(folder.path(old_key, false).is_file());
        assert!(folder.marks_path(old_key).is_file());
        assert!(folder.has_permanent_pending(old_key.ticks));

        // Unlock old original -> recovery deletes old original + marks + marker and leaves exact edited pixels.
        drop(lock_old);
        assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
        assert!(!folder.has_permanent_pending(old_key.ticks));
        assert!(!folder.path(old_key, false).exists());
        assert!(!folder.marks_path(old_key).exists());
        let actual_decoded = codec.decode(&fs::read(folder.path(new_key, false))?, false)?;
        assert_eq!(actual_decoded.pixels(), expected_decoded.pixels());
        Ok(())
    }

    #[test]
    fn all_not_found_disk_recovery_removes_leftover_companions_and_marker() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
        let old_key = seed_capture(&folder, 133_900_000_000_096_001, &img, &codec);
        let doc = Doc(vec![Mark::new(
            Tool::Blur,
            (12, 12),
            (64, 48),
            Style::default_for(old_key),
        )]);
        let marks = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?.unwrap();
        assert!(flat::write_flat_sync(
            &folder,
            old_key,
            &doc,
            &marks,
            Some(&img),
            &codec
        )?);
        let ocr_doc = screenz_core::ocr::OcrDocument {
            width: old_key.width,
            height: old_key.height,
            partial: false,
            failed: false,
            text: "LEFTOVER_SECRET".into(),
            words: vec![],
        };
        folder.write_ocr(
            old_key,
            &screenz_core::ocr::encode(old_key.ticks, &ocr_doc).unwrap(),
        )?;
        let new_key = Key {
            ticks: old_key.ticks,
            width: 100,
            height: 80,
        };
        let rec = PermanentPendingRecord {
            old_key: old_key.core_key(),
            new_key: new_key.core_key(),
            part_name: Some(format!("{}.9999.1.part", new_key.name(false))),
            new_len: 256,
            new_sha256: [0x33; 32],
            needs_thumb: true,
            needs_agent_cleanup: false,
            needs_share_rebind: false,
        };
        folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;

        // Remove old_key original so new_key, .part, and old_key are ALL positively NotFound,
        // while leftover .marks, .flat.png, .ocr, and .thumb.png remain on disk.
        folder.delete_path_permanently(&folder.path(old_key, false))?;
        assert!(!folder.path(new_key, false).exists());
        assert!(!folder.path(old_key, false).exists());

        assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
        assert!(!folder.has_permanent_pending(old_key.ticks));
        assert!(!folder.marks_path(old_key).exists());
        assert!(!folder.flat_path(old_key).exists());
        assert!(!folder.ocr_path(old_key).exists());
        assert!(!folder.path(old_key, true).exists());
        Ok(())
    }

    #[test]
    fn all_not_found_offline_then_back_and_marker_change_keep_original_marks_and_marker()
    -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // 1. Offline-then-back seam (new-key case): probes see NotFound, then old original exists
        //    at delete time -> old original is NOT deleted, marks stay, marker stays (still with
        //    part_name = Some); next pass cleanly rolls back and keeps old original + marks.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
            let old_key = seed_capture(&folder, 133_900_000_000_098_001, &img, &codec);
            let orig_bytes = fs::read(folder.path(old_key, false))?;
            let doc = Doc(vec![Mark::new(
                Tool::Crop,
                (10, 10),
                (110, 90),
                Style::default_for(old_key),
            )]);
            let _ = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?;
            let new_key = Key {
                ticks: old_key.ticks,
                width: 100,
                height: 80,
            };
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: Some(format!("{}.9999.1.part", new_key.name(false))),
                new_len: 256,
                new_sha256: [0x44; 32],
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;
            folder.delete_path_permanently(&folder.path(old_key, false))?;

            let restore_bytes = orig_bytes.clone();
            set_after_recovery_probes_hook(Some(Box::new(move |f, _| {
                fs::write(f.path(old_key, false), &restore_bytes).unwrap();
            })));
            let res = recover_permanent_pending(&shared, &folder);
            set_after_recovery_probes_hook(None);
            assert_eq!(res?, 0, "must keep marker when old original reappears");
            assert!(
                folder.path(old_key, false).is_file(),
                "old original must stay"
            );
            assert!(folder.marks_path(old_key).is_file(), "marks must stay");
            assert!(
                folder.has_permanent_pending(old_key.ticks),
                "marker must stay"
            );

            // Second recovery pass (now online): rolls back safely and keeps original + marks.
            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(!folder.has_permanent_pending(old_key.ticks));
            assert_eq!(fs::read(folder.path(old_key, false))?, orig_bytes);
            assert!(folder.marks_path(old_key).is_file());
        }

        // 2. Offline-then-back seam (same-key case): old original + marks + marker all stay.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
            let key = seed_capture(&folder, 133_900_000_000_098_002, &img, &codec);
            let orig_bytes = fs::read(folder.path(key, false))?;
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (12, 12),
                (64, 48),
                Style::default_for(key),
            )]);
            let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img))?;
            let rec = PermanentPendingRecord {
                old_key: key.core_key(),
                new_key: key.core_key(),
                part_name: Some(format!("{}.9999.2.part", key.name(false))),
                new_len: 256,
                new_sha256: [0x55; 32],
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(key.ticks, &rec.encode())?;
            folder.delete_path_permanently(&folder.path(key, false))?;

            let restore_bytes = orig_bytes.clone();
            set_after_recovery_probes_hook(Some(Box::new(move |f, _| {
                fs::write(f.path(key, false), &restore_bytes).unwrap();
            })));
            let res = recover_permanent_pending(&shared, &folder);
            set_after_recovery_probes_hook(None);
            assert_eq!(res?, 0);
            assert!(folder.path(key, false).is_file());
            assert!(folder.marks_path(key).is_file());
            assert!(folder.has_permanent_pending(key.ticks));
        }

        // 3. Marker changed between probes and re-read -> stop, keep marker and all companions.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
            let old_key = seed_capture(&folder, 133_900_000_000_098_003, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (12, 12),
                (64, 48),
                Style::default_for(old_key),
            )]);
            let _ = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?;
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: old_key.core_key(),
                part_name: Some(format!("{}.9999.3.part", old_key.name(false))),
                new_len: 256,
                new_sha256: [0x66; 32],
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;
            folder.delete_path_permanently(&folder.path(old_key, false))?;

            let mut changed = rec.clone();
            changed.new_len = 999;
            let changed_bytes = changed.encode();
            set_before_marker_reread_hook(Some(Box::new(move |f, ticks| {
                f.write_permanent_pending_replace(ticks, &changed_bytes)
                    .unwrap();
            })));
            let res = recover_permanent_pending(&shared, &folder);
            set_before_marker_reread_hook(None);
            assert_eq!(res?, 0);
            assert!(folder.has_permanent_pending(old_key.ticks));
            assert!(folder.marks_path(old_key).is_file());
        }
        Ok(())
    }

    #[test]
    fn agent_store_crash_recovery_deletes_real_crop_sidecar() -> Result<()> {
        let temp_root = Temp::new();
        let history_dir = temp_root.0.join("Screenz").join("history");
        let agent_dir = temp_root.0.join("Screenz").join("agent");
        fs::create_dir_all(&history_dir)?;
        fs::create_dir_all(&agent_dir)?;

        let folder = Folder::open(&history_dir)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
        let key = seed_capture(&folder, 133_900_000_000_097_001, &img, &codec);
        let other_key = seed_capture(&folder, 133_900_000_000_097_999, &img, &codec);
        let doc = Doc(vec![Mark::new(
            Tool::Blur,
            (12, 12),
            (64, 48),
            Style::default_for(key),
        )]);
        let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
        assert!(flat::write_flat_sync(
            &folder,
            key,
            &doc,
            &marks,
            Some(&img),
            &codec
        )?);

        // Locate the built screenz-cli.exe in the target directory and produce REAL crop sidecars
        // into the isolated temp Agent Store (never touching the real %LOCALAPPDATA%\Screenz).
        let exe = std::env::current_exe()?;
        let cli_exe = exe
            .parent()
            .and_then(Path::parent)
            .map(|p| p.join("screenz-cli.exe"))
            .filter(|p| p.is_file())
            .or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .and_then(Path::parent)
                    .map(|p| p.join("target").join("debug").join("screenz-cli.exe"))
                    .filter(|p| p.is_file())
            })
            .expect(
                "target/debug/screenz-cli.exe must be built before running real crop sidecar test",
            );

        let run_crop = |input: &str| -> Result<String> {
            let before: std::collections::HashSet<String> = fs::read_dir(&agent_dir)?
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.ends_with(".json"))
                .collect();
            let out = std::process::Command::new(&cli_exe)
                .args(["crop", input, "--box", "top=0,left=0,bottom=0.5,right=0.5"])
                .env("LOCALAPPDATA", &temp_root.0)
                .env("APPDATA", &temp_root.0)
                .output()?;
            assert!(
                out.status.success(),
                "screenz-cli crop failed: stdout={} stderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            let mut created: Vec<String> = fs::read_dir(&agent_dir)?
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| n.ends_with(".json") && !before.contains(n))
                .map(|n| n.trim_end_matches(".json").to_owned())
                .collect();
            assert_eq!(
                created.len(),
                1,
                "screenz-cli crop must write exactly one new sidecar json (stdout={})",
                String::from_utf8_lossy(&out.stdout),
            );
            Ok(created.pop().unwrap())
        };

        let direct_id = run_crop(&folder.path(key, false).to_string_lossy())?;
        let transitive_id = run_crop(&direct_id)?;
        let unrelated_id = run_crop(&folder.path(other_key, false).to_string_lossy())?;
        assert!(agent_dir.join(format!("{direct_id}.png")).is_file());
        assert!(agent_dir.join(format!("{direct_id}.json")).is_file());
        assert!(agent_dir.join(format!("{transitive_id}.png")).is_file());
        assert!(agent_dir.join(format!("{transitive_id}.json")).is_file());
        assert!(agent_dir.join(format!("{unrelated_id}.png")).is_file());
        assert!(agent_dir.join(format!("{unrelated_id}.json")).is_file());

        // Simulate a crash right after commit + thumbnail, BEFORE the Agent Store cleanup step:
        // write the committed clean picture + marker with needs_agent_cleanup = true.
        let render = editor::render::Render::new(&img, &doc)?;
        let (tp, mut tf) = folder.open_permanent_part(key)?;
        codec.write_edit(&tf, Format::Png, &render)?;
        tf.seek(SeekFrom::Start(0))?;
        let mut clean_png = Vec::new();
        tf.read_to_end(&mut clean_png)?;
        drop(tf);
        folder.delete_path_permanently(&tp)?;
        fs::write(folder.path(key, false), &clean_png)?;
        let rec = PermanentPendingRecord {
            old_key: key.core_key(),
            new_key: key.core_key(),
            part_name: None,
            new_len: clean_png.len() as u64,
            new_sha256: sha256(&clean_png),
            needs_thumb: false,
            needs_agent_cleanup: true,
            needs_share_rebind: false,
        };
        folder.write_permanent_pending_create_new(key.ticks, &rec.encode())?;

        // Run recovery with the isolated temp Agent Store: MUST delete direct + transitive crops
        // produced by the real crop code path, keep the unrelated crop, and remove the marker.
        assert_eq!(
            recover_permanent_pending_with_agent_dir(&shared, &folder, Some(&agent_dir))?,
            1
        );
        assert!(!folder.has_permanent_pending(key.ticks));
        assert!(!agent_dir.join(format!("{direct_id}.png")).exists());
        assert!(!agent_dir.join(format!("{direct_id}.json")).exists());
        assert!(!agent_dir.join(format!("{transitive_id}.png")).exists());
        assert!(!agent_dir.join(format!("{transitive_id}.json")).exists());
        assert!(agent_dir.join(format!("{unrelated_id}.png")).is_file());
        assert!(agent_dir.join(format!("{unrelated_id}.json")).is_file());
        Ok(())
    }

    #[test]
    fn t_d_second_job_while_marker_exists_errors_and_share_rebind_defers_safely() -> Result<()> {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        // 1. Second job while a pending marker exists -> fails without modifying or deleting the marker.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(120, 100, (10, 10, 40, 20));
            let key = seed_capture(&folder, 133_900_000_000_093_001, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Blur,
                (10, 10),
                (50, 40),
                Style::default_for(key),
            )]);
            let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img))?;
            let rec = PermanentPendingRecord {
                old_key: key.core_key(),
                new_key: key.core_key(),
                part_name: None,
                new_len: 128,
                new_sha256: [0x99; 32],
                needs_thumb: false,
                needs_agent_cleanup: false,
                needs_share_rebind: false,
            };
            let marker_bytes = rec.encode();
            folder.write_permanent_pending_create_new(key.ticks, &marker_bytes)?;
            let err = make_edits_permanent(&shared, &folder, key, None)
                .expect_err("second job while marker exists must fail");
            assert_eq!(err.notice, PERMANENT_FAILED_UNCHANGED);
            assert_eq!(
                fs::read(folder.permanent_pending_path(key.ticks))?,
                marker_bytes,
                "existing marker must remain completely untouched"
            );
        }

        // 2. C8: locked .share read fails pre-commit cleanly; deferred .share rebind stays safe
        //    across clean_parts and finishes on recovery.
        {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
            let old_key = seed_capture(&folder, 133_900_000_000_093_002, &img, &codec);
            let doc = Doc(vec![Mark::new(
                Tool::Crop,
                (10, 10),
                (110, 90),
                Style::default_for(old_key),
            )]);
            let _ = editor::save_returning_marks(&folder, old_key, &doc, Some(&img))?;
            let share_rec = crate::share::ShareRecord {
                id: "share-c8".into(),
                url: "https://example.invalid/s/share-c8".into(),
                image_key: "uploads/share-c8.png".into(),
                html_key: None,
                endpoint: "https://example.invalid".into(),
                bucket: "screenz-test".into(),
                deleted: false,
            };
            share_rec.save(&folder, old_key)?;
            let snap_before = folder_snapshot(&temp.0);

            // Exclusive lock on .share -> job fails pre-commit cleanly, folder untouched.
            let lock_share = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(folder.share_path(old_key))?;
            assert!(make_edits_permanent(&shared, &folder, old_key, None).is_err());
            drop(lock_share);
            assert_eq!(folder_snapshot(&temp.0), snap_before);

            // Simulate post-commit state where write_share(new_key) deferred: clean_parts must NOT
            // delete old .share while marker exists, and recovery completes rebind + removes old .share.
            let render = editor::render::Render::new(&img, &doc)?;
            let new_key = Key {
                ticks: old_key.ticks,
                width: render.region.w as u32,
                height: render.region.h as u32,
            };
            let (tp, mut tf) = folder.open_permanent_part(new_key)?;
            codec.write_edit(&tf, Format::Png, &render)?;
            tf.seek(SeekFrom::Start(0))?;
            let mut clean_png = Vec::new();
            tf.read_to_end(&mut clean_png)?;
            drop(tf);
            folder.delete_path_permanently(&tp)?;
            fs::write(folder.path(new_key, false), &clean_png)?;
            folder.delete_path_permanently(&folder.path(old_key, false))?;
            let rec = PermanentPendingRecord {
                old_key: old_key.core_key(),
                new_key: new_key.core_key(),
                part_name: None,
                new_len: clean_png.len() as u64,
                new_sha256: sha256(&clean_png),
                needs_thumb: true,
                needs_agent_cleanup: false,
                needs_share_rebind: true,
            };
            folder.write_permanent_pending_create_new(old_key.ticks, &rec.encode())?;

            folder.clean_parts()?;
            assert!(
                folder.share_path(old_key).is_file(),
                "clean_parts must not remove old .share waiting for rebind"
            );
            assert_eq!(recover_permanent_pending(&shared, &folder)?, 1);
            assert!(!folder.share_path(old_key).exists());
            assert_eq!(
                crate::share::ShareRecord::load(&folder, new_key),
                Some(share_rec)
            );
        }

        Ok(())
    }

    #[test]
    fn t_e_agent_store_recovery_locks_unparsable_real_sidecars_and_case_variants() -> Result<()> {
        let temp_root = Temp::new();
        let history_dir = temp_root.0.join("history");
        let agent_dir = temp_root.0.join("agent");
        fs::create_dir_all(&history_dir)?;
        fs::create_dir_all(&agent_dir)?;

        let folder = Folder::open(&history_dir)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let shared = Arc::new(Shared::default());

        let (img, _) = make_image_with_secret_pattern(140, 120, (16, 16, 40, 24));
        let key = seed_capture(&folder, 133_900_000_000_094_001, &img, &codec);
        let doc = Doc(vec![Mark::new(
            Tool::Blur,
            (12, 12),
            (64, 48),
            Style::default_for(key),
        )]);
        let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img))?;

        // 1. Real screenz-cli crop/pages sidecar format with NEGATIVE origin and FRACTIONAL scale,
        //    case-different History path, uppercase transitive agent ID, unparsable sidecar,
        //    and an unrelated negative-origin/float-scale sidecar (must be KEPT!).
        let real_direct = "agent-133900000000094001-60x40";
        let real_transitive = "agent-133900000000094002-30x20";
        let unparsable = "agent-133900000000094003-20x20";
        let locked_item = "agent-133900000000094004-40x40";
        let unrelated = "agent-133900000000099999-80x80";

        fs::write(agent_dir.join(format!("{real_direct}.png")), b"png1")?;
        fs::write(
            agent_dir.join(format!("{real_direct}.json")),
            format!(
                r#"{{"id":"{real_direct}","origin":[-1920,-1080],"width":60,"height":40,"scale":1.25,"source":"crop C:\\HISTORY\\{} (0,0)-(60,40)","time":"2026-12-29T00:00:00Z","expires":"2026-12-30T00:00:00Z"}}"#,
                key.name(false).to_ascii_uppercase()
            ),
        )?;

        fs::write(agent_dir.join(format!("{real_transitive}.png")), b"png2")?;
        fs::write(
            agent_dir.join(format!("{real_transitive}.json")),
            format!(
                r#"{{"id":"{real_transitive}","origin":[-1920,0],"width":30,"height":20,"scale":1.5,"source":"crop C:\\AGENT\\{}.PNG (0,0)-(30,20)","time":"2026-12-29T00:00:00Z","expires":"2026-12-30T00:00:00Z","source_id":"{}"}}"#,
                real_direct.to_ascii_uppercase(),
                real_direct.to_ascii_uppercase()
            ),
        )?;

        fs::write(agent_dir.join(format!("{unparsable}.png")), b"png3")?;
        fs::write(
            agent_dir.join(format!("{unparsable}.json")),
            b"{not valid json",
        )?;

        fs::write(agent_dir.join(format!("{locked_item}.png")), b"png4")?;
        fs::write(
            agent_dir.join(format!("{locked_item}.json")),
            format!(
                r#"{{"id":"{locked_item}","origin":null,"width":40,"height":40,"scale":null,"source":"page 1 of {}","time":"2026-12-29T00:00:00Z","expires":"2026-12-30T00:00:00Z"}}"#,
                key.name(false)
            ),
        )?;

        fs::write(agent_dir.join(format!("{unrelated}.png")), b"png5")?;
        fs::write(
            agent_dir.join(format!("{unrelated}.json")),
            r#"{"id":"agent-133900000000099999-80x80","origin":[-1920,0],"width":80,"height":80,"scale":1.25,"source":"crop C:\\history\\screenz-133900000000099999-100x100.png (0,0)-(80,80)","time":"2026-12-29T00:00:00Z","expires":"2026-12-30T00:00:00Z"}"#,
        )?;

        // Lock locked_item.png (no delete sharing): job MUST return CompletedWithPendingCleanup,
        // keep locked_item.json + pending marker, and delete the other 3 derived items!
        let png_lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(agent_dir.join(format!("{locked_item}.png")))?;
        let outcome = make_edits_permanent(&shared, &folder, key, Some(&agent_dir))?;
        assert!(matches!(
            outcome,
            PermanentOutcome::CompletedWithPendingCleanup {
                agent_removed: 3,
                ..
            }
        ));
        assert_eq!(outcome.notice(), PERMANENT_PENDING_CLEANUP_NOTICE);
        assert!(folder.has_permanent_pending(key.ticks));
        for gone in [real_direct, real_transitive, unparsable] {
            assert!(!agent_dir.join(format!("{gone}.png")).exists());
            assert!(!agent_dir.join(format!("{gone}.json")).exists());
        }
        // Locked PNG stays AND its .json sidecar is KEPT so recovery can find it again!
        assert!(agent_dir.join(format!("{locked_item}.png")).is_file());
        assert!(agent_dir.join(format!("{locked_item}.json")).is_file());
        // Unrelated negative-origin/float-scale item is UNTOUCHED!
        assert!(agent_dir.join(format!("{unrelated}.png")).is_file());
        assert!(agent_dir.join(format!("{unrelated}.json")).is_file());

        // Unlock PNG -> startup recovery deletes locked_item.png + locked_item.json and removes marker!
        drop(png_lock);
        assert_eq!(
            recover_permanent_pending_with_agent_dir(&shared, &folder, Some(&agent_dir))?,
            1
        );
        assert!(!folder.has_permanent_pending(key.ticks));
        assert!(!agent_dir.join(format!("{locked_item}.png")).exists());
        assert!(!agent_dir.join(format!("{locked_item}.json")).exists());
        assert!(agent_dir.join(format!("{unrelated}.png")).is_file());
        assert!(agent_dir.join(format!("{unrelated}.json")).is_file());
        Ok(())
    }
}

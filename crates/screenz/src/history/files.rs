use super::{
    LimitReview, Limits,
    codec::{Codec, Format},
};
use crate::Result;
use screenz_core::Bgra8Image;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::{FILETIME, HANDLE, SYSTEMTIME},
        Storage::FileSystem::*,
        System::{
            SystemInformation::GetSystemTimeAsFileTime,
            Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime},
        },
    },
    core::HSTRING,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct Key {
    pub ticks: u64,
    pub width: u32,
    pub height: u32,
}
pub fn utc_now() -> u64 {
    let t = unsafe { GetSystemTimeAsFileTime() };
    u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime)
}
pub fn local_time(ticks: u64) -> Result<SYSTEMTIME> {
    let time = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        FileTimeToSystemTime(&time, &mut utc)?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local)?;
    }
    Ok(local)
}

impl Key {
    pub fn name(self, thumb: bool) -> String {
        let suffix = if thumb { ".thumb" } else { "" };
        format!(
            "screenz-{:018}-{}x{}{suffix}.png",
            self.ticks, self.width, self.height
        )
    }
    pub fn marks(self) -> String {
        format!("{}.marks", self.name(false))
    }
    pub fn share(self) -> String {
        format!("{}.share", self.name(false))
    }
    pub fn ocr(self) -> String {
        format!("{}.ocr", self.name(false))
    }
    pub fn ocr_busy(self) -> String {
        format!("{}.ocr.busy", self.name(false))
    }
    pub fn flat(self) -> String {
        format!(
            "screenz-{:018}-{}x{}.flat.png",
            self.ticks, self.width, self.height
        )
    }
    pub fn core_key(self) -> screenz_core::history_edits::CaptureKey {
        screenz_core::history_edits::CaptureKey {
            ticks: self.ticks,
            width: self.width,
            height: self.height,
        }
    }
    fn part(name: &str) -> Option<(Self, usize)> {
        if let Some(prefix) = name.strip_suffix(".flat.png") {
            let full = format!("{prefix}.png");
            let (key, false) = Self::parse(&full)? else {
                return None;
            };
            return Some((key, 6));
        }
        if let Some(raw) = name.strip_suffix(".marks") {
            let (key, false) = Self::parse(raw)? else {
                return None;
            };
            return Some((key, 2));
        }
        if let Some(raw) = name.strip_suffix(".share") {
            let (key, false) = Self::parse(raw)? else {
                return None;
            };
            return Some((key, 3));
        }
        if let Some(raw) = name.strip_suffix(".ocr.busy") {
            let (key, false) = Self::parse(raw)? else {
                return None;
            };
            return Some((key, 5));
        }
        if let Some(raw) = name.strip_suffix(".ocr") {
            let (key, false) = Self::parse(raw)? else {
                return None;
            };
            return Some((key, 4));
        }
        Self::parse(name).map(|(key, thumb)| (key, usize::from(thumb)))
    }
    fn parse(name: &str) -> Option<(Self, bool)> {
        let raw = name.strip_prefix("screenz-")?.strip_suffix(".png")?;
        let thumb = raw.ends_with(".thumb");
        let (stamp, size) = raw.strip_suffix(".thumb").unwrap_or(raw).split_once('-')?;
        let (w, h) = size.split_once('x')?;
        let key = Self {
            ticks: stamp.parse().ok()?,
            width: w.parse().ok()?,
            height: h.parse().ok()?,
        };
        (stamp.len() == 18
            && key.width > 0
            && key.height > 0
            && key.width <= 16384
            && key.height <= screenz_stitch::MAX_HEIGHT as u32
            && (key.height <= 16384
                || u64::from(key.width) * u64::from(key.height) * 4
                    <= screenz_stitch::MAX_BYTES as u64)
            && name == key.name(thumb))
        .then_some((key, thumb))
    }
}

fn plain(meta: &fs::Metadata) -> bool {
    safe_attributes(meta.file_attributes())
}
fn safe_attributes(attributes: u32) -> bool {
    attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}
fn regular(meta: &fs::Metadata) -> bool {
    meta.is_file() && plain(meta)
}

pub const OCR_VERSION_FILE: &str = "ocr-version.v1";

#[cfg(test)]
thread_local! {
    static AFTER_OCR_RENAME_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static AFTER_RETAIN_INDEX_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_after_ocr_rename_hook(hook: impl FnOnce() + 'static) {
    AFTER_OCR_RENAME_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
fn run_after_ocr_rename_hook() {
    if let Some(hook) = AFTER_OCR_RENAME_HOOK.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

#[cfg(test)]
fn set_after_retain_index_hook(hook: impl FnOnce() + 'static) {
    AFTER_RETAIN_INDEX_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
fn run_after_retain_index_hook() {
    if let Some(hook) = AFTER_RETAIN_INDEX_HOOK.with(|slot| slot.borrow_mut().take()) {
        hook();
    }
}

fn store_part(name: &str) -> bool {
    let Some((prefix, seq)) = name.strip_suffix(".part").and_then(|s| s.rsplit_once('.')) else {
        return false;
    };
    let Some((base, pid)) = prefix.rsplit_once('.') else {
        return false;
    };
    pid.parse::<u32>()
        .is_ok_and(|n| n != 0 && n.to_string() == pid)
        && seq.parse::<u64>().is_ok_and(|n| n.to_string() == seq)
        && (Key::part(base).is_some()
            || base == "confirmed-limits.v1"
            || base == OCR_VERSION_FILE
            || screenz_core::history_edits::parse_permanent_pending_name(base).is_some())
}

pub fn atomic_write(temp: &Path, dest: &Path, bytes: &[u8], replace: bool) -> Result<File> {
    atomic_stream(temp, dest, replace, |file| Ok(file.write_all(bytes)?))
}
pub(crate) fn atomic_stream(
    temp: &Path,
    dest: &Path,
    replace: bool,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<File> {
    let mut file = OpenOptions::new()
        .write(true)
        .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
        .create_new(true)
        .share_mode(FILE_SHARE_DELETE.0)
        .open(temp)?;
    let result = (|| -> Result<()> {
        write(&mut file)?;
        file.sync_all()?;
        let mut flags = MOVEFILE_WRITE_THROUGH;
        if replace {
            flags |= MOVEFILE_REPLACE_EXISTING;
        }
        unsafe {
            MoveFileExW(
                &HSTRING::from(temp.as_os_str()),
                &HSTRING::from(dest.as_os_str()),
                flags,
            )?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        Folder::remove(&file)?;
        return Err(e);
    }
    Ok(file)
}

#[derive(Default)]
pub struct SessionImage {
    pub png: std::sync::Arc<Vec<u8>>,
    marks: Option<Vec<u8>>,
    thumb: Option<Vec<u8>>,
    share: Option<Vec<u8>>,
}
impl SessionImage {
    pub fn new(png: Vec<u8>) -> Self {
        Self {
            png: std::sync::Arc::new(png),
            ..Default::default()
        }
    }
}
pub type SessionImages = std::sync::Arc<Mutex<BTreeMap<Key, SessionImage>>>;
pub struct Folder {
    pub session: SessionImages,
    path: PathBuf,
    _parents: Vec<File>,
}
impl Folder {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("invalid history root".into());
        }
        let mut parents = Vec::new();
        let parts: Vec<_> = path.ancestors().filter(|p| p.parent().is_some()).collect();
        for dir in parts.into_iter().rev() {
            let open = || {
                OpenOptions::new()
                    .access_mode(FILE_READ_ATTRIBUTES.0)
                    .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
                    .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
                    .open(dir)
            };
            let file = match open() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if let Err(e) = fs::create_dir(dir)
                        && e.kind() != io::ErrorKind::AlreadyExists
                    {
                        return Err(e.into());
                    }
                    open()?
                }
                result => result?,
            };
            let meta = file.metadata()?;
            if !meta.is_dir() || !plain(&meta) {
                return Err("history directory is a reparse point or file".into());
            }
            parents.push(file);
        }
        if parents.len() < 2 {
            return Err("invalid history folder".into());
        }
        Ok(Self {
            session: Default::default(),
            path: path.to_owned(),
            _parents: parents,
        })
    }

    /// Recreates the history folder safely if it was deleted after `Folder::open`.
    fn ensure_dir(&self) -> Result<()> {
        if self.path.is_dir() {
            return Ok(());
        }
        let _reopened = Self::open(&self.path)?;
        Ok(())
    }

    fn index(&self) -> Result<BTreeMap<Key, [Option<u64>; 7]>> {
        self.ensure_dir()?;
        let mut files = BTreeMap::<Key, [Option<u64>; 7]>::new();
        for item in fs::read_dir(&self.path)? {
            let item = item?;
            if let Some((key, part)) = item.file_name().to_str().and_then(Key::part) {
                let meta = item.metadata()?;
                if regular(&meta) {
                    files.entry(key).or_default()[part] = Some(meta.len());
                }
            }
        }
        Ok(files)
    }

    pub fn next_key(&self, mut proposed: Key) -> Result<Key> {
        if let Some((&newest, _)) = self.index()?.last_key_value() {
            proposed.ticks = proposed.ticks.max(
                newest
                    .ticks
                    .checked_add(1)
                    .ok_or("history timestamp overflow")?,
            );
        }
        if Key::parse(&proposed.name(false)).is_none() {
            return Err("invalid history timestamp or dimensions".into());
        }
        Ok(proposed)
    }

    pub fn scan(&self) -> Result<Vec<Key>> {
        self.ensure_dir()?;
        let mut keys = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(name) = name.to_str()
                && !name.ends_with(".thumb.png")
                && let Some((key, false)) = Key::parse(name)
                && regular(&entry.metadata()?)
            {
                keys.push(key);
            }
        }
        keys.extend(self.session.lock().unwrap().keys().copied());
        keys.sort_unstable_by(|a, b| b.cmp(a));
        Ok(keys)
    }
    pub fn path(&self, key: Key, thumb: bool) -> PathBuf {
        self.path.join(key.name(thumb))
    }
    pub fn path_root(&self) -> &Path {
        &self.path
    }
    pub fn original_png(&self, key: Key) -> Result<std::sync::Arc<Vec<u8>>> {
        if let Some(entry) = self.session.lock().unwrap().get(&key) {
            return Ok(entry.png.clone());
        }
        Ok(std::sync::Arc::new(
            self.read_file(&self.path(key, false), 400 << 20)?,
        ))
    }
    pub fn read(&self, key: Key, thumb: bool) -> Result<Vec<u8>> {
        if let Some(entry) = self.session.lock().unwrap().get(&key) {
            return if thumb {
                entry.thumb.clone().ok_or("no session preview".into())
            } else {
                Ok((*entry.png).clone())
            };
        }
        self.read_file(
            &self.path(key, thumb),
            if thumb { 2 << 20 } else { 400 << 20 },
        )
    }
    pub fn marks_path(&self, key: Key) -> PathBuf {
        self.path.join(key.marks())
    }
    pub fn share_path(&self, key: Key) -> PathBuf {
        self.path.join(key.share())
    }
    pub fn ocr_path(&self, key: Key) -> PathBuf {
        self.path.join(key.ocr())
    }
    pub fn ocr_busy_path(&self, key: Key) -> PathBuf {
        self.path.join(key.ocr_busy())
    }
    pub fn flat_path(&self, key: Key) -> PathBuf {
        self.path.join(key.flat())
    }
    pub fn permanent_pending_path(&self, ticks: u64) -> PathBuf {
        self.path
            .join(screenz_core::history_edits::permanent_pending_file_name(
                ticks,
            ))
    }
    /// Fail-closed probe for `permanent-pending-<ticks>.v1`: returns `true` whenever the
    /// marker exists OR cannot be probed (any error other than positive `NotFound`).
    pub fn has_permanent_pending(&self, ticks: u64) -> bool {
        !matches!(
            fs::symlink_metadata(self.permanent_pending_path(ticks)),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        )
    }
    pub fn read_permanent_pending(&self, ticks: u64) -> Result<Option<Vec<u8>>> {
        let path = self.permanent_pending_path(ticks);
        match self.read_file(
            &path,
            screenz_core::history_edits::MAX_PERMANENT_PENDING_BYTES,
        ) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|ioe| ioe.kind() == io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
    /// Writes a brand-new `permanent-pending-<ticks>.v1` using create-new semantics
    /// (`replace = false`), failing if a marker already exists for these ticks.
    pub fn write_permanent_pending_create_new(&self, ticks: u64, bytes: &[u8]) -> Result<()> {
        self.ensure_dir()?;
        let name = screenz_core::history_edits::permanent_pending_file_name(ticks);
        let temp = self.part(name.clone());
        let dest = self.path.join(name);
        atomic_write(&temp, &dest, bytes, false)?;
        Ok(())
    }
    /// Atomically updates an existing `permanent-pending-<ticks>.v1` after commit.
    pub fn write_permanent_pending_replace(&self, ticks: u64, bytes: &[u8]) -> Result<()> {
        self.ensure_dir()?;
        let name = screenz_core::history_edits::permanent_pending_file_name(ticks);
        let temp = self.part(name.clone());
        let dest = self.path.join(name);
        atomic_write(&temp, &dest, bytes, true)?;
        Ok(())
    }
    pub fn list_permanent_pending_ticks(&self) -> Result<Vec<u64>> {
        if !self.path.is_dir() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && let Some(ticks) = screenz_core::history_edits::parse_permanent_pending_name(s)
            {
                out.push(ticks);
            }
        }
        out.sort_unstable();
        Ok(out)
    }
    pub fn open_permanent_part(&self, key: Key) -> Result<(PathBuf, File)> {
        self.ensure_dir()?;
        if Key::parse(&key.name(false)) != Some((key, false)) {
            return Err("invalid permanent capture key".into());
        }
        let temp = self.part(key.name(false));
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0 | DELETE.0)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE.0)
            .open(&temp)?;
        Ok((temp, file))
    }
    pub fn rename_replace_permanent(&self, temp: &Path, dest: &Path, replace: bool) -> Result<()> {
        if let Ok(meta) = fs::symlink_metadata(dest)
            && (!regular(&meta) || meta.permissions().readonly())
        {
            return Err("protected history entry".into());
        }
        let mut flags = MOVEFILE_WRITE_THROUGH;
        if replace {
            flags |= MOVEFILE_REPLACE_EXISTING;
        }
        unsafe {
            MoveFileExW(
                &HSTRING::from(temp.as_os_str()),
                &HSTRING::from(dest.as_os_str()),
                flags,
            )?;
        }
        Ok(())
    }
    pub fn write_thumbnail(&self, key: Key, thumb_png: &[u8]) -> Result<()> {
        self.ensure_dir()?;
        let dest = self.path(key, true);
        if let Ok(meta) = fs::symlink_metadata(&dest)
            && (!regular(&meta) || meta.permissions().readonly())
        {
            return Err("protected thumbnail entry".into());
        }
        let temp = self.part(key.name(true));
        atomic_write(&temp, &dest, thumb_png, true)?;
        Ok(())
    }
    pub fn delete_path_permanently(&self, path: &Path) -> Result<()> {
        let file = match OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if !regular(&meta) || meta.permissions().readonly() {
            return Err("history item protected".into());
        }
        Self::remove(&file)
    }
    pub fn list_capture_part_names(&self, ticks: u64) -> Result<Vec<String>> {
        if !self.path.is_dir() {
            return Ok(Vec::new());
        }
        let prefix = format!("screenz-{ticks:018}-");
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && s.starts_with(&prefix)
                && store_part(s)
            {
                out.push(s.to_owned());
            }
        }
        Ok(out)
    }
    pub fn has_session(&self, key: Key) -> bool {
        self.session.lock().unwrap().contains_key(&key)
    }
    pub fn ocr_version_path(&self) -> PathBuf {
        self.path.join(OCR_VERSION_FILE)
    }
    pub fn read_ocr_version(&self) -> Result<Option<String>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .open(self.ocr_version_path())
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if !regular(&meta) || meta.len() > 64 {
            return Err("invalid ocr version file".into());
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(65).read_to_end(&mut bytes)?;
        if bytes.len() > 64 {
            return Err("oversize ocr version file".into());
        }
        let text = String::from_utf8(bytes).map_err(|_| "invalid ocr version encoding")?;
        Ok(Some(text.trim().to_string()))
    }
    pub fn write_ocr_version(&self, version: &str) -> Result<()> {
        if version.is_empty() || version.len() > 64 {
            return Err("invalid ocr version".into());
        }
        self.ensure_dir()?;
        let dest = self.ocr_version_path();
        if let Ok(meta) = fs::symlink_metadata(&dest)
            && (!regular(&meta) || meta.permissions().readonly())
        {
            return Err("protected ocr version file".into());
        }
        drop(atomic_write(
            &self.part(OCR_VERSION_FILE.into()),
            &dest,
            version.as_bytes(),
            true,
        )?);
        Ok(())
    }
    pub fn remove_ocr_version(&self) -> Result<()> {
        let file = OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.ocr_version_path());
        match file {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Ok(f) => {
                let meta = f.metadata()?;
                if regular(&meta) && !meta.permissions().readonly() {
                    Self::remove(&f)
                } else {
                    Err("protected ocr version file".into())
                }
            }
            Err(e) => Err(e.into()),
        }
    }
    pub fn read_ocr_busy_attempt(&self, key: Key) -> Option<u32> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .open(self.ocr_busy_path(key))
            .ok()?;
        let meta = file.metadata().ok()?;
        if !regular(&meta) || meta.len() > 16 {
            return None;
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(17).read_to_end(&mut bytes).ok()?;
        let s = std::str::from_utf8(&bytes).ok()?.trim();
        s.parse::<u32>().ok().filter(|&n| n >= 1)
    }
    pub fn write_ocr_busy(&self, key: Key, attempt: u32) -> Result<()> {
        if Key::parse(&key.name(false)) != Some((key, false))
            || self.session.lock().unwrap().contains_key(&key)
        {
            return Ok(());
        }
        let attempt = attempt.max(1);
        let original = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.path(key, false))?;
        if !regular(&original.metadata()?) {
            return Err("invalid original".into());
        }
        let dest = self.ocr_busy_path(key);
        if let Ok(meta) = fs::symlink_metadata(&dest)
            && (!regular(&meta) || meta.permissions().readonly())
        {
            return Err("protected ocr marker".into());
        }
        let payload = attempt.to_string();
        drop(atomic_write(
            &self.part(key.ocr_busy()),
            &dest,
            payload.as_bytes(),
            true,
        )?);
        drop(original);
        if matches!(
            fs::symlink_metadata(self.path(key, false)),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        ) {
            self.remove_ocr_busy(key);
        }
        Ok(())
    }
    pub fn remove_ocr_busy(&self, key: Key) {
        if let Ok(file) = self.delete_ocr_busy(key) {
            let _ = Self::remove(&file);
        }
    }
    pub fn remove_ocr_if_present(&self, key: Key) {
        if let Ok(file) = self.delete_ocr(key) {
            let _ = Self::remove(&file);
        }
    }
    pub fn remove_flat_if_present(&self, key: Key) {
        if let Ok(file) = self.delete_flat(key) {
            let _ = Self::remove(&file);
        }
    }
    /// Stages a rendered flat PNG with its `szMk` chunk to a temporary `.part` file, then
    /// runs `commit_with_gate` to atomically rename it into place only if the caller's
    /// serialized marks check confirms the `.marks` bytes on disk still match.
    pub fn write_flat_committed(
        &self,
        key: Key,
        write_final: impl FnOnce(&mut File) -> Result<()>,
        commit_gate: impl FnOnce(u64, &dyn Fn() -> Result<()>) -> Result<bool>,
    ) -> Result<bool> {
        if Key::parse(&key.name(false)) != Some((key, false)) {
            return Err("invalid flat key".into());
        }
        if self.has_session(key) {
            return Ok(false);
        }
        let original = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.path(key, false))?;
        if !regular(&original.metadata()?) {
            return Err("invalid original".into());
        }
        let dest = self.flat_path(key);
        if let Ok(meta) = fs::symlink_metadata(&dest)
            && (!regular(&meta) || meta.permissions().readonly())
        {
            return Err("protected flat entry".into());
        }
        let temp = self.part(key.flat());
        let mut file = OpenOptions::new()
            .write(true)
            .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE.0)
            .open(&temp)?;
        let staged = (|| -> Result<u64> {
            write_final(&mut file)?;
            file.sync_all()?;
            Ok(file.metadata()?.len())
        })();
        let staged_len = match staged {
            Ok(len) => len,
            Err(e) => {
                let _ = Self::remove(&file);
                return Err(e);
            }
        };
        let renamed = commit_gate(staged_len, &|| {
            unsafe {
                MoveFileExW(
                    &HSTRING::from(temp.as_os_str()),
                    &HSTRING::from(dest.as_os_str()),
                    MOVEFILE_WRITE_THROUGH | MOVEFILE_REPLACE_EXISTING,
                )?;
            }
            Ok(())
        });
        let committed = match renamed {
            Ok(true) => true,
            Ok(false) => {
                let _ = Self::remove(&file);
                false
            }
            Err(e) => {
                let _ = Self::remove(&file);
                return Err(e);
            }
        };
        drop(file);
        drop(original);
        if committed
            && matches!(
                fs::symlink_metadata(self.path(key, false)),
                Err(e) if e.kind() == io::ErrorKind::NotFound
            )
        {
            self.remove_flat_if_present(key);
            return Ok(false);
        }
        Ok(committed)
    }
    pub fn open_temp_part(&self, key: Key) -> Result<(PathBuf, File)> {
        self.ensure_dir()?;
        let temp = self.part(key.flat());
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .access_mode(FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0 | DELETE.0)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE.0)
            .open(&temp)?;
        Ok((temp, file))
    }
    pub fn discard_temp_part(file: &File) {
        let _ = Self::remove(file);
    }
    pub fn read_ocr(&self, key: Key) -> Result<Option<Vec<u8>>> {
        if self.session.lock().unwrap().contains_key(&key) {
            return Ok(None);
        }
        let max = screenz_core::ocr::MAX_OCR_FILE_BYTES as u64;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .open(self.ocr_path(key))
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if !regular(&meta) || meta.len() > max {
            return Err("invalid ocr file".into());
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(max + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > max {
            return Err("oversize ocr file".into());
        }
        Ok(Some(bytes))
    }
    pub fn write_ocr(&self, key: Key, bytes: &[u8]) -> Result<()> {
        if Key::parse(&key.name(false)) != Some((key, false))
            || bytes.len() > screenz_core::ocr::MAX_OCR_FILE_BYTES
        {
            return Err("invalid ocr data".into());
        }
        if self.session.lock().unwrap().contains_key(&key) {
            return Ok(());
        }
        let original = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.path(key, false))?;
        if !regular(&original.metadata()?) {
            return Err("invalid original".into());
        }
        let dest = self.ocr_path(key);
        if let Ok(meta) = fs::symlink_metadata(&dest)
            && (!regular(&meta) || meta.permissions().readonly())
        {
            return Err("protected ocr entry".into());
        }
        drop(atomic_write(&self.part(key.ocr()), &dest, bytes, true)?);
        drop(original);
        #[cfg(test)]
        run_after_ocr_rename_hook();
        // If the original capture was deleted concurrently during our write/rename,
        // remove the newly committed sidecar so no orphan text survives.
        if matches!(
            fs::symlink_metadata(self.path(key, false)),
            Err(e) if e.kind() == io::ErrorKind::NotFound
        ) {
            self.remove_ocr_if_present(key);
        }
        Ok(())
    }
    pub fn delete_all_ocr(&self) -> Result<()> {
        if !self.path.is_dir() {
            return Ok(());
        }
        let mut first_err: Result<()> = Ok(());
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let is_ocr = name == OCR_VERSION_FILE
                || Key::part(name).is_some_and(|(_, part)| matches!(part, 4 | 5));
            let is_ocr_part = store_part(name)
                && name
                    .strip_suffix(".part")
                    .and_then(|s| s.rsplit_once('.'))
                    .and_then(|(p, _)| p.rsplit_once('.'))
                    .is_some_and(|(base, _)| {
                        base == OCR_VERSION_FILE
                            || Key::part(base).is_some_and(|(_, part)| matches!(part, 4 | 5))
                    });
            if !is_ocr && !is_ocr_part {
                continue;
            }
            let file = OpenOptions::new()
                .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
                .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(entry.path());
            match file {
                Ok(f) => {
                    let meta = f.metadata()?;
                    if regular(&meta) && !meta.permissions().readonly() {
                        if let Err(e) = Self::remove(&f)
                            && first_err.is_ok()
                        {
                            first_err = Err(e);
                        }
                    } else if first_err.is_ok() {
                        first_err = Err("protected ocr file".into());
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    if first_err.is_ok() {
                        first_err = Err(e.into());
                    }
                }
            }
        }
        first_err
    }
    pub fn read_share(&self, key: Key) -> Result<Vec<u8>> {
        if let Some(entry) = self.session.lock().unwrap().get(&key) {
            return entry
                .share
                .clone()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound).into());
        }
        self.read_file(&self.share_path(key), 64 << 10)
    }
    pub fn write_share(&self, key: Key, bytes: &[u8]) -> Result<()> {
        if let Some(entry) = self.session.lock().unwrap().get_mut(&key) {
            entry.share = Some(bytes.to_vec());
            return Ok(());
        }
        self.ensure_dir()?;
        let dest = self.share_path(key);
        drop(atomic_write(&self.part(key.share()), &dest, bytes, true)?);
        Ok(())
    }
    pub fn read_marks(&self, key: Key) -> Result<Option<Vec<u8>>> {
        if let Some(entry) = self.session.lock().unwrap().get(&key) {
            return Ok(entry.marks.clone());
        }
        let max = 1 << 20;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .open(self.marks_path(key))
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let meta = file.metadata()?;
        if !regular(&meta) || meta.len() > max {
            return Err("invalid history file".into());
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(max).read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }
    fn read_file(&self, path: &Path, max: u64) -> Result<Vec<u8>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(FILE_SHARE_READ.0)
            .open(path)?;
        let meta = file.metadata()?;
        if !regular(&meta) || meta.len() > max {
            return Err("invalid history file".into());
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.take(max).read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub fn clean_parts(&self) -> Result<()> {
        self.ensure_dir()?;
        let pending_ticks: std::collections::HashSet<u64> =
            self.list_permanent_pending_ticks()?.into_iter().collect();
        for entry in fs::read_dir(&self.path)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let orphan = Key::part(name).and_then(|(key, part)| (part != 0).then_some(key));
            if orphan.is_none() && !store_part(name) {
                continue;
            }
            // Do not touch files belonging to a capture with an active permanent-edit pending marker.
            if let Some((key, _)) = Key::part(name)
                && pending_ticks.contains(&key.ticks)
            {
                continue;
            }
            if let Some(rest) = name.strip_prefix("screenz-")
                && let Some((stamp, _)) = rest.split_once('-')
                && stamp.len() == 18
                && let Ok(ticks) = stamp.parse::<u64>()
                && pending_ticks.contains(&ticks)
            {
                continue;
            }
            let file = OpenOptions::new()
                .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(entry.path());
            if let Ok(file) = file {
                let meta = file.metadata()?;
                if let Some(key) = orphan
                    && !matches!(fs::symlink_metadata(self.path(key,false)), Err(e) if e.kind()==io::ErrorKind::NotFound)
                {
                    continue;
                }
                if regular(&meta) && !meta.permissions().readonly() {
                    Self::remove(&file)?;
                }
            }
        }
        Ok(())
    }

    pub fn write_edits(&self, key: Key, bytes: &[u8], thumb: Option<&[u8]>) -> Result<()> {
        if Key::parse(&key.name(false)) != Some((key, false)) || bytes.len() > 1 << 20 {
            return Err("invalid edit".into());
        }
        if let Some(entry) = self.session.lock().unwrap().get_mut(&key) {
            entry.marks = Some(bytes.into());
            entry.thumb = thumb.map(Into::into);
            return Ok(());
        }
        let original = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.path(key, false))?;
        if !regular(&original.metadata()?) {
            return Err("invalid original".into());
        }
        let dest = self.marks_path(key);
        for path in [&dest, &self.flat_path(key), &self.path(key, true)] {
            if let Ok(meta) = fs::symlink_metadata(path)
                && (!regular(&meta) || meta.permissions().readonly())
            {
                return Err("protected history entry".into());
            }
        }
        // Remove any existing flat PNG before committing new marks so a pasted flat
        // path never shows a picture older than the new marks. If removal fails,
        // still commit the new marks so the old flat fails its hash binding; the
        // flat writer will replace it once the lock clears.
        match self.delete_flat(key) {
            Ok(file) => {
                if let Err(e) = Self::remove(&file) {
                    crate::log::recovered(format!("remove old flat png before marks commit: {e}"));
                }
            }
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
            Err(e) => {
                crate::log::recovered(format!("open old flat png before marks commit: {e}"));
            }
        }
        // Remove the old thumbnail first. If another handle prevents removal,
        // commit the new marks and thumbnail hash before reporting the failure.
        // Readers must reject the stale preview even during the retry interval.
        let removed = match self.deletable(key, true) {
            Ok(file) => Self::remove(&file),
            Err(e)
                if e.downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        };
        drop(atomic_write(&self.part(key.marks()), &dest, bytes, true)?);
        removed?;
        if let Some(data) = thumb {
            drop(atomic_write(
                &self.temp(key, true),
                &self.path(key, true),
                data,
                true,
            )?);
        }
        Ok(())
    }

    /// Removes `.marks` and `.flat.png` when edits are cleared (empty document or "Remove all edits"),
    /// and updates or clears `.thumb.png`.
    pub fn clear_edits(&self, key: Key, thumb: Option<&[u8]>) -> Result<()> {
        if Key::parse(&key.name(false)) != Some((key, false)) {
            return Err("invalid edit".into());
        }
        if let Some(entry) = self.session.lock().unwrap().get_mut(&key) {
            entry.marks = None;
            entry.thumb = thumb.map(Into::into);
            return Ok(());
        }
        let original = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.path(key, false))?;
        if !regular(&original.metadata()?) {
            return Err("invalid original".into());
        }
        for path in [
            &self.marks_path(key),
            &self.flat_path(key),
            &self.path(key, true),
        ] {
            if let Ok(meta) = fs::symlink_metadata(path)
                && (!regular(&meta) || meta.permissions().readonly())
            {
                return Err("protected history entry".into());
            }
        }
        let remove_if_found = |res: Result<File>| -> Result<()> {
            match res {
                Ok(file) => Self::remove(&file),
                Err(e)
                    if e.downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
                {
                    Ok(())
                }
                Err(e) => Err(e),
            }
        };
        remove_if_found(self.delete_flat(key))?;
        remove_if_found(self.delete_marks(key))?;
        let removed_thumb = remove_if_found(self.deletable(key, true));
        removed_thumb?;
        if let Some(data) = thumb {
            drop(atomic_write(
                &self.temp(key, true),
                &self.path(key, true),
                data,
                true,
            )?);
        }
        Ok(())
    }
    fn temp(&self, key: Key, thumb: bool) -> PathBuf {
        self.part(key.name(thumb))
    }
    fn part(&self, name: String) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        self.path.join(format!(
            "{}.{}.{}.part",
            name,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }
    fn commit(&self, key: Key, thumb: bool, bytes: &[u8]) -> Result<File> {
        atomic_write(&self.temp(key, thumb), &self.path(key, thumb), bytes, false)
    }

    fn is_already_exists(err: &(dyn std::error::Error + 'static)) -> bool {
        if let Some(io_err) = err.downcast_ref::<io::Error>()
            && (io_err.kind() == io::ErrorKind::AlreadyExists
                || matches!(io_err.raw_os_error(), Some(80 | 183)))
        {
            return true;
        }
        if let Some(win_err) = err.downcast_ref::<windows::core::Error>() {
            let code = (win_err.code().0 as u32) & 0xffff;
            return code == 80 || code == 183;
        }
        false
    }

    pub fn save_scroll(
        &self,
        mut key: Key,
        rows: impl super::codec::Blocks,
        codec: &Codec,
        max_bytes: u64,
    ) -> Result<Key> {
        self.ensure_dir()?;
        let temp_full = self.temp(key, false);
        let full_file = OpenOptions::new()
            .write(true)
            .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
            .create_new(true)
            .share_mode(FILE_SHARE_DELETE.0)
            .open(&temp_full)?;
        let encoded = (|| -> Result<Vec<u8>> {
            let small = codec.write_blocks(&full_file, rows)?;
            let thumb = codec.encode(&small, Format::Png, false)?;
            full_file.sync_all()?;
            if full_file.metadata()?.len() + thumb.len() as u64 > max_bytes {
                return Err("capture exceeds history limits".into());
            }
            Ok(thumb)
        })();
        let thumb = match encoded {
            Ok(t) => t,
            Err(e) => {
                let _ = Self::remove(&full_file);
                return Err(e);
            }
        };
        for _ in 0..64 {
            if Key::parse(&key.name(false)).is_none() {
                let _ = Self::remove(&full_file);
                return Err("invalid history timestamp or dimensions".into());
            }
            let preview = match self.commit(key, true, &thumb) {
                Ok(p) => p,
                Err(e) if Self::is_already_exists(e.as_ref()) => {
                    key.ticks = key
                        .ticks
                        .checked_add(1)
                        .ok_or("history timestamp overflow")?;
                    continue;
                }
                Err(e) => {
                    let _ = Self::remove(&full_file);
                    return Err(e);
                }
            };
            let dest = self.path(key, false);
            let moved = unsafe {
                MoveFileExW(
                    &HSTRING::from(temp_full.as_os_str()),
                    &HSTRING::from(dest.as_os_str()),
                    MOVEFILE_WRITE_THROUGH,
                )
            };
            match moved {
                Ok(()) => return Ok(key),
                Err(e) if Self::is_already_exists(&e) => {
                    let _ = Self::remove(&preview);
                    key.ticks = key
                        .ticks
                        .checked_add(1)
                        .ok_or("history timestamp overflow")?;
                }
                Err(e) => {
                    let _ = Self::remove(&preview);
                    let _ = Self::remove(&full_file);
                    return Err(e.into());
                }
            }
        }
        let _ = Self::remove(&full_file);
        Err("could not allocate unique history filename".into())
    }

    pub fn save(
        &self,
        mut key: Key,
        image: &Bgra8Image,
        codec: &Codec,
        max_bytes: u64,
    ) -> Result<Key> {
        self.ensure_dir()?;
        let full = codec.encode(image, Format::Png, false)?;
        let thumb = codec.encode(image, Format::Png, true)?;
        if (full.len() + thumb.len()) as u64 > max_bytes {
            return Err("capture exceeds history limits".into());
        }
        for _ in 0..64 {
            if Key::parse(&key.name(false)).is_none() {
                return Err("invalid history timestamp or dimensions".into());
            }
            let preview = match self.commit(key, true, &thumb) {
                Ok(p) => p,
                Err(e) if Self::is_already_exists(e.as_ref()) => {
                    key.ticks = key
                        .ticks
                        .checked_add(1)
                        .ok_or("history timestamp overflow")?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            match self.commit(key, false, &full) {
                Ok(_) => return Ok(key),
                Err(e) if Self::is_already_exists(e.as_ref()) => {
                    let _ = Self::remove(&preview);
                    key.ticks = key
                        .ticks
                        .checked_add(1)
                        .ok_or("history timestamp overflow")?;
                }
                Err(e) => {
                    let _ = Self::remove(&preview);
                    return Err(e);
                }
            }
        }
        Err("could not allocate unique history filename".into())
    }

    pub fn deletable(&self, key: Key, thumb: bool) -> Result<File> {
        self.checked_delete(self.path(key, thumb), key)
    }
    pub fn delete_marks(&self, key: Key) -> Result<File> {
        self.checked_delete(self.marks_path(key), key)
    }
    pub fn delete_share(&self, key: Key) -> Result<File> {
        self.checked_delete(self.share_path(key), key)
    }
    pub fn delete_ocr(&self, key: Key) -> Result<File> {
        self.checked_delete(self.ocr_path(key), key)
    }
    pub fn delete_ocr_busy(&self, key: Key) -> Result<File> {
        self.checked_delete(self.ocr_busy_path(key), key)
    }
    pub fn delete_flat(&self, key: Key) -> Result<File> {
        self.checked_delete(self.flat_path(key), key)
    }
    fn checked_delete(&self, path: PathBuf, key: Key) -> Result<File> {
        if Key::parse(&key.name(false)) != Some((key, false)) {
            return Err("invalid history key".into());
        }
        let file = OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)?;
        let meta = file.metadata()?;
        if !regular(&meta) || meta.permissions().readonly() {
            return Err("history item protected".into());
        }
        Ok(file)
    }

    fn remove(file: &File) -> Result<()> {
        let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        unsafe {
            SetFileInformationByHandle(
                HANDLE(file.as_raw_handle()),
                FileDispositionInfo,
                (&raw const info).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )?
        };
        Ok(())
    }

    pub fn clear_limits_on_uninstall(&self) -> Result<()> {
        let file = OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(self.limits_path());
        match file {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Ok(f) if regular(&f.metadata()?) => Self::remove(&f),
            Ok(_) => Err("invalid limits file".into()),
            Err(e) => Err(e.into()),
        }
    }

    fn limits_path(&self) -> PathBuf {
        self.path.join("confirmed-limits.v1")
    }

    pub(crate) fn confirmed(&self) -> Option<Limits> {
        let bytes = self.read_file(&self.limits_path(), 32).ok()?;
        let raw: &[u8; 32] = bytes.as_slice().try_into().ok()?;
        let [items, size, check_items, check_size] = raw
            .as_chunks::<8>()
            .0
            .try_into()
            .ok()
            .map(|words: &[[u8; 8]; 4]| words.map(u64::from_le_bytes))?;
        (items > 0 && size > 0 && items == !check_items && size == !check_size)
            .then_some(Limits { items, bytes: size })
    }

    pub(super) fn confirm(&self, cap: Limits) -> Result<()> {
        self.ensure_dir()?;
        let words = [cap.items, cap.bytes, !cap.items, !cap.bytes].map(u64::to_le_bytes);
        drop(atomic_write(
            &self.part("confirmed-limits.v1".into()),
            &self.limits_path(),
            words.as_flattened(),
            true,
        )?);
        Ok(())
    }

    // Only Settings can lower a confirmed cap, even if the folder is empty.
    pub(super) fn startup_limits(
        &self,
        requested: Limits,
        shared: &super::Shared,
        maintenance: bool,
    ) -> Result<Option<Limits>> {
        let prior = self.confirmed();
        let effective = match prior {
            Some(old) => Limits {
                items: requested.items.max(old.items),
                bytes: requested.bytes.max(old.bytes),
            },
            None if !self.forecast(requested)?.1.is_empty() => {
                shared.request_review(LimitReview::Paused);
                return Ok(None);
            }
            None => requested,
        };
        if prior != Some(effective) {
            self.confirm(effective)?;
        }
        if effective != requested {
            shared.request_review(LimitReview::Active(effective));
            return Ok(Some(effective));
        }
        if maintenance {
            self.retain_with_permanent(requested, &shared.pinned, None, None, &shared.permanent)?;
        }
        Ok(Some(requested))
    }

    pub(super) fn enforce_policy_limits(
        &self,
        user_limits: Option<Limits>,
        saved: Option<Key>,
        shared: &super::Shared,
        policy: &crate::policy::Policy,
    ) -> Result<Option<Limits>> {
        if !policy.has_history_limits() {
            return Ok(user_limits);
        }
        let eff = policy.effective_history_limits(
            user_limits.is_some(),
            user_limits.map_or(0, |l| l.items),
            user_limits.map_or(0, |l| l.bytes),
        );
        let eff_cap = Limits {
            items: eff.items,
            bytes: eff.bytes,
        };
        let ledger = self.path.parent().map(|p| p.join(crate::share::STATE_FILE));
        self.retain_approved_with_ledger_and_policy_log(
            eff_cap,
            &shared.pinned,
            saved,
            None,
            ledger.as_deref(),
            true,
            Some((user_limits, &shared.policy_eviction_logged)),
            Some(&shared.permanent),
        )?;
        Ok(Some(eff_cap))
    }

    pub fn total_bytes(&self) -> Result<u64> {
        let mut total = 0u64;
        for (_, sizes) in self.index()? {
            for n in sizes.into_iter().flatten() {
                total = total.saturating_add(n);
            }
        }
        Ok(total)
    }

    pub fn forecast(&self, limits: Limits) -> Result<(Limits, Vec<Key>)> {
        let mut total = Limits { items: 0, bytes: 0 };
        let mut remove = Vec::new();
        for (key, [full, thumb, marks, share, ocr, ocr_busy, flat]) in
            self.index()?.into_iter().rev()
        {
            total.items += u64::from(full.is_some());
            for n in [full, thumb, marks, share, ocr, ocr_busy, flat]
                .into_iter()
                .flatten()
            {
                total.bytes = total.bytes.saturating_add(n)
            }
            if full.is_some() && (total.items > limits.items || total.bytes > limits.bytes) {
                remove.push(key)
            }
        }
        Ok((total, remove))
    }
    #[cfg(test)]
    pub fn retain(&self, limits: Limits, pinned: &Mutex<Option<Key>>) -> Result<()> {
        self.retain_except(limits, pinned, None)
    }
    #[cfg(test)]
    pub fn retain_except(
        &self,
        limits: Limits,
        pinned: &Mutex<Option<Key>>,
        saved: Option<Key>,
    ) -> Result<()> {
        self.retain_approved(limits, pinned, saved, None)
    }
    pub fn purge_on_uninstall(&self, pinned: &Mutex<Option<Key>>) -> Result<()> {
        let mut first_err = self.retain_approved_with_ledger(
            Limits { items: 0, bytes: 0 },
            pinned,
            None,
            None,
            None,
            false,
        );
        if let Err(e) = self.remove_ocr_version()
            && first_err.is_ok()
        {
            first_err = Err(e);
        }
        first_err
    }
    #[cfg(test)]
    pub(super) fn retain_approved(
        &self,
        limits: Limits,
        pinned: &Mutex<Option<Key>>,
        saved: Option<Key>,
        approved: Option<&[Key]>,
    ) -> Result<()> {
        let ledger = self.path.parent().map(|p| p.join(crate::share::STATE_FILE));
        self.retain_approved_with_ledger(limits, pinned, saved, approved, ledger.as_deref(), true)
    }
    pub(super) fn retain_with_permanent(
        &self,
        limits: Limits,
        pinned: &Mutex<Option<Key>>,
        saved: Option<Key>,
        approved: Option<&[Key]>,
        permanent: &super::permanent::PermanentState,
    ) -> Result<()> {
        let ledger = self.path.parent().map(|p| p.join(crate::share::STATE_FILE));
        self.retain_approved_with_ledger_and_policy_log(
            limits,
            pinned,
            saved,
            approved,
            ledger.as_deref(),
            true,
            None,
            Some(permanent),
        )
    }
    pub(crate) fn retain_approved_with_ledger(
        &self,
        limits: Limits,
        pinned: &Mutex<Option<Key>>,
        saved: Option<Key>,
        approved: Option<&[Key]>,
        ledger: Option<&Path>,
        preserve_active_shares: bool,
    ) -> Result<()> {
        self.retain_approved_with_ledger_and_policy_log(
            limits,
            pinned,
            saved,
            approved,
            ledger,
            preserve_active_shares,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn retain_approved_with_ledger_and_policy_log(
        &self,
        limits: Limits,
        pinned: &Mutex<Option<Key>>,
        saved: Option<Key>,
        approved: Option<&[Key]>,
        ledger: Option<&Path>,
        preserve_active_shares: bool,
        policy_log: Option<(Option<Limits>, &std::sync::atomic::AtomicBool)>,
        permanent: Option<&super::permanent::PermanentState>,
    ) -> Result<()> {
        let (mut count, mut size) = (0u64, 0u64);
        let mut failed = false;
        let indexed = self.index()?;
        if let Some((user_limits, logged)) = policy_log
            && !logged.load(std::sync::atomic::Ordering::Acquire)
        {
            let count_removals = |cap: Limits| -> usize {
                let (mut c, mut s, mut rem) = (0u64, 0u64, 0usize);
                for (_, &[full, thumb, marks, share, ocr, ocr_busy, flat]) in indexed.iter().rev() {
                    c += u64::from(full.is_some());
                    for n in [full, thumb, marks, share, ocr, ocr_busy, flat]
                        .into_iter()
                        .flatten()
                    {
                        s = s.saturating_add(n);
                    }
                    if full.is_some() && (c > cap.items || s > cap.bytes) {
                        rem += 1;
                    }
                }
                rem
            };
            let policy_rem = count_removals(limits);
            let user_rem = user_limits.map_or(0, count_removals);
            let extra = policy_rem.saturating_sub(user_rem);
            if extra > 0 && !logged.swap(true, std::sync::atomic::Ordering::AcqRel) {
                crate::log::record(format!(
                    "History retention policy removing {extra} capture(s)."
                ));
            }
        }
        #[cfg(test)]
        run_after_retain_index_hook();
        for (key, [full, thumb, marks, share, ocr, ocr_busy, flat]) in indexed.into_iter().rev() {
            if full.is_some() {
                count += 1;
            }
            size = size
                .saturating_add(full.unwrap_or(0))
                .saturating_add(thumb.unwrap_or(0))
                .saturating_add(marks.unwrap_or(0))
                .saturating_add(share.unwrap_or(0))
                .saturating_add(ocr.unwrap_or(0))
                .saturating_add(ocr_busy.unwrap_or(0))
                .saturating_add(flat.unwrap_or(0));
            if saved == Some(key)
                || count <= limits.items && size <= limits.bytes
                || approved.is_some_and(|keys| {
                    keys.binary_search_by(|candidate| key.cmp(candidate))
                        .is_err()
                })
            {
                continue;
            }
            if *pinned.lock().unwrap_or_else(|e| e.into_inner()) == Some(key) {
                continue;
            }
            if permanent.is_some_and(|p| p.is_active(key.ticks))
                || self.has_permanent_pending(key.ticks)
            {
                continue;
            }
            let delete = || -> Result<()> {
                let image = full.map(|_| self.deletable(key, false)).transpose()?;
                let preview = thumb.map(|_| self.deletable(key, true)).transpose()?;
                let edits = marks.map(|_| self.delete_marks(key)).transpose()?;
                let flat_img = flat.map(|_| self.delete_flat(key)).transpose()?;
                let ocr_meta = ocr.map(|_| self.delete_ocr(key)).transpose()?;
                // Preserve any active share handle in durable share-state.json before
                // removing the local .share companion during History retention.
                let mut preserve_share_file = false;
                if preserve_active_shares
                    && share.is_some()
                    && let Ok(bytes) = self.read_share(key)
                    && let Ok(rec) = crate::share::ShareRecord::from_json_bytes(&bytes)
                    && !rec.deleted
                {
                    let saved_to_ledger =
                        ledger.is_some_and(|p| crate::share::record_ledger_at(p, &rec).is_ok());
                    if !saved_to_ledger {
                        crate::log::recovered(
                            "retention could not preserve active share handle in share-state.json"
                                .into(),
                        );
                        preserve_share_file = true;
                    }
                }
                let share_meta = (share.is_some() && !preserve_share_file)
                    .then(|| self.delete_share(key))
                    .transpose()?;
                let pin = pinned.lock().unwrap_or_else(|e| e.into_inner());
                if *pin == Some(key)
                    || permanent.is_some_and(|p| p.is_active(key.ticks))
                    || self.has_permanent_pending(key.ticks)
                {
                    return Ok(());
                }
                if let Some(image) = image {
                    Self::remove(&image)?;
                }
                if let Some(preview) = preview {
                    Self::remove(&preview)?;
                }
                if let Some(edits) = edits {
                    Self::remove(&edits)?;
                }
                if let Some(flat_img) = flat_img {
                    Self::remove(&flat_img)?;
                }
                if let Some(ocr_meta) = ocr_meta {
                    Self::remove(&ocr_meta)?;
                }
                if let Some(share_meta) = share_meta {
                    Self::remove(&share_meta)?;
                }
                // After handles are dropped and PNG is gone, remove any raced .flat.png / .ocr / .ocr.busy best-effort
                // (not in the `?` chain so a companion that already vanished is never an error).
                self.remove_flat_if_present(key);
                self.remove_ocr_if_present(key);
                self.remove_ocr_busy(key);
                if preserve_share_file {
                    return Err("active share handle could not be preserved".into());
                }
                Ok(())
            };
            if delete().is_err() {
                failed = true
            }
        }
        if failed {
            return Err("could not remove protected or busy history items".into());
        }
        Ok(())
    }
}

#[cfg(test)]
pub struct Temp(pub PathBuf);
#[cfg(test)]
impl Temp {
    pub fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "screenz-{}-{}-{}",
            std::process::id(),
            utc_now(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}
#[cfg(test)]
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(n: u64) -> Key {
        Key {
            ticks: 133000000000000000 + n,
            width: 80,
            height: 60,
        }
    }
    #[test]
    fn lower_limits_wait_even_when_nothing_would_be_removed() -> Result<()> {
        use crate::{config::Config, history::History};
        use screenz_core::Bgra8Image;
        use std::sync::Arc;
        for (count, size) in [(999, false), (1000, false), (999, true), (1000, true)] {
            let temp = Temp::new();
            let folder = Folder::open(&temp.0)?;
            let config = temp.0.join("config.txt");
            let original = Config::parse("history_max_items=5000\nhistory_max_mb=2048");
            original.persist(&config, &Config::default(), true)?;
            folder.confirm(original.limits)?;
            for i in 0..count {
                let len = if size && i == 0 {
                    (1 << 20) - count as usize + 1
                } else {
                    1
                };
                fs::write(folder.path(key(i), false), vec![1; len])?;
            }
            if size {
                fs::write(&config, "history_max_items=5000\nhistory_max_mb=1")?;
            } else {
                fs::remove_file(&config)?;
            }
            let mut h = History::in_temp_folder(&temp.0, &Config::read(&config))?;
            for _ in 0..5 {
                h.enqueue(Arc::new(Bgra8Image::new_zeroed(8, 8).unwrap()));
            }
            h.shutdown();
            assert_eq!(folder.confirmed(), Some(original.limits));
            assert_eq!(
                h.shared.limit_review(),
                LimitReview::Active(original.limits)
            );
            assert_eq!(folder.scan()?.len(), count as usize + 5);
            assert!(folder.path(key(0), false).is_file());
        }
        Ok(())
    }
    #[test]
    fn raise_only_the_higher_limit_and_clean_old_records() -> Result<()> {
        use crate::history::Shared;
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let initial = Limits::default();
        let larger = Limits {
            items: 3000,
            bytes: 5000 << 20,
        };
        folder.confirm(initial)?;
        let state = Shared::default();
        assert_eq!(folder.startup_limits(larger, &state, true)?, Some(larger));
        assert_eq!(state.limit_review(), LimitReview::None);
        for (request, effective) in [
            (
                Limits {
                    items: 5,
                    bytes: 6000 << 20,
                },
                Limits {
                    items: 3000,
                    bytes: 6000 << 20,
                },
            ),
            (
                Limits {
                    items: 4000,
                    bytes: 1 << 20,
                },
                Limits {
                    items: 4000,
                    bytes: 6000 << 20,
                },
            ),
        ] {
            assert_eq!(
                folder.startup_limits(request, &state, true)?,
                Some(effective)
            );
            assert_eq!(folder.confirmed(), Some(effective));
            assert_eq!(state.limit_review(), LimitReview::Active(effective));
            assert_eq!(
                state.limits_notice.swap(false, Ordering::AcqRel),
                effective.items == 3000
            );
        }
        let abandoned = folder.part("confirmed-limits.v1".into());
        let busy = folder.part("confirmed-limits.v1".into());
        let other = folder.part("confirmed-limits.v2".into());
        for file in [&abandoned, &busy, &other] {
            fs::write(file, "test")?;
        }
        let locked = File::open(&busy)?;
        folder.clean_parts()?;
        assert!(!abandoned.exists());
        assert!(busy.exists() && other.exists() && folder.limits_path().exists());
        drop(locked);
        folder.clean_parts()?;
        assert!(!busy.exists());
        Ok(())
    }
    #[test]
    fn confirmation_covers_only_the_counted_captures() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let cap = Limits {
            items: 1,
            bytes: 1 << 20,
        };
        for n in 1..=3 {
            fs::write(folder.path(key(n), false), b"image")?;
        }
        let (total, approved) = folder.forecast(cap)?;
        assert_eq!(total.items, 3);
        assert_eq!(approved, [key(2), key(1)]);
        let pin = Mutex::new(None);
        folder.retain_approved(cap, &pin, None, Some(&[]))?;
        assert_eq!(folder.scan()?.len(), 3);
        fs::write(folder.path(key(4), false), b"new")?;
        folder.retain_approved(cap, &pin, None, Some(&approved))?;
        assert_eq!(folder.scan()?, [key(4), key(3)]);
        Ok(())
    }
    #[test]
    fn marks_count_toward_retention_and_follow_the_original() {
        let d = Temp::new();
        let f = Folder::open(&d.0).unwrap();
        let k = key(1);
        fs::write(f.path(k, false), b"original").unwrap();
        f.write_edits(k, b"changes", Some(b"preview")).unwrap();
        let limit = Limits {
            items: 100,
            bytes: 21,
        };
        f.retain(limit, &Mutex::new(Some(k))).unwrap();
        assert_eq!(f.read_marks(k).unwrap().unwrap(), b"changes");
        f.retain(limit, &Mutex::new(None)).unwrap();
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 0);
        assert!(f.write_edits(k, b"orphan", None).is_err());
        let orphan = f.marks_path(k);
        let temp = f.part(k.marks());
        let other = d.0.join("other.png.marks");
        for path in [&orphan, &temp, &other] {
            fs::write(path, b"test").unwrap();
        }
        f.clean_parts().unwrap();
        assert!(!orphan.exists() && !temp.exists() && other.exists());
    }
    #[test]
    fn clock_rollback_and_newer_files_cannot_evict_just_saved_capture() {
        let d = Temp::new();
        let folder = Folder::open(&d.0).unwrap();
        folder.commit(key(100), false, &[1]).unwrap();
        let saved = folder.next_key(key(1)).unwrap();
        assert_eq!(saved, key(101));
        folder.commit(saved, false, &[2]).unwrap();
        folder.commit(key(102), false, &[3]).unwrap();
        folder
            .retain_except(
                Limits { items: 1, bytes: 1 },
                &Mutex::new(None),
                Some(saved),
            )
            .unwrap();
        assert_eq!(folder.scan().unwrap(), [key(102), saved]);
    }

    #[test]
    fn failed_commit_rolls_back_thumbnail_and_parts() {
        let d = Temp::new();
        let f = Folder::open(&d.0).unwrap();
        // Occupy all 64 retry ticks so save exhausts retries and must roll back every thumbnail and part.
        for t in 1..=64 {
            f.commit(key(t), false, b"old").unwrap();
        }
        let image = Bgra8Image::new_zeroed(80, 60).unwrap();
        assert!(
            f.save(key(1), &image, &Codec::new().unwrap(), u64::MAX)
                .is_err()
        );
        assert_eq!(f.read(key(1), false).unwrap(), b"old");
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 64);
    }
    #[test]
    fn startup_removes_only_unpaired_closed_thumbnails() {
        let d = Temp::new();
        let f = Folder::open(&d.0).unwrap();
        f.commit(key(1), true, &[1]).unwrap();
        f.commit(key(1), false, &[1]).unwrap();
        let busy = f.commit(key(2), true, &[1]).unwrap();
        f.commit(key(3), true, &[1]).unwrap();
        f.clean_parts().unwrap();
        assert!(f.path(key(1), true).exists() && f.path(key(2), true).exists());
        assert!(!f.path(key(3), true).exists());
        drop(busy);
    }
    #[test]
    fn cleanup_only_removes_closed_canonical_parts() {
        let d = Temp::new();
        let f = Folder::open(&d.0).unwrap();
        let path = |tail: &str| d.0.join(format!("{}.{}", key(1).name(true), tail));
        for tail in [
            "23.1.part",
            "23.02.part",
            "23.3.part",
            "23.4.part",
            "0.1.part",
            "part",
        ] {
            fs::write(path(tail), [1]).unwrap();
        }
        fs::create_dir(path("23.5.part")).unwrap();
        let mut perms = fs::metadata(path("23.4.part")).unwrap().permissions();
        let original = perms.clone();
        perms.set_readonly(true);
        fs::set_permissions(path("23.4.part"), perms).unwrap();
        let lock = File::open(path("23.3.part")).unwrap();
        f.clean_parts().unwrap();
        assert!(!path("23.1.part").exists());
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 6);
        drop(lock);
        fs::set_permissions(path("23.4.part"), original).unwrap();
        f.clean_parts().unwrap();
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 4);
    }
    #[test]
    fn names_are_exact_and_canonical() {
        for thumb in [true, false] {
            let name = key(1).name(thumb);
            assert_eq!(Key::parse(&name), Some((key(1), thumb)));
            for bad in [
                name.replace("80x", "080x"),
                name.replace("80x", "0x"),
                name.to_uppercase(),
                format!("{name}.part"),
                format!("../{name}"),
                name.replace("133", "13"),
            ] {
                assert!(Key::parse(&bad).is_none())
            }
        }
    }
    #[test]
    fn pinned_file_needs_no_delete_access() {
        let d = Temp::new();
        let folder = Folder::open(&d.0).unwrap();
        folder.commit(key(1), false, b"pin").unwrap();
        let _reader = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(folder.path(key(1), false))
            .unwrap();
        let pin = Mutex::new(Some(key(1)));
        let limit = Limits { items: 0, bytes: 0 };
        folder.retain(limit, &pin).unwrap();
        *pin.lock().unwrap() = None;
        assert!(folder.retain(limit, &pin).is_err());
        assert_eq!(folder.scan().unwrap(), [key(1)]);
    }
    #[test]
    fn retention_protects_selected_item_and_ignores_unrelated_entries() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        for i in 1..=5 {
            for thumb in [true, false] {
                folder.commit(key(i), thumb, &[2; 20]).unwrap();
            }
        }
        let unrelated = dir.0.join("keep.png");
        fs::write(&unrelated, [5]).unwrap();
        fs::create_dir(folder.path(key(6), false)).unwrap();
        fs::write(folder.path(key(6), false).join(key(7).name(false)), [4]).unwrap();
        let protected = folder.path(key(1), false);
        let mut perms = protected.metadata().unwrap().permissions();
        let original = perms.clone();
        perms.set_readonly(true);
        fs::set_permissions(&protected, perms).unwrap();
        let pin = Mutex::new(Some(key(2)));
        assert!(
            folder
                .retain(
                    Limits {
                        items: 2,
                        bytes: u64::MAX
                    },
                    &pin
                )
                .is_err()
        );
        assert_eq!(folder.scan().unwrap(), [key(5), key(4), key(2), key(1)]);
        fs::set_permissions(protected, original).unwrap();
        *pin.lock().unwrap() = None;
        folder
            .retain(
                Limits {
                    items: 100,
                    bytes: 40,
                },
                &pin,
            )
            .unwrap();
        assert_eq!(folder.scan().unwrap(), [key(5)]);
        assert!(unrelated.exists() && folder.path(key(6), false).join(key(7).name(false)).exists());
        assert!(!folder.path(key(3), true).exists());
    }
    #[test]
    fn reject_reparse_attributes_and_never_follow_links() {
        for attr in [FILE_ATTRIBUTE_DIRECTORY.0, FILE_ATTRIBUTE_ARCHIVE.0, 0] {
            assert!(!safe_attributes(attr | FILE_ATTRIBUTE_REPARSE_POINT.0))
        }
        let dir = Temp::new();
        let f = Folder::open(&dir.0).unwrap();
        let target = dir.0.join("untouched");
        fs::write(&target, [1]).unwrap();
        match std::os::windows::fs::symlink_file(&target, f.path(key(1), false)) {
            Ok(()) => {
                assert!(f.scan().unwrap().is_empty());
                assert!(f.read(key(1), false).is_err());
                assert!(f.deletable(key(1), false).is_err());
                f.retain(Limits { items: 0, bytes: 0 }, &Mutex::new(None))
                    .unwrap();
                assert!(target.exists() && f.path(key(1), false).is_symlink());
            }
            Err(e) if e.raw_os_error() == Some(1314) => {
                eprintln!("symlink privilege unavailable, tested reparse attributes")
            }
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn partial_and_thumbnail_only_writes_stay_invisible() {
        let d = Temp::new();
        let f = Folder::open(&d.0).unwrap();
        f.commit(key(1), true, &[1]).unwrap();
        fs::write(d.0.join(format!("{}.part", key(1).name(false))), [2]).unwrap();
        assert!(f.scan().unwrap().is_empty());
        assert!(f.commit(key(1), true, &[3]).is_err());
    }

    #[test]
    fn deleted_history_folder_is_recreated_on_scan_and_save() -> Result<()> {
        let root = Temp::new();
        let nested = root.0.join("nested").join("history");
        let codec = Codec::new()?;
        let img = Bgra8Image::new_zeroed(16, 16)?;

        // Missing folder is created on open and accepts saves.
        let folder = Folder::open(&nested)?;
        folder.save(key(1), &img, &codec, u64::MAX)?;
        assert_eq!(folder.scan()?.len(), 1);
        drop(folder);

        // Delete the entire history folder (and its parent) while idle, then reopen, scan, and save.
        fs::remove_dir_all(root.0.join("nested"))?;
        assert!(!nested.exists());
        let reopened = Folder::open(&nested)?;
        assert!(nested.is_dir());
        assert!(reopened.scan()?.is_empty());
        reopened.save(key(2), &img, &codec, u64::MAX)?;
        assert_eq!(reopened.scan()?.len(), 1);
        Ok(())
    }

    #[test]
    fn save_and_save_scroll_advance_tick_on_existing_file_collision() -> Result<()> {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0)?;
        let codec = Codec::new()?;
        let img = Bgra8Image::new_zeroed(16, 16)?;
        let colliding = Key {
            ticks: 134_116_992_000_000_000,
            width: 16,
            height: 16,
        };
        // Simulate screenz-cli committing the same tick and size right before Screenz saves.
        let cli_bytes = b"cli-existing-png";
        fs::write(folder.path(colliding, false), cli_bytes)?;

        let saved_region = folder.save(colliding, &img, &codec, u64::MAX)?;
        assert_eq!(saved_region.ticks, colliding.ticks + 1);
        assert_eq!(fs::read(folder.path(colliding, false))?, cli_bytes);
        assert!(folder.path(saved_region, false).is_file());
        assert!(folder.path(saved_region, true).is_file());

        // Also test save_scroll colliding with an existing file at the exact proposed tick.
        let scroll_collide = Key {
            ticks: saved_region.ticks + 10,
            width: 16,
            height: 16,
        };
        fs::write(folder.path(scroll_collide, false), cli_bytes)?;
        let rows = screenz_stitch::Stitcher::new(&img).unwrap().into_rows();
        let saved_scroll = folder.save_scroll(scroll_collide, rows, &codec, u64::MAX)?;
        assert_eq!(saved_scroll.ticks, scroll_collide.ticks + 1);
        assert_eq!(fs::read(folder.path(scroll_collide, false))?, cli_bytes);
        assert!(folder.path(saved_scroll, false).is_file());
        assert!(folder.path(saved_scroll, true).is_file());
        Ok(())
    }

    #[test]
    fn ocr_sidecar_atomic_read_write_bounds_and_all_delete_paths() -> Result<()> {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0)?;
        let codec = Codec::new()?;
        let img = Bgra8Image::new_zeroed(32, 32)?;

        let k1 = folder.save(key(10), &img, &codec, u64::MAX)?;
        let k2 = folder.save(key(20), &img, &codec, u64::MAX)?;
        let k3 = folder.save(key(30), &img, &codec, u64::MAX)?;

        // Write & read round-trip + atomic replace.
        let payload1 = b"SZO\x01payload-one";
        let payload2 = b"SZO\x01payload-two";
        folder.write_ocr(k1, payload1)?;
        folder.write_ocr(k2, payload1)?;
        folder.write_ocr(k3, payload1)?;
        assert_eq!(folder.read_ocr(k1)?.as_deref(), Some(payload1.as_slice()));
        folder.write_ocr(k1, payload2)?;
        assert_eq!(folder.read_ocr(k1)?.as_deref(), Some(payload2.as_slice()));

        // Missing original is rejected.
        assert!(folder.write_ocr(key(99), payload1).is_err());

        // Oversized `.ocr` is rejected on both write and read.
        let oversized = vec![0u8; screenz_core::ocr::MAX_OCR_FILE_BYTES + 1];
        assert!(folder.write_ocr(k1, &oversized).is_err());
        fs::write(folder.ocr_path(k2), &oversized)?;
        assert!(folder.read_ocr(k2).is_err());
        // Restore normal k2 ocr.
        folder.write_ocr(k2, payload1)?;

        // Orphan `.ocr`, `.ocr.*.part`, and `ocr-version.v1.*.part` are cleaned by clean_parts.
        let orphan_key = key(77);
        let orphan_ocr = folder.ocr_path(orphan_key);
        let orphan_part = dir.0.join(format!("{}.1234.0.part", orphan_key.ocr()));
        let ver_part = dir.0.join(format!("{OCR_VERSION_FILE}.1234.0.part"));
        fs::write(&orphan_ocr, payload1)?;
        fs::write(&orphan_part, payload1)?;
        fs::write(&ver_part, b"0.16.0")?;
        folder.clean_parts()?;
        assert!(!orphan_ocr.exists(), "orphan .ocr must be removed");
        assert!(!orphan_part.exists(), "orphan .ocr .part must be removed");
        assert!(!ver_part.exists(), "ocr-version .part must be removed");
        assert!(folder.ocr_path(k1).is_file(), "live .ocr must survive");

        // Retention by item limit deletes oldest capture AND its .ocr.
        let pinned = Mutex::new(None);
        let limit_2 = Limits {
            items: 2,
            bytes: u64::MAX,
        };
        let (_, victims) = folder.forecast(limit_2)?;
        assert_eq!(victims, vec![k1]);
        folder.retain(limit_2, &pinned)?;
        assert!(!folder.path(k1, false).exists());
        assert!(
            !folder.ocr_path(k1).exists(),
            "retention by item count must delete .ocr"
        );
        assert!(folder.ocr_path(k2).is_file());
        assert!(folder.ocr_path(k3).is_file());

        // Retention by byte limit counts .ocr size and deletes oldest capture AND its .ocr.
        let k2_total = fs::metadata(folder.path(k2, false))?.len()
            + fs::metadata(folder.path(k2, true))?.len()
            + fs::metadata(folder.ocr_path(k2))?.len();
        let k3_total = fs::metadata(folder.path(k3, false))?.len()
            + fs::metadata(folder.path(k3, true))?.len()
            + fs::metadata(folder.ocr_path(k3))?.len();
        let limit_bytes = Limits {
            items: 100,
            bytes: k3_total + k2_total.saturating_sub(1),
        };
        folder.retain(limit_bytes, &pinned)?;
        assert!(!folder.path(k2, false).exists());
        assert!(
            !folder.ocr_path(k2).exists(),
            "retention by byte limit must delete .ocr"
        );
        assert!(folder.ocr_path(k3).is_file());

        // delete_all_ocr removes all .ocr, .ocr.busy, and ocr-version.v1 while keeping .png.
        folder.write_ocr_version("0.16.0")?;
        assert!(folder.ocr_version_path().is_file());
        folder.delete_all_ocr()?;
        assert!(folder.path(k3, false).is_file());
        assert!(!folder.ocr_path(k3).exists());
        assert!(!folder.ocr_version_path().exists());

        // purge_on_uninstall deletes remaining captures AND .ocr / .ocr.busy / ocr-version.v1.
        folder.write_ocr(k3, payload1)?;
        folder.write_ocr_busy(k3, 1)?;
        folder.write_ocr_version("0.16.0")?;
        assert!(folder.ocr_path(k3).is_file());
        assert!(folder.ocr_busy_path(k3).is_file());
        assert!(folder.ocr_version_path().is_file());
        folder.purge_on_uninstall(&pinned)?;
        assert!(!folder.path(k3, false).exists());
        assert!(!folder.ocr_path(k3).exists());
        assert!(!folder.ocr_busy_path(k3).exists());
        assert!(!folder.ocr_version_path().exists());
        Ok(())
    }

    #[test]
    fn delete_during_write_ocr_leaves_no_orphan_sidecar() -> Result<()> {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0)?;
        let codec = Codec::new()?;
        let img = Bgra8Image::new_zeroed(32, 32)?;
        let k = folder.save(key(55), &img, &codec, u64::MAX)?;

        // Delete original PNG right after atomic rename of `.ocr` and before the post-rename
        // check inside `write_ocr` using a test hook.
        let png_path = folder.path(k, false);
        let ocr_path = folder.ocr_path(k);
        let hook_saw_ocr = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let saw_clone = hook_saw_ocr.clone();
        set_after_ocr_rename_hook(move || {
            if ocr_path.is_file() {
                saw_clone.store(true, Ordering::Release);
            }
            fs::remove_file(&png_path).unwrap();
        });
        folder.write_ocr(k, b"SZO\x01raced-after-rename")?;
        assert!(
            hook_saw_ocr.load(Ordering::Acquire),
            "hook must observe renamed .ocr before post-rename check"
        );
        assert!(
            !folder.path(k, false).exists(),
            "original PNG must be deleted by hook"
        );
        assert!(
            !folder.ocr_path(k).exists(),
            "post-rename check must remove newly renamed .ocr"
        );

        // Retention also cleans up any .ocr / .ocr.busy sidecars alongside the PNG.
        let k2 = folder.save(key(56), &img, &codec, u64::MAX)?;
        folder.write_ocr(k2, b"SZO\x01live")?;
        folder.write_ocr_busy(k2, 1)?;
        let pinned = Mutex::new(None);
        folder.retain(Limits { items: 0, bytes: 0 }, &pinned)?;
        assert!(!folder.path(k2, false).exists());
        assert!(!folder.ocr_path(k2).exists());
        assert!(!folder.ocr_busy_path(k2).exists());
        Ok(())
    }

    #[test]
    fn retention_ignores_vanished_busy_marker() -> Result<()> {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0)?;
        let codec = Codec::new()?;
        let img = Bgra8Image::new_zeroed(32, 32)?;
        let k = folder.save(key(57), &img, &codec, u64::MAX)?;
        folder.write_ocr(k, b"SZO\x01live")?;
        folder.write_ocr_busy(k, 1)?;
        assert!(folder.ocr_busy_path(k).is_file());

        // Remove `.ocr.busy` AFTER `index()` saw it and BEFORE retention deletes the capture.
        let busy_path = folder.ocr_busy_path(k);
        set_after_retain_index_hook(move || {
            fs::remove_file(&busy_path).unwrap();
        });
        let pinned = Mutex::new(None);
        folder.retain(Limits { items: 0, bytes: 0 }, &pinned)?;
        assert!(!folder.path(k, false).exists());
        assert!(!folder.ocr_path(k).exists());
        assert!(!folder.ocr_busy_path(k).exists());
        Ok(())
    }
}

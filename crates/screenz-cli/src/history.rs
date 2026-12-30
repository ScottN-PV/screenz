use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, FILETIME, HANDLE, SYSTEMTIME},
        Storage::FileSystem::*,
        System::{
            SystemInformation::GetSystemTimeAsFileTime,
            Time::{FileTimeToSystemTime, SystemTimeToFileTime},
        },
    },
    core::HSTRING,
};

#[cfg(feature = "setup-test")]
pub const IDENTITY_NAME: &str = "Screenz Test";
#[cfg(not(feature = "setup-test"))]
pub const IDENTITY_NAME: &str = "Screenz";

const MAX_HEIGHT: u32 = 60_000;
const MAX_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct HistoryKey {
    pub ticks: u64,
    pub width: u32,
    pub height: u32,
}

impl HistoryKey {
    pub fn file_name(self) -> String {
        format!(
            "screenz-{:018}-{}x{}.png",
            self.ticks, self.width, self.height
        )
    }

    pub fn parse(name: &str) -> Option<Self> {
        let raw = name.strip_prefix("screenz-")?.strip_suffix(".png")?;
        if raw.ends_with(".thumb") {
            return None;
        }
        let (stamp, size) = raw.split_once('-')?;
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
            && key.height <= MAX_HEIGHT
            && (key.height <= 16384
                || u64::from(key.width) * u64::from(key.height) * 4 <= MAX_BYTES)
            && name == key.file_name())
        .then_some(key)
    }

    pub fn to_core_key(self) -> screenz_core::history_edits::CaptureKey {
        screenz_core::history_edits::CaptureKey {
            ticks: self.ticks,
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntry {
    pub key: HistoryKey,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedHistoryCapture {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub edited: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedHistoryCaptureBytes {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub edited: bool,
    pub png_bytes: Option<Vec<u8>>,
}

pub fn edits_not_ready_text() -> String {
    format!(
        "{}: {}",
        screenz_core::history_edits::EDITS_NOT_READY_CODE,
        screenz_core::history_edits::EDITS_NOT_READY_MESSAGE
    )
}

pub fn edits_refusal_text(reason: screenz_core::history_edits::RefuseReason) -> String {
    format!("{}: {}", reason.code(), reason.message())
}

pub fn resolve_history_capture(
    dir: &Path,
    key: screenz_core::history_edits::CaptureKey,
) -> Result<ResolvedHistoryCapture, screenz_core::history_edits::RefuseReason> {
    let mut reader = screenz_core::history_edits::FsHistoryReader;
    match screenz_core::history_edits::decide_capture(
        &mut reader,
        dir,
        key,
        screenz_core::history_edits::MAX_FLAT_PNG_BYTES,
    ) {
        screenz_core::history_edits::CaptureDecision::Original => Ok(ResolvedHistoryCapture {
            path: dir.join(key.original_name()),
            width: key.width,
            height: key.height,
            edited: false,
        }),
        screenz_core::history_edits::CaptureDecision::Flat {
            path,
            width,
            height,
            ..
        } => Ok(ResolvedHistoryCapture {
            path,
            width,
            height,
            edited: true,
        }),
        screenz_core::history_edits::CaptureDecision::Refuse(reason) => Err(reason),
    }
}

pub fn resolve_history_capture_with_bytes(
    dir: &Path,
    key: screenz_core::history_edits::CaptureKey,
    max_flat_bytes: u64,
) -> Result<ResolvedHistoryCaptureBytes, screenz_core::history_edits::RefuseReason> {
    let mut reader = screenz_core::history_edits::FsHistoryReader;
    match screenz_core::history_edits::decide_capture_with_bytes(
        &mut reader,
        dir,
        key,
        max_flat_bytes,
    ) {
        screenz_core::history_edits::CaptureBytesDecision::Original { path, png_bytes } => {
            Ok(ResolvedHistoryCaptureBytes {
                path,
                width: key.width,
                height: key.height,
                edited: false,
                png_bytes: Some(png_bytes),
            })
        }
        screenz_core::history_edits::CaptureBytesDecision::Flat {
            path,
            width,
            height,
            png_bytes,
            ..
        } => Ok(ResolvedHistoryCaptureBytes {
            path,
            width,
            height,
            edited: true,
            png_bytes: Some(png_bytes),
        }),
        screenz_core::history_edits::CaptureBytesDecision::Refuse(reason) => Err(reason),
    }
}

pub fn utc_now() -> u64 {
    let t = unsafe { GetSystemTimeAsFileTime() };
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

pub fn format_utc(ticks: u64) -> String {
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut st = SYSTEMTIME::default();
    if unsafe { FileTimeToSystemTime(&ft, &mut st) }.is_ok() {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        )
    } else {
        "1970-01-01T00:00:00Z".into()
    }
}

pub fn parse_utc(iso: &str) -> Option<u64> {
    let b = iso.as_bytes();
    if b.len() != 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'Z'
    {
        return None;
    }
    let st = SYSTEMTIME {
        wYear: iso[0..4].parse().ok()?,
        wMonth: iso[5..7].parse().ok()?,
        wDay: iso[8..10].parse().ok()?,
        wHour: iso[11..13].parse().ok()?,
        wMinute: iso[14..16].parse().ok()?,
        wSecond: iso[17..19].parse().ok()?,
        ..Default::default()
    };
    let mut ft = FILETIME::default();
    unsafe { SystemTimeToFileTime(&st, &mut ft) }.ok()?;
    Some((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime))
}

pub fn history_dir() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA environment variable is missing.".to_string())?;
    Ok(PathBuf::from(local).join(IDENTITY_NAME).join("history"))
}

pub fn is_plain(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}

pub fn is_regular(meta: &fs::Metadata) -> bool {
    meta.is_file() && is_plain(meta)
}

#[derive(Debug)]
pub enum BoundedReadError {
    Io(io::Error),
    NotRegular,
    TooLarge { len: u64 },
}

impl std::fmt::Display for BoundedReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::NotRegular => write!(f, "file is not a regular file or is a reparse point"),
            Self::TooLarge { len } => write!(f, "file size ({len} bytes) exceeds maximum allowed"),
        }
    }
}

fn read_handle_bounded(
    file: File,
    initial_len: u64,
    max_bytes: u64,
) -> Result<Vec<u8>, BoundedReadError> {
    use std::io::Read;
    if initial_len > max_bytes {
        return Err(BoundedReadError::TooLarge { len: initial_len });
    }
    let cap = usize::try_from(initial_len.min(max_bytes)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(BoundedReadError::Io)?;
    if (bytes.len() as u64) > max_bytes {
        return Err(BoundedReadError::TooLarge {
            len: bytes.len() as u64,
        });
    }
    Ok(bytes)
}

pub fn read_open_file_ref_bounded(
    file: &mut File,
    initial_len: u64,
    max_bytes: u64,
) -> Result<Vec<u8>, BoundedReadError> {
    use std::io::Read;
    if initial_len > max_bytes {
        return Err(BoundedReadError::TooLarge { len: initial_len });
    }
    let cap = usize::try_from(initial_len.min(max_bytes)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    Read::by_ref(file)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(BoundedReadError::Io)?;
    if (bytes.len() as u64) > max_bytes {
        return Err(BoundedReadError::TooLarge {
            len: bytes.len() as u64,
        });
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub index_high: u32,
    pub index_low: u32,
    pub link_count: u32,
}

impl FileIdentity {
    pub fn same_file(self, other: Self) -> bool {
        self.volume_serial == other.volume_serial
            && self.index_high == other.index_high
            && self.index_low == other.index_low
    }
}

/// Queries the NTFS/Win32 volume serial, file index, and link count of an already-open handle.
pub fn file_identity(file: &File) -> io::Result<FileIdentity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)
            .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xffff))?;
    }
    Ok(FileIdentity {
        volume_serial: info.dwVolumeSerialNumber,
        index_high: info.nFileIndexHigh,
        index_low: info.nFileIndexLow,
        link_count: info.nNumberOfLinks,
    })
}

/// Opens `path` without following reparse points and returns its file identity.
pub fn open_path_identity(path: &Path) -> io::Result<FileIdentity> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .open(path)?;
    let meta = file.metadata()?;
    if !is_regular(&meta) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    file_identity(&file)
}

/// Returns `true` if `raw` contains an NTFS alternate data stream colon (`:`) after any
/// optional extended prefix (`\\?\` / `\\.\`) and optional drive letter (`X:`).
pub fn has_stream_suffix(raw: &str) -> bool {
    let rest = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .or_else(|| raw.strip_prefix(r"\\.\"))
        .unwrap_or(raw);
    let b = rest.as_bytes();
    let after_drive = if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        &rest[2..]
    } else {
        rest
    };
    after_drive.contains(':')
}

/// Queries the normalized final DOS path of an already-open file or directory handle via
/// `GetFinalPathNameByHandleW`.
pub fn final_path_for_file(file: &File) -> io::Result<PathBuf> {
    let handle = HANDLE(file.as_raw_handle());
    let mut cap = 260usize;
    loop {
        let mut buf = vec![0u16; cap];
        let needed = unsafe {
            GetFinalPathNameByHandleW(
                handle,
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | VOLUME_NAME_DOS.0),
            )
        } as usize;
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        if needed < cap {
            return Ok(PathBuf::from(OsString::from_wide(&buf[..needed])));
        }
        cap = needed + 1;
    }
}

/// Opens `dir` with `FILE_FLAG_BACKUP_SEMANTICS` and returns its normalized final path.
pub fn final_path_for_dir(dir: &Path) -> io::Result<PathBuf> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(dir)?;
    final_path_for_file(&file)
}

fn normalize_win_compare_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped.trim_end_matches(['\\', '/']).to_lowercase()
}

/// Strips a leading `\\?\` prefix for display/path comparison when the path is a standard drive path.
pub fn strip_extended_prefix(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && !rest.starts_with("UNC\\")
    {
        return PathBuf::from(rest);
    }
    p.to_path_buf()
}

/// Case-insensitive Windows path equality ignoring `\\?\` prefix and trailing separators.
pub fn same_win_path_ignore_case(a: &Path, b: &Path) -> bool {
    normalize_win_compare_path(a) == normalize_win_compare_path(b)
}

/// Returns `true` if `file_path` is located directly inside or underneath `dir_path` (case-insensitive).
pub fn is_inside_win_dir_ignore_case(file_path: &Path, dir_path: &Path) -> bool {
    let dir_norm = normalize_win_compare_path(dir_path);
    if dir_norm.is_empty() {
        return false;
    }
    let file_norm = normalize_win_compare_path(file_path);
    file_norm == dir_norm
        || (file_norm.len() > dir_norm.len()
            && file_norm.starts_with(&dir_norm)
            && file_norm.as_bytes()[dir_norm.len()] == b'\\')
}

/// Strict reader for Agent Store items, History items, sidecars, `config.txt`, and every MCP
/// input. Opens `path` with `FILE_FLAG_OPEN_REPARSE_POINT` (sharing read, write, and delete so
/// concurrent atomic saves or deletes do not fail), verifies on the open handle that it is a
/// regular non-reparse file, and reads at most `max_bytes` using `Read::take(max_bytes + 1)`.
pub fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, BoundedReadError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .open(path)
        .map_err(BoundedReadError::Io)?;
    let meta = file.metadata().map_err(BoundedReadError::Io)?;
    if !is_regular(&meta) {
        return Err(BoundedReadError::NotRegular);
    }
    read_handle_bounded(file, meta.len(), max_bytes)
}

/// Normal bounded reader for non-MCP CLI user-typed file paths. Follows symlinks, directory
/// junctions, and OneDrive placeholders with standard read/write/delete sharing (matching 0.15.5
/// `fs::read`) while enforcing the `max_bytes` limit via `Read::take(max_bytes + 1)`.
pub fn read_user_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, BoundedReadError> {
    let file = File::open(path).map_err(BoundedReadError::Io)?;
    let meta = file.metadata().map_err(BoundedReadError::Io)?;
    if !meta.is_file() {
        return Err(BoundedReadError::NotRegular);
    }
    read_handle_bounded(file, meta.len(), max_bytes)
}

/// Opens `path` with `FILE_FLAG_OPEN_REPARSE_POINT` (attribute-only access), verifying on the
/// open handle that it is a regular non-reparse file and returning its byte length.
pub fn verify_regular_file_handle(path: &Path) -> Result<u64, BoundedReadError> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(BoundedReadError::Io)?;
    let meta = file.metadata().map_err(BoundedReadError::Io)?;
    if !is_regular(&meta) {
        return Err(BoundedReadError::NotRegular);
    }
    Ok(meta.len())
}

pub fn ensure_safe_dir(path: &Path) -> Result<Vec<File>, String> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("History folder path is invalid.".into());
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
                    return Err(format!("Cannot create folder '{}': {e}", dir.display()));
                }
                open().map_err(|e| format!("Cannot open folder '{}': {e}", dir.display()))?
            }
            Err(e) => return Err(format!("Cannot open folder '{}': {e}", dir.display())),
            Ok(f) => f,
        };
        let meta = file
            .metadata()
            .map_err(|e| format!("Cannot read metadata for '{}': {e}", dir.display()))?;
        if !meta.is_dir() || !is_plain(&meta) {
            return Err(format!(
                "Folder '{}' is a reparse point or not a directory.",
                dir.display()
            ));
        }
        parents.push(file);
    }
    Ok(parents)
}

/// Scans `dir` reading file names and metadata only, returning valid History entries newest first.
pub fn scan_history(dir: &Path) -> Result<Vec<HistoryEntry>, String> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "Cannot access History folder '{}': {e}",
                dir.display()
            ));
        }
        Ok(meta) => {
            if !meta.is_dir() || !is_plain(&meta) {
                return Err(format!(
                    "History folder '{}' is a reparse point or not a directory.",
                    dir.display()
                ));
            }
        }
    }
    let mut entries = Vec::new();
    let iter = fs::read_dir(dir)
        .map_err(|e| format!("Cannot read History folder '{}': {e}", dir.display()))?;
    for item in iter {
        let item = item.map_err(|e| format!("Cannot read History entry: {e}"))?;
        let name = item.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(key) = HistoryKey::parse(name_str) else {
            continue;
        };
        let Ok(meta) = item.metadata() else {
            continue;
        };
        if is_regular(&meta) {
            entries.push(HistoryEntry {
                key,
                path: dir.join(name_str),
            });
        }
    }
    entries.sort_unstable_by_key(|a| std::cmp::Reverse(a.key));
    Ok(entries)
}

pub fn is_already_exists_os_error(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(x) if x == ERROR_ALREADY_EXISTS.0 as i32 || x == ERROR_FILE_EXISTS.0 as i32
    )
}

pub fn atomic_write_file(temp: &Path, dest: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .access_mode(FILE_GENERIC_WRITE.0 | DELETE.0)
        .create_new(true)
        .share_mode(FILE_SHARE_DELETE.0)
        .open(temp)?;
    let write_res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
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
            )
            .map_err(|e| io::Error::from_raw_os_error(e.code().0 & 0xffff))?;
        }
        Ok(())
    })();
    if write_res.is_err() {
        drop(file);
        let _ = fs::remove_file(temp);
    }
    write_res
}

pub fn next_part_path(dir: &Path, base: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    dir.join(format!(
        "{}.{}.{}.part",
        base,
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

fn next_short_temp_path(dir: &Path) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    dir.join(format!(
        ".sz-{:x}-{:x}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Resolves any Windows path (including relative and drive-relative paths like `C:rel.png`) to
/// a full absolute path using `GetFullPathNameW`.
pub fn resolve_full_path(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("Output path cannot be empty.".into());
    }
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    if wide.iter().take(wide.len() - 1).any(|&u| u == 0) {
        return Err("Output path contains a NUL character.".into());
    }
    let mut cap = 260usize;
    loop {
        let mut buf = vec![0u16; cap];
        let needed =
            unsafe { GetFullPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut buf), None) }
                as usize;
        if needed == 0 {
            return Err(format!(
                "Cannot resolve output path '{}': {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        if needed < cap {
            return Ok(PathBuf::from(OsString::from_wide(&buf[..needed])));
        }
        cap = needed + 1;
    }
}

/// Validates `--out` before starting any capture.
/// Returns `(exit_code, message)` on error: exit code 2 for invalid output arguments
/// (existing directory, non-`.png` extension, missing file name) and exit code 1 for
/// inaccessible parent directory or overly long paths/names.
pub fn validate_out_path(dest: &Path) -> Result<PathBuf, (u8, String)> {
    let raw_wide: Vec<u16> = dest.as_os_str().encode_wide().collect();
    if raw_wide.is_empty() {
        return Err((2, "--out path cannot be empty.".into()));
    }
    let trailing_sep =
        matches!(raw_wide.last().copied(), Some(b) if b == b'\\' as u16 || b == b'/' as u16);
    let abs = resolve_full_path(dest).map_err(|e| (1, e))?;

    if let Ok(meta) = fs::metadata(&abs)
        && meta.is_dir()
    {
        return Err((
            2,
            format!(
                "Output path '{}' is a directory. Specify a .png file path.",
                abs.display()
            ),
        ));
    }
    if trailing_sep {
        return Err((
            2,
            format!(
                "Output path '{}' must be a .png file path, not a directory.",
                abs.display()
            ),
        ));
    }

    let file_name = abs.file_name().ok_or_else(|| {
        (
            2,
            format!(
                "Output path '{}' must end with a .png file name.",
                abs.display()
            ),
        )
    })?;
    let name_units: Vec<u16> = file_name.encode_wide().collect();
    if name_units.len() > 255 {
        return Err((
            1,
            format!(
                "Output file name in '{}' exceeds the 255-character filesystem limit.",
                abs.display()
            ),
        ));
    }
    let has_png_ext = abs
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("png"));
    let has_stem = abs.file_stem().is_some_and(|s| !s.is_empty());
    if !has_png_ext || !has_stem {
        return Err((
            2,
            format!("Output path '{}' must end with .png.", abs.display()),
        ));
    }

    let parent = abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| (2, "Output path must include a directory.".into()))?;
    // Use fs::metadata so junctions and directory symlinks are accepted as valid parent folders.
    let meta = fs::metadata(parent).map_err(|e| {
        (
            1,
            format!(
                "Output directory '{}' does not exist or cannot be accessed: {e}",
                parent.display()
            ),
        )
    })?;
    if !meta.is_dir() {
        return Err((
            1,
            format!("Output parent '{}' is not a directory.", parent.display()),
        ));
    }

    // Without extended-length prefix, Windows standard file APIs fail above 259 UTF-16 code units
    // unless system long paths are enabled. Check early with a probe if the path exceeds MAX_PATH.
    let abs_len = abs.as_os_str().encode_wide().count();
    let has_extended_prefix = abs.as_os_str().encode_wide().take(4).eq([
        b'\\' as u16,
        b'\\' as u16,
        b'?' as u16,
        b'\\' as u16,
    ]);
    if !has_extended_prefix && abs_len >= 260 {
        let probe = next_short_temp_path(parent);
        match OpenOptions::new().write(true).create_new(true).open(&probe) {
            Ok(f) => {
                drop(f);
                let _ = fs::remove_file(&probe);
                // Probe succeeded in parent, verify full target path length is also accepted.
                if let Err(e) = fs::symlink_metadata(&abs)
                    && e.kind() != io::ErrorKind::NotFound
                {
                    return Err((
                        1,
                        format!(
                            "Output path '{}' is too long or cannot be accessed: {e}",
                            abs.display()
                        ),
                    ));
                }
            }
            Err(e) => {
                return Err((
                    1,
                    format!(
                        "Output path '{}' is too long or its directory is not writable: {e}",
                        abs.display()
                    ),
                ));
            }
        }
    }

    Ok(abs)
}

/// Validates and creates (if needed) an output directory for multi-file commands (`crop`, `pages`).
/// Returns `(exit_code, message)` on error: exit code 2 if the path is an existing file or ends
/// with `.png`, and exit code 1 for filesystem errors.
pub fn validate_out_dir(dest: &Path) -> Result<PathBuf, (u8, String)> {
    if dest.as_os_str().is_empty() {
        return Err((2, "Output directory path cannot be empty.".into()));
    }
    let abs = resolve_full_path(dest).map_err(|e| (1, e))?;
    match fs::metadata(&abs) {
        Ok(meta) if meta.is_dir() => Ok(abs),
        Ok(_) => Err((
            2,
            format!(
                "Output path '{}' is a file. Specify a directory.",
                abs.display()
            ),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if abs
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
            {
                return Err((
                    2,
                    format!(
                        "Output path '{}' looks like a .png file. Specify a directory.",
                        abs.display()
                    ),
                ));
            }
            fs::create_dir_all(&abs).map_err(|err| {
                (
                    1,
                    format!("Cannot create output directory '{}': {err}", abs.display()),
                )
            })?;
            Ok(abs)
        }
        Err(e) => Err((
            1,
            format!("Cannot access output directory '{}': {e}", abs.display()),
        )),
    }
}

/// Writes `png` atomically into a History folder for tests using Screenz's exact file naming rules.
#[cfg(test)]
pub fn write_history_png(
    dir: &Path,
    width: u32,
    height: u32,
    png: &[u8],
) -> Result<(PathBuf, u64), String> {
    let _guard = ensure_safe_dir(dir)?;
    let mut ticks = utc_now();
    if let Ok(existing) = scan_history(dir)
        && let Some(newest) = existing.first()
    {
        ticks = ticks.max(newest.key.ticks.saturating_add(1));
    }
    for _ in 0..64 {
        let key = HistoryKey {
            ticks,
            width,
            height,
        };
        let name = key.file_name();
        if HistoryKey::parse(&name).is_none() {
            return Err("Capture dimensions or timestamp exceed History limits.".into());
        }
        let temp = next_part_path(dir, &name);
        let dest = dir.join(&name);
        match atomic_write_file(&temp, &dest, png, false) {
            Ok(()) => return Ok((dest, ticks)),
            Err(e) if is_already_exists_os_error(&e) => {
                ticks = ticks.saturating_add(1);
            }
            Err(e) => {
                return Err(format!(
                    "Cannot write capture to History folder '{}': {e}",
                    dir.display()
                ));
            }
        }
    }
    Err("Cannot allocate a unique filename in History folder.".into())
}

/// Writes `png` atomically to an already-validated absolute `--out` path using a short temporary
/// file name so valid long `.png` names do not overflow path limits. Replaces any existing `.png`.
pub fn write_explicit_png(abs: &Path, png: &[u8]) -> Result<PathBuf, String> {
    let parent = abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Output path must include a directory.".to_string())?;
    let temp = next_short_temp_path(parent);
    atomic_write_file(&temp, abs, png, true)
        .map_err(|e| format!("Cannot write output file '{}': {e}", abs.display()))?;
    Ok(abs.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let p = std::env::temp_dir().join(format!(
                "screenz-cli-test-{}-{}",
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

    #[test]
    fn history_write_and_scan_ignore_thumbs_and_sort_newest_first() {
        let tmp = TempDir::new();
        let dir = tmp.0.join("history");
        let (p1, t1) = write_history_png(&dir, 100, 50, b"png-1").unwrap();
        let (p2, t2) = write_history_png(&dir, 200, 80, b"png-2").unwrap();
        assert!(t2 > t1);
        assert!(p1.exists() && p2.exists());
        // Thumbnails and unrelated files must be ignored.
        let thumb = dir.join(format!("screenz-{t2:018}-200x80.thumb.png"));
        fs::write(&thumb, b"thumb").unwrap();
        fs::write(dir.join("notes.txt"), b"other").unwrap();

        let items = scan_history(&dir).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].path, p2);
        assert_eq!(items[1].path, p1);
        assert_eq!(items[0].key.width, 200);
        assert_eq!(items[0].key.height, 80);
    }

    #[test]
    fn utc_formatting_and_parsing_round_trip() {
        // 2026-01-01T00:00:00Z = 134116992000000000 (100ns ticks since 1601-01-01)
        let ticks = 134_116_992_000_000_000u64;
        let s = format_utc(ticks);
        assert_eq!(s, "2026-01-01T00:00:00Z");
        assert_eq!(parse_utc(&s), Some(ticks));
        assert_eq!(parse_utc("not-a-timestamp"), None);
    }

    #[test]
    fn validates_out_path_rules_and_short_temp_writes() {
        let tmp = TempDir::new();
        // Existing directory -> exit code 2.
        let dir_err = validate_out_path(&tmp.0).unwrap_err();
        assert_eq!(dir_err.0, 2);

        // Non-.png extension -> exit code 2.
        let ext_err = validate_out_path(&tmp.0.join("shot.jpg")).unwrap_err();
        assert_eq!(ext_err.0, 2);

        // Bare ".png" without stem -> exit code 2.
        let stem_err = validate_out_path(&tmp.0.join(".png")).unwrap_err();
        assert_eq!(stem_err.0, 2);

        // Uppercase .PNG accepted and replaces existing file.
        let out = tmp.0.join("SHOT.PNG");
        fs::write(&out, b"old").unwrap();
        let validated = validate_out_path(&out).unwrap();
        assert!(validated.is_absolute());
        let written = write_explicit_png(&validated, b"new-png").unwrap();
        assert_eq!(fs::read(&written).unwrap(), b"new-png");

        // Drive-relative path like "C:rel.png" resolves to a real absolute path (has backslash after drive).
        let drive = std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .chars()
            .next()
            .unwrap();
        let drive_rel = PathBuf::from(format!("{drive}:rel_test_shot.png"));
        let resolved = resolve_full_path(&drive_rel).unwrap();
        assert!(resolved.is_absolute());
        assert!(resolved.to_string_lossy().contains('\\'));

        // Long filename near limit succeeds with short temp file name (still < MAX_PATH).
        let parent_len = tmp.0.as_os_str().encode_wide().count();
        if parent_len < 160 {
            let stem_len = 240usize.saturating_sub(parent_len + 5);
            let long_name = format!("{}.png", "a".repeat(stem_len));
            let long_out = tmp.0.join(long_name);
            let valid_long = validate_out_path(&long_out).unwrap();
            write_explicit_png(&valid_long, b"long-ok").unwrap();
            assert_eq!(fs::read(&valid_long).unwrap(), b"long-ok");
        }

        // Over-255-char filename fails early before capture with clear error.
        let too_long_name = format!("{}.png", "b".repeat(260));
        let too_long_err = validate_out_path(&tmp.0.join(too_long_name)).unwrap_err();
        assert_eq!(too_long_err.0, 1);

        // Junction parent directory is accepted via fs::metadata.
        let real_sub = tmp.0.join("real_sub");
        let junc_sub = tmp.0.join("junc_sub");
        fs::create_dir(&real_sub).unwrap();
        let mk = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc_sub.to_string_lossy(),
                &real_sub.to_string_lossy(),
            ])
            .output();
        if mk.is_ok_and(|o| o.status.success()) {
            let via_junc = junc_sub.join("via.png");
            let valid_junc = validate_out_path(&via_junc).unwrap();
            write_explicit_png(&valid_junc, b"junc-ok").unwrap();
            assert_eq!(fs::read(real_sub.join("via.png")).unwrap(), b"junc-ok");
            let _ = fs::remove_dir(&junc_sub);
        }
    }

    #[test]
    fn read_regular_file_bounded_enforces_size_limit_and_rejects_directories_and_junctions() {
        let tmp = TempDir::new();
        let file = tmp.0.join("sample.bin");
        fs::write(&file, b"0123456789").unwrap();

        // Exact limit succeeds.
        assert_eq!(read_regular_file_bounded(&file, 10).unwrap(), b"0123456789");
        // 1 byte over fails with TooLarge.
        assert!(matches!(
            read_regular_file_bounded(&file, 9),
            Err(BoundedReadError::TooLarge { len: 10 })
        ));
        // Directory fails.
        assert!(read_regular_file_bounded(&tmp.0, 1024).is_err());
        // Junction fails.
        let target = tmp.0.join("target");
        let junc = tmp.0.join("junc");
        fs::create_dir(&target).unwrap();
        let out = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .output()
            .expect("run mklink /J");
        assert!(out.status.success(), "mklink /J failed: {out:?}");
        assert!(read_regular_file_bounded(&junc, 1024).is_err());
        let _ = fs::remove_dir(&junc);
    }

    #[test]
    fn read_regular_file_bounded_shares_write_and_delete_and_bounds_growing_files() {
        let tmp = TempDir::new();
        let file = tmp.0.join("config.txt");
        fs::write(&file, b"mcp_enabled=on\n").unwrap();

        // 1. Another handle holding write access with READ|WRITE sharing must not block strict read.
        let writer = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .open(&file)
            .unwrap();
        assert_eq!(
            read_regular_file_bounded(&file, 1024).unwrap(),
            b"mcp_enabled=on\n"
        );
        drop(writer);

        // 2. Another handle holding DELETE access (such as a concurrent rename/delete) must not
        //    block read_regular_file_bounded (proves FILE_SHARE_DELETE is set on the strict open).
        let deleter = OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .open(&file)
            .unwrap();
        assert_eq!(
            read_regular_file_bounded(&file, 1024).unwrap(),
            b"mcp_enabled=on\n"
        );
        drop(deleter);

        // 3. A file that grows past max_bytes after metadata() is still bounded to max_bytes + 1
        //    and rejected with TooLarge.
        let growing = tmp.0.join("growing.bin");
        fs::write(&growing, b"1234").unwrap();
        let reader = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
            .open(&growing)
            .unwrap();
        let initial_len = reader.metadata().unwrap().len();
        assert_eq!(initial_len, 4);
        {
            let mut appender = OpenOptions::new()
                .append(true)
                .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
                .open(&growing)
                .unwrap();
            appender.write_all(&[b'x'; 64]).unwrap();
            appender.flush().unwrap();
        }
        assert!(matches!(
            read_handle_bounded(reader, initial_len, 10),
            Err(BoundedReadError::TooLarge { len: 11 })
        ));
    }

    #[test]
    fn read_user_file_bounded_follows_links_allows_shared_writer_and_enforces_limit() {
        let tmp = TempDir::new();
        let real_dir = tmp.0.join("real");
        let junc_dir = tmp.0.join("junc");
        fs::create_dir(&real_dir).unwrap();
        let real_file = real_dir.join("data.bin");
        fs::write(&real_file, b"0123456789").unwrap();

        // Exact limit succeeds, 1 byte over fails.
        assert_eq!(
            read_user_file_bounded(&real_file, 10).unwrap(),
            b"0123456789"
        );
        assert!(matches!(
            read_user_file_bounded(&real_file, 9),
            Err(BoundedReadError::TooLarge { len: 10 })
        ));

        // File held open for writing with FILE_SHARE_READ | FILE_SHARE_WRITE succeeds.
        let writer = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
            .open(&real_file)
            .unwrap();
        assert_eq!(
            read_user_file_bounded(&real_file, 10).unwrap(),
            b"0123456789"
        );
        drop(writer);

        // Directory junction in path succeeds.
        let out = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc_dir.to_string_lossy(),
                &real_dir.to_string_lossy(),
            ])
            .output()
            .expect("run mklink /J");
        assert!(out.status.success(), "mklink /J failed: {out:?}");
        assert_eq!(
            read_user_file_bounded(&junc_dir.join("data.bin"), 10).unwrap(),
            b"0123456789"
        );
        let _ = fs::remove_dir(&junc_dir);

        // File symlink succeeds for user reader and is rejected by strict reader.
        let sym_file = tmp.0.join("sym.bin");
        if std::os::windows::fs::symlink_file(&real_file, &sym_file).is_ok() {
            assert_eq!(
                read_user_file_bounded(&sym_file, 10).unwrap(),
                b"0123456789"
            );
            assert!(matches!(
                read_regular_file_bounded(&sym_file, 10),
                Err(BoundedReadError::NotRegular)
            ));
            let _ = fs::remove_file(&sym_file);
        }
    }

    #[test]
    fn cli_and_mcp_ignore_ocr_and_busy_marker_files() {
        let tmp = TempDir::new();
        let png = tmp.0.join("screenz-134116992000000001-100x80.png");
        let ocr = tmp.0.join("screenz-134116992000000001-100x80.png.ocr");
        let busy = tmp.0.join("screenz-134116992000000001-100x80.png.ocr.busy");
        let ocr_part = tmp
            .0
            .join("screenz-134116992000000001-100x80.png.ocr.1234.0.part");
        let ocr_ver = tmp.0.join("ocr-version.v1");
        let ocr_ver_part = tmp.0.join("ocr-version.v1.1234.0.part");
        fs::write(&png, b"\x89PNG\r\n\x1a\n").unwrap();
        fs::write(&ocr, b"SZO\x01secret-capture-text").unwrap();
        fs::write(&busy, b"1").unwrap();
        fs::write(&ocr_part, b"SZO\x01part").unwrap();
        fs::write(&ocr_ver, b"0.16.0").unwrap();
        fs::write(&ocr_ver_part, b"0.16.0").unwrap();

        assert!(HistoryKey::parse("screenz-134116992000000001-100x80.png.ocr").is_none());
        assert!(HistoryKey::parse("screenz-134116992000000001-100x80.png.ocr.busy").is_none());
        assert!(
            HistoryKey::parse("screenz-134116992000000001-100x80.png.ocr.1234.0.part").is_none()
        );
        assert!(HistoryKey::parse("ocr-version.v1").is_none());
        assert!(HistoryKey::parse("ocr-version.v1.1234.0.part").is_none());

        let items = scan_history(&tmp.0).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, png);
    }
}

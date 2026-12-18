use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use windows::{
    Win32::{
        Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, FILETIME, SYSTEMTIME},
        Storage::FileSystem::*,
        System::{SystemInformation::GetSystemTimeAsFileTime, Time::FileTimeToSystemTime},
    },
    core::HSTRING,
};

#[cfg(feature = "setup-test")]
const IDENTITY_NAME: &str = "Screenz Test";
#[cfg(not(feature = "setup-test"))]
const IDENTITY_NAME: &str = "Screenz";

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
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEntry {
    pub key: HistoryKey,
    pub path: PathBuf,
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

pub fn history_dir() -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| "LOCALAPPDATA environment variable is missing.".to_string())?;
    Ok(PathBuf::from(local).join(IDENTITY_NAME).join("history"))
}

pub fn config_path() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA")
        .ok_or_else(|| "APPDATA environment variable is missing.".to_string())?;
    Ok(PathBuf::from(appdata)
        .join(IDENTITY_NAME)
        .join("config.txt"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HistoryConfigState {
    Enabled,
    Disabled,
    Invalid,
}

/// Reads Screenz's user configuration read-only to check whether History is enabled.
/// Matches `crates/screenz/src/config.rs`: missing config defaults to History on,
/// `history=off` disables History, and unreadable, empty, NUL-containing, or invalid
/// `history=` lines report `Invalid`.
pub fn history_config_state(path: &Path) -> HistoryConfigState {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => HistoryConfigState::Enabled,
        Err(_) => HistoryConfigState::Invalid,
        Ok(text) => {
            if text.trim().is_empty() || text.contains('\0') {
                return HistoryConfigState::Invalid;
            }
            let mut history = true;
            let mut history_error = false;
            for line in text
                .trim_start_matches('\u{feff}')
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                let (k, v) = line
                    .split_once('=')
                    .unwrap_or_else(|| (line.split_whitespace().next().unwrap_or(""), ""));
                if k.trim() == "history" {
                    match v.trim() {
                        "on" => history = true,
                        "off" => history = false,
                        _ => history_error = true,
                    }
                }
            }
            if history_error {
                HistoryConfigState::Invalid
            } else if history {
                HistoryConfigState::Enabled
            } else {
                HistoryConfigState::Disabled
            }
        }
    }
}

fn is_plain(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}

fn is_regular(meta: &fs::Metadata) -> bool {
    meta.is_file() && is_plain(meta)
}

fn ensure_safe_dir(path: &Path) -> Result<Vec<File>, String> {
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

fn atomic_write_file(temp: &Path, dest: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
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

fn next_part_path(dir: &Path, base: &str) -> PathBuf {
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

/// Writes `png` atomically into the Screenz History folder using Screenz's exact file naming rules
/// (`screenz-{ticks:018}-{w}x{h}.png`) and non-overwriting atomic move so it never conflicts with
/// a running Screenz instance.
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
            Err(e)
                if matches!(
                    e.raw_os_error(),
                    Some(x) if x == ERROR_ALREADY_EXISTS.0 as i32 || x == ERROR_FILE_EXISTS.0 as i32
                ) =>
            {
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
    fn utc_formatting_is_iso8601() {
        // 2026-01-01T00:00:00Z = 134116992000000000 (100ns ticks since 1601-01-01)
        let s = format_utc(134_116_992_000_000_000);
        assert_eq!(s, "2026-01-01T00:00:00Z");
    }

    #[test]
    fn reads_history_setting_from_config_read_only() {
        let tmp = TempDir::new();
        let cfg = tmp.0.join("config.txt");
        // Missing config defaults to on and must not create the file.
        assert_eq!(history_config_state(&cfg), HistoryConfigState::Enabled);
        assert!(!cfg.exists());

        fs::write(&cfg, "# Screenz\nhistory=off\n").unwrap();
        assert_eq!(history_config_state(&cfg), HistoryConfigState::Disabled);

        fs::write(&cfg, "\u{feff}history = on\n").unwrap();
        assert_eq!(history_config_state(&cfg), HistoryConfigState::Enabled);

        fs::write(&cfg, "history=invalid\n").unwrap();
        assert_eq!(history_config_state(&cfg), HistoryConfigState::Invalid);

        fs::write(&cfg, "   \n").unwrap();
        assert_eq!(history_config_state(&cfg), HistoryConfigState::Invalid);

        fs::write(&cfg, "history=on\0").unwrap();
        assert_eq!(history_config_state(&cfg), HistoryConfigState::Invalid);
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
}

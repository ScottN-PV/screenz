mod apply;
mod client;
mod feed;
mod http;
pub use client::*;
pub fn apply_update(v: &str) -> Result<()> {
    apply::run(v)
}
use crate::{
    Result,
    history::{codec::Apartment, files::Folder},
    identity,
};
use feed::Release;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
        Storage::FileSystem::*,
        System::{Com::COINIT_MULTITHREADED, Threading::CreateMutexW},
    },
    core::HSTRING,
};

pub(super) struct UpdateMutex(HANDLE);
impl Drop for UpdateMutex {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}
pub(super) fn try_update_mutex() -> Result<Option<UpdateMutex>> {
    let h = unsafe { CreateMutexW(None, false, identity::UPDATE_MUTEX)? };
    let guard = UpdateMutex(h);
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Ok(None);
    }
    Ok(Some(guard))
}

static MTA_COOKIE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
// Hold the process MTA open so windows-rs cached WinRT factories (JsonObject)
// remain valid after short worker threads call CoUninitialize.
pub(super) fn keep_mta_alive() -> Result<()> {
    if MTA_COOKIE.get().is_some() {
        return Ok(());
    }
    let cookie = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage()? };
    let _ = MTA_COOKIE.set(cookie.0 as usize);
    Ok(())
}

fn normalize_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    trimmed.to_ascii_lowercase()
}
fn same_path(a: &Path, b: &Path) -> bool {
    normalize_path(a) == normalize_path(b)
}
fn installed_path() -> Result<PathBuf> {
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("local profile unavailable")?);
    Ok(root
        .join("Programs")
        .join(identity::NAME)
        .join("screenz.exe"))
}
fn installed() -> bool {
    installed_path().is_ok_and(|p| std::env::current_exe().is_ok_and(|exe| same_path(&exe, &p)))
}
struct Store {
    path: PathBuf,
    _guard: Folder,
}
impl Store {
    fn open() -> Result<Self> {
        let path = crate::config::path("LOCALAPPDATA", "updates")?;
        Ok(Self {
            _guard: Folder::open(&path)?,
            path,
        })
    }
    fn read(&self, name: &str, limit: usize) -> Result<Vec<u8>> {
        Ok(locked(&self.path.join(name), limit)?.1)
    }
    // Share delete so atomic MoveFileExW writes on "ready" do not collide with helper polls.
    fn read_shared(&self, name: &str, limit: usize) -> Result<Vec<u8>> {
        Ok(open_limited(
            &self.path.join(name),
            limit,
            (FILE_SHARE_READ | FILE_SHARE_DELETE).0,
        )?
        .1)
    }
    fn write(&self, name: &str, b: &[u8]) -> Result<()> {
        replace(&self.path.join(name), b)
    }
    fn write_retry(&self, name: &str, b: &[u8], limit: std::time::Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + limit;
        loop {
            match self.write(name, b) {
                Ok(()) => return Ok(()),
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(e) => return Err(e),
            }
        }
    }
    fn remove(&self, name: &str) {
        let _ = fs::remove_file(self.path.join(name));
    }
    fn offered(&self, r: &Release) -> Result<bool> {
        Ok(r.newer()?
            && match self.read("blocked", 1024) {
                Ok(v) => !std::str::from_utf8(&v)?.lines().any(|s| s == r.version),
                Err(e) if missing(&*e) => true,
                Err(e) => return Err(e),
            })
    }
    fn ready(&self) -> Result<(Release, File)> {
        let r = Release::read(&self.read("signed.bin", feed::META + 64)?)?;
        if !self.offered(&r)? {
            return Err("no applicable update".into());
        }
        let (file, b) = locked(&self.path.join("setup.exe"), r.size)?;
        r.check(&b)?;
        Ok((r, file))
    }
    fn download(&self) -> Result<()> {
        let mut packet = http::get("latest.json.sig", 64)?;
        if packet.len() != 64 {
            return Err("short signature".into());
        }
        packet.extend(http::get("latest.json", feed::META)?);
        let r = Release::read(&packet)?;
        if self.offered(&r)? {
            if self.ready().is_ok_and(|(old, _)| {
                old.version == r.version
                    && self
                        .read("signed.bin", feed::META + 64)
                        .is_ok_and(|s| s == packet)
            }) {
                self.remove("failed");
                self.clean_temps();
                return Ok(());
            }
            let b = http::get(&r.file, r.size)?;
            r.check(&b)?;
            self.write("setup.exe", &b)?;
            self.write("signed.bin", &packet)?;
            self.remove("failed");
            self.clean_temps();
        } else {
            self.clean();
        }
        Ok(())
    }
    // Remove leftover temporary parts and inactive helper copies.
    fn clean_temps(&self) {
        self.remove("runner.exe");
        if let Ok(entries) = fs::read_dir(&self.path) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "download-part") {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
    fn clean_blocked(&self) {
        for name in ["signed.bin", "setup.exe", "ready"] {
            self.remove(name);
        }
        self.clean_temps();
    }
    fn clean(&self) {
        for name in ["signed.bin", "setup.exe", "failed", "ready", "previous.exe"] {
            self.remove(name);
        }
        self.clean_temps();
    }
}
fn missing(e: &(dyn std::error::Error + 'static)) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}
fn open_limited(path: &Path, limit: usize, share: u32) -> Result<(File, Vec<u8>)> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(share)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file()
        || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || info.len() > limit as u64
    {
        return Err("invalid update file".into());
    }
    let mut bytes = Vec::with_capacity(info.len() as usize);
    (&file).take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("file too large".into());
    }
    Ok((file, bytes))
}
fn locked(path: &Path, limit: usize) -> Result<(File, Vec<u8>)> {
    open_limited(path, limit, FILE_SHARE_READ.0)
}
fn replace(path: &Path, b: &[u8]) -> Result<()> {
    let name = path
        .file_name()
        .ok_or("missing file name")?
        .to_string_lossy();
    let tmp = path.with_file_name(format!("{name}.{}.download-part", std::process::id()));
    let _ = fs::remove_file(&tmp);
    let mut f = File::create_new(&tmp)?;
    let result = (|| -> Result<()> {
        f.write_all(b)?;
        f.sync_all()?;
        drop(f);
        unsafe {
            MoveFileExW(
                &HSTRING::from(tmp.as_path()),
                &HSTRING::from(path),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
pub(super) fn system32_dir() -> PathBuf {
    let mut buf = [0u16; 260];
    let n =
        unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) };
    if n > 0 && (n as usize) < buf.len() {
        PathBuf::from(String::from_utf16_lossy(&buf[..n as usize]))
    } else {
        PathBuf::from(r"C:\Windows\System32")
    }
}

const KNOWN_FILES: &[&str] = &[
    "signed.bin",
    "setup.exe",
    "runner.exe",
    "previous.exe",
    "ready",
    "checked",
    "blocked",
    "failed",
    #[cfg(feature = "setup-test")]
    "setup-apply.log",
    #[cfg(feature = "setup-test")]
    "test-click",
    #[cfg(feature = "setup-test")]
    "test-short-timeout",
];

fn known_update_file(name: &str) -> bool {
    if KNOWN_FILES.contains(&name) {
        return true;
    }
    let Some(prefix) = name.strip_suffix(".download-part") else {
        return false;
    };
    let Some((base, pid)) = prefix.rsplit_once('.') else {
        return false;
    };
    KNOWN_FILES.contains(&base)
        && pid
            .parse::<u32>()
            .is_ok_and(|n| n != 0 && n.to_string() == pid)
}

fn cleanup_updates_dir(dir: &Path) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let guard = Folder::open(dir)?;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !known_update_file(name) {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = path.symlink_metadata()
            && meta.is_file()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
        {
            let _ = fs::remove_file(path);
        }
    }
    drop(guard);
    let _ = fs::remove_dir(dir);
    Ok(())
}

pub fn cleanup_on_uninstall() -> Result<()> {
    cleanup_updates_dir(&crate::config::path("LOCALAPPDATA", "updates")?)
}

pub fn check() -> Result<()> {
    if crate::policy::current().disable_update_check {
        return Err(crate::policy::UPDATES_MANAGED_MESSAGE.into());
    }
    if !installed() {
        return Err("check requires an installed copy".into());
    }
    // End quietly if an update helper or another check already holds UPDATE_MUTEX.
    let Some(_guard) = try_update_mutex()? else {
        return Ok(());
    };
    keep_mta_alive()?;
    let _com = Apartment::new(COINIT_MULTITHREADED)?;
    let store = Store::open()?;
    store.download()?;
    // Record "Last check" only after a verified response from the feed.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    store.write(
        "checked",
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute
        )
        .as_bytes(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_cleanup_removes_only_known_update_files() -> Result<()> {
        let tmp = crate::history::files::Temp::new();
        let dir = tmp.0.join("updates");
        fs::create_dir(&dir)?;
        for name in [
            "signed.bin",
            "setup.exe",
            "runner.exe",
            "previous.exe",
            "ready",
            "checked",
            "blocked",
            "failed",
            "setup.exe.42.download-part",
            "keep-me.txt",
        ] {
            fs::write(dir.join(name), b"x")?;
        }
        cleanup_updates_dir(&dir)?;
        assert!(dir.join("keep-me.txt").exists());
        assert!(!dir.join("signed.bin").exists());
        assert!(!dir.join("setup.exe").exists());
        assert!(!dir.join("setup.exe.42.download-part").exists());
        fs::remove_file(dir.join("keep-me.txt"))?;
        cleanup_updates_dir(&dir)?;
        assert!(!dir.exists());
        Ok(())
    }
}

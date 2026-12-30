use super::*;
use std::{
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    sync::{Arc, Mutex},
};
use windows::{
    Win32::Storage::FileSystem::*,
    core::{HRESULT, Ref},
};

fn identity(file: &fs::File) -> Result<(u32, u32, u32)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info)? };
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

#[windows::core::implement(IFileOperationProgressSink)]
struct Check {
    file: fs::File,
    path: PathBuf,
    original: Option<PathBuf>,
    result: Arc<Mutex<Option<&'static str>>>,
}
impl Check {
    fn current(&self) -> Result<bool> {
        // The shell can skip a file and continue the batch. Preserve both
        // companions unless the original has actually left History.
        if let Some(original) = &self.original
            && !matches!(fs::symlink_metadata(original),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            return Ok(false);
        }
        let current = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&self.path)?;
        Ok(identity(&current)? == identity(&self.file)?)
    }
}

fn outcome(hr: HRESULT, recycled: bool, path: &std::path::Path) -> &'static str {
    match (hr.is_ok(), recycled) {
        (true, true) => "Moved to Recycle Bin",
        (true, false) => match fs::symlink_metadata(path) {
            Ok(_) => "Not deleted",
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "Deleted permanently",
            Err(_) => "Delete not confirmed",
        },
        _ => "Delete did not complete",
    }
}
#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Check_Impl {
    fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> windows::core::Result<()> {
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            *self.result.lock().unwrap_or_else(|e| e.into_inner()) =
                Some("Recycle Bin not available. Not deleted.");
            return Err(E_ABORT.into());
        }
        if !self.current().unwrap_or(false) {
            return Err(E_ABORT.into());
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        _: Ref<IShellItem>,
        hr: HRESULT,
        item: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        self.result
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(outcome(hr, item.is_some(), &self.path));
        Ok(())
    }
    fn StartOperations(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: windows::core::HRESULT) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
        _: windows::core::HRESULT,
        _: windows::core::Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
        _: windows::core::HRESULT,
        _: windows::core::Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
        _: windows::core::HRESULT,
        _: windows::core::Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PreNewItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        _: windows::core::Ref<IShellItem>,
        _: &windows::core::PCWSTR,
        _: &windows::core::PCWSTR,
        _: u32,
        _: windows::core::HRESULT,
        _: windows::core::Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows::core::Result<()> {
        Ok(())
    }
}
fn recycle_paths(folder: &Folder, key: Key) -> [PathBuf; 6] {
    [
        folder.path(key, false),
        folder.path(key, true),
        folder.marks_path(key),
        folder.share_path(key),
        folder.ocr_path(key),
        folder.flat_path(key),
    ]
}

fn cleanup_after_primary_delete(
    folder: &Folder,
    key: Key,
    message: &'static str,
) -> Result<&'static str> {
    if !folder.path(key, false).try_exists()? {
        // Clean up any .ocr / .ocr.busy / .flat.png that raced in while the PNG was recycled.
        // `.ocr.busy` is an internal marker and is removed directly, never sent to Recycle Bin.
        folder.remove_ocr_if_present(key);
        folder.remove_ocr_busy(key);
        folder.remove_flat_if_present(key);
        if folder.path(key, true).try_exists()?
            || folder.marks_path(key).try_exists()?
            || folder.flat_path(key).try_exists()?
            || folder.share_path(key).try_exists()?
            || folder.ocr_path(key).try_exists()?
            || folder.ocr_busy_path(key).try_exists()?
        {
            return Ok("Delete incomplete");
        }
    }
    Ok(message)
}

pub const DELETE_BLOCKED_BY_PERMANENT_PENDING: &str =
    "Screenz is still removing old files of this capture. Try again later.";

pub fn run_delete_with_cancel<F>(
    shared: &Arc<crate::history::Shared>,
    folder: &Folder,
    key: Key,
    delete_op: F,
) -> Result<&'static str>
where
    F: FnOnce() -> Result<&'static str>,
{
    shared.flat.cancel_live(key);
    if !shared
        .permanent
        .wait_until_idle(key.ticks, std::time::Duration::from_secs(5))
    {
        return Ok(DELETE_BLOCKED_BY_PERMANENT_PENDING);
    }
    if folder.has_permanent_pending(key.ticks) {
        let _ = crate::history::permanent::recover_permanent_pending_for_ticks(
            shared, folder, key.ticks, None,
        );
        if folder.has_permanent_pending(key.ticks) {
            return Ok(DELETE_BLOCKED_BY_PERMANENT_PENDING);
        }
    }
    delete_op()
}

#[cfg(test)]
static RECYCLE_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub fn recycle_call_count_for_test() -> usize {
    RECYCLE_CALLS.load(std::sync::atomic::Ordering::Acquire)
}

pub fn recycle(hwnd: HWND, folder: &Folder, key: Key) -> Result<&'static str> {
    #[cfg(test)]
    RECYCLE_CALLS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    let primary = Arc::new(Mutex::new(None));
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOwnerWindow(hwnd)?;
        op.SetOperationFlags(
            FOFX_RECYCLEONDELETE
                | FOF_ALLOWUNDO
                | FOF_WANTNUKEWARNING
                | FOF_NORECURSION
                | FOF_NORECURSEREPARSE
                | FOF_NO_CONNECTED_ELEMENTS,
        )?;
        for (part, path) in recycle_paths(folder, key).into_iter().enumerate() {
            if part != 0
                && matches!(fs::symlink_metadata(&path), Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            {
                continue;
            }
            let file = match part {
                2 => folder.delete_marks(key)?,
                3 => folder.delete_share(key)?,
                4 => folder.delete_ocr(key)?,
                5 => folder.delete_flat(key)?,
                _ => folder.deletable(key, part == 1)?,
            };
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)?;
            let result = if part != 0 {
                Default::default()
            } else {
                primary.clone()
            };
            let sink: IFileOperationProgressSink = Check {
                file,
                path,
                original: (part != 0).then(|| folder.path(key, false)),
                result,
            }
            .into();
            op.DeleteItem(&item, &sink)?;
        }
        let performed = op.PerformOperations();
        if let Some(message) = *primary.lock().unwrap_or_else(|e| e.into_inner()) {
            return cleanup_after_primary_delete(folder, key, message);
        }
        if op.GetAnyOperationsAborted()?.as_bool() {
            return Ok("Delete canceled");
        }
        performed?;
    }
    Ok("Delete not confirmed")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirmed_recycle_reports_success() {
        let dir = crate::history::files::Temp::new();
        let path = dir.0.join("skip");
        assert_eq!(outcome(S_OK, true, &path), "Moved to Recycle Bin");
        assert_eq!(outcome(S_OK, false, &path), "Deleted permanently");
        assert_eq!(outcome(E_ABORT, true, &path), "Delete did not complete");
        assert_eq!(outcome(S_FALSE, true, &path), outcome(S_OK, true, &path));
        fs::write(&path, [0]).unwrap();
        assert_eq!(outcome(S_FALSE, false, &path), "Not deleted");
        assert_eq!(outcome(S_OK, false, &path), "Not deleted");
    }
    #[test]
    fn skipped_original_keeps_both_companions() {
        let d = crate::history::files::Temp::new();
        let folder = Folder::open(&d.0).unwrap();
        let key = Key {
            ticks: 133000000000000000,
            width: 80,
            height: 60,
        };
        let png = folder.path(key, false);
        fs::write(&png, b"original").unwrap();
        folder.write_edits(key, b"edits", Some(b"preview")).unwrap();
        folder.write_ocr(key, b"SZO\x01ocr-bytes").unwrap();
        fs::write(folder.flat_path(key), b"flat-png").unwrap();
        let checks = [
            (folder.path(key, true), folder.deletable(key, true).unwrap()),
            (folder.marks_path(key), folder.delete_marks(key).unwrap()),
            (folder.ocr_path(key), folder.delete_ocr(key).unwrap()),
            (folder.flat_path(key), folder.delete_flat(key).unwrap()),
        ]
        .map(|(path, file)| Check {
            path,
            file,
            original: Some(png.clone()),
            result: Default::default(),
        });
        assert!(checks.iter().all(|check| !check.current().unwrap()));
        fs::rename(&png, d.0.join("moved")).unwrap();
        assert!(checks.iter().all(|check| check.current().unwrap()));
        fs::write(&png, b"replacement").unwrap();
        assert!(checks.iter().all(|check| !check.current().unwrap()));
    }
    #[test]
    fn recycle_excludes_busy_marker_and_cleans_raced_ocr_directly() {
        let d = crate::history::files::Temp::new();
        let folder = Folder::open(&d.0).unwrap();
        let key = Key {
            ticks: 133000000000000001,
            width: 80,
            height: 60,
        };
        let paths = recycle_paths(&folder, key);
        assert!(paths.contains(&folder.ocr_path(key)));
        assert!(
            !paths.contains(&folder.ocr_busy_path(key)),
            ".ocr.busy must never be sent to Recycle Bin"
        );

        // When PNG still exists (e.g. recycle canceled), companions stay intact.
        let png = folder.path(key, false);
        fs::write(&png, b"original").unwrap();
        folder.write_ocr(key, b"SZO\x01raced").unwrap();
        folder.write_ocr_busy(key, 1).unwrap();
        assert_eq!(
            cleanup_after_primary_delete(&folder, key, "Delete canceled").unwrap(),
            "Delete canceled"
        );
        assert!(folder.ocr_path(key).is_file());
        assert!(folder.ocr_busy_path(key).is_file());

        // When PNG is gone, raced .ocr, .ocr.busy, and .flat.png are removed directly
        // without causing "Delete incomplete".
        fs::write(folder.flat_path(key), b"raced-flat").unwrap();
        fs::remove_file(&png).unwrap();
        assert_eq!(
            cleanup_after_primary_delete(&folder, key, "Moved to Recycle Bin").unwrap(),
            "Moved to Recycle Bin"
        );
        assert!(!folder.ocr_path(key).exists());
        assert!(!folder.ocr_busy_path(key).exists());
        assert!(!folder.flat_path(key).exists());

        // If a raced .ocr is readonly/protected and cannot be removed, report "Delete incomplete".
        let readonly_ocr = folder.ocr_path(key);
        fs::write(&readonly_ocr, b"SZO\x01locked").unwrap();
        let mut perms = fs::metadata(&readonly_ocr).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&readonly_ocr, perms).unwrap();
        assert_eq!(
            cleanup_after_primary_delete(&folder, key, "Moved to Recycle Bin").unwrap(),
            "Delete incomplete"
        );
        let mut perms = fs::metadata(&readonly_ocr).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&readonly_ocr, perms).unwrap();
    }
    #[test]
    fn swapped_source_is_rejected() {
        let d = crate::history::files::Temp::new();
        let folder = Folder::open(&d.0).unwrap();
        let key = Key {
            ticks: 133000000000000000,
            width: 10,
            height: 10,
        };
        let path = folder.path(key, false);
        fs::write(&path, [0]).unwrap();
        let check = Check {
            file: folder.deletable(key, false).unwrap(),
            path: path.clone(),
            original: None,
            result: Default::default(),
        };
        assert!(check.current().unwrap());
        fs::rename(&path, d.0.join("moved")).unwrap();
        fs::write(&path, [1]).unwrap();
        assert!(!check.current().unwrap());
    }
}

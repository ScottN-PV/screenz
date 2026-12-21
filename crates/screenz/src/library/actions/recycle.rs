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
pub fn recycle(hwnd: HWND, folder: &Folder, key: Key) -> Result<&'static str> {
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
        for (part, path) in [
            folder.path(key, false),
            folder.path(key, true),
            folder.marks_path(key),
            folder.share_path(key),
        ]
        .into_iter()
        .enumerate()
        {
            if part != 0
                && matches!(fs::symlink_metadata(&path), Err(e) if e.kind()==std::io::ErrorKind::NotFound)
            {
                continue;
            }
            let file = match part {
                2 => folder.delete_marks(key)?,
                3 => folder.delete_share(key)?,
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
            if !folder.path(key, false).try_exists()?
                && (folder.path(key, true).try_exists()?
                    || folder.marks_path(key).try_exists()?
                    || folder.share_path(key).try_exists()?)
            {
                return Ok("Delete incomplete");
            }
            return Ok(message);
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
        let checks = [
            (folder.path(key, true), folder.deletable(key, true).unwrap()),
            (folder.marks_path(key), folder.delete_marks(key).unwrap()),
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

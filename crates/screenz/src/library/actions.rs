use super::{
    editor::{self, Doc, render::Render},
    layout::Action,
};
use crate::{
    Result,
    clipboard::Publication,
    history::{
        codec::{Codec, Format},
        files::{Folder, Key},
    },
};
use screenz_core::Bgra8Image;
use std::sync::Arc;
use std::{
    ffi::OsString,
    fs,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::*,
        System::Com::*,
        UI::{Controls::Dialogs::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{HSTRING, PCWSTR, PWSTR, w},
};

pub fn menu(hwnd: HWND, edited: bool) -> Result<Option<Action>> {
    unsafe {
        let menu = CreatePopupMenu()?;
        let result = (|| -> Result<_> {
            AppendMenuW(menu, MF_STRING, 1, w!("Copy\tCtrl+C"))?;
            AppendMenuW(menu, MF_STRING, 2, w!("Save as…\tCtrl+S"))?;
            if edited {
                AppendMenuW(menu, MF_STRING, 4, w!("Remove all edits"))?;
            }
            AppendMenuW(menu, MF_SEPARATOR, 0, None)?;
            AppendMenuW(menu, MF_STRING, 3, w!("Delete\tDel"))?;
            let mut point = POINT::default();
            GetCursorPos(&mut point)?;
            Ok(
                match TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    point.x,
                    point.y,
                    None,
                    hwnd,
                    None,
                )
                .0
                {
                    1 => Some(Action::Copy),
                    2 => Some(Action::Save),
                    3 => Some(Action::Delete),
                    4 => Some(Action::Reset),
                    _ => None,
                },
            )
        })();
        let _ = DestroyMenu(menu);
        result
    }
}

mod recycle;
pub use recycle::recycle;
pub struct Source {
    doc: Option<Doc>,
    image: Option<Arc<Bgra8Image>>,
}
impl Source {
    pub(super) fn current(v: &super::View, key: Key) -> Result<Self> {
        let data = v.docs.get(&key);
        if data.is_some_and(|d| d.damaged) {
            return Err("unreadable marks".into());
        }
        Ok(Self {
            doc: data.map(|d| d.doc.clone()),
            image: v
                .large
                .as_ref()
                .filter(|(k, _)| *k == key)
                .and_then(|(_, img)| img.clone()),
        })
    }
    fn edits(&self, folder: &Folder, key: Key) -> Result<Doc> {
        if let Some(d) = &self.doc {
            return Ok(d.clone());
        }
        let data = editor::load(folder, key);
        if data.damaged {
            return Err("unreadable marks".into());
        }
        Ok(data.doc)
    }
    fn original(&self, codec: &Codec, folder: &Folder, key: Key) -> Result<Arc<Bgra8Image>> {
        if let Some(image) = &self.image {
            return Ok(image.clone());
        }
        Ok(Arc::new(editor::original(codec, folder, key)?))
    }
}
pub fn copy(folder: &Folder, key: Key, source: Source) -> Result<Publication> {
    let doc = source.edits(folder, key)?;
    let image = source.original(&Codec::with_mode(COINIT_APARTMENTTHREADED)?, folder, key)?;
    if doc.0.is_empty() {
        return Ok(Publication::from_image(&image)?);
    }
    Ok(Publication::from_render(&Render::new(&image, &doc)?)?)
}
pub fn choose(hwnd: HWND, stamp: &str, last: &Path) -> Result<Option<(PathBuf, Format)>> {
    let mut buf = vec![0u16; 32768];
    for (dest, ch) in buf.iter_mut().zip(stamp.encode_utf16()) {
        *dest = ch;
    }
    let initial = HSTRING::from(last.as_os_str());
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: w!("PNG (*.png)\0*.png\0JPEG (*.jpg)\0*.jpg\0Bitmap (*.bmp)\0*.bmp\0"),
        nFilterIndex: 1,
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrDefExt: w!("png"),
        lpstrInitialDir: PCWSTR(initial.as_ptr()),
        Flags: OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR | OFN_PATHMUSTEXIST | OFN_EXPLORER,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut dialog) }.as_bool() {
        if unsafe { CommDlgExtendedError() }.0 != 0 {
            return Err("Save as dialog failed".into());
        }
        return Ok(None);
    }
    let path = PathBuf::from(OsString::from_wide(
        &buf[..buf
            .iter()
            .position(|c| *c == 0)
            .ok_or("file name too long")?],
    ));
    let format = match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => Format::Jpg,
        "bmp" => Format::Bmp,
        "png" => Format::Png,
        _ => return Err("unsupported file extension".into()),
    };
    Ok(Some((path, format)))
}
pub fn save_failure(e: &(dyn std::error::Error + 'static)) -> &'static str {
    let code = e
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error())
        .or_else(|| {
            e.downcast_ref::<windows::core::Error>()
                .map(|e| e.code().0 & 0xffff)
        });
    match code {
        Some(5) => "Save failed: access denied",
        Some(2 | 3) => "Save failed: path missing",
        Some(32 | 33) => "Save failed: file in use",
        Some(39 | 112) => "Save failed: disk full",
        Some(87) => "Choose a different folder",
        _ => "Save failed. See log.",
    }
}
pub fn save(
    folder: &Folder,
    key: Key,
    path: &Path,
    format: Format,
    source: Source,
) -> Result<&'static str> {
    if same_folder(
        path.parent().ok_or("missing destination folder")?,
        folder
            .path(key, false)
            .parent()
            .ok_or("missing history folder")?,
    )? {
        return Err(std::io::Error::from_raw_os_error(87).into());
    }
    let doc = source.edits(folder, key)?;
    if doc.0.is_empty() {
        export(path, &folder.original_png(key)?, format)?;
    } else {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let image = source.original(&codec, folder, key)?;
        let render = Render::new(&image, &doc)?;
        crate::history::files::atomic_stream(&temp_name(path), path, true, |file| {
            codec.write_edit(file, format, &render)
        })?;
    }
    Ok("Saved")
}
fn same_folder(a: &Path, b: &Path) -> Result<bool> {
    let a = fs::canonicalize(a)?;
    let b = fs::canonicalize(b)?;
    Ok(a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
        || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase())
}

fn export(path: &Path, png: &[u8], format: Format) -> Result<()> {
    let encoded;
    let bytes = if format == Format::Png {
        png
    } else {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        encoded = codec.encode(&codec.decode(png, false)?, format, false)?;
        &encoded
    };
    crate::history::files::atomic_write(&temp_name(path), path, bytes, true)?;
    Ok(())
}
fn temp_name(path: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    path.with_file_name(format!(
        ".screenz-{}-{}-{}.tmp",
        std::process::id(),
        crate::history::files::utc_now(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_rejects_case_alias_and_preserves_locked_destination() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = crate::history::files::Temp::new();
        let name = dir.0.join("History");
        fs::create_dir(&name).unwrap();
        assert!(same_folder(&name, &dir.0.join("HISTORY")).unwrap());
        assert!(!same_folder(&name, &dir.0).unwrap());
        let dest = dir.0.join("dest.png");
        fs::write(&dest, b"previous").unwrap();
        let guard = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&dest)
            .unwrap();
        let e = export(&dest, b"new", Format::Png).unwrap_err();
        assert!(matches!(
            save_failure(e.as_ref()),
            "Save failed: file in use" | "Save failed: access denied"
        ));
        drop(guard);
        assert_eq!(fs::read(&dest).unwrap(), b"previous");
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
        export(&dest, b"new", Format::Png).unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
    }
    #[test]
    fn png_export_is_byte_exact() {
        let dir = crate::history::files::Temp::new();
        let image = screenz_core::Bgra8Image::new_zeroed(19, 23).unwrap();
        let png = Codec::new()
            .unwrap()
            .encode(&image, Format::Png, false)
            .unwrap();
        let dest = dir.0.join("export.png");
        export(&dest, &png, Format::Png).unwrap();
        assert!(fs::read(dest).unwrap() == png);
    }
}

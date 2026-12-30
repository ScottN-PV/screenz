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

pub const MAKE_PERMANENT_TITLE: &str = "Make edits permanent?";
pub const MAKE_PERMANENT_CONFIRM_LABEL: &str = "Make permanent";
pub const MAKE_PERMANENT_CANCEL_LABEL: &str = "Cancel";
pub const MAKE_PERMANENT_DEFAULT_BUTTON: MESSAGEBOX_RESULT = IDCANCEL;

pub fn make_permanent_dialog_text(has_active_share: bool) -> String {
    let mut text = String::from(
        "Screenz replaces this capture with the edited picture and deletes the original picture, its preview, and its recognized text. You cannot undo this and you cannot change these edits later.\n\nNot changed: copies that you saved or shared before, and the clipboard.",
    );
    if has_active_share {
        text.push_str(
            "\nThe shared link stays online. It shows the picture as it was when you shared it.",
        );
    }
    text
}

pub(crate) fn build_make_permanent_dialog_template(has_active_share: bool) -> Vec<u32> {
    fn push_u32(buf: &mut Vec<u16>, v: u32) {
        buf.push((v & 0xffff) as u16);
        buf.push((v >> 16) as u16);
    }
    fn align_dword(buf: &mut Vec<u16>) {
        if !buf.len().is_multiple_of(2) {
            buf.push(0);
        }
    }
    fn push_wstr(buf: &mut Vec<u16>, s: &str) {
        buf.extend(s.encode_utf16());
        buf.push(0);
    }
    #[allow(clippy::too_many_arguments)]
    fn push_item(
        buf: &mut Vec<u16>,
        style: u32,
        x: i16,
        y: i16,
        cx: i16,
        cy: i16,
        id: u16,
        class_atom: u16,
        title: &str,
    ) {
        align_dword(buf);
        push_u32(buf, style);
        push_u32(buf, 0); // dwExtendedStyle
        buf.push(x as u16);
        buf.push(y as u16);
        buf.push(cx as u16);
        buf.push(cy as u16);
        buf.push(id);
        buf.push(0xffff);
        buf.push(class_atom);
        push_wstr(buf, title);
        buf.push(0); // extra creation data length
    }

    const DS_MODALFRAME: u32 = 0x80;
    const DS_SETFONT: u32 = 0x40;
    const DS_CENTER: u32 = 0x0800;
    const BS_PUSHBUTTON: u32 = 0x0000_0000;
    const BS_DEFPUSHBUTTON: u32 = 0x0000_0001;
    const SS_LEFT: u32 = 0x0000_0000;
    const STATIC_ATOM: u16 = 0x0082;
    const BUTTON_ATOM: u16 = 0x0080;

    let body_h: i16 = if has_active_share { 92 } else { 76 };
    let btn_y: i16 = body_h + 18;
    let dlg_h: i16 = btn_y + 24;
    let dlg_w: i16 = 260;

    let mut buf = Vec::with_capacity(256);
    let dlg_style =
        DS_MODALFRAME | DS_SETFONT | DS_CENTER | WS_POPUP.0 | WS_CAPTION.0 | WS_SYSMENU.0;
    push_u32(&mut buf, dlg_style);
    push_u32(&mut buf, 0); // dwExtendedStyle
    buf.push(3); // cdit (static + Make permanent + Cancel)
    buf.push(0); // x
    buf.push(0); // y
    buf.push(dlg_w as u16);
    buf.push(dlg_h as u16);
    buf.push(0); // menu
    buf.push(0); // class
    push_wstr(&mut buf, MAKE_PERMANENT_TITLE);
    buf.push(9); // font point size
    push_wstr(&mut buf, "Segoe UI");

    // Static message body (populated in WM_INITDIALOG via SetDlgItemTextW).
    push_item(
        &mut buf,
        WS_CHILD.0 | WS_VISIBLE.0 | SS_LEFT,
        12,
        10,
        dlg_w - 24,
        body_h,
        100,
        STATIC_ATOM,
        "",
    );
    // "Make permanent" (non-default)
    push_item(
        &mut buf,
        WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_PUSHBUTTON,
        dlg_w - 146,
        btn_y,
        74,
        16,
        IDOK.0 as u16,
        BUTTON_ATOM,
        MAKE_PERMANENT_CONFIRM_LABEL,
    );
    // "Cancel" (default button)
    push_item(
        &mut buf,
        WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_DEFPUSHBUTTON,
        dlg_w - 64,
        btn_y,
        52,
        16,
        IDCANCEL.0 as u16,
        BUTTON_ATOM,
        MAKE_PERMANENT_CANCEL_LABEL,
    );
    align_dword(&mut buf);
    buf.as_chunks::<2>()
        .0
        .iter()
        .map(|w| u32::from(w[0]) | (u32::from(w[1]) << 16))
        .collect()
}

#[cfg(not(test))]
unsafe extern "system" fn make_permanent_dlg_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    const DM_SETDEFID: u32 = WM_USER + 1;
    match msg {
        WM_INITDIALOG => {
            let text_ptr = lparam.0 as *const HSTRING;
            if !text_ptr.is_null() {
                unsafe {
                    let _ = SetDlgItemTextW(hwnd, 100, &*text_ptr);
                }
            }
            unsafe {
                let _ = SendMessageW(
                    hwnd,
                    DM_SETDEFID,
                    Some(WPARAM(MAKE_PERMANENT_DEFAULT_BUTTON.0 as usize)),
                    Some(LPARAM(0)),
                );
                if let Ok(cancel_btn) = GetDlgItem(Some(hwnd), MAKE_PERMANENT_DEFAULT_BUTTON.0) {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(cancel_btn));
                }
            }
            0 // FALSE: keep explicit focus on Cancel
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as i32;
            if id == IDOK.0 || id == IDCANCEL.0 {
                unsafe {
                    let _ = EndDialog(hwnd, id as isize);
                }
                return 1;
            }
            0
        }
        WM_CLOSE => {
            unsafe {
                let _ = EndDialog(hwnd, IDCANCEL.0 as isize);
            }
            1
        }
        _ => 0,
    }
}

pub fn confirm_make_permanent(owner: HWND, has_active_share: bool) -> bool {
    #[cfg(test)]
    {
        let _ = (owner, has_active_share);
        false
    }
    #[cfg(not(test))]
    {
        let template = build_make_permanent_dialog_template(has_active_share);
        let body = HSTRING::from(make_permanent_dialog_text(has_active_share));
        let res = unsafe {
            DialogBoxIndirectParamW(
                None,
                template.as_ptr().cast::<DLGTEMPLATE>(),
                Some(owner),
                Some(make_permanent_dlg_proc),
                LPARAM((&raw const body) as isize),
            )
        };
        res == IDOK.0 as isize
    }
}

pub fn menu(
    hwnd: HWND,
    edited: bool,
    can_make_permanent: bool,
    share_enabled: bool,
    has_active_share: bool,
) -> Result<Option<Action>> {
    unsafe {
        let menu = CreatePopupMenu()?;
        let result = (|| -> Result<_> {
            AppendMenuW(menu, MF_STRING, 1, w!("Copy image\tCtrl+C"))?;
            AppendMenuW(menu, MF_STRING, 5, w!("Copy file path\tCtrl+Shift+C"))?;
            AppendMenuW(menu, MF_STRING, 2, w!("Save as…\tCtrl+S"))?;
            if share_enabled {
                AppendMenuW(menu, MF_STRING, 6, w!("Share link\tCtrl+Shift+U"))?;
            }
            if has_active_share {
                AppendMenuW(menu, MF_STRING, 7, w!("Delete shared link"))?;
            }
            if edited {
                AppendMenuW(menu, MF_STRING, 4, w!("Remove all edits"))?;
            }
            let perm_flags = if can_make_permanent {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            AppendMenuW(menu, perm_flags, 8, w!("Make edits permanent…"))?;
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
                    5 => Some(Action::CopyPath),
                    6 => Some(Action::Share),
                    7 => Some(Action::DeleteShare),
                    8 if can_make_permanent => Some(Action::MakePermanent),
                    _ => None,
                },
            )
        })();
        let _ = DestroyMenu(menu);
        result
    }
}

mod recycle;
#[cfg(test)]
pub use recycle::recycle_call_count_for_test;
pub use recycle::{DELETE_BLOCKED_BY_PERMANENT_PENDING, recycle, run_delete_with_cancel};
#[derive(Default)]
pub struct Source {
    doc: Option<Doc>,
    image: Option<Arc<Bgra8Image>>,
}
impl Source {
    pub(super) fn current(v: &super::View, folder: &Folder, key: Key) -> Result<Self> {
        let data = v.docs.get(&key);
        if data.is_some_and(|d| d.damaged) {
            return Err("unreadable marks".into());
        }
        if folder.has_permanent_pending(key.ticks) {
            let disk = editor::load(folder, key);
            if disk.damaged || !disk.doc.0.is_empty() {
                return Err("permanent cleanup pending".into());
            }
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
        if folder.has_permanent_pending(key.ticks) {
            let disk = editor::load(folder, key);
            if disk.damaged || !disk.doc.0.is_empty() {
                return Err("permanent cleanup pending".into());
            }
        }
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

#[derive(Clone, Default)]
pub struct CopyPathSnapshot {
    pub doc: Option<Doc>,
    pub damaged: bool,
    pub pending_save: bool,
    pub image: Option<Arc<Bgra8Image>>,
}

impl CopyPathSnapshot {
    pub(super) fn current(v: &super::View, key: Key) -> Self {
        let data = v.docs.get(&key);
        Self {
            doc: data.map(|d| d.doc.clone()),
            damaged: data.is_some_and(|d| d.damaged),
            pending_save: v.saves.pending.contains_key(&key),
            image: v
                .large
                .as_ref()
                .filter(|(k, _)| *k == key)
                .and_then(|(_, img)| img.clone()),
        }
    }
}

enum DiskDocState {
    MatchesEmpty,
    MatchesEdited(Vec<u8>),
    Mismatch,
    Damaged,
    Unreadable,
}

fn check_disk_doc(folder: &Folder, key: Key, expected: &Doc) -> DiskDocState {
    match folder.read_marks(key) {
        Ok(None) => {
            if expected.0.is_empty() {
                DiskDocState::MatchesEmpty
            } else {
                DiskDocState::Mismatch
            }
        }
        Ok(Some(bytes)) => match editor::decode_validated(key, &bytes) {
            Some(loaded) if loaded.doc == *expected => {
                if expected.0.is_empty() {
                    DiskDocState::MatchesEmpty
                } else {
                    DiskDocState::MatchesEdited(bytes)
                }
            }
            Some(_) => DiskDocState::Mismatch,
            None => DiskDocState::Damaged,
        },
        Err(_) => DiskDocState::Unreadable,
    }
}

#[cfg(test)]
pub fn copy_path(
    folder: &Folder,
    key: Key,
    clip: &mut impl crate::clipboard::TextClipboard,
) -> &'static str {
    copy_path_for_snapshot(
        folder,
        key,
        &CopyPathSnapshot::default(),
        None,
        std::time::Duration::ZERO,
        clip,
    )
}

#[cfg(test)]
pub fn copy_path_with_flat(
    folder: &Folder,
    key: Key,
    shared: Option<&Arc<crate::history::Shared>>,
    wait_limit: std::time::Duration,
    clip: &mut impl crate::clipboard::TextClipboard,
) -> &'static str {
    copy_path_for_snapshot(
        folder,
        key,
        &CopyPathSnapshot::default(),
        shared,
        wait_limit,
        clip,
    )
}

pub fn copy_path_for_snapshot(
    folder: &Folder,
    key: Key,
    snapshot: &CopyPathSnapshot,
    shared: Option<&Arc<crate::history::Shared>>,
    wait_limit: std::time::Duration,
    clip: &mut impl crate::clipboard::TextClipboard,
) -> &'static str {
    use screenz_core::history_edits::{
        CaptureDecision, FsHistoryReader, MAX_FLAT_PNG_BYTES, RefuseReason, decide_capture, sha256,
    };
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    if folder.has_session(key) {
        return "History off · no saved file";
    }
    let original_path = folder.path(key, false);
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let ok = fs::symlink_metadata(&original_path)
        .is_ok_and(|m| m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0);
    if !ok {
        return "File not found";
    }

    if snapshot.damaged {
        return "Unreadable edits · path not copied";
    }

    if let Some(sh) = shared {
        sh.flat.clear_failure_cooldown(key);
    }

    let is_stopping = || shared.is_some_and(|sh| sh.stopping.load(Ordering::Acquire));
    let mut reader = FsHistoryReader;

    let target_path = if let Some(mem_doc) = &snapshot.doc {
        let deadline = Instant::now() + wait_limit;
        if mem_doc.0.is_empty() {
            loop {
                match decide_capture(
                    &mut reader,
                    folder.path_root(),
                    key.core_key(),
                    MAX_FLAT_PNG_BYTES,
                ) {
                    CaptureDecision::Original => break original_path,
                    CaptureDecision::Refuse(
                        RefuseReason::MarksDamaged | RefuseReason::MarksUnknownVersion,
                    ) if !snapshot.pending_save => {
                        return "Unreadable edits · path not copied";
                    }
                    CaptureDecision::Refuse(RefuseReason::MarksUnreadable) => {
                        if Instant::now() >= deadline || is_stopping() {
                            if !snapshot.pending_save {
                                return "Unreadable edits · path not copied";
                            }
                            return "Edits still saving · try again";
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        if Instant::now() >= deadline || is_stopping() {
                            return "Edits still saving · try again";
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        } else {
            loop {
                match check_disk_doc(folder, key, mem_doc) {
                    DiskDocState::MatchesEdited(marks_bytes) => {
                        let expected_hash = sha256(&marks_bytes);
                        let dec = decide_capture(
                            &mut reader,
                            folder.path_root(),
                            key.core_key(),
                            MAX_FLAT_PNG_BYTES,
                        );
                        if let CaptureDecision::Flat {
                            ref path,
                            marks_sha256,
                            ..
                        } = dec
                            && marks_sha256 == expected_hash
                        {
                            break path.clone();
                        }
                        let now = Instant::now();
                        if now >= deadline || is_stopping() {
                            if !snapshot.pending_save
                                && matches!(
                                    dec,
                                    CaptureDecision::Refuse(
                                        RefuseReason::MarksDamaged
                                            | RefuseReason::MarksUnknownVersion
                                            | RefuseReason::MarksUnreadable
                                    )
                                )
                            {
                                return "Unreadable edits · path not copied";
                            }
                            return "Edits still saving · try again";
                        }
                        if let Some(sh) = shared {
                            if !sh.flat.is_busy_for_key(key) {
                                sh.flat.enqueue_live(
                                    sh,
                                    folder.path_root().to_path_buf(),
                                    key,
                                    snapshot.image.clone(),
                                );
                            }
                            let step = (deadline - now).min(Duration::from_millis(100));
                            let _ = sh.flat.wait_for_key(key, step);
                        } else {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                    }
                    DiskDocState::Damaged if !snapshot.pending_save => {
                        return "Unreadable edits · path not copied";
                    }
                    DiskDocState::Unreadable => {
                        if Instant::now() >= deadline || is_stopping() {
                            if !snapshot.pending_save {
                                return "Unreadable edits · path not copied";
                            }
                            return "Edits still saving · try again";
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    DiskDocState::Mismatch | DiskDocState::Damaged | DiskDocState::MatchesEmpty => {
                        if Instant::now() >= deadline || is_stopping() {
                            return "Edits still saving · try again";
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        }
    } else {
        if snapshot.pending_save {
            return "Edits still saving · try again";
        }
        match decide_capture(
            &mut reader,
            folder.path_root(),
            key.core_key(),
            MAX_FLAT_PNG_BYTES,
        ) {
            CaptureDecision::Original => original_path,
            CaptureDecision::Flat { path, .. } => path,
            CaptureDecision::Refuse(
                RefuseReason::MarksDamaged
                | RefuseReason::MarksUnknownVersion
                | RefuseReason::MarksUnreadable,
            ) => return "Unreadable edits · path not copied",
            CaptureDecision::Refuse(_) => {
                if let Some(sh) = shared
                    && !wait_limit.is_zero()
                {
                    if !sh.flat.is_busy_for_key(key)
                        && let Ok(Some(marks_bytes)) = folder.read_marks(key)
                        && let Some(loaded) = editor::decode_validated(key, &marks_bytes)
                        && !loaded.doc.0.is_empty()
                    {
                        sh.flat
                            .enqueue_live(sh, folder.path_root().to_path_buf(), key, None);
                    }
                    let _ = sh.flat.wait_for_key(key, wait_limit);
                    match decide_capture(
                        &mut reader,
                        folder.path_root(),
                        key.core_key(),
                        MAX_FLAT_PNG_BYTES,
                    ) {
                        CaptureDecision::Flat { path, .. } => path,
                        CaptureDecision::Refuse(
                            RefuseReason::MarksDamaged
                            | RefuseReason::MarksUnknownVersion
                            | RefuseReason::MarksUnreadable,
                        ) => return "Unreadable edits · path not copied",
                        _ => return "Edits still saving · try again",
                    }
                } else {
                    return "Edits still saving · try again";
                }
            }
        }
    };

    match clip.write_text(&target_path.to_string_lossy()) {
        Ok(()) => "Path copied",
        Err(e) => {
            crate::log::recovered(format!("history copy path: {e}"));
            "Copy path failed"
        }
    }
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

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) fn persist_share_record(
    folder: &Folder,
    key: Key,
    record: &crate::share::ShareRecord,
    ledger_path: Option<&Path>,
) -> Result<()> {
    let mut first_err: Result<()> = Ok(());
    if let Err(e) = record.save(folder, key) {
        crate::log::record(format!("save history share metadata: {e}"));
        first_err = Err(e);
    }
    let ledger_res = match ledger_path {
        Some(p) => crate::share::record_ledger_at(p, record),
        None => crate::share::record_ledger(record),
    };
    if let Err(e) = ledger_res {
        crate::log::record(format!("save share-state.json ledger: {e}"));
        if first_err.is_ok() {
            first_err = Err(e);
        }
    }
    first_err
}

pub fn share(
    hwnd: HWND,
    folder: &Folder,
    key: Key,
    source: Source,
    cfg: &crate::share::ShareConfig,
    expected_seq: u32,
) -> Result<&'static str> {
    if crate::policy::current().disable_sharing {
        return Err(crate::policy::SHARING_DISABLED_MESSAGE.into());
    }
    let doc = source.edits(folder, key)?;
    let _temp_guard: Option<TempFileGuard>;
    let (png_path, width, height) = if doc.0.is_empty()
        && !folder.session.lock().unwrap().contains_key(&key)
        && folder.path(key, false).is_file()
    {
        _temp_guard = None;
        (folder.path(key, false), key.width, key.height)
    } else {
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let image = source.original(&codec, folder, key)?;
        let rand_stem = crate::share::crypto::random_id()?;
        let tmp_path = std::env::temp_dir().join(format!("screenz-share-{rand_stem}.png"));
        let guard = TempFileGuard(tmp_path.clone());
        let (w, h) = if doc.0.is_empty() {
            let bytes = codec.encode(&image, Format::Png, false)?;
            use std::io::Write;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            (image.width(), image.height())
        } else {
            let render = Render::new(&image, &doc)?;
            let r = render.region;
            crate::history::files::atomic_stream(
                &temp_name(&tmp_path),
                &tmp_path,
                false,
                |file| codec.write_edit(file, Format::Png, &render),
            )?;
            (r.w as u32, r.h as u32)
        };
        _temp_guard = Some(guard);
        (tmp_path, w, h)
    };

    let res = crate::share::worker::client_upload(cfg, &png_path, width, height)?;
    drop(_temp_guard);

    let record = crate::share::ShareRecord {
        id: res.id,
        url: res.url.clone(),
        image_key: res.image_key,
        html_key: res.html_key,
        endpoint: cfg.endpoint.clone(),
        bucket: cfg.bucket.clone(),
        deleted: false,
    };
    let save_ok = persist_share_record(folder, key, &record, None).is_ok();
    #[cfg(not(test))]
    let copy_outcome = {
        use crate::clipboard::{GuardedTextClipboard, WinClipboard};
        let mut clip = WinClipboard { owner: hwnd };
        clip.write_text_if_unchanged(&res.url, expected_seq)?
    };
    #[cfg(test)]
    let copy_outcome = {
        let _ = (hwnd, expected_seq);
        crate::clipboard::ShareCopyOutcome::Copied
    };
    Ok(match (save_ok, copy_outcome) {
        (false, _) => "Shared · failed to save link handle",
        (true, crate::clipboard::ShareCopyOutcome::Copied) => "Link copied · Undo",
        (true, crate::clipboard::ShareCopyOutcome::SkippedNewerContent) => {
            "Shared · clipboard kept"
        }
    })
}

pub fn delete_share(
    folder: &Folder,
    key: Key,
    cfg: &crate::share::ShareConfig,
) -> Result<&'static str> {
    let mut record = crate::share::ShareRecord::load(folder, key).ok_or("No active shared link")?;
    if record.deleted {
        return Ok("Shared link already deleted");
    }
    let mut del_cfg = cfg.clone();
    if !record.endpoint.is_empty() {
        del_cfg.endpoint = record.endpoint.clone();
    }
    if !record.bucket.is_empty() {
        del_cfg.bucket = record.bucket.clone();
    }
    crate::share::worker::client_delete(&del_cfg, &record.image_key, record.html_key.as_deref())?;
    record.deleted = true;
    let mut meta_ok = true;
    if let Err(e) = record.save(folder, key) {
        crate::log::recovered(format!("update history share metadata on delete: {e}"));
        meta_ok = false;
    }
    if let Err(e) = crate::share::mark_ledger_deleted(&record.id, &record.image_key) {
        crate::log::recovered(format!("update share-state.json on delete: {e}"));
        meta_ok = false;
    }
    Ok(if meta_ok {
        "Shared link deleted"
    } else {
        "Shared link deleted · local record update failed"
    })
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
    #[test]
    fn copy_path_copies_saved_history_file_and_rejects_missing_or_session_only() {
        let dir = crate::history::files::Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let key = Key {
            ticks: 134_116_992_000_000_000,
            width: 32,
            height: 24,
        };
        let mut clip = crate::clipboard::FakeClipboard::default();

        // Missing file on disk -> error notice, no clipboard write.
        assert_eq!(copy_path(&folder, key, &mut clip), "File not found");
        assert!(clip.writes.is_empty());

        // Session-only entry (History off) -> clear notice, no clipboard write.
        folder
            .session
            .lock()
            .unwrap()
            .insert(key, crate::history::files::SessionImage::new(vec![1, 2, 3]));
        assert_eq!(
            copy_path(&folder, key, &mut clip),
            "History off · no saved file"
        );
        assert!(clip.writes.is_empty());
        folder.session.lock().unwrap().clear();

        // Real saved file on disk -> copies full path.
        let saved = folder.path(key, false);
        fs::write(&saved, b"png").unwrap();
        assert_eq!(copy_path(&folder, key, &mut clip), "Path copied");
        assert_eq!(clip.writes, vec![saved.to_string_lossy().into_owned()]);
    }

    #[test]
    fn copy_path_serves_flat_path_waits_for_writer_and_refuses_unready_edits() {
        let dir = crate::history::files::Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED).unwrap();
        let mut img = screenz_core::Bgra8Image::new_zeroed(80, 60).unwrap();
        for px in img.pixels_mut().as_chunks_mut::<4>().0 {
            px[0] = 10;
            px[1] = 200;
            px[2] = 10;
            px[3] = 255;
        }
        let key = folder
            .save(
                Key {
                    ticks: 134_116_992_000_000_050,
                    width: 80,
                    height: 60,
                },
                &img,
                &codec,
                1 << 20,
            )
            .unwrap();
        let mut clip = crate::clipboard::FakeClipboard::default();

        // 1. Unedited -> copies original path.
        assert_eq!(copy_path(&folder, key, &mut clip), "Path copied");
        assert_eq!(
            clip.writes.last().unwrap(),
            &folder.path(key, false).to_string_lossy()
        );

        // 2. Edited with missing flat and zero wait -> refuses and copies nothing.
        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (5, 5),
            (50, 40),
            editor::Style::default_for(key),
        )]);
        let _marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))
            .unwrap()
            .unwrap();
        let writes_before = clip.writes.len();
        assert_eq!(
            copy_path(&folder, key, &mut clip),
            "Edits still saving · try again"
        );
        assert_eq!(clip.writes.len(), writes_before);

        // 3. With Shared flat writer and bounded wait -> materializes flat and copies flat path.
        let shared = Arc::new(crate::history::Shared::default());
        assert_eq!(
            copy_path_with_flat(
                &folder,
                key,
                Some(&shared),
                crate::history::flat::COPY_PATH_WAIT_LIMIT,
                &mut clip,
            ),
            "Path copied"
        );
        assert_eq!(
            clip.writes.last().unwrap(),
            &folder.flat_path(key).to_string_lossy()
        );

        // 4. Corrupt marks (unknown version) -> never falls back to original; copies nothing.
        let mut bad_marks = fs::read(folder.marks_path(key)).unwrap();
        bad_marks[3] = 9;
        fs::write(folder.marks_path(key), bad_marks).unwrap();
        let writes_before2 = clip.writes.len();
        assert_eq!(
            copy_path_with_flat(
                &folder,
                key,
                Some(&shared),
                std::time::Duration::from_millis(50),
                &mut clip,
            ),
            "Unreadable edits · path not copied"
        );
        assert_eq!(clip.writes.len(), writes_before2);

        shared.flat.stop_and_join(std::time::Duration::from_secs(2));
    }

    #[test]
    fn copy_path_guards_pending_locked_marks_stale_older_flat_and_waits_for_commit() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = crate::history::files::Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED).unwrap();
        let mut img = screenz_core::Bgra8Image::new_zeroed(80, 60).unwrap();
        for px in img.pixels_mut().as_chunks_mut::<4>().0 {
            px[0] = 20;
            px[1] = 180;
            px[2] = 40;
            px[3] = 255;
        }
        let key = folder
            .save(
                Key {
                    ticks: 134_116_992_000_000_060,
                    width: 80,
                    height: 60,
                },
                &img,
                &codec,
                1 << 20,
            )
            .unwrap();
        let shared = Arc::new(crate::history::Shared::default());
        let mut clip = crate::clipboard::FakeClipboard::default();

        let doc1 = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (4, 4),
            (30, 30),
            editor::Style::default_for(key),
        )]);
        let doc2 = editor::Doc(vec![
            editor::Mark::new(
                editor::Tool::Blur,
                (4, 4),
                (30, 30),
                editor::Style::default_for(key),
            ),
            editor::Mark::new(
                editor::Tool::Box,
                (35, 10),
                (70, 50),
                editor::Style::default_for(key),
            ),
        ]);

        // 1a. Pending first edit with NO marks file on disk at all -> waits, zero clipboard writes,
        //     truthful status (never leaks original path).
        assert!(!folder.marks_path(key).exists());
        let pending_first_snap = CopyPathSnapshot {
            doc: Some(doc1.clone()),
            damaged: false,
            pending_save: true,
            image: Some(Arc::new(img.clone())),
        };
        let t_wait = std::time::Instant::now();
        assert_eq!(
            copy_path_for_snapshot(
                &folder,
                key,
                &pending_first_snap,
                Some(&shared),
                std::time::Duration::from_millis(80),
                &mut clip,
            ),
            "Edits still saving · try again"
        );
        assert!(
            t_wait.elapsed() >= std::time::Duration::from_millis(50),
            "copy path must wait for a pending first edit instead of failing immediately"
        );
        assert!(clip.writes.is_empty());

        // 1b. Pending blur with an exclusively locked marks file -> zero clipboard writes.
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .share_mode(0)
            .open(folder.marks_path(key))
            .unwrap();
        let pending_blur_snap = CopyPathSnapshot {
            doc: Some(doc1.clone()),
            damaged: false,
            pending_save: true,
            image: Some(Arc::new(img.clone())),
        };
        assert_eq!(
            copy_path_for_snapshot(
                &folder,
                key,
                &pending_blur_snap,
                Some(&shared),
                std::time::Duration::from_millis(80),
                &mut clip,
            ),
            "Edits still saving · try again"
        );
        assert!(clip.writes.is_empty());

        // 1c. Same exclusively locked/unreadable marks file with NO save pending -> after waiting,
        //     reports "Unreadable edits · path not copied" and writes nothing to clipboard.
        let unreadable_not_pending_snap = CopyPathSnapshot {
            doc: Some(doc1.clone()),
            damaged: false,
            pending_save: false,
            image: Some(Arc::new(img.clone())),
        };
        assert_eq!(
            copy_path_for_snapshot(
                &folder,
                key,
                &unreadable_not_pending_snap,
                Some(&shared),
                std::time::Duration::from_millis(80),
                &mut clip,
            ),
            "Unreadable edits · path not copied"
        );
        assert!(clip.writes.is_empty());
        drop(lock_file);
        let _ = fs::remove_file(folder.marks_path(key));

        // 2. Commit edit 1 + valid flat 1 on disk. Now edit 2 is pending in memory.
        //    copy_path_for_snapshot MUST NOT copy the older flat 1 path!
        let marks1 = editor::save_returning_marks(&folder, key, &doc1, Some(&img))
            .unwrap()
            .unwrap();
        assert!(
            crate::history::flat::write_flat_sync(&folder, key, &doc1, &marks1, Some(&img), &codec)
                .unwrap()
        );
        assert!(folder.flat_path(key).is_file());

        let pending_doc2_snap = CopyPathSnapshot {
            doc: Some(doc2.clone()),
            damaged: false,
            pending_save: true,
            image: Some(Arc::new(img.clone())),
        };
        assert_eq!(
            copy_path_for_snapshot(
                &folder,
                key,
                &pending_doc2_snap,
                Some(&shared),
                std::time::Duration::from_millis(80),
                &mut clip,
            ),
            "Edits still saving · try again"
        );
        assert!(
            clip.writes.is_empty(),
            "older valid flat path must never be copied while a newer edit is pending"
        );

        // 3. Success path: background thread commits doc2 + enqueues flat write while
        //    copy_path_for_snapshot waits off the UI thread -> copies flat path bound to doc2.
        let bg_folder = Folder::open(&dir.0).unwrap();
        let bg_shared = shared.clone();
        let bg_doc2 = doc2.clone();
        let bg_img = Arc::new(img.clone());
        let bg = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            let _marks2 = editor::save_returning_marks(&bg_folder, key, &bg_doc2, Some(&bg_img))
                .unwrap()
                .unwrap();
            bg_shared.flat.enqueue_live(
                &bg_shared,
                bg_folder.path_root().to_path_buf(),
                key,
                Some(bg_img),
            );
        });
        assert_eq!(
            copy_path_for_snapshot(
                &folder,
                key,
                &pending_doc2_snap,
                Some(&shared),
                std::time::Duration::from_secs(3),
                &mut clip,
            ),
            "Path copied"
        );
        bg.join().unwrap();
        assert_eq!(
            clip.writes,
            vec![folder.flat_path(key).to_string_lossy().into_owned()]
        );

        // 4. Damaged snapshot -> refuses without touching clipboard.
        let damaged_snap = CopyPathSnapshot {
            doc: Some(doc2),
            damaged: true,
            pending_save: false,
            image: None,
        };
        let count_before = clip.writes.len();
        assert_eq!(
            copy_path_for_snapshot(
                &folder,
                key,
                &damaged_snap,
                Some(&shared),
                std::time::Duration::from_millis(50),
                &mut clip,
            ),
            "Unreadable edits · path not copied"
        );
        assert_eq!(clip.writes.len(), count_before);

        shared.flat.stop_and_join(std::time::Duration::from_secs(2));
    }
}

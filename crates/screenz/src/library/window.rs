use super::{
    Command, Session, View, actions,
    layout::Area,
    loader::{DECODED, Loader},
    paint::Surface,
};
use crate::{
    Result,
    geometry::scaled,
    history::{Shared, codec::Apartment, files::Folder},
    log,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::Ordering,
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{Com::COINIT_APARTMENTTHREADED, LibraryLoader::GetModuleHandleW},
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
    core::w,
};

pub const FRONT: u32 = WM_APP + 82;
pub const LOST: u32 = WM_APP + 83;
pub const DONE: u32 = WM_APP + 87;
pub(super) const EDIT_SAVED: u32 = WM_APP + 88;
pub const CHANGED: u32 = WM_APP + 85;
pub const PICK_DONE: u32 = WM_APP + 91;
pub const OCR_UPDATED: u32 = WM_APP + 93;
const DPI_CHANGED: u32 = WM_APP + 92;
const SIZE_CHANGED: u32 = WM_APP + 84;

#[derive(Default)]
pub struct Probe {
    pub first_ms: f64,
    pub loaded_ms: f64,
    #[cfg(test)]
    pub memory: usize,
    #[cfg(test)]
    pub visible: bool,
    #[cfg(test)]
    hidden_start: bool,
}
#[cfg(test)]
pub fn memory() -> usize {
    use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .unwrap();
    }
    counters.WorkingSetSize
}
mod text;
struct ModalGuard<'a>(&'a Cell<bool>);
impl Drop for ModalGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
struct Window {
    text: RefCell<Option<text::TextBox>>,
    hwnd: HWND,
    arrow: HCURSOR,
    hand: HCURSOR,
    frame: RefCell<Option<Surface>>,
    session: RefCell<Option<Session>>,
    pending: Cell<u32>,
    notice_deadline: Cell<Option<Instant>>,
    closing: Cell<bool>,
    close_after_action: Cell<bool>,
    modal: Cell<bool>,
    restoring: Cell<bool>,
    clear_focus_pending: Cell<bool>,
}
impl Drop for Window {
    fn drop(&mut self) {
        self.text.take();
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
fn clears_focus_message(msg: u32) -> bool {
    matches!(
        msg,
        WM_KILLFOCUS
            | WM_NCLBUTTONDOWN
            | WM_NCRBUTTONDOWN
            | WM_NCMBUTTONDOWN
            | WM_NCXBUTTONDOWN
            | WM_XBUTTONDOWN
            | WM_ENTERMENULOOP
            | WM_INITMENUPOPUP
            | WM_SYSCOMMAND
    )
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Window).as_ref();
        match msg {
            WM_SETFOCUS => {
                if let Some(w) = state {
                    w.restore_text_focus();
                }
            }
            m if clears_focus_message(m) => {
                if let Some(w) = state {
                    w.on_focus_clearing_message(m);
                }
            }
            WM_ACTIVATE if (wp.0 & 0xffff) == WA_INACTIVE as usize => {
                if let Some(w) = state {
                    w.clear_focus_now_or_later();
                    w.release_scroll_capture();
                }
            }
            WM_SETCURSOR if (lp.0 & 0xffff) as u32 == HTCLIENT => {
                if let Some(w) = state
                    && let Ok(slot) = w.session.try_borrow()
                    && let Some(s) = slot.as_ref()
                {
                    let mut pt = POINT::default();
                    if GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() {
                        SetCursor(Some(w.cursor_for(&s.view, (pt.x, pt.y))));
                        return LRESULT(1);
                    }
                }
            }
            FRONT => {
                if state.is_some_and(|w| w.closing.get()) {
                    return LRESULT(0);
                }
                if let Some(w) = state {
                    w.close_after_action.set(false);
                }
                if let Some(window) = state
                    && let Ok(slot) = window.session.try_borrow()
                    && let Some(s) = slot.as_ref()
                {
                    s.shared.requested.store(false, Ordering::Release);
                }
                if let Some(w) = state
                    && let Err(e) = show_history(w, false)
                {
                    log::recovered(format!("history restore: {e}"));
                }
                return LRESULT(0);
            }
            DECODED | SIZE_CHANGED | CHANGED | DONE | PICK_DONE | EDIT_SAVED | OCR_UPDATED
            | LOST | WM_TIMER
                if msg != WM_TIMER || wp.0 == 1 =>
            {
                if let Some(window) = state {
                    if msg == WM_TIMER {
                        let _ = KillTimer(Some(hwnd), 1);
                        window.notice_deadline.set(None);
                    }
                    if let Err(e) = window.service(msg) {
                        log::recovered(format!("history paint: {e}"));
                    }
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                if let Some(state) = state
                    && let Ok(slot) = state.frame.try_borrow()
                    && let Some(frame) = slot.as_ref()
                {
                    let _ = BitBlt(dc, 0, 0, frame.w, frame.h, Some(frame.dc), 0, 0, SRCCOPY);
                }
                let _ = EndPaint(hwnd, &paint);
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_DPICHANGED => {
                if let Some(w) = state {
                    if let Ok(mut frame) = w.frame.try_borrow_mut() {
                        frame.take();
                    } else {
                        let _ = PostMessageW(Some(hwnd), DPI_CHANGED, WPARAM(0), LPARAM(0));
                    }
                }
                if state.is_some_and(|w| w.restoring.get()) {
                    let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                    return LRESULT(0);
                }
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            DPI_CHANGED => {
                if let Some(w) = state {
                    if let Ok(mut frame) = w.frame.try_borrow_mut() {
                        frame.take();
                        let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                    } else {
                        let _ = PostMessageW(Some(hwnd), DPI_CHANGED, WPARAM(0), LPARAM(0));
                    }
                }
                return LRESULT(0);
            }
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let limits = &mut *(lp.0 as *mut MINMAXINFO);
                limits.ptMinTrackSize = POINT {
                    x: scaled(600, dpi),
                    y: scaled(420, dpi),
                };
                return LRESULT(0);
            }
            WM_SIZE => {
                let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                // ReleaseCapture sends WM_CAPTURECHANGED(lp=0) synchronously while our
                // session already finished updating drag/hover state; skip queueing a
                // redundant CANCEL in that case, but cancel immediately on external loss.
                if let Some(w) = state
                    && !(msg == WM_CAPTURECHANGED && lp.0 == 0 && w.session.try_borrow().is_err())
                    && let Err(e) = w.service(LOST)
                {
                    log::recovered(format!("history capture loss: {e}"));
                }
            }
            crate::update::REDRAW => {
                let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            crate::update::SAVE => {
                if let Some(w) = state
                    && !w.closing.get()
                {
                    let has_memory = w.session.try_borrow().is_ok_and(|slot| {
                        slot.as_ref().is_some_and(|s| {
                            !s.shared
                                .session
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .is_empty()
                        })
                    });
                    if has_memory {
                        if let Ok(mut slot) = w.session.try_borrow_mut()
                            && let Some(s) = slot.as_mut()
                        {
                            s.view.notify("Save your captures first.");
                        }
                        let _ = crate::update::request_with(
                            crate::update::SAVE_FAILED,
                            crate::update::REFUSE_MEMORY,
                        );
                        let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    let modal_or_action = w.modal.get()
                        || !windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(hwnd)
                            .as_bool()
                        || w.session.try_borrow().map_or(true, |slot| {
                            slot.as_ref().is_none_or(|s| s.actions.response.is_some())
                        });
                    if modal_or_action {
                        if let Ok(mut slot) = w.session.try_borrow_mut()
                            && let Some(s) = slot.as_mut()
                        {
                            s.view.notify("Finish saving before updating.");
                        }
                        let _ = crate::update::request_with(
                            crate::update::SAVE_FAILED,
                            crate::update::REFUSE_BUSY,
                        );
                        let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    let dragging = w.session.try_borrow().map_or(true, |slot| {
                        slot.as_ref()
                            .is_none_or(|s| s.view.editor.as_ref().is_some_and(|e| e.dragging()))
                    });
                    let ok = !dragging
                        && w.finish_draft().unwrap_or(false)
                        && w.session.try_borrow_mut().is_ok_and(|mut slot| {
                            slot.as_mut()
                                .is_some_and(|s| s.persist().is_ok() && s.drain_edits().is_ok())
                        });
                    if ok {
                        w.closing.set(true);
                        PostQuitMessage(0);
                    } else {
                        if let Ok(mut slot) = w.session.try_borrow_mut()
                            && let Some(s) = slot.as_mut()
                        {
                            s.view.notify("Cannot update. Save edits first.");
                        }
                        let _ = crate::update::request_with(
                            crate::update::SAVE_FAILED,
                            crate::update::REFUSE_EDITS,
                        );
                        let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                    }
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Some(w) = state {
                    if let Ok(slot) = w.session.try_borrow()
                        && let Some(s) = slot.as_ref()
                        && s.actions.response.is_some()
                        && !s.shared.stopping.load(Ordering::Acquire)
                    {
                        w.close_after_action.set(true);
                        return LRESULT(0);
                    }
                    let check_draft = w.text.try_borrow().is_ok_and(|t| t.is_some())
                        && w.session.try_borrow_mut().is_ok_and(|slot| {
                            slot.as_ref()
                                .is_some_and(|s| !s.shared.stopping.load(Ordering::Acquire))
                        });
                    if check_draft && !w.finish_draft().unwrap_or(false) {
                        let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    if let Ok(mut slot) = w.session.try_borrow_mut()
                        && let Some(s) = slot.as_mut()
                        && !s.shared.stopping.load(Ordering::Acquire)
                        && s.view.request_close()
                    {
                        let _ = PostMessageW(Some(hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                        return LRESULT(0);
                    }
                    w.closing.set(true);
                    w.release_scroll_capture();
                }
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}
fn drawable(w: i32, h: i32) -> bool {
    w > 0 && h > 0
}

pub(super) fn completes_stored_close(message: &str) -> bool {
    matches!(
        message,
        "Copied"
            | "Saved"
            | "Moved to Recycle Bin"
            | "Deleted permanently"
            | "Path copied"
            | "Copy path failed"
            | "History off · no saved file"
            | "File not found"
            | "Edits still saving · try again"
            | "Unreadable edits · path not copied"
            | crate::history::permanent::PERMANENT_COMPLETED_NOTICE
    )
}

fn clamp_window(r: Area, b: Area) -> Area {
    let w = r.w.min(b.w).max(1);
    let h = r.h.min(b.h).max(1);
    Area::new(
        r.x.clamp(b.x, b.right() - w),
        r.y.clamp(b.y, b.bottom() - h),
        w,
        h,
    )
}
fn placement(state: &str) -> Result<Area> {
    let saved = state.lines().next().and_then(|line| {
        let [x, y, w, h]: [i32; 4] = line
            .split(',')
            .map(str::parse)
            .collect::<std::result::Result<Vec<_>, _>>()
            .ok()?
            .try_into()
            .ok()?;
        (x.abs_diff(0) < 1_000_000
            && y.abs_diff(0) < 1_000_000
            && (480..=32000).contains(&w)
            && (320..=32000).contains(&h))
        .then_some(Area::new(x, y, w, h))
    });
    unsafe {
        let monitor = MonitorFromPoint(
            saved.map_or(POINT::default(), |r| POINT {
                x: r.x + r.w / 2,
                y: r.y + r.h / 2,
            }),
            MONITOR_DEFAULTTONEAREST,
        );
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        GetMonitorInfoW(monitor, &mut info).ok()?;
        let mut dpi = GetDpiForSystem();
        let mut y = 0;
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y);
        let r = info.rcWork;
        let work = Area::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
        let (w, h) = (scaled(1040, dpi), scaled(720, dpi));
        Ok(clamp_window(
            saved.unwrap_or_else(|| {
                Area::new(work.x + (work.w - w) / 2, work.y + (work.h - h) / 2, w, h)
            }),
            work,
        ))
    }
}
impl Window {
    fn new(r: Area) -> Result<Box<Self>> {
        unsafe {
            let class = WNDCLASSW {
                style: CS_DBLCLKS,
                hInstance: GetModuleHandleW(None)?.into(),
                lpfnWndProc: Some(proc),
                hIcon: LoadIconW(
                    Some(GetModuleHandleW(None)?.into()),
                    windows::core::PCWSTR(1 as _),
                )
                .unwrap_or_default(),
                lpszClassName: crate::identity::HISTORY,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread().into());
            }
            let hwnd = CreateWindowExW(
                if cfg!(test) {
                    WS_EX_APPWINDOW | WS_EX_NOACTIVATE
                } else {
                    WS_EX_APPWINDOW
                },
                class.lpszClassName,
                crate::identity::TITLE,
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                r.x,
                r.y,
                r.w,
                r.h,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;

            screenz_win::enable_dark_title_bar(hwnd);
            let dark = 1i32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&raw const dark).cast(),
                4,
            );
            let arrow = LoadCursorW(None, IDC_ARROW)?;
            let hand = LoadCursorW(None, IDC_HAND)?;
            let window = Box::new(Self {
                hwnd,
                arrow,
                hand,
                text: Default::default(),
                frame: Default::default(),
                session: Default::default(),
                pending: Cell::new(0),
                notice_deadline: Cell::new(None),
                closing: Cell::new(false),
                close_after_action: Cell::new(false),
                modal: Cell::new(false),
                restoring: Cell::new(false),
                clear_focus_pending: Cell::new(false),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *window) as isize);
            Ok(window)
        }
    }

    fn cursor_for(&self, view: &View, p: (i32, i32)) -> HCURSOR {
        match view.cursor_at(p) {
            super::CursorKind::Hand => self.hand,
            super::CursorKind::Arrow => self.arrow,
        }
    }

    fn refresh_cursor(&self, view: &View) {
        unsafe {
            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() || WindowFromPoint(pt) != self.hwnd {
                return;
            }
            if !ScreenToClient(self.hwnd, &mut pt).as_bool() {
                return;
            }
            let mut rect = RECT::default();
            if GetClientRect(self.hwnd, &mut rect).is_err() {
                return;
            }
            if pt.x < rect.left || pt.x >= rect.right || pt.y < rect.top || pt.y >= rect.bottom {
                return;
            }
            SetCursor(Some(self.cursor_for(view, (pt.x, pt.y))));
        }
    }

    fn clear_focus_now_or_later(&self) {
        if let Ok(mut slot) = self.session.try_borrow_mut() {
            self.clear_focus_pending.set(false);
            if let Some(s) = slot.as_mut()
                && s.view.clear_focus()
            {
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                }
            }
        } else {
            self.clear_focus_pending.set(true);
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn on_focus_clearing_message(&self, msg: u32) {
        if clears_focus_message(msg) {
            self.clear_focus_now_or_later();
            if msg == WM_KILLFOCUS {
                self.release_scroll_capture();
            }
        }
    }

    fn release_scroll_capture(&self) {
        let mut released = false;
        if let Ok(mut slot) = self.session.try_borrow_mut()
            && let Some(s) = slot.as_mut()
        {
            released = s.view.cancel_drag();
        }
        unsafe {
            if windows::Win32::UI::Input::KeyboardAndMouse::GetCapture() == self.hwnd {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            }
        }
        if released {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn with_session<T>(&self, f: impl FnOnce(&mut Session) -> Result<T>) -> Result<T> {
        let mut slot = self.session.borrow_mut();
        f(slot.as_mut().ok_or("missing history session")?)
    }

    fn dispatch(&self, mut msg: MSG, interactive: bool) -> Result<()> {
        if self.text_key(&mut msg)? {
            return Ok(());
        }
        if msg.hwnd == self.hwnd
            && interactive
            && matches!(
                msg.message,
                WM_KEYDOWN
                    | WM_CHAR
                    | WM_MOUSEMOVE
                    | WM_LBUTTONDOWN
                    | WM_LBUTTONUP
                    | WM_LBUTTONDBLCLK
                    | WM_RBUTTONDOWN
                    | WM_RBUTTONUP
                    | WM_MBUTTONDOWN
                    | WM_MOUSEWHEEL
                    | WM_MOUSEHWHEEL
                    | 0x02a3
            )
        {
            let changed = match self.input(&msg) {
                Ok(redraw) => redraw,
                Err(e) => {
                    log::recovered(format!("history action: {e}"));
                    self.with_session(|s| {
                        s.view.notify("Action failed");
                        Ok(())
                    })?;
                    true
                }
            };
            if msg.message == WM_KEYDOWN
                && !changed
                && self
                    .session
                    .try_borrow()
                    .is_ok_and(|slot| slot.as_ref().is_some_and(|s| s.view.search.focused))
            {
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            self.service(if changed { SIZE_CHANGED } else { 0 })?;
        } else {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }

    fn input(&self, msg: &MSG) -> Result<bool> {
        if matches!(
            msg.message,
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONUP
        ) {
            if self.text.borrow().is_some() && msg.message == WM_LBUTTONDOWN {
                let p = (
                    msg.lParam.0 as i16 as i32,
                    (msg.lParam.0 >> 16) as i16 as i32,
                );
                if self.with_session(|s| {
                    Ok(matches!(
                        s.view.button_at(p),
                        Some(super::Action::Copy | super::Action::CopyPath | super::Action::Save)
                    ))
                })? {
                    self.with_session(|s| {
                        s.view.clear_focus();
                        s.view.notify("Finish the edit first");
                        Ok(())
                    })?;
                    return Ok(true);
                }
            }
            if !self.finish_draft()? {
                return Ok(true);
            }
        }
        let redraw = self.with_session(|s| s.input(msg))?;
        while let Some(command) = self.with_session(|s| Ok(s.actions.command.take()))? {
            if matches!(command, Command::Pick) {
                let shared = self.with_session(|s| Ok(s.shared.clone()))?;
                let (tx, rx) = std::sync::mpsc::channel();
                let req = super::picker::PickRequest {
                    editor_hwnd: self.hwnd.0 as isize,
                    reply: tx,
                };
                if shared.request_pick(req).is_ok() {
                    self.with_session(|s| {
                        s.actions.pick_rx = Some(rx);
                        Ok(())
                    })?;
                } else {
                    self.with_session(|s| {
                        s.view.notify("Cannot pick color right now");
                        Ok(())
                    })?;
                }
                continue;
            }
            if let Command::Menu(key) = command {
                let (edited, can_perm, share_enabled, has_active_share) =
                    self.with_session(|s| {
                        let edited = s.view.docs.get(&key).is_some_and(|d| !d.doc.0.is_empty());
                        let can_perm = s.can_make_permanent(key);
                        let has_share = crate::share::ShareRecord::load(&s.folder, key)
                            .is_some_and(|r| !r.deleted);
                        s.view.shared_keys.insert(key, has_share);
                        Ok((edited, can_perm, s.view.share_enabled(), has_share))
                    })?;
                self.modal.set(true);
                let _modal = ModalGuard(&self.modal);
                let picked =
                    actions::menu(self.hwnd, edited, can_perm, share_enabled, has_active_share)?;
                drop(_modal);
                if let Some(action) = picked {
                    self.with_session(|s| s.menu_action(key, action))?;
                }
                continue;
            }
            let (folder, shared) =
                self.with_session(|s| Ok((s.folder.clone(), s.shared.clone())))?;
            let (tx, rx) = std::sync::mpsc::channel();
            let owner = self.hwnd.0 as isize;
            match command {
                Command::Menu(_) | Command::Pick => unreachable!(),
                Command::CopyPath(key) => {
                    let snapshot = self
                        .with_session(|s| Ok(actions::CopyPathSnapshot::current(&s.view, key)))?;
                    let state = shared.clone();
                    shared.spawn("Screenz copy path", move || {
                        let mut clip = crate::clipboard::WinClipboard {
                            owner: HWND(owner as _),
                        };
                        let msg = actions::copy_path_for_snapshot(
                            &folder,
                            key,
                            &snapshot,
                            Some(&state),
                            crate::history::flat::COPY_PATH_WAIT_LIMIT,
                            &mut clip,
                        );
                        state.complete(tx, msg);
                    })?;
                }
                Command::Copy(key, generation) => {
                    let source = match self.with_session(|s| Ok(action_source_or_notice(s, key)))? {
                        Ok(src) => src,
                        Err(msg) => {
                            self.with_session(|s| {
                                s.view.notify(msg);
                                Ok(())
                            })?;
                            continue;
                        }
                    };
                    let state = shared.clone();
                    shared.spawn("Screenz copy", move || {
                        if let Err(e) = actions::copy(&folder, key, source)
                            .and_then(|item| state.request_copy(generation, item, tx.clone()))
                        {
                            log::recovered(format!("history copy: {e}"));
                            state.complete(tx, "Copy failed");
                        }
                    })?;
                }
                Command::Save(key, stamp, last) => {
                    let source = match self.with_session(|s| Ok(action_source_or_notice(s, key)))? {
                        Ok(src) => src,
                        Err(msg) => {
                            self.with_session(|s| {
                                s.view.notify(msg);
                                Ok(())
                            })?;
                            continue;
                        }
                    };
                    self.modal.set(true);
                    let _modal = ModalGuard(&self.modal);
                    let chosen = actions::choose(self.hwnd, &stamp, &last)?;
                    drop(_modal);
                    let Some((path, format)) = chosen else {
                        continue;
                    };
                    if let Some(parent) = path.parent() {
                        self.with_session(|s| {
                            s.last = parent.to_owned();
                            Ok(())
                        })?;
                    }
                    let state = shared.clone();
                    shared.spawn("Screenz export", move || {
                        let message = actions::save(&folder, key, &path, format, source)
                            .unwrap_or_else(|e| {
                                log::record(format!("history export: {e}"));
                                actions::save_failure(e.as_ref())
                            });
                        state.complete(tx, message);
                    })?;
                }
                Command::Delete(key) => {
                    let active_share = match prepare_delete_share_record(&shared, &folder, key) {
                        Ok(rec) => rec,
                        Err(msg) => {
                            self.with_session(|s| {
                                s.view.notify(msg);
                                Ok(())
                            })?;
                            continue;
                        }
                    };
                    if shared.changed.load(Ordering::Acquire) {
                        self.with_session(Session::refresh)?;
                    }
                    let share_choice = if let Some(ref rec) = active_share {
                        self.modal.set(true);
                        let _modal = ModalGuard(&self.modal);
                        let choice = crate::share::confirm_delete_shared_link(self.hwnd, rec);
                        drop(_modal);
                        if choice == crate::share::DeleteSharedChoice::Cancel {
                            continue;
                        }
                        Some((choice, rec.clone()))
                    } else {
                        None
                    };
                    let share_cfg = crate::share::active_config();
                    let state = shared.clone();
                    shared.spawn("Screenz recycle", move || {
                        let message = actions::run_delete_with_cancel(&state, &folder, key, || {
                            if let Some((choice, rec)) = share_choice {
                                match choice {
                                    crate::share::DeleteSharedChoice::DeleteRemoteAndLocal => {
                                        if let Err(e) =
                                            actions::delete_share(&folder, key, &share_cfg)
                                        {
                                            log::record(format!(
                                                "history delete remote share: {e}"
                                            ));
                                            return Ok("Delete link failed · item kept");
                                        }
                                    }
                                    crate::share::DeleteSharedChoice::KeepRemoteDeleteLocal => {
                                        if let Err(e) = crate::share::record_ledger(&rec) {
                                            log::record(format!(
                                                "history preserve share handle before recycle: {e}"
                                            ));
                                            return Ok("Could not save link handle · item kept");
                                        }
                                    }
                                    crate::share::DeleteSharedChoice::Cancel => return Ok(""),
                                }
                            }
                            Apartment::new(COINIT_APARTMENTTHREADED)
                                .and_then(|_com| actions::recycle(HWND(owner as _), &folder, key))
                        })
                        .unwrap_or_else(|e| {
                            log::record(format!("history delete: {e}"));
                            "Delete failed"
                        });
                        if message.is_empty() {
                            return;
                        }
                        if matches!(
                            message,
                            "Delete link failed · item kept"
                                | "Could not save link handle · item kept"
                        ) {
                            state.complete(tx, message);
                            return;
                        }
                        state.changed.store(true, Ordering::Release);
                        let _ = state.post(&state.window, CHANGED);
                        state.complete(tx, message);
                    })?;
                }
                Command::Share(key) => {
                    if crate::policy::current().disable_sharing {
                        self.with_session(|s| {
                            s.view.notify(crate::policy::SHARING_DISABLED_MESSAGE);
                            Ok(())
                        })?;
                        continue;
                    }
                    let cfg = crate::share::active_config();
                    if !cfg.configured() {
                        self.with_session(|s| {
                            s.view.notify("Configure S3 / R2 in Settings > Sharing");
                            Ok(())
                        })?;
                        continue;
                    }
                    if !cfg.is_confirmed() {
                        self.modal.set(true);
                        let _modal = ModalGuard(&self.modal);
                        let ok = crate::share::confirm_first_use(self.hwnd, &cfg);
                        drop(_modal);
                        if !ok {
                            continue;
                        }
                        let tab_hwnd = HWND(shared.tab.load(Ordering::Acquire) as _);
                        crate::share::request_confirm_destination(
                            tab_hwnd,
                            &cfg.endpoint,
                            &cfg.bucket,
                        );
                    }
                    let source = match self.with_session(|s| Ok(action_source_or_notice(s, key)))? {
                        Ok(src) => src,
                        Err(msg) => {
                            self.with_session(|s| {
                                s.view.notify(msg);
                                Ok(())
                            })?;
                            continue;
                        }
                    };
                    let expected_seq = crate::clipboard::sequence_number();
                    let state = shared.clone();
                    self.with_session(|s| {
                        s.view.shared_keys.remove(&key);
                        s.view.notify("Sharing…");
                        Ok(())
                    })?;
                    shared.spawn("Screenz share", move || {
                        let message = match actions::share(
                            HWND(owner as _),
                            &folder,
                            key,
                            source,
                            &cfg,
                            expected_seq,
                        ) {
                            Ok(m) => m,
                            Err(e) => {
                                let text = e.to_string();
                                log::record(format!("history share: {text}"));
                                if text == crate::policy::SHARING_DISABLED_MESSAGE {
                                    crate::policy::SHARING_DISABLED_MESSAGE
                                } else if text.contains("25 MiB") {
                                    "Too large (>25 MiB) · use Save as"
                                } else {
                                    "Share failed · check Settings"
                                }
                            }
                        };
                        state.changed.store(true, Ordering::Release);
                        let _ = state.post(&state.window, CHANGED);
                        state.complete(tx, message);
                    })?;
                }
                Command::DeleteShare(key) => {
                    let cfg = crate::share::active_config();
                    let state = shared.clone();
                    self.with_session(|s| {
                        s.view.shared_keys.remove(&key);
                        s.view.notify("Deleting shared link…");
                        Ok(())
                    })?;
                    shared.spawn("Screenz share delete", move || {
                        let message =
                            actions::delete_share(&folder, key, &cfg).unwrap_or_else(|e| {
                                log::record(format!("history delete share: {e}"));
                                "Delete link failed"
                            });
                        state.changed.store(true, Ordering::Release);
                        let _ = state.post(&state.window, CHANGED);
                        state.complete(tx, message);
                    })?;
                }
                Command::MakePermanent(key) => {
                    let can_perm = self.with_session(|s| Ok(s.can_make_permanent(key)))?;
                    if !can_perm {
                        self.with_session(|s| {
                            s.view.notify("Edits still saving · try again");
                            Ok(())
                        })?;
                        continue;
                    }
                    let has_active_share =
                        crate::share::ShareRecord::load(&folder, key).is_some_and(|r| !r.deleted);
                    self.modal.set(true);
                    let _modal = ModalGuard(&self.modal);
                    let confirmed = actions::confirm_make_permanent(self.hwnd, has_active_share);
                    drop(_modal);
                    if !confirmed {
                        continue;
                    }
                    let state = shared.clone();
                    self.with_session(|s| {
                        start_permanent_job_with_spawner(s, key, |ptx| {
                            shared.spawn("Screenz permanent", move || {
                                let message = match crate::history::permanent::make_edits_permanent(
                                    &state, &folder, key, None,
                                ) {
                                    Ok(outcome) => {
                                        let notice = outcome.notice();
                                        let _ = ptx.send(Ok(outcome));
                                        notice
                                    }
                                    Err(e) => {
                                        log::record(format!("history make edits permanent: {e}"));
                                        let _ = ptx.send(Err(()));
                                        e.notice
                                    }
                                };
                                // Do NOT post CHANGED ahead of DONE: apply_permanent_completed runs refresh()
                                // while preserving selection and editor state across key changes and search filters.
                                state.complete(tx, message);
                            })
                        })
                    })?;
                }
            }
            self.with_session(|s| {
                s.actions.response = Some(rx);
                Ok(())
            })?;
        }
        Ok(redraw)
    }

    fn service(&self, msg: u32) -> Result<()> {
        const PAINT: u32 = 1;
        const RECEIVE: u32 = 2;
        const REFRESH: u32 = 4;
        const CANCEL: u32 = 8;
        const EXPIRE: u32 = 16;
        const FINISH: u32 = 32;
        const PICK: u32 = 64;
        const OCR: u32 = 128;
        self.pending.set(
            self.pending.get()
                | match msg {
                    DONE => FINISH,
                    PICK_DONE => PICK,
                    DECODED => RECEIVE,
                    CHANGED => REFRESH,
                    OCR_UPDATED => OCR,
                    LOST => CANCEL,
                    WM_TIMER => EXPIRE,
                    0 => 0,
                    _ => PAINT,
                },
        );
        let Ok(mut slot) = self.session.try_borrow_mut() else {
            return Ok(());
        };
        let Some(s) = slot.as_mut() else {
            return Ok(());
        };
        while self.pending.get() != 0 || self.clear_focus_pending.get() {
            let bits = self.pending.replace(0);
            let mut redraw = bits & PAINT != 0;
            if self.clear_focus_pending.replace(false) && s.view.clear_focus() {
                redraw = true;
            }
            if bits & FINISH != 0
                && let Some(rx) = &s.actions.response
                && let Ok(message) = rx.try_recv()
            {
                s.actions.response = None;
                handle_permanent_finish(s);
                s.view.clear_focus();
                if self.close_after_action.replace(false) && completes_stored_close(message) {
                    unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))? };
                }
                s.view.notify(message);
                redraw = true;
            }
            if bits & PICK != 0
                && let Some(rx) = &s.actions.pick_rx
                && let Ok(outcome) = rx.try_recv()
            {
                s.actions.pick_rx = None;
                match outcome {
                    super::picker::PickOutcome::Picked { rgb, copied } => {
                        if let Some(e) = &mut s.view.editor {
                            e.last_picked = Some(rgb);
                            e.color_panel = Some(super::picker::ColorPanel::new(rgb, copied));
                        }
                    }
                    super::picker::PickOutcome::Cancelled => {}
                    super::picker::PickOutcome::Failed(msg) => {
                        s.view.notify(msg);
                    }
                }
                redraw = true;
            }
            if bits & CANCEL != 0 && s.view.cancel_drag() {
                redraw = true;
            }
            if bits & RECEIVE != 0 {
                redraw |= s.receive();
            }
            if bits & REFRESH != 0 && s.shared.changed.load(Ordering::Acquire) {
                if let Err(e) = s.refresh() {
                    log::recovered(format!("history refresh: {e}"));
                    s.view.notify("Refresh failed");
                }
                redraw = true;
            }
            if bits & OCR != 0 {
                redraw |= s.sync_ocr();
            }
            if bits & EXPIRE != 0 {
                let now = Instant::now();
                if s.view.notice_deadline().is_some_and(|t| now >= t) {
                    s.view.notice = None;
                    redraw = true;
                }
                if let Some(e) = &mut s.view.editor
                    && let Some(panel) = &mut e.color_panel
                    && panel.expire(now)
                {
                    redraw = true;
                }
            }
            redraw |= s.advance_saves();
            let panel_deadline = s
                .view
                .editor
                .as_ref()
                .and_then(|e| e.color_panel.as_ref())
                .and_then(super::picker::ColorPanel::next_deadline);
            self.timer(
                s.view
                    .notice_deadline()
                    .into_iter()
                    .chain(s.view.saves.deadline())
                    .chain(panel_deadline)
                    .min(),
            )?;
            if redraw {
                self.draw(s)?;
            }
        }
        Ok(())
    }

    fn timer(&self, deadline: Option<Instant>) -> Result<()> {
        if self.notice_deadline.get() == deadline {
            return Ok(());
        }
        unsafe {
            if let Some(t) = deadline {
                let ms = t
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .max(1) as u32;
                if SetTimer(Some(self.hwnd), 1, ms, None) == 0 {
                    return Err("history timer".into());
                }
            } else {
                let _ = KillTimer(Some(self.hwnd), 1);
            }
        }
        self.notice_deadline.set(deadline);
        Ok(())
    }

    fn draw(&self, s: &mut Session) -> Result<()> {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                s.view.warning_painted(false);
                return Ok(());
            }
            let mut r = RECT::default();
            GetClientRect(self.hwnd, &mut r)?;
            let (w, h) = (r.right, r.bottom);
            if !drawable(w, h) {
                s.view.warning_painted(false);
                return Ok(());
            }
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let Ok(mut slot) = self.frame.try_borrow_mut() else {
                let _ = PostMessageW(Some(self.hwnd), SIZE_CHANGED, WPARAM(0), LPARAM(0));
                return Ok(());
            };
            if slot.as_ref().is_none_or(|f| f.w != w || f.h != h) || s.view.grid.dpi != dpi {
                if s.view.grid.dpi != dpi
                    && let Some(e) = &s.view.editor
                {
                    e.backing.borrow_mut().take();
                }
                *slot = Some(Surface::new(w, h)?);
                s.view.grid.layout(w, h, dpi);
                if s.view
                    .scroll_drag
                    .is_some_and(|d| s.view.scrollbar(d.axis).is_none())
                {
                    s.end_scroll_drag(false);
                }
            }
            s.view.sync(&mut s.loader, &s.shared, &s.folder);
            if let Some(key) = s.view.grid.key() {
                if s.view.canvas.is_some() {
                    s.view.search.ensure_doc_loaded(&s.folder, key);
                }
                s.view.shared_keys.entry(key).or_insert_with(|| {
                    crate::share::ShareRecord::load(&s.folder, key).is_some_and(|r| !r.deleted)
                });
            }
            if let Some(frame) = slot.as_mut() {
                frame.draw(&s.view);
            }
            let dirty = slot.as_ref().and_then(|f| f.damage).map(|r| RECT {
                left: r.x,
                top: r.y,
                right: r.right(),
                bottom: r.bottom(),
            });
            if let Some(r) = slot.as_ref().and_then(|f| f.header_damage) {
                let header = RECT {
                    left: r.x,
                    top: r.y,
                    right: r.right(),
                    bottom: r.bottom(),
                };
                let _ = InvalidateRect(Some(self.hwnd), Some(&header), false);
            }
            drop(slot);
            self.update_text(&s.view)?;
            self.refresh_cursor(&s.view);
            let _ = InvalidateRect(
                Some(self.hwnd),
                dirty.as_ref().map(std::ptr::from_ref),
                false,
            );
            if UpdateWindow(self.hwnd).as_bool()
                && s.view.notice.is_some()
                && IsWindowVisible(self.hwnd).as_bool()
            {
                s.view.warning_painted(true);
            }
        }
        Ok(())
    }

    fn finish(&self, settings: &Path) -> Result<()> {
        let text = self.commit_text();
        let mut s = self.session.take().ok_or("missing session")?;
        let saved = s.drain_edits();
        text?;
        saved?;
        self.remember(settings, &s.last)
    }

    fn remember(&self, path: &Path, last: &Path) -> Result<()> {
        let mut p = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        unsafe { GetWindowPlacement(self.hwnd, &mut p)? };
        let r = p.rcNormalPosition;
        fs::write(
            path,
            format!(
                "{},{},{},{}\n{}",
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                last.display()
            ),
        )?;
        Ok(())
    }
}

pub(super) fn action_source_or_notice(
    s: &Session,
    key: super::Key,
) -> std::result::Result<actions::Source, &'static str> {
    match actions::Source::current(&s.view, &s.folder, key) {
        Ok(src) => {
            if s.shared.permanent.is_active(key.ticks)
                || s.actions
                    .permanent_in_flight
                    .is_some_and(|k| k.ticks == key.ticks)
            {
                let disk = super::editor::load(&s.folder, key);
                if disk.damaged || !disk.doc.0.is_empty() {
                    return Err(s
                        .permanent_block_notice(key)
                        .unwrap_or("Making edits permanent…"));
                }
            }
            Ok(src)
        }
        Err(_) => Err(s.permanent_block_notice(key).unwrap_or("Action failed")),
    }
}

pub(super) fn prepare_delete_share_record(
    shared: &Arc<Shared>,
    folder: &Folder,
    key: super::Key,
) -> std::result::Result<Option<crate::share::ShareRecord>, &'static str> {
    if shared.permanent.is_active(key.ticks) {
        return Err(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING);
    }
    if folder.has_permanent_pending(key.ticks) {
        let _ = crate::history::permanent::recover_permanent_pending_for_ticks(
            shared, folder, key.ticks, None,
        );
        if folder.has_permanent_pending(key.ticks) {
            return Err(actions::DELETE_BLOCKED_BY_PERMANENT_PENDING);
        }
    }
    Ok(crate::share::ShareRecord::load(folder, key).filter(|r| !r.deleted))
}

pub(super) fn start_permanent_job_with_spawner<F>(
    s: &mut Session,
    key: super::Key,
    spawn: F,
) -> Result<()>
where
    F: FnOnce(
        std::sync::mpsc::Sender<
            std::result::Result<crate::history::permanent::PermanentOutcome, ()>,
        >,
    ) -> Result<()>,
{
    let (ptx, prx) = std::sync::mpsc::channel();
    s.actions.permanent_rx = Some(prx);
    s.actions.permanent_in_flight = Some(key);
    s.view.saves.pending.remove(&key);
    s.view.notify("Making edits permanent…");
    if let Err(e) = spawn(ptx) {
        s.actions.permanent_rx = None;
        s.actions.permanent_in_flight = None;
        return Err(e);
    }
    Ok(())
}

pub(super) fn handle_permanent_finish(s: &mut Session) {
    let finished_key = s.actions.permanent_in_flight.take();
    if let Some(prx) = s.actions.permanent_rx.take() {
        match prx.try_recv() {
            Ok(Ok(outcome)) => s.apply_permanent_completed(outcome),
            _ => {
                if let Some(k) = finished_key {
                    s.apply_permanent_failed(k);
                }
            }
        }
    } else if let Some(k) = finished_key {
        s.apply_permanent_failed(k);
    }
}

fn show_history(window: &Window, no_activate: bool) -> Result<RECT> {
    let hwnd = window.hwnd;
    unsafe {
        let how = if no_activate {
            SW_SHOWNOACTIVATE
        } else if IsIconic(hwnd).as_bool() {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(hwnd, how);
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, how);
        }
        if MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL).is_invalid() {
            let r = placement("")?;
            // placement already uses physical pixels at the destination DPI.
            window.restoring.set(true);
            let moved = SetWindowPos(
                hwnd,
                None,
                r.x,
                r.y,
                r.w,
                r.h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            window.restoring.set(false);
            moved?;
        }
        let mut rect = RECT::default();
        GetWindowRect(hwnd, &mut rect)?;
        if !no_activate && !cfg!(test) {
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(rect)
    }
}

pub fn run(
    path: PathBuf,
    shared: &Arc<Shared>,
    hotkey: String,
    mut probe: Option<&mut Probe>,
) -> Result<()> {
    let started = Instant::now();
    shared.changed.store(false, Ordering::Release);
    shared
        .flat
        .request_backfill(shared, path.clone(), std::time::Duration::ZERO);
    let session = shared.session.clone();
    let index_path = path.clone();
    let scan_job = std::thread::Builder::new()
        .name("Screenz index".into())
        .spawn(move || {
            let load = || -> Result<_> {
                let mut folder = Folder::open(&index_path)?;
                folder.session = session;
                let mut grid = super::layout::Grid::default();
                grid.update(folder.scan()?);
                Ok((folder, grid))
            };
            load().map_err(|e| e.to_string())
        })?;
    let settings = path.with_file_name("history-window.txt");
    let state = if probe.is_none() {
        fs::read_to_string(&settings).unwrap_or_default()
    } else {
        String::new()
    };
    let window = Window::new(placement(&state)?)?;
    let hwnd = window.hwnd;
    shared.window.store(hwnd.0 as isize, Ordering::Release);
    if shared.stopping.load(Ordering::Acquire) {
        return Ok(());
    }
    #[cfg(test)]
    let phase = || started.elapsed().as_secs_f64() * 1000.;
    #[cfg(test)]
    let create = phase();
    let (folder, mut grid) = scan_job
        .join()
        .map_err(|_| "history index thread stopped")??;
    let search_enabled = shared.ocr.search_active();
    grid.search_bar = search_enabled;
    let all_keys: Vec<_> = grid.items.iter().map(|i| i.key).collect();
    let (done, total) = shared.ocr.progress();
    let reading = (search_enabled && total > 0 && done < total).then_some((done, total));
    let battery_saver_paused = search_enabled && shared.ocr.battery_saver_paused();
    let unread_errors = if search_enabled {
        shared.ocr.retain_failed_keys(&all_keys)
    } else {
        0
    };
    let index_loader = if search_enabled && !all_keys.is_empty() {
        super::search::IndexLoader::spawn(path.clone(), all_keys.clone(), hwnd).ok()
    } else {
        None
    };
    let s = Session {
        last_mark_delete: None,
        hwnd,
        folder: Arc::new(folder),
        actions: super::Actions {
            index_loader,
            ..Default::default()
        },
        shared: shared.clone(),
        view: View {
            grid,
            search: super::search::SearchState {
                enabled: search_enabled,
                all_keys,
                reading,
                battery_saver_paused,
                unread_errors,
                ..Default::default()
            },
            empty: if hotkey.is_empty() {
                "Use Capture region to make a capture.".into()
            } else {
                format!("Press {hotkey} to capture a region.")
            },
            ..Default::default()
        },
        loader: Loader::with_shared(path, hwnd, Some(shared.clone()))?,
        last: PathBuf::from(state.lines().nth(1).unwrap_or_default()),
    };
    #[cfg(test)]
    let scan = phase();
    let mut s = s;
    s.open_pending();
    window.session.replace(Some(s));
    window.service(SIZE_CHANGED)?;
    window.service(CHANGED)?;
    #[cfg(test)]
    let draw = phase();
    let no_activate = probe.is_some();
    #[cfg(test)]
    let no_activate = no_activate && !probe.as_ref().unwrap().hidden_start;
    let r = show_history(&window, no_activate)?;
    unsafe {
        let _ = UpdateWindow(hwnd);
    }
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let count = window.with_session(|s| Ok(s.view.grid.items.len()))?;
    log::record(format!(
        "history visible={visible} rect=({},{},{},{}) items={count}",
        r.left, r.top, r.right, r.bottom
    ));
    if let Some(p) = probe.as_deref_mut() {
        #[cfg(test)]
        {
            p.visible = visible;
        }
        p.first_ms = started.elapsed().as_secs_f64() * 1000.;
        #[cfg(test)]
        println!(
            "create {create:.2}, scan {:.2}, draw {:.2}, show {:.2}",
            scan - create,
            draw - scan,
            p.first_ms - draw
        );
    }
    let _com = Apartment::new(COINIT_APARTMENTTHREADED)?;
    let mut msg = MSG::default();
    loop {
        let status = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if status < 0 {
            return Err(windows::core::Error::from_thread().into());
        }
        if status == 0 {
            break;
        }
        window.dispatch(msg, probe.is_none())?;
        if let Some(p) = probe.as_deref_mut() {
            let slot = window.session.borrow();
            let s = slot.as_ref().ok_or("missing session")?;
            if started.elapsed().as_secs() > 5 {
                return Err("history probe timeout".into());
            }
            if s.view.thumbs.len() == s.view.grid.visible().count() {
                if s.view.thumbs.values().any(Option::is_none) {
                    return Err("preview decode failed".into());
                }
                p.loaded_ms = started.elapsed().as_secs_f64() * 1000.;
                #[cfg(test)]
                {
                    p.memory = memory();
                }
                break;
            }
        }
    }
    if probe.is_none() {
        window.finish(&settings)?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "launched by history_hidden_start with a hidden startup flag"]
    fn hidden_start_child() {
        use windows::Win32::System::Threading::*;
        let mut info = STARTUPINFOW::default();
        unsafe {
            GetStartupInfoW(&mut info);
        }
        if !info.dwFlags.contains(STARTF_USESHOWWINDOW)
            || info.wShowWindow != SW_HIDE.0 as u16
            || !std::env::args().any(|a| a == "library::window::tests::hidden_start_child")
        {
            return;
        }
        screenz_win::enable_per_monitor_dpi_v2().unwrap();
        let tmp = crate::history::files::Temp::new();
        let shared = Arc::new(Shared::default());
        let mut probe = Probe {
            hidden_start: true,
            ..Default::default()
        };
        run(tmp.0.clone(), &shared, String::new(), Some(&mut probe)).unwrap();
        drop(tmp);
        if !probe.visible {
            std::process::exit(74);
        }
        let w = Window::new(Area::new(50000, 400, 800, 600)).unwrap();
        unsafe {
            SendMessageW(w.hwnd, FRONT, None, None);
            assert!(IsWindowVisible(w.hwnd).as_bool());
            assert!(!MonitorFromWindow(w.hwnd, MONITOR_DEFAULTTONULL).is_invalid());
            let expected = placement("").unwrap();
            let mut actual = RECT::default();
            GetWindowRect(w.hwnd, &mut actual).unwrap();
            if (actual.right - actual.left, actual.bottom - actual.top) != (expected.w, expected.h)
            {
                std::process::exit(75);
            }
        }
        drop(w);
        std::process::exit(73);
    }

    #[test]
    #[ignore = "needs a visible window on a real display"]
    fn history_hidden_start() -> Result<()> {
        use windows::{Win32::System::Threading::*, core::PWSTR};
        let exe = std::env::current_exe()?;
        let mut command: Vec<_> = format!(
            r#""{}" --exact library::window::tests::hidden_start_child --ignored --nocapture"#,
            exe.display()
        )
        .encode_utf16()
        .chain([0])
        .collect();
        let si = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            dwFlags: STARTF_USESHOWWINDOW,
            wShowWindow: SW_HIDE.0 as u16,
            ..Default::default()
        };
        let mut child = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                None,
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NO_WINDOW,
                None,
                None,
                &si,
                &mut child,
            )?;
            CloseHandle(child.hThread)?;
            let waited = WaitForSingleObject(child.hProcess, 10000);
            let mut code = 0;
            GetExitCodeProcess(child.hProcess, &mut code)?;
            CloseHandle(child.hProcess)?;
            assert_eq!(waited, WAIT_OBJECT_0);
            assert_eq!(code, 73, "hidden start failed");
        }
        Ok(())
    }

    #[test]
    fn skip_empty_client_until_restored() {
        for (w, h) in [(0, 100), (10, 0), (0, 0)] {
            assert!(!drawable(w, h));
        }
        assert!(drawable(1, 1));
    }
    #[test]
    fn nested_dispatch_refreshes_and_decodes_without_idle_timer() {
        use crate::history::{
            codec::Codec,
            files::{Key, Temp},
        };
        let d = Temp::new();
        let win = Window::new(Area::new(0, 0, 800, 600)).unwrap();
        let shared = Arc::new(Shared::default());
        shared.window.store(win.hwnd.0 as isize, Ordering::Release);
        let folder = Folder::open(&d.0).unwrap();
        let key = Key {
            ticks: 133000000000000000,
            width: 10,
            height: 10,
        };
        folder
            .save(
                key,
                &screenz_core::Bgra8Image::new_zeroed(10, 10).unwrap(),
                &Codec::new().unwrap(),
                u64::MAX,
            )
            .unwrap();
        win.session.replace(Some(Session {
            last_mark_delete: None,
            hwnd: win.hwnd,
            folder: Arc::new(folder),
            actions: Default::default(),
            shared: shared.clone(),
            view: View::default(),
            loader: Loader::new(d.0.clone(), win.hwnd).unwrap(),
            last: Default::default(),
        }));
        shared.changed.store(true, Ordering::Release);
        shared.post(&shared.window, CHANGED).unwrap();
        let end = Instant::now() + std::time::Duration::from_secs(3);
        let mut msg = MSG::default();
        while win
            .session
            .borrow()
            .as_ref()
            .unwrap()
            .view
            .thumbs
            .is_empty()
        {
            assert!(Instant::now() < end);
            unsafe {
                if PeekMessageW(&mut msg, Some(win.hwnd), 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                } else {
                    std::thread::yield_now();
                }
            }
        }
        assert!(win.session.borrow().as_ref().unwrap().view.thumbs[&key].is_some());
        assert!(win.notice_deadline.get().is_none());
        win.session.borrow_mut().as_mut().unwrap().view.notice = Some(("Test", Instant::now()));
        win.service(SIZE_CHANGED).unwrap();
        assert!(win.notice_deadline.get().is_some());
        unsafe {
            SendMessageW(win.hwnd, WM_TIMER, Some(WPARAM(1)), None);
        }
        assert!(win.notice_deadline.get().is_none());
        win.with_session(|s| {
            s.menu_action(
                Key {
                    ticks: key.ticks + 1,
                    ..key
                },
                super::super::layout::Action::Delete,
            )?;
            assert!(s.actions.command.is_none());
            Ok(())
        })
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        win.session.borrow_mut().as_mut().unwrap().actions.response = Some(rx);
        unsafe {
            SendMessageW(win.hwnd, WM_CLOSE, None, None);
        }
        assert!(win.close_after_action.get());
        shared.complete(tx, "Save failed");
        unsafe {
            SendMessageW(win.hwnd, DONE, None, None);
        }
        assert!(!win.closing.get());
        assert!(!win.close_after_action.get());
        win.closing.set(true);
        shared.requested.store(true, Ordering::Release);
        unsafe {
            SendMessageW(win.hwnd, FRONT, None, None);
        }
        assert!(shared.requested.load(Ordering::Acquire));
    }
    #[test]
    fn missing_monitor_clamps_position_and_size() {
        assert_eq!(
            clamp_window(
                Area::new(2440, 30, 3000, 2000),
                Area::new(-1280, 0, 1280, 960)
            ),
            Area::new(-1280, 0, 1280, 960)
        );
    }

    #[test]
    fn titlebar_xbuttons_and_sysmenu_clear_focus_and_busy_dpichanged_defers() {
        let dir = crate::history::files::Temp::new();
        let win = Window::new(Area::new(-31000, -31000, 720, 480)).unwrap();
        let shared = Arc::new(Shared::default());
        let folder = Arc::new(Folder::open(&dir.0).unwrap());
        let loader = Loader::new(dir.0.clone(), win.hwnd).unwrap();
        *win.session.borrow_mut() = Some(Session {
            last_mark_delete: None,
            actions: Default::default(),
            hwnd: win.hwnd,
            folder,
            shared,
            view: View::default(),
            loader,
            last: dir.0.clone(),
        });

        // Title bar press, X1/X2 press, and Alt+Space menu messages clear button focus.
        for (msg, wp) in [
            (WM_XBUTTONDOWN, WPARAM((1usize) << 16)),
            (WM_XBUTTONDOWN, WPARAM((2usize) << 16)),
            (WM_NCXBUTTONDOWN, WPARAM((1usize) << 16)),
            (WM_ENTERMENULOOP, WPARAM(0)),
            (WM_INITMENUPOPUP, WPARAM(0)),
        ] {
            win.session.borrow_mut().as_mut().unwrap().view.focus =
                Some(super::super::layout::Action::Delete);
            unsafe {
                let _ = proc(win.hwnd, msg, wp, LPARAM(0));
            }
            assert_eq!(
                win.session.borrow().as_ref().unwrap().view.focus,
                None,
                "message 0x{msg:x} did not clear button focus"
            );
        }
        // Title-bar press (WM_NCLBUTTONDOWN) and Alt+Space menu (WM_SYSCOMMAND) enter blocking OS
        // modal loops inside DefWindowProcW, so verify via the shared proc handler and route.
        for msg in [WM_NCLBUTTONDOWN, WM_SYSCOMMAND] {
            assert!(clears_focus_message(msg));
            win.session.borrow_mut().as_mut().unwrap().view.focus =
                Some(super::super::layout::Action::Delete);
            win.on_focus_clearing_message(msg);
            assert_eq!(win.session.borrow().as_ref().unwrap().view.focus, None);
        }

        // WM_DPICHANGED while frame is mutably borrowed does not panic, posts DPI_CHANGED,
        // and clears the cached frame once the borrow is released.
        *win.frame.borrow_mut() = Some(Surface::new(32, 32).unwrap());
        win.restoring.set(true);
        {
            let _busy = win.frame.borrow_mut();
            let rect = RECT {
                left: -31000,
                top: -31000,
                right: -30280,
                bottom: -30520,
            };
            unsafe {
                let _ = proc(
                    win.hwnd,
                    WM_DPICHANGED,
                    WPARAM(144 | (144 << 16)),
                    LPARAM((&raw const rect) as isize),
                );
            }
        }
        assert!(win.frame.borrow().is_some());
        let mut saw_dpi_retry = false;
        let mut m = MSG::default();
        while unsafe { PeekMessageW(&mut m, Some(win.hwnd), 0, 0, PM_REMOVE) }.as_bool() {
            if m.message == DPI_CHANGED {
                saw_dpi_retry = true;
                unsafe {
                    let _ = proc(win.hwnd, m.message, m.wParam, m.lParam);
                }
            }
        }
        assert!(saw_dpi_retry);
        assert!(win.frame.borrow().is_none());
    }

    #[test]
    fn interrupted_scrollbar_drag_releases_window_capture_and_clears_hover() {
        use crate::history::{
            codec::Codec,
            files::{Key, Temp, utc_now},
        };
        use crate::library::canvas::Canvas;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, VK_ESCAPE, VK_RIGHT};

        let _status = crate::update::set_status_for_test(Default::default());
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let now = utc_now();
        let small_img = screenz_core::Bgra8Image::new_zeroed(10, 10).unwrap();
        let mut keys = Vec::new();
        for i in 0..2u64 {
            let k = Key {
                ticks: now - i * 600_000_000,
                width: 10,
                height: 10,
            };
            folder.save(k, &small_img, &codec, u64::MAX).unwrap();
            keys.push(k);
        }

        let big_img = Arc::new({
            let mut im = screenz_core::Bgra8Image::new_zeroed(2400, 3200).unwrap();
            for px in im.pixels_mut().as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            im
        });

        let win = Window::new(Area::new(-31000, -31000, 1040, 700)).unwrap();
        assert!(!unsafe { IsWindowVisible(win.hwnd) }.as_bool());
        let shared = Arc::new(Shared::default());
        let loader = Loader::new(dir.0.clone(), win.hwnd).unwrap();
        let mut view = View::default();
        view.grid.layout(1040, 700, 96);
        view.grid.update(keys.clone());
        *win.session.borrow_mut() = Some(Session {
            last_mark_delete: None,
            actions: Default::default(),
            hwnd: win.hwnd,
            folder: Arc::new(folder),
            shared: shared.clone(),
            view,
            loader,
            last: dir.0.clone(),
        });

        let lparam = |x: i32, y: i32| LPARAM(((y as u16 as isize) << 16) | (x as u16 as isize));
        let start_thumb_drag = |win: &Window, big: &Arc<screenz_core::Bgra8Image>| {
            win.with_session(|s| {
                s.view.grid.layout(1040, 700, 96);
                let k = s.view.grid.key().unwrap();
                s.view.large = Some((k, Some(big.clone())));
                s.view.canvas = Some(Canvas {
                    actual: true,
                    ..Default::default()
                });
                let bar = s.view.scrollbars().0.unwrap();
                let pt = (bar.thumb_hit().x + 2, bar.thumb_hit().y + 2);
                let down = MSG {
                    hwnd: win.hwnd,
                    message: WM_LBUTTONDOWN,
                    lParam: lparam(pt.0, pt.1),
                    ..Default::default()
                };
                assert!(s.route_with_mods(&down, false, false)?);
                assert!(s.view.scroll_drag.is_some());
                assert_eq!(unsafe { GetCapture() }, win.hwnd);
                Ok(pt)
            })
            .unwrap()
        };
        let send_button_up = |win: &Window, pt: (i32, i32)| {
            win.with_session(|s| {
                let up = MSG {
                    hwnd: win.hwnd,
                    message: WM_LBUTTONUP,
                    lParam: lparam(pt.0, pt.1),
                    ..Default::default()
                };
                let _ = s.route_with_mods(&up, false, false)?;
                Ok(())
            })
            .unwrap();
        };

        // 1. Right key interrupts thumb drag -> capture must not remain on our window.
        let pt = start_thumb_drag(&win, &big_img);
        win.with_session(|s| {
            let msg = MSG {
                hwnd: win.hwnd,
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_RIGHT.0 as usize),
                ..Default::default()
            };
            assert!(s.route_with_mods(&msg, false, false)?);
            Ok(())
        })
        .unwrap();
        send_button_up(&win, pt);
        assert_ne!(
            unsafe { GetCapture() },
            win.hwnd,
            "capture leaked after Right key"
        );

        // 2. Esc key interrupts thumb drag -> capture must not remain.
        let pt = start_thumb_drag(&win, &big_img);
        win.with_session(|s| {
            let msg = MSG {
                hwnd: win.hwnd,
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_ESCAPE.0 as usize),
                ..Default::default()
            };
            assert!(s.route_with_mods(&msg, false, false)?);
            Ok(())
        })
        .unwrap();
        send_button_up(&win, pt);
        assert_ne!(
            unsafe { GetCapture() },
            win.hwnd,
            "capture leaked after Esc key"
        );

        // 3. New capture (open_pending) interrupts thumb drag -> capture must not remain.
        let pt = start_thumb_drag(&win, &big_img);
        let other = keys[1];
        *shared.show.lock().unwrap() = Some(other);
        win.with_session(|s| {
            s.open_pending();
            Ok(())
        })
        .unwrap();
        send_button_up(&win, pt);
        assert_ne!(
            unsafe { GetCapture() },
            win.hwnd,
            "capture leaked after new capture"
        );

        // 4. Bar disappears during resize before WM_MOUSEMOVE -> capture must not remain.
        let pt = start_thumb_drag(&win, &big_img);
        win.with_session(|s| {
            // Shrink image to fit viewport so scrollbar disappears mid-drag.
            let k = s.view.grid.key().unwrap();
            s.view.large = Some((k, Some(Arc::new(small_img.clone()))));
            let mv = MSG {
                hwnd: win.hwnd,
                message: WM_MOUSEMOVE,
                lParam: lparam(pt.0, pt.1 + 20),
                ..Default::default()
            };
            let _ = s.route_with_mods(&mv, false, false)?;
            Ok(())
        })
        .unwrap();
        send_button_up(&win, pt);
        assert_ne!(
            unsafe { GetCapture() },
            win.hwnd,
            "capture leaked when bar disappeared"
        );

        // 5. Focus lost via Window::proc (WM_KILLFOCUS) -> capture released and scroll_hover cleared.
        let pt = start_thumb_drag(&win, &big_img);
        unsafe {
            let _ = proc(win.hwnd, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
        }
        send_button_up(&win, pt);
        assert_ne!(
            unsafe { GetCapture() },
            win.hwnd,
            "capture leaked after WM_KILLFOCUS"
        );
        assert_eq!(
            win.session.borrow().as_ref().unwrap().view.scroll_hover,
            None,
            "scroll_hover must be cleared on lost capture/focus"
        );

        // 6. Delete of the current item (Session::refresh) interrupts thumb drag -> drag cleared & capture released.
        let pt = start_thumb_drag(&win, &big_img);
        let current = win
            .session
            .borrow()
            .as_ref()
            .unwrap()
            .view
            .grid
            .key()
            .unwrap();
        let _ = fs::remove_file(dir.0.join(current.name(false)));
        let _ = fs::remove_file(dir.0.join(current.name(true)));
        win.with_session(|s| s.refresh()).unwrap();
        assert!(
            win.session
                .borrow()
                .as_ref()
                .unwrap()
                .view
                .scroll_drag
                .is_none(),
            "scroll_drag must clear when item is deleted on refresh"
        );
        send_button_up(&win, pt);
        assert_ne!(
            unsafe { GetCapture() },
            win.hwnd,
            "capture leaked after item delete"
        );

        // 7. WM_CAPTURECHANGED via Window::proc clears scroll_drag and scroll_hover.
        let pt = start_thumb_drag(&win, &big_img);
        unsafe {
            let _ = proc(win.hwnd, WM_CAPTURECHANGED, WPARAM(0), LPARAM(0));
        }
        assert!(
            win.session
                .borrow()
                .as_ref()
                .unwrap()
                .view
                .scroll_drag
                .is_none()
        );
        assert_eq!(
            win.session.borrow().as_ref().unwrap().view.scroll_hover,
            None
        );
        send_button_up(&win, pt);
        assert_ne!(unsafe { GetCapture() }, win.hwnd);

        // 8. Stray capture with no active drag is released by WM_LBUTTONUP.
        unsafe {
            windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(win.hwnd);
        }
        assert_eq!(unsafe { GetCapture() }, win.hwnd);
        send_button_up(&win, pt);
        assert_ne!(
            unsafe { GetCapture() },
            win.hwnd,
            "WM_LBUTTONUP must release stray capture"
        );

        // 9. Running picture drag keeps its capture when an unrelated scroll reset runs.
        win.with_session(|s| {
            let area = s.view.canvas_area();
            let k = s.view.grid.key().unwrap();
            s.view.large = Some((k, Some(big_img.clone())));
            s.view.canvas = Some(Canvas {
                actual: true,
                ..Default::default()
            });
            let drag_pt = (area.x + 80, area.y + 80);
            let down = MSG {
                hwnd: win.hwnd,
                message: WM_LBUTTONDOWN,
                lParam: lparam(drag_pt.0, drag_pt.1),
                ..Default::default()
            };
            assert!(s.route_with_mods(&down, false, false)?);
            assert!(s.view.canvas.as_ref().unwrap().drag.is_some());
            assert_eq!(unsafe { GetCapture() }, win.hwnd);
            s.end_scroll_drag(false);
            assert_eq!(
                unsafe { GetCapture() },
                win.hwnd,
                "active picture drag must keep capture"
            );
            Ok(())
        })
        .unwrap();
        send_button_up(&win, pt);
        assert_ne!(unsafe { GetCapture() }, win.hwnd);
    }
}

#[cfg(test)]
mod arrow_tests;

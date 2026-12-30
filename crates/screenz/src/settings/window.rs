use super::*;
use crate::{
    geometry::scaled,
    history::codec::Apartment,
    library::{layout::Area, paint::Surface},
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::PathBuf,
};
use windows::{
    Win32::{
        Graphics::{Dwm::*, Gdi::*},
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{
            Controls::{DRAWITEMSTRUCT, Dialogs::*, ODS_FOCUS, ODS_SELECTED},
            HiDpi::*,
            Input::KeyboardAndMouse::*,
            Shell::*,
        },
    },
    core::{HSTRING, w},
};
pub(super) const FRONT: u32 = WM_APP + 115;
const PRESS: u32 = WM_APP + 112;
const REFLOW: u32 = WM_APP + 113;
struct Frame {
    surface: Surface,
    areas: Vec<(Area, i32, bool)>,
    dpi: u32,
}
struct DialogGuard<'a>(&'a Cell<bool>);
impl<'a> DialogGuard<'a> {
    fn enter(flag: &'a Cell<bool>) -> Self {
        flag.set(true);
        Self(flag)
    }
}
impl Drop for DialogGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
#[cfg(test)]
type DialogHook = Box<dyn FnMut(HWND)>;
struct Host {
    h: HWND,
    state: RefCell<Window>,
    frame: RefCell<Option<Frame>>,
    needs_fit: Cell<bool>,
    needs_clamp: Cell<bool>,
    needs_redraw: Cell<bool>,
    needs_refresh: Cell<bool>,
    reflow_posted: Cell<bool>,
    pending_dpi: Cell<Option<u32>>,
    pending_suggested: Cell<Option<RECT>>,
    pending_press: RefCell<VecDeque<usize>>,
    in_size_move: Cell<bool>,
    in_dialog: Cell<bool>,
    uncorrectable_fit: Cell<Option<(i32, i32, u32)>>,
    #[cfg(test)]
    fit_count: Cell<usize>,
    #[cfg(test)]
    work_override: Cell<Option<RECT>>,
    #[cfg(test)]
    dialog_hook: RefCell<Option<DialogHook>>,
}
impl Drop for Host {
    fn drop(&mut self) {
        super::RECORD.store(0, Ordering::Release);
        unsafe {
            SetWindowLongPtrW(self.h, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.h);
        }
        self.frame.take();
    }
}
impl Host {
    fn current_focus(&self, win: &Window) -> usize {
        let focused = unsafe { GetFocus() };
        win.controls
            .iter()
            .position(|&c| c == focused)
            .unwrap_or(win.model.page)
    }

    fn target_work_area(&self, suggested: Option<RECT>) -> Result<RECT> {
        #[cfg(test)]
        if let Some(work) = self.work_override.get() {
            return Ok(work);
        }
        unsafe {
            let monitor = match suggested {
                Some(r) => MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST),
                None => MonitorFromWindow(self.h, MONITOR_DEFAULTTONEAREST),
            };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info).ok()?;
            Ok(info.rcWork)
        }
    }

    fn finish_draw_outside_borrow(&self, focus_hwnd: Option<HWND>) {
        unsafe {
            if let Some(target) = focus_hwnd
                && GetForegroundWindow() == self.h
            {
                let _ = SetFocus(Some(target));
            }
            let _ = RedrawWindow(
                Some(self.h),
                None,
                None,
                RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_NOERASE,
            );
        }
    }

    fn draw_focused(&self, focus: usize) -> Result<()> {
        let target = {
            let mut win = self.state.borrow_mut();
            win.draw(focus, &self.frame)?
        };
        self.finish_draw_outside_borrow(target);
        self.flush_visuals();
        Ok(())
    }

    fn client_mismatch_needs_fit(&self, win: &Window) -> bool {
        if !win.client_size_mismatch() {
            self.uncorrectable_fit.set(None);
            return false;
        }
        let mut r = RECT::default();
        if unsafe { GetClientRect(self.h, &mut r) }.is_err() {
            return false;
        }
        self.uncorrectable_fit.get() != Some((r.right, r.bottom, win.dpi))
    }

    fn apply_fit_and_draw(&self, dpi: u32, suggested: Option<RECT>, clamp_pos: bool) {
        if unsafe { IsIconic(self.h).as_bool() } {
            self.needs_fit.set(true);
            self.pending_dpi.set(Some(dpi));
            if suggested.is_some() {
                self.pending_suggested.set(suggested);
            }
            return;
        }
        #[cfg(test)]
        self.fit_count.set(self.fit_count.get() + 1);
        let work = match self.target_work_area(suggested) {
            Ok(w) => w,
            Err(_) => return,
        };
        let pos_plan = {
            let Ok(mut win) = self.state.try_borrow_mut() else {
                self.needs_fit.set(true);
                self.pending_dpi.set(Some(dpi));
                self.pending_suggested.set(suggested);
                return;
            };
            win.fit_plan(dpi, work, suggested, clamp_pos)
        };
        if let Ok(Some(mv)) = pos_plan {
            let _ = unsafe { SetWindowPos(self.h, None, mv.x, mv.y, mv.w, mv.h, mv.flags) };
        }
        let target = {
            let Ok(mut win) = self.state.try_borrow_mut() else {
                self.needs_redraw.set(true);
                return;
            };
            let focus = self.current_focus(&win);
            win.draw(focus, &self.frame).ok().flatten()
        };
        self.finish_draw_outside_borrow(target);
        if let Ok(win) = self.state.try_borrow() {
            let mut r = RECT::default();
            if unsafe { GetClientRect(self.h, &mut r) }.is_ok() {
                if r.right != scaled(W, win.dpi) || r.bottom != scaled(H, win.dpi) {
                    self.uncorrectable_fit
                        .set(Some((r.right, r.bottom, win.dpi)));
                } else {
                    self.uncorrectable_fit.set(None);
                }
            }
        }
    }

    fn handle_dpi_changed(&self, dpi: u32, suggested: RECT) {
        self.uncorrectable_fit.set(None);
        if unsafe { IsIconic(self.h).as_bool() } {
            self.needs_fit.set(true);
            self.needs_clamp.set(true);
            self.pending_dpi.set(Some(dpi));
            self.pending_suggested.set(None);
            return;
        }
        if self.state.try_borrow_mut().is_ok() {
            self.needs_fit.set(false);
            self.needs_clamp.set(false);
            self.needs_redraw.set(false);
            self.pending_dpi.set(None);
            self.pending_suggested.set(None);
            self.apply_fit_and_draw(dpi, Some(suggested), false);
            self.flush_visuals();
        } else {
            self.needs_fit.set(true);
            self.pending_dpi.set(Some(dpi));
            self.pending_suggested.set(Some(suggested));
            if !self.reflow_posted.replace(true) {
                unsafe {
                    let _ = PostMessageW(Some(self.h), REFLOW, WPARAM(dpi as usize), LPARAM(0));
                }
            }
        }
    }

    fn handle_reflow(&self, posted_dpi: u32) {
        self.reflow_posted.set(false);
        self.uncorrectable_fit.set(None);
        if unsafe { IsIconic(self.h).as_bool() } {
            self.needs_fit.set(true);
            if posted_dpi >= 48 {
                self.pending_dpi.set(Some(posted_dpi));
            }
            return;
        }
        if let Ok(win) = self.state.try_borrow() {
            let needs_work = self.needs_fit.get()
                || self.pending_dpi.get().is_some()
                || self.pending_suggested.get().is_some()
                || (posted_dpi >= 48 && posted_dpi != win.dpi)
                || self.client_mismatch_needs_fit(&win);
            drop(win);
            if !needs_work {
                return;
            }
            let dpi = self
                .pending_dpi
                .take()
                .or_else(|| (posted_dpi >= 48).then_some(posted_dpi))
                .unwrap_or_else(|| unsafe { GetDpiForWindow(self.h).max(96) });
            let suggested = self.pending_suggested.take();
            let clamp = self.needs_clamp.replace(false) && !self.in_size_move.get();
            self.needs_fit.set(false);
            self.needs_redraw.set(false);
            self.apply_fit_and_draw(dpi, suggested, clamp);
            self.flush_visuals();
        } else {
            self.needs_fit.set(true);
            if posted_dpi >= 48 {
                self.pending_dpi.set(Some(posted_dpi));
            }
        }
    }

    fn handle_redraw(&self) {
        if unsafe { IsIconic(self.h).as_bool() } {
            self.needs_redraw.set(true);
            return;
        }
        let mismatch = match self.state.try_borrow() {
            Ok(win) => self.client_mismatch_needs_fit(&win),
            Err(_) => {
                self.needs_redraw.set(true);
                return;
            }
        };
        self.needs_redraw.set(false);
        if self.needs_fit.replace(false) || mismatch {
            let dpi = self
                .pending_dpi
                .take()
                .unwrap_or_else(|| unsafe { GetDpiForWindow(self.h).max(96) });
            let suggested = self.pending_suggested.take();
            let clamp = self.needs_clamp.replace(false) && !self.in_size_move.get();
            self.apply_fit_and_draw(dpi, suggested, clamp);
        } else {
            let target = {
                let Ok(mut win) = self.state.try_borrow_mut() else {
                    self.needs_redraw.set(true);
                    return;
                };
                win.model.data.policy = crate::policy::cached();
                let focus = self.current_focus(&win);
                win.draw(focus, &self.frame).ok().flatten()
            };
            self.finish_draw_outside_borrow(target);
        }
        self.flush_visuals();
    }

    fn flush_visuals(&self) {
        if unsafe { IsIconic(self.h).as_bool() } {
            return;
        }
        for _ in 0..2 {
            let mismatch = match self.state.try_borrow() {
                Ok(win) => self.client_mismatch_needs_fit(&win),
                Err(_) => return,
            };
            let wants_fit = self.needs_fit.replace(false) || mismatch;
            let wants_redraw = self.needs_redraw.replace(false);
            if wants_fit {
                let dpi = self
                    .pending_dpi
                    .take()
                    .unwrap_or_else(|| unsafe { GetDpiForWindow(self.h).max(96) });
                let suggested = self.pending_suggested.take();
                let clamp = self.needs_clamp.replace(false) && !self.in_size_move.get();
                self.apply_fit_and_draw(dpi, suggested, clamp);
            } else if wants_redraw {
                let target = {
                    let Ok(mut win) = self.state.try_borrow_mut() else {
                        self.needs_redraw.set(true);
                        return;
                    };
                    let focus = self.current_focus(&win);
                    win.draw(focus, &self.frame).ok().flatten()
                };
                self.finish_draw_outside_borrow(target);
            } else {
                break;
            }
        }
    }

    fn queue_press(&self, idx: usize) {
        if self.in_dialog.get() {
            return;
        }
        if let Ok(mut q) = self.pending_press.try_borrow_mut() {
            q.push_back(idx);
        }
    }

    fn pop_press(&self) -> Option<usize> {
        self.pending_press.try_borrow_mut().ok()?.pop_front()
    }

    fn drain_presses(&self, focus: usize) -> Result<()> {
        while let Some(i) = self.pop_press() {
            let item_action = {
                let win = self.state.borrow();
                win.model
                    .page()
                    .items
                    .get(i)
                    .filter(|item| !item.disabled)
                    .map(|item| item.action)
            };
            if let Some(act) = item_action {
                let res = self.run_action(act);
                if let Err(e) = res {
                    self.state.borrow_mut().model.notice = e.to_string();
                }
                self.flush_visuals();
                let target_focus = if matches!(act, Nav(_)) {
                    self.state.borrow().model.page
                } else {
                    focus
                };
                self.draw_focused(target_focus)?;
            }
        }
        Ok(())
    }

    fn run_test_dialog_hook(&self) -> bool {
        #[cfg(test)]
        {
            let hook = self
                .dialog_hook
                .try_borrow_mut()
                .ok()
                .and_then(|mut s| s.take());
            if let Some(mut f) = hook {
                f(self.h);
                if let Ok(mut slot) = self.dialog_hook.try_borrow_mut() {
                    *slot = Some(f);
                }
                return true;
            }
        }
        false
    }

    fn confirm_limit(&self, count: usize) -> bool {
        let _dlg = DialogGuard::enter(&self.in_dialog);
        if self.run_test_dialog_hook() {
            return false;
        }
        unsafe {
            MessageBoxW(
                Some(self.h),
                &HSTRING::from(format!(
                    "This limit removes {count} capture(s), oldest first. Continue?"
                )),
                w!("Screenz History"),
                MB_YESNO | MB_DEFBUTTON2,
            ) == IDYES
        }
    }

    fn apply(&self, next: Config, restore: bool, preview: bool) -> Result<()> {
        self.submit(next, restore, preview, None)
    }

    fn submit(
        &self,
        mut next: Config,
        restore: bool,
        preview: bool,
        action: Option<Action>,
    ) -> Result<()> {
        let (current, shared, tab) = {
            let win = self.state.borrow();
            (
                win.model.data.c.clone(),
                win.model.data.shared.clone(),
                win.tab,
            )
        };
        let Some(mut plan) = history::plan(
            &current,
            &mut next,
            restore,
            action == Some(Review),
            &shared,
            || crate::history::files::Folder::open(&crate::history::directory()?),
            |count| self.confirm_limit(count),
        )?
        else {
            self.flush_visuals();
            return Ok(());
        };
        self.flush_visuals();
        let note = std::mem::take(&mut plan.note);
        let (tx, rx) = mpsc::channel();
        // An active selection or scroll session defers changes until the pump is idle.
        let (accepted, start) = mpsc::sync_channel(0);
        let sent = self
            .state
            .borrow()
            .tx
            .send(Request {
                accepted,
                old: current,
                retry: matches!(action, Some(Record(_))),
                plan,
                next,
                restore,
                preview,
                reply: tx,
            })
            .map_err(|_| "Screenz is closing");
        sent?;
        unsafe {
            PostMessageW(
                Some(HWND(tab as _)),
                crate::tab::APPLY,
                WPARAM(0),
                LPARAM(0),
            )?
        }
        start
            .recv_timeout(std::time::Duration::from_millis(400))
            .map_err(|_| "Screenz is busy. Try again after capture.")?;
        let (data, error) = rx.recv()?;
        let page = {
            let mut win = self.state.borrow_mut();
            win.model.data = data;
            win.model.page
        };
        let repair = if !cfg!(test) && (page == 4 || !error.is_empty()) {
            Some(Config::needs_repair(&crate::config::path(
                "APPDATA",
                "config.txt",
            )?))
        } else {
            None
        };
        let mut win = self.state.borrow_mut();
        if let Some(repair) = repair {
            win.model.data.repair = repair;
        }
        win.model.notice = if error.is_empty() { note } else { error };
        Ok(())
    }

    fn refresh_if_needed(&self) -> bool {
        if unsafe { IsIconic(self.h).as_bool() } {
            return false;
        }
        if !self.needs_refresh.replace(false) {
            return false;
        }
        let c = self.state.borrow().model.data.c.clone();
        let applied = self.apply(c, false, false);
        if let Err(e) = applied {
            self.state.borrow_mut().model.notice = e.to_string();
        }
        true
    }

    fn run_action(&self, id: Action) -> Result<()> {
        let policy = crate::policy::current();
        if let Ok(mut win) = self.state.try_borrow_mut() {
            win.model.data.policy = policy.clone();
        }
        if policy.disable_sharing
            && matches!(
                id,
                ShareEnable
                    | ShareTest
                    | ShareEndpoint
                    | ShareRegion
                    | ShareBucket
                    | SharePrefix
                    | SharePublicUrl
                    | SharePathStyle
                    | ShareAccessKey
                    | ShareSecretKey
                    | ShareSaveKeys
                    | ShareViewerHtml
                    | ShareFooter
                    | ShareCaptureAuto
                    | ShareRecordKey
            )
        {
            return Err(crate::policy::SHARING_DISABLED_MESSAGE.into());
        }
        if policy.agent_server_disabled() && id == McpEnable {
            return Err(crate::policy::AGENT_SERVER_DISABLED_MESSAGE.into());
        }
        if policy.disable_update_check && matches!(id, AutoCheck | Check | Install) {
            return Err(crate::policy::UPDATES_MANAGED_MESSAGE.into());
        }
        // Run modal dialogs and shell launches outside any held RefCell borrow on `self.state`.
        match id {
            Folder => {
                let chosen = {
                    let _dlg = DialogGuard::enter(&self.in_dialog);
                    if self.run_test_dialog_hook() {
                        None
                    } else {
                        folder(self.h)?
                    }
                };
                self.flush_visuals();
                let mut c = {
                    let mut win = self.state.borrow_mut();
                    win.cancel();
                    win.model.data.c.clone()
                };
                if let Some(path) = chosen {
                    c.after.folder = path;
                }
                self.apply(c, false, false)
            }
            Color(i) => {
                let mut target = {
                    let win = self.state.borrow();
                    let c = &win.model.data.c;
                    match i {
                        0 => c.colors.body,
                        1 => c.colors.region,
                        _ => c.colors.scroll,
                    }
                };
                let before = target;
                {
                    let _dlg = DialogGuard::enter(&self.in_dialog);
                    if !self.run_test_dialog_hook() {
                        choose_color(self.h, &mut target);
                    }
                }
                self.flush_visuals();
                let mut c = {
                    let mut win = self.state.borrow_mut();
                    win.cancel();
                    win.model.data.c.clone()
                };
                match i {
                    0 => c.colors.body = target,
                    1 => c.colors.region = target,
                    _ => {
                        c.colors.scroll = target;
                        if target != before {
                            c.colors.scroll_symbol =
                                crate::config::contrast_symbol(c.colors.scroll);
                        }
                    }
                }
                self.apply(c, false, false)
            }
            Check => crate::update::request(crate::update::CHECK),
            Install => crate::update::request_with(crate::update::INSTALL, 1),
            OpenFolder => {
                self.state.borrow_mut().cancel();
                let dir = crate::history::directory()?;
                let _guard = crate::history::files::Folder::open(&dir)?;
                open_folder(dir)
            }
            Logs => {
                self.state.borrow_mut().cancel();
                open_folder(crate::config::path("LOCALAPPDATA", "")?)
            }
            OpenLicense => {
                self.state.borrow_mut().cancel();
                open_gpl_license(self.h)
            }
            SourceCode => {
                self.state.borrow_mut().cancel();
                open_source_code(self.h)
            }
            OpenHelpPage => {
                self.state.borrow_mut().cancel();
                open_help_page(self.h)
            }
            ReportBug => {
                self.state.borrow_mut().cancel();
                open_bug_report(self.h)
            }
            Licenses => {
                self.state.borrow_mut().cancel();
                open_licenses(self.h)
            }
            CopyCliPath => {
                self.state.borrow_mut().cancel();
                let path = cli_path()?;
                #[cfg(not(test))]
                crate::clipboard::write_unicode_text(self.h, &path.to_string_lossy())?;
                #[cfg(test)]
                let _ = path;
                self.state.borrow_mut().model.notice = "Command line path copied.".into();
                Ok(())
            }
            CopyMcpCommand => {
                self.state.borrow_mut().cancel();
                let cmd = mcp_setup_command()?;
                #[cfg(not(test))]
                crate::clipboard::write_unicode_text(self.h, &cmd)?;
                #[cfg(test)]
                let _ = cmd;
                self.state.borrow_mut().model.notice = "MCP setup command copied.".into();
                Ok(())
            }
            ShowWelcome => {
                let tab = {
                    let mut win = self.state.borrow_mut();
                    win.cancel();
                    win.tab
                };
                if tab != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(tab as _)),
                            crate::tab::WELCOME,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                Ok(())
            }
            ShareTest => {
                let (cfg, note_slot, hwnd_raw) = {
                    let mut win = self.state.borrow_mut();
                    win.cancel();
                    if let Ok(mut n) = win.model.share_test_note.lock() {
                        *n = "Testing connection…".to_owned();
                    }
                    (
                        win.model.data.c.share.clone(),
                        win.model.share_test_note.clone(),
                        self.h.0 as isize,
                    )
                };
                #[cfg(not(test))]
                {
                    let _ = std::thread::Builder::new()
                        .name("Screenz share test".into())
                        .spawn(move || {
                            let msg = match crate::share::worker::client_test_connection(&cfg) {
                                Ok(res) => match res.warning {
                                    Some(w) => format!("{} {w}", res.message),
                                    None => res.message,
                                },
                                Err(e) => format!("Test failed: {e}"),
                            };
                            if let Ok(mut n) = note_slot.lock() {
                                *n = msg;
                            }
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(hwnd_raw as _)),
                                    crate::update::REDRAW,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        });
                }
                #[cfg(test)]
                {
                    let _ = (cfg, note_slot, hwnd_raw);
                }
                Ok(())
            }
            ShareSaveKeys => {
                let (ak, sk, has_saved) = {
                    let mut win = self.state.borrow_mut();
                    win.cancel();
                    let ak = std::mem::take(&mut win.model.share_draft_ak);
                    let sk = std::mem::take(&mut win.model.share_draft_sk);
                    let has_saved = win.model.share_cred_hint.is_some();
                    (ak, sk, has_saved)
                };
                if ak.trim().is_empty() && sk.is_empty() && has_saved {
                    let confirmed = {
                        let _guard = DialogGuard::enter(&self.in_dialog);
                        confirm_clear_keys(self.h)
                    };
                    if !confirmed {
                        return Ok(());
                    }
                    #[cfg(not(test))]
                    crate::share::worker::client_clear_creds()?;
                    let mut win = self.state.borrow_mut();
                    win.model.share_cred_hint = None;
                    win.model.notice = "Saved access keys cleared.".into();
                } else {
                    if ak.trim().is_empty() || sk.is_empty() {
                        let mut win = self.state.borrow_mut();
                        win.model.share_draft_ak = ak;
                        win.model.share_draft_sk = sk;
                        return Err("Enter both Access Key ID and Secret Key first.".into());
                    }
                    #[cfg(not(test))]
                    let hint = crate::share::worker::client_save_creds(ak.trim(), sk.as_str())?;
                    #[cfg(test)]
                    let hint = crate::share::s3::Credentials {
                        access_key_id: ak.trim().to_owned(),
                        secret_access_key: sk.clone(),
                    }
                    .hint();
                    drop(sk);
                    let mut win = self.state.borrow_mut();
                    win.model.share_cred_hint = Some(hint);
                    win.model.share_cred_loaded = true;
                    win.model.notice = "Access keys encrypted and saved via Windows DPAPI.".into();
                }
                Ok(())
            }
            ShareCaptureAuto => {
                let mut c = {
                    let mut win = self.state.borrow_mut();
                    win.cancel();
                    win.model.data.c.clone()
                };
                if c.share.capture_and_share {
                    c.share.capture_and_share = false;
                    return self.apply(c, false, false);
                }
                if c.share.endpoint.trim().is_empty() || c.share.bucket.trim().is_empty() {
                    return Err(
                        "Set Endpoint URL and Bucket before enabling Capture and share.".into(),
                    );
                }
                if !c.share.is_auto_share_confirmed() {
                    let ok = {
                        let _guard = DialogGuard::enter(&self.in_dialog);
                        crate::share::confirm_auto_share(self.h, &c.share)
                    };
                    if !ok {
                        return Ok(());
                    }
                    c.share.mark_auto_share_confirmed();
                }
                c.share.capture_and_share = true;
                self.apply(c, false, false)
            }
            ShareRecordKey => {
                let mut win = self.state.borrow_mut();
                win.cancel();
                win.model.editing = Some((id, "Press keys…".into()));
                win.model.notice = "Esc cancels. Backspace clears.".into();
                super::RECORD.store(win.h.0 as isize, Ordering::Release);
                Ok(())
            }
            Record(i) => {
                let (has_conflict, c) = {
                    let mut win = self.state.borrow_mut();
                    win.cancel();
                    (win.model.data.conflicts[i], win.model.data.c.clone())
                };
                if has_conflict {
                    self.submit(c, false, false, Some(id))?;
                    let resolved = !self.state.borrow().model.data.conflicts[i];
                    if resolved {
                        self.state.borrow_mut().model.notice = "Shortcut registered.".into();
                        return Ok(());
                    }
                }
                let mut win = self.state.borrow_mut();
                win.model.editing = Some((id, "Press keys…".into()));
                win.model.notice = "Esc cancels. Backspace clears.".into();
                super::RECORD.store(win.h.0 as isize, Ordering::Release);
                Ok(())
            }
            _ => {
                let pending = {
                    let mut win = self.state.borrow_mut();
                    win.prepare_action(id)?
                };
                if let Some(sub) = pending {
                    self.submit(sub.next, sub.restore, sub.preview, sub.action)?;
                }
                self.flush_visuals();
                Ok(())
            }
        }
    }

    fn handle_char(&self, ch: char) -> bool {
        let mut win = self.state.borrow_mut();
        let Some((act, text)) = &mut win.model.editing else {
            return false;
        };
        if !is_text_edit_action(*act) {
            return false;
        }
        if ch.is_control() {
            return false;
        }
        if text.len() < 256 {
            text.push(ch);
        }
        true
    }

    fn handle_key(&self, code: u16, mods: [bool; 4]) -> Result<bool> {
        let outcome = {
            let mut win = self.state.borrow_mut();
            win.prepare_key(code, mods)?
        };
        match outcome {
            KeyOutcome::Unhandled => Ok(false),
            KeyOutcome::Handled => Ok(true),
            KeyOutcome::Submit(next, preview, review) => {
                self.submit(*next, false, preview, review)?;
                Ok(true)
            }
        }
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let host = (GetWindowLongPtrW(h, GWLP_USERDATA) as *const Host).as_ref();
        match msg {
            WM_SETFOCUS => {
                if let Ok(control) = GetDlgItem(Some(h), 1) {
                    let _ = SetFocus(Some(control));
                }
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                if let Some(host) = host
                    && let Ok(slot) = host.frame.try_borrow()
                    && let Some(frame) = slot.as_ref()
                {
                    let s = &frame.surface;
                    let _ = BitBlt(dc, 0, 0, s.w, s.h, Some(s.dc), 0, 0, SRCCOPY);
                }
                let _ = EndPaint(h, &ps);
            }
            WM_DRAWITEM if lp.0 != 0 => {
                let b = &*(lp.0 as *const DRAWITEMSTRUCT);
                if let Some(host) = host
                    && let Ok(slot) = host.frame.try_borrow()
                    && let Some(f) = slot.as_ref()
                    && let Some(&(r, rad, is_dot)) = f.areas.get((b.CtlID as usize).wrapping_sub(1))
                {
                    let pressed = b.itemState.0 & ODS_SELECTED.0 != 0;
                    let focused = b.itemState.0 & ODS_FOCUS.0 != 0;
                    if (pressed || focused)
                        && let Ok(tmp) = Surface::new(r.w, r.h)
                    {
                        let _ = tmp.blit_from(&f.surface, Area::new(0, 0, r.w, r.h), r.x, r.y);
                        if pressed {
                            // Darken pixels by 8 % for the pressed state.
                            tmp.darken(0.08);
                        }
                        if focused {
                            let w = scaled(2, f.dpi).max(2) as f32;
                            if is_dot {
                                let cx = r.w as f32 * 0.5;
                                let cy = r.h as f32 * 0.5;
                                tmp.stroke_ring(
                                    cx,
                                    cy,
                                    r.w.min(r.h) as f32 * 0.5,
                                    w,
                                    crate::library::paint::FOCUS_RING,
                                );
                            } else {
                                tmp.stroke_rect(
                                    Area::new(0, 0, r.w, r.h),
                                    crate::library::paint::FOCUS_RING,
                                    rad as f32,
                                    w,
                                );
                            }
                        }
                        let _ = GdiFlush();
                        let _ = BitBlt(b.hDC, 0, 0, r.w, r.h, Some(tmp.dc), 0, 0, SRCCOPY);
                    } else {
                        let _ =
                            BitBlt(b.hDC, 0, 0, r.w, r.h, Some(f.surface.dc), r.x, r.y, SRCCOPY);
                    }
                }
                return LRESULT(1);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_COMMAND if wp.0 >> 16 == 0 => {
                let _ = PostMessageW(Some(h), PRESS, wp, lp);
            }
            PRESS => {
                if let Some(host) = host {
                    host.queue_press((wp.0 & 65535).wrapping_sub(1));
                }
            }
            WM_ENTERSIZEMOVE => {
                if let Some(host) = host {
                    host.in_size_move.set(true);
                }
            }
            WM_EXITSIZEMOVE => {
                if let Some(host) = host {
                    host.in_size_move.set(false);
                    host.uncorrectable_fit.set(None);
                    host.flush_visuals();
                }
            }
            WM_SIZE if wp.0 != SIZE_MINIMIZED as usize => {
                if let Some(host) = host {
                    host.uncorrectable_fit.set(None);
                    host.flush_visuals();
                }
            }
            WM_ACTIVATE if (wp.0 & 0xffff) != WA_INACTIVE as usize => {
                if let Some(host) = host {
                    host.flush_visuals();
                }
            }
            WM_DPICHANGED if lp.0 != 0 => {
                let dpi = ((wp.0 & 0xffff) as u32).max(96);
                let suggested = *(lp.0 as *const RECT);
                if let Some(host) = host {
                    host.handle_dpi_changed(dpi, suggested);
                } else {
                    let _ = SetWindowPos(
                        h,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                }
            }
            WM_DISPLAYCHANGE => {
                if let Some(host) = host {
                    host.needs_fit.set(true);
                    host.needs_clamp.set(true);
                    host.needs_refresh.set(true);
                    // While minimized, WM_SIZE on restore flushes once; coalesce REFLOW otherwise.
                    if !IsIconic(h).as_bool() && !host.reflow_posted.replace(true) {
                        let _ = PostMessageW(Some(h), REFLOW, WPARAM(0), LPARAM(0));
                    }
                }
            }
            REFLOW => {
                if let Some(host) = host {
                    host.handle_reflow((wp.0 & 0xffff) as u32);
                }
            }
            crate::update::REDRAW => {
                if let Some(host) = host {
                    host.handle_redraw();
                }
            }
            FRONT => {
                if let Some(host) = host
                    && let Ok(mut win) = host.state.try_borrow_mut()
                {
                    win.model.data.policy = crate::policy::current();
                    host.needs_redraw.set(true);
                }
                let popup = GetLastActivePopup(h);
                if IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let _ = SetForegroundWindow(if popup.is_invalid() { h } else { popup });
            }
            WM_CLOSE => {
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}
struct Window {
    h: HWND,
    controls: Vec<HWND>,
    dpi: u32,
    model: Model,
    tx: Latest,
    tab: isize,
}
fn effective_dpi(dpi: u32, work_w: i32, work_h: i32, dw: i32, dh: i32) -> u32 {
    dpi.min(
        ((work_w - dw).max(1) * 96 / W)
            .min((work_h - dh).max(1) * 96 / H)
            .max(48) as u32,
    )
}
fn down(k: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(k.0.into()) < 0 }
}
fn key_name(code: u16, mods: [bool; 4]) -> Option<String> {
    let mut s = String::new();
    for (enabled, prefix) in mods.into_iter().zip(["Ctrl+", "Alt+", "Shift+", "Win+"]) {
        if enabled {
            s.push_str(prefix)
        }
    }
    match VIRTUAL_KEY(code) {
        VK_SNAPSHOT => s.push_str("PrtScn"),
        VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN | VK_RWIN => return None,
        _ if (112..=135).contains(&code) => s.push_str(&format!("F{}", code - 111)),
        _ if (96..=105).contains(&code) => s.push_str(&format!("NumPad{}", code - 96)),
        _ if (48..=57).contains(&code) || (65..=90).contains(&code) => s.push(code as u8 as char),
        _ => s.push_str(&format!("VK{code}")),
    }
    Some(s)
}
fn folder(h: HWND) -> Result<Option<PathBuf>> {
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(
            FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_DONTADDTORECENT,
        )?;
        if let Err(e) = dialog.Show(Some(h)) {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Ok(None);
            }
            return Err(e.into());
        }
        let p = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let name = p.to_string();
        CoTaskMemFree(Some(p.0.cast()));
        Ok(Some(PathBuf::from(name?)))
    }
}
fn choose_color(h: HWND, color: &mut [u8; 3]) {
    let mut custom = [COLORREF(0xffffff); 16];
    let [r, g, b] = *color;
    let mut picker = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: h,
        rgbResult: COLORREF(u32::from_le_bytes([r, g, b, 0])),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    if unsafe { ChooseColorW(&mut picker) }.as_bool() {
        let [r, g, b, _] = picker.rgbResult.0.to_le_bytes();
        *color = [r, g, b]
    }
}
fn open_folder(path: PathBuf) -> Result<()> {
    std::fs::create_dir_all(&path)?;
    std::process::Command::new("explorer.exe")
        .arg(path)
        .spawn()?;
    Ok(())
}
fn installed_sibling(name: &str) -> Result<PathBuf> {
    let dir = std::env::current_exe()?
        .parent()
        .ok_or("missing program folder")?
        .to_path_buf();
    Ok(dir.join(name))
}
pub(super) fn licenses_path() -> Result<PathBuf> {
    installed_sibling("THIRD-PARTY-NOTICES.txt")
}
pub(super) fn gpl_license_path() -> Result<PathBuf> {
    installed_sibling("LICENSE")
}
pub(super) fn cli_path() -> Result<PathBuf> {
    installed_sibling("screenz-cli.exe")
}
pub(super) fn mcp_setup_command() -> Result<String> {
    let path = cli_path()?;
    Ok(format!(
        "claude mcp add --transport stdio --scope user screenz -- \"{}\" mcp",
        path.to_string_lossy()
    ))
}
pub(super) fn shorten_middle_path(path: &str, max_chars: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max_chars || max_chars < 8 {
        return path.to_owned();
    }
    let tail_budget = (max_chars - 1) * 3 / 5;
    let head_budget = (max_chars - 1) - tail_budget;
    let head: String = chars[..head_budget].iter().collect();
    let tail: String = chars[chars.len() - tail_budget..].iter().collect();
    format!("{head}…{tail}")
}
pub(super) fn cli_display_path() -> String {
    #[cfg(test)]
    let raw = r"%LOCALAPPDATA%\Programs\Screenz\screenz-cli.exe".to_string();
    #[cfg(not(test))]
    let raw = cli_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "screenz-cli.exe".into());
    shorten_middle_path(&raw, 54)
}
fn verify_licenses_file(path: &std::path::Path) -> Result<u64> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)
        .map_err(|_| "License file not found.")?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
        || meta.len() == 0
    {
        return Err("License file not found.".into());
    }
    Ok(meta.len())
}
fn open_gpl_license(h: HWND) -> Result<()> {
    #[cfg(test)]
    {
        let _ = h;
        Ok(())
    }
    #[cfg(not(test))]
    {
        let path = gpl_license_path()?;
        let len = verify_licenses_file(&path)?;
        #[cfg(feature = "setup-test")]
        if let Ok(marker) = crate::config::path("LOCALAPPDATA", "test-gpl-no-shell")
            && std::fs::remove_file(marker).is_ok()
        {
            crate::log::record(format!(
                "license open verified: {} ({len} bytes)",
                path.display()
            ));
            return Ok(());
        }
        let _ = len;
        // LICENSE has no file extension; open with System32 notepad.exe so Windows does not
        // prompt with an "Open with" dialog.
        if let Some(root) = std::env::var_os("SystemRoot") {
            let notepad = PathBuf::from(root).join("System32").join("notepad.exe");
            if notepad.is_file()
                && std::process::Command::new(&notepad)
                    .arg(&path)
                    .spawn()
                    .is_ok()
            {
                return Ok(());
            }
        }
        let res = unsafe {
            ShellExecuteW(
                Some(h),
                w!("open"),
                &HSTRING::from(path.as_os_str()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err("Could not open license file.".into());
        }
        Ok(())
    }
}
const SOURCE_REPO_URL: &str = "https://github.com/ScottN-PV/screenz";

#[cfg(test)]
thread_local! {
    static SYSTEM_INFO_READS: Cell<usize> = const { Cell::new(0) };
    static LAST_OPENED_URL: RefCell<Option<String>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn system_info_read_count_for_test() -> usize {
    SYSTEM_INFO_READS.with(Cell::get)
}

#[cfg(test)]
pub(super) fn reset_system_info_read_count_for_test() {
    SYSTEM_INFO_READS.with(|c| c.set(0));
}

#[cfg(test)]
fn last_opened_url_for_test() -> Option<String> {
    LAST_OPENED_URL.with(|u| u.borrow().clone())
}

#[cfg(test)]
fn clear_last_opened_url_for_test() {
    LAST_OPENED_URL.with(|u| *u.borrow_mut() = None);
}

fn open_https_url(h: HWND, url: &str, err_msg: &'static str) -> Result<()> {
    if !url.starts_with("https://") {
        return Err(err_msg.into());
    }
    #[cfg(test)]
    {
        let _ = h;
        LAST_OPENED_URL.with(|u| *u.borrow_mut() = Some(url.to_owned()));
        Ok(())
    }
    #[cfg(not(test))]
    {
        let res = unsafe {
            ShellExecuteW(
                Some(h),
                w!("open"),
                &HSTRING::from(url),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(err_msg.into());
        }
        Ok(())
    }
}

fn help_page_url() -> &'static str {
    screenz_core::report_url::HELP_PAGE_URL
}

fn read_reg_sz(hkey: windows::Win32::System::Registry::HKEY, name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{REG_SZ, REG_VALUE_TYPE, RegQueryValueExW};
    let wname = HSTRING::from(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    let status =
        unsafe { RegQueryValueExW(hkey, &wname, None, Some(&mut ty), None, Some(&mut len)) };
    if status != ERROR_SUCCESS || ty != REG_SZ || !(2..=512).contains(&len) {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2)];
    let mut bytes = (buf.len() * 2) as u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            &wname,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS || ty != REG_SZ {
        return None;
    }
    let units = (bytes as usize / 2).min(buf.len());
    let end = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
    let s = String::from_utf16_lossy(&buf[..end]).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn read_reg_dword(hkey: windows::Win32::System::Registry::HKEY, name: &str) -> Option<u32> {
    use windows::Win32::System::Registry::{REG_DWORD, REG_VALUE_TYPE, RegQueryValueExW};
    let wname = HSTRING::from(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut buf = [0u8; 4];
    let mut len = buf.len() as u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            &wname,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if status == ERROR_SUCCESS && ty == REG_DWORD && len == 4 {
        Some(u32::from_le_bytes(buf))
    } else {
        None
    }
}

fn read_windows_version() -> (Option<String>, Option<String>, Option<u32>) {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RegCloseKey, RegOpenKeyExW,
    };
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
            Some(0),
            KEY_READ | KEY_WOW64_64KEY,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return (None, None, None);
    }
    let display_ver =
        read_reg_sz(hkey, "DisplayVersion").or_else(|| read_reg_sz(hkey, "ReleaseId"));
    let build =
        read_reg_sz(hkey, "CurrentBuildNumber").or_else(|| read_reg_sz(hkey, "CurrentBuild"));
    let ubr = read_reg_dword(hkey, "UBR");
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    (display_ver, build, ubr)
}

fn collect_display_specs() -> Vec<screenz_core::report_url::DisplaySpec> {
    let Ok(mut monitors) = screenz_win::enumerate_monitors() else {
        return Vec::new();
    };
    monitors.sort_by_key(|m| !m.is_primary);
    monitors
        .into_iter()
        .filter_map(|m| {
            let b = m.bounds;
            if b.width == 0 || b.height == 0 {
                return None;
            }
            let mut dpi_x = 0u32;
            let mut dpi_y = 0u32;
            let dpi = unsafe {
                let hmon = MonitorFromPoint(POINT { x: b.x, y: b.y }, MONITOR_DEFAULTTONEAREST);
                if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                    && dpi_x > 0
                {
                    dpi_x
                } else {
                    GetDpiForSystem().max(96)
                }
            };
            let scale_percent = ((dpi * 100) + 48) / 96;
            Some(screenz_core::report_url::DisplaySpec {
                width: b.width,
                height: b.height,
                scale_percent: scale_percent.max(100),
            })
        })
        .collect()
}

/// Reads Windows version and display resolutions/scales on demand (only when "Report a bug" is clicked).
fn collect_os_summary() -> Option<String> {
    #[cfg(test)]
    SYSTEM_INFO_READS.with(|c| c.set(c.get() + 1));
    let (display_ver, build, ubr) = read_windows_version();
    let displays = collect_display_specs();
    screenz_core::report_url::format_os_summary(
        None,
        display_ver.as_deref(),
        build.as_deref(),
        ubr,
        &displays,
    )
}

#[cfg(test)]
fn bug_report_url_from_os(os: Option<&str>) -> String {
    screenz_core::report_url::build_bug_report_url(env!("CARGO_PKG_VERSION"), os)
}

fn bug_report_url() -> String {
    let os = collect_os_summary();
    screenz_core::report_url::build_bug_report_url(env!("CARGO_PKG_VERSION"), os.as_deref())
}

fn open_help_page(h: HWND) -> Result<()> {
    open_https_url(h, help_page_url(), "Could not open help page.")
}

fn open_bug_report(h: HWND) -> Result<()> {
    let url = bug_report_url();
    open_https_url(h, &url, "Could not open bug report form.")
}

fn open_source_code(h: HWND) -> Result<()> {
    #[cfg(all(not(test), feature = "setup-test"))]
    if let Ok(marker) = crate::config::path("LOCALAPPDATA", "test-source-no-shell")
        && std::fs::remove_file(marker).is_ok()
    {
        crate::log::record(format!("source open verified: {SOURCE_REPO_URL}"));
        return Ok(());
    }
    open_https_url(h, SOURCE_REPO_URL, "Could not open source repository.")
}
fn open_licenses(h: HWND) -> Result<()> {
    #[cfg(test)]
    {
        let _ = h;
        Ok(())
    }
    #[cfg(not(test))]
    {
        let path = licenses_path()?;
        let len = verify_licenses_file(&path)?;
        #[cfg(feature = "setup-test")]
        if let Ok(marker) = crate::config::path("LOCALAPPDATA", "test-licenses-no-shell")
            && std::fs::remove_file(marker).is_ok()
        {
            crate::log::record(format!(
                "licenses open verified: {} ({len} bytes)",
                path.display()
            ));
            return Ok(());
        }
        let _ = len;
        let res = unsafe {
            ShellExecuteW(
                Some(h),
                w!("open"),
                &HSTRING::from(path.as_os_str()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err("Could not open license file.".into());
        }
        Ok(())
    }
}
struct FitMove {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    flags: SET_WINDOW_POS_FLAGS,
}
struct PendingSubmit {
    next: Config,
    restore: bool,
    preview: bool,
    action: Option<Action>,
}
impl Window {
    fn client_size_mismatch(&self) -> bool {
        if unsafe { IsIconic(self.h).as_bool() } {
            return false;
        }
        let mut r = RECT::default();
        if unsafe { GetClientRect(self.h, &mut r) }.is_err() || r.right <= 0 || r.bottom <= 0 {
            return false;
        }
        r.right != scaled(W, self.dpi) || r.bottom != scaled(H, self.dpi)
    }

    fn fit_plan(
        &mut self,
        target_dpi: u32,
        work: RECT,
        suggested: Option<RECT>,
        clamp_pos: bool,
    ) -> Result<Option<FitMove>> {
        unsafe {
            let frame_dpi = GetDpiForWindow(self.h).max(96);
            let mut b = RECT::default();
            AdjustWindowRectExForDpi(&mut b, STYLE, false, WS_EX_APPWINDOW, frame_dpi)?;
            let (dw, dh) = (b.right - b.left, b.bottom - b.top);
            let (ww, wh) = (work.right - work.left, work.bottom - work.top);
            self.dpi = effective_dpi(target_dpi.max(48), ww, wh, dw, dh);
            let (width, height) = (scaled(W, self.dpi) + dw, scaled(H, self.dpi) + dh);
            let mut old = RECT::default();
            GetWindowRect(self.h, &mut old)?;
            let (base_x, base_y) = suggested.map_or((old.left, old.top), |r| (r.left, r.top));
            let (x, y) = if clamp_pos {
                (
                    base_x.clamp(work.left, (work.right - width).max(work.left)),
                    base_y.clamp(work.top, (work.bottom - height).max(work.top)),
                )
            } else {
                (base_x, base_y)
            };
            let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
            if !clamp_pos && suggested.is_none() {
                flags |= SWP_NOMOVE;
            }
            if old.left != x
                || old.top != y
                || (old.right - old.left) != width
                || (old.bottom - old.top) != height
            {
                Ok(Some(FitMove {
                    x,
                    y,
                    w: width,
                    h: height,
                    flags,
                }))
            } else {
                Ok(None)
            }
        }
    }

    fn draw(&mut self, focus: usize, frame_slot: &RefCell<Option<Frame>>) -> Result<Option<HWND>> {
        let p = self.model.page();
        let surface = p.paint(&self.model, self.dpi)?;
        let d = |n| scaled(n, self.dpi);
        let areas = p
            .items
            .iter()
            .map(|item| {
                let r = item.area;
                let (rad, is_dot) = match item.style {
                    draw::Style::Toggle(_) | draw::Style::Field => (d(6), false),
                    draw::Style::Dot(_) => (d(12), true),
                    _ => (d(8), false),
                };
                (Area::new(d(r.x), d(r.y), d(r.w), d(r.h)), rad, is_dot)
            })
            .collect::<Vec<_>>();
        unsafe {
            while self.controls.len() > areas.len() {
                DestroyWindow(self.controls.pop().unwrap())?
            }
            for (i, (item, &(r, _, _))) in p.items.iter().zip(&areas).enumerate() {
                let name = HSTRING::from(item.name.as_str());
                if let Some(&h) = self.controls.get(i) {
                    SetWindowTextW(h, &name)?;
                    let _ = EnableWindow(h, !item.disabled);
                    SetWindowPos(
                        h,
                        None,
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOREDRAW,
                    )?;
                } else {
                    let style = if item.disabled {
                        WS_VISIBLE | WS_CHILD | WS_DISABLED | WINDOW_STYLE(BS_OWNERDRAW as u32)
                    } else {
                        WS_VISIBLE | WS_CHILD | WS_TABSTOP | WINDOW_STYLE(BS_OWNERDRAW as u32)
                    };
                    let h = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        &name,
                        style,
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        Some(self.h),
                        Some(HMENU((i + 1) as _)),
                        None,
                        None,
                    )?;
                    self.controls.push(h);
                }
            }
            if let Ok(mut slot) = frame_slot.try_borrow_mut() {
                *slot = Some(Frame {
                    surface,
                    areas,
                    dpi: self.dpi,
                });
            }
        }
        Ok(self
            .controls
            .get(focus)
            .or(self.controls.get(self.model.page))
            .copied())
    }
    fn cancel(&mut self) {
        if let Some((_, mut text)) = self.model.editing.take() {
            crate::share::crypto::zeroize_string(&mut text);
        }
        self.model.notice.clear();
        super::RECORD.store(0, Ordering::Release);
    }
    fn prepare_action(&mut self, id: Action) -> Result<Option<PendingSubmit>> {
        self.cancel();
        let mut c = self.model.data.c.clone();
        let mut preview = false;
        let sub = |next, restore, preview, action| {
            Ok(Some(PendingSubmit {
                next,
                restore,
                preview,
                action,
            }))
        };
        match id {
            Nav(i) => {
                self.model.page = i;
                self.model.status = startup::current();
                self.model.data.policy = crate::policy::current();
                if i == PAGE_SHARING && !self.model.share_cred_loaded {
                    self.model.share_cred_loaded = true;
                    #[cfg(not(test))]
                    {
                        self.model.share_cred_hint =
                            crate::share::worker::client_has_creds().ok().flatten();
                    }
                }
                return sub(c, false, false, None);
            }
            Widget => c.widget = !c.widget,
            Zone(i) => c.zones[i] = !c.zones[i],
            Keys => c.hotkeys = !c.hotkeys,
            AutoCheck => c.updates = !c.updates,
            Tray => c.tray = !c.tray,
            Click(i) => c.tray_click = i,
            Pinned(i) => c.pinned = i,
            Desktop(i) => {
                let result = crate::shell::shortcut(i, !self.model.icons[i]);
                self.model.icons = crate::shell::icons();
                result?;
                return Ok(None);
            }
            Startup => {
                self.model.status = startup::toggle(self.model.status);
                return Ok(None);
            }
            Review => return sub(c, false, false, Some(Review)),
            KeepCurrent => c.limits = history::current(&c, self.model.data.shared.limit_review()),
            CopyPath => c.after.copy_path = !c.after.copy_path,
            Editor => c.after.editor = !c.after.editor,
            File => c.after.file = !c.after.file,
            Format(b) => c.after.jpg = b,
            Strip => c.widget_strip = !c.widget_strip,
            Size(i) => c.size = widget::SIZES[i],
            Side(e) => c.anchor.edge = e,
            Display(i) => c.anchor.display = self.model.data.displays[i].name.clone(),
            ResetColors => c.colors = Default::default(),
            Tone(s) => {
                c.sound = s;
                preview = true
            }
            Volume(0) | Limit(_) => {
                self.model.editing = Some((id, "".into()));
                self.model.notice = match id {
                    Volume(_) => "Enter a volume from 0 to 100.",
                    Limit(true) => "Enter the number of captures.",
                    _ => "Enter the size in MB.",
                }
                .to_owned()
                    + " Enter applies. Esc cancels.";
                return Ok(None);
            }
            Volume(n) => {
                c.sound_volume = (i32::from(c.sound_volume) + n).clamp(0, 100) as u8;
                preview = true
            }
            Keep => {
                if !c.retention {
                    return Err("Restore defaults first.".into());
                }
                c.limits = history::current(&c, self.model.data.shared.limit_review());
                c.history = !c.history
            }
            SearchText => {
                if self.model.data.shared.ocr.availability().is_unavailable() && !c.history_search {
                    return Ok(None);
                }
                c.history_search = !c.history_search;
            }
            ShareEnable => c.share.enabled = !c.share.enabled,
            McpEnable => c.mcp_enabled = !c.mcp_enabled,
            SharePathStyle => c.share.path_style = !c.share.path_style,
            ShareViewerHtml => c.share.viewer_html = !c.share.viewer_html,
            ShareFooter => c.share.footer = !c.share.footer,
            ShareEndpoint | ShareRegion | ShareBucket | SharePrefix | SharePublicUrl
            | ShareAccessKey | ShareSecretKey => {
                let current = match id {
                    ShareEndpoint => c.share.endpoint.clone(),
                    ShareRegion => c.share.region.clone(),
                    ShareBucket => c.share.bucket.clone(),
                    SharePrefix => c.share.prefix.clone(),
                    SharePublicUrl => c.share.public_url.clone(),
                    ShareAccessKey => self.model.share_draft_ak.clone(),
                    ShareSecretKey => String::new(),
                    _ => String::new(),
                };
                self.model.editing = Some((id, current));
                self.model.notice = match id {
                    ShareEndpoint => "Enter HTTPS endpoint URL. Ctrl+V pastes. Enter applies.",
                    ShareRegion => "Enter region (e.g. auto or us-east-1). Enter applies.",
                    ShareBucket => "Enter bucket name. Enter applies. Esc cancels.",
                    SharePrefix => "Enter optional key prefix. Enter applies. Esc cancels.",
                    SharePublicUrl => "Enter optional HTTPS public base URL. Enter applies.",
                    ShareAccessKey => "Enter Access Key ID, then click Save keys.",
                    ShareSecretKey => "Enter Secret Access Key (hidden), then click Save keys.",
                    _ => "Enter applies. Esc cancels.",
                }
                .into();
                return Ok(None);
            }
            Restore => return sub(Config::default(), true, false, None),
            Repair => {
                c.history = true;
                c.history_error = false;
                c.retention = true;
                c.limits = Default::default();
                return sub(c, true, false, None);
            }
            Folder | Color(_) | Check | Install | OpenFolder | Logs | OpenLicense | SourceCode
            | OpenHelpPage | ReportBug | Licenses | CopyCliPath | CopyMcpCommand | ShowWelcome
            | Record(_) | ShareTest | ShareSaveKeys | ShareCaptureAuto | ShareRecordKey => {
                return Ok(None);
            }
        }
        sub(c, false, preview, None)
    }
    fn prepare_key(&mut self, code: u16, mods: [bool; 4]) -> Result<KeyOutcome> {
        let k = VIRTUAL_KEY(code);
        let Some((a, text)) = &mut self.model.editing else {
            return Ok(KeyOutcome::Unhandled);
        };
        if k == VK_ESCAPE {
            self.cancel();
            return Ok(KeyOutcome::Handled);
        }
        let mut c = self.model.data.c.clone();
        let mut preview = false;
        if matches!(*a, Record(_) | ShareRecordKey) {
            let key = if k == VK_BACK {
                String::new()
            } else {
                let Some(s) = key_name(code, mods) else {
                    return Ok(KeyOutcome::Handled);
                };
                if crate::config::shortcut(&s).is_none() {
                    self.model.notice = "Use a modifier, F1 to F24 or PrtScn.".into();
                    return Ok(KeyOutcome::Handled);
                }
                s
            };
            match *a {
                Record(i) => *[&mut c.hotkey, &mut c.scroll_key, &mut c.editor_key][i] = key,
                ShareRecordKey => c.share.capture_share_key = key,
                _ => {}
            }
        } else if is_text_edit_action(*a) {
            if k == VK_RETURN {
                let value = text.trim().to_owned();
                let act = *a;
                match act {
                    ShareEndpoint => {
                        if !value.is_empty() {
                            crate::share::s3::ParsedUrl::parse(&value, "Endpoint URL")?;
                        }
                        c.share.endpoint = value;
                    }
                    ShareRegion => {
                        c.share.region = crate::share::s3::validate_region(&value)?;
                    }
                    ShareBucket => {
                        if !value.is_empty() {
                            crate::share::s3::validate_bucket(&value)?;
                        }
                        c.share.bucket = value;
                    }
                    SharePrefix => {
                        c.share.prefix = crate::share::s3::normalize_prefix(&value)?;
                    }
                    SharePublicUrl => {
                        if !value.is_empty() {
                            crate::share::s3::ParsedUrl::parse(&value, "Public base URL")?;
                        }
                        c.share.public_url = value;
                    }
                    ShareAccessKey => {
                        self.model.share_draft_ak = value;
                        self.cancel();
                        self.model.notice =
                            "Access Key ID staged. Enter Secret Key and click Save keys.".into();
                        return Ok(KeyOutcome::Handled);
                    }
                    ShareSecretKey => {
                        self.model.share_draft_sk = crate::share::crypto::SecretString::new(value);
                        self.cancel();
                        self.model.notice = "Secret Key staged. Click Save keys to encrypt.".into();
                        return Ok(KeyOutcome::Handled);
                    }
                    _ => {}
                }
            } else if k == VK_BACK {
                text.pop();
                return Ok(KeyOutcome::Handled);
            } else if mods[0] && k == VK_V {
                #[cfg(not(test))]
                if let Some(mut pasted) = read_clipboard_text(self.h) {
                    let mut clean: String = pasted
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(256usize.saturating_sub(text.len()))
                        .collect();
                    text.push_str(&clean);
                    crate::share::crypto::zeroize_string(&mut clean);
                    crate::share::crypto::zeroize_string(&mut pasted);
                }
                return Ok(KeyOutcome::Handled);
            } else {
                return Ok(KeyOutcome::Unhandled);
            }
        } else if k == VK_RETURN {
            if matches!(a, Limit(_)) {
                c.limits = history::current(&c, self.model.data.shared.limit_review());
            }
            let n = text.parse::<u64>().map_err(|_| "Enter a number.")?;
            let policy = crate::policy::current();
            match a {
                Volume(_) if n <= 100 => {
                    c.sound_volume = n as u8;
                    preview = true
                }
                Limit(true) if n > 0 => {
                    if let Some(max_items) = policy.history_max_items
                        && n > max_items
                    {
                        return Err(format!(
                            "Maximum allowed by your organization is {max_items} captures."
                        )
                        .into());
                    }
                    c.limits.items = n
                }
                Limit(false) if n > 0 => {
                    let bytes = n.saturating_mul(1 << 20);
                    if let Some(max_bytes) = policy.history_max_bytes
                        && bytes > max_bytes
                    {
                        let max_mb = max_bytes / (1 << 20);
                        return Err(format!(
                            "Maximum allowed by your organization is {max_mb} MB."
                        )
                        .into());
                    }
                    c.limits.bytes = bytes
                }
                _ => return Err("Value outside the allowed range.".into()),
            }
        } else {
            match code {
                8 => {
                    text.pop();
                }
                48..=57 | 96..=105 if text.len() < 20 => {
                    text.push(char::from(b'0' + (code % 48) as u8))
                }
                _ => {}
            }
            return Ok(KeyOutcome::Handled);
        }
        let review = matches!(a, Limit(_)).then_some(Review);
        self.cancel();
        Ok(KeyOutcome::Submit(Box::new(c), preview, review))
    }
}
enum KeyOutcome {
    Unhandled,
    Handled,
    Submit(Box<Config>, bool, Option<Action>),
}
const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);
fn create(data: Snapshot, tab: isize, tx: Latest, status: Status) -> Result<Box<Host>> {
    unsafe {
        let class = WNDCLASSW {
            hInstance: GetModuleHandleW(None)?.into(),
            lpfnWndProc: Some(proc),
            hIcon: LoadIconW(
                Some(GetModuleHandleW(None)?.into()),
                windows::core::PCWSTR(1 as _),
            )
            .unwrap_or_default(),
            lpszClassName: crate::identity::SETTINGS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread().into());
        }
        let h = CreateWindowExW(
            WS_EX_APPWINDOW,
            class.lpszClassName,
            w!("Screenz Settings"),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            W,
            H,
            None,
            None,
            Some(class.hInstance),
            None,
        )?;

        screenz_win::enable_dark_title_bar(h);
        let win = Window {
            h,
            controls: vec![],
            dpi: 96,
            tab,
            tx,
            model: Model {
                data,
                page: 0,
                status,
                icons: if cfg!(test) {
                    [false; 3]
                } else {
                    crate::shell::icons()
                },
                notice: String::new(),
                editing: None,
                share_cred_hint: None,
                share_cred_loaded: cfg!(test),
                share_draft_ak: String::new(),
                share_draft_sk: crate::share::crypto::SecretString::default(),
                share_test_note: Arc::new(std::sync::Mutex::new(String::new())),
            },
        };
        let host = Box::new(Host {
            h,
            state: RefCell::new(win),
            frame: RefCell::new(None),
            needs_fit: Cell::new(false),
            needs_clamp: Cell::new(false),
            needs_redraw: Cell::new(false),
            needs_refresh: Cell::new(false),
            reflow_posted: Cell::new(false),
            pending_dpi: Cell::new(None),
            pending_suggested: Cell::new(None),
            pending_press: RefCell::new(VecDeque::new()),
            in_size_move: Cell::new(false),
            in_dialog: Cell::new(false),
            uncorrectable_fit: Cell::new(None),
            #[cfg(test)]
            fit_count: Cell::new(0),
            #[cfg(test)]
            work_override: Cell::new(None),
            #[cfg(test)]
            dialog_hook: RefCell::new(None),
        });
        SetWindowLongPtrW(h, GWLP_USERDATA, (&raw const *host) as isize);
        let initial_dpi = GetDpiForWindow(h).max(96);
        host.apply_fit_and_draw(initial_dpi, None, true);
        Ok(host)
    }
}

fn confirm_clear_keys(owner: HWND) -> bool {
    #[cfg(test)]
    {
        let _ = owner;
        true
    }
    #[cfg(not(test))]
    {
        let res = unsafe {
            MessageBoxW(
                Some(owner),
                w!("Remove your saved S3 / R2 access keys from this computer?"),
                crate::identity::TITLE,
                MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
            )
        };
        res == IDYES
    }
}

fn is_text_edit_action(a: Action) -> bool {
    matches!(
        a,
        ShareEndpoint
            | ShareRegion
            | ShareBucket
            | SharePrefix
            | SharePublicUrl
            | ShareAccessKey
            | ShareSecretKey
    )
}

#[cfg(not(test))]
fn read_clipboard_text(owner: HWND) -> Option<String> {
    use windows::Win32::System::{
        DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
        Memory::{GlobalLock, GlobalUnlock},
    };
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        if OpenClipboard(Some(owner)).is_err() {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT).ok()?;
            let ptr = GlobalLock(HGLOBAL(handle.0)).cast::<u16>();
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < 1024 && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let s = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(HGLOBAL(handle.0));
            Some(s)
        })();
        let _ = CloseClipboard();
        result
    }
}

fn is_button_activation_key(msg: &MSG, code: u16, mods: [bool; 4]) -> bool {
    msg.message == WM_KEYDOWN
        && !mods[1]
        && (msg.lParam.0 & (1 << 29)) == 0
        && (code == VK_RETURN.0 || code == VK_SPACE.0)
}

fn is_system_menu_space(msg: &MSG, code: u16, mods: [bool; 4], editing: bool) -> bool {
    !editing
        && code == VK_SPACE.0
        && (msg.message == WM_SYSKEYDOWN || mods[1] || (msg.lParam.0 & (1 << 29)) != 0)
}

#[cfg(test)]
fn cloak_window(h: HWND) -> Result<()> {
    let cloak = 1i32;
    unsafe {
        DwmSetWindowAttribute(h, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
    }
    Ok(())
}

pub fn run(data: Snapshot, tab: isize, tx: Latest, handle: &AtomicIsize) -> Result<()> {
    run_inner(data, tab, tx, handle, false)
}

fn run_inner(
    data: Snapshot,
    tab: isize,
    tx: Latest,
    handle: &AtomicIsize,
    cloaked: bool,
) -> Result<()> {
    let _com = Apartment::new(COINIT_APARTMENTTHREADED)?;
    let host = create(data, tab, tx, startup::current())?;
    let h = host.h;
    unsafe {
        if cloaked {
            let cloak = 1i32;
            DwmSetWindowAttribute(h, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(h, SW_SHOW);
            if !IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_SHOW);
            }
            let _ = SetForegroundWindow(h);
            let first = host.state.borrow().controls.first().copied();
            if let Some(first) = first {
                let _ = SetFocus(Some(first));
            }
        }
        handle.store(h.0 as isize, Ordering::Release);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let focus = {
                let win = host.state.borrow();
                win.controls
                    .iter()
                    .position(|&c| c == GetFocus())
                    .unwrap_or(0)
            };
            let recording = matches!(
                host.state.borrow().model.editing,
                Some((Record(_) | ShareRecordKey, _))
            );
            let mut redraw = true;
            let result = match msg.message {
                WM_CHAR => {
                    if let Some(ch) = char::from_u32(msg.wParam.0 as u32)
                        && host.handle_char(ch)
                    {
                        Ok(())
                    } else {
                        redraw = false;
                        let _ = DispatchMessageW(&msg);
                        Ok(())
                    }
                }
                WM_KEYUP if msg.wParam.0 == VK_SNAPSHOT.0 as usize && recording => host
                    .handle_key(
                        VK_SNAPSHOT.0,
                        [
                            down(VK_CONTROL),
                            down(VK_MENU),
                            down(VK_SHIFT),
                            down(VK_LWIN) || down(VK_RWIN),
                        ],
                    )
                    .map(drop),
                WM_KEYDOWN | WM_SYSKEYDOWN | super::CAPTURE_KEY => {
                    let (code, mods) = if msg.message == super::CAPTURE_KEY {
                        let mask = msg.lParam.0;
                        (
                            (mask >> 16) as u16,
                            [mask & 2 != 0, mask & 1 != 0, mask & 4 != 0, mask & 8 != 0],
                        )
                    } else {
                        (
                            msg.wParam.0 as u16,
                            [
                                down(VK_CONTROL),
                                down(VK_MENU),
                                down(VK_SHIFT),
                                down(VK_LWIN) || down(VK_RWIN),
                            ],
                        )
                    };
                    let editing = host.state.borrow().model.editing.is_some();
                    if (code == VK_F4.0 && mods[1])
                        || is_system_menu_space(&msg, code, mods, editing)
                    {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                        continue;
                    }
                    if code == VK_TAB.0 && (!mods.iter().any(|v| *v) || mods[2])
                        || !editing && matches!(code, 37..=40)
                    {
                        let next_focus = {
                            let mut win = host.state.borrow_mut();
                            win.cancel();
                            let n = win.controls.len();
                            let step = if mods[2] || matches!(code, 37 | 38) {
                                n - 1
                            } else {
                                1
                            };
                            (focus + step) % n
                        };
                        host.draw_focused(next_focus)?;
                        continue;
                    }
                    let key_res = host.handle_key(code, mods);
                    match key_res {
                        Ok(false) if code == VK_ESCAPE.0 => break,
                        Ok(false) if !editing && is_button_activation_key(&msg, code, mods) => {
                            if msg.lParam.0 & (1 << 30) != 0 {
                                continue;
                            }
                            let act = host
                                .state
                                .borrow()
                                .model
                                .page()
                                .items
                                .get(focus)
                                .map(|item| item.action);
                            if let Some(act) = act {
                                host.run_action(act)
                            } else {
                                Ok(())
                            }
                        }
                        Ok(false) => {
                            let _ = TranslateMessage(&msg);
                            let _ = DispatchMessageW(&msg);
                            continue;
                        }
                        r => r.map(drop),
                    }
                }
                _ => {
                    redraw = false;
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                    Ok(())
                }
            };
            if let Err(e) = result {
                host.state.borrow_mut().model.notice = e.to_string();
            }
            host.drain_presses(focus)?;
            if host.refresh_if_needed() {
                redraw = true;
            }
            host.flush_visuals();
            if redraw {
                host.draw_focused(focus)?;
            }
        }
        Ok(())
    }
}
#[test]
fn keyboard_names() {
    for code in 1..=254 {
        if let Some(s) = key_name(code, [true, false, false, false]) {
            assert_eq!(
                crate::config::shortcut(&s).unwrap().1,
                u32::from(code),
                "{s}"
            );
        }
    }
    assert_eq!(
        key_name(97, [true, false, false, false]).unwrap(),
        "Ctrl+NumPad1"
    );
    for k in 112..=135 {
        assert!(crate::config::shortcut(&key_name(k, [false; 4]).unwrap()).is_some())
    }
    assert_eq!(
        key_name(49, [false, true, true, false]).unwrap(),
        "Alt+Shift+1"
    );
    assert_eq!(key_name(44, [false; 4]).unwrap(), "PrtScn");
}

#[test]
fn only_latest_request_survives_a_capture() -> Result<()> {
    let (tx, rx) = Latest::channel();
    for n in 0..100 {
        tx.send(Request {
            old: Default::default(),
            next: Config {
                sound_volume: n,
                ..Default::default()
            },
            plan: Default::default(),
            restore: false,
            preview: false,
            retry: false,
            accepted: mpsc::sync_channel(0).0,
            reply: mpsc::channel().0,
        })?;
    }
    let pending = rx.lock().unwrap();
    assert_eq!(pending.try_recv()?.next.sound_volume, 99);
    assert!(pending.try_recv().is_err());
    Ok(())
}
#[test]
fn native_controls_and_live_requests() -> Result<()> {
    let _status = crate::update::set_status_for_test(Default::default());
    let (tx, rx) = Latest::channel();
    let host = create(super::samples::model(0).data, 0, tx, Status::Off)?;
    let hwnd = host.h;
    host.state.borrow_mut().tab = hwnd.0 as isize;
    assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
    for page in 0..PAGES.len() {
        let mut window = host.state.borrow_mut();
        window.model.page = page;
        window.draw(page, &host.frame)?;
        let items = window.model.page().items;
        assert_eq!(window.controls.len(), items.len());
        for (&child, item) in window.controls.iter().zip(items) {
            assert_eq!(
                unsafe { GetWindowTextLengthW(child) } as usize,
                item.name.encode_utf16().count()
            );
        }
    }
    let initial = host.state.borrow().model.data.clone();
    let worker = std::thread::spawn(move || {
        loop {
            let request = match rx.lock().unwrap().try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    std::thread::yield_now();
                    continue;
                }
                Err(_) => break,
            };
            request.accepted.send(()).unwrap();
            let mut data = initial.clone();
            data.c = request.next;
            request.reply.send((data, String::new())).unwrap();
        }
    });
    host.state.borrow_mut().model.page = 0;
    host.run_action(Record(1))?;
    host.handle_key(65, [false; 4])?;
    assert!(host.state.borrow().model.editing.is_some());
    host.handle_key(VK_ESCAPE.0, [false; 4])?;
    assert!(host.state.borrow().model.editing.is_none());
    host.run_action(Record(1))?;
    host.handle_key(65, [true, false, false, false])?;
    assert_eq!(host.state.borrow().model.data.c.scroll_key, "Ctrl+A");
    host.run_action(Record(1))?;
    host.handle_key(VK_BACK.0, [false; 4])?;
    assert_eq!(host.state.borrow().model.data.c.scroll_key, "");
    for a in [
        Widget,
        Keys,
        Tray,
        Click(1),
        Editor,
        File,
        Format(true),
        Size(2),
        Side(Edge::Left),
        Display(1),
        Tone(Sound::Off),
        Volume(0),
    ] {
        host.run_action(a)?;
    }
    for n in [53, 55, 13] {
        host.handle_key(n, [false; 4])?;
    }
    {
        let window = host.state.borrow();
        let c = &window.model.data.c;
        assert!(!c.widget && !c.hotkeys && !c.tray && c.tray_click == 1);
        assert!(c.after.editor && c.after.file && c.after.jpg);
        assert_eq!(c.size, widget::SIZES[2]);
        assert_eq!(c.anchor.edge, Edge::Left);
        assert_eq!(c.anchor.display, "sample 1");
        assert_eq!(c.sound_volume, 57);
        assert_eq!(c.sound, Sound::Off);
    }
    drop(host);
    worker.join().unwrap();
    assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
    Ok(())
}

#[test]
fn settings_dpi_change_in_modal_loop_keeps_client_surface_and_buttons_aligned() -> Result<()> {
    let _status = crate::update::set_status_for_test(Default::default());
    let (tx, _rx) = Latest::channel();
    let host = create(super::samples::model(5).data, 0, tx, Status::Off)?;
    let hwnd = host.h;
    // Cloak the test window so it is never visible on screen.
    cloak_window(hwnd)?;

    let drain_modal_loop = |hwnd: HWND| {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE) }.as_bool() {
            unsafe {
                let _ = DispatchMessageW(&msg);
            }
        }
    };

    let verify_alignment = |host: &Host, context: &str| {
        let mut client = RECT::default();
        unsafe { GetClientRect(host.h, &mut client) }.unwrap();
        let (cw, ch) = (client.right, client.bottom);
        let win = host.state.borrow();
        let frame_slot = host.frame.borrow();
        let frame = frame_slot.as_ref().expect("missing painted frame");
        assert_eq!(frame.dpi, win.dpi, "{context}: frame dpi mismatch");
        assert_eq!(
            (cw, ch),
            (frame.surface.w, frame.surface.h),
            "{context}: client ({cw}x{ch}) != surface ({}x{})",
            frame.surface.w,
            frame.surface.h
        );
        assert_eq!(
            (cw, ch),
            (scaled(W, win.dpi), scaled(H, win.dpi)),
            "{context}: client ({cw}x{ch}) != scaled(W,H) for dpi {}",
            win.dpi
        );
        assert_eq!(win.controls.len(), frame.areas.len(), "{context}");
        for (i, (&child, &(area, _, _))) in win.controls.iter().zip(&frame.areas).enumerate() {
            let mut wr = RECT::default();
            unsafe { GetWindowRect(child, &mut wr) }.unwrap();
            let mut tl = POINT {
                x: wr.left,
                y: wr.top,
            };
            let mut br = POINT {
                x: wr.right,
                y: wr.bottom,
            };
            unsafe {
                let _ = ScreenToClient(host.h, &mut tl);
                let _ = ScreenToClient(host.h, &mut br);
            }
            assert_eq!(
                (tl.x, tl.y, br.x - tl.x, br.y - tl.y),
                (area.x, area.y, area.w, area.h),
                "{context}: control {i} rect mismatch"
            );
            assert!(
                tl.x >= 0 && tl.y >= 0 && br.x <= cw && br.y <= ch,
                "{context}: control {i} ({tl:?}..{br:?}) clipped outside client ({cw}x{ch})"
            );
        }
    };

    let send_dpi = |host: &Host, dpi: u32, origin: (i32, i32)| {
        let work = host.target_work_area(None).unwrap();
        let frame_dpi = unsafe { GetDpiForWindow(host.h).max(96) };
        let mut b = RECT::default();
        unsafe {
            AdjustWindowRectExForDpi(&mut b, STYLE, false, WS_EX_APPWINDOW, frame_dpi).unwrap();
        }
        let (dw, dh) = (b.right - b.left, b.bottom - b.top);
        let eff = effective_dpi(dpi, work.right - work.left, work.bottom - work.top, dw, dh);
        let suggested = RECT {
            left: origin.0,
            top: origin.1,
            right: origin.0 + scaled(W, eff) + dw,
            bottom: origin.1 + scaled(H, eff) + dh,
        };
        unsafe {
            SendMessageW(
                host.h,
                WM_DPICHANGED,
                Some(WPARAM((dpi as usize) | ((dpi as usize) << 16))),
                Some(LPARAM((&raw const suggested) as isize)),
            );
        }
        drain_modal_loop(host.h);
        suggested
    };

    // Use a large virtual work area first so 100..200% DPI scales do not clamp on smaller hosts.
    host.work_override.set(Some(RECT {
        left: 0,
        top: 0,
        right: 3840,
        bottom: 2160,
    }));

    // 144 -> 96 and 96 -> 144 DPI via WM_DPICHANGED + DispatchMessageW only (modal move loop).
    unsafe {
        SendMessageW(hwnd, WM_ENTERSIZEMOVE, None, None);
    }
    send_dpi(&host, 144, (120, 80));
    assert_eq!(host.state.borrow().dpi, 144);
    verify_alignment(&host, "modal 144 DPI");

    let straddle = send_dpi(&host, 96, (2500, 120));
    assert_eq!(host.state.borrow().dpi, 96);
    verify_alignment(&host, "modal 144->96 DPI");
    // Releasing the drag (WM_EXITSIZEMOVE) keeps position & size stable (no jumping between scales).
    let mut before_exit = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut before_exit)?;
        SendMessageW(hwnd, WM_EXITSIZEMOVE, None, None);
    }
    let mut after_exit = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut after_exit)?;
    }
    assert_eq!(before_exit, after_exit);
    assert_eq!(
        (after_exit.left, after_exit.top),
        (straddle.left, straddle.top)
    );

    send_dpi(&host, 144, (120, 80));
    assert_eq!(host.state.borrow().dpi, 144);
    verify_alignment(&host, "modal 96->144 DPI");

    // Busy state during WM_DPICHANGED sets needs_fit and posts REFLOW, which proc completes once free.
    {
        let _busy = host.state.borrow_mut();
        let rect = RECT {
            left: 100,
            top: 100,
            right: 900,
            bottom: 700,
        };
        unsafe {
            SendMessageW(
                hwnd,
                WM_DPICHANGED,
                Some(WPARAM(96 | (96 << 16))),
                Some(LPARAM((&raw const rect) as isize)),
            );
        }
        assert!(host.needs_fit.get());
    }
    drain_modal_loop(hwnd);
    assert!(!host.needs_fit.get());
    assert_eq!(host.state.borrow().dpi, 96);
    verify_alignment(&host, "deferred busy REFLOW 96 DPI");

    // PRESS and update::REDRAW are never lost when dispatched through proc in a modal loop.
    unsafe {
        let _ = PostMessageW(Some(hwnd), PRESS, WPARAM(6), LPARAM(0));
        let _ = PostMessageW(Some(hwnd), crate::update::REDRAW, WPARAM(0), LPARAM(0));
    }
    drain_modal_loop(hwnd);
    assert_eq!(host.pending_press.borrow().front().copied(), Some(5));
    host.pending_press.borrow_mut().clear();

    // All eight pages at 100, 125, 150, 175 and 200 % DPI.
    for dpi in [96u32, 120, 144, 168, 192] {
        for page in 0..PAGES.len() {
            host.state.borrow_mut().model.page = page;
            send_dpi(&host, dpi, (60, 60));
            verify_alignment(&host, &format!("page {page} dpi {dpi}"));
        }
    }

    // Low display (e.g. 1280x680 work area at 150% DPI): window shrinks to fit, zero clipped buttons.
    let low_work = RECT {
        left: 0,
        top: 0,
        right: 1280,
        bottom: 680,
    };
    host.work_override.set(Some(low_work));
    for page in 0..PAGES.len() {
        host.state.borrow_mut().model.page = page;
        send_dpi(&host, 144, (0, 0));
        assert!(host.state.borrow().dpi < 144);
        let mut wr = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut wr) }?;
        assert!(wr.right - wr.left <= low_work.right - low_work.left);
        assert!(wr.bottom - wr.top <= low_work.bottom - low_work.top);
        verify_alignment(&host, &format!("low display page {page}"));
    }

    Ok(())
}

#[test]
fn about_licenses_control_and_file_check() -> Result<()> {
    let _status = crate::update::set_status_for_test(Default::default());
    let about = super::samples::model(PAGE_ABOUT).page();
    let sharing = super::samples::model(PAGE_SHARING).page();
    for expected in [
        ShareEnable,
        ShareTest,
        ShareEndpoint,
        ShareRegion,
        ShareBucket,
        SharePrefix,
        SharePathStyle,
        SharePublicUrl,
        ShareAccessKey,
        ShareSecretKey,
        ShareSaveKeys,
        ShareViewerHtml,
        ShareFooter,
        ShareCaptureAuto,
        ShareRecordKey,
    ] {
        assert!(
            sharing.items.iter().any(|i| i.action == expected),
            "Sharing page missing control {expected:?}"
        );
    }
    let welcome = about
        .items
        .iter()
        .find(|i| i.action == ShowWelcome)
        .expect("About page must show Welcome page button");
    assert!(welcome.name.contains("Welcome page"));
    let item = about
        .items
        .iter()
        .find(|i| i.action == Licenses)
        .expect("About page must show Third-party licenses");
    assert!(item.name.contains("Third-party licenses"));
    let gpl = about
        .items
        .iter()
        .find(|i| i.action == OpenLicense)
        .expect("About page must show GPL License button");
    assert!(gpl.name.contains("Read license"));
    assert!(!gpl.name.contains("License License"));
    let src = about
        .items
        .iter()
        .find(|i| i.action == SourceCode)
        .expect("About page must show Source code button");
    assert!(src.name.contains("Source code"));

    let help = super::samples::model(PAGE_HELP).page();
    let help_btn = help
        .items
        .iter()
        .find(|i| i.action == OpenHelpPage)
        .expect("Help page must show Open help page button");
    assert!(help_btn.name.contains("Open help page"));
    let bug_btn = help
        .items
        .iter()
        .find(|i| i.action == ReportBug)
        .expect("Help page must show Report a bug button");
    assert!(bug_btn.name.contains("Report a bug"));

    let capture = super::samples::model(1).page();
    assert!(capture.items.iter().any(|i| i.action == CopyPath));
    assert!(capture.items.iter().any(|i| i.action == CopyCliPath));

    let ai = super::samples::model(PAGE_AI_AGENTS).page();
    assert!(ai.items.iter().any(|i| i.action == McpEnable));
    assert!(ai.items.iter().any(|i| i.action == CopyMcpCommand));
    let mcp_cmd = mcp_setup_command().expect("mcp setup command");
    assert!(mcp_cmd.starts_with("claude mcp add --transport stdio --scope user screenz -- \""));
    assert!(mcp_cmd.ends_with("screenz-cli.exe\" mcp"));

    // E1: Capture page shows a History-off note when copy_path is on and History is off.
    let mut off_model = super::samples::model(1);
    off_model.data.c.history = false;
    off_model.data.c.after.copy_path = true;
    off_model.data.c.after.editor = false;
    assert!(off_model.page().note.contains("History is off"));

    // E5: Long CLI paths are middle-shortened while keeping the executable name intact.
    let long = r"C:\Users\very-long-windows-account-name-example\AppData\Local\Programs\Screenz\screenz-cli.exe";
    let short = shorten_middle_path(long, 54);
    assert!(short.chars().count() <= 54);
    assert!(short.starts_with(r"C:\Users\"));
    assert!(short.contains('…'));
    assert!(short.ends_with(r"\screenz-cli.exe"));
    assert_eq!(
        shorten_middle_path(r"C:\a\screenz-cli.exe", 54),
        r"C:\a\screenz-cli.exe"
    );

    // D1: Guarded external-program openers never launch external apps during tests.
    assert!(open_gpl_license(HWND::default()).is_ok());
    assert!(open_source_code(HWND::default()).is_ok());
    assert!(open_licenses(HWND::default()).is_ok());

    let path = licenses_path()?;
    assert_eq!(
        path.file_name().and_then(|n| n.to_str()),
        Some("THIRD-PARTY-NOTICES.txt")
    );
    assert_eq!(
        gpl_license_path()?.file_name().and_then(|n| n.to_str()),
        Some("LICENSE")
    );
    assert_eq!(
        cli_path()?.file_name().and_then(|n| n.to_str()),
        Some("screenz-cli.exe")
    );
    let tmp = crate::history::files::Temp::new();
    let missing = tmp.0.join("THIRD-PARTY-NOTICES.txt");
    assert!(verify_licenses_file(&missing).is_err());
    std::fs::write(&missing, b"")?;
    assert!(verify_licenses_file(&missing).is_err());
    std::fs::write(&missing, b"MIT License\n")?;
    assert_eq!(verify_licenses_file(&missing)?, 12);

    let repo_notices =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../THIRD-PARTY-NOTICES.txt");
    assert!(verify_licenses_file(&repo_notices)? > 1000);
    let repo_gpl = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../LICENSE");
    assert!(verify_licenses_file(&repo_gpl)? > 10_000);
    Ok(())
}

#[test]
fn nested_press_during_dialog_and_closed_receiver_refresh_never_panic() -> Result<()> {
    let _status = crate::update::set_status_for_test(Default::default());
    use std::cell::Cell;
    use std::rc::Rc;

    // 1. A second PRESS via SendMessageW during a dialog inside drain_presses
    //    must neither panic (borrow conflict on pending_press) nor queue a second dialog.
    let (tx, rx) = Latest::channel();
    let host = create(super::samples::model(2).data, 0, tx, Status::Off)?;
    let hwnd = host.h;
    cloak_window(hwnd)?;
    host.state.borrow_mut().tab = hwnd.0 as isize;
    host.state.borrow_mut().model.page = 2; // Widget page has Color(0) item
    host.draw_focused(2)?;
    let color_idx = host
        .state
        .borrow()
        .model
        .page()
        .items
        .iter()
        .position(|i| matches!(i.action, Color(0)))
        .expect("Widget page must contain Color(0)");

    let initial = host.state.borrow().model.data.clone();
    let worker = std::thread::spawn(move || {
        loop {
            let req = match rx.lock().unwrap().try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    std::thread::yield_now();
                    continue;
                }
                Err(_) => break,
            };
            req.accepted.send(()).unwrap();
            let mut data = initial.clone();
            data.c = req.next;
            req.reply.send((data, String::new())).unwrap();
        }
    });

    let dialog_entries = Rc::new(Cell::new(0u32));
    let entries_clone = dialog_entries.clone();
    *host.dialog_hook.borrow_mut() = Some(Box::new(move |h| {
        entries_clone.set(entries_clone.get() + 1);
        // Send a nested PRESS synchronously while the dialog is open AND drain_presses is active.
        unsafe {
            let _ = SendMessageW(h, PRESS, Some(WPARAM(color_idx + 1)), Some(LPARAM(0)));
            let _ = SendMessageW(h, crate::update::REDRAW, Some(WPARAM(0)), Some(LPARAM(0)));
        }
    }));

    host.queue_press(color_idx);
    host.drain_presses(2)?;
    assert_eq!(
        dialog_entries.get(),
        1,
        "second PRESS during open dialog must be ignored"
    );
    assert!(host.pending_press.borrow().is_empty());
    assert!(!host.in_dialog.get());

    drop(host);
    worker.join().unwrap();

    // 2. An unserviced/closed receiver with needs_refresh must record notice without panic.
    let (tx2, rx2) = Latest::channel();
    drop(rx2);
    let host2 = create(super::samples::model(0).data, 0, tx2, Status::Off)?;
    cloak_window(host2.h)?;
    host2.needs_refresh.set(true);
    assert!(host2.refresh_if_needed());
    assert_eq!(
        host2.state.borrow().model.notice,
        "Screenz is busy. Try again after capture."
    );

    // 3. Alt+Space opens the system menu and never activates the focused button.
    let alt_space = MSG {
        hwnd: host2.h,
        message: WM_SYSKEYDOWN,
        wParam: WPARAM(VK_SPACE.0 as usize),
        lParam: LPARAM(1 << 29),
        ..Default::default()
    };
    assert!(is_system_menu_space(
        &alt_space,
        VK_SPACE.0,
        [false, true, false, false],
        false
    ));
    assert!(!is_button_activation_key(
        &alt_space,
        VK_SPACE.0,
        [false, true, false, false]
    ));
    let plain_space = MSG {
        hwnd: host2.h,
        message: WM_KEYDOWN,
        wParam: WPARAM(VK_SPACE.0 as usize),
        lParam: LPARAM(0),
        ..Default::default()
    };
    assert!(!is_system_menu_space(
        &plain_space,
        VK_SPACE.0,
        [false; 4],
        false
    ));
    assert!(is_button_activation_key(
        &plain_space,
        VK_SPACE.0,
        [false; 4]
    ));
    Ok(())
}

#[test]
fn settings_500_random_nested_messages_and_fake_dialog_stress() -> Result<()> {
    let _status = crate::update::set_status_for_test(Default::default());
    let (tx, rx) = Latest::channel();
    let host = create(super::samples::model(2).data, 0, tx, Status::Off)?;
    let hwnd = host.h;
    cloak_window(hwnd)?;
    host.state.borrow_mut().tab = hwnd.0 as isize;
    let initial = host.state.borrow().model.data.clone();
    let worker = std::thread::spawn(move || {
        loop {
            let req = match rx.lock().unwrap().try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    std::thread::yield_now();
                    continue;
                }
                Err(_) => break,
            };
            req.accepted.send(()).unwrap();
            let mut data = initial.clone();
            data.c = req.next;
            req.reply.send((data, String::new())).unwrap();
        }
    });

    // Fake dialog sends nested PRESS, WM_DPICHANGED, REFLOW, REDRAW, WM_ACTIVATE synchronously.
    *host.dialog_hook.borrow_mut() = Some(Box::new(|h| unsafe {
        let r = RECT {
            left: 100,
            top: 100,
            right: 100 + scaled(W, 144) + 16,
            bottom: 100 + scaled(H, 144) + 39,
        };
        let _ = SendMessageW(h, PRESS, Some(WPARAM(1)), Some(LPARAM(0)));
        let _ = SendMessageW(
            h,
            WM_DPICHANGED,
            Some(WPARAM((144usize << 16) | 144usize)),
            Some(LPARAM((&raw const r) as isize)),
        );
        let _ = SendMessageW(h, REFLOW, Some(WPARAM(96)), Some(LPARAM(0)));
        let _ = SendMessageW(h, crate::update::REDRAW, Some(WPARAM(0)), Some(LPARAM(0)));
        let _ = SendMessageW(
            h,
            WM_ACTIVATE,
            Some(WPARAM(WA_ACTIVE as usize)),
            Some(LPARAM(0)),
        );
    }));

    let mut seed: u64 = 0x5EED_0111_CAFE_BABE;
    let mut next_u32 = || -> u32 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as u32
    };
    let dpis = [96u32, 120, 144, 168, 192];

    for _ in 0..500 {
        let kind = next_u32() % 6;
        match kind {
            0 => {
                // PRESS a safe button on the current page (including Nav, Color, toggles).
                let count = host.state.borrow().model.page().items.len();
                let idx = (next_u32() as usize) % count;
                let act = host.state.borrow().model.page().items[idx].action;
                if !matches!(
                    act,
                    OpenFolder
                        | Logs
                        | Licenses
                        | OpenLicense
                        | SourceCode
                        | OpenHelpPage
                        | ReportBug
                        | CopyCliPath
                        | CopyMcpCommand
                        | Desktop(_)
                        | Startup
                        | Check
                        | Install
                ) {
                    unsafe {
                        let _ = SendMessageW(hwnd, PRESS, Some(WPARAM(idx + 1)), Some(LPARAM(0)));
                    }
                }
            }
            1 => {
                let dpi = dpis[(next_u32() as usize) % dpis.len()];
                unsafe {
                    let _ = SendMessageW(hwnd, REFLOW, Some(WPARAM(dpi as usize)), Some(LPARAM(0)));
                }
            }
            2 => unsafe {
                let _ = SendMessageW(
                    hwnd,
                    crate::update::REDRAW,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                );
            },
            3 => {
                let dpi = dpis[(next_u32() as usize) % dpis.len()];
                let r = RECT {
                    left: 80,
                    top: 80,
                    right: 80 + scaled(W, dpi) + 16,
                    bottom: 80 + scaled(H, dpi) + 39,
                };
                unsafe {
                    let _ = SendMessageW(
                        hwnd,
                        WM_DPICHANGED,
                        Some(WPARAM(((dpi as usize) << 16) | (dpi as usize))),
                        Some(LPARAM((&raw const r) as isize)),
                    );
                }
            }
            4 => unsafe {
                let _ = SendMessageW(hwnd, WM_DISPLAYCHANGE, Some(WPARAM(0)), Some(LPARAM(0)));
            },
            _ => unsafe {
                let state = if next_u32() % 2 == 0 {
                    WA_ACTIVE
                } else {
                    WA_INACTIVE
                };
                let _ = SendMessageW(
                    hwnd,
                    WM_ACTIVATE,
                    Some(WPARAM(state as usize)),
                    Some(LPARAM(0)),
                );
            },
        }
        // Drain posted messages and presses periodically.
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = DispatchMessageW(&msg);
            }
        }
        host.drain_presses(0)?;
        host.refresh_if_needed();
        host.flush_visuals();
    }

    // Send WM_CLOSE at the end and drain WM_QUIT from the thread queue.
    unsafe {
        let _ = SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
    }
    drop(host);
    worker.join().unwrap();
    Ok(())
}

#[test]
fn run_cloaked_display_change_unanswered_main_thread_never_panics() -> Result<()> {
    let (tx, _rx) = Latest::channel();
    let handle = Arc::new(AtomicIsize::new(0));
    let handle_bg = handle.clone();
    let data = super::samples::model(0).data;
    let th = std::thread::spawn(move || {
        run_inner(data, 0, tx, &handle_bg, true).map_err(|e| e.to_string())
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let hwnd = loop {
        let raw = handle.load(Ordering::Acquire);
        if raw != 0 {
            break HWND(raw as _);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "settings window did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };

    // Post WM_DISPLAYCHANGE while no main thread answers the request channel.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0));
    }
    // Wait long enough for REFLOW + needs_refresh + 400 ms recv_timeout to finish without panic.
    std::thread::sleep(std::time::Duration::from_millis(650));
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    let res = th.join().expect("real run() thread panicked");
    assert!(res.is_ok(), "real run() returned error: {res:?}");
    Ok(())
}

#[test]
fn settings_minimized_uses_near_zero_cpu_and_restores_after_dpi_change() -> Result<()> {
    use std::sync::atomic::AtomicU32;
    use windows::Win32::System::Threading::{
        GetCurrentThreadId, GetThreadTimes, OpenThread, THREAD_QUERY_LIMITED_INFORMATION,
    };

    let (tx, rx) = Latest::channel();
    let handle = Arc::new(AtomicIsize::new(0));
    let tid = Arc::new(AtomicU32::new(0));
    let handle_bg = handle.clone();
    let tid_bg = tid.clone();
    let data = super::samples::model(0).data;
    let initial = data.clone();
    let worker = std::thread::spawn(move || {
        loop {
            let req = match rx.lock().unwrap().try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                    continue;
                }
                Err(_) => break,
            };
            let _ = req.accepted.send(());
            let mut next = initial.clone();
            next.c = req.next;
            let _ = req.reply.send((next, String::new()));
        }
    });

    let ui = std::thread::spawn(move || {
        tid_bg.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
        run_inner(data, 0, tx, &handle_bg, true).map_err(|e| e.to_string())
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let hwnd = loop {
        let raw = handle.load(Ordering::Acquire);
        if raw != 0 {
            break HWND(raw as _);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "settings window did not start"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    };

    let thread_id = tid.load(Ordering::Acquire);
    let th_handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, thread_id)? };
    struct CloseGuard(HANDLE);
    impl Drop for CloseGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    let _close = CloseGuard(th_handle);

    let thread_cpu_ms = || -> Result<f64> {
        let mut c = FILETIME::default();
        let mut e = FILETIME::default();
        let mut k = FILETIME::default();
        let mut u = FILETIME::default();
        unsafe { GetThreadTimes(th_handle, &mut c, &mut e, &mut k, &mut u)? };
        let ft = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Ok((ft(k) + ft(u)) as f64 / 10_000.0)
    };

    // Minimize the cloaked window and let it settle.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(unsafe { IsIconic(hwnd).as_bool() });

    // Send a DPI change (144 DPI) and redraw while minimized, then hold minimized for 3 seconds.
    let target_dpi = if unsafe { GetDpiForWindow(hwnd) } == 144 {
        96u32
    } else {
        144u32
    };
    let suggested = RECT {
        left: 80,
        top: 80,
        right: 80 + scaled(W, target_dpi) + 16,
        bottom: 80 + scaled(H, target_dpi) + 39,
    };
    unsafe {
        let _ = SendMessageW(
            hwnd,
            WM_DPICHANGED,
            Some(WPARAM(
                ((target_dpi as usize) << 16) | (target_dpi as usize),
            )),
            Some(LPARAM((&raw const suggested) as isize)),
        );
        let _ = PostMessageW(Some(hwnd), crate::update::REDRAW, WPARAM(0), LPARAM(0));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));

    let cpu_before = thread_cpu_ms()?;
    std::thread::sleep(std::time::Duration::from_secs(3));
    let cpu_used = thread_cpu_ms()? - cpu_before;
    assert!(
        cpu_used < 50.0,
        "minimized Settings thread used {cpu_used:.2} ms CPU over 3 s (expected ~0 ms)"
    );

    // Restore (still cloaked) and verify the deferred DPI change fits client and surface cleanly.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(!unsafe { IsIconic(hwnd).as_bool() });
    let mut client = RECT::default();
    unsafe { GetClientRect(hwnd, &mut client)? };
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetMonitorInfoW(mon, &mut info).ok()? };
    let mut b = RECT::default();
    let frame_dpi = unsafe { GetDpiForWindow(hwnd).max(96) };
    unsafe { AdjustWindowRectExForDpi(&mut b, STYLE, false, WS_EX_APPWINDOW, frame_dpi)? };
    let expected_dpi = effective_dpi(
        target_dpi,
        info.rcWork.right - info.rcWork.left,
        info.rcWork.bottom - info.rcWork.top,
        b.right - b.left,
        b.bottom - b.top,
    );
    assert_eq!(
        (client.right, client.bottom),
        (scaled(W, expected_dpi), scaled(H, expected_dpi)),
        "restored Settings client size must match scale changed while minimized"
    );

    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    assert!(
        ui.join()
            .expect("minimized Settings thread panicked")
            .is_ok()
    );
    worker.join().unwrap();

    // Uncorrectable mismatch guard: if client stays different after one fit, do not loop endlessly.
    let (tx_u, _rx_u) = Latest::channel();
    let host_u = create(super::samples::model(0).data, 0, tx_u, Status::Off)?;
    cloak_window(host_u.h)?;
    let mut cr = RECT::default();
    unsafe { GetClientRect(host_u.h, &mut cr)? };
    host_u.state.borrow_mut().dpi = 192;
    host_u
        .uncorrectable_fit
        .set(Some((cr.right, cr.bottom, 192)));
    assert!(!host_u.client_mismatch_needs_fit(&host_u.state.borrow()));
    Ok(())
}

#[test]
fn settings_many_display_changes_while_minimized_restores_once_fast() -> Result<()> {
    let (tx, _rx) = Latest::channel();
    let host = create(super::samples::model(0).data, 0, tx, Status::Off)?;
    cloak_window(host.h)?;
    unsafe {
        let _ = ShowWindow(host.h, SW_SHOWMINNOACTIVE);
    }
    assert!(unsafe { IsIconic(host.h).as_bool() });
    let fits_before = host.fit_count.get();

    // Send 500 WM_DISPLAYCHANGE and 20 WM_DPICHANGED while minimized.
    for i in 0..500u32 {
        unsafe {
            SendMessageW(
                host.h,
                WM_DISPLAYCHANGE,
                Some(WPARAM(32)),
                Some(LPARAM(((1080isize + (i as isize % 2)) << 16) | 1920)),
            );
        }
        if i % 25 == 0 {
            let dpi = if (i / 25) % 2 == 0 { 144usize } else { 96usize };
            let suggested = RECT {
                left: 80,
                top: 80,
                right: 80 + scaled(W, dpi as u32) + 16,
                bottom: 80 + scaled(H, dpi as u32) + 39,
            };
            unsafe {
                SendMessageW(
                    host.h,
                    WM_DPICHANGED,
                    Some(WPARAM((dpi << 16) | dpi)),
                    Some(LPARAM((&raw const suggested) as isize)),
                );
            }
        }
    }
    // No fit occurred while minimized, and no REFLOW flood was queued.
    assert_eq!(host.fit_count.get(), fits_before);
    assert!(!host.reflow_posted.get());

    // Restore (still cloaked) and drain any messages: must do at most one fit and complete rapidly.
    let t0 = std::time::Instant::now();
    unsafe {
        let _ = ShowWindow(host.h, SW_SHOWNOACTIVATE);
    }
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, Some(host.h), 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            let _ = DispatchMessageW(&msg);
        }
    }
    let elapsed = t0.elapsed();
    let fits_on_restore = host.fit_count.get() - fits_before;
    assert!(
        (1..=2).contains(&fits_on_restore),
        "expected single fit on restore after 500 display changes, got {fits_on_restore}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "restore after 500 minimized display changes took {elapsed:?} (expected < 500 ms)"
    );
    Ok(())
}

#[test]
fn help_and_bug_report_click_handlers_build_exact_urls_without_opening_browser() -> Result<()> {
    use screenz_core::report_url::{
        BUG_REPORT_BASE_URL, DisplaySpec, HELP_PAGE_URL, format_os_summary,
    };

    reset_system_info_read_count_for_test();
    clear_last_opened_url_for_test();

    // 1. OpenHelpPage click handler records exact SUPPORT.md URL and reads no system info.
    open_help_page(HWND::default())?;
    assert_eq!(
        last_opened_url_for_test().as_deref(),
        Some("https://github.com/ScottN-PV/screenz/blob/main/SUPPORT.md")
    );
    assert_eq!(help_page_url(), HELP_PAGE_URL);
    assert_eq!(
        system_info_read_count_for_test(),
        0,
        "help page click handler must not read system info"
    );

    // 2. Pure bug report URL construction with injected values (independent of host hardware).
    let injected_os = format_os_summary(
        None,
        Some("24H2"),
        Some("26100"),
        Some(2605),
        &[
            DisplaySpec {
                width: 2560,
                height: 1440,
                scale_percent: 125,
            },
            DisplaySpec {
                width: 1920,
                height: 1080,
                scale_percent: 100,
            },
        ],
    );
    let injected_url = bug_report_url_from_os(injected_os.as_deref());
    assert_eq!(
        injected_url,
        format!(
            "{BUG_REPORT_BASE_URL}&version={}&os=Windows%2011%2024H2%20%28build%2026100.2605%29%2C%202%20displays%3A%202560x1440%20at%20125%25%2C%201920x1080%20at%20100%25",
            env!("CARGO_PKG_VERSION")
        )
    );
    let version_only = bug_report_url_from_os(None);
    assert_eq!(
        version_only,
        format!(
            "{BUG_REPORT_BASE_URL}&version={}",
            env!("CARGO_PKG_VERSION")
        )
    );

    // 3. ReportBug click handler records a valid bug-report URL starting with the fixed prefix
    //    and performs exactly one on-demand system info read without opening a browser.
    clear_last_opened_url_for_test();
    open_bug_report(HWND::default())?;
    assert_eq!(system_info_read_count_for_test(), 1);
    let opened_bug_url =
        last_opened_url_for_test().expect("ReportBug handler must pass URL to open_https_url");
    let expected_prefix = format!(
        "{BUG_REPORT_BASE_URL}&version={}",
        env!("CARGO_PKG_VERSION")
    );
    assert!(
        opened_bug_url.starts_with(&expected_prefix),
        "unexpected bug report URL: {opened_bug_url}"
    );
    assert!(opened_bug_url.is_ascii());
    assert_eq!(opened_bug_url.matches('?').count(), 1);
    for forbidden in [' ', '"', '\'', '<', '>', '#', '\r', '\n', '\t', '\0'] {
        assert!(
            !opened_bug_url.contains(forbidden),
            "forbidden char in URL: {opened_bug_url}"
        );
    }

    // 4. SourceCode handler records exact repo URL, and non-https URLs are rejected without recording.
    open_source_code(HWND::default())?;
    assert_eq!(last_opened_url_for_test().as_deref(), Some(SOURCE_REPO_URL));
    assert!(
        open_https_url(HWND::default(), "http://example.com", "rejected").is_err(),
        "non-https URLs must be rejected"
    );
    assert_eq!(
        last_opened_url_for_test().as_deref(),
        Some(SOURCE_REPO_URL),
        "rejected URL must not be recorded"
    );
    Ok(())
}

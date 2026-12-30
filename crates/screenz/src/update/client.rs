use super::*;
use std::{
    os::windows::process::CommandExt,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*, System::Threading::BELOW_NORMAL_PRIORITY_CLASS, UI::WindowsAndMessaging::*,
};

pub const INSTALL: u32 = WM_APP + 132;
pub const CHECK: u32 = WM_APP + 133;
pub const REDRAW: u32 = WM_APP + 134;
pub const SAVE: u32 = WM_APP + 135;
pub const SAVE_FAILED: u32 = WM_APP + 136;
pub const REFUSE_EDITS: usize = 0;
pub const REFUSE_MEMORY: usize = 1;
pub const REFUSE_BUSY: usize = 2;
pub const TIMER: usize = 841;
static ENDING: AtomicBool = AtomicBool::new(false);
pub fn ending(value: bool) {
    ENDING.store(value, Ordering::Release)
}
pub fn is_ending() -> bool {
    ENDING.load(Ordering::Acquire)
}
#[derive(Clone, Default)]
pub struct Status {
    pub version: String,
    pub notes: String,
    pub last: String,
    pub notice: String,
    pub notice_global: bool,
}
impl Status {
    pub fn button(&self) -> Option<String> {
        if crate::policy::cached().disable_update_check {
            return None;
        }
        (!self.version.is_empty()).then(|| format!("Update to {}", self.version))
    }
    pub fn is_global_notice(&self) -> bool {
        !self.notice.is_empty() && self.notice_global
    }
}
static STATE: Mutex<Option<Status>> = Mutex::new(None);
pub fn status() -> Status {
    STATE.lock().unwrap().clone().unwrap_or_default()
}
#[cfg(test)]
pub struct TestStatusGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}
#[cfg(test)]
impl Drop for TestStatusGuard {
    fn drop(&mut self) {
        ENDING.store(false, Ordering::Release);
        *STATE.lock().unwrap() = None;
    }
}
#[cfg(test)]
pub fn set_status_for_test(state: Status) -> TestStatusGuard {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    ENDING.store(false, Ordering::Release);
    *STATE.lock().unwrap() = Some(state);
    TestStatusGuard { _guard }
}
fn send(class: windows::core::PCWSTR, msg: u32, param: usize) -> Result<()> {
    unsafe {
        let h = FindWindowW(class, None)?;
        PostMessageW(Some(h), msg, WPARAM(param), LPARAM(0))?;
    }
    Ok(())
}
pub fn request(msg: u32) -> Result<()> {
    send(identity::EDGE, msg, 0)
}
pub fn request_with(msg: u32, param: usize) -> Result<()> {
    send(identity::EDGE, msg, param)
}
fn publish(state: Status) {
    *STATE.lock().unwrap() = Some(state);
    let _ = send(identity::SETTINGS, REDRAW, 0);
    let _ = send(identity::HISTORY, REDRAW, 0);
}
fn snapshot(consume_failed: bool) -> Result<Status> {
    let _com = Apartment::new(COINIT_MULTITHREADED)?;
    let store = Store::open()?;
    let mut status = Status::default();
    if let Ok(time) = store.read("checked", 32) {
        status.last = String::from_utf8(time)?;
    }
    if !crate::policy::current().disable_update_check
        && let Ok((r, _)) = store.ready()
    {
        status.version = r.version;
        status.notes = r.notes;
    }
    if store.read("failed", 64).is_ok() {
        if consume_failed {
            store.remove("failed");
        }
        status.notice = if status.version.is_empty() {
            "Update failed. Restored previous version."
        } else {
            "Update failed. Try again."
        }
        .into();
        status.notice_global = true;
    }
    if consume_failed {
        store.clean_temps();
    }
    Ok(status)
}
fn confirm_update() -> Result<Status> {
    let _com = Apartment::new(COINIT_MULTITHREADED)?;
    let store = Store::open()?;
    let mut status = snapshot(false)?;
    if let Ok(b) = store.read("signed.bin", feed::META + 64)
        && let Ok(r) = Release::read(&b)
        && r.version == env!("CARGO_PKG_VERSION")
    {
        store.write_retry("ready", r.version.as_bytes(), Duration::from_secs(5))?;
        status.version.clear();
        status.notes.clear();
        status.notice = format!("Updated to {}", r.version);
        status.notice_global = true;
        crate::log::record(&status.notice);
    }
    Ok(status)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Load,
    Confirm,
    Check { manual: bool },
    Install,
}
type Job = JoinHandle<std::result::Result<Status, String>>;
#[derive(Default)]
pub struct Client {
    active: Option<(Work, Job)>,
    closing: Option<Instant>,
    closing_from_window: bool,
    notice_until: Option<Instant>,
    boot: bool,
    enabled: bool,
    mta_failed: bool,
    auto: bool,
    check_due: bool,
    #[cfg(test)]
    last_timer_ms: Option<u32>,
    #[cfg(test)]
    schedule_calls: usize,
}
const FIRST_CHECK_MS: u32 = 60_000;
const PERIODIC_CHECK_MS: u32 = 6 * 3600 * 1000;

impl Client {
    pub fn init(&mut self, tab: &crate::Tab, after_setup: bool, recovered: bool) -> Result<()> {
        self.enabled = installed();
        if !self.enabled {
            return Ok(());
        }
        if let Err(e) = keep_mta_alive() {
            self.enabled = false;
            self.mta_failed = true;
            crate::log::record(format!("updates disabled: {e}"));
            return Ok(());
        }
        self.boot = after_setup;
        // After a crash recovery restart, wait the full 6-hour period so an update
        // check cannot trigger a 60-second crash loop.
        self.schedule(
            tab,
            if recovered {
                PERIODIC_CHECK_MS
            } else {
                FIRST_CHECK_MS
            },
        );
        self.start(Work::Load)
    }
    pub fn mark_boot(&mut self) {
        if self.enabled {
            self.boot = true;
        }
    }
    pub fn boot_pending(&self) -> bool {
        self.enabled && self.boot
    }
    fn schedule(&mut self, tab: &crate::Tab, delay_ms: u32) {
        self.auto = tab.config.updates;
        let blocked = crate::policy::cached().disable_update_check;
        #[cfg(test)]
        {
            self.schedule_calls += 1;
            self.last_timer_ms = (self.auto && !blocked).then_some(delay_ms);
        }
        unsafe {
            if self.auto && !blocked {
                SetTimer(Some(tab.hwnd), TIMER, delay_ms, None);
            } else {
                let _ = KillTimer(Some(tab.hwnd), TIMER);
                self.check_due = false;
            }
        }
    }
    pub fn sync_policy(&mut self, tab: &mut crate::Tab) -> Result<()> {
        if self.enabled {
            self.schedule(tab, FIRST_CHECK_MS);
            if self.active.is_none() && !crate::policy::cached().disable_update_check {
                let _ = self.start(Work::Load);
            }
        }
        tab.update_icon()?;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn configure_for_policy_test(
        &mut self,
        tab: &crate::Tab,
        delay_ms: u32,
        notice_until: Option<Instant>,
    ) {
        self.enabled = true;
        self.schedule(tab, delay_ms);
        self.notice_until = notice_until;
    }
    #[cfg(test)]
    pub(crate) fn last_timer_ms_for_test(&self) -> Option<u32> {
        self.last_timer_ms
    }
    #[cfg(test)]
    pub(crate) fn schedule_calls_for_test(&self) -> usize {
        self.schedule_calls
    }
    #[cfg(test)]
    pub(crate) fn notice_until_for_test(&self) -> Option<Instant> {
        self.notice_until
    }
    #[cfg(test)]
    pub(crate) fn join_active_for_test(&mut self) {
        if let Some((_, job)) = self.active.take() {
            let _ = job.join();
        }
    }
    fn begin_action(&mut self, work: Work) -> Status {
        if work != Work::Load {
            self.notice_until = None;
        }
        let mut next = status();
        if work == (Work::Check { manual: true }) {
            next.notice = "Checking for updates…".into();
            next.notice_global = false;
        }
        if work == Work::Install {
            next.notice = "Installing update…".into();
            next.notice_global = true;
        }
        next
    }
    fn start(&mut self, work: Work) -> Result<()> {
        let next = self.begin_action(work);
        let version = next.version.clone();
        let policy_inherit = crate::policy::capture_for_worker();
        let job = thread::Builder::new()
            .name("Update status".into())
            .spawn(move || {
                let _policy_guard = crate::policy::install_for_worker(policy_inherit);
                let result = (|| -> Result<Status> {
                    match work {
                        Work::Check { manual } => {
                            if crate::policy::current().disable_update_check {
                                return Err(crate::policy::UPDATES_MANAGED_MESSAGE.into());
                            }
                            let exe = installed_path()?;
                            let mut cmd = std::process::Command::new(&exe);
                            cmd.arg("--update-check")
                                .current_dir(system32_dir())
                                .creation_flags(BELOW_NORMAL_PRIORITY_CLASS.0);
                            let ok = cmd.status()?.success();
                            let mut s = snapshot(false)?;
                            if !ok {
                                crate::log::record("update check unavailable");
                                if manual {
                                    s.notice = "Could not check for updates.".into();
                                    s.notice_global = false;
                                }
                            } else if s.version.is_empty() && manual {
                                s.notice = "Screenz is up to date.".into();
                                s.notice_global = false;
                            }
                            Ok(s)
                        }
                        Work::Install => {
                            if ENDING.load(Ordering::Acquire) {
                                return Err("sign-out".into());
                            }
                            if crate::policy::current().disable_update_check {
                                return Err(crate::policy::UPDATES_MANAGED_MESSAGE.into());
                            }
                            let store = Store::open()?;
                            store.remove("failed");
                            let mut helper = apply::start(&store, &version)?;
                            if !helper.wait()?.success() {
                                // Clear the marker so future unrelated restarts stay quiet;
                                // this resident process displays the failure notice now.
                                store.remove("failed");
                                return Err("setup failed".into());
                            }
                            snapshot(false)
                        }
                        Work::Confirm => confirm_update(),
                        Work::Load => snapshot(true),
                    }
                })();
                // Wake the resident message loop so finished work publishes immediately.
                let _ = send(identity::EDGE, WM_NULL, 0);
                result.map_err(|e| e.to_string())
            })?;
        self.active = Some((work, job));
        if matches!(work, Work::Check { manual: true } | Work::Install) {
            publish(next);
        }
        Ok(())
    }
    fn fail(&mut self, why: &str, from_window: bool, tab: &mut crate::Tab) -> Result<()> {
        self.closing = None;
        self.closing_from_window = false;
        self.notice_until =
            (!why.starts_with("Update failed")).then(|| Instant::now() + Duration::from_secs(8));
        crate::log::record(format!("update notice: {why}"));
        let mut s = status();
        s.notice = why.into();
        s.notice_global = true;
        publish(s);
        tab.update_icon()?;
        if !from_window {
            tab.update_notice()?;
        }
        Ok(())
    }
    pub fn action(
        &mut self,
        msg: u32,
        param: usize,
        tab: &mut crate::Tab,
        shared: &crate::history::Shared,
    ) -> Result<()> {
        if msg == SAVE_FAILED {
            if self.closing.take().is_some() {
                let from_window = self.closing_from_window;
                let why = match param {
                    REFUSE_MEMORY => "Save your captures first.",
                    REFUSE_BUSY => "Finish saving before updating.",
                    _ => "Cannot update. Save edits first.",
                };
                return self.fail(why, from_window, tab);
            }
            return Ok(());
        }
        if crate::policy::current().disable_update_check {
            if msg == WM_TIMER {
                unsafe {
                    let _ = KillTimer(Some(tab.hwnd), TIMER);
                }
                self.check_due = false;
                return Ok(());
            }
            if matches!(msg, CHECK | INSTALL) {
                return self.fail(crate::policy::UPDATES_MANAGED_MESSAGE, param != 0, tab);
            }
        }
        if !self.enabled {
            if msg == WM_TIMER {
                return Ok(());
            }
            let why = if self.mta_failed {
                "Updates are not available. Restart Screenz."
            } else {
                "Install Screenz first."
            };
            return self.fail(why, param != 0, tab);
        }
        if ENDING.load(Ordering::Acquire) {
            return Ok(());
        }
        if msg == WM_TIMER && self.auto {
            unsafe {
                SetTimer(Some(tab.hwnd), TIMER, PERIODIC_CHECK_MS, None);
            }
            self.check_due = true;
            return Ok(());
        }
        if let Some((work, _)) = &self.active {
            if msg == INSTALL && matches!(work, Work::Check { .. }) {
                return self.fail(
                    "Checking for updates. Try again in a moment.",
                    param != 0,
                    tab,
                );
            }
            return Ok(());
        }
        if self.closing.is_some() {
            return Ok(());
        }
        if msg == CHECK {
            if self.boot {
                return Ok(());
            }
            return self.start(Work::Check { manual: true });
        }
        if msg != INSTALL || status().version.is_empty() {
            return Ok(());
        }
        let from_window = param != 0;
        if !shared
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            return self.fail("Save your captures first.", from_window, tab);
        }
        let handle = shared.window.load(Ordering::Acquire);
        if handle == -1 {
            self.fail("Finish saving before updating.", from_window, tab)?;
        } else if handle != 0 {
            shared.post(&shared.window, SAVE)?;
            self.notice_until = None;
            self.closing = Some(Instant::now() + Duration::from_secs(6));
            self.closing_from_window = from_window;
        } else if shared.setup_busy() {
            self.fail("Finish saving before updating.", from_window, tab)?;
        } else {
            self.start(Work::Install)?;
        }
        Ok(())
    }
    pub fn tick(
        &mut self,
        tab: &mut crate::Tab,
        shared: &crate::history::Shared,
        ready: bool,
    ) -> Result<()> {
        if self.notice_until.is_some_and(|t| Instant::now() >= t) {
            self.notice_until = None;
            let mut s = status();
            if !s.notice.is_empty() && !s.notice.starts_with("Update failed") {
                s.notice.clear();
                s.notice_global = false;
                publish(s);
                tab.update_icon()?;
            }
        }
        if !self.enabled {
            return Ok(());
        }
        #[cfg(feature = "setup-test")]
        {
            if let Ok(p) = crate::config::path("LOCALAPPDATA", "test-memory-capture")
                && fs::remove_file(p).is_ok()
            {
                let key = crate::history::files::Key {
                    ticks: crate::history::files::utc_now(),
                    width: 16,
                    height: 16,
                };
                shared
                    .session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, crate::history::files::SessionImage::new(vec![0; 64]));
                crate::log::record("test memory capture added");
            }
            if let Ok(p) = crate::config::path("LOCALAPPDATA", "test-clear-memory")
                && fs::remove_file(p).is_ok()
            {
                shared
                    .session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                crate::log::record("test memory capture cleared");
            }
            if ready
                && self.active.is_none()
                && self.closing.is_none()
                && !status().version.is_empty()
                && Store::open().is_ok_and(|s| fs::remove_file(s.path.join("test-click")).is_ok())
            {
                self.action(INSTALL, 0, tab, shared)?;
            }
        }
        if self.auto != tab.config.updates {
            self.schedule(tab, FIRST_CHECK_MS);
        }
        if self.boot && ready && self.active.is_none() {
            // Keep self.boot true until Work::Confirm succeeds so a transient write
            // failure retries instead of causing a false rollback.
            self.start(Work::Confirm)?;
        }
        if let Some(end) = self.closing {
            if ENDING.load(Ordering::Acquire) {
                self.closing = None;
                self.closing_from_window = false;
            } else if !shared.setup_busy() {
                let from_window = self.closing_from_window;
                self.closing = None;
                self.closing_from_window = false;
                if !shared
                    .session
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_empty()
                {
                    return self.fail("Save your captures first.", from_window, tab);
                }
                if crate::policy::current().disable_update_check {
                    self.check_due = false;
                    return self.fail(crate::policy::UPDATES_MANAGED_MESSAGE, from_window, tab);
                }
                self.start(Work::Install)?;
            } else if Instant::now() >= end {
                let from_window = self.closing_from_window;
                return self.fail("Cannot update. Save edits first.", from_window, tab);
            }
        }
        if self.active.as_ref().is_some_and(|(_, h)| h.is_finished()) {
            let (work, h) = self.active.take().unwrap();
            match h
                .join()
                .map_err(|_| "worker stopped".to_owned())
                .and_then(|v| v)
            {
                Ok(mut s) => {
                    if work == Work::Confirm {
                        self.boot = false;
                    }
                    let old = status();
                    if old.notice.starts_with("Updated to ") && work == Work::Load {
                        s.notice = old.notice.clone();
                        s.notice_global = true;
                    }
                    let updated = work == Work::Confirm && s.notice.starts_with("Updated to ");
                    if updated {
                        self.notice_until = Some(Instant::now() + Duration::from_secs(8));
                    }
                    let notify =
                        updated || (work == Work::Load && s.notice.starts_with("Update failed"));
                    let changed = s.version != old.version || s.notice != old.notice;
                    publish(s);
                    if changed {
                        tab.update_icon()?;
                    }
                    if notify {
                        tab.update_notice()?;
                    }
                }
                Err(e) => {
                    crate::log::record(format!("update: {e}"));
                    if work != Work::Confirm && !ENDING.load(Ordering::Acquire) {
                        let msg = if e.contains(crate::policy::UPDATES_MANAGED_MESSAGE) {
                            crate::policy::UPDATES_MANAGED_MESSAGE
                        } else {
                            "Update failed. Try again."
                        };
                        self.fail(msg, false, tab)?;
                    }
                }
            }
        }
        if self.check_due
            && !self.boot
            && self.active.is_none()
            && self.closing.is_none()
            && !ENDING.load(Ordering::Acquire)
        {
            self.check_due = false;
            if self.auto {
                if crate::policy::current().disable_update_check {
                    unsafe {
                        let _ = KillTimer(Some(tab.hwnd), TIMER);
                    }
                } else {
                    self.start(Work::Check { manual: false })?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use screenz_win::QpcClock;

    #[test]
    fn sign_out_blocks_and_cancels_update_install() -> Result<()> {
        let mut tab = crate::Tab::new(QpcClock::new()?, Config::default(), true)?;
        let shared = crate::history::Shared::default();
        let mut client = Client {
            enabled: true,
            closing: Some(Instant::now() + Duration::from_secs(6)),
            ..Default::default()
        };
        let _status = set_status_for_test(Status {
            version: "0.9.1".into(),
            ..Default::default()
        });
        ending(true);
        client.action(INSTALL, 0, &mut tab, &shared)?;
        assert!(client.active.is_none());
        client.tick(&mut tab, &shared, true)?;
        assert!(client.closing.is_none());
        assert!(client.active.is_none());
        ending(false);
        Ok(())
    }

    #[test]
    fn duplicate_click_and_sentinel_and_memory_captures() -> Result<()> {
        let mut tab = crate::Tab::new(QpcClock::new()?, Config::default(), true)?;
        let shared = crate::history::Shared::default();
        let mut client = Client {
            enabled: true,
            ..Default::default()
        };
        let _status = set_status_for_test(Status {
            version: "0.9.1".into(),
            ..Default::default()
        });
        // Sentinel -1 (History opening) must be treated as busy, never broadcast.
        shared.window.store(-1, Ordering::Release);
        client.action(INSTALL, 1, &mut tab, &shared)?;
        assert!(client.closing.is_none());
        assert!(client.active.is_none());
        assert_eq!(status().notice, "Finish saving before updating.");
        assert!(status().is_global_notice());

        // In-memory capture (history=off, after_editor=on) must block update.
        shared.window.store(0, Ordering::Release);
        let key = crate::history::files::Key {
            ticks: 133000000000000001,
            width: 10,
            height: 10,
        };
        shared
            .session
            .lock()
            .unwrap()
            .insert(key, crate::history::files::SessionImage::new(vec![1, 2, 3]));
        client.action(INSTALL, 1, &mut tab, &shared)?;
        assert!(client.closing.is_none());
        assert!(client.active.is_none());
        assert_eq!(status().notice, "Save your captures first.");
        assert!(status().is_global_notice());
        assert!(!shared.session.lock().unwrap().is_empty());
        shared.session.lock().unwrap().clear();

        let fake_hwnd = tab.hwnd.0 as isize;
        shared.window.store(fake_hwnd, Ordering::Release);
        client.action(INSTALL, 0, &mut tab, &shared)?;
        let first_deadline = client.closing.unwrap();
        std::thread::sleep(Duration::from_millis(20));
        // Second click must not start another closing cycle or spawn a helper.
        client.action(INSTALL, 0, &mut tab, &shared)?;
        assert_eq!(client.closing, Some(first_deadline));
        assert!(client.active.is_none());
        // Save failure cancels closing immediately and surfaces the notice.
        client.action(SAVE_FAILED, REFUSE_EDITS, &mut tab, &shared)?;
        assert!(client.closing.is_none());
        assert_eq!(status().notice, "Cannot update. Save edits first.");
        shared.window.store(0, Ordering::Release);
        Ok(())
    }

    #[test]
    fn check_is_ignored_while_boot_confirmation_is_pending() -> Result<()> {
        let mut tab = crate::Tab::new(QpcClock::new()?, Config::default(), true)?;
        let shared = crate::history::Shared::default();
        let mut client = Client {
            enabled: true,
            boot: true,
            ..Default::default()
        };
        let _status = set_status_for_test(Status::default());
        client.action(CHECK, 0, &mut tab, &shared)?;
        assert!(client.active.is_none());
        Ok(())
    }

    #[test]
    fn install_during_check_notifies_and_refusals_expire() -> Result<()> {
        let mut tab = crate::Tab::new(QpcClock::new()?, Config::default(), true)?;
        let shared = crate::history::Shared::default();
        let _status = set_status_for_test(Status {
            version: "0.10.1".into(),
            ..Default::default()
        });
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let job = thread::spawn(move || {
            let _ = rx.recv();
            Ok(Status::default())
        });
        let mut client = Client {
            enabled: true,
            active: Some((Work::Check { manual: true }, job)),
            ..Default::default()
        };
        client.action(INSTALL, 1, &mut tab, &shared)?;
        assert_eq!(
            status().notice,
            "Checking for updates. Try again in a moment."
        );
        assert!(client.notice_until.is_some());
        // Expiring notice_until clears the refusal banner.
        client.notice_until = Some(Instant::now() - Duration::from_secs(1));
        client.tick(&mut tab, &shared, true)?;
        assert!(status().notice.is_empty());
        let _ = tx.send(());
        if let Some((_, h)) = client.active.take() {
            let _ = h.join();
        }
        Ok(())
    }

    #[test]
    fn new_action_clears_old_notice_timer_and_mta_failure_reports_message() -> Result<()> {
        let mut tab = crate::Tab::new(QpcClock::new()?, Config::default(), true)?;
        let shared = crate::history::Shared::default();
        let _status = set_status_for_test(Status {
            version: "0.10.1".into(),
            ..Default::default()
        });
        // An old notice timer must be cleared when a new action starts.
        let mut client = Client {
            enabled: true,
            notice_until: Some(Instant::now() - Duration::from_secs(1)),
            ..Default::default()
        };
        let fake_hwnd = tab.hwnd.0 as isize;
        shared.window.store(fake_hwnd, Ordering::Release);
        client.action(INSTALL, 1, &mut tab, &shared)?;
        assert!(client.notice_until.is_none());
        client.closing = None;
        shared.window.store(0, Ordering::Release);

        client.notice_until = Some(Instant::now() - Duration::from_secs(1));
        let next = client.begin_action(Work::Check { manual: true });
        publish(next);
        assert!(client.notice_until.is_none());
        assert_eq!(status().notice, "Checking for updates…");
        client.tick(&mut tab, &shared, true)?;
        assert_eq!(status().notice, "Checking for updates…");

        // If MTA initialization failed, clicking Update shows the restart message.
        let mut disabled = Client {
            enabled: false,
            mta_failed: true,
            ..Default::default()
        };
        disabled.action(INSTALL, 1, &mut tab, &shared)?;
        assert_eq!(
            status().notice,
            "Updates are not available. Restart Screenz."
        );
        Ok(())
    }

    #[test]
    fn memory_capture_refusal_uses_closing_from_window_flag() -> Result<()> {
        let mut tab = crate::Tab::new(QpcClock::new()?, Config::default(), true)?;
        let cloak = 1i32;
        unsafe {
            windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                tab.hwnd,
                windows::Win32::Graphics::Dwm::DWMWA_CLOAK,
                (&raw const cloak).cast(),
                4,
            )?;
        }
        tab.screens.push(crate::geometry::Screen {
            name: "test".into(),
            bounds: screenz_core::Rect::new(0, 0, 1920, 1080),
            work: screenz_core::Rect::new(0, 0, 1920, 1040),
            dpi: 96,
        });
        let shared = crate::history::Shared::default();
        let _status = set_status_for_test(Status {
            version: "0.11.1".into(),
            ..Default::default()
        });
        shared.session.lock().unwrap().insert(
            crate::history::files::Key {
                ticks: 1,
                width: 16,
                height: 16,
            },
            crate::history::files::SessionImage::new(vec![1, 2, 3]),
        );

        // When update started from the window (closing_from_window = true), no widget toast is shown.
        let mut client = Client {
            enabled: true,
            closing: Some(Instant::now() + Duration::from_secs(10)),
            closing_from_window: true,
            ..Default::default()
        };
        client.tick(&mut tab, &shared, true)?;
        assert_eq!(status().notice, "Save your captures first.");
        assert!(!tab.has_notice());
        assert!(client.closing.is_none());
        assert!(!client.closing_from_window);

        // When update started from outside the window (closing_from_window = false), widget toast is shown.
        let mut client2 = Client {
            enabled: true,
            closing: Some(Instant::now() + Duration::from_secs(10)),
            closing_from_window: false,
            ..Default::default()
        };
        client2.tick(&mut tab, &shared, true)?;
        assert_eq!(status().notice, "Save your captures first.");
        assert!(tab.has_notice());
        Ok(())
    }

    #[test]
    fn deferred_ocr_runs_once_only_when_boot_pending_is_false() -> Result<()> {
        let dir = crate::history::files::Temp::new();
        let folder = crate::history::files::Folder::open(&dir.0)?;
        let key = crate::history::files::Key {
            ticks: crate::history::files::utc_now(),
            width: 32,
            height: 24,
        };
        std::fs::File::create(folder.path(key, false))?;
        folder.write_ocr(key, b"SZO\x01deferred")?;
        assert!(folder.ocr_path(key).is_file());

        // Start in `--after-setup` mode (`maintenance = false`) with history_search = off:
        // startup cleanup is deferred until `boot_pending()` becomes false.
        let cfg_off = crate::config::Config {
            history_search: false,
            ..Default::default()
        };
        let mut history =
            crate::history::History::start_in(&cfg_off, false, false, Some(dir.0.clone()));
        let mut client = Client {
            enabled: true,
            boot: true,
            ..Default::default()
        };
        assert!(client.boot_pending());

        // While boot_pending() is true, deferred OCR must not run.
        if !client.boot_pending() {
            history.start_deferred_ocr_in(&cfg_off, Some(dir.0.clone()));
        }
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            folder.ocr_path(key).is_file(),
            "deferred OCR must not run while boot_pending() is true"
        );

        // Once boot confirmation finishes (`boot_pending() == false`), deferred OCR runs ONCE.
        client.boot = false;
        assert!(!client.boot_pending());
        if !client.boot_pending() {
            history.start_deferred_ocr_in(&cfg_off, Some(dir.0.clone()));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && folder.ocr_path(key).exists() {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            !folder.ocr_path(key).exists(),
            "deferred OCR must run once boot_pending() becomes false"
        );

        // Calling again must be a one-shot no-op (second sidecar stays untouched).
        folder.write_ocr(key, b"SZO\x01second")?;
        if !client.boot_pending() {
            history.start_deferred_ocr_in(&cfg_off, Some(dir.0.clone()));
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            folder.ocr_path(key).is_file(),
            "start_deferred_ocr must run at most once"
        );
        history.shutdown();
        Ok(())
    }

    #[test]
    fn update_policy_blocks_network_requests_and_waiting_update_install() -> Result<()> {
        use crate::policy::{PolicyHive, UPDATES_MANAGED_MESSAGE, test_support::TestPolicyGuard};
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize},
        };

        let guard = TestPolicyGuard::new();

        // Start a local fake update HTTP server counting incoming connections.
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let requests = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let r = Arc::clone(&requests);
        let s = Arc::clone(&stop);
        let server = thread::spawn(move || {
            while !s.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let mut buf = [0u8; 1024];
                        let _ = stream.read(&mut buf);
                        r.fetch_add(1, Ordering::AcqRel);
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        );
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        // Policy off: loopback request reaches the fake server.
        let ok = super::http::get_from_loopback(port, "latest.json", 64)?;
        assert_eq!(ok, b"ok");
        assert_eq!(requests.load(Ordering::Acquire), 1);

        // Policy on: zero network requests, and waiting downloaded updates are never applied.
        guard.set_dword(PolicyHive::Hklm, "DisableUpdateCheck", 1);
        requests.store(0, Ordering::Release);

        let http_err = super::http::get_from_loopback(port, "latest.json", 64)
            .expect_err("http::get must refuse under DisableUpdateCheck");
        assert!(http_err.to_string().contains(UPDATES_MANAGED_MESSAGE));

        let check_err = crate::update::check().expect_err("update::check must refuse");
        assert!(check_err.to_string().contains(UPDATES_MANAGED_MESSAGE));

        let apply_err = super::apply::run("9.9.9").expect_err("apply::run must refuse");
        assert!(apply_err.to_string().contains(UPDATES_MANAGED_MESSAGE));

        // Status::button hides any waiting update in tray and settings (uses cache).
        let _ = crate::policy::refresh();
        let waiting = Status {
            version: "9.9.9".into(),
            notes: "Ready".into(),
            ..Default::default()
        };
        assert_eq!(waiting.button(), None);

        let mut tab = crate::Tab::new(QpcClock::new()?, Config::default(), true)?;
        let shared = crate::history::Shared::default();
        let _status = set_status_for_test(waiting);
        let mut client = Client {
            enabled: true,
            auto: true,
            ..Default::default()
        };

        // Manual check, manual install, timer check, and queued install after closing all refuse.
        client.action(CHECK, 1, &mut tab, &shared)?;
        assert!(client.active.is_none());
        assert_eq!(status().notice, UPDATES_MANAGED_MESSAGE);

        client.action(INSTALL, 1, &mut tab, &shared)?;
        assert!(client.active.is_none());
        assert!(client.closing.is_none());
        assert_eq!(status().notice, UPDATES_MANAGED_MESSAGE);

        client.action(WM_TIMER, 0, &mut tab, &shared)?;
        assert!(!client.check_due);
        assert!(client.active.is_none());

        client.check_due = true;
        client.closing = Some(Instant::now() + Duration::from_secs(6));
        client.tick(&mut tab, &shared, true)?;
        assert!(client.active.is_none());
        assert!(client.closing.is_none());
        assert!(!client.check_due);
        assert_eq!(status().notice, UPDATES_MANAGED_MESSAGE);

        assert_eq!(
            requests.load(Ordering::Acquire),
            0,
            "zero HTTP requests may reach the update endpoint when DisableUpdateCheck=1"
        );

        stop.store(true, Ordering::Release);
        let _ = server.join();
        Ok(())
    }
}

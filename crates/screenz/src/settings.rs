mod about;
mod ai_agents;
mod capture;
mod draw;
mod help;
mod history;
mod open_with;
#[cfg(test)]
mod samples;
mod sharing;
mod sound;
mod updates;
mod widget;
mod window;
use crate::{
    App, Result,
    config::Config,
    geometry::{Edge, Screen, TabSize},
    sound::Sound,
    startup::{self, Status},
};
use draw::Page;
use std::sync::{
    Arc,
    atomic::{AtomicIsize, Ordering},
    mpsc,
};
use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};

pub static RECORD: AtomicIsize = AtomicIsize::new(0);
pub const CAPTURE_KEY: u32 = WM_APP + 114;
const PAGES: [&str; 10] = [
    "Open with",
    "Capture",
    "Widget",
    "Sound",
    "History",
    "Sharing",
    "AI agents",
    "Updates",
    "Help",
    "About",
];
const PAGE_HISTORY: usize = 4;
const PAGE_SHARING: usize = 5;
const PAGE_AI_AGENTS: usize = 6;
const PAGE_UPDATES: usize = 7;
const PAGE_HELP: usize = 8;
#[cfg(test)]
const PAGE_ABOUT: usize = 9;
const W: i32 = 784;
const H: i32 = 558;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Nav(usize),
    Widget,
    Zone(usize),
    Keys,
    Record(usize),
    Tray,
    Click(usize),
    Startup,
    Pinned(usize),
    Desktop(usize),
    CopyPath,
    Editor,
    File,
    Folder,
    Format(bool),
    CopyCliPath,
    Strip,
    Size(usize),
    Side(Edge),
    Display(usize),
    Color(usize),
    ResetColors,
    Tone(Sound),
    Volume(i32),
    Keep,
    SearchText,
    Limit(bool),
    OpenFolder,
    Logs,
    OpenLicense,
    SourceCode,
    OpenHelpPage,
    ReportBug,
    Licenses,
    ShowWelcome,
    AutoCheck,
    Check,
    Install,
    Restore,
    Repair,
    Review,
    KeepCurrent,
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
    McpEnable,
    CopyMcpCommand,
}
use Action::*;
#[derive(Clone)]
struct Snapshot {
    c: Config,
    displays: Vec<Screen>,
    conflicts: [bool; 3],
    repair: bool,
    shared: Arc<crate::history::Shared>,
    policy: crate::policy::Policy,
}
struct Model {
    data: Snapshot,
    page: usize,
    status: Status,
    icons: [bool; 3],
    notice: String,
    editing: Option<(Action, String)>,
    share_cred_hint: Option<String>,
    share_cred_loaded: bool,
    share_draft_ak: String,
    share_draft_sk: crate::share::crypto::SecretString,
    share_test_note: Arc<std::sync::Mutex<String>>,
}
impl Model {
    fn page(&self) -> Page {
        let mut p = Page::new(self.page);
        let c = &self.data.c;
        match self.page {
            0 => open_with::draw(&mut p, c, self.status, self.icons),
            1 => capture::draw(&mut p, c),
            2 => widget::draw(&mut p, c, &self.data.displays),
            3 => sound::draw(&mut p, c),
            PAGE_HISTORY => history::draw(
                &mut p,
                c,
                self.data.repair,
                self.data.shared.limit_review(),
                self.data.shared.ocr.availability(),
                &self.data.policy,
            ),
            PAGE_SHARING => sharing::draw(
                &mut p,
                c,
                self.share_cred_hint.as_deref(),
                &self.share_draft_ak,
                !self.share_draft_sk.is_empty(),
                &self.data.policy,
            ),
            PAGE_AI_AGENTS => ai_agents::draw(&mut p, c, &self.data.policy),
            PAGE_UPDATES => updates::draw(&mut p, c, &self.data.policy),
            PAGE_HELP => help::draw(&mut p),
            _ => about::draw(&mut p, &self.data.policy),
        }
        if self.page == 0
            && let Some(i) = self.data.conflicts.iter().position(|v| *v)
        {
            p.note = format!(
                "{}   {}   Used by another program",
                ["Region", "Scrolling", "Editor"][i],
                c.keys()[i]
            );
        }
        if self.page == PAGE_SHARING && !self.data.policy.disable_sharing {
            let note = self
                .share_test_note
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if !note.is_empty() {
                p.note = note;
            } else if c.share.r2_missing_public_url() {
                p.note = "Warning: Cloudflare R2 API URLs return HTTP 403 publicly. Set a Public base URL."
                    .into();
            }
        }
        let status = crate::update::status();
        if !self.data.policy.disable_update_check
            && let Some(text) = status.button()
        {
            p.install(&text);
        }
        if !status.notice.is_empty() && (self.page == PAGE_UPDATES || status.is_global_notice()) {
            p.note = status.notice;
        }
        p
    }
}
struct Request {
    old: Config,
    plan: history::Plan,
    next: Config,
    restore: bool,
    preview: bool,
    retry: bool,
    accepted: mpsc::SyncSender<()>,
    reply: mpsc::Sender<(Snapshot, String)>,
}
type Inbox = Arc<std::sync::Mutex<mpsc::Receiver<Request>>>;
struct Latest {
    tx: mpsc::Sender<Request>,
    inbox: Inbox,
}
impl Latest {
    fn channel() -> (Self, Inbox) {
        let (tx, rx) = mpsc::channel();
        let inbox = Arc::new(std::sync::Mutex::new(rx));
        (
            Self {
                tx,
                inbox: inbox.clone(),
            },
            inbox,
        )
    }
    fn send(&self, request: Request) -> Result<()> {
        let pending = self.inbox.lock().unwrap();
        // The window sends the next change only after the previous request ended or timed out.
        let _ = pending.try_recv();
        self.tx
            .send(request)
            .map_err(|_| "Screenz is closing".into())
    }
}
pub struct Host {
    hwnd: Arc<AtomicIsize>,
    rx: Inbox,
    thread: std::thread::JoinHandle<()>,
}
impl Host {
    pub fn hwnd_raw(&self) -> isize {
        self.hwnd.load(Ordering::Acquire)
    }
}
#[cfg(test)]
pub(crate) struct TestSettingsModel(Model);
#[cfg(test)]
impl TestSettingsModel {
    pub(crate) fn set_policy(&mut self, policy: crate::policy::Policy) {
        self.0.data.policy = policy;
    }
    pub(crate) fn paint_96(&self) -> Result<()> {
        let p = self.0.page();
        let _ = p.paint(&self.0, 96)?;
        Ok(())
    }
}
#[cfg(test)]
pub(crate) fn test_model(page: usize, policy: crate::policy::Policy) -> TestSettingsModel {
    let mut m = samples::model(page);
    m.data.policy = policy;
    TestSettingsModel(m)
}
#[cfg(test)]
pub(crate) fn system_info_read_count_for_test() -> usize {
    window::system_info_read_count_for_test()
}
#[cfg(test)]
pub(crate) fn reset_system_info_read_count_for_test() {
    window::reset_system_info_read_count_for_test();
}
impl Drop for Host {
    fn drop(&mut self) {
        let h = self.hwnd.load(Ordering::Acquire);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(h as _)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}
impl App {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            c: self.tab.config.clone(),
            displays: self.tab.screens.clone(),
            conflicts: self.tab.conflicts(),
            repair: false,
            shared: self.history.shared.clone(),
            policy: crate::policy::current(),
        }
    }
    pub(super) fn open_settings(&mut self) -> Result<()> {
        if let Some(host) = &self.settings
            && !host.thread.is_finished()
        {
            let h = host.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let hwnd = HWND(h as _);
                    PostMessageW(Some(hwnd), window::FRONT, WPARAM(0), LPARAM(0))?;
                }
            }
            return Ok(());
        }
        let data = self.snapshot();
        let target = self.tab.hwnd.0 as isize;
        let hwnd = Arc::new(AtomicIsize::new(0));
        let handle = hwnd.clone();
        let (tx, rx) = Latest::channel();
        let thread = std::thread::Builder::new()
            .name("Screenz settings".into())
            .spawn(move || {
                if let Err(e) = window::run(data, target, tx, &handle) {
                    crate::log::record(format!("settings: {e}"))
                }
                handle.store(0, Ordering::Release);
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(target as _)),
                        crate::tab::APPLY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            })?;
        self.settings = Some(Host { hwnd, rx, thread });
        Ok(())
    }
    pub(super) fn apply_settings(&mut self) {
        let Some(host) = &self.settings else { return };
        let next = host.rx.lock().unwrap().try_recv();
        let mut req = match next {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.settings = None;
                return;
            }
            _ => return,
        };
        if req.accepted.send(()).is_err() {
            return;
        }
        let old = &self.tab.config;
        if !req.restore {
            let anchor = &mut req.next.anchor;
            if anchor.edge == req.old.anchor.edge {
                anchor.edge = old.anchor.edge
            }
            if anchor.display == req.old.anchor.display {
                anchor.display = old.anchor.display.clone()
            }
            anchor.position = old.anchor.position;
        }
        let changed = (old.sound, old.sound_volume) != (req.next.sound, req.next.sound_volume);
        let reviewed = req.plan.revision.is_some();
        let writer = reviewed
            || old.history != req.next.history
            || old.history_search != req.next.history_search
            || old.after != req.next.after
            || old.limits != req.next.limits
            || old.retention != req.next.retention;
        let apply = || -> Result<()> {
            if req.retry {
                self.tab.retry_keys()?;
            }
            if req.next != self.tab.config || req.restore || reviewed {
                req.plan.validate(&self.history.shared)?;
                self.tab.apply(req.next, req.restore)?;
                crate::share::set_active_config(self.tab.config.share.clone());
                if writer {
                    if reviewed || !self.tab.config.history {
                        self.history.shared.clear_review();
                    }
                    self.history
                        .configure(&self.tab.config, reviewed.then_some(req.plan.approved))?;
                    self.tab.attach_history(self.history.clone());
                }
                if changed {
                    self.sound = crate::sound::Player::new(
                        self.tab.config.sound,
                        self.tab.config.sound_volume,
                        self.clock,
                    );
                }
            }
            if req.preview {
                self.sound.scroll_success();
            }
            Ok(())
        };
        let message = apply().err().map_or_else(String::new, |e| e.to_string());
        let _ = req.reply.send((self.snapshot(), message));
    }
}

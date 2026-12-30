#![cfg_attr(not(test), windows_subsystem = "windows")]

// The COM implementation macro uses the absolute windows_core path.
extern crate self as windows_core;
pub use windows::core::{
    AsImpl, ComObject, ComObjectInner, ComObjectInterface, GUID, HRESULT, IInspectable,
    IInspectable_Vtbl, IUnknown, IUnknownImpl, Interface, InterfaceRef, StaticComObject, imp,
};

mod bench;
mod clipboard;
mod config;
mod geometry;
mod history;
mod identity;
mod library;
mod log;
mod policy;
mod restart;
mod safety;
mod scroll;
mod settings;
mod shapes;
mod share;
mod shell;
mod sound;
mod startup;
mod tab;
mod trace;
mod tray;
mod update;
mod welcome;

use crate::{
    clipboard::Publication,
    config::Config,
    geometry::Screen,
    safety::{Selection, Watchdog},
    tab::{Event, Tab},
    trace::Trace,
};
use screenz_win::{
    CaptureEngine, CaptureEvent, CaptureId, EngineConfig, MessagePump, OverlayConfig, OverlayId,
    OverlayInputKind, OverlayScene, PumpStatus, QpcClock, enable_per_monitor_dpi_v2,
};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        System::Threading::CreateMutexW,
        UI::{
            HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Instance(HANDLE);
impl Drop for Instance {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn main() -> Result<()> {
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    };
    unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)? };
    #[cfg(feature = "setup-test")]
    if env!("CARGO_PKG_VERSION").ends_with(".1")
        && std::env::args().nth(1).as_deref() == Some("--after-setup")
    {
        if config::path("LOCALAPPDATA", "test-bad-start")?.exists() {
            return Ok(());
        }
        if config::path("LOCALAPPDATA", "test-hang-before-mutex")?.exists() {
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
    }
    let clock = QpcClock::new()?;
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some("--update-check") && args.next().is_none() {
        return update::check();
    }
    if mode.as_deref() == Some("--share-worker") && args.next().is_none() {
        return share::run_worker();
    }
    if mode.as_deref() == Some("--update-apply") {
        let version = args.next().ok_or("missing version")?;
        if args.next().is_some() {
            return Err("one version expected".into());
        }
        return update::apply_update(&version);
    }
    if let Some(action) = shell::Launch::parse(mode.as_deref()) {
        if args.next().is_some() {
            return Err("one command expected".into());
        }
        return resident(clock, Some(restart::Chain::default()), action);
    }
    if mode.as_deref() == Some("--desktop-editor") && args.next().is_none() {
        return shell::desktop_editor();
    }
    if mode.as_deref() == Some("--uninstall-options") && args.next().is_none() {
        return shell::uninstall_options();
    }
    if mode.as_deref() == Some("--remove-shortcuts") && args.next().is_none() {
        return shell::cleanup();
    }
    if let Some(chain) = restart::resident_mode(mode.as_deref(), args.by_ref())? {
        return resident(clock, Some(chain), shell::Launch::Background);
    }
    if mode.is_some() {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // A caller with redirected handles can have no console.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    if args.next().is_some() {
        return Err("expected --smoke, --bench-paths or --trace-summary".into());
    }
    match mode.as_deref() {
        Some("--smoke") => resident(clock, None, shell::Launch::Background),
        Some("--bench-paths") => {
            enable_per_monitor_dpi_v2()?;
            bench::run(clock)
        }
        Some("--trace-summary") => Ok(trace::summary(clock)?),
        _ => Err("expected --smoke, --bench-paths or --trace-summary".into()),
    }
}

fn resident(clock: QpcClock, chain: Option<restart::Chain>, launch: shell::Launch) -> Result<()> {
    let smoke = chain.is_none();
    enable_per_monitor_dpi_v2()?;
    if !smoke {
        unsafe {
            windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(identity::APP)?;
        }
    }
    let name = if smoke {
        w!("Local\\Screenz.Smoke")
    } else {
        identity::INSTANCE
    };
    let _instance = Instance(unsafe { CreateMutexW(None, false, name)? });
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if smoke {
            return Err("Screenz smoke test is already running".into());
        }
        return tab::request_launch(tab::TITLE, launch);
    }
    #[cfg(feature = "setup-test")]
    if !smoke
        && env!("CARGO_PKG_VERSION").ends_with(".1")
        && launch == shell::Launch::Installed
        && config::path("LOCALAPPDATA", "test-hang-mutex")?.exists()
    {
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }
    safety::install_panic_hook();
    let recovered = chain.as_ref().is_some_and(restart::Chain::recovered);
    if let Some(chain) = chain {
        let armed = chain.arm();
        log::start();
        if let Err(e) = armed {
            log::record(format!("restart unavailable: {e}"));
        }
        restart::report();
    }
    let result = run_instance(clock, smoke, launch, recovered);
    restart::shutdown();
    if !smoke {
        match &result {
            Ok(()) => log::end(format_args!("quit")),
            Err(error) => log::end(format_args!("error={error}")),
        }
    }
    result
}

fn run_instance(
    clock: QpcClock,
    smoke: bool,
    launch: shell::Launch,
    recovered: bool,
) -> Result<()> {
    let mut app = App::initialize(clock, smoke, launch != shell::Launch::Installed)?;
    if smoke {
        if !app
            .pump
            .run_until(&mut app.engine, Duration::from_secs(8), |e| {
                e.all_displays_ready()
            })?
        {
            return Err("smoke: engine did not warm up".into());
        }
        if !safety::on_input_desktop() {
            return Err("smoke: inactive input desktop".into());
        }
        app.prepare(false)?;
        app.pump.run_for(&mut app.engine, Duration::from_secs(2))?;
        if app.overlays.is_empty()
            || !app.engine.all_displays_ready()
            || app.engine.system_events_seen() != app.epoch
        {
            return Err("smoke: display state changed".into());
        }
        for o in &app.overlays {
            if !o.app_cloaked() {
                return Err("smoke: lost application cloak".into());
            }
            if app.engine.overlay_last_present_qpc(o.id)?.is_some() {
                return Err("smoke: unexpected present".into());
            }
        }
        println!(
            "Smoke passed. {} cloaked overlays. No presents.",
            app.overlays.len()
        );
        return Ok(());
    }
    if app.tab.config.tray {
        app.tab.add_tray();
    }
    app.tab.attach_history(app.history.clone());
    app.queue_launch(launch);
    if welcome::should_show_on_start(app.first_run, launch, smoke, recovered)
        && let Err(e) = app.open_welcome()
    {
        log::recovered(format!("welcome window: {e}"));
    }
    let shell = std::thread::Builder::new()
        .name("Screenz shell".into())
        .spawn(|| {
            if let Err(error) = shell::jump_list() {
                log::recovered(format!("jump list: {error}"))
            }
        });
    if let Err(e) = app
        .updater
        .init(&app.tab, launch == shell::Launch::Installed, recovered)
    {
        log::record(format!("updates: {e}"));
    }
    let result = app.run();
    restart::shutdown();
    app.tab.mark_closing();
    app.tab.remove_tray();
    app.tab.hide();
    #[cfg(feature = "setup-test")]
    if config::path("LOCALAPPDATA", "test-slow-close")
        .is_ok_and(|p| std::fs::remove_file(p).is_ok())
    {
        std::thread::sleep(Duration::from_secs(17));
    }
    app.history.shutdown();
    if let Ok(worker) = shell {
        let _ = worker.join();
    }
    result
}

fn stage_budget(hz: u32) -> Duration {
    let hz = if hz <= 1 { 60 } else { hz };
    Duration::from_secs_f64(1.0 / f64::from(hz)) + Duration::from_millis(2)
}

#[derive(Default)]
struct RevealGate {
    wait: Option<Duration>,
    timeouts: u32,
}

impl RevealGate {
    fn observe(&mut self, ready: bool, remaining: Duration) {
        if !ready {
            if remaining.is_zero() {
                self.timeouts += 1;
            } else {
                self.wait = Some(self.wait.map_or(remaining, |v| v.min(remaining)));
            }
        }
    }
}

struct Overlay {
    budget: Duration,
    stage_deadline: Instant,
    id: OverlayId,
    hwnd: HWND,
}
impl Overlay {
    fn app_cloaked(&self) -> bool {
        use windows::Win32::Graphics::Dwm::{
            DWM_CLOAKED_APP, DWMWA_CLOAKED, DwmGetWindowAttribute,
        };
        let mut flags = 0u32;
        let result = unsafe {
            DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_CLOAKED,
                (&raw mut flags).cast(),
                size_of::<u32>() as u32,
            )
        };
        result.is_ok() && flags & DWM_CLOAKED_APP != 0
    }
}
const CAPTURE_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct PendingLaunch {
    cmd: tray::Command,
    deadline: Option<Instant>,
}
impl PendingLaunch {
    fn new(cmd: tray::Command, now: Instant) -> Self {
        let capture = matches!(cmd, tray::Command::Region | tray::Command::Scroll);
        Self {
            cmd,
            deadline: capture.then_some(now + CAPTURE_WAIT),
        }
    }
    fn ready(self, display: bool) -> bool {
        self.deadline.is_none() || display
    }
    fn expired(self, now: Instant) -> bool {
        self.deadline.is_some_and(|d| now >= d)
    }
}
#[test]
fn capture_shortcut_expires_without_polling() {
    let now = Instant::now();
    for cmd in [tray::Command::Region, tray::Command::Scroll] {
        let l = PendingLaunch::new(cmd, now);
        assert!(!l.ready(false) && l.ready(true));
        assert!(!l.expired(now + Duration::from_millis(1999)));
        assert!(l.expired(now + CAPTURE_WAIT));
    }
    assert!(PendingLaunch::new(tray::Command::History, now).ready(false));
}
#[derive(Default)]
struct Rearm {
    done: Option<(i64, u32)>,
    until: Option<Instant>,
    trigger: Option<(i64, bool, bool)>,
}
impl Rearm {
    fn done(&mut self, clock: QpcClock) {
        self.done = Some((clock.now(), unsafe { GetDoubleClickTime() }));
        self.trigger = None;
    }
    fn duplicate(&self, clock: QpcClock, time: i64) -> bool {
        self.done
            .is_some_and(|(start, limit)| clock.elapsed_ms(start, time) <= f64::from(limit))
    }

    fn begin(&mut self) {
        self.until = Some(Instant::now() + CAPTURE_WAIT);
        self.trigger = None;
    }
    fn request(&mut self, now: Instant, time: i64, scroll: bool, share: bool) -> bool {
        if self.until.is_some_and(|t| now < t) {
            self.trigger = Some((time, scroll, share));
            true
        } else {
            false
        }
    }
    fn take(&mut self, now: Instant) -> Option<(i64, bool, bool)> {
        self.until
            .take()
            .filter(|&end| now < end)
            .and(self.trigger.take())
    }
}

#[test]
fn done_filters_queued_double_click_even_after_rebuild() {
    let clock = QpcClock::new().unwrap();
    let mut r = Rearm::default();
    r.done(clock);
    r.begin();
    let (t, ms) = r.done.unwrap();
    assert_eq!(ms, unsafe { GetDoubleClickTime() });
    assert!(r.duplicate(clock, t));
    r.take(Instant::now());
    assert!(r.duplicate(clock, t + 1));
    assert!(!r.duplicate(
        clock,
        t + ((ms as f64 + 1.) / clock.elapsed_ms(0, 1)) as i64
    ));
}

#[test]
fn rearm_delivers_one_recent_trigger_only() {
    let mut r = Rearm::default();
    assert!(!r.request(Instant::now(), 0, false, false));
    r.begin();
    assert!(r.request(Instant::now(), 1, true, false));
    assert_eq!(r.take(Instant::now()), Some((1, true, false)));
    assert!(r.take(Instant::now()).is_none());
    r.begin();
    assert!(r.request(Instant::now(), 2, false, true));
    assert_eq!(r.take(Instant::now()), Some((2, false, true)));
    r.begin();
    r.request(Instant::now(), 3, false, false);
    assert!(r.take(Instant::now() + Duration::from_secs(3)).is_none());
}
struct App {
    launch: Option<PendingLaunch>,
    updater: update::Client,
    settings: Option<settings::Host>,
    welcome: Option<welcome::Host>,
    pending_editor_restore: Option<library::picker::SavedWindowState>,
    first_run: bool,
    interrupted: Option<history::Receipt>,
    rearm: Rearm,
    engine: CaptureEngine,
    pump: MessagePump,
    tab: Tab,
    overlays: Vec<Overlay>,
    clock: QpcClock,
    watchdog: Watchdog,
    sound: sound::Player,
    history: history::History,
    applied_policy: policy::Policy,
    share_next_capture: bool,
    quit: bool,
    epoch: u64,
    cross: HCURSOR,
    arrow: HCURSOR,
}

fn check_capture_event(id: CaptureId, event: CaptureEvent) -> Result<()> {
    match event {
        CaptureEvent::Failed { capture_id, error }
        | CaptureEvent::OverlayPresentFailed {
            capture_id, error, ..
        } if capture_id == id => Err(error.into()),
        CaptureEvent::FrozenTextureLost { capture_id } if capture_id == id => {
            Err("lost frozen frame".into())
        }
        _ => Ok(()),
    }
}

type DeferredRegion = (Publication, std::sync::Arc<screenz_core::Bgra8Image>);
type SelectResult = Option<(OverlayId, screenz_core::Rect, Option<DeferredRegion>)>;

// Drivers can return WAS_STILL_DRAWING on a remap, even after a successful read.
fn last_image(
    engine: &mut CaptureEngine,
    id: CaptureId,
    overlay: OverlayId,
    rect: screenz_core::Rect,
) -> Result<screenz_core::Bgra8Image> {
    let deadline = Instant::now() + Duration::from_millis(20);
    loop {
        if let Some(view) = engine.selection_pixels(id, overlay, rect)? {
            return Ok(view.to_image()?);
        }
        if Instant::now() >= deadline {
            return Err("remap timed out after publication".into());
        }
        std::thread::yield_now();
    }
}

const RETRY_MIN: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(2);

fn backoff(delay: Duration) -> Duration {
    (delay * 2).clamp(RETRY_MIN, RETRY_MAX)
}

fn stable_cloak(since: &mut Option<Instant>, cloaked: bool, now: Instant) -> bool {
    if !cloaked {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) >= Duration::from_secs(2)
}

impl App {
    #[cfg(test)]
    fn new(clock: QpcClock, smoke: bool) -> Result<Self> {
        Self::initialize(clock, smoke, true)
    }
    fn initialize(clock: QpcClock, smoke: bool, maintenance: bool) -> Result<Self> {
        let (config, first_run) = if smoke {
            (Config::default(), false)
        } else {
            Config::load_with_first_run()
        };
        #[cfg(feature = "setup-test")]
        let test_ui = config::path("LOCALAPPDATA", "test-ui").is_ok_and(|p| p.exists());
        #[cfg(feature = "setup-test")]
        let config = Config {
            widget: test_ui,
            hotkeys: false,
            tray: test_ui,
            after: Default::default(),
            sound: sound::Sound::Off,
            ..config
        };
        let sound = if smoke {
            sound::Player::default()
        } else {
            sound::Player::new(config.sound, config.sound_volume, clock)
        };
        if !smoke {
            let _ = policy::refresh();
        }
        let tab = {
            share::set_active_config(config.share.clone());
            Tab::new(clock, config.clone(), smoke)?
        };
        if !smoke {
            policy::set_notify_hwnd(tab.hwnd);
        }
        Ok(Self {
            launch: None,
            updater: Default::default(),
            settings: None,
            welcome: None,
            pending_editor_restore: None,
            first_run,
            rearm: Rearm::default(),
            interrupted: None,
            sound,
            engine: CaptureEngine::new(EngineConfig::default())?,
            pump: MessagePump::new()?.on_quit(|| {
                restart::shutdown();
                log::end(format_args!("WM_QUIT"));
            }),
            history: history::History::start(&config, smoke, maintenance),
            applied_policy: policy::cached(),
            tab,
            overlays: Vec::new(),
            clock,
            watchdog: Watchdog::new()?,
            share_next_capture: false,
            quit: false,
            epoch: 0,
            cross: unsafe { LoadCursorW(None, IDC_CROSS)? },
            arrow: unsafe { LoadCursorW(None, IDC_ARROW)? },
        })
    }

    fn screen(name: String, bounds: screenz_core::Rect) -> Screen {
        let mut dpi = 0;
        let mut y = 0;
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let monitor = MonitorFromPoint(
                POINT {
                    x: bounds.x,
                    y: bounds.y,
                },
                MONITOR_DEFAULTTONEAREST,
            );
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                log::recovered("work area unavailable, using display bounds".into());
            }
            if let Err(error) = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y) {
                log::recovered(format!("display DPI: {error}"));
                dpi = GetDpiForSystem();
            }
        }
        let r = info.rcWork;
        let work = screenz_core::Rect::new(
            r.left,
            r.top,
            (r.right - r.left).max(0) as u32,
            (r.bottom - r.top).max(0) as u32,
        );
        Screen {
            name,
            bounds,
            work: bounds.intersect(work).unwrap_or(bounds),
            dpi,
        }
    }

    fn refresh_tab(&mut self) -> Result<()> {
        let screens = match screenz_win::enumerate_monitors() {
            Ok(displays) if !displays.is_empty() => displays
                .into_iter()
                .map(|d| Self::screen(d.device_name, d.bounds))
                .collect(),
            result => {
                log::recovered(format!("monitor enumeration: {result:?}, using primary"));
                let (w, h) =
                    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
                vec![Self::screen(
                    String::new(),
                    screenz_core::Rect::new(0, 0, w.try_into()?, h.try_into()?),
                )]
            }
        };
        self.tab.place_on(screens)
    }

    fn prepare(&mut self, show: bool) -> Result<()> {
        #[cfg(feature = "setup-test")]
        if config::path("LOCALAPPDATA", "test-no-overlay").is_ok_and(|p| p.exists()) {
            return Err("simulated rotated display".into());
        }
        self.epoch = self.engine.system_events_seen();
        let mut screens = Vec::new();
        for display in self.engine.displays() {
            let b = display.bounds;
            if display.surface_size != display.rotation.unrotated_dimensions(b.width, b.height) {
                return Err(
                    format!("unsupported display geometry on {}", display.device_name).into(),
                );
            }
            screens.push(Self::screen(display.device_name, b));
        }
        screens.sort_by_key(|s| !s.bounds.contains_point(0, 0));
        if show {
            self.tab.place_on(screens)?;
        } else {
            self.tab.screens = screens;
        }
        self.create_overlays()?;
        log::record(format!("engine ready displays={}", self.overlays.len()));
        Ok(())
    }

    fn create_overlays(&mut self) -> Result<()> {
        let result = self.build_overlays();
        if result.is_err() {
            self.retire();
        }
        result
    }

    fn build_overlays(&mut self) -> Result<()> {
        let displays = self.engine.displays();
        for s in &self.tab.screens {
            let id = self.engine.create_overlay(
                &s.name,
                OverlayConfig {
                    measure_draw_completion: true,
                    ..Default::default()
                },
            )?;
            let hwnd = match self.engine.overlay_hwnd(id) {
                Ok(Some(hwnd)) => hwnd,
                result => {
                    self.engine.destroy_overlay(id)?;
                    return Err(result
                        .err()
                        .map(Into::into)
                        .unwrap_or_else(|| "missing overlay window".into()));
                }
            };
            let hz = displays
                .iter()
                .find(|d| d.device_name == s.name)
                .map_or(0, |d| d.refresh_hz);
            self.overlays.push(Overlay {
                id,
                hwnd,
                budget: stage_budget(hz),
                stage_deadline: Instant::now(),
            });
        }
        Ok(())
    }

    fn retire(&mut self) {
        for overlay in self.overlays.drain(..) {
            if let Err(err) = self.engine.destroy_overlay(overlay.id) {
                log::recovered(format!("overlay cleanup: {err}"));
            }
        }
    }

    fn reset(&mut self) {
        self.rearm = Rearm::default();
        for overlay in &self.overlays {
            let _ = unsafe { ShowWindow(overlay.hwnd, SW_HIDE) };
        }
        self.tab.stop_drag();
        self.retire();
        self.epoch = self.engine.system_events_seen();
        if let Err(error) = self.refresh_tab() {
            log::recovered(format!("tab recovery: {error}"));
        }
    }

    fn queue_launch(&mut self, action: shell::Launch) {
        self.launch = action
            .command(self.tab.config.pinned, self.tab.inaccessible())
            .map(|cmd| PendingLaunch::new(cmd, Instant::now()));
    }
    fn run(&mut self) -> Result<()> {
        if let Err(error) = self.refresh_tab() {
            log::recovered(format!("tab startup: {error}"));
        }
        let mut retry_at = Instant::now();
        let mut ready_check = retry_at + Duration::from_secs(3);
        let mut delay = Duration::ZERO;
        let mut cloaked_since = None;
        while !self.quit {
            let remaining = retry_at.saturating_duration_since(Instant::now());
            let wait = if self
                .launch
                .is_some_and(|l| l.ready(!self.overlays.is_empty()))
                && remaining.is_zero()
                && !self.tab.dragging()
            {
                Duration::from_millis(1)
            } else if !remaining.is_zero() {
                remaining
            } else if self.rearm.until.is_some_and(|end| Instant::now() < end) {
                Duration::from_millis(1)
            } else if self.tab.busy() {
                Duration::from_millis(20)
            } else {
                Duration::from_secs(1)
            };
            let wait = self.history.shared.copy_wait(wait);
            let wait = self.tab.motion_wait(wait);
            match self.pump.step(&mut self.engine, wait) {
                Ok(PumpStatus::Quit) => break,
                Ok(PumpStatus::Continue) => {}
                Err(error) => {
                    cloaked_since = None;
                    self.reset();
                    log::recovered(format!("message pump: {error}"));
                    delay = backoff(delay);
                    std::thread::sleep(delay);
                    continue;
                }
            }
            if self.overlays.iter().any(|overlay| !overlay.app_cloaked()) {
                self.engine
                    .on_system_event(screenz_win::SystemEvent::CompositorChange);
                cloaked_since = None;
                self.reset();
                delay = backoff(delay);
                retry_at = Instant::now() + delay;
                log::recovered(
                    "idle overlay lost application cloak, hid and reset overlays".into(),
                );
            }
            while self.engine.poll_event().is_some() {}
            if self.epoch != self.engine.system_events_seen() {
                cloaked_since = None;
                self.reset();
            }
            let now = Instant::now();
            if self.overlays.is_empty() && now >= ready_check {
                log::recovered(format!(
                    "capture unavailable displays={:?}",
                    self.engine.displays()
                ));
                ready_check = now + Duration::from_secs(30);
            }
            if let Err(error) = self.idle_step(now >= retry_at) {
                cloaked_since = None;
                self.reset();
                log::recovered(format!("recovery: {error}"));
                delay = backoff(delay);
                retry_at = Instant::now() + delay;
            } else if stable_cloak(
                &mut cloaked_since,
                !self.overlays.is_empty(),
                Instant::now(),
            ) {
                delay = Duration::ZERO;
            }
        }
        Ok(())
    }

    fn idle_step(&mut self, retry: bool) -> Result<()> {
        while let Some(event) = self.tab.idle_event()? {
            match event {
                Event::Quit => {
                    restart::shutdown();
                    self.quit = true;
                    return Ok(());
                }
                Event::Update(msg, param) => {
                    self.updater
                        .action(msg, param, &mut self.tab, &self.history.shared)?;
                    continue;
                }
                Event::Launch(action) => {
                    if action == shell::Launch::Installed {
                        self.updater.mark_boot();
                    }
                    self.queue_launch(action);
                    continue;
                }
                Event::Settings => {
                    self.tab.show(false)?;
                    self.open_settings()?;
                    continue;
                }
                Event::Welcome => {
                    self.open_welcome()?;
                    continue;
                }
                Event::SignOutCancelled => {
                    if let Some(mut ed) = self.pending_editor_restore.take() {
                        ed.restore();
                    }
                    if self.tab.config.widget {
                        let _ = self.tab.show(false);
                    }
                    continue;
                }
                Event::Apply => {
                    self.apply_settings();
                    continue;
                }
                Event::ShareNotice => {
                    let msg = share::notice_text();
                    if !msg.is_empty() {
                        self.tab.share_notice(&msg)?;
                    }
                    continue;
                }
                Event::ShareConfirm => {
                    if let Some((ep, bucket)) = share::take_pending_confirm() {
                        let mut next = self.tab.config.clone();
                        if share::apply_confirmed_destination(&mut next.share, &ep, &bucket) {
                            if let Err(e) = self.tab.apply(next, false) {
                                log::recovered(format!("persist share confirmation: {e}"));
                            } else {
                                share::set_active_config(self.tab.config.share.clone());
                            }
                        }
                    }
                    continue;
                }
                Event::PolicyChanged => {
                    let _ = self.handle_policy_changed()?;
                    continue;
                }
                Event::Locate if self.tab.inaccessible() => {
                    self.open_settings()?;
                    continue;
                }
                Event::Locate => {
                    if !self.tab.dragging() {
                        self.tab.locate()?;
                    }
                    continue;
                }
                Event::Resize if !self.tab.dragging() => {
                    self.reset();
                    continue;
                }
                _ => {}
            }
            match self.tab.handle(event)? {
                Some(Event::Settings) => {
                    self.open_settings()?;
                }
                Some(Event::History) => {
                    if let Err(e) =
                        library::open(self.history.shared.clone(), self.tab.region_key().into())
                    {
                        log::recovered(format!("history window: {e}"));
                    }
                }
                Some(Event::Hover) if !self.overlays.is_empty() => {
                    for screen in &self.tab.screens {
                        self.engine.prewarm(&screen.name)?;
                    }
                }
                Some(Event::Trigger(time) | Event::TriggerShare(time) | Event::Scroll(time))
                    if self.rearm.duplicate(self.clock, time) =>
                {
                    continue;
                }
                Some(Event::Trigger(time)) if !self.overlays.is_empty() => {
                    self.share_next_capture = false;
                    return self.capture(time, false);
                }
                Some(Event::TriggerShare(_)) if policy::cached().disable_sharing => {
                    self.tab.refresh_share_hotkey();
                    self.tab.share_notice(policy::SHARING_DISABLED_MESSAGE)?;
                    continue;
                }
                Some(Event::TriggerShare(time)) if !self.overlays.is_empty() => {
                    self.share_next_capture = true;
                    return self.capture(time, false);
                }
                Some(Event::Scroll(time)) if !self.overlays.is_empty() => {
                    self.share_next_capture = false;
                    return self.capture(time, true);
                }
                Some(
                    event
                    @ (Event::Scroll(time) | Event::Trigger(time) | Event::TriggerShare(time)),
                ) if !self.rearm.request(
                    Instant::now(),
                    time,
                    matches!(event, Event::Scroll(_)),
                    matches!(event, Event::TriggerShare(_)),
                ) =>
                {
                    log::recovered("trigger while capture unavailable".into())
                }
                _ => {}
            }
        }
        if self.rearm.trigger.is_some()
            && safety::escape_pressed(unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) })
        {
            self.rearm.trigger = None;
        }
        // Confirm startup once widget/tray setup completed and the message loop is live,
        // even without an overlay (e.g. rotated display).
        self.updater
            .tick(&mut self.tab, &self.history.shared, true)?;
        self.history
            .maybe_start_deferred_ocr(&self.tab.config, self.updater.boot_pending());
        if self.settings.is_some() {
            self.apply_settings();
        }
        if self
            .history
            .shared
            .file_error
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.tab.file_failed()?;
        }
        if let Err(error) = self.history.shared.edit_idle() {
            log::recovered(format!("open editor: {error}"));
        }
        self.history.shared.publish_idle();
        if let Some(req) = self.history.shared.take_pick()
            && let Some((time, scroll)) = self.run_eyedropper(req)?
        {
            return self.capture(time, scroll);
        }
        self.tab.tick()?;
        if self.tab.work_changed() {
            self.refresh_tab()?;
        }
        if !self.tab.dragging() && self.interrupted.is_none() && self.history.failed() {
            self.tab.history_failed()?;
        }
        if !self.tab.dragging()
            && self
                .history
                .shared
                .limits_notice
                .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.tab.review_limits()?;
        }
        if retry && self.overlays.is_empty() && self.engine.all_displays_ready() {
            self.prepare(true)?;
            if let Some((time, scroll, share)) = self.rearm.take(Instant::now()) {
                self.share_next_capture = share;
                return self.capture(time, scroll);
            }
        }
        if self.launch.is_some_and(|l| l.expired(Instant::now())) {
            self.launch = None;
            log::record("shortcut expired: capture unavailable");
        }
        if !self.tab.dragging()
            && let Some(pending) = self.launch
            && pending.ready(!self.overlays.is_empty())
        {
            let cmd = pending.cmd;
            self.launch = None;
            match cmd {
                tray::Command::Region | tray::Command::Scroll => {
                    return self.capture(self.clock.now(), cmd == tray::Command::Scroll);
                }
                tray::Command::Update => {
                    self.updater
                        .action(update::INSTALL, 0, &mut self.tab, &self.history.shared)?
                }
                tray::Command::Settings => self.open_settings()?,
                tray::Command::History => {
                    library::open(self.history.shared.clone(), self.tab.region_key().into())?
                }
                _ => unreachable!(),
            }
        }
        if !self.tab.dragging()
            && let Some(receipt) = self.interrupted.as_mut()
            && safety::on_input_desktop()
        {
            let state = receipt.state();
            if state != history::SaveState::Queued {
                self.tab.interrupted(state)?;
                self.interrupted = None;
            }
        }
        Ok(())
    }

    fn handle_policy_changed(&mut self) -> Result<bool> {
        let (fresh, _) = policy::refresh();
        if fresh == self.applied_policy {
            return Ok(false);
        }
        let prev = std::mem::replace(&mut self.applied_policy, fresh.clone());
        if prev.disable_sharing != fresh.disable_sharing {
            self.tab.refresh_share_hotkey();
        }
        if prev.disable_update_check != fresh.disable_update_check {
            self.updater.sync_policy(&mut self.tab)?;
        }
        if let Some(host) = &self.settings {
            let h = host.hwnd_raw();
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(h as _)), update::REDRAW, WPARAM(0), LPARAM(0));
                }
            }
        }
        Ok(true)
    }

    fn capture(&mut self, trigger: i64, scrolling: bool) -> Result<()> {
        let _ocr_pause = self.history.shared.pause_ocr_for_capture();
        // Discard the low bit from presses before this trigger.
        let _ = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) };
        if !safety::on_input_desktop() {
            return Ok(());
        }
        let start = Instant::now();
        let initial_pointer = scrolling.then(screenz_win::cursor_position).flatten();
        let id = self.engine.trigger_desktop(&self.tab.screens[0].name)?;
        let mut trace = Some(Trace {
            trigger,
            ..Trace::default()
        });
        let mut escape_guard = None;
        let wants_share = !scrolling
            && capture_wants_share(
                &self.tab.config.share,
                self.share_next_capture,
                &policy::cached(),
            );
        let defer_publish = !scrolling
            && (self.tab.config.after.copy_path || wants_share)
            && self.tab.config.history
            && !self.tab.config.history_error;
        let outcome = self
            .watchdog
            .arm(self.overlays.iter().map(|o| o.hwnd), start + safety::LIMIT)
            .and_then(|()| {
                self.select(
                    start,
                    id,
                    trace.as_mut().unwrap(),
                    &mut escape_guard,
                    scrolling,
                    defer_publish,
                )
            });

        let mut hide_error = None;
        for overlay in &self.overlays {
            if let Err(err) = self.engine.hide_overlay(overlay.id) {
                hide_error = Some(err);
                let _ = unsafe { ShowWindow(overlay.hwnd, SW_HIDE) };
            }
        }
        if let Some(t) = trace.as_mut() {
            t.hidden = self.clock.now();
        }
        self.watchdog.disarm();
        if !scrolling
            && !defer_publish
            && matches!(outcome, Ok(Some(_)))
            && let Some(t) = trace.take()
        {
            if hide_error.is_none() {
                self.sound.success(t);
            } else {
                t.save();
            }
        }
        unsafe {
            let mouse = GetCapture();
            if self.overlays.iter().any(|o| o.hwnd == mouse) {
                let _ = ReleaseCapture();
            }
            if !cfg!(feature = "setup-test") && !self.tab.is_smoke() {
                SetCursor(Some(self.arrow));
            }
        }
        if scrolling
            && hide_error.is_none()
            && let Ok(Some((overlay, rect, _))) = outcome
        {
            self.watchdog.renew()?;
            let result = self.scroll_capture(id, overlay, rect, initial_pointer);
            self.watchdog.disarm();
            if self.overlays.is_empty()
                && self.rearm.trigger.is_none()
                && !self.quit
                && self.epoch == self.engine.system_events_seen()
            {
                self.rearm.begin();
            }
            drop(escape_guard);
            if !self.quit && self.epoch == self.engine.system_events_seen() {
                self.tab.show(matches!(result, Ok(true)))?;
            }
            return result.map(|_| ());
        }
        drop(escape_guard);
        self.finish_region_capture(
            id,
            scrolling,
            hide_error,
            outcome,
            trace,
            Self::publish_region_item,
        )
    }

    fn finish_region_capture(
        &mut self,
        id: CaptureId,
        scrolling: bool,
        hide_error: Option<screenz_win::WinError>,
        outcome: Result<SelectResult>,
        mut trace: Option<Trace>,
        publish: impl FnOnce(&mut Self, Publication) -> Result<bool>,
    ) -> Result<()> {
        let mut success = !scrolling && matches!(outcome, Ok(Some(_)));
        let mut publish_error = None;
        let force_share = std::mem::take(&mut self.share_next_capture);
        let auto_share = !scrolling
            && capture_wants_share(&self.tab.config.share, force_share, &policy::cached());
        let mut share_target: Option<(std::path::PathBuf, u32, u32)> = None;
        let outcome_err = match outcome {
            Ok(Some((overlay, rect, deferred))) => {
                if !scrolling {
                    self.history.shared.cancel_copy();
                    if let Some((mut item, image)) = deferred {
                        let (w, h) = (image.width(), image.height());
                        let path_rx = self.history.enqueue_with_path(image);
                        let res = self.watchdog.renew().and_then(|()| {
                            let saved = self.wait_history_path(path_rx, Duration::from_secs(2));
                            item.reset_retry();
                            if let Some(ref p) = saved
                                && p.is_file()
                            {
                                if auto_share {
                                    share_target = Some((p.clone(), w, h));
                                }
                                if self.tab.config.after.copy_path {
                                    item = item.with_saved_path(p);
                                }
                            }
                            publish(self, item)
                        });
                        self.watchdog.disarm();
                        match res {
                            Ok(copied) => {
                                success = copied;
                                if copied && let Some(mut t) = trace.take() {
                                    t.closed = self.clock.now();
                                    if hide_error.is_none() {
                                        self.sound.success(t);
                                    } else {
                                        t.save();
                                    }
                                }
                            }
                            Err(err) => {
                                success = false;
                                publish_error = Some(err);
                            }
                        }
                    } else if self.history.needs_pixels() {
                        match last_image(&mut self.engine, id, overlay, rect) {
                            Ok(image) => {
                                let image = std::sync::Arc::new(image);
                                self.history.enqueue(image);
                            }
                            Err(err) => {
                                self.history.remap_failed();
                                log::recovered(format!("history readback: {err}"))
                            }
                        }
                    }
                }
                None
            }
            Ok(None) => None,
            Err(err) => Some(err),
        };
        let ended = self.engine.end_capture(id);
        if let Some(err) = hide_error {
            return Err(err.into());
        }
        if let Some(err) = outcome_err {
            return Err(err);
        }
        ended?;
        if !self.quit && self.epoch == self.engine.system_events_seen() {
            self.tab.show(success)?;
        }
        if let Some(err) = publish_error {
            return Err(err);
        }
        if auto_share && success {
            if let Some((png_path, width, height)) = share_target {
                self.start_auto_share(png_path, width, height, !force_share);
            } else {
                log::recovered(
                    "capture-and-share skipped: history unavailable or save timed out".into(),
                );
                share::post_notice(self.tab.hwnd, "Capture saved locally · share skipped");
            }
        }
        Ok(())
    }

    fn start_auto_share(
        &mut self,
        png_path: std::path::PathBuf,
        width: u32,
        height: u32,
        from_auto_mode: bool,
    ) {
        if policy::current().disable_sharing {
            share::post_notice(self.tab.hwnd, policy::SHARING_DISABLED_MESSAGE);
            return;
        }
        let mut cfg = self.tab.config.share.clone();
        if !cfg.configured() {
            return;
        }
        if from_auto_mode {
            if !cfg.is_auto_share_confirmed() {
                if !share::confirm_auto_share(self.tab.hwnd, &cfg) {
                    let mut next = self.tab.config.clone();
                    next.share.capture_and_share = false;
                    let _ = self.tab.apply(next, false);
                    share::set_active_config(self.tab.config.share.clone());
                    share::post_notice(self.tab.hwnd, "Automatic capture sharing turned off");
                    return;
                }
                cfg.mark_auto_share_confirmed();
                let mut next = self.tab.config.clone();
                next.share.mark_auto_share_confirmed();
                let _ = self.tab.apply(next, false);
                share::set_active_config(self.tab.config.share.clone());
            }
        } else if !cfg.is_confirmed() {
            if !share::confirm_first_use(self.tab.hwnd, &cfg) {
                return;
            }
            cfg.mark_confirmed();
            let mut next = self.tab.config.clone();
            next.share.mark_confirmed();
            let _ = self.tab.apply(next, false);
            share::set_active_config(self.tab.config.share.clone());
        }
        let expected_seq = clipboard::sequence_number();
        let owner = self.tab.hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("Screenz capture share".into())
            .spawn(move || {
                let tab_hwnd = HWND(owner as _);
                if policy::current().disable_sharing {
                    share::post_notice(tab_hwnd, policy::SHARING_DISABLED_MESSAGE);
                    return;
                }
                match share::worker::client_upload(&cfg, &png_path, width, height) {
                    Ok(res) => {
                        let record = share::ShareRecord {
                            id: res.id,
                            url: res.url.clone(),
                            image_key: res.image_key,
                            html_key: res.html_key,
                            endpoint: cfg.endpoint.clone(),
                            bucket: cfg.bucket.clone(),
                            deleted: false,
                        };
                        let meta_name = format!(
                            "{}.share",
                            png_path.file_name().unwrap_or_default().to_string_lossy()
                        );
                        let meta_path = png_path.with_file_name(&meta_name);
                        let tmp = png_path
                            .with_file_name(format!("{meta_name}.{}.0.part", std::process::id()));
                        let meta_res = history::files::atomic_write(
                            &tmp,
                            &meta_path,
                            &record.to_json_bytes(),
                            true,
                        );
                        let ledger_res = share::record_ledger(&record);
                        let handle_saved = meta_res.is_ok() && ledger_res.is_ok();
                        if let Err(e) = meta_res {
                            log::record(format!("save auto-share .share metadata: {e}"));
                        }
                        if let Err(e) = ledger_res {
                            log::record(format!("save auto-share share-state.json: {e}"));
                        }
                        #[cfg(not(test))]
                        let copy_res = {
                            use crate::clipboard::{GuardedTextClipboard, WinClipboard};
                            let mut clip = WinClipboard { owner: tab_hwnd };
                            clip.write_text_if_unchanged(&res.url, expected_seq)
                        };
                        #[cfg(test)]
                        let copy_res: Result<clipboard::ShareCopyOutcome> = {
                            let _ = expected_seq;
                            Ok(clipboard::ShareCopyOutcome::Copied)
                        };
                        let notice = match (handle_saved, copy_res) {
                            (false, _) => "Shared · failed to save link handle",
                            (true, Ok(clipboard::ShareCopyOutcome::Copied)) => {
                                log::record("capture shared; link copied to clipboard");
                                "Link copied to clipboard"
                            }
                            (true, Ok(clipboard::ShareCopyOutcome::SkippedNewerContent)) => {
                                log::record("capture shared; clipboard kept newer content");
                                "Shared · clipboard kept"
                            }
                            (true, Err(e)) => {
                                log::recovered(format!("share link clipboard copy: {e}"));
                                "Shared · copy link failed"
                            }
                        };
                        share::post_notice(tab_hwnd, notice);
                    }
                    Err(e) => {
                        let text = e.to_string();
                        log::recovered(format!("capture auto-share failed: {text}"));
                        let notice = if text.contains(policy::SHARING_DISABLED_MESSAGE) {
                            policy::SHARING_DISABLED_MESSAGE
                        } else if text.contains("25 MiB") {
                            "Too large (>25 MiB) · use Save as"
                        } else {
                            "Share failed · check Settings"
                        };
                        share::post_notice(tab_hwnd, notice);
                    }
                }
            });
    }

    pub(crate) fn wait_history_path(
        &mut self,
        rx: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
        timeout: Duration,
    ) -> Option<std::path::PathBuf> {
        let rx = rx?;
        let deadline = Instant::now() + timeout;
        loop {
            match rx.try_recv() {
                Ok(path) => return path.filter(|p| p.is_file()),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return None,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            if Instant::now() >= deadline || self.signing_out() {
                return None;
            }
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(5));
            match self.pump.step(&mut self.engine, wait) {
                Ok(PumpStatus::Quit) => {
                    self.quit = true;
                    return None;
                }
                Ok(PumpStatus::Continue) => {}
                Err(_) => return None,
            }
        }
    }

    fn publish_region_item(&mut self, mut item: Publication) -> Result<bool> {
        loop {
            if self.signing_out() {
                return Ok(false);
            }
            if item.try_publish(self.tab.hwnd)? {
                return Ok(true);
            }
            let wait = item
                .next_try
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(10));
            if self.pump.step(&mut self.engine, wait)? == PumpStatus::Quit {
                self.quit = true;
                return Ok(false);
            }
        }
    }

    fn select(
        &mut self,
        start: Instant,
        id: CaptureId,
        trace: &mut Trace,
        escape_guard: &mut Option<tab::EscapeGuard>,
        scrolling: bool,
        defer_publish: bool,
    ) -> Result<SelectResult> {
        let mut staged = 0;
        let mut first = true;
        let mut publication = None;
        let mut redraw = false;
        let mut next_copy = 0;
        let mut visible = false;
        let mut selection = Selection::Armed;
        let mut last_rect = None;
        loop {
            if !visible {
                while let Some(overlay) = self.overlays.get_mut(staged) {
                    if !self
                        .engine
                        .stage_overlay(overlay.id, id, &OverlayScene::default())?
                    {
                        break;
                    }
                    trace.present = match self.engine.overlay_last_present_qpc(overlay.id)? {
                        Some(qpc) => qpc,
                        None if self.tab.is_smoke() => self.clock.now(),
                        None => return Err("missing present time".into()),
                    };
                    overlay.stage_deadline = Instant::now() + overlay.budget;
                    staged += 1;
                }
                if first {
                    self.tab.hide();
                    if !cfg!(feature = "setup-test") && !self.tab.is_smoke() {
                        *escape_guard = Some(self.tab.register_escape());
                    }
                    first = false;
                }
            }
            let mut cancel = false;
            while let Some(event) = self.tab.poll() {
                match event {
                    Event::Cancel | Event::Resize | Event::Menu => cancel = true,
                    Event::Quit => {
                        self.quit = true;
                        cancel = true
                    }
                    _ => {}
                }
            }
            while let Some(event) = self.engine.poll_event() {
                check_capture_event(id, event)?;
            }
            let session_ok =
                self.engine.system_events_seen() == self.epoch && safety::on_input_desktop();
            let escape =
                safety::escape_pressed(unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) });
            if !selection.check(start.elapsed(), session_ok, cancel || escape) {
                return Ok(None);
            }
            let mut stage_wait = None;
            if !visible {
                let mut drawn = staged == self.overlays.len();
                if drawn {
                    for overlay in &self.overlays {
                        if !self.engine.overlay_draw_completed(overlay.id)? {
                            stage_wait = Some(self.engine.overlay_wait(overlay.id)?);
                            drawn = false;
                            break;
                        }
                    }
                }
                if drawn {
                    let mut gate = RevealGate::default();
                    for overlay in &self.overlays {
                        gate.observe(
                            self.engine.overlay_can_present(overlay.id)?,
                            overlay
                                .stage_deadline
                                .saturating_duration_since(Instant::now()),
                        );
                    }
                    stage_wait = gate.wait;
                    trace.stage_timeouts = gate.timeouts;
                }
                if drawn && stage_wait.is_none() {
                    if cfg!(feature = "setup-test") {
                        log::record(format!("ready_qpc={}", self.clock.now()));
                        return Ok(None);
                    }
                    for overlay in &self.overlays {
                        self.engine.reveal_overlay(overlay.id)?;
                    }
                    trace.reveal = self.clock.now();
                    unsafe {
                        SetCursor(Some(self.cross));
                    }
                    visible = true;
                } else if start.elapsed() >= Duration::from_secs(1) {
                    return Err("first overlay draw timed out".into());
                }
            }
            while let Some(input) = self.engine.poll_overlay_input() {
                let i = self
                    .overlays
                    .iter()
                    .position(|o| o.id == input.overlay)
                    .ok_or("unexpected overlay")?;
                let hwnd = self.overlays[i].hwnd;
                match input.kind {
                    OverlayInputKind::Cancel => return Ok(None),
                    OverlayInputKind::PrimaryDown if selection == Selection::Armed => {
                        unsafe {
                            if GetCapture() != hwnd {
                                return Err("mouse capture failed".into());
                            }
                        }
                        next_copy = i;
                        selection = Selection::Dragging {
                            screen: i,
                            origin: input.position,
                        };
                    }
                    OverlayInputKind::PrimaryUp | OverlayInputKind::PointerMove => {
                        let Selection::Dragging { screen, origin } = selection else {
                            continue;
                        };
                        let source = self.tab.screens[i].bounds;
                        let target = self.tab.screens[screen].bounds;
                        let end = (
                            input.position.0 + source.x - target.x,
                            input.position.1 + source.y - target.y,
                        );
                        let rect = geometry::region(target, origin, end);
                        last_rect = rect;
                        if input.kind == OverlayInputKind::PrimaryUp {
                            trace.up = input.qpc;
                            selection.release(rect);
                            if selection == Selection::Cancelled {
                                return Ok(None);
                            }
                        } else {
                            redraw = true;
                        }
                    }
                    _ => {}
                }
            }
            if let Selection::Dragging { screen, .. } = selection {
                if unsafe { GetCapture() } != self.overlays[screen].hwnd {
                    return Ok(None);
                }
                // The pump can wake for a GPU signal before it dispatches a queued release.
                let button = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) };
                if button >= 0 && unsafe { GetQueueStatus(QS_MOUSEBUTTON) } >> 16 == 0 {
                    trace.up = self.clock.now();
                    selection.check_button(button, last_rect);
                    if selection == Selection::Cancelled {
                        return Ok(None);
                    }
                }
            }
            let mut wait = Duration::from_millis(20);
            let poll = Duration::from_micros(250);
            if let Selection::Released { screen, rect } = selection {
                let overlay = self.overlays[screen].id;
                if scrolling {
                    return Ok(Some((overlay, rect, None)));
                }
                if publication.is_none() {
                    if let Some(view) = self.engine.selection_pixels(id, overlay, rect)? {
                        let item = Publication::prepare(&view)?;
                        trace.crop = self.clock.now();
                        if defer_publish {
                            let image = std::sync::Arc::new(view.to_image()?);
                            return Ok(Some((overlay, rect, Some((item, image)))));
                        }
                        publication = Some(item);
                    } else {
                        wait = self.engine.overlay_wait(overlay)?;
                    }
                }
                if let Some(item) = publication.as_mut() {
                    if item.try_publish(self.tab.hwnd)? {
                        trace.closed = self.clock.now();
                        return Ok(Some((overlay, rect, None)));
                    }
                    wait = wait.min(item.next_try.saturating_duration_since(Instant::now()));
                }
            } else if !visible {
                wait = stage_wait.unwrap_or(poll).min(wait);
            } else {
                if redraw && let Selection::Dragging { screen, .. } = selection {
                    let scene = OverlayScene {
                        selection: last_rect,
                        ..Default::default()
                    };
                    redraw = !self
                        .engine
                        .redraw_selection(id, self.overlays[screen].id, &scene)?;
                }
                if !redraw && next_copy < self.overlays.len() {
                    if self.pump.input_busy() {
                        wait = Duration::ZERO;
                    } else if self
                        .engine
                        .advance_selection(id, self.overlays[next_copy].id)?
                    {
                        if selection == Selection::Armed {
                            next_copy += 1;
                        } else {
                            next_copy = self.overlays.len();
                        }
                        wait = Duration::ZERO;
                    } else {
                        wait = self.engine.overlay_wait(self.overlays[next_copy].id)?;
                    }
                }
            }
            if self.pump.step(&mut self.engine, wait)? == PumpStatus::Quit {
                self.quit = true;
                return Ok(None);
            }
        }
    }

    fn signing_out(&self) -> bool {
        self.quit || update::is_ending() || unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0
    }

    fn freeze_for_picker(
        &mut self,
        start: &mut Instant,
    ) -> Result<(CaptureId, library::picker::FrozenDesktop)> {
        self.tab.hide();
        let id = self.engine.trigger_desktop(&self.tab.screens[0].name)?;
        let freeze_start = Instant::now();
        let scene = OverlayScene {
            dim_factor: 1.0,
            selection: None,
            selection_border_width: 0.0,
            marker: None,
        };
        let mut staged = 0usize;
        let mut armed = false;
        let result: Result<library::picker::FrozenDesktop> = (|| {
            loop {
                while let Some(overlay) = self.overlays.get_mut(staged) {
                    if !self.engine.stage_overlay(overlay.id, id, &scene)? {
                        break;
                    }
                    overlay.stage_deadline = Instant::now() + overlay.budget;
                    staged += 1;
                }
                while let Some(event) = self.engine.poll_event() {
                    check_capture_event(id, event)?;
                }
                if self.signing_out() {
                    return Err("sign-out during picker freeze".into());
                }
                if self.engine.system_events_seen() != self.epoch || !safety::on_input_desktop() {
                    return Err("display or desktop changed during picker freeze".into());
                }
                let mut stage_wait = None;
                let mut drawn = staged == self.overlays.len();
                if drawn {
                    for overlay in &self.overlays {
                        if !self.engine.overlay_draw_completed(overlay.id)? {
                            stage_wait = Some(self.engine.overlay_wait(overlay.id)?);
                            drawn = false;
                            break;
                        }
                    }
                }
                if drawn {
                    let mut gate = RevealGate::default();
                    for overlay in &self.overlays {
                        gate.observe(
                            self.engine.overlay_can_present(overlay.id)?,
                            overlay
                                .stage_deadline
                                .saturating_duration_since(Instant::now()),
                        );
                    }
                    stage_wait = gate.wait;
                }
                if drawn && stage_wait.is_none() {
                    // Arm the watchdog BEFORE any overlay is revealed.
                    *start = Instant::now();
                    self.watchdog
                        .arm(self.overlays.iter().map(|o| o.hwnd), *start + safety::LIMIT)?;
                    armed = true;
                    for overlay in &self.overlays {
                        self.engine.reveal_overlay(overlay.id)?;
                    }
                    break;
                }
                if freeze_start.elapsed() >= Duration::from_secs(2) {
                    return Err("picker freeze timed out".into());
                }
                let wait = stage_wait
                    .unwrap_or(Duration::from_micros(250))
                    .min(Duration::from_millis(16));
                if self.pump.step(&mut self.engine, wait)? == PumpStatus::Quit {
                    self.quit = true;
                    return Err("quit during picker freeze".into());
                }
                if self.signing_out() {
                    return Err("sign-out during picker freeze".into());
                }
            }

            let mut displays = Vec::with_capacity(self.overlays.len());
            for i in 0..self.overlays.len() {
                let overlay_id = self.overlays[i].id;
                let bounds = self.tab.screens[i].bounds;
                let dpi = self.tab.screens[i].dpi;
                let rect = screenz_core::Rect::new(0, 0, bounds.width, bounds.height);
                let deadline = Instant::now() + Duration::from_secs(2);
                let image = loop {
                    if let Some(view) = self.engine.selection_pixels(id, overlay_id, rect)? {
                        break view.to_image()?;
                    }
                    if self.signing_out() {
                        return Err("sign-out during picker readback".into());
                    }
                    if Instant::now() >= deadline {
                        return Err("picker pixel readback timed out".into());
                    }
                    let wait = self
                        .engine
                        .overlay_wait(overlay_id)?
                        .min(Duration::from_millis(8));
                    if self.pump.step(&mut self.engine, wait)? == PumpStatus::Quit {
                        self.quit = true;
                        return Err("quit during picker readback".into());
                    }
                    if self.signing_out() {
                        return Err("sign-out during picker readback".into());
                    }
                };
                displays.push(library::picker::FrozenDisplay { bounds, dpi, image });
            }
            Ok(library::picker::FrozenDesktop { displays })
        })();
        match result {
            Ok(desktop) => Ok((id, desktop)),
            Err(err) => {
                for overlay in &self.overlays {
                    let _ = self.engine.hide_overlay(overlay.id);
                }
                if armed {
                    self.watchdog.disarm();
                }
                let _ = self.engine.end_capture(id);
                Err(err)
            }
        }
    }

    fn wait_mouse_release(&mut self, primary: bool) {
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let vk = button_for_wait(primary, swapped);
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            if self.signing_out() {
                break;
            }
            let mut released = unsafe { GetAsyncKeyState(i32::from(vk.0)) } >= 0;
            while let Some(input) = self.engine.poll_overlay_input() {
                if primary && input.kind == OverlayInputKind::PrimaryUp {
                    released = true;
                }
            }
            if released {
                break;
            }
            match self.pump.step(&mut self.engine, Duration::from_millis(8)) {
                Ok(PumpStatus::Quit) => {
                    self.quit = true;
                    break;
                }
                Ok(PumpStatus::Continue) => {
                    if self.signing_out() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }

    fn eyedropper_loop(
        &mut self,
        capture_id: &mut Option<CaptureId>,
        desktop: library::picker::FrozenDesktop,
        saved_editor: &mut Option<library::picker::SavedWindowState>,
        start: &mut Instant,
    ) -> Result<(library::picker::PickOutcome, Option<(i64, bool)>)> {
        use library::picker::{KeyWindow, MagnifierWindow, PickAction, PickOutcome, PickerSession};
        let Ok(mag) = MagnifierWindow::new() else {
            return Ok((PickOutcome::Failed("Cannot pick color right now"), None));
        };
        let Ok(keys) = KeyWindow::new() else {
            return Ok((PickOutcome::Failed("Cannot pick color right now"), None));
        };
        let initial = screenz_win::cursor_position().unwrap_or((0, 0));
        let mut session = PickerSession::new(desktop, initial);
        let _ = mag.update(&session.desktop, session.pointer, session.editor_hidden);
        unsafe {
            SetCursor(Some(self.cross));
        }
        let mut clip = clipboard::WinClipboard {
            owner: self.tab.hwnd,
        };

        loop {
            keys.sync_held();
            if self.signing_out() {
                return Ok((session.step_cancel(), None));
            }
            while let Some(event) = self.tab.poll() {
                match event {
                    Event::Trigger(time) => {
                        return Ok((session.step_cancel(), Some((time, false))));
                    }
                    Event::Scroll(time) => {
                        return Ok((session.step_cancel(), Some((time, true))));
                    }
                    Event::Cancel | Event::Resize | Event::Menu => {
                        return Ok((session.step_cancel(), None));
                    }
                    Event::Quit => {
                        self.quit = true;
                        return Ok((session.step_cancel(), None));
                    }
                    _ => {}
                }
            }
            if let Some(id) = *capture_id {
                while let Some(event) = self.engine.poll_event() {
                    if let Err(e) = check_capture_event(id, event) {
                        log::recovered(format!("eyedropper capture event: {e}"));
                        return Ok((PickOutcome::Failed("Cannot pick color right now"), None));
                    }
                }
            }
            let session_ok =
                self.engine.system_events_seen() == self.epoch && safety::on_input_desktop();
            let escape =
                safety::escape_pressed(unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) });
            if picker_should_stop(start.elapsed(), session_ok, escape) {
                return Ok((session.step_cancel(), None));
            }

            while let Some(input) = self.engine.poll_overlay_input() {
                let Some(i) = self.overlays.iter().position(|o| o.id == input.overlay) else {
                    continue;
                };
                let bounds = self.tab.screens[i].bounds;
                let vx = bounds.x + input.position.0;
                let vy = bounds.y + input.position.1;
                match input.kind {
                    OverlayInputKind::Cancel => {
                        mag.hide();
                        self.wait_mouse_release(false);
                        return Ok((session.step_cancel(), None));
                    }
                    OverlayInputKind::PointerMove => {
                        if session.step_move(vx, vy) {
                            let _ = mag.update(
                                &session.desktop,
                                session.pointer,
                                session.editor_hidden,
                            );
                        }
                        unsafe {
                            SetCursor(Some(self.cross));
                        }
                    }
                    OverlayInputKind::PrimaryDown => {
                        session.step_move(vx, vy);
                        let res = session.step_pick(&mut clip);
                        mag.hide();
                        self.wait_mouse_release(true);
                        return Ok((res, None));
                    }
                    _ => {}
                }
            }

            while let Some((key, shift)) = keys.poll() {
                match session.step_key(key, shift, &mut clip) {
                    PickAction::Moved((nx, ny)) => {
                        unsafe {
                            let _ = SetCursorPos(nx, ny);
                        }
                        let _ =
                            mag.update(&session.desktop, session.pointer, session.editor_hidden);
                    }
                    PickAction::ToggleEditor(hide) => {
                        // Disarm watchdog BEFORE ending capture and re-freezing.
                        self.watchdog.disarm();
                        mag.hide();
                        for overlay in &self.overlays {
                            let _ = self.engine.hide_overlay(overlay.id);
                        }
                        if let Some(id) = capture_id.take() {
                            let _ = self.engine.end_capture(id);
                        }
                        if let Some(ed) = saved_editor.as_mut() {
                            ed.set_hidden(hide);
                        }
                        let settle = Instant::now() + Duration::from_millis(50);
                        while Instant::now() < settle {
                            let rem = settle.saturating_duration_since(Instant::now());
                            if self
                                .pump
                                .step(&mut self.engine, rem.min(Duration::from_millis(10)))?
                                == PumpStatus::Quit
                            {
                                self.quit = true;
                                return Ok((session.step_cancel(), None));
                            }
                            if self.signing_out() {
                                return Ok((session.step_cancel(), None));
                            }
                        }
                        match self.freeze_for_picker(start) {
                            Ok((new_id, new_desktop)) => {
                                *capture_id = Some(new_id);
                                session.desktop = new_desktop;
                                keys.focus();
                                keys.sync_held();
                                let _ = mag.update(
                                    &session.desktop,
                                    session.pointer,
                                    session.editor_hidden,
                                );
                                unsafe {
                                    SetCursor(Some(self.cross));
                                }
                            }
                            Err(e) => {
                                log::recovered(format!("eyedropper refreeze: {e}"));
                                return Ok((
                                    PickOutcome::Failed("Cannot pick color right now"),
                                    None,
                                ));
                            }
                        }
                    }
                    PickAction::Finished(res) => {
                        return Ok((res, None));
                    }
                }
            }

            let wait = Duration::from_millis(16).min(safety::LIMIT.saturating_sub(start.elapsed()));
            if self.pump.step(&mut self.engine, wait)? == PumpStatus::Quit {
                self.quit = true;
                return Ok((session.step_cancel(), None));
            }
        }
    }

    fn run_eyedropper(&mut self, req: library::picker::PickRequest) -> Result<Option<(i64, bool)>> {
        let _ocr_pause = self.history.shared.pause_ocr_for_capture();
        use library::picker::{PickOutcome, SavedWindowState};
        let shared = self.history.shared.clone();
        let reply = |outcome: PickOutcome| {
            let _ = req.reply.send(outcome);
            let _ = shared.post(&shared.window, library::PICK_DONE);
        };
        let _ = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) };
        if !safety::on_input_desktop() || self.overlays.is_empty() {
            reply(PickOutcome::Failed("Cannot pick color right now"));
            return Ok(None);
        }

        let mut saved_editor = SavedWindowState::capture(HWND(req.editor_hwnd as _));
        let mut start = Instant::now();
        let (initial_id, desktop) = match self.freeze_for_picker(&mut start) {
            Ok(v) => v,
            Err(e) => {
                log::recovered(format!("eyedropper freeze: {e}"));
                if should_restore_editor(
                    self.quit,
                    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0,
                ) {
                    if let Some(mut ed) = saved_editor.take() {
                        if update::is_ending() {
                            ed.set_hidden(false);
                            self.pending_editor_restore = Some(ed);
                        } else {
                            ed.restore();
                        }
                    }
                    if self.epoch == self.engine.system_events_seen() {
                        let _ = self.tab.show(false);
                    }
                }
                reply(PickOutcome::Failed("Cannot pick color right now"));
                return Ok(None);
            }
        };

        let mut capture_id = Some(initial_id);
        let escape_guard = (!cfg!(feature = "setup-test")).then(|| self.tab.register_escape());
        let loop_result =
            self.eyedropper_loop(&mut capture_id, desktop, &mut saved_editor, &mut start);

        // Cleanup runs on EVERY exit path (Ok, Err, quit, cancel, capture hotkey).
        drop(escape_guard);
        for overlay in &self.overlays {
            if let Err(err) = self.engine.hide_overlay(overlay.id) {
                log::recovered(format!("eyedropper hide overlay: {err}"));
                let _ = unsafe { ShowWindow(overlay.hwnd, SW_HIDE) };
            }
        }
        self.watchdog.disarm();
        unsafe {
            let mouse = GetCapture();
            if self.overlays.iter().any(|o| o.hwnd == mouse) {
                let _ = ReleaseCapture();
            }
            if !cfg!(feature = "setup-test") && !self.tab.is_smoke() {
                SetCursor(Some(self.arrow));
            }
        }
        if let Some(id) = capture_id.take() {
            let _ = self.engine.end_capture(id);
        }

        let (outcome, capture_hotkey, err) = match loop_result {
            Ok((outcome, hotkey)) => (outcome, hotkey, None),
            Err(e) => (PickOutcome::Cancelled, None, Some(e)),
        };

        let can_restore =
            should_restore_editor(self.quit, unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0);
        if can_restore && let Some(mut ed) = saved_editor.take() {
            if capture_hotkey.is_none() {
                if update::is_ending() {
                    // Sign-out was queried (not yet confirmed): unhide without stealing focus
                    // and restore focus if sign-out is later canceled (WM_ENDSESSION(0)).
                    ed.set_hidden(false);
                    self.pending_editor_restore = Some(ed);
                } else {
                    ed.restore();
                }
            } else {
                // Ensure the editor is not left hidden if a capture hotkey superseded the pick.
                ed.set_hidden(false);
            }
        }
        reply(outcome);

        if let Some(e) = err {
            return Err(e);
        }
        if capture_hotkey.is_none() && can_restore && self.epoch == self.engine.system_events_seen()
        {
            self.tab.show(false)?;
        }
        Ok(capture_hotkey)
    }
}

fn should_restore_editor(quit: bool, shutting_down: bool) -> bool {
    !quit && !shutting_down
}

fn picker_should_stop(elapsed: Duration, session_ok: bool, cancel: bool) -> bool {
    elapsed >= safety::LIMIT || !session_ok || cancel
}

fn button_for_wait(primary: bool, swapped: bool) -> VIRTUAL_KEY {
    if primary ^ swapped {
        VK_LBUTTON
    } else {
        VK_RBUTTON
    }
}

fn capture_wants_share(
    cfg: &share::ShareConfig,
    force_share: bool,
    policy: &policy::Policy,
) -> bool {
    cfg.configured() && (force_share || (!policy.disable_sharing && cfg.capture_and_share))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_uses_earliest_pending_deadline_and_counts_only_missing_tokens() {
        let mut gate = RevealGate::default();
        gate.observe(true, Duration::ZERO);
        assert!(gate.wait.is_none());
        assert_eq!(gate.timeouts, 0);
        gate.observe(false, Duration::ZERO);
        assert!(gate.wait.is_none());
        assert_eq!(gate.timeouts, 1);
        gate.observe(false, Duration::from_millis(12));
        gate.observe(false, Duration::from_millis(4));
        gate.observe(true, Duration::from_millis(1));
        assert_eq!(gate.wait, Some(Duration::from_millis(4)));
    }

    #[test]
    fn token_budget_is_one_refresh_plus_two_ms() {
        assert_eq!(stage_budget(0), stage_budget(60));
        assert_eq!(stage_budget(1), stage_budget(60));
        assert_eq!(stage_budget(100), Duration::from_millis(12));
        assert_eq!(stage_budget(120).as_micros(), 10333);
    }

    #[test]
    fn eyedropper_limit_and_button_release_swap_rules() {
        assert!(!picker_should_stop(Duration::from_secs(59), true, false));
        assert!(picker_should_stop(safety::LIMIT, true, false));
        assert!(picker_should_stop(Duration::ZERO, false, false));
        assert!(picker_should_stop(Duration::ZERO, true, true));

        assert!(should_restore_editor(false, false));
        assert!(!should_restore_editor(true, false));
        assert!(!should_restore_editor(false, true));

        // Canceled sign-out (WM_QUERYENDSESSION then WM_ENDSESSION(0)) during a color
        // pick must not set quit and must allow restoring both editor and widget.
        let _status = update::set_status_for_test(Default::default());
        let app = App::new(QpcClock::new().unwrap(), true).unwrap();
        assert!(!app.signing_out());
        unsafe {
            SendMessageW(app.tab.hwnd, WM_QUERYENDSESSION, None, None);
        }
        assert!(app.signing_out());
        assert!(!app.quit);
        assert!(should_restore_editor(app.quit, false));
        unsafe {
            SendMessageW(app.tab.hwnd, WM_ENDSESSION, Some(WPARAM(0)), None);
        }
        assert!(!app.signing_out());
        assert!(!app.quit);
        assert!(matches!(app.tab.poll(), Some(Event::SignOutCancelled)));

        assert_eq!(button_for_wait(true, false), VK_LBUTTON);
        assert_eq!(button_for_wait(false, false), VK_RBUTTON);
        assert_eq!(button_for_wait(true, true), VK_RBUTTON);
        assert_eq!(button_for_wait(false, true), VK_LBUTTON);
    }

    #[test]
    fn late_capture_failures_do_not_stop_a_new_capture() {
        enable_per_monitor_dpi_v2().unwrap();
        let mut engine = CaptureEngine::new(EngineConfig::default()).unwrap();
        let mut pump = MessagePump::new().unwrap();
        assert!(
            pump.run_until(&mut engine, Duration::from_secs(8), |e| e
                .all_displays_ready())
                .unwrap()
        );
        let name = &engine.displays()[0].device_name;
        let overlay = engine
            .create_overlay(
                name,
                OverlayConfig {
                    surface: screenz_win::OverlaySurface::Offscreen,
                    ..Default::default()
                },
            )
            .unwrap();
        let old = engine.trigger(name).unwrap().id();
        let current = engine.trigger(name).unwrap().id();
        for capture_id in [old, current] {
            for event in [
                CaptureEvent::Failed {
                    capture_id,
                    error: screenz_win::WinError::Timeout,
                },
                CaptureEvent::OverlayPresentFailed {
                    capture_id,
                    overlay,
                    error: screenz_win::WinError::Timeout,
                },
                CaptureEvent::FrozenTextureLost { capture_id },
            ] {
                let result = check_capture_event(current, event);
                if capture_id == old {
                    result.unwrap()
                } else {
                    assert!(result.is_err())
                }
            }
        }
        engine.end_capture(current).unwrap();
    }

    #[test]
    fn repeated_cloak_loss_preserves_backoff_until_stable() {
        let now = Instant::now();
        let mut since = None;
        for i in 0..4 {
            let t = now + Duration::from_secs(i);
            assert!(!stable_cloak(&mut since, false, t));
            assert!(!stable_cloak(&mut since, true, t));
        }
        assert!(!stable_cloak(
            &mut since,
            true,
            now + Duration::from_secs(4)
        ));
        assert!(stable_cloak(&mut since, true, now + Duration::from_secs(5)));
    }
    #[test]
    fn recovery_backoff_is_bounded() {
        assert_eq!(backoff(Duration::ZERO), RETRY_MIN);
        assert_eq!(backoff(RETRY_MIN), 2 * RETRY_MIN);
        assert_eq!(backoff(RETRY_MAX), RETRY_MAX);
    }

    #[test]
    fn second_display_failure_retires_cloaked_windows_and_allows_retry() {
        enable_per_monitor_dpi_v2().unwrap();
        let mut app = App::new(QpcClock::new().unwrap(), true).unwrap();
        assert!(
            app.pump
                .run_until(&mut app.engine, Duration::from_secs(8), |e| e
                    .all_displays_ready())
                .unwrap()
        );
        app.prepare(false).unwrap();
        let n = app.overlays.len();
        assert!(n > 0);
        assert!(app.overlays.iter().all(Overlay::app_cloaked));
        let hidden_tab = Overlay {
            hwnd: app.tab.hwnd,
            ..app.overlays[0]
        };
        assert!(!hidden_tab.app_cloaked());
        app.retire();
        app.tab.screens.insert(
            1,
            Screen {
                name: "missing-screenz-output".into(),
                bounds: app.tab.screens[0].bounds,
                work: app.tab.screens[0].bounds,
                dpi: 144,
            },
        );
        assert!(app.create_overlays().is_err());
        assert!(app.overlays.is_empty());
        app.prepare(false).unwrap();
        assert_eq!(app.overlays.len(), n);
    }

    #[test]
    fn clipboard_error_with_copy_path_still_ends_capture_and_allows_next_capture() {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};

        enable_per_monitor_dpi_v2().unwrap();
        let mut app = App::new(QpcClock::new().unwrap(), true).unwrap();
        let cloak = 1i32;
        unsafe {
            DwmSetWindowAttribute(app.tab.hwnd, DWMWA_CLOAK, (&raw const cloak).cast(), 4).unwrap();
        }
        assert!(
            app.pump
                .run_until(&mut app.engine, Duration::from_secs(8), |e| e
                    .all_displays_ready())
                .unwrap()
        );
        app.prepare(false).unwrap();
        app.tab.config.after.copy_path = true;

        let display_name = app.tab.screens[0].name.clone();
        let overlay_id = app.overlays[0].id;
        let rect = screenz_core::Rect::new(0, 0, 8, 8);
        let img = std::sync::Arc::new(screenz_core::Bgra8Image::new_zeroed(8, 8).unwrap());

        // First capture fails during deferred clipboard publish: end_capture and tab.show must still run.
        let id1 = app.engine.trigger_desktop(&display_name).unwrap();
        let item1 = Publication::from_image(&img).unwrap();
        let first = app.finish_region_capture(
            id1,
            false,
            None,
            Ok(Some((overlay_id, rect, Some((item1, img.clone()))))),
            None,
            |_app, _item| Err("simulated clipboard error".into()),
        );
        assert!(first.is_err());
        assert!(
            app.engine.capture_status(id1).is_err(),
            "first capture must be ended after clipboard error"
        );

        // Second capture must start and finish cleanly on the same engine, attaching PNG, CF_DIB,
        // CF_HDROP, and CF_UNICODETEXT when a temporary History folder saves the PNG.
        let temp_hist =
            std::env::temp_dir().join(format!("screenz-main-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_hist);
        std::fs::create_dir_all(&temp_hist).unwrap();
        let mut hist_cfg = config::Config {
            history: true,
            ..config::Config::default()
        };
        hist_cfg.after.copy_path = true;
        app.history = history::History::in_temp_folder(&temp_hist, &hist_cfg).unwrap();

        let id2 = app.engine.trigger_desktop(&display_name).unwrap();
        let item2 = Publication::from_image(&img).unwrap();
        let mut observed_formats = Vec::new();
        let second = app.finish_region_capture(
            id2,
            false,
            None,
            Ok(Some((overlay_id, rect, Some((item2, img.clone()))))),
            None,
            |_app, item| {
                observed_formats = item.test_format_sequence();
                Ok(true)
            },
        );
        assert!(second.is_ok());
        assert!(app.engine.capture_status(id2).is_err());
        assert_eq!(
            observed_formats,
            vec![
                clipboard::ClipboardFormat::Registered(clipboard::FORMAT_PNG),
                clipboard::ClipboardFormat::Standard(8),
                clipboard::ClipboardFormat::Standard(clipboard::CF_HDROP),
                clipboard::ClipboardFormat::Standard(13),
            ]
        );
        app.history = history::History::start(&config::Config::default(), true, false);
        let _ = std::fs::remove_dir_all(&temp_hist);

        // Scroll selection that hits a hide_error must end the capture and skip region save/publish.
        let before = app.history.shared.capture_number();
        let id3 = app.engine.trigger_desktop(&display_name).unwrap();
        let mut publish_called = false;
        let scroll_hide_err = app.finish_region_capture(
            id3,
            true,
            Some(screenz_win::WinError::Timeout),
            Ok(Some((overlay_id, rect, None))),
            None,
            |_app, _item| {
                publish_called = true;
                Ok(true)
            },
        );
        assert!(scroll_hide_err.is_err());
        assert!(!publish_called);
        assert_eq!(app.history.shared.capture_number(), before);
        assert!(app.engine.capture_status(id3).is_err());
    }

    #[test]
    fn cached_drawing_and_capture_paths_perform_zero_registry_reads() -> Result<()> {
        use crate::policy::{Policy, PolicyHive, test_support};

        let guard = test_support::TestPolicyGuard::new();
        guard.set_dword(PolicyHive::Hklm, "DisableSharing", 1);
        guard.set_dword(PolicyHive::Hklm, "DisableUpdateCheck", 1);
        guard.set_dword(PolicyHive::Hklm, "HistoryMaxItems", 50);
        let _ = crate::policy::refresh();

        // Reset counters after the startup refresh.
        test_support::reset_fresh_read_count();
        settings::reset_system_info_read_count_for_test();

        let cached_policy = crate::policy::cached();
        assert!(cached_policy.disable_sharing);
        assert!(cached_policy.disable_update_check);

        let cfg = config::Config {
            hotkeys: true,
            share: share::ShareConfig {
                enabled: true,
                endpoint: "https://example.com".into(),
                bucket: "bucket".into(),
                capture_and_share: true,
                capture_share_key: "Ctrl+Shift+Alt+F12".into(),
                ..Default::default()
            },
            ..Default::default()
        };

        // 1. N renders of widget preview, Settings pages, Status::button(), hotkey planning -> 0 reads.
        let waiting = update::Status {
            version: "9.9.9".into(),
            ..Default::default()
        };
        for _ in 0..20 {
            assert_eq!(waiting.button(), None);
            let _ = tab::planned_hotkeys(&cfg, &crate::policy::cached());
            let _ = tab::paint_preview(cfg.size, cfg.colors, [true, true], 96, true)?;
            let _ = tab::paint_preview(cfg.size, cfg.colors, [true, true], 96, false)?;
            assert!(
                !capture_wants_share(&cfg.share, false, &crate::policy::cached()),
                "auto-share must behave as off (no notice) when cached policy blocks sharing"
            );
            assert!(
                capture_wants_share(&cfg.share, true, &crate::policy::cached()),
                "explicit capture-and-share still enters gate check when invoked"
            );
        }
        // Render all 10 Settings pages 2 times using cached policy.
        for _ in 0..2 {
            for page_idx in 0..10 {
                let mut m = settings::test_model(page_idx, crate::policy::cached());
                m.set_policy(crate::policy::cached());
                m.paint_96()?;
            }
        }
        assert_eq!(
            test_support::fresh_read_count(),
            0,
            "drawing, Status::button(), widget preview, and auto-share checks must perform 0 registry reads"
        );

        // 2. History window layout and paint (grid + editor at 96/144 DPI) -> 0 registry reads.
        library::paint::test_paint_history_window_grid_and_editor()?;
        assert_eq!(
            test_support::fresh_read_count(),
            0,
            "History window layout and paint must perform 0 registry reads"
        );

        // 3. Real App::capture (offscreen overlay + pre-queued Cancel) and finish_region_capture
        //    (plain and capture-and-share) -> 0 registry reads.
        let mut app = App::new(QpcClock::new()?, true)?;
        {
            use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
            let cloak = 1i32;
            unsafe {
                DwmSetWindowAttribute(app.tab.hwnd, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
            }
        }
        app.tab.config.share = cfg.share.clone();
        let wait_end = Instant::now() + Duration::from_secs(5);
        while !app.engine.all_displays_ready() {
            assert!(Instant::now() < wait_end);
            let _ = app.pump.step(&mut app.engine, Duration::from_micros(250))?;
        }
        let display = app
            .engine
            .displays()
            .into_iter()
            .find(|d| d.is_primary)
            .ok_or("no primary display")?;
        let offscreen_id = app.engine.create_overlay(
            &display.device_name,
            OverlayConfig {
                surface: screenz_win::OverlaySurface::Offscreen,
                measure_draw_completion: true,
                ..OverlayConfig::default()
            },
        )?;
        let offscreen_hwnd = app.engine.overlay_hwnd(offscreen_id)?.unwrap_or_default();
        app.tab.screens = vec![App::screen(display.device_name.clone(), display.bounds)];
        app.overlays.push(Overlay {
            id: offscreen_id,
            hwnd: offscreen_hwnd,
            budget: stage_budget(display.refresh_hz),
            stage_deadline: Instant::now(),
        });

        for force_share in [false, true] {
            app.share_next_capture = force_share;
            app.tab.push_event_for_test(Event::Cancel);
            app.capture(app.clock.now(), false)?;
        }
        // Also exercise finish_region_capture with auto-share configured while DisableSharing=1 is cached.
        let cap_id = app.engine.trigger_desktop(&display.device_name)?;
        let img = std::sync::Arc::new(screenz_core::Bgra8Image::new_zeroed(8, 8).unwrap());
        let item = Publication::from_image(&img)?;
        app.share_next_capture = false;
        app.finish_region_capture(
            cap_id,
            false,
            None,
            Ok(Some((
                offscreen_id,
                screenz_core::Rect::new(0, 0, 8, 8),
                Some((item, img)),
            ))),
            None,
            |_app, _item| Ok(true),
        )?;
        assert_eq!(
            test_support::fresh_read_count(),
            0,
            "App::capture (offscreen) and finish_region_capture must perform 0 registry reads"
        );
        assert_eq!(
            settings::system_info_read_count_for_test(),
            0,
            "startup, drawing, Settings painting, History painting, and capture must perform 0 bug-report system-info reads"
        );

        // 4. Policy-changed event handler itself reads at most once per event.
        for expected in 1..=4usize {
            let changed = app.handle_policy_changed()?;
            assert!(!changed, "unchanged policy must not trigger re-sync");
            assert_eq!(
                test_support::fresh_read_count(),
                expected,
                "Event::PolicyChanged handler must read at most once per event"
            );
        }

        // 5. Stale cache (says allowed) -> fresh gate read detects DisableSharing=1 and updates cache.
        test_support::reset_fresh_read_count();
        test_support::set_cached_for_test(Policy::default());
        assert!(capture_wants_share(
            &cfg.share,
            false,
            &crate::policy::cached()
        ));
        let fresh = crate::policy::current();
        assert!(fresh.disable_sharing);
        assert_eq!(test_support::fresh_read_count(), 1);
        assert!(
            crate::policy::cached().disable_sharing,
            "fresh gate read must update cache so subsequent captures are silent"
        );
        assert!(!capture_wants_share(
            &cfg.share,
            false,
            &crate::policy::cached()
        ));
        Ok(())
    }

    #[test]
    fn settings_change_with_unchanged_policy_preserves_timer_notice_and_hotkeys() -> Result<()> {
        use crate::policy::{PolicyHive, test_support};

        let guard = test_support::TestPolicyGuard::new();
        let _ = crate::policy::refresh();

        let _status_guard = update::set_status_for_test(update::Status {
            notice: "Screenz is up to date.".into(),
            notice_global: false,
            ..Default::default()
        });
        let mut app = App::new(QpcClock::new()?, true)?;
        let six_hours_ms = 6 * 3600 * 1000;
        let notice_deadline = Instant::now() + Duration::from_secs(30);
        app.updater
            .configure_for_policy_test(&app.tab, six_hours_ms, Some(notice_deadline));
        assert_eq!(app.updater.schedule_calls_for_test(), 1);
        assert_eq!(app.updater.last_timer_ms_for_test(), Some(six_hours_ms));
        assert_eq!(app.tab.share_hotkey_sync_count_for_test(), 0);

        test_support::reset_fresh_read_count();

        // 1. N general WM_SETTINGCHANGE events with unchanged policy: zero timer, notice, or hotkey changes.
        for i in 1..=5usize {
            unsafe {
                SendMessageW(
                    app.tab.hwnd,
                    WM_SETTINGCHANGE,
                    Some(WPARAM(0)),
                    Some(LPARAM(0)),
                );
            }
            app.idle_step(false)?;
            assert_eq!(
                test_support::fresh_read_count(),
                i,
                "each PolicyChanged event must read policy at most once"
            );
            assert_eq!(
                app.updater.schedule_calls_for_test(),
                1,
                "unchanged WM_SETTINGCHANGE must not re-schedule update timer"
            );
            assert_eq!(
                app.updater.last_timer_ms_for_test(),
                Some(six_hours_ms),
                "6-hour update timer period must be preserved"
            );
            assert_eq!(
                app.updater.notice_until_for_test(),
                Some(notice_deadline),
                "update notice deadline must be preserved"
            );
            assert_eq!(update::status().notice, "Screenz is up to date.");
            assert_eq!(
                app.tab.share_hotkey_sync_count_for_test(),
                0,
                "unchanged WM_SETTINGCHANGE must perform zero hotkey re-registrations"
            );
        }

        // 2. Policy changes AND a gate read already refreshed the cache before WM_SETTINGCHANGE:
        //    applied_policy still differs, so the next PolicyChanged triggers exactly one sync.
        guard.set_dword(PolicyHive::Hklm, "DisableSharing", 1);
        guard.set_dword(PolicyHive::Hklm, "DisableUpdateCheck", 1);
        let gate_read = crate::policy::current();
        assert!(gate_read.disable_sharing && gate_read.disable_update_check);
        test_support::reset_fresh_read_count();

        unsafe {
            SendMessageW(
                app.tab.hwnd,
                WM_SETTINGCHANGE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        app.idle_step(false)?;
        assert_eq!(test_support::fresh_read_count(), 1);
        assert_eq!(
            app.updater.schedule_calls_for_test(),
            2,
            "policy change must sync update timer once"
        );
        assert_eq!(
            app.updater.last_timer_ms_for_test(),
            None,
            "DisableUpdateCheck=1 must stop the update timer"
        );
        assert_eq!(
            app.tab.share_hotkey_sync_count_for_test(),
            1,
            "DisableSharing change must sync share hotkey once"
        );

        // 3. A subsequent WM_SETTINGCHANGE with the same new policy triggers zero additional syncs.
        unsafe {
            SendMessageW(
                app.tab.hwnd,
                WM_SETTINGCHANGE,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            );
        }
        app.idle_step(false)?;
        assert_eq!(test_support::fresh_read_count(), 2);
        assert_eq!(app.updater.schedule_calls_for_test(), 2);
        assert_eq!(app.tab.share_hotkey_sync_count_for_test(), 1);

        app.updater.join_active_for_test();
        Ok(())
    }
}

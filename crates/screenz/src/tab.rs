mod grip;
use crate::tray::{self, Command, Tray};
use crate::{
    Result,
    config::{Colors, Config, shortcut},
    geometry::{self, Anchor, Edge, Layout, Point, Screen, TabSize, Zone},
    startup::{self, Status as Startup},
};
use screenz_core::Rect;
use screenz_win::{QpcClock, cursor_position};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::*,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{HOVER_DEFAULT, WM_MOUSEHOVER, WM_MOUSELEAVE},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

pub const TITLE: PCWSTR = crate::identity::TITLE;
pub(crate) const LOCATE: u32 = WM_APP + 89;
const MOTION_TIMER: usize = 842;

const OPEN_MS: u64 = 50;
const CLOSE_MS: u64 = 100;
const OPEN_START_PROGRESS: f32 = 0.55;
const BRIEF_LEAVE_CLOSE_MS: u64 = 250;
const STAY_LEAVE_CLOSE_MS: u64 = 400;
const STAY_THRESHOLD_MS: u64 = 300;
const FIRST_START_MS: u64 = 3000;
const ANIM_STEP_MS: u64 = 6;

const SYMBOL_DARK: [f32; 3] = [15.0, 34.0, 56.0];
const GEAR_COLOR: [u8; 3] = [0xdc, 0xe8, 0xf4];
const GRIP_COLOR: [f32; 3] = [0x9f as f32, 0xb2 as f32, 0xc6 as f32];
const AMBER: [f32; 3] = [255.0, 176.0, 32.0];

pub fn request_launch(title: PCWSTR, action: crate::shell::Launch) -> Result<()> {
    if action == crate::shell::Launch::Background {
        return Ok(());
    }
    let result = request(title, action as usize);
    if result.is_err() && !cfg!(any(test, feature = "setup-test")) {
        unsafe {
            MessageBoxW(
                None,
                w!("Screenz did not respond. Try again."),
                TITLE,
                MB_OK,
            );
        }
    }
    result
}
fn request(title: PCWSTR, code: usize) -> Result<()> {
    // A simultaneous launch can acquire the mutex before it creates its tab.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(hwnd) = unsafe { FindWindowW(crate::identity::EDGE, title) } {
            unsafe {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                PostMessageW(Some(hwnd), LOCATE, WPARAM(code), LPARAM(0))?
            };
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err("could not find the running Screenz tab".into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

pub const SETTINGS: u32 = WM_APP + 101;
pub const APPLY: u32 = WM_APP + 102;
pub const WELCOME: u32 = WM_APP + 103;
pub const SHARE_NOTICE: u32 = WM_APP + 104;
pub const SHARE_CONFIRM: u32 = WM_APP + 105;
pub const POLICY_CHANGED: u32 = WM_APP + 106;
const COMMANDS: [Command; 3] = [Command::Region, Command::Scroll, Command::History];
pub(crate) const SHARE_HOTKEY_ID: i32 = 38;
const ESC: i32 = 2;
const MOD_MASK: u32 = MOD_ALT.0 | MOD_CONTROL.0 | MOD_SHIFT.0 | MOD_WIN.0;

fn escape_modifiers(hotkey: &str) -> impl Iterator<Item = HOT_KEY_MODIFIERS> {
    let enabled = shortcut(hotkey).map_or(0, |(mods, _)| mods.0 & MOD_MASK);
    (0..=MOD_MASK)
        .filter(move |bits| bits & !enabled == 0)
        .map(|bits| HOT_KEY_MODIFIERS(bits) | MOD_NOREPEAT)
}

fn animations_enabled() -> bool {
    let mut enabled: i32 = 1;
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut enabled).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || enabled != 0
}

fn ease_out(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Rest,
    Opening { start: u64, from: f32 },
    Open,
    CloseDelay { since: u64, delay: u64 },
    Closing { start: u64, from: f32 },
}

#[derive(Clone, Copy, Debug)]
struct Motion {
    strip_mode: bool,
    animations: bool,
    phase: Phase,
    pointer_in: bool,
    open_since: Option<u64>,
    left_at: Option<u64>,
    leave_delay: u64,
    pressed: bool,
    dragging: bool,
    menu: bool,
    notice: bool,
    intro_until: Option<u64>,
}

impl Motion {
    fn new(strip_mode: bool, animations: bool, first_start: bool, now: u64) -> Self {
        let intro_until = (strip_mode && first_start).then_some(now + FIRST_START_MS);
        let phase = if !strip_mode || intro_until.is_some() {
            Phase::Open
        } else {
            Phase::Rest
        };
        Self {
            strip_mode,
            animations,
            phase,
            pointer_in: false,
            open_since: None,
            left_at: None,
            leave_delay: BRIEF_LEAVE_CLOSE_MS,
            pressed: false,
            dragging: false,
            menu: false,
            notice: false,
            intro_until,
        }
    }

    fn held(&self, now: u64) -> bool {
        !self.strip_mode
            || self.pressed
            || self.dragging
            || self.menu
            || self.notice
            || self.intro_until.is_some_and(|until| now < until)
    }

    fn progress(&self, now: u64) -> f32 {
        match self.phase {
            Phase::Rest => 0.0,
            Phase::Open | Phase::CloseDelay { .. } => 1.0,
            Phase::Opening { start, from } => {
                let t = (now.saturating_sub(start) as f32 / OPEN_MS as f32).clamp(0.0, 1.0);
                from + (1.0 - from) * ease_out(t)
            }
            Phase::Closing { start, from } => {
                let dur = (CLOSE_MS as f32 * from).max(1.0);
                let t = (now.saturating_sub(start) as f32 / dur).clamp(0.0, 1.0);
                from * (1.0 - ease_out(t))
            }
        }
    }

    fn start_open(&mut self, now: u64, from: f32) {
        if self.animations && from < 1.0 {
            self.phase = Phase::Opening { start: now, from };
        } else {
            self.phase = Phase::Open;
            if self.pointer_in {
                self.open_since.get_or_insert(now);
            }
        }
    }

    fn start_close(&mut self, now: u64) {
        let from = self.progress(now);
        self.open_since = None;
        if self.animations && from > 0.0 {
            self.phase = Phase::Closing { start: now, from };
        } else {
            self.phase = Phase::Rest;
        }
    }

    fn open_immediately(&mut self) {
        self.phase = Phase::Open;
    }

    fn on_pointer_enter(&mut self, now: u64) -> bool {
        self.pointer_in = true;
        self.left_at = None;
        let before = self.phase;
        match self.phase {
            Phase::Rest => {
                if self.strip_mode {
                    self.start_open(now, OPEN_START_PROGRESS);
                } else {
                    self.phase = Phase::Open;
                    self.open_since.get_or_insert(now);
                }
            }
            Phase::CloseDelay { .. } => {
                self.phase = Phase::Open;
                self.open_since = Some(now);
            }
            Phase::Closing { .. } => {
                let p = self.progress(now).max(OPEN_START_PROGRESS);
                self.start_open(now, p);
            }
            Phase::Open => {
                self.open_since.get_or_insert(now);
            }
            Phase::Opening { .. } => {}
        }
        self.phase != before
    }

    fn on_pointer_leave(&mut self, now: u64) -> bool {
        self.pointer_in = false;
        self.left_at = Some(now);
        let stayed = self
            .open_since
            .take()
            .is_some_and(|since| now.saturating_sub(since) > STAY_THRESHOLD_MS);
        self.leave_delay = if stayed {
            STAY_LEAVE_CLOSE_MS
        } else {
            BRIEF_LEAVE_CLOSE_MS
        };
        let before = self.phase;
        match self.phase {
            Phase::Open if !self.held(now) => {
                self.phase = Phase::CloseDelay {
                    since: now,
                    delay: self.leave_delay,
                };
            }
            Phase::Rest
            | Phase::Opening { .. }
            | Phase::Open
            | Phase::CloseDelay { .. }
            | Phase::Closing { .. } => {}
        }
        self.phase != before
    }

    fn sync_holds(&mut self, now: u64, immediate_close: bool) -> bool {
        let before = self.phase;
        if self.held(now) {
            if !matches!(self.phase, Phase::Open) {
                self.phase = Phase::Open;
            }
        } else if !self.pointer_in && matches!(self.phase, Phase::Open) {
            if immediate_close {
                self.start_close(now);
            } else {
                let since = self.left_at.unwrap_or(now);
                let delay = self.leave_delay;
                if now >= since + delay {
                    self.start_close(now);
                } else {
                    self.phase = Phase::CloseDelay { since, delay };
                }
            }
        }
        self.phase != before
    }

    fn set_strip_mode(&mut self, strip_mode: bool, now: u64) -> bool {
        if self.strip_mode == strip_mode {
            return false;
        }
        self.strip_mode = strip_mode;
        if !strip_mode {
            self.intro_until = None;
            let before = self.phase;
            self.phase = Phase::Open;
            before != self.phase
        } else {
            self.sync_holds(now, true)
        }
    }

    fn tick(&mut self, now: u64) -> bool {
        let mut changed = false;
        if self.intro_until.is_some_and(|until| now >= until) {
            self.intro_until = None;
            if !self.held(now) && !self.pointer_in && matches!(self.phase, Phase::Open) {
                self.start_close(now);
                changed = true;
            }
        }
        match self.phase {
            Phase::Opening { .. } => {
                if self.progress(now) >= 1.0 {
                    self.phase = Phase::Open;
                    if self.pointer_in {
                        self.open_since.get_or_insert(now);
                    } else if !self.held(now) {
                        let since = self.left_at.unwrap_or(now);
                        let delay = self.leave_delay;
                        if now >= since + delay {
                            self.start_close(now);
                        } else {
                            self.phase = Phase::CloseDelay { since, delay };
                        }
                    }
                }
                changed = true;
            }
            Phase::CloseDelay { since, delay } if now >= since + delay => {
                if self.held(now) || self.pointer_in {
                    self.phase = Phase::Open;
                } else {
                    self.start_close(now);
                }
                changed = true;
            }
            Phase::Closing { .. } => {
                if self.progress(now) <= 0.0 {
                    self.phase = Phase::Rest;
                }
                changed = true;
            }
            _ => {}
        }
        changed
    }

    /// High-resolution waitable timer step for active animations only; `None` at rest/open/delay.
    fn anim_wait_ms(&self, now: u64) -> Option<u64> {
        match self.phase {
            Phase::Opening { start, .. } => {
                Some((start + OPEN_MS).saturating_sub(now).clamp(1, ANIM_STEP_MS))
            }
            Phase::Closing { start, from } => {
                let dur = (CLOSE_MS as f32 * from).ceil().max(1.0) as u64;
                Some((start + dur).saturating_sub(now).clamp(1, 8))
            }
            _ => None,
        }
    }

    /// Coarse `WM_TIMER` delay for intro/close-delay only; `None` when idle or animating via high-res timer.
    fn next_timer_ms(&self, now: u64) -> Option<u32> {
        let intro = self
            .intro_until
            .filter(|_| self.strip_mode)
            .map(|until| until.saturating_sub(now).max(1) as u32);
        let phase_ms = match self.phase {
            Phase::Rest | Phase::Open | Phase::Opening { .. } | Phase::Closing { .. } => None,
            Phase::CloseDelay { since, delay } => {
                Some((since + delay).saturating_sub(now).max(1) as u32)
            }
        };
        match (intro, phase_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Face {
    Idle,
    Locate,
    Menu(Startup),
    StartupNotice(Startup),
    FileFailed,
    UpdateNotice,
    ShareNotice,
    ReviewLimits,
    HistoryFailed,
    Interrupted(crate::history::SaveState),
    Success,
}

impl Face {
    fn is_notice(self) -> bool {
        !matches!(self, Self::Idle | Self::Menu(_))
    }
}

#[derive(Clone, Copy)]
struct View {
    layout: Layout,
    colors: Colors,
    face: Face,
    progress: f32,
    update_ready: bool,
    hover: Option<Zone>,
    pressed: Option<Zone>,
    badge_hover: bool,
    label: Option<Rect>,
    tooltip: Option<(Rect, &'static str)>,
    badge: Option<Rect>,
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect::new(
        x,
        y,
        (a.right().max(b.right()) - x) as u32,
        (a.bottom().max(b.bottom()) - y) as u32,
    )
}

// Place a small round amber button beside the open tab without touching the tab zones.
fn badge_rect(layout: Layout, work: Rect) -> Rect {
    let r = layout.rect;
    let tab_depth = if layout.edge.vertical() {
        r.width
    } else {
        r.height
    } as i32;
    let d = geometry::scaled(22, layout.dpi).min(tab_depth).max(12);
    let gap = geometry::scaled(4, layout.dpi);
    let (x, y) = if layout.edge.vertical() {
        let x = r.x + (r.width as i32 - d) / 2;
        let below = r.bottom() + gap;
        let y = if below + d <= work.bottom() {
            below
        } else {
            (r.y - gap - d).max(work.y)
        };
        (x, y)
    } else {
        let y = r.y + (r.height as i32 - d) / 2;
        let right = r.right() + gap;
        let x = if right + d <= work.right() {
            right
        } else {
            (r.x - gap - d).max(work.x)
        };
        (x, y)
    };
    Rect::new(x, y, d as u32, d as u32)
}

fn tooltip_text(zone: Zone) -> Option<&'static str> {
    match zone {
        Zone::Region => Some("Capture region"),
        Zone::Scroll => Some("Capture scrolling area"),
        Zone::Settings => Some("Settings"),
        Zone::Grip => None,
    }
}

fn tooltip_rect(layout: Layout, work: Rect, zone: Zone) -> Option<(Rect, &'static str)> {
    let text = tooltip_text(zone)?;
    let w = geometry::scaled(
        match zone {
            Zone::Region => 112,
            Zone::Scroll => 158,
            Zone::Settings => 72,
            Zone::Grip => return None,
        },
        layout.dpi,
    );
    let h = geometry::scaled(24, layout.dpi);
    let gap = geometry::scaled(4, layout.dpi);
    let m = layout.metrics();
    let (a0, a1) = match zone {
        Zone::Region if m.zones[0] => (m.region_start(), m.region_end()),
        Zone::Scroll if m.zones[1] => (m.scroll_start(), m.scroll_end()),
        Zone::Settings => (m.gear_start(), m.gear_end()),
        _ => return None,
    };
    let mid_along = (a0 + a1) / 2;
    let r = layout.rect;
    let (x, y) = match layout.edge {
        Edge::Top => (r.x + mid_along - w / 2, r.bottom() + gap),
        Edge::Bottom => (r.x + mid_along - w / 2, r.y - gap - h),
        Edge::Left => (r.right() + gap, r.y + mid_along - h / 2),
        Edge::Right => (r.x - gap - w, r.y + mid_along - h / 2),
    };
    let clamped = Rect::new(
        x.min(work.right() - w).max(work.x),
        y.min(work.bottom() - h).max(work.y),
        w as u32,
        h as u32,
    );
    Some((clamped, text))
}

impl View {
    fn visible_rect(self) -> Rect {
        self.layout.visible_rect(self.progress)
    }

    fn bounds(self) -> Rect {
        let mut r = self.visible_rect();
        if let Some(label) = self.label {
            r = union_rect(r, label);
        }
        if let Some((tip, _)) = self.tooltip {
            r = union_rect(r, tip);
        }
        if let Some(badge) = self.badge {
            r = union_rect(r, badge);
        }
        r
    }

    fn vis_local(self, (x, y): Point) -> Point {
        let bounds = self.bounds();
        let vis = self.visible_rect();
        (x + bounds.x - vis.x, y + bounds.y - vis.y)
    }

    /// Map a point in `visible_rect`-local coordinates into full open-layout coordinates.
    fn vis_to_open(self, p: Point) -> Point {
        let vis = self.visible_rect();
        let m = self.layout.metrics();
        let vis_depth = if self.layout.edge.vertical() {
            vis.width as i32
        } else {
            vis.height as i32
        };
        let shift = m.depth - vis_depth;
        match self.layout.edge {
            Edge::Top => (p.0, p.1 + shift),
            Edge::Bottom => (p.0, p.1),
            Edge::Left => (p.0 + shift, p.1),
            Edge::Right => (p.0, p.1),
        }
    }

    fn on_rest_dot(self, vis_pt: Point) -> bool {
        if self.progress > 0.0 || !self.update_ready {
            return false;
        }
        let vis = self.visible_rect();
        if !(0..vis.width as i32).contains(&vis_pt.0) || !(0..vis.height as i32).contains(&vis_pt.1)
        {
            return false;
        }
        let (along, across) = self.layout.along_across_in(vis, vis_pt);
        self.layout.metrics().rest_dot_sdf(along, across) <= 0.5
    }

    fn on_rest_dot_open(self, point: Point) -> bool {
        if !self.update_ready {
            return false;
        }
        let open_pt = self.open_local(point);
        let (along, across) = self.layout.along_across_in(self.layout.rect, open_pt);
        self.layout.metrics().rest_dot_sdf(along, across) <= 1.0
    }

    fn on_badge(self, point: Point) -> bool {
        let Some(b) = self.badge else {
            return false;
        };
        let bounds = self.bounds();
        let sx = bounds.x + point.0;
        let sy = bounds.y + point.1;
        let cx = b.x as f32 + b.width as f32 * 0.5;
        let cy = b.y as f32 + b.height as f32 * 0.5;
        let radius = b.width.min(b.height) as f32 * 0.5;
        ((sx as f32 + 0.5) - cx).hypot((sy as f32 + 0.5) - cy) <= radius
    }

    /// Map a point in `bounds`-local coordinates into the final open-layout coordinates.
    fn open_local(self, (x, y): Point) -> Point {
        let bounds = self.bounds();
        let open = self.layout.rect;
        (x + bounds.x - open.x, y + bounds.y - open.y)
    }

    fn zone_at_bounds(self, point: Point) -> Option<Zone> {
        if self.progress <= 0.0 {
            return None;
        }
        let vis = self.visible_rect();
        let vpt = self.vis_local(point);
        if !(0..vis.width as i32).contains(&vpt.0) || !(0..vis.height as i32).contains(&vpt.1) {
            return None;
        }
        self.layout.zone(self.open_local(point))
    }

    fn hit_test(self, point: Point) -> bool {
        let bounds = self.bounds();
        let screen = (bounds.x + point.0, bounds.y + point.1);
        if self
            .label
            .is_some_and(|l| l.contains_point(screen.0, screen.1))
        {
            return true;
        }
        if self.on_badge(point) {
            return true;
        }
        let vis = self.visible_rect();
        let vpt = self.vis_local(point);
        if !(0..vis.width as i32).contains(&vpt.0) || !(0..vis.height as i32).contains(&vpt.1) {
            return false;
        }
        if self.progress <= 0.0 {
            self.layout.strip_alpha(vis, vpt) > 0 || self.on_rest_dot(vpt)
        } else {
            self.layout.alpha(self.vis_to_open(vpt)) > 0
        }
    }

    fn mouse(self, msg: u32, wp: WPARAM, lp: LPARAM, time: i64) -> Option<Event> {
        let p = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
        let screen = (self.bounds().x + p.0, self.bounds().y + p.1);
        match msg {
            WM_LBUTTONUP => {
                if self.pressed.is_some() {
                    Some(Event::Release(self.zone_at_bounds(p)))
                } else {
                    Some(Event::EndDrag(Some(screen)))
                }
            }
            WM_MOUSEMOVE if wp.0 & 1 != 0 && self.pressed.is_none() => Some(Event::Drag(screen)),
            WM_MOUSEMOVE => Some(Event::Pointer(
                self.zone_at_bounds(p),
                self.on_badge(p) || self.on_rest_dot(self.vis_local(p)),
            )),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => match self.press(p, time) {
                Some(Event::Down(Zone::Grip, _)) if msg == WM_LBUTTONDBLCLK => Some(Event::History),
                Some(Event::Down(Zone::Grip, _)) => Some(Event::Grip(screen)),
                Some(Event::Down(Zone::Settings, _)) => Some(Event::Press(Zone::Settings)),
                event => event,
            },
            _ => None,
        }
    }

    fn press(self, point: Point, time: i64) -> Option<Event> {
        match self.face {
            Face::Menu(shown) => {
                let label = self.label?;
                let p = (point.0 + self.bounds().x, point.1 + self.bounds().y);
                if !label.contains_point(p.0, p.1) {
                    return Some(Event::Cancel);
                }
                Some(match (p.1 - label.y) * 4 / label.height as i32 {
                    0 => Event::History,
                    1 => Event::ToggleStartup(shown),
                    2 => Command::Settings.event(0),
                    _ => Event::Quit,
                })
            }
            _ => {
                if self.on_badge(point) || self.on_rest_dot(self.vis_local(point)) {
                    return Some(Event::Update(crate::update::INSTALL, 0));
                }
                if self.progress <= 0.0 {
                    let vis = self.visible_rect();
                    let vpt = self.vis_local(point);
                    if self.layout.strip_alpha(vis, vpt) > 0 {
                        // A press before frame 1 only opens the widget; it must not trigger an action.
                        return Some(Event::OpenNow);
                    }
                    return None;
                }
                self.zone_at_bounds(point)
                    .map(|zone| Event::Down(zone, time))
            }
        }
    }
}

pub enum Event {
    Update(u32, usize),
    Launch(crate::shell::Launch),
    Settings,
    Welcome,
    Apply,
    ShareNotice,
    ShareConfirm,
    PolicyChanged,
    SignOutCancelled,
    TrayMenu(Point),
    Locate,
    Pointer(Option<Zone>, bool),
    Leave,
    HoverTip,
    OpenNow,
    Tick,
    Press(Zone),
    Release(Option<Zone>),
    History,
    Grip(Point),
    Hover,
    Menu,
    ToggleStartup(Startup),
    Down(Zone, i64),
    Drag(Point),
    EndDrag(Option<Point>),
    Trigger(i64),
    TriggerShare(i64),
    Scroll(i64),
    Cancel,
    Quit,
    Resize,
    AnimChanged,
}

pub struct EscapeGuard {
    hwnd: HWND,
    selecting: Rc<Cell<bool>>,
    keys: u16,
}

impl Drop for EscapeGuard {
    fn drop(&mut self) {
        self.selecting.set(false);
        for bit in 0..=MOD_MASK {
            if self.keys & (1 << bit) != 0 {
                let _ = unsafe { UnregisterHotKey(Some(self.hwnd), ESC + bit as i32) };
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    edge: Edge,
    dpi: u32,
    size: TabSize,
    zones: [bool; 2],
    colors: Colors,
    badge_rel: Option<(i32, i32, u32, u32)>,
}

impl CacheKey {
    fn from(layout: Layout, colors: Colors, badge: Option<Rect>) -> Self {
        let badge_rel =
            badge.map(|b| (b.x - layout.rect.x, b.y - layout.rect.y, b.width, b.height));
        Self {
            edge: layout.edge,
            dpi: layout.dpi,
            size: layout.size,
            zones: layout.zones,
            colors,
            badge_rel,
        }
    }
}

/// Pre-rendered premultiplied BGRA bitmaps of the open widget states (including any pending update
/// badge) plus a persistent scratch DIB so frame 1 and all subsequent opening/closing frames
/// present with a fast memcpy + UpdateLayeredWindow.
struct OpenCache {
    key: CacheKey,
    w: usize,
    h: usize,
    dib_w: usize,
    dib_h: usize,
    base: Vec<[u8; 4]>,
    hover_region: Vec<[u8; 4]>,
    hover_scroll: Vec<[u8; 4]>,
    hover_settings: Vec<[u8; 4]>,
    badge_w: usize,
    badge_h: usize,
    badge_normal: Vec<[u8; 4]>,
    badge_hover: Vec<[u8; 4]>,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut [u8; 4],
}

impl Drop for OpenCache {
    fn drop(&mut self) {
        unsafe {
            if !self.old.is_invalid() {
                let _ = SelectObject(self.dc, self.old);
            }
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

impl OpenCache {
    fn build(layout: Layout, colors: Colors, badge: Option<Rect>) -> Result<Self> {
        let w = layout.rect.width as usize;
        let h = layout.rect.height as usize;
        let render_buf = |hover: Option<Zone>| -> Vec<[u8; 4]> {
            let view = View {
                layout,
                colors,
                face: Face::Idle,
                progress: 1.0,
                update_ready: false,
                hover,
                pressed: None,
                badge_hover: false,
                label: None,
                tooltip: None,
                badge: None,
            };
            let mut buf = vec![[0u8; 4]; w * h];
            for (y, row) in buf.chunks_exact_mut(w).enumerate() {
                for (x, px) in row.iter_mut().enumerate() {
                    *px = tab_pixel(view, (x as i32, y as i32));
                }
            }
            buf
        };
        let base = render_buf(None);
        let hover_region = if layout.zones[0] {
            render_buf(Some(Zone::Region))
        } else {
            Vec::new()
        };
        let hover_scroll = if layout.zones[1] {
            render_buf(Some(Zone::Scroll))
        } else {
            Vec::new()
        };
        let hover_settings = render_buf(Some(Zone::Settings));

        let (badge_w, badge_h, badge_normal, badge_hover, dib_w, dib_h) = if let Some(b) = badge {
            let bw = b.width as usize;
            let bh = b.height as usize;
            let render_badge = |hovered: bool| -> Vec<[u8; 4]> {
                let view = View {
                    layout,
                    colors,
                    face: Face::Idle,
                    progress: 1.0,
                    update_ready: true,
                    hover: None,
                    pressed: None,
                    badge_hover: hovered,
                    label: None,
                    tooltip: None,
                    badge: Some(b),
                };
                let bounds = view.bounds();
                let ox = b.x - bounds.x;
                let oy = b.y - bounds.y;
                let mut buf = vec![[0u8; 4]; bw * bh];
                for (y, row) in buf.chunks_exact_mut(bw).enumerate() {
                    for (x, px) in row.iter_mut().enumerate() {
                        *px = badge_pixel(view, (ox + x as i32, oy + y as i32));
                    }
                }
                buf
            };
            let ux = layout.rect.x.min(b.x);
            let uy = layout.rect.y.min(b.y);
            let ur = layout.rect.right().max(b.right());
            let ub = layout.rect.bottom().max(b.bottom());
            (
                bw,
                bh,
                render_badge(false),
                render_badge(true),
                (ur - ux) as usize,
                (ub - uy) as usize,
            )
        } else {
            (0, 0, Vec::new(), Vec::new(), w, h)
        };

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: dib_w as i32,
                biHeight: -(dib_h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut raw_bits = std::ptr::null_mut();
        unsafe {
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut raw_bits, None, 0)?;
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                let _ = DeleteObject(bitmap.into());
                return Err("cannot create cached tab DC".into());
            }
            let old = SelectObject(dc, bitmap.into());
            if old.is_invalid() || raw_bits.is_null() {
                let _ = DeleteDC(dc);
                let _ = DeleteObject(bitmap.into());
                return Err("cannot select cached tab DIB".into());
            }
            Ok(Self {
                key: CacheKey::from(layout, colors, badge),
                w,
                h,
                dib_w,
                dib_h,
                base,
                hover_region,
                hover_scroll,
                hover_settings,
                badge_w,
                badge_h,
                badge_normal,
                badge_hover,
                dc,
                bitmap,
                old,
                bits: raw_bits.cast::<[u8; 4]>(),
            })
        }
    }

    fn matches(&self, view: View) -> bool {
        view.progress > 0.0
            && view.face == Face::Idle
            && view.pressed.is_none()
            && view.label.is_none()
            && view.tooltip.is_none()
            && (view.badge.is_none() || self.key.badge_rel.is_some())
            && self.key
                == CacheKey::from(
                    view.layout,
                    view.colors,
                    if view.badge.is_some() {
                        view.badge
                    } else if self.key.badge_rel.is_some() {
                        self.key.badge_rel.map(|(rx, ry, bw, bh)| {
                            Rect::new(view.layout.rect.x + rx, view.layout.rect.y + ry, bw, bh)
                        })
                    } else {
                        None
                    },
                )
    }

    fn present(&self, hwnd: HWND, view: View) -> Result<()> {
        let src = match view.hover {
            Some(Zone::Region) if !self.hover_region.is_empty() => &self.hover_region,
            Some(Zone::Scroll) if !self.hover_scroll.is_empty() => &self.hover_scroll,
            Some(Zone::Settings) => &self.hover_settings,
            _ => &self.base,
        };
        let vis = view.visible_rect();
        let bounds = view.bounds();
        let bw = bounds.width as usize;
        let bh = bounds.height as usize;
        let vw = vis.width as usize;
        let vh = vis.height as usize;
        if bw > self.dib_w || bh > self.dib_h {
            return Err("cached tab DIB smaller than view bounds".into());
        }
        let dst = unsafe { std::slice::from_raw_parts_mut(self.bits, self.dib_w * self.dib_h) };
        let fast_no_badge = view.badge.is_none() && self.dib_w == self.w && bw == vw && bh == vh;
        if fast_no_badge {
            match view.layout.edge {
                Edge::Top => {
                    let shift = self.h.saturating_sub(vh);
                    dst[..vh * self.w].copy_from_slice(&src[shift * self.w..self.h * self.w]);
                }
                Edge::Bottom => {
                    dst[..vh * self.w].copy_from_slice(&src[..vh * self.w]);
                }
                Edge::Left => {
                    let shift = self.w.saturating_sub(vw);
                    for y in 0..self.h {
                        let row_off = y * self.w;
                        dst[row_off..row_off + vw]
                            .copy_from_slice(&src[row_off + shift..row_off + self.w]);
                    }
                }
                Edge::Right => {
                    for y in 0..self.h {
                        let row_off = y * self.w;
                        dst[row_off..row_off + vw].copy_from_slice(&src[row_off..row_off + vw]);
                    }
                }
            }
        } else {
            for y in 0..bh {
                let row_off = y * self.dib_w;
                dst[row_off..row_off + bw].fill([0; 4]);
            }
            let vx_off = (vis.x - bounds.x) as usize;
            let vy_off = (vis.y - bounds.y) as usize;
            let (src_x, src_y) = match view.layout.edge {
                Edge::Top => (0, self.h.saturating_sub(vh)),
                Edge::Bottom => (0, 0),
                Edge::Left => (self.w.saturating_sub(vw), 0),
                Edge::Right => (0, 0),
            };
            for y in 0..vh {
                let dst_off = (vy_off + y) * self.dib_w + vx_off;
                let src_off = (src_y + y) * self.w + src_x;
                dst[dst_off..dst_off + vw].copy_from_slice(&src[src_off..src_off + vw]);
            }
            if let Some(b) = view.badge {
                let badge_src = if view.badge_hover {
                    &self.badge_hover
                } else {
                    &self.badge_normal
                };
                if !badge_src.is_empty()
                    && b.width as usize == self.badge_w
                    && b.height as usize == self.badge_h
                {
                    let bx_off = (b.x - bounds.x) as usize;
                    let by_off = (b.y - bounds.y) as usize;
                    for y in 0..self.badge_h {
                        let dst_row = &mut dst[(by_off + y) * self.dib_w + bx_off
                            ..(by_off + y) * self.dib_w + bx_off + self.badge_w];
                        let src_row = &badge_src[y * self.badge_w..(y + 1) * self.badge_w];
                        for (d, s) in dst_row.iter_mut().zip(src_row) {
                            if d[3] == 0 {
                                *d = *s;
                            }
                        }
                    }
                }
            }
        }
        let size = SIZE {
            cx: bw as i32,
            cy: bh as i32,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT {
                    x: bounds.x,
                    y: bounds.y,
                }),
                Some(&size),
                Some(self.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
        }
        Ok(())
    }
}

struct State {
    ids: Cell<[i32; 3]>,
    share_id: Cell<i32>,
    #[cfg(test)]
    share_hotkey_syncs: Cell<usize>,
    click: Cell<usize>,
    taskbar: Cell<u32>,
    tray_dirty: Cell<bool>,
    update_timer: Cell<bool>,
    live: RefCell<Option<screenz_stitch::Stitcher>>,
    history: RefCell<Option<crate::history::History>>,
    view: Cell<Option<View>>,
    cache: RefCell<Option<OpenCache>>,
    animations: Cell<bool>,
    origin: Instant,
    instant_open: Cell<Option<(u64, f32)>>,
    badge_area: Cell<Option<Rect>>,
    dot_open: Cell<bool>,
    painted: Cell<bool>,
    work_changed: Cell<bool>,
    tracking: Cell<bool>,
    press_capture: Cell<Option<Zone>>,
    releasing_capture: Cell<bool>,
    grip: grip::Grip,
    selecting: Rc<Cell<bool>>,
    clock: QpcClock,
    events: RefCell<VecDeque<Event>>,
}

impl State {
    fn end_session(&self, record: impl FnOnce()) {
        crate::safety::hide_process_windows();
        crate::scroll::wheel::stop();
        let history = self.history.try_borrow().ok().and_then(|h| h.clone());
        if let Some(writer) = &history
            && let Some(stitch) = self.live.try_borrow_mut().ok().and_then(|mut l| l.take())
        {
            writer.clone().enqueue_scroll(stitch.into_rows());
        }
        record();
        if let Some(writer) = history {
            writer.shutdown();
        }
    }
}

struct Drag {
    origin: Point,
    last_drawn: Option<Anchor>,
}

impl Drag {
    fn target(&self, point: Point, dpi: u32) -> bool {
        use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
        self.last_drawn.is_some()
            || unsafe {
                (self.origin.0 - point.0).abs() >= GetSystemMetricsForDpi(SM_CXDRAG, dpi)
                    || (self.origin.1 - point.1).abs() >= GetSystemMetricsForDpi(SM_CYDRAG, dpi)
            }
    }
}

fn move_record(old: &Anchor, new: &Anchor) -> String {
    format!(
        "tab move old edge={:?} position={} display={:?} new edge={:?} position={} display={:?}",
        old.edge, old.position, old.display, new.edge, new.position, new.display
    )
}

pub struct Tab {
    tray: Option<Tray>,
    pub hwnd: HWND,
    state: Box<State>,
    pub config: Config,
    pub screens: Vec<Screen>,
    drag: Option<Drag>,
    expires: Option<Instant>,
    escape_mods: Vec<HOT_KEY_MODIFIERS>,
    origin: Instant,
    motion: Motion,
    timer_active: bool,
    pressed: Option<Zone>,
    smoke: bool,
}

fn escapes(c: &Config) -> Vec<HOT_KEY_MODIFIERS> {
    let mut mods = escape_modifiers(&c.hotkey)
        .chain(escape_modifiers(&c.scroll_key))
        .collect::<Vec<_>>();
    mods.sort_by_key(|m| m.0);
    mods.dedup();
    mods
}
fn config_keys(c: &Config) -> impl Iterator<Item = Option<(HOT_KEY_MODIFIERS, u32)>> + '_ {
    c.keys()
        .into_iter()
        .map(|s| if c.hotkeys { shortcut(s) } else { None })
}
fn prepare_keys(
    current: &Config,
    old: [i32; 3],
    next: &Config,
    fresh: &mut Vec<i32>,
    restore: bool,
    mut register: impl FnMut(i32, HOT_KEY_MODIFIERS, u32) -> bool,
) -> Result<[i32; 3]> {
    let mut ids = [0; 3];
    let keys = next.keys().map(shortcut);
    for (i, &key) in keys.iter().enumerate() {
        let Some((mods, vk)) = key else { continue };
        if next.keys()[i] == current.keys()[i]
            && (!next.hotkeys || current.hotkeys)
            && !(restore && old[i] == 0 && next.hotkeys)
        {
            ids[i] = old[i];
            continue;
        }
        if keys.iter().filter(|&&other| other == key).count() > 1 {
            if restore || !current.hotkeys && next.hotkeys {
                continue;
            }
            return Err("Used by another program".into());
        }
        if let Some(j) = config_keys(current).position(|prev| prev == key)
            && old[j] != 0
        {
            ids[i] = old[j];
            continue;
        }
        let id = (32..38)
            .find(|id| !old.contains(id) && !fresh.contains(id))
            .ok_or("Hotkey slots busy")?;
        if !register(id, mods, vk) {
            if restore || !current.hotkeys && next.hotkeys {
                continue;
            }
            return Err("Used by another program".into());
        }
        fresh.push(id);
        ids[i] = id;
    }
    Ok(if next.hotkeys { ids } else { [0; 3] })
}

impl Tab {
    #[cfg(test)]
    pub(crate) fn progress_for_test(&self) -> f32 {
        self.state.view.get().map_or(0.0, |v| v.progress)
    }

    #[cfg(test)]
    pub(crate) fn prep_cloaked_rest_for_test(&mut self) -> Result<(i32, i32)> {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
        let cloak = 1i32;
        unsafe {
            DwmSetWindowAttribute(self.hwnd, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
        }
        let work = Rect::new(0, 0, 2560, 1440);
        self.screens = vec![Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi: 96,
        }];
        self.motion.animations = true;
        self.state.animations.set(true);
        self.motion.strip_mode = true;
        self.motion.intro_until = None;
        self.motion.phase = Phase::Rest;
        self.show(false)?;
        let b = self.state.view.get().unwrap().bounds();
        Ok((b.width as i32 / 2, b.height as i32 / 2))
    }

    fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }

    /// Returns a short wait only while the widget is actively sliding open or closed so the
    /// message pump's high-resolution waitable timer drives exact time-based frames. Returns
    /// `max_wait` unchanged at rest and when fully open (zero polling, zero CPU).
    pub fn motion_wait(&self, max_wait: Duration) -> Duration {
        if !self.config.widget || self.state.view.get().is_none() {
            return max_wait;
        }
        match self.motion.anim_wait_ms(self.now_ms()) {
            Some(ms) => max_wait.min(Duration::from_millis(ms)),
            None => max_wait,
        }
    }

    fn warm_cache(&self, layout: Layout, colors: Colors, badge: Option<Rect>) {
        let key = CacheKey::from(layout, colors, badge);
        let matches = self
            .state
            .cache
            .borrow()
            .as_ref()
            .is_some_and(|c| c.key == key);
        if !matches && let Ok(cache) = OpenCache::build(layout, colors, badge) {
            self.state.cache.replace(Some(cache));
        }
    }

    fn sync_timer(&mut self) {
        if !self.config.widget || self.state.view.get().is_none() {
            self.kill_timer();
            return;
        }
        let now = self.now_ms();
        let motion_ms = self.motion.next_timer_ms(now);
        let expire_ms = self.expires.map(|deadline| {
            deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(1, u32::MAX as u128) as u32
        });
        let next = match (motion_ms, expire_ms) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match next {
            Some(ms) => {
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), MOTION_TIMER, ms.max(1), None);
                }
                self.timer_active = true;
            }
            None => self.kill_timer(),
        }
    }

    fn kill_timer(&mut self) {
        if self.timer_active {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), MOTION_TIMER);
            }
            self.timer_active = false;
        }
    }

    fn track_mouse(&self, hover: bool) {
        let mut flags = TME_LEAVE;
        if hover {
            flags |= TME_HOVER;
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: flags,
            hwndTrack: self.hwnd,
            dwHoverTime: HOVER_DEFAULT,
        };
        if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
            self.state.tracking.set(true);
        }
    }

    pub fn conflicts(&self) -> [bool; 3] {
        std::array::from_fn(|i| {
            self.config.hotkeys && !self.config.keys()[i].is_empty() && self.state.ids.get()[i] == 0
        })
    }
    pub fn finish_key(&self) -> &str {
        if self.state.ids.get()[1] != 0 {
            &self.config.scroll_key
        } else {
            self.region_key()
        }
    }
    pub fn region_key(&self) -> &str {
        if self.state.ids.get()[0] != 0 {
            &self.config.hotkey
        } else {
            ""
        }
    }
    pub fn inaccessible(&self) -> bool {
        !self.config.widget && !self.config.tray
    }
    pub fn retry_keys(&self) -> Result<()> {
        let c = &self.config;
        if c.hotkeys {
            let next = prepare_keys(
                c,
                self.state.ids.get(),
                c,
                &mut Vec::new(),
                true,
                |id, mods, vk| unsafe { RegisterHotKey(Some(self.hwnd), id, mods, vk).is_ok() },
            )?;
            self.state.ids.set(next);
        }
        Ok(())
    }
    pub fn apply(&mut self, c: Config, restore: bool) -> Result<()> {
        let old = self.state.ids.get();
        let mut next = [0; 3];
        let mut fresh = Vec::new();
        let save = (|| -> Result<()> {
            if c.keys() != self.config.keys() || c.hotkeys != self.config.hotkeys || restore {
                next = prepare_keys(
                    &self.config,
                    old,
                    &c,
                    &mut fresh,
                    restore,
                    |id, mods, vk| unsafe { RegisterHotKey(Some(self.hwnd), id, mods, vk).is_ok() },
                )?;
            } else {
                next = old
            }
            c.persist(
                &crate::config::path("APPDATA", "config.txt")?,
                &self.config,
                restore,
            )?;
            Ok(())
        })();
        if let Err(e) = save {
            for id in fresh {
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), id);
                }
            }
            return Err(e);
        }
        for id in old.into_iter().chain(fresh) {
            if id != 0 && !next.contains(&id) {
                unsafe {
                    let _ = UnregisterHotKey(Some(self.hwnd), id);
                }
            }
        }
        self.state.ids.set(next);
        self.sync_share_hotkey(&c);
        self.state.click.set(c.tray_click);
        self.escape_mods = escapes(&c);
        if c.tray != self.config.tray {
            if c.tray {
                self.add_tray()
            } else {
                self.remove_tray();
                self.state.taskbar.set(0);
            }
        }
        let now = self.now_ms();
        self.motion.set_strip_mode(c.widget_strip, now);
        self.config = c;
        if let Err(e) = self.show(false) {
            crate::log::recovered(format!("widget: {e}"))
        }
        Ok(())
    }

    pub fn live(&self) -> &RefCell<Option<screenz_stitch::Stitcher>> {
        &self.state.live
    }
    pub fn interrupted(&mut self, result: crate::history::SaveState) -> Result<()> {
        self.expires = Some(Instant::now() + Duration::from_secs(4));
        self.render(Face::Interrupted(result), None)
    }

    pub fn attach_history(&self, history: crate::history::History) {
        history.shared.set_tab(self.hwnd);
        self.state.history.replace(Some(history));
    }
    pub fn new(clock: QpcClock, config: Config, smoke: bool) -> Result<Self> {
        let origin = Instant::now();
        let animations = animations_enabled();
        let state = Box::new(State {
            ids: Cell::default(),
            share_id: Cell::new(0),
            #[cfg(test)]
            share_hotkey_syncs: Cell::new(0),
            click: Cell::new(config.tray_click),
            taskbar: Default::default(),
            tray_dirty: Default::default(),
            update_timer: Default::default(),
            live: Default::default(),
            history: Default::default(),
            view: Cell::new(None),
            cache: RefCell::new(None),
            animations: Cell::new(animations),
            origin,
            instant_open: Cell::new(None),
            badge_area: Cell::new(None),
            dot_open: Cell::new(false),
            painted: Cell::new(false),
            work_changed: Cell::new(false),
            tracking: Cell::new(false),
            press_capture: Cell::new(None),
            releasing_capture: Cell::new(false),
            grip: Default::default(),
            selecting: Rc::default(),
            clock,
            events: RefCell::default(),
        });
        // GWLP_USERDATA points to stable storage through the final DestroyWindow.
        unsafe {
            let class = WNDCLASSW {
                style: CS_DBLCLKS,
                hInstance: GetModuleHandleW(None)?.into(),
                hCursor: LoadCursorW(None, IDC_HAND)?,
                lpfnWndProc: Some(window_proc),
                lpszClassName: crate::identity::EDGE,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread().into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                class.lpszClassName,
                if smoke { w!("Screenz.Smoke") } else { TITLE },
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let motion = Motion::new(config.widget_strip, animations, !smoke, 0);
            let tab = Self {
                tray: None,
                escape_mods: escapes(&config),
                hwnd,
                state,
                config,
                screens: vec![],
                drag: None,
                expires: None,
                origin,
                motion,
                timer_active: false,
                pressed: None,
                smoke,
            };
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *tab.state) as isize);
            let _ = screenz_win::exclude_window_from_capture(hwnd)?;
            if !smoke {
                let policy = crate::policy::cached();
                for (id, mods, key) in planned_hotkeys(&tab.config, &policy) {
                    let ok = RegisterHotKey(Some(hwnd), id, mods, key).is_ok();
                    if id == SHARE_HOTKEY_ID {
                        if ok {
                            tab.state.share_id.set(SHARE_HOTKEY_ID);
                        }
                        crate::log::record(format!(
                            "share_hotkey={} registered={ok}",
                            tab.config.share.capture_share_key
                        ));
                    } else if (32..35).contains(&id) {
                        let index = (id - 32) as usize;
                        if ok {
                            let mut ids = tab.state.ids.get();
                            ids[index] = id;
                            tab.state.ids.set(ids);
                        }
                        crate::log::record(format!(
                            "hotkey={} registered={ok}",
                            tab.config.keys()[index]
                        ));
                    }
                }
            }
            Ok(tab)
        }
    }
    pub(crate) fn is_smoke(&self) -> bool {
        self.smoke
    }
    #[cfg(test)]
    pub(crate) fn share_hotkey_sync_count_for_test(&self) -> usize {
        self.state.share_hotkey_syncs.get()
    }
    #[cfg(test)]
    pub(crate) fn push_event_for_test(&self, event: Event) {
        self.state.events.borrow_mut().push_back(event);
    }
    pub fn refresh_share_hotkey(&self) {
        self.sync_share_hotkey(&self.config);
    }
    fn sync_share_hotkey(&self, c: &Config) {
        #[cfg(test)]
        self.state
            .share_hotkey_syncs
            .set(self.state.share_hotkey_syncs.get() + 1);
        if self.smoke {
            return;
        }
        let old = self.state.share_id.replace(0);
        if old != 0 {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), old);
            }
        }
        if let Some((mods, vk)) = planned_share_hotkey(c, &crate::policy::cached()) {
            let ok = unsafe { RegisterHotKey(Some(self.hwnd), SHARE_HOTKEY_ID, mods, vk).is_ok() };
            if ok {
                self.state.share_id.set(SHARE_HOTKEY_ID);
            }
            crate::log::record(format!(
                "share_hotkey={} registered={ok}",
                c.share.capture_share_key
            ));
        }
    }
    pub fn register_escape(&self) -> EscapeGuard {
        self.state.selecting.set(true);
        let mut keys = 0;
        for &mods in &self.escape_mods {
            let bit = mods.0 & MOD_MASK;
            if unsafe {
                RegisterHotKey(
                    Some(self.hwnd),
                    ESC + bit as i32,
                    mods,
                    u32::from(VK_ESCAPE.0),
                )
            }
            .is_ok()
            {
                keys |= 1 << bit;
            }
        }
        EscapeGuard {
            hwnd: self.hwnd,
            selecting: self.state.selecting.clone(),
            keys,
        }
    }

    pub fn add_tray(&mut self) {
        let created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        if created == 0 {
            crate::log::record("could not register TaskbarCreated");
        }
        self.state.taskbar.set(created);
        self.tray = Some(Tray::new(self.hwnd));
    }
    pub fn remove_tray(&mut self) {
        self.tray = None;
    }

    #[cfg(test)]
    pub fn queue_command(&self, command: Command) {
        self.state.events.borrow_mut().push_back(command.event(0));
    }

    pub fn idle_event(&mut self) -> Result<Option<Event>> {
        loop {
            let event = self.poll();
            let Some(tray) = &mut self.tray else {
                if event.is_none() && self.state.update_timer.replace(false) {
                    return Ok(Some(Event::Update(WM_TIMER, 0)));
                }
                return Ok(event);
            };
            match event {
                Some(Event::TrayMenu(pos)) => tray.open(
                    pos,
                    if self.state.ids.get()[0] != 0 {
                        &self.config.hotkey
                    } else {
                        ""
                    },
                ),
                Some(
                    Event::Trigger(_)
                    | Event::Scroll(_)
                    | Event::Down(..)
                    | Event::Grip(_)
                    | Event::Resize
                    | Event::Quit
                    | Event::Menu
                    | Event::Launch(_)
                    | Event::Locate
                    | Event::Settings
                    | Event::History
                    | Event::Update(crate::update::INSTALL, _),
                ) => {
                    tray.dismiss();
                    return Ok(event);
                }
                Some(_) => return Ok(event),
                None => {
                    if self.state.update_timer.replace(false) {
                        return Ok(Some(Event::Update(WM_TIMER, 0)));
                    }
                    let choice = tray.choice();
                    tray.refresh(self.state.tray_dirty.replace(false));
                    match choice {
                        Some(tray::Action::Run(command)) => {
                            return Ok(Some(command.event(self.state.clock.now())));
                        }
                        Some(tray::Action::Startup(shown)) => self.toggle_startup(shown)?,
                        None => return Ok(None),
                    }
                }
            }
        }
    }

    pub fn work_changed(&self) -> bool {
        !self.dragging() && self.state.work_changed.replace(false)
    }
    pub fn poll(&self) -> Option<Event> {
        self.state.events.borrow_mut().pop_front()
    }
    pub fn overlaps(&self, r: Rect) -> bool {
        self.state
            .view
            .get()
            .is_some_and(|v| v.bounds().intersect(r).is_some())
    }
    pub fn restore_if_hidden(&mut self) -> Result<()> {
        if self.config.widget && self.state.view.get().is_none() {
            self.show(false)?;
        }
        Ok(())
    }
    pub fn hide(&mut self) {
        self.stop_drag();
        self.pressed = None;
        self.state.press_capture.set(None);
        unsafe {
            if GetCapture() == self.hwnd {
                self.state.releasing_capture.set(true);
                let _ = ReleaseCapture();
                self.state.releasing_capture.set(false);
            }
        }
        self.motion.pressed = false;
        self.motion.dragging = false;
        self.motion.menu = false;
        self.motion.notice = false;
        self.motion.pointer_in = false;
        self.state.tracking.set(false);
        self.state.instant_open.set(None);
        self.state.dot_open.set(false);
        self.state.view.set(None);
        self.expires = None;
        self.kill_timer();
        let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
    }
    pub fn mark_closing(&self) {
        let _ = unsafe { SetWindowTextW(self.hwnd, w!("Screenz.Closing")) };
    }
    pub fn place_on(&mut self, screens: Vec<Screen>) -> Result<()> {
        if self.screens == screens
            && (!self.config.widget
                || self.state.view.get().is_some()
                    && unsafe { IsWindowVisible(self.hwnd).as_bool() })
        {
            return Ok(());
        }
        self.screens = screens;
        for s in &self.screens {
            crate::log::record(format!(
                "display={} bounds={:?} dpi={}",
                s.name, s.bounds, s.dpi
            ));
        }
        self.show(false)?;
        if self.config.widget {
            self.verify_paint()
        } else {
            Ok(())
        }
    }

    fn verify_paint(&self) -> Result<()> {
        let view = self.state.view.get().ok_or("missing tab layout")?;
        let expected = view.bounds();
        let mut rect = RECT::default();
        let mut cloak = 0u32;
        let visible = unsafe {
            GetWindowRect(self.hwnd, &mut rect)?;
            DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloak).cast(),
                size_of::<u32>() as u32,
            )?;
            IsWindowVisible(self.hwnd).as_bool()
        };
        let painted = self.state.painted.get();
        let report = format!(
            "tab rect=({},{},{},{}) visible={visible} cloaked={cloak} painted={painted}",
            rect.left, rect.top, rect.right, rect.bottom
        );
        if !visible
            || cloak != 0
            || !painted
            || (rect.left, rect.top, rect.right, rect.bottom)
                != (expected.x, expected.y, expected.right(), expected.bottom())
        {
            return Err(report.into());
        }
        crate::log::record(report);
        Ok(())
    }

    pub fn locate(&mut self) -> Result<()> {
        self.expires = Some(Instant::now() + Duration::from_secs(2));
        self.render(Face::Locate, None)
    }
    pub fn update_icon(&mut self) -> Result<()> {
        self.state.tray_dirty.set(true);
        if self.config.widget && !self.dragging() && !self.screens.is_empty() {
            self.show(false)?
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn has_notice(&self) -> bool {
        self.expires.is_some()
    }
    pub fn update_notice(&mut self) -> Result<()> {
        if self.config.widget && !self.dragging() && !self.screens.is_empty() {
            self.expires = Some(Instant::now() + Duration::from_secs(4));
            self.render(Face::UpdateNotice, None)?;
        }
        Ok(())
    }
    pub fn share_notice(&mut self, text: &str) -> Result<()> {
        if self.config.widget && !self.dragging() && !self.screens.is_empty() {
            self.expires = Some(Instant::now() + Duration::from_secs(4));
            self.render(Face::ShareNotice, None)?;
        } else if self.config.tray {
            tray::notify(self.hwnd, text);
        }
        Ok(())
    }
    pub fn review_limits(&mut self) -> Result<()> {
        self.expires = Some(Instant::now() + Duration::from_secs(7));
        self.render(Face::ReviewLimits, None)
    }
    pub fn file_failed(&mut self) -> Result<()> {
        self.expires = Some(Instant::now() + Duration::from_secs(3));
        self.render(Face::FileFailed, None)
    }
    pub fn history_failed(&mut self) -> Result<()> {
        self.expires = Some(Instant::now() + Duration::from_secs(3));
        self.render(Face::HistoryFailed, None)
    }
    pub fn show(&mut self, success: bool) -> Result<()> {
        if !self.config.widget {
            self.hide();
            return Ok(());
        }
        self.expires = success.then(|| Instant::now() + Duration::from_millis(650));
        self.render(if success { Face::Success } else { Face::Idle }, None)
    }
    fn screen_for(&self, layout: Layout) -> Option<&Screen> {
        self.screens
            .iter()
            .find(|s| s.bounds.contains_point(layout.rect.x, layout.rect.y))
    }
    fn render(&mut self, face: Face, drag: Option<Point>) -> Result<()> {
        let now = self.now_ms();
        self.motion.dragging = drag.is_some() || self.drag.is_some();
        self.motion.menu = matches!(face, Face::Menu(_));
        self.motion.notice = face.is_notice();
        self.motion.pressed = self.pressed.is_some();
        self.motion.sync_holds(now, false);
        let progress = self.motion.progress(now);

        let (anchor, layout) = geometry::place_with_zones(
            &self.screens,
            &self.config.anchor,
            drag,
            self.config.size,
            [self.config.zones[0], self.config.zones[1]],
        )
        .ok_or("no outer edge")?;
        let screen = self.screen_for(layout).ok_or("tab outside screen")?;
        let update_ready = crate::update::status().button().is_some();
        let open_badge = (!matches!(face, Face::Menu(_)) && update_ready)
            .then(|| badge_rect(layout, screen.work));
        self.state.badge_area.set(open_badge);
        let badge = (progress > 0.0 && drag.is_none())
            .then_some(())
            .and(open_badge);
        if progress <= 0.0 {
            self.state.dot_open.set(false);
        }
        let label = if progress >= 1.0
            && matches!(
                face,
                Face::Locate
                    | Face::UpdateNotice
                    | Face::ShareNotice
                    | Face::ReviewLimits
                    | Face::FileFailed
                    | Face::HistoryFailed
                    | Face::Menu(_)
                    | Face::StartupNotice(_)
                    | Face::Interrupted(_)
            ) {
            let w = label_width(face, layout.dpi);
            let h = geometry::scaled(
                if matches!(face, Face::Menu(_)) {
                    128
                } else {
                    26
                },
                layout.dpi,
            );
            let r = layout.rect;
            let mut x = r.x + (r.width as i32 - w) / 2;
            let mut y = r.y + (r.height as i32 - h) / 2;
            match layout.edge {
                Edge::Top => y = r.bottom(),
                Edge::Bottom => y = r.y - h,
                Edge::Left => x = r.right(),
                Edge::Right => x = r.x - w,
            }
            let b = screen.work;
            Some(Rect::new(
                x.min(b.right() - w).max(b.x),
                y.min(b.bottom() - h).max(b.y),
                w as u32,
                h as u32,
            ))
        } else {
            None
        };
        let prev = self.state.view.get();
        let hover = if progress > 0.0 && matches!(face, Face::Idle | Face::Success) {
            prev.and_then(|v| v.hover)
        } else {
            None
        };
        let badge_hover = progress > 0.0 && badge.is_some() && prev.is_some_and(|v| v.badge_hover);
        let tooltip = if label.is_none()
            && progress >= 1.0
            && matches!(face, Face::Idle | Face::Success)
            && self.pressed.is_none()
            && drag.is_none()
        {
            prev.and_then(|v| v.tooltip)
        } else {
            None
        };
        self.warm_cache(layout, self.config.colors, open_badge);
        self.draw(View {
            layout,
            colors: self.config.colors,
            face,
            progress,
            update_ready,
            label,
            tooltip,
            badge,
            hover,
            pressed: self.pressed,
            badge_hover,
        })?;
        if drag.is_some()
            && let Some(active) = &mut self.drag
        {
            active.last_drawn = Some(anchor);
        }
        self.sync_timer();
        Ok(())
    }
    fn draw(&self, view: View) -> Result<()> {
        self.state.painted.set(false);
        let used_cache = {
            if let Ok(slot) = self.state.cache.try_borrow()
                && let Some(cache) = slot.as_ref()
                && cache.matches(view)
            {
                cache.present(self.hwnd, view)?;
                true
            } else {
                false
            }
        };
        if !used_cache {
            paint_layer(self.hwnd, view)?;
        }
        self.state.painted.set(true);
        self.state.view.set(Some(view));
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
        }
        Ok(())
    }
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }
    pub fn stop_drag(&mut self) {
        self.drag = None;
        self.motion.dragging = false;
        self.state.grip.end(self.hwnd);
    }
    pub fn tick(&mut self) -> Result<()> {
        let Some(view) = self.state.view.get() else {
            return Ok(());
        };
        if self
            .expires
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.expires = None;
            self.motion.notice = false;
            let now = self.now_ms();
            self.motion.sync_holds(now, true);
            self.render(Face::Idle, None)?;
            return Ok(());
        }
        if self.dragging() {
            match self.state.grip.tick(self.hwnd) {
                grip::Tick::Wait => {}
                grip::Tick::Follow(point) => self.drag_to(point)?,
                grip::Tick::Finish => {
                    self.state.grip.end(self.hwnd);
                    self.finish_drag(None)?;
                }
            }
            return Ok(());
        }
        let now = self.now_ms();
        let was_open = matches!(self.motion.phase, Phase::Open);
        if self.motion.tick(now) {
            let became_open = !was_open && matches!(self.motion.phase, Phase::Open);
            if became_open {
                // Re-check cursor position once when opening finishes.
                if let Some((cx, cy)) = cursor_position() {
                    let b = view.layout.rect;
                    let inside =
                        b.contains_point(cx, cy) && view.layout.alpha((cx - b.x, cy - b.y)) > 0;
                    if inside {
                        self.motion.pointer_in = true;
                        self.track_mouse(true);
                    } else {
                        self.motion.on_pointer_leave(now);
                    }
                }
            }
            self.render(view.face, None)?;
        } else {
            self.sync_timer();
        }
        Ok(())
    }
    pub fn busy(&self) -> bool {
        self.dragging()
    }
    fn drag_to(&mut self, point: Point) -> Result<()> {
        if let Some(drag) = &self.drag
            && let Some(view) = self.state.view.get()
            && drag.target(point, view.layout.dpi)
        {
            self.render(Face::Idle, Some(point))?;
        }
        Ok(())
    }
    fn take_drag(&mut self, release: Option<Point>) -> Result<Option<Anchor>> {
        if let Some(point) = release {
            self.drag_to(point)?;
        }
        let next = self.drag.as_mut().and_then(|d| d.last_drawn.take());
        // The procedure may already own the next press in this batch.
        self.drag = None;
        self.motion.dragging = false;
        Ok(next.filter(|a| *a != self.config.anchor))
    }
    fn finish_drag(&mut self, release: Option<Point>) -> Result<()> {
        let moved = self.take_drag(release)?;
        if let Some(next) = moved {
            let old = std::mem::replace(&mut self.config.anchor, next);
            match self.config.save() {
                Ok(()) => crate::log::record(move_record(&old, &self.config.anchor)),
                Err(error) => crate::log::recovered(format!("config: {error}")),
            }
        }
        let now = self.now_ms();
        if self.motion.sync_holds(now, false) {
            self.render(Face::Idle, None)?;
        } else {
            self.sync_timer();
        }
        Ok(())
    }
    fn toggle_startup(&mut self, shown: Startup) -> Result<()> {
        match startup::toggle(shown) {
            result @ (Startup::Disabled | Startup::Unavailable) => {
                self.expires = Some(Instant::now() + Duration::from_secs(4));
                self.render(Face::StartupNotice(result), None)?;
            }
            _ => {
                self.motion.menu = false;
                let now = self.now_ms();
                self.motion.sync_holds(now, true);
                self.show(false)?;
            }
        }
        Ok(())
    }
    pub fn handle(&mut self, event: Event) -> Result<Option<Event>> {
        if matches!(
            event,
            Event::Trigger(_) | Event::Scroll(_) | Event::History | Event::Settings
        ) && self.state.view.get().is_none()
        {
            return Ok(Some(event));
        }
        let Some(view) = self.state.view.get() else {
            return Ok(None);
        };
        let now = self.now_ms();
        match event {
            Event::AnimChanged => {
                let anim = animations_enabled();
                self.motion.animations = anim;
                self.state.animations.set(anim);
            }
            Event::Tick => {
                self.tick()?;
            }
            Event::OpenNow => {
                if !self.dragging() {
                    self.motion.open_immediately();
                    self.render(view.face, None)?;
                    self.track_mouse(true);
                }
            }
            Event::Pointer(zone, badge) => {
                let entered = !self.motion.pointer_in;
                let instant = self.state.instant_open.take();
                let motion_changed = if let Some((start_ms, from_p)) = instant {
                    self.motion.pointer_in = true;
                    self.motion.left_at = None;
                    let before = self.motion.phase;
                    if from_p >= 1.0 || !self.motion.animations {
                        self.motion.phase = Phase::Open;
                        self.motion.open_since.get_or_insert(start_ms);
                    } else {
                        self.motion.phase = Phase::Opening {
                            start: start_ms,
                            from: from_p,
                        };
                    }
                    self.motion.phase != before
                } else {
                    self.motion.on_pointer_enter(now)
                };
                let cur_p = self.motion.progress(now);
                // If window_proc already presented frame 1 synchronously, only re-render if an
                // update badge needs to be added at full open or if progress moved further.
                if motion_changed
                    && (instant.is_none()
                        || (cur_p >= 1.0 && view.update_ready && view.badge.is_none()))
                {
                    if view.hover != zone {
                        self.state.view.set(Some(View {
                            hover: zone,
                            badge_hover: badge,
                            ..view
                        }));
                    }
                    self.render(view.face, None)?;
                    self.track_mouse(true);
                    if matches!(zone, Some(Zone::Region | Zone::Scroll)) {
                        return Ok(Some(Event::Hover));
                    }
                    return Ok(None);
                }
                if !self.state.tracking.get() || entered {
                    self.track_mouse(cur_p >= 1.0 && zone.is_some());
                }
                if !self.dragging()
                    && matches!(view.face, Face::Idle | Face::Success)
                    && cur_p > 0.0
                    && (view.hover != zone || view.badge_hover != badge)
                {
                    let hover_zone_changed = view.hover != zone;
                    let tooltip = if hover_zone_changed {
                        None
                    } else {
                        view.tooltip
                    };
                    self.draw(View {
                        hover: zone,
                        badge_hover: badge,
                        tooltip,
                        ..view
                    })?;
                    if hover_zone_changed {
                        self.track_mouse(cur_p >= 1.0 && zone.and_then(tooltip_text).is_some());
                    }
                    self.sync_timer();
                    if matches!(zone, Some(Zone::Region | Zone::Scroll)) {
                        return Ok(Some(Event::Hover));
                    }
                } else {
                    self.sync_timer();
                    if instant.is_some() && matches!(zone, Some(Zone::Region | Zone::Scroll)) {
                        return Ok(Some(Event::Hover));
                    }
                }
            }
            Event::HoverTip => {
                if !self.dragging()
                    && self.pressed.is_none()
                    && matches!(view.face, Face::Idle | Face::Success)
                    && view.label.is_none()
                    && view.progress >= 1.0
                    && let Some(zone) = view.hover
                    && let Some(screen) = self.screen_for(view.layout)
                    && let Some(tip) = tooltip_rect(view.layout, screen.work, zone)
                {
                    self.draw(View {
                        tooltip: Some(tip),
                        ..view
                    })?;
                }
            }
            Event::Leave => {
                let mut clear_press = false;
                let primary_vk = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 {
                    VK_RBUTTON
                } else {
                    VK_LBUTTON
                };
                let primary_up = unsafe { GetAsyncKeyState(i32::from(primary_vk.0)) } >= 0;
                let lost_capture = unsafe { GetCapture() } != self.hwnd;
                if self.pressed.is_some() && (primary_up || lost_capture) {
                    self.pressed = None;
                    self.state.press_capture.set(None);
                    self.motion.pressed = false;
                    clear_press = true;
                }
                if matches!(view.face, Face::Menu(_)) {
                    self.motion.menu = false;
                    self.motion.on_pointer_leave(now);
                    self.render(Face::Idle, None)?;
                } else {
                    let changed = self.motion.on_pointer_leave(now);
                    if changed && self.motion.progress(now) != view.progress {
                        self.render(view.face, None)?;
                    } else if view.hover.is_some()
                        || view.badge_hover
                        || view.tooltip.is_some()
                        || clear_press
                    {
                        self.draw(View {
                            hover: None,
                            pressed: self.pressed,
                            badge_hover: false,
                            tooltip: None,
                            ..view
                        })?;
                    }
                    self.sync_timer();
                }
            }
            Event::Press(zone) => {
                self.pressed = Some(zone);
                self.motion.pressed = true;
                self.motion.open_immediately();
                self.motion.sync_holds(now, false);
                if view.progress < 1.0 {
                    self.render(view.face, None)?;
                } else {
                    self.draw(View {
                        pressed: Some(zone),
                        tooltip: None,
                        ..view
                    })?;
                    self.sync_timer();
                }
            }
            Event::Release(zone) => {
                self.state.press_capture.set(None);
                unsafe {
                    if GetCapture() == self.hwnd {
                        self.state.releasing_capture.set(true);
                        let _ = ReleaseCapture();
                        self.state.releasing_capture.set(false);
                    }
                }
                let was = self.pressed.take();
                self.motion.pressed = false;
                self.draw(View {
                    pressed: None,
                    hover: zone,
                    ..view
                })?;
                let activated = was.is_some() && was == zone;
                if activated && was == Some(Zone::Settings) {
                    self.motion.sync_holds(now, true);
                    self.show(false)?;
                    return Ok(Some(Event::Settings));
                }
                if zone.is_none() {
                    self.motion.on_pointer_leave(now);
                }
                if self.motion.sync_holds(now, false) || self.motion.progress(now) != view.progress
                {
                    self.render(view.face, None)?;
                } else {
                    self.sync_timer();
                }
            }
            Event::Menu => {
                self.stop_drag();
                self.pressed = None;
                self.motion.pressed = false;
                self.expires = None;
                self.render(Face::Menu(startup::current()), None)?;
                self.track_mouse(false);
            }
            Event::ToggleStartup(shown) if view.face == Face::Menu(shown) => {
                self.toggle_startup(shown)?;
            }
            Event::Down(Zone::Region, qpc) => return Ok(Some(Command::Region.event(qpc))),
            Event::Down(Zone::Scroll, qpc) => return Ok(Some(Command::Scroll.event(qpc))),
            Event::History => {
                self.stop_drag();
                self.motion.menu = false;
                self.show(false)?;
                return Ok(Some(Event::History));
            }
            Event::Cancel if matches!(view.face, Face::Menu(_)) => {
                self.motion.menu = false;
                self.show(false)?;
            }
            Event::Grip(p) => {
                self.pressed = None;
                self.motion.pressed = false;
                self.motion.dragging = true;
                self.expires = None;
                self.drag = Some(Drag {
                    origin: p,
                    last_drawn: None,
                });
                if view.face != Face::Idle
                    || view.hover.is_some()
                    || view.tooltip.is_some()
                    || view.progress < 1.0
                {
                    self.render(Face::Idle, None)?;
                }
            }
            Event::Drag(p) => self.drag_to(p)?,
            Event::EndDrag(p) => self.finish_drag(p)?,
            Event::Trigger(_) | Event::Scroll(_) if !self.dragging() => return Ok(Some(event)),
            _ => {}
        }
        Ok(None)
    }
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.kill_timer();
        self.remove_tray();
        self.stop_drag();
        unsafe {
            for id in self.state.ids.get() {
                if id != 0 {
                    let _ = UnregisterHotKey(Some(self.hwnd), id);
                }
            }
            let share_id = self.state.share_id.get();
            if share_id != 0 {
                let _ = UnregisterHotKey(Some(self.hwnd), share_id);
            }
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // The owner clears this pointer before destroying the window.
    if let Some(s) = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() } {
        let event = match msg {
            tray::CALLBACK if s.taskbar.get() != 0 && !s.selecting.get() => tray::callback(wp, lp)
                .map(|event| {
                    if matches!(event, Event::History) {
                        COMMANDS[s.click.get()].event(s.clock.now())
                    } else {
                        event
                    }
                }),
            SETTINGS => Some(Command::Settings.event(0)),
            APPLY => Some(Event::Apply),
            WELCOME => Some(Event::Welcome),
            SHARE_NOTICE => Some(Event::ShareNotice),
            SHARE_CONFIRM => Some(Event::ShareConfirm),
            WM_TIMER if wp.0 == crate::update::TIMER => {
                s.update_timer.set(true);
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == MOTION_TIMER => Some(Event::Tick),
            crate::update::SAVE_FAILED => Some(Event::Update(msg, wp.0)),
            crate::update::CHECK | crate::update::INSTALL
                if !s.selecting.get() && s.live.try_borrow().is_ok_and(|l| l.is_none()) =>
            {
                Some(Event::Update(msg, wp.0))
            }
            m if m >= 0xc000 && m == s.taskbar.get() => {
                s.tray_dirty.set(true);
                return LRESULT(0);
            }
            LOCATE if wp.0 == 0 => Some(Command::ShowWidget.event(0)),
            LOCATE => crate::shell::Launch::decode(wp.0).map(Event::Launch),
            WM_QUERYENDSESSION => {
                crate::update::ending(true);
                crate::restart::query(true);
                crate::log::session("WM_QUERYENDSESSION", lp.0, false);
                let shared = s
                    .history
                    .try_borrow()
                    .ok()
                    .and_then(|h| h.as_ref().map(|h| h.shared.clone()));
                if let Some(shared) = shared {
                    shared.sync_reason(false);
                }
                return LRESULT(1);
            }
            WM_ENDSESSION if wp.0 == 0 => {
                crate::update::ending(false);
                crate::restart::query(false);
                crate::log::session("WM_ENDSESSION", lp.0, false);
                Some(Event::SignOutCancelled)
            }
            WM_ENDSESSION => {
                crate::update::ending(true);
                crate::restart::shutdown();
                s.grip.end(hwnd);
                s.end_session(|| crate::log::session("WM_ENDSESSION", lp.0, true));
                Some(Event::Quit)
            }
            crate::history::DRAINED => {
                let shared = s
                    .history
                    .try_borrow()
                    .ok()
                    .and_then(|h| h.as_ref().map(|h| h.shared.clone()));
                if let Some(shared) = shared {
                    shared.sync_reason(false);
                }
                return LRESULT(0);
            }
            WM_NCHITTEST => {
                let pt = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
                let hit = s.view.get().is_some_and(|view| {
                    let b = view.bounds();
                    view.hit_test((pt.0 - b.x, pt.1 - b.y))
                });
                return LRESULT(if hit {
                    HTCLIENT as isize
                } else {
                    HTTRANSPARENT as isize
                });
            }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSELEAVE => {
                s.tracking.set(false);
                s.dot_open.set(false);
                Some(Event::Leave)
            }
            WM_MOUSEHOVER => Some(Event::HoverTip),
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => {
                let p = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
                if msg == WM_MOUSEMOVE
                    && wp.0 & 1 == 0
                    && let Some(view) = s.view.get()
                    && view.progress <= 0.0
                    && view.face == Face::Idle
                {
                    // Present frame 1 (>= half open) synchronously inside the very first mouse
                    // message on the strip using the pre-rendered open bitmap cache.
                    let on_dot = view.on_rest_dot(view.vis_local(p));
                    let open_pt = view.open_local(p);
                    let zone = if on_dot {
                        None
                    } else {
                        view.layout.zone(open_pt)
                    };
                    let open_badge = if view.update_ready {
                        s.badge_area.get()
                    } else {
                        None
                    };
                    let first_p = if s.animations.get() {
                        OPEN_START_PROGRESS
                    } else {
                        1.0
                    };
                    let next_view = View {
                        progress: first_p,
                        hover: zone,
                        badge_hover: on_dot,
                        label: None,
                        tooltip: None,
                        badge: open_badge,
                        ..view
                    };
                    let presented = s
                        .cache
                        .try_borrow()
                        .ok()
                        .and_then(|slot| {
                            slot.as_ref()
                                .filter(|c| c.matches(next_view))
                                .map(|c| c.present(hwnd, next_view).is_ok())
                        })
                        .unwrap_or_else(|| paint_layer(hwnd, next_view).is_ok());
                    if presented {
                        s.painted.set(true);
                        s.view.set(Some(next_view));
                        s.instant_open
                            .set(Some((s.origin.elapsed().as_millis() as u64, first_p)));
                        s.dot_open.set(on_dot);
                        unsafe {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                0,
                                0,
                                0,
                                0,
                                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                            );
                        }
                    }
                    Some(Event::Pointer(zone, on_dot || next_view.on_badge(p)))
                } else if msg == WM_LBUTTONUP && s.press_capture.take().is_some() {
                    unsafe {
                        if GetCapture() == hwnd {
                            s.releasing_capture.set(true);
                            let _ = ReleaseCapture();
                            s.releasing_capture.set(false);
                        }
                    }
                    Some(Event::Release(
                        s.view.get().and_then(|v| v.zone_at_bounds(p)),
                    ))
                } else {
                    let event = s.view.get().and_then(|view| {
                        if s.dot_open.get() {
                            if msg == WM_MOUSEMOVE {
                                if view.on_rest_dot_open(p) {
                                    return Some(Event::Pointer(None, true));
                                }
                                s.dot_open.set(false);
                            } else if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
                                s.dot_open.set(false);
                                if view.on_badge(p) || view.on_rest_dot_open(p) {
                                    return Some(Event::Update(crate::update::INSTALL, 0));
                                }
                            }
                        }
                        let time = if matches!(msg, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK) {
                            s.clock.now()
                        } else {
                            0
                        };
                        view.mouse(msg, wp, lp, time)
                    });
                    match event {
                        Some(Event::Press(zone)) => {
                            s.press_capture.set(Some(zone));
                            unsafe {
                                SetCapture(hwnd);
                            }
                            Some(Event::Press(zone))
                        }
                        Some(Event::Grip(_)) if s.selecting.get() => None,
                        Some(e @ (Event::Grip(_) | Event::Drag(_) | Event::EndDrag(_))) => {
                            s.grip.route(hwnd, e)
                        }
                        Some(Event::Quit) => {
                            crate::restart::shutdown();
                            crate::log::end(format_args!("menu Quit"));
                            event
                        }
                        _ => event,
                    }
                }
            }
            WM_RBUTTONUP => Some(Event::Menu),
            WM_INPUT => {
                s.grip.raw(lp);
                None
            }
            WM_CAPTURECHANGED | WM_CANCELMODE => {
                if s.releasing_capture.get() {
                    None
                } else if s.press_capture.take().is_some()
                    || s.view.get().is_some_and(|v| v.pressed.is_some())
                {
                    if msg == WM_CANCELMODE {
                        unsafe {
                            if GetCapture() == hwnd {
                                s.releasing_capture.set(true);
                                let _ = ReleaseCapture();
                                s.releasing_capture.set(false);
                            }
                        }
                    }
                    Some(Event::Release(None))
                } else {
                    s.grip.route(hwnd, Event::EndDrag(None))
                }
            }
            WM_HOTKEY if (32..=38).contains(&wp.0) => {
                let recorder = crate::settings::RECORD.load(std::sync::atomic::Ordering::Acquire);
                if recorder != 0 && unsafe { GetForegroundWindow() }.0 as isize == recorder {
                    unsafe {
                        let _ = PostMessageW(
                            Some(HWND(recorder as _)),
                            crate::settings::CAPTURE_KEY,
                            wp,
                            lp,
                        );
                    }
                    return LRESULT(0);
                }
                if wp.0 == SHARE_HOTKEY_ID as usize && s.share_id.get() == SHARE_HOTKEY_ID {
                    Some(Event::TriggerShare(s.clock.now()))
                } else {
                    s.ids
                        .get()
                        .iter()
                        .position(|&id| id == wp.0 as i32)
                        .map(|i| COMMANDS[i].event(s.clock.now()))
                }
            }
            WM_HOTKEY if (ESC as usize..=ESC as usize + MOD_MASK as usize).contains(&wp.0) => {
                Some(Event::Cancel)
            }
            WM_SETTINGCHANGE if wp.0 == SPI_SETWORKAREA.0 as usize => {
                s.tray_dirty.set(true);
                s.work_changed.set(true);
                return LRESULT(0);
            }
            WM_SETTINGCHANGE if wp.0 == SPI_SETCLIENTAREAANIMATION.0 as usize => {
                Some(Event::AnimChanged)
            }
            WM_SETTINGCHANGE => Some(Event::PolicyChanged),
            POLICY_CHANGED => Some(Event::PolicyChanged),
            WM_DPICHANGED | WM_DISPLAYCHANGE => {
                s.tray_dirty.set(true);
                Some(Event::Resize)
            }
            WM_CLOSE
                if wp.0 == 0x535A
                    && (s.selecting.get()
                        || s.history
                            .try_borrow()
                            .ok()
                            .and_then(|h| h.as_ref().map(|h| h.shared.setup_busy()))
                            .unwrap_or(false)) =>
            {
                return LRESULT(0);
            }
            WM_CLOSE => {
                crate::restart::shutdown();
                crate::log::end(format_args!("WM_CLOSE"));
                Some(Event::Quit)
            }
            _ => None,
        };
        if let Some(event) = event {
            if let Ok(mut events) = s.events.try_borrow_mut() {
                // Explorer may send both a button release and a selection for one click.
                if matches!(
                    (&event, events.back()),
                    (Event::Drag(_), Some(Event::Drag(_)))
                        | (Event::History, Some(Event::History))
                        | (Event::Tick, Some(Event::Tick))
                        | (Event::PolicyChanged, Some(Event::PolicyChanged))
                ) || msg == tray::CALLBACK
                    && matches!(
                        (&event, events.back()),
                        (Event::Trigger(_), Some(Event::Trigger(_)))
                            | (Event::Scroll(_), Some(Event::Scroll(_)))
                    )
                {
                    events.pop_back();
                }
                events.push_back(event);
            }
            return LRESULT(0);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn label_width(face: Face, dpi: u32) -> i32 {
    geometry::scaled(
        match face {
            Face::Menu(_) => 196,
            Face::StartupNotice(_) => 288,
            Face::FileFailed | Face::HistoryFailed => 192,
            Face::UpdateNotice | Face::ShareNotice | Face::ReviewLimits | Face::Interrupted(_) => {
                315
            }
            _ => 156,
        },
        dpi,
    )
}

/// Render the real widget bitmap (premultiplied BGRA) for the Settings > Widget preview.
pub fn paint_preview(
    size: TabSize,
    colors: Colors,
    zones: [bool; 2],
    dpi: u32,
    open: bool,
) -> Result<(i32, i32, Vec<u8>)> {
    let m = geometry::Metrics::new_with_zones(size, dpi, zones);
    let layout = Layout {
        rect: Rect::new(0, 0, m.length as u32, m.depth as u32),
        edge: Edge::Top,
        dpi,
        size,
        zones,
    };
    let view = View {
        layout,
        colors,
        face: Face::Idle,
        progress: if open { 1.0 } else { 0.0 },
        update_ready: false,
        hover: None,
        pressed: None,
        badge_hover: false,
        label: None,
        tooltip: None,
        badge: None,
    };
    let mut out = (0, 0, Vec::new());
    paint_bitmap(view, |_, sz, bits| {
        out = (sz.cx, sz.cy, bits.to_vec());
        Ok(())
    })?;
    Ok(out)
}

fn paint_layer(hwnd: HWND, view: View) -> Result<()> {
    let r = view.bounds();
    paint_bitmap(view, |dc, size, _| unsafe {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        UpdateLayeredWindow(
            hwnd,
            None,
            Some(&POINT { x: r.x, y: r.y }),
            Some(&size),
            Some(dc),
            Some(&POINT::default()),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )?;
        Ok(())
    })
}

fn paint_bitmap(view: View, present: impl FnOnce(HDC, SIZE, &[u8]) -> Result<()>) -> Result<()> {
    let r = view.bounds();
    let size = SIZE {
        cx: r.width as i32,
        cy: r.height as i32,
    };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.cx,
            biHeight: -size.cy,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // A top-down 32-bit DIB has no row padding. The memory DC owns no screen pixels.
    unsafe {
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            let _ = DeleteObject(bitmap.into());
            return Err("cannot create tab DC".into());
        }
        let previous = SelectObject(dc, bitmap.into());
        let result = (|| -> Result<()> {
            if previous.is_invalid() || bits.is_null() {
                return Err("cannot paint tab".into());
            }
            let len = (r.width * r.height) as usize;
            bits.cast::<u8>().write_bytes(0, len * 4);
            let pixels = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), len);
            let mut painted = false;
            for (y, row) in pixels.chunks_exact_mut(r.width as usize).enumerate() {
                for (x, pixel) in row.iter_mut().enumerate() {
                    let pt = (x as i32, y as i32);
                    let mut px = tab_pixel(view, view.vis_local(pt));
                    if px[3] == 0 {
                        px = badge_pixel(view, pt);
                    }
                    *pixel = px;
                    painted |= pixel[3] > 0;
                }
            }
            if !painted {
                return Err("empty tab bitmap".into());
            }
            if let Some(label) = view.label {
                let area = RECT {
                    left: label.x - r.x,
                    top: label.y - r.y,
                    right: label.right() - r.x,
                    bottom: label.bottom() - r.y,
                };
                use crate::history::SaveState;
                let status = crate::update::status();
                let share_msg = crate::share::notice_text();
                let text = match view.face {
                    Face::UpdateNotice => status.notice.as_str(),
                    Face::ShareNotice => share_msg.as_str(),
                    Face::Locate => "Screenz is here",
                    Face::StartupNotice(Startup::Disabled) => "Enable Screenz in Task Manager",
                    Face::StartupNotice(_) => "Cannot change Windows startup",
                    Face::Interrupted(SaveState::Saved) => {
                        "Scroll stopped. Image saved in history."
                    }
                    Face::Interrupted(SaveState::Failed) => "Scroll stopped. History save failed.",
                    Face::Interrupted(SaveState::Off) => {
                        "Scroll stopped. History is off. Image not saved."
                    }
                    Face::Interrupted(SaveState::Queued) => {
                        "Scroll stopped. Image queued for history."
                    }
                    Face::ReviewLimits => "Review limits in Settings > History",
                    Face::FileFailed => "File not saved",
                    _ => "History not saved",
                };
                let is_update = view.face == Face::UpdateNotice;
                let bg_rgb: u32 = if is_update {
                    0xffb020
                } else if view.face == Face::Locate {
                    0x5cbcde
                } else {
                    0x0f2238
                };
                let is_menu = matches!(view.face, Face::Menu(_));
                let radius = geometry::scaled(if is_menu { 12 } else { 6 }, view.layout.dpi) as f32;
                let border =
                    (!is_update && view.face != Face::Locate).then_some((0x3a5572u32, 1.0));
                let area_box = crate::library::layout::Area::new(
                    area.left,
                    area.top,
                    area.right - area.left,
                    area.bottom - area.top,
                );
                let pixels_u8 = std::slice::from_raw_parts_mut(bits.cast::<u8>(), len * 4);
                crate::shapes::fill_rounded_rect(
                    pixels_u8,
                    size.cx,
                    size.cy,
                    crate::shapes::Clip::full(size.cx, size.cy),
                    area_box,
                    bg_rgb,
                    0.0,
                );
                SetTextColor(
                    dc,
                    COLORREF(if is_update || view.face == Face::Locate {
                        0x38220f
                    } else {
                        0xfff7f2
                    }),
                );
                SetBkMode(dc, TRANSPARENT);
                let font = CreateFontW(
                    -geometry::scaled(14, view.layout.dpi),
                    0,
                    0,
                    0,
                    if is_update || view.face == Face::Locate {
                        600
                    } else {
                        500
                    },
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                if font.is_invalid() {
                    return Err("tab label font creation failed".into());
                }
                let old = SelectObject(dc, font.into());
                let draw = |text: &str, mut rect: RECT, align| {
                    DrawTextW(
                        dc,
                        &mut text.encode_utf16().collect::<Vec<_>>(),
                        &mut rect,
                        DT_SINGLELINE | align | DT_VCENTER,
                    ) != 0
                };
                let mut draw_check_row = None;
                let drawn = !old.is_invalid()
                    && if let Face::Menu(state) = view.face {
                        let d = |n| geometry::scaled(n, view.layout.dpi);
                        let row = |i| RECT {
                            left: area.left + d(32),
                            top: area.top + d(32 * i),
                            bottom: area.top + d(32 * (i + 1)),
                            right: area.right,
                        };
                        let titles = draw("History", row(0), DT_LEFT)
                            && draw("Settings", row(2), DT_LEFT)
                            && draw("Quit", row(3), DT_LEFT);
                        if matches!(state, Startup::Disabled | Startup::Unavailable) {
                            SetTextColor(dc, COLORREF(0xc8b39e));
                        }
                        let item = draw("Start with Windows", row(1), DT_LEFT);
                        if state == Startup::On {
                            draw_check_row = Some(crate::library::layout::Area::new(
                                area.left,
                                row(1).top,
                                d(32),
                                row(1).bottom - row(1).top,
                            ));
                        }
                        titles && item
                    } else {
                        draw(text, area, DT_CENTER)
                    };
                if !old.is_invalid() {
                    SelectObject(dc, old);
                }
                let _ = DeleteObject(font.into());
                if !drawn {
                    return Err("tab label paint failed".into());
                }
                GdiFlush().ok()?;
                let pixels_u8 = std::slice::from_raw_parts_mut(bits.cast::<u8>(), len * 4);
                if let Some(check_area) = draw_check_row {
                    let n = geometry::scaled(16, view.layout.dpi);
                    let mask = crate::shapes::rasterize_icon(
                        crate::shapes::Icon::Check,
                        n,
                        view.layout.dpi,
                    );
                    crate::shapes::composite_mask(
                        pixels_u8,
                        size.cx,
                        size.cy,
                        crate::shapes::Clip::full(size.cx, size.cy),
                        check_area,
                        &mask,
                        n,
                        0x78ac19,
                    );
                }
                // Apply smooth 256-level rounded alpha and optional 1 px border on the label area.
                let pixels = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), len);
                let hw = area_box.w as f32 * 0.5;
                let hh = area_box.h as f32 * 0.5;
                let b_bgr = border.map(|(c, _)| crate::shapes::rgb_to_bgr(c));
                for y in area.top..area.bottom {
                    let ly = (y - area.top) as f32 + 0.5 - hh;
                    for x in area.left..area.right {
                        let lx = (x - area.left) as f32 + 0.5 - hw;
                        let d = rounded_box(lx, ly, hw, hh, radius);
                        let a = crate::shapes::cov_u8(d);
                        let px = &mut pixels[(y * size.cx + x) as usize];
                        if a == 0 {
                            *px = [0; 4];
                            continue;
                        }
                        if let (Some(bgr), Some((_, bw))) = (b_bgr, border) {
                            let d_in = rounded_box(
                                lx,
                                ly,
                                (hw - bw).max(0.0),
                                (hh - bw).max(0.0),
                                (radius - bw).max(0.0),
                            );
                            crate::shapes::blend_u8(px, bgr, crate::shapes::cov_u8(-d_in));
                        }
                        if a < 255 {
                            let au = u32::from(a);
                            for ch in &mut px[..3] {
                                *ch = ((u32::from(*ch) * au + 127) / 255) as u8;
                            }
                        }
                        px[3] = a;
                    }
                }
            } else if let Some((tip, text)) = view.tooltip {
                let area = RECT {
                    left: tip.x - r.x,
                    top: tip.y - r.y,
                    right: tip.right() - r.x,
                    bottom: tip.bottom() - r.y,
                };
                let brush = CreateSolidBrush(COLORREF(0x38220f));
                let _ = FillRect(dc, &area, brush);
                let _ = DeleteObject(brush.into());
                SetTextColor(dc, COLORREF(0xfff7f2));
                SetBkMode(dc, TRANSPARENT);
                let font = CreateFontW(
                    -geometry::scaled(12, view.layout.dpi),
                    0,
                    0,
                    0,
                    500,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                if !font.is_invalid() {
                    let old = SelectObject(dc, font.into());
                    let mut rect = area;
                    DrawTextW(
                        dc,
                        &mut text.encode_utf16().collect::<Vec<_>>(),
                        &mut rect,
                        DT_SINGLELINE | DT_CENTER | DT_VCENTER,
                    );
                    if !old.is_invalid() {
                        SelectObject(dc, old);
                    }
                    let _ = DeleteObject(font.into());
                }
                GdiFlush().ok()?;
                let pixels = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), len);
                let rad = (geometry::scaled(6, view.layout.dpi) as f32).max(2.0);
                let w = (area.right - area.left) as f32;
                let h = (area.bottom - area.top) as f32;
                let hw = w * 0.5;
                let hh = h * 0.5;
                for y in area.top..area.bottom {
                    for x in area.left..area.right {
                        let lx = (x - area.left) as f32 + 0.5 - hw;
                        let ly = (y - area.top) as f32 + 0.5 - hh;
                        let d = rounded_box(lx, ly, hw, hh, rad);
                        let a = ((0.5 - d).clamp(0.0, 1.0) * 255.0).round() as u8;
                        let border = (0.5 - (d + 1.0).abs()).clamp(0.0, 1.0);
                        let px = &mut pixels[(y * size.cx + x) as usize];
                        if border > 0.0 && a > 0 {
                            // Subtle #314d69 border (B=0x69, G=0x4d, R=0x31).
                            let bcol = [105.0_f32, 77.0_f32, 49.0_f32];
                            for c in 0..3 {
                                px[c] = (px[c] as f32 + (bcol[c] - px[c] as f32) * border).round()
                                    as u8;
                            }
                        }
                        for ch in &mut px[..3] {
                            *ch = ((u32::from(*ch) * u32::from(a) + 127) / 255) as u8;
                        }
                        px[3] = a;
                    }
                }
            }
            present(
                dc,
                size,
                std::slice::from_raw_parts(bits.cast::<u8>(), len * 4),
            )
        })();
        if !previous.is_invalid() {
            let _ = SelectObject(dc, previous);
        }
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bitmap.into());
        result
    }
}

fn rounded_box(x: f32, y: f32, half_w: f32, half_h: f32, r: f32) -> f32 {
    crate::shapes::sd_rounded_box(x, y, half_w, half_h, r)
}

fn capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    crate::shapes::sd_capsule(px, py, ax, ay, bx, by, r)
}

fn badge_pixel(view: View, point: Point) -> [u8; 4] {
    let Some(b) = view.badge else {
        return [0; 4];
    };
    let bounds = view.bounds();
    let sx = bounds.x + point.0;
    let sy = bounds.y + point.1;
    let cx = b.x as f32 + b.width as f32 * 0.5;
    let cy = b.y as f32 + b.height as f32 * 0.5;
    let radius = b.width.min(b.height) as f32 * 0.5;
    let dx = (sx as f32 + 0.5) - cx;
    let dy = (sy as f32 + 0.5) - cy;
    let dist = dx.hypot(dy) - radius;
    let alpha = ((0.5 - dist).clamp(0., 1.) * 255.).round() as u8;
    if alpha == 0 {
        return [0; 4];
    }
    let unit = radius / 11.0;
    let rim = (0.5 - (dist + unit * 1.15)).clamp(0., 1.);
    let u = dx / unit;
    let v = dy / unit;
    let shaft = capsule(u, v, 0., -3.4, 0., 4.6, 1.15);
    let left = capsule(u, v, 0., -4.2, -3.7, -0.5, 1.15);
    let right = capsule(u, v, 0., -4.2, 3.7, -0.5, 1.15);
    let arrow = (0.5 - shaft.min(left).min(right) * unit).clamp(0., 1.);
    let mix = |a: f32, b: f32, f: f32| a + (b - a) * f;
    let channel = |i: usize| {
        let fill = mix(AMBER[i], 255., if view.badge_hover { 0.16 } else { 0. });
        let body = mix(SYMBOL_DARK[i], fill, rim);
        (mix(body, SYMBOL_DARK[i], arrow) * alpha as f32 / 255.).round() as u8
    };
    [channel(2), channel(1), channel(0), alpha]
}

fn premul_bgra(rgb: [f32; 3], alpha: u8) -> [u8; 4] {
    let a = alpha as f32 / 255.0;
    [
        (rgb[2] * a).round() as u8,
        (rgb[1] * a).round() as u8,
        (rgb[0] * a).round() as u8,
        alpha,
    ]
}

fn tint_zone(base: [u8; 3], view: View, zone: Zone) -> [f32; 3] {
    let mut rgb = [base[0] as f32, base[1] as f32, base[2] as f32];
    if view.pressed == Some(zone) {
        for c in &mut rgb {
            *c *= 0.92;
        }
    } else if view.hover == Some(zone) || view.face == Face::Locate {
        for c in &mut rgb {
            *c += (255.0 - *c) * 0.08;
        }
    }
    rgb
}

fn blend_rgb(dst: &mut [f32; 3], src: [f32; 3], cov: f32) {
    if cov <= 0.0 {
        return;
    }
    for i in 0..3 {
        dst[i] += (src[i] - dst[i]) * cov;
    }
}

fn gear_sdf_px(gx: f32, gy: f32, gear_px: f32) -> f32 {
    crate::shapes::sd_gear(gx, gy, gear_px)
}

fn tab_pixel(view: View, vis_pt: Point) -> [u8; 4] {
    let l = view.layout;
    let m = l.metrics();
    let vis = view.visible_rect();
    if !(0..vis.width as i32).contains(&vis_pt.0) || !(0..vis.height as i32).contains(&vis_pt.1) {
        return [0; 4];
    }

    if view.progress <= 0.0 {
        let (along, across) = l.along_across_in(vis, vis_pt);
        let a_strip = ((0.5 - m.strip_sdf(along, across)).clamp(0.0, 1.0) * 255.0).round() as u8;
        if a_strip > 0 {
            let reg = view.colors.region;
            return premul_bgra([reg[0] as f32, reg[1] as f32, reg[2] as f32], a_strip);
        }
        if view.update_ready {
            let a_dot =
                ((0.5 - m.rest_dot_sdf(along, across)).clamp(0.0, 1.0) * 255.0).round() as u8;
            if a_dot > 0 {
                return premul_bgra(AMBER, a_dot);
            }
        }
        return [0; 4];
    }

    let open_pt = view.vis_to_open(vis_pt);
    let alpha = l.alpha(open_pt);
    if alpha == 0 {
        return [0; 4];
    }

    let body = view.colors.body;
    let mut rgb = [body[0] as f32, body[1] as f32, body[2] as f32];
    let icon_f = m.icon as f32;
    let half = icon_f * 0.5;
    let r_box = 6.0 * icon_f / 24.0;
    let s = m.scale();
    let stroke = m.stroke as f32;

    // 1. Region icon (upright on all edges), when enabled.
    if m.zones[0] {
        let reg_box = l.box_rect(
            m.region_start(),
            m.region_end(),
            m.icon_across_start(),
            m.icon_across_end(),
        );
        let rlx = (open_pt.0 - reg_box.x) as f32 + 0.5;
        let rly = (open_pt.1 - reg_box.y) as f32 + 0.5;
        if rlx >= -1.0 && rlx <= icon_f + 1.0 && rly >= -1.0 && rly <= icon_f + 1.0 {
            let cov_box =
                (0.5 - rounded_box(rlx - half, rly - half, half, half, r_box)).clamp(0.0, 1.0);
            if cov_box > 0.0 {
                let base = if view.face == Face::Success {
                    [0x19, 0xc0, 0x57]
                } else {
                    view.colors.region
                };
                let mut fill = tint_zone(base, view, Zone::Region);
                let outer = (5.0 * s).round() as i32;
                let hw = (half - outer as f32 - stroke * 0.5).max(1.0);
                let r_sym = (2.0 * s).min(hw);
                let d_sym = rounded_box(rlx - half, rly - half, hw, hw, r_sym).abs() - stroke * 0.5;
                let cov_sym = (0.5 - d_sym).clamp(0.0, 1.0);
                blend_rgb(&mut fill, SYMBOL_DARK, cov_sym);
                blend_rgb(&mut rgb, fill, cov_box);
            }
        }
    }

    // 2. Scrolling icon (upright on all edges), when enabled.
    if m.zones[1] {
        let scr_box = l.box_rect(
            m.scroll_start(),
            m.scroll_end(),
            m.icon_across_start(),
            m.icon_across_end(),
        );
        let slx = (open_pt.0 - scr_box.x) as f32 + 0.5;
        let sly = (open_pt.1 - scr_box.y) as f32 + 0.5;
        if slx >= -1.0 && slx <= icon_f + 1.0 && sly >= -1.0 && sly <= icon_f + 1.0 {
            let cov_box =
                (0.5 - rounded_box(slx - half, sly - half, half, half, r_box)).clamp(0.0, 1.0);
            if cov_box > 0.0 {
                let mut fill = tint_zone(view.colors.scroll, view, Zone::Scroll);
                let outer_x = (5.0 * s).round() as i32;
                let outer_y = (3.0 * s).round() as i32;
                let hw = (half - outer_x as f32 - stroke * 0.5).max(1.0);
                let hh = (half - outer_y as f32 - stroke * 0.5).max(1.0);
                let r_sym = (2.0 * s).min(hw).min(hh);
                let d_page =
                    rounded_box(slx - half, sly - half, hw, hh, r_sym).abs() - stroke * 0.5;

                let u = icon_f / 24.0;
                let r_arr = m.arrow_stroke as f32 * 0.5;
                let r_head = 0.75 * u;
                let cx = half;
                let cy = half;
                let up_tail = (11.0 * u).min(cy - r_arr - 0.5 * u.max(1.0));
                let dn_tail = (13.0 * u).max(cy + r_arr + 0.5 * u.max(1.0));
                let up_tip = 6.6 * u;
                let up_wing = 8.8 * u;
                let dn_tip = 17.4 * u;
                let dn_wing = 15.2 * u;
                let wing_dx = 2.2 * u;

                let d_arrows = capsule(slx, sly, cx, up_tail, cx, up_tip, r_arr)
                    .min(capsule(slx, sly, cx - wing_dx, up_wing, cx, up_tip, r_head))
                    .min(capsule(slx, sly, cx + wing_dx, up_wing, cx, up_tip, r_head))
                    .min(capsule(slx, sly, cx, dn_tail, cx, dn_tip, r_arr))
                    .min(capsule(slx, sly, cx - wing_dx, dn_wing, cx, dn_tip, r_head))
                    .min(capsule(slx, sly, cx + wing_dx, dn_wing, cx, dn_tip, r_head));

                let cov_sym = (0.5 - d_page.min(d_arrows)).clamp(0.0, 1.0);
                let sym = view.colors.scroll_symbol;
                blend_rgb(
                    &mut fill,
                    [sym[0] as f32, sym[1] as f32, sym[2] as f32],
                    cov_sym,
                );
                blend_rgb(&mut rgb, fill, cov_box);
            }
        }
    }

    // 3. Gear (upright on all edges).
    let gear_box = l.box_rect(
        m.gear_start(),
        m.gear_end(),
        m.gear_across_start(),
        m.gear_across_end(),
    );
    let gear_f = m.gear as f32;
    let gx = (open_pt.0 - gear_box.x) as f32 + 0.5 - gear_f * 0.5;
    let gy = (open_pt.1 - gear_box.y) as f32 + 0.5 - gear_f * 0.5;
    if gx.abs() <= gear_f * 0.5 + 1.5 && gy.abs() <= gear_f * 0.5 + 1.5 {
        let cov_gear = (0.5 - gear_sdf_px(gx, gy, gear_f)).clamp(0.0, 1.0);
        if cov_gear > 0.0 {
            let gear_rgb = tint_zone(GEAR_COLOR, view, Zone::Settings);
            blend_rgb(&mut rgb, gear_rgb, cov_gear);
        }
    }

    // 4. Two grip lines with round ends, centered directly under the gear.
    let (along, across) = l.along_across(open_pt);
    let cx = m.gear_center();
    let r_grip = m.grip_w as f32 * 0.5;
    let offset = m.grip_sep as f32 * 0.5 + r_grip;
    let a0 = m.grip_across_start() as f32 + r_grip;
    let a1 = (m.grip_across_end() as f32 - r_grip).max(a0);
    if (along - cx).abs() <= offset + r_grip + 1.5
        && across >= m.grip_across_start() as f32 - 1.5
        && across <= m.grip_across_end() as f32 + 1.5
    {
        let d_grip = capsule(along, across, cx - offset, a0, cx - offset, a1, r_grip).min(capsule(
            along,
            across,
            cx + offset,
            a0,
            cx + offset,
            a1,
            r_grip,
        ));
        let cov_grip = (0.5 - d_grip).clamp(0.0, 1.0);
        blend_rgb(&mut rgb, GRIP_COLOR, cov_grip);
    }

    premul_bgra(rgb, alpha)
}

pub(crate) fn planned_share_hotkey(
    c: &Config,
    policy: &crate::policy::Policy,
) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    if !policy.disable_sharing
        && c.hotkeys
        && c.share.enabled
        && !c.share.capture_share_key.is_empty()
    {
        shortcut(&c.share.capture_share_key)
    } else {
        None
    }
}

pub(crate) fn planned_hotkeys(
    c: &Config,
    policy: &crate::policy::Policy,
) -> Vec<(i32, HOT_KEY_MODIFIERS, u32)> {
    let mut out = Vec::new();
    for (index, text) in config_keys(c).enumerate() {
        if let Some((mods, key)) = text {
            out.push((32 + index as i32, mods, key));
        }
    }
    if let Some((mods, vk)) = planned_share_hotkey(c, policy) {
        out.push((SHARE_HOTKEY_ID, mods, vk));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cloak_tab(hwnd: HWND) -> Result<()> {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
        let cloak = 1i32;
        unsafe {
            DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
        }
        Ok(())
    }

    #[test]
    fn restore_and_repair_leave_busy_keys_saved_and_allow_free_keys() -> Result<()> {
        let mut c = Config::default();
        let mut changed = c.clone();
        changed.hotkey = "Ctrl+B".into();
        let mut fresh = Vec::new();
        assert_eq!(
            prepare_keys(&changed, [32, 0, 0], &c, &mut fresh, true, |_, _, _| false)?,
            [0; 3]
        );
        assert_eq!(
            prepare_keys(&c, [0; 3], &c, &mut Vec::new(), true, |_, _, _| true)?,
            [32, 0, 0]
        );
        let mut after = c.clone();
        after.hotkeys = false;
        assert_eq!(
            prepare_keys(&c, [0; 3], &after, &mut fresh, false, |_, _, _| panic!())?,
            [0; 3]
        );
        after.hotkeys = true;
        after.scroll_key = "F9".into();
        assert_eq!(
            prepare_keys(&c, [0; 3], &after, &mut fresh, false, |_, _, vk| vk == 120)?,
            [0, 32, 0]
        );
        c.widget = false;
        c.tray = false;
        let tab = Tab::new(QpcClock::new()?, c, true)?;
        tab.state.ids.set([32, 0, 0]);
        assert!(tab.inaccessible());
        assert_eq!(tab.finish_key(), "Alt+Shift+1");
        tab.state.ids.set([0; 3]);
        assert_eq!(tab.conflicts(), [true, false, false]);
        Ok(())
    }

    #[test]
    fn hotkey_collision_keeps_old_registrations() {
        let current = Config::default();
        let mut next = current.clone();
        next.scroll_key = "Ctrl+F9".into();
        let mut fresh = Vec::new();
        let old = [32, 0, 0];
        for enabled in [true, false] {
            next.hotkeys = enabled;
            let err = prepare_keys(&current, old, &next, &mut fresh, false, |id, _, _| {
                assert_ne!(id, 32);
                false
            })
            .unwrap_err();
            assert_eq!(err.to_string(), "Used by another program");
            assert!(fresh.is_empty());
        }
        next.hotkeys = true;
        next.editor_key = next.scroll_key.clone();
        assert!(prepare_keys(&current, old, &next, &mut fresh, false, |_, _, _| panic!()).is_err());
        next.editor_key.clear();
        assert_eq!(
            prepare_keys(&current, old, &next, &mut fresh, false, |_, _, _| true).unwrap(),
            [32, 33, 0]
        );
        assert_eq!(fresh, [33]);
    }

    #[test]
    fn motion_open_close_times_holds_and_zero_timers_with_fake_clock() {
        // 1. First start stays open for 3000 ms, then closes in 100 ms (high-res anim wait).
        let mut m = Motion::new(true, true, true, 0);
        assert_eq!(m.phase, Phase::Open);
        assert_eq!(m.progress(0), 1.0);
        assert_eq!(m.next_timer_ms(0), Some(3000));
        assert_eq!(m.anim_wait_ms(0), None);
        assert!(!m.tick(2999));
        assert_eq!(m.phase, Phase::Open);
        assert!(m.tick(3000));
        assert!(matches!(m.phase, Phase::Closing { start: 3000, .. }));
        assert_eq!(m.next_timer_ms(3000), None);
        assert!(m.anim_wait_ms(3000).is_some());
        // Mid-close ease-out at 50 ms of 100 ms.
        let mid = m.progress(3050);
        assert!(mid > 0.0 && mid < 0.5, "mid={mid}");
        assert!(m.tick(3100));
        assert_eq!(m.phase, Phase::Rest);
        assert_eq!(m.progress(3100), 0.0);
        // Zero timers at rest.
        assert_eq!(m.next_timer_ms(3100), None);
        assert_eq!(m.anim_wait_ms(3100), None);

        // 2. First mouse message opens immediately (no delay), >= half open on frame 1,
        //    fully open in 50 ms, zero timers when open.
        assert!(m.on_pointer_enter(4000));
        assert!(matches!(m.phase, Phase::Opening { start: 4000, from } if from >= 0.5));
        assert!(m.progress(4000) >= 0.5);
        assert_eq!(m.next_timer_ms(4000), None);
        assert!(m.anim_wait_ms(4000).is_some());
        let mid_open = m.progress(4025);
        assert!(mid_open > m.progress(4000) && mid_open < 1.0);
        assert!(m.tick(4050));
        assert_eq!(m.phase, Phase::Open);
        assert_eq!(m.progress(4050), 1.0);
        assert_eq!(m.next_timer_ms(4050), None);
        assert_eq!(m.anim_wait_ms(4050), None);

        // 3. Brief pass over strip (<= 300 ms on open body): closes 250 ms after leave, in 100 ms.
        assert!(m.on_pointer_leave(4150)); // stayed 100 ms <= 300 ms
        assert_eq!(
            m.phase,
            Phase::CloseDelay {
                since: 4150,
                delay: 250
            }
        );
        assert_eq!(m.next_timer_ms(4150), Some(250));
        assert!(!m.tick(4399));
        assert!(m.tick(4400));
        assert!(matches!(m.phase, Phase::Closing { start: 4400, .. }));
        assert!(m.tick(4500));
        assert_eq!(m.phase, Phase::Rest);
        assert_eq!(m.next_timer_ms(4500), None);
        assert_eq!(m.anim_wait_ms(4500), None);

        // 4. Stayed on open body > 300 ms: closes 400 ms after leave; re-entering cancels close.
        assert!(m.on_pointer_enter(5000));
        assert!(m.tick(5050)); // Open since 5050
        assert!(m.on_pointer_leave(5351)); // stayed 301 ms > 300 ms
        assert_eq!(
            m.phase,
            Phase::CloseDelay {
                since: 5351,
                delay: 400
            }
        );
        assert_eq!(m.next_timer_ms(5351), Some(400));
        assert!(!m.tick(5750));
        assert!(m.on_pointer_enter(5750));
        assert_eq!(m.phase, Phase::Open);
        assert_eq!(m.next_timer_ms(5750), None);

        // Leave after > 300 ms again and let 400 ms + 100 ms finish.
        assert!(m.on_pointer_leave(6200));
        assert_eq!(
            m.phase,
            Phase::CloseDelay {
                since: 6200,
                delay: 400
            }
        );
        assert!(m.tick(6600));
        assert!(matches!(m.phase, Phase::Closing { start: 6600, .. }));
        assert!(m.tick(6700));
        assert_eq!(m.phase, Phase::Rest);
        assert_eq!(m.next_timer_ms(6700), None);

        // 5. Held open during press, drag, menu, and notice.
        for hold in 0..4 {
            let mut h = Motion::new(true, true, false, 0);
            match hold {
                0 => h.pressed = true,
                1 => h.dragging = true,
                2 => h.menu = true,
                _ => h.notice = true,
            }
            assert!(h.sync_holds(10, false));
            assert_eq!(h.phase, Phase::Open);
            assert_eq!(h.next_timer_ms(10), None);
            assert!(!h.on_pointer_leave(20));
            assert_eq!(h.phase, Phase::Open);
        }

        // 6. Animations off (SPI_GETCLIENTAREAANIMATION = false): open and close at once.
        let mut instant = Motion::new(true, false, false, 0);
        assert_eq!(instant.phase, Phase::Rest);
        assert!(instant.on_pointer_enter(100));
        assert_eq!(instant.phase, Phase::Open);
        assert_eq!(instant.progress(100), 1.0);
        assert_eq!(instant.next_timer_ms(100), None);
        assert_eq!(instant.anim_wait_ms(100), None);
        assert!(instant.on_pointer_leave(200)); // brief stay <= 300 ms -> 250 ms delay
        assert!(instant.tick(450));
        assert_eq!(instant.phase, Phase::Rest);
        assert_eq!(instant.next_timer_ms(450), None);

        // 7. Strip mode off: always open, zero timers.
        let always = Motion::new(false, true, true, 0);
        assert_eq!(always.phase, Phase::Open);
        assert_eq!(always.next_timer_ms(0), None);
        assert_eq!(always.anim_wait_ms(0), None);
    }

    #[test]
    fn pointer_passes_through_hidden_area_at_rest() {
        for dpi in [96, 120, 144, 168, 192] {
            let work = Rect::new(0, 0, 2560, 1440);
            let screens = [Screen {
                name: "main".into(),
                bounds: work,
                work,
                dpi,
            }];
            for edge in Edge::ALL {
                let (_, layout) = geometry::place(
                    &screens,
                    &Anchor {
                        edge,
                        ..Default::default()
                    },
                    None,
                    TabSize::default(),
                )
                .unwrap();
                let m = layout.metrics();
                let rest = View {
                    layout,
                    colors: Colors::default(),
                    face: Face::Idle,
                    progress: 0.0,
                    update_ready: false,
                    hover: None,
                    pressed: None,
                    badge_hover: false,
                    label: None,
                    tooltip: None,
                    badge: None,
                };
                let b = rest.bounds();
                let open = layout.rect;
                // Window rect at rest covers ONLY the strip depth, never the hidden open depth.
                if edge.vertical() {
                    assert_eq!(b.width as i32, m.strip_depth);
                    assert!(b.width < open.width);
                } else {
                    assert_eq!(b.height as i32, m.strip_depth);
                    assert!(b.height < open.height);
                }
                // Any point in the hidden area of the open widget is outside the rest bounds and not hit.
                let hidden_screen = match edge {
                    Edge::Top => (open.x + open.width as i32 / 2, open.y + m.strip_depth + 4),
                    Edge::Bottom => (
                        open.x + open.width as i32 / 2,
                        open.bottom() - m.strip_depth - 5,
                    ),
                    Edge::Left => (open.x + m.strip_depth + 4, open.y + open.height as i32 / 2),
                    Edge::Right => (
                        open.right() - m.strip_depth - 5,
                        open.y + open.height as i32 / 2,
                    ),
                };
                assert!(!b.contains_point(hidden_screen.0, hidden_screen.1));
                assert!(!rest.hit_test((hidden_screen.0 - b.x, hidden_screen.1 - b.y)));

                // Center of strip IS hit; transparent ends outside x=16..126 are NOT hit.
                let mid = (b.width as i32 / 2, b.height as i32 / 2);
                assert!(rest.hit_test(mid));
                assert!(tab_pixel(rest, mid)[3] == 255);
                let corner = (0, 0);
                assert!(!rest.hit_test(corner));
                assert_eq!(tab_pixel(rest, corner)[3], 0);
            }
        }
    }

    #[test]
    fn no_active_timer_at_rest_or_when_open_without_expiry() -> Result<()> {
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        cloak_tab(tab.hwnd)?;
        let work = Rect::new(-32000, -32000, 1600, 900);
        tab.screens = vec![Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi: 96,
        }];
        tab.show(false)?;
        assert_eq!(tab.motion.phase, Phase::Rest);
        assert!(!tab.timer_active);
        assert!(!tab.busy());

        // Switch to always-open: still zero timers.
        tab.motion.set_strip_mode(false, tab.now_ms());
        tab.show(false)?;
        assert_eq!(tab.motion.phase, Phase::Open);
        assert!(!tab.timer_active);
        assert!(!tab.busy());
        Ok(())
    }

    #[test]
    fn drag_between_two_displays_with_different_scales() -> Result<()> {
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        cloak_tab(tab.hwnd)?;
        tab.screens = vec![
            Screen {
                name: "hi".into(),
                bounds: Rect::new(0, 0, 2560, 1440),
                work: Rect::new(0, 0, 2560, 1440),
                dpi: 192,
            },
            Screen {
                name: "lo".into(),
                bounds: Rect::new(-1920, 0, 1920, 1080),
                work: Rect::new(-1920, 0, 1920, 1040),
                dpi: 96,
            },
        ];
        tab.show(false)?;
        let start = tab.state.view.get().unwrap().layout;
        assert_eq!(start.dpi, 192);
        assert_eq!((start.rect.width, start.rect.height), (284, 80));

        // Start a grip drag and drag onto the 96 DPI display's bottom edge.
        let origin = (start.rect.x + 142, start.rect.y + 60);
        tab.handle(Event::Grip(origin))?;
        assert!(tab.state.view.get().unwrap().progress == 1.0);
        tab.drag_to((-960, 1038))?;
        let moved = tab.state.view.get().unwrap().layout;
        assert_eq!(moved.dpi, 96);
        assert_eq!(moved.edge, Edge::Bottom);
        assert_eq!((moved.rect.width, moved.rect.height), (142, 40));
        assert_eq!(moved.rect.bottom(), 1040);

        let anchor = tab.take_drag(Some((-960, 1038)))?.unwrap();
        assert_eq!(anchor.display, "lo");
        assert_eq!(anchor.edge, Edge::Bottom);
        Ok(())
    }

    #[test]
    fn sign_out_hides_and_transfers_live_rows_before_flushing() {
        let tab = Tab::new(QpcClock::new().unwrap(), Config::default(), true).unwrap();
        cloak_tab(tab.hwnd).unwrap();
        tab.attach_history(Default::default());
        tab.live().replace(screenz_stitch::Stitcher::new(
            &screenz_core::Bgra8Image::new_zeroed(80, 90).unwrap(),
        ));
        assert!(tab.live().borrow().is_some());
        let window = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        cloak_tab(window).unwrap();
        unsafe {
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        }
        assert!(unsafe { IsWindowVisible(window) }.as_bool());
        let mut logged = false;
        tab.state.end_session(|| {
            assert!(!unsafe { IsWindowVisible(window) }.as_bool());
            assert!(tab.live().borrow().is_none());
            logged = true;
        });
        unsafe { DestroyWindow(window).unwrap() };
        assert!(logged);
    }

    #[test]
    #[ignore = "needs a visible window on a real display"]
    fn work_area_notification_refreshes_tab_without_changing_the_anchor() -> Result<()> {
        screenz_win::enable_per_monitor_dpi_v2()?;
        let mut app = crate::App::new(QpcClock::new()?, true)?;
        app.tab.config.anchor.edge = Edge::Bottom;
        let saved = app.tab.config.anchor.clone();
        app.refresh_tab()?;
        let actual = app.tab.screens[0].work;
        app.tab.screens[0].work.height -= 72;
        app.tab.show(false)?;
        assert_eq!(
            app.tab.state.view.get().unwrap().layout.rect.bottom(),
            actual.bottom() - 72
        );
        unsafe {
            window_proc(
                app.tab.hwnd,
                WM_SETTINGCHANGE,
                WPARAM(SPI_SETWORKAREA.0 as usize),
                LPARAM(0),
            );
        }
        app.idle_step(false)?;
        assert_eq!(
            app.tab.state.view.get().unwrap().layout.rect.bottom(),
            actual.bottom()
        );
        assert_eq!(app.tab.config.anchor, saved);
        Ok(())
    }

    fn open_view() -> View {
        View {
            layout: Layout {
                rect: Rect::new(-871, 0, 142, 40),
                edge: Edge::Top,
                dpi: 96,
                size: TabSize::default(),
                zones: [true, true],
            },
            colors: Colors::default(),
            face: Face::Idle,
            progress: 1.0,
            update_ready: false,
            label: None,
            tooltip: None,
            badge: None,
            hover: None,
            pressed: None,
            badge_hover: false,
        }
    }

    #[test]
    fn tray_deduplicates_clicks_and_defers_refresh_during_selection() -> Result<()> {
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        let created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        assert_ne!(created, 0);
        tab.state.taskbar.set(created);
        let notify = |code: u32| unsafe {
            window_proc(
                tab.hwnd,
                tray::CALLBACK,
                WPARAM(0),
                LPARAM(((1 << 16) | code) as isize),
            )
        };
        notify(WM_LBUTTONUP);
        notify(windows::Win32::UI::Shell::NIN_SELECT);
        assert!(matches!(tab.poll(), Some(Event::History)));
        assert!(tab.poll().is_none());
        tab.state.click.set(1);
        notify(WM_LBUTTONUP);
        notify(windows::Win32::UI::Shell::NIN_SELECT);
        assert!(matches!(tab.poll(), Some(Event::Scroll(_))));
        assert!(tab.poll().is_none());
        tab.escape_mods.clear();
        let guard = tab.register_escape();
        notify(WM_CONTEXTMENU);
        unsafe {
            window_proc(tab.hwnd, created, WPARAM(0), LPARAM(0));
        }
        drop(guard);
        assert!(tab.poll().is_none());
        assert!(tab.state.tray_dirty.get());
        Ok(())
    }

    #[test]
    fn grip_resets_temporary_faces() -> Result<()> {
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        cloak_tab(tab.hwnd)?;
        let bounds = Rect::new(-32000, -32000, 1200, 800);
        tab.screens = vec![Screen {
            name: "test".into(),
            bounds,
            work: bounds,
            dpi: 96,
        }];
        for face in [Face::Locate, Face::Success] {
            tab.state.view.set(Some(View {
                face,
                ..open_view()
            }));
            tab.expires = Some(Instant::now() + Duration::from_secs(2));
            tab.handle(Event::Grip((-800, 28)))?;
            let view = tab.state.view.get().unwrap();
            assert!(view.face == Face::Idle && view.label.is_none());
            assert!(tab.expires.is_none());
            tab.stop_drag();
        }
        Ok(())
    }

    #[test]
    fn selection_guard_clears_on_early_error() -> Result<()> {
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        tab.escape_mods.clear();
        let run = || -> Result<()> {
            let _guard = tab.register_escape();
            assert!(tab.state.selecting.get());
            Err("watchdog unavailable".into())
        };
        assert!(run().is_err());
        assert!(!tab.state.selecting.get());
        Ok(())
    }

    #[test]
    fn late_click_and_double_click_ignore_motion_after_release() {
        let v = open_view();
        let grip_pt = LPARAM((28 << 16) | 71);
        let gear_pt = LPARAM((15 << 16) | 71);
        let press = v.mouse(WM_LBUTTONDOWN, WPARAM(1), grip_pt, 0);
        let release = v.mouse(WM_LBUTTONUP, WPARAM(0), grip_pt, 0);
        let double = v.mouse(WM_LBUTTONDBLCLK, WPARAM(1), grip_pt, 0);
        let gear_press = v.mouse(WM_LBUTTONDOWN, WPARAM(1), gear_pt, 0);
        let later = v.mouse(WM_MOUSEMOVE, WPARAM(0), LPARAM((740 << 16) | 900), 0);
        let Some(Event::Grip(origin)) = press else {
            panic!()
        };
        let Some(Event::EndDrag(Some(end))) = release else {
            panic!()
        };
        assert_eq!(origin, (-800, 28));
        let drag = Drag {
            origin,
            last_drawn: None,
        };
        assert!(!drag.target(end, 96));
        assert!(matches!(double, Some(Event::History)));
        assert!(matches!(gear_press, Some(Event::Press(Zone::Settings))));
        assert!(matches!(later, Some(Event::Pointer(None, false))));
    }

    #[test]
    fn gear_click_opens_settings_and_hover_and_press_adjust_brightness() -> Result<()> {
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        cloak_tab(tab.hwnd)?;
        let bounds = Rect::new(-32000, -32000, 1200, 800);
        tab.screens = vec![Screen {
            name: "test".into(),
            bounds,
            work: bounds,
            dpi: 96,
        }];
        let v = open_view();
        tab.state.view.set(Some(v));
        tab.motion.open_immediately();

        // Press on Gear sets pressed state and darkens gear by 8%.
        assert!(tab.handle(Event::Press(Zone::Settings))?.is_none());
        let pressed_view = tab.state.view.get().unwrap();
        assert_eq!(pressed_view.pressed, Some(Zone::Settings));
        let base_px = tab_pixel(v, (71, 11));
        let press_px = tab_pixel(pressed_view, (71, 11));
        let hover_px = tab_pixel(
            View {
                hover: Some(Zone::Settings),
                ..v
            },
            (71, 11),
        );
        assert!(press_px[0] < base_px[0] && hover_px[0] > base_px[0]);

        // Release on Gear emits Event::Settings.
        assert!(matches!(
            tab.handle(Event::Release(Some(Zone::Settings)))?,
            Some(Event::Settings)
        ));
        Ok(())
    }

    #[test]
    fn release_uses_message_coordinates_and_loss_keeps_last_drawn() -> Result<()> {
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        cloak_tab(tab.hwnd)?;
        let bounds = Rect::new(-1600, 0, 1600, 900);
        tab.screens = vec![Screen {
            name: "test".into(),
            bounds,
            work: Rect::new(-1600, 0, 1600, 840),
            dpi: 96,
        }];
        let v = open_view();
        let Some(Event::EndDrag(point)) = v.mouse(
            WM_LBUTTONUP,
            WPARAM(0),
            LPARAM((850 << 16) | (-129i16 as u16 as isize)),
            0,
        ) else {
            panic!()
        };
        assert_eq!(point, Some((-1000, 850)));
        for lost in [false, true] {
            tab.state.view.set(Some(v));
            tab.drag = Some(Drag {
                origin: (-800, 28),
                last_drawn: None,
            });
            tab.drag_to((-2, 400))?;
            let last = tab.state.view.get().unwrap().layout;
            assert_eq!(last.edge, Edge::Right);
            let saved = tab.take_drag(if lost { None } else { point })?.unwrap();
            let drawn = tab.state.view.get().unwrap().layout;
            if lost {
                assert_eq!(drawn, last);
                assert_eq!(saved.edge, Edge::Right);
            } else {
                assert_eq!(saved.edge, Edge::Bottom);
                assert_eq!(saved.position, 3750);
                assert_eq!(drawn.rect.bottom(), 840);
            }
            assert!(!tab.dragging());
        }
        Ok(())
    }

    #[test]
    fn saved_move_log_includes_both_anchors() {
        let old = Anchor {
            display: "main".into(),
            edge: Edge::Bottom,
            position: 2360,
        };
        let new = Anchor {
            display: "left".into(),
            edge: Edge::Right,
            position: 7400,
        };
        assert_eq!(
            move_record(&old, &new),
            r#"tab move old edge=Bottom position=2360 display="main" new edge=Right position=7400 display="left""#
        );
    }

    #[test]
    #[ignore = "needs a visible window on a real display"]
    fn second_start_shows_hidden_tab_without_activation_or_capture() -> Result<()> {
        screenz_win::enable_per_monitor_dpi_v2()?;
        let mut app = crate::App::new(QpcClock::new()?, true)?;
        app.refresh_tab()?;
        let old = app.tab.state.view.get().unwrap();
        let anchor = app.tab.config.anchor.clone();
        app.tab.hide();
        let title = w!("Screenz test location request");
        let hwnd = app.tab.hwnd;
        unsafe {
            SetWindowTextW(hwnd, title)?;
            request(title, 0)?;
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, Some(hwnd), LOCATE, LOCATE, PM_REMOVE).as_bool());
            DispatchMessageW(&msg);
        }
        app.idle_step(false)?;
        app.tab.verify_paint()?;
        let highlighted = app.tab.state.view.get().unwrap();
        assert!(highlighted.face == Face::Locate && highlighted.label.is_some());
        assert_eq!(highlighted.progress, 1.0);
        assert_eq!(highlighted.layout, old.layout);
        assert_eq!(app.tab.config.anchor, anchor);
        assert_ne!(unsafe { GetForegroundWindow() }, hwnd);
        assert!(app.rearm.trigger.is_none());
        assert!(!app.engine.all_displays_ready());
        assert!(
            app.tab
                .expires
                .unwrap()
                .saturating_duration_since(Instant::now())
                <= Duration::from_secs(2)
        );
        app.tab.expires = Some(Instant::now());
        app.tab.tick()?;
        assert!(app.tab.state.view.get().unwrap().face == Face::Idle);

        // The selection and scrolling loops consume events without calling idle_step.
        unsafe {
            window_proc(hwnd, LOCATE, WPARAM(0), LPARAM(0));
        }
        let event = app.tab.poll().unwrap();
        assert!(matches!(event, Event::Locate));
        assert!(app.tab.handle(event)?.is_none());
        assert!(app.tab.state.view.get().unwrap().face == Face::Idle);
        Ok(())
    }

    #[test]
    #[ignore = "needs a visible window on a real display"]
    fn startup_paints_before_first_frame_and_keeps_shape_on_recovery() {
        screenz_win::enable_per_monitor_dpi_v2().unwrap();
        let mut app = crate::App::new(QpcClock::new().unwrap(), true).unwrap();
        assert!(!app.engine.all_displays_ready());
        assert!(!unsafe { IsWindowVisible(app.tab.hwnd).as_bool() });
        app.refresh_tab().unwrap();
        let first = app.tab.state.view.get().unwrap();
        assert!(first.face == Face::Idle);
        assert_eq!(first.layout.rect.y, app.tab.screens[0].work.y);
        assert!(first.layout.rect.height > 0);
        app.reset();
        app.tab.verify_paint().unwrap();
        assert!(app.tab.expires.is_none());
        app.tab.tick().unwrap();
        assert_eq!(first.layout, app.tab.state.view.get().unwrap().layout);
        app.tab.hide();
        assert!(!unsafe { IsWindowVisible(app.tab.hwnd).as_bool() });
        app.tab.restore_if_hidden().unwrap();
        app.tab.verify_paint().unwrap();
        assert_eq!(first.layout, app.tab.state.view.get().unwrap().layout);
        app.tab.show(true).unwrap();
        app.tab.restore_if_hidden().unwrap();
        assert!(app.tab.state.view.get().unwrap().face == Face::Success);
    }

    #[test]
    fn labels_scale_with_tab_dpi() {
        for (dpi, quit, notice) in [(96, 196, 192), (120, 245, 240), (144, 294, 288)] {
            assert_eq!(label_width(Face::Menu(Startup::Off), dpi), quit);
            assert_eq!(label_width(Face::HistoryFailed, dpi), notice);
        }
    }

    #[test]
    fn escape_covers_each_remaining_modifier() {
        let flags = escape_modifiers("Alt+Shift+1").collect::<Vec<_>>();
        assert_eq!(flags.len(), 4);
        for mods in [
            MOD_NOREPEAT,
            MOD_NOREPEAT | MOD_ALT,
            MOD_NOREPEAT | MOD_SHIFT,
            MOD_NOREPEAT | MOD_ALT | MOD_SHIFT,
        ] {
            assert!(flags.contains(&mods));
        }
    }

    #[test]
    fn straight_edges_of_icons_and_symbols_land_on_full_device_pixels() {
        let colors = Colors::default();
        let body = [colors.body[2], colors.body[1], colors.body[0], 255];
        let reg = [colors.region[2], colors.region[1], colors.region[0], 255];
        let scr = [colors.scroll[2], colors.scroll[1], colors.scroll[0], 255];
        let sym = [
            colors.scroll_symbol[2],
            colors.scroll_symbol[1],
            colors.scroll_symbol[0],
            255,
        ];
        for dpi in [96, 120, 144, 168, 192] {
            let m = geometry::Metrics::new(TabSize::default(), dpi);
            let layout = Layout {
                rect: Rect::new(0, 0, m.length as u32, m.depth as u32),
                edge: Edge::Top,
                dpi,
                size: TabSize::default(),
                zones: [true, true],
            };
            let view = View {
                layout,
                colors,
                face: Face::Idle,
                progress: 1.0,
                update_ready: false,
                hover: None,
                pressed: None,
                badge_hover: false,
                label: None,
                tooltip: None,
                badge: None,
            };
            let mid_y = m.icon_across_start() + m.icon / 2;
            // Across the horizontal midline of the Region icon, every pixel is pure body, pure region, or pure dark symbol (no sub-pixel blur).
            for x in m.body_left()..m.mid_left() {
                let px = tab_pixel(view, (x, mid_y));
                assert!(
                    px == body || px == reg || px == sym,
                    "dpi={dpi} x={x} mid_y={mid_y} px={px:?}"
                );
            }
            // Across the horizontal midline of the Scrolling icon, straight icon & page edges (outside the central arrow round cap) are pure pixels.
            let scr_cx = m.scroll_start() + m.icon / 2;
            let arrow_margin = (m.arrow_stroke + 2).max(3);
            for x in m.mid_right()..m.body_right() {
                if (x - scr_cx).abs() < arrow_margin {
                    continue;
                }
                let px = tab_pixel(view, (x, mid_y));
                assert!(
                    px == body || px == scr || px == sym,
                    "dpi={dpi} x={x} mid_y={mid_y} px={px:?}"
                );
            }
            // Vertically through the Scrolling icon (outside arrow tips), straight top/bottom icon & page edges are pure pixels.
            let scr_top = m.icon_across_start();
            let arrow_top = scr_top + (5.5 * m.scale()).floor() as i32;
            let arrow_bot = scr_top + m.icon - (5.5 * m.scale()).floor() as i32;
            for y in 0..m.depth {
                if y >= arrow_top && y <= arrow_bot {
                    continue;
                }
                let px = tab_pixel(view, (scr_cx, y));
                assert!(
                    px == body || px == scr || px == sym,
                    "dpi={dpi} scr_cx={scr_cx} y={y} px={px:?}"
                );
            }
            // Vertically through the center of the Region icon, straight top/bottom icon & square edges are pure pixels.
            let reg_cx = m.region_start() + m.icon / 2;
            for y in 0..m.depth {
                let px = tab_pixel(view, (reg_cx, y));
                assert!(
                    px == body || px == reg || px == sym,
                    "dpi={dpi} reg_cx={reg_cx} y={y} px={px:?}"
                );
            }
        }
    }

    #[test]
    fn zones_equal_painted_parts_and_only_painted_body_starts_actions() {
        for dpi in [96, 120, 144, 168, 192] {
            let screens = [Screen {
                name: "main".into(),
                bounds: Rect::new(0, 0, 2560, 1440),
                work: Rect::new(0, 0, 2560, 1440),
                dpi,
            }];
            for edge in Edge::ALL {
                let (_, layout) = geometry::place(
                    &screens,
                    &Anchor {
                        edge,
                        ..Default::default()
                    },
                    None,
                    TabSize::default(),
                )
                .unwrap();
                let view = View {
                    layout,
                    colors: Colors::default(),
                    face: Face::Idle,
                    progress: 1.0,
                    update_ready: false,
                    hover: None,
                    pressed: None,
                    badge_hover: false,
                    label: None,
                    tooltip: None,
                    badge: None,
                };
                let body = Colors::default().body;
                let body_bgra = [body[2], body[1], body[0], 255];
                let m = layout.metrics();
                let reg_box = layout.box_rect(
                    m.region_start(),
                    m.region_end(),
                    m.icon_across_start(),
                    m.icon_across_end(),
                );
                let scr_box = layout.box_rect(
                    m.scroll_start(),
                    m.scroll_end(),
                    m.icon_across_start(),
                    m.icon_across_end(),
                );
                let gear_box = layout.box_rect(
                    m.gear_start(),
                    m.gear_end(),
                    m.gear_across_start(),
                    m.gear_across_end(),
                );
                let grip_box = layout.box_rect(
                    m.gear_start(),
                    m.gear_end(),
                    m.grip_across_start(),
                    m.grip_across_end(),
                );

                // Every painted non-body pixel belongs to the exact zone of its part.
                for y in 0..layout.rect.height as i32 {
                    for x in 0..layout.rect.width as i32 {
                        let p = (x, y);
                        let px = tab_pixel(view, p);
                        assert_eq!(px[3], layout.alpha(p));
                        assert!(px[..3].iter().all(|&c| c <= px[3]));
                        if px[3] == 0 {
                            assert!(view.press(p, 123).is_none());
                            assert!(!view.hit_test(p));
                            continue;
                        }
                        if px[3] == 255 && px != body_bgra {
                            let z = view
                                .layout
                                .zone(p)
                                .expect("painted part pixel must be in a zone");
                            if reg_box.contains_point(x, y) {
                                assert_eq!(z, Zone::Region);
                            } else if scr_box.contains_point(x, y) {
                                assert_eq!(z, Zone::Scroll);
                            } else if gear_box.contains_point(x, y) {
                                assert_eq!(z, Zone::Settings);
                            } else if grip_box.contains_point(x, y) {
                                assert_eq!(z, Zone::Grip);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn update_badge_and_rest_dot_work_at_all_four_edges() -> Result<()> {
        for dpi in [96, 120, 144] {
            let work = Rect::new(0, 0, 1600, 900);
            let screens = [Screen {
                name: "main".into(),
                bounds: work,
                work,
                dpi,
            }];
            for edge in Edge::ALL {
                let (_, layout) = geometry::place(
                    &screens,
                    &Anchor {
                        edge,
                        position: 5000,
                        ..Default::default()
                    },
                    None,
                    Default::default(),
                )
                .unwrap();
                let badge = badge_rect(layout, work);
                assert_eq!(badge.intersect(work), Some(badge));
                assert!(badge.intersect(layout.rect).is_none());
                let plain = View {
                    layout,
                    colors: Colors::default(),
                    face: Face::Idle,
                    progress: 1.0,
                    update_ready: false,
                    hover: None,
                    pressed: None,
                    badge_hover: false,
                    label: None,
                    tooltip: None,
                    badge: None,
                };
                let with_badge = View {
                    update_ready: true,
                    badge: Some(badge),
                    ..plain
                };
                let bounds = with_badge.bounds();
                let ox = layout.rect.x - bounds.x;
                let oy = layout.rect.y - bounds.y;
                for y in 0..layout.rect.height as i32 {
                    for x in 0..layout.rect.width as i32 {
                        let p = (x, y);
                        assert_eq!(
                            with_badge.zone_at_bounds((x + ox, y + oy)),
                            plain.layout.zone(p)
                        );
                        assert!(!with_badge.on_badge((x + ox, y + oy)));
                    }
                }
                let center = (
                    badge.x - bounds.x + badge.width as i32 / 2,
                    badge.y - bounds.y + badge.height as i32 / 2,
                );
                assert!(with_badge.on_badge(center));
                assert!(matches!(
                    with_badge.press(center, 1),
                    Some(Event::Update(crate::update::INSTALL, 0))
                ));
                paint_bitmap(with_badge, |_, size, bits| {
                    let idx = ((center.1 * size.cx + center.0) * 4) as usize;
                    assert_eq!(bits[idx + 3], 255);
                    Ok(())
                })?;

                // At rest with update ready: amber dot is painted and clickable.
                let rest_update = View {
                    progress: 0.0,
                    update_ready: true,
                    badge: None,
                    ..plain
                };
                let m = layout.metrics();
                let (da, dc, _) = m.rest_dot();
                let vis = rest_update.visible_rect();
                let dot_pt = match edge {
                    Edge::Top => (da.floor() as i32, dc.floor() as i32),
                    Edge::Bottom => (da.floor() as i32, vis.height as i32 - 1 - dc.floor() as i32),
                    Edge::Left => (dc.floor() as i32, da.floor() as i32),
                    Edge::Right => (vis.width as i32 - 1 - dc.floor() as i32, da.floor() as i32),
                };
                assert!(rest_update.on_rest_dot(dot_pt));
                assert!(rest_update.hit_test(dot_pt));
                assert!(matches!(
                    rest_update.press(dot_pt, 1),
                    Some(Event::Update(crate::update::INSTALL, 0))
                ));
                let dot_px = tab_pixel(rest_update, dot_pt);
                assert_eq!(dot_px[3], 255);
                assert_eq!((dot_px[2], dot_px[1], dot_px[0]), (0xff, 0xb0, 0x20));
            }
        }
        Ok(())
    }

    fn blit_premul(
        out: &mut screenz_core::Bgra8Image,
        dst_pos: Point,
        src_size: Point,
        bits: &[u8],
        zoom: i32,
    ) {
        let out_w = out.width() as i32;
        let out_h = out.height() as i32;
        let (dst_x, dst_y) = dst_pos;
        let (src_w, src_h) = src_size;
        for y in 0..src_h {
            for x in 0..src_w {
                let idx = ((y * src_w + x) * 4) as usize;
                let src = [bits[idx], bits[idx + 1], bits[idx + 2], bits[idx + 3]];
                if src[3] == 0 {
                    continue;
                }
                let inv = 255 - src[3] as u32;
                for dy in 0..zoom {
                    for dx in 0..zoom {
                        let px = dst_x + x * zoom + dx;
                        let py = dst_y + y * zoom + dy;
                        if px < 0 || py < 0 || px >= out_w || py >= out_h {
                            continue;
                        }
                        let pos = ((py * out_w + px) * 4) as usize;
                        let dst = &mut out.pixels_mut()[pos..pos + 4];
                        for c in 0..3 {
                            dst[c] =
                                src[c].saturating_add(((dst[c] as u32 * inv + 127) / 255) as u8);
                        }
                        dst[3] = 255;
                    }
                }
            }
        }
    }

    fn render_on_bg(view: View, pad: i32, bg: [u8; 3]) -> Result<screenz_core::Bgra8Image> {
        let mut out_img = None;
        paint_bitmap(view, |_, sz, bits| {
            let w = (sz.cx + pad * 2) as u32;
            let h = (sz.cy + pad) as u32;
            let mut img = screenz_core::Bgra8Image::new_zeroed(w, h)?;
            for px in img.pixels_mut().as_chunks_mut::<4>().0 {
                *px = [bg[2], bg[1], bg[0], 255];
            }
            blit_premul(&mut img, (pad, 0), (sz.cx, sz.cy), bits, 1);
            out_img = Some(img);
            Ok(())
        })?;
        Ok(out_img.unwrap())
    }

    #[test]
    #[ignore = "render widget sample images into docs/screens"]
    fn render_widget_samples() -> Result<()> {
        use crate::history::codec::{Codec, Format};
        use crate::library::{layout::Area, paint::Surface};
        let codec = Codec::new()?;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
        let work = Rect::new(0, 0, 2560, 1440);

        // 1. widget-open and widget-rest at 100, 125, 150, 200 % for top edge.
        let mut zoom_samples = Vec::new();
        for (dpi, pct) in [(96, 100), (120, 125), (144, 150), (168, 175), (192, 200)] {
            let screens = [Screen {
                name: "main".into(),
                bounds: work,
                work,
                dpi,
            }];
            let (_, layout) =
                geometry::place(&screens, &Anchor::default(), None, TabSize::default()).unwrap();
            let open_view = View {
                layout,
                colors: Colors::default(),
                face: Face::Idle,
                progress: 1.0,
                update_ready: false,
                hover: None,
                pressed: None,
                badge_hover: false,
                label: None,
                tooltip: None,
                badge: None,
            };
            let rest_view = View {
                progress: 0.0,
                ..open_view
            };
            if pct != 175 {
                let open_img = render_on_bg(open_view, 24, [0xeb, 0xf0, 0xf6])?;
                std::fs::write(
                    dir.join(format!("widget-open-{pct}.png")),
                    codec.encode(&open_img, Format::Png, false)?,
                )?;
                let rest_img = render_on_bg(rest_view, 24, [0xeb, 0xf0, 0xf6])?;
                std::fs::write(
                    dir.join(format!("widget-rest-{pct}.png")),
                    codec.encode(&rest_img, Format::Png, false)?,
                )?;
            }
            let mut open_bits = (0, 0, Vec::new());
            paint_bitmap(open_view, |_, sz, bits| {
                open_bits = (sz.cx, sz.cy, bits.to_vec());
                Ok(())
            })?;
            let mut rest_bits = (0, 0, Vec::new());
            paint_bitmap(rest_view, |_, sz, bits| {
                rest_bits = (sz.cx, sz.cy, bits.to_vec());
                Ok(())
            })?;
            zoom_samples.push((pct, open_bits, rest_bits));
        }

        // 2. Sheet showing each scale enlarged 4x without smoothing (nearest-neighbor).
        let sheet_w = 1280;
        let row_h = [260, 304, 354, 398, 444];
        let sheet_h: i32 = row_h.iter().sum::<i32>() + 40;
        let mut zsurf = Surface::new(sheet_w, sheet_h)?;
        zsurf.fill(Area::new(0, 0, sheet_w, sheet_h), 0xe9eef4, 0);
        let mut y_cur = 20;
        for ((pct, (ow, oh, _), (rw, rh, _)), &rh_box) in zoom_samples.iter().zip(&row_h) {
            let card = Area::new(20, y_cur, sheet_w - 40, rh_box - 16);
            zsurf.fill(card, 0xffffff, 8);
            zsurf.text(
                Area::new(card.x + 14, card.y + 8, 760, 24),
                &format!("{pct}%  (open {ow}×{oh}, rest {rw}×{rh}) — 4× nearest-neighbor"),
                14,
                0x25384d,
                600,
                DT_LEFT,
            );
            y_cur += rh_box;
        }
        let mut zout = zsurf.snapshot()?;
        let mut y_cur = 20;
        for ((_, (ow, oh, obits), (rw, rh, rbits)), &rh_box) in zoom_samples.iter().zip(&row_h) {
            let card_y = y_cur + 38;
            let card_x = 36;
            blit_premul(&mut zout, (card_x, card_y), (*ow, *oh), obits, 4);
            let rest_y = card_y + oh * 4 + 16;
            blit_premul(&mut zout, (card_x, rest_y), (*rw, *rh), rbits, 4);
            y_cur += rh_box;
        }
        std::fs::write(
            dir.join("widget-scales-4x.png"),
            codec.encode(&zout, Format::Png, false)?,
        )?;

        // 3. One image with all four edges, both states (open and rest), with and without update mark.
        let screens = [Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi: 144,
        }];
        let ew = 1280;
        let eh = 880;
        let mut esurf = Surface::new(ew, eh)?;
        esurf.fill(Area::new(0, 0, ew, eh), 0xe9eef4, 0);
        let cards = [
            (Edge::Top, "Top edge (150%)", Area::new(24, 24, 604, 404)),
            (
                Edge::Bottom,
                "Bottom edge (150%)",
                Area::new(652, 24, 604, 404),
            ),
            (Edge::Left, "Left edge (150%)", Area::new(24, 452, 604, 404)),
            (
                Edge::Right,
                "Right edge (150%)",
                Area::new(652, 452, 604, 404),
            ),
        ];
        for (edge, title, area) in cards {
            esurf.fill(area, 0xffffff, 10);
            esurf.text(
                Area::new(area.x + 14, area.y + 10, 260, 24),
                title,
                15,
                0x25384d,
                600,
                DT_LEFT,
            );
            let captions = ["Open", "Open + update", "At rest", "At rest + update"];
            match edge {
                Edge::Top => {
                    for (i, cap) in captions.iter().enumerate() {
                        let col = (i % 2) as i32;
                        let row = (i / 2) as i32;
                        let x = area.x + 28 + col * 290;
                        let y = area.y + 58 + row * 140;
                        esurf.fill(Area::new(x, y - 1, 250, 1), 0xc8d3df, 0);
                        esurf.text(
                            Area::new(x, y - 20, 200, 18),
                            cap,
                            12,
                            0x5c728a,
                            500,
                            DT_LEFT,
                        );
                    }
                }
                Edge::Bottom => {
                    for (i, cap) in captions.iter().enumerate() {
                        let col = (i % 2) as i32;
                        let row = (i / 2) as i32;
                        let x = area.x + 28 + col * 290;
                        let edge_y = area.bottom() - 36 - row * 140;
                        esurf.fill(Area::new(x, edge_y, 250, 1), 0xc8d3df, 0);
                        esurf.text(
                            Area::new(x, edge_y + 4, 200, 18),
                            cap,
                            12,
                            0x5c728a,
                            500,
                            DT_LEFT,
                        );
                    }
                }
                Edge::Left => {
                    for (i, cap) in captions.iter().enumerate() {
                        let x = area.x + 34 + i as i32 * 138;
                        let y = area.y + 72;
                        esurf.fill(Area::new(x - 1, y, 1, 252), 0xc8d3df, 0);
                        esurf.text(
                            Area::new(x, y - 22, 124, 18),
                            cap,
                            12,
                            0x5c728a,
                            500,
                            DT_LEFT,
                        );
                    }
                }
                Edge::Right => {
                    for (i, cap) in captions.iter().enumerate() {
                        let edge_x = area.right() - 34 - i as i32 * 138;
                        let y = area.y + 72;
                        esurf.fill(Area::new(edge_x, y, 1, 252), 0xc8d3df, 0);
                        esurf.text(
                            Area::new(edge_x - 118, y - 22, 118, 18),
                            cap,
                            12,
                            0x5c728a,
                            500,
                            DT_RIGHT,
                        );
                    }
                }
            }
        }
        let mut eout = esurf.snapshot()?;
        for (edge, _, area) in cards {
            let (_, layout) = geometry::place(
                &screens,
                &Anchor {
                    edge,
                    position: 5000,
                    ..Default::default()
                },
                None,
                TabSize::default(),
            )
            .unwrap();
            let base = View {
                layout,
                colors: Colors::default(),
                face: Face::Idle,
                progress: 1.0,
                update_ready: false,
                hover: None,
                pressed: None,
                badge_hover: false,
                label: None,
                tooltip: None,
                badge: None,
            };
            let variants = [
                base,
                View {
                    update_ready: true,
                    badge: Some(badge_rect(layout, work)),
                    ..base
                },
                View {
                    progress: 0.0,
                    ..base
                },
                View {
                    progress: 0.0,
                    update_ready: true,
                    ..base
                },
            ];
            for (i, v) in variants.into_iter().enumerate() {
                paint_bitmap(v, |_, sz, bits| {
                    let (dx, dy) = match edge {
                        Edge::Top => {
                            let col = (i % 2) as i32;
                            let row = (i / 2) as i32;
                            (area.x + 28 + col * 290, area.y + 58 + row * 140)
                        }
                        Edge::Bottom => {
                            let col = (i % 2) as i32;
                            let row = (i / 2) as i32;
                            (
                                area.x + 28 + col * 290,
                                area.bottom() - 36 - row * 140 - sz.cy,
                            )
                        }
                        Edge::Left => (area.x + 34 + i as i32 * 138, area.y + 72),
                        Edge::Right => (area.right() - 34 - i as i32 * 138 - sz.cx, area.y + 72),
                    };
                    blit_premul(&mut eout, (dx, dy), (sz.cx, sz.cy), bits, 1);
                    Ok(())
                })?;
            }
        }
        std::fs::write(
            dir.join("widget-edges.png"),
            codec.encode(&eout, Format::Png, false)?,
        )?;
        Ok(())
    }

    #[test]
    #[ignore = "render startup-menu-100 and startup-menu-150 with real widget+menu paint code"]
    fn render_startup_menus() -> Result<()> {
        use crate::history::codec::{Codec, Format};
        let codec = Codec::new()?;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
        let work = Rect::new(0, 0, 2560, 1440);
        for (dpi, pct) in [(96u32, 100), (144u32, 150)] {
            let screens = [Screen {
                name: "main".into(),
                bounds: work,
                work,
                dpi,
            }];
            let (_, layout) =
                geometry::place(&screens, &Anchor::default(), None, TabSize::default()).unwrap();
            let states = [Startup::Off, Startup::On, Startup::Disabled];
            let mut panels = Vec::new();
            for st in states {
                let face = Face::Menu(st);
                let w = label_width(face, dpi);
                let h = geometry::scaled(128, dpi);
                let r = layout.rect;
                let lx = r.x + (r.width as i32 - w) / 2;
                let ly = r.bottom() + geometry::scaled(4, dpi);
                let view = View {
                    layout,
                    colors: Colors::default(),
                    face,
                    progress: 1.0,
                    update_ready: false,
                    hover: None,
                    pressed: None,
                    badge_hover: false,
                    label: Some(Rect::new(lx, ly, w as u32, h as u32)),
                    tooltip: None,
                    badge: None,
                };
                let mut captured = (0, 0, Vec::new());
                paint_bitmap(view, |_, sz, bits| {
                    captured = (sz.cx, sz.cy, bits.to_vec());
                    Ok(())
                })?;
                panels.push(captured);
            }
            let gap = geometry::scaled(12, dpi);
            let pad = geometry::scaled(12, dpi);
            let pw = panels[0].0;
            let ph = panels[0].1;
            let out_w = pad * 2 + pw * 3 + gap * 2;
            let out_h = ph + pad;
            let mut img = screenz_core::Bgra8Image::new_zeroed(out_w as u32, out_h as u32)?;
            for px in img.pixels_mut().as_chunks_mut::<4>().0 {
                *px = [0xf6, 0xf0, 0xeb, 255];
            }
            for (i, (cw, ch, bits)) in panels.iter().enumerate() {
                let dx = pad + i as i32 * (pw + gap);
                blit_premul(&mut img, (dx, 0), (*cw, *ch), bits, 1);
            }
            std::fs::write(
                dir.join(format!("startup-menu-{pct}.png")),
                codec.encode(&img, Format::Png, false)?,
            )?;
        }
        Ok(())
    }

    #[test]
    fn gear_press_leave_and_release_outside_cancels_and_closes_widget() -> Result<()> {
        let config = Config {
            widget_strip: true,
            ..Config::default()
        };
        let mut tab = Tab::new(QpcClock::new()?, config, true)?;
        cloak_tab(tab.hwnd)?;
        let work = Rect::new(0, 0, 1920, 1080);
        tab.screens = vec![Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi: 96,
        }];
        // Put widget cleanly in Open state (strip mode enabled, no startup hold).
        tab.motion.phase = Phase::Open;
        tab.motion.pointer_in = true;
        tab.motion.intro_until = None;
        tab.render(Face::Idle, None)?;
        let view = tab.state.view.get().unwrap();
        let m = view.layout.metrics();
        let gx = (m.gear_start() + m.gear_end()) / 2;
        let gy = (m.gear_across_start() + m.gear_across_end()) / 2;
        let lp_gear = LPARAM(((gy as u16 as isize) << 16) | (gx as u16 as isize));
        let lp_outside = LPARAM(((-40i16 as u16 as isize) << 16) | (-40i16 as u16 as isize));

        // 1. Press on gear via window_proc sets press_capture and queues Event::Press(Settings).
        unsafe {
            window_proc(tab.hwnd, WM_LBUTTONDOWN, WPARAM(1), lp_gear);
        }
        assert_eq!(tab.state.press_capture.get(), Some(Zone::Settings));
        let ev = tab.poll().unwrap();
        assert!(matches!(ev, Event::Press(Zone::Settings)));
        assert!(tab.handle(ev)?.is_none());
        assert_eq!(tab.pressed, Some(Zone::Settings));
        assert!(tab.motion.pressed);

        // 2. Release outside the widget cancels press, does not open Settings, and starts closing.
        unsafe {
            window_proc(tab.hwnd, WM_LBUTTONUP, WPARAM(0), lp_outside);
        }
        assert_eq!(tab.state.press_capture.get(), None);
        let rel = tab.poll().unwrap();
        assert!(matches!(rel, Event::Release(None)));
        assert!(tab.handle(rel)?.is_none());
        assert_eq!(tab.pressed, None);
        assert!(!tab.motion.pressed);
        assert!(!tab.motion.pointer_in);
        assert!(matches!(tab.motion.phase, Phase::CloseDelay { .. }));

        // 3. WM_CANCELMODE during a gear press also cancels cleanly.
        unsafe {
            window_proc(tab.hwnd, WM_LBUTTONDOWN, WPARAM(1), lp_gear);
        }
        let ev2 = tab.poll().unwrap();
        assert!(tab.handle(ev2)?.is_none());
        unsafe {
            window_proc(tab.hwnd, WM_CANCELMODE, WPARAM(0), LPARAM(0));
        }
        let rel2 = tab.poll().unwrap();
        assert!(matches!(rel2, Event::Release(None)));
        assert!(tab.handle(rel2)?.is_none());
        assert_eq!(tab.pressed, None);
        assert!(!tab.motion.pressed);

        // 4. Region and Scroll presses fire immediately (Event::Down) and never stick `pressed`.
        let rx = (m.region_start() + m.region_end()) / 2;
        let ry = (m.icon_across_start() + m.icon_across_end()) / 2;
        let lp_reg = LPARAM(((ry as u16 as isize) << 16) | (rx as u16 as isize));
        let sx = (m.scroll_start() + m.scroll_end()) / 2;
        let lp_scr = LPARAM(((ry as u16 as isize) << 16) | (sx as u16 as isize));
        unsafe {
            window_proc(tab.hwnd, WM_LBUTTONDOWN, WPARAM(1), lp_reg);
            window_proc(tab.hwnd, WM_LBUTTONDOWN, WPARAM(1), lp_scr);
        }
        assert!(matches!(tab.poll(), Some(Event::Down(Zone::Region, _))));
        assert!(matches!(tab.poll(), Some(Event::Down(Zone::Scroll, _))));
        assert_eq!(tab.pressed, None);
        assert_eq!(tab.state.press_capture.get(), None);
        Ok(())
    }

    #[test]
    fn instant_open_without_animations_triggers_became_open_transition() {
        let mut motion = Motion::new(true, false, false, 0);
        motion.phase = Phase::Rest;
        let was_open = matches!(motion.phase, Phase::Open);
        assert!(!was_open);
        assert!(motion.on_pointer_enter(100));
        let became_open = !was_open && matches!(motion.phase, Phase::Open);
        assert!(became_open);
        assert_eq!(motion.progress(100), 1.0);
    }

    #[test]
    fn instant_hover_frame_one_active_zones_and_strip_press_never_lost() -> Result<()> {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        let cloak = 1i32;
        unsafe {
            DwmSetWindowAttribute(tab.hwnd, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
        }
        let work = Rect::new(0, 0, 2560, 1440);
        tab.screens = vec![Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi: 144,
        }];
        tab.motion.animations = true;
        tab.state.animations.set(true);
        tab.motion.strip_mode = true;
        tab.motion.intro_until = None;
        tab.motion.phase = Phase::Rest;
        tab.show(false)?;

        // Open cache is already pre-warmed at rest and zero timers are active.
        assert!(tab.state.cache.borrow().is_some());
        assert!(!tab.timer_active);
        assert_eq!(
            tab.motion_wait(Duration::from_secs(1)),
            Duration::from_secs(1)
        );

        let rest_view = tab.state.view.get().unwrap();
        let m = rest_view.layout.metrics();
        let rx = (m.region_start() + m.region_end()) / 2;
        let lp_reg_strip = LPARAM(((2u16 as isize) << 16) | (rx as u16 as isize));

        // 1. A press on the closed strip (progress == 0) opens the widget only and does NOT
        //    trigger a capture action the user has not seen yet.
        unsafe {
            window_proc(tab.hwnd, WM_LBUTTONDOWN, WPARAM(1), lp_reg_strip);
        }
        assert!(matches!(tab.poll(), Some(Event::OpenNow)));

        // 2. First WM_MOUSEMOVE on the strip presents frame 1 (>= half open) synchronously inside
        //    the same message, with the icon under the pointer already highlighted.
        unsafe {
            window_proc(tab.hwnd, WM_MOUSEMOVE, WPARAM(0), lp_reg_strip);
        }
        let frame1 = tab.state.view.get().unwrap();
        assert!(frame1.progress >= 0.5 && frame1.progress < 1.0);
        assert_eq!(frame1.hover, Some(Zone::Region));
        assert!(tab.state.painted.get());

        // 3. Tab::hide() clears state.instant_open.
        assert!(tab.state.instant_open.get().is_some());
        tab.hide();
        assert!(tab.state.instant_open.get().is_none());
        assert!(!tab.state.dot_open.get());

        // Re-show at rest, open via WM_MOUSEMOVE, and verify click AFTER frame 1 runs the action.
        tab.motion.phase = Phase::Rest;
        tab.show(false)?;
        unsafe {
            window_proc(tab.hwnd, WM_MOUSEMOVE, WPARAM(0), lp_reg_strip);
        }
        let sx = (m.scroll_start() + m.scroll_end()) / 2;
        let lp_scr = LPARAM(((10u16 as isize) << 16) | (sx as u16 as isize));
        while let Some(ev) = tab.poll() {
            let _ = tab.handle(ev)?;
        }
        assert!(tab.motion_wait(Duration::from_secs(1)) <= Duration::from_millis(ANIM_STEP_MS));
        unsafe {
            window_proc(tab.hwnd, WM_LBUTTONDOWN, WPARAM(1), lp_scr);
        }
        assert!(matches!(tab.poll(), Some(Event::Down(Zone::Scroll, _))));
        Ok(())
    }

    #[test]
    fn rest_amber_dot_hover_shows_badge_frame_one_and_click_never_scrolls() -> Result<()> {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};
        let _status = crate::update::set_status_for_test(crate::update::Status {
            version: "0.11.2".into(),
            ..Default::default()
        });
        let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
        let cloak = 1i32;
        unsafe {
            DwmSetWindowAttribute(tab.hwnd, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
        }
        let work = Rect::new(0, 0, 2560, 1440);
        tab.screens = vec![Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi: 144,
        }];
        tab.motion.animations = true;
        tab.state.animations.set(true);
        tab.motion.strip_mode = true;
        tab.motion.intro_until = None;
        tab.motion.phase = Phase::Rest;
        tab.show(false)?;

        let rest_view = tab.state.view.get().unwrap();
        assert!(rest_view.update_ready);
        let (dx, dy, _) = rest_view.layout.metrics().rest_dot();
        let dot_pt = (dx.floor() as i32, dy.floor() as i32);
        assert!(rest_view.on_rest_dot(dot_pt));
        let lp_dot = LPARAM(((dot_pt.1 as u16 as isize) << 16) | (dot_pt.0 as u16 as isize));

        // Hovering the amber dot opens frame 1 with the amber badge visible and no Scroll hover.
        unsafe {
            window_proc(tab.hwnd, WM_MOUSEMOVE, WPARAM(0), lp_dot);
        }
        let frame1 = tab.state.view.get().unwrap();
        assert!(frame1.progress >= 0.5 && frame1.progress < 1.0);
        assert!(frame1.badge.is_some());
        assert_eq!(frame1.hover, None);
        assert!(frame1.badge_hover);
        assert!(tab.state.dot_open.get());
        let first_ev = tab.poll();
        assert!(matches!(first_ev, Some(Event::Pointer(None, true))));

        // Clicking in that moment must trigger update install, NEVER scrolling capture.
        unsafe {
            window_proc(tab.hwnd, WM_LBUTTONDOWN, WPARAM(1), lp_dot);
        }
        let click_ev = tab.poll();
        assert!(
            matches!(click_ev, Some(Event::Update(crate::update::INSTALL, 0))),
            "expected Update install, not Scroll"
        );
        Ok(())
    }

    #[test]
    #[ignore = "measures exact process-wide GDI and USER handle counts across 200 cycles"]
    fn two_hundred_cycles_open_close_pick_cancel_no_gdi_or_user_leak() -> Result<()> {
        use crate::{
            clipboard::FakeClipboard,
            library::{
                layout::Area,
                paint::Surface,
                picker::{
                    ColorPanel, FrozenDesktop, FrozenDisplay, KeyWindow, MagnifierWindow, PickKey,
                    PickerSession,
                },
            },
        };
        use windows::Win32::System::Threading::{
            GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
        };

        let counts = || unsafe {
            let p = GetCurrentProcess();
            (
                GetGuiResources(p, GR_GDIOBJECTS),
                GetGuiResources(p, GR_USEROBJECTS),
            )
        };

        let mut img = screenz_core::Bgra8Image::new_zeroed(64, 64)?;
        for px in img.pixels_mut().as_chunks_mut::<4>().0 {
            *px = [0xe4, 0x6f, 0x2f, 255];
        }
        let desktop = FrozenDesktop {
            displays: vec![FrozenDisplay {
                bounds: Rect::new(0, 0, 64, 64),
                dpi: 96,
                image: img,
            }],
        };
        let work = Rect::new(0, 0, 1920, 1080);
        let screens = [Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi: 96,
        }];
        let (_, layout) =
            geometry::place(&screens, &Anchor::default(), None, TabSize::default()).unwrap();
        let open_view = View {
            layout,
            colors: Colors::default(),
            face: Face::Idle,
            progress: 1.0,
            update_ready: false,
            hover: None,
            pressed: None,
            badge_hover: false,
            label: None,
            tooltip: None,
            badge: None,
        };
        let rest_view = View {
            progress: 0.0,
            ..open_view
        };

        // Warm up one cycle so window class registration and static caches settle.
        {
            paint_bitmap(open_view, |_, _, _| Ok(()))?;
            paint_bitmap(rest_view, |_, _, _| Ok(()))?;
            let mag = MagnifierWindow::new()?;
            let _keys = KeyWindow::new()?;
            mag.update(&desktop, (32, 32), false)?;
            let mut s = Surface::new(320, 200)?;
            let panel = ColorPanel::new([47, 111, 228], true);
            panel.paint(
                &mut s,
                ColorPanel::layout(Area::new(100, 16, 40, 40), 320, 96),
                96,
                Instant::now(),
            );
        }

        let before = counts();
        let mut clip = FakeClipboard::default();
        for i in 0..200 {
            paint_bitmap(open_view, |_, _, _| Ok(()))?;
            paint_bitmap(rest_view, |_, _, _| Ok(()))?;
            let mag = MagnifierWindow::new()?;
            let _keys = KeyWindow::new()?;
            mag.update(&desktop, (32, 32), false)?;
            let mut session = PickerSession::new(
                FrozenDesktop {
                    displays: vec![FrozenDisplay {
                        bounds: desktop.displays[0].bounds,
                        dpi: 96,
                        image: desktop.displays[0].image.clone(),
                    }],
                },
                (32, 32),
            );
            if i % 2 == 0 {
                let _ = session.step_pick(&mut clip);
                let mut s = Surface::new(320, 200)?;
                let panel = ColorPanel::new([47, 111, 228], true);
                panel.paint(
                    &mut s,
                    ColorPanel::layout(Area::new(100, 16, 40, 40), 320, 96),
                    96,
                    Instant::now(),
                );
            } else {
                let _ = session.step_key(PickKey::Escape, false, &mut clip);
            }
        }
        let after = counts();
        println!("200 cycles GDI/USER: before={before:?} after={after:?}");
        assert_eq!(
            before, after,
            "GDI/USER leak across 200 cycles: before={before:?} after={after:?}"
        );
        Ok(())
    }

    #[test]
    #[ignore = "render widget-zones.png showing all four Region/Scrolling combinations"]
    fn render_widget_zones_sheet() -> Result<()> {
        use crate::history::codec::{Codec, Format};
        use crate::library::{layout::Area, paint::Surface};
        let codec = Codec::new()?;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
        let work = Rect::new(0, 0, 2560, 1440);
        let combos = [
            ([true, true], "Region + Scrolling (142 x 40)"),
            ([true, false], "Region only (104 x 40)"),
            ([false, true], "Scrolling only (104 x 40)"),
            ([false, false], "Gear + grip only (66 x 40)"),
        ];
        let dpi = 144u32;
        let d = |n| geometry::scaled(n, dpi);
        let sheet_w = d(620);
        let row_h = d(78);
        let sheet_h = d(44) + row_h * 4 + d(16);
        let mut s = Surface::new(sheet_w, sheet_h)?;
        s.fill(Area::new(0, 0, sheet_w, sheet_h), 0xedf2f8, 0);
        s.text(
            Area::new(d(20), d(10), sheet_w - d(40), d(24)),
            "Widget zone combinations (150% DPI, open and rest strip)",
            d(14),
            0x0f2238,
            650,
            DT_LEFT,
        );
        let screens = [Screen {
            name: "main".into(),
            bounds: work,
            work,
            dpi,
        }];
        for (i, (zones, label)) in combos.iter().enumerate() {
            let ry = d(44) + i as i32 * row_h;
            s.fill(
                Area::new(d(16), ry, sheet_w - d(32), d(1).max(1)),
                0xc5d3e2,
                0,
            );
            s.text(
                Area::new(d(20), ry + d(12), d(220), d(40)),
                label,
                d(13),
                0x172b46,
                500,
                DT_LEFT,
            );
            let (_, layout) = geometry::place_with_zones(
                &screens,
                &Anchor::default(),
                None,
                TabSize::default(),
                *zones,
            )
            .unwrap();
            let open_view = View {
                layout,
                colors: Colors::default(),
                face: Face::Idle,
                progress: 1.0,
                update_ready: false,
                hover: None,
                pressed: None,
                badge_hover: false,
                label: None,
                tooltip: None,
                badge: None,
            };
            let rest_view = View {
                progress: 0.0,
                ..open_view
            };
            let line_y = ry + d(12);
            s.fill(Area::new(d(250), line_y, d(340), d(1).max(1)), 0x3a5572, 0);
            paint_bitmap(open_view, |_, sz, bits| {
                s.composite_premul(d(340) - sz.cx / 2, line_y + d(1).max(1), sz.cx, sz.cy, bits);
                Ok(())
            })?;
            paint_bitmap(rest_view, |_, sz, bits| {
                s.composite_premul(d(510) - sz.cx / 2, line_y + d(1).max(1), sz.cx, sz.cy, bits);
                Ok(())
            })?;
        }
        std::fs::write(
            dir.join("widget-zones.png"),
            codec.encode(&s.pixels(), Format::Png, false)?,
        )?;
        Ok(())
    }

    #[test]
    fn open_cache_serves_update_badge_at_all_scales_without_fallback() -> Result<()> {
        let work = Rect::new(0, 0, 2560, 1440);
        for dpi in [96u32, 144, 192] {
            let screens = [Screen {
                name: "main".into(),
                bounds: work,
                work,
                dpi,
            }];
            let (_, layout) = geometry::place_with_zones(
                &screens,
                &Anchor::default(),
                None,
                TabSize::default(),
                [true, true],
            )
            .unwrap();
            let badge = Some(badge_rect(layout, work));
            let cache = OpenCache::build(layout, Colors::default(), badge)?;
            for badge_hover in [false, true] {
                let view = View {
                    layout,
                    colors: Colors::default(),
                    face: Face::Idle,
                    progress: OPEN_START_PROGRESS,
                    update_ready: true,
                    hover: if badge_hover {
                        None
                    } else {
                        Some(Zone::Region)
                    },
                    pressed: None,
                    badge_hover,
                    label: None,
                    tooltip: None,
                    badge,
                };
                assert!(
                    cache.matches(view),
                    "OpenCache must match pending update badge at dpi {dpi} hover={badge_hover}"
                );
                let mut ref_bits = Vec::new();
                paint_bitmap(view, |_, _, bits| {
                    ref_bits.extend_from_slice(bits);
                    Ok(())
                })?;
                let tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
                let cloak = 1i32;
                unsafe {
                    windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                        tab.hwnd,
                        windows::Win32::Graphics::Dwm::DWMWA_CLOAK,
                        (&raw const cloak).cast(),
                        4,
                    )?;
                }
                cache.present(tab.hwnd, view)?;
                let bounds = view.bounds();
                let bw = bounds.width as usize;
                let bh = bounds.height as usize;
                let dst = unsafe {
                    std::slice::from_raw_parts(
                        cache.bits.cast::<u8>(),
                        cache.dib_w * cache.dib_h * 4,
                    )
                };
                for y in 0..bh {
                    let cached_row = &dst[y * cache.dib_w * 4..y * cache.dib_w * 4 + bw * 4];
                    let ref_row = &ref_bits[y * bw * 4..(y + 1) * bw * 4];
                    assert_eq!(
                        cached_row, ref_row,
                        "cached badge pixel mismatch at dpi {dpi} row {y} hover={badge_hover}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "measures 100 cloaked widget hover openings at 100%, 150%, and 200% DPI (normal and pending badge)"]
    fn measure_hover_opening_latency() -> Result<()> {
        use windows::Win32::{
            Graphics::Dwm::DwmSetWindowAttribute,
            System::Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimerEx,
                TIMER_ALL_ACCESS,
            },
        };
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )?
        };
        struct TimerGuard(HANDLE);
        impl Drop for TimerGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _guard = TimerGuard(timer);

        for badge_pending in [false, true] {
            let _status = if badge_pending {
                crate::update::set_status_for_test(crate::update::Status {
                    version: "0.12.0".into(),
                    notes: "Test badge".into(),
                    last: String::new(),
                    notice: String::new(),
                    notice_global: false,
                })
            } else {
                crate::update::set_status_for_test(crate::update::Status::default())
            };
            let tag = if badge_pending { "BADGE" } else { "NORMAL" };
            for (pct, dpi) in [(100, 96u32), (150, 144u32), (200, 192u32)] {
                let mut tab = Tab::new(QpcClock::new()?, Config::default(), true)?;
                let cloak = 1i32;
                unsafe {
                    DwmSetWindowAttribute(
                        tab.hwnd,
                        windows::Win32::Graphics::Dwm::DWMWA_CLOAK,
                        (&raw const cloak).cast(),
                        4,
                    )?;
                }
                let work = Rect::new(0, 0, 2560, 1440);
                tab.screens = vec![Screen {
                    name: "main".into(),
                    bounds: work,
                    work,
                    dpi,
                }];
                tab.motion.animations = true;
                tab.state.animations.set(true);
                tab.motion.strip_mode = true;
                tab.motion.intro_until = None;
                let mut first_ms = Vec::with_capacity(100);
                let mut full_ms = Vec::with_capacity(100);
                for _ in 0..100 {
                    tab.motion.phase = Phase::Rest;
                    tab.motion.pointer_in = false;
                    tab.motion.open_since = None;
                    tab.motion.left_at = None;
                    tab.state.instant_open.set(None);
                    tab.show(false)?;
                    let rest = tab.state.view.get().unwrap();
                    let b = rest.bounds();
                    let cx = (b.width as i32) / 2;
                    let cy = (b.height as i32) / 2;
                    let lp = LPARAM(((cy as u16 as isize) << 16) | (cx as u16 as isize));

                    let t0 = Instant::now();
                    unsafe {
                        SendMessageW(tab.hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(lp));
                    }
                    let mut first: Option<f64> = None;
                    if tab.state.view.get().is_some_and(|v| v.progress >= 0.5) {
                        first = Some(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    while let Some(ev) = tab.poll() {
                        if matches!(ev, Event::Leave) {
                            continue;
                        }
                        let _ = tab.handle(ev)?;
                    }
                    if first.is_none() && tab.state.view.get().is_some_and(|v| v.progress >= 0.5) {
                        first = Some(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                    let mut msg = MSG::default();
                    let deadline = t0 + Duration::from_secs(2);
                    let handles = [timer];
                    while tab.state.view.get().is_none_or(|v| v.progress < 1.0)
                        && Instant::now() < deadline
                    {
                        let wait = tab.motion_wait(Duration::from_millis(20));
                        let due = -((wait.as_nanos() / 100).max(1) as i64);
                        unsafe {
                            let _ = SetWaitableTimerEx(timer, &due, 0, None, None, None, 0);
                            let _ = MsgWaitForMultipleObjectsEx(
                                Some(&handles),
                                50,
                                QS_ALLINPUT,
                                MWMO_INPUTAVAILABLE,
                            );
                            while PeekMessageW(&mut msg, Some(tab.hwnd), 0, 0, PM_REMOVE).as_bool()
                            {
                                if msg.message == WM_MOUSELEAVE {
                                    continue;
                                }
                                let _ = DispatchMessageW(&msg);
                            }
                        }
                        while let Some(ev) = tab.poll() {
                            if matches!(ev, Event::Leave) {
                                continue;
                            }
                            let _ = tab.handle(ev)?;
                        }
                        tab.tick()?;
                    }
                    assert!(
                        tab.state.view.get().is_some_and(|v| v.progress >= 1.0),
                        "opening timed out at {pct}% ({tag})"
                    );
                    let full = t0.elapsed().as_secs_f64() * 1000.0;
                    first_ms.push(first.unwrap_or(full));
                    full_ms.push(full);
                }
                first_ms.sort_by(|a, b| a.total_cmp(b));
                full_ms.sort_by(|a, b| a.total_cmp(b));
                let med = |v: &[f64]| (v[49] + v[50]) * 0.5;
                let f_med = med(&first_ms);
                let f_max = first_ms[99];
                let o_med = med(&full_ms);
                let o_max = full_ms[99];
                println!(
                    "HOVER_BENCH {tag} {pct}%: first_med={f_med:.3}ms first_max={f_max:.3}ms full_med={o_med:.3}ms full_max={o_max:.3}ms"
                );
                assert!(f_med < 8.0, "{tag} {pct}% first_med={f_med:.3}ms >= 8ms");
                assert!(f_max < 16.0, "{tag} {pct}% first_max={f_max:.3}ms >= 16ms");
                assert!(o_max < 66.0, "{tag} {pct}% full_max={o_max:.3}ms >= 66ms");
            }
        }
        Ok(())
    }

    #[test]
    fn share_hotkey_decision_respects_policy_cache_and_returns_after_refresh() {
        use crate::policy::{PolicyHive, test_support::TestPolicyGuard};

        let guard = TestPolicyGuard::new();
        let cfg = Config {
            hotkeys: true,
            share: crate::share::ShareConfig {
                enabled: true,
                endpoint: "https://example.com".into(),
                bucket: "bucket".into(),
                capture_share_key: "Ctrl+Shift+Alt+F12".into(),
                ..Default::default()
            },
            ..Default::default()
        };

        // 1. Policy off -> capture-and-share hotkey is in the planned registration list.
        let _ = crate::policy::refresh();
        let list_allowed = planned_hotkeys(&cfg, &crate::policy::cached());
        assert!(
            list_allowed.iter().any(|&(id, _, _)| id == SHARE_HOTKEY_ID),
            "capture-and-share hotkey must be planned when DisableSharing=0"
        );
        assert!(
            list_allowed.iter().any(|&(id, _, _)| id == 32),
            "normal capture hotkey must remain planned"
        );

        // 2. Policy DisableSharing=1 + refresh -> capture-and-share entry is absent.
        guard.set_dword(PolicyHive::Hklm, "DisableSharing", 1);
        let (_, changed) = crate::policy::refresh();
        assert!(changed);
        let list_blocked = planned_hotkeys(&cfg, &crate::policy::cached());
        assert!(
            !list_blocked.iter().any(|&(id, _, _)| id == SHARE_HOTKEY_ID),
            "capture-and-share hotkey must be omitted when DisableSharing=1"
        );
        assert!(
            list_blocked.iter().any(|&(id, _, _)| id == 32),
            "normal capture hotkey must still be planned when DisableSharing=1"
        );

        // 3. Policy lifted (DisableSharing=0) + refresh -> capture-and-share entry returns.
        guard.set_dword(PolicyHive::Hklm, "DisableSharing", 0);
        let (_, changed2) = crate::policy::refresh();
        assert!(changed2);
        let list_restored = planned_hotkeys(&cfg, &crate::policy::cached());
        assert!(
            list_restored
                .iter()
                .any(|&(id, _, _)| id == SHARE_HOTKEY_ID),
            "capture-and-share hotkey must return after DisableSharing is lifted and cache refreshed"
        );
    }
}

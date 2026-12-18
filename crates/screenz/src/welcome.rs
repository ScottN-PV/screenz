use crate::{
    App, Result,
    config::Config,
    geometry::{Edge, scaled},
    library::{
        layout::Area,
        paint::{BG, CARD, FOCUS_RING, Surface},
    },
    shell::Launch,
    startup::{self, Status},
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicIsize, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute},
            Gdi::*,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*,
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const W: i32 = 620;
const H: i32 = 548;
const WHITE: u32 = 0xf2f7ff;
const DIM: u32 = 0xa1b6cd;
const PANEL: u32 = 0x142c47;
const BORDER: u32 = 0x2b4b6b;

pub const FRONT: u32 = WM_APP + 140;
const PRESS: u32 = WM_APP + 141;
const REFLOW: u32 = WM_APP + 142;

const STYLE: WINDOW_STYLE =
    WINDOW_STYLE(WS_CAPTION.0 | WS_SYSMENU.0 | WS_MINIMIZEBOX.0 | WS_CLIPCHILDREN.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Startup,
    TryCapture,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActionOutcome {
    Keep,
    Close,
    TryCapture,
}

#[derive(Clone, Copy)]
enum ControlStyle {
    Toggle(bool),
    PrimaryButton,
    SecondaryButton,
}

struct Control {
    action: Action,
    name: &'static str,
    label: &'static str,
    area: Area,
    style: ControlStyle,
}

pub(crate) struct Model {
    config: Config,
    status: Status,
    notice: String,
}

impl Model {
    pub(crate) fn new(config: Config, status: Status) -> Self {
        Self {
            config,
            status,
            notice: String::new(),
        }
    }

    fn controls(&self) -> [Control; 3] {
        [
            Control {
                action: Action::Startup,
                name: if self.status == Status::On {
                    "Start with Windows on"
                } else {
                    "Start with Windows off"
                },
                label: "",
                area: Area::new(40, 442, 34, 20),
                style: ControlStyle::Toggle(self.status == Status::On),
            },
            Control {
                action: Action::TryCapture,
                name: "Try a capture",
                label: "Try a capture",
                area: Area::new(350, 492, 144, 34),
                style: ControlStyle::PrimaryButton,
            },
            Control {
                action: Action::Done,
                name: "Done",
                label: "Done",
                area: Area::new(506, 492, 90, 34),
                style: ControlStyle::SecondaryButton,
            },
        ]
    }
}

fn edge_word(edge: Edge) -> &'static str {
    match edge {
        Edge::Top => "top",
        Edge::Bottom => "bottom",
        Edge::Left => "left",
        Edge::Right => "right",
    }
}

fn hotkey_label(enabled: bool, key: &str) -> &str {
    if !enabled {
        "Hotkeys off"
    } else if key.is_empty() {
        "Not set"
    } else {
        key
    }
}

pub(crate) fn should_show_on_start(
    first_run: bool,
    launch: Launch,
    smoke: bool,
    recovered: bool,
) -> bool {
    first_run && launch == Launch::Installed && !smoke && !recovered
}

fn widget_description(config: &Config) -> String {
    if !config.widget {
        "The edge widget is off in Settings. Turn it on in Settings > Widget, or use hotkeys and the tray."
            .into()
    } else if !config.widget_strip {
        format!(
            "The widget stays open at the {} edge of your screen. Drag its grip to move it.",
            edge_word(config.anchor.edge)
        )
    } else {
        format!(
            "Point at the thin strip at the {} edge of your screen. It opens at once.",
            edge_word(config.anchor.edge)
        )
    }
}

pub(crate) fn paint(model: &Model, dpi: u32) -> Result<Surface> {
    let d = |n| scaled(n, dpi);
    let rect = |x, y, w, h| Area::new(d(x), d(y), d(w), d(h));
    let mut s = Surface::new(d(W), d(H))?;
    s.fill(rect(0, 0, W, H), BG, 0);

    // Header
    s.text(
        rect(24, 18, 572, 28),
        "Welcome to Screenz",
        d(20),
        WHITE,
        600,
        DT_LEFT,
    );
    s.text(
        rect(24, 46, 572, 20),
        "Fast screenshots that stay on your computer.",
        d(13),
        DIM,
        400,
        DT_LEFT,
    );

    // Card 1: Widget at the screen edge
    let card1 = rect(24, 78, 572, 148);
    s.fill(card1, PANEL, d(10));
    s.stroke_rect(card1, BORDER, d(10) as f32, d(1).max(1) as f32);
    s.text(
        rect(40, 88, 540, 22),
        "Find the widget at the screen edge",
        d(14),
        WHITE,
        600,
        DT_LEFT,
    );
    let edge_desc = widget_description(&model.config);
    s.text(rect(40, 111, 540, 18), &edge_desc, d(12), DIM, 400, DT_LEFT);

    // Mini display preview matching Settings > Widget
    let box_r = rect(40, 136, 540, 78);
    s.fill(box_r, 0xe9eef4, d(8));
    let line_y = box_r.y + d(1) + d(8);
    let top_band = Area::new(box_r.x + d(1), box_r.y + d(1), box_r.w - d(2), d(8));
    let saved = s.clip(top_band);
    s.fill(box_r.inset(d(1)), 0xdce5ef, d(8));
    s.restore(saved);
    s.fill(
        Area::new(box_r.x + d(1), line_y, box_r.w - d(2), d(1).max(1)),
        0x3a5572,
        0,
    );
    let widget_y = line_y + d(1).max(1);
    let c = &model.config;
    let zones = [c.zones[0], c.zones[1]];
    let (ow, oh, obits) = crate::tab::paint_preview(c.size, c.colors, zones, dpi, true)?;
    let label_y = box_r.bottom() - d(20);
    if !c.widget {
        let cx = box_r.x + box_r.w / 2;
        s.composite_premul(cx - ow / 2, widget_y, ow, oh, &obits);
        s.text(
            Area::new(box_r.x, label_y, box_r.w, d(18)),
            "Widget hidden in Settings",
            d(12),
            0x233b54,
            500,
            DT_CENTER,
        );
    } else if c.widget_strip {
        let (rw, rh, rbits) = crate::tab::paint_preview(c.size, c.colors, zones, dpi, false)?;
        let left_cx = box_r.x + box_r.w / 4;
        let right_cx = box_r.x + box_r.w * 3 / 4;
        s.composite_premul(left_cx - rw / 2, widget_y, rw, rh, &rbits);
        s.composite_premul(right_cx - ow / 2, widget_y, ow, oh, &obits);
        s.text(
            Area::new(box_r.x, label_y, box_r.w / 2, d(18)),
            "At rest (point here)",
            d(12),
            0x233b54,
            500,
            DT_CENTER,
        );
        s.text(
            Area::new(box_r.x + box_r.w / 2, label_y, box_r.w / 2, d(18)),
            "Open (drag grip to move)",
            d(12),
            0x233b54,
            500,
            DT_CENTER,
        );
    } else {
        let cx = box_r.x + box_r.w / 2;
        s.composite_premul(cx - ow / 2, widget_y, ow, oh, &obits);
        s.text(
            Area::new(box_r.x, label_y, box_r.w, d(18)),
            "Always open (drag grip to move)",
            d(12),
            0x233b54,
            500,
            DT_CENTER,
        );
    }
    s.mask_rounded(box_r, PANEL, d(8) as f32);
    s.stroke_rect(box_r, 0x3a5572, d(8) as f32, d(1).max(1) as f32);

    // Card 2: Three actions and current hotkeys
    let card2 = rect(24, 238, 572, 176);
    s.fill(card2, PANEL, d(10));
    s.stroke_rect(card2, BORDER, d(10) as f32, d(1).max(1) as f32);
    s.text(
        rect(40, 248, 540, 22),
        "Three actions and your hotkeys",
        d(14),
        WHITE,
        600,
        DT_LEFT,
    );
    let actions = [
        (
            "Region capture",
            "Freeze the screen and drag a box. Copies to clipboard.",
            u32::from_be_bytes([
                0,
                c.colors.region[0],
                c.colors.region[1],
                c.colors.region[2],
            ]),
            hotkey_label(c.hotkeys, &c.hotkey),
        ),
        (
            "Scrolling capture",
            "Capture a long page automatically or as you scroll.",
            u32::from_be_bytes([
                0,
                c.colors.scroll[0],
                c.colors.scroll[1],
                c.colors.scroll[2],
            ]),
            hotkey_label(c.hotkeys, &c.scroll_key),
        ),
        (
            "History & Editor",
            "View recent captures, crop, blur, draw, or pick colors.",
            0x7fb0ff,
            hotkey_label(c.hotkeys, &c.editor_key),
        ),
    ];
    for (i, (title, detail, dot_color, key_text)) in actions.iter().enumerate() {
        let top = 276 + i as i32 * 44;
        if i > 0 {
            s.fill(rect(40, top, 540, 1), BORDER, 0);
        }
        let dot_cy = d(top + 22) as f32;
        s.fill_circle(d(46) as f32, dot_cy, d(5).max(3) as f32, *dot_color);
        s.text(
            rect(60, top + 5, 380, 18),
            title,
            d(13),
            WHITE,
            600,
            DT_LEFT,
        );
        s.text(
            rect(60, top + 23, 380, 17),
            detail,
            d(12),
            DIM,
            400,
            DT_LEFT,
        );
        let pill = rect(448, top + 9, 132, 26);
        s.fill(pill, 0x0a192a, d(6));
        s.stroke_rect(pill, 0x314d69, d(6) as f32, d(1).max(1) as f32);
        let ink = if *key_text == "Not set" || *key_text == "Hotkeys off" {
            DIM
        } else {
            WHITE
        };
        s.text(pill, key_text, d(12), ink, 500, DT_CENTER);
    }

    // Row 3: Start with Windows
    let card3 = rect(24, 426, 572, 52);
    s.fill(card3, PANEL, d(10));
    s.stroke_rect(card3, BORDER, d(10) as f32, d(1).max(1) as f32);
    s.text(
        rect(86, 433, 494, 20),
        "Start with Windows",
        d(14),
        WHITE,
        600,
        DT_LEFT,
    );
    let startup_detail = match model.status {
        Status::Disabled => "Disabled in Windows Task Manager.",
        Status::Unavailable => "Cannot read or change Windows startup.",
        Status::On | Status::Off => "Runs quietly in the background when you sign in.",
    };
    s.text(
        rect(86, 453, 494, 18),
        startup_detail,
        d(12),
        DIM,
        400,
        DT_LEFT,
    );

    // Controls
    for ctrl in model.controls() {
        let a = ctrl.area;
        let r = rect(a.x, a.y, a.w, a.h);
        match ctrl.style {
            ControlStyle::Toggle(on) => {
                s.fill(r, if on { 0x0f8a8a } else { 0x314d69 }, d(6));
                let knob_r = d(14) as f32 * 0.5;
                let kx = if on {
                    r.right() as f32 - d(3) as f32 - knob_r
                } else {
                    r.x as f32 + d(3) as f32 + knob_r
                };
                let ky = r.y as f32 + r.h as f32 * 0.5;
                s.fill_circle(kx, ky, knob_r, 0xffffff);
            }
            ControlStyle::PrimaryButton => {
                s.fill(r, 0x24538f, d(8));
                s.text(r, ctrl.label, d(13), WHITE, 600, DT_CENTER);
            }
            ControlStyle::SecondaryButton => {
                s.fill(r, CARD, d(8));
                s.stroke_rect(r, 0x3a5572, d(8) as f32, d(1).max(1) as f32);
                s.text(r, ctrl.label, d(13), WHITE, 600, DT_CENTER);
            }
        }
    }

    // Notice text at bottom-left
    if !model.notice.is_empty() {
        s.text(
            rect(24, 494, 314, 32),
            &model.notice,
            d(12),
            0xffcb87,
            600,
            DT_LEFT,
        );
    }

    Ok(s)
}

struct Frame {
    surface: Surface,
    areas: Vec<(Area, i32)>,
    dpi: u32,
}

struct FitMove {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    flags: SET_WINDOW_POS_FLAGS,
}

struct Window {
    h: HWND,
    controls: Vec<HWND>,
    dpi: u32,
    model: Model,
}

fn effective_dpi(dpi: u32, work_w: i32, work_h: i32, dw: i32, dh: i32) -> u32 {
    dpi.min(
        ((work_w - dw).max(1) * 96 / W)
            .min((work_h - dh).max(1) * 96 / H)
            .max(48) as u32,
    )
}

struct PreparedDraw {
    dpi: u32,
    surface: Surface,
    specs: Vec<(&'static str, Area, i32)>,
    old: Vec<HWND>,
}

impl Window {
    fn fit_plan(
        &mut self,
        dpi: u32,
        work: RECT,
        suggested: Option<RECT>,
        clamp_pos: bool,
    ) -> Result<Option<FitMove>> {
        unsafe {
            let frame_dpi = GetDpiForWindow(self.h).max(96);
            let mut frame = RECT::default();
            AdjustWindowRectExForDpi(&mut frame, STYLE, false, WS_EX_APPWINDOW, frame_dpi)?;
            let dw = frame.right - frame.left;
            let dh = frame.bottom - frame.top;
            self.dpi = effective_dpi(
                dpi.max(48),
                work.right - work.left,
                work.bottom - work.top,
                dw,
                dh,
            );
            let w = scaled(W, self.dpi) + dw;
            let h = scaled(H, self.dpi) + dh;
            let mut old = RECT::default();
            GetWindowRect(self.h, &mut old)?;
            let (base_x, base_y) = suggested.map_or((old.left, old.top), |r| (r.left, r.top));
            let (x, y) = if clamp_pos {
                if suggested.is_none() && old.left == 0 && old.top == 0 {
                    (
                        work.left + ((work.right - work.left - w) / 2).max(0),
                        work.top + ((work.bottom - work.top - h) / 2).max(0),
                    )
                } else {
                    (
                        base_x.clamp(work.left, (work.right - w).max(work.left)),
                        base_y.clamp(work.top, (work.bottom - h).max(work.top)),
                    )
                }
            } else {
                (base_x, base_y)
            };
            let mut flags = SWP_NOZORDER | SWP_NOACTIVATE;
            if !clamp_pos && suggested.is_none() {
                flags |= SWP_NOMOVE;
            }
            if old.left != x
                || old.top != y
                || (old.right - old.left) != w
                || (old.bottom - old.top) != h
            {
                Ok(Some(FitMove { x, y, w, h, flags }))
            } else {
                Ok(None)
            }
        }
    }

    fn client_size_mismatch(&self) -> bool {
        if unsafe { IsIconic(self.h).as_bool() } {
            return false;
        }
        let mut r = RECT::default();
        if unsafe { GetClientRect(self.h, &mut r) }.is_err() {
            return false;
        }
        r.right != scaled(W, self.dpi) || r.bottom != scaled(H, self.dpi)
    }

    fn prepare_draw(&mut self) -> Result<PreparedDraw> {
        let dpi = self.dpi;
        let d = |n| scaled(n, dpi);
        let surface = paint(&self.model, dpi)?;
        let controls = self.model.controls();
        let mut specs = Vec::with_capacity(controls.len());
        for ctrl in controls {
            let r = Area::new(
                d(ctrl.area.x),
                d(ctrl.area.y),
                d(ctrl.area.w),
                d(ctrl.area.h),
            );
            let rad = match ctrl.style {
                ControlStyle::Toggle(_) => d(6),
                ControlStyle::PrimaryButton | ControlStyle::SecondaryButton => d(8),
            };
            specs.push((ctrl.name, r, rad));
        }
        let old = std::mem::take(&mut self.controls);
        Ok(PreparedDraw {
            dpi,
            surface,
            specs,
            old,
        })
    }
}

struct WelcomeHost {
    h: HWND,
    state: RefCell<Window>,
    frame: RefCell<Option<Frame>>,
    needs_fit: Cell<bool>,
    needs_clamp: Cell<bool>,
    needs_redraw: Cell<bool>,
    reflow_posted: Cell<bool>,
    pending_dpi: Cell<Option<u32>>,
    pending_suggested: Cell<Option<RECT>>,
    pending_press: RefCell<VecDeque<usize>>,
    in_size_move: Cell<bool>,
    uncorrectable_fit: Cell<Option<(i32, i32, u32)>>,
    #[cfg(test)]
    work_override: Cell<Option<RECT>>,
    #[cfg(test)]
    transitions_disabled: bool,
    #[cfg(test)]
    trace: Option<Arc<std::sync::Mutex<Vec<&'static str>>>>,
}

impl Drop for WelcomeHost {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.h, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.h);
        }
        #[cfg(test)]
        if let Some(trace) = &self.trace {
            trace.lock().unwrap().push("destroy");
        }
        self.frame.take();
    }
}

impl WelcomeHost {
    fn current_focus(&self, win: &Window) -> usize {
        let focused = unsafe { GetFocus() };
        win.controls.iter().position(|&c| c == focused).unwrap_or(1)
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

    fn draw_without_borrow(&self, focus_override: Option<usize>) -> Result<Option<Option<HWND>>> {
        let (focus, prep) = {
            let Ok(mut win) = self.state.try_borrow_mut() else {
                self.needs_redraw.set(true);
                return Ok(None);
            };
            let focus = focus_override.unwrap_or_else(|| self.current_focus(&win));
            let prep = win.prepare_draw()?;
            (focus, prep)
        };
        let PreparedDraw {
            dpi,
            surface,
            specs,
            old,
        } = prep;
        // Create and destroy native child buttons outside any RefCell borrow on `self.state`.
        let mut areas = Vec::with_capacity(specs.len());
        let mut created = Vec::with_capacity(specs.len());
        unsafe {
            let instance = GetModuleHandleW(None)?;
            for (i, (name, r, rad)) in specs.into_iter().enumerate() {
                areas.push((r, rad));
                let title: Vec<u16> = name.encode_utf16().chain([0]).collect();
                let child = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("BUTTON"),
                    windows::core::PCWSTR(title.as_ptr()),
                    WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32),
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    Some(self.h),
                    Some(HMENU((i + 1) as _)),
                    Some(instance.into()),
                    None,
                )?;
                created.push(child);
            }
            for old_child in old {
                let _ = DestroyWindow(old_child);
            }
        }
        let target = created.get(focus).or(created.first()).copied();
        if let Ok(mut slot) = self.frame.try_borrow_mut() {
            *slot = Some(Frame {
                surface,
                areas,
                dpi,
            });
        }
        if let Ok(mut win) = self.state.try_borrow_mut() {
            win.controls = created;
        }
        Ok(Some(target))
    }

    fn draw_focused(&self, focus: usize) -> Result<()> {
        if let Some(target) = self.draw_without_borrow(Some(focus))? {
            self.finish_draw_outside_borrow(target);
        }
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
        if let Ok(Some(target)) = self.draw_without_borrow(None) {
            self.finish_draw_outside_borrow(target);
        }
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
                if let Ok(Some(target)) = self.draw_without_borrow(None) {
                    self.finish_draw_outside_borrow(target);
                }
            } else {
                break;
            }
        }
    }

    fn queue_press(&self, idx: usize) {
        if let Ok(mut q) = self.pending_press.try_borrow_mut() {
            q.push_back(idx);
        }
    }

    fn pop_press(&self) -> Option<usize> {
        self.pending_press.try_borrow_mut().ok()?.pop_front()
    }

    fn run_action(&self, action: Action) -> Result<ActionOutcome> {
        match action {
            Action::Startup => {
                let current = startup::current();
                let next = startup::toggle(current);
                let mut win = self.state.borrow_mut();
                win.model.status = next;
                win.model.notice = match next {
                    Status::Disabled => "Enable Screenz in Task Manager.".into(),
                    Status::Unavailable => "Cannot change Windows startup.".into(),
                    Status::On | Status::Off => String::new(),
                };
                Ok(ActionOutcome::Keep)
            }
            Action::TryCapture => Ok(ActionOutcome::TryCapture),
            Action::Done => Ok(ActionOutcome::Close),
        }
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let host = (GetWindowLongPtrW(h, GWLP_USERDATA) as *const WelcomeHost).as_ref();
        match msg {
            WM_SETFOCUS => {
                if let Ok(control) = GetDlgItem(Some(h), 2) {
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
                    && let Some(&(r, rad)) = f.areas.get((b.CtlID as usize).wrapping_sub(1))
                {
                    let pressed = b.itemState.0 & ODS_SELECTED.0 != 0;
                    let focused = b.itemState.0 & ODS_FOCUS.0 != 0;
                    if (pressed || focused)
                        && let Ok(tmp) = Surface::new(r.w, r.h)
                    {
                        let _ = tmp.blit_from(&f.surface, Area::new(0, 0, r.w, r.h), r.x, r.y);
                        if pressed {
                            tmp.darken(0.08);
                        }
                        if focused {
                            let w = scaled(2, f.dpi).max(2) as f32;
                            tmp.stroke_rect(Area::new(0, 0, r.w, r.h), FOCUS_RING, rad as f32, w);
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
            #[cfg(test)]
            WM_SHOWWINDOW if wp.0 == 0 => {
                if let Some(host) = host
                    && let Some(trace) = &host.trace
                {
                    trace.lock().unwrap().push("hide");
                }
                return DefWindowProcW(h, msg, wp, lp);
            }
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
            FRONT => {
                if IsIconic(h).as_bool() {
                    let _ = ShowWindow(h, SW_RESTORE);
                }
                let _ = SetForegroundWindow(h);
            }
            WM_CLOSE => {
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        LRESULT(0)
    }
}

fn create(config: Config, status: Status) -> Result<Box<WelcomeHost>> {
    unsafe {
        let class = WNDCLASSW {
            hInstance: GetModuleHandleW(None)?.into(),
            lpfnWndProc: Some(proc),
            hIcon: LoadIconW(
                Some(GetModuleHandleW(None)?.into()),
                windows::core::PCWSTR(1 as _),
            )
            .unwrap_or_default(),
            lpszClassName: crate::identity::WELCOME,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_thread().into());
        }
        let h = CreateWindowExW(
            WS_EX_APPWINDOW,
            class.lpszClassName,
            w!("Welcome to Screenz"),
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
        let _ = screenz_win::exclude_window_from_capture(h);
        screenz_win::enable_dark_title_bar(h);
        let disable_transitions = 1i32;
        let transitions_res = DwmSetWindowAttribute(
            h,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const disable_transitions).cast(),
            4,
        );
        #[cfg(not(test))]
        let _ = transitions_res;
        let win = Window {
            h,
            controls: vec![],
            dpi: 96,
            model: Model::new(config, status),
        };
        let host = Box::new(WelcomeHost {
            h,
            state: RefCell::new(win),
            frame: RefCell::new(None),
            needs_fit: Cell::new(false),
            needs_clamp: Cell::new(false),
            needs_redraw: Cell::new(false),
            reflow_posted: Cell::new(false),
            pending_dpi: Cell::new(None),
            pending_suggested: Cell::new(None),
            pending_press: RefCell::new(VecDeque::new()),
            in_size_move: Cell::new(false),
            uncorrectable_fit: Cell::new(None),
            #[cfg(test)]
            work_override: Cell::new(None),
            #[cfg(test)]
            transitions_disabled: transitions_res.is_ok(),
            #[cfg(test)]
            trace: None,
        });
        SetWindowLongPtrW(h, GWLP_USERDATA, (&raw const *host) as isize);
        let initial_dpi = GetDpiForWindow(h).max(96);
        host.apply_fit_and_draw(initial_dpi, None, true);
        Ok(host)
    }
}

fn down(k: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(k.0.into()) < 0 }
}

fn run_inner(config: Config, tab: isize, handle: &AtomicIsize, cloaked: bool) -> Result<()> {
    run_inner_traced(
        config,
        tab,
        handle,
        cloaked,
        #[cfg(test)]
        None,
    )
}

fn run_inner_traced(
    config: Config,
    tab: isize,
    handle: &AtomicIsize,
    cloaked: bool,
    #[cfg(test)] trace: Option<Arc<std::sync::Mutex<Vec<&'static str>>>>,
) -> Result<()> {
    #[cfg(test)]
    let mut host = create(config, startup::current())?;
    #[cfg(not(test))]
    let host = create(config, startup::current())?;
    #[cfg(test)]
    if let Some(t) = &trace {
        if host.transitions_disabled {
            t.lock().unwrap().push("transitions_disabled");
        }
        host.trace = Some(t.clone());
    }
    let h = host.h;
    let mut start_capture = false;
    unsafe {
        if cloaked {
            use windows::Win32::Graphics::Dwm::DWMWA_CLOAK;
            let cloak = 1i32;
            DwmSetWindowAttribute(h, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        } else {
            let _ = ShowWindow(h, SW_SHOW);
            if !IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_SHOW);
            }
            let _ = SetForegroundWindow(h);
            let default_btn = host.state.borrow().controls.get(1).copied();
            if let Some(btn) = default_btn {
                let _ = SetFocus(Some(btn));
            }
        }
        handle.store(h.0 as isize, Ordering::Release);
        crate::log::record("welcome opened");
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let focus = {
                let win = host.state.borrow();
                win.controls
                    .iter()
                    .position(|&c| c == GetFocus())
                    .unwrap_or(1)
            };
            let mut close = false;
            match msg.message {
                WM_KEYDOWN | WM_SYSKEYDOWN => {
                    let code = msg.wParam.0 as u16;
                    let alt = down(VK_MENU) || (msg.lParam.0 & (1 << 29)) != 0;
                    let shift = down(VK_SHIFT);
                    let ctrl = down(VK_CONTROL);
                    let win_key = down(VK_LWIN) || down(VK_RWIN);
                    if (code == VK_F4.0 && alt)
                        || (code == VK_SPACE.0 && (msg.message == WM_SYSKEYDOWN || alt))
                    {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                        continue;
                    }
                    if code == VK_ESCAPE.0 {
                        break;
                    }
                    if (code == VK_TAB.0 && !ctrl && !alt && !win_key)
                        || (!ctrl && !alt && !win_key && matches!(code, 37..=40))
                    {
                        let n = host.state.borrow().controls.len();
                        if n > 0 {
                            let step = if shift || matches!(code, 37 | 38) {
                                n - 1
                            } else {
                                1
                            };
                            host.draw_focused((focus + step) % n)?;
                        }
                        continue;
                    }
                    if msg.message == WM_KEYDOWN
                        && !alt
                        && (code == VK_RETURN.0 || code == VK_SPACE.0)
                    {
                        if msg.lParam.0 & (1 << 30) != 0 {
                            continue;
                        }
                        let act = host
                            .state
                            .borrow()
                            .model
                            .controls()
                            .get(focus)
                            .map(|c| c.action);
                        if let Some(act) = act {
                            match host.run_action(act)? {
                                ActionOutcome::Keep => host.draw_focused(focus)?,
                                ActionOutcome::Close => close = true,
                                ActionOutcome::TryCapture => {
                                    start_capture = true;
                                    close = true;
                                }
                            }
                        }
                    } else {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                }
                _ => {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
            while let Some(idx) = host.pop_press() {
                let act = host
                    .state
                    .borrow()
                    .model
                    .controls()
                    .get(idx)
                    .map(|c| c.action);
                if let Some(act) = act {
                    match host.run_action(act)? {
                        ActionOutcome::Keep => host.draw_focused(idx)?,
                        ActionOutcome::Close => {
                            close = true;
                            break;
                        }
                        ActionOutcome::TryCapture => {
                            start_capture = true;
                            close = true;
                            break;
                        }
                    }
                }
            }
            host.flush_visuals();
            if close {
                break;
            }
        }
    }
    // Hide and destroy the welcome window, then wait for two DWM frames before starting a region
    // capture so the welcome window is never frozen into the screenshot.
    let _ = unsafe { ShowWindow(h, SW_HIDE) };
    drop(host);
    handle.store(0, Ordering::Release);
    if start_capture && tab != 0 {
        for _ in 0..2 {
            if unsafe { DwmFlush() }.is_err() {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            #[cfg(test)]
            if let Some(t) = &trace {
                t.lock().unwrap().push("flush");
            }
        }
        let _ = unsafe {
            PostMessageW(
                Some(HWND(tab as _)),
                crate::tab::LOCATE,
                WPARAM(Launch::Region as usize),
                LPARAM(0),
            )
        };
    }
    Ok(())
}

pub struct Host {
    hwnd: Arc<AtomicIsize>,
    thread: std::thread::JoinHandle<()>,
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
    pub(super) fn open_welcome(&mut self) -> Result<()> {
        if let Some(host) = &self.welcome
            && !host.thread.is_finished()
        {
            let h = host.hwnd.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(h as _)), FRONT, WPARAM(0), LPARAM(0));
                }
            }
            return Ok(());
        }
        let config = self.tab.config.clone();
        let target = self.tab.hwnd.0 as isize;
        let hwnd = Arc::new(AtomicIsize::new(0));
        let handle = hwnd.clone();
        #[cfg(feature = "setup-test")]
        let cloaked =
            crate::config::path("LOCALAPPDATA", "test-cloak-welcome").is_ok_and(|p| p.exists());
        #[cfg(not(feature = "setup-test"))]
        let cloaked = false;
        let thread = std::thread::Builder::new()
            .name("Screenz welcome".into())
            .spawn(move || {
                if let Err(e) = run_inner(config, target, &handle, cloaked) {
                    crate::log::record(format!("welcome: {e}"));
                }
                handle.store(0, Ordering::Release);
            })?;
        self.welcome = Some(Host { hwnd, thread });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::codec::{Codec, Format};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute};

    fn cloak_window(h: HWND) -> Result<()> {
        let cloak = 1i32;
        unsafe {
            DwmSetWindowAttribute(h, DWMWA_CLOAK, (&raw const cloak).cast(), 4)?;
        }
        Ok(())
    }

    #[test]
    fn first_install_only_opens_welcome_once() {
        assert!(should_show_on_start(true, Launch::Installed, false, false));
        assert!(!should_show_on_start(
            false,
            Launch::Installed,
            false,
            false
        ));
        assert!(!should_show_on_start(
            true,
            Launch::Background,
            false,
            false
        ));
        assert!(!should_show_on_start(true, Launch::Default, false, false));
        assert!(!should_show_on_start(true, Launch::Installed, true, false));
        assert!(!should_show_on_start(true, Launch::Installed, false, true));

        let tmp = crate::history::files::Temp::new();
        let file = tmp.0.join("config.txt");
        let (cfg1, first1) = Config::read_with_first_run(&file);
        assert!(first1);
        assert_eq!(cfg1, Config::default());
        let (cfg2, first2) = Config::read_with_first_run(&file);
        assert!(!first2);
        assert_eq!(cfg2, Config::default());

        // If config.txt cannot be created on disk (e.g., parent is a regular file),
        // read_with_first_run must report false so Welcome does not reopen at every start.
        let blocker = tmp.0.join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let unwritable = blocker.join("config.txt");
        let (_cfg3, first3) = Config::read_with_first_run(&unwritable);
        assert!(!first3);

        // Widget description never says "thin strip" when widget or strip is off.
        let strip_on = Config::default();
        assert!(widget_description(&strip_on).contains("thin strip"));
        let strip_off = Config {
            widget_strip: false,
            ..Config::default()
        };
        assert!(!widget_description(&strip_off).contains("thin strip"));
        let widget_off = Config {
            widget: false,
            ..Config::default()
        };
        assert!(!widget_description(&widget_off).contains("thin strip"));
    }

    #[test]
    fn try_capture_closes_welcome_before_posting_region_capture() -> Result<()> {
        use std::sync::atomic::{AtomicBool, AtomicUsize};

        struct Probe {
            welcome_handle: Arc<AtomicIsize>,
            welcome_hwnd: AtomicIsize,
            received_locate: AtomicBool,
            received_wparam: AtomicUsize,
            welcome_was_window: AtomicBool,
            welcome_was_visible: AtomicBool,
            trace: Arc<std::sync::Mutex<Vec<&'static str>>>,
        }
        unsafe extern "system" fn recv_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            unsafe {
                if msg == crate::tab::LOCATE {
                    let probe = (GetWindowLongPtrW(h, GWLP_USERDATA) as *const Probe).as_ref();
                    if let Some(p) = probe {
                        p.trace.lock().unwrap().push("locate");
                        let raw = p.welcome_hwnd.load(Ordering::Acquire);
                        let wh = HWND(raw as _);
                        p.welcome_was_window
                            .store(IsWindow(Some(wh)).as_bool(), Ordering::Release);
                        p.welcome_was_visible
                            .store(IsWindowVisible(wh).as_bool(), Ordering::Release);
                        p.received_wparam.store(wp.0, Ordering::Release);
                        p.received_locate.store(true, Ordering::Release);
                        PostQuitMessage(0);
                    }
                    return LRESULT(0);
                }
                DefWindowProcW(h, msg, wp, lp)
            }
        }

        let welcome_handle = Arc::new(AtomicIsize::new(0));
        let trace = Arc::new(std::sync::Mutex::new(Vec::new()));
        let probe = Box::new(Probe {
            welcome_handle: welcome_handle.clone(),
            welcome_hwnd: AtomicIsize::new(0),
            received_locate: AtomicBool::new(false),
            received_wparam: AtomicUsize::new(0),
            welcome_was_window: AtomicBool::new(true),
            welcome_was_visible: AtomicBool::new(true),
            trace: trace.clone(),
        });
        let probe_ptr = (&raw const *probe) as isize;

        let recv_class = WNDCLASSW {
            hInstance: unsafe { GetModuleHandleW(None)?.into() },
            lpfnWndProc: Some(recv_proc),
            lpszClassName: w!("ScreenzWelcomeTryCaptureProbe"),
            ..Default::default()
        };
        unsafe {
            if RegisterClassW(&recv_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread().into());
            }
        }
        let recv_hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                recv_class.lpszClassName,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(recv_class.hInstance),
                None,
            )?
        };
        unsafe {
            SetWindowLongPtrW(recv_hwnd, GWLP_USERDATA, probe_ptr);
        }

        let target = recv_hwnd.0 as isize;
        let bg_handle = welcome_handle.clone();
        let bg_trace = trace.clone();
        let worker = std::thread::spawn(move || {
            run_inner_traced(Config::default(), target, &bg_handle, true, Some(bg_trace))
                .map_err(|e| e.to_string())
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let wh = loop {
            let raw = probe.welcome_handle.load(Ordering::Acquire);
            if raw != 0 {
                break HWND(raw as _);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "welcome window did not open"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        probe.welcome_hwnd.store(wh.0 as isize, Ordering::Release);

        // Verify the Welcome window excludes itself from capture.
        let mut affinity = 0u32;
        if unsafe { GetWindowDisplayAffinity(wh, &mut affinity) }.is_ok() {
            assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
        }

        // Click "Try a capture" (control index 1 -> CtlID 2).
        unsafe {
            let _ = PostMessageW(Some(wh), PRESS, WPARAM(2), LPARAM(0));
        }

        let wait_end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut msg = MSG::default();
        while !probe.received_locate.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < wait_end,
                "receiver did not get tab::LOCATE after Try a capture"
            );
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        unsafe {
            SetWindowLongPtrW(recv_hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(recv_hwnd);
        }
        let join_res = worker.join().expect("welcome thread panicked");
        assert!(join_res.is_ok(), "welcome run_inner failed: {join_res:?}");

        assert_eq!(
            probe.received_wparam.load(Ordering::Acquire),
            Launch::Region as usize
        );
        assert!(
            !probe.welcome_was_window.load(Ordering::Acquire),
            "Welcome HWND was still alive when tab::LOCATE arrived (would freeze Welcome in screenshot)"
        );
        assert!(
            !probe.welcome_was_visible.load(Ordering::Acquire),
            "Welcome HWND was still visible when tab::LOCATE arrived"
        );
        assert_eq!(
            *trace.lock().unwrap(),
            vec![
                "transitions_disabled",
                "hide",
                "destroy",
                "flush",
                "flush",
                "locate"
            ],
            "Welcome Try-a-capture close sequence did not match expected order"
        );
        Ok(())
    }

    #[test]
    fn welcome_controls_fit_at_all_scales_and_modal_dpi_changes() -> Result<()> {
        let model = Model::new(Config::default(), Status::Off);
        for dpi in [96u32, 120, 144, 168, 192] {
            let d = |n| scaled(n, dpi);
            let surf = paint(&model, dpi)?;
            let ctrls = model.controls();
            for (i, c) in ctrls.iter().enumerate() {
                let r = c.area;
                assert!(!c.name.trim().is_empty());
                assert!(
                    r.x >= 0 && r.y >= 0 && d(r.right()) <= surf.w && d(r.bottom()) <= surf.h,
                    "control {} out of bounds at dpi {dpi}",
                    c.name
                );
                for other in &ctrls[..i] {
                    let a = other.area;
                    assert!(
                        r.x >= a.right()
                            || r.y >= a.bottom()
                            || a.x >= r.right()
                            || a.y >= r.bottom(),
                        "overlap {} vs {} at dpi {dpi}",
                        c.name,
                        other.name
                    );
                }
            }
        }

        // Cloaked window WM_DPICHANGED (144 -> 96 and 96 -> 144) via DispatchMessageW only.
        let host = create(Config::default(), Status::Off)?;
        cloak_window(host.h)?;
        unsafe {
            let _ = ShowWindow(host.h, SW_SHOWNOACTIVATE);
        }
        host.work_override.set(Some(RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
        }));
        for target_dpi in [144u32, 96, 120, 168, 192, 96, 144] {
            let mut frame = RECT::default();
            unsafe {
                AdjustWindowRectExForDpi(&mut frame, STYLE, false, WS_EX_APPWINDOW, target_dpi)?;
            }
            let suggested = RECT {
                left: 80,
                top: 80,
                right: 80 + scaled(W, target_dpi) + (frame.right - frame.left),
                bottom: 80 + scaled(H, target_dpi) + (frame.bottom - frame.top),
            };
            unsafe {
                SendMessageW(
                    host.h,
                    WM_DPICHANGED,
                    Some(WPARAM(((target_dpi as usize) << 16) | target_dpi as usize)),
                    Some(LPARAM((&raw const suggested) as isize)),
                );
            }
            let mut msg = MSG::default();
            unsafe {
                while PeekMessageW(&mut msg, Some(host.h), 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
            let mut client = RECT::default();
            unsafe {
                GetClientRect(host.h, &mut client)?;
            }
            let win = host.state.borrow();
            assert_eq!(win.dpi, target_dpi);
            assert_eq!(client.right, scaled(W, target_dpi));
            assert_eq!(client.bottom, scaled(H, target_dpi));
            let frame_guard = host.frame.borrow();
            let f = frame_guard.as_ref().unwrap();
            assert_eq!((f.surface.w, f.surface.h), (client.right, client.bottom));
            for &child in &win.controls {
                let mut r = RECT::default();
                unsafe {
                    GetWindowRect(child, &mut r)?;
                    MapWindowPoints(
                        None,
                        Some(host.h),
                        std::slice::from_raw_parts_mut((&raw mut r).cast::<POINT>(), 2),
                    );
                }
                assert!(
                    r.left >= 0
                        && r.top >= 0
                        && r.right <= client.right
                        && r.bottom <= client.bottom,
                    "button out of client area at dpi {target_dpi}: {r:?} vs {client:?}"
                );
            }
        }

        // Low-height display shrinks effective DPI cleanly.
        host.work_override.set(Some(RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 620,
        }));
        host.handle_reflow(192);
        let win = host.state.borrow();
        assert!(win.dpi < 192);
        let mut client = RECT::default();
        unsafe {
            GetClientRect(host.h, &mut client)?;
        }
        assert_eq!(
            (client.right, client.bottom),
            (scaled(W, win.dpi), scaled(H, win.dpi))
        );
        Ok(())
    }

    #[test]
    #[ignore = "write the Welcome window samples at 100, 150 and 200 percent"]
    fn render_welcome_samples() -> Result<()> {
        let codec = Codec::new()?;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
        let model = Model::new(Config::default(), Status::Off);
        for dpi in [96u32, 144, 192] {
            let img = paint(&model, dpi)?.snapshot()?;
            std::fs::write(
                path.join(format!("welcome-{}.png", dpi * 100 / 96)),
                codec.encode(&img, Format::Png, false)?,
            )?;
        }
        Ok(())
    }
}

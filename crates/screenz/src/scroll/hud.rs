use crate::{
    Result,
    geometry::scaled,
    library::{layout::Area, paint::Surface},
};
use screenz_core::Rect;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

pub const TEAL: u32 = 0x0fa3a3;
const NAVY: u32 = 0x0f2238;
const WHITE: u32 = 0xf4faff;
const AMBER: u32 = 0xffbf57;
const KEY: u32 = 0x010101;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Tracking,
    Auto,
    Retrying,
    Paused(super::auto::Pause),
    Lost,
    Limit,
    Timeout,
    Finished,
    Result(&'static str, &'static str),
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Choice {
    Auto,
    Stop,
    Done,
    Undo,
    Cancel,
}

#[derive(Clone, Copy)]
pub struct Layout {
    pub pill: Area,
    pub bars: [Area; 4],
    pub dpi: u32,
    pub preview: Option<Area>,
    pub pass: bool,
}
impl Layout {
    pub fn new(region: Rect, screen: Rect, dpi: u32) -> Self {
        let d = |n| scaled(n, dpi);
        let (x, y, w, h) = (
            region.x,
            region.y,
            region.width as i32,
            region.height as i32,
        );
        let (stroke, gap) = (d(2), d(10));
        let bars = [
            Area::new(x - stroke, y - stroke, w + stroke * 2, stroke),
            Area::new(x - stroke, y + h, w + stroke * 2, stroke),
            Area::new(x - stroke, y, stroke, h),
            Area::new(x + w, y, stroke, h),
        ];
        let (pw, ph) = (d(484), d(54));
        let cx = (x + (w - pw) / 2).clamp(screen.x, (screen.right() - pw).max(screen.x));
        let cy = (y + (h - ph) / 2).clamp(screen.y, (screen.bottom() - ph).max(screen.y));
        let choice = [
            (cx, y + h + gap),
            (cx, y - gap - ph),
            (x + w + gap, cy),
            (x - gap - pw, cy),
        ]
        .into_iter()
        .find(|&(a, b)| {
            a >= screen.x && b >= screen.y && a + pw <= screen.right() && b + ph <= screen.bottom()
        });
        let (a, b) = choice.unwrap_or((cx, screen.y + gap));
        let pill = Area::new(a, b, pw, ph);
        let (vw, vh) = (d(140), d(244).min(screen.height as i32));
        let py = y.clamp(screen.y, screen.bottom() - vh);
        let px = (x + w - vw).clamp(screen.x, (screen.right() - vw).max(screen.x));
        let preview = [
            (x + w + gap, py),
            (x - gap - vw, py),
            (x + w + gap, screen.y),
            (x - gap - vw, screen.y),
            (x + w + gap, screen.bottom() - vh),
            (x - gap - vw, screen.bottom() - vh),
            (px, y - gap - vh),
            (px, y + h + gap),
            (screen.x, y - gap - vh),
            (screen.x, y + h + gap),
        ]
        .into_iter()
        .map(|(x, y)| Area::new(x, y, vw, vh))
        .find(|v| {
            vh >= d(100)
                && v.x >= screen.x
                && v.y >= screen.y
                && v.right() <= screen.right()
                && v.bottom() <= screen.bottom()
                && (v.right() + gap <= pill.x
                    || v.x >= pill.right() + gap
                    || v.bottom() + gap <= pill.y
                    || v.y >= pill.bottom() + gap)
        });
        Self {
            preview,
            bars,
            pill,
            dpi,
            pass: choice.is_none(),
        }
    }
    fn button(self, which: Choice) -> Area {
        let d = |n| scaled(n, self.dpi);
        let x = match which {
            Choice::Auto | Choice::Stop => 186,
            Choice::Done => 258,
            Choice::Undo => 330,
            Choice::Cancel => 402,
        };
        let width = if matches!(which, Choice::Auto | Choice::Stop) {
            64
        } else {
            70
        };
        Area::new(d(x), d(10), d(width), d(34))
    }
    fn hit(self, point: (i32, i32)) -> Option<Choice> {
        if self.pass {
            return None;
        }
        [Choice::Auto, Choice::Done, Choice::Undo, Choice::Cancel]
            .into_iter()
            .find(|&b| self.button(b).contains(point))
    }

    #[cfg(test)]
    pub fn paint(self, s: &mut Surface, x: i32, y: i32, height: usize, status: Status) {
        self.paint_with_hint(s, x, y, height, status, "Alt+Shift+1 to finish")
    }
    fn paint_with_hint(
        self,
        s: &mut Surface,
        x: i32,
        y: i32,
        height: usize,
        status: Status,
        finish: &str,
    ) {
        let d = |n| scaled(n, self.dpi);
        let area = |a, b, w, h| Area::new(x + d(a), y + d(b), d(w), d(h));
        let body = Area::new(x, y, self.pill.w, self.pill.h);
        let running = matches!(status, Status::Auto | Status::Retrying);
        let accent = if matches!(
            status,
            Status::Tracking
                | Status::Auto
                | Status::Finished
                | Status::Result("End of page" | "Done" | "Canceled", _)
        ) {
            0x5cbcde
        } else {
            AMBER
        };
        let lost = matches!(
            status,
            Status::Lost | Status::Retrying | Status::Paused(super::auto::Pause::Lost)
        );
        let border = if lost { 0xe59b32 } else { 0x3a5572 };
        s.fill(body, if lost { 0x54360d } else { NAVY }, d(12));
        s.stroke_rect(body, border, d(12) as f32, d(1).max(1) as f32);
        let dot_r = d(8) as f32 * 0.5;
        s.fill_circle(
            (x + d(15)) as f32 + dot_r,
            (y + d(15)) as f32 + dot_r,
            dot_r,
            accent,
        );
        s.text(
            area(30, 6, 136, 23),
            &format!("{height} px"),
            d(16),
            WHITE,
            650,
            DT_LEFT,
        );
        let hint = match status {
            Status::Tracking => "Scroll to capture",
            Status::Auto => "Scrolling down",
            Status::Retrying => "Trying a shorter step",
            Status::Paused(why) => why.text(),
            Status::Lost => "Scroll back a little",
            Status::Limit => "Capture limit reached",
            Status::Timeout => "No progress for 120 s",
            Status::Finished => "End of page",
            Status::Result(hint, _) => hint,
        };
        s.text(
            area(15, 27, 169, 20),
            hint,
            d(13),
            if matches!(status, Status::Tracking | Status::Auto) {
                0xb6cce0
            } else {
                accent
            },
            500,
            DT_LEFT,
        );
        if let Status::Result(_, label) = status {
            s.text(area(186, 8, 282, 38), label, d(13), WHITE, 600, DT_CENTER);
        } else if self.pass && !matches!(status, Status::Limit | Status::Timeout | Status::Finished)
        {
            s.text(area(186, 6, 282, 22), finish, d(13), WHITE, 600, DT_CENTER);
            s.text(
                area(186, 27, 282, 20),
                "Esc to cancel",
                d(13),
                0xb6cce0,
                400,
                DT_CENTER,
            );
        } else if matches!(status, Status::Limit | Status::Timeout | Status::Finished) {
            s.text(
                area(186, 8, 282, 38),
                "Preparing image",
                d(14),
                WHITE,
                600,
                DT_CENTER,
            );
        } else {
            let auto_button = self.button(Choice::Auto).offset(x, y);
            s.fill(auto_button, if running { 0x844324 } else { 0x106564 }, d(8));
            s.text(
                auto_button,
                if running { "Stop" } else { "Auto" },
                d(14),
                WHITE,
                600,
                DT_CENTER,
            );
            let done = self.button(Choice::Done).offset(x, y);
            let undo = self.button(Choice::Undo).offset(x, y);
            let cancel = self.button(Choice::Cancel).offset(x, y);
            s.fill(done, crate::library::paint::BLUE, d(8));
            s.text(done, "Done", d(14), WHITE, 600, DT_CENTER);
            s.text(undo, "Undo", d(14), WHITE, 600, DT_CENTER);
            s.text(cancel, "Cancel", d(14), 0xd3e1ee, 500, DT_CENTER);
        }
    }
}

struct Input {
    layout: Layout,
    choice: Cell<Option<Choice>>,
    pending_undos: Cell<usize>,
    finished: Cell<bool>,
    running: Cell<bool>,
    stopped: Cell<Option<u32>>,
    armed: Cell<bool>,
    interrupted: Cell<bool>,
    wheel: super::wheel::Wheel,
}
#[cfg(test)]
thread_local! {
    pub(super) static TEST_DOCUMENT: Cell<Option<(HWND,i32)>>=const {Cell::new(None)};
}

// Raw input can stop the run before the corresponding button message arrives.
fn stop_click(running: bool, stopped: Option<u32>, message_time: u32) -> bool {
    running || stopped.is_some_and(|t| message_time.wrapping_sub(t) as i32 <= 700)
}

impl Input {
    fn new(layout: Layout) -> Self {
        Self {
            layout,
            choice: Cell::new(None),
            pending_undos: Cell::new(0),
            finished: Cell::new(false),
            running: Cell::new(false),
            stopped: Cell::new(None),
            armed: Cell::new(false),
            interrupted: Cell::new(false),
            wheel: Default::default(),
        }
    }

    fn finish(&self) {
        self.finished.set(true);
        self.armed.set(false);
        self.choice.set(None);
        self.pending_undos.set(0);
    }

    fn press(&self, hit: Option<Choice>, double: bool, time: u32) {
        self.armed.set(false);
        if self.finished.get() {
            return;
        }
        match hit {
            Some(Choice::Auto) if double => {
                if self.running.get() {
                    self.choice.set(Some(Choice::Stop));
                }
            }
            Some(Choice::Auto) if stop_click(self.running.get(), self.stopped.get(), time) => {
                self.choice.set(Some(Choice::Stop));
            }
            Some(Choice::Auto) => {
                self.armed.set(true);
                self.interrupted.set(false);
            }
            Some(Choice::Undo) => self
                .pending_undos
                .set(self.pending_undos.get().saturating_add(1)),
            Some(other) => self.choice.set(Some(other)),
            None => {}
        }
    }

    fn take_choice(&self) -> Option<Choice> {
        if self.choice.get() != Some(Choice::Cancel)
            && let Some(left) = self.pending_undos.get().checked_sub(1)
        {
            self.pending_undos.set(left);
            return Some(Choice::Undo);
        }
        self.choice.take()
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let input = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Input).as_ref();
        match msg {
            #[cfg(test)]
            WM_MOUSEWHEEL if TEST_DOCUMENT.get().is_some_and(|e| e.0 == hwnd) => {
                if let Some((_, units)) = TEST_DOCUMENT.get() {
                    TEST_DOCUMENT.set(Some((hwnd, units - ((wp.0 >> 16) as i16 as i32))));
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_POINTERWHEEL | WM_POINTERHWHEEL
            | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                if let Some(i) = input {
                    i.interrupted.set(true);
                }
            }
            WM_INPUT => {
                if let Some(i) = input
                    && i.wheel.receive(lp)
                {
                    i.interrupted.set(true);
                }
            }
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => {
                if let Some(i) = input {
                    let hit = i
                        .layout
                        .hit((lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32));
                    if msg != WM_LBUTTONUP {
                        i.press(hit, msg == WM_LBUTTONDBLCLK, GetMessageTime() as u32);
                    } else if i.armed.replace(false)
                        && hit == Some(Choice::Auto)
                        && !i.interrupted.get()
                    {
                        i.choice.set(Some(Choice::Auto));
                    }
                    return LRESULT(0);
                }
            }
            WM_CLOSE => {
                if let Some(i) = input {
                    i.choice.set(Some(Choice::Cancel));
                }
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub(super) struct Plane {
    pub hwnd: HWND,
    area: Area,
}
impl Plane {
    pub fn new(area: Area, pass: bool, exclude: bool) -> Result<Self> {
        unsafe {
            let class = WNDCLASSW {
                style: CS_DBLCLKS,
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("ScreenzScroll"),
                lpfnWndProc: Some(proc),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread().into());
            }
            let mut ex = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED;
            if pass {
                ex |= WS_EX_TRANSPARENT;
            }
            let hwnd = CreateWindowExW(
                ex,
                class.lpszClassName,
                None,
                WS_POPUP,
                area.x,
                area.y,
                area.w,
                area.h,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let plane = Self { hwnd, area };
            if exclude {
                let _ = screenz_win::exclude_window_from_capture(hwnd)?;
            }
            Ok(plane)
        }
    }
    pub fn paint(&self, s: &Surface, source_y: i32) -> Result<()> {
        let a = self.area;
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x: a.x, y: a.y }),
                Some(&SIZE { cx: a.w, cy: a.h }),
                Some(s.dc),
                Some(&POINT { x: 0, y: source_y }),
                COLORREF(KEY),
                None,
                ULW_COLORKEY,
            )?;
            if !IsWindowVisible(self.hwnd).as_bool() {
                SetWindowPos(
                    self.hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_SHOWWINDOW,
                )?;
            }
        }
        Ok(())
    }
    pub fn paint_alpha(&self, s: &Surface, source_y: i32) -> Result<()> {
        let a = self.area;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = GdiFlush();
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x: a.x, y: a.y }),
                Some(&SIZE { cx: a.w, cy: a.h }),
                Some(s.dc),
                Some(&POINT { x: 0, y: source_y }),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            if !IsWindowVisible(self.hwnd).as_bool() {
                SetWindowPos(
                    self.hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_SHOWWINDOW,
                )?;
            }
        }
        Ok(())
    }
}
impl Drop for Plane {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

pub struct Hud {
    hint: String,
    bars: Vec<Plane>,
    pill: Plane,
    input: Box<Input>,
    surface: Surface,
    previous: Option<(usize, Status, Instant)>,
}
impl Hud {
    #[cfg(test)]
    pub fn new(layout: Layout, height: usize) -> Result<Self> {
        Self::with_key(layout, height, "Alt+Shift+1")
    }
    pub fn with_key(layout: Layout, height: usize, key: &str) -> Result<Self> {
        let mut bars = Vec::new();
        for a in layout.bars {
            let plane = Plane::new(a, true, true)?;
            let surface = Surface::new(a.w, a.h)?;
            surface.fill(Area::new(0, 0, a.w, a.h), TEAL, 0);
            plane.paint(&surface, 0)?;
            bars.push(plane);
        }
        let pill = Plane::new(layout.pill, layout.pass, true)?;
        let input = Box::new(Input::new(layout));
        let surface = Surface::new(layout.pill.w, layout.pill.h)?;
        let mut hud = Self {
            hint: format!("{key} to finish"),
            bars,
            pill,
            input,
            surface,
            previous: None,
        };
        unsafe {
            SetWindowLongPtrW(
                hud.pill.hwnd,
                GWLP_USERDATA,
                (&raw const *hud.input) as isize,
            );
        }
        hud.update(height, Status::Tracking)?;
        Ok(hud)
    }
    pub fn wheel_sink(&self) -> super::wheel::Sink {
        super::wheel::Sink::start(self.pill.hwnd)
    }
    pub fn hwnd(&self) -> HWND {
        self.pill.hwnd
    }
    pub fn finish(&mut self) {
        // Keep the non-transparent pill over the old Stop hit area while publishing.
        self.input.finish();
        self.bars.clear();
    }
    pub fn guard_restart(&self) {
        self.input.stopped.set(Some(unsafe { GetTickCount() }));
        self.input.armed.set(false);
    }
    pub fn interrupted(&self) -> bool {
        self.input.interrupted.get()
    }
    pub fn direction(&self) -> Option<screenz_stitch::Direction> {
        self.input.wheel.direction()
    }
    pub fn choice(&self) -> Option<Choice> {
        self.input.take_choice()
    }
    pub fn update(&mut self, height: usize, status: Status) -> Result<()> {
        if !due(self.previous, height, status, Instant::now()) {
            return Ok(());
        }
        let s = &mut self.surface;
        s.fill(Area::new(0, 0, s.w, s.h), KEY, 0);
        self.input
            .layout
            .paint_with_hint(s, 0, 0, height, status, &self.hint);
        let d = |n| scaled(n, self.input.layout.dpi);
        let lost = matches!(
            status,
            Status::Lost | Status::Retrying | Status::Paused(super::auto::Pause::Lost)
        );
        let border = if lost { 0xe59b32 } else { 0x3a5572 };
        s.apply_rounded_alpha(
            Area::new(0, 0, s.w, s.h),
            d(12) as f32,
            Some((border, d(1).max(1) as f32)),
        );
        self.pill.paint_alpha(s, 0)?;
        let running = matches!(status, Status::Auto | Status::Retrying);
        if self.input.running.replace(running) && !running {
            self.guard_restart();
        }
        self.previous = Some((height, status, Instant::now()));
        Ok(())
    }
}
fn due(
    previous: Option<(usize, Status, Instant)>,
    height: usize,
    status: Status,
    now: Instant,
) -> bool {
    previous.is_none_or(|(last, state, when)| {
        state != status || (last != height && now.duration_since(when) >= Duration::from_millis(67))
    })
}
#[cfg(test)]
mod tests {
    fn pill_input() -> Input {
        Input::new(Layout::new(
            Rect::new(30, 30, 600, 400),
            Rect::new(0, 0, 1200, 800),
            96,
        ))
    }
    #[test]
    fn finished_pill_absorbs_late_manual_clicks() {
        let input = pill_input();
        input.finish();
        for button in [Choice::Done, Choice::Cancel] {
            let rect = input.layout.button(button);
            let hit = input.layout.hit((rect.x + 1, rect.y + 1));
            assert_eq!(hit, Some(button));
            for double in [false, true] {
                input.press(hit, double, 250);
                assert_eq!(input.take_choice(), None);
            }
        }
    }
    #[test]
    fn finished_pill_absorbs_late_stop_and_covers_its_hit_area() {
        let input = pill_input();
        let layout = input.layout;
        assert!(!layout.pass);
        let stop = layout.button(Choice::Stop);
        let hit = layout.hit((stop.x + 1, stop.y + 1));
        assert_eq!(hit, Some(Choice::Auto));
        input.press(hit, false, 0);
        assert!(input.armed.get());
        input.finish();
        for double in [false, true] {
            input.press(hit, double, 250);
            assert!(!input.armed.get());
            assert_eq!(input.take_choice(), None);
        }
        let mut surface = Surface::new(layout.pill.w, layout.pill.h).unwrap();
        for status in [
            Status::Finished,
            Status::Result("End of page", "Copied and saved"),
        ] {
            surface.fill(Area::new(0, 0, surface.w, surface.h), KEY, 0);
            layout.paint(&mut surface, 0, 0, 1000, status);
            let bitmap = surface.pixels();
            for y in stop.y..stop.bottom() {
                for x in stop.x..stop.right() {
                    let i = x as usize * 4;
                    assert_ne!(&bitmap.row(y as u32)[i..i + 3], &[1, 1, 1]);
                }
            }
        }
    }

    #[test]
    fn double_click_respects_the_button() {
        let input = pill_input();
        for action in [Choice::Undo, Choice::Done, Choice::Cancel] {
            input.press(Some(action), true, 10);
            assert_eq!(input.take_choice(), Some(action));
        }
        input.press(Some(Choice::Auto), true, 1000);
        assert!(!input.armed.get());
        assert_eq!(input.take_choice(), None);
        input.running.set(true);
        input.press(Some(Choice::Auto), true, 1100);
        assert_eq!(input.take_choice(), Some(Choice::Stop));
    }

    #[test]
    fn two_undo_presses_in_one_pump_batch_are_both_consumed() {
        let input = pill_input();
        input.press(Some(Choice::Undo), false, 10);
        input.press(Some(Choice::Undo), true, 100);
        assert_eq!(input.take_choice(), Some(Choice::Undo));
        assert_eq!(input.take_choice(), Some(Choice::Undo));
        assert_eq!(input.take_choice(), None);
    }

    #[test]
    fn delayed_stop_cannot_rearm_auto() {
        assert!(stop_click(true, None, 10));
        assert!(stop_click(false, Some(100), 90));
        assert!(stop_click(false, Some(u32::MAX - 10), 9));
        assert!(stop_click(false, Some(100), 200));
        assert!(stop_click(false, Some(100), 300));
        assert!(stop_click(false, Some(100), 800));
        assert!(!stop_click(false, Some(100), 801));
        assert!(!stop_click(false, None, 0));
    }
    #[test]
    fn text_throttles_but_status_does_not() {
        let now = Instant::now();
        let last = Some((100, Status::Tracking, now));
        assert!(!due(last, 101, Status::Tracking, now));
        assert!(due(last, 101, Status::Lost, now));
        assert!(due(
            last,
            101,
            Status::Tracking,
            now + Duration::from_millis(67)
        ));
    }
    use super::*;
    #[test]
    fn controls_and_frame_never_take_region_input() {
        let screen = Rect::new(0, 0, 1200, 800);
        for region in [
            Rect::new(8, 6, 700, 430),
            Rect::new(200, 400, 500, 400),
            screen,
        ] {
            let l = Layout::new(region, screen, 120);
            for a in l.bars {
                assert!(
                    Rect::new(a.x, a.y, a.w as u32, a.h as u32)
                        .intersect(region)
                        .is_none()
                );
            }
            for b in [Choice::Auto, Choice::Done, Choice::Undo, Choice::Cancel] {
                let a = l.button(b);
                assert_eq!(l.hit((a.x + 5, a.y + 5)), (region != screen).then_some(b));
            }
        }
    }
}

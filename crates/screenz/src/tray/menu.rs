//! A modeless popup uses the resident pump even while a row is highlighted.
//! Apply display affinity before the first paint, including for hotkey captures.
use super::{Command, dpi};
use crate::{
    Result,
    geometry::{Point, scaled},
    startup::{self, Status},
};
use std::cell::Cell;
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};

const ROWS: i32 = 7;
const LABELS: [&str; 7] = [
    "Capture region",
    "Capture scrolling area",
    "Open History",
    "Show widget",
    "Start with Windows",
    "Settings",
    "Quit",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Run(Command),
    Startup(Status),
}
fn action(row: i32, shown: Status) -> Option<Action> {
    Some(Action::Run(match row {
        0 => Command::Region,
        1 => Command::Scroll,
        2 => Command::History,
        3 => Command::ShowWidget,
        4 => return Some(Action::Startup(shown)),
        5 => Command::Settings,
        6 => Command::Quit,
        _ => return None,
    }))
}

struct Menu {
    dpi: u32,
    width: i32,
    height: i32,
    update: Option<String>,
    hotkey: String,
    startup: Status,
    hover: Cell<i32>,
    pressed: Cell<i32>,
    result: Cell<Option<Action>>,
    done: Cell<bool>,
}
impl Menu {
    fn rows(&self) -> i32 {
        ROWS + self.update.is_some() as i32
    }
    fn close(&self, hwnd: HWND, row: i32) {
        if !self.done.replace(true) {
            self.result.set(if self.update.is_some() && row == 0 {
                Some(Action::Run(Command::Update))
            } else {
                action(row - self.update.is_some() as i32, self.startup)
            });
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
    fn highlight(&self, hwnd: HWND, row: i32) {
        if self.hover.replace(row) != row {
            unsafe {
                if IsWindowVisible(hwnd).as_bool() {
                    let _ = self.render_layered(hwnd);
                }
            }
        }
    }
    fn build_surface(&self) -> Result<crate::library::paint::Surface> {
        use crate::library::{layout::Area, paint::Surface};
        use crate::shapes::Icon;
        let d = |v| scaled(v, self.dpi);
        let total_h = self.rows() * self.height;
        let mut s = Surface::new(self.width, total_h)?;
        let full = Area::new(0, 0, self.width, total_h);
        s.fill(full, 0x0f2238, 0);
        for (i, label) in self.update.as_deref().into_iter().chain(LABELS).enumerate() {
            let row = i as i32;
            let row_rect = Area::new(0, row * self.height, self.width, self.height);
            let offset_row = row - self.update.is_some() as i32;
            let is_update = offset_row < 0;
            let is_hover = self.hover.get() == row;
            if is_update {
                s.fill(
                    row_rect.inset(d(2)),
                    if is_hover { 0xffc048 } else { 0xffb020 },
                    d(8),
                );
            } else if is_hover {
                s.fill(row_rect.inset(d(2)), 0x2a4563, d(8));
            }
            let muted =
                offset_row == 4 && matches!(self.startup, Status::Disabled | Status::Unavailable);
            let ink = if is_update {
                0x0f2238
            } else if muted {
                0x9eb3c8
            } else {
                0xf2f7ff
            };
            let weight = if is_update { 600 } else { 450 };
            if offset_row == 4 && self.startup == Status::On {
                s.icon(
                    Area::new(0, row_rect.y, d(30), self.height),
                    Icon::Check,
                    d(16),
                    self.dpi,
                    0x78ac19,
                );
            }
            let text_rect = Area::new(d(31), row_rect.y, self.width - d(31) - d(14), self.height);
            s.text(text_rect, label, d(14), ink, weight, DT_LEFT);
            if offset_row == 0 && !self.hotkey.is_empty() {
                s.text(text_rect, &self.hotkey, d(14), 0xa1b6cd, 400, DT_RIGHT);
            }
        }
        s.apply_rounded_alpha(full, d(12) as f32, Some((0x3a5572, d(1).max(1) as f32)));
        Ok(s)
    }
    fn render_layered(&self, hwnd: HWND) -> Result<()> {
        let s = self.build_surface()?;
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let mut wr = RECT::default();
            GetWindowRect(hwnd, &mut wr)?;
            let _ = GdiFlush();
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&POINT {
                    x: wr.left,
                    y: wr.top,
                }),
                Some(&SIZE { cx: s.w, cy: s.h }),
                Some(s.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
        }
        Ok(())
    }
    fn paint(&self, hwnd: HWND) {
        unsafe {
            let mut paint = PAINTSTRUCT::default();
            let _dc = BeginPaint(hwnd, &mut paint);
            let _ = EndPaint(hwnd, &paint);
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(menu) = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Menu).as_ref() }
    {
        let row = || {
            let x = lp.0 as i16 as i32;
            let y = (lp.0 >> 16) as i16 as i32;
            if (0..menu.width).contains(&x) && (0..menu.rows() * menu.height).contains(&y) {
                y / menu.height
            } else {
                -1
            }
        };
        match msg {
            WM_PAINT => menu.paint(hwnd),
            WM_MOUSEMOVE => {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    ..Default::default()
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut track);
                }
                menu.highlight(hwnd, row());
            }
            windows::Win32::UI::Controls::WM_MOUSELEAVE => menu.highlight(hwnd, -1),
            WM_LBUTTONDOWN => menu.pressed.set(row()),
            WM_LBUTTONUP => {
                if row() == menu.pressed.replace(-1) {
                    menu.close(hwnd, row())
                }
            }
            WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => menu.close(hwnd, -1),
                VK_RETURN | VK_SPACE => menu.close(hwnd, menu.hover.get()),
                VK_DOWN => menu.highlight(hwnd, (menu.hover.get() + 1) % menu.rows()),
                VK_UP => menu.highlight(
                    hwnd,
                    (menu.hover.get().max(0) + menu.rows() - 1) % menu.rows(),
                ),
                _ => {}
            },
            WM_ACTIVATE if wp.0 as u16 == 0 => menu.close(hwnd, -1),
            WM_CANCELMODE | WM_CLOSE | WM_DISPLAYCHANGE | WM_DPICHANGED | WM_QUERYENDSESSION => {
                menu.close(hwnd, -1);
                return LRESULT(1);
            }
            _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

pub struct Popup {
    hwnd: HWND,
    menu: Box<Menu>,
}
impl Popup {
    pub fn new(point: Point, hotkey: &str) -> Result<Self> {
        let popup = Self::create(point, hotkey, startup::current())?;
        popup.menu.render_layered(popup.hwnd)?;
        unsafe {
            SetWindowPos(
                popup.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW,
            )?;
            let _ = SetForegroundWindow(popup.hwnd);
            if GetForegroundWindow() != popup.hwnd {
                return Err("menu could not get focus".into());
            }
        }
        Ok(popup)
    }
    fn create((x, y): Point, hotkey: &str, shown: Status) -> Result<Self> {
        unsafe {
            let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            GetMonitorInfoW(monitor, &mut info).ok()?;
            let work = info.rcWork;
            let dpi = dpi(monitor);
            let hotkey = hotkey
                .split('+')
                .map(str::trim)
                .collect::<Vec<_>>()
                .join("+");
            let width = scaled(if hotkey.len() > 16 { 356 } else { 304 }, dpi);
            let height = scaled(34, dpi);
            let update = crate::update::status().button();
            let rows = ROWS + update.is_some() as i32;
            let menu = Box::new(Menu {
                update,
                dpi,
                width,
                height,
                hotkey,
                startup: shown,
                hover: Cell::new(-1),
                pressed: Cell::new(-1),
                result: Cell::new(None),
                done: Cell::new(false),
            });
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure),
                lpszClassName: w!("ScreenzTrayMenu"),
                hInstance: GetModuleHandleW(None)?.into(),
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread().into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                class.lpszClassName,
                w!("Screenz"),
                WS_POPUP,
                x.min(work.right - width).max(work.left),
                y.min(work.bottom - height * rows).max(work.top),
                width,
                height * rows,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let popup = Self { hwnd, menu };
            let _ = screenz_win::exclude_window_from_capture(hwnd)?;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *popup.menu) as isize);
            Ok(popup)
        }
    }
    pub fn done(&self) -> bool {
        self.menu.done.get()
    }
    pub fn choice(&self) -> Option<Action> {
        self.menu.result.get()
    }
}
impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[test]
fn menu_commands_follow_visible_order() {
    use Command::*;
    for status in [
        Status::Off,
        Status::On,
        Status::Disabled,
        Status::Unavailable,
    ] {
        let expected = [
            Action::Run(Region),
            Action::Run(Scroll),
            Action::Run(History),
            Action::Run(ShowWidget),
            Action::Startup(status),
            Action::Run(Settings),
            Action::Run(Quit),
        ];
        for (i, item) in expected.into_iter().enumerate() {
            assert_eq!(action(i as i32, status), Some(item));
        }
        assert_eq!(action(-1, status), None);
    }
}

#[test]
fn leaving_popup_clears_highlight() -> Result<()> {
    let _status = crate::update::set_status_for_test(Default::default());
    let popup = Popup::create((0, 0), "Alt+Shift+1", Status::Off)?;
    popup.menu.highlight(popup.hwnd, 4);
    unsafe {
        procedure(
            popup.hwnd,
            windows::Win32::UI::Controls::WM_MOUSELEAVE,
            WPARAM(0),
            LPARAM(0),
        );
    }
    assert_eq!(popup.menu.hover.get(), -1);
    assert!(!popup.done());
    Ok(())
}

#[test]
fn update_row_appears_first_when_verified_update_is_ready() -> Result<()> {
    let _status = crate::update::set_status_for_test(crate::update::Status {
        version: "0.9.1".into(),
        ..Default::default()
    });
    let popup = Popup::create((0, 0), "Alt+Shift+1", Status::Off)?;
    assert_eq!(popup.menu.update.as_deref(), Some("Update to 0.9.1"));
    assert_eq!(popup.menu.rows(), ROWS + 1);
    popup.menu.close(popup.hwnd, 0);
    assert_eq!(popup.choice(), Some(Action::Run(Command::Update)));

    let popup2 = Popup::create((0, 0), "Alt+Shift+1", Status::Off)?;
    popup2.menu.close(popup2.hwnd, 1);
    assert_eq!(popup2.choice(), Some(Action::Run(Command::Region)));
    Ok(())
}

#[test]
fn hidden_popup_excludes_capture_and_dismisses_on_system_changes() -> Result<()> {
    let _status = crate::update::set_status_for_test(Default::default());
    for message in [WM_DISPLAYCHANGE, WM_DPICHANGED, WM_QUERYENDSESSION] {
        let popup = Popup::create((0, 0), "Alt+Shift+1", Status::Off)?;
        unsafe {
            let mut flags = 0;
            GetWindowDisplayAffinity(popup.hwnd, &mut flags)?;
            assert_eq!(flags, WDA_EXCLUDEFROMCAPTURE.0);
            assert!(!IsWindowVisible(popup.hwnd).as_bool());
            SendMessageW(popup.hwnd, message, None, None);
        }
        assert!(popup.done());
        assert_eq!(popup.choice(), None);
    }
    Ok(())
}

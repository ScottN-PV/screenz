//! The only production wheel sender. Its lifetime is one explicit Auto run.
use super::{
    auto::{Input, Method, Pause},
    wheel,
};
use screenz_core::Rect;
use windows::Win32::{
    Foundation::*,
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::Threading::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    hwnd: HWND,
    pid: u32,
    thread: u32,
    bounds: RECT,
}
impl Window {
    fn read(hwnd: HWND) -> Result<Self, Pause> {
        unsafe {
            if hwnd.is_invalid()
                || !IsWindowVisible(hwnd).as_bool()
                || !IsWindowEnabled(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
            {
                return Err(Pause::Target);
            }
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut bounds = RECT::default();
            GetWindowRect(hwnd, &mut bounds).map_err(|_| Pause::Target)?;
            if thread == 0 || pid == 0 || pid == GetCurrentProcessId() {
                return Err(Pause::Target);
            }
            Ok(Self {
                hwnd,
                pid,
                thread,
                bounds,
            })
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    child: Window,
    root: Window,
    foreground: HWND,
    focus: HWND,
}
impl Identity {
    fn read(point: POINT) -> Result<Self, Pause> {
        unsafe {
            let child = Window::read(WindowFromPoint(point))?;
            let root = Window::read(GetAncestor(child.hwnd, GA_ROOT))?;
            let foreground = GetForegroundWindow();
            if foreground.is_invalid() {
                return Err(Pause::Target);
            }
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            GetGUIThreadInfo(0, &mut info).map_err(|_| Pause::Target)?;
            if !info.hwndCapture.is_invalid() || info.flags.0 & !GUI_CARETBLINKING.0 != 0 {
                return Err(Pause::Manual);
            }
            Ok(Self {
                child,
                root,
                foreground,
                focus: info.hwndFocus,
            })
        }
    }
}

fn require_normal(pid: u32) -> Result<(), Pause> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .map_err(|_| Pause::Unavailable)?;
        let mut token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token);
        let _ = CloseHandle(process);
        opened.map_err(|_| Pause::Unavailable)?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut bytes = 0;
        let result = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut bytes,
        );
        let _ = CloseHandle(token);
        result.map_err(|_| Pause::Unavailable)?;
        if elevation.TokenIsElevated != 0 {
            return Err(Pause::Elevated);
        }
        Ok(())
    }
}

fn value_control(class: &str) -> bool {
    let lower = class.to_ascii_lowercase();
    let name = lower
        .strip_prefix("windowsforms10.")
        .and_then(|s| s.split('.').next())
        .unwrap_or(&lower);
    matches!(
        name,
        "combobox"
            | "comboboxex32"
            | "combolbox"
            | "msctls_trackbar32"
            | "msctls_updown32"
            | "sysdatetimepick32"
            | "sysmonthcal32"
    )
}

fn check_classes(id: Identity) -> Result<(), Pause> {
    let mut hwnd = id.child.hwnd;
    for _ in 0..64 {
        let mut name = [0; 256];
        let len = unsafe { GetClassNameW(hwnd, &mut name) };
        if len <= 0 || value_control(&String::from_utf16_lossy(&name[..len as usize])) {
            return Err(Pause::Unavailable);
        }
        if hwnd == id.root.hwnd {
            return Ok(());
        }
        hwnd = unsafe { GetAncestor(hwnd, GA_PARENT) };
    }
    Err(Pause::Target)
}

fn checked_processes(root: u32, child: u32, foreground: u32) -> Vec<u32> {
    let mut ids = vec![root];
    for id in [child, foreground] {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}
fn interrupt_mask() -> QUEUE_STATUS_FLAGS {
    QS_INPUT | QS_HOTKEY | QUEUE_STATUS_FLAGS(QS_TOUCH | QS_POINTER)
}
fn pending_interrupt(flags: u32) -> bool {
    flags & ((QS_KEY | QS_MOUSEBUTTON | QS_HOTKEY).0 | QS_TOUCH | QS_POINTER) != 0
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Binding(Window, Window);

impl Binding {
    pub fn at(selection: Rect) -> Option<Self> {
        let id = Identity::read(center(selection)).ok()?;
        Some(Self(id.child, id.root))
    }
}
#[cfg(test)]
#[test]
fn dialog_or_moved_child_cannot_replace_selection_target() {
    let child = Window {
        hwnd: HWND(1usize as _),
        pid: 1,
        thread: 1,
        bounds: RECT::default(),
    };
    let dialog = Window {
        hwnd: HWND(2usize as _),
        ..child
    };
    let original = Binding(child, child);
    assert!(original != Binding(dialog, dialog));
    assert!(
        original
            != Binding(
                Window {
                    bounds: RECT {
                        top: 1,
                        ..Default::default()
                    },
                    ..child
                },
                child
            )
    );
}
fn center(selection: Rect) -> POINT {
    POINT {
        x: selection.x + selection.width as i32 / 2,
        y: selection.y + selection.height as i32 / 2,
    }
}

pub(super) struct Target {
    id: Identity,
    point: POINT,
    pill: HWND,
    _interrupts: wheel::Interrupts,
}
impl Target {
    pub fn start(selection: Rect, pill: HWND, original: Option<Binding>) -> Result<Self, Pause> {
        let point = center(selection);
        let id = Identity::read(point)?;
        if original != Some(Binding(id.child, id.root)) {
            return Err(Pause::Target);
        }
        let mut foreground = 0;
        unsafe { GetWindowThreadProcessId(id.foreground, Some(&mut foreground)) };
        for pid in checked_processes(id.root.pid, id.child.pid, foreground) {
            require_normal(pid)?;
        }
        check_classes(id)?;
        let guard = wheel::Interrupts::start(pill)?;
        Ok(Self {
            id,
            point,
            pill,
            _interrupts: guard,
        })
    }
}

fn arguments(p: POINT, units: i32) -> Result<(WPARAM, LPARAM), Pause> {
    let x = i16::try_from(p.x).map_err(|_| Pause::Target)?;
    let y = i16::try_from(p.y).map_err(|_| Pause::Target)?;
    let delta = i16::try_from(-i64::from(units)).map_err(|_| Pause::Unavailable)?;
    Ok((
        WPARAM((delta as u16 as usize) << 16),
        LPARAM((((y as u16 as u32) << 16) | x as u16 as u32) as isize),
    ))
}

pub(super) fn post(hwnd: HWND, p: POINT, units: i32) -> Result<(), Pause> {
    #[cfg(test)]
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != GetCurrentProcessId() {
            return Err(Pause::Target);
        }
    }
    let (wp, lp) = arguments(p, units)?;
    unsafe { PostMessageW(Some(hwnd), WM_MOUSEWHEEL, wp, lp) }.map_err(|e| {
        if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
            Pause::Elevated
        } else {
            Pause::Unavailable
        }
    })
}

impl Input for Target {
    fn check(&self) -> Result<(), Pause> {
        if !crate::safety::on_input_desktop() || Identity::read(self.point)? != self.id {
            return Err(Pause::Target);
        }
        Ok(())
    }
    fn send(&mut self, method: Method, units: i32) -> Result<bool, Pause> {
        self.check()?;
        unsafe {
            if IsHungAppWindow(self.id.child.hwnd).as_bool()
                || IsHungAppWindow(self.id.root.hwnd).as_bool()
            {
                return Err(Pause::Target);
            }
            let pending = GetQueueStatus(interrupt_mask()) >> 16;
            if [
                VK_LBUTTON,
                VK_MBUTTON,
                VK_RBUTTON,
                VK_XBUTTON1,
                VK_XBUTTON2,
                VK_CONTROL,
                VK_SHIFT,
                VK_MENU,
                VK_LWIN,
                VK_RWIN,
                VK_ESCAPE,
            ]
            .iter()
            .any(|k| GetAsyncKeyState(k.0.into()) < 0)
                || pending_interrupt(pending)
            {
                return Err(Pause::Manual);
            }
            if pending & QS_RAWINPUT.0 != 0 {
                // Dispatch raw input first. A mouse move is not an interruption.
                return Ok(false);
            }
        }
        match method {
            Method::Posted => post(self.id.child.hwnd, self.point, units).map(|()| true),
            Method::Wheel => self.fallback(units),
        }
    }
}

fn cursor_allowed(clip: RECT, point: POINT) -> bool {
    (clip.left..clip.right).contains(&point.x) && (clip.top..clip.bottom).contains(&point.y)
}

fn absolute(pixel: i32, origin: i32, span: i32) -> Result<i32, Pause> {
    let offset = i64::from(pixel) - i64::from(origin);
    if span <= 0 || span > 65536 || !(0..i64::from(span)).contains(&offset) {
        return Err(Pause::Target);
    }
    Ok(((offset * 65536 + 32768) / i64::from(span)) as i32)
}

impl Target {
    #[cfg(test)]
    fn fallback(&self, _: i32) -> Result<bool, Pause> {
        let _ = self.pill;
        Err(Pause::Unavailable)
    }
    #[cfg(not(test))]
    fn fallback(&self, units: i32) -> Result<bool, Pause> {
        // SendInput has no HWND. Never use it for an inactive application.
        if self.id.foreground != self.id.root.hwnd {
            return Err(Pause::Target);
        }
        unsafe {
            let mut from = POINT::default();
            GetCursorPos(&mut from).map_err(|_| Pause::Unavailable)?;
            if WindowFromPoint(from) != self.pill {
                return Err(Pause::Manual);
            }
            let mouse = |mi| INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 { mi },
            };
            let move_to = |p: POINT| -> Result<INPUT, Pause> {
                Ok(mouse(MOUSEINPUT {
                    dx: absolute(
                        p.x,
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    )?,
                    dy: absolute(
                        p.y,
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    )?,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    dwExtraInfo: wheel::OUR_WHEEL as usize,
                    ..Default::default()
                }))
            };
            let batch = [
                move_to(self.point)?,
                mouse(MOUSEINPUT {
                    mouseData: (-units) as u32,
                    dwFlags: MOUSEEVENTF_WHEEL,
                    dwExtraInfo: wheel::OUR_WHEEL as usize,
                    ..Default::default()
                }),
                move_to(from)?,
            ];
            self.check()?;
            let mut cursor = POINT::default();
            let mut clip = RECT::default();
            GetClipCursor(&mut clip).map_err(|_| Pause::Unavailable)?;
            if !cursor_allowed(clip, self.point) || !cursor_allowed(clip, from) {
                return Err(Pause::Target);
            }
            let pending = GetQueueStatus(interrupt_mask()) >> 16;
            if GetCursorPos(&mut cursor).is_err() || cursor != from || pending_interrupt(pending) {
                return Err(Pause::Manual);
            }
            if pending & QS_RAWINPUT.0 != 0 {
                return Ok(false);
            }
            // A single batch keeps physical mouse input out of the round trip.
            let count = SendInput(&batch, size_of::<INPUT>() as i32);
            if count != 3 {
                if count > 0
                    && crate::safety::on_input_desktop()
                    && GetCursorPos(&mut cursor).is_ok()
                    && cursor == self.point
                {
                    let _ = SetCursorPos(from.x, from.y);
                }
                return Err(Pause::Unavailable);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn value_controls_must_stay_manual() {
        for name in [
            "ComboBox",
            "ComboBoxEx32",
            "ComboLBox",
            "msctls_trackbar32",
            "msctls_updown32",
            "SysDateTimePick32",
            "WindowsForms10.COMBOBOX.app.0.1",
        ] {
            assert!(value_control(name), "{name}");
        }
        assert!(!value_control("SysListView32"));
    }
    #[test]
    fn elevation_includes_foreground() {
        assert_eq!(checked_processes(1, 2, 3), [1, 2, 3]);
        assert_eq!(checked_processes(1, 1, 1), [1]);
    }
    #[test]
    fn touch_and_pointer_are_requested_before_either_send() {
        for bit in [QS_TOUCH, QS_POINTER] {
            assert!(pending_interrupt(interrupt_mask().0 & bit));
        }
    }
    #[test]
    fn queued_motion_is_deferred_without_pausing() {
        assert!(!pending_interrupt((QS_RAWINPUT | QS_MOUSEMOVE).0));
        assert!(pending_interrupt((QS_RAWINPUT | QS_KEY).0));
    }
    #[test]
    fn signed_screen_coordinates_and_wheel_units() {
        let (wp, lp) = arguments(POINT { x: -1700, y: -220 }, 120).unwrap();
        assert_eq!(lp.0 as i16, -1700);
        assert_eq!((lp.0 >> 16) as i16, -220);
        assert_eq!((wp.0 >> 16) as i16, -120);
        assert_eq!(
            (arguments(POINT::default(), -60).unwrap().0.0 >> 16) as i16,
            60
        );
        assert!(arguments(POINT { x: 50000, y: 0 }, 120).is_err());
    }
    #[test]
    fn clipped_destination_or_return_is_unsafe() {
        let clip = RECT {
            left: -100,
            top: 20,
            right: 300,
            bottom: 350,
        };
        assert!(cursor_allowed(clip, POINT { x: -100, y: 20 }));
        for (x, y) in [(-101, 25), (0, 19), (300, 20), (260, 350)] {
            assert!(!cursor_allowed(clip, POINT { x, y }));
        }
    }
    #[test]
    fn absolute_pixel_centres_round_trip_on_virtual_desktop() {
        for x in -1920..2560 {
            let a = absolute(x, -1920, 4480).unwrap();
            assert_eq!(a * 4480 / 65536 - 1920, x);
        }
        assert!(absolute(-1921, -1920, 4480).is_err());
    }
}

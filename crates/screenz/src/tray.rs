mod menu;
#[cfg(test)]
mod samples;
use crate::{Result, geometry::Point, tab::Event};
use std::{
    sync::atomic::{AtomicPtr, Ordering},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{HiDpi::*, Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

const ID: u32 = 1;
const KEY_SELECT: u32 = NIN_SELECT | 1;
pub const CALLBACK: u32 = WM_APP + 90;
static OWNER: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Region,
    Scroll,
    History,
    ShowWidget,
    Settings,
    Update,
    Quit,
}
impl Command {
    pub fn event(self, time: i64) -> Event {
        match self {
            Self::Region => Event::Trigger(time),
            Self::Scroll => Event::Scroll(time),
            Self::History => Event::History,
            Self::Update => Event::Update(crate::update::INSTALL, 0),
            Self::Settings => Event::Settings,
            Self::ShowWidget => Event::Locate,
            Self::Quit => Event::Quit,
        }
    }
}

pub fn callback(wp: WPARAM, lp: LPARAM) -> Option<Event> {
    if (lp.0 as u32 >> 16) != ID {
        return None;
    }
    match lp.0 as u16 as u32 {
        WM_LBUTTONUP | NIN_SELECT | KEY_SELECT => Some(Command::History.event(0)),
        WM_CONTEXTMENU => Some(Event::TrayMenu((
            wp.0 as i16 as i32,
            (wp.0 >> 16) as i16 as i32,
        ))),
        _ => None,
    }
}

mod pixel;
use pixel::pixel;

fn composite(pixel: u32, background: [u8; 4]) -> [u8; 4] {
    let mut color = pixel.to_le_bytes();
    let a = u32::from(color[3]);
    for (c, bg) in color[..3].iter_mut().zip(background) {
        *c = ((u32::from(*c) * a + u32::from(bg) * (255 - a) + 127) / 255) as u8;
    }
    color
}

pub(super) fn badged(n: i32, x: i32, y: i32) -> u32 {
    let base = pixel(n, x, y);
    let cx = n as f32 * 0.77;
    let cy = n as f32 * 0.23;
    let r = (n as f32 * 0.22).max(3.0);
    let halo = (n as f32 * 0.06).max(1.0);
    let d = ((x as f32 + 0.5) - cx).hypot((y as f32 + 0.5) - cy);
    let outer = (r + halo - d + 0.5).clamp(0., 1.);
    if outer <= 0. {
        return base;
    }
    let inner = (r - d + 0.5).clamp(0., 1.);
    let mut dot = 0x0f2238u32.to_le_bytes();
    for (c, fg) in dot[..3].iter_mut().zip(0xffb020u32.to_le_bytes()) {
        *c = (*c as f32 + (fg as f32 - *c as f32) * inner).round() as u8;
    }
    dot[3] = (outer * 255.).round() as u8;
    let dst = base.to_le_bytes();
    let sa = dot[3] as f32 / 255.;
    let da = dst[3] as f32 / 255.;
    let oa = sa + da * (1. - sa);
    if oa <= 0. {
        return 0;
    }
    let mut out = [0u8; 4];
    for i in 0..3 {
        out[i] = ((dot[i] as f32 * sa + dst[i] as f32 * da * (1. - sa)) / oa).round() as u8;
    }
    out[3] = (oa * 255.).round() as u8;
    u32::from_le_bytes(out)
}
fn icon(n: i32) -> Result<HICON> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: n,
            biHeight: -n,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    unsafe {
        let color = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (n * n) as usize);
        let source = if crate::update::status().button().is_some() {
            badged
        } else {
            pixel
        };
        for y in 0..n {
            for x in 0..n {
                pixels[(y * n + x) as usize] =
                    u32::from_le_bytes(composite(source(n, x, y), [0; 4]));
            }
        }
        let clear = [0u8; 128 * 128 / 8];
        let mask = CreateBitmap(n, n, 1, 1, Some(clear.as_ptr().cast()));
        let result = CreateIconIndirect(&ICONINFO {
            fIcon: true.into(),
            hbmMask: mask,
            hbmColor: color,
            ..Default::default()
        });
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        Ok(result?)
    }
}

fn identity(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ID,
        ..Default::default()
    }
}

fn rect(hwnd: HWND) -> Option<RECT> {
    let id = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ID,
        ..Default::default()
    };
    unsafe { Shell_NotifyIconGetRect(&id).ok() }
}

fn dpi(monitor: HMONITOR) -> u32 {
    unsafe {
        let mut x = 0;
        let mut y = 0;
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_ok() {
            x
        } else {
            GetDpiForSystem()
        }
    }
}

fn tray_monitor(icon: Option<RECT>, taskbar: Option<HWND>) -> HMONITOR {
    unsafe {
        if let Some(r) = icon {
            MonitorFromRect(&r, MONITOR_DEFAULTTOPRIMARY)
        } else if let Some(hwnd) = taskbar {
            MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY)
        } else {
            MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
        }
    }
}

#[test]
fn missing_icon_follows_taskbar_then_primary() {
    unsafe {
        assert_eq!(
            tray_monitor(None, None),
            MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)
        );
        if let Ok(bar) = FindWindowW(w!("Shell_TrayWnd"), None) {
            assert_eq!(
                tray_monitor(None, Some(bar)),
                MonitorFromWindow(bar, MONITOR_DEFAULTTOPRIMARY)
            );
        }
    }
}

fn publish(hwnd: HWND) -> Result<()> {
    unsafe {
        let icon_rect = rect(hwnd);
        let bar = if icon_rect.is_none() {
            FindWindowW(w!("Shell_TrayWnd"), None).ok()
        } else {
            None
        };
        let scale = dpi(tray_monitor(icon_rect, bar));
        let mut data = identity(hwnd);
        data.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP;
        data.uCallbackMessage = CALLBACK;
        let status = crate::update::status();
        let tip = if status.notice.starts_with("Updated to ")
            || status.notice.starts_with("Update failed")
        {
            format!("Screenz - {}", status.notice)
        } else if let Some(btn) = status.button() {
            format!("Screenz - {btn}")
        } else {
            "Screenz".into()
        };
        let wide: Vec<u16> = tip.encode_utf16().take(data.szTip.len() - 1).collect();
        data.szTip[..wide.len()].copy_from_slice(&wide);
        data.hIcon = icon(GetSystemMetricsForDpi(SM_CXSMICON, scale).clamp(16, 128))?;
        let ok = Shell_NotifyIconW(NIM_MODIFY, &data).as_bool()
            || Shell_NotifyIconW(NIM_ADD, &data).as_bool();
        let _ = DestroyIcon(data.hIcon);
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if !ok || !Shell_NotifyIconW(NIM_SETVERSION, &data).as_bool() {
            return Err("Explorer did not accept the Screenz icon".into());
        }
        Ok(())
    }
}

pub fn notify(hwnd: HWND, text: &str) {
    #[cfg(test)]
    {
        let _ = (hwnd, text);
    }
    #[cfg(not(test))]
    unsafe {
        if OWNER.load(Ordering::Acquire).is_null() {
            return;
        }
        let mut data = identity(hwnd);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_NONE | NIIF_NOSOUND;
        let title: Vec<u16> = "Screenz"
            .encode_utf16()
            .take(data.szInfoTitle.len() - 1)
            .collect();
        data.szInfoTitle[..title.len()].copy_from_slice(&title);
        let body: Vec<u16> = text.encode_utf16().take(data.szInfo.len() - 1).collect();
        data.szInfo[..body.len()].copy_from_slice(&body);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

pub fn remove() {
    let hwnd = OWNER.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !hwnd.is_null() {
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &identity(HWND(hwnd)));
        }
    }
}

pub struct Tray {
    hwnd: HWND,
    retry: Option<Instant>,
    menu: Option<menu::Popup>,
}
impl Tray {
    pub fn new(hwnd: HWND) -> Self {
        OWNER.store(hwnd.0, Ordering::Release);
        let mut tray = Self {
            hwnd,
            retry: None,
            menu: None,
        };
        tray.refresh(true);
        tray
    }
    pub fn refresh(&mut self, dirty: bool) {
        if dirty || self.retry.is_some_and(|t| Instant::now() >= t) {
            self.menu = None;
            self.retry = publish(self.hwnd).err().map(|e| {
                crate::log::recovered(format!("tray: {e}"));
                Instant::now() + Duration::from_secs(3)
            });
        }
    }
    pub fn open(&mut self, point: Point, hotkey: &str) {
        self.menu = None;
        let point = if point == (-1, -1) {
            rect(self.hwnd).map_or(point, |r| (r.left, r.top))
        } else {
            point
        };
        match menu::Popup::new(point, hotkey) {
            Ok(p) => self.menu = Some(p),
            Err(e) => crate::log::recovered(format!("tray menu: {e}")),
        }
    }
    pub fn dismiss(&mut self) {
        self.menu = None;
    }
    pub fn choice(&mut self) -> Option<menu::Action> {
        let popup = self.menu.as_ref()?;
        if !popup.done() {
            return None;
        }
        self.menu.take()?.choice()
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        remove();
    }
}

pub use menu::Action;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colors_survive_tray_scaling() {
        for (n, cyan_y, green_y) in [(16, 3, 12), (20, 4, 15), (24, 5, 18), (32, 8, 23)] {
            assert_eq!(pixel(n, 0, 0), 0);
            assert_eq!(pixel(n, n / 2, cyan_y), 0xff5cbcde);
            assert_eq!(pixel(n, n / 2, green_y), 0xff78ac19);
            assert!((0..n).any(|x| pixel(n, x, n / 2) == 0xfff2f7ff));
            assert_eq!(pixel(n, n / 2, if n == 32 { 1 } else { 0 }), 0xff487bb5);
            unsafe {
                DestroyIcon(icon(n).unwrap()).unwrap();
            }
        }
    }
    #[test]
    fn shell_callbacks_check_id_and_signed_coordinates() {
        let message = |m: u32| callback(WPARAM(0x0012fff0), LPARAM(((ID << 16) | m) as isize));
        assert!(matches!(message(WM_LBUTTONUP), Some(Event::History)));
        assert!(matches!(message(NIN_SELECT), Some(Event::History)));
        assert!(matches!(message(NIN_SELECT | 1), Some(Event::History)));
        assert!(matches!(
            message(WM_CONTEXTMENU),
            Some(Event::TrayMenu((-16, 18)))
        ));
        assert!(callback(WPARAM(0), LPARAM(NIN_SELECT as isize)).is_none());
    }
}
#[cfg(test)]
pub(super) fn assert_icon(hwnd: HWND, exists: bool) {
    assert_eq!(rect(hwnd).is_some(), exists, "tray icon presence");
}

#[cfg(test)]
mod hardware {
    use super::*;
    use windows::Win32::System::{ProcessStatus::*, Threading::*};
    fn usage() -> (u64, usize, usize) {
        unsafe {
            let handle = GetCurrentProcess();
            let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
            GetProcessMemoryInfo(
                handle,
                (&raw mut memory).cast(),
                size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            )
            .unwrap();
            let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
            GetProcessTimes(handle, &mut start, &mut end, &mut kernel, &mut user).unwrap();
            let ticks =
                |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
            (
                ticks(kernel) + ticks(user),
                memory.WorkingSetSize / 1024,
                memory.PrivateUsage / 1024,
            )
        }
    }

    fn idle(app: &mut crate::App, phase: &str) -> Result<()> {
        app.pump
            .run_for(&mut app.engine, Duration::from_millis(500))?;
        let now = Instant::now();
        let before = usage();
        for _ in 0..4 {
            app.pump.run_for(&mut app.engine, Duration::from_secs(1))?;
            while app.tab.idle_event()?.is_some() {}
        }
        let (cpu, working, private) = usage();
        println!(
            "{phase}: working KiB={working}, private KiB={private}, CPU ms={:.3}, elapsed s={:.2}",
            (cpu - before.0) as f64 / 10000.,
            now.elapsed().as_secs_f64()
        );
        Ok(())
    }

    #[test]
    #[ignore = "temporary tray icon, warm duplication and idle measurements"]
    fn explorer_readdition_and_idle_cost() -> Result<()> {
        screenz_win::enable_per_monitor_dpi_v2()?;
        let mut app = crate::App::new(screenz_win::QpcClock::new()?, true)?;
        assert!(
            app.pump
                .run_until(&mut app.engine, Duration::from_secs(8), |e| e
                    .all_displays_ready())?
        );
        app.prepare(false)?;
        let hwnd = app.tab.hwnd;
        idle(&mut app, "before")?;
        app.tab.add_tray();
        assert_icon(hwnd, true);
        unsafe {
            assert!(Shell_NotifyIconW(NIM_DELETE, &identity(hwnd)).as_bool());
            assert_icon(hwnd, false);
            let message = RegisterWindowMessageW(w!("TaskbarCreated"));
            assert_ne!(message, 0);
            SendMessageW(hwnd, message, None, None);
        }
        while app.tab.idle_event()?.is_some() {}
        assert_icon(hwnd, true);
        idle(&mut app, "after")?;
        app.tab.remove_tray();
        assert_icon(hwnd, false);
        Ok(())
    }
}

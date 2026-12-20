use std::time::{Duration, Instant};

use screenz_core::{Bgra8Image, Rect};
use screenz_win::{
    CaptureEngine, CaptureEvent, CaptureStatus, DisplayRotation, DisplaySummary, EngineConfig,
    MessagePump, ReadbackStatus, WgcCapture, enumerate_monitors,
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, RECT},
    Graphics::{
        Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
        Gdi::{
            HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, MonitorFromRect,
            MonitorFromWindow,
        },
    },
    System::Console::GetConsoleWindow,
    UI::{
        HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{
            EnumWindows, GetForegroundWindow, GetWindowDisplayAffinity, GetWindowRect,
            GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindow, IsWindowVisible,
        },
    },
};
use windows::core::BOOL;

pub struct Captured {
    pub image: Bgra8Image,
    pub scale: f64,
    pub origin: Option<[i32; 2]>,
    pub source: String,
    pub preserve_premul_alpha: bool,
}

pub struct WindowMatch {
    pub hwnd: HWND,
    pub title: String,
    pub match_count: usize,
}

fn round_scale(dpi: u32) -> f64 {
    let raw = f64::from(dpi.max(96)) / 96.0;
    (raw * 100.0).round() / 100.0
}

fn monitor_scale(hmonitor: HMONITOR) -> f64 {
    let mut x = 96u32;
    let mut y = 96u32;
    if unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok() && x >= 96 {
        round_scale(x)
    } else {
        1.0
    }
}

fn window_title(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..copied as usize])
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    }
    .is_ok();
    ok && cloaked != 0
}

struct WindowSearch {
    needle: String,
    own_console: HWND,
    first: Option<(HWND, String)>,
    match_count: usize,
    minimized_match: Option<String>,
}

unsafe extern "system" fn enum_window_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let search = unsafe { &mut *(lparam.0 as *mut WindowSearch) };
    if !search.own_console.0.is_null() && hwnd == search.own_console {
        return BOOL(1);
    }
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    if is_cloaked(hwnd) {
        return BOOL(1);
    }
    let title = window_title(hwnd);
    if title.is_empty() {
        return BOOL(1);
    }
    if title.to_lowercase().contains(&search.needle) {
        if unsafe { IsIconic(hwnd) }.as_bool() {
            if search.minimized_match.is_none() {
                search.minimized_match = Some(title);
            }
            return BOOL(1);
        }
        search.match_count += 1;
        if search.first.is_none() {
            search.first = Some((hwnd, title));
        }
    }
    BOOL(1)
}

pub fn find_window_by_title(title_part: &str) -> Result<WindowMatch, String> {
    if title_part.is_empty() {
        return Err("Window title filter cannot be empty.".into());
    }
    let own_console = unsafe { GetConsoleWindow() };
    let mut search = WindowSearch {
        needle: title_part.to_lowercase(),
        own_console,
        first: None,
        match_count: 0,
        minimized_match: None,
    };
    let _ = unsafe { EnumWindows(Some(enum_window_cb), LPARAM((&raw mut search) as isize)) };
    if let Some((hwnd, title)) = search.first {
        return Ok(WindowMatch {
            hwnd,
            title,
            match_count: search.match_count,
        });
    }
    if let Some(title) = search.minimized_match {
        return Err(format!(
            "Matching window '{title}' is minimized and cannot be captured without restoring it."
        ));
    }
    Err(format!("No visible window matched title '{title_part}'."))
}

pub fn active_window() -> Result<HWND, String> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err("No active foreground window is available.".into());
    }
    Ok(hwnd)
}

pub fn parse_hwnd(raw: &str) -> Result<HWND, String> {
    let trimmed = raw.trim();
    let val = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        usize::from_str_radix(hex, 16)
    } else {
        trimmed.parse::<usize>()
    }
    .map_err(|_| format!("Invalid window handle '{raw}'. Expected a decimal or 0x hex integer."))?;
    if val == 0 {
        return Err("Window handle cannot be zero.".into());
    }
    Ok(HWND(val as *mut core::ffi::c_void))
}

fn trim_dwm_shadow(hwnd: HWND, image: Bgra8Image) -> (Bgra8Image, Option<[i32; 2]>) {
    let mut win_rect = RECT::default();
    let mut ext_rect = RECT::default();
    let got_win = unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_ok();
    let got_ext = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut ext_rect).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    let fallback_origin = if got_win {
        Some([win_rect.left, win_rect.top])
    } else if got_ext {
        Some([ext_rect.left, ext_rect.top])
    } else {
        None
    };
    if !got_ext {
        return (image, fallback_origin);
    }
    let ext_w = ext_rect.right - ext_rect.left;
    let ext_h = ext_rect.bottom - ext_rect.top;
    if ext_w <= 0 || ext_h <= 0 {
        return (image, fallback_origin);
    }
    if got_win {
        let win_w = win_rect.right - win_rect.left;
        let win_h = win_rect.bottom - win_rect.top;
        if win_w > 0 && win_h > 0 && image.width() == win_w as u32 && image.height() == win_h as u32
        {
            let left = ext_rect.left - win_rect.left;
            let top = ext_rect.top - win_rect.top;
            let right = ext_rect.right - win_rect.left;
            let bottom = ext_rect.bottom - win_rect.top;
            if left >= 0 && top >= 0 && right <= win_w && bottom <= win_h {
                if left == 0 && top == 0 && right == win_w && bottom == win_h {
                    return (image, Some([ext_rect.left, ext_rect.top]));
                }
                let crop = Rect::new(left, top, ext_w as u32, ext_h as u32);
                if let Some(cropped) = crop_image(&image, crop) {
                    return (cropped, Some([ext_rect.left, ext_rect.top]));
                }
            }
        }
    }
    if image.width() == ext_w as u32 && image.height() == ext_h as u32 {
        return (image, Some([ext_rect.left, ext_rect.top]));
    }
    (image, fallback_origin)
}

fn crop_image(src: &Bgra8Image, rect: Rect) -> Option<Bgra8Image> {
    if rect.is_empty() || rect.x < 0 || rect.y < 0 {
        return None;
    }
    let x = rect.x as u32;
    let y = rect.y as u32;
    if x.checked_add(rect.width)? > src.width() || y.checked_add(rect.height)? > src.height() {
        return None;
    }
    let mut dst = Bgra8Image::new_zeroed(rect.width, rect.height).ok()?;
    let dst_stride = dst.stride() as usize;
    let row_bytes = (rect.width as usize) * 4;
    let x_bytes = (x as usize) * 4;
    for row in 0..rect.height {
        let s = &src.row(y + row)[x_bytes..x_bytes + row_bytes];
        let dst_off = (row as usize) * dst_stride;
        dst.pixels_mut()[dst_off..dst_off + row_bytes].copy_from_slice(s);
    }
    Some(dst)
}

pub fn capture_window(hwnd: HWND) -> Result<Captured, String> {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err("Target window does not exist.".into());
    }
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return Err(
            "Target window is minimized and cannot be captured without restoring it.".into(),
        );
    }
    let mut affinity = 0u32;
    if unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok() && affinity != 0 {
        return Err(
            "Target window is protected against screen capture (display affinity is set).".into(),
        );
    }
    let monitors = enumerate_monitors().map_err(|e| format!("Cannot enumerate displays: {e}"))?;
    if monitors.is_empty() {
        return Err("No active displays are available.".into());
    }
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let adapter_luid = monitors
        .iter()
        .find(|m| m.hmonitor() == hmon)
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .unwrap_or(&monitors[0])
        .adapter_luid;

    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi >= 96 {
        round_scale(dpi)
    } else {
        monitor_scale(hmon)
    };
    let title = window_title(hwnd);
    let source = if title.is_empty() {
        format!("hwnd 0x{:x}", hwnd.0 as usize)
    } else {
        title
    };

    // Pass cursor_capture = Some(false) so WGC disables cursor compositing (Windows 10 2004+).
    let session = WgcCapture::start_for_window(adapter_luid, hwnd, true, Some(false)).map_err(
        |e| {
            format!(
                "Cannot start window capture (the window may be elevated, protected, or have an empty surface): {e}"
            )
        },
    )?;
    let frame = session
        .wait_next_frame(Duration::from_secs(2))
        .map_err(|e| format!("Window capture did not produce a frame in time: {e}"))?;
    let raw = session
        .read_frame(&frame)
        .map_err(|e| format!("Cannot read captured window pixels: {e}"))?;
    drop(frame);
    drop(session);
    let (image, origin) = trim_dwm_shadow(hwnd, raw);
    Ok(Captured {
        image,
        scale,
        origin,
        source,
        preserve_premul_alpha: true,
    })
}

fn sorted_displays(mut displays: Vec<DisplaySummary>) -> Vec<DisplaySummary> {
    displays.sort_by(|a, b| {
        b.is_primary
            .cmp(&a.is_primary)
            .then_with(|| a.bounds.x.cmp(&b.bounds.x))
            .then_with(|| a.bounds.y.cmp(&b.bounds.y))
            .then_with(|| a.device_name.cmp(&b.device_name))
    });
    displays
}

fn start_engine() -> Result<(CaptureEngine, MessagePump, Vec<DisplaySummary>), String> {
    let mut engine = CaptureEngine::new(EngineConfig::default())
        .map_err(|e| format!("Cannot start capture engine: {e}"))?;
    let mut pump = MessagePump::new().map_err(|e| format!("Cannot start message pump: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !engine.all_displays_ready() {
        if Instant::now() >= deadline {
            break;
        }
        pump.step(&mut engine, Duration::from_millis(10))
            .map_err(|e| format!("Message pump failed while preparing displays: {e}"))?;
    }
    let displays = sorted_displays(engine.displays());
    if displays.is_empty() {
        return Err("No displays are ready for capture.".into());
    }
    Ok((engine, pump, displays))
}

/// Rotates a raw DXGI scanout frame into an upright desktop image matching `bounds`.
pub fn orient_display_image(
    raw: Bgra8Image,
    rotation: DisplayRotation,
    bounds: Rect,
) -> Result<Bgra8Image, String> {
    if !rotation.is_rotated() && raw.width() == bounds.width && raw.height() == bounds.height {
        return Ok(raw);
    }
    let expected = rotation.unrotated_dimensions(bounds.width, bounds.height);
    if (raw.width(), raw.height()) != expected {
        return Err(format!(
            "Captured display surface {}x{} does not match expected scanout size {}x{} for desktop {}x{}.",
            raw.width(),
            raw.height(),
            expected.0,
            expected.1,
            bounds.width,
            bounds.height
        ));
    }
    let mut dst = Bgra8Image::new_zeroed(bounds.width, bounds.height)
        .map_err(|e| format!("Cannot allocate upright display image: {e}"))?;
    rotation.rotate_region_into(|sy| raw.row(sy), raw.width(), raw.height(), &mut dst, true);
    Ok(dst)
}

fn capture_display_image(
    engine: &mut CaptureEngine,
    pump: &mut MessagePump,
    display: &DisplaySummary,
) -> Result<Bgra8Image, String> {
    let device_name = &display.device_name;
    let outcome = engine
        .trigger(device_name)
        .map_err(|e| format!("Cannot trigger capture on display '{device_name}': {e}"))?;
    let id = outcome.id();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut readback_started = false;
    let res = loop {
        while let Some(ev) = engine.poll_event() {
            if let CaptureEvent::Failed { capture_id, error } = ev
                && capture_id == id
            {
                let _ = engine.end_capture(id);
                return Err(format!(
                    "Capture failed on display '{device_name}': {error}"
                ));
            }
        }
        match engine
            .capture_status(id)
            .map_err(|e| format!("Capture failed on display '{device_name}': {e}"))?
        {
            CaptureStatus::Pending => {}
            CaptureStatus::Frozen {
                readback: ReadbackStatus::NotStarted,
                ..
            } => {
                if !readback_started {
                    engine
                        .start_readback(id)
                        .map_err(|e| format!("Cannot start pixel readback: {e}"))?;
                    readback_started = true;
                }
            }
            CaptureStatus::Frozen {
                readback: ReadbackStatus::InFlight,
                ..
            } => {}
            CaptureStatus::Frozen {
                readback: ReadbackStatus::Ready,
                ..
            } => {
                let image = engine
                    .pixels(id)
                    .map_err(|e| format!("Cannot access captured pixels: {e}"))?
                    .clone();
                break Ok(image);
            }
        }
        if Instant::now() >= deadline {
            break Err(format!("Timed out capturing display '{device_name}'."));
        }
        pump.step(engine, Duration::from_millis(8))
            .map_err(|e| format!("Message pump failed during capture: {e}"))?;
    };
    let _ = engine.end_capture(id);
    let raw = res?;
    orient_display_image(raw, display.rotation, display.bounds)
}

pub fn capture_monitor(index_1based: usize) -> Result<Captured, String> {
    if index_1based == 0 {
        return Err("Monitor index must be 1 or greater.".into());
    }
    let (mut engine, mut pump, displays) = start_engine()?;
    let display = displays
        .get(index_1based - 1)
        .ok_or_else(|| {
            format!(
                "Monitor {index_1based} was not found. Available monitors: 1..={}.",
                displays.len()
            )
        })?
        .clone();
    let bounds = display.bounds;
    let image = capture_display_image(&mut engine, &mut pump, &display)?;
    let r = RECT {
        left: bounds.x,
        top: bounds.y,
        right: bounds.right(),
        bottom: bounds.bottom(),
    };
    let hmon = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
    Ok(Captured {
        image,
        scale: monitor_scale(hmon),
        origin: Some([bounds.x, bounds.y]),
        source: format!("monitor {index_1based}"),
        preserve_premul_alpha: false,
    })
}

pub fn parse_region(raw: &str) -> Result<Rect, String> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(format!(
            "Invalid region '{raw}'. Expected x,y,w,h (for example 100,100,800,600)."
        ));
    }
    let x = parts[0]
        .parse::<i32>()
        .map_err(|_| format!("Invalid region x coordinate '{}'.", parts[0]))?;
    let y = parts[1]
        .parse::<i32>()
        .map_err(|_| format!("Invalid region y coordinate '{}'.", parts[1]))?;
    let w = parts[2]
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0 && v <= 16384)
        .ok_or_else(|| format!("Invalid region width '{}'. Must be 1..=16384.", parts[2]))?;
    let h = parts[3]
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0 && v <= 16384)
        .ok_or_else(|| format!("Invalid region height '{}'. Must be 1..=16384.", parts[3]))?;
    Ok(Rect::new(x, y, w, h))
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let left = a.x.max(b.x);
    let top = a.y.max(b.y);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    if right > left && bottom > top {
        Some(Rect::new(
            left,
            top,
            (right - left) as u32,
            (bottom - top) as u32,
        ))
    } else {
        None
    }
}

/// Copies the intersection of `region` and `display_bounds` from an upright display image `full`
/// into `canvas` using saturating bounds math.
pub fn blit_region_slice(
    canvas: &mut Bgra8Image,
    region: Rect,
    display_bounds: Rect,
    full: &Bgra8Image,
) {
    let Some(hit) = intersect(region, display_bounds) else {
        return;
    };
    let Ok(src_x) = usize::try_from(hit.x.saturating_sub(display_bounds.x)) else {
        return;
    };
    let Ok(src_y) = u32::try_from(hit.y.saturating_sub(display_bounds.y)) else {
        return;
    };
    let Ok(dst_x) = usize::try_from(hit.x.saturating_sub(region.x)) else {
        return;
    };
    let Ok(dst_y) = u32::try_from(hit.y.saturating_sub(region.y)) else {
        return;
    };
    let copy_w = (hit.width as usize)
        .min((full.width() as usize).saturating_sub(src_x))
        .min((canvas.width() as usize).saturating_sub(dst_x));
    let copy_h = hit
        .height
        .min(full.height().saturating_sub(src_y))
        .min(canvas.height().saturating_sub(dst_y));
    if copy_w == 0 || copy_h == 0 {
        return;
    }
    let canvas_stride = canvas.stride() as usize;
    for row in 0..copy_h {
        let s = &full.row(src_y + row)[src_x * 4..(src_x + copy_w) * 4];
        let dst_off = ((dst_y + row) as usize) * canvas_stride + dst_x * 4;
        canvas.pixels_mut()[dst_off..dst_off + copy_w * 4].copy_from_slice(s);
    }
}

pub fn capture_region(region: Rect) -> Result<Captured, String> {
    let (mut engine, mut pump, displays) = start_engine()?;
    let intersecting: Vec<DisplaySummary> = displays
        .into_iter()
        .filter(|d| intersect(region, d.bounds).is_some())
        .collect();
    if intersecting.is_empty() {
        return Err(format!(
            "Region {},{},{}x{} does not intersect any display.",
            region.x, region.y, region.width, region.height
        ));
    }
    let mut canvas = Bgra8Image::new_zeroed(region.width, region.height)
        .map_err(|e| format!("Cannot allocate region image: {e}"))?;
    for display in &intersecting {
        let full = capture_display_image(&mut engine, &mut pump, display)?;
        blit_region_slice(&mut canvas, region, display.bounds, &full);
    }
    let center = POINT {
        x: region.x.saturating_add((region.width / 2) as i32),
        y: region.y.saturating_add((region.height / 2) as i32),
    };
    let hmon = unsafe { MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST) };
    Ok(Captured {
        image: canvas,
        scale: monitor_scale(hmon),
        origin: Some([region.x, region.y]),
        source: format!(
            "region {},{},{},{}",
            region.x, region.y, region.width, region.height
        ),
        preserve_premul_alpha: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Foundation::WPARAM,
        Graphics::{
            Dwm::{DWMWA_CLOAK, DwmSetWindowAttribute},
            Gdi::{BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT},
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PM_REMOVE,
            PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, ShowWindow,
            TranslateMessage, WDA_MONITOR, WINDOW_EX_STYLE, WM_PAINT, WNDCLASSW,
            WS_OVERLAPPEDWINDOW, WS_POPUP,
        },
    };
    use windows::core::{HSTRING, PCWSTR, w};

    #[test]
    fn parses_valid_and_invalid_hwnd_and_region() {
        assert_eq!(parse_hwnd("12345").unwrap().0 as usize, 12345);
        assert_eq!(parse_hwnd("0x1a2b").unwrap().0 as usize, 0x1a2b);
        assert!(parse_hwnd("0").is_err());
        assert!(parse_hwnd("notanumber").is_err());

        assert_eq!(
            parse_region("-10,20,300,400").unwrap(),
            Rect::new(-10, 20, 300, 400)
        );
        assert!(parse_region("10,20,0,400").is_err());
        assert!(parse_region("10,20,300").is_err());
    }

    #[test]
    fn rotated_display_orient_and_region_blit_match_upright_for_90_180_270() {
        // Upright desktop of size 4x6 at offset (100, 50) with unique pixel [dx, dy, 0x77, 0xff].
        let (dw, dh) = (4u32, 6u32);
        let bounds = Rect::new(100, 50, dw, dh);
        let expected_px = |dx: u32, dy: u32| [dx as u8, dy as u8, 0x77, 0xff];

        for rotation in [
            DisplayRotation::Rotate90,
            DisplayRotation::Rotate180,
            DisplayRotation::Rotate270,
        ] {
            let (sw, sh) = rotation.unrotated_dimensions(dw, dh);
            let mut raw = Bgra8Image::new_zeroed(sw, sh).unwrap();
            let stride = raw.stride() as usize;
            // Populate raw scanout frame using DisplayRotation::to_scanout_rect for each desktop pixel.
            for dy in 0..dh {
                for dx in 0..dw {
                    let s = rotation
                        .to_scanout_rect(Rect::new(dx as i32, dy as i32, 1, 1), (dw, dh))
                        .unwrap();
                    let off = (s.y as usize) * stride + (s.x as usize) * 4;
                    raw.pixels_mut()[off..off + 4].copy_from_slice(&expected_px(dx, dy));
                }
            }

            let upright = orient_display_image(raw, rotation, bounds).unwrap();
            assert_eq!((upright.width(), upright.height()), (dw, dh));
            for dy in 0..dh {
                for dx in 0..dw {
                    let off = (dx as usize) * 4;
                    assert_eq!(
                        &upright.row(dy)[off..off + 4],
                        &expected_px(dx, dy),
                        "mismatch for {rotation:?} at ({dx},{dy})"
                    );
                }
            }

            // Region partially overhanging outside the display bounds must never underflow/panic.
            let region = Rect::new(101, 52, 5, 5);
            let mut canvas = Bgra8Image::new_zeroed(region.width, region.height).unwrap();
            blit_region_slice(&mut canvas, region, bounds, &upright);
            for ry in 0..4u32 {
                for rx in 0..3u32 {
                    let off = (rx as usize) * 4;
                    assert_eq!(
                        &canvas.row(ry)[off..off + 4],
                        &expected_px(rx + 1, ry + 2),
                        "region blit mismatch for {rotation:?} at ({rx},{ry})"
                    );
                }
            }
            // Out-of-bounds overhang stays zeroed.
            assert_eq!(&canvas.row(0)[12..16], &[0, 0, 0, 0]);
        }
    }

    unsafe extern "system" fn test_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            let _ =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc) };
            // Solid RGB(30, 140, 210) -> COLORREF 0x00D28C1E -> BGRA [210, 140, 30, 255]
            let brush =
                unsafe { CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00D2_8C1E)) };
            let _ = unsafe { FillRect(hdc, &rc, brush) };
            let _ = unsafe { DeleteObject(brush.into()) };
            let _ = unsafe { EndPaint(hwnd, &ps) };
            return windows::Win32::Foundation::LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_cloaked_test_window(
        class_name: PCWSTR,
        title: &str,
        style: windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE,
        w: i32,
        h: i32,
    ) -> HWND {
        let hinst = unsafe { GetModuleHandleW(None).unwrap() };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(test_wndproc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                &HSTRING::from(title),
                style,
                80,
                80,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap()
        };
        let cloak: u32 = 1;
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK,
                (&raw const cloak).cast(),
                size_of::<u32>() as u32,
            )
            .unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let mut msg = Default::default();
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        hwnd
    }

    fn keep_mta_alive_for_test() {
        static COOKIE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let _ = COOKIE.get_or_init(|| {
            let cookie = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() }
                .expect("CoIncrementMTAUsage");
            cookie.0 as usize
        });
    }

    #[test]
    fn captures_cloaked_test_owned_window_by_hwnd_and_title_skips_cloaked() {
        keep_mta_alive_for_test();
        let _ = screenz_win::enable_per_monitor_dpi_v2();
        let title = format!("ScreenzCliTestWindow-{}", std::process::id());
        let hwnd =
            create_cloaked_test_window(w!("ScreenzCliTestWinClass"), &title, WS_POPUP, 160, 100);

        // --window must skip cloaked windows (B5), while --hwnd can still capture them.
        assert!(
            find_window_by_title(&title).is_err(),
            "cloaked window must be skipped by --window title search"
        );

        let captured = capture_window(hwnd).unwrap();
        assert_eq!(captured.image.width(), 160);
        assert_eq!(captured.image.height(), 100);
        assert_eq!(captured.origin, Some([80, 80]));
        assert_eq!(captured.source, title);
        assert!(captured.preserve_premul_alpha);
        let mid = captured.image.row(50);
        let px = &mid[80 * 4..80 * 4 + 4];
        assert_eq!((px[0], px[1], px[2]), (210, 140, 30));

        // B3: protected window (WDA_MONITOR) must return an error instead of black PNG.
        unsafe {
            SetWindowDisplayAffinity(hwnd, WDA_MONITOR).unwrap();
        }
        let protected_err = capture_window(hwnd).err().unwrap();
        assert!(
            protected_err.to_lowercase().contains("protected"),
            "unexpected error: {protected_err}"
        );

        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn captures_cloaked_overlapped_window_and_encodes_clean_png() {
        keep_mta_alive_for_test();
        let _ = screenz_win::enable_per_monitor_dpi_v2();
        let title = format!("ScreenzCliOverlapped-{}", std::process::id());
        let hwnd = create_cloaked_test_window(
            w!("ScreenzCliTestOverlappedClass"),
            &title,
            WS_OVERLAPPEDWINDOW,
            260,
            180,
        );
        let captured = capture_window(hwnd).unwrap();
        let png = crate::png::encode_png(&captured.image, captured.preserve_premul_alpha).unwrap();
        let decoded = crate::png::decode_png_bgra(&png).unwrap();
        assert_eq!(decoded.width(), captured.image.width());
        assert_eq!(decoded.height(), captured.image.height());
        // If WGC produced transparent rounded-corner pixels alongside opaque interior pixels,
        // PNG color type must be RGBA (6) and corner alpha must be preserved (not flattened to opaque).
        if crate::png::has_meaningful_alpha(&captured.image) {
            assert_eq!(png[25], 6);
            assert_eq!(decoded.row(0)[3], captured.image.row(0)[3]);
            assert!(decoded.row(0)[3] < 255);
        }
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

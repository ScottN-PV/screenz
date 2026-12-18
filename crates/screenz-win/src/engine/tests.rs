//! Tests on the real displays of this machine. They keep every frame in memory and never print
//! pixel values.

use core::cell::Cell;
use core::ffi::c_void;
use std::sync::{Mutex, MutexGuard, Once, PoisonError};
use std::time::{Duration, Instant};

use screenz_core::{Bgra8Image, Rect};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, HDC, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW,
    RedrawWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, IsWindow, IsWindowVisible,
    LWA_ALPHA, PostMessageW, PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, ShowWindow, WM_APP, WM_CLOSE, WM_DISPLAYCHANGE, WM_ERASEBKGND,
    WM_MOUSEMOVE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP, WindowFromPoint,
};
use windows::core::w;

use super::*;
use crate::core::{FrozenFrameInfo, ReadbackStatus, ReadbackTiming};
use crate::overlay::{OverlayReveal, OverlaySurface};
use crate::system_events::current_hinstance;
use crate::{DisplayRotation, MessagePump, PumpStatus, QpcClock, enable_per_monitor_dpi_v2};

const WARM_UP_TIMEOUT: Duration = Duration::from_secs(10);
const EVENT_TIMEOUT: Duration = Duration::from_secs(3);
/// Time for the compositor to put a window change on the screen: a few frames at 60 Hz.
const COMPOSE_TIME: Duration = Duration::from_millis(250);

/// Desktop Duplication sessions share the active displays, so hardware tests run one at a time.
static HARDWARE: Mutex<()> = Mutex::new(());

fn hardware() -> MutexGuard<'static, ()> {
    static DPI: Once = Once::new();
    DPI.call_once(|| {
        // Without this the window coordinates below would be scaled by the display factor.
        let _ = enable_per_monitor_dpi_v2();
    });
    HARDWARE.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Rig {
    engine: CaptureEngine,
    pump: MessagePump,
}

impl Rig {
    fn cold(config: EngineConfig) -> Self {
        Self {
            engine: CaptureEngine::new(config).expect("engine"),
            pump: MessagePump::new().expect("pump"),
        }
    }

    fn warm() -> Self {
        let mut rig = Self::cold(EngineConfig::default());
        let ready = rig
            .pump
            .run_until(&mut rig.engine, WARM_UP_TIMEOUT, |engine| {
                !engine.displays().is_empty() && engine.all_displays_ready()
            })
            .expect("pump");
        assert!(
            ready,
            "displays did not become ready: {:?}",
            rig.engine.displays()
        );
        rig
    }

    fn run_for(&mut self, duration: Duration) {
        self.pump.run_for(&mut self.engine, duration).expect("pump");
    }

    fn next_event(&mut self) -> Option<CaptureEvent> {
        let mut event = None;
        self.pump
            .run_until(&mut self.engine, EVENT_TIMEOUT, |engine| {
                event = engine.poll_event();
                event.is_some()
            })
            .expect("pump");
        event
    }

    fn expect_readback(&mut self, id: CaptureId) -> ReadbackTiming {
        match self.next_event() {
            Some(CaptureEvent::ReadbackReady { capture_id, timing }) if capture_id == id => timing,
            other => panic!("expected ReadbackReady for {id}, got {other:?}"),
        }
    }

    fn frozen(&mut self, device_name: &str) -> (CaptureId, FrozenFrameInfo) {
        match self.engine.trigger(device_name).expect("trigger") {
            TriggerOutcome::Frozen { id, info } => (id, info),
            TriggerOutcome::Pending { id } => panic!("capture {id} is pending on a warm display"),
        }
    }

    /// Primary display used by the live display tests.
    fn display_one(&self) -> DisplaySummary {
        self.engine
            .displays()
            .into_iter()
            .find(|d| d.device_name.eq_ignore_ascii_case(DISPLAY_ONE))
            .unwrap_or_else(|| panic!("no display is named {DISPLAY_ONE}"))
    }

    /// An overlay of the product configuration in the corner of a display. The small window
    /// without focus stands in for the full-display overlay.
    fn corner_overlay(&mut self, display: &DisplaySummary) -> (OverlayId, HWND) {
        let overlay = self
            .engine
            .create_overlay(
                &display.device_name,
                OverlayConfig {
                    bounds_override: Some(corner_of(display)),
                    ..OverlayConfig::default()
                },
            )
            .expect("overlay");
        let hwnd = self
            .engine
            .overlay_hwnd(overlay)
            .expect("overlay")
            .expect("a window overlay has a window");
        (overlay, hwnd)
    }

    fn session_opens(&self) -> Vec<(String, u64)> {
        self.engine
            .displays()
            .into_iter()
            .map(|d| (d.device_name, d.session_opens))
            .collect()
    }
}

const DISPLAY_ONE: &str = r"\\.\DISPLAY1";
const OVERLAY_SIZE: u32 = 200;

fn corner_of(display: &DisplaySummary) -> Rect {
    Rect::new(
        display.bounds.x,
        display.bounds.y,
        OVERLAY_SIZE,
        OVERLAY_SIZE,
    )
}

/// True when both images hold the same pixels. Reports no pixel value.
fn same_pixels(a: &Bgra8Image, b: &Bgra8Image) -> bool {
    a.width() == b.width() && a.height() == b.height() && a.pixels() == b.pixels()
}

fn is_color(pixel: [u8; 4], bgr: [u8; 3]) -> bool {
    // The compositor can apply a color profile, so the match has a tolerance.
    pixel
        .iter()
        .zip(bgr)
        .all(|(&have, want)| have.abs_diff(want) <= 48)
}

thread_local! {
    static TEST_WINDOW_COLOR: Cell<u32> = const { Cell::new(0) };
}

unsafe extern "system" fn test_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        let mut rect = RECT::default();
        // SAFETY: For this message `wparam` is the device context of the window, valid for the
        // duration of the call. The brush is created and deleted here.
        unsafe {
            let _ = GetClientRect(hwnd, &mut rect);
            let brush = CreateSolidBrush(COLORREF(TEST_WINDOW_COLOR.get()));
            FillRect(HDC(wparam.0 as *mut c_void), &rect, brush);
            let _ = DeleteObject(brush.into());
        }
        return LRESULT(1);
    }
    // SAFETY: Forwards the unchanged arguments of this window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// A small window of one color in the top-left corner of a display. It takes no focus and no
/// input, and it is destroyed as soon as the test finishes.
struct ColorWindow {
    hwnd: HWND,
}

impl ColorWindow {
    const SIZE: i32 = 160;

    fn show(display: Rect, bgr: [u8; 3]) -> Self {
        static REGISTER: Once = Once::new();
        let class_name = w!("ScreenzEngineTestWindow");
        let hinstance = current_hinstance().expect("hinstance");
        REGISTER.call_once(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(test_window_proc),
                hInstance: hinstance,
                lpszClassName: class_name,
                ..Default::default()
            };
            // SAFETY: The class structure is valid and the procedure lives in this binary.
            unsafe { RegisterClassW(&class) };
        });
        Self::set_color_value(bgr);
        // SAFETY: Creates and shows a top-level window of this thread without activation.
        let hwnd = unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT,
                class_name,
                w!(""),
                WS_POPUP,
                display.x,
                display.y,
                Self::SIZE,
                Self::SIZE,
                None,
                None,
                Some(hinstance),
                None,
            )
            .expect("test window");
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).expect("opaque");
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            hwnd
        };
        let window = Self { hwnd };
        window.repaint();
        window
    }

    fn set_color_value(bgr: [u8; 3]) {
        // COLORREF is 0x00BBGGRR.
        TEST_WINDOW_COLOR
            .set(u32::from(bgr[2]) | (u32::from(bgr[1]) << 8) | (u32::from(bgr[0]) << 16));
    }

    fn set_color(&self, bgr: [u8; 3]) {
        Self::set_color_value(bgr);
        self.repaint();
    }

    fn repaint(&self) {
        // SAFETY: `hwnd` is a live window of this thread.
        unsafe {
            let _ = RedrawWindow(
                Some(self.hwnd),
                None,
                None,
                RDW_ERASE | RDW_INVALIDATE | RDW_UPDATENOW,
            );
        }
    }

    /// A pixel of the display that the window covers.
    const fn probe() -> (u32, u32) {
        ((Self::SIZE / 2) as u32, (Self::SIZE / 2) as u32)
    }
}

impl Drop for ColorWindow {
    fn drop(&mut self) {
        // SAFETY: `hwnd` is a live window of this thread.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

const MAGENTA_BGR: [u8; 3] = [255, 0, 255];
const GREEN_BGR: [u8; 3] = [0, 255, 0];

#[test]
fn warm_engine_opens_each_display_once_and_then_has_no_work() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    for display in rig.engine.displays() {
        assert!(
            display.session_open && display.has_valid_image,
            "{display:?}"
        );
        assert_eq!(display.session_opens, 1, "{display:?}");
        assert!(!display.capture_active);
    }

    let opens = rig.session_opens();
    rig.run_for(Duration::from_millis(300));
    assert_eq!(rig.session_opens(), opens);
    assert!(
        rig.engine.next_deadline().is_none(),
        "a warm engine without a capture must not ask for wake-ups"
    );
    let mut handles = Vec::new();
    rig.engine.wait_handles(&mut handles);
    assert!(handles.is_empty());
}

#[test]
fn trigger_freezes_at_once_and_the_readback_delivers_the_frame() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    for display in rig.engine.displays() {
        let (id, info) = rig.frozen(&display.device_name);
        assert_eq!(info.surface_size, display.surface_size);
        assert_eq!(
            rig.engine.capture_status(id).expect("status"),
            CaptureStatus::Frozen {
                readback: ReadbackStatus::NotStarted,
                gpu_texture: true,
            }
        );
        assert!(matches!(
            rig.engine.pixels(id),
            Err(WinError::ReadbackNotReady(_))
        ));

        rig.engine.start_readback(id).expect("start readback");
        let timing = rig.expect_readback(id);
        assert!(timing.copy_steps >= 1);
        let pixels = rig.engine.pixels(id).expect("pixels");
        assert_eq!((pixels.width(), pixels.height()), info.surface_size);
        let crop = rig.engine.crop(id, Rect::new(8, 8, 32, 16)).expect("crop");
        assert_eq!((crop.width(), crop.height()), (32, 16));

        rig.engine.end_capture(id).expect("end");
        assert!(rig.engine.pixels(id).is_err());
        assert!(matches!(
            rig.engine.end_capture(id),
            Err(WinError::CaptureEnded(_))
        ));
        assert!(rig.engine.displays().iter().all(|d| !d.capture_active));
    }
    assert!(rig.engine.poll_event().is_none());
}

#[test]
#[ignore = "needs a visible window on a real display"]
fn frozen_texture_keeps_its_pixels_while_the_desktop_changes() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let display = rig.display_one();
    let name = display.device_name.as_str();
    let probe_is_valid = display.rotation == DisplayRotation::Identity;
    let (px, py) = ColorWindow::probe();

    let window_shown = Instant::now();
    let window = ColorWindow::show(display.bounds, MAGENTA_BGR);
    rig.run_for(COMPOSE_TIME);

    let (id, _) = rig.frozen(name);
    let before = rig.engine.read_frozen_texture(id).expect("read frozen");
    if probe_is_valid {
        assert!(
            is_color(before.pixel(px, py), MAGENTA_BGR),
            "the frozen frame does not show the first color of the test window"
        );
    }

    // The desktop changes, and the calls that could touch the image of the display run.
    window.set_color(GREEN_BGR);
    rig.run_for(COMPOSE_TIME);
    let prewarm = rig.engine.prewarm(name).expect("prewarm");
    assert_eq!(
        prewarm.desktop_updates, 0,
        "prewarm must not acquire during a capture"
    );
    rig.run_for(Duration::from_millis(50));

    let after = rig
        .engine
        .read_frozen_texture(id)
        .expect("read frozen again");
    assert!(
        same_pixels(&before, &after),
        "the frozen texture changed while its capture was active"
    );

    // The CPU copy, queued only now, still holds the frozen image.
    rig.engine.start_readback(id).expect("start readback");
    rig.expect_readback(id);
    assert!(
        same_pixels(&before, rig.engine.pixels(id).expect("pixels")),
        "the CPU copy differs from the frozen texture"
    );
    rig.engine.end_capture(id).expect("end");

    // The next capture shows the change that happened during the first one.
    let (next, info) = rig.frozen(name);
    let current = rig.engine.read_frozen_texture(next).expect("read next");
    if probe_is_valid {
        assert!(
            is_color(current.pixel(px, py), GREEN_BGR),
            "the next capture does not show the second color of the test window"
        );
        assert!(info.desktop_updates >= 1, "{info:?}");
    }
    assert!(!same_pixels(&before, &current) || !probe_is_valid);
    rig.engine.end_capture(next).expect("end next");

    drop(window);
    assert!(window_shown.elapsed() < Duration::from_secs(10));
}

#[test]
fn offscreen_overlay_draws_the_frozen_frame_and_then_starts_the_readback() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let display = rig.engine.displays().remove(0);
    let overlay = rig
        .engine
        .create_overlay(
            &display.device_name,
            OverlayConfig {
                surface: OverlaySurface::Offscreen,
                measure_draw_completion: true,
                ..OverlayConfig::default()
            },
        )
        .expect("overlay");
    assert!(rig.engine.overlay_hwnd(overlay).expect("hwnd").is_none());

    let (id, _) = rig.frozen(&display.device_name);
    let marker = Rect::new(4, 4, 24, 24);
    let selection = Rect::new(64, 64, 200, 120);
    let scene = OverlayScene {
        dim_factor: 0.5,
        selection: Some(selection),
        selection_border_width: 2.0,
        marker: Some((marker, [0xE4, 0x3C, 0x9A])),
    };
    assert_eq!(
        rig.engine
            .present_overlay(overlay, id, &scene)
            .expect("present"),
        PresentOutcome::Presented
    );
    assert_eq!(
        rig.engine.capture_status(id).expect("status"),
        CaptureStatus::Frozen {
            readback: ReadbackStatus::InFlight,
            gpu_texture: true,
        },
        "the first overlay frame starts the readback"
    );
    rig.expect_readback(id);
    let drawn = rig
        .pump
        .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
            engine.overlay_draw_completed(overlay).unwrap_or(false)
        })
        .expect("pump");
    assert!(drawn, "the GPU did not report the end of the overlay draw");

    let frozen = rig.engine.pixels(id).expect("pixels").clone();
    let shown = rig
        .engine
        .read_offscreen_overlay(overlay)
        .expect("read overlay");
    assert_eq!(
        (shown.width(), shown.height()),
        (frozen.width(), frozen.height())
    );

    let mut wrong_marker = 0u32;
    let mut wrong_inside = 0u32;
    let mut wrong_dimmed = 0u32;
    let inner = Rect::new(
        selection.x + 2,
        selection.y + 2,
        selection.width - 4,
        selection.height - 4,
    );
    for y in (0..300u32).step_by(3) {
        for x in (0..400u32).step_by(3) {
            let have = shown.pixel(x, y);
            let source = frozen.pixel(x, y);
            let (xi, yi) = (x as i32, y as i32);
            if marker.contains_point(xi, yi) {
                // The marker color is red, green, blue; the image is blue, green, red.
                wrong_marker += u32::from(!is_exact(have, [0x9A, 0x3C, 0xE4], 1));
            } else if inner.contains_point(xi, yi) {
                wrong_inside += u32::from(!is_exact(have, [source[0], source[1], source[2]], 1));
            } else if !selection.contains_point(xi, yi) {
                let dimmed = [source[0] / 2, source[1] / 2, source[2] / 2];
                wrong_dimmed += u32::from(!is_exact(have, dimmed, 2));
            }
        }
    }
    assert_eq!(
        (wrong_marker, wrong_inside, wrong_dimmed),
        (0, 0, 0),
        "pixel counts that do not match (marker, selection, dimmed desktop)"
    );

    rig.engine.end_capture(id).expect("end");
    rig.engine.destroy_overlay(overlay).expect("destroy");
    assert!(matches!(
        rig.engine.present_overlay(overlay, id, &scene),
        Err(WinError::UnknownOverlay(_))
    ));
}

#[test]
#[ignore = "needs a visible window on a real display"]
fn window_overlays_present_without_waiting_and_deliver_a_deferred_frame() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let display = rig.display_one();
    let name = display.device_name.as_str();
    // A small window in the corner, without focus, stands in for the full-display overlay.
    let corner = corner_of(&display);
    let first_shown = Instant::now();

    for (surface, reveal) in [
        (OverlaySurface::WindowSwapChain, OverlayReveal::ShowWindow),
        (OverlaySurface::CompositionSwapChain, OverlayReveal::Uncloak),
    ] {
        let overlay = rig
            .engine
            .create_overlay(
                name,
                OverlayConfig {
                    surface,
                    reveal,
                    exclude_from_capture: true,
                    bounds_override: Some(corner),
                    measure_draw_completion: false,
                },
            )
            .unwrap_or_else(|err| panic!("{surface:?} overlay: {err}"));
        assert!(rig.engine.overlay_hwnd(overlay).expect("hwnd").is_some());
        let (id, _) = rig.frozen(name);
        let base = rig.engine.overlay_present_count(overlay).expect("count");

        // Four frames with no message-loop turn between them: the swap chain takes the first
        // and still holds it when the next ones come.
        let mut scene = OverlayScene::default();
        let mut presented = 0u32;
        let mut last = PresentOutcome::Presented;
        let mut slowest = Duration::ZERO;
        for frame in 0..4u32 {
            scene.selection = Some(Rect::new(10, 10, 40 + frame * 20, 40));
            let start = Instant::now();
            last = rig
                .engine
                .present_overlay(overlay, id, &scene)
                .expect("present");
            slowest = slowest.max(start.elapsed());
            presented += u32::from(last == PresentOutcome::Presented);
        }
        assert!(presented >= 1, "{surface:?}: the first frame was deferred");
        assert!(
            slowest < Duration::from_millis(100),
            "{surface:?}: a present call took {slowest:?}"
        );
        assert!(matches!(
            rig.engine.capture_status(id).expect("status"),
            CaptureStatus::Frozen {
                readback: ReadbackStatus::InFlight | ReadbackStatus::Ready,
                ..
            }
        ));

        // A deferred frame goes out when the swap chain signals that it is free. Frames that
        // were deferred before it were replaced.
        let expected = base + presented + u32::from(last == PresentOutcome::Deferred);
        let delivered = rig
            .pump
            .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
                engine
                    .overlay_present_count(overlay)
                    .is_ok_and(|count| count == expected)
            })
            .expect("pump");
        assert!(
            delivered,
            "{surface:?}: present count {:?}, expected {expected}",
            rig.engine.overlay_present_count(overlay)
        );
        rig.run_for(Duration::from_millis(100));
        assert_eq!(
            rig.engine.overlay_present_count(overlay).expect("count"),
            expected,
            "{surface:?}: a frame was presented twice"
        );
        let _ = rig.engine.overlay_display_timing(overlay).expect("timing");

        rig.engine.hide_overlay(overlay).expect("hide");
        rig.engine.end_capture(id).expect("end");
        rig.engine.destroy_overlay(overlay).expect("destroy");
        while rig.engine.poll_event().is_some() {}
    }
    assert!(first_shown.elapsed() < Duration::from_secs(10));
}

fn is_exact(pixel: [u8; 4], bgr: [u8; 3], tolerance: u8) -> bool {
    pixel
        .iter()
        .zip(bgr)
        .all(|(&have, want)| have.abs_diff(want) <= tolerance)
}

#[test]
fn display_change_notice_reaches_the_engine_and_recreates_no_healthy_session() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let opens = rig.session_opens();
    let seen = rig.engine.system_events_seen();

    // SAFETY: Posts a notification to a window of this thread; the message carries no pointer.
    unsafe {
        PostMessageW(
            Some(rig.engine.system_window_hwnd()),
            WM_DISPLAYCHANGE,
            WPARAM(32),
            LPARAM(0),
        )
        .expect("post");
    }
    let arrived = rig
        .pump
        .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
            engine.system_events_seen() > seen
        })
        .expect("pump");
    assert!(arrived, "the engine did not see the display change");
    let settled = rig
        .pump
        .run_until(&mut rig.engine, WARM_UP_TIMEOUT, |engine| {
            engine.all_displays_ready() && engine.next_deadline().is_none()
        })
        .expect("pump");
    assert!(settled);
    assert_eq!(
        rig.session_opens(),
        opens,
        "an unchanged display layout must not reopen a session"
    );
}

#[test]
fn invalidated_session_reopens_alone() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let displays = rig.engine.displays();
    let target = displays.last().expect("a display").device_name.clone();

    rig.engine.invalidate_session(&target).expect("invalidate");
    assert!(
        rig.engine
            .displays()
            .iter()
            .any(|d| d.device_name == target && !d.session_open)
    );
    let ready = rig
        .pump
        .run_until(
            &mut rig.engine,
            WARM_UP_TIMEOUT,
            CaptureEngine::all_displays_ready_mut,
        )
        .expect("pump");
    assert!(ready);
    for display in rig.engine.displays() {
        let expected = if display.device_name == target { 2 } else { 1 };
        assert_eq!(display.session_opens, expected, "{display:?}");
    }
}

#[test]
fn open_on_approach_trigger_is_pending_then_freezes_and_the_session_closes_when_idle() {
    let _guard = hardware();
    let idle_timeout = Duration::from_millis(300);
    let mut rig = Rig::cold(EngineConfig {
        policy: SessionPolicy::OpenOnApproach { idle_timeout },
        ..EngineConfig::default()
    });
    let listed = rig
        .pump
        .run_until(&mut rig.engine, WARM_UP_TIMEOUT, |engine| {
            !engine.displays().is_empty() && engine.next_deadline().is_none()
        })
        .expect("pump");
    assert!(listed);
    let display = rig.engine.displays().remove(0);
    assert!(!display.session_open, "no session opens before an approach");

    let id = match rig.engine.trigger(&display.device_name).expect("trigger") {
        TriggerOutcome::Pending { id } => id,
        TriggerOutcome::Frozen { .. } => panic!("a closed session cannot freeze at once"),
    };
    assert_eq!(
        rig.engine.capture_status(id).expect("status"),
        CaptureStatus::Pending
    );
    match rig.next_event() {
        Some(CaptureEvent::FrameFrozen { capture_id, .. }) => assert_eq!(capture_id, id),
        other => panic!("expected FrameFrozen, got {other:?}"),
    }

    // An active capture keeps its session open past the idle timeout.
    rig.run_for(idle_timeout * 2);
    assert!(rig.engine.displays().iter().any(|d| d.session_open));
    rig.engine.start_readback(id).expect("start readback");
    rig.expect_readback(id);
    rig.engine.end_capture(id).expect("end");

    let closed = rig
        .pump
        .run_until(&mut rig.engine, idle_timeout * 10, |engine| {
            engine.displays().iter().all(|d| !d.session_open)
        })
        .expect("pump");
    assert!(
        closed,
        "the idle session did not close: {:?}",
        rig.engine.displays()
    );
}

#[test]
fn pump_wakes_at_the_requested_time_without_engine_work() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let wait = Duration::from_millis(40);
    // Without the high-resolution timer every wake would be late by the timeout margin of the
    // pump. The best of several waits is used, because other work on the machine can delay
    // a single wake.
    let mut least_late = Duration::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        let done = rig
            .pump
            .run_until(&mut rig.engine, wait, |_| false)
            .expect("pump");
        assert!(!done);
        let elapsed = start.elapsed();
        assert!(elapsed >= wait, "the pump returned early: {elapsed:?}");
        least_late = least_late.min(elapsed - wait);
    }
    assert!(
        least_late < Duration::from_millis(15),
        "every wake was at least {least_late:?} late"
    );
}

#[test]
fn calls_with_unknown_names_and_ids_fail_without_side_effects() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let name = rig.engine.displays().remove(0).device_name;
    let (id, _) = rig.frozen(&name);

    assert!(matches!(
        rig.engine.trigger(r"\\.\DISPLAY99"),
        Err(WinError::OutputNotFound { .. })
    ));
    assert!(rig.engine.prewarm(r"\\.\DISPLAY99").is_err());
    assert!(
        rig.engine
            .create_overlay(r"\\.\DISPLAY99", OverlayConfig::default())
            .is_err()
    );
    assert!(
        rig.engine.capture_status(id).is_ok(),
        "the failed trigger ended the capture"
    );
    rig.engine.end_capture(id).expect("end");
}

/// Posts a pointer move to an overlay window of this thread. This is a window message to the
/// test's own window: it moves no pointer and reaches no other program.
fn post_pointer_move(hwnd: HWND, x: i32, y: i32) {
    let position = LPARAM(((y as isize) << 16) | (x as isize & 0xFFFF));
    // SAFETY: The window belongs to this thread and the message carries no pointer.
    unsafe { PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(0), position) }.expect("post");
}

#[test]
#[ignore = "needs a visible window on a real display"]
fn message_loop_wakes_when_the_swap_chain_is_free_and_redraws_follow_the_pointer() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let display = rig.display_one();
    let name = display.device_name.as_str();
    let shown = Instant::now();
    let (overlay, hwnd) = rig.corner_overlay(&display);
    let (id, _) = rig.frozen(name);
    let mut scene = OverlayScene::default();

    // A caller that runs the loop until the overlay can take a frame must get control back when
    // the swap chain is free, not when its own time limit ends.
    let limit = Duration::from_secs(1);
    let mut slowest = Duration::ZERO;
    for frame in 0..8u32 {
        scene.selection = Some(Rect::new(10, 10, 30 + frame * 10, 40));
        assert_eq!(
            rig.engine
                .present_overlay(overlay, id, &scene)
                .expect("present"),
            PresentOutcome::Presented
        );
        let start = Instant::now();
        let free = rig
            .pump
            .run_until(&mut rig.engine, limit, |engine| {
                engine.overlay_can_present(overlay).unwrap_or(false)
            })
            .expect("pump");
        assert!(free, "the swap chain did not become free");
        slowest = slowest.max(start.elapsed());
    }
    assert!(
        slowest < limit / 4,
        "the loop returned {slowest:?} after a present; the swap chain is free after one or two display refreshes"
    );

    // The selection follows the pointer: every move is drawn at once or, when the swap chain
    // still holds a frame, as soon as it is free.
    while rig.engine.poll_overlay_input().is_some() {}
    let clock = QpcClock::new().expect("clock");
    let mut move_to_present_ms = Vec::new();
    for step in 0..40i32 {
        let (x, y) = (20 + step * 4, 20 + step * 3);
        post_pointer_move(hwnd, x, y);
        let mut input = None;
        rig.pump
            .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
                input = engine.poll_overlay_input();
                input.is_some()
            })
            .expect("pump");
        let input = input.expect("the overlay did not queue the pointer move");
        assert_eq!(input.position, (x, y));

        scene.selection = Some(Rect::new(10, 10, x as u32, y as u32));
        let before = rig.engine.overlay_present_count(overlay).expect("count");
        let outcome = rig
            .engine
            .present_overlay(overlay, id, &scene)
            .expect("present");
        if outcome == PresentOutcome::Deferred {
            let presented = rig
                .pump
                .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
                    engine
                        .overlay_present_count(overlay)
                        .is_ok_and(|count| count != before)
                })
                .expect("pump");
            assert!(presented, "a deferred frame was not presented");
        }
        let presented_qpc = rig
            .engine
            .overlay_last_present_qpc(overlay)
            .expect("overlay")
            .expect("a present");
        move_to_present_ms.push(clock.elapsed_ms(input.qpc, presented_qpc));
        // Moves arrive faster than the display refreshes, as from a real pointer.
        rig.run_for(Duration::from_millis(4));
    }

    rig.engine.hide_overlay(overlay).expect("hide");
    rig.engine.end_capture(id).expect("end");
    rig.engine.destroy_overlay(overlay).expect("destroy");
    assert!(shown.elapsed() < Duration::from_secs(10));

    move_to_present_ms.sort_by(f64::total_cmp);
    let p95 = move_to_present_ms[move_to_present_ms.len() * 95 / 100];
    assert!(
        p95 < 60.0,
        "pointer move to present, 95th percentile {p95:.1} ms, largest {:.1} ms",
        move_to_present_ms.last().expect("samples")
    );
}

#[test]
#[ignore = "needs a visible window on a real display"]
fn cloaked_overlay_is_not_the_window_at_a_point_until_it_is_revealed() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let display = rig.display_one();
    let name = display.device_name.as_str();
    let (overlay, hwnd) = rig.corner_overlay(&display);
    let inside = POINT {
        x: display.bounds.x + (OVERLAY_SIZE / 2) as i32,
        y: display.bounds.y + (OVERLAY_SIZE / 2) as i32,
    };
    // SAFETY: Both calls only read the window state.
    let window_at_point = || unsafe { WindowFromPoint(inside) };
    rig.run_for(Duration::from_millis(50));

    // The overlay is shown and topmost, but cloaked. The system must route no pointer to it.
    // SAFETY: `hwnd` is a live window of this thread.
    assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());
    assert_ne!(window_at_point(), hwnd, "a cloaked overlay takes the point");

    // Revealed, the same query finds it, so the query can tell the two states apart.
    let shown = Instant::now();
    let (id, _) = rig.frozen(name);
    rig.engine
        .present_overlay(overlay, id, &OverlayScene::default())
        .expect("present");
    rig.run_for(Duration::from_millis(100));
    assert_eq!(window_at_point(), hwnd, "the revealed overlay is not found");

    rig.engine.hide_overlay(overlay).expect("hide");
    rig.run_for(Duration::from_millis(50));
    assert_ne!(
        window_at_point(),
        hwnd,
        "the overlay takes the point after it was hidden again"
    );
    assert!(shown.elapsed() < Duration::from_secs(10));
    rig.engine.end_capture(id).expect("end");
    rig.engine.destroy_overlay(overlay).expect("destroy");
}

#[test]
fn overlay_without_a_gpu_target_reports_it_and_gets_a_new_one() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let name = rig.engine.displays().remove(0).device_name;
    let overlay = rig
        .engine
        .create_overlay(
            &name,
            OverlayConfig {
                surface: OverlaySurface::Offscreen,
                ..OverlayConfig::default()
            },
        )
        .expect("overlay");
    let scene = OverlayScene::default();

    rig.engine.drop_overlay_gpu(overlay);
    let (id, _) = rig.frozen(&name);
    assert!(
        matches!(
            rig.engine.present_overlay(overlay, id, &scene),
            Err(WinError::OverlayNotReady(_))
        ),
        "an overlay that cannot draw must say so"
    );
    rig.engine.end_capture(id).expect("end");

    assert!(rig.engine.next_deadline().is_some(), "the rebuild is due");
    let rebuilt = rig
        .pump
        .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
            engine.next_deadline().is_none()
        })
        .expect("pump");
    assert!(rebuilt);
    let (id, _) = rig.frozen(&name);
    assert_eq!(
        rig.engine
            .present_overlay(overlay, id, &scene)
            .expect("present"),
        PresentOutcome::Presented
    );
    rig.engine.end_capture(id).expect("end");
}

#[test]
#[ignore = "needs a visible window on a real display"]
fn overlay_window_ignores_a_close_message_and_reports_a_deferred_frame_that_fails() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let display = rig.display_one();
    let name = display.device_name.as_str();
    let (overlay, hwnd) = rig.corner_overlay(&display);

    // SAFETY: Posts a message without a pointer to a window of this thread.
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.expect("post");
    rig.run_for(Duration::from_millis(50));
    // SAFETY: The call only tests the handle.
    assert!(
        unsafe { IsWindow(Some(hwnd)) }.as_bool(),
        "a close message destroyed the overlay window"
    );

    let (ended, _) = rig.frozen(name);
    rig.engine.end_capture(ended).expect("end");
    let (id, _) = rig.frozen(name);
    let scene = OverlayScene::default();
    let shown = Instant::now();
    assert_eq!(
        rig.engine
            .present_overlay(overlay, id, &scene)
            .expect("present"),
        PresentOutcome::Presented
    );

    // A parked frame whose capture is gone fails when the swap chain is free. The caller only
    // knows `Deferred`, so the failure must arrive as an event.
    rig.engine.park_overlay_frame(overlay, ended, scene);
    let mut failed = None;
    rig.pump
        .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
            while let Some(event) = engine.poll_event() {
                if let CaptureEvent::OverlayPresentFailed {
                    capture_id,
                    overlay,
                    error,
                } = event
                {
                    failed = Some((capture_id, overlay, error));
                }
            }
            failed.is_some()
        })
        .expect("pump");
    rig.engine.hide_overlay(overlay).expect("hide");
    assert!(shown.elapsed() < Duration::from_secs(10));
    let (capture_id, failed_overlay, error) = failed.expect("no event for the failed frame");
    assert_eq!((capture_id, failed_overlay), (ended, overlay));
    assert!(matches!(error, WinError::CaptureEnded(_)), "{error}");

    rig.engine.end_capture(id).expect("end");
    rig.engine.destroy_overlay(overlay).expect("destroy");
}

#[test]
fn pump_runs_no_slow_step_in_a_call_that_dispatched_a_message() {
    let _guard = hardware();
    let mut rig = Rig::cold(EngineConfig::default());
    assert!(
        rig.engine.next_deadline().is_some(),
        "the first step is due"
    );

    // SAFETY: Posts a message without a pointer to a window of this thread.
    unsafe {
        PostMessageW(
            Some(rig.engine.system_window_hwnd()),
            WM_APP,
            WPARAM(0),
            LPARAM(0),
        )
    }
    .expect("post");
    rig.pump
        .step(&mut rig.engine, Duration::ZERO)
        .expect("step");
    assert_eq!(
        rig.pump
            .take_longest_engine_call()
            .map(|timing| timing.call),
        Some("tick"),
        "a slow step ran in the call that delivered a message"
    );
    assert!(rig.pump.input_busy());
    assert!(rig.engine.displays().is_empty());

    // The step stayed due and runs once no message waits.
    let listed = rig
        .pump
        .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
            !engine.displays().is_empty()
        })
        .expect("pump");
    assert!(listed);
}

#[test]
fn pump_does_not_tick_engine_on_wm_quit() {
    let _guard = hardware();
    let mut rig = Rig::cold(EngineConfig::default());
    assert!(
        rig.engine.next_deadline().is_some(),
        "the first step is due"
    );

    // SAFETY: Posts WM_QUIT to this test thread's message queue only.
    unsafe { PostQuitMessage(0) };
    let status = rig
        .pump
        .step(&mut rig.engine, Duration::ZERO)
        .expect("step");
    assert_eq!(status, PumpStatus::Quit);
    assert!(
        rig.pump.take_longest_engine_call().is_none(),
        "engine.tick() must not run after WM_QUIT"
    );
    assert!(rig.engine.displays().is_empty());
}

#[test]
fn failed_overlay_rebuild_backs_off_checks_health_and_recovers() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let name = rig.engine.displays().remove(0).device_name;
    let overlay = rig
        .engine
        .create_overlay(
            &name,
            OverlayConfig {
                surface: OverlaySurface::Offscreen,
                ..OverlayConfig::default()
            },
        )
        .expect("overlay");
    let scene = OverlayScene::default();

    rig.engine.drop_overlay_gpu(overlay);
    rig.engine
        .fail_next_overlay_rebuild(WinError::Unsupported("injected rebuild failure"));

    let before = Instant::now();
    assert_eq!(
        rig.engine.tick(),
        Some(TickStep::RebuildOverlay),
        "first rebuild attempt must run"
    );
    assert!(
        rig.engine.has_pending_health_check(),
        "a failed overlay rebuild must request a device health check"
    );
    assert!(
        rig.engine.overlay_rebuild_due_at(overlay, before) > before,
        "a failed overlay rebuild must enter backoff"
    );

    let (id, _) = rig.frozen(&name);
    assert!(matches!(
        rig.engine.present_overlay(overlay, id, &scene),
        Err(WinError::OverlayNotReady(_))
    ));
    rig.engine.end_capture(id).expect("end");

    // Once backoff elapses, the next rebuild succeeds and present works again.
    let rebuilt = rig
        .pump
        .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
            engine.next_deadline().is_none()
        })
        .expect("pump");
    assert!(rebuilt, "overlay did not recover after rebuild backoff");
    let (id, _) = rig.frozen(&name);
    assert_eq!(
        rig.engine
            .present_overlay(overlay, id, &scene)
            .expect("present"),
        PresentOutcome::Presented
    );
    rig.engine.end_capture(id).expect("end");
}

#[test]
fn desktop_readback_follows_the_second_frame_on_the_selected_display() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let displays = rig.engine.displays();
    let mut overlays = Vec::new();
    for display in &displays {
        overlays.push(
            rig.engine
                .create_overlay(
                    &display.device_name,
                    OverlayConfig {
                        surface: OverlaySurface::Offscreen,
                        measure_draw_completion: true,
                        ..OverlayConfig::default()
                    },
                )
                .expect("offscreen target"),
        );
    }
    let name = &displays[0].device_name;
    let id = rig.engine.trigger_desktop(name).unwrap();
    for &overlay in &overlays {
        let deadline = Instant::now() + EVENT_TIMEOUT;
        while !rig
            .engine
            .stage_overlay(overlay, id, &OverlayScene::default())
            .unwrap()
        {
            assert!(Instant::now() < deadline);
            rig.pump
                .step(&mut rig.engine, Duration::from_micros(250))
                .unwrap();
        }
    }
    assert!(
        rig.pump
            .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| {
                overlays
                    .iter()
                    .all(|&overlay| engine.overlay_draw_completed(overlay).unwrap())
            })
            .unwrap()
    );
    assert!(matches!(
        rig.engine.capture_status(id),
        Ok(CaptureStatus::Frozen {
            readback: ReadbackStatus::NotStarted,
            ..
        })
    ));
    rig.engine.select_display(id, name).unwrap();
    let rect = Rect::new(0, 0, 128, 96);
    let scene = OverlayScene {
        selection: Some(rect),
        ..Default::default()
    };
    rig.engine.present_overlay(overlays[0], id, &scene).unwrap();
    rig.expect_readback(id);
    let cropped = rig.engine.crop(id, rect).unwrap();
    assert_eq!(
        (cropped.width(), cropped.height()),
        (rect.width, rect.height)
    );
    rig.engine.end_capture(id).unwrap();
    assert!(rig.engine.all_displays_ready());
}

#[test]
fn early_and_completed_selection_match_the_same_frozen_frame_after_reuse() {
    let _guard = hardware();
    let mut rig = Rig::warm();
    let display = rig.display_one();
    let name = &display.device_name;
    let overlay = rig
        .engine
        .create_overlay(
            name,
            OverlayConfig {
                surface: OverlaySurface::Offscreen,
                measure_draw_completion: true,
                ..Default::default()
            },
        )
        .unwrap();
    let (width, height) = display.surface_size;
    let rect = Rect::new((width - 139) as i32, (height - 101) as i32, 137, 99);
    for (early, rect) in [
        (true, rect),
        (false, rect),
        (true, Rect::new(5, 0, 42, 1)),
        (true, Rect::new(7, 0, 42, height)),
    ] {
        let fallback = rect.y == 0;
        if fallback {
            let index = rig.engine.overlay_index(overlay).unwrap();
            rig.engine.overlays[index].window.force_query_fallback();
        }
        let id = rig.engine.trigger_desktop(name).unwrap();
        let deadline = Instant::now() + EVENT_TIMEOUT;
        while !rig
            .engine
            .stage_overlay(overlay, id, &OverlayScene::default())
            .unwrap()
        {
            assert!(Instant::now() < deadline);
            rig.pump
                .step(&mut rig.engine, Duration::from_micros(250))
                .unwrap();
        }
        let wait = rig.engine.overlay_wait(overlay).unwrap();
        if fallback {
            assert_eq!(wait, Duration::from_micros(250));
        }
        let end = Instant::now() + EVENT_TIMEOUT;
        while !rig.engine.overlay_draw_completed(overlay).unwrap() {
            assert!(Instant::now() < end);
            rig.pump.step(&mut rig.engine, wait).unwrap();
        }
        assert!(!rig.engine.advance_selection(id, overlay).unwrap());
        let wait = rig.engine.overlay_wait(overlay).unwrap();
        if fallback {
            assert_eq!(wait, Duration::from_micros(250));
        }
        if !early {
            while !rig.engine.advance_selection(id, overlay).unwrap() {
                assert!(Instant::now() < end);
                rig.pump.step(&mut rig.engine, wait).unwrap();
            }
        }
        let actual = loop {
            if let Some(view) = rig.engine.selection_pixels(id, overlay, rect).unwrap() {
                break view.to_image().unwrap();
            }
            assert!(Instant::now() < end);
            rig.pump.step(&mut rig.engine, wait).unwrap();
        };
        rig.engine.start_readback(id).unwrap();
        rig.expect_readback(id);
        assert!(same_pixels(&actual, &rig.engine.crop(id, rect).unwrap()));
        rig.engine.hide_overlay(overlay).unwrap();
        rig.engine.end_capture(id).unwrap();
        assert!(rig.engine.selection_pixels(id, overlay, rect).is_err());
    }
}

#[test]
fn repeated_stages_keep_the_same_window_cloaked_until_reveal() {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
    let _guard = hardware();
    let mut rig = Rig::warm();
    let name = rig.display_one().device_name;
    let overlay = rig
        .engine
        .create_overlay(
            &name,
            OverlayConfig {
                measure_draw_completion: true,
                ..Default::default()
            },
        )
        .unwrap();
    let hwnd = rig.engine.overlay_hwnd(overlay).unwrap().unwrap();
    let mut last = None;
    for _ in 0..3 {
        let id = rig.engine.trigger_desktop(&name).unwrap();
        assert!(
            rig.pump
                .run_until(&mut rig.engine, EVENT_TIMEOUT, |e| e
                    .overlay_can_present(overlay)
                    .unwrap())
                .unwrap()
        );
        let deadline = Instant::now() + EVENT_TIMEOUT;
        while !rig
            .engine
            .stage_overlay(overlay, id, &OverlayScene::default())
            .unwrap()
        {
            assert!(Instant::now() < deadline);
            rig.pump
                .step(&mut rig.engine, Duration::from_micros(250))
                .unwrap();
        }
        let current = rig.engine.overlay_last_present_qpc(overlay).unwrap();
        assert!(current > last);
        last = current;
        let end = Instant::now() + EVENT_TIMEOUT;
        while !rig.engine.overlay_draw_completed(overlay).unwrap() {
            assert!(Instant::now() < end);
            rig.pump
                .step(&mut rig.engine, Duration::from_micros(250))
                .unwrap();
        }
        assert!(
            rig.pump
                .run_until(&mut rig.engine, EVENT_TIMEOUT, |engine| engine
                    .overlay_can_present(overlay)
                    .unwrap())
                .unwrap()
        );
        let mut cloaked = 0u32;
        // Read only the cloak state of this test's own window.
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast(),
                size_of::<u32>() as u32,
            )
        }
        .unwrap();
        assert_ne!(cloaked, 0);
        assert_eq!(rig.engine.overlay_hwnd(overlay).unwrap(), Some(hwnd));
        rig.engine.advance_selection(id, overlay).unwrap();
        rig.engine.hide_overlay(overlay).unwrap();
        rig.engine.end_capture(id).unwrap();
        assert!(rig.engine.all_displays_ready());
    }
    rig.engine
        .on_system_event(crate::SystemEvent::CompositorChange);
    assert!(!unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) }.as_bool());
}

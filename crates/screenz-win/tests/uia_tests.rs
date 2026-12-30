//! Layer 2 Windows tests for UI Automation and OCR fallback.
//!
//! Safety invariants:
//! - On the owner's desktop, only cloaked, never-activated synthetic test windows are created.
//! - Private-desktop tests start the test binary itself as a child process on a private desktop
//!   (`CreateDesktopW` + `CreateProcessW` with `lpDesktop`), NEVER call `SwitchDesktop`, kill
//!   any stuck child on timeout/failure, and assert `CloseDesktop` succeeds after child exit.
//! - Every window-creating thread is owned by an RAII guard that stops and joins it on drop.
//! - No keyboard/mouse input, no clipboard writes, no sound, no reading of any non-test window.

use std::{
    os::windows::io::AsRawHandle,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use screenz_core::agent_text::{
    CaptureGeometry, ControlType, TextSource, ToggleState, UiNode, format_snapshot,
};
use screenz_win::{
    WgcCapture, enumerate_monitors,
    uia::{
        CapturedPixels, TextExtractError, TextExtractor, TextMode, check_window_preconditions,
        is_window_protected,
    },
};
use windows::{
    Win32::{
        Foundation::{
            COLORREF, CloseHandle, FreeLibrary, HANDLE, HANDLE_FLAG_INHERIT, HWND, LPARAM, LRESULT,
            RECT, SetHandleInformation, WAIT_OBJECT_0, WPARAM,
        },
        Graphics::{
            Dwm::{
                DWMWA_CLOAK, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
                DwmSetWindowAttribute,
            },
            Gdi::{
                BeginPaint, CreateFontW, CreateSolidBrush, DT_LEFT, DT_SINGLELINE, DeleteObject,
                DrawTextW, EndPaint, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
                FONT_QUALITY, FW_BOLD, FillRect, GetStockObject, HBRUSH, MONITOR_DEFAULTTONEAREST,
                MonitorFromWindow, PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
                WHITE_BRUSH,
            },
        },
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            DataExchange::GetClipboardSequenceNumber,
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                SetInformationJobObject,
            },
            LibraryLoader::{GetModuleHandleW, LoadLibraryW},
            StationsAndDesktops::{CloseDesktop, CreateDesktopW, DESKTOP_CONTROL_FLAGS, HDESK},
            Threading::{
                CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
                GetExitCodeProcess, OpenProcess, PROCESS_INFORMATION, PROCESS_SYNCHRONIZE,
                ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOW, TerminateProcess,
                WaitForSingleObject,
            },
        },
        UI::{
            Accessibility::{
                AutomationElementMode_Full, CUIAutomation8, IUIAutomation2,
                IUIAutomationTextPattern, TreeScope, TreeScope_Children, TreeScope_Element,
                UIA_NamePropertyId, UIA_NativeWindowHandlePropertyId, UIA_TextPatternId,
            },
            Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled},
            WindowsAndMessaging::{
                BM_GETCHECK, BM_SETCHECK, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, GW_OWNER, GetClassInfoW, GetClassNameW, GetDesktopWindow,
                GetForegroundWindow, GetMessageW, GetShellWindow, GetWindow, GetWindowRect,
                GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HMENU,
                PostMessageW, PostQuitMessage, RealGetWindowClassW, RegisterClassW,
                SW_SHOWNOACTIVATE, SendMessageW, SetWindowDisplayAffinity, ShowWindow,
                TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WINDOW_EX_STYLE,
                WINDOW_STYLE, WM_APP, WM_DESTROY, WM_GETOBJECT, WM_PAINT, WM_SETTEXT, WNDCLASSW,
                WS_BORDER, WS_CAPTION, WS_CHILD, WS_DISABLED, WS_OVERLAPPEDWINDOW, WS_POPUP,
                WS_TABSTOP, WS_VISIBLE,
            },
        },
    },
    core::{HSTRING, PCWSTR, w},
};

const WM_STOP_TEST_WINDOW: u32 = WM_APP + 77;

const BS_PUSHBUTTON: u32 = 0x0000_0000;
const BS_AUTOCHECKBOX: u32 = 0x0000_0003;
const BS_AUTO3STATE: u32 = 0x0000_0006;
const BS_AUTORADIOBUTTON: u32 = 0x0000_0009;
const BS_LEFTTEXT: u32 = 0x0000_0020;
const BST_UNCHECKED: usize = 0;
const BST_CHECKED: usize = 1;
const BST_INDETERMINATE: usize = 2;

const ES_MULTILINE: u32 = 0x0004;
const ES_AUTOVSCROLL: u32 = 0x0040;
const ES_AUTOHSCROLL: u32 = 0x0080;
const ES_PASSWORD: u32 = 0x0020;

const CBS_DROPDOWNLIST: u32 = 0x0003;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_SETCURSEL: u32 = 0x014E;

const LBS_NOTIFY: u32 = 0x0001;
const LB_ADDSTRING: u32 = 0x0180;
const LB_GETCURSEL: u32 = 0x0188;
const LB_SETCURSEL: u32 = 0x0186;

const SYNTH_SECRET: &str = "SynthSecret_9942!";

fn next_unique_id() -> usize {
    static COUNTER: AtomicUsize = AtomicUsize::new(1);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn cloak_and_show_no_activate(hwnd: HWND) {
    let cloak: u32 = 1;
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const cloak).cast(),
            size_of::<u32>() as u32,
        )
        .expect("DwmSetWindowAttribute(DWMWA_CLOAK)");
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

fn window_geometry(hwnd: HWND) -> CaptureGeometry {
    let mut rect = RECT::default();
    let got_ext = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut rect).cast(),
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    if !got_ext {
        unsafe { GetWindowRect(hwnd, &mut rect) }.expect("GetWindowRect");
    }
    let w = (rect.right - rect.left).max(1) as u32;
    let h = (rect.bottom - rect.top).max(1) as u32;
    CaptureGeometry::new([rect.left, rect.top], [w, h], [w, h])
}

fn read_win32_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

unsafe extern "system" fn plain_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_STOP_TEST_WINDOW => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn gdi_text_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            let _ =
                unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc) };
            let bg = unsafe { CreateSolidBrush(COLORREF(0x00FF_FFFF)) };
            let _ = unsafe { FillRect(hdc, &rc, bg) };
            let _ = unsafe { DeleteObject(bg.into()) };

            let font = unsafe {
                CreateFontW(
                    -36,
                    0,
                    0,
                    0,
                    FW_BOLD.0 as i32,
                    0,
                    0,
                    0,
                    FONT_CHARSET(0),
                    FONT_OUTPUT_PRECISION(0),
                    FONT_CLIP_PRECISION(0),
                    FONT_QUALITY(0),
                    0,
                    w!("Segoe UI"),
                )
            };
            let old_font = unsafe { SelectObject(hdc, font.into()) };
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x0010_1010));
            }

            let lines = [
                (28, 30, "CLUSTER STATUS"),
                (28, 100, "NODE ALPHA ONLINE"),
                (28, 170, "LATENCY 42 MS"),
            ];
            for (x, y, text) in lines {
                let mut draw_rc = RECT {
                    left: x,
                    top: y,
                    right: rc.right - 20,
                    bottom: y + 60,
                };
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                unsafe {
                    let _ = DrawTextW(hdc, &mut wide, &mut draw_rc, DT_LEFT | DT_SINGLELINE);
                }
            }

            unsafe {
                let _ = SelectObject(hdc, old_font);
                let _ = DeleteObject(font.into());
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_STOP_TEST_WINDOW => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn hung_getobject_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_GETOBJECT => {
            // Delay 4 s to prove COM transaction timeout + watchdog unblock within <= 2.0 s.
            thread::sleep(Duration::from_secs(4));
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_STOP_TEST_WINDOW => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

const PRIV_DESKTOP_CHILD_ENV: &str = "SCREENZ_PRIV_DESKTOP_CHILD";

struct WindowThreadGuard {
    stop_hwnds: Vec<usize>,
    join: Option<thread::JoinHandle<()>>,
}

impl WindowThreadGuard {
    fn new(stop_hwnds: Vec<usize>, join: thread::JoinHandle<()>) -> Self {
        Self {
            stop_hwnds,
            join: Some(join),
        }
    }
}

impl Drop for WindowThreadGuard {
    fn drop(&mut self) {
        for &raw in &self.stop_hwnds {
            if raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(raw as *mut core::ffi::c_void)),
                        WM_STOP_TEST_WINDOW,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct PrivateDesktop {
    handle: HDESK,
    name: String,
    closed: bool,
}

impl PrivateDesktop {
    fn create(prefix: &str) -> Result<Self, windows::core::Error> {
        let name = format!("{prefix}_{}_{}", std::process::id(), next_unique_id());
        // Access rights for creating/enumerating windows on our own private desktop only.
        // NEVER calls SwitchDesktop.
        const DESKTOP_ACCESS: u32 = 0x000F_01FF;
        let handle = unsafe {
            CreateDesktopW(
                &HSTRING::from(&name),
                PCWSTR::null(),
                None,
                DESKTOP_CONTROL_FLAGS(0),
                DESKTOP_ACCESS,
                None,
            )?
        };
        Ok(Self {
            handle,
            name,
            closed: false,
        })
    }

    fn winsta_name(&self) -> String {
        format!("WinSta0\\{}", self.name)
    }

    fn close_with_retry(&mut self) -> Result<(), windows::core::Error> {
        if self.closed || self.handle.is_invalid() {
            self.closed = true;
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match unsafe { CloseDesktop(self.handle) } {
                Ok(()) => {
                    self.closed = true;
                    return Ok(());
                }
                Err(e) if Instant::now() < deadline => {
                    let _ = e;
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    self.closed = true;
                    return Err(e);
                }
            }
        }
    }

    fn close_and_assert(mut self) {
        self.close_with_retry()
            .expect("CloseDesktop must succeed after private-desktop child exits");
    }
}

impl Drop for PrivateDesktop {
    fn drop(&mut self) {
        if !self.closed && !self.handle.is_invalid() {
            let res = self.close_with_retry();
            if !thread::panicking() {
                res.expect("CloseDesktop must succeed");
            }
        }
    }
}

fn build_unicode_env_block(extra: &[(&str, &str)]) -> Vec<u16> {
    let mut pairs: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| !extra.iter().any(|(ek, _)| k.eq_ignore_ascii_case(ek)))
        .collect();
    for &(k, v) in extra {
        pairs.push((k.to_string(), v.to_string()));
    }
    pairs.sort_by_key(|a| a.0.to_ascii_uppercase());
    let mut block: Vec<u16> = Vec::new();
    for (k, v) in pairs {
        block.extend(k.encode_utf16());
        block.push(b'=' as u16);
        block.extend(v.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

struct ChildProcGuard {
    pi: PROCESS_INFORMATION,
    job: HANDLE,
}

impl ChildProcGuard {
    fn wait(&self, timeout_ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.pi.hProcess, timeout_ms) == WAIT_OBJECT_0 }
    }

    fn exit_code(&self) -> Option<u32> {
        let mut code = 0u32;
        unsafe { GetExitCodeProcess(self.pi.hProcess, &mut code) }
            .ok()
            .map(|()| code)
    }

    fn close_job(&mut self) {
        if !self.job.is_invalid() && !self.job.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.job);
            }
            self.job = HANDLE::default();
        }
    }

    fn kill_and_wait(&mut self) {
        // Closing the KILL_ON_JOB_CLOSE job object terminates the child AND all descendant
        // helper processes atomically.
        self.close_job();
        unsafe {
            let _ = TerminateProcess(self.pi.hProcess, 1);
            let _ = WaitForSingleObject(self.pi.hProcess, 5_000);
        }
    }
}

impl Drop for ChildProcGuard {
    fn drop(&mut self) {
        let still_running =
            !self.pi.hProcess.is_invalid() && !self.pi.hProcess.0.is_null() && !self.wait(0);
        // Always close the KILL_ON_JOB_CLOSE job handle so no descendant helper can survive
        // even if the child itself already exited or timed out.
        self.close_job();
        if !self.pi.hProcess.is_invalid() && !self.pi.hProcess.0.is_null() {
            if still_running {
                unsafe {
                    let _ = TerminateProcess(self.pi.hProcess, 1);
                    let _ = WaitForSingleObject(self.pi.hProcess, 5_000);
                }
            }
            unsafe {
                let _ = CloseHandle(self.pi.hProcess);
            }
        }
        if !self.pi.hThread.is_invalid() && !self.pi.hThread.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.pi.hThread);
            }
        }
    }
}

fn spawn_test_binary_on_desktop(
    winsta_desktop: Option<&str>,
    test_name: &str,
    extra_env: &[(&str, &str)],
    log_file: Option<&std::fs::File>,
) -> ChildProcGuard {
    let exe = std::env::current_exe().expect("current_exe");
    let mut cmd_line: Vec<u16> = format!("\"{}\" --exact {test_name} --nocapture", exe.display())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut desk_wide: Vec<u16> = winsta_desktop
        .map(|d| d.encode_utf16().chain(std::iter::once(0)).collect())
        .unwrap_or_default();
    let env_block = build_unicode_env_block(extra_env);

    let mut si = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    if !desk_wide.is_empty() {
        si.lpDesktop = windows::core::PWSTR(desk_wide.as_mut_ptr());
    }
    let inherit_handles = if let Some(file) = log_file {
        let h = HANDLE(file.as_raw_handle());
        unsafe {
            SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)
                .expect("SetHandleInformation(HANDLE_FLAG_INHERIT)");
        }
        si.dwFlags = STARTF_USESTDHANDLES;
        si.hStdOutput = h;
        si.hStdError = h;
        true
    } else {
        false
    };

    // Create a Job Object with JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE so killing or dropping the
    // guard terminates the test child and any helper subprocess it started.
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.expect("CreateJobObjectW");
    let mut limit_info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limit_info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if let Err(err) = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limit_info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } {
        unsafe {
            let _ = CloseHandle(job);
        }
        panic!("SetInformationJobObject(KILL_ON_JOB_CLOSE) failed: {err}");
    }

    let mut pi = PROCESS_INFORMATION::default();
    if let Err(err) = unsafe {
        CreateProcessW(
            None,
            Some(windows::core::PWSTR(cmd_line.as_mut_ptr())),
            None,
            None,
            inherit_handles,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            Some(env_block.as_ptr().cast()),
            None,
            &si,
            &mut pi,
        )
    } {
        unsafe {
            let _ = CloseHandle(job);
        }
        panic!("CreateProcessW on private desktop failed: {err}");
    }

    let guard = ChildProcGuard { pi, job };
    if let Err(err) = unsafe { AssignProcessToJobObject(guard.job, guard.pi.hProcess) } {
        drop(guard);
        panic!("AssignProcessToJobObject failed: {err}");
    }
    let resumed = unsafe { ResumeThread(guard.pi.hThread) };
    assert_ne!(resumed, u32::MAX, "ResumeThread failed");
    guard
}

/// Runs `body` inside a child process of this test binary started on a fresh private desktop
/// (`CreateProcessW` with `lpDesktop = "WinSta0\\<name>"`, `CREATE_NO_WINDOW`). Every thread in
/// the child — including production UIA and OCR workers — inherits the private desktop natively
/// with zero desktop API calls in production code.
fn run_on_private_desktop(prefix: &str, test_name: &str, body: impl FnOnce()) {
    if std::env::var(PRIV_DESKTOP_CHILD_ENV).as_deref() == Ok(test_name) {
        body();
        return;
    }

    let desk = PrivateDesktop::create(prefix).expect("CreateDesktopW");
    let winsta = desk.winsta_name();
    let log_path = std::env::temp_dir().join(format!(
        "screenz_priv_child_{}_{}.log",
        std::process::id(),
        next_unique_id()
    ));
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .read(true)
        .open(&log_path)
        .expect("create child log file");

    let mut child = spawn_test_binary_on_desktop(
        Some(&winsta),
        test_name,
        &[(PRIV_DESKTOP_CHILD_ENV, test_name)],
        Some(&log_file),
    );
    drop(log_file);

    let finished = child.wait(30_000);
    let exit_code = if finished {
        child.exit_code()
    } else {
        child.kill_and_wait();
        None
    };
    drop(child);

    // Close the private desktop and ASSERT CloseDesktop succeeded before inspecting output.
    desk.close_and_assert();

    let output = std::fs::read_to_string(&log_path).unwrap_or_default();
    let _ = std::fs::remove_file(&log_path);

    for line in output.lines() {
        if line.contains("measurement:") || line.contains("median UIA") {
            eprintln!("{line}");
        }
    }

    assert!(
        finished,
        "private-desktop child '{test_name}' timed out after 30 s:\n{output}"
    );
    assert_eq!(
        exit_code,
        Some(0),
        "private-desktop child '{test_name}' failed (exit={exit_code:?}):\n{output}"
    );
}

#[derive(Clone, Copy)]
struct StandardControls {
    btn_apply: HWND,
    btn_lefttext: HWND,
    chk_on: HWND,
    chk_off: HWND,
    chk_indet: HWND,
    rad_sel: HWND,
    rad_unsel: HWND,
    edt_url: HWND,
    edt_secret: HWND,
    cmb_level: HWND,
    lb_items: HWND,
    btn_disabled: HWND,
    btn_outside: HWND,
}

unsafe fn create_standard_controls(
    parent: HWND,
    hinst: windows::Win32::Foundation::HMODULE,
) -> StandardControls {
    let mut id = 100usize;
    let mut add = |cls: PCWSTR, text: &str, style: u32, x: i32, y: i32, w: i32, h: i32| -> HWND {
        id += 1;
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                cls,
                &HSTRING::from(text),
                WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | style),
                x,
                y,
                w,
                h,
                Some(parent),
                Some(HMENU(id as *mut core::ffi::c_void)),
                Some(hinst.into()),
                None,
            )
            .unwrap()
        }
    };

    let btn_apply = add(
        w!("BUTTON"),
        "Apply Changes",
        BS_PUSHBUTTON | WS_TABSTOP.0,
        20,
        16,
        150,
        32,
    );
    let btn_lefttext = add(
        w!("BUTTON"),
        "Left Label Button",
        BS_PUSHBUTTON | BS_LEFTTEXT | WS_TABSTOP.0,
        184,
        16,
        160,
        32,
    );
    let chk_on = add(
        w!("BUTTON"),
        "Enable Sync",
        BS_AUTOCHECKBOX | WS_TABSTOP.0,
        20,
        58,
        160,
        26,
    );
    let chk_off = add(
        w!("BUTTON"),
        "Auto Upload",
        BS_AUTOCHECKBOX | WS_TABSTOP.0,
        20,
        88,
        160,
        26,
    );
    let chk_indet = add(
        w!("BUTTON"),
        "Partial Share",
        BS_AUTO3STATE | WS_TABSTOP.0,
        20,
        118,
        160,
        26,
    );

    let rad_sel = add(
        w!("BUTTON"),
        "Keep Newest",
        BS_AUTORADIOBUTTON | WS_TABSTOP.0,
        20,
        154,
        160,
        26,
    );
    let rad_unsel = add(
        w!("BUTTON"),
        "Ask Always",
        BS_AUTORADIOBUTTON | WS_TABSTOP.0,
        20,
        184,
        160,
        26,
    );

    let edt_url = add(
        w!("EDIT"),
        "",
        ES_AUTOHSCROLL | WS_BORDER.0 | WS_TABSTOP.0,
        20,
        220,
        240,
        26,
    );
    let edt_secret = add(
        w!("EDIT"),
        "",
        ES_AUTOHSCROLL | ES_PASSWORD | WS_BORDER.0 | WS_TABSTOP.0,
        20,
        256,
        240,
        26,
    );

    let cmb_level = add(
        w!("COMBOBOX"),
        "",
        CBS_DROPDOWNLIST | WS_TABSTOP.0,
        20,
        292,
        180,
        120,
    );
    let lb_items = add(
        w!("LISTBOX"),
        "",
        LBS_NOTIFY | WS_BORDER.0 | WS_TABSTOP.0,
        290,
        58,
        200,
        140,
    );
    let btn_disabled = add(
        w!("BUTTON"),
        "Reset All",
        BS_PUSHBUTTON | WS_DISABLED.0,
        290,
        220,
        140,
        32,
    );
    let btn_outside = add(
        w!("BUTTON"),
        "Outside Client",
        BS_PUSHBUTTON,
        20,
        740,
        160,
        32,
    );

    unsafe {
        SendMessageW(
            chk_on,
            BM_SETCHECK,
            Some(WPARAM(BST_CHECKED)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            chk_off,
            BM_SETCHECK,
            Some(WPARAM(BST_UNCHECKED)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            chk_indet,
            BM_SETCHECK,
            Some(WPARAM(BST_INDETERMINATE)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            rad_sel,
            BM_SETCHECK,
            Some(WPARAM(BST_CHECKED)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            rad_unsel,
            BM_SETCHECK,
            Some(WPARAM(BST_UNCHECKED)),
            Some(LPARAM(0)),
        );

        let url = HSTRING::from("https://synth.example.test/v2");
        SendMessageW(
            edt_url,
            WM_SETTEXT,
            Some(WPARAM(0)),
            Some(LPARAM(url.as_ptr() as isize)),
        );
        let secret = HSTRING::from(SYNTH_SECRET);
        SendMessageW(
            edt_secret,
            WM_SETTEXT,
            Some(WPARAM(0)),
            Some(LPARAM(secret.as_ptr() as isize)),
        );

        for opt in ["Low", "Medium", "High"] {
            let s = HSTRING::from(opt);
            SendMessageW(
                cmb_level,
                CB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(s.as_ptr() as isize)),
            );
        }
        SendMessageW(cmb_level, CB_SETCURSEL, Some(WPARAM(1)), Some(LPARAM(0)));

        for item in ["Item Alpha", "Item Beta", "Item Gamma"] {
            let s = HSTRING::from(item);
            SendMessageW(
                lb_items,
                LB_ADDSTRING,
                Some(WPARAM(0)),
                Some(LPARAM(s.as_ptr() as isize)),
            );
        }
        SendMessageW(lb_items, LB_SETCURSEL, Some(WPARAM(1)), Some(LPARAM(0)));
        let _ = EnableWindow(btn_disabled, false);
    }

    StandardControls {
        btn_apply,
        btn_lefttext,
        chk_on,
        chk_off,
        chk_indet,
        rad_sel,
        rad_unsel,
        edt_url,
        edt_secret,
        cmb_level,
        lb_items,
        btn_disabled,
        btn_outside,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ControlStateSnapshot {
    chk_on: isize,
    chk_off: isize,
    chk_indet: isize,
    rad_sel: isize,
    rad_unsel: isize,
    edt_url: String,
    edt_secret: String,
    cmb_sel: isize,
    lb_sel: isize,
    disabled_enabled: bool,
}

fn capture_win32_control_states(c: StandardControls) -> ControlStateSnapshot {
    unsafe {
        ControlStateSnapshot {
            chk_on: SendMessageW(c.chk_on, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0,
            chk_off: SendMessageW(c.chk_off, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0,
            chk_indet: SendMessageW(c.chk_indet, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0,
            rad_sel: SendMessageW(c.rad_sel, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0,
            rad_unsel: SendMessageW(c.rad_unsel, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0,
            edt_url: read_win32_text(c.edt_url),
            edt_secret: read_win32_text(c.edt_secret),
            cmb_sel: SendMessageW(c.cmb_level, CB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0,
            lb_sel: SendMessageW(c.lb_items, LB_GETCURSEL, Some(WPARAM(0)), Some(LPARAM(0))).0,
            disabled_enabled: IsWindowEnabled(c.btn_disabled).as_bool(),
        }
    }
}

fn parse_permille_box_from_line(line: &str) -> Option<[u32; 4]> {
    let at = line.rsplit(" @").next()?;
    let parts: Vec<u32> = at.split(',').filter_map(|p| p.parse().ok()).collect();
    if parts.len() == 4 {
        Some([parts[0], parts[1], parts[2], parts[3]])
    } else {
        None
    }
}

fn assert_permille_matches_rect_within_2px(
    line: &str,
    geom: CaptureGeometry,
    real_rc: RECT,
    label: &str,
) {
    let [l, t, r, b] = parse_permille_box_from_line(line)
        .unwrap_or_else(|| panic!("missing @l,t,r,b box for '{label}' in line: {line}"));
    let sw = f64::from(geom.source_size[0]);
    let sh = f64::from(geom.source_size[1]);
    let mapped_l = geom.origin[0] + ((f64::from(l) * sw) / 1000.0).round() as i32;
    let mapped_t = geom.origin[1] + ((f64::from(t) * sh) / 1000.0).round() as i32;
    let mapped_r = geom.origin[0] + ((f64::from(r) * sw) / 1000.0).round() as i32;
    let mapped_b = geom.origin[1] + ((f64::from(b) * sh) / 1000.0).round() as i32;
    assert!(
        (mapped_l - real_rc.left).abs() <= 2
            && (mapped_t - real_rc.top).abs() <= 2
            && (mapped_r - real_rc.right).abs() <= 2
            && (mapped_b - real_rc.bottom).abs() <= 2,
        "box mismatch > 2px for '{label}': mapped=[{mapped_l},{mapped_t},{mapped_r},{mapped_b}] vs real={real_rc:?} (permille=[{l},{t},{r},{b}], geom={geom:?})"
    );
}

fn collect_nodes<'a>(roots: &'a [UiNode], out: &mut Vec<&'a UiNode>) {
    for r in roots {
        out.push(r);
        collect_nodes(&r.children, out);
    }
}

fn strip_rust_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    while i < len {
        // Line comment `// ...`
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if i < len {
                out.push('\n');
                i += 1;
            }
            continue;
        }
        // Nested block comment `/* ... */`
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < len && depth > 0 {
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Raw string literal `r"..."` or `r#"..."#` (or `br#"..."#`)
        let raw_start = if bytes[i] == b'r' {
            Some(i + 1)
        } else if i + 1 < len && bytes[i] == b'b' && bytes[i + 1] == b'r' {
            Some(i + 2)
        } else {
            None
        };
        if let Some(mut j) = raw_start {
            let prev_ident =
                i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if !prev_ident {
                let mut hashes = 0usize;
                while j < len && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < len && bytes[j] == b'"' {
                    j += 1;
                    while j < len {
                        if bytes[j] == b'"' {
                            let mut h = 0usize;
                            while j + 1 + h < len && h < hashes && bytes[j + 1 + h] == b'#' {
                                h += 1;
                            }
                            if h == hashes {
                                j += 1 + hashes;
                                break;
                            }
                        }
                        if bytes[j] == b'\n' {
                            out.push('\n');
                        }
                        j += 1;
                    }
                    out.push(' ');
                    i = j;
                    continue;
                }
            }
        }
        // Standard string literal `"..."`
        if bytes[i] == b'"' {
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            out.push(' ');
            continue;
        }
        // Char literal `'x'` or `'\x'` (do NOT consume Rust lifetimes like `'a`).
        if bytes[i] == b'\'' {
            if i + 2 < len && bytes[i + 1] == b'\\' {
                let mut j = i + 2;
                while j < len && bytes[j] != b'\'' && bytes[j] != b'\n' {
                    j += 1;
                }
                if j < len && bytes[j] == b'\'' {
                    out.push(' ');
                    i = j + 1;
                    continue;
                }
            } else if i + 2 < len && bytes[i + 2] == b'\'' {
                out.push(' ');
                i += 3;
                continue;
            }
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn expand_use_tree(prefix: &str, tree: &str, out: &mut Vec<String>) {
    let trimmed = tree.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(brace_pos) = trimmed.find('{') {
        let head = trimmed[..brace_pos].trim().trim_end_matches("::");
        let close_pos = trimmed
            .rfind('}')
            .unwrap_or_else(|| panic!("unclosed '{{' in use tree: {trimmed}"));
        let inner = &trimmed[brace_pos + 1..close_pos];
        let next_prefix = if prefix.is_empty() {
            head.to_string()
        } else if head.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}::{head}")
        };
        let mut depth = 0usize;
        let mut part_start = 0usize;
        for (idx, ch) in inner.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    expand_use_tree(&next_prefix, &inner[part_start..idx], out);
                    part_start = idx + 1;
                }
                _ => {}
            }
        }
        expand_use_tree(&next_prefix, &inner[part_start..], out);
    } else {
        // Strip optional `as alias` and whitespace around `::`.
        let no_alias = trimmed.split(" as ").next().unwrap_or(trimmed).trim();
        let compact: String = no_alias.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.is_empty() {
            return;
        }
        if compact == "self" {
            if !prefix.is_empty() {
                out.push(prefix.to_string());
            }
        } else if prefix.is_empty() {
            out.push(compact);
        } else {
            out.push(format!("{prefix}::{compact}"));
        }
    }
}

fn parse_windows_imports_and_paths(code: &str) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    // 0. Refuse any `extern crate windows` (including `extern crate windows as ...`).
    let mut ec = 0usize;
    while let Some(rel) = code[ec..].find("extern") {
        let abs = ec + rel;
        let before_ok =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let after = abs + "extern".len();
        if before_ok && after < len && bytes[after].is_ascii_whitespace() {
            let rest = code[after..].trim_start();
            if let Some(after_crate) = rest.strip_prefix("crate")
                && after_crate.starts_with(char::is_whitespace)
            {
                let target = after_crate.trim_start();
                let crate_ident: String = target
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if crate_ident == "windows" {
                    return Err("forbidden `extern crate windows` declaration".into());
                }
            }
        }
        ec = abs + 1;
    }

    // 1. Parse every `use ...;` statement touching `windows`.
    let mut use_ranges: Vec<(usize, usize)> = Vec::new();
    while i < len {
        if code[i..].starts_with("use") {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after_use = i + 3;
            let after_ok = after_use < len && bytes[after_use].is_ascii_whitespace();
            if before_ok && after_ok {
                let mut j = after_use;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if let Some(semi_rel) = code[j..].find(';') {
                    let stmt_end = j + semi_rel;
                    let raw_tree = code[j..stmt_end].trim();
                    let norm_tree = raw_tree.strip_prefix("::").unwrap_or(raw_tree);

                    // Reject `use windows as ...`, `use ::windows as ...`, `use windows;`, or
                    // `use { ... windows ... }`.
                    if let Some(after_win) = norm_tree.strip_prefix("windows") {
                        let boundary = after_win.is_empty()
                            || after_win.starts_with("::")
                            || after_win.starts_with(char::is_whitespace);
                        if boundary {
                            if !after_win.starts_with("::") {
                                return Err(format!(
                                    "forbidden windows crate alias or bare import: `use {raw_tree};`"
                                ));
                            }
                            if raw_tree.contains('*') {
                                return Err(format!(
                                    "forbidden windows glob import: `use {raw_tree};`"
                                ));
                            }
                            expand_use_tree("", norm_tree, &mut found);
                            use_ranges.push((i, stmt_end + 1));
                            i = stmt_end + 1;
                            continue;
                        }
                    } else if raw_tree.contains("windows") {
                        // Catch grouped/nested imports such as `use {windows as w};` or
                        // `use {windows::*};`.
                        let mut expanded = Vec::new();
                        expand_use_tree("", norm_tree, &mut expanded);
                        for item in expanded {
                            let clean = item.strip_prefix("::").unwrap_or(&item);
                            if clean == "windows" || clean.starts_with("windows::") {
                                if clean == "windows" {
                                    return Err(format!(
                                        "forbidden windows crate alias or bare import: `use {raw_tree};`"
                                    ));
                                }
                                if clean.contains('*') || raw_tree.contains('*') {
                                    return Err(format!(
                                        "forbidden windows glob import: `use {raw_tree};`"
                                    ));
                                }
                                found.push(clean.to_string());
                            }
                        }
                        use_ranges.push((i, stmt_end + 1));
                        i = stmt_end + 1;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }

    // 2. Scan for any inline `windows::...` (or `::windows::...`) qualified paths outside `use`
    //    statements so nothing can bypass the `use` allowlist via fully qualified calls or globs.
    let in_use = |pos: usize| use_ranges.iter().any(|&(s, e)| pos >= s && pos < e);
    let mut k = 0usize;
    while let Some(rel) = code[k..].find("windows::") {
        let abs = k + rel;
        let before_ok =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        if before_ok && !in_use(abs) {
            let mut end = abs + "windows::".len();
            while end < len {
                let b = bytes[end];
                if b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b == b'*' {
                    end += 1;
                } else {
                    break;
                }
            }
            let path = code[abs..end].trim_end_matches(':').to_string();
            if path.contains('*') {
                return Err(format!("forbidden windows glob path: `{path}`"));
            }
            found.push(path);
            k = end;
        } else {
            k = abs + 1;
        }
    }

    Ok(found)
}

fn validate_windows_imports_allowlist(
    file_label: &str,
    code: &str,
    allowed: &[&str],
    require_non_empty: bool,
) -> Result<(), String> {
    let imports =
        parse_windows_imports_and_paths(code).map_err(|e| format!("{file_label}: {e}"))?;
    if require_non_empty && imports.is_empty() {
        return Err(format!(
            "{file_label}: parser extracted zero Windows imports"
        ));
    }
    for path in &imports {
        if path.contains('*') {
            return Err(format!(
                "{file_label}: forbidden windows glob import/path `{path}`"
            ));
        }
        if !allowed.contains(&path.as_str()) {
            return Err(format!(
                "{file_label}: unallowlisted Windows/COM import/path `{path}`"
            ));
        }
    }
    Ok(())
}

fn assert_no_forbidden_words(file_label: &str, code: &str, forbidden: &[&str]) {
    let bytes = code.as_bytes();
    for &word in forbidden {
        let needle = word.as_bytes();
        let mut start = 0usize;
        while let Some(pos) = code[start..].find(word) {
            let abs = start + pos;
            let before_ok =
                abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
            let after_idx = abs + needle.len();
            let after_ok = after_idx >= bytes.len()
                || !(bytes[after_idx].is_ascii_alphanumeric() || bytes[after_idx] == b'_');
            assert!(
                !(before_ok && after_ok),
                "Forbidden symbol '{word}' found in {file_label} at byte offset {abs}"
            );
            start = abs + 1;
        }
    }
}

#[test]
fn static_check_uia_ocr_and_core_enforce_import_allowlist_and_deny_list() {
    // Self-check that the parser catches forbidden imports, aliases, and globs.
    let probe = parse_windows_imports_and_paths(
        "use windows::Win32::UI::WindowsAndMessaging::{GetWindow, SetForegroundWindow};",
    )
    .expect("valid syntax probe");
    assert!(probe.contains(&"windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow".into()));

    const ALLOWED_UIA_IMPORTS: &[&str] = &[
        "windows::Win32::Foundation::CloseHandle",
        "windows::Win32::Foundation::E_ACCESSDENIED",
        "windows::Win32::Foundation::HANDLE",
        "windows::Win32::Foundation::HWND",
        "windows::Win32::Foundation::LPARAM",
        "windows::Win32::Foundation::RECT",
        "windows::Win32::Graphics::Dwm::DWMWA_CLOAKED",
        "windows::Win32::Graphics::Dwm::DwmGetWindowAttribute",
        "windows::Win32::Security::GetSidSubAuthority",
        "windows::Win32::Security::GetSidSubAuthorityCount",
        "windows::Win32::Security::GetTokenInformation",
        "windows::Win32::Security::TOKEN_ELEVATION",
        "windows::Win32::Security::TOKEN_MANDATORY_LABEL",
        "windows::Win32::Security::TOKEN_QUERY",
        "windows::Win32::Security::TokenElevation",
        "windows::Win32::Security::TokenIntegrityLevel",
        "windows::Win32::System::Com::CLSCTX_INPROC_SERVER",
        "windows::Win32::System::Com::CoCreateInstance",
        "windows::Win32::System::Threading::GetCurrentProcess",
        "windows::Win32::System::Threading::OpenProcess",
        "windows::Win32::System::Threading::OpenProcessToken",
        "windows::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION",
        "windows::Win32::System::Variant::VARIANT",
        "windows::Win32::System::Variant::VT_BOOL",
        "windows::Win32::System::Variant::VT_BSTR",
        "windows::Win32::System::Variant::VT_I2",
        "windows::Win32::System::Variant::VT_I4",
        "windows::Win32::System::Variant::VT_INT",
        "windows::Win32::System::Variant::VT_R4",
        "windows::Win32::System::Variant::VT_R8",
        "windows::Win32::System::Variant::VT_UI4",
        "windows::Win32::System::Variant::VT_UINT",
        "windows::Win32::UI::Accessibility::AutomationElementMode_Full",
        "windows::Win32::UI::Accessibility::CUIAutomation8",
        "windows::Win32::UI::Accessibility::ExpandCollapseState_Collapsed",
        "windows::Win32::UI::Accessibility::ExpandCollapseState_Expanded",
        "windows::Win32::UI::Accessibility::ExpandCollapseState_LeafNode",
        "windows::Win32::UI::Accessibility::ExpandCollapseState_PartiallyExpanded",
        "windows::Win32::UI::Accessibility::IUIAutomation2",
        "windows::Win32::UI::Accessibility::IUIAutomationCacheRequest",
        "windows::Win32::UI::Accessibility::IUIAutomationCondition",
        "windows::Win32::UI::Accessibility::IUIAutomationElement",
        "windows::Win32::UI::Accessibility::IUIAutomationTextPattern",
        "windows::Win32::UI::Accessibility::ToggleState_Indeterminate",
        "windows::Win32::UI::Accessibility::ToggleState_Off",
        "windows::Win32::UI::Accessibility::ToggleState_On",
        "windows::Win32::UI::Accessibility::TreeScope",
        "windows::Win32::UI::Accessibility::TreeScope_Children",
        "windows::Win32::UI::Accessibility::TreeScope_Descendants",
        "windows::Win32::UI::Accessibility::TreeScope_Element",
        "windows::Win32::UI::Accessibility::UIA_BoundingRectanglePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ButtonControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID",
        "windows::Win32::UI::Accessibility::UIA_CheckBoxControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ClassNamePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ComboBoxControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ControlTypePropertyId",
        "windows::Win32::UI::Accessibility::UIA_CustomControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_DataGridControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_DataItemControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_DocumentControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_EditControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ExpandCollapseExpandCollapseStatePropertyId",
        "windows::Win32::UI::Accessibility::UIA_GroupControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_HasKeyboardFocusPropertyId",
        "windows::Win32::UI::Accessibility::UIA_HeaderControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_HeaderItemControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_HyperlinkControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ImageControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_IsDialogPropertyId",
        "windows::Win32::UI::Accessibility::UIA_IsEnabledPropertyId",
        "windows::Win32::UI::Accessibility::UIA_IsOffscreenPropertyId",
        "windows::Win32::UI::Accessibility::UIA_IsPasswordPropertyId",
        "windows::Win32::UI::Accessibility::UIA_LegacyIAccessibleStatePropertyId",
        "windows::Win32::UI::Accessibility::UIA_LegacyIAccessibleValuePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ListControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ListItemControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_LocalizedControlTypePropertyId",
        "windows::Win32::UI::Accessibility::UIA_MenuBarControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_MenuControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_MenuItemControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_NamePropertyId",
        "windows::Win32::UI::Accessibility::UIA_NativeWindowHandlePropertyId",
        "windows::Win32::UI::Accessibility::UIA_PROPERTY_ID",
        "windows::Win32::UI::Accessibility::UIA_PaneControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ProgressBarControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_RadioButtonControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_RangeValueMaximumPropertyId",
        "windows::Win32::UI::Accessibility::UIA_RangeValueMinimumPropertyId",
        "windows::Win32::UI::Accessibility::UIA_RangeValueValuePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ScrollBarControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ScrollHorizontalViewSizePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ScrollHorizontallyScrollablePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ScrollVerticalScrollPercentPropertyId",
        "windows::Win32::UI::Accessibility::UIA_ScrollVerticalViewSizePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ScrollVerticallyScrollablePropertyId",
        "windows::Win32::UI::Accessibility::UIA_SelectionItemIsSelectedPropertyId",
        "windows::Win32::UI::Accessibility::UIA_SeparatorControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_SliderControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_SpinnerControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_SplitButtonControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_StatusBarControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TabControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TabItemControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TableControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TextControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TextPatternId",
        "windows::Win32::UI::Accessibility::UIA_ThumbControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TitleBarControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ToggleToggleStatePropertyId",
        "windows::Win32::UI::Accessibility::UIA_ToolBarControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TreeControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_TreeItemControlTypeId",
        "windows::Win32::UI::Accessibility::UIA_ValueIsReadOnlyPropertyId",
        "windows::Win32::UI::Accessibility::UIA_ValueValuePropertyId",
        "windows::Win32::UI::Accessibility::UIA_WindowControlTypeId",
        "windows::Win32::UI::WindowsAndMessaging::EnumWindows",
        "windows::Win32::UI::WindowsAndMessaging::GA_ROOT",
        "windows::Win32::UI::WindowsAndMessaging::GWL_STYLE",
        "windows::Win32::UI::WindowsAndMessaging::GW_OWNER",
        "windows::Win32::UI::WindowsAndMessaging::GetAncestor",
        "windows::Win32::UI::WindowsAndMessaging::GetClassNameW",
        "windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow",
        "windows::Win32::UI::WindowsAndMessaging::GetShellWindow",
        "windows::Win32::UI::WindowsAndMessaging::GetWindow",
        "windows::Win32::UI::WindowsAndMessaging::GetWindowDisplayAffinity",
        "windows::Win32::UI::WindowsAndMessaging::GetWindowLongW",
        "windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId",
        "windows::Win32::UI::WindowsAndMessaging::IsIconic",
        "windows::Win32::UI::WindowsAndMessaging::IsWindow",
        "windows::Win32::UI::WindowsAndMessaging::IsWindowVisible",
        "windows::Win32::UI::WindowsAndMessaging::RealGetWindowClassW",
        "windows::core::BOOL",
        "windows::core::Result",
    ];

    const ALLOWED_OCR_IMPORTS: &[&str] = &[
        "windows::Graphics::Imaging::BitmapBufferAccessMode",
        "windows::Graphics::Imaging::BitmapPixelFormat",
        "windows::Graphics::Imaging::SoftwareBitmap",
        "windows::Media::Ocr::OcrEngine",
        "windows::Media::Ocr::OcrResult",
        "windows::Win32::Foundation::E_FAIL",
        "windows::Win32::System::Com::CoIncrementMTAUsage",
        "windows::Win32::System::WinRT::IMemoryBufferByteAccess",
        "windows::Win32::System::WinRT::RO_INIT_MULTITHREADED",
        "windows::Win32::System::WinRT::RoInitialize",
        "windows::Win32::System::WinRT::RoUninitialize",
        "windows::core::Error",
        "windows::core::Error::from",
        "windows::core::Interface",
        "windows::core::Result",
    ];

    const COMMON_DENY_LIST: &[&str] = &[
        "SetForegroundWindow",
        "SetActiveWindow",
        "SetFocus",
        "SendInput",
        "keybd_event",
        "mouse_event",
        "ShowWindow",
        "SetWindowPos",
        "SwitchDesktop",
        "SetThreadDesktop",
        "GetThreadDesktop",
        "CreateDesktopW",
        "OpenClipboard",
        "SetClipboardData",
        "EmptyClipboard",
        "SendMessageW",
        "PostMessageW",
        "Invoke",
        "SetValue",
        "Select",
        "Toggle",
        "Expand",
        "Collapse",
        "ScrollIntoView",
        "DoDefaultAction",
        "SetScrollPercent",
        "AddToSelection",
        "RemoveFromSelection",
        "Realize",
        "Move",
        "Resize",
        "Rotate",
        "IUIAutomationInvokePattern",
        "IUIAutomationTogglePattern",
        "IUIAutomationValuePattern",
        "IUIAutomationScrollPattern",
        "IUIAutomationScrollItemPattern",
        "IUIAutomationExpandCollapsePattern",
        "IUIAutomationSelectionItemPattern",
        "IUIAutomationVirtualizedItemPattern",
        "IUIAutomationLegacyIAccessiblePattern",
        "IUIAutomationWindowPattern",
        "IUIAutomationTransformPattern",
        "IUIAutomationRangeValuePattern",
    ];

    let uia_code = strip_rust_comments_and_strings(include_str!("../src/uia.rs"));
    let ocr_code = strip_rust_comments_and_strings(include_str!("../src/ocr.rs"));
    let core_code =
        strip_rust_comments_and_strings(include_str!("../../screenz-core/src/agent_text.rs"));

    // Allowlist check on every Windows/COM import and qualified path in uia.rs.
    validate_windows_imports_allowlist(
        "crates/screenz-win/src/uia.rs",
        &uia_code,
        ALLOWED_UIA_IMPORTS,
        true,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    // Allowlist check on every Windows/COM/WinRT import and qualified path in ocr.rs.
    validate_windows_imports_allowlist(
        "crates/screenz-win/src/ocr.rs",
        &ocr_code,
        ALLOWED_OCR_IMPORTS,
        true,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    // Pure-Rust core must have ZERO Windows/COM imports, aliases, or globs.
    validate_windows_imports_allowlist(
        "crates/screenz-core/src/agent_text.rs",
        &core_code,
        &[],
        false,
    )
    .unwrap_or_else(|e| panic!("{e}"));

    // Mutated-source negative self-tests proving aliases, extern crate, and globs are refused.
    for bad_snippet in [
        "use windows as w;",
        "use ::windows as w;",
        "extern crate windows as win;",
        "extern crate windows;",
        "use windows::*;",
        "use windows::Win32::UI::WindowsAndMessaging::*;",
        "use {windows as w};",
        "use ::windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;",
        "let _ = windows::Win32::UI::WindowsAndMessaging::*;",
    ] {
        let mutated_uia = format!("{uia_code}\n{bad_snippet}\n");
        assert!(
            validate_windows_imports_allowlist(
                "mutated uia.rs",
                &mutated_uia,
                ALLOWED_UIA_IMPORTS,
                true,
            )
            .is_err(),
            "static validator must reject mutated uia.rs snippet: {bad_snippet}"
        );
        let mutated_core = format!("{core_code}\n{bad_snippet}\n");
        assert!(
            validate_windows_imports_allowlist("mutated agent_text.rs", &mutated_core, &[], false)
                .is_err(),
            "static validator must reject mutated agent_text.rs snippet: {bad_snippet}"
        );
    }

    // Deny-list checks on uia.rs, ocr.rs, and screenz-core/src/agent_text.rs.
    assert_no_forbidden_words("crates/screenz-win/src/uia.rs", &uia_code, COMMON_DENY_LIST);
    assert_no_forbidden_words(
        "crates/screenz-win/src/uia.rs",
        &uia_code,
        &["Scroll", "Close"],
    );
    assert_no_forbidden_words("crates/screenz-win/src/ocr.rs", &ocr_code, COMMON_DENY_LIST);
    assert_no_forbidden_words(
        "crates/screenz-core/src/agent_text.rs",
        &core_code,
        COMMON_DENY_LIST,
    );
    assert_no_forbidden_words(
        "crates/screenz-core/src/agent_text.rs",
        &core_code,
        &["Scroll", "Close"],
    );
}

#[test]
fn private_desktop_standard_win32_controls_states_password_offscreen_boxes_and_invariance() {
    run_on_private_desktop(
        "ScreenzStdCtrl",
        "private_desktop_standard_win32_controls_states_password_offscreen_boxes_and_invariance",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            let (ready_tx, ready_rx) = mpsc::channel::<(
                usize,
                RECT,
                RECT,
                RECT,
                ControlStateSnapshot,
                mpsc::Sender<mpsc::Sender<ControlStateSnapshot>>,
            )>();

            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzPrivStd_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Synthetic Controls Dialog"),
                        WS_OVERLAPPEDWINDOW,
                        120,
                        90,
                        560,
                        460,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                let ctrls = unsafe { create_standard_controls(hwnd, hinst) };
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }

                let mut win_rc = RECT::default();
                let mut apply_rc = RECT::default();
                let mut chk_rc = RECT::default();
                unsafe {
                    GetWindowRect(hwnd, &mut win_rc).unwrap();
                    GetWindowRect(ctrls.btn_apply, &mut apply_rc).unwrap();
                    GetWindowRect(ctrls.chk_on, &mut chk_rc).unwrap();
                }
                let before = capture_win32_control_states(ctrls);

                let (state_req_tx, state_req_rx) =
                    mpsc::channel::<mpsc::Sender<ControlStateSnapshot>>();
                let _ = ready_tx.send((
                    hwnd.0 as usize,
                    win_rc,
                    apply_rc,
                    chk_rc,
                    before,
                    state_req_tx,
                ));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    if let Ok(reply) = state_req_rx.try_recv() {
                        let _ = reply.send(capture_win32_control_states(ctrls));
                    }
                }
            });

            let (hwnd_raw, win_rc, apply_rc, chk_rc, states_before, state_req_tx) =
                ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ui_guard = WindowThreadGuard::new(vec![hwnd_raw], ui_thread);

            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let geom = CaptureGeometry::new(
                [win_rc.left, win_rc.top],
                [
                    (win_rc.right - win_rc.left) as u32,
                    (win_rc.bottom - win_rc.top) as u32,
                ],
                [
                    (win_rc.right - win_rc.left) as u32,
                    (win_rc.bottom - win_rc.top) as u32,
                ],
            );

            let mut extractor = TextExtractor::new();
            let snap = extractor
                .extract_uia_snapshot(hwnd, "Synthetic Controls Dialog", geom)
                .expect("UIA snapshot on private desktop");

            // Measure 20 runs for median latency.
            let mut times_us = Vec::with_capacity(20);
            for _ in 0..20 {
                let t0 = Instant::now();
                let _ = extractor
                    .extract_window_text(
                        hwnd,
                        "Synthetic Controls Dialog",
                        geom,
                        None,
                        TextMode::Uia,
                        || Err("no ocr".into()),
                    )
                    .expect("timed UIA run");
                times_us.push(t0.elapsed().as_micros());
            }
            times_us.sort_unstable();
            let median_ms = times_us[10] as f64 / 1000.0;
            drop(extractor);

            // Query control states after extraction (wake message loop with harmless WM_APP+1).
            let (reply_tx, reply_rx) = mpsc::channel();
            state_req_tx.send(reply_tx).unwrap();
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP + 1, WPARAM(0), LPARAM(0));
            }
            let states_after = reply_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            drop(ui_guard);

            assert_eq!(
                states_before, states_after,
                "UIA read must leave every Win32 control state identical"
            );

            let formatted = format_snapshot(&snap);
            let text = &formatted.text;
            eprintln!("synthetic 23-element dialog median UIA extraction: {median_ms:.2} ms");
            assert!(
                median_ms < 1_000.0,
                "median UIA extraction {median_ms:.2} ms exceeded 1,000 ms bound"
            );

            // Standard Win32 controls & states
            assert!(text.contains("win \"Synthetic Controls Dialog\""));
            assert!(
                !text.contains("grp = \"Synthetic Controls Dialog\""),
                "redundant TitleBar value must be suppressed"
            );
            assert!(text.contains("btn \"Apply Changes\" @"));
            // BS_LEFTTEXT shares 0x0020 with ES_PASSWORD; button must NOT be marked password!
            let left_line = text
                .lines()
                .find(|l| l.contains("\"Left Label Button\""))
                .expect("Left Label Button present");
            assert!(
                !left_line.contains("password"),
                "BS_LEFTTEXT button falsely flagged as password: {left_line}"
            );
            assert!(text.contains("chk [x] \"Enable Sync\" @"));
            assert!(text.contains("chk [ ] \"Auto Upload\" @"));
            assert!(text.contains("chk [-] \"Partial Share\" @"));
            assert!(text.contains("rad (*) \"Keep Newest\" @"));
            assert!(text.contains("rad ( ) \"Ask Always\" @"));
            assert!(text.contains("= \"https://synth.example.test/v2\""));
            assert!(text.contains("= <redacted> (password)"));
            assert!(
                !text.contains(SYNTH_SECRET),
                "password secret leaked into output:\n{text}"
            );
            assert!(text.contains("= \"Medium\""));
            assert!(text.contains("item \"Item Alpha\""));
            assert!(text.contains("item \"Item Beta\" (selected)"));
            assert!(text.contains("item \"Item Gamma\""));
            assert!(text.contains("btn \"Reset All\" (disabled) @"));
            assert!(text.contains("--- Offscreen ---"));
            let off_line = text
                .lines()
                .find(|l| l.contains("\"Outside Client\""))
                .expect("Outside Client control present");
            assert!(off_line.contains("(offscreen)"));
            assert!(
                !off_line.contains(" @"),
                "offscreen control must omit @box: {off_line}"
            );

            // Permille box accuracy within 2 px
            let apply_line = text
                .lines()
                .find(|l| l.contains("\"Apply Changes\""))
                .expect("Apply Changes line");
            assert_permille_matches_rect_within_2px(apply_line, geom, apply_rc, "Apply Changes");
            let chk_line = text
                .lines()
                .find(|l| l.contains("\"Enable Sync\""))
                .expect("Enable Sync line");
            assert_permille_matches_rect_within_2px(chk_line, geom, chk_rc, "Enable Sync");
        },
    );
}

#[test]
fn private_desktop_owned_popup_included_and_unowned_sibling_excluded() {
    run_on_private_desktop(
        "ScreenzPopups",
        "private_desktop_owned_popup_included_and_unowned_sibling_excluded",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            let (ready_tx, ready_rx) = mpsc::channel::<(usize, usize, usize, usize, RECT)>();
            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzPrivPopup_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let main_hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Main Owner Window"),
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        480,
                        340,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Main Action"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        140,
                        32,
                        Some(main_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                }

                // Direct owned popup (must be INCLUDED).
                let owned_popup = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Owned Confirm Popup"),
                        WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0),
                        160,
                        160,
                        260,
                        150,
                        Some(main_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Popup Confirm"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        140,
                        32,
                        Some(owned_popup),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                }

                // Direct owned popup with WDA_EXCLUDEFROMCAPTURE (must be EXCLUDED).
                let protected_popup = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Protected Owned Popup"),
                        WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0),
                        180,
                        180,
                        260,
                        150,
                        Some(main_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Protected Popup Secret"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        180,
                        32,
                        Some(protected_popup),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    SetWindowDisplayAffinity(protected_popup, WDA_EXCLUDEFROMCAPTURE).unwrap();
                }

                // Unowned sibling top-level window in the same process (must be EXCLUDED).
                let sibling = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Unowned Sibling Window"),
                        WS_OVERLAPPEDWINDOW,
                        600,
                        100,
                        360,
                        240,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Sibling Private Button"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        180,
                        32,
                        Some(sibling),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(main_hwnd, SW_SHOWNOACTIVATE);
                    let _ = ShowWindow(owned_popup, SW_SHOWNOACTIVATE);
                    let _ = ShowWindow(protected_popup, SW_SHOWNOACTIVATE);
                    let _ = ShowWindow(sibling, SW_SHOWNOACTIVATE);
                }

                let mut rc = RECT::default();
                unsafe { GetWindowRect(main_hwnd, &mut rc).unwrap() };
                let _ = ready_tx.send((
                    main_hwnd.0 as usize,
                    owned_popup.0 as usize,
                    protected_popup.0 as usize,
                    sibling.0 as usize,
                    rc,
                ));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let (main_raw, _owned_raw, _prot_raw, sib_raw, rc) =
                ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ui_guard = WindowThreadGuard::new(vec![sib_raw, main_raw], ui_thread);

            let hwnd = HWND(main_raw as *mut core::ffi::c_void);
            let geom = CaptureGeometry::new(
                [rc.left, rc.top],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
            );
            let mut extractor = TextExtractor::new();
            let snap = extractor
                .extract_uia_snapshot(hwnd, "Main Owner Window", geom)
                .expect("UIA snapshot with owned popup");
            drop(extractor);
            drop(ui_guard);

            let formatted = format_snapshot(&snap);
            let text = &formatted.text;
            assert!(text.contains("Main Action"), "missing main button:\n{text}");
            let popup_line = text
                .lines()
                .find(|l| l.contains("dlg \"Owned Confirm Popup\""))
                .unwrap_or_else(|| panic!("missing owned popup dialog:\n{text}"));
            assert!(
                popup_line.contains("(not-in-picture)"),
                "owned popup must carry (not-in-picture): {popup_line}"
            );
            assert!(
                !popup_line.contains(" @"),
                "owned popup must omit @box: {popup_line}"
            );
            let popup_btn = text
                .lines()
                .find(|l| l.contains("Popup Confirm"))
                .unwrap_or_else(|| panic!("missing owned popup button:\n{text}"));
            assert!(
                !popup_btn.contains(" @"),
                "owned popup button must omit @box: {popup_btn}"
            );
            assert!(
                !text.contains("Unowned Sibling Window")
                    && !text.contains("Sibling Private Button"),
                "unowned sibling leaked into output:\n{text}"
            );
            assert!(
                !text.contains("Protected Owned Popup") && !text.contains("Protected Popup Secret"),
                "protected owned popup leaked into output:\n{text}"
            );
        },
    );
}

#[test]
fn private_desktop_hung_wm_getobject_returns_inside_limit_and_next_call_succeeds() {
    run_on_private_desktop(
        "ScreenzHung",
        "private_desktop_hung_wm_getobject_returns_inside_limit_and_next_call_succeeds",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            // Thread 1: hung window delaying WM_GETOBJECT by 4 s.
            let (hung_tx, hung_rx) = mpsc::channel::<(usize, RECT)>();
            let hung_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzPrivHung_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(hung_getobject_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };
                let hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Hung Target"),
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        320,
                        220,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                let mut rc = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut rc).unwrap() };
                let _ = hung_tx.send((hwnd.0 as usize, rc));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            // Thread 2: healthy window on the same private desktop to prove zero stuck call afterwards.
            let (ok_tx, ok_rx) = mpsc::channel::<(usize, RECT)>();
            let ok_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzPrivHealthy_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };
                let hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Healthy Next Target"),
                        WS_OVERLAPPEDWINDOW,
                        450,
                        100,
                        320,
                        220,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Healthy Action"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        140,
                        32,
                        Some(hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                let mut rc = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut rc).unwrap() };
                let _ = ok_tx.send((hwnd.0 as usize, rc));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let (hung_raw, hung_rc) = hung_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let hung_guard = WindowThreadGuard::new(vec![hung_raw], hung_thread);
            let (ok_raw, ok_rc) = ok_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ok_guard = WindowThreadGuard::new(vec![ok_raw], ok_thread);

            let hung_hwnd = HWND(hung_raw as *mut core::ffi::c_void);
            let ok_hwnd = HWND(ok_raw as *mut core::ffi::c_void);
            let hung_geom = CaptureGeometry::new(
                [hung_rc.left, hung_rc.top],
                [
                    (hung_rc.right - hung_rc.left) as u32,
                    (hung_rc.bottom - hung_rc.top) as u32,
                ],
                [
                    (hung_rc.right - hung_rc.left) as u32,
                    (hung_rc.bottom - hung_rc.top) as u32,
                ],
            );
            let ok_geom = CaptureGeometry::new(
                [ok_rc.left, ok_rc.top],
                [
                    (ok_rc.right - ok_rc.left) as u32,
                    (ok_rc.bottom - ok_rc.top) as u32,
                ],
                [
                    (ok_rc.right - ok_rc.left) as u32,
                    (ok_rc.bottom - ok_rc.top) as u32,
                ],
            );

            let mut extractor = TextExtractor::new();
            let t0 = Instant::now();
            let hung_res = extractor.extract_window_text(
                hung_hwnd,
                "Hung Target",
                hung_geom,
                None,
                TextMode::Uia,
                || Err("no ocr".into()),
            );
            let hung_elapsed = t0.elapsed();
            assert!(
                hung_res.is_err(),
                "hung WM_GETOBJECT must return timeout/error, got {hung_res:?}"
            );

            // Immediately run a healthy UIA extraction on the SAME extractor.
            let t1 = Instant::now();
            let ok_res = extractor
                .extract_window_text(
                    ok_hwnd,
                    "Healthy Next Target",
                    ok_geom,
                    None,
                    TextMode::Uia,
                    || Err("no ocr".into()),
                )
                .expect("healthy target must succeed right after hung target");
            let next_elapsed = t1.elapsed();
            drop(extractor);
            drop(ok_guard);
            drop(hung_guard);

            assert!(
                hung_elapsed <= Duration::from_millis(2_000),
                "hung WM_GETOBJECT took {:?}, exceeding 2.0s limit",
                hung_elapsed
            );
            assert!(
                next_elapsed <= Duration::from_millis(1_000),
                "next call after hung target took {:?} (stuck worker?)",
                next_elapsed
            );
            assert!(
                ok_res.formatted.text.contains("btn \"Healthy Action\""),
                "healthy next call missing button:\n{}",
                ok_res.formatted.text
            );
        },
    );
}

#[test]
fn cloaked_direct_win32_control_proxies_states_password_and_box_accuracy() {
    let _ = screenz_win::enable_per_monitor_dpi_v2();

    let (tx, rx) = mpsc::channel::<(usize, Vec<(String, usize, RECT)>)>();
    let ui_thread = thread::spawn(move || {
        let hinst = unsafe { GetModuleHandleW(None).unwrap() };
        let class_name = HSTRING::from(format!("ScreenzCloakDirect_{}", next_unique_id()));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(plain_wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                w!("Cloaked Proxy Host"),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                560,
                460,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap()
        };
        let ctrls = unsafe { create_standard_controls(hwnd, hinst) };
        cloak_and_show_no_activate(hwnd);

        let mut list = Vec::new();
        for (tag, h) in [
            ("apply", ctrls.btn_apply),
            ("lefttext", ctrls.btn_lefttext),
            ("chk_on", ctrls.chk_on),
            ("chk_off", ctrls.chk_off),
            ("chk_indet", ctrls.chk_indet),
            ("rad_sel", ctrls.rad_sel),
            ("rad_unsel", ctrls.rad_unsel),
            ("edt_url", ctrls.edt_url),
            ("edt_secret", ctrls.edt_secret),
            ("cmb_level", ctrls.cmb_level),
            ("lb_items", ctrls.lb_items),
            ("btn_disabled", ctrls.btn_disabled),
            ("btn_outside", ctrls.btn_outside),
        ] {
            let mut r = RECT::default();
            unsafe { GetWindowRect(h, &mut r).unwrap() };
            list.push((tag.to_string(), h.0 as usize, r));
        }
        let _ = tx.send((hwnd.0 as usize, list));

        let mut msg = Default::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });

    let (parent_raw, items) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let _ui_guard = WindowThreadGuard::new(vec![parent_raw], ui_thread);
    let parent_hwnd = HWND(parent_raw as *mut core::ffi::c_void);
    let geom = window_geometry(parent_hwnd);

    let mut extractor = TextExtractor::new();
    for (tag, raw_h, rc) in items {
        let h = HWND(raw_h as *mut core::ffi::c_void);
        let snap = extractor
            .extract_uia_snapshot(h, &tag, geom)
            .unwrap_or_else(|e| panic!("direct proxy extraction failed for {tag}: {e}"));
        let formatted = format_snapshot(&snap);
        let text = &formatted.text;
        match tag.as_str() {
            "apply" => {
                assert!(text.contains("btn \"Apply Changes\" @"));
                let line = text.lines().find(|l| l.contains("Apply Changes")).unwrap();
                assert_permille_matches_rect_within_2px(line, geom, rc, "cloaked apply");
            }
            "lefttext" => {
                assert!(text.contains("btn \"Left Label Button\" @"));
                assert!(
                    !text.contains("password"),
                    "BS_LEFTTEXT must not be password"
                );
            }
            "chk_on" => assert!(text.contains("chk [x] \"Enable Sync\" @")),
            "chk_off" => assert!(text.contains("chk [ ] \"Auto Upload\" @")),
            "chk_indet" => assert!(text.contains("chk [-] \"Partial Share\" @")),
            "rad_sel" => assert!(text.contains("rad (*) \"Keep Newest\" @")),
            "rad_unsel" => assert!(text.contains("rad ( ) \"Ask Always\" @")),
            "edt_url" => assert!(text.contains("= \"https://synth.example.test/v2\"")),
            "edt_secret" => {
                assert!(text.contains("= <redacted> (password)"));
                assert!(!text.contains(SYNTH_SECRET));
            }
            "cmb_level" => assert!(text.contains("= \"Medium\"")),
            "lb_items" => {
                assert!(text.contains("item \"Item Alpha\""));
                assert!(text.contains("item \"Item Beta\" (selected)"));
                assert!(text.contains("item \"Item Gamma\""));
            }
            "btn_disabled" => assert!(text.contains("btn \"Reset All\" (disabled) @")),
            "btn_outside" => {
                assert!(text.contains("btn \"Outside Client\" (offscreen)"));
                let line = text.lines().find(|l| l.contains("Outside Client")).unwrap();
                assert!(!line.contains(" @"));
            }
            _ => unreachable!(),
        }
    }
    drop(extractor);
}

#[test]
fn cloaked_display_affinity_refuses_text_and_ocr_and_preserves_focus_and_clipboard() {
    let _ = screenz_win::enable_per_monitor_dpi_v2();

    let (tx, rx) = mpsc::channel::<usize>();
    let ui_thread = thread::spawn(move || {
        let hinst = unsafe { GetModuleHandleW(None).unwrap() };
        let class_name = HSTRING::from(format!("ScreenzCloakAff_{}", next_unique_id()));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(gdi_text_wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                w!("Cloaked Affinity Test"),
                WS_POPUP,
                100,
                100,
                420,
                260,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap()
        };
        cloak_and_show_no_activate(hwnd);
        let _ = tx.send(hwnd.0 as usize);

        let mut msg = Default::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });

    let hwnd_raw = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let _ui_guard = WindowThreadGuard::new(vec![hwnd_raw], ui_thread);
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
    let geom = window_geometry(hwnd);

    // 1. Focus & clipboard invariance before/after normal cloaked UIA + OCR extraction.
    //    Both extractions must succeed; if an interactive change happens during the first try,
    //    repeat the test body once before failing.
    let mut extractor = TextExtractor::new();
    let dummy_img = screenz_core::Bgra8Image::new_zeroed(420, 260).unwrap();
    let mut invariance_ok = false;
    for attempt in 0..2 {
        let fg_before = unsafe { GetForegroundWindow() };
        let clip_before = unsafe { GetClipboardSequenceNumber() };

        extractor
            .extract_window_text(
                hwnd,
                "Cloaked Affinity Test",
                geom,
                Some(&dummy_img),
                TextMode::Auto,
                || unreachable!(),
            )
            .expect("cloaked Auto extraction must succeed");
        extractor
            .extract_window_text(
                hwnd,
                "Cloaked Affinity Test",
                geom,
                Some(&dummy_img),
                TextMode::Ocr,
                || unreachable!(),
            )
            .expect("cloaked OCR extraction must succeed");

        let fg_after = unsafe { GetForegroundWindow() };
        let clip_after = unsafe { GetClipboardSequenceNumber() };
        if fg_before == fg_after && clip_before == clip_after {
            invariance_ok = true;
            break;
        }
        assert_eq!(
            attempt, 0,
            "foreground or clipboard changed on both attempts (fg: {fg_before:?}->{fg_after:?}, clip: {clip_before}->{clip_after})"
        );
    }
    assert!(invariance_ok);

    // 2. Display affinity refusal for BOTH WDA_MONITOR and WDA_EXCLUDEFROMCAPTURE across all modes.
    for affinity in [WDA_MONITOR, WDA_EXCLUDEFROMCAPTURE] {
        unsafe { SetWindowDisplayAffinity(hwnd, affinity).unwrap() };
        assert!(is_window_protected(hwnd));
        assert!(matches!(
            check_window_preconditions(hwnd),
            Err(TextExtractError::ProtectedWindow(_))
        ));

        for mode in [TextMode::Auto, TextMode::Uia, TextMode::Ocr] {
            let pixels_called = Arc::new(AtomicUsize::new(0));
            let called_ref = pixels_called.clone();
            let err = extractor
                .extract_window_text(hwnd, "Protected", geom, None, mode, move || {
                    called_ref.fetch_add(1, Ordering::SeqCst);
                    Ok(CapturedPixels {
                        image: screenz_core::Bgra8Image::new_zeroed(16, 16).unwrap(),
                        origin: None,
                    })
                })
                .unwrap_err();
            assert!(
                matches!(err, TextExtractError::ProtectedWindow(_)),
                "expected ProtectedWindow for affinity={affinity:?} mode={mode:?}, got {err:?}"
            );
            assert_eq!(
                pixels_called.load(Ordering::SeqCst),
                0,
                "protected window must never invoke OCR pixel fallback"
            );
        }
    }

    drop(extractor);
}

#[test]
fn cloaked_gdi_window_triggers_ocr_fallback_with_accurate_boxes() {
    let _ = screenz_win::enable_per_monitor_dpi_v2();
    let _mta = screenz_win::ocr::RoMta::enter();

    let (tx, rx) = mpsc::channel::<usize>();
    let ui_thread = thread::spawn(move || {
        let hinst = unsafe { GetModuleHandleW(None).unwrap() };
        let class_name = HSTRING::from(format!("ScreenzCloakGdi_{}", next_unique_id()));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(gdi_text_wndproc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        unsafe { RegisterClassW(&wc) };
        // WS_OVERLAPPEDWINDOW with GDI text and zero child controls also verifies that
        // TitleBar + System menu + Min/Max/Close count as chrome and trigger stub-tree OCR fallback.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                w!("GDI Canvas Window"),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                520,
                300,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap()
        };
        cloak_and_show_no_activate(hwnd);
        let _ = tx.send(hwnd.0 as usize);

        let mut msg = Default::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    });

    let hwnd_raw = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let _ui_guard = WindowThreadGuard::new(vec![hwnd_raw], ui_thread);
    let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);

    // Capture the cloaked GDI window via WGC (same path as screenz-cli).
    let monitors = enumerate_monitors().expect("enumerate_monitors");
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let adapter_luid = monitors
        .iter()
        .find(|m| m.hmonitor() == hmon)
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .unwrap_or(&monitors[0])
        .adapter_luid;
    let session = WgcCapture::start_for_window(adapter_luid, hwnd, true, Some(false))
        .expect("WgcCapture::start_for_window");
    let frame = session
        .wait_next_frame(Duration::from_secs(2))
        .expect("wait_next_frame");
    let image = session.read_frame(&frame).expect("read_frame");
    drop(frame);
    drop(session);

    let geom = CaptureGeometry::new(
        [100, 100],
        [image.width(), image.height()],
        [image.width(), image.height()],
    );

    let mut extractor = TextExtractor::new();
    let t0 = Instant::now();
    let res = extractor
        .extract_window_text(
            hwnd,
            "GDI Canvas Window",
            geom,
            Some(&image),
            TextMode::Auto,
            || unreachable!(),
        )
        .expect("auto extraction on GDI window");
    let _ocr_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let require_ocr = std::env::var("SCREENZ_REQUIRE_OCR").as_deref() == Ok("1");
    assert_eq!(res.fallback_reason.as_deref(), Some("uia_stub_tree"));
    if require_ocr || res.formatted.source == TextSource::Ocr {
        assert_eq!(res.formatted.source, TextSource::Ocr);
        let upper = res.formatted.text.to_uppercase();
        assert!(
            upper.contains("CLUSTER") && upper.contains("ALPHA") && upper.contains("ONLINE"),
            "OCR fallback missed GDI text:\n{}",
            res.formatted.text
        );
        // Check that OCR lines have valid permille boxes in vertical reading order.
        let line1 = res
            .formatted
            .text
            .lines()
            .find(|l| l.to_uppercase().contains("CLUSTER"))
            .unwrap();
        let line2 = res
            .formatted
            .text
            .lines()
            .find(|l| l.to_uppercase().contains("ALPHA"))
            .unwrap();
        let b1 = parse_permille_box_from_line(line1).expect("line1 box");
        let b2 = parse_permille_box_from_line(line2).expect("line2 box");
        assert!(
            b1[1] < b2[1],
            "expected CLUSTER above ALPHA: {b1:?} vs {b2:?}"
        );
    }

    drop(extractor);

    // Silence unused helper warning if collect_nodes isn't used elsewhere.
    let _ = (collect_nodes, ControlType::Window, ToggleState::On);
}

#[test]
fn preconditions_refuse_desktop_and_shell_windows() {
    // Only invokes check_window_preconditions; never walks any window tree.
    let desktop = unsafe { GetDesktopWindow() };
    assert!(
        !desktop.0.is_null(),
        "GetDesktopWindow must return a non-null handle"
    );
    let desktop_res = check_window_preconditions(desktop);
    assert!(
        matches!(desktop_res, Err(TextExtractError::InvalidWindow(_))),
        "expected InvalidWindow for GetDesktopWindow(), got {desktop_res:?}"
    );

    let shell = unsafe { GetShellWindow() };
    if !shell.0.is_null() {
        let shell_res = check_window_preconditions(shell);
        assert!(
            matches!(shell_res, Err(TextExtractError::InvalidWindow(_))),
            "expected InvalidWindow for GetShellWindow(), got {shell_res:?}"
        );
    }
}

#[test]
fn private_desktop_superclassed_edit_with_es_password_is_redacted() {
    run_on_private_desktop(
        "ScreenzSuperEdit",
        "private_desktop_superclassed_edit_with_es_password_is_redacted",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            let (ready_tx, ready_rx) = mpsc::channel::<(usize, usize, RECT)>();
            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let host_class = HSTRING::from(format!("ScreenzSuperHost_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(host_class.as_ptr()),
                    hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                // Superclass the standard Win32 EDIT control under a custom class name that does NOT
                // contain "Edit" so GetClassNameW misses it and RealGetWindowClassW must catch it.
                let mut edit_wc = WNDCLASSW::default();
                unsafe {
                    GetClassInfoW(None, w!("EDIT"), &mut edit_wc).expect("GetClassInfoW(EDIT)")
                };
                let super_class = HSTRING::from(format!("ScreenzVaultInput_{}", next_unique_id()));
                edit_wc.hInstance = hinst.into();
                edit_wc.lpszClassName = PCWSTR(super_class.as_ptr());
                let atom = unsafe { RegisterClassW(&edit_wc) };
                assert_ne!(atom, 0, "RegisterClassW for superclassed EDIT failed");

                let hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(host_class.as_ptr()),
                        w!("Superclassed Edit Host"),
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        420,
                        220,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                let super_edit = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(super_class.as_ptr()),
                        w!(""),
                        WINDOW_STYLE(
                            WS_CHILD.0 | WS_VISIBLE.0 | ES_AUTOHSCROLL | ES_PASSWORD | WS_BORDER.0,
                        ),
                        20,
                        30,
                        260,
                        28,
                        Some(hwnd),
                        Some(HMENU(301 as *mut core::ffi::c_void)),
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                let secret = HSTRING::from(SYNTH_SECRET);
                unsafe {
                    SendMessageW(
                        super_edit,
                        WM_SETTEXT,
                        Some(WPARAM(0)),
                        Some(LPARAM(secret.as_ptr() as isize)),
                    );
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }

                // Verify GetClassNameW returns the custom class while RealGetWindowClassW returns "Edit".
                let mut cls_buf = [0u16; 64];
                let cls_len = unsafe { GetClassNameW(super_edit, &mut cls_buf) } as usize;
                let cls_name = String::from_utf16_lossy(&cls_buf[..cls_len]);
                assert!(
                    !cls_name.to_ascii_lowercase().contains("edit"),
                    "custom class name must not contain 'edit': {cls_name}"
                );
                let mut real_buf = [0u16; 64];
                let real_len = unsafe { RealGetWindowClassW(super_edit, &mut real_buf) } as usize;
                let real_name = String::from_utf16_lossy(&real_buf[..real_len]);
                assert!(
                    real_name.eq_ignore_ascii_case("Edit"),
                    "RealGetWindowClassW expected Edit, got {real_name}"
                );

                let mut rc = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut rc).unwrap() };
                let _ = ready_tx.send((hwnd.0 as usize, super_edit.0 as usize, rc));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let (hwnd_raw, _edit_raw, rc) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ui_guard = WindowThreadGuard::new(vec![hwnd_raw], ui_thread);

            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let geom = CaptureGeometry::new(
                [rc.left, rc.top],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
            );
            let mut extractor = TextExtractor::new();
            let snap = extractor
                .extract_uia_snapshot(hwnd, "Superclassed Edit Host", geom)
                .expect("UIA snapshot for superclassed edit");
            drop(extractor);
            drop(ui_guard);

            let text = format_snapshot(&snap).text;
            assert!(
                text.contains("= <redacted> (password)"),
                "superclassed ES_PASSWORD edit must be redacted:\n{text}"
            );
            assert!(
                !text.contains(SYNTH_SECRET),
                "superclassed ES_PASSWORD secret leaked:\n{text}"
            );
        },
    );
}

#[test]
fn helper_cross_process_owned_window_entry() {
    let Ok(owner_hex) = std::env::var("SCREENZ_CROSS_PROC_OWNER_HWND") else {
        return;
    };
    let Ok(ready_path) = std::env::var("SCREENZ_CROSS_PROC_READY_FILE") else {
        return;
    };
    let owner_raw = usize::from_str_radix(owner_hex.trim(), 16).expect("parse owner hex");
    let owner_hwnd = HWND(owner_raw as *mut core::ffi::c_void);

    let hinst = unsafe { GetModuleHandleW(None).unwrap() };
    let cls = HSTRING::from(format!("ScreenzForeignOwned_{}", std::process::id()));
    let wc = WNDCLASSW {
        lpfnWndProc: Some(plain_wndproc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(cls.as_ptr()),
        hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let popup = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            w!("Foreign Owned Popup"),
            WINDOW_STYLE(WS_POPUP.0 | WS_CAPTION.0),
            180,
            180,
            260,
            150,
            Some(owner_hwnd),
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW cross-process owned popup")
    };
    unsafe {
        let _ = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("Foreign Process Secret"),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
            20,
            20,
            180,
            32,
            Some(popup),
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW foreign button");
        let _ = ShowWindow(popup, SW_SHOWNOACTIVATE);
    }

    // Self-timeout so this helper process exits on its own after 60 s even if orphaned.
    let popup_raw = popup.0 as usize;
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(60));
        let h = HWND(popup_raw as *mut core::ffi::c_void);
        unsafe {
            let _ = PostMessageW(Some(h), WM_STOP_TEST_WINDOW, WPARAM(0), LPARAM(0));
        }
        thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });

    let tmp_ready = format!("{ready_path}.tmp");
    std::fs::write(&tmp_ready, format!("{:x}", popup.0 as usize)).expect("write ready tmp");
    std::fs::rename(&tmp_ready, &ready_path).expect("rename ready file");

    let mut msg = Default::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[test]
fn private_desktop_cross_process_owned_window_excluded_and_measured() {
    run_on_private_desktop(
        "ScreenzCrossProc",
        "private_desktop_cross_process_owned_window_excluded_and_measured",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            let (ready_tx, ready_rx) = mpsc::channel::<(usize, RECT)>();
            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzCrossOwner_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let main_hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Cross Process Owner"),
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        480,
                        340,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Owner Action"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        140,
                        32,
                        Some(main_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(main_hwnd, SW_SHOWNOACTIVATE);
                }

                let mut rc = RECT::default();
                unsafe { GetWindowRect(main_hwnd, &mut rc).unwrap() };
                let _ = ready_tx.send((main_hwnd.0 as usize, rc));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let (main_raw, rc) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ui_guard = WindowThreadGuard::new(vec![main_raw], ui_thread);

            let ready_file = std::env::temp_dir().join(format!(
                "screenz_cross_proc_{}_{}.txt",
                std::process::id(),
                next_unique_id()
            ));
            let _ = std::fs::remove_file(&ready_file);
            let owner_hex = format!("{main_raw:x}");
            let ready_str = ready_file.to_string_lossy().into_owned();
            // Spawn helper inheriting this child's private desktop (lpDesktop = None).
            let helper = spawn_test_binary_on_desktop(
                None,
                "helper_cross_process_owned_window_entry",
                &[
                    ("SCREENZ_CROSS_PROC_OWNER_HWND", &owner_hex),
                    ("SCREENZ_CROSS_PROC_READY_FILE", &ready_str),
                ],
                None,
            );

            let deadline = Instant::now() + Duration::from_secs(10);
            let foreign_raw = loop {
                if let Ok(content) = std::fs::read_to_string(&ready_file) {
                    let trimmed = content.trim();
                    if !trimmed.is_empty() {
                        break usize::from_str_radix(trimmed, 16).expect("parse foreign hwnd hex");
                    }
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for cross-process helper window"
                );
                thread::sleep(Duration::from_millis(20));
            };
            let _ = std::fs::remove_file(&ready_file);

            let main_hwnd = HWND(main_raw as *mut core::ffi::c_void);
            let foreign_hwnd = HWND(foreign_raw as *mut core::ffi::c_void);

            // Verify ownership and distinct process IDs.
            let mut foreign_pid = 0u32;
            let _ = unsafe { GetWindowThreadProcessId(foreign_hwnd, Some(&mut foreign_pid)) };
            assert_ne!(foreign_pid, 0);
            assert_ne!(
                foreign_pid,
                std::process::id(),
                "helper window must belong to another process"
            );
            let actual_owner = unsafe { GetWindow(foreign_hwnd, GW_OWNER) }.ok();
            assert_eq!(
                actual_owner,
                Some(main_hwnd),
                "helper popup must be directly owned by main_hwnd"
            );

            // Measure directly with native UIAutomationCore whether the cross-process owned
            // window appears under main_hwnd in ControlView.
            let _mta = screenz_win::ocr::RoMta::enter();
            let automation: IUIAutomation2 =
                unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap() };
            let req = unsafe {
                let r = automation.CreateCacheRequest().unwrap();
                let cond = automation.ControlViewCondition().unwrap();
                r.SetTreeFilter(&cond).unwrap();
                r.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0))
                    .unwrap();
                r.SetAutomationElementMode(AutomationElementMode_Full)
                    .unwrap();
                r.AddProperty(UIA_NativeWindowHandlePropertyId).unwrap();
                r.AddProperty(UIA_NamePropertyId).unwrap();
                r
            };
            let root_el = unsafe {
                automation
                    .ElementFromHandleBuildCache(main_hwnd, &req)
                    .unwrap()
            };
            let mut native_found_foreign = false;
            if let Ok(arr) = unsafe { root_el.GetCachedChildren() } {
                let len = unsafe { arr.Length() }.unwrap_or(0).max(0);
                for i in 0..len {
                    if let Ok(child) = unsafe { arr.GetElement(i) } {
                        let h = unsafe { child.CachedNativeWindowHandle() }.unwrap_or_default();
                        let nm = unsafe { child.CachedName() }
                            .map(|b| String::from_utf16_lossy(&b))
                            .unwrap_or_default();
                        if h == foreign_hwnd || nm.contains("Foreign Owned Popup") {
                            native_found_foreign = true;
                        }
                    }
                }
            }
            eprintln!(
                "cross-process owned window measurement: native UIAutomationCore ControlView puts cross-process owned window below owner = {native_found_foreign}"
            );

            let geom = CaptureGeometry::new(
                [rc.left, rc.top],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
            );
            let mut extractor = TextExtractor::new();
            let snap = extractor
                .extract_uia_snapshot(main_hwnd, "Cross Process Owner", geom)
                .expect("UIA snapshot with cross-process owned popup");
            drop(extractor);

            unsafe {
                let _ = PostMessageW(
                    Some(foreign_hwnd),
                    WM_STOP_TEST_WINDOW,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            assert!(helper.wait(5_000), "helper process did not exit cleanly");
            assert_eq!(helper.exit_code(), Some(0));
            drop(helper);
            drop(ui_guard);

            let text = format_snapshot(&snap).text;
            assert!(
                text.contains("Owner Action"),
                "missing owner button:\n{text}"
            );
            assert!(
                !text.contains("Foreign Owned Popup") && !text.contains("Foreign Process Secret"),
                "cross-process owned window leaked into output:\n{text}"
            );
        },
    );
}

#[test]
fn private_desktop_multiline_edit_uses_document_budget_not_256_cap() {
    run_on_private_desktop(
        "ScreenzMultiEdit",
        "private_desktop_multiline_edit_uses_document_budget_not_256_cap",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            let payload = "M".repeat(600);
            let payload_for_ui = payload.clone();
            let (ready_tx, ready_rx) = mpsc::channel::<(usize, RECT)>();
            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzMultiHost_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Multiline Edit Host"),
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        460,
                        300,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                let multi_edit = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("EDIT"),
                        w!(""),
                        WINDOW_STYLE(
                            WS_CHILD.0
                                | WS_VISIBLE.0
                                | ES_MULTILINE
                                | ES_AUTOVSCROLL
                                | WS_BORDER.0
                                | WS_TABSTOP.0,
                        ),
                        20,
                        20,
                        380,
                        180,
                        Some(hwnd),
                        Some(HMENU(401 as *mut core::ffi::c_void)),
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                let text_h = HSTRING::from(&payload_for_ui);
                unsafe {
                    SendMessageW(
                        multi_edit,
                        WM_SETTEXT,
                        Some(WPARAM(0)),
                        Some(LPARAM(text_h.as_ptr() as isize)),
                    );
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }
                let mut rc = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut rc).unwrap() };
                let _ = ready_tx.send((hwnd.0 as usize, rc));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let (hwnd_raw, rc) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let ui_guard = WindowThreadGuard::new(vec![hwnd_raw], ui_thread);

            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let geom = CaptureGeometry::new(
                [rc.left, rc.top],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
                [(rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32],
            );
            let mut extractor = TextExtractor::new();
            let snap = extractor
                .extract_uia_snapshot(hwnd, "Multiline Edit Host", geom)
                .expect("UIA snapshot for ES_MULTILINE");
            drop(extractor);
            drop(ui_guard);

            let formatted = format_snapshot(&snap);
            assert!(
                formatted.text.contains(&payload),
                "600-char ES_MULTILINE edit must not be truncated at 256 chars:\n{}",
                formatted.text
            );
            assert!(!formatted.truncated);
        },
    );
}

#[test]
fn private_desktop_extraction_succeeds_and_preserves_focus_and_clipboard() {
    run_on_private_desktop(
        "ScreenzFocusClip",
        "private_desktop_extraction_succeeds_and_preserves_focus_and_clipboard",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            let (ready_tx, ready_rx) = mpsc::channel::<(usize, RECT)>();
            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzFocusHost_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Focus Invariance Dialog"),
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        420,
                        260,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Read Only Target Button"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        200,
                        32,
                        Some(hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                }

                let mut rc = RECT::default();
                unsafe { GetWindowRect(hwnd, &mut rc).unwrap() };
                let _ = ready_tx.send((hwnd.0 as usize, rc));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let (hwnd_raw, rc) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let _ui_guard = WindowThreadGuard::new(vec![hwnd_raw], ui_thread);
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;
            let geom = CaptureGeometry::new([rc.left, rc.top], [w, h], [w, h]);
            let dummy_img = screenz_core::Bgra8Image::new_zeroed(w, h).unwrap();

            let mut extractor = TextExtractor::new();
            let mut passed = false;
            for attempt in 0..2 {
                let fg_before = unsafe { GetForegroundWindow() };
                let clip_before = unsafe { GetClipboardSequenceNumber() };

                let uia_res = extractor
                    .extract_window_text(
                        hwnd,
                        "Focus Invariance Dialog",
                        geom,
                        Some(&dummy_img),
                        TextMode::Uia,
                        || unreachable!(),
                    )
                    .expect("private-desktop UIA extraction must succeed");
                assert!(uia_res.formatted.text.contains("Read Only Target Button"));

                let ocr_res = extractor
                    .extract_window_text(
                        hwnd,
                        "Focus Invariance Dialog",
                        geom,
                        Some(&dummy_img),
                        TextMode::Ocr,
                        || unreachable!(),
                    )
                    .expect("private-desktop OCR extraction must succeed");
                assert!(matches!(
                    ocr_res.formatted.source,
                    TextSource::Ocr | TextSource::None
                ));

                let fg_after = unsafe { GetForegroundWindow() };
                let clip_after = unsafe { GetClipboardSequenceNumber() };
                if fg_before == fg_after && clip_before == clip_after {
                    passed = true;
                    break;
                }
                assert_eq!(
                    attempt, 0,
                    "focus or clipboard changed across both attempts (fg: {fg_before:?}->{fg_after:?}, clip: {clip_before}->{clip_after})"
                );
            }
            assert!(passed);
            drop(extractor);
        },
    );
}

#[test]
fn private_desktop_captionless_owned_ws_popup_marked_not_in_picture_and_has_no_boxes() {
    run_on_private_desktop(
        "ScreenzCaplessPop",
        "private_desktop_captionless_owned_ws_popup_marked_not_in_picture_and_has_no_boxes",
        || {
            let _ = screenz_win::enable_per_monitor_dpi_v2();

            let (ready_tx, ready_rx) = mpsc::channel::<(usize, usize, RECT)>();
            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None).unwrap() };
                let class_name = HSTRING::from(format!("ScreenzCaplessHost_{}", next_unique_id()));
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hbrBackground: unsafe { HBRUSH(GetStockObject(WHITE_BRUSH).0) },
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let main_hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Captionless Popup Host"),
                        WS_OVERLAPPEDWINDOW,
                        100,
                        100,
                        500,
                        360,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Main Host Action"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        160,
                        32,
                        Some(main_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(main_hwnd, SW_SHOWNOACTIVATE);
                }

                // Owned WS_POPUP WITHOUT WS_CAPTION (overlapping the main window rect).
                let popup_hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("Captionless Flyout"),
                        WINDOW_STYLE(WS_POPUP.0 | WS_BORDER.0),
                        160,
                        160,
                        240,
                        120,
                        Some(main_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };
                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Flyout Action"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        20,
                        20,
                        160,
                        32,
                        Some(popup_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(popup_hwnd, SW_SHOWNOACTIVATE);
                }

                let mut rc = RECT::default();
                unsafe { GetWindowRect(main_hwnd, &mut rc).unwrap() };
                let _ = ready_tx.send((main_hwnd.0 as usize, popup_hwnd.0 as usize, rc));

                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let (main_raw, popup_raw, rc) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let _ui_guard = WindowThreadGuard::new(vec![popup_raw, main_raw], ui_thread);
            let main_hwnd = HWND(main_raw as *mut core::ffi::c_void);
            let w = (rc.right - rc.left).max(1) as u32;
            let h = (rc.bottom - rc.top).max(1) as u32;
            let geom = CaptureGeometry::new([rc.left, rc.top], [w, h], [w, h]);

            let mut extractor = TextExtractor::new();
            let snap = extractor
                .extract_uia_snapshot(main_hwnd, "Captionless Popup Host", geom)
                .expect("UIA snapshot for captionless owned popup");
            drop(extractor);

            let mut all_nodes = Vec::new();
            collect_nodes(&snap.roots, &mut all_nodes);
            let popup_node = all_nodes
                .iter()
                .find(|n| n.name == "Captionless Flyout")
                .unwrap_or_else(|| {
                    panic!(
                        "missing Captionless Flyout node in snapshot:\n{}",
                        format_snapshot(&snap).text
                    )
                });
            eprintln!(
                "measurement: captionless WS_POPUP native UIA control_type={:?} is_popup={} root_count={}",
                popup_node.control_type,
                popup_node.state.is_popup,
                snap.roots.len()
            );
            assert!(
                popup_node.state.is_popup,
                "captionless owned WS_POPUP must have is_popup=true (control_type={:?})",
                popup_node.control_type
            );

            let out = format_snapshot(&snap);
            let main_btn_line = out
                .text
                .lines()
                .find(|l| l.contains("\"Main Host Action\""))
                .unwrap_or_else(|| panic!("missing Main Host Action:\n{}", out.text));
            assert!(
                main_btn_line.contains(" @"),
                "target-window button must keep @box:\n{main_btn_line}"
            );

            let popup_line = out
                .text
                .lines()
                .find(|l| l.contains("\"Captionless Flyout\""))
                .unwrap_or_else(|| panic!("missing Captionless Flyout line:\n{}", out.text));
            assert!(
                popup_line.contains("not-in-picture"),
                "captionless popup line must carry (not-in-picture):\n{popup_line}\nfull:\n{}",
                out.text
            );
            assert!(
                !popup_line.contains(" @"),
                "captionless popup line must NOT have @box:\n{popup_line}"
            );

            let flyout_btn_line = out
                .text
                .lines()
                .find(|l| l.contains("\"Flyout Action\""))
                .unwrap_or_else(|| panic!("missing Flyout Action line:\n{}", out.text));
            assert!(
                !flyout_btn_line.contains(" @"),
                "button inside captionless popup must NOT have @box:\n{flyout_btn_line}"
            );
        },
    );
}

#[test]
fn helper_job_object_tree_entry() {
    let Ok(role) = std::env::var("SCREENZ_JOB_TEST_ROLE") else {
        return;
    };
    let Ok(pid_file) = std::env::var("SCREENZ_JOB_TEST_PID_FILE") else {
        return;
    };
    match role.as_str() {
        "child" => {
            // Spawn an unmanaged grandchild (no separate job object) and sleep until killed.
            let exe = std::env::current_exe().expect("current_exe");
            let mut cmd_line: Vec<u16> = format!(
                "\"{}\" --exact helper_job_object_tree_entry --nocapture",
                exe.display()
            )
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
            let env_block = build_unicode_env_block(&[
                ("SCREENZ_JOB_TEST_ROLE", "grandchild"),
                ("SCREENZ_JOB_TEST_PID_FILE", &pid_file),
            ]);
            let si = STARTUPINFOW {
                cb: size_of::<STARTUPINFOW>() as u32,
                ..Default::default()
            };
            let mut pi = PROCESS_INFORMATION::default();
            unsafe {
                CreateProcessW(
                    None,
                    Some(windows::core::PWSTR(cmd_line.as_mut_ptr())),
                    None,
                    None,
                    false,
                    CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                    Some(env_block.as_ptr().cast()),
                    None,
                    &si,
                    &mut pi,
                )
                .expect("CreateProcessW grandchild");
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
            }
            thread::sleep(Duration::from_secs(60));
        }
        "grandchild" => {
            let tmp = format!("{pid_file}.tmp");
            std::fs::write(&tmp, format!("{}", std::process::id())).expect("write grandchild pid");
            std::fs::rename(&tmp, &pid_file).expect("rename grandchild pid file");
            thread::sleep(Duration::from_secs(60));
        }
        _ => {}
    }
}

#[test]
fn job_object_kills_child_and_nested_helper_when_guard_drops() {
    let pid_path = std::env::temp_dir().join(format!(
        "screenz_job_test_{}_{}.pid",
        std::process::id(),
        next_unique_id()
    ));
    let pid_str = pid_path.to_string_lossy().into_owned();
    let mut child = spawn_test_binary_on_desktop(
        None,
        "helper_job_object_tree_entry",
        &[
            ("SCREENZ_JOB_TEST_ROLE", "child"),
            ("SCREENZ_JOB_TEST_PID_FILE", &pid_str),
        ],
        None,
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let grandchild_pid: u32 = loop {
        if let Ok(s) = std::fs::read_to_string(&pid_path)
            && let Ok(pid) = s.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "grandchild helper did not report its PID in time"
        );
        thread::sleep(Duration::from_millis(25));
    };
    let _ = std::fs::remove_file(&pid_path);

    let grandchild_handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, grandchild_pid) }
        .expect("OpenProcess(PROCESS_SYNCHRONIZE) on live grandchild");

    // Simulate timeout kill: killing/dropping ChildProcGuard must kill BOTH child and grandchild.
    child.kill_and_wait();
    drop(child);

    let gc_exited = unsafe { WaitForSingleObject(grandchild_handle, 5_000) == WAIT_OBJECT_0 };
    unsafe {
        let _ = CloseHandle(grandchild_handle);
    }
    assert!(
        gc_exited,
        "grandchild PID {grandchild_pid} survived after ChildProcGuard job closed"
    );
}

#[test]
fn private_desktop_text_pattern_get_text_unit_vs_codepoint_probe() {
    run_on_private_desktop(
        "textpat",
        "private_desktop_text_pattern_get_text_unit_vs_codepoint_probe",
        || {
            let (ready_tx, ready_rx) = mpsc::channel::<(usize, usize)>();
            let ui_thread = thread::spawn(move || {
                let richedit_mod = unsafe { LoadLibraryW(w!("Msftedit.dll")) }.ok();
                let hinst = unsafe { GetModuleHandleW(None) }.unwrap();
                let class_name: Vec<u16> = format!("ScreenzTextPatProbe_{}\0", next_unique_id())
                    .encode_utf16()
                    .collect();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: PCWSTR(class_name.as_ptr()),
                    hbrBackground: HBRUSH(unsafe { GetStockObject(WHITE_BRUSH) }.0),
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let main_hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        PCWSTR(class_name.as_ptr()),
                        w!("TextPattern Probe Host"),
                        WS_OVERLAPPEDWINDOW,
                        80,
                        80,
                        500,
                        300,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap()
                };

                // Prefer RICHEDIT50W (exposes native UIA TextPattern); fall back to EDIT if absent.
                let edit_hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("RICHEDIT50W"),
                        w!(""),
                        WINDOW_STYLE(
                            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | ES_MULTILINE | ES_AUTOVSCROLL,
                        ),
                        16,
                        16,
                        440,
                        200,
                        Some(main_hwnd),
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .or_else(|_| {
                        CreateWindowExW(
                            WINDOW_EX_STYLE(0),
                            w!("EDIT"),
                            w!(""),
                            WINDOW_STYLE(
                                WS_CHILD.0
                                    | WS_VISIBLE.0
                                    | WS_BORDER.0
                                    | ES_MULTILINE
                                    | ES_AUTOVSCROLL,
                            ),
                            16,
                            16,
                            440,
                            200,
                            Some(main_hwnd),
                            None,
                            Some(hinst.into()),
                            None,
                        )
                    })
                    .unwrap()
                };

                // 10 emoji = 10 Unicode code points = 20 UTF-16 code units.
                let ten_emoji: Vec<u16> = "\u{1F600}"
                    .repeat(10)
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                unsafe {
                    SendMessageW(
                        edit_hwnd,
                        WM_SETTEXT,
                        Some(WPARAM(0)),
                        Some(LPARAM(ten_emoji.as_ptr() as isize)),
                    );
                    let _ = ShowWindow(main_hwnd, SW_SHOWNOACTIVATE);
                }

                let _ = ready_tx.send((main_hwnd.0 as usize, edit_hwnd.0 as usize));
                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                if let Some(m) = richedit_mod {
                    unsafe {
                        let _ = FreeLibrary(m);
                    }
                }
            });

            let (main_raw, edit_raw) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let _ui_guard = WindowThreadGuard::new(vec![main_raw], ui_thread);
            let edit_hwnd = HWND(edit_raw as *mut core::ffi::c_void);

            let _mta = screenz_win::ocr::RoMta::enter();
            let auto: IUIAutomation2 =
                unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }.unwrap();
            let elem = unsafe { auto.ElementFromHandle(edit_hwnd) }.unwrap();
            let pat: IUIAutomationTextPattern =
                unsafe { elem.GetCurrentPatternAs(UIA_TextPatternId) }
                    .expect("RICHEDIT50W/EDIT exposes IUIAutomationTextPattern");
            let range = unsafe { pat.DocumentRange() }.unwrap();

            let full = unsafe { range.GetText(100) }.unwrap();
            let lim10 = unsafe { range.GetText(10) }.unwrap();
            let lim11 = unsafe { range.GetText(11) }.unwrap();

            let full_s = String::from_utf16_lossy(&full);
            let lim10_s = String::from_utf16_lossy(&lim10);
            let lim11_s = String::from_utf16_lossy(&lim11);
            eprintln!(
                "measurement: TextPattern GetText on 10 emoji (20 UTF-16 units): GetText(100)={} units ({} chars), GetText(10)={} units ({} chars), GetText(11)={} units ({} chars)",
                full.len(),
                full_s.chars().count(),
                lim10.len(),
                lim10_s.chars().count(),
                lim11.len(),
                lim11_s.chars().count(),
            );
            assert_eq!(full.len(), 20, "10 emoji must be 20 UTF-16 code units");
            assert_eq!(full_s.chars().count(), 10);
            // Proved empirically on RICHEDIT50W: GetText(maxLength) counts UTF-16 code units
            // (GetText(10) returns 10 units = 5 emoji, and GetText(11) backs off to 10 units
            // rather than splitting the 6th surrogate pair).
            assert_eq!(lim10.len(), 10);
            assert_eq!(lim10_s.chars().count(), 5);
            assert!(lim11.len() == 10 || lim11.len() == 11);
        },
    );
}

#[test]
fn uia_caches_chromium_top_level_class_name_and_marks_missing_web_content_in_uia_mode() {
    run_on_private_desktop(
        "chrcls",
        "uia_caches_chromium_top_level_class_name_and_marks_missing_web_content_in_uia_mode",
        || {
            let (ready_tx, ready_rx) = mpsc::channel::<usize>();
            let ui_thread = thread::spawn(move || {
                let hinst = unsafe { GetModuleHandleW(None) }.unwrap();
                let class_name = w!("Chrome_WidgetWin_1");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(plain_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: class_name,
                    hbrBackground: HBRUSH(unsafe { GetStockObject(WHITE_BRUSH) }.0),
                    ..Default::default()
                };
                unsafe { RegisterClassW(&wc) };

                let main_hwnd = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        class_name,
                        w!("Synthetic Chromium Host"),
                        WS_OVERLAPPEDWINDOW,
                        20,
                        20,
                        640,
                        480,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                }
                .expect("CreateWindowExW synthetic Chrome_WidgetWin_1 window");

                unsafe {
                    let _ = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        w!("BUTTON"),
                        w!("Synthetic Toolbar Button"),
                        WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | BS_PUSHBUTTON),
                        16,
                        16,
                        180,
                        32,
                        Some(main_hwnd),
                        Some(HMENU(101 as *mut core::ffi::c_void)),
                        Some(hinst.into()),
                        None,
                    )
                    .unwrap();
                    let _ = ShowWindow(main_hwnd, SW_SHOWNOACTIVATE);
                }

                let _ = ready_tx.send(main_hwnd.0 as usize);
                let mut msg = Default::default();
                while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            });

            let hwnd_raw = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let _guard = WindowThreadGuard::new(vec![hwnd_raw], ui_thread);
            let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
            let geom = CaptureGeometry::new([20, 20], [640, 480], [640, 480]);

            let mut extractor = TextExtractor::new();
            let res = extractor
                .extract_window_text(
                    hwnd,
                    "Synthetic Chromium Host",
                    geom,
                    None,
                    TextMode::Uia,
                    || unreachable!(),
                )
                .expect("UIA mode returns synthetic Chromium chrome with missing-content note");
            assert!(
                res.formatted.text.contains("Synthetic Toolbar Button"),
                "expected synthetic button:\n{}",
                res.formatted.text
            );
            assert!(
                res.formatted
                    .text
                    .contains(screenz_win::uia::BROWSER_CONTENT_NOT_READY_NOTE),
                "real COM UIA must detect Chrome_WidgetWin_1 via cached class name and emit note:\n{}",
                res.formatted.text
            );
        },
    );
}

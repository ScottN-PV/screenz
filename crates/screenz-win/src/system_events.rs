//! Hidden window that receives the system notifications after which capture sessions can be
//! stale: display changes, session unlock, resume, display power-on and desktop switches.
//!
//! The window lives on the thread that owns the engine. Its window procedure only appends to a
//! queue; the engine reads the queue on its next tick. The procedure therefore never calls into
//! the engine, also when Windows delivers a message inside another call.

use core::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::Once;

use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    HPOWERNOTIFY, POWERBROADCAST_SETTING, RegisterPowerSettingNotification,
    UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow,
    EVENT_SYSTEM_DESKTOPSWITCH, GWLP_USERDATA, GetWindowLongPtrW, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, PBT_POWERSETTINGCHANGE, RegisterClassW, RegisterWindowMessageW,
    SetWindowLongPtrW, WINEVENT_OUTOFCONTEXT, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_DWMCOMPOSITIONCHANGED, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use windows::core::{PCWSTR, w};

use crate::WinError;
use crate::core::SystemEvent;
use crate::static_assert::assert_not_impl;

fn taskbar_created() -> u32 {
    static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}
static REGISTER_CLASS: Once = Once::new();
const CLASS_NAME: PCWSTR = w!("ScreenzSystemEventWindow");
const CONSOLE_DISPLAY_ON: u32 = 1;

type EventQueue = RefCell<VecDeque<SystemEvent>>;

thread_local! {
    /// Queues of the event windows on this thread. The desktop-switch hook has no window handle
    /// to find its queue through, so it reports to every window of its thread.
    static DESKTOP_SWITCH_QUEUES: RefCell<Vec<Weak<EventQueue>>> = const { RefCell::new(Vec::new()) };
}

struct WindowState {
    queue: Rc<EventQueue>,
    /// Windows sends the current display state right after registration. Remembering the last
    /// state lets that first message pass without a recovery.
    last_console_display_state: Cell<Option<u32>>,
    wts_registered: Cell<bool>,
    power_notify: Cell<Option<HPOWERNOTIFY>>,
    desktop_switch_hook: Cell<Option<HWINEVENTHOOK>>,
}

/// A window that is never shown. A message-only window would not do: Windows does not deliver
/// the broadcasts `WM_DISPLAYCHANGE` and `WM_POWERBROADCAST` to message-only windows.
pub(crate) struct SystemEventWindow {
    hwnd: HWND,
    state: Box<WindowState>,
}

assert_not_impl!(SystemEventWindow: Send);
assert_not_impl!(SystemEventWindow: Sync);

impl SystemEventWindow {
    pub(crate) fn create() -> Result<Self, WinError> {
        if taskbar_created() == 0 {
            return Err(WinError::Unsupported(
                "RegisterWindowMessageW(TaskbarCreated)",
            ));
        }
        let hinstance = current_hinstance()?;
        REGISTER_CLASS.call_once(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: hinstance,
                lpszClassName: CLASS_NAME,
                ..Default::default()
            };
            // SAFETY: `class` is fully initialized with a static class name and a valid procedure.
            let _ = unsafe { RegisterClassW(&class) };
        });

        // SAFETY: The class is registered, the window has no parent and zero size.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("ScreenzSystemEvents"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| WinError::windows("CreateWindowExW(system events)", e))?;

        let state = Box::new(WindowState {
            queue: Rc::new(RefCell::new(VecDeque::new())),
            last_console_display_state: Cell::new(None),
            wts_registered: Cell::new(false),
            power_notify: Cell::new(None),
            desktop_switch_hook: Cell::new(None),
        });
        // SAFETY: The state is heap-allocated and owned by the returned value, whose `Drop`
        // destroys the window before the state is freed. The procedure only reads through
        // shared references.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *state) as isize);
        }

        // SAFETY: `hwnd` is a valid top-level window of this thread.
        let wts = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) };
        state.wts_registered.set(wts.is_ok());
        // SAFETY: `hwnd` is valid and the GUID is a static.
        let power = unsafe {
            RegisterPowerSettingNotification(
                HANDLE(hwnd.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
        };
        state.power_notify.set(power.ok());

        DESKTOP_SWITCH_QUEUES.with(|queues| {
            let mut queues = queues.borrow_mut();
            queues.retain(|queue| queue.strong_count() > 0);
            queues.push(Rc::downgrade(&state.queue));
        });
        // SAFETY: An out-of-context hook calls `desktop_switch_proc` from the message loop of
        // this thread. `WM_DESTROY` removes the hook.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_DESKTOPSWITCH,
                EVENT_SYSTEM_DESKTOPSWITCH,
                None,
                Some(desktop_switch_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        state
            .desktop_switch_hook
            .set((!hook.is_invalid()).then_some(hook));

        Ok(Self { hwnd, state })
    }

    pub(crate) fn has_events(&self) -> bool {
        !self.state.queue.borrow().is_empty()
    }

    pub(crate) fn pop_event(&self) -> Option<SystemEvent> {
        self.state.queue.borrow_mut().pop_front()
    }

    #[cfg(test)]
    pub(crate) fn hwnd(&self) -> HWND {
        self.hwnd
    }
}

impl Drop for SystemEventWindow {
    fn drop(&mut self) {
        // SAFETY: The window belongs to this thread. `WM_DESTROY` runs inside this call and
        // removes the registrations while the window and its state still exist.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

/// Turns a window message into the event it stands for. `console_display_state` is the payload of
/// a `PBT_POWERSETTINGCHANGE` message for the console display, when the message has one.
fn classify_message(
    msg: u32,
    wparam: usize,
    console_display_state: Option<u32>,
    last_console_display_state: &Cell<Option<u32>>,
) -> Option<SystemEvent> {
    match msg {
        WM_DWMCOMPOSITIONCHANGED => Some(SystemEvent::CompositorChange),
        id if id >= 0xc000 && id == taskbar_created() => Some(SystemEvent::CompositorChange),
        WM_DISPLAYCHANGE => Some(SystemEvent::DisplayChange),
        WM_WTSSESSION_CHANGE if wparam == WTS_SESSION_LOCK as usize => {
            Some(SystemEvent::SessionLock)
        }
        WM_WTSSESSION_CHANGE if wparam == WTS_SESSION_UNLOCK as usize => {
            Some(SystemEvent::SessionUnlock)
        }
        WM_POWERBROADCAST
            if wparam == PBT_APMRESUMEAUTOMATIC as usize
                || wparam == PBT_APMRESUMESUSPEND as usize =>
        {
            Some(SystemEvent::PowerResume)
        }
        WM_POWERBROADCAST if wparam == PBT_POWERSETTINGCHANGE as usize => {
            let new_state = console_display_state?;
            let previous = last_console_display_state.replace(Some(new_state));
            match previous {
                Some(previous)
                    if previous != CONSOLE_DISPLAY_ON && new_state == CONSOLE_DISPLAY_ON =>
                {
                    Some(SystemEvent::DisplayPowerOn)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Reads the console display state from the payload of a `PBT_POWERSETTINGCHANGE` message.
///
/// # Safety
///
/// `lparam` must be zero or point to a `POWERBROADCAST_SETTING` that is valid for the call, as
/// Windows guarantees inside the handler of that message.
unsafe fn read_console_display_state(lparam: LPARAM) -> Option<u32> {
    let setting = lparam.0 as *const POWERBROADCAST_SETTING;
    if setting.is_null() {
        return None;
    }
    // SAFETY: The caller guarantees a valid structure. `Data` holds `DataLength` bytes, and a
    // display state is a 4-byte value that may be unaligned in the variable-length tail.
    unsafe {
        let setting = &*setting;
        (setting.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && setting.DataLength >= 4)
            .then(|| core::ptr::read_unaligned(setting.Data.as_ptr().cast::<u32>()))
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: The user data is zero or points to the `WindowState` that `SystemEventWindow`
    // owns for as long as the window exists.
    let state = unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const WindowState).as_ref() };
    let Some(state) = state else {
        // SAFETY: Default handling for messages that arrive before the state is attached.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };

    if msg == WM_CLOSE {
        // Only the engine destroys the window. Without it no system notice arrives.
        return LRESULT(0);
    }
    if msg == WM_DESTROY {
        // SAFETY: The registrations were made for this window on this thread and are removed
        // while the window still exists.
        unsafe {
            if state.wts_registered.replace(false) {
                let _ = WTSUnRegisterSessionNotification(hwnd);
            }
            if let Some(notify) = state.power_notify.take() {
                let _ = UnregisterPowerSettingNotification(notify);
            }
            if let Some(hook) = state.desktop_switch_hook.take() {
                let _ = UnhookWinEvent(hook);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }
        return LRESULT(0);
    }

    let console_display_state =
        if msg == WM_POWERBROADCAST && wparam.0 == PBT_POWERSETTINGCHANGE as usize {
            // SAFETY: For this message Windows passes a valid `POWERBROADCAST_SETTING` pointer.
            unsafe { read_console_display_state(lparam) }
        } else {
            None
        };
    if let Some(event) = classify_message(
        msg,
        wparam.0,
        console_display_state,
        &state.last_console_display_state,
    ) {
        if let Ok(mut queue) = state.queue.try_borrow_mut() {
            queue.push_back(event);
        }
        return LRESULT(0);
    }
    // SAFETY: Unhandled messages go to the default procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn desktop_switch_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    if event != EVENT_SYSTEM_DESKTOPSWITCH {
        return;
    }
    DESKTOP_SWITCH_QUEUES.with(|queues| {
        let targets: Vec<_> = match queues.try_borrow() {
            Ok(list) => list.iter().filter_map(Weak::upgrade).collect(),
            Err(_) => return,
        };
        for queue in targets {
            if let Ok(mut q) = queue.try_borrow_mut() {
                q.push_back(SystemEvent::DesktopSwitch);
            }
        }
    });
}

pub(crate) fn current_hinstance() -> Result<HINSTANCE, WinError> {
    // SAFETY: `GetModuleHandleW(None)` returns the module of the running executable.
    let module =
        unsafe { GetModuleHandleW(None) }.map_err(|e| WinError::windows("GetModuleHandleW", e))?;
    Ok(HINSTANCE(module.0))
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
        PBT_POWERSETTINGCHANGE, PM_REMOVE, PeekMessageW, PostMessageW, SendMessageW,
        WM_DISPLAYCHANGE, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK,
        WTS_SESSION_UNLOCK,
    };

    use super::{SystemEventWindow, WM_DWMCOMPOSITIONCHANGED, classify_message, taskbar_created};
    use crate::core::SystemEvent;

    #[repr(C)]
    struct ConsoleDisplaySetting {
        guid: windows::core::GUID,
        data_length: u32,
        data: u32,
    }

    #[test]
    fn messages_map_to_events() {
        let last = Cell::new(None);
        let classify =
            |msg, wparam: u32, state| classify_message(msg, wparam as usize, state, &last);
        for msg in [WM_DWMCOMPOSITIONCHANGED, taskbar_created()] {
            assert_eq!(classify(msg, 0, None), Some(SystemEvent::CompositorChange));
        }
        assert_eq!(
            classify(WM_DISPLAYCHANGE, 0, None),
            Some(SystemEvent::DisplayChange)
        );
        assert_eq!(
            classify(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK, None),
            Some(SystemEvent::SessionUnlock)
        );
        assert_eq!(
            classify(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, None),
            Some(SystemEvent::SessionLock)
        );
        assert_eq!(
            classify(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC, None),
            Some(SystemEvent::PowerResume)
        );
        assert_eq!(
            classify(WM_POWERBROADCAST, PBT_APMRESUMESUSPEND, None),
            Some(SystemEvent::PowerResume)
        );
        assert_eq!(classify(WM_POWERBROADCAST, PBT_APMSUSPEND, None), None);

        // The state that Windows reports at registration is recorded without an event. Only a
        // change from off to on is a power-on.
        assert_eq!(
            classify(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, Some(1)),
            None
        );
        assert_eq!(
            classify(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, Some(0)),
            None
        );
        assert_eq!(
            classify(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, Some(1)),
            Some(SystemEvent::DisplayPowerOn)
        );
        assert_eq!(
            classify(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, Some(1)),
            None
        );
        assert_eq!(
            classify(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE, None),
            None
        );
    }

    #[test]
    fn window_queues_events_on_its_own_thread() {
        let window = SystemEventWindow::create().expect("system event window");
        let hwnd = window.hwnd();
        // The registration itself can deliver a display state; start from a known one.
        while window.pop_event().is_some() {}

        let off = ConsoleDisplaySetting {
            guid: GUID_CONSOLE_DISPLAY_STATE,
            data_length: 4,
            data: 0,
        };
        let on = ConsoleDisplaySetting { data: 1, ..off };
        // SAFETY: The messages go to a private hidden window of this test. The payload
        // structures outlive the synchronous `SendMessageW` calls that carry their addresses.
        unsafe {
            PostMessageW(Some(hwnd), WM_DISPLAYCHANGE, WPARAM(32), LPARAM(0)).unwrap();
            PostMessageW(
                Some(hwnd),
                WM_WTSSESSION_CHANGE,
                WPARAM(WTS_SESSION_UNLOCK as usize),
                LPARAM(1),
            )
            .unwrap();
            PostMessageW(
                Some(hwnd),
                WM_POWERBROADCAST,
                WPARAM(PBT_APMRESUMEAUTOMATIC as usize),
                LPARAM(0),
            )
            .unwrap();
            for setting in [&off, &on] {
                SendMessageW(
                    hwnd,
                    WM_POWERBROADCAST,
                    Some(WPARAM(PBT_POWERSETTINGCHANGE as usize)),
                    Some(LPARAM(core::ptr::from_ref(setting) as isize)),
                );
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }

        assert!(window.has_events());
        let mut events = Vec::new();
        while let Some(event) = window.pop_event() {
            events.push(event);
        }
        for expected in [
            SystemEvent::DisplayChange,
            SystemEvent::SessionUnlock,
            SystemEvent::PowerResume,
            SystemEvent::DisplayPowerOn,
        ] {
            assert!(
                events.contains(&expected),
                "{expected:?} missing in {events:?}"
            );
        }
    }
}

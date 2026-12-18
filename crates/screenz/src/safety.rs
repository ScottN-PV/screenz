use crate::Result;
use std::{
    cell::RefCell,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, HWND},
    System::{StationsAndDesktops::*, Threading::*},
    UI::WindowsAndMessaging::{SW_HIDE, ShowWindow},
};

pub fn escape_pressed(state: i16) -> bool {
    state as u16 & 0x8001 != 0
}

pub const LIMIT: Duration = Duration::from_secs(60);

thread_local! {
    static VISIBLE:RefCell<Vec<HWND>>=const {RefCell::new(Vec::new())};
}

pub fn hide_visible() {
    let _ = VISIBLE.try_with(|windows| {
        if let Ok(handles) = windows.try_borrow() {
            for hwnd in handles.iter() {
                let _ = unsafe { ShowWindow(*hwnd, SW_HIDE) };
            }
        }
    });
}
unsafe extern "system" fn hide_owned(
    hwnd: HWND,
    _: windows::Win32::Foundation::LPARAM,
) -> windows::core::BOOL {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, ShowWindowAsync};
    unsafe {
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            if thread == GetCurrentThreadId() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else if !cfg!(test) {
                // Parallel window tests share a process but have independent UI threads.
                let _ = ShowWindowAsync(hwnd, SW_HIDE);
            }
        }
    }
    true.into()
}

pub fn hide_process_windows() {
    hide_visible();
    // A worker panic has no access to the UI thread's thread-local handles.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::EnumWindows(Some(hide_owned), Default::default())
    };
}

pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        hide_process_windows();
        crate::log::panic_exit(info);
        crate::scroll::wheel::stop();
        crate::restart::panic();
        std::process::abort();
    }));
}

// UOI_IO indicates whether this thread's desktop currently receives user input.
// The check also covers a missed desktop-switch or session notification.
pub fn on_input_desktop() -> bool {
    unsafe {
        let Ok(desktop) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let mut active = 0u32;
        GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_IO,
            Some((&raw mut active).cast()),
            4,
            None,
        )
        .is_ok()
            && active != 0
    }
}

pub struct Watchdog(Sender<Option<Instant>>);

fn expired(rx: mpsc::Receiver<Option<Instant>>) -> bool {
    let mut deadline: Option<Instant> = None;
    loop {
        deadline = match deadline {
            None => match rx.recv() {
                Ok(next) => next,
                Err(_) => return false,
            },
            Some(until) => match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(next) => next,
                Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) => return true,
            },
        };
    }
}

const WATCHDOG_LOG_BUDGET: Duration = Duration::from_millis(50);

fn try_watchdog_log(write: impl FnOnce() + Send + 'static) -> bool {
    let deadline = Instant::now() + WATCHDOG_LOG_BUDGET;
    let (tx, rx) = mpsc::sync_channel(1);
    // Only the writer can block on disk. Dropping its handle never joins it.
    if std::thread::Builder::new()
        .spawn(move || {
            write();
            let _ = tx.send(());
        })
        .is_err()
    {
        return false;
    }
    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .is_ok()
}

unsafe extern "system" fn remove_icon(_: PTP_CALLBACK_INSTANCE, _: *mut core::ffi::c_void) {
    crate::tray::remove()
}
fn schedule_cleanup(
    callback: unsafe extern "system" fn(PTP_CALLBACK_INSTANCE, *mut core::ffi::c_void),
) {
    unsafe {
        let _ = TrySubmitThreadpoolCallback(Some(callback), None, None);
    }
}

impl Watchdog {
    pub fn renew(&self) -> Result<()> {
        self.0.send(Some(Instant::now() + LIMIT))?;
        Ok(())
    }
    pub fn new() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Option<Instant>>();
        std::thread::Builder::new()
            .name("overlay deadline".into())
            .spawn(move || {
                if expired(rx) {
                    // A blocked driver or clipboard owner can stop the UI thread.
                    try_watchdog_log(|| {
                        // Explorer can hang. Never join its cleanup callback or extend the log deadline.
                        schedule_cleanup(remove_icon);
                        crate::log::end(format_args!("watchdog"));
                    });
                    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 2) };
                    std::process::abort();
                }
            })?;
        Ok(Self(tx))
    }

    pub fn arm(&self, windows: impl Iterator<Item = HWND>, deadline: Instant) -> Result<()> {
        VISIBLE.with(|v| v.borrow_mut().extend(windows));
        self.0.send(Some(deadline + Duration::from_secs(1)))?;
        Ok(())
    }
    pub fn disarm(&self) {
        VISIBLE.with(|v| v.borrow_mut().clear());
        let _ = self.0.send(None);
    }
}

#[derive(Debug, PartialEq, Eq, Default)]
pub enum Selection {
    #[default]
    Armed,
    Dragging {
        screen: usize,
        origin: (i32, i32),
    },
    Released {
        screen: usize,
        rect: screenz_core::Rect,
    },
    Cancelled,
}

impl Selection {
    pub fn check(&mut self, elapsed: Duration, session_ok: bool, cancel: bool) -> bool {
        if elapsed >= LIMIT || !session_ok || cancel {
            *self = Self::Cancelled;
        }
        *self != Self::Cancelled
    }
    pub fn check_button(&mut self, state: i16, last: Option<screenz_core::Rect>) {
        if state >= 0 {
            self.release(last);
        }
    }
    pub fn release(&mut self, rect: Option<screenz_core::Rect>) {
        if let Self::Dragging { screen, .. } = *self {
            *self = match rect {
                Some(rect) => Self::Released { screen, rect },
                None => Self::Cancelled,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn watchdog_does_not_join_shell_cleanup() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RELEASE: AtomicBool = AtomicBool::new(false);
        static DONE: AtomicBool = AtomicBool::new(false);
        unsafe extern "system" fn blocked(_: PTP_CALLBACK_INSTANCE, _: *mut core::ffi::c_void) {
            let until = Instant::now() + Duration::from_secs(2);
            while !RELEASE.load(Ordering::Acquire) && Instant::now() < until {
                std::thread::yield_now()
            }
            DONE.store(true, Ordering::Release);
        }
        schedule_cleanup(blocked);
        assert!(!DONE.load(Ordering::Acquire));
        RELEASE.store(true, Ordering::Release);
        let until = Instant::now() + Duration::from_secs(3);
        while !DONE.load(Ordering::Acquire) && Instant::now() < until {
            std::thread::yield_now()
        }
        assert!(DONE.load(Ordering::Acquire));
    }
    #[test]
    fn watchdog_termination_does_not_wait_for_a_blocked_writer() {
        let (release, block) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let sent = try_watchdog_log(move || {
            let _ = block.recv_timeout(Duration::from_secs(2));
            let _ = done.send(());
        });
        assert!(!sent);
        assert!(finished.try_recv().is_err());
        release.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    #[test]
    fn live_deadline_can_be_renewed_disarmed_and_rearmed() {
        let (tx, rx) = mpsc::channel();
        let w = Watchdog(tx);
        w.renew().unwrap();
        w.renew().unwrap();
        w.disarm();
        w.0.send(Some(Instant::now())).unwrap();
        assert!(expired(rx));
        w.disarm();
        drop(w);
    }
    #[test]
    fn cancel_overrides_pending_publication_and_cannot_resume() {
        for (time, session, cancel) in [
            (LIMIT, true, false),
            (Duration::ZERO, false, false),
            (Duration::ZERO, true, true),
        ] {
            let mut s = Selection::Dragging {
                screen: 1,
                origin: (1, 2),
            };
            s.release(Some(screenz_core::Rect::new(1, 2, 3, 4)));
            assert!(matches!(s, Selection::Released { .. }));
            assert!(!s.check(time, session, cancel));
            assert!(!s.check(Duration::ZERO, true, false));
        }
    }
    #[test]
    fn escape_detects_held_and_released_taps() {
        assert!(!escape_pressed(0));
        assert!(escape_pressed(1));
        assert!(escape_pressed(i16::MIN));
        assert!(escape_pressed(i16::MIN + 1));
    }
    #[test]
    fn missing_up_uses_last_rectangle_or_cancels_a_click() {
        let mut s = Selection::Dragging {
            screen: 1,
            origin: (2, 3),
        };
        let rect = screenz_core::Rect::new(2, 3, 80, 60);
        s.check_button(i16::MIN, Some(rect));
        assert!(matches!(s, Selection::Dragging { .. }));
        s.check_button(1, Some(rect));
        assert_eq!(s, Selection::Released { screen: 1, rect });
        s = Selection::Dragging {
            screen: 1,
            origin: (2, 3),
        };
        s.check_button(0, None);
        assert_eq!(s, Selection::Cancelled);
    }
    #[test]
    fn tab_release_is_ignored_but_selection_click_cancels() {
        let mut s = Selection::Armed;
        s.release(None);
        assert_eq!(s, Selection::Armed);
        s = Selection::Dragging {
            screen: 0,
            origin: (0, 0),
        };
        s.release(None);
        assert_eq!(s, Selection::Cancelled);
    }
}

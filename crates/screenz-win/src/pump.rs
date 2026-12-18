//! The message loop that drives a [`CaptureEngine`].
//!
//! All waiting happens here, in one place: for window messages, for the handles of the engine and
//! for its next deadline. The engine itself never waits.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetQueueStatus, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, QS_HOTKEY, QS_INPUT, QS_POSTMESSAGE, TranslateMessage,
    WM_QUIT,
};

use crate::d3d11::HighResWaitableTimer;
use crate::static_assert::assert_not_impl;
use crate::{CaptureEngine, TickStep, WinError};

/// The system timer wakes a timed wait up to one tick (15.6 ms) late. The pump adds this margin
/// to the wait and lets a high-resolution timer end it at the exact time.
const WAIT_TIMEOUT_MARGIN_MS: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PumpStatus {
    Continue,
    /// A `WM_QUIT` message arrived.
    Quit,
}

/// The slowest call that the pump made into the engine since the last
/// [`MessagePump::take_longest_engine_call`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EngineCallTiming {
    /// `on_handle_signaled`, `tick`, or `tick.<step>` for a tick that ran a slow step.
    pub call: &'static str,
    pub duration: Duration,
}

pub struct MessagePump {
    timer: HighResWaitableTimer,
    handles: Vec<HANDLE>,
    longest_call: Option<EngineCallTiming>,
    input_busy: bool,
    on_quit: Option<fn()>,
}

assert_not_impl!(MessagePump: Send);
assert_not_impl!(MessagePump: Sync);

impl MessagePump {
    pub fn new() -> Result<Self, WinError> {
        Ok(Self {
            timer: HighResWaitableTimer::new()?,
            handles: Vec::new(),
            longest_call: None,
            input_busy: false,
            on_quit: None,
        })
    }

    /// Runs immediately when the owner thread removes WM_QUIT from its queue.
    pub fn on_quit(mut self, notify: fn()) -> Self {
        self.on_quit = Some(notify);
        self
    }

    /// Waits for the next reason to run, for at most `max_wait`: a window message, a signaled
    /// engine handle or the deadline of the engine. Then dispatches the messages and ticks the
    /// engine.
    ///
    /// A message can be the input that starts a capture, and the caller acts on it when this
    /// call returns. So a call that dispatched a message, or that leaves input in the queue,
    /// runs no slow engine step. The step stays due and runs in the next call.
    pub fn step(
        &mut self,
        engine: &mut CaptureEngine,
        max_wait: Duration,
    ) -> Result<PumpStatus, WinError> {
        self.step_with_event(engine, max_wait, None)
    }

    pub(crate) fn step_with_event(
        &mut self,
        engine: &mut CaptureEngine,
        max_wait: Duration,
        wake: Option<HANDLE>,
    ) -> Result<PumpStatus, WinError> {
        let now = Instant::now();
        let wait = match engine.next_deadline() {
            Some(deadline) => deadline.saturating_duration_since(now).min(max_wait),
            None => max_wait,
        };

        self.handles.clear();
        engine.wait_handles(&mut self.handles);
        let engine_handles = self.handles.len();
        self.handles.extend(wake);
        let timeout_ms = if wait.is_zero() {
            0
        } else {
            self.timer.arm(wait)?;
            self.handles.push(self.timer.handle());
            (wait.as_millis().min(u128::from(u32::MAX / 2)) as u32) + WAIT_TIMEOUT_MARGIN_MS
        };

        // SAFETY: The handles are valid for the duration of the call: the engine, optional caller and timer
        // own them and neither is touched while this thread waits.
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(
                Some(&self.handles),
                timeout_ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        if !wait.is_zero() {
            self.timer.cancel();
        }
        if result == WAIT_FAILED {
            return Err(WinError::windows(
                "MsgWaitForMultipleObjectsEx",
                windows::core::Error::from_thread(),
            ));
        }

        let mut status = PumpStatus::Continue;
        let mut dispatched = false;
        if result != WAIT_TIMEOUT {
            let index = result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            if index < engine_handles {
                let handle = self.handles[index];
                let start = Instant::now();
                engine.on_handle_signaled(handle);
                self.record("on_handle_signaled", start.elapsed());
            }
            if index == self.handles.len() || input_waits() {
                (status, dispatched) = dispatch_messages(self.on_quit);
            }
        }
        if status == PumpStatus::Quit {
            return Ok(PumpStatus::Quit);
        }
        let start = Instant::now();
        self.input_busy = dispatched || input_waits();
        let step = if self.input_busy {
            engine.tick_without_slow_steps();
            None
        } else {
            engine.tick()
        };
        let call = match step {
            None => "tick",
            Some(TickStep::EnumerateDisplays) => "tick.enumerate_displays",
            Some(TickStep::CreateDevice) => "tick.create_device",
            Some(TickStep::OpenSession) => "tick.open_session",
            Some(TickStep::AllocateBuffers) => "tick.allocate_buffers",
            Some(TickStep::RebuildOverlay) => "tick.rebuild_overlay",
        };
        self.record(call, start.elapsed());
        Ok(status)
    }

    /// Steps until `done` returns true or `timeout` has passed. Returns whether `done` held.
    pub fn run_until(
        &mut self,
        engine: &mut CaptureEngine,
        timeout: Duration,
        mut done: impl FnMut(&mut CaptureEngine) -> bool,
    ) -> Result<bool, WinError> {
        let end = Instant::now() + timeout;
        loop {
            if done(engine) {
                return Ok(true);
            }
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            if self.step(engine, remaining)? == PumpStatus::Quit {
                return Ok(done(engine));
            }
        }
    }

    /// Steps for `duration`, whatever happens.
    pub fn run_for(
        &mut self,
        engine: &mut CaptureEngine,
        duration: Duration,
    ) -> Result<(), WinError> {
        self.run_until(engine, duration, |_| false).map(|_| ())
    }

    pub fn input_busy(&self) -> bool {
        self.input_busy
    }

    pub fn take_longest_engine_call(&mut self) -> Option<EngineCallTiming> {
        self.longest_call.take()
    }

    fn record(&mut self, call: &'static str, duration: Duration) {
        if self
            .longest_call
            .is_none_or(|longest| duration > longest.duration)
        {
            self.longest_call = Some(EngineCallTiming { call, duration });
        }
    }
}

/// True when input, a hot key or a posted message waits in the queue of this thread.
fn input_waits() -> bool {
    // SAFETY: The call reads the queue state of the calling thread.
    let state = unsafe { GetQueueStatus(QS_INPUT | QS_HOTKEY | QS_POSTMESSAGE) };
    // The high word lists what is in the queue now.
    (state >> 16) != 0
}

/// Dispatches every waiting message. Returns the status and whether a message was dispatched.
fn dispatch_messages(on_quit: Option<fn()>) -> (PumpStatus, bool) {
    let mut status = PumpStatus::Continue;
    let mut dispatched = false;
    let mut msg = MSG::default();
    // SAFETY: A standard message pump for the windows of the calling thread.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                if let Some(notify) = on_quit {
                    notify();
                }
                status = PumpStatus::Quit;
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            dispatched = true;
        }
    }
    (status, dispatched)
}

#[test]
fn quit_notification_precedes_pump_return() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static NOTIFIED: AtomicBool = AtomicBool::new(false);
    std::thread::spawn(|| {
        unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) };
        let (status, _) = dispatch_messages(Some(|| NOTIFIED.store(true, Ordering::Relaxed)));
        assert_eq!(status, PumpStatus::Quit);
        assert!(NOTIFIED.load(Ordering::Relaxed));
    })
    .join()
    .unwrap();
}

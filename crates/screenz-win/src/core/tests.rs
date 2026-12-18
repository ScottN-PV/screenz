mod fake;

use core::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use screenz_core::Rect;

use self::fake::{ADAPTER, FakeBackend, FakeFrame, FakeState, monitor};
use super::{
    CaptureEvent, CaptureId, CaptureStatus, Core, EngineConfig, ReadbackStatus, SessionPolicy,
    SystemEvent, TickStep, TriggerOutcome,
};
use crate::{AdapterLuid, DisplayRotation, MonitorInfo, WinError};

const D1: &str = r"\\.\DISPLAY1";
const D2: &str = r"\\.\DISPLAY2";
const MS: Duration = Duration::from_millis(1);

/// Drives a core with a scripted backend and a clock that moves only when the test says so.
struct Harness {
    core: Core<FakeBackend>,
    state: Rc<RefCell<FakeState>>,
    now: Instant,
}

impl Harness {
    fn new(config: EngineConfig) -> Self {
        let state = Rc::new(RefCell::new(FakeState {
            monitors: vec![
                monitor(0, D1, Rect::new(0, 0, 64, 40)),
                monitor(1, D2, Rect::new(64, 0, 48, 27)),
            ],
            ..FakeState::default()
        }));
        // A new session delivers the current desktop as its first image.
        state
            .borrow_mut()
            .frames
            .insert(D1.into(), [FakeFrame::Image(1)].into());
        state
            .borrow_mut()
            .frames
            .insert(D2.into(), [FakeFrame::Image(2)].into());
        Self {
            core: Core::new(
                FakeBackend {
                    state: Rc::clone(&state),
                },
                config,
            ),
            state,
            now: Instant::now(),
        }
    }

    /// An always-warm engine with both displays open and seeded.
    fn warm() -> Self {
        let mut h = Self::new(EngineConfig::default());
        h.advance(100 * MS);
        assert!(h.core.all_displays_ready());
        h
    }

    /// Moves the clock forward by `duration` and runs every tick that falls due on the way, at
    /// the time the engine asked for.
    fn advance(&mut self, duration: Duration) {
        let target = self.now + duration;
        let mut ticks = 0u32;
        while let Some(deadline) = self.core.next_deadline(self.now) {
            if deadline > target {
                break;
            }
            self.now = self.now.max(deadline);
            self.core.tick(self.now);
            ticks += 1;
            assert!(
                ticks < 100_000,
                "the engine asks for ticks without making progress"
            );
        }
        self.now = target;
        self.core.tick(self.now);
    }

    fn push_frame(&self, display: &str, frame: FakeFrame) {
        self.state
            .borrow_mut()
            .frames
            .entry(display.to_string())
            .or_default()
            .push_back(frame);
    }

    fn events(&mut self) -> Vec<CaptureEvent> {
        std::iter::from_fn(|| self.core.poll_event()).collect()
    }

    fn trigger(&mut self, display: &str) -> Result<TriggerOutcome, WinError> {
        self.core.trigger(display, 500 * MS, self.now)
    }

    fn trigger_frozen(&mut self, display: &str) -> CaptureId {
        match self.trigger(display) {
            Ok(TriggerOutcome::Frozen { id, .. }) => id,
            other => panic!("expected a frozen capture, got {other:?}"),
        }
    }

    /// Runs the readback of `id` to completion and returns the value of its pixel bytes.
    fn read_back(&mut self, id: CaptureId) -> u8 {
        self.core
            .start_readback(id, self.now)
            .expect("start readback");
        self.advance(20 * MS);
        self.frozen_content(id)
    }

    fn frozen_content(&self, id: CaptureId) -> u8 {
        let image = self.core.pixels(id).expect("readback complete");
        let first = image.pixels()[0];
        assert!(image.pixels().iter().all(|&b| b == first));
        first
    }

    fn opens(&self, display: &str) -> u32 {
        self.state
            .borrow()
            .open_attempts
            .get(display)
            .copied()
            .unwrap_or(0)
    }

    fn acquires(&self, display: &str) -> u32 {
        self.state
            .borrow()
            .acquires
            .get(display)
            .copied()
            .unwrap_or(0)
    }

    fn summary(&self, display: &str) -> super::DisplaySummary {
        self.core
            .displays()
            .into_iter()
            .find(|d| d.device_name == display)
            .expect("display exists")
    }
}

fn open_on_approach(idle_ms: u64) -> EngineConfig {
    EngineConfig {
        policy: SessionPolicy::OpenOnApproach {
            idle_timeout: Duration::from_millis(idle_ms),
        },
        ..EngineConfig::default()
    }
}

#[test]
fn startup_runs_one_heavy_step_per_tick() {
    let mut h = Harness::new(EngineConfig::default());
    let mut ticks = 0;
    while !h.core.all_displays_ready() {
        let before = h.state.borrow().heavy_operations();
        let buffers_before = h.state.borrow().buffer_allocs;
        h.core.tick(h.now);
        let state = h.state.borrow();
        let buffer_steps = u32::from(state.buffer_allocs > buffers_before);
        let other_steps =
            state.heavy_operations() - before - (state.buffer_allocs - buffers_before);
        assert!(
            other_steps + buffer_steps <= 1,
            "a tick ran more than one heavy step"
        );
        drop(state);
        h.now += MS;
        ticks += 1;
        assert!(ticks < 100, "startup did not finish");
    }
    assert_eq!(h.opens(D1), 1);
    assert_eq!(h.opens(D2), 1);
    assert_eq!(h.state.borrow().device_creates, 1);
    assert!(
        h.core.next_deadline(h.now).is_none(),
        "a warm engine is idle"
    );
}

#[test]
fn static_screen_after_a_capture_still_triggers_at_once() {
    let mut h = Harness::warm();
    let first = h.trigger_frozen(D1);
    assert_eq!(h.read_back(first), 1);
    h.core.end_capture(first, h.now).unwrap();

    // The screen shows nothing new, so Desktop Duplication delivers no frame. The image that
    // came back from the capture must serve the next trigger.
    let acquires = h.acquires(D1);
    let second = h.trigger_frozen(D1);
    assert!(
        h.acquires(D1) > acquires,
        "the trigger asks for newer frames"
    );
    assert_eq!(h.read_back(second), 1);
    assert_eq!(h.opens(D1), 1);
}

#[test]
fn prewarm_on_a_display_with_an_active_capture_does_nothing() {
    let mut h = Harness::warm();
    let id = h.trigger_frozen(D1);
    let acquires = h.acquires(D1);
    h.push_frame(D1, FakeFrame::Image(9));

    let outcome = h.core.prewarm(D1, h.now).unwrap();
    assert_eq!(outcome.desktop_updates, 0);
    h.advance(Duration::from_secs(2));
    assert_eq!(
        h.acquires(D1),
        acquires,
        "no frame is acquired during the capture"
    );
    assert!(
        h.core.next_deadline(h.now).is_none(),
        "nothing waits on the frozen display"
    );
    assert_eq!(h.read_back(id), 1);

    h.core.end_capture(id, h.now).unwrap();
    let next = h.trigger_frozen(D1);
    assert_eq!(h.read_back(next), 9);
}

#[test]
fn second_trigger_on_the_same_display_replaces_the_first_capture() {
    let mut h = Harness::warm();
    let first = h.trigger_frozen(D1);
    h.push_frame(D1, FakeFrame::Image(5));
    let second = h.trigger_frozen(D1);
    assert_ne!(first, second);

    assert!(
        matches!(h.core.capture_status(first), Err(WinError::CaptureReplaced(id)) if id == first)
    );
    assert!(matches!(
        h.core.pixels(first),
        Err(WinError::CaptureReplaced(_))
    ));
    assert!(matches!(
        h.core.start_readback(first, h.now),
        Err(WinError::CaptureReplaced(_))
    ));
    assert!(matches!(
        h.core.end_capture(first, h.now),
        Err(WinError::CaptureReplaced(_))
    ));
    assert_eq!(
        h.read_back(second),
        5,
        "the old id cannot end the new capture"
    );
}

#[test]
fn trigger_on_a_second_display_replaces_the_capture_and_restores_the_first_display() {
    let mut h = Harness::warm();
    let first = h.trigger_frozen(D1);
    assert!(h.summary(D1).capture_active);

    let second = h.trigger_frozen(D2);
    assert!(matches!(
        h.core.capture_status(first),
        Err(WinError::CaptureReplaced(_))
    ));
    let d1 = h.summary(D1);
    assert!(!d1.capture_active);
    assert!(
        d1.has_valid_image,
        "the image returns to the display it came from"
    );
    assert_eq!(h.read_back(second), 2);
    assert_eq!((h.opens(D1), h.opens(D2)), (1, 1));
}

#[test]
fn end_capture_with_an_old_or_unknown_id_leaves_the_active_capture() {
    let mut h = Harness::warm();
    let first = h.trigger_frozen(D1);
    h.core.end_capture(first, h.now).unwrap();
    let second = h.trigger_frozen(D1);

    assert!(
        matches!(h.core.end_capture(first, h.now), Err(WinError::CaptureEnded(id)) if id == first)
    );
    assert!(matches!(
        h.core.end_capture(CaptureId(999), h.now),
        Err(WinError::UnknownCapture(_))
    ));
    assert!(matches!(
        h.core.capture_status(second),
        Ok(CaptureStatus::Frozen {
            readback: ReadbackStatus::NotStarted,
            gpu_texture: true
        })
    ));
}

#[test]
fn invalid_or_expired_trigger_leaves_the_active_capture() {
    let mut h = Harness::warm();
    let id = h.trigger_frozen(D1);

    assert!(matches!(
        h.core.trigger(r"\\.\DISPLAY9", 500 * MS, h.now),
        Err(WinError::OutputNotFound { .. })
    ));
    assert!(matches!(
        h.core.trigger(D2, Duration::ZERO, h.now),
        Err(WinError::Timeout)
    ));
    assert!(h.core.capture_status(id).is_ok());
    assert_eq!(h.read_back(id), 1);
}

#[test]
fn recovery_requested_during_a_capture_waits_for_its_end() {
    let mut h = Harness::warm();
    let id = h.trigger_frozen(D1);
    let enumerations = h.state.borrow().enumerations;
    let acquires = (h.acquires(D1), h.acquires(D2));

    // The display mode changed: both sessions are dead and the next acquisition shows it.
    h.core.system_event(SystemEvent::DisplayChange);
    h.state
        .borrow_mut()
        .acquire_errors
        .insert(D1.into(), WinError::AccessLost);
    h.state
        .borrow_mut()
        .acquire_errors
        .insert(D2.into(), WinError::AccessLost);

    assert_eq!(h.read_back(id), 1, "the readback runs during the capture");
    h.advance(Duration::from_secs(2));
    assert_eq!(h.state.borrow().enumerations, enumerations);
    assert_eq!((h.acquires(D1), h.acquires(D2)), acquires);
    assert_eq!((h.opens(D1), h.opens(D2)), (1, 1));
    assert_eq!(h.frozen_content(id), 1);

    h.core.end_capture(id, h.now).unwrap();
    h.push_frame(D1, FakeFrame::Image(3));
    h.push_frame(D2, FakeFrame::Image(4));
    h.advance(100 * MS);
    assert_eq!(h.state.borrow().enumerations, enumerations + 1);
    assert_eq!(
        (h.opens(D1), h.opens(D2)),
        (2, 2),
        "both dead sessions were reopened"
    );
    assert!(h.core.all_displays_ready());
    let next = h.trigger_frozen(D1);
    assert_eq!(h.read_back(next), 3);
}

#[test]
fn a_display_that_fails_to_open_causes_no_work_on_the_healthy_display() {
    let mut h = Harness::new(EngineConfig::default());
    h.state
        .borrow_mut()
        .open_errors
        .insert(D2.into(), WinError::NotCurrentlyAvailable);

    h.advance(Duration::from_secs(10));
    assert!(
        h.opens(D2) >= 10,
        "the failing display is retried without end"
    );
    assert!(h.opens(D2) <= 20, "retries back off");
    assert_eq!(h.opens(D1), 1, "the healthy display is never recreated");
    assert_eq!(h.summary(D1).session_opens, 1);
    let acquires = h.acquires(D1);

    // A trigger on the healthy display is immediate and costs one refresh.
    let id = h.trigger_frozen(D1);
    assert_eq!(h.read_back(id), 1);
    h.core.end_capture(id, h.now).unwrap();
    h.advance(Duration::from_secs(5));
    assert!(h.acquires(D1) <= acquires + 2);
    assert_eq!(h.opens(D1), 1);

    // The failing display recovers on its own once the cause is gone.
    h.state.borrow_mut().open_errors.clear();
    h.advance(Duration::from_secs(2));
    assert!(h.core.all_displays_ready());
    assert_eq!(h.opens(D1), 1);
}

#[test]
fn pending_trigger_fails_at_its_deadline() {
    let mut h = Harness::new(EngineConfig::default());
    h.state
        .borrow_mut()
        .open_errors
        .insert(D2.into(), WinError::NotCurrentlyAvailable);
    h.advance(Duration::from_secs(1));

    let Ok(TriggerOutcome::Pending { id }) = h.core.trigger(D2, 300 * MS, h.now) else {
        panic!("a display without an image gives a pending capture");
    };
    assert!(matches!(
        h.core.capture_status(id),
        Ok(CaptureStatus::Pending)
    ));
    assert!(matches!(
        h.core.pixels(id),
        Err(WinError::CapturePending(_))
    ));
    h.advance(299 * MS);
    assert!(h.events().is_empty());
    h.advance(2 * MS);
    let events = h.events();
    assert!(
        matches!(events.as_slice(), [CaptureEvent::Failed { capture_id, error: WinError::Timeout }] if *capture_id == id),
        "got {events:?}"
    );
    assert!(matches!(
        h.core.capture_status(id),
        Err(WinError::CaptureFailed { .. })
    ));
}

#[test]
fn pending_trigger_freezes_when_the_first_image_arrives() {
    let mut h = Harness::warm();
    // A reopened session that has delivered only pointer updates so far.
    h.core.invalidate_session(D1).unwrap();
    for _ in 0..3 {
        h.push_frame(D1, FakeFrame::PointerOnly);
    }
    let Ok(TriggerOutcome::Pending { id }) = h.trigger(D1) else {
        panic!("a closed session gives a pending capture");
    };
    h.advance(20 * MS);
    assert!(
        h.events().is_empty(),
        "pointer-only frames are not an image"
    );

    h.push_frame(D1, FakeFrame::Image(7));
    h.advance(5 * MS);
    let events = h.events();
    assert!(
        matches!(events.as_slice(), [CaptureEvent::FrameFrozen { capture_id, .. }] if *capture_id == id),
        "got {events:?}"
    );
    assert_eq!(h.read_back(id), 7);
}

#[test]
fn allocation_failure_at_the_trigger_keeps_the_live_image() {
    for fail_cpu in [false, true] {
        let mut h = Harness::warm();
        // The display lost its readback buffers, so the trigger has to allocate them.
        h.core.displays[0].staging = None;
        h.core.displays[0].cpu = None;
        if fail_cpu {
            h.state.borrow_mut().fail_cpu_allocs = 1;
        } else {
            h.state.borrow_mut().fail_staging_allocs = 1;
        }

        let err = h.trigger(D1).expect_err("the allocation fails");
        assert!(matches!(err, WinError::Unsupported(_)));
        assert!(
            h.summary(D1).has_valid_image,
            "the image stays with the display"
        );
        assert!(!h.summary(D1).capture_active);

        // No new frame arrives, and the next trigger still has the image.
        let id = h.trigger_frozen(D1);
        assert_eq!(h.read_back(id), 1);
    }
}

#[test]
fn device_loss_after_the_readback_keeps_the_cpu_pixels_and_reports_it() {
    let mut h = Harness::warm();
    let id = h.trigger_frozen(D1);
    assert_eq!(h.read_back(id), 1);
    assert!(matches!(
        h.events().as_slice(),
        [CaptureEvent::ReadbackReady { .. }]
    ));

    // The overlay draw is the operation that notices a lost device during a capture.
    h.state.borrow_mut().lost_devices.insert(1);
    h.core.report_device_lost(ADAPTER, h.now);

    let events = h.events();
    assert!(
        matches!(events.as_slice(), [CaptureEvent::FrozenTextureLost { capture_id }] if *capture_id == id),
        "got {events:?}"
    );
    assert_eq!(h.frozen_content(id), 1);
    assert!(matches!(
        h.core.capture_status(id),
        Ok(CaptureStatus::Frozen {
            readback: ReadbackStatus::Ready,
            gpu_texture: false
        })
    ));
    assert!(matches!(
        h.core.frozen_gpu(id),
        Err(WinError::FrozenTextureLost(_))
    ));

    h.advance(Duration::from_secs(1));
    assert_eq!(
        h.state.borrow().device_creates,
        1,
        "recovery waits for the capture to end"
    );
    assert_eq!(h.frozen_content(id), 1);

    h.core.end_capture(id, h.now).unwrap();
    h.push_frame(D1, FakeFrame::Image(6));
    h.push_frame(D2, FakeFrame::Image(6));
    h.advance(Duration::from_secs(1));
    assert_eq!(h.state.borrow().device_creates, 2);
    assert!(h.core.all_displays_ready());
    let next = h.trigger_frozen(D1);
    assert_eq!(h.read_back(next), 6);
}

#[test]
fn device_loss_before_the_readback_completes_fails_the_capture() {
    let mut h = Harness::warm();
    let id = h.trigger_frozen(D1);
    h.state.borrow_mut().hold_readback = true;
    h.core.start_readback(id, h.now).unwrap();
    h.advance(3 * MS);
    assert!(h.events().is_empty());

    h.state.borrow_mut().lost_devices.insert(1);
    h.advance(10 * MS);
    let events = h.events();
    assert!(
        matches!(
            events.as_slice(),
            [CaptureEvent::Failed { capture_id, error: WinError::CaptureInvalidated { .. } }] if *capture_id == id
        ),
        "got {events:?}"
    );
    assert!(matches!(
        h.core.pixels(id),
        Err(WinError::CaptureInvalidated { .. })
    ));
}

#[test]
fn readback_copies_in_bounded_steps_and_unmaps_when_the_capture_ends_early() {
    let mut h = Harness::new(EngineConfig {
        // Four rows of the 64-pixel-wide display per step.
        readback_step_bytes: 4 * 64 * 4,
        ..EngineConfig::default()
    });
    h.advance(100 * MS);

    let id = h.trigger_frozen(D1);
    h.core.start_readback(id, h.now).unwrap();
    h.core.tick(h.now);
    assert!(matches!(
        h.core.pixels(id),
        Err(WinError::ReadbackNotReady(_))
    ));
    assert_eq!(
        h.core.next_deadline(h.now),
        Some(h.now),
        "the copy continues at once"
    );
    h.advance(MS);
    let events = h.events();
    let [CaptureEvent::ReadbackReady { timing, .. }] = events.as_slice() else {
        panic!("got {events:?}");
    };
    assert_eq!(timing.copy_steps, 10);
    assert_eq!(h.frozen_content(id), 1);
    assert_eq!((h.state.borrow().maps, h.state.borrow().unmaps), (1, 1));

    // A capture that ends in the middle of the copy releases the mapping, and its buffers
    // serve the next capture.
    h.core.end_capture(id, h.now).unwrap();
    let second = h.trigger_frozen(D1);
    h.core.start_readback(second, h.now).unwrap();
    h.core.tick(h.now);
    h.core.end_capture(second, h.now).unwrap();
    assert_eq!((h.state.borrow().maps, h.state.borrow().unmaps), (2, 2));
    let third = h.trigger_frozen(D1);
    assert_eq!(h.read_back(third), 1);
}

#[test]
fn open_on_approach_opens_on_prewarm_and_closes_when_idle() {
    let mut h = Harness::new(open_on_approach(1000));
    h.advance(200 * MS);
    assert_eq!(
        (h.opens(D1), h.opens(D2)),
        (0, 0),
        "no session opens without an approach"
    );

    let outcome = h.core.prewarm(D1, h.now).unwrap();
    assert!(
        !outcome.session_open,
        "the open runs on a tick, not inside the prewarm call"
    );
    h.advance(50 * MS);
    assert!(h.summary(D1).session_open && h.summary(D1).has_valid_image);
    assert_eq!(h.opens(D2), 0, "only the approached display opens");

    // A second prewarm restarts the idle timer.
    h.advance(700 * MS);
    h.core.prewarm(D1, h.now).unwrap();
    h.advance(700 * MS);
    assert!(h.summary(D1).session_open);
    h.advance(400 * MS);
    assert!(!h.summary(D1).session_open, "the idle session closes");
    assert!(h.core.next_deadline(h.now).is_none());
}

#[test]
fn open_on_approach_trigger_opens_the_session_and_capture_defers_the_close() {
    let mut h = Harness::new(open_on_approach(1000));
    h.advance(200 * MS);

    let Ok(TriggerOutcome::Pending { id }) = h.trigger(D1) else {
        panic!("a closed session gives a pending capture");
    };
    h.advance(50 * MS);
    assert!(matches!(
        h.events().as_slice(),
        [CaptureEvent::FrameFrozen { .. }]
    ));
    assert_eq!(h.read_back(id), 1);

    h.advance(Duration::from_secs(5));
    assert!(
        h.summary(D1).session_open,
        "no close while the capture is active"
    );
    assert_eq!(h.frozen_content(id), 1);

    // The idle timer starts when the capture ends.
    h.core.end_capture(id, h.now).unwrap();
    h.advance(900 * MS);
    assert!(h.summary(D1).session_open);
    let again = h.trigger_frozen(D1);
    h.core.end_capture(again, h.now).unwrap();
    h.advance(1100 * MS);
    assert!(!h.summary(D1).session_open);
    assert_eq!(h.opens(D1), 1);
}

#[test]
fn a_screen_that_delivers_no_image_is_polled_at_a_falling_rate() {
    let mut h = Harness::new(EngineConfig::default());
    h.state.borrow_mut().frames.clear();
    h.advance(Duration::from_secs(10));
    assert!(!h.summary(D1).has_valid_image);
    let polls = h.acquires(D1);
    assert!((100..400).contains(&polls), "{polls} polls in ten seconds");

    h.push_frame(D1, FakeFrame::Image(8));
    h.advance(60 * MS);
    assert!(h.summary(D1).has_valid_image);
}

#[test]
fn dead_session_is_reopened_and_a_removed_display_leaves_the_other_untouched() {
    let mut h = Harness::warm();
    h.state
        .borrow_mut()
        .acquire_errors
        .insert(D1.into(), WinError::AccessLost);
    h.push_frame(D1, FakeFrame::Image(4));

    // The trigger finds the dead session and waits for the new one.
    let Ok(TriggerOutcome::Pending { id }) = h.trigger(D1) else {
        panic!("a dead session gives a pending capture");
    };
    h.advance(20 * MS);
    assert!(matches!(
        h.events().as_slice(),
        [CaptureEvent::FrameFrozen { .. }]
    ));
    assert_eq!(h.read_back(id), 4);
    h.core.end_capture(id, h.now).unwrap();
    assert_eq!((h.opens(D1), h.opens(D2)), (2, 1));

    h.state.borrow_mut().monitors.remove(1);
    h.core.system_event(SystemEvent::DisplayChange);
    h.advance(100 * MS);
    assert_eq!(h.core.displays().len(), 1);
    assert_eq!(h.opens(D1), 2, "the remaining display keeps its session");
    assert!(matches!(
        h.trigger(D2),
        Err(WinError::OutputNotFound { .. })
    ));
}

#[test]
fn failed_device_creation_and_enumeration_are_retried() {
    let mut h = Harness::new(EngineConfig::default());
    h.state.borrow_mut().enumerate_fails = true;
    h.advance(Duration::from_secs(3));
    assert!(h.state.borrow().enumerations >= 4);
    assert!(h.core.displays().is_empty());

    h.state.borrow_mut().enumerate_fails = false;
    h.state.borrow_mut().device_create_fails = true;
    h.advance(Duration::from_secs(3));
    assert!(h.state.borrow().device_creates >= 3);
    assert_eq!(h.opens(D1), 0);

    h.state.borrow_mut().device_create_fails = false;
    h.advance(Duration::from_secs(2));
    assert!(h.core.all_displays_ready());
}

#[test]
fn session_that_fails_before_its_first_image_is_reopened_with_backoff() {
    let mut h = Harness::new(EngineConfig::default());
    // The session of the second display opens, but every acquisition on it fails.
    h.state
        .borrow_mut()
        .lasting_acquire_errors
        .insert(D2.into(), WinError::AccessLost);

    h.advance(Duration::from_secs(10));
    let opens = h.opens(D2);
    assert!(
        (10..=20).contains(&opens),
        "{opens} sessions opened in ten seconds"
    );
    assert_eq!(h.opens(D1), 1, "the healthy display keeps its session");
    assert_eq!(
        h.state.borrow().device_creates,
        1,
        "the device check found a healthy device"
    );

    h.state.borrow_mut().lasting_acquire_errors.clear();
    h.advance(Duration::from_secs(2));
    assert!(h.core.all_displays_ready());

    // After its first image the session is a working one: when it ends, the next opens at once.
    let opens = h.opens(D2);
    h.state
        .borrow_mut()
        .acquire_errors
        .insert(D2.into(), WinError::AccessLost);
    h.push_frame(D2, FakeFrame::Image(9));
    assert!(matches!(h.trigger(D2), Ok(TriggerOutcome::Pending { .. })));
    h.advance(10 * MS);
    assert_eq!(h.opens(D2), opens + 1);
    assert!(matches!(
        h.events().as_slice(),
        [CaptureEvent::FrameFrozen { .. }]
    ));
}

#[test]
fn frame_size_that_differs_from_the_session_description_costs_one_reopen() {
    let mut h = Harness::new(EngineConfig::default());
    // A rotated display: the session describes 40x64, but its frames are 64x40.
    h.state
        .borrow_mut()
        .described_sizes
        .insert(D1.into(), (40, 64));
    h.state.borrow_mut().frame_sizes.insert(D1.into(), (64, 40));

    h.advance(Duration::from_secs(1));
    assert!(!h.summary(D1).has_valid_image);
    assert_eq!(
        h.opens(D1),
        2,
        "one session to learn the size, one to use it"
    );

    // A new session delivers the current desktop as its first image.
    h.push_frame(D1, FakeFrame::Image(5));
    h.advance(Duration::from_secs(5));
    assert!(h.summary(D1).has_valid_image);
    assert_eq!(h.summary(D1).surface_size, (64, 40));
    assert_eq!(h.opens(D1), 2);
    assert!(h.core.next_deadline(h.now).is_none());
    let id = h.trigger_frozen(D1);
    assert_eq!(h.read_back(id), 5);
    h.core.end_capture(id, h.now).unwrap();

    // The learned size survives a new look at an unchanged display list.
    h.core.system_event(SystemEvent::DisplayChange);
    h.advance(Duration::from_secs(1));
    assert_eq!(h.opens(D1), 2);
    assert_eq!(h.summary(D1).surface_size, (64, 40));
}

#[test]
fn merged_updates_count_every_composed_frame() {
    let mut h = Harness::warm();
    h.push_frame(D1, FakeFrame::Merged(6, 3));
    h.push_frame(D1, FakeFrame::PointerOnly);
    h.push_frame(D1, FakeFrame::Image(7));

    let outcome = h.core.prewarm(D1, h.now).unwrap();
    assert_eq!(
        (
            outcome.desktop_updates,
            outcome.pointer_only_frames,
            outcome.accumulated_frames
        ),
        (2, 1, 4)
    );
    let id = h.trigger_frozen(D1);
    assert_eq!(h.read_back(id), 7, "the newest image is the frozen one");
}

#[test]
fn display_that_is_listed_twice_gets_one_session() {
    let mut h = Harness::new(EngineConfig::default());
    let twin = h.state.borrow().monitors[1].clone();
    h.state.borrow_mut().monitors.push(twin);

    h.advance(100 * MS);
    assert_eq!(h.core.displays().len(), 2);
    assert!(h.core.all_displays_ready());
    assert_eq!(h.opens(D2), 1);
}

#[test]
fn empty_display_list_is_read_again_until_a_display_returns() {
    let mut h = Harness::warm();
    let enumerations = h.state.borrow().enumerations;
    let monitors = std::mem::take(&mut h.state.borrow_mut().monitors);
    h.core.system_event(SystemEvent::DisplayChange);

    h.advance(Duration::from_secs(5));
    assert!(h.core.displays().is_empty());
    let retries = h.state.borrow().enumerations - enumerations;
    assert!((4..=12).contains(&retries), "{retries} enumerations");

    // The displays return, and no notice says so.
    h.state.borrow_mut().monitors = monitors;
    h.push_frame(D1, FakeFrame::Image(3));
    h.push_frame(D2, FakeFrame::Image(4));
    h.advance(Duration::from_secs(2));
    assert!(h.core.all_displays_ready());
}

#[test]
fn unexpected_session_error_leads_to_a_device_check() {
    let mut h = Harness::warm();
    // The device stopped working, but the session reports an error that does not say so.
    let device = h.state.borrow().next_device_id;
    h.state.borrow_mut().silently_lost_devices.insert(device);
    h.state.borrow_mut().acquire_errors.insert(
        D1.into(),
        WinError::Unsupported("scripted acquisition failure"),
    );
    h.push_frame(D1, FakeFrame::Image(6));
    h.push_frame(D2, FakeFrame::Image(7));

    assert!(matches!(h.trigger(D1), Ok(TriggerOutcome::Pending { .. })));
    h.advance(200 * MS);
    assert_eq!(
        h.state.borrow().device_creates,
        2,
        "the device check replaced the device"
    );
    assert!(matches!(
        h.events().as_slice(),
        [CaptureEvent::FrameFrozen { .. }]
    ));
    assert_eq!(h.opens(D1), 2);
}

#[test]
fn tick_without_slow_steps_leaves_them_due() {
    let mut h = Harness::new(EngineConfig::default());
    for _ in 0..5 {
        assert_eq!(h.core.tick_with(h.now, false), None);
        h.now += MS;
    }
    assert_eq!(h.state.borrow().heavy_operations(), 0);
    assert_eq!(h.core.next_deadline(h.now), Some(h.now));
    assert_eq!(h.core.tick(h.now), Some(TickStep::EnumerateDisplays));
}

#[test]
fn desktop_keeps_every_frame_until_the_press_selects_one() {
    for (name, value) in [(D1, 1), (D2, 2)] {
        let mut h = Harness::warm();
        let id = h.core.trigger_desktop(D1, h.now).unwrap();
        h.push_frame(D1, FakeFrame::Image(3));
        h.push_frame(D2, FakeFrame::Image(4));
        for display in [D2, D1, name] {
            h.core.select_display(id, display, h.now).unwrap();
            h.core.prewarm(display, h.now).unwrap();
            h.advance(5 * MS);
        }
        assert_eq!(h.read_back(id), value);
        assert!(h.core.select_display(id, D2, h.now).is_err());
        h.core.end_capture(id, h.now).unwrap();
        assert!(h.core.all_displays_ready());
        let next = h.trigger_frozen(name);
        assert_eq!(h.read_back(next), value + 2);
    }
}

#[test]
fn two_adapters_with_rotated_display_freeze_and_switch_cleanly() {
    let mut h = Harness::new(EngineConfig::default());
    {
        let mut s = h.state.borrow_mut();
        s.monitors = vec![
            MonitorInfo {
                index: 0,
                adapter_index: 0,
                output_index: 0,
                adapter_luid: AdapterLuid {
                    low_part: 1,
                    high_part: 0,
                },
                adapter_name: "Adapter A".into(),
                device_name: D1.into(),
                hmonitor_raw: 1,
                bounds: Rect::new(0, 0, 64, 40),
                rotation: DisplayRotation::Identity,
                is_primary: true,
                refresh_hz: 60,
            },
            MonitorInfo {
                index: 1,
                adapter_index: 1,
                output_index: 0,
                adapter_luid: AdapterLuid {
                    low_part: 2,
                    high_part: 0,
                },
                adapter_name: "Adapter B".into(),
                device_name: D2.into(),
                hmonitor_raw: 2,
                bounds: Rect::new(64, 0, 40, 64),
                rotation: DisplayRotation::Rotate90,
                is_primary: false,
                refresh_hz: 60,
            },
        ];
    }
    h.push_frame(D1, FakeFrame::Image(11));
    h.push_frame(D2, FakeFrame::Image(22));
    h.advance(100 * MS);
    assert!(h.core.all_displays_ready());
    assert_eq!(h.state.borrow().device_creates, 2);

    let id = h.core.trigger_desktop(D1, h.now).unwrap();
    assert_eq!(
        h.core.frozen_gpu(id).unwrap().rotation,
        DisplayRotation::Identity
    );
    h.core.select_display(id, D2, h.now).unwrap();
    let gpu = h.core.frozen_gpu(id).unwrap();
    assert_eq!(gpu.rotation, DisplayRotation::Rotate90);
    assert_eq!(
        gpu.adapter_luid,
        AdapterLuid {
            low_part: 2,
            high_part: 0
        }
    );
    assert_eq!(h.read_back(id), 22);
    h.core.end_capture(id, h.now).unwrap();
    assert!(h.core.all_displays_ready());
}

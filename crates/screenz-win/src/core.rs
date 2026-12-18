//! Single-threaded capture state machine.
//!
//! One value of [`Core`] lives on the thread that runs the message loop. Every method does a
//! bounded amount of work and returns; nothing here sleeps or waits. Work that takes several steps
//! (bringing a display up, seeding its first image, reading a frame back) advances by one step per
//! call to [`Core::tick_with`], and [`Core::next_deadline`] tells the message loop when to call again.
//!
//! What still has to happen is always computed from the current state of each display (device
//! present, session open, image valid, capture active). No queue of requests exists, so a request
//! cannot be dropped and a display that fails never causes work on a display that is healthy.

use core::fmt;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use screenz_core::{Bgra8Image, Rect};

use crate::WinError;
use crate::backend::{Acquired, Backend, RawWaitHandle, ReadbackSignal};
use crate::duplication::FrameInfo;
use crate::monitor::{AdapterLuid, DisplayRotation, MonitorInfo, device_names_match};
use crate::overlay::OverlayId;

/// Upper bound on frame acquisitions in one refresh, so a busy display cannot hold the trigger.
pub const MAX_REFRESH_ACQUIRES: u32 = 16;

const SEED_POLL_ACQUIRES: u32 = 4;
const DEFAULT_TRIGGER_DEADLINE: Duration = Duration::from_millis(500);
const DEFAULT_READBACK_STEP_BYTES: usize = 4 << 20;
const CLOSED_CAPTURE_HISTORY: usize = 64;
const PENDING_POLL_INTERVAL: Duration = Duration::from_millis(1);
const READBACK_POLL_INTERVAL: Duration = Duration::from_micros(500);
/// A fence event that was consumed without a completed copy would otherwise never wake the loop.
const READBACK_SAFETY_POLL: Duration = Duration::from_millis(5);

/// Identifies one triggered capture.
///
/// Every read and every `end_capture` names the capture it means. A call with the id of a capture
/// that ended, was replaced or failed returns that reason and leaves the current capture alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CaptureId(pub(crate) u64);

impl CaptureId {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for CaptureId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}

/// When Desktop Duplication sessions are open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionPolicy {
    /// Sessions stay open while the engine exists. A warm session with its frame released has no
    /// measurable idle cost, and a cold open costs tens of milliseconds at the trigger.
    #[default]
    AlwaysWarm,
    /// A session opens when its display is prewarmed or triggered and closes after `idle_timeout`
    /// without activity. A close never happens while a capture is active.
    OpenOnApproach { idle_timeout: Duration },
}

#[derive(Debug, Clone, Copy)]
pub struct EngineConfig {
    pub policy: SessionPolicy,
    /// Longest time a trigger on a display without a valid image stays pending.
    pub trigger_deadline: Duration,
    /// Bytes of mapped frame data copied to CPU memory per engine call. Bounds how long one call
    /// holds the message loop during a readback.
    pub readback_step_bytes: usize,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            policy: SessionPolicy::AlwaysWarm,
            trigger_deadline: DEFAULT_TRIGGER_DEADLINE,
            readback_step_bytes: DEFAULT_READBACK_STEP_BYTES,
        }
    }
}

/// System notification after which display sessions or the display list can be stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemEvent {
    CompositorChange,
    DisplayChange,
    SessionLock,
    SessionUnlock,
    PowerResume,
    DisplayPowerOn,
    DesktopSwitch,
}

/// Describes the desktop frame that a capture froze.
#[derive(Debug, Clone)]
pub struct FrozenFrameInfo {
    pub device_name: String,
    pub adapter_luid: AdapterLuid,
    pub bounds: Rect,
    pub surface_size: (u32, u32),
    pub rotation: DisplayRotation,
    /// Desktop images copied by the refresh that ran in the trigger call.
    pub desktop_updates: u32,
    pub pointer_only_frames: u32,
    pub last_frame_info: Option<FrameInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadbackTiming {
    /// From queueing the staging copy to the successful map.
    pub queue_to_map_ms: f64,
    /// From the map to the last copied row, including time between engine calls.
    pub copy_out_ms: f64,
    pub total_ms: f64,
    pub copy_steps: u32,
}

/// Result of a trigger call.
#[derive(Debug, Clone)]
pub enum TriggerOutcome {
    /// The desktop image is frozen now. The overlay can draw it in the same message-loop turn.
    Frozen {
        id: CaptureId,
        info: FrozenFrameInfo,
    },
    /// The display has no valid image yet. [`CaptureEvent::FrameFrozen`] or
    /// [`CaptureEvent::Failed`] follows before the trigger deadline.
    Pending { id: CaptureId },
}

impl TriggerOutcome {
    pub const fn id(&self) -> CaptureId {
        match self {
            Self::Frozen { id, .. } | Self::Pending { id } => *id,
        }
    }

    pub const fn is_frozen(&self) -> bool {
        matches!(self, Self::Frozen { .. })
    }
}

/// Something that happened to a capture after the call that started it returned.
#[derive(Debug, Clone)]
pub enum CaptureEvent {
    /// A pending capture froze its image.
    FrameFrozen {
        capture_id: CaptureId,
        info: FrozenFrameInfo,
    },
    /// The CPU copy of the frozen frame is complete and stays readable until `end_capture`.
    ReadbackReady {
        capture_id: CaptureId,
        timing: ReadbackTiming,
    },
    /// The capture is over without a usable result.
    Failed {
        capture_id: CaptureId,
        error: WinError,
    },
    /// The GPU device was lost after the readback completed. The CPU pixels stay readable, but
    /// the frozen texture can no longer be drawn.
    FrozenTextureLost { capture_id: CaptureId },
    /// A frame that `present_overlay` answered with `Deferred` could not be shown later. The
    /// capture itself is not affected.
    OverlayPresentFailed {
        capture_id: CaptureId,
        overlay: OverlayId,
        error: WinError,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadbackStatus {
    NotStarted,
    InFlight,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureStatus {
    Pending,
    Frozen {
        readback: ReadbackStatus,
        /// False after a device loss took the frozen GPU texture.
        gpu_texture: bool,
    },
}

#[derive(Debug, Clone)]
pub struct DisplaySummary {
    pub device_name: String,
    pub adapter_luid: AdapterLuid,
    pub bounds: Rect,
    pub surface_size: (u32, u32),
    pub rotation: DisplayRotation,
    pub is_primary: bool,
    pub refresh_hz: u32,
    pub session_open: bool,
    pub has_valid_image: bool,
    /// A frozen capture currently holds this display's image.
    pub capture_active: bool,
    /// Number of Desktop Duplication sessions opened for this display so far.
    pub session_opens: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrewarmOutcome {
    pub session_open: bool,
    pub has_valid_image: bool,
    /// Desktop images that this call copied into the live texture.
    pub desktop_updates: u32,
    /// Frames that carried only a pointer change.
    pub pointer_only_frames: u32,
    /// Frames that the compositor presented since the previous refresh, as counted by Desktop
    /// Duplication.
    pub accumulated_frames: u32,
}

#[derive(Debug, Clone)]
enum ClosedReason {
    Ended,
    Replaced,
    Invalidated(String),
    Failed(String),
}

/// Retry delay after `failures` consecutive failures. Retries never stop, because a lock screen,
/// a secure desktop or a display that is off can last any length of time.
fn backoff_delay(failures: u32) -> Duration {
    match failures {
        0 => Duration::ZERO,
        1 => Duration::from_millis(50),
        2 => Duration::from_millis(100),
        3 => Duration::from_millis(200),
        4 => Duration::from_millis(400),
        5 => Duration::from_millis(800),
        _ => Duration::from_millis(1000),
    }
}

/// Interval before the next poll for the first image of a session. Short at first, because the
/// image normally arrives within a few milliseconds, then long, because a display that shows
/// nothing new can stay without an image for a long time.
fn seed_poll_delay(attempts: u32) -> Duration {
    match attempts {
        0..=20 => Duration::from_millis(1),
        21..=60 => Duration::from_millis(5),
        _ => Duration::from_millis(50),
    }
}

#[derive(Debug, Default)]
pub(crate) struct Backoff {
    failures: u32,
    not_before: Option<Instant>,
}

impl Backoff {
    pub(crate) fn fail(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        self.not_before = Some(now + backoff_delay(self.failures));
    }

    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn due_at(&self, now: Instant) -> Instant {
        self.not_before.unwrap_or(now)
    }
}

struct Adapter<B: Backend> {
    luid: AdapterLuid,
    device: Option<B::Device>,
    /// Changes with every device instance, so a resource can tell whether its device still exists.
    generation: u64,
    backoff: Backoff,
    health_check: bool,
}

struct Display<B: Backend> {
    name: Rc<str>,
    adapter_luid: AdapterLuid,
    bounds: Rect,
    surface_size: (u32, u32),
    /// Surface size that the open session, or the last one, described.
    described_size: (u32, u32),
    /// A described size and the size the frames of that session really had. A frame is the
    /// authority on its own size, and the description can differ from it on a rotated display.
    learned_size: Option<((u32, u32), (u32, u32))>,
    rotation: DisplayRotation,
    is_primary: bool,
    refresh_hz: u32,
    session: Option<B::Session>,
    /// The open session has delivered at least one desktop image.
    image_since_open: bool,
    /// Changes whenever the session opens or closes. A frozen texture that returns under the
    /// same epoch still holds the newest image of that session.
    session_epoch: u64,
    session_opens: u64,
    /// The texture that receives desktop images. A frozen capture takes it and returns it.
    live: Option<B::Texture>,
    live_valid: bool,
    staging: Option<B::Staging>,
    cpu: Option<Bgra8Image>,
    open_backoff: Backoff,
    buffer_backoff: Backoff,
    seed_attempts: u32,
    seed_poll_at: Option<Instant>,
    /// Set by a system event: the session may be dead and one acquisition will show it.
    validate: bool,
    /// Under `SessionPolicy::OpenOnApproach`, the session is wanted until this time.
    wanted_until: Option<Instant>,
    last_frame: Option<FrameInfo>,
}

impl<B: Backend> Display<B> {
    fn new(monitor: &MonitorInfo) -> Self {
        let surface_size = monitor
            .rotation
            .unrotated_dimensions(monitor.bounds.width, monitor.bounds.height);
        Self {
            name: Rc::from(monitor.device_name.as_str()),
            adapter_luid: monitor.adapter_luid,
            bounds: monitor.bounds,
            surface_size,
            described_size: surface_size,
            learned_size: None,
            rotation: monitor.rotation,
            is_primary: monitor.is_primary,
            refresh_hz: monitor.refresh_hz,
            session: None,
            image_since_open: false,
            session_epoch: 0,
            session_opens: 0,
            live: None,
            live_valid: false,
            staging: None,
            cpu: None,
            open_backoff: Backoff::default(),
            buffer_backoff: Backoff::default(),
            seed_attempts: 0,
            seed_poll_at: None,
            validate: false,
            wanted_until: None,
            last_frame: None,
        }
    }

    fn close_session(&mut self) {
        if self.session.take().is_some() {
            self.session_epoch += 1;
        }
        self.image_since_open = false;
        self.live_valid = false;
        self.last_frame = None;
        self.seed_attempts = 0;
        self.seed_poll_at = None;
        self.validate = false;
    }

    fn drop_gpu_buffers(&mut self) {
        self.live = None;
        self.staging = None;
        self.live_valid = false;
    }

    fn cpu_fits(&self) -> bool {
        self.cpu
            .as_ref()
            .is_some_and(|c| (c.width(), c.height()) == self.surface_size)
    }
}

enum Readback<B: Backend> {
    NotStarted,
    InFlight {
        signal: ReadbackSignal,
        queued_at: Instant,
    },
    Copying {
        mapping: B::Mapping,
        next_row: u32,
        queued_at: Instant,
        mapped_at: Instant,
        steps: u32,
    },
    Ready,
}

struct Frozen<B: Backend> {
    adapter_luid: AdapterLuid,
    device_generation: u64,
    session_epoch: u64,
    surface_size: (u32, u32),
    rotation: DisplayRotation,
    /// `None` after a device loss.
    texture: Option<B::Texture>,
    staging: Option<B::Staging>,
    cpu: Bgra8Image,
    readback: Readback<B>,
}

enum CaptureState<B: Backend> {
    Pending { deadline: Instant },
    Frozen(Frozen<B>),
}

struct Capture<B: Backend> {
    id: CaptureId,
    display: Rc<str>,
    state: CaptureState<B>,
}

#[derive(Debug, Clone, Copy, Default)]
struct RefreshStats {
    desktop_updates: u32,
    pointer_only_frames: u32,
    accumulated_frames: u32,
}

/// A step that can take tens of milliseconds. A tick runs at most one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeavyStep {
    Topology,
    CreateDevice(usize),
    OpenSession(usize),
    AllocateBuffers(usize),
}

/// The slow step that a tick ran. Each can take tens of milliseconds, so a tick runs at most
/// one, and none while a capture is frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickStep {
    EnumerateDisplays,
    CreateDevice,
    OpenSession,
    AllocateBuffers,
    /// The engine built a new swap chain for an overlay whose device was replaced.
    RebuildOverlay,
}

impl From<HeavyStep> for TickStep {
    fn from(step: HeavyStep) -> Self {
        match step {
            HeavyStep::Topology => Self::EnumerateDisplays,
            HeavyStep::CreateDevice(_) => Self::CreateDevice,
            HeavyStep::OpenSession(_) => Self::OpenSession,
            HeavyStep::AllocateBuffers(_) => Self::AllocateBuffers,
        }
    }
}

/// The frozen GPU texture of a capture together with the device that owns it.
pub(crate) struct FrozenGpu<'a, B: Backend> {
    pub device: &'a B::Device,
    pub texture: &'a B::Texture,
    pub staging: &'a B::Staging,
    pub adapter_luid: AdapterLuid,
    pub device_generation: u64,
    pub rotation: DisplayRotation,
}

pub(crate) struct Core<B: Backend> {
    backend: B,
    config: EngineConfig,
    adapters: Vec<Adapter<B>>,
    displays: Vec<Display<B>>,
    capture: Option<Capture<B>>,
    // The other displays keep their frozen textures in their live slots. Ticks already
    // skip refresh while frozen, and prewarm must respect the same boundary.
    desktop_frozen: bool,
    closed: VecDeque<(CaptureId, ClosedReason)>,
    events: VecDeque<CaptureEvent>,
    next_capture_id: u64,
    next_device_generation: u64,
    topology_stale: bool,
    topology_backoff: Backoff,
}

impl Core<crate::d3d_backend::D3dBackend> {
    pub(crate) fn stream_parts(
        &mut self,
        name: &str,
    ) -> Result<
        (
            &crate::d3d11::D3d11Device,
            &mut crate::duplication::DesktopDuplication,
            &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
        ),
        WinError,
    > {
        if self.capture.is_some() {
            return Err(WinError::NotCurrentlyAvailable);
        }
        let di = self.display_index(name)?;
        let ai = self
            .adapter_index(self.displays[di].adapter_luid)
            .ok_or(WinError::AccessLost)?;
        let display = &mut self.displays[di];
        let device = &self.adapters[ai]
            .device
            .as_ref()
            .ok_or(WinError::AccessLost)?
            .d3d;
        Ok((
            device,
            display.session.as_mut().ok_or(WinError::AccessLost)?,
            display.staging.as_ref().ok_or(WinError::NoValidFrame)?,
        ))
    }
}

impl<B: Backend> Core<B> {
    /// Creates the state machine without touching the GPU. The first ticks enumerate the
    /// displays and bring them up one step at a time.
    pub(crate) fn new(backend: B, config: EngineConfig) -> Self {
        Self {
            backend,
            config,
            adapters: Vec::new(),
            displays: Vec::new(),
            capture: None,
            desktop_frozen: false,
            closed: VecDeque::with_capacity(CLOSED_CAPTURE_HISTORY),
            events: VecDeque::new(),
            next_capture_id: 1,
            next_device_generation: 1,
            topology_stale: true,
            topology_backoff: Backoff::default(),
        }
    }

    pub(crate) fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub(crate) fn poll_event(&mut self) -> Option<CaptureEvent> {
        self.events.pop_front()
    }

    pub(crate) fn push_event(&mut self, event: CaptureEvent) {
        self.events.push_back(event);
    }

    pub(crate) fn displays(&self) -> Vec<DisplaySummary> {
        self.displays
            .iter()
            .map(|d| DisplaySummary {
                device_name: d.name.to_string(),
                adapter_luid: d.adapter_luid,
                bounds: d.bounds,
                surface_size: d.surface_size,
                rotation: d.rotation,
                is_primary: d.is_primary,
                refresh_hz: d.refresh_hz,
                session_open: d.session.is_some(),
                has_valid_image: d.live_valid,
                capture_active: self.frozen_on(&d.name),
                session_opens: d.session_opens,
            })
            .collect()
    }

    /// True when the display list is current and every display has an open session with a valid
    /// image, or lends that image to a frozen capture.
    pub(crate) fn all_displays_ready(&self) -> bool {
        !self.topology_stale
            && !self.displays.is_empty()
            && self
                .displays
                .iter()
                .all(|d| d.session.is_some() && (d.live_valid || self.frozen_on(&d.name)))
    }

    pub(crate) fn set_policy(&mut self, policy: SessionPolicy, now: Instant) {
        self.config.policy = policy;
        for di in 0..self.displays.len() {
            if self.displays[di].session.is_some() {
                self.touch(di, now);
            }
        }
    }

    /// Records that a system event may have invalidated sessions or the display list. The checks
    /// run on the next ticks, after an active capture has ended.
    pub(crate) fn system_event(&mut self, _event: SystemEvent) {
        self.topology_stale = true;
        self.topology_backoff.reset();
        for adapter in &mut self.adapters {
            adapter.health_check = adapter.device.is_some();
        }
        for display in &mut self.displays {
            display.validate = display.session.is_some();
            display.open_backoff.reset();
        }
    }

    /// Closes the session of one display so that the next ticks open a new one.
    pub(crate) fn invalidate_session(&mut self, device_name: &str) -> Result<(), WinError> {
        let di = self.display_index(device_name)?;
        self.displays[di].close_session();
        self.displays[di].open_backoff.reset();
        Ok(())
    }

    /// Tells the state machine that an operation outside it saw the device of `adapter` fail.
    pub(crate) fn report_device_lost(&mut self, adapter: AdapterLuid, now: Instant) {
        if let Some(ai) = self.adapters.iter().position(|a| a.luid == adapter)
            && self.adapters[ai].device.is_some()
        {
            self.device_lost(ai, now);
        }
    }

    /// Asks for a check of the device of `adapter` on the next tick. An operation outside the
    /// state machine calls this after an error that it cannot attribute.
    pub(crate) fn request_health_check(&mut self, adapter: AdapterLuid) {
        if let Some(ai) = self.adapter_index(adapter) {
            self.adapters[ai].health_check = self.adapters[ai].device.is_some();
        }
    }

    #[cfg(test)]
    pub(crate) fn has_pending_health_check(&self) -> bool {
        self.adapters
            .iter()
            .any(|a| a.health_check && a.device.is_some())
    }

    pub(crate) fn adapter_device(&self, adapter: AdapterLuid) -> Option<(&B::Device, u64)> {
        let a = self.adapters.iter().find(|a| a.luid == adapter)?;
        a.device.as_ref().map(|device| (device, a.generation))
    }

    pub(crate) fn display_adapter(&self, device_name: &str) -> Result<AdapterLuid, WinError> {
        let di = self.display_index(device_name)?;
        Ok(self.displays[di].adapter_luid)
    }

    /// Refreshes the live image of a display that the pointer approaches, so the trigger finds
    /// little or nothing to copy. Does nothing while a capture holds the image of that display.
    pub(crate) fn prewarm(
        &mut self,
        device_name: &str,
        now: Instant,
    ) -> Result<PrewarmOutcome, WinError> {
        let di = self.display_index(device_name)?;
        let mut stats = RefreshStats::default();
        if !self.frozen_on(device_name) {
            self.touch(di, now);
            stats = self.refresh(di, MAX_REFRESH_ACQUIRES, now);
        }
        let d = &self.displays[di];
        Ok(PrewarmOutcome {
            session_open: d.session.is_some(),
            has_valid_image: d.live_valid,
            desktop_updates: stats.desktop_updates,
            pointer_only_frames: stats.pointer_only_frames,
            accumulated_frames: stats.accumulated_frames,
        })
    }

    pub(crate) fn trigger_desktop(
        &mut self,
        first: &str,
        now: Instant,
    ) -> Result<CaptureId, WinError> {
        if self.capture.is_some() || !self.all_displays_ready() {
            return Err(WinError::NotCurrentlyAvailable);
        }
        if self.config.trigger_deadline.is_zero() {
            return Err(WinError::Timeout);
        }
        let first_index = self.display_index(first)?;
        for di in 0..self.displays.len() {
            if di != first_index {
                self.refresh(di, MAX_REFRESH_ACQUIRES, now);
            }
        }
        self.touch(first_index, now);
        self.refresh(first_index, MAX_REFRESH_ACQUIRES, now);
        if !self.all_displays_ready() {
            return Err(WinError::NoValidFrame);
        }
        let id = CaptureId(self.next_capture_id);
        self.hold_frame(first_index, id, now)?;
        self.next_capture_id += 1;
        self.desktop_frozen = true;
        Ok(id)
    }

    /// Move the readback slot to another frozen display without acquiring a new frame.
    pub(crate) fn select_display(
        &mut self,
        id: CaptureId,
        name: &str,
        now: Instant,
    ) -> Result<(), WinError> {
        if !self.desktop_frozen || !matches!(self.frozen(id)?.readback, Readback::NotStarted) {
            return Err(WinError::Unsupported(
                "cannot switch display after readback starts",
            ));
        }
        if self
            .capture
            .as_ref()
            .is_some_and(|c| device_names_match(&c.display, name))
        {
            return Ok(());
        }
        let di = self.display_index(name)?;
        if !self.displays[di].live_valid {
            return Err(WinError::NoValidFrame);
        }
        let previous = self.capture.take().expect("frozen capture");
        self.return_buffers(previous, now);
        if let Err(error) = self.hold_frame(di, id, now) {
            self.desktop_frozen = false;
            self.record_closed(id, ClosedReason::Failed(error.to_string()));
            return Err(error);
        }
        Ok(())
    }

    /// Freezes the current desktop image of a display.
    ///
    /// A trigger that is invalid (unknown display, zero deadline) returns an error and changes
    /// nothing. A valid trigger replaces the active capture, if one exists.
    pub(crate) fn trigger(
        &mut self,
        device_name: &str,
        deadline: Duration,
        now: Instant,
    ) -> Result<TriggerOutcome, WinError> {
        if deadline.is_zero() {
            return Err(WinError::Timeout);
        }
        let di = self.display_index(device_name)?;
        if self.capture.is_some() {
            self.close_capture(ClosedReason::Replaced, now);
        }
        let id = CaptureId(self.next_capture_id);
        self.next_capture_id += 1;
        self.touch(di, now);

        let stats = self.refresh(di, MAX_REFRESH_ACQUIRES, now);
        if self.displays[di].live_valid {
            return match self.freeze(di, id, stats, now) {
                Ok(info) => Ok(TriggerOutcome::Frozen { id, info }),
                Err(err) => {
                    self.record_closed(id, ClosedReason::Failed(err.to_string()));
                    Err(err)
                }
            };
        }

        self.capture = Some(Capture {
            id,
            display: self.displays[di].name.clone(),
            state: CaptureState::Pending {
                deadline: now + deadline,
            },
        });
        Ok(TriggerOutcome::Pending { id })
    }

    /// Queues the copy of the frozen frame to CPU memory. Calling it again has no effect.
    pub(crate) fn start_readback(&mut self, id: CaptureId, now: Instant) -> Result<(), WinError> {
        let frozen = self.frozen(id)?;
        if !matches!(frozen.readback, Readback::NotStarted) {
            return Ok(());
        }
        let ai = self.frozen_adapter_index(frozen);
        let capture = self.capture.as_mut().expect("frozen capture exists");
        let CaptureState::Frozen(frozen) = &mut capture.state else {
            unreachable!("checked by frozen()");
        };
        let (Some(ai), Some(texture), Some(staging)) =
            (ai, frozen.texture.as_ref(), frozen.staging.as_ref())
        else {
            return Err(WinError::FrozenTextureLost(id));
        };
        let device = self.adapters[ai].device.as_ref().expect("checked device");
        match self.backend.queue_readback(device, texture, staging) {
            Ok(signal) => {
                frozen.readback = Readback::InFlight {
                    signal,
                    queued_at: Instant::now(),
                };
                Ok(())
            }
            Err(err) => {
                self.readback_failed(ai, err.clone(), now);
                Err(err)
            }
        }
    }

    /// Ends the capture named by `id` and returns its buffers to the display. An id that is not
    /// the active capture returns the reason and has no effect.
    pub(crate) fn end_capture(&mut self, id: CaptureId, now: Instant) -> Result<(), WinError> {
        match &self.capture {
            Some(capture) if capture.id == id => {
                self.close_capture(ClosedReason::Ended, now);
                Ok(())
            }
            _ => Err(self.closed_error(id)),
        }
    }

    pub(crate) fn capture_status(&self, id: CaptureId) -> Result<CaptureStatus, WinError> {
        match &self.capture {
            Some(capture) if capture.id == id => Ok(match &capture.state {
                CaptureState::Pending { .. } => CaptureStatus::Pending,
                CaptureState::Frozen(frozen) => CaptureStatus::Frozen {
                    readback: match frozen.readback {
                        Readback::NotStarted => ReadbackStatus::NotStarted,
                        Readback::InFlight { .. } | Readback::Copying { .. } => {
                            ReadbackStatus::InFlight
                        }
                        Readback::Ready => ReadbackStatus::Ready,
                    },
                    gpu_texture: frozen.texture.is_some(),
                },
            }),
            _ => Err(self.closed_error(id)),
        }
    }

    /// The complete CPU copy of the frozen frame.
    pub(crate) fn pixels(&self, id: CaptureId) -> Result<&Bgra8Image, WinError> {
        let frozen = self.frozen(id)?;
        match frozen.readback {
            Readback::Ready => Ok(&frozen.cpu),
            _ => Err(WinError::ReadbackNotReady(id)),
        }
    }

    pub(crate) fn frozen_gpu(&self, id: CaptureId) -> Result<FrozenGpu<'_, B>, WinError> {
        let frozen = self.frozen(id)?;
        let texture = frozen
            .texture
            .as_ref()
            .ok_or(WinError::FrozenTextureLost(id))?;
        let ai = self
            .frozen_adapter_index(frozen)
            .ok_or(WinError::FrozenTextureLost(id))?;
        Ok(FrozenGpu {
            device: self.adapters[ai].device.as_ref().expect("checked device"),
            texture,
            staging: frozen
                .staging
                .as_ref()
                .ok_or(WinError::FrozenTextureLost(id))?,
            adapter_luid: frozen.adapter_luid,
            device_generation: frozen.device_generation,
            rotation: frozen.rotation,
        })
    }

    /// Handle that signals when the queued readback copy completes, if the device provides one.
    pub(crate) fn readback_wait_handle(&self) -> Option<RawWaitHandle> {
        let Some(Capture {
            state: CaptureState::Frozen(frozen),
            ..
        }) = &self.capture
        else {
            return None;
        };
        let Readback::InFlight { signal, .. } = &frozen.readback else {
            return None;
        };
        let ai = self.frozen_adapter_index(frozen)?;
        let device = self.adapters[ai].device.as_ref()?;
        self.backend.readback_wait_handle(device, signal)
    }

    #[cfg(test)]
    pub(crate) fn tick(&mut self, now: Instant) -> Option<TickStep> {
        self.tick_with(now, true)
    }

    /// Advances all work that is due at `now` by one bounded step. Returns the slow step that
    /// ran, if one did. With `slow_steps` false the tick runs no slow step, so the caller can
    /// act on input first; the step stays due.
    pub(crate) fn tick_with(&mut self, now: Instant, slow_steps: bool) -> Option<TickStep> {
        self.advance_readback(now);
        // The check is one cheap call. A lost device ends a frozen capture in any case, and the
        // caller should learn it at once.
        self.check_device_health(now);
        // While a capture is frozen the user drags a selection. Recovery steps would stall the
        // message loop and would close the session that the frozen image came from, so they wait.
        if self.has_frozen_capture() {
            return None;
        }
        let step = if slow_steps {
            self.due_heavy_step(now)
        } else {
            None
        };
        if let Some(step) = step {
            self.run_heavy_step(step, now);
        }
        self.poll_displays(now);
        self.resolve_pending(now);
        self.close_idle_sessions(now);
        step.map(TickStep::from)
    }

    /// Earliest time at which `tick` has work. `None` means the engine is idle until the next
    /// call from outside.
    pub(crate) fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |t: Instant| {
            earliest = Some(earliest.map_or(t, |e| e.min(t)));
        };

        if let Some(Capture { state, .. }) = &self.capture {
            match state {
                CaptureState::Pending { deadline } => consider(*deadline),
                CaptureState::Frozen(frozen) => match &frozen.readback {
                    Readback::InFlight { .. } => {
                        consider(if self.readback_wait_handle().is_some() {
                            now + READBACK_SAFETY_POLL
                        } else {
                            now + READBACK_POLL_INTERVAL
                        });
                    }
                    Readback::Copying { .. } => consider(now),
                    Readback::NotStarted | Readback::Ready => {}
                },
            }
        }
        for adapter in &self.adapters {
            if adapter.health_check && adapter.device.is_some() {
                consider(now);
            }
        }
        if self.has_frozen_capture() {
            return earliest;
        }

        self.for_each_heavy_step(now, &mut |due_at, _, _| consider(due_at));
        for (di, d) in self.displays.iter().enumerate() {
            if d.session.is_none() {
                continue;
            }
            if let SessionPolicy::OpenOnApproach { .. } = self.config.policy
                && !self.pending_on(di)
            {
                consider(d.wanted_until.unwrap_or(now));
            }
            if d.live.is_none() {
                continue;
            }
            if d.validate {
                consider(now);
            } else if !d.live_valid {
                consider(d.seed_poll_at.unwrap_or(now));
            }
        }
        earliest
    }

    fn display_index(&self, device_name: &str) -> Result<usize, WinError> {
        self.displays
            .iter()
            .position(|d| device_names_match(&d.name, device_name))
            .ok_or_else(|| WinError::OutputNotFound {
                device_name: device_name.to_string(),
            })
    }

    fn adapter_index(&self, luid: AdapterLuid) -> Option<usize> {
        self.adapters.iter().position(|a| a.luid == luid)
    }

    pub(crate) fn has_frozen_capture(&self) -> bool {
        matches!(
            self.capture,
            Some(Capture {
                state: CaptureState::Frozen(_),
                ..
            })
        )
    }

    fn frozen_on(&self, device_name: &str) -> bool {
        self.desktop_frozen
            || matches!(
                &self.capture,
                Some(Capture { display, state: CaptureState::Frozen(_), .. })
                    if device_names_match(display, device_name)
            )
    }

    fn pending_on(&self, di: usize) -> bool {
        matches!(
            &self.capture,
            Some(Capture { display, state: CaptureState::Pending { .. }, .. })
                if device_names_match(display, &self.displays[di].name)
        )
    }

    fn frozen(&self, id: CaptureId) -> Result<&Frozen<B>, WinError> {
        match &self.capture {
            Some(capture) if capture.id == id => match &capture.state {
                CaptureState::Frozen(frozen) => Ok(frozen),
                CaptureState::Pending { .. } => Err(WinError::CapturePending(id)),
            },
            _ => Err(self.closed_error(id)),
        }
    }

    /// Index of the adapter whose current device still is the device the capture froze on.
    fn frozen_adapter_index(&self, frozen: &Frozen<B>) -> Option<usize> {
        let ai = self.adapter_index(frozen.adapter_luid)?;
        let a = &self.adapters[ai];
        (a.device.is_some() && a.generation == frozen.device_generation).then_some(ai)
    }

    fn record_closed(&mut self, id: CaptureId, reason: ClosedReason) {
        if self.closed.len() >= CLOSED_CAPTURE_HISTORY {
            self.closed.pop_front();
        }
        self.closed.push_back((id, reason));
    }

    fn closed_error(&self, id: CaptureId) -> WinError {
        match self.closed.iter().rev().find(|(closed, _)| *closed == id) {
            Some((_, ClosedReason::Ended)) => WinError::CaptureEnded(id),
            Some((_, ClosedReason::Replaced)) => WinError::CaptureReplaced(id),
            Some((_, ClosedReason::Invalidated(reason))) => WinError::CaptureInvalidated {
                id,
                reason: reason.clone(),
            },
            Some((_, ClosedReason::Failed(reason))) => WinError::CaptureFailed {
                id,
                reason: reason.clone(),
            },
            None => WinError::UnknownCapture(id),
        }
    }

    /// Restarts the idle timer of a display under `SessionPolicy::OpenOnApproach`.
    fn touch(&mut self, di: usize, now: Instant) {
        self.displays[di].wanted_until = match self.config.policy {
            SessionPolicy::AlwaysWarm => None,
            SessionPolicy::OpenOnApproach { idle_timeout } => Some(now + idle_timeout),
        };
    }

    fn wants_session(&self, di: usize, now: Instant) -> bool {
        match self.config.policy {
            SessionPolicy::AlwaysWarm => true,
            SessionPolicy::OpenOnApproach { .. } => {
                self.pending_on(di) || self.displays[di].wanted_until.is_some_and(|t| now < t)
            }
        }
    }

    /// Copies waiting desktop frames of a display into its live texture.
    fn refresh(&mut self, di: usize, max_acquires: u32, now: Instant) -> RefreshStats {
        let mut stats = RefreshStats::default();
        let d = &mut self.displays[di];
        let Some(ai) = self.adapters.iter().position(|a| a.luid == d.adapter_luid) else {
            return stats;
        };
        let (Some(device), Some(session), Some(live)) = (
            self.adapters[ai].device.as_ref(),
            d.session.as_mut(),
            d.live.as_ref(),
        ) else {
            return stats;
        };
        d.validate = false;

        let mut failure = None;
        let mut frame_size = None;
        for _ in 0..max_acquires {
            match self.backend.acquire(device, session, live) {
                Ok(Acquired::Image(info)) => {
                    d.live_valid = true;
                    d.image_since_open = true;
                    d.last_frame = Some(info);
                    stats.desktop_updates += 1;
                    stats.accumulated_frames = stats
                        .accumulated_frames
                        .saturating_add(info.accumulated_frames);
                }
                Ok(Acquired::PointerOnly) => stats.pointer_only_frames += 1,
                Ok(Acquired::NoFrame) => break,
                Ok(Acquired::SizeMismatch { frame_size: size }) => {
                    frame_size = Some(size);
                    failure = Some(WinError::ModeChangeInProgress);
                    break;
                }
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
        }
        if stats.desktop_updates > 0 {
            self.backend.flush(device);
            d.seed_attempts = 0;
            d.seed_poll_at = None;
            // The session works, so its next failure is a new event and not a repeated one.
            d.open_backoff.reset();
        }
        match failure {
            Some(err) if err.is_device_loss() => self.device_lost(ai, now),
            Some(_) => {
                let d = &mut self.displays[di];
                if let Some(size) = frame_size {
                    d.learned_size = Some((d.described_size, size));
                    if size != d.surface_size {
                        d.surface_size = size;
                        d.drop_gpu_buffers();
                    }
                }
                // A session that delivered images ended for an outside reason, such as a desktop
                // switch, and a new one can open at once. A session that never delivered an image
                // can fail the same way again, so its replacement waits for the backoff.
                if d.image_since_open {
                    d.open_backoff.reset();
                } else {
                    d.open_backoff.fail(now);
                }
                // Closing is enough: the next tick sees a display that wants a session and has
                // none.
                d.close_session();
                // An error that is not a known session state can be the first sign of a device
                // that stopped working.
                self.adapters[ai].health_check = true;
            }
            None => {}
        }
        stats
    }

    /// Moves the live image of a display into a new frozen capture.
    fn freeze(
        &mut self,
        di: usize,
        id: CaptureId,
        stats: RefreshStats,
        now: Instant,
    ) -> Result<FrozenFrameInfo, WinError> {
        self.hold_frame(di, id, now)?;
        let d = &self.displays[di];
        let info = FrozenFrameInfo {
            device_name: d.name.to_string(),
            adapter_luid: d.adapter_luid,
            bounds: d.bounds,
            surface_size: d.surface_size,
            rotation: d.rotation,
            desktop_updates: stats.desktop_updates,
            pointer_only_frames: stats.pointer_only_frames,
            last_frame_info: d.last_frame,
        };
        Ok(info)
    }

    fn hold_frame(&mut self, di: usize, id: CaptureId, now: Instant) -> Result<(), WinError> {
        let d = &mut self.displays[di];
        let ai = self
            .adapters
            .iter()
            .position(|a| a.luid == d.adapter_luid && a.device.is_some())
            .ok_or(WinError::NoValidFrame)?;
        let adapter = &self.adapters[ai];
        let device = adapter.device.as_ref().expect("checked device");

        // Every buffer the capture needs exists before the live texture moves. A failed
        // allocation then leaves the display with its image, and the next trigger can use it.
        let mut prepared = Ok(());
        if d.staging.is_none() {
            prepared = self
                .backend
                .create_staging(device, d.surface_size)
                .map(|staging| d.staging = Some(staging));
        }
        if prepared.is_ok() && !d.cpu_fits() {
            prepared = self
                .backend
                .alloc_cpu_image(d.surface_size)
                .map(|cpu| d.cpu = Some(cpu));
        }
        if let Err(err) = prepared {
            if err.is_device_loss() {
                self.device_lost(ai, now);
            } else {
                self.adapters[ai].health_check = true;
            }
            return Err(err);
        }
        let Some(texture) = d.live.take() else {
            return Err(WinError::NoValidFrame);
        };
        d.live_valid = false;

        self.capture = Some(Capture {
            id,
            display: d.name.clone(),
            state: CaptureState::Frozen(Frozen {
                adapter_luid: d.adapter_luid,
                device_generation: adapter.generation,
                session_epoch: d.session_epoch,
                surface_size: d.surface_size,
                rotation: d.rotation,
                texture: Some(texture),
                staging: d.staging.take(),
                cpu: d.cpu.take().expect("allocated above"),
                readback: Readback::NotStarted,
            }),
        });
        Ok(())
    }

    /// Ends the active capture and gives its buffers back to the display they came from.
    fn close_capture(&mut self, reason: ClosedReason, now: Instant) {
        let Some(capture) = self.capture.take() else {
            return;
        };
        self.desktop_frozen = false;
        self.record_closed(capture.id, reason);
        self.return_buffers(capture, now);
    }

    fn return_buffers(&mut self, capture: Capture<B>, now: Instant) {
        let di = self.display_index(&capture.display).ok();
        if let CaptureState::Frozen(mut frozen) = capture.state {
            let adapter_alive = self.frozen_adapter_index(&frozen);
            if let (Readback::Copying { .. }, Some(ai), Some(staging)) =
                (&frozen.readback, adapter_alive, frozen.staging.as_ref())
            {
                let device = self.adapters[ai].device.as_ref().expect("checked device");
                self.backend.unmap_staging(device, staging);
            }
            if let (Some(di), Some(_)) = (di, adapter_alive) {
                let d = &mut self.displays[di];
                if d.adapter_luid == frozen.adapter_luid && d.surface_size == frozen.surface_size {
                    if d.live.is_none()
                        && let Some(texture) = frozen.texture.take()
                    {
                        d.live = Some(texture);
                        // No frame was acquired while the capture held the texture. Under the
                        // same session it therefore still is the newest acquired image, and an
                        // acquisition that reports no change confirms it as current.
                        d.live_valid =
                            d.session.is_some() && d.session_epoch == frozen.session_epoch;
                    }
                    if d.staging.is_none() {
                        d.staging = frozen.staging.take();
                    }
                    if d.cpu.is_none() {
                        d.cpu = Some(frozen.cpu);
                    }
                }
            }
        }
        if let Some(di) = di {
            self.touch(di, now);
        }
    }

    fn fail_capture(&mut self, error: WinError, reason: ClosedReason, now: Instant) {
        if let Some(capture) = &self.capture {
            self.events.push_back(CaptureEvent::Failed {
                capture_id: capture.id,
                error,
            });
            self.close_capture(reason, now);
        }
    }

    fn readback_failed(&mut self, ai: usize, err: WinError, now: Instant) {
        if err.is_device_loss() {
            self.device_lost(ai, now);
        } else {
            self.adapters[ai].health_check = true;
            let reason = ClosedReason::Failed(err.to_string());
            self.fail_capture(err, reason, now);
        }
    }

    /// Drops everything that belonged to a lost device. The next ticks create a new device and
    /// reopen the sessions, because the displays still want them.
    fn device_lost(&mut self, ai: usize, now: Instant) {
        let luid = self.adapters[ai].luid;
        let lost_generation = self.adapters[ai].generation;
        if self.desktop_frozen
            && let Some(capture) = &self.capture
        {
            self.fail_capture(
                WinError::FrozenTextureLost(capture.id),
                ClosedReason::Failed("desktop device lost".into()),
                now,
            );
        }
        for d in self.displays.iter_mut().filter(|d| d.adapter_luid == luid) {
            d.close_session();
            d.drop_gpu_buffers();
            d.open_backoff.reset();
            d.buffer_backoff.reset();
        }

        let mut failed = None;
        if let Some(Capture {
            id,
            state: CaptureState::Frozen(frozen),
            ..
        }) = &mut self.capture
            && frozen.adapter_luid == luid
            && frozen.device_generation == lost_generation
        {
            if matches!(frozen.readback, Readback::Ready) {
                // The CPU copy is complete and does not depend on the device.
                if frozen.texture.take().is_some() {
                    self.events
                        .push_back(CaptureEvent::FrozenTextureLost { capture_id: *id });
                }
                frozen.staging = None;
            } else {
                frozen.texture = None;
                frozen.staging = None;
                frozen.readback = Readback::NotStarted;
                failed = Some(*id);
            }
        }

        let adapter = &mut self.adapters[ai];
        adapter.device = None;
        adapter.health_check = false;
        adapter.backoff.reset();
        self.topology_stale = true;
        self.topology_backoff.reset();

        if let Some(id) = failed {
            let reason = "the GPU device was lost before the readback completed".to_string();
            self.fail_capture(
                WinError::CaptureInvalidated {
                    id,
                    reason: reason.clone(),
                },
                ClosedReason::Invalidated(reason),
                now,
            );
        }
    }

    /// Moves a queued readback forward: checks completion, maps, and copies one bounded block.
    pub(crate) fn advance_readback(&mut self, now: Instant) {
        let (id, ai) = match &self.capture {
            Some(Capture {
                id,
                state: CaptureState::Frozen(frozen),
                ..
            }) if matches!(
                frozen.readback,
                Readback::InFlight { .. } | Readback::Copying { .. }
            ) =>
            {
                (*id, self.frozen_adapter_index(frozen))
            }
            _ => return,
        };
        let Some(ai) = ai else {
            let reason = "the GPU device of the capture no longer exists".to_string();
            self.fail_capture(
                WinError::CaptureInvalidated {
                    id,
                    reason: reason.clone(),
                },
                ClosedReason::Invalidated(reason),
                now,
            );
            return;
        };
        let Some(Capture {
            state: CaptureState::Frozen(frozen),
            ..
        }) = &mut self.capture
        else {
            return;
        };
        let device = self.adapters[ai].device.as_ref().expect("checked device");
        let staging = frozen.staging.as_ref().expect("readback owns its staging");

        if let Readback::InFlight { signal, queued_at } = &frozen.readback {
            let queued_at = *queued_at;
            let mapped = match self.backend.readback_complete(device, signal) {
                Ok(true) => self.backend.map_staging(device, staging),
                Ok(false) => Ok(None),
                Err(err) => Err(err),
            };
            match mapped {
                Ok(Some(mapping)) => {
                    frozen.readback = Readback::Copying {
                        mapping,
                        next_row: 0,
                        queued_at,
                        mapped_at: Instant::now(),
                        steps: 0,
                    };
                }
                Ok(None) => return,
                Err(err) => {
                    self.readback_failed(ai, err, now);
                    return;
                }
            }
        }

        let Readback::Copying {
            mapping,
            next_row,
            queued_at,
            mapped_at,
            steps,
        } = &mut frozen.readback
        else {
            return;
        };
        let height = frozen.cpu.height();
        let row_bytes = (frozen.cpu.width() as usize) * (Bgra8Image::BYTES_PER_PIXEL as usize);
        let rows_per_step = (self.config.readback_step_bytes / row_bytes.max(1)).max(1) as u32;
        let end_row = next_row.saturating_add(rows_per_step).min(height);
        // SAFETY: `mapping` came from `map_staging` on `staging`, which stays mapped until the
        // `unmap_staging` call below or in `close_capture`, and `frozen.cpu` was allocated with
        // the size of that staging surface.
        let copied = unsafe {
            self.backend
                .copy_mapped_rows(mapping, *next_row..end_row, &mut frozen.cpu)
        };
        if let Err(err) = copied {
            self.backend.unmap_staging(device, staging);
            frozen.readback = Readback::NotStarted;
            self.readback_failed(ai, err, now);
            return;
        }
        *next_row = end_row;
        *steps += 1;
        if end_row < height {
            return;
        }

        self.backend.unmap_staging(device, staging);
        let done = Instant::now();
        let timing = ReadbackTiming {
            queue_to_map_ms: duration_ms(mapped_at.saturating_duration_since(*queued_at)),
            copy_out_ms: duration_ms(done.saturating_duration_since(*mapped_at)),
            total_ms: duration_ms(done.saturating_duration_since(*queued_at)),
            copy_steps: *steps,
        };
        frozen.readback = Readback::Ready;
        self.events.push_back(CaptureEvent::ReadbackReady {
            capture_id: id,
            timing,
        });
    }

    /// Calls `visit` with the due time and priority of every heavy step that the current state
    /// requires. `tick` and `next_deadline` both read this list, so a step that is required
    /// always has a deadline.
    fn for_each_heavy_step(&self, now: Instant, visit: &mut dyn FnMut(Instant, u8, HeavyStep)) {
        if self.topology_stale {
            visit(self.topology_backoff.due_at(now), 0, HeavyStep::Topology);
        }
        for (ai, adapter) in self.adapters.iter().enumerate() {
            if adapter.device.is_none() {
                visit(adapter.backoff.due_at(now), 1, HeavyStep::CreateDevice(ai));
            }
        }
        for (di, d) in self.displays.iter().enumerate() {
            let has_device = self
                .adapter_index(d.adapter_luid)
                .is_some_and(|ai| self.adapters[ai].device.is_some());
            if !has_device {
                continue;
            }
            if d.session.is_none() && self.wants_session(di, now) {
                let priority = if self.pending_on(di) { 2 } else { 3 };
                visit(
                    d.open_backoff.due_at(now),
                    priority,
                    HeavyStep::OpenSession(di),
                );
            }
            if d.live.is_none() || d.staging.is_none() || !d.cpu_fits() {
                let priority = if self.pending_on(di) { 2 } else { 4 };
                visit(
                    d.buffer_backoff.due_at(now),
                    priority,
                    HeavyStep::AllocateBuffers(di),
                );
            }
        }
    }

    fn due_heavy_step(&self, now: Instant) -> Option<HeavyStep> {
        let mut best: Option<(u8, HeavyStep)> = None;
        self.for_each_heavy_step(now, &mut |due_at, priority, step| {
            if due_at <= now && best.is_none_or(|(p, _)| priority < p) {
                best = Some((priority, step));
            }
        });
        best.map(|(_, step)| step)
    }

    fn run_heavy_step(&mut self, step: HeavyStep, now: Instant) {
        match step {
            HeavyStep::Topology => self.reconcile_topology(now),
            HeavyStep::CreateDevice(ai) => self.create_device(ai, now),
            HeavyStep::OpenSession(di) => self.open_session(di, now),
            HeavyStep::AllocateBuffers(di) => self.allocate_buffers(di, now),
        }
    }

    /// Brings the display list in line with the system. A display that still exists on the same
    /// adapter keeps its session and its buffers.
    fn reconcile_topology(&mut self, now: Instant) {
        let listed = match self.backend.enumerate_displays() {
            Ok(monitors) => monitors,
            Err(_) => {
                self.topology_backoff.fail(now);
                return;
            }
        };
        // Two entries with one name would name the same session, so the first entry wins.
        let mut monitors: Vec<MonitorInfo> = Vec::with_capacity(listed.len());
        for monitor in listed {
            if !monitors
                .iter()
                .any(|m| device_names_match(&m.device_name, &monitor.device_name))
            {
                monitors.push(monitor);
            }
        }
        if monitors.is_empty() {
            // No display exists while the console session is disconnected or every display is
            // off. A display change notice normally ends that state; reading the list again
            // covers a notice that did not arrive.
            self.topology_backoff.fail(now);
        } else {
            self.topology_stale = false;
            self.topology_backoff.reset();
        }

        self.displays.retain(|d| {
            monitors
                .iter()
                .any(|m| device_names_match(&m.device_name, &d.name))
        });
        for (position, monitor) in monitors.iter().enumerate() {
            let existing = self
                .displays
                .iter()
                .position(|d| device_names_match(&d.name, &monitor.device_name));
            let di = match existing {
                Some(di) => {
                    let d = &mut self.displays[di];
                    if d.adapter_luid != monitor.adapter_luid {
                        // The session and the textures belong to the device of the old adapter.
                        d.close_session();
                        d.drop_gpu_buffers();
                        d.adapter_luid = monitor.adapter_luid;
                    }
                    d.is_primary = monitor.is_primary;
                    d.refresh_hz = monitor.refresh_hz;
                    if d.session.is_none() {
                        // An open session reports its own geometry, which is newer than this.
                        if monitor.bounds != d.bounds || monitor.rotation != d.rotation {
                            // What a frame taught about the surface size belongs to the old mode.
                            d.learned_size = None;
                        }
                        let size = monitor
                            .rotation
                            .unrotated_dimensions(monitor.bounds.width, monitor.bounds.height);
                        if d.learned_size.is_none() && size != d.surface_size {
                            d.surface_size = size;
                            d.drop_gpu_buffers();
                        }
                        d.bounds = monitor.bounds;
                        d.rotation = monitor.rotation;
                    }
                    di
                }
                None => {
                    self.displays.push(Display::new(monitor));
                    self.displays.len() - 1
                }
            };
            self.displays.swap(position, di);
        }

        let displays = &self.displays;
        self.adapters
            .retain(|a| displays.iter().any(|d| d.adapter_luid == a.luid));
        for d in &self.displays {
            if !self.adapters.iter().any(|a| a.luid == d.adapter_luid) {
                self.adapters.push(Adapter {
                    luid: d.adapter_luid,
                    device: None,
                    generation: 0,
                    backoff: Backoff::default(),
                    health_check: false,
                });
            }
        }
    }

    fn create_device(&mut self, ai: usize, now: Instant) {
        let adapter = &mut self.adapters[ai];
        match self.backend.create_device(adapter.luid) {
            Ok(device) => {
                adapter.device = Some(device);
                adapter.generation = self.next_device_generation;
                self.next_device_generation += 1;
                adapter.backoff.reset();
            }
            Err(_) => {
                adapter.backoff.fail(now);
                // The adapter may be gone; the display list decides whether to keep trying.
                self.topology_stale = true;
            }
        }
    }

    fn open_session(&mut self, di: usize, now: Instant) {
        let d = &mut self.displays[di];
        let Some(ai) = self.adapters.iter().position(|a| a.luid == d.adapter_luid) else {
            return;
        };
        let Some(device) = self.adapters[ai].device.as_ref() else {
            return;
        };
        match self.backend.open_session(device, &d.name) {
            Ok((session, desc)) => {
                d.session = Some(session);
                d.session_epoch += 1;
                d.session_opens += 1;
                d.image_since_open = false;
                d.bounds = desc.bounds;
                d.rotation = desc.rotation;
                d.described_size = desc.surface_size;
                let size = match d.learned_size {
                    Some((described, frame)) if described == desc.surface_size => frame,
                    _ => desc.surface_size,
                };
                if size != d.surface_size {
                    d.surface_size = size;
                    d.drop_gpu_buffers();
                }
                d.live_valid = false;
                // The backoff stays until the session delivers an image. A session that opens
                // and then fails before its first image must not reopen on every tick.
                d.seed_attempts = 0;
                d.seed_poll_at = Some(now);
            }
            Err(err) if err.is_device_loss() => self.device_lost(ai, now),
            Err(_) => {
                d.open_backoff.fail(now);
                // The display may have moved to another adapter or may be gone, or the device
                // may have stopped working.
                self.topology_stale = true;
                self.adapters[ai].health_check = true;
            }
        }
    }

    fn allocate_buffers(&mut self, di: usize, now: Instant) {
        let d = &mut self.displays[di];
        let Some(ai) = self.adapters.iter().position(|a| a.luid == d.adapter_luid) else {
            return;
        };
        let Some(device) = self.adapters[ai].device.as_ref() else {
            return;
        };
        let size = d.surface_size;
        let mut result = Ok(());
        if d.live.is_none() {
            result = self
                .backend
                .create_texture(device, size)
                .map(|texture| d.live = Some(texture));
            d.live_valid = false;
        }
        if result.is_ok() && d.staging.is_none() {
            result = self
                .backend
                .create_staging(device, size)
                .map(|staging| d.staging = Some(staging));
        }
        if result.is_ok() && !d.cpu_fits() {
            result = self
                .backend
                .alloc_cpu_image(size)
                .map(|cpu| d.cpu = Some(cpu));
        }
        match result {
            Ok(()) => {
                d.buffer_backoff.reset();
                if d.session.is_some() {
                    d.seed_poll_at = Some(now);
                }
            }
            Err(err) if err.is_device_loss() => self.device_lost(ai, now),
            Err(_) => {
                d.buffer_backoff.fail(now);
                self.adapters[ai].health_check = true;
            }
        }
    }

    fn check_device_health(&mut self, now: Instant) {
        for ai in 0..self.adapters.len() {
            let adapter = &mut self.adapters[ai];
            if !adapter.health_check {
                continue;
            }
            adapter.health_check = false;
            if let Some(device) = adapter.device.as_ref()
                && self.backend.device_health(device).is_err()
            {
                self.device_lost(ai, now);
            }
        }
    }

    /// Polls displays that wait for their first image or that a system event marked for a check.
    fn poll_displays(&mut self, now: Instant) {
        for di in 0..self.displays.len() {
            let d = &self.displays[di];
            if d.session.is_none() || d.live.is_none() {
                continue;
            }
            let seed_due = !d.live_valid && d.seed_poll_at.is_none_or(|t| now >= t);
            if !d.validate && !seed_due {
                continue;
            }
            self.refresh(di, SEED_POLL_ACQUIRES, now);
            let pending = self.pending_on(di);
            let d = &mut self.displays[di];
            d.validate = false;
            if d.session.is_some() && !d.live_valid {
                d.seed_attempts = d.seed_attempts.saturating_add(1);
                let delay = if pending {
                    PENDING_POLL_INTERVAL
                } else {
                    seed_poll_delay(d.seed_attempts)
                };
                d.seed_poll_at = Some(now + delay);
            }
        }
    }

    /// Completes or fails a pending capture.
    fn resolve_pending(&mut self, now: Instant) {
        let Some(Capture {
            id,
            display,
            state: CaptureState::Pending { deadline },
        }) = &self.capture
        else {
            return;
        };
        let (id, deadline) = (*id, *deadline);
        let di = match self.display_index(display) {
            Ok(di) => di,
            Err(err) => {
                let reason = ClosedReason::Failed(err.to_string());
                self.fail_capture(err, reason, now);
                return;
            }
        };
        if self.displays[di].live_valid {
            self.capture = None;
            match self.freeze(di, id, RefreshStats::default(), now) {
                Ok(info) => self.events.push_back(CaptureEvent::FrameFrozen {
                    capture_id: id,
                    info,
                }),
                Err(err) => {
                    self.record_closed(id, ClosedReason::Failed(err.to_string()));
                    self.events.push_back(CaptureEvent::Failed {
                        capture_id: id,
                        error: err,
                    });
                }
            }
        } else if now >= deadline {
            let reason = ClosedReason::Failed(WinError::Timeout.to_string());
            self.fail_capture(WinError::Timeout, reason, now);
        }
    }

    fn close_idle_sessions(&mut self, now: Instant) {
        if !matches!(self.config.policy, SessionPolicy::OpenOnApproach { .. }) {
            return;
        }
        for di in 0..self.displays.len() {
            if self.displays[di].session.is_some() && !self.wants_session(di, now) {
                self.displays[di].close_session();
            }
        }
    }
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests;

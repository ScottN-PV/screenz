//! The capture engine: one value on the message-loop thread that owns the D3D11 devices, the
//! Desktop Duplication sessions, every texture, the overlay windows and the system-event window.
//!
//! Every method is a direct call that does a bounded amount of work and returns. The message loop
//! drives the engine with four calls: [`CaptureEngine::wait_handles`] gives the handles to wait
//! on, [`CaptureEngine::on_handle_signaled`] handles one of them, [`CaptureEngine::next_deadline`]
//! bounds the wait, and [`CaptureEngine::tick`] runs the work that is due. [`crate::MessagePump`]
//! is that loop.

mod stream;
use core::marker::PhantomData;
use std::time::{Duration, Instant};
pub use stream::RegionStream;

use screenz_core::{Bgra8Image, Rect};
use windows::Win32::Foundation::{HANDLE, HWND};

use crate::WinError;
use crate::core::{
    Backoff, CaptureEvent, CaptureId, CaptureStatus, Core, DisplaySummary, EngineConfig,
    PrewarmOutcome, SessionPolicy, SystemEvent, TickStep, TriggerOutcome,
};
use crate::d3d_backend::{D3dBackend, GpuDevice};
use crate::d3d11::{D3d11Device, GpuEventQuery};
use crate::monitor::AdapterLuid;
use crate::overlay::{
    OverlayConfig, OverlayDisplayTiming, OverlayId, OverlayInput, OverlayRenderer, OverlayScene,
    OverlayWindow,
};
use crate::static_assert::assert_not_impl;
use crate::system_events::SystemEventWindow;

/// Result of asking an overlay to show a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentOutcome {
    /// The frame is queued for the display.
    Presented,
    /// The swap chain still holds its previous frame. The engine presents this scene when the
    /// swap chain signals that it is free; a newer scene replaces it.
    Deferred,
}

/// A point in the GPU command stream of one device. Measurements use it to learn when the GPU
/// has finished everything that was submitted before the marker.
pub struct GpuMarker {
    query: GpuEventQuery,
    adapter: AdapterLuid,
    device_generation: u64,
}

struct OverlaySlot {
    window: OverlayWindow,
    display: String,
    adapter: AdapterLuid,
    /// A frame that waits for the swap chain to become free.
    pending: Option<(CaptureId, OverlayScene)>,
    /// Delays the next attempt to rebuild the GPU half after a failed one.
    rebuild_backoff: Backoff,
}

struct RendererSlot {
    adapter: AdapterLuid,
    device_generation: u64,
    renderer: OverlayRenderer,
}

pub struct CaptureEngine {
    overlays: Vec<OverlaySlot>,
    renderers: Vec<RendererSlot>,
    system_window: SystemEventWindow,
    core: Core<D3dBackend>,
    next_overlay_id: u32,
    system_events_seen: u64,
    #[cfg(test)]
    fail_next_overlay_rebuild: Option<WinError>,
    /// The immediate context and the windows belong to the creating thread.
    _single_thread: PhantomData<*const ()>,
}

assert_not_impl!(CaptureEngine: Send);
assert_not_impl!(CaptureEngine: Sync);
assert_not_impl!(GpuMarker: Send);
assert_not_impl!(GpuMarker: Sync);

impl CaptureEngine {
    /// Creates the engine on the calling thread, which must run a message loop. The call
    /// creates the hidden system-event window and nothing else; the first ticks enumerate the
    /// displays and open their sessions.
    pub fn new(config: EngineConfig) -> Result<Self, WinError> {
        Ok(Self {
            overlays: Vec::new(),
            renderers: Vec::new(),
            system_window: SystemEventWindow::create()?,
            core: Core::new(D3dBackend::new(), config),
            next_overlay_id: 1,
            system_events_seen: 0,
            #[cfg(test)]
            fail_next_overlay_rebuild: None,
            _single_thread: PhantomData,
        })
    }

    pub fn displays(&self) -> Vec<DisplaySummary> {
        self.core.displays()
    }

    /// True when every attached display has an open session and a valid image.
    pub fn all_displays_ready(&self) -> bool {
        self.core.all_displays_ready()
    }

    pub fn set_policy(&mut self, policy: SessionPolicy) {
        self.core.set_policy(policy, Instant::now());
    }

    /// Number of system notifications the engine has taken from its hidden window.
    pub const fn system_events_seen(&self) -> u64 {
        self.system_events_seen
    }

    /// Refreshes the image of a display that the pointer approaches. Does nothing while a
    /// capture holds the image of that display.
    pub fn prewarm(&mut self, device_name: &str) -> Result<PrewarmOutcome, WinError> {
        self.core.prewarm(device_name, Instant::now())
    }

    /// Freezes the current image of a display. A valid trigger replaces the active capture; an
    /// invalid one returns an error and changes nothing.
    pub fn trigger(&mut self, device_name: &str) -> Result<TriggerOutcome, WinError> {
        self.trigger_with_deadline(device_name, self.core.config().trigger_deadline)
    }

    /// Like [`Self::trigger`], with the longest time the capture may stay pending.
    pub fn trigger_with_deadline(
        &mut self,
        device_name: &str,
        deadline: Duration,
    ) -> Result<TriggerOutcome, WinError> {
        let outcome = self.core.trigger(device_name, deadline, Instant::now());
        if outcome.is_ok() {
            // What the overlays hold belonged to the replaced capture.
            for slot in &mut self.overlays {
                slot.pending = None;
                slot.window.release_capture();
            }
        }
        outcome
    }

    /// Freeze all ready displays. Stage each overlay and confirm its draw under
    /// the cloak before reveal. Then advance selection copies between redraws.
    pub fn trigger_desktop(&mut self, first: &str) -> Result<CaptureId, WinError> {
        self.core.trigger_desktop(first, Instant::now())
    }

    pub fn select_display(&mut self, id: CaptureId, name: &str) -> Result<(), WinError> {
        self.core.select_display(id, name, Instant::now())
    }

    /// Queue the frozen frame under the cloak. Its draw must complete before reveal.
    /// A busy chain returns false. Retry after the next pump step.
    pub fn stage_overlay(
        &mut self,
        overlay: OverlayId,
        id: CaptureId,
        scene: &OverlayScene,
    ) -> Result<bool, WinError> {
        let si = self.overlay_index(overlay)?;
        self.core
            .select_display(id, &self.overlays[si].display, Instant::now())?;
        if !self.overlays[si].window.can_present_now() {
            return Ok(false);
        }
        self.draw_frame(si, id, scene, true)
    }

    pub fn reveal_overlay(&mut self, overlay: OverlayId) -> Result<(), WinError> {
        let si = self.overlay_index(overlay)?;
        self.overlays[si].window.enable_selection();
        self.overlays[si].window.reveal()
    }

    /// Queues the copy of the frozen frame to CPU memory. [`Self::present_overlay`] does this
    /// after the first frame of a capture, so the copy does not delay that frame; call it
    /// directly for a capture without an overlay.
    pub fn start_readback(&mut self, id: CaptureId) -> Result<(), WinError> {
        self.core.start_readback(id, Instant::now())
    }

    /// Ends a capture. With an id that is not the active capture the call returns the reason
    /// and has no effect.
    pub fn end_capture(&mut self, id: CaptureId) -> Result<(), WinError> {
        self.core.end_capture(id, Instant::now())?;
        for slot in &mut self.overlays {
            if slot.pending.is_some_and(|(capture, _)| capture == id) {
                slot.pending = None;
            }
            slot.window.release_capture();
        }
        Ok(())
    }

    pub fn capture_status(&self, id: CaptureId) -> Result<CaptureStatus, WinError> {
        self.core.capture_status(id)
    }

    /// The CPU copy of the frozen frame, once [`CaptureEvent::ReadbackReady`] was reported. It
    /// stays readable until `end_capture`, also after a device loss.
    pub fn pixels(&self, id: CaptureId) -> Result<&Bgra8Image, WinError> {
        self.core.pixels(id)
    }

    /// A copy of `rect` (in pixels of the frozen frame) from the CPU copy.
    pub fn crop(&self, id: CaptureId, rect: Rect) -> Result<Bgra8Image, WinError> {
        Ok(self.core.pixels(id)?.crop(rect)?)
    }

    /// One nonblocking copy step for a frozen desktop. The application offers
    /// the next step only after input and selection redraws have been serviced.
    pub fn advance_selection(
        &mut self,
        id: CaptureId,
        overlay: OverlayId,
    ) -> Result<bool, WinError> {
        self.advance_copy(id, overlay, None)
    }

    fn advance_copy(
        &mut self,
        id: CaptureId,
        overlay: OverlayId,
        region: Option<Rect>,
    ) -> Result<bool, WinError> {
        let si = self.overlay_index(overlay)?;
        let slot = &mut self.overlays[si];
        self.core
            .select_display(id, &slot.display, Instant::now())?;
        let gpu = self.core.frozen_gpu(id)?;
        let expected_tex = gpu
            .rotation
            .unrotated_dimensions(slot.window.size().0, slot.window.size().1);
        if !slot
            .window
            .matches_device(gpu.adapter_luid, gpu.device_generation)
            || D3d11Device::texture_size(gpu.texture) != expected_tex
        {
            return Err(WinError::OverlayNotReady(overlay.raw()));
        }
        slot.window.advance_copy(
            id,
            &gpu.device.d3d,
            gpu.texture,
            gpu.staging,
            gpu.rotation,
            region,
        )
    }

    /// Map the requested rectangle without waiting. Retry through the pump if still busy.
    pub fn selection_pixels(
        &mut self,
        id: CaptureId,
        overlay: OverlayId,
        rect: Rect,
    ) -> Result<Option<crate::RegionPixels<'_>>, WinError> {
        if !self.advance_copy(id, overlay, Some(rect))? {
            return Ok(None);
        }
        let si = self.overlay_index(overlay)?;
        let desktop_size = self.overlays[si].window.size();
        let gpu = self.core.frozen_gpu(id)?;
        let scanout_rect = gpu
            .rotation
            .to_scanout_rect(rect, desktop_size)
            .ok_or(WinError::InvalidTexture("selection outside display"))?;
        gpu.device
            .d3d
            .map_rotated_region(gpu.staging, scanout_rect, rect, gpu.rotation)
    }

    /// Leave a busy chain alone. The caller keeps the latest selection until the next token.
    pub fn redraw_selection(
        &mut self,
        id: CaptureId,
        overlay: OverlayId,
        scene: &OverlayScene,
    ) -> Result<bool, WinError> {
        let si = self.overlay_index(overlay)?;
        if !self.overlays[si].window.can_present_now() {
            return Ok(false);
        }
        self.core
            .select_display(id, &self.overlays[si].display, Instant::now())?;
        self.draw_frame(si, id, scene, false)?;
        Ok(true)
    }

    pub fn poll_event(&mut self) -> Option<CaptureEvent> {
        self.core.poll_event()
    }

    /// Reports a system event directly. Events that the hidden window receives arrive on their
    /// own.
    pub fn on_system_event(&mut self, event: SystemEvent) {
        if event == SystemEvent::CompositorChange {
            for slot in &mut self.overlays {
                slot.pending = None;
                slot.window.emergency_hide();
            }
        }
        self.system_events_seen += 1;
        self.core.system_event(event);
    }

    /// Closes the session of a display. The next ticks open a new one.
    pub fn invalidate_session(&mut self, device_name: &str) -> Result<(), WinError> {
        self.core.invalidate_session(device_name)
    }

    /// Wait for the completion event, or poll if only a query or a busy map remains.
    pub fn overlay_wait(&self, overlay: OverlayId) -> Result<Duration, WinError> {
        let window = &self.overlays[self.overlay_index(overlay)?].window;
        Ok(if window.completion_handles().iter().any(Option::is_some) {
            Duration::from_millis(20)
        } else {
            Duration::from_micros(250)
        })
    }

    /// Appends the handles the message loop has to wait on.
    pub fn wait_handles(&self, handles: &mut Vec<HANDLE>) {
        if let Some(raw) = self.core.readback_wait_handle() {
            handles.push(HANDLE(raw as *mut core::ffi::c_void));
        }
        // A swap chain that holds a frame is listed, so the loop wakes when it becomes free:
        // for a waiting frame, and for a caller that asks `overlay_can_present` between steps.
        // The wait consumes the signal, and the overlay keeps it as its latency token for the
        // next present. An overlay with the token is not listed.
        for slot in &self.overlays {
            handles.extend(slot.window.completion_handles().into_iter().flatten());
            if slot.window.awaits_latency_signal()
                && let Some(handle) = slot.window.frame_latency_handle()
            {
                handles.push(handle);
            }
        }
    }

    /// Handles a signaled handle from [`Self::wait_handles`].
    pub fn on_handle_signaled(&mut self, handle: HANDLE) {
        if self.core.readback_wait_handle() == Some(handle.0 as isize) {
            self.core.advance_readback(Instant::now());
            return;
        }
        let freed = self.overlays.iter().position(|slot| {
            slot.window.awaits_latency_signal()
                && slot.window.frame_latency_handle() == Some(handle)
        });
        if let Some(si) = freed {
            self.overlays[si].window.grant_latency_token();
            if let Some((capture, scene)) = self.overlays[si].pending.take()
                && let Err(error) = self.present(si, capture, &scene)
            {
                // The caller was told `Deferred` for this frame, so an event is the only way
                // left to report that it was not shown.
                self.core.push_event(CaptureEvent::OverlayPresentFailed {
                    capture_id: capture,
                    overlay: self.overlays[si].window.id(),
                    error,
                });
            }
        }
    }

    /// Runs the work that is due: recovery steps, seeding polls, readback steps. Returns the
    /// slow step that ran, if one did.
    pub fn tick(&mut self) -> Option<TickStep> {
        self.tick_inner(true)
    }

    /// Like [`Self::tick`], but runs no slow step. The message loop calls this while input waits
    /// for the caller, so a slow step does not run between the input and the trigger. The step
    /// stays due for the next [`Self::tick`].
    pub fn tick_without_slow_steps(&mut self) {
        self.tick_inner(false);
    }

    fn tick_inner(&mut self, slow_steps: bool) -> Option<TickStep> {
        while let Some(event) = self.system_window.pop_event() {
            self.on_system_event(event);
        }
        let now = Instant::now();
        let step = self.core.tick_with(now, slow_steps);
        // Building a swap chain is slow as well, so it takes the place of a slow step.
        if slow_steps
            && step.is_none()
            && !self.core.has_frozen_capture()
            && self.rebuild_stale_overlay(now)
        {
            return Some(TickStep::RebuildOverlay);
        }
        step
    }

    /// Earliest time at which [`Self::tick`] has work, or `None` when the engine is idle.
    pub fn next_deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        if self.system_window.has_events() {
            return Some(now);
        }
        let core = self.core.next_deadline(now);
        if self.core.has_frozen_capture() {
            return core;
        }
        let rebuild = self
            .overlays
            .iter()
            .filter(|slot| self.needs_rebuild(slot))
            .map(|slot| slot.rebuild_backoff.due_at(now))
            .min();
        match (core, rebuild) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Creates an overlay for a display. The display must have its device, so call this after
    /// the engine has warmed up. Creation compiles shaders once per device and builds a swap
    /// chain, which takes tens of milliseconds: create overlays at startup, not at the trigger.
    pub fn create_overlay(
        &mut self,
        device_name: &str,
        config: OverlayConfig,
    ) -> Result<OverlayId, WinError> {
        let display = self
            .core
            .displays()
            .into_iter()
            .find(|d| d.device_name.eq_ignore_ascii_case(device_name))
            .ok_or_else(|| WinError::OutputNotFound {
                device_name: device_name.to_string(),
            })?;
        let adapter = display.adapter_luid;
        let (device, generation) = self
            .core
            .adapter_device(adapter)
            .ok_or(WinError::NotCurrentlyAvailable)?;
        let id = OverlayId(self.next_overlay_id);
        let bounds = config.bounds_override.unwrap_or(display.bounds);
        let created = ensure_renderer(&mut self.renderers, adapter, generation, device)
            .and_then(|()| OverlayWindow::create(id, config, bounds, &device.d3d, generation));
        let window = match created {
            Ok(window) => window,
            Err(err) => {
                if err.is_device_loss() {
                    self.core.report_device_lost(adapter, Instant::now());
                } else {
                    self.core.request_health_check(adapter);
                }
                return Err(err);
            }
        };
        self.next_overlay_id += 1;
        self.overlays.push(OverlaySlot {
            window,
            display: display.device_name,
            adapter,
            pending: None,
            rebuild_backoff: Backoff::default(),
        });
        Ok(id)
    }

    pub fn destroy_overlay(&mut self, overlay: OverlayId) -> Result<(), WinError> {
        let si = self.overlay_index(overlay)?;
        self.overlays.remove(si);
        Ok(())
    }

    /// The window of an overlay, or `None` for an offscreen overlay.
    pub fn overlay_hwnd(&self, overlay: OverlayId) -> Result<Option<HWND>, WinError> {
        Ok(self.overlays[self.overlay_index(overlay)?].window.hwnd())
    }

    /// Draws `scene` over the frozen frame of `capture` and shows the overlay.
    ///
    /// The first frame of a capture goes out before the engine queues the full-frame copy for
    /// the readback, so that copy does not sit in front of the frame in the GPU queue.
    ///
    /// `Deferred` is returned only for a frame that the overlay can draw. If that frame fails
    /// later, [`CaptureEvent::OverlayPresentFailed`] reports it.
    pub fn present_overlay(
        &mut self,
        overlay: OverlayId,
        capture: CaptureId,
        scene: &OverlayScene,
    ) -> Result<PresentOutcome, WinError> {
        let si = self.overlay_index(overlay)?;
        self.check_drawable(si, capture)?;
        if !self.overlays[si].window.can_present_now() {
            self.overlays[si].pending = Some((capture, *scene));
            return Ok(PresentOutcome::Deferred);
        }
        self.present(si, capture, scene)?;
        Ok(PresentOutcome::Presented)
    }

    /// True when the overlay can take a frame without deferring it.
    pub fn overlay_can_present(&mut self, overlay: OverlayId) -> Result<bool, WinError> {
        let si = self.overlay_index(overlay)?;
        Ok(self.overlays[si].window.can_present_now())
    }

    pub fn hide_overlay(&mut self, overlay: OverlayId) -> Result<(), WinError> {
        let si = self.overlay_index(overlay)?;
        self.overlays[si].pending = None;
        self.overlays[si].window.conceal()
    }

    /// Next pointer input that an overlay window received.
    pub fn poll_overlay_input(&mut self) -> Option<OverlayInput> {
        self.overlays
            .iter()
            .filter_map(|slot| Some((slot.window.input_time()?, &slot.window)))
            .min_by_key(|(time, _)| *time)
            .and_then(|(_, window)| window.pop_input())
    }

    /// True once the GPU has finished the last draw of the overlay. The overlay must have been
    /// created with `measure_draw_completion`.
    pub fn overlay_draw_completed(&self, overlay: OverlayId) -> Result<bool, WinError> {
        let slot = &self.overlays[self.overlay_index(overlay)?];
        let (device, _) = self
            .core
            .adapter_device(slot.adapter)
            .ok_or(WinError::NotCurrentlyAvailable)?;
        slot.window.draw_completed(&device.d3d)
    }

    /// Performance-counter time at which the last present call of the overlay returned.
    pub fn overlay_last_present_qpc(&self, overlay: OverlayId) -> Result<Option<i64>, WinError> {
        Ok(self.overlays[self.overlay_index(overlay)?]
            .window
            .last_present_qpc())
    }

    pub fn overlay_present_count(&self, overlay: OverlayId) -> Result<u32, WinError> {
        Ok(self.overlays[self.overlay_index(overlay)?]
            .window
            .present_count())
    }

    pub fn overlay_display_timing(
        &self,
        overlay: OverlayId,
    ) -> Result<Option<OverlayDisplayTiming>, WinError> {
        Ok(self.overlays[self.overlay_index(overlay)?]
            .window
            .display_timing())
    }

    /// Marks the current end of the GPU command stream of a display's device and submits it.
    pub fn begin_gpu_marker(&mut self, device_name: &str) -> Result<GpuMarker, WinError> {
        let adapter = self.core.display_adapter(device_name)?;
        let (device, device_generation) = self
            .core
            .adapter_device(adapter)
            .ok_or(WinError::NotCurrentlyAvailable)?;
        let query = device.d3d.create_event_query()?;
        device.d3d.end_event_query(&query);
        device.d3d.flush();
        Ok(GpuMarker {
            query,
            adapter,
            device_generation,
        })
    }

    /// True once the GPU has finished everything submitted before the marker.
    pub fn gpu_marker_reached(&self, marker: &GpuMarker) -> Result<bool, WinError> {
        match self.core.adapter_device(marker.adapter) {
            Some((device, generation)) if generation == marker.device_generation => {
                device.d3d.is_event_query_signaled(&marker.query)
            }
            _ => Err(WinError::NotCurrentlyAvailable),
        }
    }

    fn overlay_index(&self, overlay: OverlayId) -> Result<usize, WinError> {
        self.overlays
            .iter()
            .position(|slot| slot.window.id() == overlay)
            .ok_or(WinError::UnknownOverlay(overlay.raw()))
    }

    /// Checks that the overlay can draw the capture: it has a GPU target, and the target, the
    /// renderer and the frozen texture belong to the same device instance.
    fn check_drawable(&self, si: usize, capture: CaptureId) -> Result<(), WinError> {
        let slot = &self.overlays[si];
        if !slot.window.has_gpu() {
            return Err(WinError::OverlayNotReady(slot.window.id().raw()));
        }
        let frozen = self.core.frozen_gpu(capture)?;
        let (adapter, generation) = (frozen.adapter_luid, frozen.device_generation);
        let has_renderer = self
            .renderers
            .iter()
            .any(|r| r.adapter == adapter && r.device_generation == generation);
        if has_renderer && slot.window.matches_device(adapter, generation) {
            Ok(())
        } else {
            Err(WinError::OverlayDeviceMismatch {
                overlay: slot.adapter,
                capture: adapter,
            })
        }
    }

    fn present(
        &mut self,
        si: usize,
        capture: CaptureId,
        scene: &OverlayScene,
    ) -> Result<(), WinError> {
        self.draw_frame(si, capture, scene, false)?;
        self.overlays[si].window.reveal()?;
        let _ = self.core.start_readback(capture, Instant::now());
        Ok(())
    }

    fn draw_frame(
        &mut self,
        si: usize,
        capture: CaptureId,
        scene: &OverlayScene,
        stage: bool,
    ) -> Result<bool, WinError> {
        let frozen = self.core.frozen_gpu(capture)?;
        let adapter = frozen.adapter_luid;
        let slot = &mut self.overlays[si];
        let renderer = self
            .renderers
            .iter()
            .find(|r| r.adapter == adapter && r.device_generation == frozen.device_generation);
        let (true, Some(renderer)) = (
            slot.window
                .matches_device(adapter, frozen.device_generation),
            renderer,
        ) else {
            return Err(WinError::OverlayDeviceMismatch {
                overlay: slot.adapter,
                capture: adapter,
            });
        };

        let drawn = slot.window.draw_and_present(
            &frozen.device.d3d,
            &renderer.renderer,
            stage,
            frozen.texture,
            frozen.rotation,
            scene,
        );
        let now = Instant::now();
        match drawn {
            Ok(false) => Ok(false),
            Ok(true) => {
                slot.pending = None;
                Ok(true)
            }
            Err(err) => {
                if err.is_device_loss() {
                    self.core.report_device_lost(adapter, now);
                } else {
                    self.core.request_health_check(adapter);
                }
                Err(err)
            }
        }
    }

    /// True when the GPU half of the overlay is missing or belongs to a device that was
    /// replaced, and the device it needs exists.
    fn needs_rebuild(&self, slot: &OverlaySlot) -> bool {
        self.core
            .display_adapter(&slot.display)
            .ok()
            .and_then(|adapter| self.core.adapter_device(adapter).map(|d| (adapter, d.1)))
            .is_some_and(|(adapter, generation)| !slot.window.matches_device(adapter, generation))
    }

    /// Rebuilds the GPU half of one overlay whose device was replaced. Returns whether an
    /// attempt ran.
    fn rebuild_stale_overlay(&mut self, now: Instant) -> bool {
        let Some(si) = self
            .overlays
            .iter()
            .position(|slot| self.needs_rebuild(slot) && slot.rebuild_backoff.due_at(now) <= now)
        else {
            return false;
        };
        let Ok(adapter) = self.core.display_adapter(&self.overlays[si].display) else {
            return false;
        };
        // What belongs to the replaced device goes before its replacement is created: a window
        // can hold one flip-model swap chain, and the old objects keep memory of a device that
        // no longer exists.
        let slot = &mut self.overlays[si];
        slot.adapter = adapter;
        slot.pending = None;
        slot.window.release_gpu();
        let core = &self.core;
        self.renderers.retain(|r| {
            core.adapter_device(r.adapter)
                .is_some_and(|(_, generation)| generation == r.device_generation)
        });

        let Some((device, generation)) = self.core.adapter_device(adapter) else {
            return false;
        };
        #[cfg(test)]
        let injected_err = self.fail_next_overlay_rebuild.take();
        #[cfg(not(test))]
        let injected_err: Option<WinError> = None;

        let rebuilt = match injected_err {
            Some(err) => Err(err),
            None => {
                ensure_renderer(&mut self.renderers, adapter, generation, device).and_then(|()| {
                    self.overlays[si]
                        .window
                        .rebuild_gpu(&device.d3d, generation)
                })
            }
        };
        match rebuilt {
            Ok(()) => self.overlays[si].rebuild_backoff.reset(),
            Err(err) => {
                // The overlay has no target now. `present_overlay` reports that, and the next
                // attempt runs after the backoff.
                self.overlays[si].rebuild_backoff.fail(now);
                if err.is_device_loss() {
                    self.core.report_device_lost(adapter, now);
                } else {
                    self.core.request_health_check(adapter);
                }
            }
        }
        true
    }
}

fn ensure_renderer(
    renderers: &mut Vec<RendererSlot>,
    adapter: AdapterLuid,
    device_generation: u64,
    device: &GpuDevice,
) -> Result<(), WinError> {
    if !renderers
        .iter()
        .any(|r| r.adapter == adapter && r.device_generation == device_generation)
    {
        renderers.push(RendererSlot {
            adapter,
            device_generation,
            renderer: OverlayRenderer::new(&device.d3d)?,
        });
    }
    Ok(())
}

#[cfg(test)]
impl CaptureEngine {
    /// Reads the frozen GPU texture of a capture with a blocking copy.
    fn read_frozen_texture(&self, id: CaptureId) -> Result<Bgra8Image, WinError> {
        let frozen = self.core.frozen_gpu(id)?;
        frozen.device.d3d.read_full_texture(frozen.texture)
    }

    fn read_offscreen_overlay(&self, overlay: OverlayId) -> Result<Bgra8Image, WinError> {
        let slot = &self.overlays[self.overlay_index(overlay)?];
        let (device, _) = self
            .core
            .adapter_device(slot.adapter)
            .ok_or(WinError::NotCurrentlyAvailable)?;
        slot.window.read_offscreen(&device.d3d)
    }

    fn all_displays_ready_mut(&mut self) -> bool {
        self.all_displays_ready()
    }

    fn system_window_hwnd(&self) -> HWND {
        self.system_window.hwnd()
    }

    /// Puts the overlay into the state that a failed rebuild leaves behind.
    fn drop_overlay_gpu(&mut self, overlay: OverlayId) {
        let si = self.overlay_index(overlay).expect("overlay");
        self.overlays[si].window.release_gpu();
    }

    /// Forces the next overlay GPU rebuild to fail with `err` so the failure path is exercised.
    fn fail_next_overlay_rebuild(&mut self, err: WinError) {
        self.fail_next_overlay_rebuild = Some(err);
    }

    fn has_pending_health_check(&self) -> bool {
        self.core.has_pending_health_check()
    }

    fn overlay_rebuild_due_at(&self, overlay: OverlayId, now: Instant) -> Instant {
        let si = self.overlay_index(overlay).expect("overlay");
        self.overlays[si].rebuild_backoff.due_at(now)
    }

    /// Parks a frame as `present_overlay` does for a busy swap chain, without its checks.
    fn park_overlay_frame(&mut self, overlay: OverlayId, capture: CaptureId, scene: OverlayScene) {
        let si = self.overlay_index(overlay).expect("overlay");
        self.overlays[si].pending = Some((capture, scene));
    }
}

#[cfg(test)]
mod tests;

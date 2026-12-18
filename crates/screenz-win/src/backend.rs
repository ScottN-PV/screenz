//! The Desktop Duplication and GPU operations that the capture state machine uses.
//!
//! The state machine in [`crate::core`] talks to the GPU only through this trait, so tests can drive it
//! with a scripted backend and prove ordering and recovery rules without hardware.

use core::ops::Range;

use screenz_core::{Bgra8Image, Rect};

use crate::WinError;
use crate::duplication::FrameInfo;
use crate::monitor::{AdapterLuid, DisplayRotation, MonitorInfo};

/// Geometry that Desktop Duplication reports when a session opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SessionDesc {
    pub bounds: Rect,
    pub surface_size: (u32, u32),
    pub rotation: DisplayRotation,
}

/// Result of one non-waiting frame acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Acquired {
    /// Nothing changed since the last acquisition.
    NoFrame,
    /// Only the pointer moved; the frame surface is not a usable image.
    PointerOnly,
    /// A desktop image was copied into the destination texture.
    Image(FrameInfo),
    /// The frame does not have the size of the destination texture. Nothing was copied.
    SizeMismatch { frame_size: (u32, u32) },
}

/// Identifies the point in the GPU command stream where a queued readback copy completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReadbackSignal {
    /// Fence value to wait for, or `None` when the device has no fence and uses an event query.
    pub fence_value: Option<u64>,
}

/// Raw Win32 handle value that the message loop can wait on.
pub(crate) type RawWaitHandle = isize;

pub(crate) trait Backend {
    type Device;
    type Session;
    type Texture;
    type Staging;
    type Mapping;

    fn enumerate_displays(&mut self) -> Result<Vec<MonitorInfo>, WinError>;

    fn create_device(&mut self, adapter: AdapterLuid) -> Result<Self::Device, WinError>;

    fn device_health(&mut self, device: &Self::Device) -> Result<(), WinError>;

    fn open_session(
        &mut self,
        device: &Self::Device,
        device_name: &str,
    ) -> Result<(Self::Session, SessionDesc), WinError>;

    fn create_texture(
        &mut self,
        device: &Self::Device,
        size: (u32, u32),
    ) -> Result<Self::Texture, WinError>;

    fn create_staging(
        &mut self,
        device: &Self::Device,
        size: (u32, u32),
    ) -> Result<Self::Staging, WinError>;

    fn alloc_cpu_image(&mut self, size: (u32, u32)) -> Result<Bgra8Image, WinError>;

    /// Acquires at most one frame without waiting. A desktop image goes into `dst` and the
    /// frame is released before the call returns.
    fn acquire(
        &mut self,
        device: &Self::Device,
        session: &mut Self::Session,
        dst: &Self::Texture,
    ) -> Result<Acquired, WinError>;

    /// Submits queued GPU commands without waiting for them.
    fn flush(&mut self, device: &Self::Device);

    /// Queues the full copy of `src` into `staging`, arms the completion signal and flushes.
    fn queue_readback(
        &mut self,
        device: &Self::Device,
        src: &Self::Texture,
        staging: &Self::Staging,
    ) -> Result<ReadbackSignal, WinError>;

    fn readback_complete(
        &mut self,
        device: &Self::Device,
        signal: &ReadbackSignal,
    ) -> Result<bool, WinError>;

    /// Handle that becomes signaled when `signal` completes, when the device has one.
    fn readback_wait_handle(
        &self,
        device: &Self::Device,
        signal: &ReadbackSignal,
    ) -> Option<RawWaitHandle>;

    /// Maps `staging` for reading without waiting. `Ok(None)` means the GPU still writes to it.
    fn map_staging(
        &mut self,
        device: &Self::Device,
        staging: &Self::Staging,
    ) -> Result<Option<Self::Mapping>, WinError>;

    /// Copies `rows` of the mapped surface into the same rows of `dst`.
    ///
    /// # Safety
    ///
    /// `mapping` must come from `map_staging` on a staging surface that is still mapped and
    /// has the dimensions of `dst`.
    unsafe fn copy_mapped_rows(
        &mut self,
        mapping: &Self::Mapping,
        rows: Range<u32>,
        dst: &mut Bgra8Image,
    ) -> Result<(), WinError>;

    fn unmap_staging(&mut self, device: &Self::Device, staging: &Self::Staging);
}

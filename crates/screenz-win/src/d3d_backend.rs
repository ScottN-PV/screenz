//! The capture backend on real hardware: D3D11 and DXGI Desktop Duplication.

use core::marker::PhantomData;
use core::ops::Range;

use screenz_core::Bgra8Image;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use crate::WinError;
use crate::backend::{Acquired, Backend, RawWaitHandle, ReadbackSignal, SessionDesc};
use crate::d3d11::{D3d11Device, GpuEventQuery, GpuFence, MappedStaging};
use crate::duplication::DesktopDuplication;
use crate::monitor::{AdapterLuid, MonitorInfo, enumerate_monitors};
use crate::static_assert::assert_not_impl;

/// One D3D11 device with the objects that report when a queued readback copy has completed.
pub(crate) struct GpuDevice {
    pub d3d: D3d11Device,
    /// Wakes the message loop through an event handle. Missing before Windows 10 1703.
    fence: Option<GpuFence>,
    /// Polled when the device has no fence.
    completion_query: Option<GpuEventQuery>,
}

pub(crate) struct D3dBackend {
    _single_thread: PhantomData<*const ()>,
}

assert_not_impl!(D3dBackend: Send);
assert_not_impl!(D3dBackend: Sync);
assert_not_impl!(GpuDevice: Send);
assert_not_impl!(GpuDevice: Sync);

impl D3dBackend {
    pub(crate) fn new() -> Self {
        Self {
            _single_thread: PhantomData,
        }
    }
}

impl Backend for D3dBackend {
    type Device = GpuDevice;
    type Session = DesktopDuplication;
    type Texture = ID3D11Texture2D;
    type Staging = ID3D11Texture2D;
    type Mapping = MappedStaging;

    fn enumerate_displays(&mut self) -> Result<Vec<MonitorInfo>, WinError> {
        enumerate_monitors()
    }

    fn create_device(&mut self, adapter: AdapterLuid) -> Result<GpuDevice, WinError> {
        let d3d = D3d11Device::for_adapter_luid(adapter)?;
        let fence = d3d.try_create_fence();
        let completion_query = match fence {
            Some(_) => None,
            None => Some(d3d.create_event_query()?),
        };
        Ok(GpuDevice {
            d3d,
            fence,
            completion_query,
        })
    }

    fn device_health(&mut self, device: &GpuDevice) -> Result<(), WinError> {
        device.d3d.check_device_health()
    }

    fn open_session(
        &mut self,
        device: &GpuDevice,
        device_name: &str,
    ) -> Result<(DesktopDuplication, SessionDesc), WinError> {
        let session = DesktopDuplication::for_device_name(&device.d3d, device_name)?;
        let desc = SessionDesc {
            bounds: session.bounds(),
            surface_size: session.surface_size(),
            rotation: session.rotation(),
        };
        Ok((session, desc))
    }

    fn create_texture(
        &mut self,
        device: &GpuDevice,
        size: (u32, u32),
    ) -> Result<ID3D11Texture2D, WinError> {
        device.d3d.create_gpu_texture(size.0, size.1)
    }

    fn create_staging(
        &mut self,
        device: &GpuDevice,
        size: (u32, u32),
    ) -> Result<ID3D11Texture2D, WinError> {
        device.d3d.create_staging_texture(size.0, size.1)
    }

    fn alloc_cpu_image(&mut self, size: (u32, u32)) -> Result<Bgra8Image, WinError> {
        Ok(Bgra8Image::new_zeroed(size.0, size.1)?)
    }

    fn acquire(
        &mut self,
        device: &GpuDevice,
        session: &mut DesktopDuplication,
        dst: &ID3D11Texture2D,
    ) -> Result<Acquired, WinError> {
        let frame = match session.acquire_next_frame(0) {
            Ok(frame) => frame,
            Err(WinError::Timeout) => return Ok(Acquired::NoFrame),
            Err(err) => return Err(err),
        };
        let info = frame.info();
        if !info.has_desktop_image() {
            return Ok(Acquired::PointerOnly);
        }
        let frame_size = D3d11Device::texture_size(frame.texture());
        if frame_size != D3d11Device::texture_size(dst) {
            return Ok(Acquired::SizeMismatch { frame_size });
        }
        device.d3d.copy_texture(dst, frame.texture())?;
        Ok(Acquired::Image(info))
    }

    fn flush(&mut self, device: &GpuDevice) {
        device.d3d.flush();
    }

    fn queue_readback(
        &mut self,
        device: &GpuDevice,
        src: &ID3D11Texture2D,
        staging: &ID3D11Texture2D,
    ) -> Result<ReadbackSignal, WinError> {
        device.d3d.copy_texture(staging, src)?;
        let fence_value = match &device.fence {
            Some(fence) => Some(fence.signal_and_arm()?),
            None => {
                if let Some(query) = &device.completion_query {
                    device.d3d.end_event_query(query);
                }
                None
            }
        };
        device.d3d.flush();
        Ok(ReadbackSignal { fence_value })
    }

    fn readback_complete(
        &mut self,
        device: &GpuDevice,
        signal: &ReadbackSignal,
    ) -> Result<bool, WinError> {
        match (signal.fence_value, &device.fence, &device.completion_query) {
            (Some(value), Some(fence), _) => Ok(fence.completed_value() >= value),
            (None, _, Some(query)) => device.d3d.is_event_query_signaled(query),
            // Without a completion object the non-waiting map is the only test there is.
            _ => Ok(true),
        }
    }

    fn readback_wait_handle(
        &self,
        device: &GpuDevice,
        signal: &ReadbackSignal,
    ) -> Option<RawWaitHandle> {
        signal.fence_value?;
        device
            .fence
            .as_ref()
            .map(|fence| fence.event_handle().0 as RawWaitHandle)
    }

    fn map_staging(
        &mut self,
        device: &GpuDevice,
        staging: &ID3D11Texture2D,
    ) -> Result<Option<MappedStaging>, WinError> {
        device.d3d.try_map_staging(staging)
    }

    unsafe fn copy_mapped_rows(
        &mut self,
        mapping: &MappedStaging,
        rows: Range<u32>,
        dst: &mut Bgra8Image,
    ) -> Result<(), WinError> {
        // SAFETY: The caller guarantees that the staging texture of `mapping` is still mapped.
        unsafe { mapping.copy_rows(rows, dst) }
    }

    fn unmap_staging(&mut self, device: &GpuDevice, staging: &ID3D11Texture2D) {
        device.d3d.unmap_staging(staging);
    }
}

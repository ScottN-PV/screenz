use core::cell::Cell;
use core::marker::PhantomData;
use core::ops::Range;
use std::time::Duration;

use screenz_core::{Bgra8Image, ImageError, Rect};
use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, HANDLE, HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FENCE_FLAG_NONE, D3D11_MAP_FLAG_DO_NOT_WAIT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11Device5, ID3D11DeviceContext,
    ID3D11DeviceContext4, ID3D11Fence, ID3D11Multithread, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR, DXGI_ERROR_WAS_STILL_DRAWING, IDXGIAdapter1, IDXGIDevice,
};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CancelWaitableTimer, CreateEventW,
    CreateWaitableTimerExW, ResetEvent, SetWaitableTimer, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};
use windows::core::{Interface, PCWSTR};

use crate::WinError;
use crate::monitor::{AdapterLuid, DisplayRotation, resolve_adapter_by_luid};
use crate::static_assert::assert_not_impl;

/// Excludes a top-level window from screen captures (`WDA_EXCLUDEFROMCAPTURE`, Windows 10 2004+).
/// Returns `Ok(false)` on older Windows 10 builds that reject `WDA_EXCLUDEFROMCAPTURE` with
/// `ERROR_INVALID_PARAMETER`, rather than failing window creation.
pub fn exclude_window_from_capture(hwnd: HWND) -> Result<bool, WinError> {
    // SAFETY: `hwnd` is a valid top-level window owned by the calling process.
    match unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } {
        Ok(()) => Ok(true),
        Err(err) if err.code() == ERROR_INVALID_PARAMETER.to_hresult() => Ok(false),
        Err(err) => Err(WinError::windows("SetWindowDisplayAffinity", err)),
    }
}

/// Enables the dark title bar on Windows 11, Windows 10 2004+ (attribute 20), and falls back to
/// attribute 19 on Windows 10 1809–1909. Errors on older builds are ignored.
pub fn enable_dark_title_bar(hwnd: HWND) {
    let dark = 1i32;
    // SAFETY: `dark` is a 4-byte `BOOL` matching `DWMWA_USE_IMMERSIVE_DARK_MODE`.
    unsafe {
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of::<i32>() as u32,
        )
        .is_err()
        {
            const BEFORE_20H1: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(19);
            let _ = DwmSetWindowAttribute(
                hwnd,
                BEFORE_20H1,
                (&raw const dark).cast(),
                size_of::<i32>() as u32,
            );
        }
    }
}

/// A D3D11 device and its immediate context on one DXGI adapter.
///
/// The immediate context is not thread-safe, so the type stays inside the crate and is neither
/// `Send`, `Sync` nor `Clone`: only the thread that created it can reach it.
pub(crate) struct D3d11Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    adapter_luid: AdapterLuid,
    _not_send_sync: PhantomData<*const ()>,
}

impl D3d11Device {
    /// Creates a single-threaded hardware D3D11 device bound to the adapter identified by `luid`.
    pub(crate) fn for_adapter_luid(luid: AdapterLuid) -> Result<Self, WinError> {
        let adapter = resolve_adapter_by_luid(luid)?;
        Self::from_dxgi_adapter(&adapter, false)
    }

    /// Creates a hardware D3D11 device with `ID3D11Multithread` protection enabled for components
    /// such as `Windows.Graphics.Capture` whose frame pool callbacks run on WinRT worker threads.
    pub(crate) fn for_adapter_luid_multithreaded(luid: AdapterLuid) -> Result<Self, WinError> {
        let adapter = resolve_adapter_by_luid(luid)?;
        Self::from_dxgi_adapter(&adapter, true)
    }

    fn from_dxgi_adapter(
        adapter: &IDXGIAdapter1,
        multithread_protected: bool,
    ) -> Result<Self, WinError> {
        // SAFETY: `GetDesc1` writes into a stack-allocated descriptor.
        let adapter_desc = unsafe { adapter.GetDesc1() }
            .map_err(|e| WinError::windows("IDXGIAdapter1::GetDesc1", e))?;
        let adapter_luid = AdapterLuid::from_win32(adapter_desc.AdapterLuid);

        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        let mut chosen_level = D3D_FEATURE_LEVEL::default();

        // BGRA support is required for DXGI desktop surfaces and WinRT Graphics Capture interop.
        // SAFETY: Output pointers are valid stack locals; `adapter` is a valid `IDXGIAdapter1`.
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut chosen_level),
                Some(&mut context),
            )
        }
        .map_err(|e| WinError::windows("D3D11CreateDevice", e))?;

        let device = device.ok_or(WinError::Unsupported(
            "D3D11CreateDevice returned no device",
        ))?;
        let context = context.ok_or(WinError::Unsupported(
            "D3D11CreateDevice returned no context",
        ))?;

        if multithread_protected {
            let mt = context
                .cast::<ID3D11Multithread>()
                .map_err(|e| WinError::windows("cast<ID3D11Multithread>", e))?;
            // SAFETY: Enabling multithread protection on a valid `ID3D11Multithread` is safe.
            let _ = unsafe { mt.SetMultithreadProtected(true) };
        }

        Ok(Self {
            device,
            context,
            adapter_luid,
            _not_send_sync: PhantomData,
        })
    }

    pub(crate) fn raw_device(&self) -> &ID3D11Device {
        &self.device
    }

    pub(crate) fn raw_context(&self) -> &ID3D11DeviceContext {
        &self.context
    }

    pub(crate) fn dxgi_device(&self) -> Result<IDXGIDevice, WinError> {
        self.device
            .cast::<IDXGIDevice>()
            .map_err(|e| WinError::windows("ID3D11Device::cast<IDXGIDevice>", e))
    }

    pub(crate) const fn adapter_luid(&self) -> AdapterLuid {
        self.adapter_luid
    }

    /// Checks whether the GPU device has been removed or reset.
    pub(crate) fn check_device_health(&self) -> Result<(), WinError> {
        // SAFETY: `GetDeviceRemovedReason` takes no pointers and returns S_OK when healthy.
        unsafe { self.device.GetDeviceRemovedReason() }.map_err(WinError::DeviceRemoved)
    }

    /// Allocates a private GPU-resident BGRA8 texture suitable for freezing a captured frame.
    pub(crate) fn create_gpu_texture(
        &self,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D, WinError> {
        self.create_texture_with_format(width, height, DXGI_FORMAT_B8G8R8A8_UNORM, false)
    }

    /// Allocates a CPU-readable staging texture for GPU-to-CPU readback.
    pub(crate) fn create_staging_texture(
        &self,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D, WinError> {
        self.create_texture_with_format(width, height, DXGI_FORMAT_B8G8R8A8_UNORM, true)
    }

    /// Allocates a BGRA8 texture that can be drawn into and sampled.
    pub(crate) fn create_render_target_texture(
        &self,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D, WinError> {
        if width == 0 || height == 0 {
            return Err(WinError::InvalidTexture(
                "texture dimensions must be non-zero",
            ));
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        // SAFETY: `desc` is fully initialized and `tex` is a valid out-pointer.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| classify_d3d_error("CreateTexture2D(render target)", e))?;
        tex.ok_or(WinError::Unsupported("CreateTexture2D returned no texture"))
    }

    fn create_texture_with_format(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        staging: bool,
    ) -> Result<ID3D11Texture2D, WinError> {
        if width == 0 || height == 0 {
            return Err(WinError::InvalidTexture(
                "texture dimensions must be non-zero",
            ));
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            BindFlags: if staging {
                0
            } else {
                D3D11_BIND_SHADER_RESOURCE.0 as u32
            },
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            MiscFlags: 0,
        };
        let mut tex = None;
        // SAFETY: `desc` is fully initialized and `tex` is a valid out-pointer.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }.map_err(|e| {
            classify_d3d_error(
                if staging {
                    "CreateTexture2D(staging)"
                } else {
                    "CreateTexture2D(GPU)"
                },
                e,
            )
        })?;
        tex.ok_or(WinError::Unsupported("CreateTexture2D returned no texture"))
    }

    /// Creates a `D3D11_QUERY_EVENT` query to observe GPU command completion when `ID3D11Fence` is unavailable.
    pub(crate) fn create_event_query(&self) -> Result<GpuEventQuery, WinError> {
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query = None;
        // SAFETY: `desc` is fully initialized and `query` is a valid out-pointer.
        unsafe { self.device.CreateQuery(&desc, Some(&mut query)) }
            .map_err(|e| classify_d3d_error("CreateQuery(D3D11_QUERY_EVENT)", e))?;
        let query = query.ok_or(WinError::Unsupported("CreateQuery returned no query"))?;
        Ok(GpuEventQuery {
            query,
            _not_send_sync: PhantomData,
        })
    }

    /// Marks the point in the GPU command stream measured by `query`.
    pub(crate) fn end_event_query(&self, query: &GpuEventQuery) {
        // SAFETY: `query.query` is a valid `D3D11_QUERY_EVENT` created on this device.
        unsafe { self.context.End(&query.query) };
    }

    /// Returns `Ok(true)` once all GPU commands prior to `end_event_query` have completed.
    pub(crate) fn is_event_query_signaled(&self, query: &GpuEventQuery) -> Result<bool, WinError> {
        let mut signaled = 0u32;
        // SAFETY: `signaled` is a 4-byte aligned `BOOL`-compatible output buffer for `D3D11_QUERY_EVENT`.
        unsafe {
            self.context.GetData(
                &query.query,
                Some((&mut signaled as *mut u32).cast()),
                core::mem::size_of::<u32>() as u32,
                0,
            )
        }
        .map_err(|e| classify_d3d_error("ID3D11DeviceContext::GetData(D3D11_QUERY_EVENT)", e))?;
        Ok(signaled != 0)
    }

    /// Creates a D3D11.4 GPU completion fence paired with an OS event handle so readback wakes
    /// immediately when the GPU finishes instead of polling on the system timer tick.
    pub(crate) fn try_create_fence(&self) -> Option<GpuFence> {
        let dev5 = self.device.cast::<ID3D11Device5>().ok()?;
        let ctx4 = self.context.cast::<ID3D11DeviceContext4>().ok()?;
        let mut fence: Option<ID3D11Fence> = None;
        // SAFETY: Valid `ID3D11Device5` and out-pointer for `ID3D11Fence`.
        unsafe { dev5.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence) }.ok()?;
        let fence = fence?;
        // SAFETY: Auto-reset, initially unsignaled anonymous Win32 event.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.ok()?;
        Some(GpuFence {
            fence,
            context4: ctx4,
            event,
            next_value: Cell::new(0),
            _not_send_sync: PhantomData,
        })
    }

    /// Returns the full `D3D11_TEXTURE2D_DESC` of a 2D texture.
    pub(crate) fn texture_desc(texture: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` is a valid mutable pointer to `D3D11_TEXTURE2D_DESC`.
        unsafe { texture.GetDesc(&mut desc) };
        desc
    }

    /// Returns `(width, height)` of a 2D texture.
    pub(crate) fn texture_size(texture: &ID3D11Texture2D) -> (u32, u32) {
        let desc = Self::texture_desc(texture);
        (desc.Width, desc.Height)
    }

    /// Validates that `dst` and `src` have matching dimensions, format, and subresource layout,
    /// then copies `src` into `dst` on the immediate context.
    pub(crate) fn copy_texture(
        &self,
        dst: &ID3D11Texture2D,
        src: &ID3D11Texture2D,
    ) -> Result<(), WinError> {
        let dst_desc = Self::texture_desc(dst);
        let src_desc = Self::texture_desc(src);
        validate_copy_resource_descs(&dst_desc, &src_desc)?;
        // SAFETY: Both textures have validated matching dimensions/format and are kept alive by references.
        unsafe { self.context.CopyResource(dst, src) };
        Ok(())
    }

    /// Submits queued GPU commands without blocking for completion.
    pub(crate) fn flush(&self) {
        // SAFETY: `Flush` has no pointer preconditions on a valid context.
        unsafe { self.context.Flush() };
    }

    /// Maps `staging` for reading without waiting for the GPU. `Ok(None)` means a copy into it is
    /// still in flight. The caller must call `unmap_staging` for every returned mapping.
    pub(crate) fn try_map_staging(
        &self,
        staging: &ID3D11Texture2D,
    ) -> Result<Option<MappedStaging>, WinError> {
        let desc = Self::texture_desc(staging);
        validate_staging_desc(&desc, desc.Width, desc.Height)?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` was validated to be `D3D11_USAGE_STAGING` with `D3D11_CPU_ACCESS_READ`.
        match unsafe {
            self.context.Map(
                staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
        } {
            Ok(()) => Ok(Some(MappedStaging {
                data: mapped.pData as *const u8,
                row_pitch: mapped.RowPitch as usize,
                width: desc.Width,
                height: desc.Height,
            })),
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => Ok(None),
            Err(e) => Err(classify_d3d_error(
                "ID3D11DeviceContext::Map(DO_NOT_WAIT)",
                e,
            )),
        }
    }

    pub(crate) fn unmap_staging(&self, staging: &ID3D11Texture2D) {
        // SAFETY: `Unmap` on a resource of this device has no pointer preconditions; on a
        // resource that is not mapped it is ignored.
        unsafe { self.context.Unmap(staging, 0) };
    }

    /// Copies only the requested rows, preserving their coordinates in the staging texture.
    pub(crate) fn queue_region(
        &self,
        src: &ID3D11Texture2D,
        staging: &ID3D11Texture2D,
        region: Rect,
    ) -> Result<(), WinError> {
        let desc = Self::texture_desc(src);
        validate_src_and_region(&desc, region, region.width, region.height)?;
        validate_staging_desc(&Self::texture_desc(staging), desc.Width, desc.Height)?;
        let area = D3D11_BOX {
            left: region.x as u32,
            top: region.y as u32,
            front: 0,
            right: region.right() as u32,
            bottom: region.bottom() as u32,
            back: 1,
        };
        // The source and destination both contain the validated rectangle.
        unsafe {
            self.context.CopySubresourceRegion(
                staging,
                0,
                area.left,
                area.top,
                0,
                src,
                0,
                Some(&area),
            )
        };
        Ok(())
    }

    pub(crate) fn map_region<'a>(
        &'a self,
        staging: &'a ID3D11Texture2D,
        rect: Rect,
    ) -> Result<Option<RegionPixels<'a>>, WinError> {
        let Some(mapping) = self.try_map_staging(staging)? else {
            return Ok(None);
        };
        if rect.x < 0
            || rect.y < 0
            || rect.is_empty()
            || rect.x as u64 + rect.width as u64 > mapping.width as u64
            || rect.y as u64 + rect.height as u64 > mapping.height as u64
            || mapping.row_pitch < (rect.right() as usize) * 4
        {
            self.unmap_staging(staging);
            return Err(WinError::InvalidTexture("invalid mapped region or pitch"));
        }
        Ok(Some(RegionPixels {
            storage: RegionStorage::Mapped {
                device: self,
                staging,
                mapping,
                rect,
            },
        }))
    }

    /// Maps `scanout_rect` from `staging` and rotates it into an upright desktop `RegionPixels`
    /// of size `(desktop_rect.width, desktop_rect.height)`. For unrotated displays, delegates
    /// to zero-copy [`Self::map_region`].
    pub(crate) fn map_rotated_region<'a>(
        &'a self,
        staging: &'a ID3D11Texture2D,
        scanout_rect: Rect,
        desktop_rect: Rect,
        rotation: DisplayRotation,
    ) -> Result<Option<RegionPixels<'a>>, WinError> {
        if !rotation.is_rotated() {
            return self.map_region(staging, desktop_rect);
        }
        let Some(mapped) = self.map_region(staging, scanout_rect)? else {
            return Ok(None);
        };
        let mut upright = Bgra8Image::new_zeroed(desktop_rect.width, desktop_rect.height)?;
        rotation.rotate_region_into(
            |sy| mapped.row(sy),
            scanout_rect.width,
            scanout_rect.height,
            &mut upright,
            true,
        );
        drop(mapped);
        Ok(Some(RegionPixels {
            storage: RegionStorage::Owned(upright),
        }))
    }

    /// Copies `region` (in texture-local coordinates) from `src` into a pre-allocated CPU-readable
    /// `staging` texture (`staging.Width >= region.width`, `staging.Height >= region.height`),
    /// maps it, and writes tightly packed BGRA8 rows into `dst`.
    pub(crate) fn read_region_into(
        &self,
        src: &ID3D11Texture2D,
        region: Rect,
        staging: &ID3D11Texture2D,
        dst: &mut Bgra8Image,
    ) -> Result<(), WinError> {
        let src_desc = Self::texture_desc(src);
        let staging_desc = Self::texture_desc(staging);
        validate_read_region_inputs(&src_desc, &staging_desc, region, dst.width(), dst.height())?;

        let src_box = D3D11_BOX {
            left: region.x as u32,
            top: region.y as u32,
            front: 0,
            right: (region.x as u32) + region.width,
            bottom: (region.y as u32) + region.height,
            back: 1,
        };

        // SAFETY: `src_box` and `staging` dimensions, usage, and format were validated above.
        unsafe {
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, src, 0, Some(&src_box));
        }

        let mapped = MappedStagingGuard::map(&self.context, staging)?;
        copy_mapped_rows(&mapped, region.width, region.height, dst)?;
        Ok(())
    }

    /// Convenience helper that reads the entire GPU texture into a new `Bgra8Image`.
    pub(crate) fn read_full_texture(&self, src: &ID3D11Texture2D) -> Result<Bgra8Image, WinError> {
        let src_desc = Self::texture_desc(src);
        if src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(WinError::InvalidTexture(
                "source texture format must be DXGI_FORMAT_B8G8R8A8_UNORM",
            ));
        }
        let width = src_desc.Width;
        let height = src_desc.Height;
        let mut img = Bgra8Image::new_zeroed(width, height)?;
        let staging = self.create_staging_texture(width, height)?;
        self.read_region_into(src, Rect::new(0, 0, width, height), &staging, &mut img)?;
        Ok(img)
    }
}

/// Safe wrapper around a `D3D11_QUERY_EVENT` object (`!Send`, `!Sync`).
pub(crate) struct GpuEventQuery {
    query: ID3D11Query,
    _not_send_sync: PhantomData<*const ()>,
}

/// D3D11.4 GPU fence paired with an OS auto-reset event handle (`!Send`, `!Sync`).
pub(crate) struct GpuFence {
    fence: ID3D11Fence,
    context4: ID3D11DeviceContext4,
    event: HANDLE,
    next_value: Cell<u64>,
    _not_send_sync: PhantomData<*const ()>,
}

impl GpuFence {
    /// Queues a GPU fence signal after prior commands and arms the event handle to wake when the
    /// GPU reaches that fence value. Caller must flush the immediate context afterward.
    pub(crate) fn signal_and_arm(&self) -> Result<u64, WinError> {
        // SAFETY: Clear any stale signal from a prior completion before arming the next value.
        let _ = unsafe { ResetEvent(self.event) };
        let value = self.next_value.get().saturating_add(1);
        self.next_value.set(value);
        // SAFETY: `self.fence` and `self.context4` belong to the same D3D11 device on this thread.
        unsafe { self.context4.Signal(&self.fence, value) }
            .map_err(|e| classify_d3d_error("ID3D11DeviceContext4::Signal", e))?;
        // SAFETY: `self.event` is a valid event handle kept alive until `GpuFence::drop`.
        unsafe { self.fence.SetEventOnCompletion(value, self.event) }
            .map_err(|e| classify_d3d_error("ID3D11Fence::SetEventOnCompletion", e))?;
        Ok(value)
    }

    pub(crate) const fn event_handle(&self) -> HANDLE {
        self.event
    }

    pub(crate) fn completed_value(&self) -> u64 {
        // SAFETY: `GetCompletedValue` has no pointer preconditions.
        unsafe { self.fence.GetCompletedValue() }
    }
}

impl Drop for GpuFence {
    fn drop(&mut self) {
        if !self.event.is_invalid() {
            // SAFETY: Handle created by `CreateEventW` in `try_create_fence`.
            let _ = unsafe { CloseHandle(self.event) };
        }
    }
}

/// High-resolution Win32 waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) that provides
/// sub-millisecond wakes without raising the system-wide multimedia timer resolution.
pub(crate) struct HighResWaitableTimer {
    handle: HANDLE,
    #[cfg(test)]
    high_resolution: bool,
    _not_send_sync: PhantomData<*const ()>,
}

impl HighResWaitableTimer {
    pub(crate) fn new() -> Result<Self, WinError> {
        // SAFETY: Anonymous timer with high-resolution flag supported on Windows 10 1803+.
        let high_res = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        };
        if let Ok(handle) = high_res {
            return Ok(Self {
                handle,
                #[cfg(test)]
                high_resolution: true,
                _not_send_sync: PhantomData,
            });
        }
        // SAFETY: Fallback to standard waitable timer on older OS builds.
        let handle = unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0) }
            .map_err(|e| WinError::windows("CreateWaitableTimerExW", e))?;
        Ok(Self {
            handle,
            #[cfg(test)]
            high_resolution: false,
            _not_send_sync: PhantomData,
        })
    }

    pub(crate) const fn handle(&self) -> HANDLE {
        self.handle
    }

    #[cfg(test)]
    pub(crate) const fn is_high_resolution(&self) -> bool {
        self.high_resolution
    }

    /// Arms a one-shot relative wait for `delay` (clamped to at least 100 ns).
    pub(crate) fn arm(&self, delay: Duration) -> Result<(), WinError> {
        // Negative values express relative time in 100-nanosecond intervals.
        let ticks_100ns = (delay.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks_100ns;
        // SAFETY: `self.handle` is a valid waitable timer and `due_time` is a valid stack pointer.
        unsafe { SetWaitableTimer(self.handle, &due_time, 0, None, None, false) }
            .map_err(|e| WinError::windows("SetWaitableTimer", e))
    }

    pub(crate) fn cancel(&self) {
        // SAFETY: `self.handle` is a valid waitable timer handle.
        let _ = unsafe { CancelWaitableTimer(self.handle) };
    }
}

impl Drop for HighResWaitableTimer {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: Handle created by `CreateWaitableTimerExW`.
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

/// A staging texture mapped for reading. The pointer is valid until the texture is unmapped.
pub(crate) struct MappedStaging {
    data: *const u8,
    row_pitch: usize,
    width: u32,
    height: u32,
}

impl MappedStaging {
    /// Copies `rows` of the mapped surface into the same rows of `dst`.
    ///
    /// # Safety
    ///
    /// The staging texture that produced this mapping must still be mapped.
    pub(crate) unsafe fn copy_rows(
        &self,
        rows: Range<u32>,
        dst: &mut Bgra8Image,
    ) -> Result<(), WinError> {
        if (dst.width(), dst.height()) != (self.width, self.height) || rows.end > self.height {
            return Err(WinError::InvalidTexture(
                "mapped staging texture and destination image differ in size",
            ));
        }
        let row_bytes = (self.width as usize) * (Bgra8Image::BYTES_PER_PIXEL as usize);
        if self.row_pitch < row_bytes {
            return Err(WinError::InvalidTexture(
                "staging texture RowPitch smaller than requested row bytes",
            ));
        }
        let dst_stride = dst.stride() as usize;
        let dst_pixels = dst.pixels_mut();
        for y in rows {
            let y = y as usize;
            // SAFETY: The caller keeps the texture mapped, so `data` covers `height * row_pitch`
            // readable bytes, and `y < height` was checked above.
            let src_row = unsafe {
                core::slice::from_raw_parts(self.data.add(y * self.row_pitch), row_bytes)
            };
            dst_pixels[y * dst_stride..y * dst_stride + row_bytes].copy_from_slice(src_row);
        }
        Ok(())
    }
}

assert_not_impl!(D3d11Device: Send);
assert_not_impl!(D3d11Device: Sync);
assert_not_impl!(D3d11Device: Clone);
assert_not_impl!(GpuFence: Send);
assert_not_impl!(GpuFence: Sync);
assert_not_impl!(GpuEventQuery: Send);
assert_not_impl!(GpuEventQuery: Sync);
assert_not_impl!(MappedStaging: Send);

fn validate_copy_resource_descs(
    dst_desc: &D3D11_TEXTURE2D_DESC,
    src_desc: &D3D11_TEXTURE2D_DESC,
) -> Result<(), WinError> {
    if dst_desc.Usage == D3D11_USAGE_IMMUTABLE {
        return Err(WinError::InvalidTexture(
            "CopyResource destination cannot be D3D11_USAGE_IMMUTABLE",
        ));
    }
    if dst_desc.Width != src_desc.Width || dst_desc.Height != src_desc.Height {
        return Err(WinError::InvalidTexture(
            "CopyResource texture dimensions do not match",
        ));
    }
    if dst_desc.Format != src_desc.Format {
        return Err(WinError::InvalidTexture(
            "CopyResource texture formats do not match",
        ));
    }
    if dst_desc.MipLevels != src_desc.MipLevels || dst_desc.ArraySize != src_desc.ArraySize {
        return Err(WinError::InvalidTexture(
            "CopyResource mip levels or array size do not match",
        ));
    }
    if dst_desc.SampleDesc.Count != src_desc.SampleDesc.Count
        || dst_desc.SampleDesc.Quality != src_desc.SampleDesc.Quality
    {
        return Err(WinError::InvalidTexture(
            "CopyResource sample descriptions do not match",
        ));
    }
    Ok(())
}

fn validate_src_and_region(
    src_desc: &D3D11_TEXTURE2D_DESC,
    region: Rect,
    dst_width: u32,
    dst_height: u32,
) -> Result<(), WinError> {
    if src_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(WinError::InvalidTexture(
            "source texture format must be DXGI_FORMAT_B8G8R8A8_UNORM",
        ));
    }
    if region.x < 0
        || region.y < 0
        || region.is_empty()
        || (region.x as u64) + (region.width as u64) > (src_desc.Width as u64)
        || (region.y as u64) + (region.height as u64) > (src_desc.Height as u64)
    {
        return Err(WinError::Image(ImageError::RectOutOfBounds {
            rect: region,
            width: src_desc.Width,
            height: src_desc.Height,
        }));
    }
    if dst_width != region.width || dst_height != region.height {
        return Err(WinError::Image(ImageError::DimensionMismatch {
            left: (dst_width, dst_height),
            right: (region.width, region.height),
        }));
    }
    Ok(())
}

fn validate_staging_desc(
    staging_desc: &D3D11_TEXTURE2D_DESC,
    required_width: u32,
    required_height: u32,
) -> Result<(), WinError> {
    if staging_desc.Usage != D3D11_USAGE_STAGING {
        return Err(WinError::InvalidTexture(
            "staging texture must have D3D11_USAGE_STAGING",
        ));
    }
    if (staging_desc.CPUAccessFlags & D3D11_CPU_ACCESS_READ.0 as u32) == 0 {
        return Err(WinError::InvalidTexture(
            "staging texture must have D3D11_CPU_ACCESS_READ",
        ));
    }
    if staging_desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(WinError::InvalidTexture(
            "staging texture format must be DXGI_FORMAT_B8G8R8A8_UNORM",
        ));
    }
    if staging_desc.Width < required_width || staging_desc.Height < required_height {
        return Err(WinError::InvalidTexture(
            "staging texture is smaller than the requested region",
        ));
    }
    Ok(())
}

fn validate_read_region_inputs(
    src_desc: &D3D11_TEXTURE2D_DESC,
    staging_desc: &D3D11_TEXTURE2D_DESC,
    region: Rect,
    dst_width: u32,
    dst_height: u32,
) -> Result<(), WinError> {
    validate_src_and_region(src_desc, region, dst_width, dst_height)?;
    validate_staging_desc(staging_desc, region.width, region.height)?;
    Ok(())
}

fn copy_mapped_rows(
    mapped: &MappedStagingGuard<'_>,
    width: u32,
    height: u32,
    dst: &mut Bgra8Image,
) -> Result<(), WinError> {
    let row_bytes = (width as usize) * (Bgra8Image::BYTES_PER_PIXEL as usize);
    let src_pitch = mapped.row_pitch();
    if src_pitch < row_bytes {
        return Err(WinError::InvalidTexture(
            "staging texture RowPitch smaller than requested row bytes",
        ));
    }
    let dst_stride = dst.stride() as usize;
    let dst_pixels = dst.pixels_mut();

    // SAFETY: `mapped.data()` points to at least `height * src_pitch` readable bytes
    // for the lifetime of `mapped`, and `dst_pixels` is disjoint owned memory.
    unsafe {
        let src_base = mapped.data();
        for y in 0..(height as usize) {
            let src_row = core::slice::from_raw_parts(src_base.add(y * src_pitch), row_bytes);
            let dst_start = y * dst_stride;
            dst_pixels[dst_start..dst_start + row_bytes].copy_from_slice(src_row);
        }
    }
    Ok(())
}

/// True for the codes after which a device cannot be used again and must be replaced.
pub(crate) fn is_device_loss_code(code: windows::core::HRESULT) -> bool {
    code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_RESET
        || code == DXGI_ERROR_DEVICE_HUNG
        || code == DXGI_ERROR_DRIVER_INTERNAL_ERROR
}

pub(crate) fn classify_d3d_error(context: &'static str, err: windows::core::Error) -> WinError {
    if is_device_loss_code(err.code()) {
        WinError::DeviceRemoved(err)
    } else {
        WinError::windows(context, err)
    }
}

enum RegionStorage<'a> {
    Mapped {
        device: &'a D3d11Device,
        staging: &'a ID3D11Texture2D,
        mapping: MappedStaging,
        rect: Rect,
    },
    Owned(Bgra8Image),
}

/// A view of the selected pixels. Its exclusive engine borrow prevents reuse while mapped.
pub struct RegionPixels<'a> {
    storage: RegionStorage<'a>,
}

impl RegionPixels<'_> {
    pub fn size(&self) -> (u32, u32) {
        match &self.storage {
            RegionStorage::Mapped { rect, .. } => (rect.width, rect.height),
            RegionStorage::Owned(img) => (img.width(), img.height()),
        }
    }
    pub fn row(&self, y: u32) -> &[u8] {
        match &self.storage {
            RegionStorage::Mapped { mapping, rect, .. } => {
                assert!(y < rect.height);
                let offset =
                    (y as usize + rect.y as usize) * mapping.row_pitch + rect.x as usize * 4;
                // map_region checked the bounds and pitch. Only initialized pixels of the selection are exposed.
                unsafe {
                    std::slice::from_raw_parts(mapping.data.add(offset), rect.width as usize * 4)
                }
            }
            RegionStorage::Owned(img) => {
                assert!(y < img.height());
                let stride = img.stride() as usize;
                let w = img.width() as usize * 4;
                &img.pixels()[y as usize * stride..y as usize * stride + w]
            }
        }
    }
    pub fn to_image(&self) -> Result<Bgra8Image, WinError> {
        match &self.storage {
            RegionStorage::Mapped { .. } => {
                let (w, h) = self.size();
                let mut pixels = Vec::with_capacity(w as usize * h as usize * 4);
                for y in 0..h {
                    pixels.extend_from_slice(self.row(y));
                }
                Ok(Bgra8Image::from_vec(w, h, w * 4, pixels)?)
            }
            RegionStorage::Owned(img) => Ok(img.clone()),
        }
    }
}
impl Drop for RegionPixels<'_> {
    fn drop(&mut self) {
        if let RegionStorage::Mapped {
            device, staging, ..
        } = &self.storage
        {
            device.unmap_staging(staging);
        }
    }
}

struct MappedStagingGuard<'a> {
    context: &'a ID3D11DeviceContext,
    staging: &'a ID3D11Texture2D,
    mapped: D3D11_MAPPED_SUBRESOURCE,
}

impl<'a> MappedStagingGuard<'a> {
    fn map(
        context: &'a ID3D11DeviceContext,
        staging: &'a ID3D11Texture2D,
    ) -> Result<Self, WinError> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` was validated to be `D3D11_USAGE_STAGING` with `D3D11_CPU_ACCESS_READ`.
        unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(|e| classify_d3d_error("ID3D11DeviceContext::Map", e))?;
        Ok(Self {
            context,
            staging,
            mapped,
        })
    }

    fn data(&self) -> *const u8 {
        self.mapped.pData as *const u8
    }

    fn row_pitch(&self) -> usize {
        self.mapped.RowPitch as usize
    }
}

impl Drop for MappedStagingGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: Matches the successful `Map` call in `MappedStagingGuard::map` or `try_map_staging_timed_into`.
        unsafe { self.context.Unmap(self.staging, 0) };
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use screenz_core::{Bgra8Image, ImageError, Rect};
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::System::Threading::WaitForSingleObject;

    use super::{
        D3d11Device, HighResWaitableTimer, validate_copy_resource_descs,
        validate_read_region_inputs,
    };
    use crate::{WinError, enumerate_monitors};

    fn sample_desc(
        width: u32,
        height: u32,
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        staging: bool,
    ) -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            BindFlags: 0,
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            MiscFlags: 0,
        }
    }

    #[test]
    fn copy_resource_validation_rejects_mismatched_size_and_format() {
        let a = sample_desc(1920, 1080, DXGI_FORMAT_B8G8R8A8_UNORM, false);
        let b = sample_desc(1080, 1920, DXGI_FORMAT_B8G8R8A8_UNORM, false);
        let c = sample_desc(1920, 1080, DXGI_FORMAT_R8G8B8A8_UNORM, false);
        assert!(validate_copy_resource_descs(&a, &a).is_ok());
        assert!(matches!(
            validate_copy_resource_descs(&a, &b),
            Err(WinError::InvalidTexture(_))
        ));
        assert!(matches!(
            validate_copy_resource_descs(&a, &c),
            Err(WinError::InvalidTexture(_))
        ));
    }

    #[test]
    fn read_region_validation_checks_bounds_usage_format_and_size() {
        let src = sample_desc(128, 64, DXGI_FORMAT_B8G8R8A8_UNORM, false);
        let good_staging = sample_desc(64, 32, DXGI_FORMAT_B8G8R8A8_UNORM, true);
        let full_staging = sample_desc(128, 64, DXGI_FORMAT_B8G8R8A8_UNORM, true);
        let small_staging = sample_desc(32, 32, DXGI_FORMAT_B8G8R8A8_UNORM, true);
        let non_staging = sample_desc(64, 32, DXGI_FORMAT_B8G8R8A8_UNORM, false);
        let wrong_fmt_staging = sample_desc(64, 32, DXGI_FORMAT_R8G8B8A8_UNORM, true);
        let mut no_cpu_read = good_staging;
        no_cpu_read.CPUAccessFlags = 0;

        let valid = Rect::new(10, 10, 64, 32);
        assert!(validate_read_region_inputs(&src, &good_staging, valid, 64, 32).is_ok());
        assert!(validate_read_region_inputs(&src, &full_staging, valid, 64, 32).is_ok());

        for bad in [
            Rect::new(-1, 0, 10, 10),
            Rect::new(0, -1, 10, 10),
            Rect::new(0, 0, 0, 10),
            Rect::new(0, 0, 10, 0),
            Rect::new(100, 0, 64, 32),
            Rect::new(0, 40, 64, 32),
        ] {
            let res = validate_read_region_inputs(&src, &full_staging, bad, bad.width, bad.height);
            assert!(
                matches!(
                    res,
                    Err(WinError::Image(ImageError::RectOutOfBounds { .. }))
                ),
                "expected RectOutOfBounds for {bad:?}, got {res:?}"
            );
        }

        assert!(matches!(
            validate_read_region_inputs(&src, &small_staging, valid, 64, 32),
            Err(WinError::InvalidTexture(_))
        ));
        assert!(matches!(
            validate_read_region_inputs(&src, &non_staging, valid, 64, 32),
            Err(WinError::InvalidTexture(_))
        ));
        assert!(matches!(
            validate_read_region_inputs(&src, &wrong_fmt_staging, valid, 64, 32),
            Err(WinError::InvalidTexture(_))
        ));
        assert!(matches!(
            validate_read_region_inputs(&src, &no_cpu_read, valid, 64, 32),
            Err(WinError::InvalidTexture(_))
        ));
    }

    #[test]
    fn live_d3d11_read_region_fence_and_high_res_timer() {
        let monitors = enumerate_monitors().expect("enumerate monitors");
        let dev = D3d11Device::for_adapter_luid(monitors[0].adapter_luid).expect("D3D11 device");
        let gpu_tex = dev.create_gpu_texture(64, 64).expect("gpu tex");
        let small_staging = dev.create_staging_texture(16, 16).expect("small staging");
        let full_staging = dev.create_staging_texture(64, 64).expect("full staging");
        let wrong_fmt = dev
            .create_texture_with_format(64, 64, DXGI_FORMAT_R8G8B8A8_UNORM, true)
            .expect("wrong format staging");

        let mut dst32 = Bgra8Image::new_zeroed(32, 32).unwrap();
        assert!(matches!(
            dev.read_region_into(
                &gpu_tex,
                Rect::new(40, 0, 32, 32),
                &full_staging,
                &mut dst32
            ),
            Err(WinError::Image(ImageError::RectOutOfBounds { .. }))
        ));
        assert!(matches!(
            dev.read_region_into(
                &gpu_tex,
                Rect::new(-4, 0, 32, 32),
                &full_staging,
                &mut dst32
            ),
            Err(WinError::Image(ImageError::RectOutOfBounds { .. }))
        ));
        assert!(matches!(
            dev.read_region_into(
                &gpu_tex,
                Rect::new(0, 0, 32, 32),
                &small_staging,
                &mut dst32
            ),
            Err(WinError::InvalidTexture(_))
        ));
        assert!(matches!(
            dev.read_region_into(&gpu_tex, Rect::new(0, 0, 32, 32), &gpu_tex, &mut dst32),
            Err(WinError::InvalidTexture(_))
        ));
        assert!(matches!(
            dev.read_region_into(&gpu_tex, Rect::new(0, 0, 32, 32), &wrong_fmt, &mut dst32),
            Err(WinError::InvalidTexture(_))
        ));
        let other_gpu = dev.create_gpu_texture(32, 32).expect("other gpu");
        assert!(matches!(
            dev.copy_texture(&other_gpu, &gpu_tex),
            Err(WinError::InvalidTexture(_))
        ));
        dev.read_region_into(&gpu_tex, Rect::new(8, 8, 32, 32), &full_staging, &mut dst32)
            .expect("valid read_region_into from full staging");

        // Verify GPU fence signals promptly on Windows 11.
        if let Some(fence) = dev.try_create_fence() {
            dev.copy_texture(&full_staging, &gpu_tex).unwrap();
            let val = fence.signal_and_arm().expect("signal fence");
            dev.flush();
            // SAFETY: Valid fence event handle with bounded 1 s wait.
            let wait = unsafe { WaitForSingleObject(fence.event_handle(), 1000) };
            assert_eq!(wait, WAIT_OBJECT_0);
            assert!(fence.completed_value() >= val);
        }

        // Verify high-resolution waitable timer wakes far faster than the 15.6 ms system tick.
        let timer = HighResWaitableTimer::new().expect("high-res timer");
        assert!(timer.is_high_resolution());
        let t0 = Instant::now();
        timer.arm(Duration::from_millis(2)).expect("arm timer");
        // SAFETY: Valid timer handle with bounded 1 s wait.
        let wait = unsafe { WaitForSingleObject(timer.handle(), 1000) };
        assert_eq!(wait, WAIT_OBJECT_0);
        assert!(t0.elapsed() < Duration::from_millis(12));
    }
}

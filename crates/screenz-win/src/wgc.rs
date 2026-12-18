use core::marker::PhantomData;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use screenz_core::{Bgra8Image, Rect};
use windows::Foundation::Metadata::ApiInformation;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{HSTRING, IInspectable, Interface};

use crate::d3d11::D3d11Device;
use crate::static_assert::assert_not_impl;
use crate::{AdapterLuid, WinError};

/// Outcome of attempting to disable the yellow WGC capture border.
#[derive(Debug, Clone)]
pub struct WgcBorderStatus {
    pub api_present: bool,
    pub set_false_succeeded: bool,
    pub is_border_required_after: Option<bool>,
    pub detail: String,
}

/// A captured WGC frame keeping the underlying WinRT frame alive while its D3D11 texture is read.
pub struct WgcFrame {
    frame: Direct3D11CaptureFrame,
    texture: ID3D11Texture2D,
}

impl WgcFrame {
    pub fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }
}

impl Drop for WgcFrame {
    fn drop(&mut self) {
        // Return the slot to the frame pool immediately rather than waiting for COM teardown.
        let _ = self.frame.Close();
    }
}

struct PoolState {
    latest: Option<WgcFrame>,
    last_error: Option<WinError>,
    arrived_count: u64,
}

struct FrameSignal {
    state: Mutex<PoolState>,
    cvar: Condvar,
}

/// Windows.Graphics.Capture monitor fallback session using `CreateForMonitor` and a free-threaded pool.
///
/// The capture engine does not use this type. It owns its own multithread-protected D3D11 device,
/// because the frame pool calls back on other threads and the device of the engine is
/// single-threaded. Keep it closed while a Desktop Duplication session is in use: an open WGC
/// session makes the compositor draw the cursor into Desktop Duplication frames.
pub struct WgcCapture {
    // Dropped after `frame_pool` and `session` (field drop order in Rust is top-to-bottom).
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    event_token: i64,
    signal: Arc<FrameSignal>,
    border_status: WgcBorderStatus,
    device: D3d11Device,
    _not_send_sync: PhantomData<*const ()>,
}

assert_not_impl!(WgcCapture: Send);
assert_not_impl!(WgcCapture: Sync);

impl WgcCapture {
    /// Starts a monitor capture fallback session on its own multithread-protected D3D11 device
    /// without opening any user picker or consent prompt.
    ///
    /// Callers must ensure Desktop Duplication sessions are closed before opening this fallback so
    /// WGC does not cause DWM to bake the cursor into Desktop Duplication frames.
    pub fn start_for_monitor(
        adapter_luid: AdapterLuid,
        hmonitor: HMONITOR,
        disable_border: bool,
        cursor_capture: Option<bool>,
    ) -> Result<Self, WinError> {
        ensure_winrt_initialized()?;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| WinError::windows("factory<IGraphicsCaptureItemInterop>", e))?;
        // SAFETY: `hmonitor` is a valid monitor handle enumerated from DXGI.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(hmonitor) }
            .map_err(|e| WinError::windows("IGraphicsCaptureItemInterop::CreateForMonitor", e))?;
        Self::start_for_item(adapter_luid, item, disable_border, cursor_capture)
    }

    /// Starts a window capture session via `CreateForWindow` on its own multithread-protected
    /// D3D11 device without moving, activating, or sending input to the target window.
    pub fn start_for_window(
        adapter_luid: AdapterLuid,
        hwnd: HWND,
        disable_border: bool,
        cursor_capture: Option<bool>,
    ) -> Result<Self, WinError> {
        ensure_winrt_initialized()?;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| WinError::windows("factory<IGraphicsCaptureItemInterop>", e))?;
        // SAFETY: `hwnd` is a top-level window handle validated by the caller.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
            .map_err(|e| WinError::windows("IGraphicsCaptureItemInterop::CreateForWindow", e))?;
        Self::start_for_item(adapter_luid, item, disable_border, cursor_capture)
    }

    fn start_for_item(
        adapter_luid: AdapterLuid,
        item: GraphicsCaptureItem,
        disable_border: bool,
        cursor_capture: Option<bool>,
    ) -> Result<Self, WinError> {
        let device = D3d11Device::for_adapter_luid_multithreaded(adapter_luid)?;

        let dxgi_device = device.dxgi_device()?;
        // SAFETY: `dxgi_device` is a valid multithread-protected `IDXGIDevice`.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }
            .map_err(|e| WinError::windows("CreateDirect3D11DeviceFromDXGIDevice", e))?;
        let winrt_device: IDirect3DDevice = inspectable
            .cast()
            .map_err(|e| WinError::windows("cast<IDirect3DDevice>", e))?;

        let size = item
            .Size()
            .map_err(|e| WinError::windows("GraphicsCaptureItem::Size", e))?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(WinError::InvalidTexture("capture target has empty size"));
        }

        let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| WinError::windows("Direct3D11CaptureFramePool::CreateFreeThreaded", e))?;

        let signal = Arc::new(FrameSignal {
            state: Mutex::new(PoolState {
                latest: None,
                last_error: None,
                arrived_count: 0,
            }),
            cvar: Condvar::new(),
        });
        let signal_cb = Arc::clone(&signal);
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |sender, _| {
                if let Some(pool) = sender.as_ref() {
                    drain_pool_into_signal(pool, &signal_cb);
                }
                Ok(())
            });
        let event_token = frame_pool
            .FrameArrived(&handler)
            .map_err(|e| WinError::windows("Direct3D11CaptureFramePool::FrameArrived", e))?;

        let session = frame_pool.CreateCaptureSession(&item).map_err(|e| {
            WinError::windows("Direct3D11CaptureFramePool::CreateCaptureSession", e)
        })?;

        let border_status = configure_border(&session, disable_border);

        if let Some(enabled) = cursor_capture {
            let prop_present = ApiInformation::IsPropertyPresent(
                &HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureSession"),
                &HSTRING::from("IsCursorCaptureEnabled"),
            )
            .unwrap_or(false);
            if prop_present {
                let _ = session.SetIsCursorCaptureEnabled(enabled);
            }
        }

        session
            .StartCapture()
            .map_err(|e| WinError::windows("GraphicsCaptureSession::StartCapture", e))?;

        Ok(Self {
            frame_pool,
            session,
            event_token,
            signal,
            border_status,
            device,
            _not_send_sync: PhantomData,
        })
    }

    pub fn border_status(&self) -> &WgcBorderStatus {
        &self.border_status
    }

    /// Reads back `GraphicsCaptureSession::IsCursorCaptureEnabled` if supported by this OS.
    pub fn is_cursor_capture_enabled(&self) -> Option<bool> {
        self.session.IsCursorCaptureEnabled().ok()
    }

    /// Reads a full `WgcFrame` into CPU memory using this session's dedicated multithread-protected device.
    pub fn read_frame(&self, frame: &WgcFrame) -> Result<Bgra8Image, WinError> {
        self.device.read_full_texture(frame.texture())
    }

    /// Reads a sub-region of `frame` into `dst` using this session's dedicated device.
    pub fn read_frame_region_into(
        &self,
        frame: &WgcFrame,
        region: Rect,
        dst: &mut Bgra8Image,
    ) -> Result<(), WinError> {
        let staging = self
            .device
            .create_staging_texture(region.width, region.height)?;
        self.device
            .read_region_into(frame.texture(), region, &staging, dst)
    }

    /// Copies a `WgcFrame` texture into a GPU texture on this session's device and flushes.
    pub fn copy_frame_to_new_gpu_texture(
        &self,
        frame: &WgcFrame,
    ) -> Result<ID3D11Texture2D, WinError> {
        let (w, h) = D3d11Device::texture_size(frame.texture());
        let gpu_tex = self.device.create_gpu_texture(w, h)?;
        self.device.copy_texture(&gpu_tex, frame.texture())?;
        self.device.flush();
        Ok(gpu_tex)
    }

    /// Takes the newest arrived frame without blocking, returning any recorded pool error.
    pub fn try_get_next_frame(&self) -> Result<Option<WgcFrame>, WinError> {
        drain_pool_into_signal(&self.frame_pool, &self.signal);
        let mut guard = self
            .signal
            .state
            .lock()
            .map_err(|_| WinError::Unsupported("WGC signal mutex poisoned"))?;
        if let Some(err) = guard.last_error.take() {
            return Err(err);
        }
        Ok(guard.latest.take())
    }

    /// Waits up to `timeout` for a frame to arrive, returning the newest frame or any WinRT error.
    pub fn wait_next_frame(&self, timeout: Duration) -> Result<WgcFrame, WinError> {
        if let Some(frame) = self.try_get_next_frame()? {
            return Ok(frame);
        }

        let deadline = Instant::now() + timeout;
        let mut guard = self
            .signal
            .state
            .lock()
            .map_err(|_| WinError::Unsupported("WGC signal mutex poisoned"))?;

        loop {
            if let Some(err) = guard.last_error.take() {
                return Err(err);
            }
            if let Some(frame) = guard.latest.take() {
                return Ok(frame);
            }

            let now = Instant::now();
            if now >= deadline {
                return Err(WinError::Timeout);
            }
            let remaining = deadline - now;
            let (new_guard, wait_res) = self
                .signal
                .cvar
                .wait_timeout(guard, remaining)
                .map_err(|_| WinError::Unsupported("WGC condvar wait poisoned"))?;
            guard = new_guard;

            if wait_res.timed_out() {
                if let Some(err) = guard.last_error.take() {
                    return Err(err);
                }
                if let Some(frame) = guard.latest.take() {
                    return Ok(frame);
                }
                return Err(WinError::Timeout);
            }
        }
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self.frame_pool.RemoveFrameArrived(self.event_token);
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
        if let Ok(mut guard) = self.signal.state.lock() {
            guard.latest = None;
        }
    }
}

/// Drains all buffered frames from `pool`, retaining only the newest frame and surfacing any real error.
fn drain_pool_into_signal(pool: &Direct3D11CaptureFramePool, signal: &FrameSignal) {
    let mut newest: Option<WgcFrame> = None;
    let mut captured_err: Option<WinError> = None;
    let mut drained = 0u64;

    loop {
        match try_pull_one_frame(pool) {
            Ok(Some(frame)) => {
                // Dropping the previous `WgcFrame` closes it so the pool slot frees immediately.
                newest = Some(frame);
                drained += 1;
            }
            Ok(None) => break,
            Err(err) => {
                captured_err = Some(err);
                break;
            }
        }
    }

    if (drained > 0 || captured_err.is_some())
        && let Ok(mut guard) = signal.state.lock()
    {
        if let Some(frame) = newest {
            guard.latest = Some(frame);
            guard.arrived_count = guard.arrived_count.saturating_add(drained);
        }
        if let Some(err) = captured_err {
            guard.last_error = Some(err);
        }
        signal.cvar.notify_all();
    }
}

fn try_pull_one_frame(pool: &Direct3D11CaptureFramePool) -> Result<Option<WgcFrame>, WinError> {
    let frame = match classify_try_get_next_frame(pool.TryGetNextFrame())? {
        Some(f) => f,
        None => return Ok(None),
    };
    match extract_texture(&frame) {
        Ok(texture) => Ok(Some(WgcFrame { frame, texture })),
        Err(err) => {
            let _ = frame.Close();
            Err(err)
        }
    }
}

/// Distinguishes an empty WGC frame pool (`S_OK` null return mapped to `Error::empty()`) from real
/// COM/WinRT failures so callers never mistake pool or device errors for "no frame".
pub(crate) fn classify_try_get_next_frame<T>(
    result: windows::core::Result<T>,
) -> Result<Option<T>, WinError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.code().is_ok() => Ok(None),
        Err(err) => {
            let code = err.code();
            if code == DXGI_ERROR_DEVICE_REMOVED || code == DXGI_ERROR_DEVICE_RESET {
                Err(WinError::DeviceRemoved(err))
            } else {
                Err(WinError::windows(
                    "Direct3D11CaptureFramePool::TryGetNextFrame",
                    err,
                ))
            }
        }
    }
}

fn ensure_winrt_initialized() -> Result<(), WinError> {
    // SAFETY: `RoInitialize(RO_INIT_MULTITHREADED)` is safe to invoke on a worker or main thread.
    match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == RPC_E_CHANGED_MODE => Ok(()),
        Err(e) => Err(WinError::windows("RoInitialize(RO_INIT_MULTITHREADED)", e)),
    }
}

fn configure_border(session: &GraphicsCaptureSession, disable_border: bool) -> WgcBorderStatus {
    let api_present = ApiInformation::IsPropertyPresent(
        &HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureSession"),
        &HSTRING::from("IsBorderRequired"),
    )
    .unwrap_or(false);

    if !api_present {
        return WgcBorderStatus {
            api_present: false,
            set_false_succeeded: false,
            is_border_required_after: None,
            detail: "IsBorderRequired property is not present on this OS".to_string(),
        };
    }

    if !disable_border {
        let current = session.IsBorderRequired().ok();
        return WgcBorderStatus {
            api_present: true,
            set_false_succeeded: false,
            is_border_required_after: current,
            detail: "border disable not requested".to_string(),
        };
    }

    match session.SetIsBorderRequired(false) {
        Ok(()) => {
            let after = session.IsBorderRequired().ok();
            WgcBorderStatus {
                api_present: true,
                set_false_succeeded: true,
                is_border_required_after: after,
                detail: format!("SetIsBorderRequired(false) succeeded; readback={after:?}"),
            }
        }
        Err(err) => {
            let after = session.IsBorderRequired().ok();
            WgcBorderStatus {
                api_present: true,
                set_false_succeeded: false,
                is_border_required_after: after,
                detail: format!("SetIsBorderRequired(false) failed: {err}; readback={after:?}"),
            }
        }
    }
}

fn extract_texture(frame: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D, WinError> {
    let surface = frame
        .Surface()
        .map_err(|e| WinError::windows("Direct3D11CaptureFrame::Surface", e))?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| {
        WinError::windows("IDirect3DSurface::cast<IDirect3DDxgiInterfaceAccess>", e)
    })?;
    // SAFETY: `IDirect3DDxgiInterfaceAccess::GetInterface` returns the backing `ID3D11Texture2D`.
    unsafe { access.GetInterface::<ID3D11Texture2D>() }
        .map_err(|e| WinError::windows("IDirect3DDxgiInterfaceAccess::GetInterface", e))
}

#[cfg(test)]
mod tests {
    use windows::Win32::Foundation::{E_FAIL, RO_E_CLOSED};
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;

    use super::classify_try_get_next_frame;
    use crate::WinError;

    #[test]
    fn empty_pool_returns_none_and_real_errors_propagate() {
        let empty: windows::core::Result<u32> = Err(windows::core::Error::empty());
        assert!(matches!(classify_try_get_next_frame(empty), Ok(None)));

        let closed: windows::core::Result<u32> = Err(windows::core::Error::from(RO_E_CLOSED));
        assert!(matches!(
            classify_try_get_next_frame(closed),
            Err(WinError::Windows { .. })
        ));

        let fail: windows::core::Result<u32> = Err(windows::core::Error::from(E_FAIL));
        assert!(matches!(
            classify_try_get_next_frame(fail),
            Err(WinError::Windows { .. })
        ));

        let removed: windows::core::Result<u32> =
            Err(windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED));
        assert!(matches!(
            classify_try_get_next_frame(removed),
            Err(WinError::DeviceRemoved(_))
        ));
    }
}

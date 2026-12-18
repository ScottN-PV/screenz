use core::marker::PhantomData;

use screenz_core::Rect;
use windows::Win32::Foundation::{E_NOINTERFACE, E_NOTIMPL};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_MODE_CHANGE_IN_PROGRESS, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
    DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_DESC, DXGI_OUTDUPL_FRAME_INFO, IDXGIOutput1, IDXGIOutput5, IDXGIOutputDuplication,
};
use windows::core::Interface;

use crate::WinError;
use crate::d3d11::{D3d11Device, is_device_loss_code};
use crate::monitor::{DisplayRotation, resolve_output_by_device_name};
use crate::static_assert::assert_not_impl;

/// Which DXGI interface created the Desktop Duplication session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateMethod {
    Output5DuplicateOutput1,
    Output1DuplicateOutput,
}

impl DuplicateMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Output5DuplicateOutput1 => "IDXGIOutput5::DuplicateOutput1",
            Self::Output1DuplicateOutput => "IDXGIOutput1::DuplicateOutput",
        }
    }
}

/// Summary of `DXGI_OUTDUPL_FRAME_INFO` for an acquired desktop frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameInfo {
    pub last_present_time: i64,
    pub last_mouse_update_time: i64,
    pub accumulated_frames: u32,
    pub total_metadata_bytes: u32,
    pub rects_coalesced: bool,
    pub protected_content_masked_out: bool,
    pub pointer_visible: bool,
    pub pointer_position: (i32, i32),
}

impl FrameInfo {
    /// True only when DXGI reports an updated desktop image (`LastPresentTime != 0`).
    /// Pointer-only updates have `LastPresentTime == 0` and their surface must not be used.
    pub const fn has_desktop_image(self) -> bool {
        self.last_present_time != 0
    }
}

/// RAII guard for an acquired DXGI Desktop Duplication frame. Calls `ReleaseFrame` on drop.
///
/// Holds an exclusive mutable borrow of `DesktopDuplication` so a second `acquire_next_frame`
/// without releasing the current frame is rejected at compile time.
pub(crate) struct AcquiredFrame<'a> {
    duplication: &'a mut IDXGIOutputDuplication,
    texture: ID3D11Texture2D,
    info: FrameInfo,
    _not_send_sync: PhantomData<*const ()>,
}

impl AcquiredFrame<'_> {
    pub(crate) fn touches(&self, r: Rect) -> bool {
        use windows::Win32::{Foundation::RECT, Graphics::Dxgi::DXGI_OUTDUPL_MOVE_RECT};
        let intersects =
            |d: &RECT| d.left < r.right() && d.right > r.x && d.top < r.bottom() && d.bottom > r.y;
        let mut dirty = [RECT::default(); 128];
        let mut moved = [DXGI_OUTDUPL_MOVE_RECT::default(); 64];
        let mut bytes = 0;
        // Missing, excessive or unavailable metadata requires a conservative region read.
        if self.info.total_metadata_bytes == 0 {
            return true;
        }
        unsafe {
            if self
                .duplication
                .GetFrameDirtyRects(size_of_val(&dirty) as u32, dirty.as_mut_ptr(), &mut bytes)
                .is_err()
                || dirty
                    .iter()
                    .take(bytes as usize / size_of::<RECT>())
                    .any(intersects)
            {
                return true;
            }
            if self
                .duplication
                .GetFrameMoveRects(size_of_val(&moved) as u32, moved.as_mut_ptr(), &mut bytes)
                .is_err()
            {
                return true;
            }
        }
        moved
            .iter()
            .take(bytes as usize / size_of::<DXGI_OUTDUPL_MOVE_RECT>())
            .any(|m| intersects(&m.DestinationRect))
    }

    pub(crate) fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }

    pub(crate) const fn info(&self) -> FrameInfo {
        self.info
    }
}

impl Drop for AcquiredFrame<'_> {
    fn drop(&mut self) {
        // SAFETY: This guard is only constructed after a successful `AcquireNextFrame`.
        let _ = unsafe { self.duplication.ReleaseFrame() };
    }
}

/// Desktop Duplication session for a single DXGI display output, located by device name.
///
/// Crate-private and neither `Send` nor `Sync`, so it cannot leave the thread that opened it.
pub(crate) struct DesktopDuplication {
    bounds: Rect,
    surface_size: (u32, u32),
    rotation: DisplayRotation,
    duplication: IDXGIOutputDuplication,
    _not_send_sync: PhantomData<*const ()>,
}

assert_not_impl!(DesktopDuplication: Send);
assert_not_impl!(DesktopDuplication: Sync);

impl DesktopDuplication {
    /// Opens a Desktop Duplication session for the display identified by `device_name`
    /// (for example `\\.\DISPLAY1`).
    pub(crate) fn for_device_name(
        device: &D3d11Device,
        device_name: &str,
    ) -> Result<Self, WinError> {
        let created = create_duplication_by_name(device, device_name)?;
        Ok(Self {
            bounds: created.bounds,
            surface_size: created.surface_size,
            rotation: created.rotation,
            duplication: created.duplication,
            _not_send_sync: PhantomData,
        })
    }

    /// Desktop bounds in virtual-screen coordinates (after display rotation).
    pub(crate) const fn bounds(&self) -> Rect {
        self.bounds
    }

    /// Unrotated DXGI scanout surface dimensions reported by `DXGI_OUTDUPL_DESC`.
    pub(crate) const fn surface_size(&self) -> (u32, u32) {
        self.surface_size
    }

    /// Scanout rotation reported by `DXGI_OUTDUPL_DESC.Rotation`.
    pub(crate) const fn rotation(&self) -> DisplayRotation {
        self.rotation
    }

    /// Acquires the next desktop frame from DXGI, waiting up to `timeout_ms`.
    pub(crate) fn acquire_next_frame(
        &mut self,
        timeout_ms: u32,
    ) -> Result<AcquiredFrame<'_>, WinError> {
        let dup = &mut self.duplication;
        let mut raw_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;

        // SAFETY: `raw_info` and `resource` are valid stack out-pointers.
        let res = unsafe { dup.AcquireNextFrame(timeout_ms, &mut raw_info, &mut resource) };
        if let Err(err) = res {
            return Err(classify_duplication_error("AcquireNextFrame", err));
        }

        let resource = match resource {
            Some(r) => r,
            None => {
                // SAFETY: `AcquireNextFrame` succeeded, so the frame must be released on error.
                let _ = unsafe { dup.ReleaseFrame() };
                return Err(WinError::Unsupported(
                    "AcquireNextFrame succeeded without a resource",
                ));
            }
        };

        let texture = match resource.cast::<ID3D11Texture2D>() {
            Ok(t) => t,
            Err(err) => {
                // SAFETY: `AcquireNextFrame` succeeded, so release before returning error.
                let _ = unsafe { dup.ReleaseFrame() };
                return Err(WinError::windows(
                    "IDXGIResource::cast<ID3D11Texture2D>",
                    err,
                ));
            }
        };

        let info = FrameInfo {
            last_present_time: raw_info.LastPresentTime,
            last_mouse_update_time: raw_info.LastMouseUpdateTime,
            accumulated_frames: raw_info.AccumulatedFrames,
            total_metadata_bytes: raw_info.TotalMetadataBufferSize,
            rects_coalesced: raw_info.RectsCoalesced.as_bool(),
            protected_content_masked_out: raw_info.ProtectedContentMaskedOut.as_bool(),
            pointer_visible: raw_info.PointerPosition.Visible.as_bool(),
            pointer_position: (
                raw_info.PointerPosition.Position.x,
                raw_info.PointerPosition.Position.y,
            ),
        };

        Ok(AcquiredFrame {
            duplication: dup,
            texture,
            info,
            _not_send_sync: PhantomData,
        })
    }
}

struct CreatedDuplication {
    duplication: IDXGIOutputDuplication,
    bounds: Rect,
    surface_size: (u32, u32),
    rotation: DisplayRotation,
}

fn create_duplication_by_name(
    device: &D3d11Device,
    device_name: &str,
) -> Result<CreatedDuplication, WinError> {
    let resolved = resolve_output_by_device_name(device_name)?;
    if resolved.adapter_luid != device.adapter_luid() {
        // The display moved to another adapter. The device itself is healthy, so this is not a
        // device loss; the caller has to look at the display list again.
        return Err(WinError::NotCurrentlyAvailable);
    }

    let (duplication, _method) = duplicate_output(device, &resolved.output)?;
    // SAFETY: `GetDesc` writes into a stack-allocated `DXGI_OUTDUPL_DESC`.
    let dupl_desc = unsafe { duplication.GetDesc() };
    let rotation = DisplayRotation::from_dxgi(dupl_desc.Rotation);
    let surface_size = surface_size_from_dupl_desc(&dupl_desc, resolved.bounds);

    Ok(CreatedDuplication {
        duplication,
        bounds: resolved.bounds,
        surface_size,
        rotation,
    })
}

fn duplicate_output(
    device: &D3d11Device,
    output: &windows::Win32::Graphics::Dxgi::IDXGIOutput,
) -> Result<(IDXGIOutputDuplication, DuplicateMethod), WinError> {
    // Prefer IDXGIOutput5::DuplicateOutput1 for explicit BGRA8 format negotiation and DPI handling.
    if let Ok(output5) = output.cast::<IDXGIOutput5>() {
        let formats = [DXGI_FORMAT_B8G8R8A8_UNORM];
        // SAFETY: `device.raw_device()` is a valid D3D11 device on the same adapter,
        // and `formats` is a valid non-empty slice of `DXGI_FORMAT`.
        match unsafe { output5.DuplicateOutput1(device.raw_device(), 0, &formats) } {
            Ok(dup) => return Ok((dup, DuplicateMethod::Output5DuplicateOutput1)),
            Err(err)
                if err.code() == E_NOINTERFACE
                    || err.code() == E_NOTIMPL
                    || err.code() == DXGI_ERROR_UNSUPPORTED =>
            {
                // Fall back to IDXGIOutput1::DuplicateOutput below.
            }
            Err(err) => return Err(classify_duplication_error("DuplicateOutput1", err)),
        }
    }

    let output1 = output
        .cast::<IDXGIOutput1>()
        .map_err(|e| WinError::windows("IDXGIOutput::cast<IDXGIOutput1>", e))?;
    // SAFETY: `device.raw_device()` is a valid D3D11 device on the same adapter.
    let dup = unsafe { output1.DuplicateOutput(device.raw_device()) }
        .map_err(|e| classify_duplication_error("DuplicateOutput", e))?;

    Ok((dup, DuplicateMethod::Output1DuplicateOutput))
}

/// Computes the unrotated capture surface dimensions from `DXGI_OUTDUPL_DESC`, falling back to
/// unrotating `desktop_bounds` by `DXGI_OUTDUPL_DESC.Rotation` if `ModeDesc` dimensions are zero.
pub(crate) fn surface_size_from_dupl_desc(
    dupl_desc: &DXGI_OUTDUPL_DESC,
    desktop_bounds: Rect,
) -> (u32, u32) {
    if dupl_desc.ModeDesc.Width > 0 && dupl_desc.ModeDesc.Height > 0 {
        (dupl_desc.ModeDesc.Width, dupl_desc.ModeDesc.Height)
    } else {
        let rotation = DisplayRotation::from_dxgi(dupl_desc.Rotation);
        rotation.unrotated_dimensions(desktop_bounds.width, desktop_bounds.height)
    }
}

pub(crate) fn classify_duplication_error(
    context: &'static str,
    err: windows::core::Error,
) -> WinError {
    let code = err.code();
    if code == DXGI_ERROR_WAIT_TIMEOUT {
        WinError::Timeout
    } else if code == DXGI_ERROR_ACCESS_LOST {
        WinError::AccessLost
    } else if code == DXGI_ERROR_MODE_CHANGE_IN_PROGRESS {
        WinError::ModeChangeInProgress
    } else if code == DXGI_ERROR_SESSION_DISCONNECTED {
        WinError::SessionDisconnected
    } else if code == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE {
        WinError::NotCurrentlyAvailable
    } else if is_device_loss_code(code) {
        WinError::DeviceRemoved(err)
    } else {
        WinError::windows(context, err)
    }
}

#[cfg(test)]
mod tests {
    use screenz_core::Rect;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_MODE_DESC, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90,
        DXGI_MODE_ROTATION_ROTATE270,
    };
    use windows::Win32::Graphics::Dxgi::{
        DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED,
        DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        DXGI_ERROR_MODE_CHANGE_IN_PROGRESS, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
        DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_DESC,
    };

    use super::{FrameInfo, classify_duplication_error, surface_size_from_dupl_desc};
    use crate::WinError;

    #[test]
    fn frame_info_has_desktop_image_requires_non_zero_present_time() {
        let pointer_only = FrameInfo {
            last_present_time: 0,
            last_mouse_update_time: 1234,
            accumulated_frames: 2,
            total_metadata_bytes: 0,
            rects_coalesced: false,
            protected_content_masked_out: false,
            pointer_visible: true,
            pointer_position: (10, 20),
        };
        assert!(!pointer_only.has_desktop_image());

        let present = FrameInfo {
            last_present_time: 5678,
            ..pointer_only
        };
        assert!(present.has_desktop_image());
    }

    #[test]
    fn dxgi_error_classification_covers_all_recovery_codes() {
        assert!(matches!(
            classify_duplication_error("test", windows::core::Error::from(DXGI_ERROR_WAIT_TIMEOUT)),
            WinError::Timeout
        ));
        let access_lost =
            classify_duplication_error("test", windows::core::Error::from(DXGI_ERROR_ACCESS_LOST));
        assert!(matches!(access_lost, WinError::AccessLost));
        assert!(access_lost.needs_session_recreate());
        assert!(!access_lost.is_device_loss());

        let removed = classify_duplication_error(
            "test",
            windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED),
        );
        assert!(matches!(removed, WinError::DeviceRemoved(_)));
        assert!(removed.is_device_loss());
        assert!(removed.needs_session_recreate());

        let reset =
            classify_duplication_error("test", windows::core::Error::from(DXGI_ERROR_DEVICE_RESET));
        assert!(matches!(reset, WinError::DeviceRemoved(_)));
        assert!(reset.is_device_loss());

        for code in [DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DRIVER_INTERNAL_ERROR] {
            let lost = classify_duplication_error("test", windows::core::Error::from(code));
            assert!(lost.is_device_loss(), "{lost}");
        }

        let disconnected = classify_duplication_error(
            "test",
            windows::core::Error::from(DXGI_ERROR_SESSION_DISCONNECTED),
        );
        assert!(matches!(disconnected, WinError::SessionDisconnected));
        assert!(disconnected.needs_session_recreate());

        let unavailable = classify_duplication_error(
            "test",
            windows::core::Error::from(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE),
        );
        assert!(matches!(unavailable, WinError::NotCurrentlyAvailable));
        assert!(unavailable.needs_session_recreate());

        let mode_change = classify_duplication_error(
            "test",
            windows::core::Error::from(DXGI_ERROR_MODE_CHANGE_IN_PROGRESS),
        );
        assert!(matches!(mode_change, WinError::ModeChangeInProgress));
        assert!(mode_change.needs_session_recreate());
    }

    #[test]
    fn surface_size_prefers_mode_desc_and_unrotates_fallback() {
        let rotated_bounds = Rect::new(0, 0, 1080, 1920);
        let desc_with_mode = DXGI_OUTDUPL_DESC {
            ModeDesc: DXGI_MODE_DESC {
                Width: 1920,
                Height: 1080,
                ..Default::default()
            },
            Rotation: DXGI_MODE_ROTATION_ROTATE90,
            ..Default::default()
        };
        assert_eq!(
            surface_size_from_dupl_desc(&desc_with_mode, rotated_bounds),
            (1920, 1080)
        );

        let desc_zero_mode_rot270 = DXGI_OUTDUPL_DESC {
            ModeDesc: DXGI_MODE_DESC::default(),
            Rotation: DXGI_MODE_ROTATION_ROTATE270,
            ..Default::default()
        };
        assert_eq!(
            surface_size_from_dupl_desc(&desc_zero_mode_rot270, rotated_bounds),
            (1920, 1080)
        );

        let desc_zero_mode_id = DXGI_OUTDUPL_DESC {
            ModeDesc: DXGI_MODE_DESC::default(),
            Rotation: DXGI_MODE_ROTATION_IDENTITY,
            ..Default::default()
        };
        assert_eq!(
            surface_size_from_dupl_desc(&desc_zero_mode_id, Rect::new(0, 0, 2560, 1600)),
            (2560, 1600)
        );
    }
}

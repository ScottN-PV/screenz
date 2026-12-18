use screenz_core::{Bgra8Image, Rect};
use windows::Win32::Foundation::{LUID, POINT};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_NOT_FOUND, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, HMONITOR, MONITORINFO,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, MONITORINFOF_PRIMARY};
use windows::core::PCWSTR;

use crate::WinError;

/// Display scanout rotation reported by DXGI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DisplayRotation {
    Unspecified,
    Identity,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl DisplayRotation {
    pub const fn from_dxgi(rotation: DXGI_MODE_ROTATION) -> Self {
        if rotation.0 == DXGI_MODE_ROTATION_IDENTITY.0 {
            Self::Identity
        } else if rotation.0 == DXGI_MODE_ROTATION_ROTATE90.0 {
            Self::Rotate90
        } else if rotation.0 == DXGI_MODE_ROTATION_ROTATE180.0 {
            Self::Rotate180
        } else if rotation.0 == DXGI_MODE_ROTATION_ROTATE270.0 {
            Self::Rotate270
        } else {
            Self::Unspecified
        }
    }

    /// True when the scanout surface width and height are transposed relative to desktop bounds.
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Rotate90 | Self::Rotate270)
    }

    /// Converts desktop bounds dimensions to expected unrotated scanout dimensions.
    pub const fn unrotated_dimensions(self, width: u32, height: u32) -> (u32, u32) {
        if self.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// True when desktop coordinates require rotating scanout pixels.
    pub const fn is_rotated(self) -> bool {
        matches!(self, Self::Rotate90 | Self::Rotate180 | Self::Rotate270)
    }

    /// Shader rotation selector passed in `OverlayParams.dim_params.z`.
    pub(crate) const fn shader_code(self) -> f32 {
        match self {
            Self::Unspecified | Self::Identity => 0.0,
            Self::Rotate90 => 1.0,
            Self::Rotate180 => 2.0,
            Self::Rotate270 => 3.0,
        }
    }

    /// Maps a desktop-local rectangle `(dx, dy, w, h)` on a desktop of `desktop_size`
    /// to its exact rectangle in unrotated DXGI scanout coordinates.
    pub fn to_scanout_rect(self, desktop_rect: Rect, desktop_size: (u32, u32)) -> Option<Rect> {
        let (dw, dh) = desktop_size;
        if desktop_rect.is_empty()
            || desktop_rect.x < 0
            || desktop_rect.y < 0
            || (desktop_rect.x as u64) + (desktop_rect.width as u64) > dw as u64
            || (desktop_rect.y as u64) + (desktop_rect.height as u64) > dh as u64
        {
            return None;
        }
        let dx = desktop_rect.x as u32;
        let dy = desktop_rect.y as u32;
        let w = desktop_rect.width;
        let h = desktop_rect.height;
        Some(match self {
            Self::Unspecified | Self::Identity => desktop_rect,
            Self::Rotate90 => Rect::new(dy as i32, (dw - (dx + w)) as i32, h, w),
            Self::Rotate180 => Rect::new((dw - (dx + w)) as i32, (dh - (dy + h)) as i32, w, h),
            Self::Rotate270 => Rect::new((dh - (dy + h)) as i32, dx as i32, h, w),
        })
    }

    /// Rotates BGRA8 pixels read from `scanout_rect` (where `src_row(sy)` returns the `sy`-th
    /// row inside `scanout_rect`, `0 <= sy < scanout_rect.height`) into an upright desktop image
    /// of size `(desktop_w, desktop_h)` inside `dst`. Returns true if any destination byte changed.
    pub fn rotate_region_into<'a>(
        self,
        src_row: impl Fn(u32) -> &'a [u8],
        scanout_w: u32,
        scanout_h: u32,
        dst: &mut Bgra8Image,
        force_changed: bool,
    ) -> bool {
        let dw = dst.width();
        let dh = dst.height();
        debug_assert_eq!(self.unrotated_dimensions(dw, dh), (scanout_w, scanout_h));
        let stride = dst.stride() as usize;
        let dst_pixels = dst.pixels_mut();
        let mut changed = force_changed;
        match self {
            Self::Unspecified | Self::Identity => {
                for dy in 0..dh {
                    let src = &src_row(dy)[..(dw as usize * 4)];
                    let row = &mut dst_pixels
                        [dy as usize * stride..dy as usize * stride + dw as usize * 4];
                    if !changed && row != src {
                        changed = true;
                    }
                    if changed {
                        row.copy_from_slice(src);
                    }
                }
            }
            Self::Rotate90 => {
                // Desktop (dx, dy) <- Scanout local (sx = dy, sy = dw - 1 - dx)
                for sy in 0..scanout_h {
                    let row = src_row(sy);
                    let dx = (dw - 1 - sy) as usize;
                    for sx in 0..scanout_w as usize {
                        let px = &row[sx * 4..sx * 4 + 4];
                        let off = sx * stride + dx * 4;
                        let out = &mut dst_pixels[off..off + 4];
                        if !changed && out != px {
                            changed = true;
                        }
                        out.copy_from_slice(px);
                    }
                }
            }
            Self::Rotate180 => {
                // Desktop (dx, dy) <- Scanout local (sx = dw - 1 - dx, sy = dh - 1 - dy)
                for sy in 0..scanout_h {
                    let row = src_row(sy);
                    let dy = (dh - 1 - sy) as usize;
                    let dst_row = &mut dst_pixels[dy * stride..dy * stride + dw as usize * 4];
                    for sx in 0..scanout_w as usize {
                        let px = &row[sx * 4..sx * 4 + 4];
                        let dx = dw as usize - 1 - sx;
                        let out = &mut dst_row[dx * 4..dx * 4 + 4];
                        if !changed && out != px {
                            changed = true;
                        }
                        out.copy_from_slice(px);
                    }
                }
            }
            Self::Rotate270 => {
                // Desktop (dx, dy) <- Scanout local (sx = dh - 1 - dy, sy = dx)
                for sy in 0..scanout_h {
                    let row = src_row(sy);
                    let dx = sy as usize;
                    for sx in 0..scanout_w as usize {
                        let px = &row[sx * 4..sx * 4 + 4];
                        let dy = dh as usize - 1 - sx;
                        let off = dy * stride + dx * 4;
                        let out = &mut dst_pixels[off..off + 4];
                        if !changed && out != px {
                            changed = true;
                        }
                        out.copy_from_slice(px);
                    }
                }
            }
        }
        changed
    }
}

/// Stable adapter identifier paired with a locally unique value from DXGI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AdapterLuid {
    pub low_part: u32,
    pub high_part: i32,
}

impl AdapterLuid {
    pub const fn from_win32(luid: LUID) -> Self {
        Self {
            low_part: luid.LowPart,
            high_part: luid.HighPart,
        }
    }
}

/// Metadata for a desktop-attached display output in physical pixel coordinates.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub index: usize,
    pub adapter_index: u32,
    pub output_index: u32,
    pub adapter_luid: AdapterLuid,
    pub adapter_name: String,
    pub device_name: String,
    pub hmonitor_raw: isize,
    pub bounds: Rect,
    pub rotation: DisplayRotation,
    pub is_primary: bool,
    pub refresh_hz: u32,
}

impl MonitorInfo {
    pub fn hmonitor(&self) -> HMONITOR {
        HMONITOR(self.hmonitor_raw as *mut core::ffi::c_void)
    }
}

/// Live DXGI output resolved by its stable Windows display device name (for example `\\.\DISPLAY1`).
pub(crate) struct ResolvedOutput {
    pub adapter_luid: AdapterLuid,
    pub output: IDXGIOutput,
    pub bounds: Rect,
}

/// Enumerates all desktop-attached DXGI outputs in physical pixel coordinates, primary first.
pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>, WinError> {
    // SAFETY: `CreateDXGIFactory1` has no pointer preconditions.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| WinError::windows("CreateDXGIFactory1", e))?;

    let mut monitors = Vec::new();
    let mut adapter_index = 0u32;

    loop {
        // SAFETY: `EnumAdapters1` returns `DXGI_ERROR_NOT_FOUND` once past the last adapter.
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(WinError::windows("IDXGIFactory1::EnumAdapters1", e)),
        };

        // SAFETY: `GetDesc1` writes into a stack-allocated descriptor.
        let adapter_desc = unsafe { adapter.GetDesc1() }
            .map_err(|e| WinError::windows("IDXGIAdapter1::GetDesc1", e))?;
        let adapter_name = utf16_nul_to_string(&adapter_desc.Description);
        let adapter_luid = AdapterLuid::from_win32(adapter_desc.AdapterLuid);

        let mut output_index = 0u32;
        loop {
            // SAFETY: `EnumOutputs` returns `DXGI_ERROR_NOT_FOUND` once past the last output.
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(WinError::windows("IDXGIAdapter1::EnumOutputs", e)),
            };

            // SAFETY: `GetDesc` writes into a stack-allocated `DXGI_OUTPUT_DESC`.
            let out_desc = unsafe { output.GetDesc() }
                .map_err(|e| WinError::windows("IDXGIOutput::GetDesc", e))?;

            if out_desc.AttachedToDesktop.as_bool() {
                let r = out_desc.DesktopCoordinates;
                let width = r.left.abs_diff(r.right);
                let height = r.top.abs_diff(r.bottom);
                let device_name = utf16_nul_to_string(&out_desc.DeviceName);
                let is_primary = query_is_primary(out_desc.Monitor);
                let refresh_hz = query_refresh_hz(&out_desc.DeviceName);

                monitors.push(MonitorInfo {
                    index: 0,
                    adapter_index,
                    output_index,
                    adapter_luid,
                    adapter_name: adapter_name.clone(),
                    device_name,
                    hmonitor_raw: out_desc.Monitor.0 as isize,
                    bounds: Rect::new(r.left, r.top, width, height),
                    rotation: DisplayRotation::from_dxgi(out_desc.Rotation),
                    is_primary,
                    refresh_hz,
                });
            }

            output_index += 1;
        }

        adapter_index += 1;
    }

    // Place primary display first so display 0 is consistent across runs.
    monitors.sort_by_key(|m| (!m.is_primary, m.adapter_index, m.output_index));
    for (i, monitor) in monitors.iter_mut().enumerate() {
        monitor.index = i;
    }

    Ok(monitors)
}

/// Resolves a live attached DXGI output by its Windows device name using a fresh factory so
/// topology or mode changes are always reflected without relying on adapter/output indices.
pub(crate) fn resolve_output_by_device_name(device_name: &str) -> Result<ResolvedOutput, WinError> {
    // SAFETY: `CreateDXGIFactory1` has no pointer preconditions.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| WinError::windows("CreateDXGIFactory1", e))?;

    let mut adapter_index = 0u32;
    loop {
        // SAFETY: `EnumAdapters1` returns `DXGI_ERROR_NOT_FOUND` past the last adapter.
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(WinError::windows("IDXGIFactory1::EnumAdapters1", e)),
        };

        // SAFETY: `GetDesc1` writes into a stack-allocated descriptor.
        let adapter_desc = unsafe { adapter.GetDesc1() }
            .map_err(|e| WinError::windows("IDXGIAdapter1::GetDesc1", e))?;
        let adapter_luid = AdapterLuid::from_win32(adapter_desc.AdapterLuid);

        let mut output_index = 0u32;
        loop {
            // SAFETY: `EnumOutputs` returns `DXGI_ERROR_NOT_FOUND` past the last output.
            let output = match unsafe { adapter.EnumOutputs(output_index) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(WinError::windows("IDXGIAdapter1::EnumOutputs", e)),
            };

            // SAFETY: `GetDesc` writes into a stack-allocated `DXGI_OUTPUT_DESC`.
            let desc = unsafe { output.GetDesc() }
                .map_err(|e| WinError::windows("IDXGIOutput::GetDesc", e))?;

            if desc.AttachedToDesktop.as_bool() {
                let candidate = utf16_nul_to_string(&desc.DeviceName);
                if device_names_match(&candidate, device_name) {
                    let r = desc.DesktopCoordinates;
                    let bounds = Rect::new(
                        r.left,
                        r.top,
                        r.left.abs_diff(r.right),
                        r.top.abs_diff(r.bottom),
                    );
                    return Ok(ResolvedOutput {
                        adapter_luid,
                        output,
                        bounds,
                    });
                }
            }

            output_index += 1;
        }

        adapter_index += 1;
    }

    Err(WinError::OutputNotFound {
        device_name: device_name.to_string(),
    })
}

/// Resolves a live DXGI adapter by its locally unique identifier (`LUID`).
pub(crate) fn resolve_adapter_by_luid(target: AdapterLuid) -> Result<IDXGIAdapter1, WinError> {
    // SAFETY: `CreateDXGIFactory1` has no pointer preconditions.
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| WinError::windows("CreateDXGIFactory1", e))?;

    let mut adapter_index = 0u32;
    loop {
        // SAFETY: `EnumAdapters1` returns `DXGI_ERROR_NOT_FOUND` past the last adapter.
        let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => {
                return Err(WinError::OutputNotFound {
                    device_name: format!("luid({:08x}:{:08x})", target.high_part, target.low_part),
                });
            }
            Err(e) => return Err(WinError::windows("IDXGIFactory1::EnumAdapters1", e)),
        };

        // SAFETY: `GetDesc1` writes into a stack-allocated descriptor.
        let desc = unsafe { adapter.GetDesc1() }
            .map_err(|e| WinError::windows("IDXGIAdapter1::GetDesc1", e))?;
        if AdapterLuid::from_win32(desc.AdapterLuid) == target {
            return Ok(adapter);
        }

        adapter_index += 1;
    }
}

/// Case-insensitive comparison for Windows display device names (such as `\\.\DISPLAY1`).
pub(crate) fn device_names_match(candidate: &str, target: &str) -> bool {
    candidate.eq_ignore_ascii_case(target)
}

fn query_is_primary(hmonitor: HMONITOR) -> bool {
    let mut info = MONITORINFO {
        cbSize: core::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info.cbSize` is initialized to the exact size of `MONITORINFO`.
    let ok = unsafe { GetMonitorInfoW(hmonitor, &mut info) }.as_bool();
    ok && (info.dwFlags & MONITORINFOF_PRIMARY) != 0
}

fn query_refresh_hz(device_name_utf16: &[u16]) -> u32 {
    let mut mode = DEVMODEW {
        dmSize: core::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    // SAFETY: `device_name_utf16` comes from `DXGI_OUTPUT_DESC::DeviceName`, which is NUL-terminated.
    let ok = unsafe {
        EnumDisplaySettingsW(
            PCWSTR(device_name_utf16.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
    }
    .as_bool();
    if ok { mode.dmDisplayFrequency } else { 0 }
}

/// Returns the current cursor position in physical virtual-screen coordinates.
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    // SAFETY: `pt` is a valid stack pointer to `POINT`.
    unsafe { GetCursorPos(&mut pt) }.ok().map(|()| (pt.x, pt.y))
}

fn utf16_nul_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::{
        DisplayRotation, device_names_match, enumerate_monitors, resolve_output_by_device_name,
    };
    use crate::WinError;

    #[test]
    fn rotation_unrotates_90_and_270_dimensions() {
        assert_eq!(
            DisplayRotation::Identity.unrotated_dimensions(1920, 1080),
            (1920, 1080)
        );
        assert_eq!(
            DisplayRotation::Rotate180.unrotated_dimensions(1920, 1080),
            (1920, 1080)
        );
        assert_eq!(
            DisplayRotation::Rotate90.unrotated_dimensions(1080, 1920),
            (1920, 1080)
        );
        assert_eq!(
            DisplayRotation::Rotate270.unrotated_dimensions(1080, 1920),
            (1920, 1080)
        );
    }

    #[test]
    fn rotation_maps_rectangles_and_pixels_for_all_orientations() {
        use screenz_core::{Bgra8Image, Rect};

        // Test every orientation with an asymmetric non-square desktop and sub-rectangle.
        for (rot, desktop_size, sub) in [
            (
                DisplayRotation::Identity,
                (12u32, 8u32),
                Rect::new(2, 1, 5, 4),
            ),
            (
                DisplayRotation::Rotate90,
                (8u32, 12u32),
                Rect::new(1, 3, 4, 5),
            ),
            (
                DisplayRotation::Rotate180,
                (12u32, 8u32),
                Rect::new(3, 2, 5, 4),
            ),
            (
                DisplayRotation::Rotate270,
                (8u32, 12u32),
                Rect::new(2, 1, 4, 6),
            ),
        ] {
            let (dw, dh) = desktop_size;
            let (sw, sh) = rot.unrotated_dimensions(dw, dh);
            // Build an upright reference desktop image where each pixel encodes its desktop (dx, dy).
            let mut upright = Bgra8Image::new_zeroed(dw, dh).unwrap();
            for dy in 0..dh {
                for dx in 0..dw {
                    let off = (dy * dw + dx) as usize * 4;
                    upright.pixels_mut()[off..off + 4].copy_from_slice(&[
                        dx as u8,
                        dy as u8,
                        (dx + dy) as u8,
                        255,
                    ]);
                }
            }
            // Build the corresponding unrotated scanout surface as DXGI delivers it.
            let mut scanout = Bgra8Image::new_zeroed(sw, sh).unwrap();
            for dy in 0..dh {
                for dx in 0..dw {
                    let (sx, sy) = match rot {
                        DisplayRotation::Identity | DisplayRotation::Unspecified => (dx, dy),
                        DisplayRotation::Rotate90 => (dy, dw - 1 - dx),
                        DisplayRotation::Rotate180 => (dw - 1 - dx, dh - 1 - dy),
                        DisplayRotation::Rotate270 => (dh - 1 - dy, dx),
                    };
                    let src = (dy * dw + dx) as usize * 4;
                    let dst = (sy * sw + sx) as usize * 4;
                    scanout.pixels_mut()[dst..dst + 4]
                        .copy_from_slice(&upright.pixels()[src..src + 4]);
                }
            }

            let scan_sub = rot.to_scanout_rect(sub, desktop_size).unwrap();
            assert_eq!(
                (scan_sub.width, scan_sub.height),
                rot.unrotated_dimensions(sub.width, sub.height)
            );
            let mut extracted = Bgra8Image::new_zeroed(sub.width, sub.height).unwrap();
            let changed = rot.rotate_region_into(
                |sy| {
                    let y = scan_sub.y as u32 + sy;
                    let off = (y * sw + scan_sub.x as u32) as usize * 4;
                    &scanout.pixels()[off..off + scan_sub.width as usize * 4]
                },
                scan_sub.width,
                scan_sub.height,
                &mut extracted,
                true,
            );
            assert!(changed);
            let expected = upright.crop(sub).unwrap();
            assert_eq!(
                extracted.pixels(),
                expected.pixels(),
                "mismatch for {rot:?}"
            );

            // A second identical rotation reports no change when force_changed is false.
            let changed_again = rot.rotate_region_into(
                |sy| {
                    let y = scan_sub.y as u32 + sy;
                    let off = (y * sw + scan_sub.x as u32) as usize * 4;
                    &scanout.pixels()[off..off + scan_sub.width as usize * 4]
                },
                scan_sub.width,
                scan_sub.height,
                &mut extracted,
                false,
            );
            assert!(!changed_again, "spurious change for {rot:?}");
        }
    }

    #[test]
    fn device_name_matching_is_case_insensitive() {
        assert!(device_names_match(r"\\.\DISPLAY1", r"\\.\display1"));
        assert!(!device_names_match(r"\\.\DISPLAY1", r"\\.\DISPLAY2"));
    }

    #[test]
    fn resolve_output_finds_live_displays_and_rejects_unknown_name() {
        let monitors = enumerate_monitors().expect("enumerate monitors");
        assert!(!monitors.is_empty());
        for mon in &monitors {
            let resolved = resolve_output_by_device_name(&mon.device_name)
                .expect("resolve live display by device name");
            assert_eq!(resolved.adapter_luid, mon.adapter_luid);
            assert_eq!(resolved.bounds, mon.bounds);
        }

        let err = resolve_output_by_device_name(r"\\.\DISPLAY_DOES_NOT_EXIST");
        assert!(matches!(err, Err(WinError::OutputNotFound { .. })));
    }
}

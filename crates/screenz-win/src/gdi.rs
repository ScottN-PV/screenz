use core::ffi::c_void;

use screenz_core::{Bgra8Image, Rect};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
    SRCCOPY, SelectObject,
};

use crate::WinError;

/// Reusable GDI BitBlt capture target backed by a top-down 32-bit BGRA DIB section.
pub struct GdiMonitorCapture {
    bounds: Rect,
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *const u8,
    byte_len: usize,
}

impl GdiMonitorCapture {
    pub fn new(bounds: Rect) -> Result<Self, WinError> {
        if bounds.is_empty() {
            return Err(WinError::Unsupported("GDI capture bounds cannot be empty"));
        }

        // SAFETY: `None` requests a memory DC compatible with the virtual screen.
        let mem_dc = unsafe { CreateCompatibleDC(None) };
        if mem_dc.is_invalid() {
            return Err(WinError::Unsupported("CreateCompatibleDC failed"));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: core::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: bounds.width as i32,
                // Negative height requests a top-down DIB matching DXGI/D3D11 row order.
                biHeight: -(bounds.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = core::ptr::null_mut();
        // SAFETY: `mem_dc` is valid, `bmi` is initialized, and `bits_ptr` receives the DIB memory.
        let bitmap = match unsafe {
            CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        } {
            Ok(bmp) => bmp,
            Err(err) => {
                // SAFETY: `mem_dc` was created above and has no selected custom object yet.
                let _ = unsafe { DeleteDC(mem_dc) };
                return Err(WinError::windows("CreateDIBSection", err));
            }
        };

        if bits_ptr.is_null() {
            // SAFETY: Cleaning up handles allocated above on unexpected null DIB pointer.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem_dc);
            }
            return Err(WinError::Unsupported("CreateDIBSection returned null bits"));
        }

        // SAFETY: `bitmap` is compatible with `mem_dc`; `old_obj` is restored in `Drop`.
        let old_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(bitmap.0)) };
        let byte_len = (bounds.width as usize)
            * (bounds.height as usize)
            * (Bgra8Image::BYTES_PER_PIXEL as usize);

        Ok(Self {
            bounds,
            mem_dc,
            bitmap,
            old_obj,
            bits: bits_ptr as *const u8,
            byte_len,
        })
    }

    pub const fn bounds(&self) -> Rect {
        self.bounds
    }

    /// Captures the display into the internal DIB section and copies pixels into `dst`.
    pub fn capture_into(&self, dst: &mut Bgra8Image) -> Result<(), WinError> {
        if dst.width() != self.bounds.width || dst.height() != self.bounds.height {
            return Err(WinError::Image(
                screenz_core::ImageError::DimensionMismatch {
                    left: (dst.width(), dst.height()),
                    right: (self.bounds.width, self.bounds.height),
                },
            ));
        }

        // SAFETY: `GetDC(None)` acquires the entire virtual screen DC; released unconditionally below.
        let screen_dc = unsafe { GetDC(None) };
        if screen_dc.is_invalid() {
            return Err(WinError::Unsupported("GetDC(None) returned null"));
        }

        // SAFETY: Both DCs are valid and dimensions match the selected DIB section.
        let blt_res = unsafe {
            BitBlt(
                self.mem_dc,
                0,
                0,
                self.bounds.width as i32,
                self.bounds.height as i32,
                Some(screen_dc),
                self.bounds.x,
                self.bounds.y,
                SRCCOPY,
            )
        };

        // Ensure batched GDI calls complete before reading from the DIB memory.
        // SAFETY: `GdiFlush` has no preconditions.
        let _ = unsafe { GdiFlush() };
        // SAFETY: Releases the screen DC acquired above.
        let _ = unsafe { ReleaseDC(None, screen_dc) };

        blt_res.map_err(|e| WinError::windows("BitBlt", e))?;

        // SAFETY: `self.bits` stays valid until `self.bitmap` is deleted in `Drop`,
        // and covers `self.byte_len` bytes of tightly packed 32-bit BGRA pixels.
        let src_slice = unsafe { core::slice::from_raw_parts(self.bits, self.byte_len) };
        dst.pixels_mut()[..self.byte_len].copy_from_slice(src_slice);
        Ok(())
    }

    pub fn capture(&self) -> Result<Bgra8Image, WinError> {
        let mut img = Bgra8Image::new_zeroed(self.bounds.width, self.bounds.height)?;
        self.capture_into(&mut img)?;
        Ok(img)
    }
}

impl Drop for GdiMonitorCapture {
    fn drop(&mut self) {
        // SAFETY: Restores the original GDI bitmap before deleting the DIB section and memory DC.
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

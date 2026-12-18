use screenz_core::Bgra8Image;
use windows::Win32::{
    Foundation::{HGLOBAL, RPC_E_CHANGED_MODE},
    Graphics::Imaging::*,
    System::{
        Com::{StructuredStorage::*, *},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    },
};

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!("COM initialization failed: {}", hr.message()))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Returns true when the image contains both opaque/visible alpha (> 0) and transparent/translucent
/// alpha (< 255), such as a Windows 11 window with rounded corners captured through WGC.
/// Images where every pixel has alpha 255 or every pixel has alpha 0 (legacy surfaces with
/// undefined alpha) return false so they are encoded as opaque 24-bit RGB PNG.
pub fn has_meaningful_alpha(image: &Bgra8Image) -> bool {
    let mut has_nonzero = false;
    let mut has_transparent = false;
    for y in 0..image.height() {
        for px in image.row(y).as_chunks::<4>().0 {
            let a = px[3];
            if a > 0 {
                has_nonzero = true;
            }
            if a < 255 {
                has_transparent = true;
            }
            if has_nonzero && has_transparent {
                return true;
            }
        }
    }
    false
}

/// Encodes `image` as PNG. When `preserve_premul_alpha` is true and the image has meaningful
/// premultiplied alpha (for example Windows 11 rounded window corners from WGC), writes a
/// straight 32-bit RGBA PNG (`GUID_WICPixelFormat32bppBGRA`) so corners remain transparent
/// instead of turning black. Otherwise writes an opaque 24-bit RGB PNG.
pub fn encode_png(image: &Bgra8Image, preserve_premul_alpha: bool) -> Result<Vec<u8>, String> {
    let _com = ComGuard::init()?;
    let width = image.width();
    let height = image.height();
    let keep_alpha = preserve_premul_alpha && has_meaningful_alpha(image);
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory unavailable: {e}"))?;
        let (src_guid, dst_guid) = if keep_alpha {
            (GUID_WICPixelFormat32bppPBGRA, GUID_WICPixelFormat32bppBGRA)
        } else {
            (GUID_WICPixelFormat32bppBGR, GUID_WICPixelFormat24bppBGR)
        };
        let bitmap = factory
            .CreateBitmapFromMemory(width, height, &src_guid, image.stride(), image.pixels())
            .map_err(|e| format!("WIC bitmap creation failed: {e}"))?;
        let source = WICConvertBitmapSource(&dst_guid, &bitmap)
            .map_err(|e| format!("WIC pixel conversion failed: {e}"))?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)
            .map_err(|e| format!("WIC memory stream creation failed: {e}"))?;
        let encoder = factory
            .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
            .map_err(|e| format!("WIC PNG encoder creation failed: {e}"))?;
        encoder
            .Initialize(&stream, WICBitmapEncoderNoCache)
            .map_err(|e| format!("WIC PNG encoder init failed: {e}"))?;
        let (mut frame, mut options) = (None, None);
        encoder
            .CreateNewFrame(&mut frame, &mut options)
            .map_err(|e| format!("WIC PNG frame creation failed: {e}"))?;
        let frame = frame.ok_or_else(|| "WIC PNG frame missing".to_string())?;
        frame
            .Initialize(options.as_ref())
            .map_err(|e| format!("WIC PNG frame init failed: {e}"))?;
        frame
            .SetSize(width, height)
            .map_err(|e| format!("WIC PNG SetSize failed: {e}"))?;
        let mut format = dst_guid;
        frame
            .SetPixelFormat(&mut format)
            .map_err(|e| format!("WIC PNG SetPixelFormat failed: {e}"))?;
        frame
            .WriteSource(&source, std::ptr::null())
            .map_err(|e| format!("WIC PNG WriteSource failed: {e}"))?;
        frame
            .Commit()
            .map_err(|e| format!("WIC PNG frame commit failed: {e}"))?;
        encoder
            .Commit()
            .map_err(|e| format!("WIC PNG encoder commit failed: {e}"))?;

        let mut pos = 0u64;
        stream
            .Seek(0, STREAM_SEEK_CUR, Some(&mut pos))
            .map_err(|e| format!("WIC PNG stream seek failed: {e}"))?;
        let hglobal = GetHGlobalFromStream(&stream)
            .map_err(|e| format!("WIC PNG HGLOBAL lookup failed: {e}"))?;
        let capacity = GlobalSize(hglobal);
        let len = usize::try_from(pos)
            .ok()
            .filter(|&n| n <= capacity)
            .ok_or_else(|| "WIC PNG output size invalid".to_string())?;
        let ptr = GlobalLock(hglobal).cast::<u8>();
        if ptr.is_null() {
            return Err("WIC PNG output lock failed".into());
        }
        let bytes = std::slice::from_raw_parts(ptr, len).to_vec();
        let _ = GlobalUnlock(hglobal);
        Ok(bytes)
    }
}

#[cfg(test)]
pub(crate) fn decode_png_bgra(bytes: &[u8]) -> Result<Bgra8Image, String> {
    let _com = ComGuard::init()?;
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory unavailable: {e}"))?;
        let stream = factory
            .CreateStream()
            .map_err(|e| format!("WIC stream creation failed: {e}"))?;
        stream
            .InitializeFromMemory(bytes)
            .map_err(|e| format!("WIC stream init failed: {e}"))?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .map_err(|e| format!("WIC decoder failed: {e}"))?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|e| format!("WIC GetFrame failed: {e}"))?;
        let (mut w, mut h) = (0, 0);
        frame
            .GetSize(&mut w, &mut h)
            .map_err(|e| format!("WIC GetSize failed: {e}"))?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)
            .map_err(|e| format!("WIC decode conversion failed: {e}"))?;
        let mut out = Bgra8Image::new_zeroed(w, h).map_err(|e| format!("alloc: {e}"))?;
        source
            .CopyPixels(std::ptr::null(), out.stride(), out.pixels_mut())
            .map_err(|e| format!("WIC CopyPixels failed: {e}"))?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_png_signature_and_dimensions() {
        let mut img = Bgra8Image::new_zeroed(17, 9).unwrap();
        for p in img.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [0x10, 0x80, 0xf0, 0x00];
        }
        let png = encode_png(&img, false).unwrap();
        assert!(png.len() > 32);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let w = u32::from_be_bytes(png[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(png[20..24].try_into().unwrap());
        assert_eq!((w, h), (17, 9));
        // PNG color type byte (IHDR offset 25): 2 = RGB (opaque).
        assert_eq!(png[25], 2);
    }

    #[test]
    fn preserves_transparent_corners_in_rgba_png_and_keeps_all_zero_alpha_opaque() {
        // Window with transparent corner (A=0) and opaque interior (A=255).
        let mut win = Bgra8Image::new_zeroed(8, 8).unwrap();
        for p in win.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [210, 140, 30, 255];
        }
        // Top-left corner transparent (premultiplied 0,0,0,0).
        win.pixels_mut()[0..4].copy_from_slice(&[0, 0, 0, 0]);
        let rgba_png = encode_png(&win, true).unwrap();
        // PNG color type 6 = RGBA.
        assert_eq!(rgba_png[25], 6);
        let decoded = decode_png_bgra(&rgba_png).unwrap();
        assert_eq!(&decoded.row(0)[0..4], &[0, 0, 0, 0]);
        assert_eq!(&decoded.row(4)[16..20], &[210, 140, 30, 255]);

        // Legacy all-zero alpha surface must stay opaque 24-bit RGB (not invisible!).
        let mut legacy = Bgra8Image::new_zeroed(4, 4).unwrap();
        for p in legacy.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [50, 100, 150, 0];
        }
        let rgb_png = encode_png(&legacy, true).unwrap();
        assert_eq!(rgb_png[25], 2);
        let decoded_legacy = decode_png_bgra(&rgb_png).unwrap();
        assert_eq!(&decoded_legacy.row(0)[0..4], &[50, 100, 150, 255]);
    }
}

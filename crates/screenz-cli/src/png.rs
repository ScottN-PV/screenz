use screenz_core::Bgra8Image;
use windows::Win32::{
    Foundation::{HGLOBAL, RPC_E_CHANGED_MODE},
    Graphics::Imaging::*,
    System::{
        Com::{StructuredStorage::*, *},
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
    },
};

const MAX_DECODE_PIXELS: u64 = 256 * 1024 * 1024 / 4;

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
/// alpha (< 255), and no `a == 0` pixels carrying non-zero RGB (opaque GDI/DXGI surfaces).
/// Images where every pixel has alpha 255, every pixel has alpha 0, or any `a == 0` pixel carries
/// non-zero RGB return false so they are encoded as opaque 24-bit RGB PNG.
pub fn has_meaningful_alpha(image: &Bgra8Image) -> bool {
    let mut has_nonzero = false;
    let mut has_transparent = false;
    for y in 0..image.height() {
        for px in image.row(y).as_chunks::<4>().0 {
            let a = px[3];
            if a == 0 && (px[0] != 0 || px[1] != 0 || px[2] != 0) {
                return false;
            }
            if a > 0 {
                has_nonzero = true;
            }
            if a < 255 {
                has_transparent = true;
            }
        }
    }
    has_nonzero && has_transparent
}

/// Computes proportional dimensions so that `max(width, height) <= max_dim` without upscaling.
pub fn scale_dimensions(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let max_dim = max_dim.max(1);
    let longest = width.max(height);
    if longest <= max_dim || longest == 0 {
        return (width, height);
    }
    let scale = f64::from(max_dim) / f64::from(longest);
    if width >= height {
        let h = ((f64::from(height) * scale).round() as u32).clamp(1, max_dim);
        (max_dim, h)
    } else {
        let w = ((f64::from(width) * scale).round() as u32).clamp(1, max_dim);
        (w, max_dim)
    }
}

unsafe fn write_wic_png(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    width: u32,
    height: u32,
    dst_guid: &windows::core::GUID,
) -> Result<Vec<u8>, String> {
    unsafe {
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
        let mut format = *dst_guid;
        frame
            .SetPixelFormat(&mut format)
            .map_err(|e| format!("WIC PNG SetPixelFormat failed: {e}"))?;
        frame
            .WriteSource(source, std::ptr::null())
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
        write_wic_png(&factory, &source, width, height, &dst_guid)
    }
}

/// Encodes a straight-alpha BGRA image (such as one decoded by `decode_png_bgra`) as PNG,
/// preserving alpha when transparent/translucent pixels exist and writing opaque 24-bit RGB
/// otherwise.
pub fn encode_png_straight(image: &Bgra8Image) -> Result<Vec<u8>, String> {
    let _com = ComGuard::init()?;
    let width = image.width();
    let height = image.height();
    let keep_alpha = has_meaningful_alpha(image);
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory unavailable: {e}"))?;
        let (src_guid, dst_guid) = if keep_alpha {
            (GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppBGRA)
        } else {
            (GUID_WICPixelFormat32bppBGR, GUID_WICPixelFormat24bppBGR)
        };
        let bitmap = factory
            .CreateBitmapFromMemory(width, height, &src_guid, image.stride(), image.pixels())
            .map_err(|e| format!("WIC bitmap creation failed: {e}"))?;
        let source = WICConvertBitmapSource(&dst_guid, &bitmap)
            .map_err(|e| format!("WIC pixel conversion failed: {e}"))?;
        write_wic_png(&factory, &source, width, height, &dst_guid)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DownscaleAlpha {
    Opaque,
    Premultiplied,
    Straight,
}

fn downscale_encode_png_with_mode(
    image: &Bgra8Image,
    max_dim: u32,
    mode: DownscaleAlpha,
) -> Result<(Vec<u8>, u32, u32), String> {
    let (out_w, out_h) = scale_dimensions(image.width(), image.height(), max_dim);
    if out_w == image.width() && out_h == image.height() {
        let bytes = match mode {
            DownscaleAlpha::Opaque => encode_png(image, false)?,
            DownscaleAlpha::Premultiplied => encode_png(image, true)?,
            DownscaleAlpha::Straight => encode_png_straight(image)?,
        };
        return Ok((bytes, out_w, out_h));
    }

    let _com = ComGuard::init()?;
    let keep_alpha = mode != DownscaleAlpha::Opaque && has_meaningful_alpha(image);
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| format!("WIC factory unavailable: {e}"))?;
        let (src_guid, dst_guid) = if keep_alpha {
            let src = match mode {
                DownscaleAlpha::Premultiplied => GUID_WICPixelFormat32bppPBGRA,
                DownscaleAlpha::Straight => GUID_WICPixelFormat32bppBGRA,
                DownscaleAlpha::Opaque => unreachable!(),
            };
            (src, GUID_WICPixelFormat32bppBGRA)
        } else {
            (GUID_WICPixelFormat32bppBGR, GUID_WICPixelFormat24bppBGR)
        };
        let bitmap = factory
            .CreateBitmapFromMemory(
                image.width(),
                image.height(),
                &src_guid,
                image.stride(),
                image.pixels(),
            )
            .map_err(|e| format!("WIC bitmap creation failed: {e}"))?;
        let scale_input: IWICBitmapSource = if keep_alpha && mode == DownscaleAlpha::Straight {
            WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &bitmap)
                .map_err(|e| format!("WIC premul conversion failed: {e}"))?
        } else {
            bitmap.into()
        };
        let scaler = factory
            .CreateBitmapScaler()
            .map_err(|e| format!("WIC scaler creation failed: {e}"))?;
        scaler
            .Initialize(&scale_input, out_w, out_h, WICBitmapInterpolationModeFant)
            .map_err(|e| format!("WIC scaler init failed: {e}"))?;
        let source = WICConvertBitmapSource(&dst_guid, &scaler)
            .map_err(|e| format!("WIC pixel conversion failed: {e}"))?;
        let bytes = write_wic_png(&factory, &source, out_w, out_h, &dst_guid)?;
        Ok((bytes, out_w, out_h))
    }
}

/// Proportionally downscales `image` so `max(width, height) <= max_dim` (without upscaling)
/// and encodes it as PNG. When `preserve_premul_alpha` is false, always writes opaque 24-bit RGB
/// (matching `encode_png(image, false)`). Returns `(png_bytes, out_width, out_height)`.
pub fn downscale_encode_png(
    image: &Bgra8Image,
    max_dim: u32,
    preserve_premul_alpha: bool,
) -> Result<(Vec<u8>, u32, u32), String> {
    let mode = if preserve_premul_alpha {
        DownscaleAlpha::Premultiplied
    } else {
        DownscaleAlpha::Opaque
    };
    downscale_encode_png_with_mode(image, max_dim, mode)
}

/// Proportionally downscales a straight-alpha BGRA image (such as a decoded PNG slice) so
/// `max(width, height) <= max_dim` and encodes it as PNG, preserving meaningful alpha when present.
pub fn downscale_encode_png_straight(
    image: &Bgra8Image,
    max_dim: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    downscale_encode_png_with_mode(image, max_dim, DownscaleAlpha::Straight)
}

pub fn decode_png_bgra(bytes: &[u8]) -> Result<Bgra8Image, String> {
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
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_DECODE_PIXELS {
            return Err(format!("Image dimensions {w}x{h} exceed supported limits."));
        }
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)
            .map_err(|e| format!("WIC decode conversion failed: {e}"))?;
        let mut out = Bgra8Image::new_zeroed(w, h).map_err(|e| format!("alloc: {e}"))?;
        source
            .CopyPixels(std::ptr::null(), out.stride(), out.pixels_mut())
            .map_err(|e| format!("WIC CopyPixels failed: {e}"))?;
        Ok(out)
    }
}

pub fn crop_bgra(src: &Bgra8Image, x: u32, y: u32, w: u32, h: u32) -> Result<Bgra8Image, String> {
    if w == 0
        || h == 0
        || x.checked_add(w).is_none_or(|r| r > src.width())
        || y.checked_add(h).is_none_or(|b| b > src.height())
    {
        return Err("Crop rectangle is outside the image bounds.".into());
    }
    let mut dst =
        Bgra8Image::new_zeroed(w, h).map_err(|e| format!("Cannot allocate cropped image: {e}"))?;
    let dst_stride = dst.stride() as usize;
    let row_bytes = (w as usize) * 4;
    let x_bytes = (x as usize) * 4;
    for row in 0..h {
        let s = &src.row(y + row)[x_bytes..x_bytes + row_bytes];
        let dst_off = (row as usize) * dst_stride;
        dst.pixels_mut()[dst_off..dst_off + row_bytes].copy_from_slice(s);
    }
    Ok(dst)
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

    #[test]
    fn scale_dimensions_and_downscale_preserve_aspect_without_upscaling() {
        assert_eq!(scale_dimensions(1920, 1080, 960), (960, 540));
        assert_eq!(scale_dimensions(1000, 2000, 500), (250, 500));
        assert_eq!(scale_dimensions(400, 300, 1000), (400, 300));
        assert_eq!(scale_dimensions(4000, 2, 100), (100, 1));

        let mut img = Bgra8Image::new_zeroed(400, 200).unwrap();
        for p in img.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [20, 120, 220, 255];
        }
        let (bytes, w, h) = downscale_encode_png(&img, 100, false).unwrap();
        assert_eq!((w, h), (100, 50));
        let decoded = decode_png_bgra(&bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (100, 50));
        assert_eq!(&decoded.row(25)[50 * 4..50 * 4 + 4], &[20, 120, 220, 255]);
    }

    #[test]
    fn downscale_opaque_ignores_overhang_alpha_and_rejects_nonzero_rgb_with_zero_alpha() {
        // Overhanging region capture: black zero-alpha border + opaque interior.
        // With preserve_premul_alpha = false, downscale_encode_png must emit opaque 24-bit RGB
        // (matching encode_png(image, false)) both when scaling and when already within max_dim.
        let mut region = Bgra8Image::new_zeroed(40, 20).unwrap();
        for y in 4..16 {
            for x in 4..36 {
                let off = (y as usize) * (region.stride() as usize) + (x as usize) * 4;
                region.pixels_mut()[off..off + 4].copy_from_slice(&[200, 100, 50, 255]);
            }
        }
        assert!(has_meaningful_alpha(&region));
        let (scaled_png, sw, sh) = downscale_encode_png(&region, 20, false).unwrap();
        assert_eq!((sw, sh), (20, 10));
        assert_eq!(scaled_png[25], 2, "opaque downscale must write 24-bit RGB");
        let (same_png, uw, uh) = downscale_encode_png(&region, 100, false).unwrap();
        assert_eq!((uw, uh), (40, 20));
        assert_eq!(
            same_png[25], 2,
            "opaque non-scaled pass-through must write 24-bit RGB"
        );

        // Straight-alpha downscale (e.g. pages from a transparent PNG) preserves alpha.
        let (straight_png, _, _) = downscale_encode_png_straight(&region, 20).unwrap();
        assert_eq!(straight_png[25], 6);

        // Mixed surface where a == 0 pixel carries non-zero RGB (opaque GDI/DXGI surface)
        // must be treated as opaque even when preserve_premul_alpha = true.
        let mut gdi_like = Bgra8Image::new_zeroed(8, 8).unwrap();
        for p in gdi_like.pixels_mut().as_chunks_mut::<4>().0 {
            *p = [40, 80, 120, 255];
        }
        // Place a valid transparent pixel first, then an a == 0 pixel with non-zero RGB later.
        gdi_like.pixels_mut()[0..4].copy_from_slice(&[0, 0, 0, 0]);
        let last = gdi_like.pixels_mut().len() - 4;
        gdi_like.pixels_mut()[last..last + 4].copy_from_slice(&[10, 20, 30, 0]);
        assert!(!has_meaningful_alpha(&gdi_like));
        let encoded = encode_png(&gdi_like, true).unwrap();
        assert_eq!(encoded[25], 2);
        let (down_gdi, _, _) = downscale_encode_png(&gdi_like, 4, true).unwrap();
        assert_eq!(down_gdi[25], 2);
    }
}

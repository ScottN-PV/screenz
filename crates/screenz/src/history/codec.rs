mod strips;

pub trait Blocks: std::borrow::Borrow<screenz_stitch::Rows> {
    fn encode_blocks(self, write: impl FnMut(&[u8]) -> Result<()>) -> Result<()>;
}

impl Blocks for screenz_stitch::Rows {
    fn encode_blocks(self, write: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        self.drain(write)
    }
}
impl Blocks for &screenz_stitch::Rows {
    fn encode_blocks(self, mut write: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
        for y in 0..self.height() {
            write(self.row(y as u32))?;
        }
        Ok(())
    }
}
use crate::Result;
use screenz_core::Bgra8Image;
use windows::{
    Win32::{
        Foundation::HGLOBAL,
        Graphics::Imaging::*,
        System::{
            Com::{StructuredStorage::*, *},
            Variant::VARIANT,
        },
    },
    core::w,
};

pub struct Apartment;
impl Apartment {
    pub fn new(mode: COINIT) -> Result<Self> {
        unsafe {
            CoInitializeEx(None, mode).ok()?;
        }
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpg,
    Bmp,
}

pub struct Codec {
    factory: IWICImagingFactory,
    _apartment: Apartment,
}

impl Codec {
    pub fn new() -> Result<Self> {
        Self::with_mode(COINIT_MULTITHREADED)
    }
    pub fn with_mode(mode: COINIT) -> Result<Self> {
        let apartment = Apartment::new(mode)?;
        let factory =
            unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? };
        Ok(Self {
            factory,
            _apartment: apartment,
        })
    }

    pub fn encode(&self, image: &Bgra8Image, format: Format, thumbnail: bool) -> Result<Vec<u8>> {
        let (mut width, mut height) = (image.width(), image.height());
        let container = match format {
            Format::Png => GUID_ContainerFormatPng,
            Format::Jpg => GUID_ContainerFormatJpeg,
            Format::Bmp => GUID_ContainerFormatBmp,
        };
        unsafe {
            // Desktop Duplication does not define alpha. Encode opaque BGR.
            let bitmap = self.factory.CreateBitmapFromMemory(
                width,
                height,
                &GUID_WICPixelFormat32bppBGR,
                image.stride(),
                image.pixels(),
            )?;
            let source = if thumbnail && (width > 480 || height > 288) {
                let scale = (480. / width as f64).min(288. / height as f64);
                width = ((width as f64 * scale).round() as u32).max(1);
                height = ((height as f64 * scale).round() as u32).max(1);
                let scaler = self.factory.CreateBitmapScaler()?;
                scaler.Initialize(&bitmap, width, height, WICBitmapInterpolationModeFant)?;
                WICConvertBitmapSource(&GUID_WICPixelFormat24bppBGR, &scaler)?
            } else {
                WICConvertBitmapSource(&GUID_WICPixelFormat24bppBGR, &bitmap)?
            };
            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
            let encoder = self.factory.CreateEncoder(&container, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut options) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut options)?;
            let frame = frame.ok_or("no WIC frame")?;
            if format == Format::Jpg {
                let prop = PROPBAG2 {
                    pstrName: windows::core::PWSTR(w!("ImageQuality").as_ptr().cast_mut()),
                    ..Default::default()
                };
                let value = VARIANT::from(0.92f32);
                options
                    .as_ref()
                    .ok_or("missing JPG options")?
                    .Write(1, &prop, &value)?;
            }
            frame.Initialize(options.as_ref())?;
            frame.SetSize(width, height)?;
            let mut pixel_format = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut pixel_format)?;
            frame.WriteSource(&source, std::ptr::null())?;
            frame.Commit()?;
            encoder.Commit()?;
            let mut size = 0;
            stream.Seek(0, STREAM_SEEK_END, Some(&mut size))?;
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            let len = u32::try_from(size)?;
            let mut bytes = vec![0; len as usize];
            let mut read = 0;
            stream
                .Read(bytes.as_mut_ptr().cast(), len, Some(&mut read))
                .ok()?;
            if read != len {
                return Err("short image stream".into());
            }
            Ok(bytes)
        }
    }

    pub fn decode(&self, bytes: &[u8], thumb: bool) -> Result<Bgra8Image> {
        unsafe {
            let stream = self.factory.CreateStream()?;
            stream.InitializeFromMemory(bytes)?;
            let decoder = self.factory.CreateDecoderFromStream(
                &stream,
                std::ptr::null(),
                WICDecodeMetadataCacheOnLoad,
            )?;
            let frame = decoder.GetFrame(0)?;
            let (mut width, mut height) = (0, 0);
            frame.GetSize(&mut width, &mut height)?;
            if u64::from(width) * u64::from(height) > screenz_stitch::MAX_BYTES as u64 / 4
                || (thumb && (width > 480 || height > 288))
            {
                return Err("oversize history image".into());
            }
            let src_fmt = frame.GetPixelFormat().ok();
            let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &frame)?;
            let mut image = Bgra8Image::new_zeroed(width, height)?;
            source.CopyPixels(std::ptr::null(), image.stride(), image.pixels_mut())?;
            if matches!(
                src_fmt,
                Some(fmt)
                    if fmt == GUID_WICPixelFormat24bppBGR
                        || fmt == GUID_WICPixelFormat24bppRGB
                        || fmt == GUID_WICPixelFormat32bppBGR
                        || fmt == GUID_WICPixelFormat32bppRGB
            ) {
                image.mark_opaque();
            } else {
                // Pre-compute and cache alpha presence once at decode time so repeated paints never rescan.
                let _ = image.has_meaningful_alpha();
            }
            Ok(image)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wic_round_trips_opaque_pixels_and_scales_thumbnails() {
        let codec = Codec::new().unwrap();
        let mut image = Bgra8Image::new_zeroed(800, 600).unwrap();
        for px in image.pixels_mut().as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[42, 118, 219, 0]);
        }
        for format in [Format::Png, Format::Bmp, Format::Jpg] {
            let bytes = codec.encode(&image, format, false).unwrap();
            let out = codec.decode(&bytes, false).unwrap();
            assert_eq!((out.width(), out.height()), (800, 600));
            let tolerance = if format == Format::Jpg { 3 } else { 0 };
            assert!(out.pixels().as_chunks::<4>().0.iter().all(|p| {
                p.iter()
                    .zip([42, 118, 219, 255])
                    .all(|(a, b)| a.abs_diff(b) <= tolerance)
            }));
        }
        let small = codec
            .decode(&codec.encode(&image, Format::Png, true).unwrap(), true)
            .unwrap();
        assert_eq!((small.width(), small.height()), (384, 288));
        assert!(codec.decode(&[0; 64], false).is_err());
    }

    #[test]
    fn decodes_32bit_rgba_png_from_cli_window_capture() {
        let codec = Codec::new().unwrap();
        // Build a 4x4 32-bit RGBA PNG with a transparent corner via WIC, as screenz-cli does.
        let mut pixels = vec![0u8; 4 * 4 * 4];
        for px in pixels.as_chunks_mut::<4>().0 {
            *px = [210, 140, 30, 255];
        }
        pixels[0..4].copy_from_slice(&[0, 0, 0, 0]);
        let rgba_png = unsafe {
            let bitmap = codec
                .factory
                .CreateBitmapFromMemory(4, 4, &GUID_WICPixelFormat32bppBGRA, 16, &pixels)
                .unwrap();
            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).unwrap();
            let encoder = codec
                .factory
                .CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())
                .unwrap();
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .unwrap();
            let (mut frame, mut opts) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut opts).unwrap();
            let frame = frame.unwrap();
            frame.Initialize(opts.as_ref()).unwrap();
            frame.SetSize(4, 4).unwrap();
            let mut fmt = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut fmt).unwrap();
            frame.WriteSource(&bitmap, std::ptr::null()).unwrap();
            frame.Commit().unwrap();
            encoder.Commit().unwrap();
            let mut size = 0u64;
            stream.Seek(0, STREAM_SEEK_END, Some(&mut size)).unwrap();
            stream.Seek(0, STREAM_SEEK_SET, None).unwrap();
            let mut out = vec![0u8; size as usize];
            let mut read = 0;
            stream
                .Read(out.as_mut_ptr().cast(), out.len() as u32, Some(&mut read))
                .ok()
                .unwrap();
            out
        };
        assert_eq!(rgba_png[25], 6);
        let decoded = codec.decode(&rgba_png, false).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (4, 4));
        assert_eq!(&decoded.row(0)[0..4], &[0, 0, 0, 0]);
        assert_eq!(&decoded.row(1)[4..8], &[210, 140, 30, 255]);
    }
}

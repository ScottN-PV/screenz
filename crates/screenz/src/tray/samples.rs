//! Render the same pixels that go to CreateIconIndirect, without shell scaling.
use super::pixel;
use crate::{
    Result,
    history::codec::{Codec, Format},
    library::{layout::Area, paint::Surface},
};
use windows::{
    Win32::{
        Foundation::GENERIC_WRITE,
        Graphics::{Gdi::DT_CENTER, Imaging::*},
        System::Com::*,
    },
    core::HSTRING,
};

#[test]
#[ignore = "regenerate the four native tray icons and the light/dark comparison"]
fn render_tray_icons() -> Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    let codec = Codec::new()?;
    let mut sheet = Surface::new(1216, 720)?;
    let sizes = [16, 20, 24, 32];
    let themes = [(0xf3f5f8, 0x25384d), (0x202228, 0xe7edf7)];
    for (row, (bg, fg)) in themes.into_iter().enumerate() {
        let y = row as i32 * 360;
        sheet.fill(Area::new(0, y, 1216, 360), bg, 0);
        for (i, n) in sizes.into_iter().enumerate() {
            sheet.text(
                Area::new(i as i32 * 304 + 20, y + 292, 304, 48),
                &format!("{n} px"),
                18,
                fg,
                550,
                DT_CENTER,
            );
        }
    }
    let mut preview = sheet.snapshot()?;
    for (i, n) in sizes.into_iter().enumerate() {
        let mut bytes = Vec::new();
        for y in 0..n {
            for x in 0..n {
                let rgba = pixel(n, x, y);
                bytes.extend_from_slice(&rgba.to_le_bytes());
                if rgba == 0 {
                    continue;
                }
                for row in [0, 360] {
                    for (zoom, cx, cy) in [(8, 152, 156), (1, 118, 316)] {
                        let left = i as i32 * 304 + cx + (x - n / 2) * zoom;
                        let top = row + cy + (y - n / 2) * zoom;
                        for dy in 0..zoom {
                            let pos = (((top + dy) * 1216 + left) * 4) as usize;
                            for out in preview.pixels_mut()[pos..pos + 4 * zoom as usize]
                                .as_chunks_mut::<4>()
                                .0
                            {
                                *out = super::composite(rgba, *out);
                            }
                        }
                    }
                }
            }
        }
        let file = dir.join(format!("tray-{n}.png"));
        // The capture encoder deliberately strips alpha. Icons need transparent corners.
        unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let stream = factory.CreateStream()?;
            stream.InitializeFromFilename(&HSTRING::from(file.as_path()), GENERIC_WRITE.0)?;
            let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
            let (mut frame, mut props) = (None, None);
            encoder.CreateNewFrame(&mut frame, &mut props)?;
            let frame = frame.ok_or("missing icon frame")?;
            frame.Initialize(props.as_ref())?;
            frame.SetSize(n as u32, n as u32)?;
            let mut format = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut format)?;
            assert_eq!(format, GUID_WICPixelFormat32bppBGRA);
            frame.WritePixels(n as u32, n as u32 * 4, &bytes)?;
            frame.Commit()?;
            encoder.Commit()?;
        }
        assert_eq!(codec.decode(&std::fs::read(file)?, false)?.pixels(), bytes);
    }
    std::fs::write(
        dir.join("tray-icons-8x.png"),
        codec.encode(&preview, Format::Png, false)?,
    )?;
    Ok(())
}

#[test]
#[ignore = "render badged tray icons with amber update dot on light and dark backgrounds"]
fn render_update_tray_icons() -> Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    let codec = Codec::new()?;
    let mut sheet = Surface::new(1216, 720)?;
    let sizes = [16, 20, 24, 32];
    let themes = [(0xf3f5f8, 0x25384d), (0x202228, 0xe7edf7)];
    for (row, (bg, fg)) in themes.into_iter().enumerate() {
        let y = row as i32 * 360;
        sheet.fill(Area::new(0, y, 1216, 360), bg, 0);
        for (i, n) in sizes.into_iter().enumerate() {
            sheet.text(
                Area::new(i as i32 * 304 + 20, y + 292, 304, 48),
                &format!("{n} px"),
                18,
                fg,
                550,
                DT_CENTER,
            );
        }
    }
    let mut preview = sheet.snapshot()?;
    for (i, n) in sizes.into_iter().enumerate() {
        for y in 0..n {
            for x in 0..n {
                let rgba = super::badged(n, x, y);
                if rgba == 0 {
                    continue;
                }
                for row in [0, 360] {
                    for (zoom, cx, cy) in [(8, 152, 156), (1, 118, 316)] {
                        let left = i as i32 * 304 + cx + (x - n / 2) * zoom;
                        let top = row + cy + (y - n / 2) * zoom;
                        for dy in 0..zoom {
                            let pos = (((top + dy) * 1216 + left) * 4) as usize;
                            for out in preview.pixels_mut()[pos..pos + 4 * zoom as usize]
                                .as_chunks_mut::<4>()
                                .0
                            {
                                *out = super::composite(rgba, *out);
                            }
                        }
                    }
                }
            }
        }
    }
    std::fs::write(
        dir.join("update-tray-icon.png"),
        codec.encode(&preview, Format::Png, false)?,
    )?;
    Ok(())
}

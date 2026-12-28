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
        Graphics::{
            Gdi::{DT_CENTER, DT_LEFT},
            Imaging::*,
        },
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

#[test]
#[ignore = "render tray icon on dark (#1c1c1c) and light (#f3f5f8) taskbar strips at 100-200%"]
fn render_taskbar_strip_samples() -> Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    let codec = Codec::new()?;
    let w = 1120i32;
    let h = 520i32;
    let mut sheet = Surface::new(w, h)?;
    let scales = [(100, 16), (125, 20), (150, 24), (200, 32)];
    let col_w = w / 4;

    // Top half: light taskbar strip (#f3f5f8); bottom half: dark taskbar strip (#1c1c1c).
    let themes = [
        (
            0,
            0xf3f5f8u32,
            0xd8dee6u32,
            0x25384du32,
            "Light taskbar (#f3f5f8)",
        ),
        (
            260,
            0x1c1c1cu32,
            0x303030u32,
            0xe7edf7u32,
            "Dark taskbar (#1c1c1c)",
        ),
    ];

    for (top, bg, line, fg, heading) in themes {
        sheet.fill(Area::new(0, top, w, 260), bg, 0);
        sheet.fill(Area::new(0, top, w, 1), line, 0);
        sheet.text(
            Area::new(20, top + 12, w - 40, 24),
            heading,
            15,
            fg,
            600,
            DT_LEFT,
        );
        for (i, (pct, n)) in scales.into_iter().enumerate() {
            let col_x = i as i32 * col_w;
            // Realistic taskbar strip slot behind the native 1x icons.
            let strip_y = top + 178;
            let strip_h = (n + 24).max(48);
            sheet.fill(Area::new(col_x + 16, strip_y, col_w - 32, strip_h), bg, 0);
            sheet.fill(Area::new(col_x + 16, strip_y, col_w - 32, 1), line, 0);
            sheet.text(
                Area::new(col_x, top + 234, col_w, 22),
                &format!("{pct}% ({n} px)"),
                14,
                fg,
                550,
                DT_CENTER,
            );
        }
    }

    let mut preview = sheet.snapshot()?;
    for (i, (_, n)) in scales.into_iter().enumerate() {
        let col_x = i as i32 * col_w;
        let zoom = (96 / n).clamp(3, 6);
        for row_top in [0, 260] {
            let strip_y = row_top + 178;
            let strip_h = (n + 24).max(48);
            let native_cy = strip_y + strip_h / 2;
            let zoom_cy = row_top + 106;
            for (source_idx, source) in [pixel as fn(i32, i32, i32) -> u32, super::badged]
                .into_iter()
                .enumerate()
            {
                let cx = if source_idx == 0 {
                    col_x + col_w / 2 - 64
                } else {
                    col_x + col_w / 2 + 64
                };
                let ncx = if source_idx == 0 {
                    col_x + col_w / 2 - (n / 2 + 16)
                } else {
                    col_x + col_w / 2 + (n / 2 + 16)
                };
                for y in 0..n {
                    for x in 0..n {
                        let rgba = source(n, x, y);
                        if rgba == 0 {
                            continue;
                        }
                        for (z, ox, oy) in [(zoom, cx, zoom_cy), (1, ncx, native_cy)] {
                            let left = ox + (x - n / 2) * z;
                            let top = oy + (y - n / 2) * z;
                            for dy in 0..z {
                                let pos = (((top + dy) * w + left) * 4) as usize;
                                for out in preview.pixels_mut()[pos..pos + 4 * z as usize]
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
    }

    std::fs::write(
        dir.join("tray-taskbar-strip.png"),
        codec.encode(&preview, Format::Png, false)?,
    )?;
    Ok(())
}

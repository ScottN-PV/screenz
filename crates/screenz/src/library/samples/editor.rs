use super::*;
use crate::geometry::scaled;
use crate::library::editor::{bar::Button, *};
fn example(width: i32, height: i32, dpi: u32, tall: bool) -> View {
    let image = if !tall {
        sample(0)
    } else {
        let mut t = Surface::new(780, 3480).unwrap();
        t.fill(Area::new(0, 0, 780, 3480), 0xf5f7fb, 0);
        t.text(
            Area::new(40, 12, 700, 72),
            "Project timeline",
            38,
            0x122b45,
            700,
            DT_LEFT,
        );
        for n in 0..22 {
            let y = 96 + n * 151;
            t.fill(Area::new(36, y, 708, 135), 0xffffff, 14);
            let color = [0x2f6fe4, 0x0fa3a3, 0xee7343][n as usize % 3];
            t.fill(Area::new(58, y + 30, 60, 60), color, 30);
            t.text(
                Area::new(140, y + 15, 545, 50),
                &format!("Milestone {:02}", n + 1),
                28,
                0x122b45,
                600,
                DT_LEFT,
            );
            for i in 0..2 {
                t.fill(
                    Area::new(140, y + 74 + 24 * i, 525 - 100 * i, 10),
                    0xc9d8e5,
                    4,
                );
            }
        }
        t.pixels()
    };
    let key = Key {
        ticks: utc_now(),
        width: image.width(),
        height: image.height(),
    };
    let mut v = View::default();
    v.grid.layout(width, height, dpi);
    v.grid.update(vec![key]);
    v.grid.items[0].time = "3:45 PM".to_owned();
    let mut e = Editor::new(key, Doc::default());
    let mark = |kind, a, b, color, width| Mark::new(kind, a, b, Style { color, width });
    let doc = if !tall {
        let mut t = mark(Tool::Text, (703, 314), (933, 365), 2, 1);
        t.text = "December peak".into();
        render::fit_text(&mut t, e.region(), true).unwrap();
        Doc(vec![
            mark(Tool::Box, (918, 118), (1240, 277), 0, 1),
            mark(Tool::Blur, (274, 184), (453, 244), 0, 2),
            t,
            mark(Tool::Arrow, (951, 340), (1149, 377), 0, 2),
        ])
    } else {
        Doc(vec![
            mark(Tool::Box, (34, 397), (744, 532), 0, 2),
            mark(Tool::Blur, (140, 1281), (550, 1329), 0, 1),
            mark(Tool::Arrow, (705, 1440), (390, 1508), 0, 2),
        ])
    };
    e.changes.apply(doc.clone());
    e.choose(Tool::Arrow);
    e.style = Style { color: 0, width: 1 };
    v.canvas = Some(Canvas::default());
    v.large = Some((key, Some(std::sync::Arc::new(image))));
    v.docs.insert(
        key,
        Loaded {
            doc,
            ..Default::default()
        },
    );
    v.editor = Some(e);
    v
}
#[test]
#[ignore = "synthetic offscreen editor examples"]
fn render_editor() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    fs::create_dir_all(&dir).unwrap();
    let codec = Codec::new().unwrap();
    for (name, dpi, w, h) in [
        ("top-bar-100", 96, 1240, 740),
        ("top-bar", 120, 1240, 740),
        ("top-bar-150", 144, 1240, 740),
        ("narrow", 144, 584, 480),
        ("popup-100", 96, 1080, 740),
        ("popup", 120, 1080, 740),
        ("popup-150", 144, 1080, 740),
        ("tall", 120, 1040, 750),
        ("crop", 120, 1080, 740),
        ("grid", 120, 1040, 700),
        ("compact-100", 96, 910, 600),
        ("compact", 120, 910, 600),
        ("compact-150", 144, 910, 600),
        ("color-panel", 144, 1080, 740),
    ] {
        let w = scaled(w, dpi);
        let h = scaled(h, dpi);
        let mut v = example(w, h, dpi, name == "tall");
        let e = v.editor.as_mut().unwrap();
        match name {
            "popup-100" | "popup" | "popup-150" => e.button(Button::Palette),
            "color-panel" => {
                e.last_picked = Some([47, 111, 228]);
                e.color_panel = Some(crate::library::picker::ColorPanel::new(
                    [47, 111, 228],
                    true,
                ));
            }
            "crop" => {
                e.choose(Tool::Crop);
                e.draft = Some(Mark::new(Tool::Crop, (244, 99), (1253, 695), e.style));
            }
            "grid" => {
                let k = e.key;
                let thumb = render::Render::new(v.full().unwrap(), &v.docs[&k].doc)
                    .unwrap()
                    .thumbnail()
                    .unwrap();
                v.thumbs.insert(k, Some(thumb));
                v.canvas = None;
                let mut keys = vec![k];
                for n in 1..8 {
                    let img = sample(n);
                    let key = Key {
                        ticks: k.ticks - n as u64 * 3000000000,
                        width: img.width(),
                        height: img.height(),
                    };
                    let small = render::Render::new(&img, &Doc::default())
                        .unwrap()
                        .thumbnail()
                        .unwrap();
                    v.thumbs.insert(key, Some(small));
                    keys.push(key)
                }
                v.grid.update(keys);
            }
            "compact-100" | "compact" | "compact-150" => e.hot = Some(Button::Tool(Tool::Arrow)),
            _ => {}
        }
        let mut s = Surface::new(w, h).unwrap();
        s.draw(&v);
        fs::write(
            dir.join(format!("editor-{name}.png")),
            codec.encode(&s.pixels(), Format::Png, false).unwrap(),
        )
        .unwrap();
    }

    // Render editor-picker.png (round 9x9 magnifier composited over synthetic sample).
    {
        let bg = sample(0);
        let dpi = 144u32;
        // Point on the top-left corner of the blue Jan bar (#2F6FE4 meeting #FFFFFF).
        let ptr = (310i32, 523i32);
        let desktop = crate::library::picker::FrozenDesktop {
            displays: vec![crate::library::picker::FrozenDisplay {
                bounds: screenz_core::Rect::new(0, 0, bg.width(), bg.height()),
                dpi,
                image: bg.clone(),
            }],
        };
        let (mag, metrics) =
            crate::library::picker::paint_magnifier(&desktop, ptr, dpi, false).unwrap();
        let (mx, my) = crate::library::picker::magnifier_position(
            ptr,
            metrics,
            screenz_core::Rect::new(0, 0, bg.width(), bg.height()),
            dpi,
        );
        let mut out = bg;
        let mag_raw = mag.snapshot().unwrap();
        let ow = out.width() as i32;
        let oh = out.height() as i32;
        // Draw a high-contrast outlined crosshair at the pointer position (IDC_CROSS look).
        let set_px = |img: &mut Bgra8Image, x: i32, y: i32, bgr: [u8; 4]| {
            if (0..ow).contains(&x) && (0..oh).contains(&y) {
                let i = ((y * ow + x) * 4) as usize;
                img.pixels_mut()[i..i + 4].copy_from_slice(&bgr);
            }
        };
        for d in -11i32..=11 {
            if d.abs() < 2 {
                continue;
            }
            for o in -1..=1 {
                set_px(&mut out, ptr.0 + d, ptr.1 + o, [0x14, 0x1e, 0x2a, 255]);
                set_px(&mut out, ptr.0 + o, ptr.1 + d, [0x14, 0x1e, 0x2a, 255]);
            }
        }
        for d in -10i32..=10 {
            if d.abs() < 2 {
                continue;
            }
            set_px(&mut out, ptr.0 + d, ptr.1, [0xff, 0xff, 0xff, 255]);
            set_px(&mut out, ptr.0, ptr.1 + d, [0xff, 0xff, 0xff, 255]);
        }
        // Alpha-blend premultiplied magnifier onto the synthetic background.
        for y in 0..mag.h {
            let dy = my + y;
            if !(0..oh).contains(&dy) {
                continue;
            }
            for x in 0..mag.w {
                let dx = mx + x;
                if !(0..ow).contains(&dx) {
                    continue;
                }
                let si = ((y * mag.w + x) * 4) as usize;
                let sa = mag_raw.pixels()[si + 3] as u32;
                if sa == 0 {
                    continue;
                }
                let di = ((dy * ow + dx) * 4) as usize;
                let inv = 255 - sa;
                for c in 0..3 {
                    let s_ch = mag_raw.pixels()[si + c] as u32;
                    let d_ch = out.pixels()[di + c] as u32;
                    out.pixels_mut()[di + c] = (s_ch + (d_ch * inv + 127) / 255).min(255) as u8;
                }
                out.pixels_mut()[di + 3] = 255;
            }
        }
        fs::write(
            dir.join("editor-picker.png"),
            codec.encode(&out, Format::Png, false).unwrap(),
        )
        .unwrap();
    }

    // Render editor-scales-4x.png (top bar parts at 100, 125, 150, 175, 200%, 4x nearest).
    {
        let scales = [
            ("100%", 96u32),
            ("125%", 120),
            ("150%", 144),
            ("175%", 168),
            ("200%", 192),
        ];
        let mut crops = Vec::new();
        for (label, dpi) in scales {
            let w = scaled(1080, dpi);
            let h = scaled(360, dpi);
            let mut v = example(w, h, dpi, false);
            if let Some(e) = &mut v.editor {
                e.choose(Tool::Arrow);
            }
            let mut s = Surface::new(w, h).unwrap();
            s.draw(&v);
            let bar = bar::Bar::new(&v.grid);
            let x0 = (bar.tools[0].x - scaled(6, dpi)).max(0);
            let x1 = (bar.tools[9].right() + scaled(6, dpi)).min(w);
            let y0 = (bar.tools[0].y - scaled(6, dpi)).max(0);
            let y1 = (bar.tools[0].bottom() + scaled(6, dpi)).min(h);
            let cw = x1 - x0;
            let ch = y1 - y0;
            let raw = s.pixels();
            let mut scaled4 = Bgra8Image::new_zeroed((cw * 4) as u32, (ch * 4) as u32).unwrap();
            for y in 0..ch {
                for x in 0..cw {
                    let si = (((y0 + y) * w + (x0 + x)) * 4) as usize;
                    let px = &raw.pixels()[si..si + 4];
                    for dy in 0..4 {
                        for dx in 0..4 {
                            let di = (((y * 4 + dy) * (cw * 4) + (x * 4 + dx)) * 4) as usize;
                            scaled4.pixels_mut()[di..di + 4].copy_from_slice(px);
                        }
                    }
                }
            }
            crops.push((label, scaled4));
        }
        let max_w = crops.iter().map(|(_, i)| i.width() as i32).max().unwrap();
        let pad = 20;
        let label_w = 96;
        let sheet_w = pad * 2 + label_w + max_w;
        let sheet_h = pad
            + crops
                .iter()
                .map(|(_, i)| i.height() as i32 + pad)
                .sum::<i32>();
        let mut sheet = Surface::new(sheet_w, sheet_h).unwrap();
        sheet.fill(Area::new(0, 0, sheet_w, sheet_h), 0x0b1929, 0);
        let mut y = pad;
        for (label, img) in &crops {
            sheet.text(
                Area::new(pad, y, label_w - 12, img.height() as i32),
                label,
                22,
                0xf2f7ff,
                600,
                DT_LEFT,
            );
            sheet.image(
                Area::new(pad + label_w, y, img.width() as i32, img.height() as i32),
                img,
            );
            y += img.height() as i32 + pad;
        }
        fs::write(
            dir.join("editor-scales-4x.png"),
            codec.encode(&sheet.pixels(), Format::Png, false).unwrap(),
        )
        .unwrap();
    }

    // Render button-states.png (all 6 button states rendered with real paint code).
    {
        let dpi = 144u32;
        let d = |n| scaled(n, dpi);
        let states = [
            "Normal",
            "Hover",
            "Pressed",
            "Selected",
            "Disabled",
            "Focus ring",
        ];
        let col_w = d(124);
        let sheet_w = d(32) + col_w * states.len() as i32;
        let sheet_h = d(216);
        let mut sheet = Surface::new(sheet_w, sheet_h).unwrap();
        sheet.fill(Area::new(0, 0, sheet_w, sheet_h), 0x0f2238, 0);
        sheet.text(
            Area::new(d(20), d(12), sheet_w - d(40), d(28)),
            "Button states (150% DPI, real paint routines)",
            d(15),
            0xf2f7ff,
            600,
            DT_LEFT,
        );
        for (idx, title) in states.iter().enumerate() {
            let cx = d(16) + idx as i32 * col_w;
            sheet.text(
                Area::new(cx, d(46), col_w, d(24)),
                title,
                d(13),
                0xa1b6cd,
                500,
                DT_CENTER,
            );
            // Row 1: Tool button (40x40, radius 8) rendered from a real View + Bar.
            let w = scaled(1080, dpi);
            let h = scaled(360, dpi);
            let mut v = example(w, h, dpi, false);
            let target_btn = if idx == 4 {
                Button::Redo
            } else {
                Button::Tool(Tool::Arrow)
            };
            if let Some(e) = &mut v.editor {
                e.choose(if idx == 3 { Tool::Arrow } else { Tool::Select });
                e.hot = (idx == 1).then_some(target_btn);
                e.pressed = (idx == 2).then_some(target_btn);
                e.focus = (idx == 5).then_some(target_btn);
            }
            let mut s = Surface::new(w, h).unwrap();
            s.draw(&v);
            let br = bar::Bar::new(&v.grid).tools[if idx == 4 { 9 } else { 2 }].inset(-d(4));
            let raw = s.pixels();
            let mut crop = Bgra8Image::new_zeroed(br.w as u32, br.h as u32).unwrap();
            for y in 0..br.h {
                for x in 0..br.w {
                    let si = (((br.y + y) * w + (br.x + x)) * 4) as usize;
                    let di = ((y * br.w + x) * 4) as usize;
                    crop.pixels_mut()[di..di + 4].copy_from_slice(&raw.pixels()[si..si + 4]);
                }
            }
            let bx = cx + (col_w - br.w) / 2;
            sheet.image(Area::new(bx, d(76), br.w, br.h), &crop);

            // Row 2: Secondary action button ("Save as" / "Copy" primary for Selected) rendered from real View + Grid.
            let mut v2 = example(w, h, dpi, false);
            let act = if idx == 3 {
                crate::library::layout::Action::Copy
            } else {
                crate::library::layout::Action::Save
            };
            v2.button = (idx == 1).then_some(act);
            v2.pressed = (idx == 2).then_some(act);
            v2.focus = (idx == 5).then_some(act);
            let act_r = v2
                .grid
                .buttons(true)
                .into_iter()
                .find(|(a, _)| *a == act)
                .map(|(_, r)| r)
                .unwrap();
            let cr = act_r.inset(-d(4));
            let mut s2 = Surface::new(w, h).unwrap();
            if idx == 4 {
                // Render a disabled text+icon action button using the exact disabled palette.
                s2.fill(Area::new(0, 0, w, h), 0x0f2238, 0);
                s2.fill(act_r, 0x162c44, d(8));
                let icon_sz = d(20);
                s2.icon(
                    Area::new(act_r.x + d(12), act_r.y, icon_sz, act_r.h),
                    crate::shapes::Icon::Save,
                    icon_sz,
                    dpi,
                    crate::library::paint::DISABLED_INK,
                );
                s2.text(
                    Area::new(
                        act_r.x + d(12) + icon_sz + d(8),
                        act_r.y,
                        act_r.w - d(24) - icon_sz - d(8),
                        act_r.h,
                    ),
                    "Save as",
                    d(14),
                    crate::library::paint::DISABLED_INK,
                    600,
                    DT_LEFT,
                );
            } else {
                s2.draw(&v2);
            }
            let raw2 = s2.pixels();
            let mut crop2 = Bgra8Image::new_zeroed(cr.w as u32, cr.h as u32).unwrap();
            for y in 0..cr.h {
                for x in 0..cr.w {
                    let si = (((cr.y + y) * w + (cr.x + x)) * 4) as usize;
                    let di = ((y * cr.w + x) * 4) as usize;
                    crop2.pixels_mut()[di..di + 4].copy_from_slice(&raw2.pixels()[si..si + 4]);
                }
            }
            let ax = cx + (col_w - cr.w) / 2;
            sheet.image(Area::new(ax, d(144), cr.w, cr.h), &crop2);
        }
        fs::write(
            dir.join("button-states.png"),
            codec.encode(&sheet.pixels(), Format::Png, false).unwrap(),
        )
        .unwrap();
    }
}

#[test]
#[ignore = "offscreen 2560 x 1600 drag timings"]
fn measure_editor_drag() {
    for tool in [Tool::Box, Tool::Blur, Tool::Arrow, Tool::Text, Tool::Crop] {
        let mut v = example(2560, 1600, 144, false);
        let mut frame = Surface::new(2560, 1600).unwrap();
        let area = v.canvas_area();
        let e = v.editor.as_mut().unwrap();
        let map = e.map(v.canvas.as_ref().unwrap(), area);
        e.choose(tool);
        e.press(map, map.screen((80, 80)), 8, false);
        frame.draw(&v);
        let mut times = Vec::new();
        for i in 0..160 {
            let start = std::time::Instant::now();
            v.editor
                .as_mut()
                .unwrap()
                .motion(map, map.screen((650 + i * 3, 380 + i)));
            frame.draw(&v);
            unsafe { GdiFlush().ok().unwrap() };
            times.push(start.elapsed().as_micros());
        }
        times.sort();
        println!(
            "{tool:?} 2560 x 1600 drag in us: median {} p95 {} max {}",
            times[80], times[151], times[159]
        );
    }
}

#[test]
fn delete_twice_keeps_capture() {
    check_delete_after_mark(false);
}

#[test]
fn grid_delete_after_mark() {
    check_delete_after_mark(true);
}

fn check_delete_after_mark(back: bool) {
    use crate::library::{Command, Loader, Session, layout::Action};
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE;
    let temp = Temp::new();
    let mut s = Session {
        last_mark_delete: None,
        view: example(1200, 850, 120, false),
        folder: std::sync::Arc::new(crate::library::Folder::open(&temp.0).unwrap()),
        hwnd: Default::default(),
        actions: Default::default(),
        shared: Default::default(),
        loader: Loader::new(temp.0.clone(), Default::default()).unwrap(),
        last: Default::default(),
    };
    let ed = s.view.editor.as_mut().unwrap();
    ed.choose(Tool::Select);
    ed.selected = Some(0);
    let count = ed.changes.doc.0.len();
    assert!(s.key(VK_DELETE, false).unwrap());
    assert_eq!(
        s.view.editor.as_ref().unwrap().changes.doc.0.len(),
        count - 1
    );
    if back {
        s.action(Action::Back).unwrap();
        assert!(s.view.canvas.is_none());
        s.view.editor = None;
    }
    assert!(s.key(VK_DELETE, false).unwrap());
    assert!(s.actions.command.is_none());
    s.last_mark_delete = Some(std::time::Instant::now() - Duration::from_secs(1));
    assert!(s.key(VK_DELETE, false).unwrap());
    assert!(matches!(s.actions.command, Some(Command::Delete(k)) if Some(k) == s.view.grid.key()));
}

#[test]
fn edit_grid_reset_undo_reopen_and_export_keep_one_revision() {
    use crate::library::{Actions, Loader, Session, actions, layout::Action};
    use std::sync::Arc;
    use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;
    let dir = Temp::new();
    let path = dir.0.join("history");
    let folder = Arc::new(crate::library::Folder::open(&path).unwrap());
    let codec = Codec::with_mode(COINIT_APARTMENTTHREADED).unwrap();
    let mut v = example(1200, 850, 120, false);
    let k = v.grid.key().unwrap();
    let image = v.full().unwrap();
    let original = codec.encode(image, Format::Png, false).unwrap();
    fs::write(folder.path(k, false), &original).unwrap();
    fs::write(folder.path(k, true), b"obsolete").unwrap();
    let doc = v.docs[&k].doc.clone();
    let render = render::Render::new(image, &doc).unwrap();
    let expected = render.thumbnail().unwrap();
    v.docs.insert(k, Loaded::default());
    let mut s = Session {
        last_mark_delete: None,
        view: v,
        folder: folder.clone(),
        hwnd: Default::default(),
        actions: Actions::default(),
        shared: Arc::default(),
        loader: Loader::new(path, Default::default()).unwrap(),
        last: dir.0.clone(),
    };
    s.persist().unwrap();
    s.drain_edits().unwrap();
    assert_eq!(load(&folder, k).doc, doc);
    let encoded = folder.read(k, true).unwrap();
    assert!(load(&folder, k).matches_thumbnail(&encoded));
    let target = dir.0.join("edited.png");
    s.view.canvas = None;
    s.view.thumbs.insert(k, None);
    s.view.sync(&mut s.loader, &s.shared, &s.folder);
    s.menu_action(k, Action::Reset).unwrap();
    s.drain_edits().unwrap();
    let stale = load(&folder, k);
    assert!(stale.doc.0.is_empty());
    assert!(!folder.path(k, true).exists());
    s.view.editor.as_mut().unwrap().undo(false);
    s.persist().unwrap();
    s.drain_edits().unwrap();
    cache_preview(&folder, k, &stale, b"old preview").unwrap();
    assert!(!folder.path(k, true).exists());
    assert_eq!(load(&folder, k).doc, doc);
    s.view.sync(&mut s.loader, &s.shared, &s.folder);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !s.view.receive(&s.loader) {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(s.view.thumbs[&k].as_ref().unwrap().pixels() == expected.pixels());
    let new = folder.read(k, true).unwrap();
    assert!(load(&folder, k).matches_thumbnail(&new));
    let source = actions::Source::current(&View::default(), &folder, k).unwrap();
    actions::save(&folder, k, &target, Format::Png, source).unwrap();
    let exported = codec.decode(&fs::read(target).unwrap(), false).unwrap();
    let projected = render::Render::new(&exported, &Doc::default())
        .unwrap()
        .thumbnail()
        .unwrap();
    assert!(expected.pixels() == projected.pixels());
    assert!(folder.read(k, false).unwrap() == original);
}

#[test]
fn partial_crop_redraw_matches_a_new_surface_after_each_drag_direction() {
    let mut v = example(840, 540, 120, false);
    let area = v.canvas_area();
    let e = v.editor.as_mut().unwrap();
    let map = e.map(v.canvas.as_ref().unwrap(), area);
    e.choose(Tool::Crop);
    e.press(map, map.screen((330, 200)), 8, false);
    let mut drawn = Surface::new(840, 540).unwrap();
    drawn.draw(&v);
    for point in [(702, 351), (710, 412), (274, 180), (1210, 642), (360, 240)] {
        v.editor.as_mut().unwrap().motion(map, map.screen(point));
        drawn.draw(&v);
        let mut full = Surface::new(840, 540).unwrap();
        full.draw(&v);
        assert!(drawn.pixels().pixels() == full.pixels().pixels());
    }
}

#[test]
fn crop_header_and_palette_layout() {
    let mut v = example(1120, 790, 120, false);
    let mut frame = Surface::new(1120, 790).unwrap();
    let area = v.canvas_area();
    let ed = v.editor.as_mut().unwrap();
    ed.choose(Tool::Crop);
    let map = ed.map(v.canvas.as_ref().unwrap(), area);
    ed.press(map, map.screen((120, 130)), 6, false);
    frame.draw(&v);
    let before = frame.pixels();
    v.editor
        .as_mut()
        .unwrap()
        .motion(map, map.screen((860, 510)));
    frame.draw(&v);
    let after = frame.pixels();
    assert!((14..73).any(|y| before.row(y) != after.row(y)));
    let e = v.editor.as_mut().unwrap();
    e.cancel_drag();
    e.choose(Tool::Arrow);
    e.button(Button::Palette);
    frame.draw(&v);
    let palette = frame.pixels();
    let bar = bar::Bar::new(&v.grid);
    for area in &bar.choices[..5] {
        let row = palette.row((area.y + area.h / 2) as u32);
        let start = area.x as usize * 4;
        let end = (area.x + area.w / 2) as usize * 4;
        assert!(
            row[start..end]
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[..3].iter().all(|&c| c >= 130))
        );
    }
}

#[test]
fn focus_clears_on_view_change_and_navigation_and_blocks_damaged_edit() {
    use crate::library::{Actions, Loader, Session, layout::Action};
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_RIGHT, VK_SPACE};
    let temp = Temp::new();
    let mut v = example(1080, 740, 120, false);
    let k1 = v.grid.items[0].key;
    let k2 = Key {
        ticks: k1.ticks - 10_000_000,
        width: 1280,
        height: 720,
    };
    v.grid.update(vec![k1, k2]);
    let mut s = Session {
        last_mark_delete: None,
        view: v,
        folder: std::sync::Arc::new(crate::library::Folder::open(&temp.0).unwrap()),
        hwnd: Default::default(),
        actions: Actions::default(),
        shared: Default::default(),
        loader: Loader::new(temp.0.clone(), Default::default()).unwrap(),
        last: Default::default(),
    };

    // Focus Delete in single view, press Esc (returns to grid), press Right, press Enter:
    // Enter must open the selected capture instead of triggering Delete!
    s.view.editor.as_mut().unwrap().choose(Tool::Select);
    s.view.focus = Some(Action::Delete);
    assert!(s.key(VK_ESCAPE, false).unwrap());
    assert!(s.view.canvas.is_none());
    assert_eq!(s.view.focus, None);
    assert!(s.key(VK_RIGHT, false).unwrap());
    assert_eq!(s.view.grid.selected, 1);
    assert_eq!(s.view.focus, None);
    assert!(s.key(VK_RETURN, false).unwrap());
    assert!(s.view.canvas.is_some());
    assert!(s.actions.command.is_none());

    // Arrow key in grid clears any focused action before Enter.
    s.action(Action::Back).unwrap();
    assert_eq!(s.view.focus, None);
    s.view.focus = Some(Action::Delete);
    assert!(s.key(VK_RIGHT, false).unwrap());
    assert_eq!(s.view.focus, None);

    // On a damaged doc, activating a focused edit tool via keyboard shows the read-only notice
    // and does not change the active tool.
    s.view.canvas = Some(Canvas::default());
    s.view.grid.select(0);
    s.view.docs.get_mut(&k1).unwrap().damaged = true;
    s.view.editor.as_mut().unwrap().choose(Tool::Select);
    s.view.editor.as_mut().unwrap().focus = Some(Button::Tool(Tool::Arrow));
    assert!(s.key(VK_SPACE, false).unwrap());
    assert_eq!(s.view.editor.as_ref().unwrap().tool, Tool::Select);
    assert_eq!(
        s.view.notice.map(|(msg, _)| msg),
        Some("Unreadable edits · original only")
    );
}

fn key_msg(
    vk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY,
    repeat: bool,
) -> windows::Win32::UI::WindowsAndMessaging::MSG {
    windows::Win32::UI::WindowsAndMessaging::MSG {
        message: windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN,
        wParam: windows::Win32::Foundation::WPARAM(vk.0 as usize),
        lParam: windows::Win32::Foundation::LPARAM(if repeat { 1 << 30 } else { 0 }),
        ..Default::default()
    }
}

fn mouse_msg(message: u32, x: i32, y: i32) -> windows::Win32::UI::WindowsAndMessaging::MSG {
    windows::Win32::UI::WindowsAndMessaging::MSG {
        message,
        wParam: windows::Win32::Foundation::WPARAM(0),
        lParam: windows::Win32::Foundation::LPARAM(
            ((y as u16 as isize) << 16) | (x as u16 as isize),
        ),
        ..Default::default()
    }
}

fn make_two_card_session(single: bool) -> (Temp, crate::library::Session, Key, Key) {
    use crate::library::{Actions, Loader, Session};
    let temp = Temp::new();
    let mut v = example(1080, 740, 120, false);
    let k1 = v.grid.items[0].key;
    let k2 = Key {
        ticks: k1.ticks - 10_000_000,
        width: 1280,
        height: 720,
    };
    v.grid.update(vec![k1, k2]);
    if !single {
        v.canvas = None;
    }
    let shared = std::sync::Arc::new(crate::history::Shared::default());
    let mut folder = crate::library::Folder::open(&temp.0).unwrap();
    folder.session = shared.session.clone();
    let s = Session {
        last_mark_delete: None,
        view: v,
        folder: std::sync::Arc::new(folder),
        hwnd: Default::default(),
        actions: Actions::default(),
        shared,
        loader: Loader::new(temp.0.clone(), Default::default()).unwrap(),
        last: Default::default(),
    };
    (temp, s, k1, k2)
}

fn tab_until_action(s: &mut crate::library::Session, target: crate::library::layout::Action) {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;
    for _ in 0..32 {
        assert!(
            s.route_with_mods(&key_msg(VK_TAB, false), false, false)
                .unwrap()
        );
        if s.view.focus == Some(target) {
            return;
        }
    }
    panic!("could not reach focus target {target:?} via Tab");
}

#[test]
fn grid_tab_delete_click_other_card_enter_opens_instead_of_deleting() {
    use crate::library::layout::Action;
    use windows::Win32::{
        UI::Input::KeyboardAndMouse::VK_RETURN, UI::WindowsAndMessaging::WM_LBUTTONDOWN,
    };
    let (_temp, mut s, _k1, k2) = make_two_card_session(false);
    tab_until_action(&mut s, Action::Delete);
    assert_eq!(s.view.focus, Some(Action::Delete));

    let card2 = s.view.grid.cards[1];
    let click = mouse_msg(WM_LBUTTONDOWN, card2.x + card2.w / 2, card2.y + card2.h / 2);
    assert!(s.route_with_mods(&click, false, false).unwrap());
    assert_eq!(s.view.grid.selected, 1);
    assert_eq!(s.view.grid.key(), Some(k2));
    assert_eq!(s.view.focus, None);

    assert!(
        s.route_with_mods(&key_msg(VK_RETURN, false), false, false)
            .unwrap()
    );
    assert!(s.view.canvas.is_some());
    assert!(s.actions.command.is_none());
    assert_eq!(s.view.grid.items.len(), 2);
}

#[test]
fn grid_hold_enter_on_delete_deletes_only_once() {
    use crate::library::{Command, layout::Action};
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SPACE, VK_TAB};
    let (_temp, mut s, k1, k2) = make_two_card_session(false);

    // Repeated Enter or Space while a button is focused is ignored.
    assert!(
        s.route_with_mods(&key_msg(VK_TAB, false), false, true)
            .unwrap()
    );
    assert_eq!(s.view.focus, Some(Action::Delete));
    assert!(
        !s.route_with_mods(&key_msg(VK_RETURN, true), false, false)
            .unwrap()
    );
    assert!(
        !s.route_with_mods(&key_msg(VK_SPACE, true), false, false)
            .unwrap()
    );
    assert!(s.actions.command.is_none());

    // First real Enter triggers Delete for k1 and clears focus.
    assert!(
        s.route_with_mods(&key_msg(VK_RETURN, false), false, false)
            .unwrap()
    );
    assert!(matches!(s.actions.command.take(), Some(Command::Delete(k)) if k == k1));
    assert_eq!(s.view.focus, None);

    // Fake worker completes Delete of k1 without touching the Recycle Bin.
    s.view.grid.update(vec![k2]);
    s.view.clear_focus();

    // Auto-repeated Enter (lParam bit 30 set) while still holding Enter must NOT delete or open k2.
    assert!(
        !s.route_with_mods(&key_msg(VK_RETURN, true), false, false)
            .unwrap()
    );
    assert!(s.actions.command.is_none());
    assert!(s.view.canvas.is_none());
    assert_eq!(s.view.grid.items.len(), 1);
    assert_eq!(s.view.grid.key(), Some(k2));
}

#[test]
fn editor_tab_delete_press_a_draw_arrow_enter_does_not_delete() {
    use crate::library::layout::Action;
    use windows::Win32::{
        UI::Input::KeyboardAndMouse::{VK_A, VK_RETURN},
        UI::WindowsAndMessaging::{WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE},
    };
    let (_temp, mut s, k1, _k2) = make_two_card_session(true);
    let marks_before = s.view.editor.as_ref().unwrap().changes.doc.0.len();
    tab_until_action(&mut s, Action::Delete);
    assert_eq!(s.view.focus, Some(Action::Delete));

    // Press A -> selects Arrow tool and clears button focus.
    assert!(
        s.route_with_mods(&key_msg(VK_A, false), false, false)
            .unwrap()
    );
    assert_eq!(s.view.editor.as_ref().unwrap().tool, Tool::Arrow);
    assert_eq!(s.view.focus, None);

    // Draw an arrow on the canvas with real mouse messages.
    let area = s.view.canvas_area();
    let p0 = (area.x + area.w / 4, area.y + area.h / 4);
    let p1 = (area.x + area.w * 3 / 4, area.y + area.h * 3 / 4);
    assert!(
        s.route_with_mods(&mouse_msg(WM_LBUTTONDOWN, p0.0, p0.1), false, false)
            .unwrap()
    );
    assert!(
        s.route_with_mods(&mouse_msg(WM_MOUSEMOVE, p1.0, p1.1), false, false)
            .unwrap()
    );
    assert!(
        s.route_with_mods(&mouse_msg(WM_LBUTTONUP, p1.0, p1.1), false, false)
            .unwrap()
    );
    assert_eq!(
        s.view.editor.as_ref().unwrap().changes.doc.0.len(),
        marks_before + 1
    );
    assert_eq!(s.view.focus, None);

    // Press Enter -> must NOT delete the edited capture.
    assert!(
        !s.route_with_mods(&key_msg(VK_RETURN, false), false, false)
            .unwrap()
    );
    assert!(s.actions.command.is_none());
    assert_eq!(s.view.grid.key(), Some(k1));
    assert_eq!(
        s.view.editor.as_ref().unwrap().changes.doc.0.len(),
        marks_before + 1
    );
}

#[test]
fn history_off_tab_delete_click_other_card_enter_keeps_memory_captures() {
    use crate::library::layout::Action;
    use windows::Win32::{
        UI::Input::KeyboardAndMouse::VK_RETURN, UI::WindowsAndMessaging::WM_LBUTTONDOWN,
    };
    let (_temp, mut s, k1, k2) = make_two_card_session(false);
    {
        let mut mem = s.shared.session.lock().unwrap();
        mem.insert(k1, crate::history::files::SessionImage::new(vec![1, 2, 3]));
        mem.insert(k2, crate::history::files::SessionImage::new(vec![4, 5, 6]));
    }

    tab_until_action(&mut s, Action::Delete);
    assert_eq!(s.view.focus, Some(Action::Delete));

    let card2 = s.view.grid.cards[1];
    assert!(
        s.route_with_mods(
            &mouse_msg(WM_LBUTTONDOWN, card2.x + card2.w / 2, card2.y + card2.h / 2),
            false,
            false
        )
        .unwrap()
    );
    assert_eq!(s.view.focus, None);
    assert_eq!(s.view.grid.key(), Some(k2));

    assert!(
        s.route_with_mods(&key_msg(VK_RETURN, false), false, false)
            .unwrap()
    );
    assert!(s.view.canvas.is_some());
    assert!(s.actions.command.is_none());
    let mem = s.shared.session.lock().unwrap();
    assert!(mem.contains_key(&k1));
    assert!(mem.contains_key(&k2));
}

#[test]
fn shift_tab_enter_delete_once_tab_enter_copy_and_focus_clearing() {
    use crate::library::{Command, layout::Action};
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SHIFT, VK_TAB},
        UI::WindowsAndMessaging::{MSG, WM_KILLFOCUS, WM_MOUSEWHEEL, WM_RBUTTONDOWN},
    };
    let (_temp, mut s, k1, k2) = make_two_card_session(false);

    // Shift+Tab lands on Delete; modifier key alone (VK_SHIFT) does not clear focus.
    assert!(
        s.route_with_mods(&key_msg(VK_TAB, false), false, true)
            .unwrap()
    );
    assert_eq!(s.view.focus, Some(Action::Delete));
    assert!(
        !s.route_with_mods(&key_msg(VK_SHIFT, false), false, true)
            .unwrap()
    );
    assert_eq!(s.view.focus, Some(Action::Delete));

    // Enter activates Delete once and leaves no button focused.
    assert!(
        s.route_with_mods(&key_msg(VK_RETURN, false), false, false)
            .unwrap()
    );
    assert!(matches!(s.actions.command.take(), Some(Command::Delete(k)) if k == k1));
    assert_eq!(s.view.focus, None);

    // Fake worker finishes Delete (only k2 stays).
    s.view.grid.update(vec![k2]);
    s.view.clear_focus();

    // Tab to Copy, then Enter runs Copy once and clears focus.
    tab_until_action(&mut s, Action::Copy);
    assert_eq!(s.view.focus, Some(Action::Copy));
    assert!(
        s.route_with_mods(&key_msg(VK_RETURN, false), false, false)
            .unwrap()
    );
    assert!(matches!(s.actions.command.take(), Some(Command::Copy(k, _)) if k == k2));
    assert_eq!(s.view.focus, None);

    // Wheel, right-click press, and window focus loss (WM_KILLFOCUS) each clear focus.
    tab_until_action(&mut s, Action::Delete);
    let wheel = MSG {
        message: WM_MOUSEWHEEL,
        wParam: WPARAM((120u16 as usize) << 16),
        lParam: LPARAM(0),
        ..Default::default()
    };
    assert!(s.route_with_mods(&wheel, false, false).unwrap());
    assert_eq!(s.view.focus, None);

    tab_until_action(&mut s, Action::Delete);
    assert!(
        s.route_with_mods(&mouse_msg(WM_RBUTTONDOWN, 20, 20), false, false)
            .unwrap()
    );
    assert_eq!(s.view.focus, None);

    tab_until_action(&mut s, Action::Delete);
    let kill = MSG {
        message: WM_KILLFOCUS,
        ..Default::default()
    };
    assert!(s.route_with_mods(&kill, false, false).unwrap());
    assert_eq!(s.view.focus, None);
}

#[test]
fn double_click_on_color_panel_copy_never_reaches_canvas() {
    use windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDBLCLK;
    let (_temp, mut s, _k1, _k2) = make_two_card_session(true);
    s.view.canvas.as_mut().unwrap().actual = false;
    s.view.editor.as_mut().unwrap().color_panel = Some(crate::library::picker::ColorPanel::new(
        [47, 111, 228],
        true,
    ));
    let layout = bar::Bar::new(&s.view.grid).color_panel_layout(&s.view.grid);
    // Confirm the Copy button overlaps the canvas area underneath.
    let copy_pt = (
        layout.hex_btn.x + layout.hex_btn.w / 2,
        layout.hex_btn.y + layout.hex_btn.h / 2,
    );
    assert!(s.view.canvas_area().contains(copy_pt));

    // Double-clicking Copy in the color panel is consumed by the panel and does not toggle
    // canvas zoom or alter editor marks (and performs no clipboard write).
    let marks_before = s.view.editor.as_ref().unwrap().changes.doc.0.len();
    assert!(
        s.route_with_mods(
            &mouse_msg(WM_LBUTTONDBLCLK, copy_pt.0, copy_pt.1),
            false,
            false
        )
        .unwrap()
    );
    assert!(!s.view.canvas.as_ref().unwrap().actual);
    assert!(s.view.editor.as_ref().unwrap().color_panel.is_some());
    assert_eq!(
        s.view.editor.as_ref().unwrap().changes.doc.0.len(),
        marks_before
    );
}

#[test]
fn eyedropper_click_clears_pressed_state() {
    use crate::library::{Actions, Command, Loader, Session};
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{MSG, WM_LBUTTONDOWN},
    };
    let temp = Temp::new();
    let v = example(1080, 740, 120, false);
    let btn = bar::Bar::new(&v.grid).tools[6];
    let cx = btn.x + btn.w / 2;
    let cy = btn.y + btn.h / 2;
    let mut s = Session {
        last_mark_delete: None,
        view: v,
        folder: std::sync::Arc::new(crate::library::Folder::open(&temp.0).unwrap()),
        hwnd: Default::default(),
        actions: Actions::default(),
        shared: Default::default(),
        loader: Loader::new(temp.0.clone(), Default::default()).unwrap(),
        last: Default::default(),
    };
    let msg = MSG {
        message: WM_LBUTTONDOWN,
        wParam: WPARAM(0),
        lParam: LPARAM(((cy as u16 as isize) << 16) | (cx as u16 as isize)),
        ..Default::default()
    };
    assert!(s.input(&msg).unwrap());
    assert!(matches!(s.actions.command, Some(Command::Pick)));
    assert_eq!(s.view.editor.as_ref().unwrap().pressed, None);
    assert_eq!(s.view.editor.as_ref().unwrap().hot, None);
}

#[test]
fn copy_path_button_focus_order_and_activation_work_in_grid_and_editor() {
    use crate::library::{Command, layout::Action};
    use windows::Win32::UI::{
        Input::KeyboardAndMouse::{VK_RETURN, VK_TAB},
        WindowsAndMessaging::WM_LBUTTONDOWN,
    };

    for single in [false, true] {
        let (_temp, mut s, k1, _k2) = make_two_card_session(single);

        // Advance Tab until Action::Copy, then check exact sequence: Copy -> CopyPath -> Save -> Delete.
        tab_until_action(&mut s, Action::Copy);
        assert_eq!(s.view.focus, Some(Action::Copy));

        for expected in [Action::CopyPath, Action::Save, Action::Delete] {
            assert!(
                s.route_with_mods(&key_msg(VK_TAB, false), false, false)
                    .unwrap()
            );
            assert_eq!(
                s.view.focus,
                Some(expected),
                "single={single} expected {expected:?}"
            );
        }

        // Tab to CopyPath and press Enter -> emits Command::CopyPath(k1) and clears focus.
        tab_until_action(&mut s, Action::CopyPath);
        assert_eq!(s.view.focus, Some(Action::CopyPath));
        assert!(
            s.route_with_mods(&key_msg(VK_RETURN, false), false, false)
                .unwrap()
        );
        assert!(matches!(s.actions.command.take(), Some(Command::CopyPath(k)) if k == k1));
        assert_eq!(s.view.focus, None);

        // Clicking the CopyPath button emits Command::CopyPath(k1).
        let copy_path_rect = s
            .view
            .grid
            .buttons(single)
            .into_iter()
            .find(|&(a, _)| a == Action::CopyPath)
            .unwrap()
            .1;
        let pt = (
            copy_path_rect.x + copy_path_rect.w / 2,
            copy_path_rect.y + copy_path_rect.h / 2,
        );
        assert!(
            s.route_with_mods(&mouse_msg(WM_LBUTTONDOWN, pt.0, pt.1), false, false)
                .unwrap()
        );
        assert!(matches!(s.actions.command.take(), Some(Command::CopyPath(k)) if k == k1));
    }
}

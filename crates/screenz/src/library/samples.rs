use super::{View, canvas::Canvas, layout::Area, paint::Surface, window};
use crate::{
    App,
    history::{
        Shared,
        codec::{Codec, Format},
        files::{Key, Temp, utc_now},
    },
};
use screenz_core::Bgra8Image;
use std::{fs, path::Path, time::Duration};
use windows::Win32::Graphics::Gdi::*;

fn sample(index: usize) -> Bgra8Image {
    let (w, h) = match index % 4 {
        1 => (960, 680),
        2 => (720, 720),
        _ => (1280, 720),
    };
    let mut s = Surface::new(w, h).unwrap();
    let a = Area::new;
    let palette = [
        0x2f6fe4, 0xf18a51, 0x118879, 0x995ac4, 0x416ce1, 0xf05362, 0x4c8d50, 0x7752d4, 0x335ca0,
    ];
    let accent = palette[index % palette.len()];
    let ink = 0x20304b;
    match index % 4 {
        0 => {
            s.fill(a(0, 0, w, h), 0xf1f4fa, 0);
            s.fill(a(0, 0, 224, h), 0x172b46, 0);
            s.fill(a(32, 34, 32, 32), accent, 9);
            s.text(a(79, 26, 129, 48), "Atlas", 31, 0xffffff, 650, DT_LEFT);
            for (i, name) in [
                "Overview", "Activity", "Projects", "Team", "Reports", "Settings",
            ]
            .iter()
            .enumerate()
            {
                let y = 120 + 58 * i as i32;
                if i == 0 {
                    s.fill(a(16, y, 192, 46), accent, 9);
                }
                s.text(a(39, y, 168, 46), name, 20, 0xffffff, 500, DT_LEFT);
            }
            s.text(
                a(260, 24, 600, 70),
                "Workspace overview",
                36,
                ink,
                650,
                DT_LEFT,
            );
            s.text(
                a(980, 28, 240, 64),
                "Last 12 months",
                22,
                0x50668a,
                400,
                DT_RIGHT,
            );
            for (i, (title, stat)) in [
                ("Total views", "84,372"),
                ("Visitors", "21,640"),
                ("Conversion", "6.28%"),
            ]
            .iter()
            .enumerate()
            {
                let x = 260 + 332 * i as i32;
                s.fill(a(x, 124, 312, 148), 0xffffff, 16);
                s.text(a(x + 24, 140, 200, 44), title, 21, 0x58708e, 500, DT_LEFT);
                s.text(a(x + 24, 184, 200, 64), stat, 40, ink, 600, DT_LEFT);
                s.text(
                    a(x + 200, 194, 88, 44),
                    "↗ 12%",
                    21,
                    0x108578,
                    600,
                    DT_RIGHT,
                );
            }
            s.fill(a(260, 300, 976, 380), 0xffffff, 16);
            s.text(
                a(290, 315, 270, 56),
                "Monthly activity",
                25,
                ink,
                600,
                DT_LEFT,
            );
            for i in 0..5 {
                s.fill(a(292, 392 + 54 * i, 910, 1), 0xe1e7f0, 0);
            }
            for (i, v) in [88, 131, 104, 146, 98, 134, 167, 144, 198, 162, 187, 224]
                .iter()
                .enumerate()
            {
                let x = 307 + 76 * i as i32;
                s.fill(a(x, 608 - v, 42, *v), accent, 6);
                s.text(
                    a(x - 10, 616, 62, 40),
                    [
                        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct",
                        "Nov", "Dec",
                    ][i],
                    16,
                    ink,
                    400,
                    DT_CENTER,
                );
            }
        }
        1 => {
            s.fill(a(0, 0, w, h), 0xfff8ea, 0);
            s.fill(a(0, 0, 18, h), accent, 0);
            s.text(a(68, 58, 800, 72), "Field notes", 54, ink, 650, DT_LEFT);
            for (i, t) in [
                "01   Research",
                "02   Concepts",
                "03   Production",
                "04   Launch",
            ]
            .iter()
            .enumerate()
            {
                let y = 162 + 118 * i as i32;
                s.text(a(70, y, 740, 44), t, 30, accent, 600, DT_LEFT);
                for k in 0..2 {
                    s.fill(a(72, y + 54 + k * 21, 665 - k * 115, 8), 0xc9c6bd, 4);
                }
            }
        }
        2 => {
            s.fill(a(0, 0, w, h), accent, 0);
            for i in 0..5 {
                let n = 620 - i * 112;
                s.fill(
                    a(308 - n / 2, 198 - n / 2, n, n),
                    if i % 2 == 0 { 0x89dcca } else { accent },
                    n / 2,
                );
            }
            s.text(a(46, 504, 630, 100), "ORBIT", 86, 0xffffff, 700, DT_LEFT);
            s.text(
                a(48, 616, 560, 56),
                "DESIGN STUDIO     /     2026",
                25,
                0xffffff,
                600,
                DT_LEFT,
            );
        }
        _ => {
            s.fill(a(0, 0, w, h), 0x1f2533, 0);
            s.fill(a(0, 0, w, 70), 0x2b3549, 0);
            s.text(a(42, 0, 420, 70), "layout.rs", 27, 0xdeebff, 600, DT_LEFT);
            for i in 0..14 {
                let y = 96 + i * 42;
                let x = 110 + ((i + 2) % 5) * 34;
                s.text(
                    a(22, y, 44, 32),
                    &(i + 1).to_string(),
                    23,
                    0x909cb3,
                    400,
                    DT_RIGHT,
                );
                for j in 0..4 {
                    s.fill(
                        a(x + j * 176, y + 8, 80 + (j * 31 + i * 19) % 82, 16),
                        [0x9f9af5, 0x69b8ed, 0xf5cb77, 0x70c2a5][((i + j) % 4) as usize],
                        4,
                    );
                }
            }
        }
    }
    s.pixels()
}

#[test]
#[ignore = "writes the synthetic history documentation renders at 100%, 125%, and 150%"]
fn render_documentation() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    fs::create_dir_all(&dir).unwrap();
    let now = utc_now();
    let codec = Codec::new().unwrap();
    let mut keys = Vec::new();
    let mut thumbs = std::collections::HashMap::new();
    let mut first_img = None;
    for i in 0..12 {
        let img = sample(if i < 4 {
            i
        } else if i < 8 {
            [6, 7, 5, 4][i - 4]
        } else {
            [9, 8, 11, 10][i - 8]
        });
        let t = now - (i as u64 / 4) * 864000000000 - (i as u64 % 4) * 6000000000;
        let key = Key {
            ticks: t,
            width: img.width(),
            height: img.height(),
        };
        let thumb = codec
            .decode(&codec.encode(&img, Format::Png, true).unwrap(), true)
            .unwrap();
        if i == 0 {
            first_img = Some((key, std::sync::Arc::new(img)));
        }
        thumbs.insert(key, Some(thumb));
        keys.push(key);
    }
    for (suffix, dpi) in [("-100", 96u32), ("", 120u32), ("-150", 144u32)] {
        let w = crate::geometry::scaled(1040, dpi);
        let h = crate::geometry::scaled(700, dpi);
        let mut v = View::default();
        v.grid.layout(w, h, dpi);
        v.thumbs = thumbs.clone();
        if let Some((k, ref img)) = first_img {
            v.large = Some((k, Some(img.clone())));
        }
        v.grid.update(keys.clone());
        let mut s = Surface::new(w, h).unwrap();
        for (prefix, single) in [("history-grid", false), ("history-single", true)] {
            v.canvas = single.then(Canvas::default);
            s.draw(&v);
            fs::write(
                dir.join(format!("{prefix}{suffix}.png")),
                codec.encode(&s.pixels(), Format::Png, false).unwrap(),
            )
            .unwrap();
        }
    }
}

#[test]
#[ignore = "opens a nonactivating synthetic window briefly and measures its working set"]
fn measure_history() {
    screenz_win::enable_per_monitor_dpi_v2().unwrap();
    let dir = Temp::new();
    let folder = dir.0.join("history");
    fs::create_dir(&folder).unwrap();
    let now = utc_now();
    {
        let image = sample(0);
        let codec = Codec::new().unwrap();
        for thumb in [false, true] {
            let mut first = None;
            for i in 0..1000 {
                let key = Key {
                    ticks: now - i * 1200000000,
                    width: image.width(),
                    height: image.height(),
                };
                let path = folder.join(key.name(thumb));
                if let Some(ref source) = first {
                    fs::hard_link(source, &path).unwrap()
                } else {
                    fs::write(&path, codec.encode(&image, Format::Png, thumb).unwrap()).unwrap();
                    first = Some(path);
                }
            }
        }
    }
    let mut app = App::new(screenz_win::QpcClock::new().unwrap(), true).unwrap();
    assert!(
        app.pump
            .run_until(&mut app.engine, Duration::from_secs(8), |e| e
                .all_displays_ready())
            .unwrap()
    );
    app.prepare(false).unwrap();
    for run in 1..=5 {
        let before = window::memory();
        let path = folder.clone();
        let p = std::thread::spawn(move || {
            let mut probe = window::Probe::default();
            window::run(
                path,
                &std::sync::Arc::new(Shared::default()),
                "Alt+Shift+1".into(),
                Some(&mut probe),
            )
            .unwrap();
            probe
        })
        .join()
        .unwrap();
        let mb = |n: usize| n as f64 / 1048576.;
        println!(
            "Run {run}, first {:.2} ms, visible {:.2} ms, working set closed {:.2} MiB, open {:.2} MiB, after close {:.2} MiB",
            p.first_ms,
            p.loaded_ms,
            mb(before),
            mb(p.memory),
            mb(window::memory())
        );
    }
}

#[test]
#[ignore = "writes offscreen history scroll samples to target/samples and measures tall scroll paint time"]
fn render_scroll_samples_and_measure_tall_paint() {
    let _status = crate::update::set_status_for_test(Default::default());
    let out_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/samples");
    fs::create_dir_all(&out_dir).unwrap();
    let codec = Codec::new().unwrap();
    let now = utc_now();

    // 1. Offscreen 100% view of a tall and wide synthetic picture (1800 x 3600) with both bars.
    let (pw, ph) = (1800, 3600);
    let mut big = Surface::new(pw, ph).unwrap();
    let a = Area::new;
    big.fill(a(0, 0, pw, ph), 0xf4f7fc, 0);
    big.fill(a(0, 0, 260, ph), 0x162b47, 0);
    big.text(a(32, 32, 200, 44), "Report", 28, 0xffffff, 650, DT_LEFT);
    for row in 0..24 {
        let y = 110 + row * 140;
        let tint = [0x2f6fe4, 0x118879, 0x995ac4, 0xf18a51][row as usize % 4];
        big.fill(a(300, y, 1440, 112), 0xffffff, 12);
        big.fill(a(300, y, 10, 112), tint, 4);
        big.text(
            a(332, y + 14, 520, 36),
            &format!("Section {:02}  ·  Wide synthetic layout", row + 1),
            22,
            0x20304b,
            600,
            DT_LEFT,
        );
        big.text(
            a(1380, y + 18, 320, 32),
            &format!("Column R{}", row + 1),
            18,
            0x58708e,
            500,
            DT_RIGHT,
        );
        big.fill(a(332, y + 66, 980, 12), 0xdbe3ef, 6);
    }
    let big_img = std::sync::Arc::new(big.pixels());
    let big_key = Key {
        ticks: now,
        width: pw as u32,
        height: ph as u32,
    };

    let dpi = 120u32;
    let w = crate::geometry::scaled(1040, dpi);
    let h = crate::geometry::scaled(700, dpi);
    let mut view = View::default();
    view.grid.layout(w, h, dpi);
    view.grid.update(vec![big_key]);
    view.large = Some((big_key, Some(big_img.clone())));
    view.docs.insert(big_key, super::editor::Loaded::default());
    let mut ed = super::Editor::new(big_key, Default::default());
    ed.changes
        .apply(super::editor::Doc(vec![super::editor::Mark::new(
            super::Tool::Box,
            (320, 240),
            (780, 370),
            ed.style,
        )]));
    view.editor = Some(ed);
    let mut canvas = Canvas {
        actual: true,
        ..Default::default()
    };
    let area = view.canvas_area();
    canvas.set_offset(area, pw as u32, ph as u32, (220, 320));
    view.canvas = Some(canvas);
    // Show hovered vertical bar to verify wider/lighter active look alongside idle horizontal bar.
    view.scroll_hover = Some(super::scrollbar::Axis::Vertical);

    let mut surf = Surface::new(w, h).unwrap();
    surf.draw(&view);
    fs::write(
        out_dir.join("history-scroll-100.png"),
        codec.encode(&surf.pixels(), Format::Png, false).unwrap(),
    )
    .unwrap();

    // 2. Offscreen History list sample with 24 synthetic items and scrolled vertical bar.
    let mut keys = Vec::new();
    let mut thumbs = std::collections::HashMap::new();
    for i in 0..24 {
        let img = sample(i % 4);
        let key = Key {
            ticks: now - (i as u64 / 6) * 864_000_000_000 - (i as u64 % 6) * 6_000_000_000,
            width: img.width(),
            height: img.height(),
        };
        let thumb = codec
            .decode(&codec.encode(&img, Format::Png, true).unwrap(), true)
            .unwrap();
        thumbs.insert(key, Some(thumb));
        keys.push(key);
    }
    let mut list = View::default();
    list.grid.layout(w, h, dpi);
    list.thumbs = thumbs;
    list.grid.update(keys);
    list.grid.offset = list.grid.max / 3;
    list.scroll_hover = Some(super::scrollbar::Axis::Vertical);
    surf.draw(&list);
    fs::write(
        out_dir.join("history-scroll-list.png"),
        codec.encode(&surf.pixels(), Format::Png, false).unwrap(),
    )
    .unwrap();

    // 3. Measure paint time of one scroll step for a 1,200 x 30,000 tall picture at 100%.
    let (tw, th) = (1200u32, 30_000u32);
    let mut tall = Bgra8Image::new_zeroed(tw, th).unwrap();
    for (y, row) in tall
        .pixels_mut()
        .chunks_exact_mut(tw as usize * 4)
        .enumerate()
    {
        let v = (y & 0xff) as u8;
        for px in row.as_chunks_mut::<4>().0 {
            px[0] = v;
            px[1] = v.wrapping_add(40);
            px[2] = 0xd0;
            px[3] = 255;
        }
    }
    let tall_arc = std::sync::Arc::new(tall);
    let tall_key = Key {
        ticks: now,
        width: tw,
        height: th,
    };
    let mut tall_view = View::default();
    tall_view.grid.layout(w, h, dpi);
    tall_view.grid.update(vec![tall_key]);
    tall_view.large = Some((tall_key, Some(tall_arc)));
    tall_view
        .docs
        .insert(tall_key, super::editor::Loaded::default());
    tall_view.editor = Some(super::Editor::new(tall_key, Default::default()));
    tall_view.canvas = Some(Canvas {
        actual: true,
        ..Default::default()
    });
    let tarea = tall_view.canvas_area();
    // Warm up alpha scan and caches.
    surf.draw(&tall_view);
    let mut times_ms = Vec::new();
    for step in 1..=10 {
        tall_view.canvas.as_mut().unwrap().set_offset(
            tarea,
            tw,
            th,
            (0, step * tall_view.grid.dp(88)),
        );
        let t0 = std::time::Instant::now();
        surf.draw(&tall_view);
        times_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    times_ms.sort_by(f64::total_cmp);
    println!(
        "TALL_PAINT_1200x30000: steps={} min={:.2}ms p50={:.2}ms max={:.2}ms",
        times_ms.len(),
        times_ms[0],
        times_ms[times_ms.len() / 2],
        times_ms[times_ms.len() - 1]
    );
}
mod editor;

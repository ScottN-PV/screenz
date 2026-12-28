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

#[test]
#[ignore = "writes synthetic History search sample renders at 100% and 150% (no build hash)"]
fn render_history_search_samples() {
    use screenz_core::ocr::{OcrDocument, OcrWord, normalize_text};

    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/screens");
    fs::create_dir_all(&dir).unwrap();
    let now = utc_now();
    let codec = Codec::new().unwrap();
    let mut keys = Vec::new();
    let mut thumbs = std::collections::HashMap::new();
    let mut texts = std::collections::HashMap::new();
    let mut first_img = None;
    for i in 0..12 {
        let kind = if i < 4 {
            i
        } else if i < 8 {
            [6, 7, 5, 4][i - 4]
        } else {
            [9, 8, 11, 10][i - 8]
        };
        let img = sample(kind);
        let t = now - (i as u64 / 4) * 864000000000 - (i as u64 % 4) * 6000000000;
        let key = Key {
            ticks: t,
            width: img.width(),
            height: img.height(),
        };
        let thumb = codec
            .decode(&codec.encode(&img, Format::Png, true).unwrap(), true)
            .unwrap();
        let text = match kind % 4 {
            0 => {
                "Atlas Overview Activity Projects Team Reports Settings Workspace overview Total views 84,372 Visitors 21,640 Conversion 6.28% Monthly activity"
            }
            1 => "Field notes 01 Research 02 Concepts 03 Production 04 Launch",
            2 => "ORBIT DESIGN STUDIO 2026",
            _ => "layout.rs",
        };
        texts.insert(key, normalize_text(text));
        if i == 0 {
            first_img = Some((key, std::sync::Arc::new(img)));
        }
        thumbs.insert(key, Some(thumb));
        keys.push(key);
    }

    // Synthetic OCR document for sample(0) Atlas dashboard (accurate rects for "Total" / "views" / "Atlas").
    let first_doc = {
        let _mta = crate::history::ocr::RoMta::enter();
        if let (Some((_, img)), Ok(engine)) =
            (&first_img, crate::history::ocr::WinOcrEngine::open())
            && let Ok(crate::history::ocr::RecognizeOutcome::Done(doc)) =
                engine.recognize_image(img, crate::history::ocr::OcrBudget::default(), || {
                    crate::history::ocr::StepControl::Continue
                })
            && !doc.words.is_empty()
        {
            doc
        } else {
            OcrDocument {
                width: 1280,
                height: 720,
                partial: false,
                failed: false,
                text: "Atlas Workspace overview Total views".into(),
                words: vec![
                    OcrWord {
                        text_off: 0,
                        text_len: 5,
                        x: 79,
                        y: 34,
                        w: 76,
                        h: 32,
                    },
                    OcrWord {
                        text_off: 6,
                        text_len: 9,
                        x: 260,
                        y: 38,
                        w: 192,
                        h: 36,
                    },
                    OcrWord {
                        text_off: 16,
                        text_len: 8,
                        x: 462,
                        y: 38,
                        w: 150,
                        h: 36,
                    },
                    OcrWord {
                        text_off: 25,
                        text_len: 5,
                        x: 284,
                        y: 150,
                        w: 48,
                        h: 22,
                    },
                    OcrWord {
                        text_off: 31,
                        text_len: 5,
                        x: 338,
                        y: 150,
                        w: 56,
                        h: 22,
                    },
                ],
            }
        }
    };

    for (suffix, dpi) in [("-100", 96u32), ("-150", 144u32)] {
        let w = crate::geometry::scaled(1040, dpi);
        let h = crate::geometry::scaled(700, dpi);
        let mut s = Surface::new(w, h).unwrap();

        let make_view = || {
            let mut v = View::default();
            v.search.enabled = true;
            v.search.all_keys = keys.clone();
            v.search.texts = texts.clone();
            v.grid.search_bar = true;
            v.grid.layout(w, h, dpi);
            v.thumbs = thumbs.clone();
            if let Some((k, ref img)) = first_img {
                v.large = Some((k, Some(img.clone())));
                v.search.current_doc = Some((k, Some(first_doc.clone())));
            }
            v
        };

        // 1. Search bar with hits ("atlas" -> 3 matching captures).
        let mut v_hits = make_view();
        v_hits.search.focused = true;
        v_hits.search.set_query("atlas".into());
        let matched = v_hits.search.filtered_keys();
        assert_eq!(matched.len(), 3);
        v_hits.grid.update(matched);
        s.draw(&v_hits);
        fs::write(
            dir.join(format!("history-search-hits{suffix}.png")),
            codec.encode(&s.pixels(), Format::Png, false).unwrap(),
        )
        .unwrap();

        // 2. Search bar with no hits ("quarterly" -> 0 matches + short empty text).
        let mut v_empty = make_view();
        v_empty.search.focused = true;
        v_empty.search.set_query("quarterly".into());
        let none = v_empty.search.filtered_keys();
        assert!(none.is_empty());
        v_empty.grid.update(none);
        s.draw(&v_empty);
        fs::write(
            dir.join(format!("history-search-empty{suffix}.png")),
            codec.encode(&s.pixels(), Format::Png, false).unwrap(),
        )
        .unwrap();

        // 3. Search bar with status line ("Reading text: 12 of 340").
        let mut v_read = make_view();
        v_read.search.reading = Some((12, 340));
        v_read.grid.update(keys.clone());
        s.draw(&v_read);
        fs::write(
            dir.join(format!("history-search-reading{suffix}.png")),
            codec.encode(&s.pixels(), Format::Png, false).unwrap(),
        )
        .unwrap();

        // 4. Picture view with matched word highlight boxes ("views").
        let mut v_single = make_view();
        v_single.search.set_query("views".into());
        let matched_views = v_single.search.filtered_keys();
        v_single.grid.update(matched_views);
        v_single.canvas = Some(Canvas::default());
        s.draw(&v_single);
        fs::write(
            dir.join(format!("history-search-single{suffix}.png")),
            codec.encode(&s.pixels(), Format::Png, false).unwrap(),
        )
        .unwrap();
    }
}

#[test]
#[ignore = "measures OCR read times, 1000-capture search latency, and hidden History open time"]
fn bench_history_search() {
    use crate::history::{
        files::Folder,
        ocr::{OcrBudget, RoMta, StepControl, WinOcrEngine},
    };
    use screenz_core::ocr::{OcrDocument, OcrWord, encode, normalize_text};
    use std::time::Instant;

    let _mta = RoMta::enter();
    let engine = WinOcrEngine::open().expect("Windows OCR engine required for benchmark");

    // 1. Dense synthetic 1920x1080 capture.
    let render_dense = |w: i32, h: i32, line_step: i32| -> Bgra8Image {
        let mut surf = Surface::new(w, h).unwrap();
        let a = Area::new;
        surf.fill(a(0, 0, w, h), 0xffffff, 0);
        let mut y = 24;
        let mut row = 0usize;
        while y + 28 < h {
            let text = format!(
                "Row {row:04}  Screenz history search benchmark token alpha{row} beta{} gamma{}",
                row % 97,
                row % 53
            );
            surf.text(a(24, y, w - 48, 28), &text, 20, 0x161616, 400, DT_LEFT);
            if w >= 2400 {
                let right =
                    format!("Col2 {row:04}  Metrics delta{row} latency 14.2ms throughput ok");
                surf.text(a(1800, y, w - 1824, 28), &right, 20, 0x161616, 400, DT_LEFT);
            }
            y += line_step;
            row += 1;
        }
        surf.pixels()
    };

    let img_1080 = render_dense(1920, 1080, 34);
    let t_cold = Instant::now();
    let crate::history::ocr::RecognizeOutcome::Done(doc_cold) = engine
        .recognize_image(&img_1080, OcrBudget::default(), || StepControl::Continue)
        .unwrap()
    else {
        panic!("expected Done");
    };
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    let mut warm_1080 = Vec::new();
    for _ in 0..5 {
        let t0 = Instant::now();
        let _ = engine
            .recognize_image(&img_1080, OcrBudget::default(), || StepControl::Continue)
            .unwrap();
        warm_1080.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    warm_1080.sort_by(f64::total_cmp);
    println!(
        "BENCH_1080P: cold={:.1}ms warm_median={:.1}ms words={} partial={}",
        cold_ms,
        warm_1080[warm_1080.len() / 2],
        doc_cold.words.len(),
        doc_cold.partial
    );

    // 2. Tall 3440x20000 synthetic capture (2D tiled, with default budget AND unlimited budget).
    // Build via 2000px chunks in Surface then assemble into Bgra8Image (avoids huge GDI DIB).
    let (tw, th) = (3440u32, 20_000u32);
    let mut tall = Bgra8Image::new_zeroed(tw, th).unwrap();
    let band_h = 2000i32;
    let row_bytes = tw as usize * 4;
    for band in 0..(th as i32 / band_h) {
        let mut s = Surface::new(tw as i32, band_h).unwrap();
        s.fill(Area::new(0, 0, tw as i32, band_h), 0xffffff, 0);
        let base_y = band * band_h;
        for local_y in (28..band_h - 32).step_by(64) {
            let gy = base_y + local_y;
            let txt = format!(
                "ScrollLine {gy:05}  Invoice section{} token_{gy} summary confirmed",
                gy / 1000
            );
            s.text(
                Area::new(32, local_y, 1600, 30),
                &txt,
                22,
                0x111111,
                400,
                DT_LEFT,
            );
            let txt2 = format!("RightPane {gy:05}  Status active build_{gy} verified");
            s.text(
                Area::new(1820, local_y, 1580, 30),
                &txt2,
                22,
                0x111111,
                400,
                DT_LEFT,
            );
        }
        let px = s.pixels();
        let dst_off = base_y as usize * row_bytes;
        tall.pixels_mut()[dst_off..dst_off + px.pixels().len()].copy_from_slice(px.pixels());
    }
    let t_tall = Instant::now();
    let crate::history::ocr::RecognizeOutcome::Done(doc_tall) = engine
        .recognize_image(&tall, OcrBudget::default(), || StepControl::Continue)
        .unwrap()
    else {
        panic!("expected Done");
    };
    let tall_ms = t_tall.elapsed().as_secs_f64() * 1000.0;
    println!(
        "BENCH_3440x20000: elapsed={:.1}ms words={} partial={}",
        tall_ms,
        doc_tall.words.len(),
        doc_tall.partial
    );
    drop(tall);

    // 3. Search latency over 1,000 synthetic captures per key press.
    let now = utc_now();
    let mut keys_1000 = Vec::with_capacity(1000);
    let mut texts_1000 = std::collections::HashMap::with_capacity(1000);
    for i in 0..1000usize {
        let k = Key {
            ticks: now - i as u64 * 1_000_000_000,
            width: 1920,
            height: 1080,
        };
        let topic = match i % 10 {
            0 => "Atlas Workspace Overview Quarterly Revenue Report Total Views Conversion",
            1 => "Compiler Diagnostics Rust Cargo Clippy Warnings Passed Zero Errors",
            2 => "Invoice Number 4092 Subtotal Taxes Shipping Address Confirmation",
            3 => "Database Migration Index Schema Primary Key Performance Metrics",
            4 => "Design System Typography Palette Spacing Tokens Elevation Shadow",
            _ => "Daily Notes Meeting Action Items Sprint Planning Review Schedule",
        };
        let full = format!("{topic} item{i} tag{} account{}", i % 37, i % 19);
        texts_1000.insert(k, normalize_text(&full));
        keys_1000.push(k);
    }
    let mut search = super::search::SearchState {
        enabled: true,
        all_keys: keys_1000.clone(),
        texts: texts_1000,
        ..Default::default()
    };
    let keystrokes = [
        "a",
        "at",
        "atl",
        "atla",
        "atlas",
        "atlas ",
        "atlas r",
        "atlas re",
        "atlas rep",
        "atlas repo",
        "atlas repor",
        "atlas report",
        "invoice 4092",
        "nonexistenttoken",
    ];
    let mut key_us = Vec::new();
    for _ in 0..20 {
        for q in &keystrokes {
            let t0 = Instant::now();
            search.set_query((*q).into());
            let hits = search.filtered_keys();
            let dt_us = t0.elapsed().as_secs_f64() * 1_000_000.0;
            std::hint::black_box(hits.len());
            key_us.push(dt_us);
        }
    }
    key_us.sort_by(f64::total_cmp);
    println!(
        "BENCH_SEARCH_1000: samples={} median={:.1}us p95={:.1}us max={:.1}us",
        key_us.len(),
        key_us[key_us.len() / 2],
        key_us[(key_us.len() * 95) / 100],
        key_us[key_us.len() - 1]
    );

    // 4. Hidden History window open time (no visible window) over 1,000 synthetic captures:
    //    BEFORE (no search bar / no .ocr files) vs AFTER (search bar + 1,000 .ocr files + async IndexLoader).
    let tmp = Temp::new();
    let dir_before = tmp.0.join("before");
    let dir_after = tmp.0.join("after");
    fs::create_dir_all(&dir_before).unwrap();
    fs::create_dir_all(&dir_after).unwrap();
    let codec = Codec::new().unwrap();
    let base_img = sample(0);
    let png_bytes = codec.encode(&base_img, Format::Png, false).unwrap();
    let thumb_bytes = codec.encode(&base_img, Format::Png, true).unwrap();
    let sample_doc = OcrDocument {
        width: base_img.width(),
        height: base_img.height(),
        partial: false,
        failed: false,
        text: "Atlas Workspace Overview Total views 84,372 Monthly activity".into(),
        words: vec![OcrWord {
            text_off: 0,
            text_len: 5,
            x: 79,
            y: 34,
            w: 76,
            h: 32,
        }],
    };
    let mut src_before_png = None;
    let mut src_before_thumb = None;
    let mut src_after_png = None;
    let mut src_after_thumb = None;
    for i in 0..1000u64 {
        let k = Key {
            ticks: now - i * 1_000_000_000,
            width: base_img.width(),
            height: base_img.height(),
        };
        for (dir, s_png, s_thumb, write_ocr) in [
            (
                &dir_before,
                &mut src_before_png,
                &mut src_before_thumb,
                false,
            ),
            (&dir_after, &mut src_after_png, &mut src_after_thumb, true),
        ] {
            let p_png = dir.join(k.name(false));
            if let Some(ref src) = *s_png {
                fs::hard_link(src, &p_png).unwrap();
            } else {
                fs::write(&p_png, &png_bytes).unwrap();
                *s_png = Some(p_png);
            }
            let p_thumb = dir.join(k.name(true));
            if let Some(ref src) = *s_thumb {
                fs::hard_link(src, &p_thumb).unwrap();
            } else {
                fs::write(&p_thumb, &thumb_bytes).unwrap();
                *s_thumb = Some(p_thumb);
            }
            if write_ocr {
                let ocr_bytes = encode(k.ticks, &sample_doc).unwrap();
                fs::write(dir.join(k.ocr()), ocr_bytes).unwrap();
            }
        }
    }

    let measure_open = |dir: &Path, with_search: bool| -> (f64, f64) {
        let mut open_ms = Vec::new();
        let mut index_ms = Vec::new();
        for _ in 0..7 {
            let t0 = Instant::now();
            let folder = Folder::open(dir).unwrap();
            let scanned = folder.scan().unwrap();
            let mut view = View::default();
            view.search.enabled = with_search;
            view.grid.search_bar = with_search;
            view.grid.layout(1040, 700, 96);
            view.search.all_keys = scanned.clone();
            view.grid.update(scanned.clone());
            let mut surf = Surface::new(1040, 700).unwrap();
            surf.draw(&view);
            let loader = with_search.then(|| {
                super::search::IndexLoader::spawn(
                    dir.to_path_buf(),
                    scanned,
                    windows::Win32::Foundation::HWND::default(),
                )
                .unwrap()
            });
            open_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            if let Some(loader) = loader {
                let mut loaded = 0usize;
                while let Ok(batch) = loader.rx.recv() {
                    loaded += batch.len();
                }
                assert_eq!(loaded, 1000);
                index_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
        }
        open_ms.sort_by(f64::total_cmp);
        let idx_med = if index_ms.is_empty() {
            0.0
        } else {
            index_ms.sort_by(f64::total_cmp);
            index_ms[index_ms.len() / 2]
        };
        (open_ms[open_ms.len() / 2], idx_med)
    };

    let (before_ms, _) = measure_open(&dir_before, false);
    let (after_ms, after_idx_ms) = measure_open(&dir_after, true);
    println!(
        "BENCH_HISTORY_OPEN_1000: before={:.2}ms after={:.2}ms async_index_complete={:.2}ms",
        before_ms, after_ms, after_idx_ms
    );
}
mod editor;

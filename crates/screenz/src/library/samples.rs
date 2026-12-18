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
mod editor;

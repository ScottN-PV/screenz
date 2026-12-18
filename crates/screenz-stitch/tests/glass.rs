//! Run python tools/scroll-corpus/glass.py first. Each delta is the exact
//! difference rectangle from a clean and a composited viewport at the same offset.
use screenz_core::{Bgra8Image, Rect};
use screenz_stitch::{State, Stitcher};
use std::{fs, time::Instant};

#[derive(Default)]
struct Scores {
    complete: usize,
    wrong: usize,
    dirty: usize,
    amber: usize,
    frames: usize,
    causes: [usize; 10],
    us: Vec<u128>,
}

fn view(doc: &Bgra8Image, prefix: &str, y: u32, scale: u32, mode: usize) -> Bgra8Image {
    let size = doc.width();
    let mut f = doc
        .crop(Rect::new(0, (y * scale / 100) as i32, size, size))
        .unwrap();
    if mode == 0 {
        return f;
    }
    let bytes = fs::read(format!("{prefix}-{y}")).unwrap();
    let mut src = &bytes[..];
    for i in 1..=mode {
        let [l, t, r, b] = std::array::from_fn(|_| {
            let (a, rest) = src.split_at(4);
            src = rest;
            u32::from_le_bytes(a.try_into().unwrap()) as usize
        });
        let w = 4 * (r - l);
        if i == mode {
            for row in t..b {
                let start = 4 * (row * size as usize + l);
                f.pixels_mut()[start..start + w]
                    .copy_from_slice(&src[(row - t) * w..(row - t + 1) * w]);
            }
        }
        src = &src[(b - t) * w..];
    }
    f
}

fn run(
    doc: &Bgra8Image,
    prefix: &str,
    scale: u32,
    path: &[u32],
    mode: usize,
    case: usize,
    o: &mut Scores,
) {
    let mut ys = path.to_vec();
    if case == 0 || case == 3 {
        ys.reverse()
    }
    if case == 2 {
        ys.extend(path.iter().rev().skip(1));
    }
    let top = ys[0] * scale / 100;
    let h = doc.width();
    let footer = if mode == 3 { 108 * scale / 100 } else { 0 };
    let mut seen = vec![false; doc.height() as usize];
    let mut stitch = Stitcher::with_dpi(
        &view(doc, prefix, ys[0], scale, if mode == 3 { 3 } else { 0 }),
        96 * scale / 100,
    )
    .unwrap();
    let mut ok = true;
    let mut wrong = false;
    for (i, &y) in ys.iter().enumerate() {
        let active = mode == 3 || (i >= 2 && !(case == 2 && i >= ys.len() - 2));
        let f = view(doc, prefix, y, scale, if active { mode } else { 0 });
        let pos = y * scale / 100;
        if case == 3 && i == 7 {
            let far = view(doc, prefix, 3100, scale, mode);
            if stitch.push(&far) == State::Good {
                wrong = true
            }
        }
        if i > 0 {
            let clock = Instant::now();
            let state = stitch.push(&f);
            o.us.push(clock.elapsed().as_micros());
            o.frames += 1;
            if state != State::Good {
                if state != State::Waiting || !stitch.at_reference(&f) {
                    o.amber += 1;
                    o.causes[stitch.rejection() as usize] += 1;
                }
                if std::env::var_os("GLASS_DEBUG").is_some() && o.frames < 40 {
                    println!(
                        "{prefix} {mode}/{case} i={i} y={y} {state:?} {:?}",
                        stitch.rejection()
                    );
                }
                if case == 3 && i == 7 {
                    ok = false
                }
                continue;
            }
            wrong |= stitch.position() != pos as i32 - top as i32;
        }
        for j in 0..h - footer {
            if f.row(j) == doc.row(pos + j) {
                seen[(pos + j) as usize] = true;
            }
        }
    }
    let start = top as i32 + stitch.first_row();
    let dirty = !wrong
        && (0..stitch.height() as u32 - footer).any(|r| {
            let j = start as u32 + r;
            seen[j as usize] && doc.row(j) != stitch.assembled().row(r)
        });
    ok &= !wrong
        && !dirty
        && start == 0
        && stitch.height() == (h + path.last().unwrap() * scale / 100) as usize;
    o.wrong += wrong as usize;
    o.complete += ok as usize;
    o.dirty += dirty as usize;
}

#[test]
#[ignore = "render local glass pages with tools/scroll-corpus/glass.py"]
fn glass_views() {
    let root = "../../target/glass";
    let paths = fs::read_to_string(format!("{root}/paths")).unwrap();
    let mut scores: [Scores; 13] = std::array::from_fn(|_| Scores::default());
    for scale in [100u32, 125, 150] {
        for theme in ["light", "dark"] {
            let prefix = format!("{root}/{theme}-{scale}");
            let width = 720 * scale / 100;
            let doc = Bgra8Image::from_vec(
                width,
                3820 * scale / 100,
                width * 4,
                fs::read(format!("{prefix}-doc")).unwrap(),
            )
            .unwrap();
            for line in paths.lines() {
                let path: Vec<u32> = line
                    .split_whitespace()
                    .map(|n| n.parse().unwrap())
                    .collect();
                for (index, o) in scores.iter_mut().enumerate() {
                    let mode = index.div_ceil(4);
                    let case = index.saturating_sub(1) % 4;
                    run(&doc, &prefix, scale, &path, mode, case, o);
                }
            }
        }
    }
    let mut pass = true;
    for (i, o) in scores.iter_mut().enumerate() {
        o.us.sort_unstable();
        let group = ["control", "synthetic", "edge", "composer"][i.div_ceil(4)];
        let case = ["up", "down", "reverse", "recover"][i.saturating_sub(1) % 4];
        println!(
            "{group} {case} {}/36 amber={}/{} wrong={} dirty={} p50={} p95={} us {:?}",
            o.complete,
            o.amber,
            o.frames,
            o.wrong,
            o.dirty,
            o.us[o.us.len() / 2],
            o.us[o.us.len() * 95 / 100],
            o.causes
        );
        pass &= o.wrong == 0 && o.dirty == 0 && (i > 8 || o.complete >= 34);
    }
    assert!(pass);
}

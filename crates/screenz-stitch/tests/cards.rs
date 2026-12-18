//! ClearType card pages. Render with render-cards.ps1 before the ignored test.
use screenz_core::Bgra8Image;
use screenz_stitch::{State, Stitcher};

#[derive(Clone)]
struct Seed(u64);
impl Seed {
    fn n(&mut self, m: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as usize) % m.max(1)
    }
}
struct Img {
    w: usize,
    h: usize,
    p: Vec<u8>,
}
impl Img {
    fn px(&mut self, x: i32, y: i32, c: [u8; 3]) {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            let j = 4 * (y as usize * self.w + x as usize);
            self.p[j..j + 3].copy_from_slice(&c);
        }
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: [u8; 3]) {
        for b in y..y + h {
            for a in x..x + w {
                self.px(a, b, c)
            }
        }
    }
    // glyph cell 6x9 at scale s with grey edge
    fn text(&mut self, x: i32, y: i32, s: &[u8], k: i32, c: [u8; 3]) -> i32 {
        let mut x0 = x;
        for &g in s {
            if g == b' ' {
                x0 += 5 * k;
                continue;
            }
            let mut r = Seed(0x9E3779B97F4A7C15u64.wrapping_mul(g as u64 + 7) | 1);
            r.n(9);
            r.n(9);
            for b in 0..9 {
                for a in 0..5 {
                    let on = match r.n(10) {
                        0..=3 => 2,
                        4 => 1,
                        _ => 0,
                    };
                    let on = if a == 0 || b == 0 && g % 2 == 0 || b == 8 && g % 3 == 0 {
                        2
                    } else {
                        on
                    };
                    if on > 0 {
                        let col = if on == 2 {
                            c
                        } else {
                            [c[0] / 2 + 110, c[1] / 2 + 110, c[2] / 2 + 110]
                        };
                        for v in 0..k {
                            for u in 0..k {
                                self.px(x0 + a * k + u, y + b * k + v, col)
                            }
                        }
                    }
                }
            }
            x0 += 6 * k + 1;
        }
        x0
    }
}

type Rc = (i32, i32, i32, i32);
fn frame(d: &Img, pos: usize, h: usize, ov: usize, i: usize) -> (Img, Vec<Rc>, i32, i32) {
    let w = d.w;
    let wi = w as i32;
    let hi = h as i32;
    let mut f = Img {
        w,
        h,
        p: d.p[pos * w * 4..(pos + h) * w * 4].to_vec(),
    };
    let mut cov = vec![];
    let mut head = 0;
    let mut foot = 0;
    match ov {
        4 => {
            head = 42;
            foot = if i >= 9 { 144 } else { 110 };
            f.rect(0, 0, wi, head, [240, 240, 240]);
            f.text(20, 14, b"project title bar", 1, [0; 3]);
            f.rect(0, head - 1, wi, 1, [150; 3]);
            f.rect(0, hi - foot, wi, foot, [235, 235, 235]);
            f.rect(wi / 10, hi - foot + 10, wi * 8 / 10, foot - 20, [255; 3]);
            f.rect(wi / 10, hi - foot + 10, wi * 8 / 10, 1, [90; 3]);
            f.text(
                wi / 10 + 14,
                hi - foot + 22,
                b"write a message",
                1,
                [120; 3],
            );
            f.rect(wi * 9 / 10 - 40, hi - 40, 24, 20, [200, 90, 40]);
        }
        13 => {
            let (x, y) = (wi - 190, hi - 60);
            f.rect(x, y, 150, 34, [255, 255, 255]);
            f.rect(x, y, 150, 1, [90; 3]);
            f.rect(x, y + 33, 150, 1, [90; 3]);
            f.text(x + 12, y + 12, b"feedback here", 1, [60, 60, 200]);
            cov.push((x, y, 150, 34));
        }
        _ => {}
    }
    (f, cov, head, foot)
}
fn bgra(f: Img) -> Bgra8Image {
    Bgra8Image::from_vec(f.w as u32, f.h as u32, f.w as u32 * 4, f.p).unwrap()
}
#[derive(Default)]
struct Out {
    wrong: usize,
    amber: usize,
    short: usize,
    dirty_seen: usize,
    complete: usize,
    us: Vec<u32>,
}
fn session(d: &Img, h: usize, ov: usize, dpi: u32, ys: &[usize], o: &mut Out) {
    let w = d.w;
    let cols = w.div_ceil(16);
    let (f, c, hd, ft) = frame(d, ys[0], h, ov, 0);
    let mut s = Stitcher::with_dpi(&bgra(f), dpi).unwrap();
    let mut clean = vec![false; d.h * cols];
    let mut mark = |pos: usize, c: &[Rc], hd: i32, ft: i32| {
        for y in hd..h as i32 - ft {
            for x in 0..cols as i32 {
                if !c
                    .iter()
                    .any(|r| r.0 < x * 16 + 16 && r.0 + r.2 > x * 16 && y >= r.1 && y < r.1 + r.3)
                {
                    clean[(pos + y as usize) * cols + x as usize] = true;
                }
            }
        }
    };
    mark(ys[0], &c, hd, ft);
    let (mut lo, mut hi) = (ys[0], ys[0]);
    let mut last = true;
    let mut lost = false;
    let (mut h0, mut f1) = (hd, ft);
    for (i, &p) in ys.iter().enumerate().skip(1) {
        let (f, c, hd, ft) = frame(d, p, h, ov, i);
        let b = bgra(f);
        let t = std::time::Instant::now();
        let prior = s.position();
        let state = push_with_pause(&mut s, &b);
        o.us.push(t.elapsed().as_micros() as u32);
        let want = p as i32 - ys[0] as i32;
        let last_delta = p as i32 - ys[i - 1] as i32;
        match state {
            State::Good if s.position() != want => {
                if o.wrong < 3 {
                    println!(
                        "position mismatch: h={h} first={} step={i} prior={prior} want={want} got={} {state:?} lost={lost} recent_loss={} dy={last_delta}",
                        ys[0],
                        s.position(),
                        !last
                    );
                }
                o.wrong += 1;
                return;
            }
            State::Blank(q) if q != want => {
                if o.wrong < 3 {
                    println!(
                        "position mismatch: h={h} first={} step={i} prior={prior} want={want} got={} {state:?} lost={lost} recent_loss={} dy={last_delta}",
                        ys[0],
                        s.position(),
                        !last
                    );
                }
                o.wrong += 1;
                return;
            }
            State::Good => {
                last = true;
                if p < lo {
                    lo = p;
                    h0 = hd
                }
                if p > hi {
                    hi = p;
                    f1 = ft
                }
                mark(p, &c, hd, ft);
            }
            State::Blank(_) => last = true,
            _ if s.at_reference(&b) => last = true,
            _ => {
                o.amber += 1;
                last = false;
                lost = true;
            }
        }
    }
    let want = hi - lo + h;
    if s.height() != want {
        o.short += 1;
        return;
    }
    let mut bad = false;
    for y in h0 as usize..want - f1 as usize {
        let assembled = s.assembled();
        let r = assembled.row(y as u32);
        let q = raw(d, lo + y);
        if r == q {
            continue;
        }
        for x in 0..cols {
            let e = (x * 64 + 64).min(w * 4);
            if clean[(lo + y) * cols + x] && r[x * 64..e] != q[x * 64..e] {
                println!(
                    "dirty: h={h} first={} lo={lo} row={y} column={} upwards={}",
                    ys[0],
                    x * 16,
                    ys[1] < ys[0]
                );
                bad = true;
                break;
            }
        }
        if bad {
            break;
        }
    }
    o.dirty_seen += usize::from(bad);
    if !bad && last && hi - lo == ys.iter().max().unwrap() - ys.iter().min().unwrap() {
        o.complete += 1;
    }
}
fn raw(d: &Img, j: usize) -> &[u8] {
    &d.p[j * d.w * 4..(j + 1) * d.w * 4]
}
#[test]
#[ignore = "render synthetic pages with render-cards.ps1 first"]
fn cleartype_card_pages() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cards");
    let mut failures = 0;
    let mut groups = 0;
    let filter = std::env::var("SCREENZ_CARDS").unwrap_or_default();
    println!(
        "cards page scale mode layer sessions completed amber wrong short dirty p50_us p95_us"
    );
    for k in ["members", "survey", "orders", "badge", "sheet"] {
        for s in ["1", "1.5", "2"] {
            let sf: f32 = s.parse().unwrap();
            let w = (800.0 * sf) as usize;
            let p = std::fs::read(root.join(format!("doc-{k}-{s}.bin"))).unwrap();
            let d = Img {
                w,
                h: p.len() / w / 4,
                p,
            };
            for (mode, ov, cases) in [(0, 0, 24), (1, 0, 24), (2, 0, 24), (0, 13, 6), (0, 4, 6)] {
                let label = format!("{k} {s} {mode} {ov}");
                if !filter.is_empty() && !filter.split(',').any(|prefix| label.starts_with(prefix))
                {
                    continue;
                }
                groups += 1;
                let mut o = Out::default();
                for seed in 0..cases {
                    let h = ([420.0, 520.0, 640.0, 760.0][(seed % 4) as usize] * sf) as usize;
                    let h = h.min(1400);
                    let max = d.h - h;
                    let mut r = Seed(seed * 31 + mode as u64 * 7 + 9);
                    r.n(3);
                    r.n(3);
                    let mut y = r.n(400);
                    let mut ys = vec![y];
                    for i in 1..30 {
                        let dd = match mode {
                            0 => 10 + r.n(h / 4),
                            1 if i == 4 + (seed as usize % 3) => h * 6 / 10 + r.n(h * 8 / 10),
                            1 => 20 + r.n(h / 6),
                            _ => {
                                if i % 3 == 0 {
                                    h * 9 / 10
                                } else {
                                    40 + r.n(100)
                                }
                            }
                        };
                        y = (y + dd).min(max);
                        ys.push(y);
                    }
                    if seed % 2 == 1 {
                        let m = *ys.last().unwrap();
                        for q in &mut ys {
                            *q = m - *q;
                        }
                    }
                    session(&d, h, ov, (96.0 * sf) as u32, &ys, &mut o);
                }
                o.us.sort_unstable();
                println!(
                    "cards {k} {s} {mode} {ov} {cases} {} {} {} {} {} {} {}",
                    o.complete,
                    o.amber,
                    o.wrong,
                    o.short,
                    o.dirty_seen,
                    o.us[o.us.len() / 2],
                    o.us[o.us.len() * 95 / 100]
                );
                failures += o.wrong + o.short + o.dirty_seen;
            }
        }
    }
    assert!(groups > 0);
    assert_eq!(failures, 0);
}

fn push_with_pause(s: &mut Stitcher, frame: &Bgra8Image) -> State {
    let state = s.push(frame);
    if matches!(state, State::Waiting | State::Lost) {
        s.push(frame)
    } else {
        state
    }
}

fn fixture(name: &str) -> Img {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cards");
    let p = std::fs::read(root.join(format!("doc-{name}-1.bin"))).unwrap();
    Img {
        w: 800,
        h: p.len() / 3200,
        p,
    }
}
#[test]
#[ignore = "run render-cards.ps1 and render-jumps.ps1 first"]
fn refused_settings_and_switches() {
    let mut errors = 0;
    for (name, h, step) in [
        ("settings_eq", 420, 390),
        ("settings", 420, 2000),
        ("survey", 520, 560),
    ] {
        let doc = fixture(name);
        let mut s = Stitcher::new(&bgra(frame(&doc, 0, h, 0, 0).0)).unwrap();
        let next = bgra(frame(&doc, step, h, 0, 1).0);
        for i in 1..=2 {
            let state = s.push(&next);
            println!(
                "{name} step={step} sample={i} state={state:?} position={}",
                s.position()
            );
            errors +=
                usize::from(matches!(state, State::Good | State::Blank(_)) || s.height() != h);
        }
    }
    assert_eq!(errors, 0);
}

#[test]
#[ignore = "run render-cards.ps1 and render-jumps.ps1 first"]
fn jump_probe() {
    // Maximum allowed wrong positions across the 600 test paths.
    let mut passed = true;
    for (name, baseline) in [
        ("settings", 18),
        ("survey", 12),
        ("members", 0),
        ("filelist", 0),
    ] {
        let doc = fixture(name);
        let (mut wrong, mut after, mut count) = (0, 0, 0);
        for h in [420usize, 520, 640, 760] {
            for start in [0, 10, 50, 100, 200] {
                let first = bgra(frame(&doc, start, h, 0, 0).0);
                for i in 0..30 {
                    let step = h * (8 * 29 + 42 * i) / (10 * 29);
                    let next = bgra(frame(&doc, start + step, h, 0, 1).0);
                    let mut s = Stitcher::new(&first).unwrap();
                    count += 1;
                    for t in 0..2 {
                        let result = s.push(&next);
                        let at = match result {
                            State::Good => s.position(),
                            State::Blank(p) => p,
                            _ => continue,
                        };
                        if at != step as i32 {
                            if t == 0 { wrong += 1 } else { after += 1 }
                        }
                        break;
                    }
                }
            }
        }
        println!("probe {name} sessions={count} wrong={wrong} pause_wrong={after}");
        passed &= count == 600 && wrong <= baseline && after == 0;
    }
    assert!(passed);
}

#[test]
#[ignore = "run render-cards.ps1 and render-jumps.ps1 first"]
fn small_steps() {
    let mut passed = true;
    for name in [
        "settings", "survey", "members", "filelist", "orders", "badge", "sheet",
    ] {
        let doc = fixture(name);
        let mut o = Out::default();
        for i in 0usize..12 {
            let h = [420, 520, 640, 760][i % 4];
            let mut seed = Seed(i as u64 + 91);
            let mut y = seed.n(260);
            let mut ys = vec![y];
            for _ in 0..24 {
                y += 10 + seed.n(90);
                ys.push(y);
            }
            if i % 2 == 1 {
                ys.reverse();
            }
            session(&doc, h, 0, 96, &ys, &mut o);
        }
        println!(
            "small {name} complete={}/12 wrong={} short={} dirty={}",
            o.complete, o.wrong, o.short, o.dirty_seen
        );
        let minimum = match name {
            "badge" => 0,
            "survey" => 11,
            _ => 12,
        };
        passed &= o.wrong + o.short + o.dirty_seen == 0 && o.complete >= minimum;
    }
    assert!(passed);
}

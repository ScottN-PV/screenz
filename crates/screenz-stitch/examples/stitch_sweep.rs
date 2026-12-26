//! Seeded page sweeps, comparison with a saved run, speed checks, and saved view sequences.
//!
//! Run from the repository root, for example:
//!   cargo run --profile review -p screenz-stitch --example stitch_sweep -- sweep --seeds 0..120 --dump base.tsv
//!   cargo run --profile review -p screenz-stitch --example stitch_sweep -- sweep --seeds 0..120 --compare base.tsv
//!   cargo run --profile review -p screenz-stitch --example stitch_sweep -- speed
//!   cargo run --profile review -p screenz-stitch --example stitch_sweep -- attack --dir path/to/cases

use screenz_core::Bgra8Image;
use screenz_stitch::{Direction, State, Stitcher};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::Write;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn of<T: Copy>(&mut self, values: &[T]) -> T {
        values[(self.next() % values.len() as u64) as usize]
    }
}

fn mix(a: u32, b: u32) -> u32 {
    let mut v = a.wrapping_mul(0x9e37_79b1) ^ b.wrapping_mul(0x85eb_ca6b);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2c1b_3c6d);
    v ^ (v >> 12)
}

#[derive(Clone, Debug)]
struct CaseRecord {
    seed: u32,
    family: String,
    steps: usize,
    joined: usize,
    blank: usize,
    waiting: usize,
    lost: usize,
    wrong: usize,
    dirty: usize,
    height: usize,
    checksum: u64,
    p50_us: u64,
    p95_us: u64,
}

impl CaseRecord {
    fn to_tsv(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{:016x}\t{}\t{}",
            self.seed,
            self.family,
            self.steps,
            self.joined,
            self.blank,
            self.waiting,
            self.lost,
            self.wrong,
            self.dirty,
            self.height,
            self.checksum,
            self.p50_us,
            self.p95_us
        )
    }

    fn from_tsv(line: &str) -> Result<Self, String> {
        let p: Vec<&str> = line.split('\t').collect();
        if p.len() != 13 {
            return Err(format!("expected 13 columns, got {}: {line}", p.len()));
        }
        let u = |i: usize| {
            p[i].parse::<usize>()
                .map_err(|e| format!("bad usize col {i}: {e}"))
        };
        let u64v = |i: usize| {
            p[i].parse::<u64>()
                .map_err(|e| format!("bad u64 col {i}: {e}"))
        };
        Ok(Self {
            seed: p[0].parse().map_err(|e| format!("bad seed: {e}"))?,
            family: p[1].to_string(),
            steps: u(2)?,
            joined: u(3)?,
            blank: u(4)?,
            waiting: u(5)?,
            lost: u(6)?,
            wrong: u(7)?,
            dirty: u(8)?,
            height: u(9)?,
            checksum: u64::from_str_radix(p[10], 16).map_err(|e| format!("bad checksum: {e}"))?,
            p50_us: u64v(11)?,
            p95_us: u64v(12)?,
        })
    }
}

fn fnv1a_rows(stitcher: &Stitcher) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let assembled = stitcher.assembled();
    for y in 0..assembled.height() as u32 {
        for &b in assembled.row(y) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn percentile(sorted: &[u64], num: usize, den: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * num / den).min(sorted.len() - 1);
    sorted[idx]
}

// Precomputed synthetic page document so view slicing is fast and exact.
fn make_doc(w: u32, h: u32, salt: u32) -> Bgra8Image {
    let mut image = Bgra8Image::new_zeroed(w, h).unwrap();
    let stride = w as usize * 4;
    for (y, row) in image.pixels_mut().chunks_exact_mut(stride).enumerate() {
        let y = y as u32;
        let line = y / 22;
        let sub = y % 22;
        let is_text = (5..16).contains(&sub) && line % 5 != 4;
        let line_end = 120 + (mix(salt, line) % (w.saturating_sub(160).max(1))) as usize;
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let ink = is_text
                && x >= 32
                && x < line_end
                && !mix(salt ^ (line * 13 + sub / 2), (x / 3) as u32).is_multiple_of(2);
            *px = if ink {
                [42, 40, 38, 255]
            } else {
                [255, 255, 255, 255]
            };
        }
    }
    image
}

struct ViewSpec<'a> {
    h: u32,
    head: u32,
    foot: u32,
    header_bar: Option<&'a [u8]>,
    footer_bar: Option<&'a [u8]>,
    scrollbar_x: Option<usize>,
    backdrop_alpha: Option<(u8, u32)>,
}

fn slice_view(
    doc: &Bgra8Image,
    scroll: u32,
    spec: &ViewSpec<'_>,
    beside_tick: Option<u32>,
) -> Bgra8Image {
    let h = spec.h;
    let head = spec.head;
    let foot = spec.foot;
    let header_bar = spec.header_bar;
    let footer_bar = spec.footer_bar;
    let scrollbar_x = spec.scrollbar_x;
    let backdrop_alpha = spec.backdrop_alpha;
    let w = doc.width() as usize;
    let stride = w * 4;
    let mut out = Bgra8Image::new_zeroed(doc.width(), h).unwrap();
    let doc_h = doc.height();
    for y in 0..h as usize {
        let dst = &mut out.pixels_mut()[y * stride..(y + 1) * stride];
        if (y as u32) < head
            && let Some(hb) = header_bar
        {
            dst.copy_from_slice(&hb[y * stride..(y + 1) * stride]);
            continue;
        }
        if foot > 0
            && (y as u32) >= h - foot
            && let Some(fb) = footer_bar
        {
            let fy = y - (h - foot) as usize;
            dst.copy_from_slice(&fb[fy * stride..(fy + 1) * stride]);
            continue;
        }
        let src = doc.row(scroll + y as u32);
        dst.copy_from_slice(src);
        if let Some((alpha, salt)) = backdrop_alpha {
            let a = u32::from(alpha);
            let inv = 256 - a;
            let by = (180 + (y * 40 / h as usize) as u32).min(245);
            for (x, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                if x < 40 || x >= w - 40 {
                    let bx = (170 + ((x + salt as usize) * 50 / w) as u32).min(245);
                    let below = [bx, by, 230u32.saturating_sub(bx / 4)];
                    for c in 0..3 {
                        px[c] = ((a * u32::from(px[c]) + inv * below[c] + 128) >> 8) as u8;
                    }
                }
            }
        }
        if let Some(bar_right) = scrollbar_x {
            let bar_left = bar_right.saturating_sub(18);
            let body_h = (h - head) as usize;
            let ry = y.saturating_sub(head as usize);
            let thumb_len =
                (body_h.saturating_sub(40) * h as usize / doc_h.max(1) as usize).max(24);
            let max_scroll = (doc_h - h).max(1) as usize;
            let thumb_top =
                20 + (scroll as usize * body_h.saturating_sub(40 + thumb_len) / max_scroll);
            for x in bar_left..bar_right {
                let lx = x - bar_left;
                let in_thumb = (thumb_top..thumb_top + thumb_len).contains(&ry);
                let tone = if in_thumb && (4..15).contains(&lx) {
                    if ry < thumb_top + 4 || ry >= thumb_top + thumb_len - 4 {
                        if lx == 4 || lx == 14 { 210 } else { 139 }
                    } else {
                        139
                    }
                } else {
                    252
                };
                dst[x * 4..x * 4 + 4].copy_from_slice(&[tone, tone, tone, 255]);
            }
            if bar_right < w {
                dst[bar_right * 4..bar_right * 4 + 4].copy_from_slice(&[96, 96, 96, 255]);
                let tick = beside_tick.unwrap_or(0);
                for x in (bar_right + 1)..w {
                    let mark = tick > 0
                        && y % 18 > 6
                        && mix((x / 3) as u32, (y / 4) as u32 + tick * 977).is_multiple_of(2);
                    let c = if mark {
                        [32, 32, 32, 255]
                    } else {
                        [244, 240, 236, 255]
                    };
                    dst[x * 4..x * 4 + 4].copy_from_slice(&c);
                }
            }
        }
    }
    out
}

fn make_band(w: u32, h: u32, salt: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let stride = w as usize * 4;
    for (y, row) in buf.chunks_exact_mut(stride).enumerate() {
        let border = y == 0 || y + 1 == h as usize;
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if border {
                *px = [140, 140, 140, 255];
            } else if (20..180).contains(&x)
                && (y >= 8 && y + 8 < h as usize)
                && mix(salt + y as u32 / 3, x as u32 / 4).is_multiple_of(2)
            {
                *px = [255, 255, 255, 255];
            } else {
                *px = [120, 110, 40, 255];
            }
        }
    }
    buf
}

const FAMILIES: [&str; 6] = [
    "plain",
    "fixed-bands",
    "backdrop",
    "narrow-window",
    "reversals",
    "recovery",
];

fn run_family(seed: u32, family: &str) -> CaseRecord {
    let mut rng = Rng(u64::from(seed) * 0x9e37_79b9 + family.len() as u64 * 17);
    let (w, h, doc_h, head, foot, bar_x, moving_beside, backdrop_alpha, scrolls, directed) =
        match family {
            "plain" => {
                let w = rng.of(&[480u32, 720, 960]);
                let h = rng.of(&[400u32, 560, 720]);
                let doc_h = h + 1600;
                let mut y = 0i32;
                let mut ys = vec![0u32];
                for _ in 0..10 {
                    y = (y + rng.of(&[40, 80, 120, 180, 240])).min((doc_h - h) as i32);
                    ys.push(y as u32);
                }
                (w, h, doc_h, 0, 0, None, false, None, ys, false)
            }
            "fixed-bands" => {
                let w = rng.of(&[640u32, 900]);
                let h = rng.of(&[540u32, 700]);
                let head = rng.of(&[48u32, 72]);
                let foot = rng.of(&[0u32, 44, 80]);
                let doc_h = h + 1400;
                let mut y = 0i32;
                let mut ys = vec![0u32];
                for _ in 0..9 {
                    y = (y + rng.of(&[60, 100, 150])).min((doc_h - h) as i32);
                    ys.push(y as u32);
                }
                (w, h, doc_h, head, foot, None, false, None, ys, false)
            }
            "backdrop" => {
                let w = rng.of(&[640u32, 840]);
                let h = rng.of(&[500u32, 640]);
                let head = 56u32;
                let step = rng.of(&[75i32, 100, 125, 175]);
                let ys: Vec<u32> = (0..8).map(|k| (k * step) as u32).collect();
                let doc_h = h + ys.last().copied().unwrap_or(0) + 64;
                (
                    w,
                    h,
                    doc_h,
                    head,
                    0,
                    None,
                    false,
                    Some((225u8, seed)),
                    ys,
                    true,
                )
            }
            "narrow-window" => {
                let past = rng.of(&[0usize, 12, 48, 120]);
                let w = 900u32 + past as u32;
                let h = 700u32;
                let head = 60u32;
                let doc_h = h + 1400;
                let step = rng.of(&[50i32, 125, 200]);
                let ys: Vec<u32> = (0..7).map(|k| (k * step) as u32).collect();
                (
                    w,
                    h,
                    doc_h,
                    head,
                    0,
                    Some(900),
                    seed.is_multiple_of(2),
                    Some((225u8, seed + 19)),
                    ys,
                    true,
                )
            }
            "reversals" => {
                let w = 600u32;
                let h = 480u32;
                let doc_h = h + 1200;
                let ys = vec![300, 380, 480, 560, 440, 320, 220, 340, 460];
                (w, h, doc_h, 40, 32, None, false, None, ys, false)
            }
            _ => {
                // recovery: jump far away, then return to prior overlap
                let w = 640u32;
                let h = 480u32;
                let doc_h = h + 2200;
                let ys = vec![0, 120, 240, 1500, 240, 360, 480];
                (w, h, doc_h, 40, 0, None, false, None, ys, false)
            }
        };

    let doc = make_doc(w, doc_h, seed * 31 + 7);
    let hb = (head > 0).then(|| make_band(w, head, seed + 1));
    let fb = (foot > 0).then(|| make_band(w, foot, seed + 2));

    let spec = ViewSpec {
        h,
        head,
        foot,
        header_bar: hb.as_deref(),
        footer_bar: fb.as_deref(),
        scrollbar_x: bar_x,
        backdrop_alpha,
    };

    let view = |k: usize, y: u32| {
        let tick = if moving_beside {
            Some(k as u32 + 1)
        } else {
            None
        };
        slice_view(&doc, y, &spec, tick)
    };

    let first = view(0, scrolls[0]);
    let mut s = Stitcher::with_dpi(&first, 120).unwrap();
    let (mut joined, mut blank, mut waiting, mut lost, mut wrong) = (0, 0, 0, 0, 0);
    let mut us = Vec::with_capacity(scrolls.len());

    for k in 1..scrolls.len() {
        let v = view(k, scrolls[k]);
        let dir = directed.then_some(if scrolls[k] < scrolls[k - 1] {
            Direction::Up
        } else {
            Direction::Down
        });
        let t0 = Instant::now();
        let state = s.push_directed(&v, None, dir);
        us.push(t0.elapsed().as_micros() as u64);
        let want = scrolls[k] as i32 - scrolls[0] as i32;
        match state {
            State::Good => {
                joined += 1;
                if s.position() != want {
                    wrong += 1;
                }
            }
            State::Blank(p) => {
                blank += 1;
                if p != want {
                    wrong += 1;
                }
            }
            State::Waiting => waiting += 1,
            State::Lost => lost += 1,
        }
    }

    // Check interior body rows for opaque families without backdrop blending.
    let mut dirty = 0;
    if wrong == 0 && backdrop_alpha.is_none() && bar_x.is_none() {
        let assembled = s.assembled();
        let first_doc = scrolls[0] as i32 + s.first_row();
        if first_doc >= 0 {
            let start_y = head as usize;
            let end_y = assembled.height().saturating_sub(foot as usize);
            for y in start_y..end_y {
                let doc_y = first_doc as u32 + y as u32;
                if doc_y < doc.height() && assembled.row(y as u32) != doc.row(doc_y) {
                    dirty += 1;
                    break;
                }
            }
        }
    }

    us.sort_unstable();
    CaseRecord {
        seed,
        family: family.to_string(),
        steps: scrolls.len() - 1,
        joined,
        blank,
        waiting,
        lost,
        wrong,
        dirty,
        height: s.height(),
        checksum: fnv1a_rows(&s),
        p50_us: percentile(&us, 1, 2),
        p95_us: percentile(&us, 95, 100),
    }
}

fn parse_range(spec: &str) -> Result<Range<u32>, String> {
    let (a, b) = spec
        .split_once("..")
        .ok_or_else(|| format!("expected start..end, got {spec}"))?;
    let start: u32 = a.parse().map_err(|e| format!("bad range start: {e}"))?;
    let end: u32 = b.parse().map_err(|e| format!("bad range end: {e}"))?;
    if end <= start {
        return Err(format!("empty range {spec}"));
    }
    Ok(start..end)
}

fn load_tsv(path: &Path) -> Result<BTreeMap<(u32, String), CaseRecord>, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        if line.is_empty() || line.starts_with("seed\t") || line.starts_with('#') {
            continue;
        }
        let rec = CaseRecord::from_tsv(line)?;
        map.insert((rec.seed, rec.family.clone()), rec);
    }
    Ok(map)
}

fn write_tsv(path: &Path, records: &[CaseRecord]) -> Result<(), String> {
    let mut f = fs::File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    writeln!(
        f,
        "seed\tfamily\tsteps\tjoined\tblank\twaiting\tlost\twrong\tdirty\theight\tchecksum\tp50_us\tp95_us"
    )
    .map_err(|e| format!("write header: {e}"))?;
    for rec in records {
        writeln!(f, "{}", rec.to_tsv()).map_err(|e| format!("write row: {e}"))?;
    }
    Ok(())
}

fn run_sweep(args: &[String]) -> i32 {
    let mut seeds = 0u32..40;
    let mut family_filter = "all".to_string();
    let mut threads = thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let mut dump_path: Option<PathBuf> = None;
    let mut compare_path: Option<PathBuf> = None;
    let mut max_p95_us: Option<u64> = None;
    let mut max_slowdown_pct: Option<f64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--seeds" if i + 1 < args.len() => {
                seeds = match parse_range(&args[i + 1]) {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("error: {e}");
                        return 2;
                    }
                };
                i += 2;
            }
            "--family" if i + 1 < args.len() => {
                family_filter = args[i + 1].clone();
                i += 2;
            }
            "--threads" if i + 1 < args.len() => {
                threads = args[i + 1].parse().unwrap_or(1).max(1);
                i += 2;
            }
            "--dump" if i + 1 < args.len() => {
                dump_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--compare" if i + 1 < args.len() => {
                compare_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--max-p95-us" if i + 1 < args.len() => {
                max_p95_us = args[i + 1].parse().ok();
                i += 2;
            }
            "--max-slowdown-pct" if i + 1 < args.len() => {
                max_slowdown_pct = args[i + 1].parse().ok();
                i += 2;
            }
            other => {
                eprintln!("unknown option: {other}");
                return 2;
            }
        }
    }

    let families: Vec<&str> = if family_filter == "all" {
        FAMILIES.to_vec()
    } else {
        FAMILIES
            .iter()
            .copied()
            .filter(|f| family_filter.split(',').any(|p| p == *f))
            .collect()
    };
    if families.is_empty() {
        eprintln!("no matching families for {family_filter}");
        return 2;
    }

    let jobs: Vec<(u32, &str)> = seeds
        .flat_map(|s| families.iter().map(move |&f| (s, f)))
        .collect();
    let total_jobs = jobs.len();
    let chunk_size = total_jobs.div_ceil(threads).max(1);

    let t0 = Instant::now();
    let mut records: Vec<CaseRecord> = thread::scope(|scope| {
        let handles: Vec<_> = jobs
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|&(seed, fam)| run_family(seed, fam))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all = Vec::with_capacity(total_jobs);
        for h in handles {
            all.extend(h.join().unwrap());
        }
        all
    });
    let elapsed = t0.elapsed();
    records.sort_by(|a, b| a.seed.cmp(&b.seed).then_with(|| a.family.cmp(&b.family)));

    if let Some(ref p) = dump_path
        && let Err(e) = write_tsv(p, &records)
    {
        eprintln!("error: {e}");
        return 1;
    }

    let total_wrong: usize = records.iter().map(|r| r.wrong).sum();
    let total_dirty: usize = records.iter().map(|r| r.dirty).sum();
    let total_joined: usize = records.iter().map(|r| r.joined).sum();
    let total_steps: usize = records.iter().map(|r| r.steps).sum();
    let mut p95s: Vec<u64> = records.iter().map(|r| r.p95_us).collect();
    p95s.sort_unstable();
    let med_p95 = percentile(&p95s, 1, 2);
    let max_p95 = p95s.last().copied().unwrap_or(0);

    println!(
        "sweep cases={} threads={} wall={:.2}s steps={} joined={} wrong={} dirty={} median_p95={}us max_p95={}us",
        records.len(),
        threads,
        elapsed.as_secs_f64(),
        total_steps,
        total_joined,
        total_wrong,
        total_dirty,
        med_p95,
        max_p95
    );

    let mut failed = total_wrong > 0 || total_dirty > 0;
    if let Some(limit) = max_p95_us
        && max_p95 > limit
    {
        eprintln!("speed fail: max_p95 {max_p95}us > limit {limit}us");
        failed = true;
    }

    if let Some(ref base_path) = compare_path {
        let base = match load_tsv(base_path) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        };
        let mut compared = 0usize;
        let mut regressions = 0usize;
        let mut improvements = 0usize;
        let mut diffs = 0usize;
        let mut base_p95_sum = 0u64;
        let mut cand_p95_sum = 0u64;
        for rec in &records {
            if let Some(b) = base.get(&(rec.seed, rec.family.clone())) {
                compared += 1;
                base_p95_sum += b.p95_us;
                cand_p95_sum += rec.p95_us;
                let regressed = rec.wrong > b.wrong
                    || rec.dirty > b.dirty
                    || (b.wrong == 0 && b.dirty == 0 && rec.joined < b.joined);
                let improved = rec.wrong < b.wrong
                    || rec.dirty < b.dirty
                    || (rec.wrong == 0 && rec.dirty == 0 && rec.joined > b.joined);
                if regressed {
                    regressions += 1;
                    if regressions <= 10 {
                        eprintln!(
                            "REGRESSION seed={} family={}: base(joined={},wrong={},dirty={}) -> cand(joined={},wrong={},dirty={})",
                            rec.seed,
                            rec.family,
                            b.joined,
                            b.wrong,
                            b.dirty,
                            rec.joined,
                            rec.wrong,
                            rec.dirty
                        );
                    }
                } else if improved {
                    improvements += 1;
                }
                if rec.checksum != b.checksum || rec.height != b.height {
                    diffs += 1;
                }
            }
        }
        let slowdown_pct = if base_p95_sum > 0 {
            ((cand_p95_sum as f64 - base_p95_sum as f64) / base_p95_sum as f64) * 100.0
        } else {
            0.0
        };
        println!(
            "diff compared={} regressions={} improvements={} output_diffs={} p95_delta={:+.1}%",
            compared, regressions, improvements, diffs, slowdown_pct
        );
        if regressions > 0 {
            failed = true;
        }
        if let Some(limit) = max_slowdown_pct
            && slowdown_pct > limit
        {
            eprintln!("speed regression: p95_delta {slowdown_pct:+.1}% > +{limit:.1}%");
            failed = true;
        }
    }

    if failed { 1 } else { 0 }
}

fn run_speed(args: &[String]) -> i32 {
    let mut max_p95_us: Option<u64> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--max-p95-us" && i + 1 < args.len() {
            let Ok(limit) = args[i + 1].parse() else {
                eprintln!("--max-p95-us needs a whole number");
                return 2;
            };
            max_p95_us = Some(limit);
            i += 2;
        } else {
            eprintln!("unknown option for speed: {}", args[i]);
            return 2;
        }
    }
    let mut failed = false;
    // 1. 1600x1200 plain scroll (60 frames)
    let doc = make_doc(1600, 1200 + 60 * 100, 42);
    let plain_spec = ViewSpec {
        h: 1200,
        head: 0,
        foot: 0,
        header_bar: None,
        footer_bar: None,
        scrollbar_x: None,
        backdrop_alpha: None,
    };
    let first = slice_view(&doc, 0, &plain_spec, None);
    let mut s = Stitcher::new(&first).unwrap();
    let mut us = Vec::with_capacity(60);
    for k in 1..=60 {
        let f = slice_view(&doc, k * 100, &plain_spec, None);
        let t0 = Instant::now();
        let state = s.push(&f);
        us.push(t0.elapsed().as_micros() as u64);
        assert_eq!(state, State::Good);
    }
    us.sort_unstable();
    let p50 = percentile(&us, 1, 2);
    let p95 = percentile(&us, 95, 100);
    let max = *us.last().unwrap_or(&0);
    println!("speed plain_1600x1200 n=60 p50={p50}us p95={p95}us max={max}us");
    if let Some(limit) = max_p95_us
        && p95 > limit
    {
        failed = true;
    }

    // 2. Narrow window + scrollbar + moving beside (1323x1202, 12 frames)
    let doc_w = make_doc(1323, 1202 + 12 * 125, 99);
    let hb = make_band(1323, 65, 3);
    let narrow_spec = ViewSpec {
        h: 1202,
        head: 65,
        foot: 0,
        header_bar: Some(&hb),
        footer_bar: None,
        scrollbar_x: Some(1287),
        backdrop_alpha: Some((225, 99)),
    };
    let first_w = slice_view(&doc_w, 0, &narrow_spec, Some(1));
    let mut sw = Stitcher::with_dpi(&first_w, 120).unwrap();
    let mut usw = Vec::with_capacity(12);
    for k in 1..=12 {
        let f = slice_view(&doc_w, k * 125, &narrow_spec, Some(k + 1));
        let t0 = Instant::now();
        let state = sw.push_directed(&f, None, Some(Direction::Down));
        usw.push(t0.elapsed().as_micros() as u64);
        assert_eq!(state, State::Good);
    }
    usw.sort_unstable();
    let p95 = percentile(&usw, 95, 100);
    println!(
        "speed narrow_1323x1202 n=12 p50={}us p95={p95}us max={}us",
        percentile(&usw, 1, 2),
        usw.last().copied().unwrap_or(0)
    );
    if let Some(limit) = max_p95_us
        && p95 > limit
    {
        failed = true;
    }
    if failed { 1 } else { 0 }
}

// Joins saved view sequences: reads *.case manifests from --dir.
// Manifest format (comments start with #):
//   size <width> <height> [dpi]
//   frame <scroll_y> <relative_bgra_file> [up|down|none] [pointer_y|none]
fn run_attack(args: &[String]) -> i32 {
    let mut dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--dir" && i + 1 < args.len() {
            dir = Some(PathBuf::from(&args[i + 1]));
            i += 2;
        } else {
            i += 1;
        }
    }
    let Some(dir) = dir else {
        eprintln!("usage: stitch_sweep attack --dir <folder>");
        return 2;
    };
    let mut cases: Vec<PathBuf> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("case"))
            .collect(),
        Err(e) => {
            eprintln!("read dir {}: {e}", dir.display());
            return 1;
        }
    };
    cases.sort();
    if cases.is_empty() {
        eprintln!("no .case files found in {}", dir.display());
        return 2;
    }
    let mut wrong_total = 0usize;
    for case_path in cases {
        let text = match fs::read_to_string(&case_path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("read {}: {e}", case_path.display());
                return 1;
            }
        };
        let mut width = 0u32;
        let mut height = 0u32;
        let mut dpi = 96u32;
        let mut frames: Vec<(i32, PathBuf, Option<Direction>, Option<i32>)> = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.as_slice() {
                ["size", w, h] => {
                    width = w.parse().unwrap_or(0);
                    height = h.parse().unwrap_or(0);
                }
                ["size", w, h, d] => {
                    width = w.parse().unwrap_or(0);
                    height = h.parse().unwrap_or(0);
                    dpi = d.parse().unwrap_or(96);
                }
                ["frame", scroll, file, ..] => {
                    let y: i32 = scroll.parse().unwrap_or(0);
                    let dir_opt = parts.get(3).and_then(|s| match *s {
                        "up" => Some(Direction::Up),
                        "down" => Some(Direction::Down),
                        _ => None,
                    });
                    let ptr_opt = parts.get(4).and_then(|s| s.parse::<i32>().ok());
                    frames.push((y, dir.join(file), dir_opt, ptr_opt));
                }
                _ => {
                    eprintln!("bad line in {}: {line}", case_path.display());
                    return 2;
                }
            }
        }
        if width == 0 || height == 0 || frames.is_empty() {
            eprintln!("incomplete case {}", case_path.display());
            return 2;
        }
        let load = |p: &Path| {
            let bytes = fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            Bgra8Image::from_vec(width, height, width * 4, bytes).unwrap()
        };
        let first = load(&frames[0].1);
        let mut s = Stitcher::with_dpi(&first, dpi)
            .unwrap()
            .with_pointer(frames[0].3);
        let mut wrong = 0usize;
        let mut joined = 0usize;
        for (idx, (scroll, path, dir_opt, ptr_opt)) in frames.iter().enumerate().skip(1) {
            let img = load(path);
            let state = s.push_timed(
                &img,
                *ptr_opt,
                *dir_opt,
                Duration::from_millis(idx as u64 * 100),
            );
            let want = *scroll - frames[0].0;
            if state == State::Good {
                joined += 1;
                if s.position() != want {
                    wrong += 1;
                    println!(
                        "WRONG {} step={} want={} got={}",
                        case_path.display(),
                        idx,
                        want,
                        s.position()
                    );
                }
            }
        }
        wrong_total += wrong;
        println!(
            "attack {} frames={} joined={} wrong={} height={}",
            case_path.file_name().unwrap().to_string_lossy(),
            frames.len(),
            joined,
            wrong,
            s.height()
        );
    }
    if wrong_total > 0 { 1 } else { 0 }
}

fn print_help() {
    println!(
        "Usage: stitch_sweep <command> [options]
Commands:
  sweep   Run deterministic seeded random pages (default)
          --seeds START..END         Seed range (default 0..40)
          --family NAME[,NAME...]    Filter families ({})
          --threads N                Worker threads (default CPU count)
          --dump FILE                Save TSV results for differential checks
          --compare BASE_FILE        Compare against a saved base-commit TSV
          --max-p95-us US            Fail if max p95 push time exceeds US
          --max-slowdown-pct PCT     Fail if compare p95 sum regresses above PCT
  speed   Run repeatable push-latency checks (--max-p95-us US)
  attack  Join saved raw BGRA view sequences, *.case (--dir FOLDER)",
        FAMILIES.join(",")
    );
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("sweep") => run_sweep(args.get(1..).unwrap_or(&[])),
        Some("speed") => run_speed(&args[1..]),
        Some("attack") => run_attack(&args[1..]),
        Some("-h") | Some("--help") | Some("help") => {
            print_help();
            0
        }
        Some(other) if other.starts_with("--") => run_sweep(&args),
        Some(other) => {
            eprintln!("unknown command: {other}");
            print_help();
            2
        }
    };
    process::exit(code);
}

use super::*;
use std::time::Instant;

fn doc(width: u32, h: u32, offset: u32, head: u32, foot: u32) -> Bgra8Image {
    let mut image = Bgra8Image::new_zeroed(width, h).unwrap();
    for (y, row) in image
        .pixels_mut()
        .chunks_exact_mut(width as usize * 4)
        .enumerate()
    {
        let y = y as u32;
        let n = if y < head {
            80000 + y
        } else if y >= h - foot {
            90000 + h - y
        } else {
            y + offset
        };
        for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let value = n.wrapping_mul(0x8912ff).rotate_left(x as u32 % 24) ^ (x as u32 * 139);
            p.copy_from_slice(&(value | 0xff000000).to_le_bytes());
        }
    }
    image
}
fn frame(pos: u32) -> Bgra8Image {
    doc(176, 150, pos, 11, 9)
}
fn exact(a: Bgra8Image, b: Bgra8Image) {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()));
    assert!(a.pixels() == b.pixels(), "document mismatch");
}

#[test]
fn single_frame_and_reversal_with_fixed_bands() {
    exact(Stitcher::new(&frame(0)).unwrap().finish(), frame(0));
    let mut s = Stitcher::new(&frame(80)).unwrap();
    for p in [81, 90, 89, 114, 52, 5, 0, 12, 113, 211, 217] {
        assert_eq!(s.push(&frame(p)), State::Good);
    }
    exact(s.finish(), doc(176, 367, 0, 11, 9));
}
#[test]
fn seeded_random_scroll_paths() {
    let mut seed = 7u32;
    let mut pos = 70;
    let (mut low, mut high) = (pos, pos);
    let mut s = Stitcher::new(&frame(pos)).unwrap();
    for _ in 0..220 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let next = (pos as i32 + (seed % 150) as i32 - 60).max(0) as u32;
        if next != pos {
            assert_eq!(s.push(&frame(next)), State::Good);
        }
        pos = next;
        low = low.min(pos);
        high = high.max(pos);
    }
    exact(s.finish(), doc(176, 150 + high - low, low, 11, 9));
}
#[test]
fn missing_overlap_and_late_reload_recover() {
    let mut s = Stitcher::new(&frame(0)).unwrap();
    assert_eq!(s.push(&frame(200)), State::Lost);
    let mut late = frame(40);
    late.pixels_mut()[35 * 704..55 * 704].fill(4);
    assert_eq!(s.push(&late), State::Lost);
    assert_eq!(s.height(), 150);
    assert_eq!(s.push(&frame(40)), State::Good);
    exact(s.finish(), doc(176, 190, 0, 11, 9));
}
#[test]
fn blank_and_repeated_rows_have_no_unique_alignment() {
    for period in [1, 6, 15] {
        let mut a = frame(0);
        let mut b = frame(1);
        for (n, image) in [&mut a, &mut b].into_iter().enumerate() {
            for (i, row) in image
                .pixels_mut()
                .as_chunks_mut::<704>()
                .0
                .iter_mut()
                .enumerate()
            {
                row.fill(((i + n) % period) as u8);
            }
        }
        let mut s = Stitcher::new(&a).unwrap();
        assert_eq!(s.push(&b), State::Waiting);
        exact(s.finish(), a);
    }
}
#[test]
fn caret_hover_animation_and_scrollbar_do_not_move_seam() {
    let mut s = Stitcher::new(&frame(0)).unwrap();
    let mut a = frame(30);
    for row in a
        .pixels_mut()
        .as_chunks_mut::<704>()
        .0
        .iter_mut()
        .skip(30)
        .take(24)
    {
        row[140..144].fill(255);
        row[680..].fill(99);
    }
    let mut full_width = a.clone();
    full_width.pixels_mut()[50 * 704..52 * 704].fill(44);
    assert_eq!(
        Stitcher::new(&frame(0)).unwrap().push(&full_width),
        State::Lost
    );
    for y in 50..52 {
        a.pixels_mut()[y * 704 + 60..y * 704 + 140].fill(44);
    }
    assert_eq!(s.push(&a), State::Good);
    assert_eq!(s.push(&frame(65)), State::Good);
    exact(s.finish(), doc(176, 215, 0, 11, 9));
}
#[test]
fn elastic_blank_overscroll_is_not_content() {
    let a = doc(176, 150, 0, 0, 0);
    let mut b = a.clone();
    b.pixels_mut().copy_within(..130 * 704, 20 * 704);
    b.pixels_mut()[..20 * 704].fill(0);
    let mut s = Stitcher::new(&a).unwrap();
    assert_eq!(s.push(&b), State::Blank(-20));
    exact(s.finish(), a);
}
#[test]
fn limit_truncates_only_the_new_content() {
    let mut s = Stitcher::new(&frame(0)).unwrap();
    s.limit = 168;
    assert_eq!(s.push(&frame(55)), State::Good);
    assert!(s.full());
    exact(s.finish(), doc(176, 168, 0, 11, 9));
}
#[test]
#[ignore = "synthetic performance measurement"]
fn benchmark() {
    let mut samples = Vec::new();
    let mut s = Stitcher::new(&doc(1600, 1200, 0, 0, 0)).unwrap();
    for i in 1..=188 {
        let f = doc(1600, 1200, 100 * i, 0, 0);
        let t = Instant::now();
        let state = s.push(&f);
        samples.push(t.elapsed().as_secs_f64() * 1000.);
        assert_eq!(state, State::Good);
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "1600x1200 n={} median {:.3} p95 {:.3} ms, height {}, pixel capacity {}",
        samples.len(),
        samples[94],
        samples[178],
        s.height(),
        s.pixel_capacity()
    );
    assert_eq!(s.height(), 20000);
}

#[test]
fn split_smooth_scroll_waits_for_consistent_motion() {
    let first = frame(0);
    let mut s = Stitcher::new(&first).unwrap();
    let mut split = frame(16);
    split.pixels_mut()[74 * 704..].copy_from_slice(&frame(17).pixels()[74 * 704..]);
    assert_eq!(s.push(&split), State::Waiting);
    assert_eq!(s.height(), 150);
    assert_eq!(s.push(&frame(500)), State::Lost);
    assert!(s.at_reference(&first));
    assert_eq!(s.push(&frame(17)), State::Good);
    exact(s.finish(), doc(176, 167, 0, 11, 9));
}
#[test]
fn late_image_replaces_only_a_stationary_blank_placeholder() {
    let mut s = Stitcher::new(&frame(0)).unwrap();
    let mut partial = frame(50);
    partial.pixels_mut()[99 * 704..121 * 704].fill(0);
    assert_eq!(s.push(&partial), State::Good);
    assert_eq!(s.push(&frame(50)), State::Waiting);
    assert_eq!(s.push(&frame(76)), State::Good);
    exact(s.finish(), doc(176, 226, 0, 11, 9));
}
#[test]
fn size_limits_apply_whichever_is_smaller() {
    for (width, limit) in [(1600, 60000), (3840, 26041)] {
        let s = Stitcher::new(&doc(width, 100, 0, 0, 0)).unwrap();
        assert_eq!(s.limit, limit);
    }
}

#[test]
fn late_footer_and_growing_header_do_not_repeat() {
    let mut s = Stitcher::new(&doc(176, 1200, 0, 12, 0)).unwrap();
    for (pos, head, foot) in [
        (100, 12, 0),
        (200, 12, 30),
        (300, 12, 30),
        (400, 24, 30),
        (500, 24, 30),
    ] {
        let state = s.push(&doc(176, 1200, pos, head, foot));
        if state == State::Good {
            assert_eq!(s.height(), (1200 + pos) as usize);
            let truth = doc(176, 1200 + pos, 0, 12, foot);
            assert!(
                (0..1200 + pos).all(|y| s.rows.row(y) == truth.row(y)),
                "wrong join at {pos}"
            );
        }
    }
    assert!(s.height() >= 1500);
}

#[test]
fn blank_margins_are_not_fixed_bands() {
    let make = |pos: u32| {
        let mut f = doc(176, 800, pos, 0, 0);
        for y in 0..800 {
            if y + pos < 180 || (680..860).contains(&(y + pos)) {
                f.pixels_mut()[y as usize * 704..(y as usize + 1) * 704].fill(255);
            }
        }
        f
    };
    let mut s = Stitcher::new(&make(0)).unwrap();
    assert_eq!(s.push(&make(100)), State::Good);
    assert_eq!(s.fixed, Some((0, 0)));
    assert_eq!(s.push(&make(260)), State::Good);
    let expected = make(260);
    for y in 0..800 {
        assert!(s.rows.row(y + 260) == expected.row(y));
    }
}

#[test]
fn still_document_with_moving_tooltip_does_not_grow() {
    let mut first = doc(176, 1200, 0, 0, 0);
    first.pixels_mut()[500 * 704..530 * 704].copy_from_slice(doc(176, 30, 9000, 0, 0).pixels());
    let mut next = first.clone();
    next.pixels_mut()
        .copy_within(504 * 704..530 * 704, 500 * 704);
    let mut s = Stitcher::new(&first).unwrap();
    assert_ne!(s.push(&next), State::Good);
    exact(s.finish(), first);
    let mut still = doc(176, 1200, 0, 0, 0);
    still.pixels_mut().fill(255);
    still.pixels_mut()[800 * 704..806 * 704].copy_from_slice(doc(176, 6, 4000, 0, 0).pixels());
    still.pixels_mut()[1199 * 704..].fill(1);
    still.pixels_mut()[500 * 704..530 * 704].copy_from_slice(doc(176, 30, 9000, 0, 0).pixels());
    let mut s = Stitcher::new(&still).unwrap();
    s.fixed = Some((0, 0));
    let mut shifted = still.clone();
    shifted
        .pixels_mut()
        .copy_within(504 * 704..530 * 704, 500 * 704);
    assert_ne!(s.push(&shifted), State::Good);
    exact(s.finish(), still);
}

#[test]
fn tolerance_counts_pixels_and_caret_recovery_uses_it() {
    let first = doc(176, 300, 0, 0, 0);
    let mut s = Stitcher::new(&first).unwrap();
    assert_eq!(s.push(&doc(176, 300, 1000, 0, 0)), State::Lost);
    let mut blink = first.clone();
    for y in 60..72 {
        blink.pixels_mut()[y * 704 + 100] ^= 1;
    }
    assert!(s.at_reference(&blink));
    blink.pixels_mut()[60 * 704 + 104] ^= 1;
    assert!(!s.at_reference(&blink));
}

#[test]
fn recovery_searches_earlier_boxes_and_allows_reversal() {
    let make = |n| doc(176, 300, n, 9, 15);
    let mut s = Stitcher::new(&make(0)).unwrap();
    for p in (200..=1800).step_by(200) {
        assert_eq!(s.push(&make(p)), State::Good);
    }
    assert_eq!(s.push(&make(2400)), State::Lost);
    assert_eq!(s.push(&make(150)), State::Good);
    assert!(s.at_reference(&make(150)));
    assert_eq!(s.push(&make(0)), State::Good);
    exact(s.finish(), doc(176, 2100, 0, 9, 15));
}

#[test]
fn range_uses_only_verified_body_rows() {
    for h in [300u32, 400, 800, 1200, 1300] {
        for (head, foot) in [(0, 0), (12, 30)] {
            let body = h - head - foot;
            let shift = body - (body / 16).clamp(16, 64);
            let make = |pos| doc(176, h, pos, head, foot);
            let mut s = Stitcher::new(&make(0)).unwrap();
            assert_eq!(s.push(&make(shift + 1)), State::Lost);
            assert_ne!(s.push(&make(shift)), State::Good);
            let mut s = Stitcher::new(&make(0)).unwrap();
            assert_eq!(s.push(&make(shift)), State::Good);
            exact(s.finish(), doc(176, h + shift, 0, head, foot));
        }
    }
}

#[test]
fn both_edges_and_every_digit_affect_the_signature() {
    let a = vec![0; 1600 * 4];
    let sample = Sample(24 * 4);
    for x in [0, 1, 19, 35, 67, 801, 1598, 1599] {
        let mut b = a.clone();
        b[x * 4] = 201;
        assert_ne!(sample.signature(&a), sample.signature(&b));
    }
}

#[test]
fn floating_control_does_not_cover_stored_rows() {
    let page = |pos| {
        let mut f = doc(900, 800, pos, 0, 0);
        for y in 650..706 {
            f.pixels_mut()[y * 3600 + 3100..y * 3600 + 3324].fill(248);
        }
        f
    };
    let mut s = Stitcher::new(&page(0)).unwrap();
    assert_eq!(s.push(&page(100)), State::Good);
    assert_eq!(s.position(), 100);
    assert_eq!(s.push(&doc(900, 800, 200, 0, 0)), State::Good);
    exact(s.finish(), doc(900, 1000, 0, 0, 0));
}

#[test]
fn seeded_wheel_paths_check_each_accepted_join() {
    for h in [300u32, 400, 800, 1300] {
        let mut seed = 741u32;
        let mut pos = 0;
        let mut footer = 0;
        let mut s = Stitcher::new(&doc(176, h, 0, 10, 0)).unwrap();
        for step in 0..32 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let distance = if step == 0 { 100 } else { 100 + seed % 301 };
            let next = pos + distance;
            let foot = if step < 3 { 0 } else { 30 };
            let f = doc(176, h, next, 10, foot);
            if s.push(&f) == State::Good {
                pos = next;
                footer = foot;
                assert_eq!(s.height(), (h + pos) as usize);
                for y in h - distance..h {
                    assert!(s.rows.row(pos + y) == f.row(y));
                }
            } else {
                let mut blink = doc(176, h, pos, 10, footer);
                blink.pixels_mut()[50 * 704 + 104] ^= 1;
                assert!(s.at_reference(&blink));
                s.push(&blink);
            }
            let mut tip = doc(176, h, pos, 10, footer);
            tip.pixels_mut().copy_within(84 * 704..110 * 704, 80 * 704);
            assert_ne!(s.push(&tip), State::Good);
        }
        assert!(pos > h);
        exact(s.finish(), doc(176, h + pos, 0, 10, footer));
    }
}

#[test]
fn scrollbar_tolerance_scales_and_keeps_left_edge() {
    for dpi in [96, 120, 144, 192] {
        let frame = doc(900, 300, 0, 0, 0);
        let sample = Stitcher::with_dpi(&frame, dpi).unwrap().sample;
        assert_eq!(sample.0, dpi as usize);
        let a = frame.row(0);
        let mut b = a.to_vec();
        b[3600 - dpi as usize..].fill(12);
        assert!(sample.matches(a, &b));
        b[..dpi as usize].fill(12);
        assert!(!sample.matches(a, &b));
    }
}

#[test]
fn thin_motion_on_overlap_edge_must_not_join() {
    for n in 3..=5 {
        let mut s = Stitcher::new(&doc(180, 800, 0, 0, 0)).unwrap();
        let mut b = doc(180, 800, 120, 0, 0);
        b.pixels_mut()[(680 - n) * 720..680 * 720].fill(123);
        assert_ne!(s.push(&b), State::Good);
    }
}
#[test]
fn recovery_needs_a_quarter_and_shrinking_bands_release_rows() {
    let mut s = Stitcher::new(&doc(176, 400, 0, 26, 0)).unwrap();
    assert_eq!(s.push(&doc(176, 400, 51, 26, 0)), State::Good);
    assert_eq!(s.push(&doc(176, 400, 155, 10, 0)), State::Good);
    assert_eq!(s.fixed, Some((10, 0)));
    assert_eq!(s.push(&doc(176, 400, 1200, 10, 0)), State::Lost);
    assert_ne!(s.push(&doc(176, 400, 490, 10, 0)), State::Good);
}

#[test]
fn confirmed_blank_tail_keeps_the_reference_without_reindexing() {
    let mut s = Stitcher::new(&doc(160, 400, 0, 0, 0)).unwrap();
    for pos in 1..20 {
        let mut next = doc(160, 400, pos, 0, 0);
        next.pixels_mut()[(400 - pos as usize) * 640..].fill(255);
        assert_eq!(s.push(&next), State::Blank(pos as i32));
        assert!(!s.recovery);
        assert_eq!(s.hashes.len(), 400);
        assert_eq!(s.height(), 400);
    }
    assert_eq!(s.push(&doc(160, 400, 25, 0, 0)), State::Good);
    exact(s.finish(), doc(160, 425, 0, 0, 0));
}

#[test]
#[ignore = "recovery cost at the 60,000-row boundary"]
fn benchmark_recovery() {
    let mut s = Stitcher::new(&doc(1600, 1200, 0, 0, 0)).unwrap();
    for pos in (400..=58800).step_by(400) {
        assert_eq!(s.push(&doc(1600, 1200, pos, 0, 0)), State::Good);
    }
    assert_eq!(s.hashes.len(), 60000);
    // Exercise recovery at the exact limit without the automatic-stop shortcut.
    s.limit += 1;
    let mut samples = Vec::new();
    for n in 0..100 {
        let pos = 1 + (n * 18071) % 58799;
        s.recovery = true;
        let f = doc(1600, 1200, pos, 0, 0);
        let start = Instant::now();
        let state = s.push(&f);
        samples.push(start.elapsed().as_secs_f64() * 1000.);
        assert_eq!(state, State::Good);
        assert_eq!(s.position(), pos as i32);
        assert_eq!(s.height(), 60000);
    }
    samples.sort_by(f64::total_cmp);
    println!(
        "recovery 60000 rows n=100 median={:.3} p95={:.3} max={:.3} ms",
        samples[49], samples[94], samples[99]
    );
}

#[test]
fn footer_shrink_replaces_the_old_band_at_the_join() {
    let mut s = Stitcher::new(&doc(176, 400, 0, 0, 24)).unwrap();
    assert_eq!(s.push(&doc(176, 400, 50, 0, 24)), State::Good);
    assert_eq!(s.push(&doc(176, 400, 120, 0, 8)), State::Good);
    assert_eq!(s.fixed, Some((0, 8)));
    exact(s.finish(), doc(176, 520, 0, 0, 8));
}

#[test]
fn reverse_after_single_row_footer() {
    let mut s = Stitcher::new(&doc(32, 100, 0, 0, 0)).unwrap();
    assert_eq!(s.push(&doc(32, 100, 40, 0, 0)), State::Good);
    let mut next = doc(32, 100, 41, 0, 0);
    next.pixels_mut().copy_within(98 * 128..99 * 128, 99 * 128);
    assert_eq!(s.push(&next), State::Good);
    assert_eq!(s.push(&doc(32, 100, 39, 0, 0)), State::Good);
}

#[test]
fn fuzz_short_reversals() {
    let mut seed = 94873u32;
    let mut rand = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed >> 8
    };
    for _ in 0..2500 {
        let w = 1 + rand() % 13;
        let h = 1 + rand() % 86;
        let mut pos = 200u32;
        let mut s = Stitcher::new(&doc(w, h, pos, 0, 0)).unwrap();
        for _ in 0..40 {
            let shift = 1 + rand() % h;
            pos = if rand() % 2 == 0 {
                pos + shift
            } else {
                pos.saturating_sub(shift)
            };
            let mut f = doc(w, h, pos, rand() % (h / 5 + 1), rand() % (h / 5 + 1));
            match rand() % 7 {
                0 => f = doc(w + 1, h, pos, 0, 0),
                1 => {
                    for byte in f.pixels_mut() {
                        *byte = rand() as u8
                    }
                }
                2 => f.pixels_mut()[(rand() % h * w * 4) as usize..].fill(0),
                _ => {}
            }
            let tick = rand();
            let _ = s.push_timed(
                &f,
                Some((rand() % (h + 6)) as i32 - 3),
                None,
                Duration::from_millis(tick.into()),
            );
            if tick.is_multiple_of(5) {
                s.undo();
            }
            assert!(s.height() >= h as usize);
            assert_eq!(s.hashes.len(), s.height());
            assert_eq!(s.stored_hover.len(), s.height());
            assert_eq!(s.versions.len(), s.height());
            assert_eq!(s.patches.evidence.len(), s.height());
        }
    }
}

#[test]
fn stationary_bars_inside_body_never_repeat() {
    for n in 2..=5 {
        for gap in [10, 100] {
            let make = |pos| {
                let mut f = doc(180, 400, pos, 0, 0);
                f.pixels_mut()[(400 - gap - n) * 720..(400 - gap) * 720].fill(72);
                f
            };
            let mut s = Stitcher::new(&make(0)).unwrap();
            assert_eq!(s.push(&make(80)), State::Lost);
            assert_eq!(s.height(), 400);
        }
    }
}

#[test]
fn only_a_thumb_with_soft_ends_in_a_plain_track_is_a_thin_scrollbar() {
    // 30 columns at the right edge are the zone at 120 dpi. They are a plain
    // track unless a shape draws in them.
    let make = |pos: u32, shape: &dyn Fn(usize, usize) -> Option<u8>| {
        let mut f = doc(400, 600, pos, 0, 0);
        let rows = f.pixels_mut().as_chunks_mut::<1600>().0;
        for (y, row) in rows.iter_mut().enumerate() {
            for (x, px) in row.as_chunks_mut::<4>().0[370..].iter_mut().enumerate() {
                let tone = shape(x, y).unwrap_or(252);
                *px = [tone, tone, tone, 255];
            }
        }
        f
    };
    let found = |shape: &dyn Fn(usize, usize) -> Option<u8>| {
        let f = make(0, shape);
        crate::veil::thumb(30, 400, 0..600, |y| f.row(y))
    };
    let strip = |shape: &dyn Fn(usize, usize) -> Option<u8>| found(shape).map_or(0, |bar| bar.0);
    let thumb = |top: usize| {
        move |x: usize, y: usize| {
            let soft = (y < top + 5 || y >= top + 195) && (x == 16 || x == 26);
            ((16..27).contains(&x) && (top..top + 200).contains(&y)).then_some(if soft {
                200
            } else {
                139
            })
        }
    };
    assert_eq!(found(&thumb(100)), Some((14 * 4, 100..300)));
    assert_eq!(found(&thumb(170)), Some((14 * 4, 170..370)));
    // A card of the same size has square corners, or a border.
    let card =
        |x: usize, y: usize| ((16..27).contains(&x) && (100..300).contains(&y)).then_some(139);
    assert_eq!(strip(&card), 0);
    let framed = |x: usize, y: usize| {
        card(x, y).map(|tone| {
            if x == 16 || y == 100 || y == 299 {
                90
            } else {
                tone
            }
        })
    };
    assert_eq!(strip(&framed), 0);
    // A border is one line. Text is many marks.
    assert_eq!(strip(&|x, _| (20..22).contains(&x).then_some(90)), 0);
    let text = |x: usize, y: usize| {
        (x >= 4 && y % 18 < 12 && (x * 7 + y / 3 * 13).is_multiple_of(5)).then_some(40)
    };
    assert_eq!(strip(&text), 0);
    // A plain margin is not a scrollbar.
    assert_eq!(strip(&|_, _| None), 0);
}

#[test]
fn only_a_solid_track_and_thumb_can_mask_right_edge() {
    let make = |pos: u32, thumb: u32| {
        let mut f = doc(180, 400, pos, 60, 0);
        for (y, row) in f
            .pixels_mut()
            .as_chunks_mut::<720>()
            .0
            .iter_mut()
            .enumerate()
        {
            if (32..60).contains(&y) {
                row.fill(255);
            }
            row[688..].fill(if (thumb..thumb + 40).contains(&(y as u32)) {
                25
            } else {
                194
            });
        }
        f
    };
    let mut s = Stitcher::new(&make(0, 0)).unwrap();
    assert_eq!(s.strip, 32);
    assert_eq!(s.push(&make(100, 27)), State::Good);
    assert_eq!(s.fixed, Some((60, 0)));
    let mut digits = make(0, 0);
    digits.pixels_mut()[719] = 10;
    assert_eq!(Stitcher::new(&digits).unwrap().strip, 0);
}

#[test]
fn recovery_rejects_an_unexplained_digit() {
    let mut s = Stitcher::new(&doc(900, 400, 0, 0, 0)).unwrap();
    assert_eq!(s.push(&doc(900, 400, 999, 0, 0)), State::Lost);
    let mut candidate = doc(900, 400, 80, 0, 0);
    candidate.pixels_mut()[3700..3708].fill(0);
    assert_eq!(s.push(&candidate), State::Lost);
}

#[test]
fn three_weak_rivals_do_not_veto_an_exact_wheel_step() {
    let first = doc(64, 400, 0, 0, 0);
    let mut next = doc(64, 400, 100, 0, 0);
    for (i, prior) in [30, 90, 140].into_iter().enumerate() {
        let y = 320 + 10 * i;
        next.pixels_mut()[y * 256..(y + 2) * 256]
            .copy_from_slice(&first.pixels()[prior * 256..(prior + 2) * 256]);
    }
    let mut s = Stitcher::new(&first).unwrap();
    assert_eq!(s.push(&next), State::Good);
    assert_eq!(s.position(), 100);
    assert_eq!(s.votes.len(), 4);
}

#[test]
fn hover_repairs_only_a_known_highlight() {
    let make = |pos, hover: Option<usize>| {
        let mut f = doc(176, 400, pos, 0, 0);
        for (i, row) in f
            .pixels_mut()
            .as_chunks_mut::<704>()
            .0
            .iter_mut()
            .enumerate()
        {
            let line = (i + pos as usize) / 30;
            row[..500].fill(if hover == Some(line) { 201 } else { 255 });
            if (i + pos as usize) % 30 == 29 {
                row[..500].fill(160);
            }
        }
        f
    };
    let first = make(0, Some(6));
    let next = make(100, Some(10));
    let mut s = Stitcher::new(&first).unwrap();
    assert_eq!(s.push(&next), State::Lost);
    let mut s = Stitcher::new(&first).unwrap().with_pointer(Some(190));
    assert_eq!(s.push_at(&next, Some(210)), State::Good);
    let still = make(100, Some(9));
    assert_eq!(s.push_at(&still, Some(180)), State::Waiting);
    assert!(s.at_reference_at(&still, Some(180)));
    assert!(!s.at_reference(&still));
    let clean = make(100, None);
    assert!((0..400).all(|y| s.rows.row(y + 100) == clean.row(y)));
    let mut changed = make(160, Some(12));
    changed.pixels_mut()[210 * 704 + 560..210 * 704 + 704].fill(0);
    assert_ne!(s.push_at(&changed, Some(210)), State::Good);
}

// Every item has the same three columns. Only the hover tint distinguishes it.
fn repeated_table(pitch: usize, pos: usize, cursor: usize) -> Bgra8Image {
    let mut image = Bgra8Image::new_zeroed(380, 380).unwrap();
    for (y, row) in image
        .pixels_mut()
        .as_chunks_mut::<1520>()
        .0
        .iter_mut()
        .enumerate()
    {
        let item = (pos + y) / pitch;
        let line = (pos + y) % pitch;
        let bg = if line == pitch - 1 {
            [190, 190, 190, 255]
        } else if item == (pos + cursor) / pitch {
            [250, 230, 205, 255]
        } else if pitch == 40 && item % 2 == 1 {
            [242, 242, 242, 255]
        } else {
            [255; 4]
        };
        let pixels = row.as_chunks_mut::<4>().0;
        pixels.fill(bg);
        if (pitch / 2 - 7..pitch / 2 + 7).contains(&line) {
            for col in [12, 128, 266] {
                for i in 0..16 {
                    pixels[col + 4 * i + (line >> (i % 5)) % 4] = [40, 40, 40, 255];
                }
            }
        }
    }
    image
}

#[test]
fn repeated_hover_is_never_a_landmark() {
    let mut accepted = [0; 3];
    for (mode, n) in [120, 40, 40].into_iter().enumerate() {
        for pitch in [32, 40, 48] {
            for seed in 0..n {
                let cursor = 110 + seed * 23 % 150;
                let first = repeated_table(pitch, 0, cursor);
                let mut s = Stitcher::new(&first)
                    .unwrap()
                    .with_pointer(Some(cursor as i32));
                let mut previous = cursor;
                for (i, pos) in [105, 213, 312].into_iter().enumerate() {
                    let current = match mode {
                        0 => cursor,
                        1 => cursor + 9 * (i + 1),
                        _ => cursor + ((i + 1) * 39) % 75,
                    };
                    let reported = if mode == 1 { previous } else { current };
                    let f = repeated_table(pitch, pos, current);
                    let state = s.push_at(&f, Some(reported as i32));
                    if matches!(state, State::Good | State::Blank(_)) || s.height() != 380 {
                        accepted[mode] += 1;
                        break;
                    }
                    previous = current;
                }
            }
        }
    }
    assert_eq!(
        accepted, [0; 3],
        "accepted repeated tables (fixed, stale, moving)"
    );
}

#[test]
fn translucent_stationary_bar_rejects_the_frame() {
    let mut failures = vec![];
    for thickness in [2, 3, 5] {
        for opacity in [30, 50, 70] {
            let make = |pos| {
                let mut image = doc(380, 380, pos, 0, 0);
                for px in image
                    .pixels_mut()
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .skip(320 * 380)
                    .take(thickness * 380)
                {
                    for c in &mut px[..3] {
                        *c = ((u32::from(*c) * (100 - opacity) + 128 * opacity) / 100) as u8;
                    }
                }
                image
            };
            let first = make(0);
            let mut s = Stitcher::new(&first).unwrap();
            for pos in [171, 285] {
                if s.push(&make(pos)) != State::Lost || s.height() != 380 {
                    failures.push((thickness, opacity, pos));
                    break;
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn recovery_excludes_hover_after_the_viewport_moves() {
    let make = |pos| {
        let mut f = doc(64, 380, pos, 0, 0);
        for (i, row) in f
            .pixels_mut()
            .as_chunks_mut::<256>()
            .0
            .iter_mut()
            .enumerate()
        {
            row[..4].fill(if (i + pos as usize) % 32 == 31 {
                140
            } else {
                255
            });
        }
        f
    };
    let mut s = Stitcher::new(&make(0)).unwrap().with_pointer(Some(145));
    assert_eq!(s.push_at(&make(120), Some(145)), State::Good);
    assert_eq!(s.push(&make(1200)), State::Lost);
    assert_eq!(s.push(&make(0)), State::Good);
    // The original mask is 96..191. The second mask maps to 224..319.
    assert_eq!(s.votes.get(&0), Some(&(380 - 95 - 95)));
}

fn panes(left: usize, right: usize, offset: usize, blink: bool) -> Bgra8Image {
    let mut frame = Bgra8Image::new_zeroed(1200, 800).unwrap();
    const DIGITS: [u16; 10] = [
        0o75557, 0o26227, 0o71747, 0o71717, 0o55711, 0o74717, 0o74757, 0o71111, 0o75757, 0o75717,
    ];
    for (y, row) in frame
        .pixels_mut()
        .as_chunks_mut::<4800>()
        .0
        .iter_mut()
        .enumerate()
    {
        row.fill(255);
        for (x0, x1, line) in [
            (0, left, y),
            (left, 1200 - right, y + offset),
            (1200 - right, 1200, y),
        ] {
            let dy = line % 22;
            if dy >= 15 {
                continue;
            }
            for x in x0..x1 {
                let dx = (x - x0) % 106;
                let number = (line / 22 + 1001) * 103 + (x - x0) / 106;
                if dx < 84
                    && dx % 14 < 9
                    && DIGITS[number / 10usize.pow((dx / 14) as u32) % 10]
                        & (1 << (dy / 3 * 3 + dx % 14 / 3))
                        != 0
                {
                    row[4 * x..4 * x + 3].fill([68, 26, 45][dy % 3]);
                }
            }
        }
        if blink && (55..78).contains(&y) {
            row[30..211].fill(122)
        }
    }
    frame
}

#[test]
fn scrolling_text_between_fixed_panes() {
    let mut failures = 0;
    for (l, r, animated) in [
        (250, 0, false),
        (0, 250, false),
        (250, 250, false),
        (250, 0, true),
    ] {
        let mut s = Stitcher::new(&panes(l, r, 0, false)).unwrap();
        let mut joined = 0;
        for (i, y) in [10, 70, 190, 490, 370, 70, 10, 0].into_iter().enumerate() {
            let f = panes(l, r, y, animated && i % 2 == 1);
            if s.push(&f) == State::Good {
                assert_eq!(s.position(), y as i32);
                joined += 1;
            }
        }
        let returned = s.at_reference(&panes(l, r, 0, animated));
        println!(
            "left={l} right={r} animated={animated} joined={joined}/8 height={} returned={returned}",
            s.height()
        );
        if joined != 8 || s.height() != 1290 || !returned {
            failures += 1
        }
    }
    assert_eq!(failures, 0);
}

#[path = "../../../tools/scroll-corpus/chat.rs"]
mod chat;

#[test]
fn chat_overlay() {
    check_chat(chat::layouts().filter(|c| c.h == 600 && c.narrow && c.glass && !c.dark));
}
#[test]
#[ignore = "all synthetic chat layouts"]
fn chat_matrix() {
    check_chat(chat::layouts());
}
fn check_chat(layouts: impl Iterator<Item = chat::Chat>) {
    let mut doc = doc(900, 3500, 0, 0, 0);
    let mut total = 0;
    let mut amber = 0;
    let mut complete = 0;
    let mut times = Vec::new();
    for c in layouts {
        total += 1;
        if c.dark {
            for b in doc.pixels_mut().iter_mut() {
                *b = 255 - *b;
            }
        }
        let mut s = Stitcher::new(&c.frame(&doc, 0, 0)).unwrap();
        let mut ok = true;
        for (i, y) in chat::PATH.into_iter().enumerate().skip(1) {
            let f = c.frame(&doc, y, i);
            let start = Instant::now();
            let state = s.push(&f);
            times.push(start.elapsed().as_secs_f64() * 1000.);
            if state != State::Good {
                amber += 1;
                if ok {
                    println!(
                        "failed {c:?} step={i} offset={} bands={:?}",
                        s.position(),
                        s.fixed
                    );
                }
                ok = false;
            } else {
                assert_eq!(s.position(), y as i32);
                let start = if c.side { 1000 } else { 0 };
                let footer = if i < 4 { 110 } else { 144 };
                for r in 42..s.height() as u32 - footer {
                    assert!(
                        s.assembled().row(r)[start..] == doc.row(r)[start..],
                        "false body row {r} step {i} {c:?} bands={:?}",
                        s.fixed
                    );
                }
                let edge = i.min(5);
                let outer = c.frame(&doc, chat::PATH[edge], edge);
                for depth in 1..=footer {
                    assert!(
                        s.assembled().row(s.height() as u32 - depth)[start..]
                            == outer.row(c.h - depth)[start..],
                        "wrong bottom {depth} at {i}"
                    );
                }
            }
        }
        assert_ne!(s.push(&c.frame(&doc, 2000, 10)), State::Good);
        let back = c.frame(&doc, 0, 11);
        let _ = s.push(&back);
        ok &= s.at_reference(&back) && s.position() == 0 && s.height() == c.h as usize + 600;
        complete += usize::from(ok);
        if c.dark {
            for b in doc.pixels_mut().iter_mut() {
                *b = 255 - *b;
            }
        }
    }
    times.sort_by(f64::total_cmp);
    println!(
        "chat sessions={total} complete={complete} amber={amber} median={:.3}ms p95={:.3}ms",
        times[times.len() / 2],
        times[times.len() * 95 / 100]
    );
    assert_eq!(complete, total);
}

fn verify_edges(steps: &[(u32, usize, usize, u8)]) {
    let source = doc(900, 1900, 0, 0, 0);
    let c = chat::Chat {
        h: 600,
        narrow: true,
        dark: false,
        side: false,
        glass: false,
    };
    let (first, mut head, mut foot, _) = steps[0];
    let mut low = first;
    let mut high = first;
    let mut s = Stitcher::new(&c.layers(&source, first, 0, head, foot, 0)).unwrap();
    for (i, &(pos, h, f, overlay)) in steps.iter().enumerate().skip(1) {
        let frame = c.layers(&source, pos, i, h, f, overlay);
        let state = s.push(&frame);
        if state != State::Good {
            assert!(
                overlay != 0 || (i + 1 < steps.len() && (h != head || f != foot)),
                "step={i} pos={pos} {:?} {:?}",
                s.fixed,
                s.rejection()
            );
            continue;
        }
        assert_eq!(s.position(), pos as i32 - first as i32);
        if pos < low {
            low = pos;
            head = h;
        }
        if pos > high {
            high = pos;
            foot = f;
        }
        assert_eq!(s.height() as u32, high - low + 600);
        for y in head..s.height() - foot {
            assert!(
                s.assembled().row(y as u32) == source.row(low + y as u32),
                "changed document row {} at position {pos} bands {:?}",
                low + y as u32,
                s.fixed
            );
        }
        if low == first {
            assert!(
                (0..head).all(|y| s.assembled().row(y as u32) == source.row(y as u32)),
                "changed initial header at {pos}"
            );
        }
    }
}
#[test]
fn edge_footer_shrinks_before_reversal() {
    verify_edges(&[
        (0, 42, 110, 0),
        (100, 42, 110, 0),
        (200, 42, 160, 0),
        (300, 42, 160, 0),
        (400, 42, 110, 0),
        (250, 42, 110, 0),
    ]);
}
#[test]
fn edge_header_shrinks() {
    verify_edges(&[(0, 90, 110, 0), (100, 90, 110, 0), (200, 42, 110, 0)]);
}
#[test]
fn edge_button_appears() {
    verify_edges(&[
        (600, 42, 110, 0),
        (500, 42, 110, 1),
        (400, 42, 110, 1),
        (500, 42, 110, 0),
        (600, 42, 110, 0),
    ]);
}
#[test]
fn edge_streamed_text() {
    verify_edges(&[
        (600, 42, 110, 0),
        (500, 42, 110, 2),
        (400, 42, 110, 2),
        (500, 42, 110, 0),
        (600, 42, 110, 0),
    ]);
}
#[test]
fn edge_right_menu_with_inner_scrollbar() {
    let side = doc(900, 600, 0, 0, 0);
    let make = |pos: usize| {
        let mut f = doc(900, 600, pos as u32, 0, 0);
        for (y, row) in f
            .pixels_mut()
            .as_chunks_mut::<3600>()
            .0
            .iter_mut()
            .enumerate()
        {
            row[650 * 4..].copy_from_slice(&side.row(y as u32)[650 * 4..]);
            row[634 * 4..650 * 4].fill(if (180 + pos / 10..180 + pos / 10 + 60).contains(&y) {
                90
            } else {
                228
            });
        }
        f
    };
    let mut s = Stitcher::new(&make(0)).unwrap();
    for y in [10, 100, 200, 300, 200, 0] {
        assert_eq!(
            s.push(&make(y)),
            State::Good,
            "pos={y} cause={:?} {:?}",
            s.rejection(),
            s.columns
        );
        assert_eq!(s.position(), y as i32);
    }
}

#[test]
fn edge_changes_after_a_confirmed_join() {
    for transient in [1, 2] {
        verify_edges(&[
            (600, 42, 110, 0),
            (500, 42, 110, 0),
            (400, 42, 110, transient),
            (300, 42, 110, transient),
            (400, 42, 110, 0),
            (300, 42, 110, 0),
            (500, 42, 110, 0),
            (600, 42, 110, 0),
        ]);
    }
    verify_edges(&[
        (0, 42, 110, 0),
        (100, 42, 110, 0),
        (200, 90, 110, 0),
        (300, 90, 110, 0),
        (400, 42, 110, 0),
        (250, 42, 110, 0),
    ]);
}
#[test]
fn wheel_down_rejects_minus_23_and_minus_10() {
    for shift in [23, 10] {
        let start = doc(128, 380, 100, 0, 0);
        let up = doc(128, 380, 100 - shift, 0, 0);
        let mut pixels = Stitcher::new(&start).unwrap();
        assert_eq!(pixels.push(&up), State::Good);
        assert_eq!(pixels.position(), -(shift as i32));
        let mut s = Stitcher::new(&doc(128, 380, 0, 0, 0)).unwrap();
        for y in [50, 100] {
            assert_eq!(
                s.push_directed(&doc(128, 380, y, 0, 0), None, Some(Direction::Down)),
                State::Good
            );
        }
        assert_eq!(
            s.push_directed(&up, None, Some(Direction::Down)),
            State::Lost
        );
        assert_eq!(s.position(), 100);
        assert_eq!(s.height(), 480);
        assert_eq!(s.push_directed(&up, None, Some(Direction::Up)), State::Good);
    }
}

#[test]
fn undo_groups_both_ends_and_requires_return() {
    let make = |y: i32| doc(176, 260, (1000 + y) as u32, 12, 18);
    let mut s = Stitcher::new(&make(0)).unwrap();
    assert!(!s.undo());
    for (t, y) in [
        (0, 60),
        (399, 130),
        (799, 230),
        (891, 100),
        (1020, -40),
        (1200, -100),
    ] {
        assert_eq!(
            s.push_timed(&make(y), None, None, Duration::from_millis(t)),
            State::Good
        );
    }
    assert_eq!(s.height(), 590);
    assert!(s.undo());
    assert_eq!(s.height(), 390);
    assert_eq!(s.push(&make(-100)), State::Lost);
    assert_eq!(s.height(), 390);
    assert_eq!(s.push(&make(60)), State::Good);
    assert_eq!(s.position(), 60);
    assert!(s.undo());
    assert!(!s.undo());
    assert_eq!(s.height(), 260);
    assert!(s.at_reference(&make(0)));
    assert_eq!(s.index, Stitcher::new(&make(0)).unwrap().index);
    exact(s.finish(), make(0));
}

#[test]
fn undo_chat_from_bottom_with_side_and_composer() {
    let c = chat::Chat {
        h: 600,
        narrow: true,
        side: true,
        glass: true,
        dark: false,
    };
    let source = doc(900, 1600, 0, 0, 0);
    let mut s = Stitcher::new(&c.frame(&source, 600, 0)).unwrap();
    for (i, y) in [540, 440, 360, 260].into_iter().enumerate() {
        assert_eq!(
            s.push_timed(
                &c.frame(&source, y, i + 1),
                None,
                Some(Direction::Up),
                Duration::from_millis([0, 120, 650, 760][i])
            ),
            State::Good,
            "step {i} {:?} bands {:?} columns {:?}",
            s.rejection(),
            s.fixed,
            s.columns
        );
    }
    assert!(s.undo());
    assert_eq!(s.height(), 760);
    assert_eq!(s.push(&c.layers(&source, 260, 5, 42, 110, 0)), State::Lost);
    assert!(s.at_reference(&c.layers(&source, 440, 6, 42, 110, 0)));
    assert_eq!(s.position(), -160);
    for y in 42..650 {
        assert!(s.assembled().row(y)[1000..] == source.row(y + 440)[1000..]);
    }
    assert!(s.undo());
    assert_eq!(s.height(), 600);
    assert!(s.at_reference(&c.layers(&source, 600, 7, 42, 110, 0)));
}

#[test]
fn undo_restores_exact_moving_edges() {
    let c = chat::Chat {
        h: 600,
        narrow: true,
        side: true,
        glass: true,
        dark: true,
    };
    let source = doc(900, 2000, 0, 0, 0);
    for steps in [
        [600, 500, 400, 300, 200],
        [200, 300, 400, 500, 600],
        [400, 300, 400, 500, 600],
    ] {
        let first = c.layers(&source, steps[0], 0, 42, 110, 0);
        let mut s = Stitcher::new(&first).unwrap();
        let mut midway = None;
        for (i, pos) in steps.into_iter().enumerate().skip(1) {
            let frame = c.layers(
                &source,
                pos,
                i,
                42,
                if i == 4 && steps[0] == 200 { 144 } else { 110 },
                0,
            );
            let state = s.push_timed(
                &frame,
                None,
                None,
                Duration::from_millis([0, 0, 100, 550, 720][i]),
            );
            assert_eq!(state, State::Good, "{steps:?} {pos} {:?}", s.rejection());
            if i == 2 {
                midway = Some((
                    (0..s.height() as u32)
                        .flat_map(|y| s.assembled().row(y).iter().copied())
                        .collect::<Vec<_>>(),
                    s.index.clone(),
                ));
            }
        }
        let (expected, index) = midway.unwrap();
        assert!(s.undo());
        assert!(
            (0..s.height() as u32)
                .flat_map(|y| s.assembled().row(y).iter().copied())
                .collect::<Vec<_>>()
                == expected,
            "changed retained rows after first Undo {steps:?}"
        );
        assert_eq!(s.index, index);
        assert!(s.undo());
        assert!(!s.undo());
        exact(s.finish(), first);
    }
}

mod patches;

#[test]
fn learn_both_wheel_signs_in_both_directions() {
    use Direction::*;
    let page = |p: i32| doc(128, 380, (500 + p) as u32, 0, 0);
    for d in [-1, 1] {
        for raw in [Down, Up] {
            let mut s = Stitcher::new(&page(0)).unwrap();
            assert_eq!(s.push_directed(&page(50 * d), None, Some(raw)), State::Good);
            assert_eq!(
                s.push_directed(&page(100 * d), None, Some(raw)),
                State::Good
            );
            assert_eq!(s.push_directed(&page(90 * d), None, Some(raw)), State::Lost);
            assert!(s.vetoed());
            assert_eq!(s.position(), 100 * d);
            // A conflict disables the check for this session.
            for p in [80, 70, 60, 120, 110, 100] {
                assert_eq!(s.push_directed(&page(p * d), None, Some(raw)), State::Good);
                assert!(!s.vetoed());
            }
            let mut mixed = Stitcher::new(&page(0)).unwrap();
            for p in [10, -20, 20, -30] {
                assert_eq!(
                    mixed.push_directed(&page(p * d), None, Some(raw)),
                    State::Good
                );
            }
        }
    }
}

/// Paints a textured stationary header band with a clear horizontal boundary so `fixed_tiles`
/// recognizes it as UI rather than a flat margin.
fn paint_header_band(frame: &mut Bgra8Image, rows: Range<u32>, seed: u32) {
    let w = frame.width() as usize;
    let stride = w * 4;
    for y in rows.clone() {
        let row = &mut frame.pixels_mut()[y as usize * stride..(y as usize + 1) * stride];
        let is_border = y == rows.start || y + 1 == rows.end;
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            if is_border {
                *px = [60, 70, 80, 255];
            } else if (40..220).contains(&x) && (y - rows.start >= 8) && (rows.end - y > 8) {
                // Distinct textured button/title badge inside the header bar.
                let v = seed
                    .wrapping_add(y * 17)
                    .wrapping_mul(0x45d9f3b)
                    .rotate_left((x as u32) % 16)
                    ^ (x as u32 * 73);
                px.copy_from_slice(&(v | 0xff00_0000).to_le_bytes());
            } else {
                let shade = ((seed * 19 + (y - rows.start) / 4) % 40 + 210) as u8;
                *px = [
                    shade,
                    shade.saturating_sub(6),
                    shade.saturating_sub(12),
                    255,
                ];
            }
        }
    }
}

#[test]
fn tall_stacked_top_headers_above_one_third_stitch_cleanly() {
    // Variant A: 900x900 viewport with 3 stacked top bars totaling 360px (40% of h, foot = 0)
    // and a 4px shadow line appearing right below the third bar once scrolled.
    let make_shadowed = |pos: u32| {
        let mut f = doc(900, 900, pos, 360, 0);
        paint_header_band(&mut f, 0..120, 1);
        paint_header_band(&mut f, 120..240, 2);
        paint_header_band(&mut f, 240..360, 3);
        if pos > 0 {
            let stride = 900 * 4;
            for y in 360..364 {
                let row = &mut f.pixels_mut()[y * stride..(y + 1) * stride];
                for px in row.as_chunks_mut::<4>().0.iter_mut() {
                    px[0] = px[0].saturating_sub(24);
                    px[1] = px[1].saturating_sub(24);
                    px[2] = px[2].saturating_sub(24);
                }
            }
        }
        f
    };
    let mut s = Stitcher::new(&make_shadowed(0)).unwrap();
    for pos in [100, 200, 300, 400] {
        assert_eq!(
            s.push(&make_shadowed(pos)),
            State::Good,
            "shadowed 360px stacked header failed at pos={pos} rej={:?} fixed={:?}",
            s.rejection(),
            s.fixed
        );
        assert_eq!(s.position(), pos as i32);
    }
    let assembled = s.finish();
    assert_eq!(assembled.height(), 1300);
    let truth = doc(900, 1300, 0, 360, 0);
    for y in 364..1300 {
        assert_eq!(
            assembled.row(y),
            truth.row(y),
            "body row mismatch at y={y} (shadowed stacked headers)"
        );
    }

    // Variant B: 900x900 viewport with 3 stationary stacked top bars totaling 460px (> h/2,
    // 440px contiguous scrolling body remaining, foot = 0).
    let make_tall = |pos: u32| {
        let mut f = doc(900, 900, pos, 460, 0);
        paint_header_band(&mut f, 0..160, 11);
        paint_header_band(&mut f, 160..310, 12);
        paint_header_band(&mut f, 310..460, 13);
        f
    };
    let mut s2 = Stitcher::new(&make_tall(0)).unwrap();
    for pos in [100, 200, 300, 400] {
        assert_eq!(
            s2.push(&make_tall(pos)),
            State::Good,
            "460px stationary stacked header failed at pos={pos} rej={:?} fixed={:?}",
            s2.rejection(),
            s2.fixed
        );
        assert_eq!(s2.position(), pos as i32);
    }
    let assembled2 = s2.finish();
    assert_eq!(assembled2.height(), 1300);
    let truth2 = doc(900, 1300, 0, 460, 0);
    for y in 460..1300 {
        assert_eq!(
            assembled2.row(y),
            truth2.row(y),
            "body row mismatch at y={y} (460px stacked headers)"
        );
    }
}

#[test]
fn top_only_sticky_header_with_shadow_or_shrink_stitches_cleanly() {
    // Variant A: 900x800 viewport, 160px top header adding an 8px shaded drop-shadow on pos > 0, foot = 0.
    let make_shadow = |pos: u32| {
        let mut f = doc(900, 800, pos, 160, 0);
        paint_header_band(&mut f, 0..160, 21);
        if pos > 0 {
            let stride = 900 * 4;
            for y in 160..168 {
                let row = &mut f.pixels_mut()[y * stride..(y + 1) * stride];
                for px in row.as_chunks_mut::<4>().0.iter_mut() {
                    px[0] = px[0].saturating_sub(28);
                    px[1] = px[1].saturating_sub(28);
                    px[2] = px[2].saturating_sub(28);
                }
            }
        }
        f
    };
    let mut s = Stitcher::new(&make_shadow(0)).unwrap();
    for pos in [100, 200, 300, 400] {
        assert_eq!(
            s.push(&make_shadow(pos)),
            State::Good,
            "shadowed top header failed at pos={pos} rej={:?} fixed={:?}",
            s.rejection(),
            s.fixed
        );
        assert_eq!(s.position(), pos as i32);
    }
    let assembled = s.finish();
    assert_eq!(assembled.height(), 1200);
    let truth = doc(900, 1200, 0, 160, 0);
    for y in 168..1200 {
        assert_eq!(
            assembled.row(y),
            truth.row(y),
            "shadow variant mismatch y={y}"
        );
    }

    // Variant B: 900x800 viewport, foot = 0. Frame 0 has a 200px header (80px nav + 120px hero);
    // on scroll (pos > 0), the hero collapses to a 40px compact bar (total 120px header, where
    // 0..80 stays stationary and 80..120 is the new compact bar while 120..800 scrolls).
    let make_shrink = |pos: u32| {
        let head = if pos == 0 { 200 } else { 120 };
        let mut f = doc(900, 800, pos, head, 0);
        paint_header_band(&mut f, 0..80, 31);
        if pos == 0 {
            paint_header_band(&mut f, 80..200, 32);
        } else {
            paint_header_band(&mut f, 80..120, 33);
        }
        f
    };
    let mut s2 = Stitcher::new(&make_shrink(0)).unwrap();
    for pos in [100, 200, 300, 400] {
        assert_eq!(
            s2.push(&make_shrink(pos)),
            State::Good,
            "shrinking top header failed at pos={pos} rej={:?} fixed={:?}",
            s2.rejection(),
            s2.fixed
        );
        assert_eq!(s2.position(), pos as i32);
    }
    let assembled2 = s2.finish();
    assert_eq!(assembled2.height(), 1200);
    let truth2 = doc(900, 1200, 0, 200, 0);
    for y in 200..1200 {
        assert_eq!(
            assembled2.row(y),
            truth2.row(y),
            "shrink variant mismatch y={y}"
        );
    }
}

#[test]
fn mid_scroll_sticky_subheader_pins_and_continues_stitching() {
    // 900x800 viewport starting with fixed = (0, 0). Joins cleanly at +100, +200, +300;
    // then at +400 a 64px sticky "Results" sub-header pins at y=0..64 while scrolling continues
    // through +500, +600, +700.
    let make = |pos: u32| {
        let mut f = doc(900, 800, pos, 0, 0);
        if pos >= 400 {
            paint_header_band(&mut f, 0..64, 41);
        }
        f
    };
    let mut s = Stitcher::new(&make(0)).unwrap();
    for pos in [100, 200, 300] {
        assert_eq!(s.push(&make(pos)), State::Good);
        assert_eq!(s.fixed, Some((0, 0)));
    }
    // At most 1 frame to learn the newly pinned bar at pos=400, then State::Good on 500, 600, 700.
    let st400 = s.push(&make(400));
    assert!(
        matches!(st400, State::Good | State::Lost),
        "unexpected state at pos=400: {st400:?}"
    );
    for pos in [500, 600, 700] {
        assert_eq!(
            s.push(&make(pos)),
            State::Good,
            "mid-scroll sticky sub-header failed at pos={pos} rej={:?} fixed={:?}",
            s.rejection(),
            s.fixed
        );
        assert_eq!(s.position(), pos as i32);
    }
    let assembled = s.finish();
    assert_eq!(assembled.height(), 1500);
    let truth = doc(900, 1500, 0, 0, 0);
    for y in 0..1500 {
        assert_eq!(
            assembled.row(y),
            truth.row(y),
            "mid-scroll sticky sub-header row mismatch at y={y}"
        );
    }
}

#[test]
fn two_pane_stacked_layout_over_half_height_stitches_middle_body() {
    // 900x1000 viewport: 100px top header + 450px scrolling middle body + 450px stationary
    // bottom box (top + bottom = 550 > h/2, remaining body = 450px).
    let make = |pos: u32| {
        let mut f = doc(900, 1000, pos, 100, 450);
        paint_header_band(&mut f, 0..100, 51);
        paint_header_band(&mut f, 550..1000, 52);
        f
    };
    let mut s = Stitcher::new(&make(0)).unwrap();
    for pos in [100, 200, 300] {
        assert_eq!(
            s.push(&make(pos)),
            State::Good,
            "two-pane stacked layout failed at pos={pos} rej={:?} fixed={:?}",
            s.rejection(),
            s.fixed
        );
        assert_eq!(s.position(), pos as i32);
    }
    let assembled = s.finish();
    assert_eq!(assembled.height(), 1300);
    let truth = doc(900, 1300, 0, 100, 450);
    for y in 100..850 {
        assert_eq!(
            assembled.row(y),
            truth.row(y),
            "two-pane middle body mismatch at y={y}"
        );
    }
}

#[test]
fn top_header_above_right_edge_scrollbar_stitches_cleanly() {
    // 900x800 viewport: 160px textured top header (no scrollbar in header) + 640px scrolling
    // body with a 16px right-edge scrollbar (track + moving thumb + track).
    let make = |pos: u32| {
        let mut f = doc(900, 800, pos, 160, 0);
        paint_header_band(&mut f, 0..160, 61);
        let stride = 900 * 4;
        let thumb_start = 180 + (pos as usize) / 2;
        let thumb_end = (thumb_start + 180).min(790);
        for y in 160..800 {
            let row = &mut f.pixels_mut()[y * stride..(y + 1) * stride];
            let c = if (thumb_start..thumb_end).contains(&y) {
                [90, 90, 90, 255]
            } else {
                [225, 225, 225, 255]
            };
            for px in row[(900 - 16) * 4..].as_chunks_mut::<4>().0.iter_mut() {
                *px = c;
            }
        }
        f
    };
    let mut s = Stitcher::new(&make(0)).unwrap();
    for pos in [100, 200, 300, 400] {
        assert_eq!(
            s.push(&make(pos)),
            State::Good,
            "top header above scrollbar failed at pos={pos} rej={:?} fixed={:?} strip={}",
            s.rejection(),
            s.fixed,
            s.strip
        );
        assert_eq!(s.position(), pos as i32);
    }
    assert!(
        s.strip >= 16 * 4,
        "expected body scrollbar strip >= 64 bytes, got {}",
        s.strip
    );
    let assembled = s.finish();
    assert_eq!(assembled.height(), 1200);
    let truth = doc(900, 1200, 0, 160, 0);
    for y in 160..1200 {
        assert_eq!(
            &assembled.row(y)[..(900 - 16) * 4],
            &truth.row(y)[..(900 - 16) * 4],
            "body row mismatch at y={y} (header above scrollbar)"
        );
    }

    // Also verify a tall thumb sweeping across nearly the entire overlap, where without body
    // scrollbar masking fewer than MIN_ANCHORS rows share the same right-edge color and join fails.
    let make_tall_thumb = |pos: u32, thumb_start: usize| {
        let mut f = doc(900, 800, pos, 160, 0);
        paint_header_band(&mut f, 0..160, 62);
        let stride = 900 * 4;
        let thumb_end = thumb_start + 320;
        for y in 160..800 {
            let row = &mut f.pixels_mut()[y * stride..(y + 1) * stride];
            let c = if (thumb_start..thumb_end).contains(&y) {
                [90, 90, 90, 255]
            } else {
                [225, 225, 225, 255]
            };
            for px in row[(900 - 16) * 4..].as_chunks_mut::<4>().0.iter_mut() {
                *px = c;
            }
        }
        f
    };
    let mut s2 = Stitcher::new(&make_tall_thumb(0, 160)).unwrap();
    assert_eq!(
        s2.push(&make_tall_thumb(320, 164)),
        State::Good,
        "tall-thumb scrollbar below header failed rej={:?} fixed={:?} strip={}",
        s2.rejection(),
        s2.fixed,
        s2.strip
    );
    assert_eq!(s2.position(), 320);
    assert!(s2.strip >= 16 * 4);
}
mod backdrop;
mod cards;
mod overlay;
mod veil;
mod window;

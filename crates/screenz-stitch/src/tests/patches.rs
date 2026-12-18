use super::*;
fn view() -> chat::Chat {
    chat::Chat {
        h: 600,
        narrow: true,
        side: true,
        glass: true,
        dark: false,
    }
}
#[test]
fn growing_composer_does_not_block_upward_motion() {
    let c = view();
    let src = doc(900, 1800, 0, 0, 0);
    let start = c.scene(&src, 700, 6, 0);
    let mut s = Stitcher::new(&start).unwrap();
    for (i, y) in [600, 500, 400, 300, 200, 100, 0].into_iter().enumerate() {
        let f = c.scene(&src, y, 6, i + 7);
        assert_eq!(s.push(&f), State::Good, "step {i} {:?}", s.rejection());
        assert_eq!(s.position(), y as i32 - 700);
        for d in 1..=110 {
            assert!(s.assembled().row(s.height() as u32 - d) == start.row(c.h - d));
        }
    }
}
#[test]
fn new_button_leaves_no_trace_after_next_view() {
    let c = view();
    let src = doc(900, 1500, 0, 0, 0);
    let mut s = Stitcher::new(&c.scene(&src, 0, 5, 0)).unwrap();
    for (y, i) in [(100, 1), (200, 3), (300, 4), (400, 10)] {
        assert_eq!(
            s.push(&c.scene(&src, y, 5, i)),
            State::Good,
            "pos {y} {:?}",
            s.rejection()
        );
        assert_eq!(s.position(), y as i32);
    }
    for y in 42..890 {
        assert!(
            s.assembled().row(y)[1000..] == src.row(y)[1000..],
            "foreign row {y}"
        );
    }
}
#[test]
fn button_at_rest_cannot_replace_a_blank_gap() {
    let mut f = doc(900, 600, 200, 0, 0);
    f.pixels_mut()[410 * 3600..490 * 3600].fill(255);
    let mut s = Stitcher::new(&doc(900, 600, 0, 0, 0)).unwrap();
    assert_eq!(s.push(&f), State::Good);
    let mut b = f.clone();
    for y in 430..470 {
        b.pixels_mut()[3600 * y + 1720..3600 * y + 1880].fill(45);
    }
    assert_ne!(s.push(&b), State::Good);
    assert!((0..600).all(|i| s.assembled().row(i + 200) == f.row(i)));
}
#[test]
#[ignore = "288 synthetic sessions, 40 frames each"]
fn foreign_matrix() {
    let src = doc(900, 9000, 0, 0, 0);
    let mut misses = 0;
    for (case, name) in chat::CASES.iter().enumerate() {
        let (mut wrong, mut amber, mut complete, mut dirty) = (0, 0, 0, 0);
        for seed in 0usize..36 {
            let c = chat::Chat {
                h: [600, 900, 1300][seed / 12],
                dark: seed % 2 == 0,
                side: seed % 4 >= 2,
                glass: !seed.is_multiple_of(3),
                narrow: seed % 6 != 0,
            };
            let ys = chat::positions(case, seed);
            let mut s = Stitcher::new(&c.scene(&src, ys[0], case, 0)).unwrap();
            let mut clean = vec![false; 9000];
            let mut lo = ys[0];
            let mut hi = lo;
            let mut endfoot = 110;
            let mut good = true;
            for (i, &pos) in ys.iter().enumerate() {
                let (foot, button, stream) = chat::controls(case, i);
                let bottom = c.h as usize - foot;
                let f = c.scene(&src, pos, case, i);
                if i != 0 {
                    let state = s.push(&f);
                    if state != State::Good {
                        if amber < 2 {
                            println!(
                                "refused {name} seed={seed} step={i} at={pos} {:?} {:?}",
                                s.rejection(),
                                s.fixed
                            );
                        }
                        amber += 1;
                        continue;
                    }
                    if s.position() != pos as i32 - ys[0] as i32 {
                        wrong += 1;
                        good = false;
                    }
                }
                lo = lo.min(pos);
                if pos > hi {
                    hi = pos;
                    endfoot = foot;
                }
                for y in 42..bottom {
                    if !(button && (bottom - 60..bottom - 20).contains(&y)
                        || stream && y >= bottom - 48)
                    {
                        clean[pos as usize + y] = true;
                    }
                }
            }
            if good {
                let x = if c.side { 1000 } else { 0 };
                for y in 42..s.height() - endfoot {
                    let j = lo as usize + y;
                    if clean[j] && s.assembled().row(y as u32)[x..] != src.row(j as u32)[x..] {
                        if dirty < 2 {
                            println!("dirty {name} seed={seed} row={j}");
                        }
                        dirty += 1;
                        good = false;
                        break;
                    }
                }
            }
            complete +=
                usize::from(good && s.height() == (ys[0].abs_diff(ys[chat::STEPS]) + c.h) as usize);
        }
        println!("{name} complete={complete}/36 amber={amber}/1440 wrong={wrong} dirty={dirty}");
        misses += usize::from(complete < 34 || amber > 72 || wrong + dirty != 0);
    }
    assert_eq!(misses, 0);
}

#[test]
fn undo_restores_the_provisional_view_and_the_original_index() {
    let c = view();
    let src = doc(900, 1500, 0, 0, 0);
    let first = c.scene(&src, 0, 5, 0);
    let mut s = Stitcher::new(&first).unwrap();
    let exposed = c.scene(&src, 100, 5, 3);
    let clear = c.scene(&src, 200, 5, 4);
    assert_eq!(
        s.push_timed(&exposed, None, None, Duration::ZERO),
        State::Good
    );
    let evidence = s.patches.evidence.clone();
    let index = s.index.clone();
    let rows = (0..700).map(|y| s.rows.get(y).to_vec()).collect::<Vec<_>>();
    assert!(rows[550][1000..] != src.row(550)[1000..]);
    assert_eq!(
        s.push_timed(&clear, None, None, Duration::from_millis(500)),
        State::Good
    );
    assert!(s.rows.get(550)[1000..] == src.row(550)[1000..]);
    assert!(s.undo());
    assert!(s.patches.evidence == evidence);
    assert!(s.index == index);
    assert!(
        rows.iter()
            .enumerate()
            .all(|(y, r)| r == s.rows.get(y as i32))
    );
    let _ = s.push(&exposed);
    assert!(s.at_reference(&exposed));
    assert_eq!(s.push(&clear), State::Good);
    assert!(s.rows.get(550)[1000..] == src.row(550)[1000..]);
}

#[test]
fn oversized_change_cannot_supply_motion_or_replace_proved_tiles() {
    let c = view();
    let src = doc(900, 1700, 0, 0, 0);
    let mut s = Stitcher::new(&c.scene(&src, 0, 0, 0)).unwrap();
    assert_eq!(s.push(&c.scene(&src, 100, 0, 1)), State::Good);
    let before = s.patches.evidence.clone();
    let mut f = c.scene(&src, 200, 0, 2);
    for y in 120..260 {
        f.pixels_mut()[y * 3600 + 1152..y * 3600 + 3400].fill(0);
    }
    assert_eq!(s.push(&f), State::Lost);
    assert_eq!(s.position(), 100);
    assert!(s.patches.evidence == before);
    assert!(s.received_row(150) == f.row(150));
    assert!(s.rows.get(350)[1000..] == src.row(350)[1000..]);
}

#[test]
fn opposite_end_of_grown_composer_is_still_a_reference() {
    let c = view();
    let src = doc(900, 1800, 0, 0, 0);
    let mut s = Stitcher::new(&c.scene(&src, 700, 6, 0)).unwrap();
    for (i, p) in [600, 500, 400, 500, 600, 700].into_iter().enumerate() {
        let f = c.scene(&src, p, 6, i + 8);
        assert_eq!(s.push(&f), State::Good, "{p}: {:?}", s.rejection());
        assert_eq!(s.position(), p as i32 - 700);
        assert!(s.at_reference(&f), "{p}");
    }
}

#[test]
fn a_flat_fill_cannot_excuse_a_different_card_after_loss() {
    let mut s = Stitcher::new(&doc(800, 500, 0, 0, 0)).unwrap();
    assert_ne!(s.push(&doc(800, 500, 2000, 0, 0)), State::Good);
    let mut different = doc(800, 500, 90, 0, 0);
    for y in 200..230 {
        different.pixels_mut()[y * 3200 + 2240..y * 3200 + 2440].fill(35);
    }
    for _ in 0..3 {
        assert_ne!(s.push(&different), State::Good);
        assert_eq!(s.position(), 0);
    }
    assert_eq!(s.height(), 500);
    assert_eq!(s.push(&doc(800, 500, 90, 0, 0)), State::Good);
    assert_eq!(s.position(), 90);
}

#[test]
fn fixed_white_control_cannot_erase_a_badge_seen_in_a_clean_view() {
    let page = |offset: u32, overlay: bool| {
        let mut image = doc(800, 500, offset, 0, 0);
        for (y, row) in image
            .pixels_mut()
            .as_chunks_mut::<3200>()
            .0
            .iter_mut()
            .enumerate()
        {
            row[2000..].fill(255);
            if (450..466).contains(&(y + offset as usize)) {
                row[2800..2944].fill(44);
            }
            if overlay && (440..474).contains(&y) {
                row[2440..3040].fill(if y == 440 || y == 473 { 90 } else { 255 });
                if (451..460).contains(&y) {
                    for x in (620..675).step_by(4) {
                        row[4 * x..4 * x + 8].fill(65);
                    }
                }
            }
        }
        image
    };
    let truth = page(0, false);
    let mut s = Stitcher::new(&page(0, true)).unwrap();
    for y in [12, 24, 75, 156] {
        assert_eq!(s.push(&page(y, true)), State::Good);
        assert_eq!(s.position(), y as i32);
    }
    for y in 440..474 {
        if let Some(x) = s
            .assembled()
            .row(y)
            .iter()
            .zip(truth.row(y))
            .position(|(a, b)| a != b)
        {
            panic!(
                "unrepaired document row {y} x {} {:?}",
                x / 4,
                s.patches.evidence[y as usize]
            );
        }
    }
}

#[test]
fn unrelated_cards_with_similar_controls_do_not_align() {
    let form = doc(800, 600, 0, 0, 0);
    let view = |offset: usize| {
        let mut f = doc(800, 1040, 0, 0, 0);
        for (y, row) in f
            .pixels_mut()
            .as_chunks_mut::<3200>()
            .0
            .iter_mut()
            .enumerate()
        {
            let i = (y + offset) % 600;
            if i % 60 < 14 {
                row.copy_from_slice(form.row(i as u32));
            } else {
                row.fill(255);
            }
            if (25..70).contains(&i) {
                row[80..400].fill((20 + (y + offset) / 600) as u8);
            }
            if (200..230).contains(&i) {
                row[2800..2930].fill((40 + (y + offset) / 600) as u8);
            }
        }
        f
    };
    let mut s = Stitcher::new(&view(936)).unwrap();
    assert_ne!(s.push(&view(0)), State::Good);
}
#[test]
fn repeated_forms_with_only_a_colour_change_do_not_identify_the_page() {
    let form = doc(400, 320, 0, 0, 0);
    let view = |offset: usize| {
        let mut f = doc(400, 520, 0, 0, 0);
        for (y, row) in f
            .pixels_mut()
            .as_chunks_mut::<1600>()
            .0
            .iter_mut()
            .enumerate()
        {
            let i = (y + offset) % 320;
            if i % 28 < 11 {
                row.copy_from_slice(form.row(i as u32));
            } else {
                row.fill(255);
            }
            if (20..45).contains(&i) {
                row[1200..1480].fill(if ((y + offset) / 320).is_multiple_of(2) {
                    40
                } else {
                    90
                });
            }
        }
        f
    };
    let mut s = Stitcher::new(&view(144)).unwrap();
    assert_ne!(s.push(&view(640)), State::Good);
    assert_eq!(s.height(), 520);
}

#[test]
fn dense_patch_work_stops_before_flood_fill() {
    let s = Stitcher::new(&doc(1600, 1200, 0, 0, 0)).unwrap();
    let mut f = doc(1600, 1200, 0, 0, 0);
    for row in f
        .pixels_mut()
        .as_chunks_mut::<6400>()
        .0
        .iter_mut()
        .take(140)
    {
        row[..4000].fill(30);
    }
    let plan = s.plan(&f, 0, 0..1200, &(0..0), &(0..0));
    assert!((0..1200).all(|y| !plan.excludes(y)));
}

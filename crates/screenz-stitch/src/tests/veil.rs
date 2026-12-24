//! A page with one fixed header and a fixed picture below translucent
//! content, with the sizes of a real portal page at 125 %. The text is made
//! from a hash.
use super::*;

const W: i32 = 1133;
const H: i32 = 800;
const HEAD: i32 = 65;
const CARD: Range<i32> = 25..1088;
// Document rows: title bar, heading, report card, gap, summary card, footer.
const TITLE: Range<i32> = 55..185;
const REPORT: Range<i32> = 240..1850;
const SUMMARY: Range<i32> = 1865..2144;
const END: i32 = 2219;

#[derive(Clone, Copy, Default)]
struct Page {
    // The fixed picture is one colour: nothing shows the scroll.
    flat: bool,
    // The fixed picture also has a slope, so no complete row repeats.
    slope: bool,
    // Report lines are equal but for one character.
    table: bool,
    // Report lines are equal, and every second one has a light fill.
    zebra: bool,
    // The report text is light gray.
    faint: bool,
    // A scrollbar with the form of the 125 % one is at the right edge.
    bar: bool,
    // Its thumb is darker after the first view: the pointer is on it.
    held: bool,
    // Right of SIDE there is no card: only the fixed picture, with grain.
    side: bool,
}

// The scrollbar: 4 columns of track, a thumb of 11 and 3 more of track.
const BAR: i32 = 18;
const SIDE: i32 = 700;
// A row of a soft shape: first column, last column, their tone, the tone between.
type Soft = (i32, i32, i32, i32);
const ARROW: [Soft; 10] = [
    (8, 10, 226, 189),
    (7, 11, 211, 139),
    (6, 12, 243, 139),
    (6, 12, 163, 139),
    (5, 13, 195, 139),
    (4, 14, 234, 139),
    (4, 14, 157, 139),
    (3, 15, 203, 139),
    (3, 15, 203, 139),
    (4, 14, 203, 189),
];
const ROUND: [Soft; 5] = [
    (6, 12, 233, 150),
    (5, 13, 213, 139),
    (4, 14, 233, 139),
    (4, 14, 183, 139),
    (4, 14, 150, 139),
];

// The tone of the scrollbar at a column of it and a screen row.
fn scrollbar(x: i32, y: i32, scroll: i32, page: Page) -> i32 {
    let ink = if page.held && scroll > 0 { 106 } else { 139 };
    let tone = |&(first, last, edge, inner): &Soft, ink: i32| {
        if x == first || x == last {
            edge
        } else if x < first || x > last {
            252
        } else if inner == 139 {
            ink
        } else {
            inner
        }
    };
    if (6..16).contains(&y) {
        return tone(&ARROW[(y - 6) as usize], 139);
    }
    if (H - 16..H - 6).contains(&y) {
        return tone(&ARROW[(H - 7 - y) as usize], 139);
    }
    let length = (H - 46) * H / END;
    let top = 23 + scroll * (H - 46 - length) / (END - H);
    match (y - top).min(top + length - 1 - y) {
        row if row < 0 => 252,
        row if row < 5 => tone(&ROUND[row as usize], ink),
        _ if (4..15).contains(&x) => ink,
        _ => 252,
    }
}

fn mix(a: u32, b: u32) -> u32 {
    let mut v = a.wrapping_mul(0x9e37_79b1) ^ b.wrapping_mul(0x85eb_ca6b);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2c1b_3c6d);
    v ^ (v >> 12)
}

// The fixed picture: flat tones with sharp edges, in screen coordinates (BGR).
fn backdrop(x: i32, y: i32, page: Page) -> [i32; 3] {
    let mut c = [222, 222, 188];
    if page.flat {
        return c;
    }
    if (x - 560).pow(2) / 9 + (y - 520).pow(2) < 150 * 150 {
        c = [228, 227, 198]
    }
    if x < 70 && (y - 420).abs() < 110 - x {
        c = [211, 207, 164]
    }
    if x > 1090 && (150..430).contains(&y) {
        c = [208, 203, 159]
    }
    if (y - 700).pow(2) + (x - 30).pow(2) < 60 * 60 {
        c = [244, 244, 230]
    }
    if y < 130 && x > 740 {
        c = [235, 235, 210]
    }
    if page.side && x >= SIDE {
        c = c.map(|v| v - 60 * (mix(x as u32 / 3, y as u32 / 3) % 2) as i32);
    }
    if page.slope {
        c = c.map(|v| (v - 40 + y * 60 / H + x * 20 / W).clamp(0, 255));
    }
    c
}

// Lines of marks, 25 rows apart. Each row of marks in a line is different.
fn text(x: i32, y: i32, salt: u32, page: Page) -> bool {
    let (line, row) = (y.div_euclid(25), y.rem_euclid(25));
    if !(6..19).contains(&row) || x < 36 {
        return false;
    }
    let cell = (x / 3) as u32;
    if page.table || page.zebra {
        let odd = page.table && cell / 3 == mix(line as u32, 5) % 40;
        return !mix(salt + row as u32 / 3 + u32::from(odd), cell).is_multiple_of(2) && x < 700;
    }
    line % 4 != 3
        && x < 150 + (mix(salt, line as u32) % 900) as i32
        && !mix(salt + line as u32 * 8 + row as u32 / 3, cell).is_multiple_of(2)
}

// Colour (BGR) and alpha in 1/256 at a document position.
fn content(x: i32, y: i32, page: Page) -> ([i32; 3], i32) {
    const INK: [i32; 3] = [54, 54, 54];
    if page.side && x >= SIDE {
        return ([255; 3], 225);
    }
    let card = |rows: Range<i32>, salt| {
        let ink = if page.faint { [236; 3] } else { INK };
        let edge = x == CARD.start || x == CARD.end - 1 || y == rows.start || y == rows.end - 1;
        if edge {
            [188, 180, 169]
        } else if text(x, y - rows.start, salt, page) {
            ink
        } else if page.zebra && (y - rows.start).div_euclid(25) % 2 == 1 {
            [247, 247, 247]
        } else {
            [255; 3]
        }
    };
    if TITLE.contains(&y) {
        let ink = text(x, y - TITLE.start + 50, 7, Page::default()) && x < 520;
        (if ink { INK } else { [236, 234, 217] }, 192)
    } else if CARD.contains(&x) && REPORT.contains(&y) {
        (card(REPORT, 100), 256)
    } else if CARD.contains(&x) && SUMMARY.contains(&y) {
        (card(SUMMARY, 900), 256)
    } else {
        let ink = (205..230).contains(&y) && text(x, y - 200, 3, Page::default()) && x < 140;
        (if ink { INK } else { [255; 3] }, 225)
    }
}

fn view(scroll: i32, page: Page) -> Bgra8Image {
    assert!(scroll >= 0 && scroll + H <= END);
    let mut image = Bgra8Image::new_zeroed(W as u32, H as u32).unwrap();
    let rows = image.pixels_mut().as_chunks_mut::<{ W as usize * 4 }>().0;
    for (y, row) in rows.iter_mut().enumerate() {
        let y = y as i32;
        for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x as i32;
            let mut c = if y < HEAD {
                // The fixed header, with marks that do not move.
                if (8..150).contains(&x)
                    && (20..44).contains(&y)
                    && mix(x as u32 / 5, y as u32 / 4).is_multiple_of(2)
                {
                    [255; 3]
                } else {
                    [129, 114, 0]
                }
            } else {
                let (c, alpha) = content(x, y + scroll, page);
                let below = backdrop(x, y, page);
                [0, 1, 2].map(|i| (alpha * c[i] + (256 - alpha) * below[i] + 128) >> 8)
            };
            // The shadow of the header on the rows below it.
            if (HEAD..HEAD + 12).contains(&y) {
                c = c.map(|v| v * (256 - 26 * (HEAD + 12 - y) / 12) / 256);
            }
            if page.bar && x >= W - BAR {
                c = [scrollbar(x - (W - BAR), y, scroll, page); 3];
            }
            *px = [c[0] as u8, c[1] as u8, c[2] as u8, 255];
        }
    }
    image
}

fn cut(image: &Bgra8Image, x: Range<i32>, y: Range<i32>) -> Bgra8Image {
    let mut pixels = Vec::new();
    for row in y.clone() {
        pixels.extend_from_slice(&image.row(row as u32)[x.start as usize * 4..x.end as usize * 4]);
    }
    Bgra8Image::from_vec(x.len() as u32, y.len() as u32, x.len() as u32 * 4, pixels).unwrap()
}

// Join every step. Then each received row must be in the picture once, at
// its document row, and equal but for the colour of the fixed picture.
fn capture(page: Page, x: Range<i32>, y: Range<i32>, scrolls: &[i32]) {
    capture_with(page, x, y, scrolls, false);
}

// With the wheel, each view comes with the direction of its step.
fn capture_with(page: Page, x: Range<i32>, y: Range<i32>, scrolls: &[i32], wheel: bool) {
    let views: Vec<_> = scrolls
        .iter()
        .map(|&s| cut(&view(s, page), x.clone(), y.clone()))
        .collect();
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    for (n, v) in views.iter().enumerate().skip(1) {
        let direction = wheel.then_some(if scrolls[n] < scrolls[n - 1] {
            Direction::Up
        } else {
            Direction::Down
        });
        let state = s.push_directed(v, None, direction);
        assert_eq!(state, State::Good, "step {n}: {:?}", s.rejection());
        assert_eq!(s.position(), scrolls[n] - scrolls[0], "step {n}");
    }
    let head = (HEAD + 12 - y.start).max(0);
    // The scrollbar columns show the thumb of the view that gave the row.
    let page_end = if page.bar { W - BAR } else { W };
    let width = (x.end.min(page_end) - x.start) as usize * 4;
    let card_end = if page.side { SIDE } else { CARD.end };
    let image = s.finish();
    let top = *scrolls.iter().min().unwrap();
    assert_eq!(
        image.height() as i32,
        y.len() as i32 + scrolls.iter().max().unwrap() - top
    );
    for (v, &scroll) in views.iter().zip(scrolls) {
        for row in head..y.len() as i32 {
            let (stored, seen) = (image.row((scroll - top + row) as u32), v.row(row as u32));
            let pairs = stored[..width].iter().zip(&seen[..width]);
            let far = pairs.into_iter().any(|(a, b)| a.abs_diff(*b) > 32);
            assert!(!far, "scroll {scroll} row {row}");
            // The opaque cards do not show the fixed picture. Their text is exact.
            let doc = scroll + y.start + row;
            if REPORT.contains(&doc) || SUMMARY.contains(&doc) {
                let card = (CARD.start.max(x.start) - x.start) as usize * 4
                    ..(card_end.min(x.end) - x.start) as usize * 4;
                assert!(
                    stored[card.clone()] == seen[card],
                    "scroll {scroll} row {row}"
                );
            }
        }
    }
    if y.start == 0 {
        // The header is in the picture once, at the top.
        let first = view(scrolls[0], page);
        for row in 0..HEAD {
            assert!(image.row(row as u32) == cut(&first, x.clone(), row..row + 1).pixels());
        }
        let teal = (0..image.height())
            .filter(|&r| image.row(r)[2400..2404] == [129, 114, 0, 255])
            .count();
        assert_eq!(teal as i32, HEAD);
    }
}

const STEPS: [i32; 9] = [0, 125, 250, 375, 500, 625, 750, 875, 1000];

// The box is wider than the window. At each side it has columns of another
// window, and the plain border of this window next to the page.
fn beside(view: &Bgra8Image, left: usize, right: usize) -> Bgra8Image {
    let other = |d: usize, y: u32| match d {
        0 => [88, 88, 88, 255],
        _ => [[255; 4], [32, 32, 32, 255], [200, 112, 48, 255]][(d / 2 + y as usize / 3) % 3],
    };
    let w = view.width() as usize;
    let mut pixels = Vec::new();
    for y in 0..view.height() {
        pixels.extend((0..left).rev().flat_map(|d| other(d, y)));
        pixels.extend_from_slice(&view.row(y)[..w * 4]);
        pixels.extend((0..right).flat_map(|d| other(d, y)));
    }
    let w = (left + w + right) as u32;
    Bgra8Image::from_vec(w, view.height(), w * 4, pixels).unwrap()
}

// The positions of the views with such columns, and the columns that the
// session takes for the outside of the page.
fn joined_beside(page: Page, sides: (usize, usize), scrolls: &[i32]) -> (Vec<i32>, [usize; 2]) {
    let views: Vec<_> = scrolls
        .iter()
        .map(|&s| beside(&view(s, page), sides.0, sides.1))
        .collect();
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    let places = views[1..]
        .iter()
        .map(|v| match s.push(v) {
            State::Good => s.position(),
            _ => -1,
        })
        .collect();
    (places, s.outer)
}

#[test]
fn columns_of_another_window_beside_the_scrollbar_are_outside_the_page() {
    let page = Page {
        bar: true,
        ..Page::default()
    };
    for steps in [&STEPS[..], &[0, 250, 500, 750, 1000]] {
        for sides in [(0, 1), (0, 4), (3, 0), (3, 4), (16, 16)] {
            let (places, outer) = joined_beside(page, sides, steps);
            assert_eq!(places, steps[1..], "{sides:?}");
            assert_eq!(outer, [sides.0 * 4, sides.1 * 4], "{sides:?}");
        }
    }
}

#[test]
fn a_side_that_stays_is_outside_the_page_only_beside_a_scrollbar() {
    // Without a scrollbar in the box, the columns can be a fixed picture of
    // the page: they are compared, and no view joins at a wrong place.
    for sides in [(3, 0), (0, 4), (3, 4)] {
        let (places, outer) = joined_beside(Page::default(), sides, &STEPS);
        assert_eq!(outer, [0; 2], "{sides:?}");
        let wrong = places
            .iter()
            .zip(&STEPS[1..])
            .any(|(at, to)| *at >= 0 && at != to);
        assert!(!wrong, "{sides:?}: {places:?}");
    }
}

#[test]
fn fixed_picture_below_all_headers_and_report() {
    capture(Page::default(), 0..W, 0..H, &STEPS);
}
#[test]
fn fixed_picture_below_heading_and_report() {
    capture(Page::default(), 0..W, 186..H, &STEPS);
}
#[test]
fn fixed_picture_between_report_and_summary() {
    capture(
        Page::default(),
        30..1085,
        300..H,
        &[900, 1025, 1150, 1275, 1400],
    );
}
#[test]
fn fixed_picture_with_a_slope_and_small_steps() {
    capture(
        Page {
            slope: true,
            ..Page::default()
        },
        0..W,
        0..H,
        &[0, 50, 100, 150, 275, 400, 440],
    );
}
#[test]
fn light_gray_text_alone_gives_no_position() {
    // The text differs from the card by less than the picture can change a
    // pixel. Its form is no proof of a position.
    let page = Page {
        faint: true,
        ..Page::default()
    };
    let states = guarded(page, &STEPS[..5], |_, _| ());
    assert!(!states.contains(&State::Good), "{states:?}");
}
#[test]
fn content_only_and_flat_picture_join_as_before() {
    capture(Page::default(), 30..1085, 300..H, &[0, 125, 250, 375]);
    capture(
        Page {
            flat: true,
            ..Page::default()
        },
        0..W,
        0..H,
        &STEPS,
    );
}

// A join on these pages is correct only at the true position.
fn guarded(page: Page, scrolls: &[i32], change: impl Fn(usize, &mut Bgra8Image)) -> Vec<State> {
    let mut s = Stitcher::with_dpi(&view(scrolls[0], page), 120).unwrap();
    let mut states = Vec::new();
    for (n, &scroll) in scrolls.iter().enumerate().skip(1) {
        let mut v = view(scroll, page);
        change(n, &mut v);
        let state = s.push(&v);
        if state == State::Good {
            assert_eq!(s.position(), scroll - scrolls[0], "step {n}");
        }
        states.push(state);
    }
    states
}

#[test]
fn equal_lines_but_for_one_character_join_only_at_the_true_position() {
    let table = Page {
        table: true,
        ..Page::default()
    };
    // One line, three lines and a part of a line.
    for scrolls in [
        &[300, 325, 400, 410, 535][..],
        &[300, 350, 375, 475],
        &[320, 345, 395, 520],
    ] {
        assert_eq!(guarded(table, scrolls, |_, _| {}).len(), scrolls.len() - 1);
    }
}
#[test]
fn after_a_jump_past_the_view_equal_lines_join_only_at_the_true_position() {
    let table = Page {
        table: true,
        ..Page::default()
    };
    let zebra = Page {
        zebra: true,
        ..Page::default()
    };
    let flat = Page {
        flat: true,
        ..table
    };
    for page in [table, zebra, flat] {
        // The fourth view shows no row of the third.
        for scrolls in [
            &[300, 325, 350, 1150, 1175, 1200, 400][..],
            &[300, 425, 1250, 1275, 1150, 450],
        ] {
            assert_eq!(guarded(page, scrolls, |_, _| {}).len(), scrolls.len() - 1);
        }
    }
}
#[test]
fn equal_lines_with_a_light_fill_never_join_one_line_off() {
    let zebra = Page {
        zebra: true,
        ..Page::default()
    };
    for state in guarded(zebra, &[300, 325, 350, 400], |_, _| {}) {
        assert_ne!(state, State::Good);
    }
}
#[test]
fn changed_content_never_joins_more_easily_below_the_fixed_picture() {
    // Light marks appear on the moved rows of the report.
    let marks = |_: usize, v: &mut Bgra8Image| {
        for y in 200..520 {
            for x in (60..1000).filter(|x| mix(*x as u32 / 3, y as u32 / 2).is_multiple_of(3)) {
                let at = (y * W as usize + x) * 4;
                if v.pixels()[at] == 255 {
                    v.pixels_mut()[at..at + 3].fill(236);
                }
            }
        }
    };
    // Other text is at the place of the moved text.
    let block = |_: usize, v: &mut Bgra8Image| {
        let source = view(1100, Page::default());
        let rows = 300 * W as usize * 4..520 * W as usize * 4;
        v.pixels_mut()[rows.clone()].copy_from_slice(&source.pixels()[rows]);
    };
    let flat = Page {
        flat: true,
        ..Page::default()
    };
    assert_eq!(
        guarded(Page::default(), &[300, 425], marks),
        guarded(flat, &[300, 425], marks)
    );
    // The exact join takes the other text for a change of the page. Below
    // the picture its edges fit no position, and the view waits.
    assert_eq!(guarded(flat, &[300, 425], block), [State::Good]);
    assert_eq!(
        guarded(Page::default(), &[300, 425], block),
        [State::Waiting]
    );
}
#[test]
fn a_spinner_does_not_move_the_join() {
    let states = guarded(Page::default(), &[300, 425, 550, 675], |n, v| {
        for y in 400..440usize {
            for x in 500..540usize {
                let at = (y * W as usize + x) * 4;
                let lit = mix((x as u32 + n as u32 * 7) / 6, y as u32 / 6).is_multiple_of(2);
                v.pixels_mut()[at..at + 3].fill(if lit { 40 } else { 250 });
            }
        }
    });
    assert_eq!(states.len(), 3);
}

// 25, 41, 75, 125, 250 and 375 px for each view.
const BAR_STEPS: [&[i32]; 6] = [
    &[0, 25, 50, 75, 100],
    &[0, 41, 82, 123, 164],
    &[0, 75, 150, 225, 300],
    &STEPS,
    &[0, 250, 500, 750, 1000],
    &[0, 375, 750, 1125],
];

#[test]
fn a_thumb_narrower_than_its_track_is_not_compared() {
    let page = Page {
        bar: true,
        ..Page::default()
    };
    for steps in BAR_STEPS {
        capture(page, 0..W, 0..H, steps);
    }
    capture(page, 0..W, 186..H, &STEPS);
    capture(page, 0..W, 300..H, &[900, 1025, 1150, 1275, 1400]);
}

#[test]
fn a_box_that_cuts_the_scrollbar_joins() {
    let page = Page {
        bar: true,
        ..Page::default()
    };
    for cut in [2, 6, 10, 14] {
        capture(page, 30..W - cut, 0..H, &STEPS);
        capture(page, 30..W - cut, 186..H, &[0, 375, 750, 1125]);
    }
}

#[test]
fn a_box_with_cards_only_crosses_the_gap() {
    // No margin shows the picture, and the gap is at a new place in each view.
    capture(Page::default(), 30..1085, 300..H, &[1100, 1225, 1350, 1419]);
    // Above the first row the wheel must show the direction.
    let up = [1419, 1294, 1169, 1044];
    capture_with(Page::default(), 30..1085, 300..H, &up, true);
}

#[test]
fn a_thumb_that_is_darker_under_the_pointer_joins() {
    let page = Page {
        bar: true,
        held: true,
        ..Page::default()
    };
    capture(page, 0..W, 0..H, &STEPS);
}

#[test]
fn a_blank_side_with_a_fixed_picture_gives_no_second_shift() {
    let page = Page {
        side: true,
        ..Page::default()
    };
    let steps = [0, 41, 82, 123, 164];
    capture(page, 0..W, 0..H, &steps);
    capture(Page { bar: true, ..page }, 0..W, 0..H, &steps);
}

#[test]
fn scrolling_up_after_down_joins() {
    capture(Page::default(), 0..W, 0..H, &[300, 425, 550, 425, 300]);
    let above = [300, 425, 550, 425, 300, 175];
    capture_with(Page::default(), 0..W, 186..H, &above, true);
}

// The edges of a view can fit one card too early. Without the wheel, only
// the exact join places a view above the first row.
#[test]
fn a_view_above_the_first_row_needs_the_wheel() {
    let page = Page::default();
    let views = [300, 425, 175].map(|s| cut(&view(s, page), 0..W, 186..H));
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    assert_eq!(s.push(&views[1]), State::Good);
    assert_eq!(s.push(&views[2]), State::Lost);
    assert_eq!(s.position(), 125);
}

// Two moves that joined show which way the wheel turns the page. A view
// that the edges place against it is refused.
#[test]
fn a_view_against_the_wheel_is_refused() {
    let page = Page::default();
    let views = [300, 425, 550, 425].map(|s| view(s, page));
    for (last, at) in [(Direction::Up, 125), (Direction::Down, 250)] {
        let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
        for v in &views[1..3] {
            assert_eq!(s.push_directed(v, None, Some(Direction::Down)), State::Good);
        }
        let state = s.push_directed(&views[3], None, Some(last));
        assert_eq!(state == State::Good, at == 125);
        assert_eq!(s.position(), at);
    }
}

// A forward request tells how far the page went.
#[test]
fn a_forward_request_refuses_a_step_far_above_its_estimate() {
    let page = Page::default();
    let views = [300, 425].map(|s| view(s, page));
    for (estimate, state) in [
        (Some(125), State::Good),
        (None, State::Good),
        (Some(40), State::Lost),
    ] {
        let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
        assert_eq!(s.push_forward(&views[1], estimate, Duration::ZERO), state);
    }
}

#[test]
fn an_equal_view_waits_and_the_next_view_joins() {
    let page = Page::default();
    let mut s = Stitcher::with_dpi(&view(0, page), 120).unwrap();
    assert_eq!(s.push(&view(125, page)), State::Good);
    assert_eq!(s.push(&view(125, page)), State::Waiting);
    assert!(s.at_reference(&view(125, page)));
    assert_eq!(s.push(&view(250, page)), State::Good);
    assert_eq!(s.position(), 250);
}

#[test]
fn a_view_after_undo_joins() {
    let page = Page::default();
    let at = Duration::from_secs;
    let mut s = Stitcher::with_dpi(&view(0, page), 120).unwrap();
    for (n, scroll) in [125, 250, 375].into_iter().enumerate() {
        let state = s.push_timed(&view(scroll, page), None, None, at(n as u64));
        assert_eq!(state, State::Good);
    }
    assert!(s.undo());
    assert_eq!(s.position(), 250);
    // The page is back at the view before the cut, then it moves again.
    let state = s.push_timed(&view(250, page), None, None, at(4));
    assert_eq!(state, State::Waiting);
    let state = s.push_timed(&view(375, page), None, None, at(5));
    assert_eq!((state, s.position()), (State::Good, 375));
    assert_eq!(s.finish().height() as i32, H + 375);
}

#[test]
fn a_refused_view_does_not_count_as_a_backdrop() {
    let page = Page::default();
    let mut s = Stitcher::with_dpi(&view(300, page), 120).unwrap();
    // The backdrop is there, but a dark bar is across three rows of the text.
    let mut v = view(425, page);
    for y in 400..403 {
        let at = (y * W as usize + 100) * 4;
        v.pixels_mut()[at..at + 800 * 4].fill(0);
    }
    assert_ne!(s.push(&v), State::Good);
    assert!(!s.veiled);
}

// A pale change gives rows the pixels of a newer view. The thumb of a
// scrollbar is at another place in each view, and it is no part of the page.
#[test]
fn a_page_with_a_scrollbar_joins_after_a_pale_change() {
    // A header of 160 rows, and a scrollbar of 16 columns below it. From the
    // fourth view, rows 500 to 557 of the page are a little darker.
    let make = |pos: i32, pale: bool| {
        let mut f = doc(900, 800, pos as u32, 160, 0);
        paint_header_band(&mut f, 0..160, 61);
        let thumb = 180 + pos / 2..360 + pos / 2;
        for y in 160..800 {
            let row = &mut f.pixels_mut()[y as usize * 3600..][..3600];
            let tone = if thumb.contains(&y) { 90 } else { 225 };
            row[(900 - 16) * 4..].fill(tone);
            if pale && (500..558).contains(&(y + pos)) {
                for px in row[400..2400].as_chunks_mut::<4>().0 {
                    for (c, by) in px.iter_mut().zip([21, 5, 17]) {
                        *c = c.saturating_sub(by);
                    }
                }
            }
        }
        f
    };
    let mut s = Stitcher::new(&make(0, false)).unwrap();
    let scrolls = [100, 200, 100, 200, 300, 400, 500];
    let states: Vec<_> = scrolls
        .iter()
        .enumerate()
        .map(|(n, &pos)| (s.push(&make(pos, n >= 2)), s.position()))
        .collect();
    assert_eq!(states, scrolls.map(|pos| (State::Good, pos)));
    assert!(s.strip >= 16 * 4 && !s.renewed.is_empty());
}

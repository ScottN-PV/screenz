//! A browser window that is narrower than the screen. The page has a fixed
//! header, a fixed picture below translucent content and a scrollbar at the
//! right edge of the window. The screen goes on at the right of the window.
use super::*;

const HEAD: i32 = 65;
const CARD: Range<i32> = 25..1088;
const BAR: i32 = 18;
// Document rows of the title bar and of the three cards.
const TITLE: Range<i32> = 55..185;
const CARDS: [Range<i32>; 3] = [240..1850, 1865..2600, 2615..3480];
const END: i32 = 3550;
// The columns of the screen at the right of the window.
const PAST: i32 = 200;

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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Beside {
    // A desktop of one colour.
    Plain,
    // Another window with text.
    Text,
    // Another window with text that is different in each view from this view on.
    Moving(u32),
    // Another window with text. A few of its rows change from this view on.
    Clock(u32),
}

#[derive(Clone, Copy)]
struct Window {
    width: i32,
    height: i32,
    beside: Beside,
}

fn mix(a: u32, b: u32) -> u32 {
    let mut v = a.wrapping_mul(0x9e37_79b1) ^ b.wrapping_mul(0x85eb_ca6b);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2c1b_3c6d);
    v ^ (v >> 12)
}

// Lines of marks, 25 rows apart. Each row of marks in a line is different.
fn text(x: i32, y: i32, salt: u32) -> bool {
    let (line, row) = (y.div_euclid(25), y.rem_euclid(25));
    (6..19).contains(&row)
        && x >= 36
        && line % 4 != 3
        && x < 150 + (mix(salt, line as u32) % 900) as i32
        && !mix(salt + line as u32 * 8 + row as u32 / 3, (x / 3) as u32).is_multiple_of(2)
}

// The tone of a scrollbar of h rows: a track of 18 columns, an arrow head at
// each end, and a thumb of 11 columns with soft ends.
fn bar(x: i32, y: i32, h: i32, top: i32, length: i32) -> i32 {
    let tone = |&(first, last, edge, inner): &Soft| {
        if x == first || x == last {
            edge
        } else if x < first || x > last {
            252
        } else {
            inner
        }
    };
    if (6..16).contains(&y) {
        return tone(&ARROW[(y - 6) as usize]);
    }
    if (h - 16..h - 6).contains(&y) {
        return tone(&ARROW[(h - 7 - y) as usize]);
    }
    match (y - top).min(top + length - 1 - y) {
        row if row < 0 => 252,
        row if row < 5 => tone(&ROUND[row as usize]),
        _ if (4..15).contains(&x) => 139,
        _ => 252,
    }
}

impl Window {
    // The fixed picture: flat tones with sharp edges, in screen coordinates.
    fn picture(self, x: i32, y: i32) -> [i32; 3] {
        let (w, h) = (self.width, self.height);
        let mut c = [222, 222, 188];
        if (x - w / 2).pow(2) / 9 + (y - h * 2 / 3).pow(2) < 150 * 150 {
            c = [228, 227, 198]
        }
        if x < 70 && (y - h / 2).abs() < 110 - x {
            c = [211, 207, 164]
        }
        if x > 1090 && (150..h / 2).contains(&y) {
            c = [208, 203, 159]
        }
        if (y - h + 100).pow(2) + (x - 30).pow(2) < 60 * 60 {
            c = [244, 244, 230]
        }
        if y < 130 && x > 740 {
            c = [235, 235, 210]
        }
        c
    }

    // Colour and alpha in 1/256 of the page at a document position.
    fn content(x: i32, y: i32) -> ([i32; 3], i32) {
        const INK: [i32; 3] = [54, 54, 54];
        if TITLE.contains(&y) {
            let ink = text(x, y - TITLE.start + 50, 7) && x < 520;
            return (if ink { INK } else { [236, 234, 217] }, 192);
        }
        let card = CARDS.iter().position(|rows| rows.contains(&y));
        match card.filter(|_| CARD.contains(&x)) {
            Some(n) => {
                let rows = &CARDS[n];
                let edge =
                    x == CARD.start || x == CARD.end - 1 || y == rows.start || y == rows.end - 1;
                let c = if edge {
                    [188 - 9 * n as i32, 180, 169]
                } else if text(x, y - rows.start, 100_000 * (n as u32 + 1)) {
                    INK
                } else {
                    [255; 3]
                };
                (c, 256)
            }
            None => {
                let ink = (205..230).contains(&y) && text(x, y - 200, 3) && x < 140;
                (if ink { INK } else { [255; 3] }, 225)
            }
        }
    }

    // The tone of the scrollbar below the header.
    fn scrollbar(self, x: i32, y: i32, scroll: i32) -> i32 {
        let h = self.height - HEAD;
        let length = (h - 46) * self.height / END;
        let top = 23 + scroll * (h - 46 - length) / (END - self.height);
        bar(x, y - HEAD, h, top, length)
    }

    // The screen at a scroll position: the window and PAST columns at its right.
    fn screen(self, scroll: i32, tick: u32) -> Bgra8Image {
        assert!(scroll >= 0 && scroll + self.height <= END);
        let (w, h) = (self.width, self.height);
        let mut image = Bgra8Image::new_zeroed((w + PAST) as u32, h as u32).unwrap();
        for y in 0..h {
            let row = &mut image.pixels_mut()[(y * (w + PAST)) as usize * 4..]
                [..((w + PAST) * 4) as usize];
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let x = x as i32;
                let c = if x == w {
                    [96; 3]
                } else if x > w {
                    let tick = match self.beside {
                        Beside::Moving(from) if tick >= from => tick + 1,
                        Beside::Clock(from) if tick >= from && (400..440).contains(&y) => tick + 1,
                        _ => 0,
                    };
                    let mark = self.beside != Beside::Plain
                        && y % 20 > 7
                        && mix((x / 3) as u32, (y / 4) as u32 + tick * 977).is_multiple_of(2);
                    if mark { [30; 3] } else { [246, 240, 236] }
                } else if y < HEAD {
                    let mark = (8..150).contains(&x)
                        && (20..44).contains(&y)
                        && mix(x as u32 / 5, y as u32 / 4).is_multiple_of(2);
                    if mark { [255; 3] } else { [129, 114, 0] }
                } else if x >= w - BAR {
                    [self.scrollbar(x - (w - BAR), y, scroll); 3]
                } else {
                    let (c, alpha) = Self::content(x, y + scroll);
                    let below = self.picture(x, y);
                    let c = [0, 1, 2].map(|i| (alpha * c[i] + (256 - alpha) * below[i] + 128) >> 8);
                    // The shadow of the header on the rows below it.
                    let shade = 26 * (HEAD + 12 - y).max(0) / 12;
                    c.map(|v| v * (256 - shade) / 256)
                };
                *px = [c[0] as u8, c[1] as u8, c[2] as u8, 255];
            }
        }
        image
    }
}

fn cut(image: &Bgra8Image, x: Range<i32>, y: Range<i32>) -> Bgra8Image {
    let mut pixels = Vec::new();
    for row in y.clone() {
        pixels.extend_from_slice(&image.row(row as u32)[x.start as usize * 4..x.end as usize * 4]);
    }
    Bgra8Image::from_vec(x.len() as u32, y.len() as u32, x.len() as u32 * 4, pixels).unwrap()
}

// The place of each view of a box that starts at the left edge of the window.
// A view that did not join has none.
fn places(window: Window, width: i32, scrolls: &[i32]) -> Vec<Option<i32>> {
    let view = |k: usize| {
        cut(
            &window.screen(scrolls[k], k as u32),
            0..width,
            0..window.height,
        )
    };
    let mut s = Stitcher::with_dpi(&view(0), 120).unwrap();
    (1..scrolls.len())
        .map(|k| {
            let direction = if scrolls[k] < scrolls[k - 1] {
                Direction::Up
            } else {
                Direction::Down
            };
            let state = s.push_directed(&view(k), None, Some(direction));
            (state == State::Good).then(|| s.position())
        })
        .collect()
}

// The views of a box that ends some columns past the window, and the place
// of each view.
fn past_the_window(
    size: (i32, i32),
    past: i32,
    beside: Beside,
    step: i32,
    views: i32,
) -> (Vec<Option<i32>>, Vec<Option<i32>>) {
    let window = Window {
        width: size.0 - past,
        height: size.1,
        beside,
    };
    let scrolls: Vec<i32> = (0..=views).map(|k| k * step).collect();
    let want = scrolls[1..].iter().map(|&scroll| Some(scroll)).collect();
    (places(window, size.0, &scrolls), want)
}

fn joins(size: (i32, i32), past: i32, beside: Beside, step: i32, views: i32) {
    let (got, want) = past_the_window(size, past, beside, step, views);
    assert_eq!(
        got, want,
        "box {size:?}, {past} columns past the window, {beside:?}, step {step}"
    );
}

#[test]
fn a_box_far_past_the_scrollbar_joins_beside_a_plain_desktop() {
    joins((1711, 1201), 36, Beside::Plain, 208, 3);
    joins((1711, 1201), 200, Beside::Plain, 208, 3);
}

#[test]
fn a_box_past_the_scrollbar_joins_beside_another_window() {
    joins((1323, 1202), 36, Beside::Text, 125, 3);
}

#[test]
fn content_that_changes_beside_the_scrollbar_is_outside_the_page() {
    joins((1323, 1202), 8, Beside::Moving(0), 208, 3);
    joins((1304, 1206), 32, Beside::Clock(3), 208, 5);
    joins((1304, 1206), 200, Beside::Moving(0), 375, 3);
}

#[test]
fn small_steps_join_past_the_scrollbar() {
    joins((1304, 1206), 64, Beside::Plain, 25, 4);
}

#[test]
fn a_view_at_the_last_joined_place_ends_a_loss_beside_changing_content() {
    let window = Window {
        width: 1315,
        height: 1202,
        beside: Beside::Clock(0),
    };
    let scrolls = [0, 208, 416, 2000, 416, 624];
    let view = |k: usize| cut(&window.screen(scrolls[k], k as u32), 0..1323, 0..1202);
    let mut s = Stitcher::with_dpi(&view(0), 120).unwrap();
    for k in 1..3 {
        assert_eq!(
            s.push_directed(&view(k), None, Some(Direction::Down)),
            State::Good
        );
    }
    // The view is too far from the last view.
    assert_eq!(
        s.push_directed(&view(3), None, Some(Direction::Down)),
        State::Lost
    );
    let back = view(4);
    assert_ne!(
        s.push_directed(&back, None, Some(Direction::Up)),
        State::Good
    );
    assert!(s.at_reference_at(&back, None));
    assert_eq!(
        s.push_directed(&view(5), None, Some(Direction::Down)),
        State::Good
    );
    assert_eq!((s.position(), s.height()), (624, 624 + 1202));
}

// A part that does not scroll with its own scrollbar, and at its right a
// part of the page that scrolls.
fn panes(window: Window, scroll: i32) -> Bgra8Image {
    let (still, moved) = (window.screen(0, 0), window.screen(scroll, 0));
    let bar = ((window.width - BAR) * 4) as usize..(window.width * 4) as usize;
    let mut pixels = Vec::new();
    for y in 0..window.height as u32 {
        pixels.extend_from_slice(&still.row(y)[..700 * 4]);
        pixels.extend_from_slice(&still.row(y)[bar.clone()]);
        pixels.extend_from_slice(&moved.row(y)[300 * 4..800 * 4]);
    }
    let width = 700 + BAR as u32 + 500;
    Bgra8Image::from_vec(width, window.height as u32, width * 4, pixels).unwrap()
}

#[test]
fn a_scrollbar_that_stays_at_the_left_of_the_scrolled_part_places_no_view() {
    let window = Window {
        width: 1323,
        height: 1202,
        beside: Beside::Plain,
    };
    let scrolls = [0, 208, 416, 2000, 2208, 416, 624];
    let mut s = Stitcher::with_dpi(&panes(window, 0), 120).unwrap();
    for pair in scrolls.windows(2) {
        let direction = if pair[1] < pair[0] {
            Direction::Up
        } else {
            Direction::Down
        };
        let state = s.push_directed(&panes(window, pair[1]), None, Some(direction));
        assert_ne!(state, State::Good);
    }
}

#[test]
#[ignore]
fn narrow_windows_join_at_all_steps_and_box_edges() {
    let mut failed = Vec::new();
    let mut boxes = 0;
    for size in [(1323, 1202), (1304, 1206), (1711, 1201)] {
        for step in [25, 125, 208, 375] {
            for past in [0, 8, 32, 36, 64, 200] {
                for beside in [
                    Beside::Plain,
                    Beside::Text,
                    Beside::Moving(0),
                    Beside::Clock(3),
                ] {
                    boxes += 1;
                    let (got, want) = past_the_window(size, past, beside, step, 6);
                    if got != want {
                        failed.push(format!("{size:?} {past} {beside:?} {step}: {got:?}"));
                    }
                }
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} of {boxes} boxes: {failed:#?}",
        failed.len()
    );
}

// A view painted from a colour for each pixel.
fn paint(w: i32, h: i32, px: impl Fn(i32, i32) -> [i32; 3]) -> Bgra8Image {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let c = px(x, y);
            pixels.extend([c[0] as u8, c[1] as u8, c[2] as u8, 255]);
        }
    }
    Bgra8Image::from_vec(w as u32, h as u32, w as u32 * 4, pixels).unwrap()
}

// Black marks on white. Lines of marks are 20 rows apart, and each row of a
// line is different.
fn ink(x: i32, y: i32, salt: u32) -> [i32; 3] {
    let (line, row) = (y.div_euclid(20), y.rem_euclid(20));
    let mark = (5..15).contains(&row)
        && !mix(salt + (line * 16 + row) as u32, (x / 3) as u32).is_multiple_of(2);
    if mark { [30; 3] } else { [255; 3] }
}

// Dark numbers on white, in columns of 106 pixels and lines of 22 rows. Each
// line has other numbers.
fn numbers(x: i32, y: i32) -> [i32; 3] {
    const DIGITS: [u16; 10] = [
        0o75557, 0o26227, 0o71747, 0o71717, 0o55711, 0o74717, 0o74757, 0o71111, 0o75757, 0o75717,
    ];
    let (dx, dy) = (x % 106, y.rem_euclid(22));
    let number = (y.div_euclid(22) + 1001) * 103 + x / 106;
    let digit = DIGITS[(number / 10i32.pow((dx / 14) as u32 % 6) % 10) as usize];
    if dy < 15 && dx < 84 && dx % 14 < 9 && digit & (1 << (dy / 3 * 3 + dx % 14 / 3)) != 0 {
        [[68, 26, 45][(dy % 3) as usize]; 3]
    } else {
        [255; 3]
    }
}

// The tone of a white gutter with a gray mark that has soft ends.
fn mark(columns: Range<i32>, rows: Range<i32>, x: i32, y: i32) -> [i32; 3] {
    if !columns.contains(&x) || !rows.contains(&y) {
        [255; 3]
    } else if y - rows.start < 2 || rows.end - y <= 2 {
        [200; 3]
    } else {
        [150; 3]
    }
}

// Forms that repeat at the left, a white gutter with a mark, a rule, and at
// the right text that does not repeat. The mark has the form of a thumb.
#[derive(Clone, Copy)]
struct Gutter {
    size: (i32, i32),
    // The column of the rule at the right of the gutter.
    rule: i32,
    // The rows after which the forms at the left repeat.
    period: i32,
    // The rows of the mark at the start of the document.
    mark: (i32, i32),
    // The rows that the mark moves down the screen for a number of rows of
    // scroll: (0, 1) stays, (-1, 1) is a part of the document, and (1, 25)
    // moves as the thumb of a long page.
    moves: (i32, i32),
}

impl Gutter {
    // The view at a scroll position. A part of the text at the right can be
    // different.
    fn view(self, scroll: i32, changed: bool) -> Bgra8Image {
        paint(self.size.0, self.size.1, |x, y| {
            let doc = y + scroll;
            if x < self.rule - 36 {
                ink(x, doc.rem_euclid(self.period), 1)
            } else if x < self.rule {
                let row = y - scroll * self.moves.0 / self.moves.1;
                mark(
                    self.rule - 18..self.rule - 6,
                    self.mark.0..self.mark.1,
                    x,
                    row,
                )
            } else if x == self.rule {
                [200; 3]
            } else if changed && x > self.rule + 60 && (200..400).contains(&y) {
                ink(x, y, 99)
            } else {
                ink(x, doc, 2)
            }
        })
    }

    // No view of the scroll positions joins at a wrong place. The second
    // view can have changed text.
    fn never_wrong(self, scrolls: &[i32], changed: bool) {
        let mut s = Stitcher::new(&self.view(scrolls[0], false)).unwrap();
        for (k, &scroll) in scrolls.iter().enumerate().skip(1) {
            let state = s.push_directed(&self.view(scroll, changed && k == 1), None, None);
            let place = s.position() + scrolls[0];
            assert!(
                state != State::Good || place == scroll,
                "the view at {scroll} joined at {place}"
            );
        }
    }
}

#[test]
fn a_mark_that_stays_in_a_gutter_is_no_scrollbar() {
    for rows in [(280, 296), (280, 340)] {
        let page = Gutter {
            size: (700, 600),
            rule: 360,
            period: 660,
            mark: rows,
            moves: (0, 1),
        };
        page.never_wrong(&[0, 40, 80, 800, 840, 880], true);
    }
    let page = Gutter {
        size: (1000, 800),
        rule: 580,
        period: 1800,
        mark: (300, 360),
        moves: (0, 1),
    };
    page.never_wrong(&[0, 100, 2000], true);
}

#[test]
fn a_thumb_that_moves_with_the_document_is_no_scrollbar() {
    let page = Gutter {
        size: (1000, 800),
        rule: 580,
        period: 1800,
        mark: (700, 760),
        moves: (-1, 1),
    };
    page.never_wrong(&[500, 560, 2600], true);
}

#[test]
fn a_mark_that_moves_as_a_thumb_places_no_view_past_the_overlap() {
    let page = Gutter {
        size: (1000, 800),
        rule: 580,
        period: 1800,
        mark: (300, 360),
        moves: (1, 25),
    };
    page.never_wrong(&[0, 100, 2000], true);
    page.never_wrong(&[0, 100, 200, 2100, 2200], true);
}

// A window with a page of forms that repeat, or of text that does not, and
// its scrollbar at the right. The box goes on past the window: a border and
// text that stays.
#[derive(Clone, Copy)]
struct Forms {
    size: (i32, i32),
    side: i32,
    // The rows after which the forms repeat.
    period: i32,
}

impl Forms {
    // The view at a scroll position of a document of a number of rows.
    fn view(self, scroll: i32, rows: i32) -> Bgra8Image {
        let (w, h) = self.size;
        let length = ((h - 46) * h / rows).max(40);
        let top = 23 + scroll * (h - 46 - length) / (rows - h);
        paint(w + self.side, h, |x, y| match x - w {
            0 => [96; 3],
            1.. => ink(x - w, y, 4),
            past if past >= -BAR => [bar(past + BAR, y, h, top, length); 3],
            _ => ink(x, (y + scroll).rem_euclid(self.period), 1),
        })
    }

    // The states and the places of the views, from the first view.
    fn session(self, views: &[(i32, i32)]) -> Vec<(State, i32)> {
        let mut s = Stitcher::new(&self.view(views[0].0, views[0].1)).unwrap();
        let place = |&(scroll, rows): &(i32, i32)| {
            let state = s.push(&self.view(scroll, rows));
            (state, s.position() + views[0].0)
        };
        views[1..].iter().map(place).collect()
    }
}

#[test]
fn a_jump_of_one_period_does_not_join_beside_the_scrollbar_of_the_page() {
    for side in [60, 150] {
        let page = Forms {
            size: (900, 700),
            side,
            period: 1400,
        };
        // The view at 2050 shows the forms of the view at 650.
        let scrolls = [50, 250, 450, 2050, 650];
        let views = scrolls.map(|scroll| (scroll, 7200));
        let joined = [State::Good, State::Good, State::Lost, State::Good];
        let expected: Vec<_> = joined.into_iter().zip([250, 450, 450, 650]).collect();
        assert_eq!(page.session(&views), expected, "a side of {side} columns");
    }
}

#[test]
fn a_narrow_side_that_stays_joins_beside_a_thumb_that_moves_two_rows_or_none() {
    for rows in [93_600, 400_000] {
        let page = Forms {
            size: (649, 893),
            side: 7,
            period: 1_000_000,
        };
        let views: Vec<_> = (0..7).map(|n| (n * 232, rows)).collect();
        let expected: Vec<_> = (1..7).map(|n| (State::Good, n * 232)).collect();
        assert_eq!(page.session(&views), expected, "a document of {rows} rows");
    }
}

#[test]
fn a_page_that_becomes_longer_joins_beside_its_shorter_thumb() {
    for side in [30, 60] {
        let page = Forms {
            size: (900, 700),
            side,
            period: 1_000_000,
        };
        // The document becomes longer two times. Its thumb becomes shorter
        // and moves back.
        let rows = [4000, 4000, 4000, 9000, 9000, 9000, 14_000, 14_000];
        let views: Vec<_> = (0..8).map(|n| (n as i32 * 150, rows[n])).collect();
        let expected: Vec<_> = (1..8).map(|n| (State::Good, n * 150)).collect();
        assert_eq!(page.session(&views), expected, "a side of {side} columns");
    }
}

#[test]
fn a_picture_that_loads_late_does_not_end_a_capture_beside_a_narrow_side() {
    let page = Forms {
        size: (1000, 900),
        side: 7,
        period: 1_000_000,
    };
    // The thumb keeps its length and moves back.
    let rows = |n| if n < 5 { 27_000 } else { 27_717 };
    let views: Vec<_> = (0..13).map(|n| (15_525 + n * 124, rows(n))).collect();
    let expected: Vec<_> = (1..13).map(|n| (State::Good, 15_525 + n * 124)).collect();
    assert_eq!(page.session(&views), expected);
}

#[test]
fn a_false_return_on_repeated_forms_does_not_join_beside_a_wide_side() {
    let page = Forms {
        size: (605, 844),
        side: 100,
        period: 1243,
    };
    // After a jump past the overlap, the page moves up by one period to an
    // earlier copy of the last joined forms. Later views must not join there.
    let scrolls = [8832, 9027, 9222, 10_366, 7979, 8174, 8369, 8564];
    let views: Vec<_> = scrolls.iter().map(|&scroll| (scroll, 18_645)).collect();
    let got = page.session(&views);
    assert_eq!(got[0], (State::Good, 9027));
    assert_eq!(got[1], (State::Good, 9222));
    for (&(state, place), &scroll) in got[2..].iter().zip(&scrolls[3..]) {
        assert!(
            state != State::Good || place == scroll,
            "the view at {scroll} joined at {place}"
        );
    }
}

#[test]
fn a_mark_that_becomes_longer_does_not_join_repeated_forms() {
    // A bar beside repeated forms moves as a thumb on the first step, then
    // becomes longer when the page jumps by one period.
    let (w, h, bx, per) = (1526, 1083, 1061, 1300);
    let scrolls = [0, 179, 1526, 1573, 1620];
    let view = |step: usize, scroll: i32| {
        let top = 120 + scroll / 25;
        let length = if step < 2 {
            80
        } else {
            (80 + scroll / 12).min(h - top - 20)
        };
        paint(w, h, |x, y| {
            if x < bx {
                ink(x, (y + scroll).rem_euclid(per), 1)
            } else if x < bx + BAR {
                [bar(x - bx, y, h, top, length); 3]
            } else if x == bx + BAR {
                [200; 3]
            } else {
                ink(x, y, 50 + step as u32 * 97)
            }
        })
    };
    let mut s = Stitcher::new(&view(0, scrolls[0])).unwrap();
    for (step, &scroll) in scrolls.iter().enumerate().skip(1) {
        let state = s.push(&view(step, scroll));
        let place = s.position() + scrolls[0];
        assert!(
            state != State::Good || place == scroll,
            "the view at {scroll} joined at {place}"
        );
    }
}

#[test]
fn a_replayed_view_updates_the_thumb_of_the_side() {
    // A small overlay appears after the side is accepted. The next view
    // learns the overlay and replays the refused view before joining.
    let (w, h, side, rows) = (900, 600, 117, 5128);
    let view = |step: usize, scroll: i32, overlay: bool| {
        let length = ((h - 46) * h / rows).max(20);
        let top = 23 + scroll * (h - 46 - length) / (rows - h);
        paint(w + side, h, |x, y| {
            if x >= w {
                ink(x - w, y, 4 + step as u32 * 991)
            } else if x >= w - BAR {
                let m = mark(w - BAR + 4..w - BAR + 15, top..top + length, x, y);
                if m == [255; 3] { [252; 3] } else { m }
            } else if overlay && (436..556).contains(&x) && (272..342).contains(&y) {
                if (x + y) % 9 < 3 {
                    [200, 40, 40]
                } else {
                    [60, 60, 200]
                }
            } else if (y + scroll).rem_euclid(503) < 324 {
                ink(x, y + scroll, 1)
            } else {
                [255; 3]
            }
        })
    };
    let scrolls = [155, 256, 441, 530, 558, 704];
    let mut s = Stitcher::new(&view(0, scrolls[0], false)).unwrap();
    assert_eq!(s.push(&view(1, scrolls[1], false)), State::Good);
    assert_eq!(s.position(), scrolls[1] - scrolls[0]);
    assert_ne!(s.push(&view(2, scrolls[2], true)), State::Good);
    for (step, &scroll) in scrolls.iter().enumerate().skip(3) {
        assert_eq!(
            s.push(&view(step, scroll, true)),
            State::Good,
            "at {scroll}"
        );
        assert_eq!(s.position(), scroll - scrolls[0]);
    }
}

#[test]
fn a_long_mark_that_moves_as_a_short_thumb_places_no_view_past_the_overlap() {
    // The track is four times as long as the mark, and a view that moved
    // the mark 80 rows cannot be 140 rows farther.
    let page = Gutter {
        size: (700, 600),
        rule: 410,
        period: 660,
        mark: (280, 420),
        moves: (1, 10),
    };
    page.never_wrong(&[0, 100, 200, 1000], false);
}

// A part that stays with a scrollbar at its right, and the scrolled part at
// the right of that scrollbar.
fn beside_a_still_part(scroll: i32) -> Bgra8Image {
    paint(906, 900, |x, y| match x {
        ..520 => numbers(x + 20, y),
        520..538 => [bar(x - 520, y, 900, 200, 300); 3],
        538..544 => [255; 3],
        _ => numbers(x - 544, y + scroll),
    })
}

#[test]
fn a_scrollbar_at_the_left_of_the_scrolled_part_does_not_end_the_session() {
    let mut s = Stitcher::new(&beside_a_still_part(0)).unwrap();
    for scroll in [100, 200] {
        assert_eq!(s.push(&beside_a_still_part(scroll)), State::Good);
        assert_eq!(s.position(), scroll);
    }
    assert_ne!(s.push(&beside_a_still_part(3000)), State::Good);
    assert_eq!(s.push(&beside_a_still_part(300)), State::Good);
    assert_eq!(s.position(), 300);
}

// The scrolled part with a scrollbar that stays in it, and a part that stays
// at the right.
fn beside_a_sidebar(scroll: i32) -> Bgra8Image {
    paint(1200, 800, |x, y| match x {
        680..698 => [bar(x - 680, y, 800, 200, 300); 3],
        ..800 => numbers(x, y + scroll),
        _ => numbers(x - 800, y),
    })
}

#[test]
fn a_view_that_does_not_join_between_panes_leaves_the_columns() {
    let mut s = Stitcher::new(&beside_a_sidebar(0)).unwrap();
    assert_eq!(s.push(&beside_a_sidebar(150)), State::Good);
    let columns = s.columns.clone();
    assert_ne!(s.push(&beside_a_sidebar(5000)), State::Good);
    assert_eq!(s.columns, columns);
    assert_eq!(s.push(&beside_a_sidebar(150)), State::Waiting);
}

#[test]
fn undo_keeps_the_side_with_the_columns() {
    let window = Window {
        width: 1259,
        height: 1202,
        beside: Beside::Plain,
    };
    let view = |scroll: i32| cut(&window.screen(scroll, 0), 0..1323, 0..1202);
    let mut s = Stitcher::with_dpi(&view(0), 120).unwrap();
    assert_eq!(
        s.push_directed(&view(208), None, Some(Direction::Down)),
        State::Good
    );
    let side = (s.outer, s.columns.clone());
    assert_ne!(side.0[1], 0);
    assert!(s.undo());
    assert_eq!((s.outer, s.columns.clone()), side);
    assert_eq!(
        s.push_directed(&view(2000), None, Some(Direction::Down)),
        State::Lost
    );
    let back = view(0);
    assert_ne!(
        s.push_directed(&back, None, Some(Direction::Up)),
        State::Lost
    );
    assert!(s.at_reference_at(&back, None));
    assert_eq!(
        s.push_directed(&view(208), None, Some(Direction::Down)),
        State::Good
    );
    assert_eq!(s.position(), 208);
}

#[test]
fn undo_puts_the_thumb_of_the_side_back() {
    let window = Window {
        width: 1259,
        height: 1202,
        beside: Beside::Plain,
    };
    let view = |scroll: i32| cut(&window.screen(scroll, 0), 0..1323, 0..1202);
    let at = |n: u64| Duration::from_secs(n);
    let mut s = Stitcher::with_dpi(&view(0), 120).unwrap();
    for (n, scroll) in [(1, 208), (2, 416)] {
        assert_eq!(s.push_timed(&view(scroll), None, None, at(n)), State::Good);
    }
    let thumb = (s.bar.clone(), s.rate);
    assert!(thumb.0.is_some() && thumb.1.is_some(), "{thumb:?}");
    assert_eq!(s.push_timed(&view(624), None, None, at(3)), State::Good);
    assert_ne!(s.bar, thumb.0);
    assert!(s.undo());
    assert_eq!((s.bar.clone(), s.rate), thumb);
    // The step from the restored place agrees with the restored thumb.
    assert_ne!(s.push_timed(&view(416), None, None, at(4)), State::Lost);
    assert_eq!(s.push_timed(&view(624), None, None, at(5)), State::Good);
    assert_eq!(s.position(), 624);
}

// The narrow window with a tall part in the page that has its own
// scrollbar. A panel can cover the scrollbar of the window.
fn with_a_tall_part(window: Window, scroll: i32, panel: bool) -> Bgra8Image {
    let screen = window.screen(scroll, 0);
    paint(1323, window.height, |x, y| {
        let px = &screen.row(y as u32)[x as usize * 4..][..3];
        if panel && (800..1140).contains(&x) && (300..700).contains(&y) {
            [90, 90, 120]
        } else if y < HEAD || !(755..=791).contains(&x) || !(300..2500).contains(&(y + scroll)) {
            [px[0] as i32, px[1] as i32, px[2] as i32]
        } else if x == 791 {
            [200; 3]
        } else {
            mark(773..785, 900..960, x, y + scroll)
        }
    })
}

#[test]
fn a_panel_over_the_scrollbar_does_not_move_the_side() {
    let window = Window {
        width: 1123,
        height: 1202,
        beside: Beside::Plain,
    };
    let view = |scroll: i32, panel: bool| with_a_tall_part(window, scroll, panel);
    let mut s = Stitcher::with_dpi(&view(0, false), 120).unwrap();
    assert_eq!(
        s.push_directed(&view(208, false), None, Some(Direction::Down)),
        State::Good
    );
    assert_eq!(s.outer, [0, 800]);
    s.push_directed(&view(416, true), None, Some(Direction::Down));
    assert_eq!(s.outer, [0, 800]);
    s.push_directed(&view(208, false), None, Some(Direction::Up));
    for scroll in [416, 624] {
        assert_eq!(
            s.push_directed(&view(scroll, false), None, Some(Direction::Down)),
            State::Good
        );
        assert_eq!((s.position(), s.outer), (scroll, [0, 800]));
    }
}

// Pages with many places that have a part of the form of a scrollbar: a
// slope from left to right, stripes, and stripes with a mark that stays.
fn many_places(kind: usize, scroll: i32) -> Bgra8Image {
    paint(1200, 600, |x, y| {
        if x < 500 {
            ink(x, y + scroll, 7)
        } else if kind == 2 && (880..920).contains(&x) {
            mark(895..907, 200..260, x, y)
        } else if kind == 0 {
            [100 + x % 150; 3]
        } else {
            [235 + 15 * (x / 2 % 2); 3]
        }
    })
}

#[test]
fn a_view_that_does_not_join_examines_few_places_for_a_scrollbar() {
    for dpi in [96, 144, 192] {
        for kind in 0..3 {
            let mut s = Stitcher::with_dpi(&many_places(kind, 0), dpi).unwrap();
            let before = crate::veil::THUMBS.get();
            assert_ne!(s.push(&many_places(kind, 5000)), State::Good);
            let calls = crate::veil::THUMBS.get() - before;
            assert!(calls <= 16, "{calls} searches for a thumb at {dpi} dpi");
        }
    }
}

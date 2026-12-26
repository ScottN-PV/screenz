//! Pages on which the join below a fixed backdrop gave a wrong picture.
use super::*;

type Tone = [i32; 3];
const WHITE: Tone = [255; 3];
const INK: Tone = [30; 3];

fn mix(a: u32, b: u32) -> u32 {
    let mut v = a.wrapping_mul(0x9e37_79b1) ^ b.wrapping_mul(0x85eb_ca6b);
    v ^= v >> 15;
    v = v.wrapping_mul(0x2c1b_3c6d);
    v ^ (v >> 12)
}

fn paint(w: i32, h: i32, px: impl Fn(i32, i32) -> Tone) -> Bgra8Image {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let c = px(x, y);
            pixels.extend([c[0] as u8, c[1] as u8, c[2] as u8, 255]);
        }
    }
    Bgra8Image::from_vec(w as u32, h as u32, w as u32 * 4, pixels).unwrap()
}

fn over(c: Tone, alpha: i32, below: Tone) -> Tone {
    [0, 1, 2].map(|i| (alpha * c[i] + (256 - alpha) * below[i] + 128) >> 8)
}

// Lines of marks, 20 rows apart. Each row of a line is different.
fn marks(x: i32, y: i32, salt: u32) -> bool {
    let (line, row) = (y.div_euclid(20), y.rem_euclid(20));
    (5..15).contains(&row)
        && x >= 0
        && !mix(salt + (line * 16 + row) as u32, (x / 3) as u32).is_multiple_of(2)
}

// A digit of 5 by 9 pixels.
fn digit(x: i32, y: i32, n: u32) -> bool {
    (0..5).contains(&x) && (0..9).contains(&y) && mix(n, (y * 5 + x) as u32) % 2 == 1
}

// A fixed picture with a smooth slope, in screen coordinates.
fn slope(x: i32, y: i32, w: i32, h: i32) -> Tone {
    [
        120 + x * 90 / w + y * 40 / h,
        150 + x * 40 / w + y * 60 / h,
        215 - x * 50 / w - y * 30 / h,
    ]
}

// A fixed picture of flat tones with sharp edges.
fn shapes(x: i32, y: i32, w: i32, h: i32) -> Tone {
    let mut c = [222, 222, 188];
    if (x - w / 2).pow(2) / 9 + (y - h * 2 / 3).pow(2) < (h / 5).pow(2) {
        c = [228, 227, 198]
    }
    if x < 70 && (y - h / 2).abs() < 110 - x {
        c = [205, 200, 160]
    }
    if x > w - 45 && (h / 5..h / 2).contains(&y) {
        c = [200, 196, 150]
    }
    if (y - h * 7 / 8).pow(2) + (x - 30).pow(2) < 60 * 60 {
        c = [244, 244, 230]
    }
    if y < h / 6 && x > w * 2 / 3 {
        c = [236, 236, 205]
    }
    c
}

// Flat tones with sharp edges on a smooth slope.
fn mixed(x: i32, y: i32, w: i32, h: i32) -> Tone {
    shapes(x, y, w, h).map(|v| v - 25 + x * 20 / w + y * 30 / h)
}

fn push_all(views: &[Bgra8Image]) -> (Vec<(State, i32)>, Bgra8Image) {
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    let states = views[1..]
        .iter()
        .map(|v| {
            let state = s.push(v);
            (state, s.position())
        })
        .collect();
    (states, s.finish())
}

// Cards that repeat at one pitch, between margins that show the picture.
#[derive(Clone, Copy)]
struct Cards {
    w: i32,
    h: i32,
    pitch: i32,
    // 256 for an opaque card.
    card: i32,
    margin: i32,
    flat: bool,
    // Each card has its own number.
    differ: bool,
    // The digits of the number.
    digits: i32,
    // A fixed band of this height above the cards.
    header: i32,
    // The number is in a line of text.
    titled: bool,
    // The size of a digit, in units of 5 by 9 pixels.
    scale: i32,
}

impl Cards {
    fn view(self, scroll: i32) -> Bgra8Image {
        let Cards { w, h, pitch, .. } = self;
        paint(w, h, |x, y| {
            if y < self.header {
                let mark = y > 8 && (20..w / 2).contains(&x) && marks(x, y + 12, 8);
                return if mark { INK } else { [246, 244, 240] };
            }
            let below = if self.flat {
                shapes(x, y, w, h)
            } else {
                slope(x, y, w, h)
            };
            let (n, r) = (
                (y + scroll).div_euclid(pitch),
                (y + scroll).rem_euclid(pitch),
            );
            if !(40..w - 40).contains(&x) || !(10..pitch - 10).contains(&r) {
                return over(WHITE, self.margin, below);
            }
            let n = if self.differ { n as u32 } else { 0 };
            let edge = x == 40 || x == w - 41 || r == 10 || r == pitch - 11;
            let c = if edge {
                [188, 180, 169]
            } else if (0..self.digits).any(|i| {
                let at = |v: i32| v.div_euclid(self.scale);
                digit(
                    at(x - 60 - 8 * self.scale * i),
                    at(r - 24),
                    n + 77 * i as u32,
                )
            }) || (r >= 40 && x < w - 60 && marks(x - 50, r, 1))
                || (self.titled && r < 40 && (100..w - 60).contains(&x) && marks(x, r + 2, 3))
            {
                INK
            } else {
                WHITE
            };
            over(c, self.card, below)
        })
    }
    fn jump(self, to: i32) -> (State, i32) {
        push_all(&[self.view(0), self.view(to)]).0[0]
    }
}

const EQUAL_CARDS: Cards = Cards {
    w: 1133,
    h: 800,
    pitch: 600,
    card: 256,
    margin: 228,
    flat: false,
    differ: false,
    digits: 2,
    header: 0,
    titled: false,
    scale: 1,
};
const NUMBERED_CARDS: Cards = Cards {
    w: 800,
    h: 700,
    pitch: 240,
    card: 225,
    margin: 225,
    flat: true,
    differ: true,
    digits: 2,
    header: 0,
    titled: false,
    scale: 1,
};
const SWEEP: [i32; 24] = [
    14, 40, 77, 100, 125, 150, 200, 226, 240, 254, 280, 300, 333, 360, 400, 440, 466, 480, 494,
    520, 560, 600, 640, 690,
];

// A page of 600 by 480 with translucent margins of 40 pixels.
fn margins(x: i32, y: i32, veil: bool, c: Tone) -> Tone {
    if (40..560).contains(&x) {
        c
    } else {
        over(WHITE, if veil { 225 } else { 256 }, mixed(x, y, 600, 480))
    }
}

fn footer(veil: bool, scroll: i32) -> Bgra8Image {
    paint(600, 480, |x, y| {
        if y >= 440 {
            let mark = (60..300).contains(&x) && marks(x, y - 440 + 20, 9);
            return if y == 440 {
                [230; 3]
            } else if mark {
                [225; 3]
            } else {
                [238; 3]
            };
        }
        let doc = y + scroll;
        let ink = !(400..540).contains(&doc) && marks(x - 50, doc, 2) && x < 540;
        margins(x, y, veil, if ink { INK } else { WHITE })
    })
}

// An opaque page with a tinted bar that has one width in each view.
fn tint(scroll: i32, width: i32) -> Bgra8Image {
    paint(320, 300, |x, y| {
        let doc = y + scroll;
        if (100..130).contains(&doc) {
            if (20..20 + width).contains(&x) {
                [230, 240, 255]
            } else {
                WHITE
            }
        } else if (10..300).contains(&x) && marks(x, doc, 4) {
            INK
        } else {
            WHITE
        }
    })
}

// An opaque page with a pale chart that is there only after it loaded.
fn chart(scroll: i32, loaded: bool) -> Bgra8Image {
    paint(1000, 800, |x, y| {
        let doc = y + scroll;
        if (1200..1450).contains(&doc) {
            let bar = (x - 100).rem_euclid(80) < 50
                && (100..900).contains(&x)
                && doc >= 1200 + (mix(7, x as u32 / 80) % 150) as i32;
            if loaded && bar {
                [245, 238, 232]
            } else {
                WHITE
            }
        } else if (20..960).contains(&x) && marks(x, doc, 5) {
            INK
        } else {
            WHITE
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Pale {
    // Wide light marks in a translucent panel.
    Panel,
    // Narrow light marks on the opaque card.
    Specks,
    // Three light digits of double size on the opaque card.
    Digits,
    // One black digit, and only three lines of text.
    Black,
}

// Rows 300 to 420 of the document have the pale content. The salt selects it.
fn pale(kind: Pale, veil: bool, scroll: i32, salt: u32) -> Bgra8Image {
    let margins = |x: i32, y: i32, veil: bool, c: Tone| {
        if kind != Pale::Black {
            margins(x, y, veil, c)
        } else if (150..450).contains(&x) {
            c
        } else {
            // Wide margins: the picture alone changes colour often in a row.
            over(WHITE, if veil { 192 } else { 256 }, slope(x, y, 600, 480))
        }
    };
    paint(600, 480, |x, y| {
        let doc = y + scroll;
        let text = if kind == Pale::Black {
            (100..140).contains(&doc) || doc >= 450
        } else {
            !(300..420).contains(&doc)
        };
        if text {
            let ink = marks(x - 160, doc, 2) && x < 440;
            return margins(x, y, veil, if ink { INK } else { WHITE });
        }
        let line = (doc / 20) as u32;
        match kind {
            Pale::Panel if (300..420).contains(&doc) => {
                let mark = (60..540).contains(&x)
                    && marks(0, doc, 0)
                    && mix(salt + line, x as u32 / 12).is_multiple_of(2);
                let c = if mark { [233; 3] } else { WHITE };
                over(c, if veil { 200 } else { 256 }, mixed(x, y, 600, 480))
            }
            Pale::Specks => {
                let at = x - 100 - (mix(salt + line, 3) % 300) as i32;
                let mark = (300..420).contains(&doc)
                    && marks(0, doc, 0)
                    && (0..32).contains(&at)
                    && at % 8 < 3;
                margins(x, y, veil, if mark { [233; 3] } else { WHITE })
            }
            Pale::Digits => {
                let (dx, dy) = ((x - 100) / 2, (doc - 330) / 2);
                let mark = doc >= 330
                    && x >= 100
                    && (0..3).any(|i| digit(dx - 7 * i, dy, salt + i as u32));
                margins(x, y, veil, if mark { [226; 3] } else { WHITE })
            }
            _ => {
                let mark = digit(x - 300, doc - 250, salt);
                margins(x, y, veil, if mark { INK } else { WHITE })
            }
        }
    })
}

// The tone of a bar with round ends at a column and a row of it.
fn round(x: i32, y: i32, width: i32, length: i32, c: Tone) -> Tone {
    let end = y.min(length - 1 - y);
    let inset = (3 - end).max(0);
    if !(0..length).contains(&y) || x < inset - 1 || x > width - inset {
        WHITE
    } else if x == inset - 1 || x == width - inset {
        if inset == 0 {
            WHITE
        } else {
            over(c, 96, WHITE)
        }
    } else {
        c
    }
}

// An opaque page with a chart bar of 8 pixels at the right edge. Two digits
// in the columns of the bar, lower in the document, change with the salt.
fn chart_bar(scroll: i32, salt: u32) -> Bgra8Image {
    paint(400, 400, |x, y| {
        let doc = y + scroll;
        if (385..395).contains(&x) && (80..220).contains(&doc) {
            round(x - 386, doc - 80, 8, 140, [200, 120, 60])
        } else if salt >= 100 && (387..398).contains(&x) && doc >= 420 {
            // A column of text in place of the digits.
            if marks(x, doc, salt) { INK } else { WHITE }
        } else if digit(x - 387, doc - 420, salt)
            || digit(x - 393, doc - 420, salt + 9)
            || ((10..360).contains(&x) && marks(x, doc, 6))
        {
            INK
        } else {
            WHITE
        }
    })
}

// Blocks of 900 rows with equal text. Only the colour of a stripe at the
// right edge tells them apart.
fn stripes(scroll: i32, width: i32) -> Bgra8Image {
    const TONES: [Tone; 3] = [[60, 60, 220], [220, 120, 40], [60, 180, 60]];
    paint(1000, 800, |x, y| {
        let (block, r) = ((y + scroll).div_euclid(900), (y + scroll).rem_euclid(900));
        let left = 996 - width;
        if (left - 1..997).contains(&x) && (100..700).contains(&r) {
            round(x - left, r - 100, width, 600, TONES[block as usize % 3])
        } else if (20..900).contains(&x) && marks(x, r, 3) {
            INK
        } else {
            WHITE
        }
    })
}

// A detailed picture at half the speed, and faint bands at the full speed.
fn parallax(scroll: i32) -> Bgra8Image {
    paint(400, 320, |x, y| {
        if x < 240 {
            let dark = mix(x as u32 / 2, (y + scroll / 2) as u32).is_multiple_of(2);
            if dark { [40; 3] } else { [200; 3] }
        } else if (260..380).contains(&x) && mix(5, (y + scroll) as u32 / 7).is_multiple_of(2) {
            [231; 3]
        } else {
            WHITE
        }
    })
}

fn steps(count: i32, step: i32, view: impl Fn(usize, i32) -> Bgra8Image) -> Vec<(State, i32)> {
    let views: Vec<_> = (0..count).map(|n| view(n as usize, n * step)).collect();
    push_all(&views).0
}

fn wrong((state, at): (State, i32), to: i32) -> bool {
    state == State::Good && at != to
}

#[test]
fn repeated_cards_on_a_fixed_picture_never_join_one_period_off() {
    for (pitch, to) in [(600, 700), (700, 750), (700, 800)] {
        // Equal cards have no place. Cards with their own digits have one.
        let equal = Cards {
            pitch,
            ..EQUAL_CARDS
        }
        .jump(to);
        assert_ne!(equal.0, State::Good, "pitch {pitch} to {to}");
        let own = Cards {
            pitch,
            differ: true,
            ..EQUAL_CARDS
        }
        .jump(to);
        assert!(!wrong(own, to), "pitch {pitch} to {to}: {own:?}");
    }
}

#[test]
fn translucent_cards_join_only_where_the_exact_join_does() {
    // The exact join takes these five for the nearest card on the small page.
    const EXACT: [i32; 5] = [226, 254, 466, 494, 690];
    for (w, h) in [(800, 700), (1133, 800)] {
        for to in SWEEP {
            let result = Cards {
                w,
                h,
                ..NUMBERED_CARDS
            }
            .jump(to);
            let known = w == 800 && EXACT.contains(&to);
            assert!(known || !wrong(result, to), "{w}x{h} to {to}: {result:?}");
        }
    }
}

#[test]
fn a_faint_fixed_footer_is_in_the_picture_once() {
    let (states, image) = push_all(&[footer(true, 0), footer(true, 20), footer(true, 120)]);
    for (n, to) in [20, 120].into_iter().enumerate() {
        assert!(!wrong(states[n], to), "{states:?}");
    }
    let gray = (0..image.height())
        .filter(|&y| image.row(y)[1200] == 238)
        .count();
    assert_eq!(gray, 39, "{states:?}");
    assert_eq!(image.height() as i32, 480 + states[1].1);
}

#[test]
fn a_tint_that_changes_on_an_opaque_page_is_refused() {
    for (from, to) in [(40, 200), (200, 40)] {
        let (states, _) = push_all(&[tint(0, from), tint(60, to)]);
        assert_eq!(states, [(State::Lost, 0)], "{from} to {to}");
    }
}

#[test]
fn a_pale_chart_that_loads_late_is_complete_or_refused() {
    // All of the chart is in the view when it loads.
    let views: Vec<_> = (0..6).map(|n| chart(n * 120, n == 5)).collect();
    let (states, image) = push_all(&views);
    assert_eq!(states[4], (State::Good, 600));
    for y in 600..1400 {
        assert!(image.row(y) == views[5].row(y - 600), "row {y}");
    }
    // Its first rows have left the view. A join would give half a chart.
    let states = steps(6, 250, |n, s| chart(s, n == 5));
    assert_eq!(states[3], (State::Good, 1000));
    assert_ne!(states[4].0, State::Good);
}

#[test]
fn rows_that_took_newer_pixels_return_with_undo() {
    let views: Vec<_> = (0..6).map(|n| chart(n * 120, n == 5)).collect();
    let before = push_all(&views[..5]).1;
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    for (n, v) in views[1..].iter().enumerate() {
        let state = s.push_timed(v, None, None, Duration::from_secs(n as u64));
        assert_eq!(state, State::Good);
    }
    assert!(s.undo());
    let after = s.finish();
    assert_eq!(after.height(), before.height());
    let rows: Vec<_> = (0..after.height())
        .filter(|&y| after.row(y) != before.row(y))
        .collect();
    assert!(
        rows.is_empty(),
        "{} rows from {:?} to {:?}",
        rows.len(),
        rows.first(),
        rows.last()
    );
}

#[test]
fn a_black_digit_that_changes_is_refused() {
    for veil in [true, false] {
        let views = [
            pale(Pale::Black, veil, 0, 1),
            pale(Pale::Black, veil, 50, 2),
        ];
        assert_ne!(push_all(&views).0[0].0, State::Good, "{veil}");
    }
}

#[test]
fn pale_content_that_changes_below_a_proven_backdrop_keeps_its_first_look() {
    for kind in [Pale::Panel, Pale::Specks, Pale::Digits] {
        // The margins show the backdrop in each row, so no row is exact.
        for to in [50, 330] {
            let views = [pale(kind, true, 0, 1), pale(kind, true, to, 2)];
            let (states, image) = push_all(&views);
            assert_eq!(states, [(State::Good, to)], "{}", kind as usize);
            for y in 300..420 {
                assert!(image.row(y) == views[0].row(y), "{} row {y}", kind as usize);
            }
        }
    }
}

#[test]
fn pale_content_that_changes_on_an_opaque_page_is_complete_or_refused() {
    for kind in [Pale::Panel, Pale::Specks, Pale::Digits] {
        // All of it is in the view: the picture has its newest look.
        let views = [pale(kind, false, 0, 1), pale(kind, false, 50, 2)];
        let (states, image) = push_all(&views);
        assert_eq!(states, [(State::Good, 50)], "{}", kind as usize);
        for y in 50..530 {
            assert!(
                image.row(y) == views[1].row(y - 50),
                "{} row {y}",
                kind as usize
            );
        }
        // A part of it has left the view.
        let first = |to| [pale(kind, false, 0, 1), pale(kind, false, 200, 1), to];
        let same = push_all(&first(pale(kind, false, 330, 1))).0;
        assert_eq!(same[1], (State::Good, 330), "{}", kind as usize);
        let changed = push_all(&first(pale(kind, false, 330, 2))).0;
        assert_ne!(changed[1].0, State::Good, "{}", kind as usize);
    }
}

#[test]
fn content_in_the_columns_of_a_chart_bar_is_compared() {
    // The bar has the form of a thumb, but it moves with the page.
    let states = steps(6, 60, |n, s| chart_bar(s, if n >= 4 { 200 } else { 100 }));
    assert_eq!(states[2], (State::Good, 180));
    assert_eq!(states[3..], [(State::Lost, 180); 2]);
    for width in [10, 14] {
        for to in [930, 960, 1000] {
            let (states, _) = push_all(&[stripes(0, width), stripes(to, width)]);
            assert_eq!(states, [(State::Lost, 0)], "width {width} to {to}");
        }
    }
}

#[test]
fn a_picture_at_half_the_speed_does_not_place_the_page() {
    assert_eq!(
        push_all(&[parallax(0), parallax(100)]).0,
        [(State::Lost, 0)]
    );
}

// The result of each page, for a comparison of two versions.
// A page of repeated cards from a seed, the step of the scroll and the
// number of views. The sum of the steps reaches a multiple of the pitch
// while successive views overlap.
fn random_cards(seed: u32) -> (Cards, i32, i32) {
    let pick = |k: u32, n: usize| mix(seed, k) as usize % n;
    let step = [50, 75, 100, 125, 150, 200, 250][pick(1, 7)];
    let pitches: Vec<i32> = (1..=6)
        .flat_map(|a| [1, 2].map(|b| (step * a, b)))
        .filter(|(n, b)| n % b == 0 && (150..=750).contains(&(n / b)))
        .map(|(n, b)| n / b)
        .collect();
    let pitch = pitches[pick(2, pitches.len())];
    let cards = Cards {
        w: 400 + 100 * pick(3, 10) as i32,
        h: (400 + 50 * pick(4, 12) as i32).max(2 * step + 200),
        pitch,
        card: [256, 240, 236, 225, 215][pick(5, 5)],
        margin: [240, 228, 225, 215, 200][pick(6, 5)],
        flat: pick(7, 2) == 0,
        differ: true,
        digits: 1 + pick(8, 4) as i32,
        header: [0, 0, 0, 40, 54, 70][pick(9, 6)],
        titled: pick(10, 2) == 0,
        scale: 1 + pick(11, 3) as i32,
    };
    (cards, step, (2 * pitch / step + 3).min(17))
}

// The views that joined at a place where the page was not.
fn wrong_places(seed: u32, direction: Option<Direction>) -> Vec<(i32, State, i32)> {
    let (cards, step, count) = random_cards(seed);
    let mut s = Stitcher::with_dpi(&cards.view(0), 120).unwrap();
    (1..count)
        .filter_map(|n| {
            let state = s.push_directed(&cards.view(n * step), None, direction);
            (state == State::Good && s.position() != n * step)
                .then(|| (n * step, state, s.position()))
        })
        .collect()
}

// An opaque page with a pale chart that fades in, a second pale chart that
// loads late, and a pale highlight that stays at one row of the screen.
fn pale_page(scroll: i32, highlight: Option<i32>, fade: i32, loaded: bool) -> Bgra8Image {
    paint(800, 600, |x, y| {
        let doc = y + scroll;
        let bars = |from: i32| {
            (x - 100).rem_euclid(80) < 50
                && (100..700).contains(&x)
                && doc >= from + (mix(7, x as u32 / 80) % 90) as i32
        };
        let lit = highlight.is_some_and(|p| (y - p).abs() < 20) && (20..780).contains(&x);
        if (300..450).contains(&doc) {
            if bars(300) {
                [255 - 4 * fade, 255 - 6 * fade, 255 - 8 * fade]
            } else {
                WHITE
            }
        } else if (1520..1750).contains(&doc) {
            if loaded && bars(1520) {
                [245, 238, 232]
            } else {
                WHITE
            }
        } else if (20..760).contains(&x) && marks(x, doc, 5) {
            INK
        } else if lit {
            [228, 236, 250]
        } else {
            WHITE
        }
    })
}

// Cards that are equal but for their numbers, on a fixed picture. The steps
// add up to a multiple of the pitch while the views overlap: a view then
// shows other cards at the places of the first ones.
#[test]
fn numbered_cards_never_join_at_the_place_of_another_card() {
    // A header hides the number of the first card in the view.
    let page = |card: i32, flat: bool, digits: i32| Cards {
        w: 1200,
        h: 780,
        pitch: 600,
        card,
        margin: 215,
        flat,
        digits,
        header: 54,
        ..NUMBERED_CARDS
    };
    for cards in [page(225, false, 2), page(225, false, 4), page(256, true, 2)] {
        let mut s = Stitcher::with_dpi(&cards.view(0), 120).unwrap();
        for to in (1..15).map(|n| n * 100) {
            let state = s.push(&cards.view(to));
            assert!(
                state != State::Good || s.position() == to,
                "card {} digits {} to {to}: at {}",
                cards.card,
                cards.digits,
                s.position()
            );
        }
    }
    // Pages of other sizes, also with a number in a line of text and with
    // the direction of the wheel.
    for (seed, direction) in [
        (4, Some(Direction::Down)),
        (33, None),
        (39, None),
        (57, None),
        (99, None),
        (125, None),
        // The view is shorter than a card, and views between two cards were
        // refused: the next card looks like the first one.
        (386, None),
        (612, Some(Direction::Down)),
        (706, None),
        (813, Some(Direction::Down)),
    ] {
        assert_eq!(wrong_places(seed, direction), [], "page {seed}");
    }
}

// Many pages of such cards. It takes minutes.
#[test]
#[ignore]
fn pages_of_numbered_cards_never_join_at_a_wrong_place() {
    for seed in 0..900 {
        for direction in [None, Some(Direction::Down)] {
            assert_eq!(wrong_places(seed, direction), [], "page {seed}");
        }
    }
}

// A highlight that stays at the pointer, and a chart that fades in, change
// pale pixels of an opaque page. They are no backdrop: a second pale chart
// that loads late is complete in the picture, or its view is refused.
#[test]
fn a_pale_change_on_an_opaque_page_is_no_backdrop() {
    let scrolls: Vec<i32> = (0..=9).map(|n| n * 100).chain([985, 1045]).collect();
    let last = scrolls.len() - 1;
    for (pointer, lit, fade) in [
        (None, false, false),
        (Some(200), true, false),
        (None, true, false),
        (None, false, true),
        (Some(200), true, true),
    ] {
        let views: Vec<_> = (0..=last)
            .map(|n| {
                let fade = if fade { (n as i32).min(3) } else { 0 };
                pale_page(scrolls[n], lit.then_some(200), fade, n == last)
            })
            .collect();
        let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
        let states: Vec<_> = views[1..].iter().map(|v| s.push_at(v, pointer)).collect();
        if states[last - 1] != State::Good {
            continue;
        }
        assert_eq!(s.position(), scrolls[last], "{pointer:?} {lit} {fade}");
        let image = s.finish();
        for y in 1500..image.height() {
            assert!(
                image.row(y) == views[last].row(y - scrolls[last] as u32),
                "{pointer:?} {lit} {fade} row {y}"
            );
        }
    }
}

#[test]
fn undo_forgets_the_backdrop_that_the_removed_view_proved() {
    let views = [
        pale(Pale::Panel, true, 0, 1),
        pale(Pale::Panel, true, 50, 1),
    ];
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    let state = s.push_timed(&views[1], None, None, Duration::from_secs(1));
    assert_eq!(state, State::Good);
    assert!(s.veiled);
    assert!(s.undo());
    assert!(!s.veiled);
}

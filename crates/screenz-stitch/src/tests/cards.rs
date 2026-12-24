//! Cards that are equal but for a number, a date or some lines of text:
//! translucent boxes with antialiased text on a fixed picture. Each pixel of
//! the document has its own alpha.
use super::*;

type Tone = [u8; 3];
const WHITE: Tone = [255; 3];
const INK: Tone = [36, 33, 32];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn range(&mut self, from: i32, to: i32) -> i32 {
        from + (self.next() % (to - from) as u64) as i32
    }
    fn chance(&mut self, percent: i32) -> bool {
        self.range(0, 100) < percent
    }
    fn of<T: Copy>(&mut self, values: &[T]) -> T {
        values[(self.next() % values.len() as u64) as usize]
    }
}

fn hash(a: u64) -> u64 {
    Rng(a).next()
}

const SEGMENTS: [u8; 10] = [
    0b111_0111, 0b010_0100, 0b101_1101, 0b110_1101, 0b010_1110, 0b110_1011, 0b111_1011, 0b010_0101,
    0b111_1111, 0b110_1111,
];

// One cell of a glyph, 5 wide and 9 high. A digit has seven segments, and a
// letter has strokes from a hash.
fn cell(ch: u32, x: i32, y: i32) -> bool {
    if !(0..5).contains(&x) || !(0..9).contains(&y) || ch == 32 {
        return false;
    }
    if (48..58).contains(&ch) {
        let on = |bit: u32| SEGMENTS[(ch - 48) as usize] >> bit & 1 == 1;
        return (y == 0 && on(0))
            || (x == 0 && y <= 4 && on(1))
            || (x == 4 && y <= 4 && on(2))
            || (y == 4 && on(3))
            || (x == 0 && y >= 4 && on(4))
            || (x == 4 && y >= 4 && on(5))
            || (y == 8 && on(6));
    }
    let g = hash(u64::from(ch) * 7919 + 13);
    let (stem, bar, other) = (
        (g % 5) as i32,
        2 + (g >> 8) as i32 % 6,
        (g >> 16) as i32 % 5,
    );
    let top = if g >> 24 & 3 == 0 { 0 } else { 2 };
    y >= top
        && (x == stem
            || (y == bar && x >= stem.min(other) && x <= stem.max(other))
            || (x == other && y > bar)
            || (y == 8 && g >> 30 & 1 == 1)
            || (y == top && g >> 31 & 1 == 1))
}

#[derive(Clone)]
struct Layer {
    w: i32,
    h: i32,
    // Blue, green, red and alpha: 255 hides the picture.
    px: Vec<[u8; 4]>,
}

impl Layer {
    fn new(w: i32, h: i32, c: Tone, alpha: u8) -> Self {
        Layer {
            w,
            h,
            px: vec![[c[0], c[1], c[2], alpha]; (w * h) as usize],
        }
    }
    fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Tone, alpha: Option<u8>) {
        for yy in y.max(0)..(y + h).min(self.h) {
            for xx in x.max(0)..(x + w).min(self.w) {
                let p = &mut self.px[(yy * self.w + xx) as usize];
                p[..3].copy_from_slice(&c);
                p[3] = alpha.unwrap_or(p[3]);
            }
        }
    }
    fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, c: Tone) {
        self.rect(x, y, w, 1, c, None);
        self.rect(x, y + h - 1, w, 1, c, None);
        self.rect(x, y, 1, h, c, None);
        self.rect(x + w - 1, y, 1, h, c, None);
    }
    // Antialiased text of a size in pixels, up to a right limit. The result
    // is the end of the text.
    fn text(&mut self, x: i32, y: i32, size: i32, text: &str, c: Tone, right: i32) -> i32 {
        let advance = 6 * size / 10 + 1;
        let mut at = x;
        for ch in text.chars() {
            if at + advance > right {
                break;
            }
            for py in 0..9 * size / 10 + 1 {
                for px in 0..advance {
                    let covered = (0..9)
                        .filter(|k| {
                            let (sx, sy) = (k % 3, k / 3);
                            cell(
                                ch as u32,
                                (px * 30 + sx * 10 + 5) / (size * 3),
                                (py * 30 + sy * 10 + 5) / (size * 3),
                            )
                        })
                        .count() as i32;
                    if covered > 0 && (0..self.h).contains(&(y + py)) && at + px < self.w {
                        let p = &mut self.px[((y + py) * self.w + at + px) as usize];
                        for k in 0..3 {
                            p[k] = ((i32::from(p[k]) * (9 - covered) + i32::from(c[k]) * covered)
                                / 9) as u8;
                        }
                    }
                }
            }
            at += advance;
        }
        at
    }
}

fn words(seed: u64, count: i32) -> String {
    let mut r = Rng(seed);
    let mut text = String::new();
    for i in 0..count {
        if i > 0 {
            text.push(' ');
        }
        for _ in 0..r.range(2, 10) {
            text.push(char::from(97 + r.range(0, 26) as u8));
        }
    }
    text
}

fn over(c: u8, alpha: u8, below: u8) -> u8 {
    let alpha = if alpha == 255 { 256 } else { i32::from(alpha) };
    ((alpha * i32::from(c) + (256 - alpha) * i32::from(below) + 128) >> 8) as u8
}

// The fixed picture: a slope, flat tones with round shapes, or both.
fn picture(kind: i32, w: i32, h: i32, r: &mut Rng) -> Vec<Tone> {
    let shapes: Vec<(i32, i32, i32, Tone)> = (0..7)
        .map(|_| {
            let at = (r.range(0, w), r.range(0, h), r.range(40, 220));
            let c = [0; 3].map(|_| r.range(150, 250) as u8);
            (at.0, at.1, at.2, c)
        })
        .collect();
    let k = [r.range(80, 160), r.range(100, 180), r.range(120, 200)];
    let mut tones = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            let mut c = [
                k[0] + x * 60 / w + y * 40 / h,
                k[1] + x * 30 / w + y * 40 / h,
                k[2] + 50 - x * 30 / w - y * 40 / h,
            ]
            .map(|v| v.clamp(0, 255) as u8);
            if kind == 1 {
                c = [220, 222, 190];
            }
            if kind != 0 {
                for shape in &shapes {
                    if (x - shape.0).pow(2) + (y - shape.1).pow(2) < shape.2 * shape.2 {
                        c = shape.3;
                    }
                }
            }
            tones.push(c);
        }
    }
    tones
}

struct Scene {
    w: i32,
    h: i32,
    doc: Layer,
    below: Vec<Tone>,
    head: Option<Layer>,
}

impl Scene {
    fn end(&self) -> i32 {
        self.doc.h - self.h
    }
    fn view(&self, scroll: i32) -> Bgra8Image {
        let (w, h) = (self.w, self.h);
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let (layer, row) = match &self.head {
                Some(head) if y < head.h => (head, y),
                _ => (&self.doc, y + scroll),
            };
            let row = &layer.px[(row * w) as usize..((row + 1) * w) as usize];
            let below = &self.below[(y * w) as usize..((y + 1) * w) as usize];
            for (p, b) in row.iter().zip(below) {
                out.extend([0, 1, 2].map(|k| over(p[k], p[3], b[k])));
                out.push(255);
            }
        }
        Bgra8Image::from_vec(w as u32, h as u32, w as u32 * 4, out).unwrap()
    }
    fn views(&self, scrolls: &[i32]) -> Vec<Bgra8Image> {
        scrolls.iter().map(|&s| self.view(s)).collect()
    }
}

#[derive(Clone, Copy)]
struct Cards {
    w: i32,
    h: i32,
    pitch: i32,
    gap: i32,
    card: u8,
    margin: u8,
    picture: i32,
    // The digits of the number of a card, their size and the first number.
    digits: i32,
    size: i32,
    first: i32,
    // The number is after a title, at the right or in the middle of the card.
    place: i32,
    titled: bool,
    // The lines of text that each card has for itself.
    own: i32,
    date: bool,
    header: i32,
    count: i32,
    side: i32,
}

impl Cards {
    fn scene(&self, seed: u64) -> Scene {
        let c = self;
        let mut r = Rng(seed);
        let below = picture(c.picture, c.w, c.h, &mut r);
        let lead = c.header + 6;
        let mut doc = Layer::new(c.w, lead + c.count * c.pitch + 40, WHITE, c.margin);
        for n in 0..c.count {
            let y = lead + n * c.pitch;
            let (x, width, height) = (c.side, c.w - 2 * c.side, c.pitch - c.gap);
            doc.rect(x, y, width, height, WHITE, Some(c.card));
            doc.frame(x, y, width, height, [188, 182, 170]);
            let right = x + width - 10;
            let mut after = x + 14;
            if c.titled {
                after = doc.text(after, y + 10, 16, &words(seed ^ 77, 2), INK, right) + 10;
            }
            let number = format!("{:0digits$}", c.first + n, digits = c.digits as usize);
            let number = &number[number.len() - c.digits as usize..];
            let at = match c.place {
                0 => (after, y + 10),
                1 => (right - 80, y + 10),
                _ => (x + 14, y + height / 2),
            };
            doc.text(at.0, at.1, c.size, number, INK, right);
            if c.date {
                let date = format!("{:02} {:02} 2026", 1 + (n * 7 + 3) % 28, 1 + (n / 4) % 12);
                doc.text(right - 160, y + height - 20, 13, &date, [90; 3], right);
            }
            let (mut line_y, mut line) = (y + 34, 0);
            while line_y + 16 < y + height - 22 {
                if !(c.place == 2 && (line_y - at.1).abs() < 24) {
                    let own = line > 0 && line <= c.own;
                    let salt = if own {
                        n as u64 * 1000 + line as u64
                    } else {
                        900_000 + line as u64
                    };
                    let text = hash(seed ^ salt);
                    let right = right - (text % 5) as i32 * width / 10;
                    doc.text(x + 14, line_y, 14, &words(text, 14), INK, right);
                }
                line_y += 22;
                line += 1;
            }
        }
        let head = (c.header > 0).then(|| {
            let mut band = Layer::new(c.w, c.header, [244, 246, 250], 255);
            let text = words(seed ^ 5, 5);
            band.text(20, c.header / 2 - 6, 15, &text, [60, 40, 20], c.w - 20);
            band.rect(0, c.header - 1, c.w, 1, [200, 200, 205], None);
            band
        });
        Scene {
            w: c.w,
            h: c.h,
            doc,
            below,
            head,
        }
    }
}

// A page of cards of random sizes. No two cards have the same number.
fn random_cards(r: &mut Rng) -> Cards {
    let h = r.of(&[400, 500, 640, 700]);
    let pitch = if r.chance(50) {
        r.of(&[
            100, 125, 150, 200, 225, 250, 300, 375, 400, 500, 600, 700, 750,
        ])
    } else {
        r.range(90, 1000)
    };
    let alpha = r.range(200, 250) as u8;
    let mut cards = Cards {
        w: r.of(&[400, 640, 800]),
        h,
        pitch,
        gap: r.of(&[8, 16, 24]),
        card: if r.chance(25) { 255 } else { alpha },
        margin: if r.chance(50) {
            alpha
        } else {
            r.range(170, 240) as u8
        },
        picture: r.range(0, 3),
        digits: r.range(1, 5),
        size: r.of(&[11, 14, 18, 24]),
        first: r.of(&[1, 1, 7, 88, 100, 1231]),
        titled: r.chance(50),
        own: if r.chance(80) { 0 } else { r.range(1, 4) },
        header: if r.chance(35) { r.range(30, 90) } else { 0 },
        count: (2400 / pitch).clamp(4, 20),
        side: r.of(&[20, 40]),
        date: r.chance(15),
        place: r.range(0, 3),
    };
    let numbers = 10i32.pow(cards.digits as u32);
    if cards.first + cards.count > numbers {
        cards.first = 1;
        cards.count = cards.count.min(numbers - 1);
    }
    cards
}

// The scroll positions of a capture: even or mixed steps, a turn, a start
// in the middle, a jump past the view with a return, or a jump of some
// cards.
fn route(r: &mut Rng, end: i32, h: i32, pitch: i32) -> Vec<i32> {
    let kind = r.range(0, 7);
    let step = if r.chance(25) && pitch <= 375 {
        pitch
    } else if r.chance(20) && pitch % 2 == 0 && pitch / 2 >= 25 {
        (pitch / 2).min(375)
    } else {
        r.of(&[25, 50, 75, 100, 125, 150, 200, 250, 300, 375])
    };
    let mut v = vec![0];
    let n = if step <= 50 { 16 } else { 11 };
    let go = |v: &mut Vec<i32>, by: i32| {
        let to = (v[v.len() - 1] + by).clamp(0, end);
        if to != v[v.len() - 1] {
            v.push(to);
        }
    };
    match kind {
        0 | 1 => (0..n).for_each(|_| go(&mut v, step)),
        2 => {
            for _ in 0..n {
                let by = r.of(&[25, 50, 75, 100, 125, 200, 250, 375]);
                go(&mut v, by);
            }
        }
        3 => {
            (0..n / 2).for_each(|_| go(&mut v, step));
            (0..n / 3).for_each(|_| go(&mut v, -step));
            (0..n / 2).for_each(|_| go(&mut v, step));
        }
        4 => {
            v[0] = end / 2;
            (0..n / 2).for_each(|_| go(&mut v, -step));
            (0..n).for_each(|_| go(&mut v, step));
        }
        5 => {
            (0..n / 3).for_each(|_| go(&mut v, step));
            let here = v[v.len() - 1];
            let jump = h + r.range(10, 300);
            go(&mut v, jump);
            (0..2).for_each(|_| go(&mut v, step));
            v.push((here + r.of(&[0, 0, 25, 50, step])).min(end));
            (0..n / 3).for_each(|_| go(&mut v, step));
        }
        _ => {
            (0..n / 3).for_each(|_| go(&mut v, step));
            let cards = r.range(1, 4);
            go(&mut v, cards * pitch);
            (0..n / 2).for_each(|_| go(&mut v, step));
            for _ in 0..n / 3 {
                let by = r.of(&[-step, step, 25]);
                go(&mut v, by);
            }
        }
    }
    v
}

// Cards of 609 rows at a pitch of 625 in a view of 500 rows. Each card has
// one digit at its top right, and all other text is equal.
const ONE_DIGIT: Cards = Cards {
    w: 800,
    h: 500,
    pitch: 625,
    gap: 16,
    card: 232,
    margin: 215,
    picture: 0,
    digits: 1,
    size: 14,
    first: 1,
    place: 1,
    titled: false,
    own: 0,
    date: false,
    header: 0,
    count: 6,
    side: 20,
};

// The views that joined at a place where the page was not.
fn wrong_places(scene: &Scene, scrolls: &[i32]) -> Vec<(i32, i32)> {
    let views = scene.views(scrolls);
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    (1..views.len())
        .filter_map(|n| {
            let state = s.push(&views[n]);
            let at = s.position() + scrolls[0];
            (state == State::Good && at != scrolls[n]).then_some((scrolls[n], at))
        })
        .collect()
}

// No step is larger than the view. Views between two cards are refused, and
// the next card then looks like the first one.
#[test]
fn a_card_after_refused_views_never_joins_at_the_place_of_the_first_card() {
    let scene = ONE_DIGIT.scene(28);
    for scrolls in [
        &[0, 150, 300, 450, 600, 750][..],
        &[0, 150, 300, 750],
        &[0, 150, 450, 750],
        &[0, 150, 600, 750],
    ] {
        assert_eq!(wrong_places(&scene, scrolls), [], "{scrolls:?}");
    }
    // Other text and other pictures, also with a header, a title and a
    // number of three digits in the middle of a taller card.
    let titled = Cards {
        pitch: 800,
        digits: 3,
        titled: true,
        header: 60,
        count: 5,
        place: 2,
        ..ONE_DIGIT
    };
    for seed in 100..104 {
        let scrolls: Vec<i32> = (0..11).collect();
        let steps = |step: i32| scrolls.iter().map(|n| n * step).collect::<Vec<_>>();
        assert_eq!(
            wrong_places(&ONE_DIGIT.scene(seed), &steps(150)),
            [],
            "page {seed}"
        );
        assert_eq!(
            wrong_places(&titled.scene(seed), &steps(125)),
            [],
            "page {seed}"
        );
    }
}

// A view that fits two places shows that the form of the page repeats. From
// then on only the exact join places a view, and it places none below a
// backdrop. Undo goes back to the state before.
#[test]
fn a_view_that_fits_two_places_ends_the_join_without_the_backdrop() {
    let scene = ONE_DIGIT.scene(28);
    let views = scene.views(&[0, 150, 300, 450, 175]);
    let mut s = Stitcher::with_dpi(&views[0], 120).unwrap();
    assert_eq!(
        s.push_timed(&views[1], None, None, Duration::from_secs(1)),
        State::Good
    );
    assert!(!s.plain);
    for view in &views[2..] {
        assert_eq!(s.push(view), State::Lost);
        assert!(s.plain);
        assert_eq!(s.position(), 150);
    }
    assert!(s.undo());
    assert!(!s.plain);
    assert_eq!(s.position(), 0);
}

// When the join without the backdrop is off, or after a loss, the result of
// each later view is as in a session that has only the exact join. A
// session with rows from the join without the backdrop places no view then.
#[test]
fn a_session_after_a_loss_is_as_a_session_with_the_exact_join_only() {
    for seed in 0..40 {
        let mut r = Rng(hash(seed));
        let cards = random_cards(&mut r);
        let scene = cards.scene(seed);
        if scene.end() < 50 {
            continue;
        }
        let scrolls = route(&mut r, scene.end(), cards.h, cards.pitch);
        let wheel = r.chance(50);
        let views = scene.views(&scrolls);
        let mut session = Stitcher::with_dpi(&views[0], 120).unwrap();
        let mut exact = Stitcher::with_dpi(&views[0], 120).unwrap();
        exact.plain = true;
        // Both sessions have the same stored rows.
        let mut same = true;
        for n in 1..views.len() {
            let off = session.plain || session.astray;
            let own = session.veiled || !session.renewed.is_empty();
            let direction = match scrolls[n] - scrolls[n - 1] {
                step if wheel && step > 0 => Some(Direction::Down),
                step if wheel && step < 0 => Some(Direction::Up),
                _ => None,
            };
            let [a, b] = [&mut session, &mut exact].map(|s| {
                let state = s.push_directed(&views[n], None, direction);
                (state, s.position())
            });
            if off && own {
                assert!(
                    !matches!(a.0, State::Good | State::Blank(_)),
                    "page {seed} view {n}"
                );
            }
            if session.plain && same {
                assert_eq!(a, b, "page {seed} view {n}");
            }
            same &= a == b;
        }
        if same {
            assert!(
                session.finish().pixels() == exact.finish().pixels(),
                "page {seed}"
            );
        }
    }
}

// Undo takes rows away, and the screen stays where it was. The view there
// looks like the card at the restored place, and it is one card further.
#[test]
fn a_view_after_undo_never_joins_at_the_place_of_another_card() {
    let cards = Cards {
        h: 800,
        pitch: 1376,
        gap: 12,
        card: 242,
        margin: 204,
        digits: 3,
        size: 18,
        titled: true,
        count: 5,
        ..ONE_DIGIT
    };
    let ms = Duration::from_millis;
    for seed in [5000, 5002, 5003, 5005] {
        let cards = Cards {
            picture: (seed % 3) as i32,
            ..cards
        };
        let scene = cards.scene(seed);
        let mut s = Stitcher::with_dpi(&scene.view(0), 120).unwrap();
        // Two views, a pause, then one movement to the next card.
        let mut now = 1000;
        for step in 1..=13 {
            now += if step == 3 { 1000 } else { 100 };
            s.push_timed(&scene.view(step * 125), None, None, ms(now));
        }
        assert!(s.undo(), "page {seed}");
        assert_eq!(s.position(), 250, "page {seed}");
        let state = s.push_timed(&scene.view(1625), None, None, ms(now + 1000));
        assert_ne!(state, State::Good, "page {seed} at {}", s.position());
    }
}

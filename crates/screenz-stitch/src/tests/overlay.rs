use super::*;

const WIDTH: usize = 800;
const VIEW: usize = 480;
const PILL: (Range<usize>, Range<usize>) = (410..446, 320..480);

// Dark marks on white. Each text row is different.
fn page(x: usize, y: usize) -> u8 {
    if y % 24 >= 14 || !(40..720).contains(&x) {
        return 255;
    }
    let cell = (x as u32 / 3).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca6b);
    let cell = (cell ^ (cell >> 15)).wrapping_mul(0x2c1b_3c6d);
    if (cell >> 13).is_multiple_of(3) {
        30
    } else {
        255
    }
}

fn view(top: usize, pill: bool) -> Bgra8Image {
    let mut image = Bgra8Image::new_zeroed(WIDTH as u32, VIEW as u32).unwrap();
    let pixels = image.pixels_mut().as_chunks_mut::<4>().0;
    for (i, p) in pixels.iter_mut().enumerate() {
        let (x, y) = (i % WIDTH, i / WIDTH);
        let mut value = u32::from(page(x, top + y));
        if pill && PILL.0.contains(&y) && PILL.1.contains(&x) {
            let border = y == PILL.0.start || y + 1 == PILL.0.end;
            let label = (422..434).contains(&y) && (350..450).contains(&x) && x / 4 % 2 == 0;
            let paint = if border || label { 40 } else { 235 };
            value = (value * 30 + paint * 70) / 100;
        }
        let value = value as u8;
        p.copy_from_slice(&[value, value, value, 255]);
    }
    image
}

fn assert_page(s: &Stitcher, first: usize, hidden: Range<usize>) {
    let top = (first as i32 + s.first_row()) as usize;
    for y in (0..s.height()).filter(|y| !hidden.contains(&(top + y))) {
        let row = s.assembled().row(y as u32).as_chunks::<4>().0;
        let wrong = row
            .iter()
            .enumerate()
            .find(|(x, p)| p[0] != page(*x, top + y));
        assert!(wrong.is_none(), "row {y}: {wrong:?}");
    }
}

#[test]
fn translucent_pill_costs_one_view_and_leaves_no_pixels() {
    for up in [false, true] {
        let at = |i: usize| if up { 1400 - i * 90 } else { 200 + i * 90 };
        let mut s = Stitcher::new(&view(at(0), true)).unwrap();
        let mut amber = 0;
        for i in 1..12 {
            match s.push(&view(at(i), true)) {
                State::Good => assert_eq!(s.position(), at(i) as i32 - at(0) as i32),
                _ => amber += 1,
            }
        }
        assert!(amber <= 1, "up {up}: {amber} refused views");
        assert_eq!(s.push(&view(at(12), false)), State::Good);
        assert_eq!(s.height(), VIEW + 12 * 90);
        // Upwards, only the first view shows the rows below its pill.
        let hidden = if up {
            at(0) + PILL.0.start..at(0) + PILL.0.end
        } else {
            0..0
        };
        assert_page(&s, at(0), hidden);
    }
}

#[test]
fn a_pill_that_appears_later_is_not_stored() {
    let mut s = Stitcher::new(&view(200, false)).unwrap();
    for i in 1..12 {
        s.push(&view(200 + i * 70, (3..9).contains(&i)));
    }
    assert_eq!(s.position(), 11 * 70);
    assert_page(&s, 200, 0..0);
}

#[test]
fn moving_text_is_not_an_overlay() {
    let mut s = Stitcher::new(&view(200, false)).unwrap();
    // One text line is 24 rows high, so every line takes the place of another line.
    for i in 1..20 {
        assert_eq!(s.push(&view(200 + i * 24, false)), State::Good);
        s.reveal(&view(200 + i * 24 + 48, false));
        assert!(!s.overlays.any());
    }
}

#[test]
fn undo_keeps_covered_rows_open_for_repair() {
    let mut s = Stitcher::new(&view(200, true)).unwrap();
    for i in 1..6 {
        s.push(&view(200 + i * 90, true));
    }
    assert_eq!(s.position(), 450);
    assert!(s.undo());
    let back = s.position() as usize;
    assert!(back < 450);
    for top in (200 + back..1000).step_by(60) {
        s.push(&view(top, true));
    }
    assert_eq!(s.push(&view(1000, false)), State::Good);
    assert_page(&s, 200, 0..0);
}

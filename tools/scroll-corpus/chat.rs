//! Synthetic chat layers for the CPU and desktop duplication tests.
use screenz_core::{Bgra8Image, Rect};
pub const PATH: [u32; 10] = [0, 10, 70, 190, 490, 600, 490, 190, 70, 0];
#[derive(Debug, Clone, Copy)]
pub struct Chat {
    pub h: u32,
    pub narrow: bool,
    pub dark: bool,
    pub side: bool,
    pub glass: bool,
}
pub fn layouts() -> impl Iterator<Item = Chat> {
    (0..48).map(|i| Chat {
        h: [600, 900, 1300][i / 16],
        narrow: i & 1 != 0,
        dark: i & 2 != 0,
        side: i & 4 != 0,
        glass: i & 8 != 0,
    })
}
impl Chat {
    pub fn frame(self, source: &Bgra8Image, pos: u32, i: usize) -> Bgra8Image {
        self.layers(source, pos, i, 42, if i < 4 { 110 } else { 144 }, 0)
    }
    pub fn layers(
        self,
        source: &Bgra8Image,
        pos: u32,
        i: usize,
        head: usize,
        foot: usize,
        overlay: u8,
    ) -> Bgra8Image {
        let w = source.width() as usize;
        let side = if self.side { 250 } else { 0 };
        let inset = if self.narrow {
            (w - side) * 15 / 100
        } else {
            0
        };
        let mut f = source
            .crop(Rect::new(0, pos as i32, w as u32, self.h))
            .unwrap();
        let depth = foot - 24;
        for (y, row) in f.pixels_mut().chunks_exact_mut(w * 4).enumerate() {
            let d = self.h as usize - y;
            let original = source.row(y as u32);
            row[..side * 4].copy_from_slice(&original[..side * 4]);
            if y < head {
                row.copy_from_slice(original);
            }
            if overlay == 1 && (430..470).contains(&y) {
                row[430 * 4..470 * 4].fill(76);
            }
            if overlay == 2 && (440..490).contains(&y) {
                for x in 210..690 {
                    if (x + y * 13) % 17 < 8 {
                        row[x * 4..x * 4 + 3].fill(91);
                    }
                }
            }
            if d > depth + 24 {
                continue;
            }
            let round = 12usize.saturating_sub(d.min(depth.saturating_sub(d)));
            let cut = if self.narrow {
                12 - ((144 - round * round) as f64).sqrt() as usize
            } else {
                0
            };
            for x in side + inset + cut..w - inset - cut {
                let inside = d <= depth;
                let ink = (d == depth
                    || d == 1
                    || (x == side + inset + cut)
                    || (x + 1 == w - inset - cut)
                    || (d > 25 && d < 49 && x == side + inset + 35 && i.is_multiple_of(2))
                    || (d > 20 && d < 51 && x > w - inset - 55 && x < w - inset - 25))
                    && inside;
                let opacity = if ink {
                    255
                } else if !inside {
                    (depth + 25 - d) * 6
                } else if self.glass {
                    185
                } else {
                    255
                };
                let color = if ink {
                    81
                } else if self.dark {
                    42
                } else {
                    218
                };
                for c in &mut row[x * 4..x * 4 + 3] {
                    *c = ((color * opacity + *c as usize * (255 - opacity)) / 255) as u8;
                }
            }
        }
        f
    }
}

// Each path starts at one document edge. The last clean view exposes all
// controls that could have entered the image during downward movement.
pub const CASES: [&str; 8] = [
    "plain-up",
    "plain-down",
    "always-up",
    "always-down",
    "toggle-up",
    "toggle-down",
    "grow-up",
    "mixed-up",
];
pub const STEPS: usize = 40;
pub fn positions(case: usize, seed: usize) -> [u32; STEPS + 1] {
    let mut ys = [0; STEPS + 1];
    let mut rng = seed as u32 + 1;
    for i in 1..=STEPS {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let d = match seed % 3 {
            0 => 10 + (rng >> 18) % 51,
            1 => 80 + (rng >> 18) % 61,
            _ => 30 + (rng >> 18) % 146,
        };
        ys[i] = ys[i - 1] + d;
    }
    if CASES[case].ends_with("-up") {
        let end = ys[STEPS];
        for y in &mut ys {
            *y = end - *y;
        }
    }
    ys
}
pub fn controls(case: usize, i: usize) -> (usize, bool, bool) {
    let foot = if case >= 6 && i >= 9 { 144 } else { 110 };
    let button = matches!(case, 2 | 3) || matches!(case, 4 | 5 | 7) && (3..=9).contains(&(i % 14));
    let stream = case == 7 && matches!(i % 13, 4..=7);
    (foot, button, stream)
}
impl Chat {
    pub fn scene(self, source: &Bgra8Image, pos: u32, case: usize, i: usize) -> Bgra8Image {
        let (foot, button, stream) = controls(case, i);
        let mut f = self.layers(source, pos, i, 42, foot, 0);
        let bottom = self.h as usize - foot;
        if button {
            for y in bottom - 60..bottom - 20 {
                for x in 430..470 {
                    let dx = x as i32 - 450;
                    let dy = y as i32 - (bottom as i32 - 40);
                    if dx * dx + dy * dy >= 400 {
                        continue;
                    }
                    let white = dx.abs() <= 1 && dy.abs() < 10
                        || (dy + dx.abs() - 9).abs() <= 1 && dx.abs() <= 8;
                    let j = 4 * (y * 900 + x);
                    f.pixels_mut()[j..j + 4].copy_from_slice(if white {
                        &[255; 4]
                    } else {
                        &[228, 111, 47, 255]
                    });
                }
            }
        }
        if stream {
            for y in bottom - 48..bottom {
                for x in 266..(520 + i % 4 * 100) {
                    if (x + y * 17) % 19 < 6 && y % 18 < 13 {
                        let j = 4 * (y * 900 + x);
                        f.pixels_mut()[j..j + 3].fill(96);
                    }
                }
            }
        }
        f
    }
}

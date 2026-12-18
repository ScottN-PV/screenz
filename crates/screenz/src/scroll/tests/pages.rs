//! Independent viewport and document oracle. All positions come from the input path.
use crate::{
    Result,
    library::{layout::Area, paint::Surface},
};
use screenz_core::{Bgra8Image, Rect};
use windows::{Win32::Graphics::Gdi::*, core::w};

pub const GROUPS: [&str; 8] = [
    "border",
    "scrollbar",
    "chat",
    "zebra",
    "cards",
    "digits",
    "code",
    "blank",
];
pub struct Page {
    document: Bgra8Image,
    pub h: u32,
    pub positions: Vec<u32>,
    header: u32,
    late: bool,
    grow: bool,
    bar: usize,
}

fn random(seed: &mut u32, n: u32) -> u32 {
    *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    (*seed >> 8) % n
}

impl Page {
    pub fn make(group: &str, id: u32) -> Result<Self> {
        let mut seed = 0x4f3c917d ^ id.wrapping_mul(0x61c88647);
        let h = [300, 400, 800, 1300][id as usize % 4];
        let w = if group == "digits" { 900 } else { 352 };
        let pitch = if group == "digits" && id.is_multiple_of(2) {
            48
        } else {
            18 + random(&mut seed, 43)
        };
        let (min, range) = [(1, 6), (20, 41), (90, 41), (100, 301)][id as usize / 4 % 4];
        let mut positions = vec![0];
        let mut pos = 0;
        for _ in 0..10 {
            pos += min + random(&mut seed, range);
            positions.push(pos);
        }
        let reference = pos;
        pos += h * (80 + random(&mut seed, 21)) / 100;
        positions.push(pos);
        match (id / 16) % 3 {
            0 => pos = reference,
            1 => pos += min + random(&mut seed, range),
            _ => pos = random(&mut seed, reference + 2 * h),
        }
        positions.push(pos);
        for _ in 0..4 {
            pos += min + random(&mut seed, range);
            positions.push(pos);
        }
        let len = positions.iter().max().unwrap() + h;
        let dark = (id / 16) % 2 == 1;
        let (bg, ink, accent): (u32, u32, u32) = if dark {
            (0x18222c, 0xf1fbff, 0x354656)
        } else {
            (0xffffff, 0x101820, 0xddeef4)
        };
        let surface = Surface::new(w, len as i32)?;
        surface.fill(Area::new(0, 0, w, len as i32), bg, 0);
        let quality = if (id / 32).is_multiple_of(2) {
            ANTIALIASED_QUALITY
        } else {
            CLEARTYPE_QUALITY
        };
        unsafe {
            let font = CreateFontW(
                -15,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                quality,
                DEFAULT_PITCH.0 as u32,
                if group == "code" {
                    w!("Consolas")
                } else {
                    w!("Segoe UI")
                },
            );
            if font.is_invalid() {
                return Err("fixture font".into());
            }
            let old = SelectObject(surface.dc, font.into());
            SetTextColor(
                surface.dc,
                windows::Win32::Foundation::COLORREF(ink.swap_bytes() >> 8),
            );
            for (i, y) in (0..len).step_by(pitch as usize).enumerate() {
                if group == "blank" && ((h / 2..h / 2 + h / 5).contains(&y) || y + 100 >= len) {
                    continue;
                }
                let rect = |x, width| Area::new(x, y as i32 + 1, width, pitch as i32 - 2);
                let left = match group {
                    "chat" => {
                        let x = if i % 2 == 0 { 10 } else { 105 };
                        surface.fill(rect(x, 225), accent, 14);
                        x + 9
                    }
                    "cards" => {
                        surface.fill(rect(9, w - 20), accent, 8);
                        23
                    }
                    "zebra" if i % 2 == 0 => {
                        surface.fill(rect(0, w), accent, 0);
                        12
                    }
                    "digits" => 2,
                    _ => 12,
                };
                let line = match group {
                    "digits" => {
                        format!("{}      Pending     Account balance     128.75", 10000 + i)
                    }
                    "code" if i % 6 == 1 => "    if let Some(value) = state {".to_owned(),
                    "code" if i % 6 == 2 => "        return Ok(value);".to_owned(),
                    "code" if i % 6 == 3 => "    }".to_owned(),
                    "code" => format!("let item_{i} = values.get({i})?;"),
                    "chat" => format!("Room {i}   at {:02}:{:02}", i / 60, i % 60),
                    _ if i % 7 == 0 => "Monthly report".to_owned(),
                    _ => format!("Row {i:04}   Record {:05}", random(&mut seed, 99999)),
                };
                let _ = TextOutW(
                    surface.dc,
                    left,
                    y as i32 + (pitch as i32 - 17) / 2,
                    &line.encode_utf16().collect::<Vec<_>>(),
                );
            }
            SelectObject(surface.dc, old);
            let _ = DeleteObject(font.into());
        }
        if matches!(group, "border" | "code" | "cards") {
            for x in [0, w - 1] {
                surface.fill(Area::new(x, 0, 1, len as i32), ink, 0);
            }
        }
        let header = if id.is_multiple_of(5) { 14 } else { 0 };
        Ok(Self {
            document: surface.pixels(),
            h,
            positions,
            header,
            late: id % 7 == 2,
            grow: header > 0 && id.is_multiple_of(3),
            bar: if group == "scrollbar" { 8 } else { 0 },
        })
    }
    pub fn footer(&self, step: usize) -> u32 {
        if self.late && step >= 6 { 24 } else { 0 }
    }
    fn band(y: u32, top: bool) -> [u8; 4] {
        [if top { 45 } else { 149 }, (y * 7) as u8, 78, 255]
    }
    pub fn view(&self, step: usize) -> Bgra8Image {
        let pos = self.positions[step];
        let w = self.document.width();
        let mut f = self
            .document
            .crop(Rect::new(0, pos as i32, w, self.h))
            .unwrap();
        let head = self.header
            + if self.grow && (4..10).contains(&step) {
                11
            } else {
                0
            };
        let thumb = pos * (self.h - 55) / self.document.height();
        for (j, row) in f.pixels_mut().chunks_exact_mut(w as usize * 4).enumerate() {
            let y = j as u32;
            let pixels = row.as_chunks_mut::<4>().0;
            if y < head || y >= self.h - self.footer(step) {
                let band = Self::band(if y < head { y } else { self.h - y }, y < head);
                pixels.fill(band);
                pixels[8] = [11, 99, 143, 255];
            }
            if self.bar > 0 {
                pixels[w as usize - self.bar..].fill(if (thumb..thumb + 55).contains(&y) {
                    [122; 4]
                } else {
                    [211; 4]
                });
            }
        }
        f
    }
    pub fn valid(&self, y: u32, row: &[u8], len: u32, foot: u32) -> bool {
        if y >= self.document.height() {
            return false;
        }
        let width = row.len() - 4 * self.bar;
        if self.bar > 0
            && ![122, 211]
                .iter()
                .any(|b| row[width..].iter().all(|c| c == b))
        {
            return false;
        }
        if y < self.header || y >= len - foot {
            let band = Self::band(if y < self.header { y } else { len - y }, y < self.header);
            row[..width]
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .all(|(x, px)| *px == if x == 8 { [11, 99, 143, 255] } else { band })
        } else {
            row[..width] == self.document.row(y)[..width]
        }
    }
}

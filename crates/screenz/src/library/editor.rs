use super::{Area, Bgra8Image, Folder, Key, Result};
use std::sync::Arc;
pub mod bar;
pub mod commands;
mod overlay;
pub mod render;
pub use commands::{Editor, Map};
mod storage;
pub use storage::{
    cache_preview, decode_validated, load, save_returning_marks, with_edit_write_lock,
};
#[cfg(test)]
pub use storage::{encode_marks, save};
pub fn original(
    codec: &crate::history::codec::Codec,
    folder: &Folder,
    key: Key,
) -> Result<Bgra8Image> {
    let image = codec.decode(&folder.original_png(key)?, false)?;
    if (image.width(), image.height()) != (key.width, key.height) {
        return Err("inconsistent original size".into());
    }
    Ok(image)
}
pub type Point = (i32, i32);
pub const MAX_TEXT: usize = 4096;
fn text_fits(text: &str) -> bool {
    // The multiline Windows control counts UTF-16 units, including both parts of CRLF.
    text.encode_utf16().count() + text.bytes().filter(|&b| b == b'\n').count() <= MAX_TEXT
}
pub const COLORS: [u32; 5] = [0xff4d4f, 0xffbf57, 0x2f6fe4, 0x111827, 0xffffff];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Select,
    Crop,
    Arrow,
    Box,
    Text,
    Blur,
}
pub const TOOLS: [Tool; 6] = [
    Tool::Select,
    Tool::Crop,
    Tool::Arrow,
    Tool::Box,
    Tool::Text,
    Tool::Blur,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub color: u8,
    pub width: u8,
}
impl Style {
    pub fn default_for(key: Key) -> Self {
        let short = key.width.min(key.height);
        Self {
            color: 0,
            width: if short < 650 {
                0
            } else if short < 1500 {
                1
            } else {
                2
            },
        }
    }
    pub fn rgb(self) -> u32 {
        COLORS[self.color as usize]
    }
    pub fn stroke(self) -> i32 {
        [3, 5, 8][self.width as usize]
    }
    pub fn font(self) -> i32 {
        [16, 23, 34][self.width as usize]
    }
}
pub fn bounds(k: Key) -> Area {
    Area::new(0, 0, k.width as i32, k.height as i32)
}
pub fn intersect(a: Area, b: Area) -> Option<Area> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let w = a.right().min(b.right()) - x;
    let h = a.bottom().min(b.bottom()) - y;
    (w > 0 && h > 0).then_some(Area::new(x, y, w, h))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    pub tool: Tool,
    pub a: Point,
    pub b: Point,
    pub style: Style,
    pub text: Arc<str>,
}
impl Mark {
    pub fn new(tool: Tool, a: Point, b: Point, style: Style) -> Self {
        Self {
            tool,
            a,
            b,
            style,
            text: "".into(),
        }
    }
    pub fn rect(&self) -> Area {
        Area::new(
            self.a.0.min(self.b.0),
            self.a.1.min(self.b.1),
            (self.a.0 - self.b.0).abs() + 1,
            (self.a.1 - self.b.1).abs() + 1,
        )
    }
    pub fn set_rect(&mut self, r: Area) {
        self.a = (r.x, r.y);
        self.b = (r.right() - 1, r.bottom() - 1);
    }
}
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Doc(pub Vec<Mark>);
impl Doc {
    pub fn crop(&self) -> Option<usize> {
        self.0.iter().position(|m| m.tool == Tool::Crop)
    }
    pub fn region(&self, full: Area) -> Area {
        self.crop().map_or(full, |i| self.0[i].rect())
    }
    pub fn valid(&self, full: Area) -> bool {
        self.0.len() <= 256
            && self.0.iter().filter(|m| m.tool == Tool::Crop).count() <= 1
            && self.0.iter().map(|m| m.text.len()).sum::<usize>() <= 65536
            && self.0.iter().all(|m| {
                m.tool != Tool::Select
                    && full.contains(m.a)
                    && full.contains(m.b)
                    && (m.style.color as usize) < COLORS.len()
                    && m.style.width < 3
                    && text_fits(&m.text)
                    && !m.text.contains('\0')
                    && (m.tool == Tool::Text) == !m.text.is_empty()
            })
    }
}
#[derive(Default, Clone)]
pub struct Loaded {
    pub doc: Doc,
    pub damaged: bool,
    pub thumbnail: Option<u64>,
}
#[derive(Default)]
pub struct Changes {
    pub doc: Doc,
    pub undo: Vec<Doc>,
    pub redo: Vec<Doc>,
}
impl Changes {
    pub fn apply(&mut self, doc: Doc) {
        if doc == self.doc {
            return;
        }
        if self.undo.len() == 100 {
            self.undo.remove(0);
        }
        self.undo.push(std::mem::replace(&mut self.doc, doc));
        self.redo.clear();
    }
    pub fn step(&mut self, redo: bool) -> bool {
        let (src, dst) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        let Some(next) = src.pop() else { return false };
        dst.push(std::mem::replace(&mut self.doc, next));
        true
    }
}
#[test]
fn random_undo_redo_keeps_each_snapshot() {
    let mut edits = Changes::default();
    let mut seed = 15u32;
    let mut truth = vec![Doc::default()];
    let mut cursor = 0;
    for n in 0..2000 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        match seed % 3 {
            0 => {
                let d = Doc(vec![Mark::new(
                    Tool::Box,
                    (n, 2),
                    (4, 8),
                    Style { color: 1, width: 0 },
                )]);
                edits.apply(d.clone());
                truth.truncate(cursor + 1);
                truth.push(d);
                cursor += 1;
                if truth.len() > 101 {
                    truth.remove(0);
                    cursor -= 1;
                }
            }
            1 => {
                assert_eq!(edits.step(false), cursor > 0);
                cursor = cursor.saturating_sub(1);
            }
            _ => {
                let can = cursor + 1 < truth.len();
                assert_eq!(edits.step(true), can);
                cursor += usize::from(can);
            }
        }
        assert_eq!(edits.doc, truth[cursor]);
    }
}

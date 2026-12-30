use super::*;
use crate::library::{
    layout::Area,
    paint::{BG, BLUE, CARD, Surface},
};
use windows::Win32::Graphics::Gdi::*;
const WHITE: u32 = 0xf2f7ff;
const DIM: u32 = 0xa1b6cd;
pub(super) enum Style {
    Tab(bool),
    Toggle(bool),
    Chip(bool),
    Field,
    Dot([u8; 3]),
    Button,
}
pub struct Item {
    pub action: Action,
    pub name: String,
    pub area: Area,
    label: String,
    pub(super) style: Style,
    pub disabled: bool,
}
struct Row {
    top: i32,
    height: i32,
    x: i32,
    right: i32,
    title_right: i32,
    header_buttons: bool,
    title: String,
    detail: String,
}
pub struct Page {
    index: usize,
    pub items: Vec<Item>,
    rows: Vec<Row>,
    pub subtitle: &'static str,
    pub note: String,
    pub preview: Option<Area>,
    pub(super) y: i32,
}
impl Page {
    #[cfg(test)]
    pub(super) fn has_row(&self, title: &str, detail: &str) -> bool {
        self.rows
            .iter()
            .any(|r| r.title == title && r.detail == detail)
    }
    pub fn new(index: usize) -> Self {
        let mut p = Self {
            index,
            items: vec![],
            rows: vec![],
            subtitle: "",
            note: String::new(),
            preview: None,
            y: 84,
        };
        for (i, title) in PAGES.iter().enumerate() {
            p.add(
                Nav(i),
                title,
                Area::new(8, 12 + i as i32 * 40, 132, 36),
                Style::Tab(i == index),
            );
        }
        p
    }
    pub fn install(&mut self, label: &str) {
        self.add(Install, label, Area::new(555, 12, 209, 32), Style::Button)
    }
    fn add(&mut self, action: Action, label: &str, area: Area, style: Style) {
        let title = self.rows.last().map_or("", |r| r.title.as_str());
        let name = match style {
            Style::Toggle(b) => format!("{title} {}", if b { "on" } else { "off" }),
            Style::Chip(b) | Style::Tab(b) => {
                format!("{title} {label} {}", if b { "selected" } else { "" })
            }
            _ => format!("{title} {label}"),
        };
        self.items.push(Item {
            action,
            name,
            area,
            label: label.into(),
            style,
            disabled: false,
        })
    }
    pub fn lock_from(&mut self, start: usize) {
        for item in &mut self.items[start..] {
            item.disabled = true;
        }
    }
    pub fn row(&mut self, title: &str, detail: &str, h: i32, switch: Option<(Action, bool)>) {
        let y = self.y;
        self.rows.push(Row {
            top: y,
            height: h,
            x: if switch.is_some() { 214 } else { 168 },
            right: W - 20,
            title_right: W - 20,
            header_buttons: false,
            title: title.into(),
            detail: detail.into(),
        });
        if let Some((action, on)) = switch {
            self.add(
                action,
                "",
                Area::new(168, y + h / 2 - 10, 34, 20),
                Style::Toggle(on),
            )
        }
        self.y += h;
    }
    pub fn choices(&mut self, items: &[(Action, &str, i32, bool)]) {
        let total = items.iter().map(|a| a.2 + 6).sum::<i32>() - 6;
        let mut x = W - 20 - total;
        let row = self.rows.last_mut().unwrap();
        row.right = x - 10;
        row.title_right = row.right;
        let y = row.top + row.height / 2 - 14;
        for &(action, label, w, on) in items {
            self.add(action, label, Area::new(x, y, w, 28), Style::Chip(on));
            x += w + 6;
        }
    }
    pub fn header_buttons(&mut self, items: &[(Action, &str, i32)]) {
        let total = items.iter().map(|a| a.2 + 6).sum::<i32>() - 6;
        let mut x = W - 20 - total;
        let row = self.rows.last_mut().unwrap();
        row.title_right = x - 10;
        row.header_buttons = true;
        let y = row.top + 4;
        for &(action, label, w) in items {
            self.add(action, label, Area::new(x, y, w, 26), Style::Button);
            x += w + 6;
        }
    }
    pub fn field(&mut self, a: Action, s: &str, x: i32, off: i32, w: i32) {
        let row = self.rows.last_mut().unwrap();
        row.right = row.right.min(x - 10);
        row.title_right = row.right;
        let y = row.top + row.height / 2 - 14 + off;
        self.add(a, s, Area::new(x, y, w, 28), Style::Field)
    }
    pub fn button(&mut self, a: Action, s: &str, w: i32) {
        let row = self.rows.last_mut().unwrap();
        row.right = W - w - 30;
        row.title_right = row.right;
        let y = row.top + row.height / 2 - 14;
        self.add(a, s, Area::new(W - w - 20, y, w, 28), Style::Button)
    }
    pub fn dot(&mut self, i: usize, color: [u8; 3]) {
        let row = self.rows.last().unwrap();
        let y = row.top + row.height / 2 - 12;
        self.add(
            Color(i),
            ["Body", "Region", "Scrolling"][i],
            Area::new(566 + i as i32 * 31, y, 24, 24),
            Style::Dot(color),
        )
    }
    pub fn paint(&self, m: &Model, dpi: u32) -> Result<Surface> {
        let d = |n| crate::geometry::scaled(n, dpi);
        let rect = |x, y, w, h| Area::new(d(x), d(y), d(w), d(h));
        let mut s = Surface::new(d(W), d(H))?;
        s.fill(rect(0, 0, W, H), BG, 0);
        s.fill(rect(0, 0, 148, H), 0x0c1d30, 0);
        s.text(
            rect(168, 15, 300, 26),
            PAGES[self.index],
            d(18),
            WHITE,
            600,
            DT_LEFT,
        );
        let has_install = self.items.iter().any(|i| i.action == Install);
        if !has_install {
            s.text(
                rect(522, 17, 242, 23),
                "Changes apply at once",
                d(12),
                DIM,
                400,
                DT_RIGHT,
            );
        } else if self.index != PAGE_UPDATES {
            s.text(
                rect(340, 17, 200, 23),
                "Changes apply at once",
                d(12),
                DIM,
                400,
                DT_RIGHT,
            );
        }
        s.text(
            rect(168, 42, 596, 24),
            self.subtitle,
            d(13),
            DIM,
            400,
            DT_LEFT,
        );
        if let Some(area) = self.preview {
            let box_r = rect(area.x, area.y, area.w, area.h);
            // Draw the preview as a small display: 1 px border #3a5572 around the light panel,
            // with a visible top screen-edge line 8 logical px below the top border and the
            // widget hanging from that line so the full dark body silhouette stays distinct.
            s.fill(box_r, 0xe9eef4, d(12));
            let line_y = box_r.y + d(1) + d(8);
            let top_band = Area::new(box_r.x + d(1), box_r.y + d(1), box_r.w - d(2), d(8));
            let saved = s.clip(top_band);
            s.fill(box_r.inset(d(1)), 0xdce5ef, d(12));
            s.restore(saved);
            let line_x = box_r.x + d(1);
            let line_w = box_r.w - d(2);
            s.fill(Area::new(line_x, line_y, line_w, d(1).max(1)), 0x3a5572, 0);
            let widget_y = line_y + d(1).max(1);
            let c = &m.data.c;
            let zones = [c.zones[0], c.zones[1]];
            let (ow, oh, obits) = crate::tab::paint_preview(c.size, c.colors, zones, dpi, true)?;
            let label_y = box_r.bottom() - d(22);
            if c.widget_strip {
                let (rw, rh, rbits) =
                    crate::tab::paint_preview(c.size, c.colors, zones, dpi, false)?;
                let left_cx = box_r.x + box_r.w / 4;
                let right_cx = box_r.x + box_r.w * 3 / 4;
                s.composite_premul(left_cx - rw / 2, widget_y, rw, rh, &rbits);
                s.composite_premul(right_cx - ow / 2, widget_y, ow, oh, &obits);
                s.text(
                    Area::new(box_r.x, label_y, box_r.w / 2, d(18)),
                    "At rest",
                    d(12),
                    0x233b54,
                    500,
                    DT_CENTER,
                );
                s.text(
                    Area::new(box_r.x + box_r.w / 2, label_y, box_r.w / 2, d(18)),
                    "Open",
                    d(12),
                    0x233b54,
                    500,
                    DT_CENTER,
                );
            } else {
                let cx = box_r.x + box_r.w / 2;
                s.composite_premul(cx - ow / 2, widget_y, ow, oh, &obits);
                s.text(
                    Area::new(box_r.x, label_y, box_r.w, d(18)),
                    "Always open",
                    d(12),
                    0x233b54,
                    500,
                    DT_CENTER,
                );
            }
            s.mask_rounded(box_r, BG, d(12) as f32);
            s.stroke_rect(box_r, 0x3a5572, d(12) as f32, d(1).max(1) as f32);
        }
        for r in &self.rows {
            s.fill(rect(168, r.top, 596, 1), CARD, 0);
            let lines = r.detail.lines().count() as i32;
            let (title_y, detail_y) = if r.header_buttons {
                (r.top + 7, r.top + 31)
            } else {
                let y = r.top + (r.height - 21 - lines * 18) / 2;
                (y, y + 21)
            };
            s.text(
                rect(r.x, title_y, r.title_right - r.x, 21),
                &r.title,
                d(14),
                WHITE,
                600,
                DT_LEFT,
            );
            for (i, line) in r.detail.lines().enumerate() {
                s.text(
                    rect(r.x, detail_y + i as i32 * 18, r.right - r.x, 18),
                    line,
                    d(12),
                    DIM,
                    400,
                    DT_LEFT,
                )
            }
        }
        for item in &self.items {
            let a = item.area;
            let r = rect(a.x, a.y, a.w, a.h);
            let editing = m.editing.as_ref().filter(|(id, _)| *id == item.action);
            let (fill, ink, weight, align, radius) = match item.style {
                Style::Toggle(on) => {
                    let track = if item.disabled {
                        0x314d69
                    } else if on {
                        0x0f8a8a
                    } else {
                        0x314d69
                    };
                    let knob = if item.disabled { DIM } else { 0xffffff };
                    s.fill(r, track, d(6));
                    let knob_r = d(14) as f32 * 0.5;
                    let kx = if on && !item.disabled {
                        r.right() as f32 - d(3) as f32 - knob_r
                    } else {
                        r.x as f32 + d(3) as f32 + knob_r
                    };
                    let ky = r.y as f32 + r.h as f32 * 0.5;
                    s.fill_circle(kx, ky, knob_r, knob);
                    continue;
                }
                Style::Dot([red, g, b]) => {
                    let cx = r.x as f32 + r.w as f32 * 0.5;
                    let cy = r.y as f32 + r.h as f32 * 0.5;
                    let outer_r = r.w.min(r.h) as f32 * 0.5;
                    let line_w = d(2).max(2) as f32;
                    s.stroke_ring(cx, cy, outer_r, line_w, 0x66829f);
                    s.fill_circle(
                        cx,
                        cy,
                        (outer_r - line_w).max(1.0),
                        u32::from_be_bytes([0, red, g, b]),
                    );
                    continue;
                }
                Style::Tab(on) => (
                    if on { BLUE } else { 0x0c1d30 },
                    if on { WHITE } else { DIM },
                    if on { 600 } else { 400 },
                    DT_LEFT,
                    d(8),
                ),
                Style::Button if item.disabled => (CARD, DIM, 600, DT_CENTER, d(8)),
                Style::Button if item.action == Install => (0xffb020, BG, 600, DT_CENTER, d(8)),
                Style::Button => (0x24538f, WHITE, 600, DT_CENTER, d(8)),
                Style::Field => {
                    s.fill(r, 0x0a192a, d(6));
                    s.stroke_rect(
                        r,
                        if editing.is_some() && !item.disabled {
                            0x7fb0ff
                        } else {
                            0x314d69
                        },
                        d(6) as f32,
                        d(1).max(1) as f32,
                    );
                    let cursor = editing.map(|(act, t)| {
                        if *act == ShareSecretKey {
                            format!("{}│", "•".repeat(t.chars().count()))
                        } else {
                            format!("{t}│")
                        }
                    });
                    let text = cursor.as_ref().unwrap_or(&item.label);
                    let field_align = if matches!(
                        item.action,
                        ShareEndpoint
                            | ShareRegion
                            | ShareBucket
                            | SharePrefix
                            | SharePublicUrl
                            | ShareAccessKey
                            | ShareSecretKey
                    ) {
                        DT_LEFT
                    } else {
                        DT_CENTER
                    };
                    let inset_r = if field_align == DT_LEFT {
                        Area::new(r.x + d(8), r.y, (r.w - d(16)).max(1), r.h)
                    } else {
                        r
                    };
                    s.text(
                        inset_r,
                        text,
                        d(13),
                        if item.disabled { DIM } else { WHITE },
                        400,
                        field_align,
                    );
                    continue;
                }
                Style::Chip(on) => (
                    if on && !item.disabled { 0x24538f } else { CARD },
                    if on && !item.disabled { WHITE } else { DIM },
                    400,
                    DT_CENTER,
                    d(8),
                ),
            };
            let is_nav = matches!(item.style, Style::Tab(_));
            s.fill(r, fill, radius);
            let cursor = editing.map(|(_, t)| format!("{t}│"));
            let text = cursor.as_ref().unwrap_or(&item.label);
            let pos = if is_nav { r.offset(d(10), 0) } else { r };
            s.text(
                pos,
                text,
                d(if is_nav { 14 } else { 13 }),
                ink,
                weight,
                align,
            );
        }
        if !self.note.is_empty() {
            let y = (self.y + 14).min(H - 48 - 46 - 6);
            s.fill(rect(168, y, 596, 46), 0x14304b, d(12));
            s.stroke_rect(rect(168, y, 596, 46), 0x2b4b6b, d(12) as f32, 1.0);
            s.text(
                rect(180, y, 572, 46),
                &self.note,
                d(12),
                0xc9d8ea,
                400,
                DT_LEFT,
            );
        }
        s.text(
            rect(168, H - 48, 596, 36),
            &m.notice,
            d(13),
            0xffcb87,
            600,
            DT_LEFT,
        );
        Ok(s)
    }
}

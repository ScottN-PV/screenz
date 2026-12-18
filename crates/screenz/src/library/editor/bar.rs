use super::*;
use crate::library::{
    layout::Grid,
    paint::{
        BLUE, BLUE_HOVER, BLUE_PRESS, CARD, CARD_HOVER, CARD_PRESS, DISABLED_INK, Surface, WHITE,
    },
    picker::ColorPanel,
};
use crate::shapes::Icon;
use std::time::Instant;
use windows::Win32::Graphics::Gdi::DT_CENTER;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Tool(Tool),
    Eyedropper,
    Palette,
    Undo,
    Redo,
    Color(u8),
    Width(u8),
}
pub const BUTTONS: [Button; 10] = [
    Button::Tool(Tool::Select),
    Button::Tool(Tool::Crop),
    Button::Tool(Tool::Arrow),
    Button::Tool(Tool::Box),
    Button::Tool(Tool::Text),
    Button::Tool(Tool::Blur),
    Button::Eyedropper,
    Button::Palette,
    Button::Undo,
    Button::Redo,
];
const LABELS: [&str; 10] = [
    "Select (V)",
    "Crop (C)",
    "Arrow (A)",
    "Box (B)",
    "Text (T)",
    "Blur (X)",
    "Pick a color (I)",
    "Color and width",
    "Undo (Ctrl+Z)",
    "Redo (Ctrl+Y)",
];
const ICONS: [Option<Icon>; 10] = [
    Some(Icon::Select),
    Some(Icon::Crop),
    Some(Icon::Arrow),
    Some(Icon::Box),
    Some(Icon::Text),
    Some(Icon::Blur),
    Some(Icon::Eyedropper),
    None,
    Some(Icon::Undo),
    Some(Icon::Redo),
];

/// Logical X offsets on a 4 px grid: 40x40 buttons, gap 4 inside a group, gap 12 between groups.
/// Groups: [select, crop, arrow, rectangle, text, hide] | [eyedropper, color] | [undo, redo].
const OFFSETS: [i32; 10] = [0, 44, 88, 132, 176, 220, 272, 316, 368, 412];
const TOTAL_W: i32 = 452;

pub struct Bar {
    pub tools: [Area; 10],
    pub menu: Area,
    pub choices: [Area; 8],
    pub info_width: i32,
}
impl Bar {
    pub fn new(g: &Grid) -> Self {
        let d = |n| g.dp(n);
        let w = g.viewport.w;
        // Right action block + 24 px margin: full = 300 + 24 = 324; compact = 136 + 24 = 160.
        let right = w - d(if g.compact() { 160 } else { 324 });
        let x = if g.second_row() {
            (w - d(TOTAL_W)) / 2
        } else {
            ((w - d(TOTAL_W)) / 2).min(right - d(TOTAL_W + 12))
        };
        let y = d(if g.second_row() { 72 } else { 16 });
        let tools = std::array::from_fn(|i| Area::new(x + d(OFFSETS[i]), y, d(40), d(40)));
        let info_width = if g.second_row() { right } else { x } - d(88);
        // Color popup: padding 12, 5 equal 44x40 color cells (= 220), 3 equal 68x40 width buttons
        // with gap 8 (= 220). Total = 244 x 112 (all on 4 px grid).
        let menu_w = d(244);
        let menu_h = d(112);
        let menu = Area::new(
            (tools[7].x + tools[7].w / 2 - menu_w / 2)
                .min(w - menu_w - d(12))
                .max(d(12)),
            y + d(48),
            menu_w,
            menu_h,
        );
        let choices = std::array::from_fn(|i| {
            if i < 5 {
                Area::new(menu.x + d(12 + 44 * i as i32), menu.y + d(12), d(44), d(40))
            } else {
                Area::new(
                    menu.x + d(12 + 76 * (i as i32 - 5)),
                    menu.y + d(60),
                    d(68),
                    d(40),
                )
            }
        });
        Self {
            tools,
            menu,
            choices,
            info_width,
        }
    }

    pub fn color_panel_layout(&self, g: &Grid) -> crate::library::picker::PanelLayout {
        ColorPanel::layout(self.tools[6], g.viewport.w, g.dpi.max(96))
    }

    pub fn hit(&self, p: Point, open: bool) -> Option<Button> {
        if open && self.menu.contains(p) {
            return self.choices.iter().position(|a| a.contains(p)).map(|i| {
                if i < 5 {
                    Button::Color(i as u8)
                } else {
                    Button::Width(i as u8 - 5)
                }
            });
        }
        self.tools
            .iter()
            .position(|a| a.contains(p))
            .map(|i| BUTTONS[i])
    }
    pub fn paint(&self, s: &mut Surface, g: &Grid, e: &Editor) {
        let dpi = g.dpi.max(96);
        let d = |v| g.dp(v);
        let scale = dpi as f32 / 96.0;
        let icon_sz = d(20);
        for (i, (&r, b)) in self.tools.iter().zip(BUTTONS).enumerate() {
            let active = b == Button::Tool(e.tool)
                || (b == Button::Palette && e.popup)
                || (b == Button::Eyedropper && e.color_panel.is_some());
            let disabled = match b {
                Button::Undo => e.changes.undo.is_empty(),
                Button::Redo => e.changes.redo.is_empty(),
                _ => false,
            };
            let hover = !disabled && e.hot == Some(b);
            let pressed = !disabled && e.pressed == Some(b);
            let bg = match (active, pressed, hover) {
                (true, true, _) => BLUE_PRESS,
                (true, false, true) => BLUE_HOVER,
                (true, false, false) => BLUE,
                (false, true, _) => CARD_PRESS,
                (false, false, true) => CARD_HOVER,
                (false, false, false) => CARD,
            };
            s.fill(r, bg, d(8));
            if e.focus == Some(b) {
                s.focus_ring(r, d(8), dpi);
            }
            if b == Button::Palette {
                dot(s, r, e.style.rgb(), true, scale);
                continue;
            }
            let ink = if disabled { DISABLED_INK } else { WHITE };
            if let Some(kind) = ICONS[i] {
                s.icon(r, kind, icon_sz, dpi, ink);
            }
        }
        if e.popup {
            s.soft_shadow(self.menu, d(12) as f32, d(10) as f32, 0.36);
            s.fill(self.menu, 0x122b45, d(12));
            s.stroke_rect(self.menu, 0x46627b, d(12) as f32, 1.0);
            for (i, &r) in self.choices.iter().enumerate() {
                if i < 5 {
                    let b = Button::Color(i as u8);
                    if e.hot == Some(b) {
                        s.fill(r, CARD_HOVER, d(8));
                    }
                    dot(s, r, COLORS[i], e.style.color as usize == i, scale);
                } else {
                    let w_idx = (i - 5) as u8;
                    let selected = e.style.width == w_idx;
                    let hover = e.hot == Some(Button::Width(w_idx));
                    let pressed = e.pressed == Some(Button::Width(w_idx));
                    let bg = match (selected, pressed, hover) {
                        (true, true, _) => BLUE_PRESS,
                        (true, false, true) => BLUE_HOVER,
                        (true, false, false) => BLUE,
                        (false, true, _) => CARD_PRESS,
                        (false, false, true) => CARD_HOVER,
                        (false, false, false) => CARD,
                    };
                    s.fill(r, bg, d(8));
                    let h = d([2, 4, 7][i - 5]).max(2);
                    let w_bar = d(36).min(r.w - d(16));
                    let bar = Area::new(r.x + (r.w - w_bar) / 2, r.y + (r.h - h) / 2, w_bar, h);
                    s.fill(bar, WHITE, (h / 2).max(1));
                }
            }
        } else if let Some(panel) = &e.color_panel {
            panel.paint(s, self.color_panel_layout(g), dpi, Instant::now());
        } else if let Some(i) = BUTTONS.iter().position(|&b| e.hot == Some(b)) {
            let r = self.tools[i];
            let tw = d(136);
            let tx = (r.x + r.w / 2 - tw / 2).clamp(d(8), g.viewport.w - tw - d(8));
            let tooltip = Area::new(tx, r.bottom() + d(6), tw, d(32));
            s.fill(tooltip, 0x1b344d, d(6));
            s.stroke_rect(tooltip, 0x46627b, d(6) as f32, 1.0);
            s.text(tooltip, LABELS[i], d(13), WHITE, 500, DT_CENTER);
        }
    }
}

/// Smooth color dot (diameter 19) with optional selected ring (outer diameter 26, line width 2,
/// leaving a clear 1.5 logical px gap between the inner ring edge and the dot).
pub(crate) fn dot(s: &Surface, r: Area, c: u32, ring: bool, scale: f32) {
    let cx = r.x as f32 + r.w as f32 * 0.5;
    let cy = r.y as f32 + r.h as f32 * 0.5;
    let dot_r = 9.5 * scale;
    if ring {
        let outer_r = 13.0 * scale;
        let line_w = (2.0 * scale).round().max(2.0);
        s.stroke_ring(cx, cy, outer_r, line_w, WHITE);
    } else {
        let rim = (1.5 * scale).max(1.5);
        s.stroke_ring(cx, cy, dot_r + rim, rim, 0xa8bed4);
    }
    s.fill_circle(cx, cy, dot_r, c);
}

impl Editor {
    pub fn button(&mut self, b: Button) {
        self.popup = false;
        self.hot = None;
        if b != Button::Eyedropper {
            self.color_panel = None;
        }
        match b {
            Button::Tool(t) => self.choose(t),
            Button::Eyedropper => {
                self.color_panel = None;
                self.pick_requested = true;
            }
            Button::Palette => self.popup = true,
            Button::Undo => {
                if !self.changes.undo.is_empty() {
                    self.undo(false)
                }
            }
            Button::Redo => {
                if !self.changes.redo.is_empty() {
                    self.undo(true)
                }
            }
            Button::Color(color) => self.set_style(Style {
                color,
                ..self.style
            }),
            Button::Width(width) => self.set_style(Style {
                width,
                ..self.style
            }),
        }
    }
}

#[test]
fn toolbar_never_collides_with_title_or_actions() {
    for dpi in [96, 120, 144, 192] {
        for width in [575, 600, 810, 815, 920, 1009, 1010, 1240, 1600] {
            let mut g = Grid::default();
            g.layout(crate::geometry::scaled(width, dpi), 800, dpi);
            let b = Bar::new(&g);
            assert!(
                b.info_width > g.dp(130),
                "dpi={dpi} width={width} info={}",
                b.info_width
            );
            for (i, r) in b.tools.iter().enumerate() {
                assert_eq!(b.hit((r.x, r.y), false), Some(BUTTONS[i]));
                for (_, a) in g.buttons(true) {
                    assert!(intersect(*r, a).is_none())
                }
            }
            assert!(b.menu.right() <= g.viewport.w);
        }
    }
}

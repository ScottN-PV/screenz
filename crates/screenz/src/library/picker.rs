//! Eyedropper color picker: frozen multi-monitor pixel sampler, round 9x9 magnifier,
//! keyboard/mouse state machine, editor hide/restore, and post-pick color result panel.

use crate::{
    Result,
    clipboard::TextClipboard,
    geometry::scaled,
    library::{
        layout::Area,
        paint::{
            BG, BLUE, BLUE_HOVER, BLUE_PRESS, CARD, CARD_HOVER, CARD_PRESS, DIM, Surface, WHITE,
        },
    },
};
use screenz_core::{Bgra8Image, Rect};
use std::{
    cell::RefCell,
    collections::VecDeque,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::w,
};

pub const COPIED_DURATION: Duration = Duration::from_millis(1500);
pub const GRID_CELLS: i32 = 9;
pub const CELL_LOGICAL_PX: i32 = 12;

pub fn format_hex(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

pub fn format_rgb(rgb: [u8; 3]) -> String {
    format!("{}, {}, {}", rgb[0], rgb[1], rgb[2])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickOutcome {
    Picked { rgb: [u8; 3], copied: bool },
    Cancelled,
    Failed(&'static str),
}

pub struct PickRequest {
    pub editor_hwnd: isize,
    pub reply: std::sync::mpsc::Sender<PickOutcome>,
}

pub struct FrozenDisplay {
    pub bounds: Rect,
    pub dpi: u32,
    pub image: Bgra8Image,
}

pub struct FrozenDesktop {
    pub displays: Vec<FrozenDisplay>,
}

impl FrozenDesktop {
    pub fn display_at(&self, vx: i32, vy: i32) -> Option<&FrozenDisplay> {
        self.displays
            .iter()
            .find(|d| d.bounds.contains_point(vx, vy))
    }

    /// Sample `[R, G, B]` from the original captured SDR pixel at virtual-desktop `(vx, vy)`.
    pub fn sample(&self, vx: i32, vy: i32) -> Option<[u8; 3]> {
        let d = self.display_at(vx, vy)?;
        let lx = (vx - d.bounds.x) as u32;
        let ly = (vy - d.bounds.y) as u32;
        if lx >= d.image.width() || ly >= d.image.height() {
            return None;
        }
        let row = d.image.row(ly);
        let i = lx as usize * 4;
        Some([row[i + 2], row[i + 1], row[i]])
    }

    pub fn patch_9x9(&self, vx: i32, vy: i32) -> [[Option<[u8; 3]>; 9]; 9] {
        let mut grid = [[None; 9]; 9];
        for dy in -4..=4 {
            for dx in -4..=4 {
                grid[(dy + 4) as usize][(dx + 4) as usize] = self.sample(vx + dx, vy + dy);
            }
        }
        grid
    }

    pub fn clamp_point(&self, vx: i32, vy: i32) -> (i32, i32) {
        if self.display_at(vx, vy).is_some() {
            return (vx, vy);
        }
        self.displays
            .iter()
            .map(|d| {
                let cx = vx.clamp(d.bounds.x, d.bounds.right() - 1);
                let cy = vy.clamp(d.bounds.y, d.bounds.bottom() - 1);
                let dist = i64::from(cx - vx).pow(2) + i64::from(cy - vy).pow(2);
                (dist, (cx, cy))
            })
            .min_by_key(|(dist, _)| *dist)
            .map_or((vx, vy), |(_, pt)| pt)
    }

    #[cfg(test)]
    pub fn dpi_at(&self, vx: i32, vy: i32) -> u32 {
        self.display_at(vx, vy)
            .or_else(|| self.displays.first())
            .map_or(96, |d| d.dpi.max(96))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickKey {
    Left,
    Right,
    Up,
    Down,
    Enter,
    Escape,
    Space,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickAction {
    Moved((i32, i32)),
    ToggleEditor(bool),
    Finished(PickOutcome),
}

/// Pure, deterministic state machine for eyedropper interaction.
pub struct PickerSession {
    pub desktop: FrozenDesktop,
    pub pointer: (i32, i32),
    pub editor_hidden: bool,
    pub done: Option<PickOutcome>,
}

impl PickerSession {
    pub fn new(desktop: FrozenDesktop, initial: (i32, i32)) -> Self {
        let pointer = desktop.clamp_point(initial.0, initial.1);
        Self {
            desktop,
            pointer,
            editor_hidden: false,
            done: None,
        }
    }

    pub fn current_color(&self) -> Option<[u8; 3]> {
        self.desktop.sample(self.pointer.0, self.pointer.1)
    }

    pub fn step_move(&mut self, vx: i32, vy: i32) -> bool {
        let next = self.desktop.clamp_point(vx, vy);
        if next != self.pointer {
            self.pointer = next;
            true
        } else {
            false
        }
    }

    pub fn step_pick(&mut self, clipboard: &mut dyn TextClipboard) -> PickOutcome {
        let Some(rgb) = self.current_color() else {
            self.done = Some(PickOutcome::Cancelled);
            return PickOutcome::Cancelled;
        };
        let copied = match clipboard.write_text(&format_hex(rgb)) {
            Ok(()) => true,
            Err(_) => {
                crate::log::recovered("eyedropper clipboard write failed".into());
                false
            }
        };
        let out = PickOutcome::Picked { rgb, copied };
        self.done = Some(out);
        out
    }

    pub fn step_cancel(&mut self) -> PickOutcome {
        self.done = Some(PickOutcome::Cancelled);
        PickOutcome::Cancelled
    }

    pub fn step_key(
        &mut self,
        key: PickKey,
        shift: bool,
        clipboard: &mut dyn TextClipboard,
    ) -> PickAction {
        let step = if shift { 10 } else { 1 };
        match key {
            PickKey::Left => {
                self.pointer = self
                    .desktop
                    .clamp_point(self.pointer.0 - step, self.pointer.1);
                PickAction::Moved(self.pointer)
            }
            PickKey::Right => {
                self.pointer = self
                    .desktop
                    .clamp_point(self.pointer.0 + step, self.pointer.1);
                PickAction::Moved(self.pointer)
            }
            PickKey::Up => {
                self.pointer = self
                    .desktop
                    .clamp_point(self.pointer.0, self.pointer.1 - step);
                PickAction::Moved(self.pointer)
            }
            PickKey::Down => {
                self.pointer = self
                    .desktop
                    .clamp_point(self.pointer.0, self.pointer.1 + step);
                PickAction::Moved(self.pointer)
            }
            PickKey::Enter => PickAction::Finished(self.step_pick(clipboard)),
            PickKey::Escape => PickAction::Finished(self.step_cancel()),
            PickKey::Space => {
                self.editor_hidden = !self.editor_hidden;
                PickAction::ToggleEditor(self.editor_hidden)
            }
        }
    }
}

/// Exact geometry of the magnifier surface (circle + centered label card below it).
#[derive(Clone, Copy, Debug)]
pub struct MagnifierMetrics {
    pub w: i32,
    pub h: i32,
    pub lens_cx: f32,
    pub lens_cy: f32,
    pub lens_r: f32,
    pub outer_r: f32,
    pub card: Area,
}

fn magnifier_metrics_for_text_w(dpi: u32, max_text_w: i32) -> MagnifierMetrics {
    let d = |n| scaled(n, dpi);
    let cell = d(CELL_LOGICAL_PX).max(4);
    let lens_d = cell * GRID_CELLS;
    let lens_r = lens_d as f32 * 0.5;
    let rim_pad = d(3).max(2);
    let outer_r = lens_r + rim_pad as f32;
    let circle_d = lens_d + rim_pad * 2;
    let pad = d(12);
    let swatch_d = d(14);
    let swatch_gap = d(8);
    let card_w = pad + swatch_d + swatch_gap + max_text_w.max(d(64)) + pad;
    let card_h = d(8) + d(20) + d(18) + d(16) + d(8);
    let w = (circle_d + 2).max(card_w + 2);
    let lens_cx = w as f32 * 0.5;
    let lens_cy = 1.0 + outer_r;
    let card_x = (w - card_w) / 2;
    let card_y = (lens_cy + outer_r).ceil() as i32 + d(8);
    let h = card_y + card_h + 1;
    MagnifierMetrics {
        w,
        h,
        lens_cx,
        lens_cy,
        lens_r,
        outer_r,
        card: Area::new(card_x, card_y, card_w, card_h),
    }
}

/// Place the magnifier near the pointer: circle edge 20 logical px from the pointer at upper right,
/// label directly below the circle (gap 8). Flips to the other side when space is missing so the
/// pointer is never covered.
pub fn magnifier_position(
    pointer: (i32, i32),
    m: MagnifierMetrics,
    display: Rect,
    dpi: u32,
) -> (i32, i32) {
    let d = |n| scaled(n, dpi);
    let edge_gap = d(20) as f32;
    let margin = d(4);
    let clear = d(12) as f32;
    let clear_i = d(12);
    let dist = m.outer_r + edge_gap;
    // 30 deg above horizontal puts the circle edge 20 logical px at upper right while keeping the
    // label card below the circle cleanly clear of the pointer.
    let dx = (dist * 0.866_025_4).round() as i32;
    let dy = (dist * 0.5).round() as i32;

    let fits = |sx: i32, sy: i32| {
        sx >= display.x + margin
            && sy >= display.y + margin
            && sx + m.w <= display.right() - margin
            && sy + m.h <= display.bottom() - margin
    };
    let clears_pointer = |sx: i32, sy: i32| {
        let cx = sx as f32 + m.lens_cx;
        let cy = sy as f32 + m.lens_cy;
        let circle_ok = (pointer.0 as f32 - cx).hypot(pointer.1 as f32 - cy) >= m.outer_r + clear;
        let card_l = sx + m.card.x - clear_i;
        let card_r = sx + m.card.right() + clear_i;
        let card_t = sy + m.card.y - clear_i;
        let card_b = sy + m.card.bottom() + clear_i;
        let card_ok = !(pointer.0 >= card_l
            && pointer.0 <= card_r
            && pointer.1 >= card_t
            && pointer.1 <= card_b);
        circle_ok && card_ok
    };

    let from_center = |cx: i32, cy: i32| {
        (
            (cx as f32 - m.lens_cx).round() as i32,
            (cy as f32 - m.lens_cy).round() as i32,
        )
    };

    let min_x = display.x + margin;
    let max_x = (display.right() - m.w - margin).max(min_x);
    let min_y = display.y + margin;
    let max_y = (display.bottom() - m.h - margin).max(min_y);
    let side_gap = d(20);
    let clamp_y = ((pointer.1 - dy) as f32 - m.lens_cy).round() as i32;

    let candidates = [
        // 1. Preferred: upper right, circle edge 20 logical px from pointer.
        from_center(pointer.0 + dx, pointer.1 - dy),
        // 2. Upper left (near right edge).
        from_center(pointer.0 - dx, pointer.1 - dy),
        // 3. Lower right (near top edge).
        from_center(pointer.0 + dx, pointer.1 + dy),
        // 4. Lower left (near top-right corner).
        from_center(pointer.0 - dx, pointer.1 + dy),
        // 5. Strictly right of pointer, clamped vertically (near bottom edge).
        (pointer.0 + side_gap, clamp_y.clamp(min_y, max_y)),
        // 6. Strictly left of pointer, clamped vertically (near bottom-right corner).
        (pointer.0 - side_gap - m.w, clamp_y.clamp(min_y, max_y)),
        // 7. Strictly above pointer, clamped horizontally.
        (
            (pointer.0 - m.w / 2).clamp(min_x, max_x),
            pointer.1 - side_gap - m.h,
        ),
        // 8. Strictly below pointer, clamped horizontally.
        (
            (pointer.0 - m.w / 2).clamp(min_x, max_x),
            pointer.1 + side_gap,
        ),
    ];

    for (sx, sy) in candidates {
        if fits(sx, sy) && clears_pointer(sx, sy) {
            return (sx, sy);
        }
    }
    for (sx, sy) in candidates {
        let clamped = (sx.clamp(min_x, max_x), sy.clamp(min_y, max_y));
        if clears_pointer(clamped.0, clamped.1) {
            return clamped;
        }
    }
    (
        candidates[0].0.clamp(min_x, max_x),
        candidates[0].1.clamp(min_y, max_y),
    )
}

fn adaptive_grid_color([r, g, b]: [u8; 3]) -> u32 {
    // Black at 15 % on light pixels, white at 15 % on dark pixels.
    let light = (u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114) >= 128_000;
    let blend = |c: u8| -> u32 {
        let cv = u32::from(c);
        if light {
            (cv * 217 + 127) / 255
        } else {
            (cv * 217 + 255 * 38 + 127) / 255
        }
    };
    (blend(r) << 16) | (blend(g) << 8) | blend(b)
}

/// Paint the round 9x9 magnifier + HEX/RGB/Space hint card into a premultiplied BGRA surface.
pub fn paint_magnifier(
    desktop: &FrozenDesktop,
    pointer: (i32, i32),
    dpi: u32,
    editor_hidden: bool,
) -> Result<(Surface, MagnifierMetrics)> {
    let d = |n| scaled(n, dpi);
    let cell = d(CELL_LOGICAL_PX).max(4);
    let rgb = desktop.sample(pointer.0, pointer.1).unwrap_or([0, 0, 0]);
    let hex_str = format_hex(rgb);
    let rgb_str = format_rgb(rgb);
    let hint = if editor_hidden {
        "Space: show editor"
    } else {
        "Space: hide editor"
    };

    // Measure exact label content width so the card is only as wide as its content + 12 padding.
    let max_text_w = {
        let mut meas = Surface::new(1, 1)?;
        let w_hex = meas.measure_text(&hex_str, d(14), 650);
        let w_rgb = meas.measure_text(&rgb_str, d(12), 500);
        let w_hint = meas.measure_text(hint, d(11), 400);
        w_hex.max(w_rgb).max(w_hint)
    };
    let m = magnifier_metrics_for_text_w(dpi, max_text_w);
    let (w, h) = (m.w, m.h);
    let mut s = Surface::new(w, h)?;
    let lens_cx = m.lens_cx;
    let lens_cy = m.lens_cy;
    let lens_r = m.lens_r;
    let outer_r = m.outer_r;
    let border_w = d(2).max(2) as f32;

    // 1. Draw the 9x9 pixel cells with adaptive 1-device-pixel grid lines (15 % black/white).
    let grid = desktop.patch_9x9(pointer.0, pointer.1);
    let origin_x = (lens_cx - lens_r).round() as i32;
    let origin_y = (lens_cy - lens_r).round() as i32;
    for (gy, row) in grid.iter().enumerate() {
        for (gx, px) in row.iter().enumerate() {
            let cell_rgb = px.unwrap_or([0x0f, 0x22, 0x38]);
            let col =
                ((cell_rgb[0] as u32) << 16) | ((cell_rgb[1] as u32) << 8) | (cell_rgb[2] as u32);
            let grid_col = adaptive_grid_color(cell_rgb);
            let rx = origin_x + gx as i32 * cell;
            let ry = origin_y + gy as i32 * cell;
            s.fill(Area::new(rx, ry, cell, cell), col, 0);
            if gx > 0 {
                s.fill(Area::new(rx, ry, 1, cell), grid_col, 0);
            }
            if gy > 0 {
                s.fill(Area::new(rx, ry, cell, 1), grid_col, 0);
            }
        }
    }

    // 2. Mark the exact center pixel (4, 4) with a crisp high-contrast double outline.
    let center_rect = Area::new(origin_x + 4 * cell, origin_y + 4 * cell, cell, cell);
    s.stroke_rect(center_rect.inset(-1), 0x0f2238, 0.0, d(2).max(2) as f32);
    s.stroke_rect(center_rect.inset(1), WHITE, 0.0, d(1).max(1) as f32);

    // 3. Draw the label card centered directly below the circle (gap 8), one left edge for all 3 lines.
    let card = m.card;
    let card_rad = d(12) as f32;
    s.fill(card, BG, d(12));

    let swatch_col = ((rgb[0] as u32) << 16) | ((rgb[1] as u32) << 8) | (rgb[2] as u32);
    let sw_r = d(7) as f32;
    let sw_cx = (card.x + d(12) + d(7)) as f32;
    let sw_cy = (card.y + d(8) + d(10)) as f32;
    s.fill_circle(sw_cx, sw_cy, sw_r, swatch_col);
    s.stroke_ring(sw_cx, sw_cy, sw_r + 1.0, 1.0, 0xa8bed4);

    let text_x = card.x + d(12) + d(14) + d(8);
    let text_w = card.right() - d(12) - text_x;
    s.text(
        Area::new(text_x, card.y + d(8), text_w, d(20)),
        &hex_str,
        d(14),
        WHITE,
        650,
        DT_LEFT,
    );
    s.text(
        Area::new(text_x, card.y + d(28), text_w, d(18)),
        &rgb_str,
        d(12),
        DIM,
        500,
        DT_LEFT,
    );
    s.text(
        Area::new(text_x, card.y + d(46), text_w, d(16)),
        hint,
        d(11),
        DIM,
        400,
        DT_LEFT,
    );

    // 4. Compute unified 256-level premultiplied alpha for the round lens + rounded label card.
    let img = s.snapshot()?;
    let mut raw = img.pixels().to_vec();
    let pixels = raw.as_chunks_mut::<4>().0;
    let hw = card.w as f32 * 0.5;
    let hh = card.h as f32 * 0.5;
    let ccx = card.x as f32 + hw;
    let ccy = card.y as f32 + hh;
    let ring_dark = crate::shapes::rgb_to_bgr(0x0f2238);
    let ring_light = crate::shapes::rgb_to_bgr(0xdce8f4);
    let card_border = crate::shapes::rgb_to_bgr(0x3a5572);

    for y in 0..h {
        let py = y as f32 + 0.5;
        for x in 0..w {
            let px_f = x as f32 + 0.5;
            let idx = (y * w + x) as usize;
            let p = &mut pixels[idx];
            let d_lens = (px_f - lens_cx).hypot(py - lens_cy) - outer_r;
            let d_card = crate::shapes::sd_rounded_box(px_f - ccx, py - ccy, hw, hh, card_rad);
            let a_lens = crate::shapes::cov_u8(d_lens);
            let a_card = crate::shapes::cov_u8(d_card);
            let a = a_lens.max(a_card);
            if a == 0 {
                *p = [0; 4];
                continue;
            }
            if a_lens >= a_card {
                // Smooth double ring around the circular lens: dark outer rim + light inner rim.
                let dist = (px_f - lens_cx).hypot(py - lens_cy);
                let d_dark_ring = (dist - outer_r).max((lens_r + 1.0) - dist);
                let d_light_ring = (dist - (lens_r + border_w)).max(lens_r - dist);
                crate::shapes::blend_u8(p, ring_dark, crate::shapes::cov_u8(d_dark_ring));
                crate::shapes::blend_u8(p, ring_light, crate::shapes::cov_u8(d_light_ring));
            } else {
                let d_in = crate::shapes::sd_rounded_box(
                    px_f - ccx,
                    py - ccy,
                    (hw - 1.0).max(0.0),
                    (hh - 1.0).max(0.0),
                    (card_rad - 1.0).max(0.0),
                );
                crate::shapes::blend_u8(p, card_border, crate::shapes::cov_u8(-d_in));
            }
            if a < 255 {
                let au = u32::from(a);
                p[0] = ((u32::from(p[0]) * au + 127) / 255) as u8;
                p[1] = ((u32::from(p[1]) * au + 127) / 255) as u8;
                p[2] = ((u32::from(p[2]) * au + 127) / 255) as u8;
            }
            p[3] = a;
        }
    }

    let out = Surface::new(w, h)?;
    out.fill(Area::new(0, 0, w, h), 0, 0);
    // Write premultiplied BGRA pixels directly into `out`.
    out.apply_premul_raw(&raw);
    Ok((out, m))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelButton {
    CopyHex,
    CopyRgb,
}

#[derive(Clone, Copy, Debug)]
pub struct PanelLayout {
    pub box_r: Area,
    pub swatch: Area,
    pub hex_label: Area,
    pub hex_text: Area,
    pub hex_btn: Area,
    pub rgb_label: Area,
    pub rgb_text: Area,
    pub rgb_btn: Area,
}

/// Post-pick color result panel shown below the Eyedropper button.
#[derive(Clone, Debug)]
pub struct ColorPanel {
    pub rgb: [u8; 3],
    pub copied_hex_until: Option<Instant>,
    pub copied_rgb_until: Option<Instant>,
    pub hot: Option<PanelButton>,
    pub pressed: Option<PanelButton>,
}

impl ColorPanel {
    /// Create the panel right after a pick. The HEX button shows "Copied" for 1.5 seconds only
    /// when the initial clipboard write succeeded; otherwise it shows "Copy".
    pub fn new(rgb: [u8; 3], copied: bool) -> Self {
        Self::new_at(rgb, copied, Instant::now())
    }

    pub fn new_at(rgb: [u8; 3], copied: bool, now: Instant) -> Self {
        Self {
            rgb,
            copied_hex_until: copied.then_some(now + COPIED_DURATION),
            copied_rgb_until: None,
            hot: None,
            pressed: None,
        }
    }

    pub fn layout(anchor: Area, viewport_w: i32, dpi: u32) -> PanelLayout {
        let d = |n| scaled(n, dpi);
        let w = d(276);
        let h = d(148);
        let x = (anchor.x + anchor.w / 2 - w / 2)
            .min(viewport_w - w - d(12))
            .max(d(12));
        let y = anchor.bottom() + d(8);
        let box_r = Area::new(x, y, w, h);
        let swatch = Area::new(x + d(12), y + d(12), w - d(24), d(40));
        let label_w = d(36);
        let btn_w = d(72);
        let row_h = d(32);
        let row1_y = swatch.bottom() + d(12);
        let row2_y = row1_y + row_h + d(8);
        let val_x = x + d(12) + label_w + d(8);
        let val_w = x + w - d(12) - btn_w - d(8) - val_x;
        let hex_label = Area::new(x + d(12), row1_y, label_w, row_h);
        let hex_text = Area::new(val_x, row1_y, val_w, row_h);
        let hex_btn = Area::new(x + w - d(12) - btn_w, row1_y, btn_w, row_h);
        let rgb_label = Area::new(x + d(12), row2_y, label_w, row_h);
        let rgb_text = Area::new(val_x, row2_y, val_w, row_h);
        let rgb_btn = Area::new(x + w - d(12) - btn_w, row2_y, btn_w, row_h);
        PanelLayout {
            box_r,
            swatch,
            hex_label,
            hex_text,
            hex_btn,
            rgb_label,
            rgb_text,
            rgb_btn,
        }
    }

    pub fn hit(&self, layout: PanelLayout, pt: (i32, i32)) -> Option<PanelButton> {
        if layout.hex_btn.contains(pt) {
            Some(PanelButton::CopyHex)
        } else if layout.rgb_btn.contains(pt) {
            Some(PanelButton::CopyRgb)
        } else {
            None
        }
    }

    pub fn label(&self, which: PanelButton, now: Instant) -> &'static str {
        let deadline = match which {
            PanelButton::CopyHex => self.copied_hex_until,
            PanelButton::CopyRgb => self.copied_rgb_until,
        };
        if deadline.is_some_and(|t| now < t) {
            "Copied"
        } else {
            "Copy"
        }
    }

    pub fn copy(
        &mut self,
        which: PanelButton,
        now: Instant,
        clipboard: &mut dyn TextClipboard,
    ) -> Result<()> {
        let text = match which {
            PanelButton::CopyHex => format_hex(self.rgb),
            PanelButton::CopyRgb => format_rgb(self.rgb),
        };
        clipboard.write_text(&text)?;
        let until = Some(now + COPIED_DURATION);
        match which {
            PanelButton::CopyHex => self.copied_hex_until = until,
            PanelButton::CopyRgb => self.copied_rgb_until = until,
        }
        Ok(())
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        match (self.copied_hex_until, self.copied_rgb_until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self.copied_hex_until.is_some_and(|t| now >= t) {
            self.copied_hex_until = None;
            changed = true;
        }
        if self.copied_rgb_until.is_some_and(|t| now >= t) {
            self.copied_rgb_until = None;
            changed = true;
        }
        changed
    }

    pub fn paint(&self, s: &mut Surface, layout: PanelLayout, dpi: u32, now: Instant) {
        let d = |n| scaled(n, dpi);
        s.soft_shadow(layout.box_r, d(12) as f32, d(10) as f32, 0.36);
        s.fill(layout.box_r, 0x122b45, d(12));
        s.stroke_rect(layout.box_r, 0x46627b, d(12) as f32, 1.0);

        let swatch_col =
            ((self.rgb[0] as u32) << 16) | ((self.rgb[1] as u32) << 8) | (self.rgb[2] as u32);
        s.fill(layout.swatch, swatch_col, d(6));
        s.stroke_rect(layout.swatch, 0x6f8ba6, d(6) as f32, 1.0);

        for (which, label_r, label_txt, text_r, btn_r, value) in [
            (
                PanelButton::CopyHex,
                layout.hex_label,
                "HEX",
                layout.hex_text,
                layout.hex_btn,
                format_hex(self.rgb),
            ),
            (
                PanelButton::CopyRgb,
                layout.rgb_label,
                "RGB",
                layout.rgb_text,
                layout.rgb_btn,
                format_rgb(self.rgb),
            ),
        ] {
            let copied = self.label(which, now) == "Copied";
            let hover = self.hot == Some(which);
            let pressed = self.pressed == Some(which);
            let bg = match (copied, pressed, hover) {
                (true, true, _) => BLUE_PRESS,
                (true, false, true) => BLUE_HOVER,
                (true, false, false) => BLUE,
                (false, true, _) => CARD_PRESS,
                (false, false, true) => CARD_HOVER,
                (false, false, false) => CARD,
            };
            s.fill(btn_r, bg, d(8));
            s.text(label_r, label_txt, d(13), DIM, 500, DT_LEFT);
            s.text(text_r, &value, d(14), WHITE, 600, DT_LEFT);
            s.text(btn_r, self.label(which, now), d(13), WHITE, 600, DT_CENTER);
        }
    }
}

/// Saves and restores the editor window's visibility across Space toggles without calling
/// `SetWindowPlacement`, preserving Windows Aero Snap geometry.
pub struct SavedWindowState {
    hwnd: HWND,
    was_visible: bool,
    hidden: bool,
}

impl SavedWindowState {
    pub fn capture(hwnd: HWND) -> Option<Self> {
        if hwnd.0.is_null() {
            return None;
        }
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                return None;
            }
            let was_visible = IsWindowVisible(hwnd).as_bool();
            Some(Self {
                hwnd,
                was_visible,
                hidden: false,
            })
        }
    }

    pub fn set_hidden(&mut self, hide: bool) {
        if self.hidden == hide {
            return;
        }
        self.hidden = hide;
        unsafe {
            if !IsWindow(Some(self.hwnd)).as_bool() {
                return;
            }
            if hide {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            } else if self.was_visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            }
        }
    }

    pub fn restore(&mut self) {
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() && self.was_visible {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        self.hidden = false;
    }
}

/// Topmost click-through layered window showing the round magnifier (excluded from capture).
pub struct MagnifierWindow {
    hwnd: HWND,
}

unsafe extern "system" fn mag_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

impl MagnifierWindow {
    pub fn new() -> Result<Self> {
        unsafe {
            let class = WNDCLASSW {
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("ScreenzEyedropperMag"),
                lpfnWndProc: Some(mag_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread().into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                None,
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            Ok(Self { hwnd })
        }
    }

    pub fn update(
        &self,
        desktop: &FrozenDesktop,
        pointer: (i32, i32),
        editor_hidden: bool,
    ) -> Result<()> {
        let Some(display) = desktop
            .display_at(pointer.0, pointer.1)
            .or_else(|| desktop.displays.first())
        else {
            return Ok(());
        };
        let dpi = display.dpi.max(96);
        let (surface, metrics) = paint_magnifier(desktop, pointer, dpi, editor_hidden)?;
        let (x, y) = magnifier_position(pointer, metrics, display.bounds, dpi);
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            let _ = GdiFlush();
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE {
                    cx: surface.w,
                    cy: surface.h,
                }),
                Some(surface.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            )?;
        }
        Ok(())
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for MagnifierWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Filters key messages for the eyedropper: ignores repeated Enter/Space/Esc (`lParam` bit 30),
/// allows repeated arrow keys to step continuously, and suppresses any Enter/Space that was
/// already held down when picking started until released.
struct KeyFilter {
    held_enter: bool,
    held_space: bool,
}

impl KeyFilter {
    fn new(held_enter: bool, held_space: bool) -> Self {
        Self {
            held_enter,
            held_space,
        }
    }

    fn on_key_down(&mut self, vk: VIRTUAL_KEY, lparam: isize) -> Option<PickKey> {
        let repeated = lparam & (1 << 30) != 0;
        if repeated && matches!(vk, VK_RETURN | VK_SPACE | VK_ESCAPE) {
            return None;
        }
        match vk {
            VK_RETURN if self.held_enter => None,
            VK_SPACE if self.held_space => None,
            VK_LEFT => Some(PickKey::Left),
            VK_RIGHT => Some(PickKey::Right),
            VK_UP => Some(PickKey::Up),
            VK_DOWN => Some(PickKey::Down),
            VK_RETURN => Some(PickKey::Enter),
            VK_ESCAPE => Some(PickKey::Escape),
            VK_SPACE => Some(PickKey::Space),
            _ => None,
        }
    }

    fn on_key_up(&mut self, vk: VIRTUAL_KEY) {
        match vk {
            VK_RETURN => self.held_enter = false,
            VK_SPACE => self.held_space = false,
            _ => {}
        }
    }

    fn sync_held(&mut self, enter_down: bool, space_down: bool) {
        if !enter_down {
            self.held_enter = false;
        }
        if !space_down {
            self.held_space = false;
        }
    }
}

struct KeyState {
    queue: VecDeque<(PickKey, bool)>,
    filter: KeyFilter,
}

/// Tiny focusable helper window that captures keyboard navigation during picking without
/// interfering with the non-activating frozen D3D overlay windows.
pub struct KeyWindow {
    hwnd: HWND,
    state: Box<RefCell<KeyState>>,
}

unsafe extern "system" fn key_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if let Some(state) =
            (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<KeyState>).as_ref()
        {
            if msg == WM_KEYUP {
                if let Ok(mut st) = state.try_borrow_mut() {
                    st.filter.on_key_up(VIRTUAL_KEY(wp.0 as u16));
                }
                return LRESULT(0);
            }
            if msg == WM_KEYDOWN {
                let shift = GetKeyState(VK_SHIFT.0.into()) < 0;
                if let Ok(mut st) = state.try_borrow_mut()
                    && let Some(k) = st.filter.on_key_down(VIRTUAL_KEY(wp.0 as u16), lp.0)
                {
                    st.queue.push_back((k, shift));
                }
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

impl KeyWindow {
    pub fn new() -> Result<Self> {
        unsafe {
            let class = WNDCLASSW {
                hInstance: GetModuleHandleW(None)?.into(),
                lpszClassName: w!("ScreenzEyedropperKeys"),
                lpfnWndProc: Some(key_proc),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(windows::core::Error::from_thread().into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class.lpszClassName,
                None,
                WS_POPUP,
                -32000,
                -32000,
                1,
                1,
                None,
                None,
                Some(class.hInstance),
                None,
            )?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let held_enter = GetAsyncKeyState(i32::from(VK_RETURN.0)) < 0;
            let held_space = GetAsyncKeyState(i32::from(VK_SPACE.0)) < 0;
            let state = Box::new(RefCell::new(KeyState {
                queue: VecDeque::new(),
                filter: KeyFilter::new(held_enter, held_space),
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *state) as isize);
            if cfg!(test) {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            }
            Ok(Self { hwnd, state })
        }
    }

    pub fn focus(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn sync_held(&self) {
        let enter_down = unsafe { GetAsyncKeyState(i32::from(VK_RETURN.0)) } < 0;
        let space_down = unsafe { GetAsyncKeyState(i32::from(VK_SPACE.0)) } < 0;
        self.state
            .borrow_mut()
            .filter
            .sync_held(enter_down, space_down);
    }

    pub fn poll(&self) -> Option<(PickKey, bool)> {
        self.state.borrow_mut().queue.pop_front()
    }
}

impl Drop for KeyWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::FakeClipboard;

    fn make_solid_display(
        bounds: Rect,
        dpi: u32,
        fill: impl Fn(u32, u32) -> [u8; 3],
    ) -> FrozenDisplay {
        let mut img = Bgra8Image::new_zeroed(bounds.width, bounds.height).unwrap();
        for y in 0..bounds.height {
            let row = &mut img.pixels_mut()
                [(y * bounds.width * 4) as usize..((y + 1) * bounds.width * 4) as usize];
            for (x, px) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let [r, g, b] = fill(x as u32, y);
                *px = [b, g, r, 255];
            }
        }
        FrozenDisplay {
            bounds,
            dpi,
            image: img,
        }
    }

    #[test]
    fn negative_coordinates_and_two_mixed_dpi_displays_sample_exact_pixels() {
        // Left secondary display at negative X (-1920..0) at 150% DPI, primary at (0..1920) at 100% DPI.
        let left = make_solid_display(Rect::new(-1920, -200, 1920, 1080), 144, |x, y| {
            [(x % 256) as u8, (y % 256) as u8, 42]
        });
        let right = make_solid_display(Rect::new(0, 0, 1920, 1080), 96, |x, y| {
            [47, 111, ((x + y) % 256) as u8]
        });
        let desktop = FrozenDesktop {
            displays: vec![left, right],
        };
        assert_eq!(desktop.sample(-1920, -200), Some([0, 0, 42]));
        assert_eq!(desktop.sample(-1920 + 17, -200 + 33), Some([17, 33, 42]));
        assert_eq!(desktop.dpi_at(-500, 100), 144);
        assert_eq!(desktop.sample(100, 128), Some([47, 111, 228]));
        assert_eq!(desktop.dpi_at(100, 128), 96);
        assert_eq!(format_hex([47, 111, 228]), "#2F6FE4");
        assert_eq!(format_rgb([47, 111, 228]), "47, 111, 228");
    }

    #[test]
    fn zoomed_editor_image_pixels_match_captured_source_exactly() {
        // Render an editor view at 100% actual zoom and verify picking reads the exact RGB.
        let mut src = Bgra8Image::new_zeroed(120, 80).unwrap();
        for y in 0..80u32 {
            for x in 0..120u32 {
                let i = ((y * 120 + x) * 4) as usize;
                let rgb = if x == 60 && y == 40 {
                    [0x2f, 0x6f, 0xe4]
                } else {
                    [0x10, 0x20, 0x30]
                };
                src.pixels_mut()[i..i + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
            }
        }
        let surface = Surface::new(120, 80).unwrap();
        surface.image(Area::new(0, 0, 120, 80), &src);
        let captured = surface.pixels();
        let desktop = FrozenDesktop {
            displays: vec![FrozenDisplay {
                bounds: Rect::new(0, 0, 120, 80),
                dpi: 96,
                image: captured,
            }],
        };
        assert_eq!(desktop.sample(60, 40), Some([0x2f, 0x6f, 0xe4]));
        assert_eq!(desktop.sample(59, 40), Some([0x10, 0x20, 0x30]));
    }

    #[test]
    fn magnifier_places_circle_near_upper_right_and_never_covers_pointer() {
        let display = Rect::new(-1920, 0, 1920, 1080);
        for dpi in [96, 120, 144, 168, 192] {
            let d = |n| scaled(n, dpi);
            let m = magnifier_metrics_for_text_w(dpi, d(96));
            // Label sits directly below circle, centered, gap 8 logical px.
            assert_eq!(m.card.y - (m.lens_cy + m.outer_r).ceil() as i32, d(8));
            assert!(((m.card.x + m.card.w / 2) as f32 - m.lens_cx).abs() <= 1.0);

            // Center: upper right of pointer with circle edge 20 logical px from pointer.
            let ptr = (-960, 540);
            let (sx, sy) = magnifier_position(ptr, m, display, dpi);
            let cx = sx as f32 + m.lens_cx;
            let cy = sy as f32 + m.lens_cy;
            assert!(cx > ptr.0 as f32 && cy < ptr.1 as f32);
            let edge_dist = (cx - ptr.0 as f32).hypot(cy - ptr.1 as f32) - m.outer_r;
            assert!(
                (edge_dist - d(20) as f32).abs() <= 1.5,
                "dpi={dpi} edge_dist={edge_dist} expected={}",
                d(20)
            );

            // All 4 edges and all 4 corners: stays inside display and never covers the pointer.
            for p in [
                (-5, 540),     // right edge
                (-1915, 540),  // left edge
                (-960, 5),     // top edge
                (-960, 1075),  // bottom edge
                (-1918, 2),    // top-left corner
                (-2, 2),       // top-right corner
                (-1918, 1076), // bottom-left corner
                (-4, 1076),    // bottom-right corner
            ] {
                let (x, y) = magnifier_position(p, m, display, dpi);
                assert!(
                    x >= display.x
                        && y >= display.y
                        && x + m.w <= display.right()
                        && y + m.h <= display.bottom(),
                    "dpi={dpi} p={p:?} out of bounds: ({x},{y}) size=({},{})",
                    m.w,
                    m.h
                );
                let lcx = x as f32 + m.lens_cx;
                let lcy = y as f32 + m.lens_cy;
                let dist = (p.0 as f32 - lcx).hypot(p.1 as f32 - lcy);
                assert!(
                    dist >= m.outer_r + d(10) as f32,
                    "dpi={dpi} p={p:?} circle covers pointer: dist={dist} outer_r={}",
                    m.outer_r
                );
                let card_rect = Area::new(x + m.card.x, y + m.card.y, m.card.w, m.card.h);
                assert!(
                    !card_rect.inset(-d(10)).contains(p),
                    "dpi={dpi} p={p:?} label covers pointer: card={card_rect:?}"
                );
            }
        }
    }

    #[test]
    fn keys_arrow_shift_enter_esc_right_click_space_twice_and_fake_clipboard() {
        let disp = make_solid_display(Rect::new(0, 0, 200, 200), 96, |x, y| {
            [x as u8, y as u8, 200]
        });
        let mut clip = FakeClipboard::default();
        let mut session = PickerSession::new(
            FrozenDesktop {
                displays: vec![disp],
            },
            (50, 50),
        );

        // Arrow moves 1 px, Shift+Arrow moves 10 px.
        assert_eq!(
            session.step_key(PickKey::Right, false, &mut clip),
            PickAction::Moved((51, 50))
        );
        assert_eq!(
            session.step_key(PickKey::Down, true, &mut clip),
            PickAction::Moved((51, 60))
        );
        assert_eq!(
            session.step_key(PickKey::Left, true, &mut clip),
            PickAction::Moved((41, 60))
        );
        assert_eq!(
            session.step_key(PickKey::Up, false, &mut clip),
            PickAction::Moved((41, 59))
        );
        assert!(clip.writes.is_empty());

        // Space twice: hides editor, then shows editor again.
        assert_eq!(
            session.step_key(PickKey::Space, false, &mut clip),
            PickAction::ToggleEditor(true)
        );
        assert!(session.editor_hidden);
        assert_eq!(
            session.step_key(PickKey::Space, false, &mut clip),
            PickAction::ToggleEditor(false)
        );
        assert!(!session.editor_hidden);
        assert!(clip.writes.is_empty());

        // Enter picks color and writes uppercase HEX to fake clipboard at once.
        assert_eq!(
            session.step_key(PickKey::Enter, false, &mut clip),
            PickAction::Finished(PickOutcome::Picked {
                rgb: [41, 59, 200],
                copied: true,
            })
        );
        assert_eq!(clip.writes, vec!["#293BC8".to_owned()]);

        // Esc cancels with NO change of clipboard.
        let disp2 = make_solid_display(Rect::new(0, 0, 100, 100), 96, |_, _| [10, 20, 30]);
        let mut cancel_s = PickerSession::new(
            FrozenDesktop {
                displays: vec![disp2],
            },
            (10, 10),
        );
        let before = clip.writes.clone();
        assert_eq!(
            cancel_s.step_key(PickKey::Escape, false, &mut clip),
            PickAction::Finished(PickOutcome::Cancelled)
        );
        assert_eq!(clip.writes, before);

        // Right-click cancels with NO change of clipboard.
        let disp3 = make_solid_display(Rect::new(0, 0, 100, 100), 96, |_, _| [10, 20, 30]);
        let mut rc_s = PickerSession::new(
            FrozenDesktop {
                displays: vec![disp3],
            },
            (10, 10),
        );
        assert_eq!(rc_s.step_cancel(), PickOutcome::Cancelled);
        assert_eq!(clip.writes, before);
    }

    #[test]
    fn color_panel_starts_with_hex_copied_labels_aligned_and_reverts_after_1500_ms() {
        let mut clip = FakeClipboard::default();
        let t0 = Instant::now();
        let mut panel = ColorPanel::new_at([47, 111, 228], true, t0);

        // Immediately after a pick, HEX is already on the clipboard and shows "Copied" for 1.5 s.
        assert_eq!(panel.label(PanelButton::CopyHex, t0), "Copied");
        assert_eq!(
            panel.label(PanelButton::CopyHex, t0 + Duration::from_millis(1499)),
            "Copied"
        );
        assert_eq!(
            panel.label(PanelButton::CopyHex, t0 + COPIED_DURATION),
            "Copy"
        );
        assert_eq!(panel.label(PanelButton::CopyRgb, t0), "Copy");
        assert_eq!(panel.next_deadline(), Some(t0 + COPIED_DURATION));

        // Labels "HEX" and "RGB" share equal column width and aligned value left edges.
        let layout = ColorPanel::layout(Area::new(400, 16, 40, 40), 1080, 144);
        assert_eq!(layout.hex_label.w, layout.rgb_label.w);
        assert_eq!(layout.hex_label.x, layout.rgb_label.x);
        assert_eq!(layout.hex_text.x, layout.rgb_text.x);
        assert!(layout.hex_text.x > layout.hex_label.right());

        // Clicking Copy on RGB copies formatted RGB and shows "Copied" for 1.5 s independently.
        let t1 = t0 + Duration::from_millis(200);
        panel.copy(PanelButton::CopyRgb, t1, &mut clip).unwrap();
        assert_eq!(clip.writes, vec!["47, 111, 228".to_owned()]);
        assert_eq!(panel.label(PanelButton::CopyRgb, t1), "Copied");
        assert!(panel.expire(t0 + COPIED_DURATION));
        assert_eq!(
            panel.label(PanelButton::CopyHex, t0 + COPIED_DURATION),
            "Copy"
        );
        assert_eq!(
            panel.label(PanelButton::CopyRgb, t0 + COPIED_DURATION),
            "Copied"
        );
        assert!(panel.expire(t1 + COPIED_DURATION));
        assert_eq!(
            panel.label(PanelButton::CopyRgb, t1 + COPIED_DURATION),
            "Copy"
        );
        assert_eq!(panel.next_deadline(), None);

        // Clicking Copy on HEX again copies uppercase HEX and shows "Copied" for 1.5 s.
        let t2 = t1 + COPIED_DURATION;
        panel.copy(PanelButton::CopyHex, t2, &mut clip).unwrap();
        assert_eq!(
            clip.writes,
            vec!["47, 111, 228".to_owned(), "#2F6FE4".to_owned()]
        );
        assert_eq!(panel.label(PanelButton::CopyHex, t2), "Copied");
        assert!(panel.expire(t2 + COPIED_DURATION));
        assert_eq!(
            panel.label(PanelButton::CopyHex, t2 + COPIED_DURATION),
            "Copy"
        );

        // Adaptive grid color: dark on light pixels, light on dark pixels.
        assert_eq!(adaptive_grid_color([255, 255, 255]), 0xd9d9d9);
        assert_eq!(adaptive_grid_color([0, 0, 0]), 0x262626);
    }

    #[test]
    fn editor_i_key_respects_typing_and_pick_preserves_doc_undo_and_draw_color() {
        use crate::{
            history::files::Key,
            library::editor::{Doc, Editor},
        };
        let key = Key {
            ticks: 1,
            width: 200,
            height: 150,
        };
        let mut ed = Editor::new(key, Doc::default());
        let style_before = ed.style;
        let doc_before = ed.changes.doc.clone();

        // While typing text, I is consumed by the typing guard and does not trigger the eyedropper.
        ed.typing = true;
        assert!(ed.key(VK_I, false));
        assert!(!ed.pick_requested);

        // When not typing, I requests the eyedropper and leaves doc/undo/style intact.
        ed.typing = false;
        assert!(ed.key(VK_I, false));
        assert!(ed.pick_requested);
        ed.pick_requested = false;

        // Applying a picked color stores last_picked and opens the panel without mutating edits or style.
        ed.last_picked = Some([0x2f, 0x6f, 0xe4]);
        ed.color_panel = Some(ColorPanel::new([0x2f, 0x6f, 0xe4], true));
        assert_eq!(ed.last_picked, Some([0x2f, 0x6f, 0xe4]));
        assert_eq!(ed.style, style_before);
        assert_eq!(ed.changes.doc, doc_before);
        assert!(ed.changes.undo.is_empty());
        assert!(ed.changes.redo.is_empty());

        // Esc closes the color panel.
        assert!(ed.key(VK_ESCAPE, false));
        assert!(ed.color_panel.is_none());
        assert_eq!(ed.last_picked, Some([0x2f, 0x6f, 0xe4]));
    }

    #[test]
    fn saved_window_state_uses_show_window_and_skips_restore_on_drop() {
        unsafe {
            let class = WNDCLASSW {
                hInstance: GetModuleHandleW(None).unwrap().into(),
                lpszClassName: w!("ScreenzSavedStateTest"),
                lpfnWndProc: Some(mag_proc),
                ..Default::default()
            };
            let _ = RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.lpszClassName,
                None,
                WS_POPUP,
                -31000,
                -31000,
                200,
                160,
                None,
                None,
                Some(class.hInstance),
                None,
            )
            .unwrap();
            let cloak = 1i32;
            windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWA_CLOAK,
                (&raw const cloak).cast(),
                4,
            )
            .unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            let mut before = RECT::default();
            GetWindowRect(hwnd, &mut before).unwrap();
            assert!(IsWindowVisible(hwnd).as_bool());

            // Going out of scope while hidden must NOT restore/show the window (safe on app quit).
            {
                let mut saved = SavedWindowState::capture(hwnd).unwrap();
                saved.set_hidden(true);
                assert!(!IsWindowVisible(hwnd).as_bool());
                saved.set_hidden(false);
                assert!(IsWindowVisible(hwnd).as_bool());
                let mut after = RECT::default();
                GetWindowRect(hwnd, &mut after).unwrap();
                assert_eq!(before, after);
                saved.set_hidden(true);
            }
            assert!(!IsWindowVisible(hwnd).as_bool());
            let _ = DestroyWindow(hwnd);
        }
    }

    struct FailingClipboard;
    impl TextClipboard for FailingClipboard {
        fn write_text(&mut self, _text: &str) -> Result<()> {
            Err("clipboard busy".into())
        }
    }

    #[test]
    fn color_panel_shows_copied_only_when_clipboard_write_succeeds() {
        let disp = make_solid_display(Rect::new(0, 0, 20, 20), 96, |_, _| [47, 111, 228]);
        let mut session = PickerSession::new(
            FrozenDesktop {
                displays: vec![disp],
            },
            (10, 10),
        );
        let t0 = Instant::now();

        // Failed clipboard write -> PickOutcome records copied=false and panel shows "Copy".
        let mut fail_clip = FailingClipboard;
        let out_fail = session.step_pick(&mut fail_clip);
        assert_eq!(
            out_fail,
            PickOutcome::Picked {
                rgb: [47, 111, 228],
                copied: false,
            }
        );
        let PickOutcome::Picked { rgb, copied } = out_fail else {
            unreachable!()
        };
        let panel_fail = ColorPanel::new_at(rgb, copied, t0);
        assert_eq!(panel_fail.label(PanelButton::CopyHex, t0), "Copy");
        assert_eq!(panel_fail.label(PanelButton::CopyRgb, t0), "Copy");
        assert_eq!(panel_fail.next_deadline(), None);

        // Successful clipboard write -> PickOutcome records copied=true and panel shows "Copied".
        let mut ok_clip = FakeClipboard::default();
        let out_ok = session.step_pick(&mut ok_clip);
        assert_eq!(
            out_ok,
            PickOutcome::Picked {
                rgb: [47, 111, 228],
                copied: true,
            }
        );
        let PickOutcome::Picked { rgb, copied } = out_ok else {
            unreachable!()
        };
        let panel_ok = ColorPanel::new_at(rgb, copied, t0);
        assert_eq!(panel_ok.label(PanelButton::CopyHex, t0), "Copied");
        assert_eq!(panel_ok.label(PanelButton::CopyRgb, t0), "Copy");
        assert_eq!(panel_ok.next_deadline(), Some(t0 + COPIED_DURATION));
    }

    #[test]
    fn eyedropper_ignores_repeated_keys_and_initially_held_enter_or_space() {
        // Repeated Enter, Space, and Escape (lParam bit 30 set) are ignored during picking.
        let mut f = KeyFilter::new(false, false);
        for vk in [VK_RETURN, VK_SPACE, VK_ESCAPE] {
            assert_eq!(f.on_key_down(vk, 1 << 30), None);
        }
        // Repeated arrow keys (held arrow, with or without Shift) move again and again.
        assert_eq!(f.on_key_down(VK_LEFT, 1 << 30), Some(PickKey::Left));
        assert_eq!(f.on_key_down(VK_RIGHT, 1 << 30), Some(PickKey::Right));
        assert_eq!(f.on_key_down(VK_UP, 1 << 30), Some(PickKey::Up));
        assert_eq!(f.on_key_down(VK_DOWN, 1 << 30), Some(PickKey::Down));
        assert_eq!(f.on_key_down(VK_RETURN, 0), Some(PickKey::Enter));
        assert_eq!(f.on_key_down(VK_SPACE, 0), Some(PickKey::Space));

        // Enter held at start of eyedropper must not pick a color until released.
        let mut held_enter = KeyFilter::new(true, false);
        assert_eq!(held_enter.on_key_down(VK_RETURN, 0), None);
        assert_eq!(held_enter.on_key_down(VK_RETURN, 1 << 30), None);
        held_enter.on_key_up(VK_RETURN);
        assert_eq!(held_enter.on_key_down(VK_RETURN, 0), Some(PickKey::Enter));

        // Space held at start of eyedropper must not toggle editor until released.
        let mut held_space = KeyFilter::new(false, true);
        assert_eq!(held_space.on_key_down(VK_SPACE, 0), None);
        assert_eq!(held_space.on_key_down(VK_SPACE, 1 << 30), None);
        held_space.on_key_up(VK_SPACE);
        assert_eq!(held_space.on_key_down(VK_SPACE, 0), Some(PickKey::Space));

        // If Enter or Space was released before the key window got focus (no WM_KEYUP arrived),
        // sync_held clears the held flag when GetAsyncKeyState shows the key is up.
        let mut missed_up = KeyFilter::new(true, true);
        missed_up.sync_held(false, true);
        assert_eq!(missed_up.on_key_down(VK_RETURN, 0), Some(PickKey::Enter));
        assert_eq!(missed_up.on_key_down(VK_SPACE, 0), None);
        missed_up.sync_held(false, false);
        assert_eq!(missed_up.on_key_down(VK_SPACE, 0), Some(PickKey::Space));

        // Real KeyWindow ignores repeated Enter/Space, allows repeated arrows, and accepts fresh Enter.
        let kw = KeyWindow::new().unwrap();
        unsafe {
            SendMessageW(
                kw.hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_RETURN.0 as usize)),
                Some(LPARAM(1 << 30)),
            );
            SendMessageW(
                kw.hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_SPACE.0 as usize)),
                Some(LPARAM(1 << 30)),
            );
            SendMessageW(
                kw.hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_RIGHT.0 as usize)),
                Some(LPARAM(1 << 30)),
            );
        }
        assert_eq!(kw.poll().map(|(k, _)| k), Some(PickKey::Right));
        assert_eq!(kw.poll(), None);
        unsafe {
            SendMessageW(
                kw.hwnd,
                WM_KEYDOWN,
                Some(WPARAM(VK_RETURN.0 as usize)),
                Some(LPARAM(0)),
            );
        }
        assert_eq!(kw.poll().map(|(k, _)| k), Some(PickKey::Enter));
    }
}

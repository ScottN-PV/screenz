use super::editor::bar::Bar;
use super::{
    View,
    layout::{Action, Area},
};
use crate::{
    Result,
    shapes::{self, Clip, Icon},
};
use screenz_core::Bgra8Image;
use std::cell::{Cell, RefCell};
use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*},
    core::w,
};

pub const BG: u32 = 0x0f2238;
pub const CARD: u32 = 0x1c344e;
pub const CARD_HOVER: u32 = 0x2a4563;
pub const CARD_PRESS: u32 = 0x162b42;
pub const WHITE: u32 = 0xf2f7ff;
pub const DIM: u32 = 0xa1b6cd;
pub const DISABLED_INK: u32 = 0x90a6bd;
pub const BLUE: u32 = 0x2460cf;
pub const BLUE_HOVER: u32 = 0x2b6ce0;
pub const BLUE_PRESS: u32 = 0x1d4fa8;
pub const FOCUS_RING: u32 = 0x7fb8ff;
const TEAL: u32 = 0x5cbcde;
const MAT: u32 = 0x0a192a;

pub(crate) fn has_meaningful_alpha(img: &Bgra8Image) -> bool {
    img.has_meaningful_alpha()
}

fn rgb(c: u32) -> COLORREF {
    COLORREF(c.swap_bytes() >> 8)
}
fn bitmap_info(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

pub struct Surface {
    pub dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pub w: i32,
    pub h: i32,
    last_drag: Option<(super::Key, super::editor::Map, Area)>,
    pub(super) damage: Option<Area>,
    pub(super) header_damage: Option<Area>,
    pub(crate) icon_masks: std::collections::HashMap<(Icon, i32, u32), Vec<u8>>,
    fonts: std::collections::HashMap<(i32, i32), HFONT>,
    clips: RefCell<Vec<(i32, Area, Option<Area>)>>,
    gdi_dirty: Cell<bool>,
    bits: *mut u8,
    annotation: bool,
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
            for f in self.fonts.values() {
                let _ = DeleteObject((*f).into());
            }
        }
    }
}
impl Surface {
    pub fn new(w: i32, h: i32) -> Result<Self> {
        if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 100_000_000 {
            return Err("invalid history surface".into());
        }
        unsafe {
            let mut bits = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(None, &bitmap_info(w, h), DIB_RGB_COLORS, &mut bits, None, 0)?;
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                let _ = DeleteObject(bitmap.into());
                return Err("history DC".into());
            }
            let previous = SelectObject(dc, bitmap.into());
            if previous.is_invalid() {
                let _ = DeleteDC(dc);
                let _ = DeleteObject(bitmap.into());
                return Err("history bitmap".into());
            }
            SelectObject(dc, GetStockObject(NULL_PEN));
            SelectObject(dc, GetStockObject(DC_BRUSH));
            SetBkMode(dc, TRANSPARENT);
            SetStretchBltMode(dc, HALFTONE);
            Ok(Self {
                dc,
                bitmap,
                previous,
                w,
                h,
                fonts: Default::default(),
                last_drag: None,
                damage: None,
                header_damage: None,
                icon_masks: Default::default(),
                clips: RefCell::new(Vec::new()),
                gdi_dirty: Cell::new(false),
                bits: bits.cast(),
                annotation: false,
            })
        }
    }

    #[inline]
    fn flush_gdi(&self) {
        if self.gdi_dirty.replace(false) {
            let _ = unsafe { GdiFlush() };
        }
    }

    #[inline]
    pub(crate) fn mark_gdi_dirty(&self) {
        self.gdi_dirty.set(true);
    }

    #[inline]
    fn current_clip(&self) -> Clip {
        self.clips.borrow().last().map_or_else(
            || Clip::full(self.w, self.h),
            |&(_, rect, exclude)| Clip { rect, exclude },
        )
    }

    #[inline]
    fn with_pixels(&self, f: impl FnOnce(&mut [u8])) {
        self.flush_gdi();
        let buf =
            unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize) };
        f(buf);
    }

    #[cfg(test)]
    pub fn pixels(&self) -> Bgra8Image {
        self.snapshot().unwrap()
    }
    pub fn snapshot(&self) -> Result<Bgra8Image> {
        unsafe {
            self.flush_gdi();
            let data =
                std::slice::from_raw_parts(self.bits, (self.w * self.h * 4) as usize).to_vec();
            Ok(Bgra8Image::from_vec(
                self.w as u32,
                self.h as u32,
                self.w as u32 * 4,
                data,
            )?)
        }
    }

    /// Fill a rectangle or smooth rounded rectangle using the shared 256-level SDF routine.
    pub fn fill(&self, r: Area, c: u32, rad: i32) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let clip = self.current_clip();
        self.with_pixels(|buf| {
            shapes::fill_rounded_rect(buf, self.w, self.h, clip, r, c, rad.max(0) as f32);
        });
    }

    pub fn stroke_rect(&self, r: Area, c: u32, rad: f32, width: f32) {
        if r.w <= 0 || r.h <= 0 || width <= 0.0 {
            return;
        }
        let clip = self.current_clip();
        self.with_pixels(|buf| {
            shapes::stroke_rounded_rect(buf, self.w, self.h, clip, r, c, rad.max(0.0), width);
        });
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: u32) {
        let clip = self.current_clip();
        self.with_pixels(|buf| {
            shapes::fill_circle(buf, self.w, self.h, clip, cx, cy, radius, c);
        });
    }

    pub fn stroke_ring(&self, cx: f32, cy: f32, outer_r: f32, line_w: f32, c: u32) {
        let clip = self.current_clip();
        self.with_pixels(|buf| {
            shapes::stroke_ring(buf, self.w, self.h, clip, cx, cy, outer_r, line_w, c);
        });
    }

    pub fn fill_arrow(&self, a: (f32, f32), b: (f32, f32), stroke: f32, c: u32) {
        let clip = self.current_clip();
        self.with_pixels(|buf| {
            shapes::fill_arrow(buf, self.w, self.h, clip, a.0, a.1, b.0, b.1, stroke, c);
        });
    }

    pub fn soft_shadow(&self, r: Area, rad: f32, spread: f32, max_alpha: f32) {
        let clip = self.current_clip();
        self.with_pixels(|buf| {
            shapes::soft_shadow(buf, self.w, self.h, clip, r, rad, spread, max_alpha);
        });
    }

    pub fn mask_rounded(&self, r: Area, bg: u32, rad: f32) {
        let clip = self.current_clip();
        self.with_pixels(|buf| {
            shapes::mask_rounded_corners(buf, self.w, self.h, clip, r, bg, rad);
        });
    }

    pub fn apply_rounded_alpha(&self, r: Area, rad: f32, border: Option<(u32, f32)>) {
        self.with_pixels(|buf| {
            shapes::apply_rounded_alpha(buf, self.w, self.h, r, rad, border);
        });
    }

    pub fn apply_premul_raw(&self, raw: &[u8]) {
        self.with_pixels(|buf| {
            let n = buf.len().min(raw.len());
            buf[..n].copy_from_slice(&raw[..n]);
        });
    }

    /// Darken all RGB channels in the surface by `fraction` (e.g., `0.08` for 8 % darker).
    pub fn darken(&self, fraction: f32) {
        let keep = ((1.0 - fraction.clamp(0.0, 1.0)) * 255.0).round() as u32;
        self.with_pixels(|buf| {
            for p in buf.as_chunks_mut::<4>().0 {
                p[0] = ((u32::from(p[0]) * keep + 127) / 255) as u8;
                p[1] = ((u32::from(p[1]) * keep + 127) / 255) as u8;
                p[2] = ((u32::from(p[2]) * keep + 127) / 255) as u8;
            }
        });
    }

    pub fn focus_ring(&self, r: Area, rad: i32, dpi: u32) {
        let w = crate::geometry::scaled(2, dpi).max(2) as f32;
        self.stroke_rect(r, FOCUS_RING, rad.max(0) as f32, w);
    }

    pub fn icon(&mut self, area: Area, icon: Icon, size_px: i32, dpi: u32, fg: u32) {
        if size_px <= 0 {
            return;
        }
        if self.icon_masks.len() > 160 {
            self.icon_masks.clear();
        }
        let clip = self.current_clip();
        self.flush_gdi();
        let key = (icon, size_px, dpi);
        let mask = self
            .icon_masks
            .entry(key)
            .or_insert_with(|| shapes::rasterize_icon(icon, size_px, dpi))
            .as_slice();
        let buf =
            unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize) };
        shapes::composite_mask(buf, self.w, self.h, clip, area, mask, size_px, fg);
    }

    pub fn label(w: i32, h: i32) -> Result<Self> {
        let mut surface = Self::new(w, h)?;
        surface.annotation = true;
        Ok(surface)
    }

    fn font(&mut self, height: i32, weight: i32) -> HFONT {
        unsafe {
            *self.fonts.entry((height, weight)).or_insert_with(|| {
                let create = |face| {
                    CreateFontW(
                        -height,
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_DEFAULT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        CLEARTYPE_QUALITY,
                        0,
                        face,
                    )
                };
                let f = create(if self.annotation {
                    w!("Segoe UI")
                } else {
                    w!("Segoe UI Variable Text")
                });
                if f.is_invalid() {
                    create(w!("Segoe UI"))
                } else {
                    f
                }
            })
        }
    }
    fn text_flags(&self, align: DRAW_TEXT_FORMAT) -> DRAW_TEXT_FORMAT {
        let flags = align | DT_SINGLELINE | DT_NOPREFIX;
        if self.annotation {
            flags
        } else {
            flags | DT_VCENTER | DT_END_ELLIPSIS
        }
    }
    pub(crate) fn extent(&mut self, text: &str, height: i32, weight: i32) -> Result<(i32, i32)> {
        if text.is_empty() {
            return self.extent(" ", height, weight).map(|(_, h)| (0, h));
        }
        let font = self.font(height, weight);
        if font.is_invalid() {
            return Err("font unavailable".into());
        }
        let mut rect = RECT::default();
        let mut wide = text.encode_utf16().collect::<Vec<_>>();
        unsafe {
            let old = SelectObject(self.dc, font.into());
            if old.is_invalid() {
                return Err("cannot select font".into());
            }
            let h = DrawTextW(
                self.dc,
                &mut wide,
                &mut rect,
                DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
            );
            SelectObject(self.dc, old);
            if h <= 0 {
                return Err("cannot measure text".into());
            }
        }
        Ok((rect.right - rect.left, rect.bottom - rect.top))
    }
    pub fn measure_text(&mut self, text: &str, height: i32, weight: i32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        unsafe {
            let font = self.font(height, weight);
            let old = SelectObject(self.dc, font.into());
            let mut rect = RECT::default();
            DrawTextW(
                self.dc,
                &mut text.encode_utf16().collect::<Vec<_>>(),
                &mut rect,
                DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT,
            );
            SelectObject(self.dc, old);
            (rect.right - rect.left).max(0)
        }
    }

    pub fn text(
        &mut self,
        r: Area,
        text: &str,
        height: i32,
        color: u32,
        weight: i32,
        align: DRAW_TEXT_FORMAT,
    ) {
        if text.is_empty() || r.w <= 0 || r.h <= 0 {
            return;
        }
        unsafe {
            let font = self.font(height, weight);
            let old = SelectObject(self.dc, font.into());
            SetTextColor(self.dc, rgb(color));
            let mut rect = RECT {
                left: r.x,
                top: r.y,
                right: r.right(),
                bottom: r.bottom(),
            };
            DrawTextW(
                self.dc,
                &mut text.encode_utf16().collect::<Vec<_>>(),
                &mut rect,
                self.text_flags(align),
            );
            SelectObject(self.dc, old);
            self.gdi_dirty.set(true);
        }
    }
    pub fn image(&self, r: Area, img: &Bgra8Image) {
        if img.pixels().is_empty() || r.w <= 0 || r.h <= 0 {
            return;
        }
        if has_meaningful_alpha(img) {
            self.blend_straight_bgra(r, img);
            return;
        }
        let (w, h) = (img.width() as i32, img.height() as i32);
        unsafe {
            if r.w == w && r.h == h {
                SetDIBitsToDevice(
                    self.dc,
                    r.x,
                    r.y,
                    w as u32,
                    h as u32,
                    0,
                    0,
                    0,
                    h as u32,
                    img.pixels().as_ptr().cast(),
                    &bitmap_info(w, h),
                    DIB_RGB_COLORS,
                );
            } else {
                StretchDIBits(
                    self.dc,
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    0,
                    0,
                    w,
                    h,
                    Some(img.pixels().as_ptr().cast()),
                    &bitmap_info(w, h),
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
            }
            self.gdi_dirty.set(true);
        }
    }

    fn blend_straight_bgra(&self, r: Area, img: &Bgra8Image) {
        let clip = self.current_clip();
        let Some(vis) = super::editor::intersect(r, clip.rect) else {
            return;
        };
        let (src_w, src_h) = (img.width() as i32, img.height() as i32);
        if src_w <= 0 || src_h <= 0 {
            return;
        }
        let one_to_one = r.w == src_w && r.h == src_h;
        let sample = |index: i32, src: i32, dst: i32| -> (usize, usize, u32) {
            let pos = (((2 * i64::from(index) + 1) * i64::from(src) * 128 / i64::from(dst)) - 128)
                .clamp(0, i64::from(src - 1) * 256);
            let lo = (pos / 256) as usize;
            (lo, (lo + 1).min(src as usize - 1), (pos as u32) & 255)
        };
        let xmap: Vec<(usize, usize, u32)> = if one_to_one {
            Vec::new()
        } else {
            (vis.x..vis.right())
                .map(|dx| sample(dx - r.x, src_w, r.w))
                .collect()
        };

        self.with_pixels(|dst| {
            for py in vis.y..vis.bottom() {
                if py < 0 || py >= self.h {
                    continue;
                }
                if one_to_one {
                    let sy = (py - r.y) as u32;
                    let srow = img.row(sy).as_chunks::<4>().0;
                    for px in vis.x..vis.right() {
                        if px < 0
                            || px >= self.w
                            || clip.exclude.is_some_and(|e| e.contains((px, py)))
                        {
                            continue;
                        }
                        let sx = (px - r.x) as usize;
                        let sp = srow[sx];
                        let a = u32::from(sp[3]);
                        if a == 0 {
                            continue;
                        }
                        let di = ((py * self.w + px) * 4) as usize;
                        if a == 255 {
                            dst[di] = sp[0];
                            dst[di + 1] = sp[1];
                            dst[di + 2] = sp[2];
                            dst[di + 3] = 255;
                        } else {
                            let inv = 255 - a;
                            for c in 0..3 {
                                dst[di + c] =
                                    ((u32::from(sp[c]) * a + u32::from(dst[di + c]) * inv + 127)
                                        / 255) as u8;
                            }
                            dst[di + 3] = 255;
                        }
                    }
                } else {
                    let (y0, y1, fy) = sample(py - r.y, src_h, r.h);
                    let row0 = img.row(y0 as u32).as_chunks::<4>().0;
                    let row1 = img.row(y1 as u32).as_chunks::<4>().0;
                    let wy0 = 256 - fy;
                    for (i, px) in (vis.x..vis.right()).enumerate() {
                        if px < 0
                            || px >= self.w
                            || clip.exclude.is_some_and(|e| e.contains((px, py)))
                        {
                            continue;
                        }
                        let (x0, x1, fx) = xmap[i];
                        let wx0 = 256 - fx;
                        let p00 = row0[x0];
                        let p10 = row0[x1];
                        let p01 = row1[x0];
                        let p11 = row1[x1];
                        let w00 = wx0 * wy0;
                        let w10 = fx * wy0;
                        let w01 = wx0 * fy;
                        let w11 = fx * fy;
                        let a00 = u32::from(p00[3]);
                        let a10 = u32::from(p10[3]);
                        let a01 = u32::from(p01[3]);
                        let a11 = u32::from(p11[3]);
                        // Premultiplied bilinear interpolation prevents dark halos around
                        // transparent window corners.
                        let alpha = (a00 * w00 + a10 * w10 + a01 * w01 + a11 * w11 + 32768) >> 16;
                        if alpha == 0 {
                            continue;
                        }
                        let di = ((py * self.w + px) * 4) as usize;
                        let inv = 255 - alpha;
                        for c in 0..3 {
                            let premul = ((u64::from(p00[c]) * u64::from(a00) * u64::from(w00)
                                + u64::from(p10[c]) * u64::from(a10) * u64::from(w10)
                                + u64::from(p01[c]) * u64::from(a01) * u64::from(w01)
                                + u64::from(p11[c]) * u64::from(a11) * u64::from(w11)
                                + 32768)
                                >> 16) as u32;
                            let blended = (premul + u32::from(dst[di + c]) * inv + 127) / 255;
                            dst[di + c] = blended.min(255) as u8;
                        }
                        dst[di + 3] = 255;
                    }
                }
            }
        });
    }
    pub(crate) fn blit_from(&self, src: &Surface, r: Area, src_x: i32, src_y: i32) -> Result<()> {
        src.flush_gdi();
        unsafe {
            BitBlt(
                self.dc,
                r.x,
                r.y,
                r.w,
                r.h,
                Some(src.dc),
                src_x,
                src_y,
                SRCCOPY,
            )?;
        }
        self.gdi_dirty.set(true);
        Ok(())
    }
    pub fn composite_premul(&self, dst_x: i32, dst_y: i32, src_w: i32, src_h: i32, bgra: &[u8]) {
        if src_w <= 0 || src_h <= 0 || bgra.len() < (src_w * src_h * 4) as usize {
            return;
        }
        self.with_pixels(|dst| {
            for y in 0..src_h {
                let py = dst_y + y;
                if py < 0 || py >= self.h {
                    continue;
                }
                for x in 0..src_w {
                    let px = dst_x + x;
                    if px < 0 || px >= self.w {
                        continue;
                    }
                    let si = ((y * src_w + x) * 4) as usize;
                    let a = bgra[si + 3];
                    if a == 0 {
                        continue;
                    }
                    let di = ((py * self.w + px) * 4) as usize;
                    let inv = 255 - u32::from(a);
                    for c in 0..3 {
                        dst[di + c] = bgra[si + c]
                            .saturating_add(((u32::from(dst[di + c]) * inv + 127) / 255) as u8);
                    }
                    dst[di + 3] = 255;
                }
            }
        });
    }
    pub(crate) fn clip(&self, r: Area) -> i32 {
        unsafe {
            let state = SaveDC(self.dc);
            IntersectClipRect(self.dc, r.x, r.y, r.right(), r.bottom());
            let prev = self.current_clip();
            let intersected =
                super::editor::intersect(prev.rect, r).unwrap_or_else(|| Area::new(0, 0, 0, 0));
            self.clips
                .borrow_mut()
                .push((state, intersected, prev.exclude));
            state
        }
    }
    pub(super) fn exclude_clip(&self, r: Area) {
        unsafe {
            ExcludeClipRect(self.dc, r.x, r.y, r.right(), r.bottom());
        }
        if let Some(top) = self.clips.borrow_mut().last_mut() {
            top.2 = Some(r);
        }
    }
    pub(crate) fn restore(&self, state: i32) {
        unsafe {
            let _ = RestoreDC(self.dc, state);
        }
        let mut stack = self.clips.borrow_mut();
        while let Some(&(s, _, _)) = stack.last() {
            stack.pop();
            if s == state {
                break;
            }
        }
    }

    fn paint_scrollbars(&self, v: &View) {
        let dpi = v.grid.dpi.max(96);
        let (vert, horiz) = v.scrollbars();
        for bar in [vert, horiz].into_iter().flatten() {
            let drag = v.scroll_drag.is_some_and(|d| d.axis == bar.axis);
            let hover = v.scroll_hover == Some(bar.axis);
            let active = drag || hover;
            self.fill(
                bar.thumb_visual(active, dpi),
                super::scrollbar::color(hover, drag),
                super::scrollbar::radius(active, dpi),
            );
        }
    }

    fn paint_canvas_shadow(&self, area: Area, target: Area, dpi: u32) {
        if let Some(vis) = super::editor::intersect(target, area) {
            let spread = crate::geometry::scaled(12, dpi).max(6) as f32;
            self.soft_shadow(vis, 0.0, spread, 0.42);
            self.stroke_rect(vis.inset(-1), 0x26415c, 0.0, 1.0);
        }
    }

    fn drag_preview(&mut self, v: &View) -> bool {
        let previous = self.last_drag.take();
        self.damage = None;
        self.header_damage = None;
        let (Some(e), Some(canvas), Some(img)) = (&v.editor, &v.canvas, v.full()) else {
            return false;
        };
        if !e.dragging() || v.notice.is_some() || e.hot.is_some() || e.popup {
            return false;
        }
        let Some(m) = e.active() else { return false };
        let area = v.canvas_area();
        let map = e.map(canvas, area);
        let stroke = (m.style.stroke() * map.target.w / map.image.w).max(1);
        let pad = v.grid.dp(10) + stroke * 5;
        let now = map.rect(m.rect()).inset(-pad);
        self.last_drag = Some((e.key, map, now));
        let Some((key, old_map, old)) = previous else {
            return false;
        };
        if old_map != map || key != e.key {
            return false;
        }
        let x = old.x.min(now.x);
        let y = old.y.min(now.y);
        let union = Area::new(
            x,
            y,
            old.right().max(now.right()) - x,
            old.bottom().max(now.bottom()) - y,
        );
        let Some(dirty) = super::editor::intersect(area, union) else {
            return false;
        };
        let clip = self.clip(dirty);
        if m.tool == super::Tool::Crop
            && let Some(still) = super::editor::intersect(old.inset(2 * pad), now.inset(2 * pad))
        {
            self.exclude_clip(still);
        }
        let covered_by_image = super::editor::intersect(map.target, area).is_some_and(|vis| {
            dirty.x >= vis.x
                && dirty.y >= vis.y
                && dirty.right() <= vis.right()
                && dirty.bottom() <= vis.bottom()
        });
        if !covered_by_image {
            self.fill(dirty, BG, 0);
            self.paint_canvas_shadow(area, map.target, v.grid.dpi);
        }
        let result = e.paint_canvas(self, &v.grid, map, area, img);
        self.restore(clip);
        if result.is_err() {
            self.last_drag = None;
            return false;
        }
        self.damage = Some(dirty);
        if e.tool == super::Tool::Crop {
            self.header_damage = Some(self.crop_header(v, e));
        }
        true
    }
    fn crop_header(&mut self, v: &View, e: &super::Editor) -> Area {
        let g = &v.grid;
        let d = |n| g.dp(n);
        let size = e.active().map_or_else(|| e.region(), |m| m.rect());
        let header = Area::new(d(76), d(12), Bar::new(g).info_width, d(46));
        self.fill(header, BG, 0);
        self.text(
            Area::new(header.x, header.y, header.w, d(26)),
            &format!("{} × {} px", size.w, size.h),
            d(16),
            WHITE,
            600,
            DT_LEFT,
        );
        self.text(
            Area::new(header.x, d(36), header.w, d(22)),
            "Enter apply  ·  Esc cancel",
            d(12),
            DIM,
            400,
            DT_LEFT,
        );
        header
    }
    pub(super) fn draw(&mut self, v: &View) {
        if self.drag_preview(v) {
            return;
        }
        let g = &v.grid;
        let dpi = g.dpi.max(96);
        let d = |n| g.dp(n);
        let a = Area::new;
        self.fill(a(0, 0, self.w, self.h), BG, 0);
        let single = v.canvas.is_some();
        if let Some(canvas) = &v.canvas {
            let area = v.canvas_area();
            let clip = self.clip(area);
            if let Some(image) = v.full() {
                let map = if let Some(e) = &v.editor {
                    let map = e.map(canvas, area);
                    self.paint_canvas_shadow(area, map.target, dpi);
                    if e.paint_canvas(self, g, map, area, image).is_err() {
                        self.text(area, "Cannot render edits", d(15), WHITE, 500, DT_CENTER);
                    }
                    map
                } else {
                    let target = canvas.target(area, image.width(), image.height());
                    self.paint_canvas_shadow(area, target, dpi);
                    self.image(target, image);
                    super::editor::Map {
                        image: a(0, 0, image.width() as i32, image.height() as i32),
                        target,
                    }
                };
                if v.search.enabled
                    && v.search.has_query()
                    && let Some(key) = g.key()
                    && !v.docs.get(&key).is_some_and(|d| d.damaged)
                    && let Some(img_vis) = super::editor::intersect(map.target, area)
                {
                    let live_edits = v.editor.as_ref().map(|e| &e.changes.doc);
                    let rects = v.search.match_rects(key, live_edits);
                    if !rects.is_empty() {
                        let mclip = self.clip(img_vis);
                        let pad = d(2).max(1);
                        let stroke_w = d(2).max(2) as f32;
                        let rad = d(3) as f32;
                        for wr in rects {
                            if super::editor::intersect(wr, map.image).is_some() {
                                let sr = map.rect(wr).inset(-pad);
                                self.stroke_rect(sr, 0xffb020, rad, stroke_w);
                            }
                        }
                        self.restore(mclip);
                    }
                }
            } else {
                self.text(
                    area,
                    if v.unavailable() {
                        "Image unavailable"
                    } else {
                        "Loading…"
                    },
                    d(15),
                    DIM,
                    400,
                    DT_CENTER,
                );
            }
            self.restore(clip);
            // Paint 100% view scrollbars outside the canvas clip in the 16 dp gutters.
            self.paint_scrollbars(v);
            if let Some(item) = g.items.get(g.selected) {
                if let Some(e) = v.editor.as_ref().filter(|e| e.tool == super::Tool::Crop) {
                    self.crop_header(v, e);
                } else {
                    let info = Bar::new(g).info_width;
                    let mut size = if let Some(e) = &v.editor
                        && !e.changes.doc.0.is_empty()
                    {
                        let r = e.changes.doc.region(super::editor::bounds(item.key));
                        format!("{} × {} px  ·  edited", r.w, r.h)
                    } else {
                        format!("{} px", item.size)
                    };
                    if let Some(tag) = v.search.picture_status_label(item.key) {
                        size.push_str("  ·  ");
                        size.push_str(tag);
                    }
                    self.text(
                        a(d(76), d(12), info, d(26)),
                        &format!("{}  ·  {}", item.date, item.time),
                        d(16),
                        WHITE,
                        600,
                        DT_LEFT,
                    );
                    self.text(
                        a(d(76), d(36), info, d(22)),
                        &size,
                        d(13),
                        DIM,
                        400,
                        DT_LEFT,
                    );
                }
                self.text(
                    a(
                        d(24),
                        self.h - d(52),
                        (self.w / 2 - d(160)).min(d(138)),
                        d(36),
                    ),
                    &format!("{} of {}", g.selected + 1, g.items.len()),
                    d(13),
                    DIM,
                    400,
                    DT_LEFT,
                );
            }
        } else {
            // Pass 1 (CPU-only, zero GdiFlush): header badges, dots, cards, previews, scrollbar.
            let badge = a(d(24), d(20), d(32), d(32));
            self.fill(badge, BLUE, d(8));
            self.icon(badge, Icon::History, d(20), dpi, WHITE);
            let count = a(d(160), d(24), d(54), d(24));
            self.fill(count, CARD, d(6));
            let install_btn = g.install_button();
            if let Some((area, _)) = &install_btn {
                let pressed = v.pressed == Some(Action::Install);
                let hover = v.button == Some(Action::Install);
                self.fill(
                    *area,
                    if pressed {
                        0xe09612
                    } else if hover {
                        0xffc048
                    } else {
                        0xffb020
                    },
                    d(8),
                );
                if v.focus == Some(Action::Install) {
                    self.focus_ring(*area, d(8), dpi);
                }
            }
            let gear = g.gear();
            let gear_bg = if v.pressed == Some(Action::Settings) {
                CARD_PRESS
            } else if v.button == Some(Action::Settings) {
                CARD_HOVER
            } else {
                CARD
            };
            self.fill(gear, gear_bg, d(8));
            if v.focus == Some(Action::Settings) {
                self.focus_ring(gear, d(8), dpi);
            }
            self.icon(gear, Icon::Settings, d(20), dpi, WHITE);

            if g.search_bar {
                let sbox = g.search_box();
                self.fill(sbox, MAT, d(8));
                self.stroke_rect(
                    sbox,
                    if v.search.focused {
                        FOCUS_RING
                    } else {
                        0x314d69
                    },
                    d(8) as f32,
                    if v.search.focused {
                        d(2).max(2) as f32
                    } else {
                        d(1).max(1) as f32
                    },
                );
                self.icon(
                    a(sbox.x + d(8), sbox.y, d(20), sbox.h),
                    Icon::Search,
                    d(15),
                    dpi,
                    if v.search.focused { WHITE } else { DIM },
                );
                if !v.search.query.is_empty() {
                    let clr = g.search_clear_box();
                    if v.search.clear_hover {
                        self.fill(clr, CARD_HOVER, d(5));
                    }
                    self.icon(
                        clr,
                        Icon::Clear,
                        d(12),
                        dpi,
                        if v.search.clear_hover { WHITE } else { DIM },
                    );
                }
                self.fill(a(0, d(119), self.w, 1), 0x243d56, 0);
            }

            let state = self.clip(g.viewport);
            for &(_, y) in &g.headings {
                let y = y - g.offset;
                if y + d(32) < g.viewport.y || y >= self.h {
                    continue;
                }
                let r_dot = d(7) as f32 * 0.5;
                self.fill_circle(
                    d(24) as f32 + r_dot,
                    (y + d(12)) as f32 + r_dot,
                    r_dot,
                    TEAL,
                );
            }
            let visible: Vec<(usize, Area)> = g.visible().collect();
            for &(i, r) in &visible {
                let c = if g.hover == Some(i) { 0x254460 } else { CARD };
                self.fill(r, c, d(12));
                if i == g.selected {
                    self.stroke_rect(r, BLUE, d(12) as f32, d(2).max(2) as f32);
                }
                let preview = a(r.x + d(8), r.y + d(8), r.w - d(16), r.h - d(46));
                self.fill(preview, MAT, d(6));
            }
            self.paint_scrollbars(v);

            // Pass 2 (GDI thumbnails batched together -> single GdiFlush before corner masks).
            for &(i, r) in &visible {
                let item = &g.items[i];
                if let Some(Some(img)) = v.thumbs.get(&item.key) {
                    let preview = a(r.x + d(8), r.y + d(8), r.w - d(16), r.h - d(46));
                    let dest = preview.fit(img.width(), img.height());
                    let saved = self.clip(preview);
                    self.image(dest, img);
                    self.restore(saved);
                }
            }

            // Pass 3 (CPU-only): smooth rounded corner masks + edit badges.
            for &(i, r) in &visible {
                let item = &g.items[i];
                let c = if g.hover == Some(i) { 0x254460 } else { CARD };
                let preview = a(r.x + d(8), r.y + d(8), r.w - d(16), r.h - d(46));
                if v.thumbs.get(&item.key).is_some_and(Option::is_some) {
                    self.mask_rounded(preview, c, d(6) as f32);
                }
                if v.docs
                    .get(&item.key)
                    .is_some_and(|data| !data.doc.0.is_empty())
                {
                    let tag = a(preview.right() - d(34), preview.y + d(6), d(28), d(28));
                    self.fill(tag, CARD, d(6));
                    self.icon(tag, Icon::Edit, d(16), dpi, WHITE);
                }
            }

            // Pass 4 (GDI text batched together): viewport text, then header text.
            if g.items.is_empty() {
                let empty_msg = if v.search.enabled && v.search.has_query() {
                    "No matching captures."
                } else {
                    &v.empty
                };
                self.text(g.viewport, empty_msg, d(16), DIM, 400, DT_CENTER);
            }
            for &(i, y) in &g.headings {
                let y = y - g.offset;
                if y + d(32) < g.viewport.y || y >= self.h {
                    continue;
                }
                self.text(
                    a(d(40), y, d(240), d(30)),
                    &g.items[i].date,
                    d(16),
                    WHITE,
                    600,
                    DT_LEFT,
                );
            }
            for &(i, r) in &visible {
                let item = &g.items[i];
                let preview = a(r.x + d(8), r.y + d(8), r.w - d(16), r.h - d(46));
                if matches!(v.thumbs.get(&item.key), Some(None)) {
                    self.text(preview, "Unavailable", d(13), DIM, 400, DT_CENTER);
                }
                let row = a(r.x + d(12), preview.bottom(), r.w - d(24), d(36));
                self.text(row, &item.time, d(13), WHITE, 600, DT_LEFT);
                self.text(row, &item.size, d(12), DIM, 400, DT_RIGHT);
            }
            self.restore(state);

            self.text(
                a(d(68), d(12), d(90), d(48)),
                "History",
                d(23),
                WHITE,
                600,
                DT_LEFT,
            );
            self.text(
                count,
                &g.items.len().to_string(),
                d(13),
                DIM,
                600,
                DT_CENTER,
            );
            if let Some((area, label)) = &install_btn {
                self.text(*area, label, d(13), BG, 600, DT_CENTER);
            }
            if g.search_bar {
                let sbox = g.search_box();
                let right_pad = if v.search.query.is_empty() {
                    d(10)
                } else {
                    d(32)
                };
                let tr = a(
                    sbox.x + d(32),
                    sbox.y,
                    (sbox.w - d(32) - right_pad).max(1),
                    sbox.h,
                );
                if v.search.query.is_empty() {
                    let placeholder = if tr.w < d(170) {
                        "Search text… (Ctrl+F)"
                    } else {
                        "Search text in captures… (Ctrl+F)"
                    };
                    self.text(tr, placeholder, d(13), 0x7b93ab, 400, DT_LEFT);
                    if v.search.focused {
                        let caret_h = d(16);
                        let caret_y = tr.y + (tr.h - caret_h) / 2;
                        self.fill(a(tr.x, caret_y, d(1).max(1), caret_h), WHITE, 0);
                    }
                } else {
                    let pos = v.search.cursor.min(v.search.query.len());
                    let prefix_w = self.measure_text(&v.search.query[..pos], d(13), 400);
                    let full_w = self.measure_text(&v.search.query, d(13), 400);
                    let scroll_x = if full_w <= tr.w {
                        0
                    } else {
                        (prefix_w - (tr.w - d(6)).max(1)).clamp(0, full_w - tr.w + d(4))
                    };
                    let tclip = self.clip(tr);
                    let draw_r = a(tr.x - scroll_x, tr.y, full_w.max(tr.w) + d(8), tr.h);
                    if v.search.focused && v.search.selected_all {
                        let sel_h = d(18);
                        self.fill(
                            a(draw_r.x, tr.y + (tr.h - sel_h) / 2, full_w.max(d(4)), sel_h),
                            0x26528c,
                            d(3),
                        );
                    }
                    self.text(draw_r, &v.search.query, d(13), WHITE, 400, DT_LEFT);
                    if v.search.focused && !v.search.selected_all {
                        let cx = (tr.x + prefix_w - scroll_x).clamp(tr.x, tr.right() - d(1).max(1));
                        let caret_h = d(16);
                        let caret_y = tr.y + (tr.h - caret_h) / 2;
                        self.fill(a(cx, caret_y, d(1).max(1), caret_h), WHITE, 0);
                    }
                    self.restore(tclip);
                }

                let mut info_x = sbox.right() + d(14);
                let info_right = self.w - d(24);
                if let Some(hits) = v.search.hits_text(g.items.len()) {
                    let hw = self
                        .measure_text(&hits, d(13), 600)
                        .min((info_right - info_x).max(0));
                    if hw > 0 {
                        self.text(
                            a(info_x, sbox.y, hw + d(4), sbox.h),
                            &hits,
                            d(13),
                            WHITE,
                            600,
                            DT_LEFT,
                        );
                        info_x += hw + d(16);
                    }
                }
                if let Some(status) = v.search.status_text()
                    && info_right > info_x + d(40)
                {
                    self.text(
                        a(info_x, sbox.y, info_right - info_x, sbox.h),
                        &status,
                        d(12),
                        DIM,
                        400,
                        DT_RIGHT,
                    );
                }
            }
        }
        self.fill(
            a(
                0,
                d(if single && g.second_row() { 123 } else { 71 }),
                self.w,
                1,
            ),
            0x243d56,
            0,
        );
        let mut compact_tooltip: Option<(Area, &'static str)> = None;
        if !g.items.is_empty() {
            let btns = g.buttons_with_share(single, v.share_enabled(), v.selected_shared());
            let compact =
                single && g.compact() || !single && g.grid_compact(g.install_button().is_some());
            let icon_sz = d(20);
            let mut text_draws: Vec<(Area, &'static str, u32)> = Vec::with_capacity(btns.len());
            for &(action, r) in &btns {
                use Action::*;
                let actual = v.canvas.as_ref().is_some_and(|c| c.actual);
                let active = matches!(action, Copy)
                    || action == Fit && !actual
                    || action == Actual && actual;
                let disabled = (action == Prev && g.selected == 0)
                    || (action == Next && g.selected + 1 >= g.items.len());
                let hover = !disabled && v.button == Some(action);
                let pressed = !disabled && v.pressed == Some(action);
                let bg = match (active, pressed, hover) {
                    (true, true, _) => BLUE_PRESS,
                    (true, false, true) => BLUE_HOVER,
                    (true, false, false) => BLUE,
                    (false, true, _) => CARD_PRESS,
                    (false, false, true) => CARD_HOVER,
                    (false, false, false) => CARD,
                };
                self.fill(r, bg, d(8));
                if v.focus == Some(action) {
                    self.focus_ring(r, d(8), dpi);
                }
                let icon_kind = match action {
                    Copy => Some(Icon::Copy),
                    CopyPath => Some(Icon::CopyPath),
                    Save => Some(Icon::Save),
                    Settings | Install | Reset | MakePermanent => unreachable!(),
                    Delete => Some(Icon::Delete),
                    Back => Some(Icon::Back),
                    Prev => Some(Icon::Prev),
                    Next => Some(Icon::Next),
                    Fit | Actual | Share | DeleteShare => None,
                };
                let label = if action == DeleteShare
                    && v.notice
                        .as_ref()
                        .is_some_and(|(m, _)| *m == "Link copied · Undo")
                {
                    "Undo share"
                } else {
                    action.button_label()
                };
                let color = if disabled {
                    DISABLED_INK
                } else if matches!(action, Delete | DeleteShare) && hover {
                    0xffb8bc
                } else {
                    WHITE
                };
                if label.is_empty() || compact && icon_kind.is_some() {
                    if let Some(kind) = icon_kind {
                        self.icon(r, kind, icon_sz, dpi, color);
                    }
                } else if let Some(kind) = icon_kind {
                    let label_width = self.extent(label, d(13), 600).map_or(d(44), |(w, _)| w + 2);
                    let gap = d(8);
                    let x = r.x + (r.w - label_width - gap - icon_sz) / 2;
                    self.icon(a(x, r.y, icon_sz, r.h), kind, icon_sz, dpi, color);
                    text_draws.push((a(x + icon_sz + gap, r.y, label_width, r.h), label, color));
                } else {
                    text_draws.push((r, label, color));
                }
            }
            for (tr, label, color) in text_draws {
                self.text(tr, label, d(13), color, 600, DT_CENTER);
            }
            if compact
                && let Some(hovered) = v.button
                && matches!(
                    hovered,
                    Action::Copy | Action::CopyPath | Action::Save | Action::Delete
                )
                && let Some((_, r)) = btns.iter().find(|&&(act, _)| act == hovered)
            {
                let tip_label = hovered.accessible_name();
                let tw = d(116);
                let tx = (r.x + r.w / 2 - tw / 2).clamp(d(8), self.w - tw - d(8));
                compact_tooltip = Some((a(tx, r.bottom() + d(6), tw, d(32)), tip_label));
            }
        }
        if single {
            if let Some((key, tool)) = v.loading_tool {
                let mut loading = super::Editor::new(key, Default::default());
                loading.choose(tool);
                Bar::new(g).paint(self, g, &loading)
            } else if let Some(e) = &v.editor {
                Bar::new(g).paint(self, g, e)
            }
        }
        let bar_overlay_open = single
            && v.editor
                .as_ref()
                .is_some_and(|e| e.popup || e.color_panel.is_some());
        if !bar_overlay_open && let Some((tooltip, tip_label)) = compact_tooltip {
            self.fill(tooltip, 0x1b344d, d(6));
            self.stroke_rect(tooltip, 0x46627b, d(6) as f32, 1.0);
            self.text(tooltip, tip_label, d(13), WHITE, 500, DT_CENTER);
        }
        if let Some((msg, _)) = &v.notice {
            let width = d(if msg.len() > 28 { 340 } else { 220 });
            let r = a(
                (self.w - width) / 2,
                self.h - d(if single { 114 } else { 64 }),
                width,
                d(40),
            );
            self.fill(r, 0x2c4967, d(12));
            self.text(r, msg, d(14), WHITE, 600, DT_CENTER);
        } else {
            let status = crate::update::status();
            if status.is_global_notice() {
                let width = d(if status.notice.len() > 28 { 340 } else { 240 });
                let r = a(
                    (self.w - width) / 2,
                    self.h - d(if single { 114 } else { 64 }),
                    width,
                    d(40),
                );
                self.fill(r, 0xffb020, d(12));
                self.text(r, &status.notice, d(14), BG, 600, DT_CENTER);
            }
        }
    }
}
#[test]
fn empty_text_extent_keeps_line_height() {
    let mut s = Surface::label(100, 100).unwrap();
    let (_, h) = s.extent(" ", 23, 600).unwrap();
    assert_eq!(s.extent("", 23, 600).unwrap(), (0, h));
}
#[test]
fn natural_text_ink_preserves_contrast() {
    for (text, font, annotation) in [
        ("WWWWWgj", 23, true),
        ("日本語の文字", 34, true),
        ("Copy image", 16, false),
        ("Copy path", 16, false),
        ("Save as", 20, false),
        ("Delete", 13, false),
    ] {
        let mut s = if annotation {
            Surface::label(1000, 140)
        } else {
            Surface::new(1000, 140)
        }
        .unwrap();
        let (w, h) = s.extent(text, font, 600).unwrap();
        let mut ink = |width, height| {
            s.fill(Area::new(0, 0, 1000, 140), 0, 0);
            s.text(
                Area::new(0, 0, width, height),
                text,
                font,
                0xffffff,
                600,
                DT_LEFT,
            );
            s.snapshot()
                .unwrap()
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[1] > 10)
                .count()
        };
        let full = ink(1000, 140);
        assert!(full > 0);
        assert_eq!(ink(w + 2, h), full, "{text} in {w} x {h}");
    }
}

#[test]
fn compact_action_tooltip_paints_above_second_row_bar_and_yields_to_popups() {
    use crate::history::files::Key;
    use crate::library::canvas::Canvas;
    use crate::library::editor::Editor;
    use crate::library::picker::ColorPanel;
    use std::sync::Arc;

    for dpi in [96u32, 144u32] {
        let w = crate::geometry::scaled(720, dpi);
        let h = crate::geometry::scaled(520, dpi);
        let key = Key {
            ticks: 134_000_000_000_000_000,
            width: 320,
            height: 200,
        };
        let mut img = Bgra8Image::new_zeroed(320, 200).unwrap();
        img.pixels_mut().fill(255);

        let mut view = View::default();
        view.grid.layout(w, h, dpi);
        view.grid.update(vec![key]);
        view.canvas = Some(Canvas::default());
        view.large = Some((key, Some(Arc::new(img))));
        view.editor = Some(Editor::new(key, Default::default()));
        view.button = Some(Action::CopyPath);
        assert!(view.grid.compact() && view.grid.second_row());

        // Compute the expected tooltip box and confirm it overlaps the second-row editor bar.
        let btns = view.grid.buttons(true);
        let (_, btn_r) = btns
            .iter()
            .find(|&&(act, _)| act == Action::CopyPath)
            .copied()
            .unwrap();
        let d = |n| view.grid.dp(n);
        let tw = d(116);
        let tx = (btn_r.x + btn_r.w / 2 - tw / 2).clamp(d(8), w - tw - d(8));
        let tooltip = Area::new(tx, btn_r.bottom() + d(6), tw, d(32));
        let bar = Bar::new(&view.grid);
        assert!(
            bar.tools
                .iter()
                .any(|t| super::editor::intersect(*t, tooltip).is_some()),
            "narrow editor bar should overlap tooltip y-band at dpi={dpi}"
        );

        let mut with_tip = Surface::new(w, h).unwrap();
        with_tip.draw(&view);
        let snap_tip = with_tip.snapshot().unwrap();

        // Render without hover for comparison: tooltip region must visibly differ (drawn on top
        // of the second-row editor bar, not hidden behind it).
        view.button = None;
        let mut without_tip = Surface::new(w, h).unwrap();
        without_tip.draw(&view);
        let snap_plain = without_tip.snapshot().unwrap();

        let diff_pixels = |a: &Bgra8Image, b: &Bgra8Image, area: Area| -> usize {
            let mut n = 0usize;
            for py in area.y..area.bottom() {
                let ra = a.row(py as u32);
                let rb = b.row(py as u32);
                for px in area.x..area.right() {
                    let i = (px as usize) * 4;
                    if ra[i..i + 3] != rb[i..i + 3] {
                        n += 1;
                    }
                }
            }
            n
        };

        // Check specifically in the intersection of the tooltip and the second-row editor bar!
        let overlap_area = bar
            .tools
            .iter()
            .find_map(|t| super::editor::intersect(*t, tooltip))
            .unwrap();
        assert!(
            diff_pixels(&snap_tip, &snap_plain, overlap_area) > 0,
            "compact tooltip must paint above second-row editor bar at dpi={dpi}"
        );

        // When editor color popup is open, compact tooltip must be suppressed.
        view.button = Some(Action::CopyPath);
        view.editor.as_mut().unwrap().popup = true;
        let mut with_popup_hover = Surface::new(w, h).unwrap();
        with_popup_hover.draw(&view);
        let snap_popup_hover = with_popup_hover.snapshot().unwrap();

        view.button = None;
        let mut with_popup_plain = Surface::new(w, h).unwrap();
        with_popup_plain.draw(&view);
        let snap_popup_plain = with_popup_plain.snapshot().unwrap();
        assert_eq!(
            diff_pixels(&snap_popup_hover, &snap_popup_plain, tooltip),
            0,
            "compact tooltip must not paint over editor popup at dpi={dpi}"
        );

        // When color_panel is open, compact tooltip must also be suppressed.
        view.editor.as_mut().unwrap().popup = false;
        view.editor.as_mut().unwrap().color_panel = Some(ColorPanel::new([255, 0, 0], false));
        view.button = Some(Action::CopyPath);
        let mut with_panel_hover = Surface::new(w, h).unwrap();
        with_panel_hover.draw(&view);
        let snap_panel_hover = with_panel_hover.snapshot().unwrap();

        view.button = None;
        let mut with_panel_plain = Surface::new(w, h).unwrap();
        with_panel_plain.draw(&view);
        let snap_panel_plain = with_panel_plain.snapshot().unwrap();
        assert_eq!(
            diff_pixels(&snap_panel_hover, &snap_panel_plain, tooltip),
            0,
            "compact tooltip must not paint over color panel at dpi={dpi}"
        );
    }
}

#[test]
fn transparent_window_corners_blend_cleanly_without_black_corners() {
    let mut win = Bgra8Image::new_zeroed(40, 40).unwrap();
    for p in win.pixels_mut().as_chunks_mut::<4>().0 {
        *p = [210, 140, 30, 255];
    }
    // Transparent 6x6 top-left corner and semi-transparent edge pixel, as in a rounded window PNG.
    let stride = win.stride();
    for y in 0..6u32 {
        let row = &mut win.pixels_mut()[(y * stride) as usize..];
        for x in 0..6u32 {
            let off = (x * 4) as usize;
            row[off..off + 4].copy_from_slice(&[0, 0, 0, 0]);
        }
    }
    win.pixels_mut()[(6 * stride + 6 * 4) as usize..][..4].copy_from_slice(&[210, 140, 30, 128]);

    let bg_bgr = [
        (BG & 0xff) as u8,
        ((BG >> 8) & 0xff) as u8,
        ((BG >> 16) & 0xff) as u8,
    ];

    // 1:1 draw onto BG surface: transparent corner stays BG (never black 0,0,0), interior opaque.
    let s1 = Surface::new(40, 40).unwrap();
    s1.fill(Area::new(0, 0, 40, 40), BG, 0);
    s1.image(Area::new(0, 0, 40, 40), &win);
    let snap1 = s1.snapshot().unwrap();
    assert_eq!(&snap1.row(0)[0..3], &bg_bgr);
    assert_eq!(&snap1.row(20)[20 * 4..20 * 4 + 3], &[210, 140, 30]);
    let edge = &snap1.row(6)[6 * 4..6 * 4 + 3];
    assert!(edge[0] > bg_bgr[0] && edge[0] < 210);

    // Scaled draw onto BG surface: transparent corner stays BG, no black pixels.
    let s2 = Surface::new(20, 20).unwrap();
    s2.fill(Area::new(0, 0, 20, 20), BG, 0);
    s2.image(Area::new(0, 0, 20, 20), &win);
    let snap2 = s2.snapshot().unwrap();
    assert_eq!(&snap2.row(0)[0..3], &bg_bgr);
    assert_eq!(&snap2.row(12)[12 * 4..12 * 4 + 3], &[210, 140, 30]);

    // Editor Render::project + thumbnail also preserve transparent corner alpha.
    let render = super::editor::render::Render::new(&win, &super::editor::Doc::default()).unwrap();
    let scaled = render.scaled(20, 20).unwrap();
    assert_eq!(scaled.row(0)[3], 0);
    assert_eq!(&scaled.row(12)[12 * 4..12 * 4 + 4], &[210, 140, 30, 255]);
}

#[cfg(test)]
pub(crate) fn test_paint_history_window_grid_and_editor() -> crate::Result<()> {
    use super::editor::Editor;
    use super::{Canvas, View};
    use crate::history::files::Key;
    use std::sync::Arc;

    let key = Key {
        ticks: 134_000_000_000_000_001,
        width: 320,
        height: 200,
    };
    let mut img = Bgra8Image::new_zeroed(320, 200).unwrap();
    img.pixels_mut().fill(220);
    let img = Arc::new(img);

    for dpi in [96u32, 144u32] {
        let w = crate::geometry::scaled(1040, dpi);
        let h = crate::geometry::scaled(700, dpi);

        // Grid + preview layout and paint.
        let mut view = View::default();
        view.grid.layout(w, h, dpi);
        view.grid.update(vec![key]);
        view.large = Some((key, Some(Arc::clone(&img))));
        let mut surf = Surface::new(w, h)?;
        surf.draw(&view);

        // Editor layout and paint (with hover over share/copy controls).
        view.canvas = Some(Canvas::default());
        view.editor = Some(Editor::new(key, Default::default()));
        view.button = Some(super::layout::Action::Share);
        view.grid.layout(w, h, dpi);
        surf.draw(&view);
    }
    Ok(())
}

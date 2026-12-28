use crate::library::layout::Area;

/// Convert `0xRRGGBB` to `[B, G, R]`.
#[inline]
pub const fn rgb_to_bgr(c: u32) -> [u8; 3] {
    [
        (c & 0xff) as u8,
        ((c >> 8) & 0xff) as u8,
        ((c >> 16) & 0xff) as u8,
    ]
}

/// Convert `0xRRGGBB` to opaque `[B, G, R, 255]`.
#[inline]
pub const fn rgb_to_bgra(c: u32) -> [u8; 4] {
    let [b, g, r] = rgb_to_bgr(c);
    [b, g, r, 255]
}

/// WCAG 2.1 relative luminance for an `0xRRGGBB` color.
#[cfg(test)]
pub fn relative_luminance(c: u32) -> f64 {
    let chan = |shift: u32| {
        let s = f64::from((c >> shift) & 0xff) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * chan(16) + 0.7152 * chan(8) + 0.0722 * chan(0)
}

/// WCAG 2.1 contrast ratio (`1.0..=21.0`) between two `0xRRGGBB` colors.
#[cfg(test)]
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Convert a signed distance (in device pixels, negative inside) to 256 coverage levels (`0..=255`).
#[inline]
pub fn cov_u8(sd: f32) -> u8 {
    ((0.5 - sd).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
pub fn blend_u8(dst: &mut [u8; 4], src_bgr: [u8; 3], alpha: u8) {
    if alpha == 0 {
        return;
    }
    if alpha == 255 {
        dst[0] = src_bgr[0];
        dst[1] = src_bgr[1];
        dst[2] = src_bgr[2];
        dst[3] = 255;
        return;
    }
    let a = u32::from(alpha);
    let inv = 255 - a;
    dst[0] = ((u32::from(src_bgr[0]) * a + u32::from(dst[0]) * inv + 127) / 255) as u8;
    dst[1] = ((u32::from(src_bgr[1]) * a + u32::from(dst[1]) * inv + 127) / 255) as u8;
    dst[2] = ((u32::from(src_bgr[2]) * a + u32::from(dst[2]) * inv + 127) / 255) as u8;
    dst[3] = 255;
}

/// Exact signed distance to an axis-aligned rounded box centered at the origin.
#[inline]
pub fn sd_rounded_box(px: f32, py: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let r = r.min(hw).min(hh).max(0.0);
    let qx = px.abs() - hw + r;
    let qy = py.abs() - hh + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Exact signed distance to a circle centered at the origin.
#[inline]
pub fn sd_circle(px: f32, py: f32, r: f32) -> f32 {
    px.hypot(py) - r
}

/// Unsigned distance from `(px, py)` to line segment `(ax, ay)-(bx, by)`.
#[inline]
pub fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 1e-8 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * h).hypot(pay - bay * h)
}

/// Exact signed distance to a round-capped line segment (capsule).
#[inline]
pub fn sd_capsule(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32, r: f32) -> f32 {
    sd_segment(px, py, ax, ay, bx, by) - r
}

/// Exact signed distance to triangle `(a, b, c)` (negative inside, positive outside).
#[inline]
pub fn sd_triangle(px: f32, py: f32, a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    let e0 = (b.0 - a.0, b.1 - a.1);
    let e1 = (c.0 - b.0, c.1 - b.1);
    let e2 = (a.0 - c.0, a.1 - c.1);
    let v0 = (px - a.0, py - a.1);
    let v1 = (px - b.0, py - b.1);
    let v2 = (px - c.0, py - c.1);
    let dot = |u: (f32, f32), v: (f32, f32)| u.0 * v.0 + u.1 * v.1;
    let clamp01 = |x: f32| x.clamp(0.0, 1.0);
    let t0 = clamp01(dot(v0, e0) / dot(e0, e0).max(1e-8));
    let t1 = clamp01(dot(v1, e1) / dot(e1, e1).max(1e-8));
    let t2 = clamp01(dot(v2, e2) / dot(e2, e2).max(1e-8));
    let pq0 = (v0.0 - e0.0 * t0, v0.1 - e0.1 * t0);
    let pq1 = (v1.0 - e1.0 * t1, v1.1 - e1.1 * t1);
    let pq2 = (v2.0 - e2.0 * t2, v2.1 - e2.1 * t2);
    let s = (e0.0 * e2.1 - e0.1 * e2.0).signum();
    let d0 = (dot(pq0, pq0), s * (v0.0 * e0.1 - v0.1 * e0.0));
    let d1 = (dot(pq1, pq1), s * (v1.0 * e1.1 - v1.1 * e1.0));
    let d2 = (dot(pq2, pq2), s * (v2.0 * e2.1 - v2.1 * e2.0));
    let d_sq = d0.0.min(d1.0).min(d2.0);
    let inside = d0.1.min(d1.1).min(d2.1);
    let sign = if inside >= 0.0 { -1.0 } else { 1.0 };
    sign * d_sq.sqrt()
}

/// Shared 8-tooth gear SDF used by both the widget and the Settings icon.
#[inline]
pub fn sd_gear(gx: f32, gy: f32, size_px: f32) -> f32 {
    let gu = size_px / 14.0;
    let u = gx / gu;
    let v = gy / gu;
    let r = u.hypot(v);
    let ring = (r - 4.9).max(2.1 - r);
    let sector = std::f32::consts::FRAC_PI_4;
    let theta = (v.atan2(u) + sector * 0.5).rem_euclid(sector) - sector * 0.5;
    let tx = r * theta.cos();
    let ty = (r * theta.sin()).abs();
    let tooth = sd_rounded_box(tx - 5.0, ty, 2.0, 1.1, 0.7);
    ring.min(tooth).max(2.1 - r) * gu
}

#[derive(Clone, Copy, Debug)]
pub struct Clip {
    pub rect: Area,
    pub exclude: Option<Area>,
}

impl Clip {
    #[inline]
    pub fn full(w: i32, h: i32) -> Self {
        Self {
            rect: Area::new(0, 0, w, h),
            exclude: None,
        }
    }
    #[inline]
    fn excluded(self, x: i32, y: i32) -> bool {
        self.exclude.is_some_and(|e| e.contains((x, y)))
    }
}

#[inline]
fn clip_bounds(w: i32, h: i32, clip: Clip, r: Area) -> Option<(i32, i32, i32, i32)> {
    let x0 = r.x.max(clip.rect.x).max(0);
    let y0 = r.y.max(clip.rect.y).max(0);
    let x1 = r.right().min(clip.rect.right()).min(w);
    let y1 = r.bottom().min(clip.rect.bottom()).min(h);
    (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
}

/// Fill a rounded rectangle with exact SDF 256-level antialiasing and fast solid interior spans.
pub fn fill_rounded_rect(buf: &mut [u8], w: i32, h: i32, clip: Clip, r: Area, rgb: u32, rad: f32) {
    if r.w <= 0 || r.h <= 0 || w <= 0 || h <= 0 {
        return;
    }
    let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, r) else {
        return;
    };
    let bgra = rgb_to_bgra(rgb);
    let bgr = [bgra[0], bgra[1], bgra[2]];
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    let rad = rad.min(r.w as f32 * 0.5).min(r.h as f32 * 0.5).max(0.0);

    if rad <= 0.0 {
        for y in y0..y1 {
            let row = &mut pixels[y as usize * stride..][..stride];
            if let Some(ex) = clip.exclude
                && y >= ex.y
                && y < ex.bottom()
            {
                let a1 = x1.min(ex.x).max(x0);
                if x0 < a1 {
                    row[x0 as usize..a1 as usize].fill(bgra);
                }
                let b0 = x0.max(ex.right()).min(x1);
                if b0 < x1 {
                    row[b0 as usize..x1 as usize].fill(bgra);
                }
            } else {
                row[x0 as usize..x1 as usize].fill(bgra);
            }
        }
        return;
    }

    let hw = r.w as f32 * 0.5;
    let hh = r.h as f32 * 0.5;
    let cx = r.x as f32 + hw;
    let cy = r.y as f32 + hh;
    let band = (rad.ceil() as i32 + 1).min(r.w / 2).min(r.h / 2);
    let inner_y0 = r.y + band;
    let inner_y1 = r.bottom() - band;
    let inner_x0 = (r.x + band).max(x0).min(x1);
    let inner_x1 = (r.right() - band).max(inner_x0).min(x1);

    for y in y0..y1 {
        let row = &mut pixels[y as usize * stride..][..stride];
        if y >= inner_y0 && y < inner_y1 {
            // Middle straight span: 100% opaque on integer bounds.
            if let Some(ex) = clip.exclude
                && y >= ex.y
                && y < ex.bottom()
            {
                let a1 = x1.min(ex.x).max(x0);
                if x0 < a1 {
                    row[x0 as usize..a1 as usize].fill(bgra);
                }
                let b0 = x0.max(ex.right()).min(x1);
                if b0 < x1 {
                    row[b0 as usize..x1 as usize].fill(bgra);
                }
            } else {
                row[x0 as usize..x1 as usize].fill(bgra);
            }
            continue;
        }
        let py = y as f32 + 0.5 - cy;
        // Left corner region.
        for x in x0..inner_x0 {
            if clip.excluded(x, y) {
                continue;
            }
            let a = cov_u8(sd_rounded_box(x as f32 + 0.5 - cx, py, hw, hh, rad));
            blend_u8(&mut row[x as usize], bgr, a);
        }
        // Solid middle span between the left and right corners.
        if inner_x0 < inner_x1 {
            if let Some(ex) = clip.exclude
                && y >= ex.y
                && y < ex.bottom()
            {
                let a1 = inner_x1.min(ex.x).max(inner_x0);
                if inner_x0 < a1 {
                    row[inner_x0 as usize..a1 as usize].fill(bgra);
                }
                let b0 = inner_x0.max(ex.right()).min(inner_x1);
                if b0 < inner_x1 {
                    row[b0 as usize..inner_x1 as usize].fill(bgra);
                }
            } else {
                row[inner_x0 as usize..inner_x1 as usize].fill(bgra);
            }
        }
        // Right corner region.
        for x in inner_x1..x1 {
            if clip.excluded(x, y) {
                continue;
            }
            let a = cov_u8(sd_rounded_box(x as f32 + 0.5 - cx, py, hw, hh, rad));
            blend_u8(&mut row[x as usize], bgr, a);
        }
    }
}

/// Stroke the inside of a rounded rectangle with smooth 256-level SDF antialiasing.
#[allow(clippy::too_many_arguments)]
pub fn stroke_rounded_rect(
    buf: &mut [u8],
    w: i32,
    h: i32,
    clip: Clip,
    r: Area,
    rgb: u32,
    rad: f32,
    width: f32,
) {
    if r.w <= 0 || r.h <= 0 || width <= 0.0 || w <= 0 || h <= 0 {
        return;
    }
    let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, r) else {
        return;
    };
    let rad = rad.min(r.w as f32 * 0.5).min(r.h as f32 * 0.5).max(0.0);
    // Fast path for axis-aligned sharp rectangles (e.g. Box, Crop, selection border).
    if rad <= 0.0 {
        let wi = width.round().max(1.0) as i32;
        let top = Area::new(r.x, r.y, r.w, wi.min(r.h));
        let bot = Area::new(r.x, (r.bottom() - wi).max(r.y), r.w, wi.min(r.h));
        let mid_y = (r.y + wi).min(r.bottom());
        let mid_h = (r.bottom() - wi - mid_y).max(0);
        fill_rounded_rect(buf, w, h, clip, top, rgb, 0.0);
        fill_rounded_rect(buf, w, h, clip, bot, rgb, 0.0);
        if mid_h > 0 {
            let left = Area::new(r.x, mid_y, wi.min(r.w), mid_h);
            let right = Area::new((r.right() - wi).max(r.x), mid_y, wi.min(r.w), mid_h);
            fill_rounded_rect(buf, w, h, clip, left, rgb, 0.0);
            fill_rounded_rect(buf, w, h, clip, right, rgb, 0.0);
        }
        return;
    }
    let bgr = rgb_to_bgr(rgb);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    let hw = r.w as f32 * 0.5;
    let hh = r.h as f32 * 0.5;
    let cx = r.x as f32 + hw;
    let cy = r.y as f32 + hh;
    let ihw = (hw - width).max(0.0);
    let ihh = (hh - width).max(0.0);
    let irad = (rad - width).max(0.0);

    let skip_pad = width.ceil() as i32 + 1;
    let hole_x0 = r.x + skip_pad;
    let hole_x1 = r.right() - skip_pad;
    let hole_y0 = r.y + (rad.ceil() as i32).max(skip_pad) + 1;
    let hole_y1 = r.bottom() - (rad.ceil() as i32).max(skip_pad) - 1;

    for y in y0..y1 {
        let py = y as f32 + 0.5 - cy;
        let row = &mut pixels[y as usize * stride..][..stride];
        let skip_mid = y >= hole_y0 && y < hole_y1 && hole_x0 < hole_x1;
        let ranges = if skip_mid {
            [(x0, x1.min(hole_x0)), (x0.max(hole_x1), x1)]
        } else {
            [(x0, x1), (0, 0)]
        };
        for (rx0, rx1) in ranges {
            for x in rx0..rx1 {
                if clip.excluded(x, y) {
                    continue;
                }
                let px = x as f32 + 0.5 - cx;
                let d_out = sd_rounded_box(px, py, hw, hh, rad);
                let d_in = if ihw > 0.0 && ihh > 0.0 {
                    sd_rounded_box(px, py, ihw, ihh, irad)
                } else {
                    1e6
                };
                let a = cov_u8(d_out.max(-d_in));
                blend_u8(&mut row[x as usize], bgr, a);
            }
        }
    }
}

/// Fill a smooth circle with 256 edge levels.
#[allow(clippy::too_many_arguments)]
pub fn fill_circle(
    buf: &mut [u8],
    w: i32,
    h: i32,
    clip: Clip,
    cx: f32,
    cy: f32,
    radius: f32,
    rgb: u32,
) {
    if radius <= 0.0 || w <= 0 || h <= 0 {
        return;
    }
    let bounds = Area::new(
        (cx - radius - 1.5).floor() as i32,
        (cy - radius - 1.5).floor() as i32,
        (radius * 2.0 + 4.0).ceil() as i32,
        (radius * 2.0 + 4.0).ceil() as i32,
    );
    let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, bounds) else {
        return;
    };
    let bgr = rgb_to_bgr(rgb);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    for y in y0..y1 {
        let py = y as f32 + 0.5 - cy;
        let row = &mut pixels[y as usize * stride..][..stride];
        for x in x0..x1 {
            if clip.excluded(x, y) {
                continue;
            }
            let a = cov_u8(sd_circle(x as f32 + 0.5 - cx, py, radius));
            blend_u8(&mut row[x as usize], bgr, a);
        }
    }
}

/// Stroke a smooth ring (`outer_r` outer radius, `line_w` thickness inward) with 256 edge levels.
#[allow(clippy::too_many_arguments)]
pub fn stroke_ring(
    buf: &mut [u8],
    w: i32,
    h: i32,
    clip: Clip,
    cx: f32,
    cy: f32,
    outer_r: f32,
    line_w: f32,
    rgb: u32,
) {
    if outer_r <= 0.0 || line_w <= 0.0 || w <= 0 || h <= 0 {
        return;
    }
    let inner_r = (outer_r - line_w).max(0.0);
    let bounds = Area::new(
        (cx - outer_r - 1.5).floor() as i32,
        (cy - outer_r - 1.5).floor() as i32,
        (outer_r * 2.0 + 4.0).ceil() as i32,
        (outer_r * 2.0 + 4.0).ceil() as i32,
    );
    let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, bounds) else {
        return;
    };
    let bgr = rgb_to_bgr(rgb);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    for y in y0..y1 {
        let py = y as f32 + 0.5 - cy;
        let row = &mut pixels[y as usize * stride..][..stride];
        for x in x0..x1 {
            if clip.excluded(x, y) {
                continue;
            }
            let d = (x as f32 + 0.5 - cx).hypot(py);
            let sd = (d - outer_r).max(inner_r - d);
            blend_u8(&mut row[x as usize], bgr, cov_u8(sd));
        }
    }
}

/// Precomputed geometry for fast per-scanline arrow SDF evaluation.
#[derive(Clone, Copy)]
pub struct ArrowGeom {
    ax: f32,
    ay: f32,
    sx: f32,
    sy: f32,
    bx: f32,
    by: f32,
    left: (f32, f32),
    right: (f32, f32),
    half_stroke: f32,
    head_x0: f32,
    head_x1: f32,
    head_y0: f32,
    head_y1: f32,
}

impl ArrowGeom {
    pub fn new(ax: f32, ay: f32, bx: f32, by: f32, stroke: f32) -> Self {
        let dx = bx - ax;
        let dy = by - ay;
        let len = dx.hypot(dy).max(1.0);
        let ux = dx / len;
        let uy = dy / len;
        let head = (stroke * 5.0).min(len * 0.6);
        let half_base = head * 0.52;
        let base_x = bx - ux * head;
        let base_y = by - uy * head;
        let left = (base_x - uy * half_base, base_y + ux * half_base);
        let right = (base_x + uy * half_base, base_y - ux * half_base);
        let shaft_len = (len - head * 0.75).max(0.0);
        let sx = ax + ux * shaft_len;
        let sy = ay + uy * shaft_len;
        let head_x0 = bx.min(left.0).min(right.0) - 1.5;
        let head_x1 = bx.max(left.0).max(right.0) + 1.5;
        let head_y0 = by.min(left.1).min(right.1) - 1.5;
        let head_y1 = by.max(left.1).max(right.1) + 1.5;
        Self {
            ax,
            ay,
            sx,
            sy,
            bx,
            by,
            left,
            right,
            half_stroke: stroke * 0.5,
            head_x0,
            head_x1,
            head_y0,
            head_y1,
        }
    }

    /// Tight horizontal `[x0, x1]` pixel range that can have non-zero coverage on row `py`.
    #[inline]
    pub fn row_x_range(&self, py: f32) -> Option<(i32, i32)> {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        let pad = self.half_stroke + 1.5;
        let sy0 = self.ay.min(self.sy) - pad;
        let sy1 = self.ay.max(self.sy) + pad;
        if py >= sy0 && py <= sy1 {
            let dy = self.sy - self.ay;
            if dy.abs() < 1e-3 {
                lo = lo.min(self.ax.min(self.sx) - pad);
                hi = hi.max(self.ax.max(self.sx) + pad);
            } else {
                let t0 = ((py - pad - self.ay) / dy).clamp(0.0, 1.0);
                let t1 = ((py + pad - self.ay) / dy).clamp(0.0, 1.0);
                let xa = self.ax + (self.sx - self.ax) * t0;
                let xb = self.ax + (self.sx - self.ax) * t1;
                lo = lo.min(xa.min(xb) - pad);
                hi = hi.max(xa.max(xb) + pad);
            }
        }
        if py >= self.head_y0 && py <= self.head_y1 {
            lo = lo.min(self.head_x0);
            hi = hi.max(self.head_x1);
        }
        (lo <= hi).then(|| (lo.floor() as i32, hi.ceil() as i32))
    }

    #[inline]
    pub fn sd(&self, px: f32, py: f32) -> f32 {
        let d_shaft = sd_capsule(px, py, self.ax, self.ay, self.sx, self.sy, self.half_stroke);
        if px >= self.head_x0 && px <= self.head_x1 && py >= self.head_y0 && py <= self.head_y1 {
            let d_head = sd_triangle(px, py, (self.bx, self.by), self.left, self.right);
            d_shaft.min(d_head)
        } else {
            d_shaft
        }
    }
}

/// Fill a smooth arrow using `ArrowGeom` (matches `render.rs` identically, fast scanline culling).
#[allow(clippy::too_many_arguments)]
pub fn fill_arrow(
    buf: &mut [u8],
    w: i32,
    h: i32,
    clip: Clip,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    stroke: f32,
    rgb: u32,
) {
    if w <= 0 || h <= 0 || stroke <= 0.0 {
        return;
    }
    let geom = ArrowGeom::new(ax, ay, bx, by, stroke);
    let pad = (stroke * 4.0).ceil() as i32 + 2;
    let min_x = ax.min(bx).floor() as i32 - pad;
    let min_y = ay.min(by).floor() as i32 - pad;
    let max_x = ax.max(bx).ceil() as i32 + pad;
    let max_y = ay.max(by).ceil() as i32 + pad;
    let bounds = Area::new(min_x, min_y, max_x - min_x, max_y - min_y);
    let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, bounds) else {
        return;
    };
    let bgr = rgb_to_bgr(rgb);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    for y in y0..y1 {
        let py = y as f32 + 0.5;
        let Some((rx0, rx1)) = geom.row_x_range(py) else {
            continue;
        };
        let sx0 = rx0.max(x0);
        let sx1 = rx1.min(x1);
        if sx0 >= sx1 {
            continue;
        }
        let row = &mut pixels[y as usize * stride..][..stride];
        for x in sx0..sx1 {
            if clip.excluded(x, y) {
                continue;
            }
            let a = cov_u8(geom.sd(x as f32 + 0.5, py));
            blend_u8(&mut row[x as usize], bgr, a);
        }
    }
}

/// Draw an even soft drop shadow on all four sides outside `r` (skips the interior of `r`).
#[allow(clippy::too_many_arguments)]
pub fn soft_shadow(
    buf: &mut [u8],
    w: i32,
    h: i32,
    clip: Clip,
    r: Area,
    rad: f32,
    spread: f32,
    max_alpha: f32,
) {
    if r.w <= 0 || r.h <= 0 || spread <= 0.0 || max_alpha <= 0.0 || w <= 0 || h <= 0 {
        return;
    }
    let pad = spread.ceil() as i32;
    let outer = r.inset(-pad);
    let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, outer) else {
        return;
    };
    let hw = r.w as f32 * 0.5;
    let hh = r.h as f32 * 0.5;
    let cx = r.x as f32 + hw;
    let cy = r.y as f32 + hh;
    let shadow_bgr = rgb_to_bgr(0x030a14);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    let inner_y0 = r.y + rad.ceil() as i32;
    let inner_y1 = r.bottom() - rad.ceil() as i32;

    for y in y0..y1 {
        let py = y as f32 + 0.5 - cy;
        let row = &mut pixels[y as usize * stride..][..stride];
        let skip_mid = y >= inner_y0 && y < inner_y1;
        let ranges = if skip_mid {
            [(x0, x1.min(r.x)), (x0.max(r.right()), x1)]
        } else {
            [(x0, x1), (0, 0)]
        };
        for (rx0, rx1) in ranges {
            for x in rx0..rx1 {
                if clip.excluded(x, y) {
                    continue;
                }
                let sd = sd_rounded_box(x as f32 + 0.5 - cx, py, hw, hh, rad);
                if sd <= 0.0 || sd >= spread {
                    continue;
                }
                let t = 1.0 - sd / spread;
                let a = (t * t * max_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
                blend_u8(&mut row[x as usize], shadow_bgr, a);
            }
        }
    }
}

/// Mask the four rounded corners of `r` onto `bg_rgb` with smooth 256-level SDF antialiasing.
/// Replaces GDI `CreateRoundRectRgn` for thumbnail clipping.
pub fn mask_rounded_corners(
    buf: &mut [u8],
    w: i32,
    h: i32,
    clip: Clip,
    r: Area,
    bg_rgb: u32,
    rad: f32,
) {
    if r.w <= 0 || r.h <= 0 || rad <= 0.0 || w <= 0 || h <= 0 {
        return;
    }
    let hw = r.w as f32 * 0.5;
    let hh = r.h as f32 * 0.5;
    let cx = r.x as f32 + hw;
    let cy = r.y as f32 + hh;
    let rad = rad.min(hw).min(hh);
    let band = (rad.ceil() as i32 + 1).min(r.w / 2).min(r.h / 2);
    let bg_bgr = rgb_to_bgr(bg_rgb);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    let corners = [
        Area::new(r.x, r.y, band, band),
        Area::new(r.right() - band, r.y, band, band),
        Area::new(r.x, r.bottom() - band, band, band),
        Area::new(r.right() - band, r.bottom() - band, band, band),
    ];
    for c in corners {
        let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, c) else {
            continue;
        };
        for y in y0..y1 {
            let py = y as f32 + 0.5 - cy;
            let row = &mut pixels[y as usize * stride..][..stride];
            for x in x0..x1 {
                if clip.excluded(x, y) {
                    continue;
                }
                let sd = sd_rounded_box(x as f32 + 0.5 - cx, py, hw, hh, rad);
                let out_alpha = ((sd + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                blend_u8(&mut row[x as usize], bg_bgr, out_alpha);
            }
        }
    }
}

/// Apply smooth premultiplied alpha for a layered window (`UpdateLayeredWindow` with `ULW_ALPHA`)
/// bounded by rounded rectangle `r`, optionally stroking an interior border first.
pub fn apply_rounded_alpha(
    buf: &mut [u8],
    w: i32,
    h: i32,
    r: Area,
    rad: f32,
    border: Option<(u32, f32)>,
) {
    if w <= 0 || h <= 0 || r.w <= 0 || r.h <= 0 {
        return;
    }
    let hw = r.w as f32 * 0.5;
    let hh = r.h as f32 * 0.5;
    let cx = r.x as f32 + hw;
    let cy = r.y as f32 + hh;
    let rad = rad.min(hw).min(hh).max(0.0);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;

    for y in 0..h {
        let row = &mut pixels[y as usize * stride..][..stride];
        if y < r.y || y >= r.bottom() {
            row.fill([0; 4]);
            continue;
        }
        let py = y as f32 + 0.5 - cy;
        for (x, px) in row.iter_mut().enumerate() {
            let xi = x as i32;
            if xi < r.x || xi >= r.right() {
                *px = [0; 4];
                continue;
            }
            let d = sd_rounded_box(xi as f32 + 0.5 - cx, py, hw, hh, rad);
            let a = cov_u8(d);
            if a == 0 {
                *px = [0; 4];
                continue;
            }
            if let Some((col, bw)) = border {
                let ihw = (hw - bw).max(0.0);
                let ihh = (hh - bw).max(0.0);
                let irad = (rad - bw).max(0.0);
                let d_in = if ihw > 0.0 && ihh > 0.0 {
                    sd_rounded_box(xi as f32 + 0.5 - cx, py, ihw, ihh, irad)
                } else {
                    1e6
                };
                let ba = cov_u8(-d_in);
                blend_u8(px, rgb_to_bgr(col), ba);
            }
            if a < 255 {
                let au = u32::from(a);
                px[0] = ((u32::from(px[0]) * au + 127) / 255) as u8;
                px[1] = ((u32::from(px[1]) * au + 127) / 255) as u8;
                px[2] = ((u32::from(px[2]) * au + 127) / 255) as u8;
            }
            px[3] = a;
        }
    }
}

/// Unified vector icon family: 20x20 grid, 1.5 px stroke rounded to full device
/// pixels (2 px at 100-150 %, 3 px at 175-200 %), round ends, straight edges on full device
/// pixels at 100, 125, 150, 175, and 200 %.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Icon {
    Select,
    Crop,
    Arrow,
    Box,
    Text,
    Blur,
    Eyedropper,
    Undo,
    Redo,
    Copy,
    CopyPath,
    Save,
    Delete,
    Back,
    Prev,
    Next,
    History,
    Settings,
    Edit,
    Check,
    Search,
    Clear,
}

/// Stroke thickness in device pixels for straight lines: 2 px at 100-150%, 3 px at 175-200%.
#[inline]
pub fn icon_stroke_px(dpi: u32) -> i32 {
    ((1.5 * dpi as f32 / 96.0).round() as i32).max(1)
}

/// Snap a 1D centerline coordinate (in `0..20` icon grid units) to a device coordinate whose
/// straight stroke edges (`center - stroke/2` and `center + stroke/2`) lie on exact integers.
#[inline]
fn snap_center(u20: f32, n: i32, stroke: i32) -> f32 {
    let p = u20 * n as f32 / 20.0;
    if stroke % 2 == 0 {
        p.round()
    } else {
        (p - 0.5).round() + 0.5
    }
}

/// Snap an outer edge coordinate (in `0..20` icon grid units) to an integer device pixel boundary,
/// returning the stroke center `edge + stroke/2` (if `from_low`) or `edge - stroke/2` (if high).
#[inline]
fn snap_outer(u20: f32, n: i32, stroke: i32, from_low: bool) -> f32 {
    let edge = (u20 * n as f32 / 20.0).round();
    if from_low {
        edge + stroke as f32 * 0.5
    } else {
        edge - stroke as f32 * 0.5
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sd_rect_outline_snapped(
    px: f32,
    py: f32,
    left_edge: f32,
    top_edge: f32,
    right_edge: f32,
    bottom_edge: f32,
    stroke: f32,
    rad: f32,
) -> f32 {
    let hw = (right_edge - left_edge) * 0.5;
    let hh = (bottom_edge - top_edge) * 0.5;
    let cx = left_edge + hw;
    let cy = top_edge + hh;
    let d_out = sd_rounded_box(px - cx, py - cy, hw, hh, rad);
    let ihw = (hw - stroke).max(0.0);
    let ihh = (hh - stroke).max(0.0);
    let irad = (rad - stroke).max(0.0);
    let d_in = if ihw > 0.0 && ihh > 0.0 {
        sd_rounded_box(px - cx, py - cy, ihw, ihh, irad)
    } else {
        1e6
    };
    d_out.max(-d_in)
}

/// Rasterize an icon into an `n x n` alpha mask (`0..=255`, 256 smooth levels).
pub fn rasterize_icon(icon: Icon, n: i32, dpi: u32) -> Vec<u8> {
    let n = n.max(1);
    let stroke_i = icon_stroke_px(dpi);
    let stroke = stroke_i as f32;
    let r = stroke * 0.5;
    let s = n as f32 / 20.0;
    let mut out = vec![0u8; (n * n) as usize];

    for y in 0..n {
        let py = y as f32 + 0.5;
        for x in 0..n {
            let px = x as f32 + 0.5;
            let sd = icon_sdf(icon, px, py, n, stroke_i, stroke, r, s);
            out[(y * n + x) as usize] = cov_u8(sd);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn icon_sdf(icon: Icon, px: f32, py: f32, n: i32, si: i32, st: f32, r: f32, s: f32) -> f32 {
    let nf = n as f32;
    let sc = |u: f32| snap_center(u, n, si);
    let sl = |u: f32| snap_outer(u, n, si, true);
    let sh = |u: f32| snap_outer(u, n, si, false);
    let edge = |u: f32| (u * s).round();

    match icon {
        Icon::Select => {
            // Crisp pointer arrow with angled head and tail, round joints.
            let pts = [
                (4.5 * s, 2.5 * s),
                (16.0 * s, 10.2 * s),
                (11.4 * s, 11.1 * s),
                (14.5 * s, 16.5 * s),
                (12.2 * s, 17.7 * s),
                (9.1 * s, 12.4 * s),
                (6.0 * s, 15.6 * s),
            ];
            let mut d = f32::MAX;
            for i in 0..pts.len() {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                d = d.min(sd_capsule(px, py, a.0, a.1, b.0, b.1, r * 0.92));
            }
            d
        }
        Icon::Crop => {
            // Classic interlocking L-brackets on snapped full pixels.
            let x_l = sl(5.0);
            let x_r = sh(15.0);
            let y_t = sl(5.0);
            let y_b = sh(15.0);
            let lo = edge(2.0) + r;
            let hi = nf - edge(2.0) - r;
            let d1 = sd_capsule(px, py, x_l, lo, x_l, y_b, r);
            let d2 = sd_capsule(px, py, x_l, y_b, hi, y_b, r);
            let d3 = sd_capsule(px, py, lo, y_t, x_r, y_t, r);
            let d4 = sd_capsule(px, py, x_r, y_t, x_r, hi, r);
            // Keep continuous crisp L corners where the crop arms meet.
            d1.min(d2).min(d3).min(d4)
        }
        Icon::Arrow => {
            // Diagonal shaft + snapped horizontal/vertical arrowhead at top-right.
            let tip_x = sh(16.0);
            let tip_y = sl(4.0);
            let tail_x = sl(4.0);
            let tail_y = sh(16.0);
            let wing_x = edge(9.0) + r;
            let wing_y = nf - edge(9.0) - r;
            sd_capsule(px, py, tail_x, tail_y, tip_x, tip_y, r)
                .min(sd_capsule(px, py, wing_x, tip_y, tip_x, tip_y, r))
                .min(sd_capsule(px, py, tip_x, tip_y, tip_x, wing_y, r))
        }
        Icon::Box => {
            // Rounded rectangle with outer edges strictly on integer pixels.
            let mx = edge(2.5).max(1.0);
            let my = edge(4.0).max(2.0);
            sd_rect_outline_snapped(px, py, mx, my, nf - mx, nf - my, st, (2.2 * s).max(1.5))
        }
        Icon::Text => {
            // Capital T with snapped top bar, vertical stem, and bottom serif.
            let y_top = sl(3.5);
            let y_bot = sh(16.5);
            let x_mid = sc(10.0);
            let x_l = sl(3.5);
            let x_r = sh(16.5);
            let tick = y_top + (2.5 * s).round();
            let foot_l = (x_mid - (3.0 * s).round()).max(r);
            let foot_r = (x_mid + (3.0 * s).round()).min(nf - r);
            sd_capsule(px, py, x_l, y_top, x_r, y_top, r)
                .min(sd_capsule(px, py, x_l, y_top, x_l, tick, r))
                .min(sd_capsule(px, py, x_r, y_top, x_r, tick, r))
                .min(sd_capsule(px, py, x_mid, y_top, x_mid, y_bot, r))
                .min(sd_capsule(px, py, foot_l, y_bot, foot_r, y_bot, r))
        }
        Icon::Blur => {
            // 3x3 mosaic dot grid.
            let dot_r = (1.55 * s).max(1.4);
            let coords = [4.5 * s, 10.0 * s, 15.5 * s];
            let mut d = f32::MAX;
            for &cy in &coords {
                for &cx in &coords {
                    d = d.min(sd_circle(px - cx, py - cy, dot_r));
                }
            }
            d
        }
        Icon::Eyedropper => {
            // Crisp diagonal pipette: pointed tip bottom-left, glass barrel, collar, bulb top-right.
            // Tip outline & barrel
            let tip = (3.4 * s, 16.6 * s);
            let neck = (6.0 * s, 14.0 * s);
            let collar = (12.0 * s, 8.0 * s);
            let bulb = (15.4 * s, 4.6 * s);
            // Barrel walls (parallel offset ±1.6*s from diagonal)
            let off = 1.65 * s;
            let k = off * std::f32::consts::FRAC_1_SQRT_2;
            let b_tl = (neck.0 - k, neck.1 - k);
            let b_tr = (collar.0 - k, collar.1 - k);
            let b_bl = (neck.0 + k, neck.1 + k);
            let b_br = (collar.0 + k, collar.1 + k);
            // Collar crossbar
            let c_off = 2.8 * s * std::f32::consts::FRAC_1_SQRT_2;
            let col_a = (collar.0 - c_off, collar.1 - c_off);
            let col_b = (collar.0 + c_off, collar.1 + c_off);
            // Filled squeeze bulb at top-right
            let d_bulb = sd_capsule(px, py, 13.0 * s, 7.0 * s, bulb.0, bulb.1, 2.25 * s);
            let d_collar = sd_capsule(px, py, col_a.0, col_a.1, col_b.0, col_b.1, r * 0.95);
            let d_walls = sd_capsule(px, py, b_tl.0, b_tl.1, b_tr.0, b_tr.1, r * 0.88)
                .min(sd_capsule(px, py, b_bl.0, b_bl.1, b_br.0, b_br.1, r * 0.88))
                .min(sd_capsule(px, py, tip.0, tip.1, b_tl.0, b_tl.1, r * 0.85))
                .min(sd_capsule(px, py, tip.0, tip.1, b_bl.0, b_bl.1, r * 0.85));
            d_bulb.min(d_collar).min(d_walls)
        }
        Icon::Undo | Icon::Redo => {
            let px = if icon == Icon::Redo { nf - px } else { px };
            // Snapped top horizontal shaft + right semicircular bend + snapped bottom return + arrowhead.
            let y_top = sl(6.5);
            let y_bot = sh(15.5);
            let x_tip = edge(3.5) + r;
            let arc_r = (y_bot - y_top) * 0.5;
            let arc_cy = (y_top + y_bot) * 0.5;
            let arc_cx = (nf - edge(2.5) - r - arc_r).max(x_tip + 3.0 * s);
            let d_top = sd_capsule(px, py, x_tip, y_top, arc_cx, y_top, r);
            let d_bot = sd_capsule(
                px,
                py,
                (arc_cx - 3.5 * s).max(x_tip),
                y_bot,
                arc_cx,
                y_bot,
                r,
            );
            // Right semicircle arc (x >= arc_cx)
            let d_arc = if px >= arc_cx {
                ((px - arc_cx).hypot(py - arc_cy) - arc_r).abs() - r
            } else {
                let d_a = (px - arc_cx).hypot(py - y_top) - r;
                let d_b = (px - arc_cx).hypot(py - y_bot) - r;
                d_a.min(d_b)
            };
            let head = 3.2 * s;
            let d_head = sd_capsule(px, py, x_tip, y_top, x_tip + head, y_top - head, r).min(
                sd_capsule(px, py, x_tip, y_top, x_tip + head, y_top + head, r),
            );
            d_top.min(d_bot).min(d_arc).min(d_head)
        }
        Icon::Copy => {
            // Front rounded square (bottom-left) + back peeking corner (top-right), all straight edges snapped.
            let m = edge(2.5).max(1.0);
            let split = edge(7.0);
            let far = nf - m;
            let front_r = nf - split;
            let rad = (1.8 * s).max(1.2);
            let d_front = sd_rect_outline_snapped(px, py, m, split, front_r, far, st, rad);
            let d_back_full = sd_rect_outline_snapped(px, py, split, m, far, front_r, st, rad);
            // Clip the back square so it doesn't cross inside the front square.
            let front_fill = sd_rounded_box(
                px - (m + front_r) * 0.5,
                py - (split + far) * 0.5,
                (front_r - m) * 0.5,
                (far - split) * 0.5,
                rad,
            );
            let d_back = d_back_full.max(-(front_fill - 0.5));
            d_front.min(d_back)
        }
        Icon::CopyPath => {
            // Horizontal chain-link icon: snapped left/right link halves and center connector.
            let y_top = sl(6.5);
            let y_bot = sh(13.5);
            let y_mid = sc(10.0);
            let rad = (y_bot - y_top) * 0.5;
            let cy = (y_top + y_bot) * 0.5;
            let x_l_arc = edge(2.5).max(1.0) + r + rad;
            let x_l_end = edge(8.5);
            let x_r_arc = nf - edge(2.5).max(1.0) - r - rad;
            let x_r_start = edge(11.5);
            let d_left_arc = if px <= x_l_arc {
                ((px - x_l_arc).hypot(py - cy) - rad).abs() - r
            } else {
                let d_a = (px - x_l_arc).hypot(py - y_top) - r;
                let d_b = (px - x_l_arc).hypot(py - y_bot) - r;
                d_a.min(d_b)
            };
            let d_right_arc = if px >= x_r_arc {
                ((px - x_r_arc).hypot(py - cy) - rad).abs() - r
            } else {
                let d_a = (px - x_r_arc).hypot(py - y_top) - r;
                let d_b = (px - x_r_arc).hypot(py - y_bot) - r;
                d_a.min(d_b)
            };
            let d_left_bars = sd_capsule(px, py, x_l_arc, y_top, x_l_end, y_top, r)
                .min(sd_capsule(px, py, x_l_arc, y_bot, x_l_end, y_bot, r));
            let d_right_bars = sd_capsule(px, py, x_r_start, y_top, x_r_arc, y_top, r)
                .min(sd_capsule(px, py, x_r_start, y_bot, x_r_arc, y_bot, r));
            let d_bridge = sd_capsule(px, py, edge(7.0), y_mid, edge(13.0), y_mid, r);
            d_left_arc
                .min(d_left_bars)
                .min(d_right_arc)
                .min(d_right_bars)
                .min(d_bridge)
        }
        Icon::Save => {
            // Floppy disk with snapped outer frame, top label cutout, bottom shutter.
            let m = edge(2.5).max(1.0);
            let far = nf - m;
            let rad = (1.8 * s).max(1.2);
            let d_outer = sd_rect_outline_snapped(px, py, m, m, far, far, st, rad);
            // Top inner slot (snapped)
            let sx0 = edge(6.0);
            let sx1 = edge(13.5);
            let sy1 = edge(8.0);
            let d_top = sd_capsule(px, py, sx0 + r, m + r, sx0 + r, sy1 - r, r)
                .min(sd_capsule(px, py, sx1 - r, m + r, sx1 - r, sy1 - r, r))
                .min(sd_capsule(px, py, sx0 + r, sy1 - r, sx1 - r, sy1 - r, r));
            // Bottom inner slot (snapped)
            let bx0 = edge(6.0);
            let bx1 = nf - bx0;
            let by0 = edge(11.5);
            let d_bot = sd_capsule(px, py, bx0 + r, by0 + r, bx1 - r, by0 + r, r)
                .min(sd_capsule(px, py, bx0 + r, by0 + r, bx0 + r, far - r, r))
                .min(sd_capsule(px, py, bx1 - r, by0 + r, bx1 - r, far - r, r));
            d_outer.min(d_top).min(d_bot)
        }
        Icon::Delete => {
            // Trash bin: snapped lid, top handle, bin outline, two inner ribs.
            let y_lid = sl(5.0);
            let y_handle = sl(2.5);
            let x_lid_l = edge(3.0) + r;
            let x_lid_r = nf - edge(3.0) - r;
            let x_han_l = edge(7.5) + r;
            let x_han_r = nf - edge(7.5) - r;
            let bin_l = edge(4.5);
            let bin_r = nf - bin_l;
            let bin_b = nf - edge(2.5).max(1.0);
            let d_lid = sd_capsule(px, py, x_lid_l, y_lid, x_lid_r, y_lid, r);
            let d_handle = sd_capsule(px, py, x_han_l, y_handle, x_han_r, y_handle, r)
                .min(sd_capsule(px, py, x_han_l, y_handle, x_han_l, y_lid, r))
                .min(sd_capsule(px, py, x_han_r, y_handle, x_han_r, y_lid, r));
            let d_bin = sd_rect_outline_snapped(
                px,
                py,
                bin_l,
                y_lid - r,
                bin_r,
                bin_b,
                st,
                (1.8 * s).max(1.2),
            );
            let rib_t = y_lid + st + (1.5 * s).round();
            let rib_b = (bin_b - st - (1.5 * s).round()).max(rib_t);
            let rx_l = sc(8.2);
            let rx_r = nf - rx_l;
            let d_ribs = sd_capsule(px, py, rx_l, rib_t, rx_l, rib_b, r * 0.85).min(sd_capsule(
                px,
                py,
                rx_r,
                rib_t,
                rx_r,
                rib_b,
                r * 0.85,
            ));
            d_lid.min(d_handle).min(d_bin).min(d_ribs)
        }
        Icon::Back => {
            // Left arrow: snapped horizontal shaft + symmetric chevron.
            let cy = sc(10.0);
            let x_tip = edge(3.5) + r;
            let x_end = nf - edge(3.5) - r;
            let head = 4.8 * s;
            sd_capsule(px, py, x_tip, cy, x_end, cy, r)
                .min(sd_capsule(px, py, x_tip, cy, x_tip + head, cy - head, r))
                .min(sd_capsule(px, py, x_tip, cy, x_tip + head, cy + head, r))
        }
        Icon::Prev | Icon::Next => {
            let px = if icon == Icon::Next { nf - px } else { px };
            let cy = nf * 0.5;
            let x_tip = 7.0 * s;
            let x_wing = 12.6 * s;
            let dy = 5.4 * s;
            sd_capsule(px, py, x_wing, cy - dy, x_tip, cy, r).min(sd_capsule(
                px,
                py,
                x_wing,
                cy + dy,
                x_tip,
                cy,
                r,
            ))
        }
        Icon::History => {
            // Clock circle + snapped vertical hand + angled minute hand.
            let cx = sc(10.0);
            let cy = sc(10.0);
            let rad = (7.2 * s).min(nf * 0.5 - r - 0.5);
            let d_ring = (sd_circle(px - cx, py - cy, rad)).abs() - r;
            let d_v = sd_capsule(px, py, cx, cy - rad * 0.58, cx, cy, r * 0.9);
            let d_h = sd_capsule(px, py, cx, cy, cx + rad * 0.45, cy + rad * 0.3, r * 0.9);
            d_ring.min(d_v).min(d_h)
        }
        Icon::Settings => {
            // Reuse the widget gear SDF.
            let gear_sz = (15.5 * s).min(nf - 1.0);
            sd_gear(px - nf * 0.5, py - nf * 0.5, gear_sz)
        }
        Icon::Edit => {
            // Crisp diagonal pencil.
            let tip = (3.5 * s, 16.5 * s);
            let mid = (6.6 * s, 13.4 * s);
            let top = (14.6 * s, 5.4 * s);
            let off = 1.9 * s * std::f32::consts::FRAC_1_SQRT_2;
            let a = (mid.0 - off, mid.1 - off);
            let b = (top.0 - off, top.1 - off);
            let c = (top.0 + off, top.1 + off);
            let d = (mid.0 + off, mid.1 + off);
            sd_capsule(px, py, a.0, a.1, b.0, b.1, r * 0.9)
                .min(sd_capsule(px, py, b.0, b.1, c.0, c.1, r * 0.9))
                .min(sd_capsule(px, py, c.0, c.1, d.0, d.1, r * 0.9))
                .min(sd_capsule(px, py, d.0, d.1, a.0, a.1, r * 0.85))
                .min(sd_capsule(px, py, tip.0, tip.1, a.0, a.1, r * 0.9))
                .min(sd_capsule(px, py, tip.0, tip.1, d.0, d.1, r * 0.9))
        }
        Icon::Check => {
            // Smooth checkmark (replaces "✓" glyph in menus).
            sd_capsule(px, py, 3.8 * s, 10.6 * s, 8.1 * s, 14.8 * s, r).min(sd_capsule(
                px,
                py,
                8.1 * s,
                14.8 * s,
                16.2 * s,
                5.6 * s,
                r,
            ))
        }
        Icon::Search => {
            let cx = 8.8 * s;
            let cy = 8.8 * s;
            let rad = 5.0 * s;
            let ring = (sd_circle(px - cx, py - cy, rad)).abs() - r;
            let h0 = cx + rad * std::f32::consts::FRAC_1_SQRT_2;
            let h1 = 16.5 * s;
            let handle = sd_capsule(px, py, h0, h0, h1, h1, r);
            ring.min(handle)
        }
        Icon::Clear => {
            let lo = 5.5 * s;
            let hi = 14.5 * s;
            sd_capsule(px, py, lo, lo, hi, hi, r).min(sd_capsule(px, py, hi, lo, lo, hi, r))
        }
    }
}

/// Composite a cached `n x n` icon alpha mask centered in `area` onto BGRA buffer `buf`.
#[allow(clippy::too_many_arguments)]
pub fn composite_mask(
    buf: &mut [u8],
    w: i32,
    h: i32,
    clip: Clip,
    area: Area,
    mask: &[u8],
    n: i32,
    fg_rgb: u32,
) {
    if n <= 0 || w <= 0 || h <= 0 || mask.len() < (n * n) as usize {
        return;
    }
    let ox = area.x + (area.w - n) / 2;
    let oy = area.y + (area.h - n) / 2;
    let dst_rect = Area::new(ox, oy, n, n);
    let Some((x0, y0, x1, y1)) = clip_bounds(w, h, clip, dst_rect) else {
        return;
    };
    let bgr = rgb_to_bgr(fg_rgb);
    let stride = w as usize;
    let pixels = buf.as_chunks_mut::<4>().0;
    for y in y0..y1 {
        let my = (y - oy) as usize * n as usize;
        let row = &mut pixels[y as usize * stride..][..stride];
        for x in x0..x1 {
            if clip.excluded(x, y) {
                continue;
            }
            let a = mask[my + (x - ox) as usize];
            blend_u8(&mut row[x as usize], bgr, a);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::scaled;
    use crate::library::{
        editor::{self, Doc, Editor, Mark, Style, Tool, bar::Bar, render::Render},
        layout::{Action, Grid},
        paint::{self, Surface},
    };
    use screenz_core::Bgra8Image;
    use std::collections::HashSet;
    use std::sync::Arc;

    #[test]
    fn smooth_shapes_have_256_edge_levels_and_symmetric_corners_at_five_scales() {
        for dpi in [96, 120, 144, 168, 192] {
            let d = |n| scaled(n, dpi);
            let (w, h) = (d(80), d(60));
            let mut buf = vec![0u8; (w * h * 4) as usize];
            let r = Area::new(d(8), d(8), d(64), d(44));
            let rad = d(12) as f32;
            fill_rounded_rect(&mut buf, w, h, Clip::full(w, h), r, 0xffffff, rad);

            let px = |x: i32, y: i32| buf[((y * w + x) * 4) as usize];
            // Check 4-way corner symmetry across the entire rounded rect.
            let mut levels = HashSet::new();
            for ly in 0..r.h {
                for lx in 0..r.w {
                    let tl = px(r.x + lx, r.y + ly);
                    let tr = px(r.right() - 1 - lx, r.y + ly);
                    let bl = px(r.x + lx, r.bottom() - 1 - ly);
                    let br = px(r.right() - 1 - lx, r.bottom() - 1 - ly);
                    assert_eq!(tl, tr, "dpi={dpi} ({lx},{ly}) TL!=TR");
                    assert_eq!(tl, bl, "dpi={dpi} ({lx},{ly}) TL!=BL");
                    assert_eq!(tl, br, "dpi={dpi} ({lx},{ly}) TL!=BR");
                    if tl > 0 && tl < 255 {
                        levels.insert(tl);
                    }
                }
            }
            // Quarter-circle octant at 96 DPI has ~7 unique boundary distances, scaling up with DPI.
            assert!(
                levels.len() >= 6,
                "dpi={dpi} expected smooth 256-level antialiasing, got only {} intermediate levels",
                levels.len()
            );
            // Verify fine 256-level precision (not coarse 9-level supersampling).
            let fine = levels
                .iter()
                .any(|&v| (0..=9).all(|k| (i32::from(v) - k * 255 / 9).abs() >= 2));
            assert!(fine, "dpi={dpi} levels look quantized: {levels:?}");

            // Also test circle and ring smoothness and symmetry.
            buf.fill(0);
            let cx = w as f32 * 0.5;
            let cy = h as f32 * 0.5;
            stroke_ring(
                &mut buf,
                w,
                h,
                Clip::full(w, h),
                cx,
                cy,
                d(13) as f32,
                d(2) as f32,
                0xffffff,
            );
            let mut ring_levels = HashSet::new();
            for y in 0..h {
                for x in 0..w {
                    let a = buf[((y * w + x) * 4) as usize];
                    let b = buf[((y * w + (w - 1 - x)) * 4) as usize];
                    let c = buf[(((h - 1 - y) * w + x) * 4) as usize];
                    assert_eq!(a, b, "ring X symmetry dpi={dpi}");
                    assert_eq!(a, c, "ring Y symmetry dpi={dpi}");
                    if a > 0 && a < 255 {
                        ring_levels.insert(a);
                    }
                }
            }
            assert!(
                ring_levels.len() >= 15,
                "dpi={dpi} ring levels={}",
                ring_levels.len()
            );
        }
    }

    #[test]
    fn icons_have_exact_stroke_and_full_pixel_straight_edges_at_five_scales() {
        let all = [
            Icon::Select,
            Icon::Crop,
            Icon::Arrow,
            Icon::Box,
            Icon::Text,
            Icon::Blur,
            Icon::Eyedropper,
            Icon::Undo,
            Icon::Redo,
            Icon::Copy,
            Icon::CopyPath,
            Icon::Save,
            Icon::Delete,
            Icon::Back,
            Icon::Prev,
            Icon::Next,
            Icon::History,
            Icon::Settings,
            Icon::Edit,
            Icon::Check,
        ];
        for (dpi, expected_stroke) in [(96, 2), (120, 2), (144, 2), (168, 3), (192, 3)] {
            assert_eq!(icon_stroke_px(dpi), expected_stroke);
            let n = scaled(20, dpi);
            for icon in all {
                let mask = rasterize_icon(icon, n, dpi);
                let ink = mask.iter().filter(|&&a| a > 128).count();
                assert!(
                    ink >= 10,
                    "{icon:?} at dpi={dpi} had too little ink ({ink})"
                );
            }
            // Check crisp full-pixel straight edges (0 or 255 only, exact stroke thickness)
            // on Box (vertical & horizontal midlines), Text (vertical stem), Back (horizontal shaft).
            let box_mask = rasterize_icon(Icon::Box, n, dpi);
            let mid = n / 2;
            let mut h_runs = 0;
            for x in 0..n {
                let a = box_mask[(mid * n + x) as usize];
                assert!(
                    a == 0 || a == 255,
                    "Box vertical edge not on full pixel at dpi={dpi} x={x} a={a}"
                );
                if a == 255 {
                    h_runs += 1;
                }
            }
            assert_eq!(
                h_runs,
                expected_stroke * 2,
                "Box vertical stroke width dpi={dpi}"
            );

            let mut v_runs = 0;
            for y in 0..n {
                let a = box_mask[(y * n + mid) as usize];
                assert!(
                    a == 0 || a == 255,
                    "Box horizontal edge not on full pixel at dpi={dpi} y={y} a={a}"
                );
                if a == 255 {
                    v_runs += 1;
                }
            }
            assert_eq!(
                v_runs,
                expected_stroke * 2,
                "Box horizontal stroke width dpi={dpi}"
            );

            let text_mask = rasterize_icon(Icon::Text, n, dpi);
            let mut stem_w = 0;
            for x in 0..n {
                let a = text_mask[(mid * n + x) as usize];
                assert!(
                    a == 0 || a == 255,
                    "Text stem edge not on full pixel at dpi={dpi} x={x} a={a}"
                );
                if a == 255 {
                    stem_w += 1;
                }
            }
            assert_eq!(stem_w, expected_stroke, "Text stem stroke width dpi={dpi}");

            let back_mask = rasterize_icon(Icon::Back, n, dpi);
            let sample_x = n - scaled(6, dpi);
            let mut shaft_h = 0;
            for y in 0..n {
                let a = back_mask[(y * n + sample_x) as usize];
                assert!(
                    a == 0 || a == 255,
                    "Back shaft edge not on full pixel at dpi={dpi} y={y} a={a}"
                );
                if a == 255 {
                    shaft_h += 1;
                }
            }
            assert_eq!(
                shaft_h, expected_stroke,
                "Back shaft stroke width dpi={dpi}"
            );
        }
    }

    #[test]
    fn toolbar_layout_groups_gaps_and_equal_margins_on_four_grid() {
        for dpi in [96, 120, 144, 168, 192] {
            let d = |n| scaled(n, dpi);
            let mut g = Grid::default();
            let w = d(1200);
            g.layout(w, d(800), dpi);
            let bar = Bar::new(&g);
            // Every tool button is 40x40 logical px.
            for r in bar.tools {
                assert_eq!((r.w, r.h), (d(40), d(40)));
            }
            // Group 1 internal gaps == 4.
            for i in 0..5 {
                let gap = bar.tools[i + 1].x - bar.tools[i].right();
                assert!(
                    (gap - d(4)).abs() <= 1,
                    "group1 gap dpi={dpi} i={i} got {gap}"
                );
            }
            // Group 1 -> Group 2 gap == 12.
            let g12 = bar.tools[6].x - bar.tools[5].right();
            assert!((g12 - d(12)).abs() <= 1, "g1->g2 dpi={dpi} got {g12}");
            // Group 2 [Eyedropper, Palette] internal gap == 4.
            let g2 = bar.tools[7].x - bar.tools[6].right();
            assert!((g2 - d(4)).abs() <= 1, "g2 gap dpi={dpi} got {g2}");
            // Group 2 -> Group 3 gap == 12.
            let g23 = bar.tools[8].x - bar.tools[7].right();
            assert!((g23 - d(12)).abs() <= 1, "g2->g3 dpi={dpi} got {g23}");
            // Group 3 internal gap == 4.
            let g3 = bar.tools[9].x - bar.tools[8].right();
            assert!((g3 - d(4)).abs() <= 1, "g3 gap dpi={dpi} got {g3}");

            // Equal left and right margins (24) and Copy image / Copy path / Save as / Delete gap 8.
            let buttons = g.buttons(true);
            let find = |act| buttons.iter().find(|&&(a, _)| a == act).unwrap().1;
            let back = find(Action::Back);
            let copy = find(Action::Copy);
            let copy_path = find(Action::CopyPath);
            let save = find(Action::Save);
            let del = find(Action::Delete);
            assert_eq!(back.x, w - del.right(), "equal margins dpi={dpi}");
            assert_eq!(back.x, d(24));
            assert_eq!(copy_path.x - copy.right(), d(8));
            assert_eq!(save.x - copy_path.right(), d(8));
            assert_eq!(del.x - save.right(), d(8));

            // Color popup: padding 12, equal color cells, equal width cells.
            assert_eq!(bar.choices[0].x - bar.menu.x, d(12));
            assert_eq!(bar.choices[0].y - bar.menu.y, d(12));
            assert_eq!(bar.menu.right() - bar.choices[4].right(), d(12));
            for i in 1..5 {
                assert_eq!(bar.choices[i].w, bar.choices[0].w);
                assert_eq!(bar.choices[i].h, bar.choices[0].h);
            }
            for i in 6..8 {
                assert_eq!(bar.choices[i].w, bar.choices[5].w);
                assert_eq!(bar.choices[i].h, bar.choices[5].h);
            }
        }
    }

    #[test]
    fn view_matches_saved_image_for_marks_and_live_drag_arrow() {
        let mut src = Bgra8Image::new_zeroed(320, 220).unwrap();
        for px in src.pixels_mut().as_chunks_mut::<4>().0 {
            *px = [245, 240, 235, 255];
        }
        let src = Arc::new(src);
        let arrow = Mark::new(
            Tool::Arrow,
            (40, 170),
            (260, 50),
            Style { color: 0, width: 1 },
        );
        let rect = Mark::new(
            Tool::Box,
            (20, 20),
            (140, 100),
            Style { color: 2, width: 1 },
        );
        let blur = Mark::new(
            Tool::Blur,
            (180, 120),
            (290, 195),
            Style { color: 0, width: 1 },
        );
        let doc = Doc(vec![rect, blur, arrow.clone()]);

        let saved = Render::new(&src, &doc).unwrap().scaled(320, 220).unwrap();
        // Committed view at 100% scale must match saved image pixel-for-pixel.
        let key = crate::history::files::Key {
            ticks: 1,
            width: 320,
            height: 220,
        };
        let mut g = Grid::default();
        g.layout(320, 220, 96);
        let area = Area::new(0, 0, 320, 220);
        let map = editor::Map {
            image: area,
            target: area,
        };
        let ed = Editor::new(key, doc.clone());
        let mut view_surf = Surface::new(320, 220).unwrap();
        ed.paint_canvas(&mut view_surf, &g, map, area, &src)
            .unwrap();
        let view_img = view_surf.pixels();
        for (a, b) in view_img
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(saved.pixels().as_chunks::<4>().0)
        {
            assert_eq!(a[..3], b[..3], "committed view RGB must match saved image");
        }

        // Live-dragged arrow (1:1 scale) uses the exact same SDF as committed Render::new.
        let arrow_doc = Doc(vec![arrow.clone()]);
        let saved_arrow = Render::new(&src, &arrow_doc)
            .unwrap()
            .scaled(320, 220)
            .unwrap();
        let drag_surf = Surface::new(320, 220).unwrap();
        drag_surf.image(area, &src);
        drag_surf.fill_arrow(
            (arrow.a.0 as f32 + 0.5, arrow.a.1 as f32 + 0.5),
            (arrow.b.0 as f32 + 0.5, arrow.b.1 as f32 + 0.5),
            arrow.style.stroke() as f32,
            arrow.style.rgb(),
        );
        let drag_img = drag_surf.pixels();
        for (a, b) in drag_img
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(saved_arrow.pixels().as_chunks::<4>().0)
        {
            assert_eq!(a[..3], b[..3], "live drag arrow RGB must match saved arrow");
        }
        // Verify smooth edges (many intermediate alpha-blended pixels along diagonal shaft/head).
        let mut unique_reds = HashSet::new();
        for px in saved_arrow.pixels().as_chunks::<4>().0 {
            if px[0] != 245 && px[0] != 0x4f {
                unique_reds.insert(px[0]);
            }
        }
        assert!(
            unique_reds.len() >= 20,
            "arrow edges must be smooth, got {}",
            unique_reds.len()
        );
    }

    #[test]
    fn dpi_scale_change_rebuilds_surface_icons_and_backing() {
        let mut img = Bgra8Image::new_zeroed(200, 150).unwrap();
        img.pixels_mut().fill(220);
        let img = Arc::new(img);
        let key = crate::history::files::Key {
            ticks: 1,
            width: 200,
            height: 150,
        };
        let ed = Editor::new(key, Doc::default());
        for (dpi_a, dpi_b) in [(96u32, 144u32), (144, 192), (192, 96)] {
            let mut g = Grid::default();
            let (wa, ha) = (scaled(900, dpi_a), scaled(600, dpi_a));
            g.layout(wa, ha, dpi_a);
            let mut s = Surface::new(wa, ha).unwrap();
            let area = Area::new(0, 0, scaled(200, dpi_a), scaled(150, dpi_a));
            let map = editor::Map {
                image: Area::new(0, 0, 200, 150),
                target: area,
            };
            ed.paint_canvas(&mut s, &g, map, area, &img).unwrap();
            s.icon(
                Area::new(0, 0, scaled(40, dpi_a), scaled(40, dpi_a)),
                Icon::Arrow,
                scaled(20, dpi_a),
                dpi_a,
                paint::WHITE,
            );
            assert!(ed.backing.borrow().is_some());
            assert!(
                s.icon_masks
                    .contains_key(&(Icon::Arrow, scaled(20, dpi_a), dpi_a))
            );

            // Simulate WM_DPICHANGED: drop old Surface & backing, rebuild at dpi_b.
            ed.backing.borrow_mut().take();
            let (wb, hb) = (scaled(900, dpi_b), scaled(600, dpi_b));
            g.layout(wb, hb, dpi_b);
            let mut s2 = Surface::new(wb, hb).unwrap();
            let area_b = Area::new(0, 0, scaled(200, dpi_b), scaled(150, dpi_b));
            let map_b = editor::Map {
                image: Area::new(0, 0, 200, 150),
                target: area_b,
            };
            ed.paint_canvas(&mut s2, &g, map_b, area_b, &img).unwrap();
            s2.icon(
                Area::new(0, 0, scaled(40, dpi_b), scaled(40, dpi_b)),
                Icon::Arrow,
                scaled(20, dpi_b),
                dpi_b,
                paint::WHITE,
            );
            assert!(
                !s2.icon_masks
                    .contains_key(&(Icon::Arrow, scaled(20, dpi_a), dpi_a))
            );
            assert!(
                s2.icon_masks
                    .contains_key(&(Icon::Arrow, scaled(20, dpi_b), dpi_b))
            );
        }
    }

    #[test]
    fn button_states_and_wcag_contrast_pass_minimum() {
        let pairs = [
            ("WHITE on BG", paint::WHITE, paint::BG),
            ("WHITE on CARD", paint::WHITE, paint::CARD),
            ("WHITE on CARD_HOVER", paint::WHITE, paint::CARD_HOVER),
            ("WHITE on CARD_PRESS", paint::WHITE, paint::CARD_PRESS),
            ("WHITE on BLUE", paint::WHITE, paint::BLUE),
            ("WHITE on BLUE_HOVER", paint::WHITE, paint::BLUE_HOVER),
            ("WHITE on BLUE_PRESS", paint::WHITE, paint::BLUE_PRESS),
            ("DIM on BG", paint::DIM, paint::BG),
            ("DIM on CARD", paint::DIM, paint::CARD),
            ("DISABLED_INK on CARD", paint::DISABLED_INK, paint::CARD),
            ("BG on AMBER", paint::BG, 0xffb020),
            ("Delete hover on CARD_HOVER", 0xffb8bc, paint::CARD_HOVER),
            ("Muted startup on BG", 0x9eb3c8, paint::BG),
            ("Preview label on light panel", 0x233b54, 0xe9eef4),
            ("Settings button WHITE on 0x24538f", paint::WHITE, 0x24538f),
        ];
        for (name, fg, bg) in pairs {
            let ratio = contrast_ratio(fg, bg);
            assert!(
                ratio >= 4.5,
                "{name}: contrast {ratio:.2} < 4.5 (fg=#{fg:06x}, bg=#{bg:06x})"
            );
        }

        // Render all 6 button states and verify each state is visually distinct.
        let r = Area::new(4, 4, 40, 40);
        let states = [
            (paint::CARD, paint::WHITE, false),        // Normal
            (paint::CARD_HOVER, paint::WHITE, false),  // Hover
            (paint::CARD_PRESS, paint::WHITE, false),  // Pressed
            (paint::BLUE, paint::WHITE, false),        // Selected
            (paint::CARD, paint::DISABLED_INK, false), // Disabled
            (paint::CARD, paint::WHITE, true),         // Focus
        ];
        let rendered: Vec<Vec<u8>> = states
            .iter()
            .map(|&(bg, fg, focus)| {
                let mut s = Surface::new(48, 48).unwrap();
                s.fill(Area::new(0, 0, 48, 48), paint::BG, 0);
                s.fill(r, bg, 8);
                if focus {
                    s.focus_ring(r, 8, 96);
                }
                s.icon(r, Icon::Arrow, 20, 96, fg);
                s.pixels().pixels().to_vec()
            })
            .collect();
        for i in 0..rendered.len() {
            for j in (i + 1)..rendered.len() {
                assert_ne!(
                    rendered[i], rendered[j],
                    "button states {i} and {j} must differ"
                );
            }
        }
    }

    #[test]
    fn short_arrow_never_extends_behind_start() {
        let ax = 40.0f32;
        let ay = 40.0f32;
        let bx = 44.0f32;
        let by = 40.0f32;
        let g = ArrowGeom::new(ax, ay, bx, by, 6.0);
        assert!(g.left.0 >= ax, "head left.x {} < start {}", g.left.0, ax);
        assert!(g.right.0 >= ax, "head right.x {} < start {}", g.right.0, ax);
        assert!(g.sx >= ax && g.sx <= bx);
        let mut px = vec![0u8; 80 * 80 * 4];
        fill_arrow(
            &mut px,
            80,
            80,
            Clip::full(80, 80),
            ax,
            ay,
            bx,
            by,
            6.0,
            0xff0000,
        );
        for y in 0..80i32 {
            for x in 0..35i32 {
                let i = ((y * 80 + x) * 4) as usize;
                assert_eq!(
                    px[i + 2],
                    0,
                    "unexpected red pixel behind start at ({x},{y})"
                );
            }
        }
    }

    #[test]
    fn surface_darken_reduces_rgb_by_eight_percent() {
        let s = Surface::new(16, 16).unwrap();
        s.fill(Area::new(0, 0, 16, 16), 0x64c8fa, 0);
        s.darken(0.08);
        let img = s.pixels();
        let px = &img.pixels()[0..4];
        // Expected 92 % of (0x64=100, 0xc8=200, 0xfa=250) -> (92, 184, 230).
        assert_eq!(px[2], 92);
        assert_eq!(px[1], 184);
        assert_eq!(px[0], 230);
    }
}

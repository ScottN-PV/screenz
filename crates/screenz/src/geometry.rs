use screenz_core::Rect;

pub type Point = (i32, i32);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Edge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    pub const ALL: [Self; 4] = [Self::Top, Self::Bottom, Self::Left, Self::Right];
    pub fn vertical(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
    fn axes(self, r: Rect) -> (i32, i32, i32, i32) {
        if self.vertical() {
            (r.y, r.bottom(), r.x, r.right())
        } else {
            (r.x, r.right(), r.y, r.bottom())
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    pub display: String,
    pub edge: Edge,
    pub position: u32,
}
impl Default for Anchor {
    fn default() -> Self {
        Self {
            display: String::new(),
            edge: Edge::Top,
            position: 5000,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub name: String,
    pub bounds: Rect,
    pub work: Rect,
    pub dpi: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    Region,
    Scroll,
    Settings,
    Grip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabSize {
    pub width: i32,
    pub depth: i32,
}

impl Default for TabSize {
    fn default() -> Self {
        Self {
            width: 150,
            depth: 26,
        }
    }
}

impl TabSize {
    /// Total scale relative to Medium (150) at 96 DPI.
    pub fn scale(self, dpi: u32) -> f64 {
        (f64::from(self.width.clamp(96, 320)) * f64::from(dpi.clamp(48, 768))) / (150.0 * 96.0)
    }
}

fn nearest_with_parity(target: f64, parity: i32, min_val: i32) -> i32 {
    let mut best = min_val;
    if (best & 1) != (parity & 1) {
        best += 1;
    }
    let mut best_diff = (f64::from(best) - target).abs();
    let limit = target.ceil() as i32 + 2;
    let mut v = best + 2;
    while v <= limit {
        let diff = (f64::from(v) - target).abs();
        if diff < best_diff {
            best = v;
            best_diff = diff;
        }
        v += 2;
    }
    best
}

/// Snapped device-pixel metrics for one `(TabSize, dpi)` pair.
/// Guarantees four equal gaps and straight edges of icons and symbols on full device pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    pub length: i32,
    pub depth: i32,
    pub strip_depth: i32,
    pub flare: i32,
    pub gap: i32,
    pub icon: i32,
    pub gear: i32,
    pub margin_y: i32,
    pub grip_gap_y: i32,
    pub stroke: i32,
    pub arrow_stroke: i32,
    pub grip_w: i32,
    pub grip_sep: i32,
    pub size: TabSize,
    pub dpi: u32,
    pub zones: [bool; 2],
}

impl Metrics {
    #[cfg(test)]
    pub fn new(size: TabSize, dpi: u32) -> Self {
        Self::new_with_zones(size, dpi, [true, true])
    }

    pub fn new_with_zones(size: TabSize, dpi: u32, zones: [bool; 2]) -> Self {
        let dpi = dpi.clamp(48, 768);
        let s = size.scale(dpi);
        let icon = (24.0 * s).round().max(8.0) as i32;
        let gear = (14.0 * s).round().max(6.0) as i32;
        let flare = (12.0 * s).round().max(4.0) as i32;
        let margin_y = (8.0 * s).round().max(2.0) as i32;
        let depth = icon + 2 * margin_y;
        let gap = ((118.0 * s - f64::from(2 * icon + gear)) / 4.0)
            .round()
            .max(2.0) as i32;
        let icon_count = i32::from(zones[0]) + i32::from(zones[1]);
        let gap_count = 2 + icon_count;
        let body = gap_count * gap + icon_count * icon + gear;
        let length = 2 * flare + body;
        let strip_depth = (5.0 * s).round().max(3.0) as i32;
        let grip_gap_y = (2.0 * s).round().max(1.0) as i32;
        let stroke = (1.5 * s).round().max(1.0) as i32;
        let arrow_stroke = nearest_with_parity(1.5 * s, icon, 1);
        let grip_w = (1.5 * s).round().max(1.0) as i32;
        let grip_sep = nearest_with_parity(2.0 * s, gear, 1);
        Self {
            length,
            depth,
            strip_depth,
            flare,
            gap,
            icon,
            gear,
            margin_y,
            grip_gap_y,
            stroke,
            arrow_stroke,
            grip_w,
            grip_sep,
            size,
            dpi,
            zones,
        }
    }

    pub fn scale(self) -> f32 {
        self.size.scale(self.dpi) as f32
    }

    pub fn body_left(self) -> i32 {
        self.flare
    }
    pub fn region_start(self) -> i32 {
        self.flare + self.gap
    }
    pub fn region_end(self) -> i32 {
        if self.zones[0] {
            self.region_start() + self.icon
        } else {
            self.flare
        }
    }
    pub fn gear_start(self) -> i32 {
        if self.zones[0] {
            self.region_end() + self.gap
        } else {
            self.flare + self.gap
        }
    }
    pub fn gear_end(self) -> i32 {
        self.gear_start() + self.gear
    }
    pub fn gear_center(self) -> f32 {
        (self.gear_start() + self.gear_end()) as f32 * 0.5
    }
    pub fn scroll_start(self) -> i32 {
        self.gear_end() + self.gap
    }
    pub fn scroll_end(self) -> i32 {
        if self.zones[1] {
            self.scroll_start() + self.icon
        } else {
            self.gear_end()
        }
    }
    pub fn body_right(self) -> i32 {
        if self.zones[1] {
            self.scroll_end() + self.gap
        } else {
            self.gear_end() + self.gap
        }
    }
    pub fn icon_across_start(self) -> i32 {
        self.margin_y
    }
    pub fn icon_across_end(self) -> i32 {
        self.margin_y + self.icon
    }
    pub fn gear_across_start(self) -> i32 {
        self.margin_y
    }
    pub fn gear_across_end(self) -> i32 {
        self.margin_y + self.gear
    }
    pub fn grip_across_start(self) -> i32 {
        self.gear_across_end() + self.grip_gap_y
    }
    pub fn grip_across_end(self) -> i32 {
        self.icon_across_end()
    }
    pub fn mid_left(self) -> i32 {
        if self.zones[0] {
            self.region_end() + self.gap / 2
        } else {
            self.body_left()
        }
    }
    pub fn mid_right(self) -> i32 {
        if self.zones[1] {
            self.scroll_start() - self.gap / 2
        } else {
            self.body_right()
        }
    }
    pub fn gear_grip_split(self) -> i32 {
        (self.gear_across_end() + self.grip_across_start()) / 2
    }
    #[cfg(test)]
    pub fn gaps(self) -> [i32; 4] {
        [
            self.region_start() - self.body_left(),
            self.gear_start() - self.region_end(),
            self.scroll_start() - self.gear_end(),
            self.body_right() - self.scroll_end(),
        ]
    }
    /// Center `(along, across)` and radius in device pixels of the rest-state amber update dot.
    pub fn rest_dot(self) -> (f32, f32, f32) {
        let r = self.strip_depth as f32 * 0.5;
        let sx = self.length as f32 / 142.0;
        let along = (126.0 * sx + 2.0 * sx + r).min(self.length as f32 - r);
        (along, r, r)
    }

    pub fn open_sdf(self, along: f32, across: f32) -> f32 {
        let half = self.length as f32 * 0.5;
        let u = along.min(self.length as f32 - along);
        let y = across;
        let flare = self.flare as f32;
        let flare_y = flare;
        let depth = self.depth as f32;
        let cr = (14.0 * self.scale())
            .min(depth - flare_y)
            .min(half - flare)
            .max(1.0);
        let corner_y = depth - cr;
        let corner_x = flare + cr;

        if y < 0.0 {
            return -y;
        }

        let inside = if y > depth || u < 0.0 {
            false
        } else if u >= corner_x {
            true
        } else if u < flare {
            if y >= flare_y {
                false
            } else {
                let t = (y / flare_y).sqrt();
                let bx = flare * (2.0 * t - t * t);
                u >= bx
            }
        } else if y <= corner_y {
            true
        } else {
            // Solve cx(t) = flare + cr * (18t^2 - 4t^3) / 14 = u.
            let target = (u - flare) * 14.0 / cr;
            let mut t = ((u - flare) / cr).clamp(0.0, 1.0).sqrt();
            for _ in 0..6 {
                let f = t * t * (18.0 - 4.0 * t) - target;
                let df = (36.0 * t - 12.0 * t * t).max(1e-5);
                t = (t - f / df).clamp(0.0, 1.0);
            }
            let cy = corner_y + cr * (t * (24.0 + t * (-6.0 - 4.0 * t))) / 14.0;
            y <= cy
        };

        // Exact distance to the four connected boundary pieces (flare, vertical side, corner, bottom).
        let mut dist = seg_dist(u, y, corner_x, depth, half, depth);
        dist = dist.min(seg_dist(u, y, flare, flare_y, flare, corner_y));
        if u < flare + dist + 1.0 && y < flare_y + dist + 1.0 {
            let d_flare = bezier_dist(
                u,
                y,
                |t| (flare * (2.0 * t - t * t), flare_y * t * t),
                |t| (2.0 * flare * (1.0 - t), 2.0 * flare_y * t),
                |_| (-2.0 * flare, 2.0 * flare_y),
            );
            dist = dist.min(d_flare);
        }
        if u < corner_x + dist + 1.0 && y > corner_y - dist - 1.0 {
            let k = cr / 14.0;
            let d_corner = bezier_dist(
                u,
                y,
                |t| {
                    (
                        flare + k * t * t * (18.0 - 4.0 * t),
                        corner_y + k * t * (24.0 + t * (-6.0 - 4.0 * t)),
                    )
                },
                |t| {
                    (
                        k * t * (36.0 - 12.0 * t),
                        k * (24.0 - 12.0 * t - 12.0 * t * t),
                    )
                },
                |t| (k * (36.0 - 24.0 * t), k * (-12.0 - 24.0 * t)),
            );
            dist = dist.min(d_corner);
        }
        if inside { -dist } else { dist }
    }

    pub fn strip_sdf(self, along: f32, across: f32) -> f32 {
        let half = self.length as f32 * 0.5;
        let u = along.min(self.length as f32 - along);
        let y = across;
        let sx = self.length as f32 / 142.0;
        let sd = self.strip_depth as f32;
        let x0 = 16.0 * sx;
        let x3 = 27.0 * sx;

        if y < 0.0 {
            return -y;
        }

        let inside = if y > sd || u < x0 {
            false
        } else if u >= x3 {
            true
        } else {
            // Solve x(t) = sx * (16 + 12t - 9t^2 + 8t^3) = u.
            let target = u / sx - 16.0;
            let mut t = ((u - x0) / (x3 - x0)).clamp(0.0, 1.0);
            for _ in 0..6 {
                let f = t * (12.0 + t * (-9.0 + 8.0 * t)) - target;
                let df = (12.0 - 18.0 * t + 24.0 * t * t).max(1e-5);
                t = (t - f / df).clamp(0.0, 1.0);
            }
            let cy = sd * t * t * (3.0 - 2.0 * t);
            y <= cy
        };

        let mut dist = seg_dist(u, y, x3, sd, half, sd);
        if u < x3 + dist + 1.0 {
            let d_curve = bezier_dist(
                u,
                y,
                |t| {
                    (
                        sx * (16.0 + t * (12.0 + t * (-9.0 + 8.0 * t))),
                        sd * t * t * (3.0 - 2.0 * t),
                    )
                },
                |t| {
                    (
                        sx * (12.0 - 18.0 * t + 24.0 * t * t),
                        sd * 6.0 * t * (1.0 - t),
                    )
                },
                |t| (sx * (-18.0 + 48.0 * t), sd * (6.0 - 12.0 * t)),
            );
            dist = dist.min(d_curve);
        }
        if inside { -dist } else { dist }
    }

    pub fn rest_dot_sdf(self, along: f32, across: f32) -> f32 {
        let (cx, cy, r) = self.rest_dot();
        (along - cx).hypot(across - cy) - r
    }
}

fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * h).hypot(pay - bay * h)
}

fn bezier_dist(
    px: f32,
    py: f32,
    pos: impl Fn(f32) -> (f32, f32),
    vel: impl Fn(f32) -> (f32, f32),
    acc: impl Fn(f32) -> (f32, f32),
) -> f32 {
    let mut best_t = 0.0f32;
    let mut best_d2 = f32::INFINITY;
    for i in 0..=8 {
        let t = i as f32 / 8.0;
        let (bx, by) = pos(t);
        let d2 = (bx - px) * (bx - px) + (by - py) * (by - py);
        if d2 < best_d2 {
            best_d2 = d2;
            best_t = t;
        }
    }
    let mut t = best_t;
    for _ in 0..5 {
        let (bx, by) = pos(t);
        let (vx, vy) = vel(t);
        let (ax, ay) = acc(t);
        let dx = bx - px;
        let dy = by - py;
        let g = dx * vx + dy * vy;
        let h = vx * vx + vy * vy + dx * ax + dy * ay;
        if h > 1e-6 {
            let next = (t - g / h).clamp(0.0, 1.0);
            let (nx, ny) = pos(next);
            let nd2 = (nx - px) * (nx - px) + (ny - py) * (ny - py);
            if nd2 <= best_d2 {
                best_d2 = nd2;
                t = next;
                continue;
            }
        }
        break;
    }
    best_d2.sqrt()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub rect: Rect,
    pub edge: Edge,
    pub dpi: u32,
    pub size: TabSize,
    pub zones: [bool; 2],
}

impl Layout {
    pub fn metrics(self) -> Metrics {
        Metrics::new_with_zones(self.size, self.dpi, self.zones)
    }

    /// Visible widget rectangle for a reveal progress in `0.0..=1.0`, anchored to the screen edge.
    pub fn visible_rect(self, progress: f32) -> Rect {
        let m = self.metrics();
        let p = progress.clamp(0.0, 1.0);
        let vis = if p <= 0.0 {
            m.strip_depth
        } else if p >= 1.0 {
            m.depth
        } else {
            (m.strip_depth as f32 + (m.depth - m.strip_depth) as f32 * p)
                .round()
                .clamp(m.strip_depth as f32, m.depth as f32) as i32
        };
        let r = self.rect;
        match self.edge {
            Edge::Top => Rect::new(r.x, r.y, r.width, vis as u32),
            Edge::Bottom => Rect::new(r.x, r.bottom() - vis, r.width, vis as u32),
            Edge::Left => Rect::new(r.x, r.y, vis as u32, r.height),
            Edge::Right => Rect::new(r.right() - vis, r.y, vis as u32, r.height),
        }
    }

    /// Map a point inside `rect` (which may be a strip or open rect) to `(along, across)` pixel centers.
    pub fn along_across_in(self, rect: Rect, (x, y): Point) -> (f32, f32) {
        let w = rect.width as f32;
        let h = rect.height as f32;
        let xf = x as f32 + 0.5;
        let yf = y as f32 + 0.5;
        match self.edge {
            Edge::Top => (xf, yf),
            Edge::Bottom => (xf, h - yf),
            Edge::Left => (yf, xf),
            Edge::Right => (yf, w - xf),
        }
    }

    pub fn along_across(self, p: Point) -> (f32, f32) {
        self.along_across_in(self.rect, p)
    }

    /// Map a canonical `(along0..along1, across0..across1)` rectangle into screen-oriented local coords in `self.rect`.
    pub fn box_rect(self, along0: i32, along1: i32, across0: i32, across1: i32) -> Rect {
        let m = self.metrics();
        let w_along = (along1 - along0) as u32;
        let h_across = (across1 - across0) as u32;
        match self.edge {
            Edge::Top => Rect::new(along0, across0, w_along, h_across),
            Edge::Bottom => Rect::new(along0, m.depth - across1, w_along, h_across),
            Edge::Left => Rect::new(across0, along0, h_across, w_along),
            Edge::Right => Rect::new(m.depth - across1, along0, h_across, w_along),
        }
    }

    pub fn alpha(self, p: Point) -> u8 {
        if !(0..self.rect.width as i32).contains(&p.0)
            || !(0..self.rect.height as i32).contains(&p.1)
        {
            return 0;
        }
        let (along, across) = self.along_across(p);
        let sd = self.metrics().open_sdf(along, across);
        ((0.5 - sd).clamp(0.0, 1.0) * 255.0).round() as u8
    }

    pub fn strip_alpha(self, strip_rect: Rect, p: Point) -> u8 {
        if !(0..strip_rect.width as i32).contains(&p.0)
            || !(0..strip_rect.height as i32).contains(&p.1)
        {
            return 0;
        }
        let (along, across) = self.along_across_in(strip_rect, p);
        let sd = self.metrics().strip_sdf(along, across);
        ((0.5 - sd).clamp(0.0, 1.0) * 255.0).round() as u8
    }

    pub fn zone(self, p: Point) -> Option<Zone> {
        if self.alpha(p) == 0 {
            return None;
        }
        let (along, across) = self.along_across(p);
        let m = self.metrics();
        let a = along.floor() as i32;
        let c = across.floor() as i32;
        if a < m.body_left() || a >= m.body_right() {
            return None;
        }
        if self.zones[0] && a < m.mid_left() {
            Some(Zone::Region)
        } else if self.zones[1] && a >= m.mid_right() {
            Some(Zone::Scroll)
        } else if c < m.gear_grip_split() {
            Some(Zone::Settings)
        } else {
            Some(Zone::Grip)
        }
    }
}

pub fn scaled(units: i32, dpi: u32) -> i32 {
    (units * dpi.clamp(48, 768) as i32 + 48) / 96
}

// Remove intervals that border another display. A candidate must fit in full.
fn segments(screens: &[Screen], screen: &Screen, edge: Edge) -> Vec<(i32, i32)> {
    let (_, _, c, d) = edge.axes(screen.bounds);
    let (a, b, _, _) = edge.axes(screen.work);
    let mut spans = vec![(a, b)];
    for other in screens {
        let (lo, hi, start, end) = edge.axes(other.bounds);
        let adjacent = if matches!(edge, Edge::Left | Edge::Top) {
            end == c
        } else {
            start == d
        };
        if !adjacent {
            continue;
        }
        spans = spans
            .into_iter()
            .flat_map(|(l, r)| [(l, r.min(lo)), (l.max(hi), r)])
            .filter(|(l, r)| l < r)
            .collect();
    }
    spans
}

#[cfg(test)]
pub fn place(
    screens: &[Screen],
    saved: &Anchor,
    drag: Option<Point>,
    size: TabSize,
) -> Option<(Anchor, Layout)> {
    place_with_zones(screens, saved, drag, size, [true, true])
}

pub fn place_with_zones(
    screens: &[Screen],
    saved: &Anchor,
    drag: Option<Point>,
    size: TabSize,
    zones: [bool; 2],
) -> Option<(Anchor, Layout)> {
    let primary = screens.first()?;
    let target = screens
        .iter()
        .find(|s| s.name == saved.display)
        .unwrap_or(primary);
    let mut best = None;
    let mut score = i64::MAX;
    for screen in screens {
        let dpi = screen.dpi.clamp(48, 768);
        let metrics = Metrics::new_with_zones(size, dpi, zones);
        let len = metrics.length;
        let depth = metrics.depth;
        for edge in Edge::ALL {
            let (a, b, _, _) = edge.axes(screen.bounds);
            let (_, _, c, d) = edge.axes(screen.work);
            let low = matches!(edge, Edge::Left | Edge::Top);
            let cross = if low { c } else { d - depth };
            let mut center =
                a + ((i64::from(b - a) * i64::from(saved.position) + 5000) / 10000) as i32;
            let mut penalty = if target.name == screen.name {
                0
            } else {
                1_i64 << 40
            };
            if saved.edge != edge {
                penalty += 1_i64 << 35
            }
            if let Some((x, y)) = drag {
                let (along, across) = if edge.vertical() { (y, x) } else { (x, y) };
                center = along;
                penalty = i64::from(across.abs_diff(if low { c } else { d }));
            }
            for (l, r) in segments(screens, screen, edge) {
                if r - l < len || d - c < depth {
                    continue;
                }
                let start = (center - len / 2).clamp(l, r - len);
                let cost = penalty + i64::from((start + len / 2).abs_diff(center));
                if cost >= score {
                    continue;
                }
                score = cost;
                let rect = if edge.vertical() {
                    Rect::new(cross, start, depth as u32, len as u32)
                } else {
                    Rect::new(start, cross, len as u32, depth as u32)
                };
                let position = ((i64::from(start + len / 2 - a) * 10000 + i64::from(b - a) / 2)
                    / i64::from(b - a)) as u32;
                best = Some((
                    Anchor {
                        display: screen.name.clone(),
                        edge,
                        position,
                    },
                    Layout {
                        rect,
                        edge,
                        dpi,
                        size,
                        zones,
                    },
                ));
            }
        }
    }
    best
}

pub fn region(bounds: Rect, origin: Point, end: Point) -> Option<Rect> {
    let (x, y) = origin;
    let right = bounds.width as i32;
    let bottom = bounds.height as i32;
    if !(0..right).contains(&x) || !(0..bottom).contains(&y) {
        return None;
    }
    let u = end.0.clamp(0, right);
    let v = end.1.clamp(0, bottom);
    let rect = Rect::new(x.min(u), y.min(v), x.abs_diff(u), y.abs_diff(v));
    (!rect.is_empty()).then_some(rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn screens() -> Vec<Screen> {
        vec![
            Screen {
                name: "main".into(),
                bounds: Rect::new(0, 0, 1600, 900),
                work: Rect::new(0, 0, 1600, 900),
                dpi: 144,
            },
            Screen {
                name: "left".into(),
                bounds: Rect::new(-1000, 100, 1000, 700),
                work: Rect::new(-1000, 100, 1000, 700),
                dpi: 96,
            },
        ]
    }

    #[test]
    fn four_equal_gaps_at_five_scales_three_sizes_and_four_edges() {
        let sizes = [
            TabSize {
                width: 120,
                depth: 21,
            },
            TabSize {
                width: 150,
                depth: 26,
            },
            TabSize {
                width: 192,
                depth: 33,
            },
        ];
        for size in sizes {
            for dpi in [96, 120, 144, 168, 192] {
                let s = [Screen {
                    name: "main".into(),
                    bounds: Rect::new(0, 0, 2560, 1440),
                    work: Rect::new(0, 0, 2560, 1440),
                    dpi,
                }];
                for edge in Edge::ALL {
                    let (_, l) = place(
                        &s,
                        &Anchor {
                            edge,
                            ..Default::default()
                        },
                        None,
                        size,
                    )
                    .unwrap();
                    let m = l.metrics();
                    let gaps = m.gaps();
                    assert_eq!(gaps[0], gaps[1], "size={size:?} dpi={dpi} edge={edge:?}");
                    assert_eq!(gaps[1], gaps[2], "size={size:?} dpi={dpi} edge={edge:?}");
                    assert_eq!(gaps[2], gaps[3], "size={size:?} dpi={dpi} edge={edge:?}");
                    assert_eq!(m.body_right(), m.length - m.flare);
                    assert_eq!(
                        (l.rect.width, l.rect.height),
                        if edge.vertical() {
                            (m.depth as u32, m.length as u32)
                        } else {
                            (m.length as u32, m.depth as u32)
                        }
                    );
                    // Verify region, gear, scroll boxes sit strictly inside their matching zones.
                    let reg = l.box_rect(
                        m.region_start(),
                        m.region_end(),
                        m.icon_across_start(),
                        m.icon_across_end(),
                    );
                    let gear = l.box_rect(
                        m.gear_start(),
                        m.gear_end(),
                        m.gear_across_start(),
                        m.gear_across_end(),
                    );
                    let scr = l.box_rect(
                        m.scroll_start(),
                        m.scroll_end(),
                        m.icon_across_start(),
                        m.icon_across_end(),
                    );
                    let grip = l.box_rect(
                        m.gear_start(),
                        m.gear_end(),
                        m.grip_across_start(),
                        m.grip_across_end(),
                    );
                    for (r, expected) in [
                        (reg, Zone::Region),
                        (gear, Zone::Settings),
                        (scr, Zone::Scroll),
                        (grip, Zone::Grip),
                    ] {
                        let center = (r.x + r.width as i32 / 2, r.y + r.height as i32 / 2);
                        assert_eq!(l.zone(center), Some(expected));
                    }
                    // Verify same visual order (Region -> Middle -> Scroll) left-to-right or top-to-bottom.
                    if edge.vertical() {
                        assert!(reg.y < gear.y && gear.y < scr.y);
                    } else {
                        assert!(reg.x < gear.x && gear.x < scr.x);
                    }
                }
            }
        }
    }

    #[test]
    fn medium_top_96_dpi_matches_exact_specification() {
        let m = Metrics::new(TabSize::default(), 96);
        assert_eq!((m.length, m.depth, m.strip_depth), (142, 40, 5));
        assert_eq!((m.body_left(), m.body_right()), (12, 130));
        assert_eq!(m.gaps(), [14, 14, 14, 14]);
        assert_eq!((m.region_start(), m.region_end()), (26, 50));
        assert_eq!((m.gear_start(), m.gear_end()), (64, 78));
        assert_eq!((m.scroll_start(), m.scroll_end()), (92, 116));
        assert_eq!((m.icon_across_start(), m.icon_across_end()), (8, 32));
        assert_eq!((m.gear_across_start(), m.gear_across_end()), (8, 22));
        assert_eq!((m.grip_across_start(), m.grip_across_end()), (24, 32));
        assert_eq!(
            (m.mid_left(), m.mid_right(), m.gear_grip_split()),
            (57, 85, 23)
        );

        let l = Layout {
            rect: Rect::new(0, 0, 142, 40),
            edge: Edge::Top,
            dpi: 96,
            size: TabSize::default(),
            zones: [true, true],
        };
        assert_eq!(l.zone((11, 2)), None);
        assert_eq!(l.zone((12, 20)), Some(Zone::Region));
        assert_eq!(l.zone((56, 20)), Some(Zone::Region));
        assert_eq!(l.zone((57, 22)), Some(Zone::Settings));
        assert_eq!(l.zone((84, 22)), Some(Zone::Settings));
        assert_eq!(l.zone((57, 23)), Some(Zone::Grip));
        assert_eq!(l.zone((84, 39)), Some(Zone::Grip));
        assert_eq!(l.zone((85, 20)), Some(Zone::Scroll));
        assert_eq!(l.zone((129, 20)), Some(Zone::Scroll));
        assert_eq!(l.zone((130, 2)), None);
        assert_eq!(l.zone((-1, 0)), None);
        // Smooth anti-aliased flare edge and crisp solid center.
        assert_eq!(l.alpha((71, 20)), 255);
        assert_eq!(l.alpha((1, 20)), 0);
        assert!((0..12).any(|x| (0..12).any(|y| {
            let a = l.alpha((x, y));
            a > 0 && a < 255
        })));
    }

    #[test]
    fn grips_follow_outer_edges_and_avoid_internal_seams() {
        let screens = screens();
        let size = TabSize::default();
        for (edge, point) in [
            (Edge::Top, (800, 1)),
            (Edge::Bottom, (800, 898)),
            (Edge::Right, (1598, 350)),
            (Edge::Left, (-999, 240)),
        ] {
            let (a, l) = place(&screens, &Anchor::default(), Some(point), size).unwrap();
            assert_eq!(a.edge, edge);
            let m = l.metrics();
            let grip = l.box_rect(
                m.gear_start(),
                m.gear_end(),
                m.grip_across_start(),
                m.grip_across_end(),
            );
            assert_eq!(
                l.zone((
                    grip.x + grip.width as i32 / 2,
                    grip.y + grip.height as i32 / 2
                )),
                Some(Zone::Grip)
            );
            assert_eq!(place(&screens, &a, None, size).unwrap().1, l);
        }
        let (_, l) = place(
            &screens,
            &Anchor {
                edge: Edge::Left,
                ..Default::default()
            },
            None,
            size,
        )
        .unwrap();
        assert!(l.edge != Edge::Left || l.rect.x != 0 || l.rect.bottom() <= 100 || l.rect.y >= 800);
    }

    #[test]
    fn taskbar_and_auto_hide_follow_windows_work_area() {
        let mut screens = screens();
        let screens = &mut screens[..1];
        for inset in [0, 2, 72] {
            for edge in Edge::ALL {
                let work = match edge {
                    Edge::Top => Rect::new(0, inset, 1600, (900 - inset) as u32),
                    Edge::Bottom => Rect::new(0, 0, 1600, (900 - inset) as u32),
                    Edge::Left => Rect::new(inset, 0, (1600 - inset) as u32, 900),
                    Edge::Right => Rect::new(0, 0, (1600 - inset) as u32, 900),
                };
                screens[0].work = work;
                let saved = Anchor {
                    edge,
                    ..Default::default()
                };
                let (_, l) = place(screens, &saved, None, TabSize::default()).unwrap();
                let r = l.rect;
                assert_eq!(r.intersect(work), Some(r));
                let center = (r.x + r.width as i32 / 2, r.y + r.height as i32 / 2);
                assert_eq!(
                    place(screens, &saved, Some(center), TabSize::default())
                        .unwrap()
                        .1,
                    l
                );
                let m = l.metrics();
                for (box_r, zone) in [
                    (
                        l.box_rect(
                            m.region_start(),
                            m.region_end(),
                            m.icon_across_start(),
                            m.icon_across_end(),
                        ),
                        Zone::Region,
                    ),
                    (
                        l.box_rect(
                            m.gear_start(),
                            m.gear_end(),
                            m.gear_across_start(),
                            m.gear_across_end(),
                        ),
                        Zone::Settings,
                    ),
                    (
                        l.box_rect(
                            m.gear_start(),
                            m.gear_end(),
                            m.grip_across_start(),
                            m.grip_across_end(),
                        ),
                        Zone::Grip,
                    ),
                    (
                        l.box_rect(
                            m.scroll_start(),
                            m.scroll_end(),
                            m.icon_across_start(),
                            m.icon_across_end(),
                        ),
                        Zone::Scroll,
                    ),
                ] {
                    assert_eq!(
                        l.zone((
                            box_r.x + box_r.width as i32 / 2,
                            box_r.y + box_r.height as i32 / 2
                        )),
                        Some(zone)
                    );
                }
                match edge {
                    Edge::Top => assert_eq!(r.y, work.y),
                    Edge::Bottom => assert_eq!(r.bottom(), work.bottom()),
                    Edge::Left => assert_eq!(r.x, work.x),
                    Edge::Right => assert_eq!(r.right(), work.right()),
                }
            }
        }
    }

    #[test]
    fn disconnected_monitor_falls_back_to_primary() {
        let screens = screens();
        let (a, _) = place(
            &screens,
            &Anchor::default(),
            Some((-450, 800)),
            TabSize::default(),
        )
        .unwrap();
        let (b, l) = place(&screens[..1], &a, None, TabSize::default()).unwrap();
        assert_eq!(b.display, "main");
        assert_eq!(l.rect.bottom(), 900);
        assert!(l.rect.x >= 0 && l.rect.right() <= 1600);
    }

    #[test]
    fn selection_uses_client_pixels_in_both_directions() {
        let b = Rect::new(-1600, 40, 1600, 900);
        assert_eq!(
            region(b, (900, 700), (100, 100)),
            Some(Rect::new(100, 100, 800, 600))
        );
        assert_eq!(
            region(b, (100, 100), (-8, 1200)),
            Some(Rect::new(0, 100, 100, 800))
        );
        assert_eq!(region(b, (2, 3), (2, 3)), None);
        assert_eq!(region(b, (2, 3), (2, 40)), None);
    }

    #[test]
    fn widget_zones_all_four_combinations_geometry_and_hit_zones() {
        let work = Rect::new(0, 0, 2560, 1440);
        let full = Metrics::new_with_zones(TabSize::default(), 96, [true, true]);
        assert_eq!(full.body_right() - full.body_left(), 118);
        assert_eq!(full.length, 142);

        for (zones, expected_body, expected_len) in [
            ([true, true], 118, 142),
            ([true, false], 80, 104),
            ([false, true], 80, 104),
            ([false, false], 42, 66),
        ] {
            let m = Metrics::new_with_zones(TabSize::default(), 96, zones);
            assert_eq!(m.body_right() - m.body_left(), expected_body);
            assert_eq!(m.length, expected_len);
            assert_eq!(m.gap, 14);
            // Every remaining gap must equal 14.
            match zones {
                [true, true] => {
                    assert_eq!(m.region_start() - m.body_left(), 14);
                    assert_eq!(m.gear_start() - m.region_end(), 14);
                    assert_eq!(m.scroll_start() - m.gear_end(), 14);
                    assert_eq!(m.body_right() - m.scroll_end(), 14);
                }
                [true, false] => {
                    assert_eq!(m.region_start() - m.body_left(), 14);
                    assert_eq!(m.gear_start() - m.region_end(), 14);
                    assert_eq!(m.body_right() - m.gear_end(), 14);
                }
                [false, true] => {
                    assert_eq!(m.gear_start() - m.body_left(), 14);
                    assert_eq!(m.scroll_start() - m.gear_end(), 14);
                    assert_eq!(m.body_right() - m.scroll_end(), 14);
                }
                [false, false] => {
                    assert_eq!(m.gear_start() - m.body_left(), 14);
                    assert_eq!(m.body_right() - m.gear_end(), 14);
                }
            }
            // Strip fits cleanly inside the new length across all 5 DPI scales and 4 edges.
            for dpi in [96, 120, 144, 168, 192] {
                let s = [Screen {
                    name: "main".into(),
                    bounds: work,
                    work,
                    dpi,
                }];
                for edge in Edge::ALL {
                    let anchor = Anchor {
                        display: "main".into(),
                        edge,
                        position: 5000,
                    };
                    let (_, layout) =
                        place_with_zones(&s, &anchor, None, TabSize::default(), zones).unwrap();
                    let lm = layout.metrics();
                    let strip = layout.visible_rect(0.0);
                    let mid = ((strip.width / 2) as i32, (strip.height / 2) as i32);
                    assert!(layout.strip_alpha(strip, mid) > 0);
                    // Hidden icons must never produce their Zone; visible icons & gear/grip must.
                    let pt_of = |a: i32, c: i32| {
                        let b = layout.box_rect(a, a + 1, c, c + 1);
                        (b.x, b.y)
                    };
                    let gear_mid = (lm.gear_start() + lm.gear_end()) / 2;
                    assert_eq!(
                        layout.zone(pt_of(gear_mid, lm.gear_across_start() + 2)),
                        Some(Zone::Settings)
                    );
                    assert_eq!(
                        layout.zone(pt_of(gear_mid, lm.grip_across_start() + 2)),
                        Some(Zone::Grip)
                    );
                    if zones[0] {
                        let rmid = (lm.region_start() + lm.region_end()) / 2;
                        assert_eq!(
                            layout.zone(pt_of(rmid, lm.icon_across_start() + 2)),
                            Some(Zone::Region)
                        );
                    }
                    if zones[1] {
                        let smid = (lm.scroll_start() + lm.scroll_end()) / 2;
                        assert_eq!(
                            layout.zone(pt_of(smid, lm.icon_across_start() + 2)),
                            Some(Zone::Scroll)
                        );
                    }
                    // Scan all pixels: hidden zones never appear.
                    for y in 0..layout.rect.height as i32 {
                        for x in 0..layout.rect.width as i32 {
                            let z = layout.zone((x, y));
                            if !zones[0] {
                                assert_ne!(z, Some(Zone::Region));
                            }
                            if !zones[1] {
                                assert_ne!(z, Some(Zone::Scroll));
                            }
                        }
                    }
                }
            }
        }
    }
}

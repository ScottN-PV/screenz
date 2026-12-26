use super::layout::Area;
#[derive(Default)]
pub struct Canvas {
    pub actual: bool,
    pub pan: (i32, i32),
    pub drag: Option<(i32, i32)>,
}
impl Canvas {
    pub fn max_offset(area: Area, w: u32, h: u32) -> (i32, i32) {
        ((w as i32 - area.w).max(0), (h as i32 - area.h).max(0))
    }
    pub fn can_pan(&self, area: Area, w: u32, h: u32) -> bool {
        if !self.actual {
            return false;
        }
        let (mx, my) = Self::max_offset(area, w, h);
        mx > 0 || my > 0
    }
    pub fn offset(&self, area: Area, w: u32, h: u32) -> (i32, i32) {
        if !self.actual {
            return (0, 0);
        }
        let (mx, my) = Self::max_offset(area, w, h);
        (
            (mx / 2 - self.pan.0).clamp(0, mx),
            (my / 2 - self.pan.1).clamp(0, my),
        )
    }
    pub fn set_offset(&mut self, area: Area, w: u32, h: u32, offset: (i32, i32)) -> bool {
        if !self.actual {
            return false;
        }
        let (mx, my) = Self::max_offset(area, w, h);
        let before = self.offset(area, w, h);
        let next = (offset.0.clamp(0, mx), offset.1.clamp(0, my));
        self.pan = (mx / 2 - next.0, my / 2 - next.1);
        next != before
    }
    pub fn scroll_by(&mut self, area: Area, w: u32, h: u32, dx: i32, dy: i32) -> bool {
        let (ox, oy) = self.offset(area, w, h);
        self.set_offset(area, w, h, (ox.saturating_add(dx), oy.saturating_add(dy)))
    }
    pub fn target(&self, area: Area, w: u32, h: u32) -> Area {
        if !self.actual {
            return area.fit(w, h);
        }
        let (wi, hi) = (w as i32, h as i32);
        let (ox, oy) = self.offset(area, w, h);
        let x = if wi > area.w {
            area.x - ox
        } else {
            area.x + (area.w - wi) / 2
        };
        let y = if hi > area.h {
            area.y - oy
        } else {
            area.y + (area.h - hi) / 2
        };
        Area::new(x, y, wi, hi)
    }
    pub fn move_to(&mut self, p: (i32, i32), area: Area, w: u32, h: u32) {
        if let Some(old) = self.drag.replace(p) {
            let (mx, my) = Self::max_offset(area, w, h);
            let (cx, cy) = (mx / 2, my / 2);
            self.pan = (
                (self.pan.0 + p.0 - old.0).clamp(cx - mx, cx),
                (self.pan.1 + p.1 - old.1).clamp(cy - my, cy),
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fit_preserves_aspect_and_pan_stops_at_edges() {
        let area = Area::new(0, 0, 600, 400);
        let mut c = Canvas::default();
        assert_eq!(c.target(area, 1200, 600), Area::new(0, 50, 600, 300));
        c.actual = true;
        c.drag = Some((0, 0));
        c.move_to((900, 900), area, 1200, 600);
        assert_eq!(c.target(area, 1200, 600), Area::new(0, 0, 1200, 600));
    }
}

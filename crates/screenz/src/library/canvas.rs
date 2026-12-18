use super::layout::Area;
#[derive(Default)]
pub struct Canvas {
    pub actual: bool,
    pub pan: (i32, i32),
    pub drag: Option<(i32, i32)>,
}
impl Canvas {
    pub fn target(&self, area: Area, w: u32, h: u32) -> Area {
        if !self.actual {
            return area.fit(w, h);
        }
        let (w, h) = (w as i32, h as i32);
        let limit_x = ((w - area.w) / 2).max(0);
        let limit_y = ((h - area.h) / 2).max(0);
        Area::new(
            area.x + (area.w - w) / 2 + self.pan.0.clamp(-limit_x, limit_x),
            area.y + (area.h - h) / 2 + self.pan.1.clamp(-limit_y, limit_y),
            w,
            h,
        )
    }
    pub fn move_to(&mut self, p: (i32, i32), area: Area, w: u32, h: u32) {
        if let Some(old) = self.drag.replace(p) {
            let x = ((w as i32 - area.w) / 2).max(0);
            let y = ((h as i32 - area.h) / 2).max(0);
            self.pan = (
                (self.pan.0 + p.0 - old.0).clamp(-x, x),
                (self.pan.1 + p.1 - old.1).clamp(-y, y),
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

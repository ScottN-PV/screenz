use super::layout::Area;
use crate::geometry::scaled;

pub const IDLE_COLOR: u32 = 0x49617b;
pub const HOVER_COLOR: u32 = 0x6b88a7;
pub const DRAG_COLOR: u32 = 0x89a9cb;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollDrag {
    pub axis: Axis,
    pub grab: i32,
}

/// Shared scrollbar geometry for both the History grid and 100% picture view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bar {
    pub axis: Axis,
    pub track: Area,
    pub view: i32,
    pub max: i32,
    pub offset: i32,
    pub min_thumb: i32,
}

impl Bar {
    pub fn vertical(
        bounds: Area,
        view: i32,
        max: i32,
        offset: i32,
        dpi: u32,
        reserve_corner: bool,
    ) -> Option<Self> {
        if max <= 0 || view <= 0 || bounds.w <= 0 || bounds.h <= 0 {
            return None;
        }
        let hit = scaled(14, dpi).min(bounds.w).max(1);
        let corner = if reserve_corner { scaled(14, dpi) } else { 0 };
        let len = bounds.h - corner;
        if len <= 0 {
            return None;
        }
        Some(Self {
            axis: Axis::Vertical,
            track: Area::new(bounds.right() - hit, bounds.y, hit, len),
            view,
            max,
            offset: offset.clamp(0, max),
            min_thumb: scaled(32, dpi).min(len).max(1),
        })
    }

    pub fn horizontal(
        bounds: Area,
        view: i32,
        max: i32,
        offset: i32,
        dpi: u32,
        reserve_corner: bool,
    ) -> Option<Self> {
        if max <= 0 || view <= 0 || bounds.w <= 0 || bounds.h <= 0 {
            return None;
        }
        let hit = scaled(14, dpi).min(bounds.h).max(1);
        let corner = if reserve_corner { scaled(14, dpi) } else { 0 };
        let len = bounds.w - corner;
        if len <= 0 {
            return None;
        }
        Some(Self {
            axis: Axis::Horizontal,
            track: Area::new(bounds.x, bounds.bottom() - hit, len, hit),
            view,
            max,
            offset: offset.clamp(0, max),
            min_thumb: scaled(32, dpi).min(len).max(1),
        })
    }

    pub fn track_start(self) -> i32 {
        match self.axis {
            Axis::Vertical => self.track.y,
            Axis::Horizontal => self.track.x,
        }
    }

    pub fn track_len(self) -> i32 {
        match self.axis {
            Axis::Vertical => self.track.h,
            Axis::Horizontal => self.track.w,
        }
    }

    pub fn coord(self, p: (i32, i32)) -> i32 {
        match self.axis {
            Axis::Vertical => p.1,
            Axis::Horizontal => p.0,
        }
    }

    pub fn thumb_len(self) -> i32 {
        let track_len = self.track_len();
        let total = i64::from(self.view) + i64::from(self.max);
        let proportional = (i64::from(track_len) * i64::from(self.view) / total) as i32;
        proportional.max(self.min_thumb).min(track_len).max(1)
    }

    pub fn travel(self) -> i32 {
        (self.track_len() - self.thumb_len()).max(0)
    }

    pub fn thumb_pos(self) -> i32 {
        let travel = self.travel();
        if travel == 0 {
            return 0;
        }
        let clamped = self.offset.clamp(0, self.max);
        // Round to nearest pixel so both endpoints align cleanly with track edges.
        ((i64::from(clamped) * i64::from(travel) + i64::from(self.max) / 2) / i64::from(self.max))
            as i32
    }

    pub fn thumb_start(self) -> i32 {
        self.track_start() + self.thumb_pos()
    }

    pub fn thumb_hit(self) -> Area {
        let start = self.thumb_start();
        let len = self.thumb_len();
        match self.axis {
            Axis::Vertical => Area::new(self.track.x, start, self.track.w, len),
            Axis::Horizontal => Area::new(start, self.track.y, len, self.track.h),
        }
    }

    pub fn thumb_visual(self, active: bool, dpi: u32) -> Area {
        let start = self.thumb_start();
        let len = self.thumb_len();
        match self.axis {
            Axis::Vertical => {
                let thickness = scaled(if active { 8 } else { 4 }, dpi)
                    .min(self.track.w)
                    .max(1);
                let inset =
                    scaled(if active { 3 } else { 5 }, dpi).min((self.track.w - thickness).max(0));
                Area::new(
                    self.track.right() - inset - thickness,
                    start,
                    thickness,
                    len,
                )
            }
            Axis::Horizontal => {
                let thickness = scaled(if active { 8 } else { 4 }, dpi)
                    .min(self.track.h)
                    .max(1);
                let inset =
                    scaled(if active { 3 } else { 5 }, dpi).min((self.track.h - thickness).max(0));
                Area::new(
                    start,
                    self.track.bottom() - inset - thickness,
                    len,
                    thickness,
                )
            }
        }
    }

    pub fn offset_for_thumb_pos(self, pos: i32) -> i32 {
        let travel = self.travel();
        if travel <= 0 {
            return self.offset;
        }
        let clamped = pos.clamp(0, travel);
        ((i64::from(clamped) * i64::from(self.max) + i64::from(travel) / 2) / i64::from(travel))
            .clamp(0, i64::from(self.max)) as i32
    }

    pub fn offset_for_drag(self, pointer: (i32, i32), grab: i32) -> i32 {
        self.offset_for_thumb_pos(self.coord(pointer) - grab - self.track_start())
    }

    pub fn page_offset(self, pointer: (i32, i32)) -> i32 {
        let c = self.coord(pointer);
        if c < self.thumb_start() {
            (self.offset - self.view).clamp(0, self.max)
        } else if c >= self.thumb_start() + self.thumb_len() {
            (self.offset + self.view).clamp(0, self.max)
        } else {
            self.offset
        }
    }
}

pub fn color(hover: bool, drag: bool) -> u32 {
    if drag {
        DRAG_COLOR
    } else if hover {
        HOVER_COLOR
    } else {
        IDLE_COLOR
    }
}

pub fn radius(active: bool, dpi: u32) -> i32 {
    scaled(if active { 4 } else { 2 }, dpi).max(2)
}

/// Convert wheel delta (120 per notch) into whole pixels while keeping small touchpad remainders.
pub fn wheel_step(rem: &mut i32, delta: i32, step_per_notch: i32) -> i32 {
    if delta == 0 || step_per_notch <= 0 {
        return 0;
    }
    // Reset accumulated remainder when scroll direction reverses so input feels immediate.
    if *rem != 0 && (*rem > 0) != (delta > 0) {
        *rem = 0;
    }
    let total = i64::from(*rem) + i64::from(delta) * i64::from(step_per_notch);
    let px = (total / 120) as i32;
    *rem = (total % 120) as i32;
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrollbar_endpoints_and_round_trip_at_all_dpis() {
        for dpi in [96u32, 120, 144, 168, 192] {
            let bounds = Area::new(
                scaled(16, dpi),
                scaled(88, dpi),
                scaled(1000, dpi),
                scaled(600, dpi),
            );
            assert!(Bar::vertical(bounds, bounds.h, 0, 0, dpi, false).is_none());
            assert!(Bar::horizontal(bounds, bounds.w, 0, 0, dpi, false).is_none());

            let top = Bar::vertical(bounds, bounds.h, 2400, 0, dpi, false).unwrap();
            assert_eq!(top.track.w, scaled(14, dpi));
            assert_eq!(top.thumb_start(), bounds.y);
            assert!(top.thumb_len() >= scaled(32, dpi));
            assert_eq!(top.offset_for_thumb_pos(0), 0);
            assert_eq!(top.offset_for_thumb_pos(-50), 0);
            assert_eq!(top.offset_for_thumb_pos(top.travel()), 2400);
            assert_eq!(top.offset_for_thumb_pos(top.travel() + 50), 2400);

            let idle = top.thumb_visual(false, dpi);
            let active = top.thumb_visual(true, dpi);
            assert!(active.w > idle.w);
            assert!(idle.x >= top.track.x && idle.right() <= top.track.right());
            assert!(active.x >= top.track.x && active.right() <= top.track.right());

            let bottom = Bar::vertical(bounds, bounds.h, 2400, 2400, dpi, false).unwrap();
            assert_eq!(bottom.thumb_hit().bottom(), bottom.track.bottom());

            // Track click moves by one view and clamps at both ends.
            let mid = Bar::vertical(bounds, bounds.h, 2400, 1000, dpi, false).unwrap();
            assert_eq!(
                mid.page_offset((mid.track.x + 2, mid.track.y)),
                (1000 - bounds.h).max(0)
            );
            assert_eq!(
                mid.page_offset((mid.track.x + 2, mid.track.bottom() - 1)),
                (1000 + bounds.h).min(2400)
            );
            let near_top = Bar::vertical(bounds, bounds.h, 2400, 100, dpi, false).unwrap();
            assert_eq!(
                near_top.page_offset((near_top.track.x + 2, near_top.track.y)),
                0
            );
            let near_bottom = Bar::vertical(bounds, bounds.h, 2400, 2300, dpi, false).unwrap();
            assert_eq!(
                near_bottom.page_offset((near_bottom.track.x + 2, near_bottom.track.bottom() - 1)),
                2400
            );
            assert_eq!(top.page_offset((top.track.x + 2, top.track.y)), 0);
            assert_eq!(
                bottom.page_offset((bottom.track.x + 2, bottom.track.bottom() - 1)),
                2400
            );
        }
    }

    #[test]
    fn very_tall_picture_enforces_min_thumb_and_reaches_both_ends() {
        for dpi in [96u32, 144, 192] {
            let bounds = Area::new(0, 0, scaled(1000, dpi), scaled(600, dpi));
            let max = 60_000 - bounds.h;
            let top = Bar::vertical(bounds, bounds.h, max, 0, dpi, false).unwrap();
            assert_eq!(top.thumb_len(), scaled(32, dpi));
            assert_eq!(top.thumb_hit().y, bounds.y);
            assert_eq!(top.offset_for_thumb_pos(0), 0);
            assert_eq!(top.offset_for_thumb_pos(top.travel()), max);

            let bottom = Bar::vertical(bounds, bounds.h, max, max, dpi, false).unwrap();
            assert_eq!(bottom.thumb_hit().bottom(), bounds.bottom());
            assert_eq!(bottom.offset_for_drag((bounds.right() - 2, bounds.y), 0), 0);
            assert_eq!(
                top.offset_for_drag((bounds.right() - 2, bounds.bottom()), 0),
                max
            );
        }
    }

    #[test]
    fn both_axes_reserve_corner_and_do_not_overlap() {
        for dpi in [96u32, 120, 144, 192] {
            let bounds = Area::new(
                scaled(16, dpi),
                scaled(88, dpi),
                scaled(800, dpi),
                scaled(500, dpi),
            );
            let v = Bar::vertical(bounds, bounds.h, 2000, 1000, dpi, true).unwrap();
            let h = Bar::horizontal(bounds, bounds.w, 1500, 750, dpi, true).unwrap();
            let overlap = v.track.x < h.track.right()
                && h.track.x < v.track.right()
                && v.track.y < h.track.bottom()
                && h.track.y < v.track.bottom();
            assert!(
                !overlap,
                "bars overlap at dpi={dpi}: {:?} {:?}",
                v.track, h.track
            );
            assert_eq!(v.track.bottom(), h.track.y);
            assert_eq!(h.track.right(), v.track.x);
            let h_idle = h.thumb_visual(false, dpi);
            let h_active = h.thumb_visual(true, dpi);
            assert!(h_active.h > h_idle.h);
        }
    }

    #[test]
    fn wheel_step_preserves_small_touchpad_deltas_and_resets_on_reverse() {
        let mut rem = 0;
        assert_eq!(wheel_step(&mut rem, 120, 88), 88);
        assert_eq!(rem, 0);

        let mut total = 0;
        for _ in 0..12 {
            total += wheel_step(&mut rem, 10, 88);
        }
        assert_eq!(total, 88);
        assert_eq!(rem, 0);

        let mut tiny = 0;
        for _ in 0..120 {
            tiny += wheel_step(&mut rem, -1, 88);
        }
        assert_eq!(tiny, -88);
        assert_eq!(rem, 0);

        // Direction reversal clears stale remainder.
        assert_eq!(wheel_step(&mut rem, 1, 88), 0);
        assert_eq!(rem, 88);
        assert_eq!(wheel_step(&mut rem, -120, 88), -88);
        assert_eq!(rem, 0);
    }

    #[test]
    fn offset_for_thumb_pos_keeps_current_offset_when_travel_is_zero() {
        let bounds = Area::new(0, 0, 14, 24);
        let bar = Bar::vertical(bounds, 24, 500, 175, 96, false).unwrap();
        assert_eq!(bar.travel(), 0);
        assert_eq!(bar.offset_for_thumb_pos(0), 175);
        assert_eq!(bar.offset_for_thumb_pos(10), 175);
    }
}

/// Rectangle in physical desktop or image pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Exclusive right edge in physical pixels, saturating on `i32` overflow.
    pub const fn right(self) -> i32 {
        self.x.saturating_add_unsigned(self.width)
    }

    /// Exclusive bottom edge in physical pixels, saturating on `i32` overflow.
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add_unsigned(self.height)
    }

    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub const fn pixel_count(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    pub const fn contains_point(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    /// Returns the overlapping region of two rectangles, or `None` if disjoint or empty.
    pub fn intersect(self, other: Self) -> Option<Self> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        if right <= left || bottom <= top {
            return None;
        }
        Some(Self {
            x: left,
            y: top,
            width: left.abs_diff(right),
            height: top.abs_diff(bottom),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Rect;

    #[test]
    fn rect_edges_and_contains() {
        let r = Rect::new(-1920, 0, 1920, 1080);
        assert_eq!(r.right(), 0);
        assert_eq!(r.bottom(), 1080);
        assert_eq!(r.pixel_count(), 2_073_600);
        assert!(r.contains_point(-1920, 0));
        assert!(r.contains_point(-1, 1079));
        assert!(!r.contains_point(0, 0));
        assert!(!r.contains_point(-1920, 1080));
    }

    #[test]
    fn rect_intersect_cases() {
        let a = Rect::new(0, 0, 2560, 1600);
        let b = Rect::new(100, 200, 800, 600);
        assert_eq!(a.intersect(b), Some(b));

        let partial = Rect::new(2000, 1500, 1000, 500);
        assert_eq!(a.intersect(partial), Some(Rect::new(2000, 1500, 560, 100)));

        let disjoint = Rect::new(2560, 0, 1920, 1080);
        assert_eq!(a.intersect(disjoint), None);

        let empty = Rect::new(10, 10, 0, 10);
        assert_eq!(a.intersect(empty), None);
    }
}

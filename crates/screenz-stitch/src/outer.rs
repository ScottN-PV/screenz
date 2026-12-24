//! Columns at the sides of the box that are outside the page.
use super::*;

// The widest side, in bytes.
pub(super) const RIM: usize = 32 * 4;

impl Stitcher {
    // The columns of the page.
    pub(super) fn inner(&self) -> Range<usize> {
        self.outer[0]..self.rows.stride - self.outer[1]
    }

    // Count the columns at each side that are equal in all views at the same
    // place on the screen.
    pub(super) fn keep_rim(&mut self, f: &Bgra8Image) {
        let (stride, h) = (self.rows.stride, self.height as usize);
        if self.still == [0; 2] || f.width() as usize * 4 != stride || f.height() as usize != h {
            return;
        }
        let keep = |old: &mut [u8], row: &[u8]| {
            old[..RIM].copy_from_slice(&row[..RIM]);
            old[RIM..].copy_from_slice(&row[stride - RIM..stride]);
        };
        if self.rim.is_empty() {
            self.rim.resize(h * 2 * RIM, 0);
            for (y, old) in self
                .rim
                .as_chunks_mut::<{ 2 * RIM }>()
                .0
                .iter_mut()
                .enumerate()
            {
                keep(old, self.rows.get(y as i32));
            }
        }
        let mut still = self.still;
        for (y, old) in self
            .rim
            .as_chunks_mut::<{ 2 * RIM }>()
            .0
            .iter_mut()
            .enumerate()
        {
            let row = &f.row(y as u32)[..stride];
            let same = |(a, b): &(&[u8; 4], &[u8; 4])| a == b;
            let (left, right) = (
                row[..RIM].as_chunks::<4>().0,
                row[stride - RIM..].as_chunks::<4>().0,
            );
            let (was_left, was_right) =
                (old[..RIM].as_chunks::<4>().0, old[RIM..].as_chunks::<4>().0);
            still[0] = still[0].min(4 * left.iter().zip(was_left).take_while(same).count());
            let ends = right.iter().rev().zip(was_right.iter().rev());
            still[1] = still[1].min(4 * ends.take_while(same).count());
            keep(old, row);
        }
        self.still = still;
        self.set_outer([self.outer[0].min(still[0]), self.outer[1].min(still[1])]);
    }

    // The columns that stay at the right of the track of a scrollbar are
    // outside the page: a window border, or another window. The box then
    // spans the window, and the columns that stay at the left up to a plain
    // line from top to bottom, the border of the window, are outside too.
    pub(super) fn outside(&self, f: &Bgra8Image) -> [usize; 2] {
        let (stride, h) = (self.rows.stride, self.height as u32);
        if self.strip != 0 || f.width() as usize * 4 != stride || f.height() != h {
            return self.outer;
        }
        let probe = f.row(h / 2);
        let bar = (self.outer[1]..=self.still[1]).step_by(4).find(|&d| {
            let x = stride - d;
            let rows = veil::track(f, x, 0..h);
            (d == self.outer[1] || probe[x - 4..x] != probe[x..x + 4])
                && veil::thumb(self.sample.0 / 4, x / 4, rows, |y| f.row(y)).is_some()
        });
        let Some(right) = bar else {
            return self.outer;
        };
        let plain = |x: usize| (1..h).all(|y| f.row(y)[x..x + 4] == f.row(0)[x..x + 4]);
        let plain: Vec<bool> = (0..self.still[0]).step_by(4).map(plain).collect();
        let form = plain.iter().position(|plain| !plain);
        let line = plain.iter().rposition(|plain| *plain);
        let left = match (form, line) {
            (Some(form), Some(line)) if form < line => (line + 1) * 4,
            _ => 0,
        };
        [left.max(self.outer[0]), right]
    }

    pub(super) fn set_outer(&mut self, outer: [usize; 2]) {
        if outer == self.outer {
            return;
        }
        let old = self.inner();
        self.outer = outer;
        let new = self.inner();
        let start = if self.columns.start == old.start {
            new.start
        } else {
            self.columns.start.max(new.start)
        };
        let end = if self.columns.end == old.end {
            new.end
        } else {
            self.columns.end.min(new.end)
        };
        self.reindex(start..end);
    }
}

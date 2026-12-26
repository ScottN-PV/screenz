//! Columns at the sides of the box that are outside the page.
use super::*;

// The widest side that is found because it stays, in bytes.
pub(super) const RIM: usize = 32 * 4;
// The most places that one view examines for a scrollbar.
const TRIALS: usize = 4;

// What an attempt to join changes when the view does not join.
pub(super) struct Before {
    outer: [usize; 2],
    bar: Option<Range<u32>>,
    rate: Option<(i32, i32)>,
    columns: Range<usize>,
    strip: usize,
    fixed: Option<(i32, i32)>,
    scoped: bool,
    rejection: Rejection,
    plain: bool,
    back: bool,
    vetoed: bool,
    inspected: bool,
    wheel: WheelSign,
    veils: u8,
    detected: Option<(i32, i32)>,
    overlays: overlay::Overlays,
    marks: HashMap<i32, (u64, u64)>,
}

// How the thumb of a scrollbar changed since the last joined view.
#[derive(Clone, Copy)]
pub(super) struct Step {
    // The rows that it moved, and the rows that it became longer.
    pub(super) moved: i32,
    pub(super) longer: i32,
    // The least rows of the page for one row of the thumb: the track is as
    // long as the view, and the thumb is as long as its part of the page, or
    // longer.
    pub(super) least: i32,
}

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
        // The side at the right of a scrollbar stays outside when it changes.
        self.set_outer([self.outer[0].min(still[0]), self.outer[1]]);
    }

    // The columns at the right of the track of a scrollbar are outside the
    // page: a window border, another window or the desktop. They can be many
    // and they can change. The scrollbar is that of the page only when its
    // thumb moved since the last joined view, and the track and the length
    // of the thumb stayed. A mark that stays, or a scrollbar of another
    // part, is not. The page is the larger part of the box, so its scrollbar
    // is in the right half. The result is the sides, and the rows that the
    // thumb moved. The box then spans the window, and the columns that stay
    // at the left up to a plain line from top to bottom, the border of the
    // window, are outside too.
    // A session that lost a view, or that joins between panes, does not ask
    // for a thumb that moved. Its side can still be a narrow one that stays.
    // A session with a side does not ask again.
    pub(super) fn outside(&self, f: &Bgra8Image) -> Option<([usize; 2], Option<Step>)> {
        let (stride, h) = (self.rows.stride, self.height as u32);
        if self.strip != 0
            || self.outer[1] != 0
            || f.width() as usize * 4 != stride
            || f.height() != h
        {
            return None;
        }
        let (right, step) = match self.beside(f) {
            Some((right, step)) if right > self.still[1] => (right, Some(step)),
            _ => (self.stays(f)?, None),
        };
        let plain = |x: usize| (1..h).all(|y| f.row(y)[x..x + 4] == f.row(0)[x..x + 4]);
        let plain: Vec<bool> = (0..self.still[0]).step_by(4).map(plain).collect();
        let form = plain.iter().position(|plain| !plain);
        let line = plain.iter().rposition(|plain| *plain);
        let left = match (form, line) {
            (Some(form), Some(line)) if form < line => (line + 1) * 4,
            _ => 0,
        };
        let outer = [left.max(self.outer[0]), right];
        (outer != self.outer).then_some((outer, step))
    }

    // A side of few columns that are equal in all views, at the right of a
    // track with a thumb. The thumb can stay: a long page moves it less
    // than one row.
    fn stays(&self, f: &Bgra8Image) -> Option<usize> {
        let (stride, h) = (self.rows.stride, self.height as u32);
        let probe = f.row(h / 2);
        (0..=self.still[1]).step_by(4).find(|&d| {
            let x = stride - d;
            if d != 0 && probe[x - 4..x] == probe[x..x + 4] {
                return false;
            }
            // A thumb makes rows of its track different.
            let rows = veil::track(|y| f.row(y), x, 0..h);
            let zone = x.saturating_sub(self.sample.0)..x;
            let first = &f.row(rows.start)[zone.clone()];
            rows.clone().any(|y| f.row(y)[zone.clone()] != *first)
                && veil::thumb(self.sample.0 / 4, x / 4, rows, |y| f.row(y)).is_some()
        })
    }

    // The side at the right of a scrollbar whose thumb moved, in bytes, and
    // the step of the thumb.
    fn beside(&self, f: &Bgra8Image) -> Option<(usize, Step)> {
        let (stride, h) = (self.rows.stride, self.height as u32);
        if self.astray || self.recovery || self.columns != self.inner() {
            return None;
        }
        self.shown(0)?;
        let shown = |y: u32| self.shown(y as i32).unwrap_or_default();
        // The rows of each column of the right half that changed since the
        // last joined view: their number, the first and the last.
        let (width, from) = (stride / 4, stride / 8);
        let mut changed = vec![(0u32, 0u32, 0u32); width - from];
        for y in 0..h {
            let (old, new) = (&shown(y)[from * 4..stride], &f.row(y)[from * 4..stride]);
            if old == new {
                continue;
            }
            let pixels = old.as_chunks::<4>().0.iter().zip(new.as_chunks::<4>().0);
            for ((old, new), column) in pixels.zip(&mut changed) {
                if old != new {
                    if column.0 == 0 {
                        column.1 = y;
                    }
                    column.0 += 1;
                    column.2 = y;
                }
            }
        }
        // A track ends where the colour changes. Its last column stayed. At
        // its left, the columns of the thumb changed in the same rows, and
        // the column of the track at their left stayed.
        let zone = self.sample.0 / 4;
        let probe = f.row(h / 2).as_chunks::<4>().0;
        let stayed = |x: usize| changed[x - from].0 == 0;
        let face = |x: usize| {
            let low = x.saturating_sub(zone).max(from);
            let end = (low..x).rev().find(|&x| !stayed(x))?;
            let start = (low..end).rev().find(|&x| stayed(x))? + 1;
            (start..end)
                .any(|x| changed[x - from] == changed[x + 1 - from])
                .then_some(())
        };
        // The track has the same rows in the last joined view and in this
        // view, half of the box or more: a shorter one can be a part of the
        // page.
        let track = |x: usize| {
            let rows = veil::track(|y| f.row(y), x * 4, 0..h);
            (rows.len() as u32 >= h / 2 && veil::track(shown, x * 4, 0..h) == rows).then_some(rows)
        };
        // The thumb has the same form in both views, and it moved.
        let moved = |x: usize, rows: Range<u32>| {
            let (strip, new) = veil::thumb(zone, x, rows.clone(), |y| f.row(y))?;
            let (width, old) = veil::thumb(zone, x, rows.clone(), shown)?;
            let moved = (
                new.start as i32 - old.start as i32,
                new.end as i32 - old.end as i32,
            );
            let left = x * 4 - strip - 4;
            (strip == width
                && moved.0 != 0
                && moved.0.signum() == moved.1.signum()
                && (moved.0 - moved.1).abs() <= 1
                && f.row(rows.start)[left..left + 4] == shown(rows.start)[left..left + 4])
                .then_some(Step {
                    moved: moved.0,
                    longer: 0,
                    least: rows.len() as i32 / new.len() as i32,
                })
        };
        let ends = |x: usize| x == width || probe[x - 1] != probe[x];
        (from + 2..=width)
            .rev()
            .filter(|&x| ends(x) && stayed(x - 1) && face(x - 1).is_some())
            .filter_map(|x| Some((x, track(x)?)))
            .take(TRIALS)
            .find_map(|(x, rows)| Some(((width - x) * 4, moved(x, rows)?)))
    }

    // The thumb of the scrollbar at the side that was accepted, and the rows
    // of its track.
    pub(super) fn side_thumb(&self, f: &Bgra8Image) -> Option<(Range<u32>, usize)> {
        let (stride, h) = (self.rows.stride, self.height as u32);
        if self.outer[1] == 0 || f.width() as usize * 4 != stride || f.height() != h {
            return None;
        }
        let x = (stride - self.outer[1]) / 4;
        let rows = veil::track(|y| f.row(y), x * 4, 0..h);
        let track = rows.len();
        veil::thumb(self.sample.0 / 4, x, rows, |y| f.row(y)).map(|thumb| (thumb.1, track))
    }

    // How the thumb moved since the last joined view. A narrow side that
    // stays needs no proof from its thumb: a document that becomes a little
    // longer moves the thumb back, and no later view would agree with the
    // thumb of the last joined view.
    pub(super) fn thumb_step(&self, f: &Bgra8Image) -> Option<Step> {
        let narrow = self.outer[1] <= self.still[1];
        let bar = self.side_thumb(f).filter(|_| !narrow);
        self.bar.as_ref().zip(bar).map(|(old, (new, track))| {
            let length = new.len() as i32;
            Step {
                moved: new.start as i32 - old.start as i32,
                longer: length - old.len() as i32,
                least: track as i32 / length,
            }
        })
    }

    // Keep the thumb of a joined view. The first steps of the page and of
    // the thumb give the ratio for the later views. A thumb of another
    // length belongs to a page of another length: the next steps give a new
    // ratio.
    pub(super) fn keep_thumb(&mut self, f: &Bgra8Image, page: i32, moved: Option<i32>) {
        let bar = self.side_thumb(f).map(|thumb| thumb.0);
        let same = |(old, new): (&Range<u32>, &Range<u32>)| old.len().abs_diff(new.len()) <= 1;
        if !self.bar.as_ref().zip(bar.as_ref()).is_none_or(same) {
            self.rate = None;
        } else if self.rate.is_none() {
            let farther = |m: &i32| m.signum() == page.signum() && m.abs() < page.abs();
            self.rate = moved.filter(farther).map(|m| (page, m));
        }
        self.bar = bar;
    }

    // The page moves the same way as the thumb of its scrollbar, and
    // farther: at least as far as the length of the thumb gives. After the
    // first steps it moves as far as their ratio gives for the rows that the
    // thumb moved. The place of a thumb is a whole row, so each of its steps
    // can be more than one row wrong.
    // A page that became longer has a shorter thumb, which moved less than
    // the ratio gives, or back: such a page moved that far or farther. A
    // longer thumb says nothing.
    pub(super) fn against_thumb(&self, shift: i32) -> bool {
        let Some(Step {
            moved,
            longer,
            least,
        }) = self.thumb
        else {
            return false;
        };
        let same = longer.abs() <= 1;
        let along = f64::from(moved * shift.signum());
        let (shift, rows) = (f64::from(shift.abs()), f64::from(moved.abs()));
        let Some((page, first)) = self.rate else {
            let least = f64::from(least);
            let agrees = along > 0.0 && shift > rows && shift >= (rows - 1.5) * least / 1.25;
            return same && moved != 0 && !agrees;
        };
        let (page, first) = (f64::from(page.abs()), f64::from(first.abs()));
        // A first step of one row gives no most: the thumb can have moved a
        // small part of a row.
        let (least, most) = (page / (first + 1.5), page / (first - 1.0));
        if same {
            along < rows
                || shift < (rows - 1.5) * least / 1.25
                || shift > (rows + 1.5) * most * 1.25
        } else {
            longer < 0 && shift < (along - 1.5) * least / 1.25
        }
    }

    pub(super) fn before(&self) -> Before {
        Before {
            outer: self.outer,
            bar: self.bar.clone(),
            rate: self.rate,
            columns: self.columns.clone(),
            strip: self.strip,
            fixed: self.fixed,
            scoped: self.scoped,
            rejection: self.rejection,
            plain: self.plain,
            back: self.back,
            vetoed: self.vetoed,
            inspected: self.inspected,
            wheel: self.wheel,
            veils: self.veils,
            detected: self.detected,
            overlays: self.overlays.clone(),
            marks: self.patches.marks.clone(),
        }
    }

    // The session as it was before an attempt that did not join.
    pub(super) fn restore(&mut self, before: Before) {
        (self.outer, self.columns, self.strip) = (before.outer, before.columns, before.strip);
        (self.bar, self.rate) = (before.bar, before.rate);
        self.reindex_hashes();
        (self.fixed, self.scoped) = (before.fixed, before.scoped);
        (self.rejection, self.plain, self.back) = (before.rejection, before.plain, before.back);
        (self.vetoed, self.inspected) = (before.vetoed, before.inspected);
        (self.wheel, self.veils, self.detected) = (before.wheel, before.veils, before.detected);
        self.overlays = before.overlays;
        self.patches.marks = before.marks;
        self.unveiled = None;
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

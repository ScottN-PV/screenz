//! A translucent control keeps its screen position while the document scrolls below it.
//! Two received views prove it: its label stays in place and the rest of the page moves.
use super::*;

// A background of at least 60 % opacity lets at most 40 % of the document through.
// The rest is room for rounding in the compositor.
const BACKDROP: u8 = 107;
const LIMIT: usize = 2;

#[derive(Clone)]
pub(super) struct Overlay {
    rows: Range<i32>,
    columns: Range<usize>,
    tiles: u64,
    // Soft edges can be invisible on the first backgrounds. They can reach into
    // the rows and tiles around the known extent.
    margin: i32,
    outer: u64,
    pixels: Vec<u8>,
    visible: bool,
}

#[derive(Clone, Default)]
pub(super) struct Overlays {
    known: Vec<Overlay>,
}

struct Region {
    rows: Range<i32>,
    columns: Range<usize>,
}

// The largest difference between two rows, and the number of edges that both
// rows share. An edge counts only if it is clearly stronger than any difference.
fn common_detail(a: &[u8], b: &[u8]) -> (u8, usize) {
    let a = a.as_chunks::<4>().0;
    let b = b.as_chunks::<4>().0;
    let mut gap = 0;
    for (p, q) in a.iter().zip(b) {
        for c in 0..3 {
            gap = gap.max(p[c].abs_diff(q[c]));
        }
    }
    if gap > BACKDROP {
        return (gap, 0);
    }
    let step = i32::from(gap) * 13 / 10 + 20;
    let edges = a
        .windows(3)
        .zip(b.windows(3))
        .filter(|(p, q)| {
            (0..3).any(|c| {
                let d = i32::from(p[2][c]) - i32::from(p[0][c]);
                let e = i32::from(q[2][c]) - i32::from(q[0][c]);
                d.min(e) >= step || d.max(e) <= -step
            })
        })
        .count();
    (gap, edges)
}

impl Overlays {
    /// Tiles that show an overlay, and neighbours that possibly show its edge.
    pub fn tiles(&self, y: i32) -> (u64, u64) {
        let (mut inner, mut outer) = (0, 0);
        for o in self.known.iter().filter(|o| o.visible) {
            if o.rows.contains(&y) {
                inner |= o.tiles;
            }
            if (o.rows.start - o.margin..o.rows.end + o.margin).contains(&y) {
                outer |= o.outer;
            }
        }
        (inner, outer & !inner)
    }

    pub fn any(&self) -> bool {
        self.known.iter().any(|o| o.visible)
    }

    /// Find the known overlays in this view.
    pub fn locate(&mut self, frame: &Bgra8Image) {
        for o in &mut self.known {
            o.visible = o.matches(|y| &frame.row(y as u32)[o.columns.clone()]);
        }
    }

    /// The document below an overlay changes slowly. Compare the next view with this one.
    pub fn refresh(&mut self, frame: &Bgra8Image) {
        for o in self.known.iter_mut().filter(|o| o.visible) {
            o.copy(frame);
        }
    }
}

impl Overlay {
    fn copy(&mut self, frame: &Bgra8Image) {
        self.pixels.clear();
        for y in self.rows.clone() {
            self.pixels
                .extend_from_slice(&frame.row(y as u32)[self.columns.clone()]);
        }
    }

    // Rounded corners and a shadow show the moving page. Only the middle must agree.
    fn matches<'a>(&self, row: impl Fn(i32) -> &'a [u8]) -> bool {
        let width = self.columns.len();
        let inset = self.inset();
        let (top, height) = (self.rows.start, self.rows.len());
        let mut edges = 0;
        for (i, old) in self.pixels.chunks_exact(width).enumerate() {
            if i * 3 < height || i * 3 >= height * 2 {
                continue;
            }
            let (gap, n) = common_detail(
                &old[inset..width - inset],
                &row(top + i as i32)[inset..width - inset],
            );
            if gap > BACKDROP {
                return false;
            }
            edges += n;
        }
        edges >= 8
    }
    fn inset(&self) -> usize {
        (self.columns.len() / 20).min(self.rows.len() * 2 / 3) * 4
    }
}

impl Stitcher {
    /// Tiles that cannot give evidence: an overlay covers them now, or the stored row
    /// still shows one.
    pub(super) fn covered(&self, y: i32, doc: i32) -> u64 {
        let (inner, outer) = self.overlays.tiles(y);
        let stored = self.patches.evidence[(doc - self.rows.start) as usize];
        let (veil, fringe) = self.patches.marks.get(&doc).copied().unwrap_or_default();
        inner | outer | stored.veil | stored.fringe | veil | fringe
    }

    /// Look for controls that stayed in place between the last received view and this one.
    pub(super) fn reveal(&mut self, frame: &Bgra8Image) -> bool {
        if self.columns.len() < 256 * 4
            || self.height < 240
            || self.offset < self.rows.start
            || self.offset + self.height > self.rows.end
        {
            return false;
        }
        let known = self.fixed.unwrap_or_default();
        let last = (0..self.height)
            .map(|y| self.key(self.received_row(y)))
            .collect();
        let placed = std::mem::replace(&mut self.previous, last);
        self.index_views(frame, None);
        let (foot, regions) = self.still_regions(frame);
        let head = self.bands(frame).0.max(known.0);
        self.previous = placed;
        if foot > known.1 {
            self.fixed = Some((head, foot));
            self.scoped = true;
        }
        let mut news = foot > known.1;
        for region in &regions {
            news |= self.learn(frame, region);
        }
        news
    }

    // Returns false if the overlay and its stored rows were known before.
    fn learn(&mut self, frame: &Bgra8Image, region: &Region) -> bool {
        let n = self.tile_bytes();
        let mut region = Region {
            rows: region.rows.clone(),
            columns: region.columns.clone(),
        };
        let mut news = true;
        for o in self.overlays.known.iter().filter(|o| o.visible) {
            if o.rows.start < region.rows.end
                && region.rows.start < o.rows.end
                && o.columns.start < region.columns.end
                && region.columns.start < o.columns.end
            {
                region.rows = region.rows.start.min(o.rows.start)..region.rows.end.max(o.rows.end);
                region.columns = region.columns.start.min(o.columns.start)
                    ..region.columns.end.max(o.columns.end);
                news = region.rows != o.rows || region.columns != o.columns;
            }
        }
        let (first, last) = (region.columns.start / n, (region.columns.end - 1) / n);
        let tiles = (!0u64 << first) & (!0u64 >> (63 - last));
        let mut overlay = Overlay {
            rows: region.rows.clone(),
            columns: region.columns.clone(),
            tiles,
            margin: (self.sample.0 / 4) as i32 / 2,
            outer: tiles | tiles << 1 | tiles >> 1,
            pixels: Vec::new(),
            visible: true,
        };
        overlay.copy(frame);
        self.overlays.known.retain(|o| {
            o.rows.end <= overlay.rows.start
                || o.rows.start >= overlay.rows.end
                || o.tiles & overlay.tiles == 0
        });
        if self.overlays.known.len() == LIMIT {
            self.overlays.known.remove(0);
        }
        // The last accepted view can have added rows with this overlay on them.
        let stored = |y: i32| &self.rows.get(self.offset + y)[overlay.columns.clone()];
        if overlay.matches(stored) {
            let margin = overlay.margin;
            let top = (overlay.rows.start - margin).max(0);
            let bottom = (overlay.rows.end + margin).min(self.height);
            for y in top..bottom {
                let doc = self.offset + y;
                let e = self.patches.evidence[(doc - self.rows.start) as usize];
                let open = !e.confirmed;
                let inner = if overlay.rows.contains(&y) {
                    overlay.tiles & open
                } else {
                    0
                };
                let mark = self.patches.marks.entry(doc).or_default();
                news |= inner & !(e.veil | mark.0) != 0;
                mark.0 |= inner;
                mark.1 |= overlay.outer & open & !inner;
            }
        }
        self.overlays.known.push(overlay);
        news
    }

    // The shift between two consecutive views, from rows that occur once in the older view.
    fn view_shift(&self) -> Option<i32> {
        let (head, foot) = self.fixed.unwrap_or_default();
        let body = head..self.height - foot;
        let mut votes = HashMap::new();
        for y in body.clone() {
            let key = self.next[y as usize];
            if key != self.previous[y as usize]
                && let Some(&p) = self.locations.get(&key)
                && body.contains(&p)
            {
                *votes.entry(p - y).or_insert(0usize) += 1;
            }
        }
        let (&shift, &peak) = votes.iter().max_by_key(|(_, n)| **n)?;
        (peak >= MIN_ANCHORS && votes.iter().all(|(&d, &n)| d == shift || n * 2 <= peak))
            .then_some(shift)
    }

    // The height of a fixed panel at the lower edge, and the smaller overlays above it.
    fn still_regions(&self, frame: &Bgra8Image) -> (i32, Vec<Region>) {
        let (_, known_foot) = self.fixed.unwrap_or_default();
        let Some(shift) = self.view_shift() else {
            return (known_foot, Vec::new());
        };
        let (head, foot) = self.bands(frame);
        // The lower edge of an overlay on blank space can look like a fixed footer.
        let body = head..self.height - known_foot;
        let found = self.still_regions_in(frame, shift, body.clone());
        if !found.is_empty() {
            return (known_foot, found);
        }
        if foot != known_foot {
            let found = self.still_regions_in(frame, shift, head..self.height - foot);
            if !found.is_empty() {
                return (known_foot, found);
            }
        }
        let Some(top) = self.still_panel(frame, shift, body) else {
            return (known_foot, Vec::new());
        };
        (
            self.height - top,
            self.still_regions_in(frame, shift, head..top),
        )
    }

    // A translucent panel along the lower edge, such as a message box. It is too wide
    // for an overlay, so its rows become a fixed band.
    fn still_panel(&self, frame: &Bgra8Image, shift: i32, body: Range<i32>) -> Option<i32> {
        let overlap = body.start.max(body.start - shift)..body.end.min(body.end - shift);
        if overlap.len() * 4 < body.len() {
            return None;
        }
        let width = self.columns.len() / 4;
        let mut first = None;
        let mut sides = width..0;
        for y in overlap {
            if self.next[y as usize] == self.previous[(y + shift) as usize] {
                continue;
            }
            let new = self.active(frame.row(y as u32)).as_chunks::<4>().0;
            let old = self.active(self.received_row(y + shift)).as_chunks::<4>().0;
            let mut different = new.iter().zip(old);
            let left = different.position(|(p, q)| p != q)?;
            let right = width
                - different
                    .rev()
                    .position(|(p, q)| p != q)
                    .unwrap_or(width - left - 1);
            if (right - left) * 2 >= width {
                first.get_or_insert(y);
                sides = sides.start.min(left)..sides.end.max(right);
            }
        }
        let top = first? + shift.max(0);
        let unit = self.sample.0 / 4;
        let x = self.columns.start + (sides.start + unit) * 4
            ..self.columns.start + sides.end.checked_sub(unit)? * 4;
        let rows = top..body.end;
        if x.is_empty() || rows.len() < 24 || rows.len() as i32 * 3 > self.height {
            return None;
        }
        let detail = |y: i32| {
            common_detail(
                &self.received_row(y)[x.clone()],
                &frame.row(y as u32)[x.clone()],
            )
        };
        // The shadow above the panel still shows sharp text.
        let solid =
            (top..(top + unit as i32 / 2).min(body.end)).find(|&y| detail(y).0 <= BACKDROP)?;
        let rows = solid..body.end;
        let mut edges = Vec::with_capacity(rows.len());
        for y in rows.clone() {
            let (gap, n) = detail(y);
            if gap > BACKDROP {
                return None;
            }
            edges.push(n);
        }
        (edges.iter().filter(|&&n| n >= 2).count() >= 5
            && edges.iter().sum::<usize>() >= 16
            && self.page_moved(frame, shift, &body, rows, x.clone()) >= 16)
            .then_some(top)
    }

    // A horizontal line with a clear step from the row above in both views.
    fn common_line(&self, frame: &Bgra8Image, y: i32, x: Range<usize>) -> bool {
        let step = |row: &[u8], above: &[u8], i: usize, c: usize| {
            i32::from(row[i + c]) - i32::from(above[i + c])
        };
        let (old, new) = (self.received_row(y), frame.row(y as u32));
        let (old_above, new_above) = (self.received_row(y - 1), frame.row(y as u32 - 1));
        let lines = x
            .clone()
            .step_by(4)
            .filter(|&i| {
                (0..3).any(|c| {
                    let (a, b) = (step(old, old_above, i, c), step(new, new_above, i, c));
                    a.min(b) >= 40 || a.max(b) <= -40
                })
            })
            .count();
        lines * 8 >= x.len()
    }

    // Pixels that the document shift predicts clearly different from the still region.
    fn page_moved(
        &self,
        frame: &Bgra8Image,
        shift: i32,
        body: &Range<i32>,
        rows: Range<i32>,
        x: Range<usize>,
    ) -> usize {
        rows.map(|y| {
            let (new, old) = if body.contains(&(y + shift)) {
                (y, y + shift)
            } else if body.contains(&(y - shift)) {
                (y - shift, y)
            } else {
                return 0;
            };
            let new = frame.row(new as u32)[x.clone()].as_chunks::<4>().0;
            let old = self.received_row(old)[x.clone()].as_chunks::<4>().0;
            new.iter()
                .zip(old)
                .filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) >= 64))
                .count()
        })
        .sum()
    }

    fn still_regions_in(&self, frame: &Bgra8Image, shift: i32, body: Range<i32>) -> Vec<Region> {
        const CELL: usize = 8 * 4;
        let none = Vec::new();
        let overlap = body.start.max(body.start - shift)..body.end.min(body.end - shift);
        if (overlap.len() * 4) < body.len() {
            return none;
        }
        let damaged: Vec<i32> = overlap
            .clone()
            .filter(|&y| self.next[y as usize] != self.previous[(y + shift) as usize])
            .collect();
        if damaged.is_empty() || damaged.len() * 2 > overlap.len() {
            return none;
        }
        let end = self.columns.end.min(self.inner().end - self.strip);
        let columns = self.columns.start..end;
        let differs = |y: i32, x: Range<usize>| {
            let new = &frame.row(y as u32)[x.clone()];
            new != &self.received_row(y + shift)[x]
        };
        let mut cells = vec![false; columns.len().div_ceil(CELL)];
        for &y in &damaged {
            for (i, used) in cells.iter_mut().enumerate() {
                let x = columns.start + i * CELL;
                *used = *used || differs(y, x..(x + CELL).min(columns.end));
            }
        }
        let mut regions = Vec::new();
        let mut i = 0;
        while let Some(first) = cells[i..].iter().position(|&used| used).map(|n| n + i) {
            let mut last = first;
            i = first + 1;
            while i < cells.len() && i - last <= 8 {
                if cells[i] {
                    last = i;
                }
                i += 1;
            }
            let x = columns.start + first * CELL..(columns.start + (last + 1) * CELL).min(end);
            if x.len() >= 16 * 4 && x.len() * 5 <= columns.len() * 3 {
                let rows: Vec<i32> = damaged
                    .iter()
                    .copied()
                    .filter(|&y| differs(y, x.clone()))
                    .collect();
                for rows in self.still_rows(frame, shift, &body, &rows, x.clone()) {
                    regions.push(Region {
                        rows,
                        columns: x.clone(),
                    });
                }
            }
        }
        if regions.len() > LIMIT {
            return none;
        }
        regions
    }

    // A damaged row shows the overlay now, or showed it in the last view one shift away.
    // Keep the positions where both views have the same label.
    fn still_rows(
        &self,
        frame: &Bgra8Image,
        shift: i32,
        body: &Range<i32>,
        damaged: &[i32],
        x: Range<usize>,
    ) -> Vec<Range<i32>> {
        let unit = (self.sample.0 / 4) as i32;
        let inset = (x.len() / 20).min(unit as usize) * 4;
        let middle = x.start + inset..x.end - inset;
        let detail = |y: i32| {
            common_detail(
                &self.received_row(y)[middle.clone()],
                &frame.row(y as u32)[middle.clone()],
            )
        };
        let mut places: Vec<i32> = damaged
            .iter()
            .flat_map(|&y| [y, y + shift])
            .filter(|y| body.contains(y))
            .collect();
        places.sort_unstable();
        places.dedup();
        let mut labels: Vec<Range<i32>> = Vec::new();
        for y in places {
            if detail(y).1 < 2 {
                continue;
            }
            match labels.last_mut() {
                Some(rows) if y - rows.end <= unit / 2 => rows.end = y + 1,
                _ => labels.push(y..y + 1),
            }
        }
        let mut found = Vec::new();
        for text in labels {
            // Rows at the rounded ends can show the page between the label and the border.
            let mut label = text.start..text.start;
            let mut run = label.clone();
            for y in text.clone() {
                if detail(y).0 > BACKDROP {
                    run = y + 1..y + 1;
                } else {
                    run.end = y + 1;
                    if run.len() > label.len() {
                        label = run.clone();
                    }
                }
            }
            let edges: Vec<usize> = label.clone().map(|y| detail(y).1).collect();
            if label.len() * 5 < text.len() * 3
                || edges.iter().filter(|&&n| n >= 2).count() < 5
                || edges.iter().sum::<usize>() < 16
            {
                continue;
            }
            // The page must predict other pixels here. Text that repeats at this
            // distance looks stationary too.
            let moved = self.page_moved(frame, shift, body, label.clone(), middle.clone());
            if moved < 16 {
                continue;
            }
            // Add the border and the shadow around the label.
            let mut rows = label.clone();
            // A border line that both views show in place belongs to the overlay.
            let border = |y: i32| {
                y > body.start
                    && detail(y).0 <= BACKDROP
                    && self.common_line(frame, y, middle.clone())
            };
            for &y in damaged {
                for at in [y, y + shift] {
                    if (label.start - unit / 2..label.end + unit / 2).contains(&at)
                        && body.contains(&at)
                        && border(at)
                    {
                        // Below the label the step marks the first row after the line.
                        rows = rows.start.min(at)..rows.end.max(at);
                    }
                }
            }
            for _ in 0..2 {
                for &y in damaged {
                    let distance = |y: i32| (rows.start - y).max(y - rows.end + 1).max(0);
                    let at = if distance(y) <= distance(y + shift) {
                        y
                    } else {
                        y + shift
                    };
                    if distance(at) <= unit / 2 && body.contains(&at) {
                        rows = rows.start.min(at)..rows.end.max(at + 1);
                    }
                }
            }
            if rows.len() <= 160 && rows.len() as i32 * 4 <= self.height {
                found.push(rows);
            }
        }
        found
    }
}

#[test]
fn panel_probe_stops_at_view_edge() {
    let first = Bgra8Image::new_zeroed(800, 480).unwrap();
    let mut next = first.clone();
    next.pixels_mut()[450 * 800 * 4..].fill(255);
    let mut s = Stitcher::with_dpi(&first, 288).unwrap();
    s.index_views(&next, None);
    assert_eq!(s.still_panel(&next, -10, 0..480), None);
}

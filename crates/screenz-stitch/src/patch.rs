//! A tile belongs to a document row only after independent views agree.
//! The horizontal cell size is at least 16 pixels and scales to fit one word.
use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Evidence {
    pub origin: i32,
    pub confirmed: u64,
    /// Tiles that show an overlay instead of the document.
    pub veil: u64,
    /// Tiles next to an overlay. They can show its border or its shadow.
    pub fringe: u64,
}

#[derive(Default)]
pub(super) struct Patches {
    pub evidence: VecDeque<Evidence>,
    pub received: Vec<u8>,
    cover: Option<Cover>,
    // A clean join can refer directly to its stored rows.
    pub raw: bool,
    pub unplaced: bool,
    /// Stored rows that show a new overlay. Undo must not keep them, so they join the
    /// evidence with the next accepted view.
    pub marks: HashMap<i32, (u64, u64)>,
    /// Consecutive refused views.
    pub refused: usize,
}

#[derive(Clone, Copy, Default)]
struct Mask {
    foreign: u64,
    required: u64,
    repair: u64,
    suspect: u64,
    disputed: bool,
}
#[derive(Default)]
pub(super) struct Plan {
    masks: Vec<Mask>,
    /// A local control explained some pixels.
    pub patched: bool,
}

impl Plan {
    pub fn excludes(&self, y: i32) -> bool {
        self.masks
            .get(y as usize)
            .is_some_and(|m| !m.disputed && m.foreign != 0 && m.required & !m.foreign == 0)
    }
    pub fn disputed(&self, y: i32) -> bool {
        self.masks
            .get(y as usize)
            .is_some_and(|m| m.disputed && m.required & !m.foreign == 0)
    }
}

#[derive(Default)]
struct Component {
    min_y: i32,
    max_y: i32,
    tiles: u64,
    pixels: usize,
    still_pixels: usize,
    old: usize,
    new: usize,
    old_flat: usize,
    new_flat: usize,
}

fn bits(mut word: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if word == 0 {
            return None;
        }
        let i = word.trailing_zeros();
        word &= word - 1;
        Some(i as usize)
    })
}
// Ignore a narrow page border when classifying uniform fills.
// A majority vote works with either light or dark content.
fn background(row: &[u8]) -> [u8; 4] {
    let px = row.as_chunks::<4>().0;
    let mut candidate = px[0];
    let mut votes = 0;
    let samples = [1, 3, 5, 7, 9].map(|i| px[px.len() * i / 10]);
    for p in samples {
        if votes == 0 {
            candidate = p;
        }
        if candidate == p {
            votes += 1;
        } else {
            votes -= 1;
        }
    }
    if samples.iter().filter(|p| **p == candidate).count() >= 3 {
        candidate
    } else {
        px[0]
    }
}

impl Stitcher {
    pub(super) fn tile_bytes(&self) -> usize {
        self.rows.stride.div_ceil(256).max(4) * 4
    }
    pub(super) fn received_row(&self, y: i32) -> &[u8] {
        if self.patches.raw {
            let j = y as usize * self.rows.stride;
            &self.patches.received[j..j + self.rows.stride]
        } else {
            self.rows.get(self.offset + y)
        }
    }
    // A refused sample has no document coordinate. Its duplicate cannot
    // establish that a control stayed in place during document motion.
    pub(super) fn aligned_row(&self, y: i32) -> &[u8] {
        if self.patches.unplaced {
            self.rows.get(self.offset + y)
        } else {
            self.received_row(y)
        }
    }
    pub(super) fn same_aligned_view(&self, f: &Bgra8Image, body: Range<i32>) -> bool {
        self.patches.raw
            && !self.patches.unplaced
            && body
                .into_iter()
                .all(|y| self.active(f.row(y as u32)) == self.active(self.received_row(y)))
    }

    pub(super) fn remember_view(&mut self, f: &Bgra8Image, state: State) {
        if f.width() != self.rows.width() || f.height() != self.height as u32 {
            return;
        }
        // Keep the previous input even on refusal. Clean unmasked views
        // already exist in the row store at their document coordinates.
        self.patches.unplaced = state != State::Good;
        self.overlays.refresh(f);
        if self.patches.unplaced {
            self.patches.cover = None;
        }
        self.patches.raw = state != State::Good
            || self.scoped
            || self.strip != 0
            || self.offset < self.rows.start
            || self.offset + self.height > self.rows.end
            || self
                .previous
                .iter()
                .enumerate()
                .any(|(y, k)| self.hashes[(self.offset - self.rows.start) as usize + y] != *k);
        if self.patches.raw {
            let raw = &mut self.patches.received;
            raw.clear();
            let n = self.rows.stride * self.height as usize;
            raw.reserve_exact(n);
            if self.rows.stride == f.stride() as usize {
                raw.extend_from_slice(&f.pixels()[..n]);
            } else {
                for y in 0..f.height() {
                    raw.extend_from_slice(f.row(y));
                }
            }
        }
    }
    fn tile(&self, x: usize) -> Range<usize> {
        let n = self.tile_bytes();
        self.columns.start.max(x * n)..self.columns.end.min((x + 1) * n)
    }
    pub(super) fn changed_tiles(&self, a: &[u8], b: &[u8]) -> u64 {
        let n = self.tile_bytes();
        let mut diff = 0;
        for x in self.columns.start / n..self.columns.end.div_ceil(n) {
            let r = self.tile(x);
            if a[r.clone()] != b[r] {
                diff |= 1 << x;
            }
        }
        diff
    }
    // Collect neighbouring runs in the mismatch map. A short gap can be
    // white space between glyphs, or the inside of a hollow control.
    fn component(
        &self,
        frame: &Bgra8Image,
        pos: i32,
        todo: &mut [u64],
        cells: &mut Vec<(i32, usize)>,
        start: i32,
        x: usize,
    ) -> Component {
        let mut out = Component {
            min_y: start,
            max_y: start,
            ..Default::default()
        };
        cells.clear();
        cells.push((start, x));
        todo[start as usize] &= !(1 << x);
        let mut i = 0;
        while i < cells.len() {
            let (y, x) = cells[i];
            i += 1;
            for z in (y - 8).max(0)..=(y + 8).min(self.height - 1) {
                let near = (1u64 << x) | ((1u64 << x) >> 1) | ((1u64 << x) << 1);
                let hit = todo[z as usize] & near;
                todo[z as usize] &= !hit;
                cells.extend(bits(hit).map(|t| (z, t)));
            }
            out.min_y = out.min_y.min(y);
            out.max_y = out.max_y.max(y);
            out.tiles |= 1 << x;
            let a = self.rows.get(pos + y);
            let b = frame.row(y as u32);
            let old_y =
                pos + y - self.patches.evidence[(pos + y - self.rows.start) as usize].origin;
            let old_at_screen = frame.row(old_y.clamp(0, self.height - 1) as u32);
            let last = self.aligned_row(y);
            let r = self.tile(x);
            // Shared ink in the same column can be part of another switch.
            // Require the surrounding tile to stay at the same viewport row.
            let stationary = (old_y != y
                && (0..self.height).contains(&old_y)
                && a[r.clone()] == old_at_screen[r.clone()])
                || (pos != self.offset && b[r.clone()] == last[r.clone()]);
            let bg_a = background(self.active(a));
            let bg_b = background(self.active(b));
            let mut oa = 0;
            let mut ob = 0;
            for j in r.step_by(4) {
                let p = j..j + 4;
                if a[p.clone()] == b[p.clone()] {
                    continue;
                }
                out.pixels += 1;
                out.still_pixels += usize::from(stationary);
                let odd_a = a[p.clone()] != bg_a;
                let odd_b = b[p.clone()] != bg_b;
                out.old +=
                    usize::from(odd_a && old_y != y && a[p.clone()] == old_at_screen[p.clone()]);
                out.new +=
                    usize::from(pos != self.offset && odd_b && b[p.clone()] == last[p.clone()]);
                if j >= 4 {
                    oa = if odd_a && a[j - 4..j] == a[p.clone()] {
                        oa + 1
                    } else {
                        0
                    };
                    ob = if odd_b && b[j - 4..j] == b[p.clone()] {
                        ob + 1
                    } else {
                        0
                    };
                    out.old_flat += usize::from(oa >= 3);
                    out.new_flat += usize::from(ob >= 3);
                }
            }
        }
        out
    }

    fn prefer_new(&self, frame: &Bgra8Image, pos: i32, y: i32, x: usize, component: bool) -> bool {
        let ev = self.patches.evidence[(pos + y - self.rows.start) as usize];
        if ev.origin == pos || ev.confirmed & (1 << x) != 0 {
            return false;
        }
        let old_y = pos + y - ev.origin;
        if !(0..self.height).contains(&old_y) {
            return false;
        }
        let at_origin = frame.row(old_y as u32);
        let last = self.aligned_row(y);
        let old = self.rows.get(pos + y);
        let new = frame.row(y as u32);
        let bg_a = background(self.active(old));
        let bg_b = background(self.active(new));
        let mut a = 0;
        let mut b = 0;
        let mut n = 0;
        for j in self.tile(x).step_by(4) {
            let i = j..j + 4;
            if old[i.clone()] == new[i.clone()] {
                continue;
            }
            n += 1;
            a += usize::from(old[i.clone()] == at_origin[i.clone()] && old[i.clone()] != bg_a);
            b += usize::from(new[i.clone()] == last[i.clone()] && new[i] != bg_b);
        }
        // A glyph in the clean view can coincide with a few stationary
        // pixels. Prefer the complete silhouette over isolated matches.
        if a == n && a > 2 * b {
            return true;
        }
        if !component && b > 0 && b * 3 >= n {
            return false;
        }
        component || (a > 0 && 3 * a >= n && b == 0)
    }
    fn stationary_load(&self) -> bool {
        if self.offset < self.rows.start || self.offset + self.height > self.rows.end {
            return false;
        }
        let mut unchanged = 0;
        let (head, foot) = self.fixed.unwrap_or_default();
        for y in head..self.height - foot {
            let old = self.active(self.rows.get(self.offset + y));
            if old == self.active(self.received_row(y)) {
                unchanged += 1;
            } else if old.as_chunks::<4>().0.iter().any(|p| p != &old[..4]) {
                return false;
            }
        }
        unchanged * 2 >= self.height - head - foot
    }
    pub(super) fn plan(
        &self,
        f: &Bgra8Image,
        pos: i32,
        overlap: Range<i32>,
        old: &Range<i32>,
        new: &Range<i32>,
    ) -> Plan {
        let mut plan = Plan::default();
        let mut todo = Vec::<u64>::new();
        let eligible = self.columns.len() >= 256 * 4 && self.height >= 240;
        let width = self.columns.len() / 4;
        let mut tiles = 0usize;
        let mut stationary = None;
        for y in overlap.clone() {
            let j = (pos + y - self.rows.start) as usize;
            let tint = old.contains(&y) || new.contains(&y);
            if pos != self.offset && !tint && self.hashes[j] == self.next[y as usize] {
                continue;
            }
            let a = self.rows.get(pos + y);
            let b = f.row(y as u32);
            if !tint && self.compare().differences(self.active(a), self.active(b)) == 0 {
                continue;
            }
            let mask = self.changed_tiles(a, b);
            if mask == 0 {
                continue;
            }
            if plan.masks.is_empty() {
                plan.masks.resize(self.height as usize, Mask::default());
            }
            let covered = mask & self.covered(y, pos + y);
            // A second, independent view can identify content that finished
            // loading after a provisional blank area was first exposed.
            let prior = pos + y - self.offset;
            let loaded = pos != self.offset
                && (0..self.height).contains(&prior)
                && self.patches.raw
                && self.active(self.received_row(prior)) == self.active(b)
                && self
                    .active(a)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p == &self.active(a)[..4])
                && self
                    .active(b)
                    .as_chunks::<4>()
                    .0
                    .windows(2)
                    .filter(|p| p[0] != p[1])
                    .take(12)
                    .count()
                    == 12
                && (!self.recovery || *stationary.get_or_insert_with(|| self.stationary_load()));
            if loaded {
                plan.masks[y as usize] = Mask {
                    foreign: mask,
                    required: 0,
                    disputed: false,
                    suspect: mask,
                    repair: mask,
                };
            } else if tint {
                plan.masks[y as usize] = Mask {
                    foreign: mask,
                    required: 0,
                    disputed: false,
                    suspect: mask,
                    repair: if old.contains(&y) { mask } else { 0 },
                };
            } else if mask == covered {
                plan.masks[y as usize] = Mask {
                    foreign: mask,
                    required: mask,
                    ..Default::default()
                };
            } else if eligible {
                if todo.is_empty() {
                    todo.resize(self.height as usize, 0);
                }
                // A control must not excuse a separate change on the same row.
                plan.masks[y as usize].required = mask;
                plan.masks[y as usize].foreign = covered;
                let mask = mask & !covered;
                todo[y as usize] = mask;
                tiles += mask.count_ones() as usize;
                let area = tiles * self.tile_bytes() / 4;
                if tiles > 4096 || area > 128 * 1024 || area * 5 > width * overlap.len() {
                    return plan;
                }
            }
        }
        if todo.is_empty() {
            return plan;
        }
        let mut cells = Vec::new();
        let mut parts = 0;
        let mut examined = 0;
        let mut patches = Vec::new();
        for y in overlap.clone() {
            while todo[y as usize] != 0 {
                examined += 1;
                if examined > 64 {
                    return plan;
                }
                let x = todo[y as usize].trailing_zeros() as usize;
                let c = self.component(f, pos, &mut todo, &mut cells, y, x);
                let h = c.max_y - c.min_y + 1;
                let w = c.tiles.count_ones() as usize * self.tile_bytes() / 4;
                let local = w * 3 <= width;

                let fixed = c.old.max(c.new) * 4 >= c.pixels && c.still_pixels * 4 >= c.pixels;
                let fill = c.old_flat.max(c.new_flat) * 5 >= c.pixels;
                // A broad change reaching the growing edge needs a verified
                // new extent before we can append. Let layout detection try it.
                let advancing = (pos + self.height > self.rows.end && c.max_y + 1 == overlap.end)
                    || (pos < self.rows.start && c.min_y == overlap.start);
                if h > 160
                    || h * 3 > self.height
                    || (!local && (h < 8 || !self.scoped || advancing))
                    || (self.recovery && !fixed)
                    || (local && !fixed && c.old_flat.min(c.new_flat) * 2 >= c.pixels)
                    || (local && !fixed && !fill && !(self.scoped && w >= 128 && h >= 16))
                    || (h < 6 && !(local && c.pixels >= 8 && (fixed || fill)))
                {
                    continue;
                }
                parts += 1;
                if parts > 6 {
                    return plan;
                }
                let replace = local
                    && pos != self.offset
                    && ((c.old > 2 * c.new && c.old * 4 >= c.pixels)
                        || (c.old_flat > 2 * c.new_flat
                            && c.old_flat * 5 >= c.pixels
                            && c.new * 4 < c.pixels));
                // Two stationary silhouettes can overlap after a small move.
                // A connected patch then includes both leading and trailing pixels.
                for y in c.min_y..=c.max_y {
                    plan.masks[y as usize].suspect |= c.tiles;
                }
                for &(v, t) in &cells {
                    let choose = if local && pos != self.offset {
                        self.prefer_new(f, pos, v, t, replace)
                    } else {
                        false
                    };
                    patches.push((v, 1u64 << t, choose, fixed));
                }
            }
        }
        if patches.is_empty() {
            return plan;
        }
        // A local occlusion cannot establish motion. Require at least four
        // separated, unchanged 8-row runs to corroborate the proposed shift.
        let mut matches = 0;
        let mut run = 0;
        for y in overlap {
            let p = y + pos;
            let key = self.hashes[(p - self.rows.start) as usize];
            if !self.excluded(y, p)
                && (pos == self.offset || self.next[y as usize] == key)
                && self.active(self.rows.get(p)) == self.active(f.row(y as u32))
            {
                run += 1;
                if run == 8 {
                    matches += 1;
                    run = 0;
                }
            } else {
                run = 0;
            }
        }
        if matches < 4 {
            return plan;
        }
        plan.patched = true;
        for (v, mask, replace, fixed) in patches {
            let m = &mut plan.masks[v as usize];
            m.disputed |= !fixed;
            m.foreign |= mask;
            if replace {
                m.repair |= mask;
            }
        }
        plan
    }
}

impl Patches {
    pub(super) fn reset_view(&mut self) {
        self.raw = false;
        self.unplaced = false;
        self.cover = None;
        self.marks.clear();
    }
    pub fn new(height: usize) -> Self {
        Self {
            evidence: vec![Evidence::default(); height].into(),
            ..Default::default()
        }
    }
}

#[derive(Clone)]
struct Cover {
    span: Range<usize>,
    rows: Range<i32>,
    tiles: u64,
}
impl Cover {
    fn at(&self, y: i32) -> u64 {
        if self.rows.contains(&y) {
            self.tiles
        } else {
            0
        }
    }
}

impl Stitcher {
    // A control can hide a badge with the same colour as the page. Check its
    // two horizontal edges and every interior pixel at the same screen position.
    // This runs only after acceptance. It cannot contribute to a position.
    fn stationary_cover(&self, frame: &Bgra8Image, pos: i32, plan: &Plan) -> Option<Cover> {
        if self.offset == pos || self.recovery {
            return None;
        }
        if let Some(previous) = &self.patches.cover
            && previous.rows.clone().all(|v| {
                frame.row(v as u32)[previous.span.clone()]
                    == self.received_row(v)[previous.span.clone()]
            })
        {
            return Some(previous.clone());
        }
        let n = self.tile_bytes();
        let mut attempts = 0;
        let mut probes = 0;
        for (y, m) in plan.masks.iter().enumerate() {
            if m.foreign == 0 {
                continue;
            }
            let doc = pos + y as i32;
            let origin = self
                .patches
                .evidence
                .get((doc - self.rows.start) as usize)?
                .origin;
            for v in [y as i32, doc - origin, doc - self.offset] {
                if !(0..self.height).contains(&v) {
                    continue;
                }
                let row = frame.row(v as u32);
                let last = self.received_row(v);
                let bg = background(self.active(row));
                for x in bits(m.foreign) {
                    probes += 1;
                    if probes > 1024 {
                        return None;
                    }
                    let r = self.tile(x);
                    let ink = &row[r.start..r.start + 4];
                    if ink == bg
                        || row[r.clone()] != last[r.clone()]
                        || !row[r.clone()].as_chunks::<4>().0.iter().all(|c| c == ink)
                    {
                        continue;
                    }
                    // Skip solid interiors. A top edge must have contrast below it.
                    if v + 12 >= self.height
                        || frame.row((v + 1) as u32)[r.clone()] == row[r.clone()]
                    {
                        continue;
                    }
                    attempts += 1;
                    if attempts > 8 {
                        return None;
                    }
                    let mut left = r.start;
                    let mut right = r.end;
                    while left >= self.columns.start + 4 && &row[left - 4..left] == ink {
                        left -= 4;
                    }
                    while right + 4 <= self.columns.end && &row[right..right + 4] == ink {
                        right += 4;
                    }
                    let span = left..right;
                    if !(48 * 4..=384 * 4).contains(&span.len())
                        || span.len() * 3 > self.columns.len()
                        || row[span.clone()] != last[span.clone()]
                    {
                        continue;
                    }
                    let mut detail = false;
                    for z in v + 1..(v + 160).min(self.height) {
                        let line = &frame.row(z as u32)[span.clone()];
                        if line != &self.received_row(z)[span.clone()] {
                            break;
                        }
                        if z - v >= 12 && detail && line == &row[span.clone()] {
                            let tiles = (!0u64 << (left / n)) & (!0u64 >> (63 - (right - 1) / n));
                            return Some(Cover {
                                span,
                                rows: v..z + 1,
                                tiles,
                            });
                        }
                        detail |= line
                            .as_chunks::<4>()
                            .0
                            .windows(2)
                            .filter(|a| a[0] != a[1])
                            .take(8)
                            .count()
                            >= 8;
                    }
                }
            }
        }
        None
    }
}
impl Stitcher {
    // Only this path may repair retained content. A pixel mismatch can never
    // alter a confirmed tile, nor can a second sample at the same location.
    pub(super) fn apply_plan(
        &mut self,
        frame: &Bgra8Image,
        pos: i32,
        overlap: Range<i32>,
        plan: Plan,
    ) {
        for (doc, (veil, fringe)) in std::mem::take(&mut self.patches.marks) {
            self.save_evidence(doc, false);
            let e = &mut self.patches.evidence[(doc - self.rows.start) as usize];
            e.veil |= veil & !e.confirmed;
            e.fringe |= fringe & !e.confirmed & !e.veil;
        }
        let cover = self.stationary_cover(frame, pos, &plan);
        self.patches.cover = cover.clone();
        let mut copy = Vec::new();
        for y in overlap {
            let doc = pos + y;
            let i = (doc - self.rows.start) as usize;
            let prior = self.patches.evidence[i];
            let (inner, outer) = self.overlays.tiles(y);
            let covered = inner | outer;
            // Two views at different positions agree on a possible edge. Prefer them, but
            // wait for a clear view.
            let before = doc - self.offset;
            let agreed = if prior.fringe & outer != 0
                && pos != self.offset
                && (0..self.height).contains(&before)
                && !self.patches.unplaced
            {
                prior.fringe
                    & outer
                    & !self.overlays.tiles(before).0
                    & !self.changed_tiles(self.received_row(before), frame.row(y as u32))
            } else {
                0
            };
            let uncovered = if self.next_hover.contains(&y) {
                0
            } else {
                prior.veil & !inner | prior.fringe & !covered | agreed
            };
            let veil = prior.veil & !uncovered;
            let fringe = prior.fringe & !uncovered | uncovered & outer;
            let settled = prior.confirmed == u64::MAX || prior.origin == pos;
            if settled && uncovered == 0 {
                continue;
            }
            let mut m = plan.masks.get(y as usize).copied().unwrap_or_default();
            if settled {
                m = Mask::default();
            } else if let Some(cover) = &cover {
                let covered = cover.at(y);
                let suspect = cover.at(doc - prior.origin);
                m.suspect |= covered | suspect;
                m.repair = (m.repair | suspect) & !covered;
            }
            let new = frame.row(y as u32);
            let old = self.rows.get(doc);
            let changed = if self.hashes[i] == self.next[y as usize] {
                0
            } else {
                self.changed_tiles(old, new)
            };
            m.suspect |= covered | prior.veil | prior.fringe;
            let replace = (m.repair & !covered | uncovered) & changed & !prior.confirmed;
            let mut confirmed = if settled || self.next_hover.contains(&y) || self.stored_hover[i] {
                prior.confirmed
            } else {
                prior.confirmed | !(changed | m.foreign | m.suspect)
            };
            if changed != 0 {
                // Static fragments that happen to overlap are not two views.
                let last = self.aligned_row(y);
                for x in bits(!prior.confirmed & confirmed) {
                    if x * self.tile_bytes() >= self.columns.end {
                        break;
                    }
                    if (x + 1) * self.tile_bytes() <= self.columns.start {
                        continue;
                    }
                    let r = self.tile(x);
                    if last[r.clone()] == new[r] {
                        confirmed &= !(1 << x);
                    }
                }
            }
            if confirmed == prior.confirmed && uncovered == 0 && replace == 0 {
                continue;
            }
            if replace == 0 {
                self.save_evidence(doc, false);
                self.patches.evidence[i].confirmed = confirmed;
                self.patches.evidence[i].veil = veil;
                self.patches.evidence[i].fringe = fringe;
                continue;
            }
            copy.clear();
            copy.extend_from_slice(self.rows.get(doc));
            for x in bits(replace) {
                let r = self.tile(x);
                copy[r.clone()].copy_from_slice(&new[r]);
            }
            self.store(
                doc,
                &copy,
                self.key(&copy),
                self.next_hover.contains(&y),
                Evidence {
                    confirmed,
                    origin: pos,
                    veil,
                    fringe,
                },
            );
        }
    }
}

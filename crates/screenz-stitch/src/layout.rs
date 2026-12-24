//! Estimate a comparison rectangle only. A tile vote cannot commit a row.
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Layout {
    pub columns: Range<usize>,
    pub bands: (i32, i32),
}

const LANE: usize = 32 * 4;

impl Stitcher {
    fn tile_shift(&self, f: &Bgra8Image) -> Option<i32> {
        let h = self.height;
        let mut votes = vec![0usize; 2 * h as usize];
        let mut map = HashMap::with_capacity(h as usize);
        let mut keys = Vec::with_capacity(h as usize);
        let mut peak = 0;
        let mut shift = 0;
        // Sample vertical runs of eight rows at each integer displacement.
        let inner = self.inner();
        for x in (inner.start..=inner.end - LANE).step_by(LANE) {
            let key = |row: &[u8]| self.sample.signature(&row[x..x + LANE]);
            map.clear();
            keys.clear();
            keys.extend((0..h).map(|y| key(self.rows.get(self.offset + y))));
            let tile = |a: u64, b: u64, c: u64| a ^ b.rotate_left(17) ^ c.rotate_left(39);
            for y in 0..=h - 8 {
                let i = y as usize;
                let hash = tile(keys[i], keys[i + 3], keys[i + 7]);
                map.entry(hash).and_modify(|p| *p = -1).or_insert(y);
            }
            for y in (0..=h - 8).step_by(8) {
                if self.next_hover.contains(&y) {
                    continue;
                }
                let Some(&old) = map.get(&tile(
                    key(f.row(y as u32)),
                    key(f.row(y as u32 + 3)),
                    key(f.row(y as u32 + 7)),
                )) else {
                    continue;
                };
                if old < 0 || old == y || old > h - 8 || self.previous_hover.contains(&old) {
                    continue;
                }
                if !(0..8).all(|i| {
                    self.rows.get(self.offset + old + i)[x..x + LANE]
                        == f.row((y + i) as u32)[x..x + LANE]
                }) {
                    continue;
                }
                let d = old - y;
                let n = &mut votes[(d + h) as usize];
                *n += 1;
                if *n > peak {
                    peak = *n;
                    shift = d;
                }
            }
        }
        (peak >= 4
            && votes
                .iter()
                .enumerate()
                .all(|(i, &n)| i as i32 == shift + h || n * 2 <= peak))
        .then_some(shift)
    }

    // A fixed side must have detail across the viewport. An isolated stationary
    // button or an unchanged margin does not qualify.
    fn columns(&self, f: &Bgra8Image, d: i32) -> Option<Range<usize>> {
        let h = self.height;
        let inner = self.inner();
        let full = inner.start..inner.end - self.strip;
        // Skip rows that are stationary across the full width (top/bottom fixed
        // bands) so tall stacked headers or bottom boxes do not drown out the
        // moving body lanes.
        let active_rows: Vec<i32> = ((-d).max(0)..h - d.max(0))
            .step_by(2)
            .filter(|&y| {
                self.rows.get(self.offset + y)[full.clone()] != f.row(y as u32)[full.clone()]
            })
            .collect();
        if active_rows.len() < 16 {
            return None;
        }
        let span_start = active_rows[0];
        let span_end = *active_rows.last().unwrap();
        let span_len = (span_end - span_start + 1).max(1);
        let w = self.rows.stride / 4;
        let mut still = Vec::new();
        let mut moving = Vec::new();
        for x in (inner.start..=inner.end - LANE).step_by(LANE) {
            let mut same = 0;
            let mut moved = 0;
            let mut coverage = 0u8;
            for &y in &active_rows {
                let next = &f.row(y as u32)[x..x + LANE];
                let a = &self.rows.get(self.offset + y)[x..x + LANE];
                let b = &self.rows.get(self.offset + y + d)[x..x + LANE];
                if a == b {
                    continue;
                }
                if a == next {
                    same += 1;
                    coverage |= 1 << ((y - span_start) * 4 / span_len);
                }
                if b == next {
                    moved += 1;
                }
            }
            if same >= 6 && same > moved * 4 && coverage.count_ones() >= 3 {
                still.push(x / 4);
            }
            if moved >= 6 && moved > same * 4 {
                moving.push(x / 4);
            }
        }
        let (&first, &last) = (moving.first()?, moving.last()?);
        if last - first < 64 {
            return None;
        }
        if still.iter().any(|&x| x > first && x < last) {
            return None;
        }
        let mut cols = inner.start / 4..inner.end / 4;
        if still.iter().filter(|&&x| x < first).count() >= 2
            && let Some(&x) = still.iter().rfind(|&&x| x < first)
        {
            cols.start = x + 32;
            for i in cols.start..first {
                if active_rows.iter().any(|&y| {
                    self.rows.get(self.offset + y + d)[i * 4..i * 4 + 4]
                        != f.row(y as u32)[i * 4..i * 4 + 4]
                }) {
                    cols.start = i + 1;
                }
            }
        }
        if still.iter().filter(|&&x| x > last).count() >= 2
            && let Some(&x) = still.iter().find(|&&x| x > last)
        {
            cols.end = x;
            for i in (last + 32..x).rev() {
                if active_rows.iter().any(|&y| {
                    self.rows.get(self.offset + y + d)[i * 4..i * 4 + 4]
                        != f.row(y as u32)[i * 4..i * 4 + 4]
                }) {
                    cols.end = i;
                }
            }
        }
        if cols.end < inner.end / 4 {
            let track =
                self.sample
                    .scrollbar_in(f, cols.end, span_start as u32..(span_end + 1) as u32)
                    / 4;
            cols.end -= track;
        }
        (cols.len() >= w / 3).then_some(cols.start * 4..cols.end * 4)
    }

    // A common glyph, a thin thumb or an unchanged margin is not a panel.
    // A control needs a stationary 16 x 16 patch with a distinct horizontal
    // boundary. The pixels immediately outside the control can move.
    fn fixed_tiles(&self, f: &Bgra8Image, cols: Range<usize>, ys: Range<i32>) -> bool {
        self.fixed_tiles_against(f, cols, ys, |y| self.aligned_row(y))
    }

    fn fixed_tiles_against<'a>(
        &'a self,
        f: &Bgra8Image,
        cols: Range<usize>,
        ys: Range<i32>,
        prior: impl Fn(i32) -> &'a [u8],
    ) -> bool {
        if ys.len() < 32 {
            return false;
        }
        for x in (cols.start..=cols.end - 64).step_by(32) {
            let tile = |y: i32| &f.row(y as u32)[x..x + 64];
            let old = |y: i32| &prior(y)[x..x + 64];
            let contrast = |y: i32| {
                tile(y)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(tile(y - 1).as_chunks::<4>().0)
                    .zip(
                        old(y)
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .zip(old(y - 1).as_chunks::<4>().0),
                    )
                    .filter(|((a, b), (c, d))| a != b && c != d)
                    .count()
                    >= 12
            };
            let mut run = 0;
            for y in ys.clone() {
                if old(y) != tile(y) {
                    run = 0;
                    continue;
                }
                run += 1;
                if run < 16 {
                    continue;
                }
                let first = y - 15;
                if first > 0
                    && contrast(first)
                    && !(1..self.height - 15).any(|r| {
                        r != first
                            && tile(r) == tile(first)
                            && contrast(r)
                            && tile(r + 15) == tile(y)
                    })
                {
                    return true;
                }
                if y + 1 < self.height
                    && contrast(y + 1)
                    && !(15..self.height - 1).any(|r| {
                        r != y
                            && tile(r) == tile(y)
                            && contrast(r + 1)
                            && tile(r - 15) == tile(first)
                    })
                {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn detect(&self, f: &Bgra8Image) -> Option<(Layout, i32)> {
        let h = self.height;
        // After a turn inside the document, stored edge rows can belong
        // to the body. Allow mid-scroll sticky header detection only when
        // advancing forward from the bottom edge.
        let mid_scroll_unfixed =
            !self.scoped && self.height() != h as usize && self.fixed.unwrap_or_default() == (0, 0);
        let at_bottom_edge = self.offset + h == self.rows.end;
        if (mid_scroll_unfixed && !at_bottom_edge)
            || h < 240
            || self.rows.stride < 4 * 256
            || self.offset < self.rows.start
            || self.offset + h > self.rows.end
            || self.previous == self.next
        {
            return None;
        }
        let d = self.tile_shift(f)?;
        if mid_scroll_unfixed && d <= 0 {
            return None;
        }
        let cols = if self.scoped {
            self.columns.clone()
        } else {
            self.columns(f, d)?
        };
        let proof = cols.start..cols.end.min(self.inner().end - self.strip);
        let len = h - d.abs();
        let equal = |i: i32| {
            self.rows.get(self.offset + i + d.max(0))[proof.clone()]
                == f.row((i + (-d).max(0)) as u32)[proof.clone()]
        };
        // A small floating action button does not occlude an edge panel.
        // Require differences spanning at least a quarter of the active width.
        let broad = |i: i32| {
            let old = &self.rows.get(self.offset + i + d.max(0))[proof.clone()];
            let new = &f.row((i + (-d).max(0)) as u32)[proof.clone()];
            let mut chunks = old.as_chunks::<32>().0.iter().zip(new.as_chunks::<32>().0);
            let width = chunks.len();
            let Some(first) = chunks.position(|(a, b)| a != b) else {
                return false;
            };
            let last = width - chunks.rev().position(|(a, b)| a != b).unwrap_or(width);
            last.saturating_sub(first) * 4 >= width
        };
        let old_bands = self.fixed.unwrap_or_default();
        let mut bands = old_bands;
        // A contiguous matching interior bounds the entire occlusion, including
        // fading pixels where the two sides of the panel still scroll.
        let mut best = 0..0;
        let mut from = 0;
        for i in 0..=len {
            if i == len || (!equal(i) && (self.recovery || broad(i))) {
                if i - from > best.end - best.start {
                    best = from..i
                }
                from = i + 1;
            }
        }
        let top = best.start;
        let bottom = len - best.end;
        let edge_budget_ok = if h < 480 {
            top <= h / 3 && bottom <= h / 3
        } else {
            bands_fit(h, top, bottom)
        };
        if best.len() < 64 || !edge_budget_ok {
            return None;
        }
        // Only a view at a known document position can prove a fixed edge.
        let stationary_top = (bands.0..top).all(|y| {
            let new = &f.row(y as u32)[proof.clone()];
            &self.aligned_row(y)[proof.clone()] == new
                && (!self.recovery || &self.rows.get(self.offset + y)[proof.clone()] == new)
        });
        // A newly pinned sticky top bar (e.g. mid-scroll section header) was
        // absent at `self.offset`, caused one refused frame, and then stayed
        // stationary across a forward scroll while the body moved underneath.
        let pinned_from_refused = at_bottom_edge
            && d > 0
            && self.recovery
            && self.patches.unplaced
            && self.patches.raw
            && self.patches.received.len() == self.rows.stride * h as usize
            && top > bands.0
            && bottom == 0
            && best.len() >= 128
            && (bands.0..top)
                .filter(|&y| self.received_row(y)[proof.clone()] == f.row(y as u32)[proof.clone()])
                .count() as i32
                * 4
                >= (top - bands.0) * 3
            && self.fixed_tiles_against(f, cols.clone(), bands.0..top, |y| self.received_row(y))
            && best
                .clone()
                .any(|y| self.received_row(y)[proof.clone()] != f.row(y as u32)[proof.clone()]);
        // A lost session must corroborate both axes. Never explain a remote
        // repeated section by masking two previously unknown, moving edges.
        if self.recovery && !self.scoped && !stationary_top && bottom > bands.1 {
            return None;
        }
        // A known control cannot substantiate a change in its own extent.
        // A thin border on a translucent panel must span a quarter of the
        // width, remain fixed, and differ from its immediate neighbour.
        let boundary = |ys: Range<i32>| {
            ys.clone().any(|y| {
                let z = if y == ys.start { y + 1 } else { y - 1 };
                if !ys.contains(&z) {
                    return false;
                }
                let a = &self.aligned_row(y)[proof.clone()];
                let b = &f.row(y as u32)[proof.clone()];
                let above = &f.row(z as u32)[proof.clone()];
                let old = &self.aligned_row(z)[proof.clone()];
                let mut run = 0;
                for x in (0..a.len()).step_by(4) {
                    let r = x..x + 4;
                    if a[r.clone()] == b[r.clone()]
                        && b[r.clone()] != above[r.clone()]
                        && a[r.clone()] != old[r]
                    {
                        run += 1;
                        if run * 16 >= a.len() {
                            return true;
                        }
                    } else {
                        run = 0
                    }
                }
                false
            })
        };
        let top_tiles = top > bands.0
            && (bands.0..top).any(broad)
            && self.fixed_tiles(f, cols.clone(), bands.0..top);
        if top > bands.0 && (stationary_top || pinned_from_refused || top_tiles) {
            bands.0 = top
        }
        if bottom > bands.1
            && (best.end..len - bands.1).any(broad)
            && (self.fixed_tiles(f, cols.clone(), h - bottom..h - bands.1)
                || (bands.1 > 0 && boundary(h - bottom..h - bands.1)))
        {
            bands.1 = bottom
        }
        // Isolated repeated text can mimic a stationary tile. A top header
        // alone needs continuous edge proof, a newly pinned sticky bar proven
        // across a forward move, or a stationary textured header tile above a
        // strong contiguous scrolling body.
        let top_proven = stationary_top
            || pinned_from_refused
            || (bands.0 > old_bands.0 && best.len() >= 128 && top_tiles);
        if (cols == self.columns && bands.1 == old_bands.1 && !top_proven)
            || !bands_fit(h, bands.0, bands.1)
            || (cols == self.columns && bands == old_bands)
        {
            return None;
        }
        Some((
            Layout {
                columns: cols,
                bands,
            },
            self.offset + d,
        ))
    }

    pub(super) fn reindex_hashes(&mut self) {
        self.index.clear();
        self.hashes.clear();
        for y in self.rows.start..self.rows.end {
            let key = self.key(self.rows.get(y));
            let (n, p) = self.index.entry(key).or_default();
            *n += 1;
            *p ^= y;
            self.hashes.push_back(key);
        }
        for y in 0..self.height {
            self.previous[y as usize] = self.hashes[(self.offset + y - self.rows.start) as usize];
        }
        self.hashed = None;
    }

    pub(super) fn reindex(&mut self, cols: Range<usize>) {
        if cols == self.columns {
            return;
        }
        self.columns = cols;
        self.reindex_hashes();
    }

    pub(super) fn set_strip(&mut self, strip: usize) {
        if strip == self.strip {
            return;
        }
        self.strip = strip;
        self.reindex_hashes();
    }
}

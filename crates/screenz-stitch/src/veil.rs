//! A fixed backdrop below translucent content.
//!
//! Such content moves, but a part of each pixel stays with the screen row. A
//! moved row then differs from its stored copy by a small offset, and no
//! complete row is equal. The edges of text are stronger than any offset.
//! They alone select the shift, and a second shift that also fits them stops
//! the attempt. Where the edges of the page repeat at one distance, the view
//! needs rows that fit their stored rows and not the rows at that distance.
//! At that one shift each small difference takes the stored pixel, so a row
//! keeps the look that it had when it was stored. This needs a proof of the
//! backdrop: pixels that are as the last view showed them at the same place,
//! while their stored pixels are still on the screen at the place where they
//! were taken. Rows at the pointer prove nothing: a highlight stays there
//! too. Rows with small differences between exact rows are one part. A part
//! inside the view takes the pixels of the new view when the backdrop has no
//! proof, or when no row of the part shows the backdrop: its content
//! changed. A part with rows that have left the view cannot change as a
//! whole, so without the proof it stops the attempt. A part of the view that
//! moved by another distance stops the attempt too. The exact join then
//! decides on the result. After a loss the rules for a lost view stay in
//! force.
use super::*;

// An eighth of the range: an alpha of 0.875 over any backdrop.
const LIMIT: u8 = 32;
// A glyph stem is narrower than this. A margin, a bar or a gap is wider.
const RUN: usize = 8;
// A part of the page that changes as a whole has no blank space of this
// height in it.
const REACH: i32 = 64;
// The colour changes of a row of text, as the exact join counts them.
const DETAIL: u16 = 12;
// A highlight at the pointer has no more rows than this.
const HOVER: i32 = 160;

// The places where each row changes by more than a backdrop can change a
// pixel: by more than twice the limit in hi, by more than the limit in lo.
// An edge in hi of one view is in lo of each other view of the same row.
struct Edges {
    words: usize,
    hi: Vec<u64>,
    lo: Vec<u64>,
    count: Vec<u16>,
    // The row in work: the steps of its bytes and of its pixels.
    bytes: Vec<u8>,
    steps: Vec<u8>,
}

impl Edges {
    fn new(width: usize, rows: usize) -> Self {
        let words = width.saturating_sub(1).div_ceil(64);
        Self {
            words,
            hi: vec![0; words * rows],
            lo: vec![0; words * rows],
            count: vec![0; rows],
            bytes: Vec::new(),
            steps: Vec::new(),
        }
    }

    fn set(&mut self, i: usize, row: &[u8]) {
        let (mut bytes, mut steps) = (
            std::mem::take(&mut self.bytes),
            std::mem::take(&mut self.steps),
        );
        // For each byte, the change to the next pixel: bit 0 for lo, bit 1
        // for hi.
        bytes.clear();
        let next = row.get(4..).unwrap_or_default();
        bytes.extend(row.iter().zip(next).map(|(a, b)| {
            let step = a.abs_diff(*b);
            u8::from(step > LIMIT) | u8::from(step > 2 * LIMIT) << 1
        }));
        // For each pixel, the three colours together.
        steps.clear();
        steps.extend(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| px[0] | px[1] | px[2]),
        );
        steps.resize(self.words * 64, 0);
        let mut count = 0;
        for (word, steps) in steps.as_chunks::<64>().0.iter().enumerate() {
            let (mut hi, mut lo) = (0u64, 0u64);
            for (at, eight) in steps.as_chunks::<8>().0.iter().enumerate() {
                // The lowest bit of each of the eight bytes, as one byte.
                let pack = |bits: u64| {
                    (bits & 0x0101_0101_0101_0101).wrapping_mul(0x0102_0408_1020_4080) >> 56
                };
                let bits = u64::from_le_bytes(*eight);
                lo |= pack(bits) << (8 * at);
                hi |= pack(bits >> 1) << (8 * at);
            }
            self.hi[i * self.words + word] = hi;
            self.lo[i * self.words + word] = lo;
            count += hi.count_ones();
        }
        (self.bytes, self.steps) = (bytes, steps);
        self.count[i] = count.min(u32::from(u16::MAX)) as u16;
    }

    fn row(&self, i: usize) -> (&[u64], &[u64]) {
        let at = i * self.words..(i + 1) * self.words;
        (&self.hi[at.clone()], &self.lo[at])
    }

    fn detailed(&self, i: usize) -> bool {
        self.count[i] >= DETAIL
    }

    // The two rows can be one row of text over two backdrops.
    fn fits(&self, a: usize, other: &Edges, b: usize) -> bool {
        let ((a_hi, a_lo), (b_hi, b_lo)) = (self.row(a), other.row(b));
        (0..self.words).all(|i| (a_hi[i] & !b_lo[i]) | (b_hi[i] & !a_lo[i]) == 0)
    }

    fn key(&self, i: usize) -> u64 {
        let fold = |key: u64, word: &u64| (key ^ word).wrapping_mul(0x9e37_79b1_85eb_ca87);
        self.row(i).0.iter().fold(self.count[i].into(), fold)
    }

    fn copy(&mut self, i: usize, from: &Edges, at: usize) {
        let (to, at) = (i * self.words, at * self.words);
        self.hi[to..to + self.words].copy_from_slice(&from.hi[at..at + self.words]);
        self.lo[to..to + self.words].copy_from_slice(&from.lo[at..at + self.words]);
        self.count[i] = from.count[at / self.words.max(1)];
    }
}

// The edges of stored rows in one range of columns, kept from view to view.
pub(super) struct Stored {
    cols: Range<usize>,
    base: i32,
    // The version of each row plus one. Zero: no edges.
    versions: Vec<u64>,
    edges: Edges,
}

// A thumb that is narrower than its track never reaches the last column,
// and its ends and the arrow heads are soft. The track left of the thumb
// is one column of one colour. Right of that column there is only the
// track, one thumb of equal rows, and at most one arrow head at each end.
// The result is the width from that column to the edge, in bytes, and the
// rows of the thumb.
#[cfg(test)]
thread_local! {
    // The number of calls of thumb() in this thread.
    pub(super) static THUMBS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn thumb<'a>(
    zone: usize,
    right: usize,
    rows: Range<u32>,
    row: impl Fn(u32) -> &'a [u8],
) -> Option<(usize, Range<u32>)> {
    #[cfg(test)]
    THUMBS.with(|n| n.set(n.get() + 1));
    let zone = zone.min(right);
    let soft = zone as u32 / 4;
    if zone < 8 || rows.len() < zone * 2 {
        return None;
    }
    let pixels = |y: u32| &row(y).as_chunks::<4>().0[..right];
    let first = pixels(rows.start);
    let solid = |x: &usize| rows.clone().all(|y| pixels(y)[*x] == first[*x]);
    let blend = |px: &[u8; 4], a: [u8; 4], b: [u8; 4]| {
        (0..4).all(|c| (a[c].min(b[c])..=a[c].max(b[c])).contains(&px[c]))
    };
    let bar = |left: usize| {
        let track = first[left];
        let bar = |y: u32| &pixels(y)[left + 1..];
        let mut blocks: Vec<Range<u32>> = Vec::new();
        for y in rows
            .clone()
            .filter(|&y| bar(y).iter().any(|px| *px != track))
        {
            match blocks.last_mut() {
                Some(block) if block.end == y => block.end += 1,
                _ => blocks.push(y..y + 1),
            }
        }
        let at = (0..blocks.len()).max_by_key(|&i| blocks[i].len())?;
        let thumb = blocks[at].clone();
        let marked: usize = blocks.iter().map(|block| block.len()).sum();
        if at > 1
            || blocks.len() - at > 2
            || thumb.len() < 2 * soft as usize + 2
            || rows.len() - marked < soft as usize
        {
            return None;
        }
        let face = bar(thumb.start + soft);
        let start = face.iter().take_while(|px| **px == track).count();
        let colour = face[start];
        let end_x = start + face[start..].iter().take_while(|px| **px == colour).count();
        let inner = thumb.start + soft..thumb.end - soft;
        let rounded = |y: u32| {
            bar(y).iter().enumerate().all(|(x, px)| {
                if (start..end_x).contains(&x) {
                    blend(px, track, colour)
                } else {
                    *px == track
                }
            })
        };
        // The corners of a card are square, or wider than this.
        let soft_end = |mut end: Range<u32>| {
            let soft = |px: &[u8; 4]| *px != track && *px != colour;
            end.any(|y| bar(y)[start..end_x].iter().any(soft))
        };
        let head = |block: &Range<u32>| {
            block.len() <= zone / 2
                && block
                    .clone()
                    .all(|y| bar(y).iter().all(|px| blend(px, track, colour)))
        };
        (face[end_x..].iter().all(|px| *px == track)
            && inner.clone().all(|y| bar(y) == face)
            && (thumb.start == rows.start || soft_end(thumb.start..inner.start))
            && (thumb.end == rows.end || soft_end(inner.end..thumb.end))
            && (thumb.start..inner.start)
                .chain(inner.end..thumb.end)
                .all(rounded)
            && blocks
                .iter()
                .enumerate()
                .all(|(i, block)| i == at || head(block)))
        .then(|| ((right - left - 1) * 4, thumb.clone()))
    };
    (right - zone..right - 1).rev().filter(solid).find_map(bar)
}

// The rows of a track that ends at a column: a band can cut the track.
pub(super) fn track<'a>(
    row: impl Fn(u32) -> &'a [u8],
    right: usize,
    rows: Range<u32>,
) -> Range<u32> {
    let middle = rows.start + rows.len() as u32 / 2;
    let plain = |y: &u32| row(*y)[right - 4..right] == row(middle)[right - 4..right];
    let above = (rows.start..middle).rev().take_while(plain).count() as u32;
    middle - above..middle + (middle..rows.end).take_while(plain).count() as u32
}

// What the raw view says about a view without its backdrop.
pub(super) struct Unveiled {
    // The bands at the top and at the bottom that stay with the screen.
    pub(super) bands: (i32, i32),
    // All rows there that are as the last joined view showed them. A band
    // cannot be larger.
    pub(super) stays: (i32, i32),
    // The rows that have no edges of their own, or the edges of another
    // row. They prove no position.
    pub(super) plain: Vec<bool>,
}

type Px = [u8; 4];

fn quads<'a>(row: &'a [u8], cols: &Range<usize>) -> &'a [Px] {
    row[cols.clone()].as_chunks::<4>().0
}

// The width of one sample of the columns, in bytes.
const LANE: usize = 32 * 4;

// More than a backdrop can change a pixel.
fn large(a: &Px, b: &Px) -> bool {
    a[3] != b[3] || (0..3).any(|c| a[c].abs_diff(b[c]) > LIMIT)
}

// One row of the overlap in the views that can prove a backdrop.
struct Line<'a> {
    // The stored row and the row of the new view.
    old: &'a [Px],
    new: &'a [Px],
    // The last joined view at the same screen row, as the screen showed it.
    here: Option<&'a [Px]>,
    // The new view at the screen row where the stored row was taken.
    there: Option<&'a [Px]>,
}

// What a pixel of a row shows. It differs from the stored pixel.
const DIFFERS: u8 = 1;
// It differs by more than a backdrop can change a pixel.
const LARGE: u8 = 2;
// It is as the last view showed it at the same place.
const STAYS: u8 = 4;
// Its stored pixel is still on the screen at the place where it was taken.
const KEPT: u8 = 8;

impl Line<'_> {
    // What each pixel of the row shows. The result says if a pixel has a
    // large difference, and if a difference is not as the last view showed
    // it at the same place.
    fn marks(&self, marks: &mut [u8]) -> (bool, bool) {
        for ((mark, old), new) in marks.iter_mut().zip(self.old).zip(self.new) {
            let step = old[0]
                .abs_diff(new[0])
                .max(old[1].abs_diff(new[1]))
                .max(old[2].abs_diff(new[2]));
            let large = step > LIMIT || old[3] != new[3];
            *mark = u8::from(old != new) | u8::from(large) << 1;
        }
        if let Some(here) = self.here {
            for ((mark, new), here) in marks.iter_mut().zip(self.new).zip(here) {
                *mark |= u8::from(new == here) << 2;
            }
        }
        if let Some(there) = self.there {
            for ((mark, old), there) in marks.iter_mut().zip(self.old).zip(there) {
                *mark |= u8::from(old == there) << 3;
            }
        }
        let all = marks.iter().fold(0, |all, mark| {
            all | (mark & LARGE) | (mark & !(mark >> 2) & DIFFERS)
        });
        (all & LARGE != 0, self.here.is_none() || all & DIFFERS != 0)
    }
}

// A wide span differs from the stored row, is as the last view showed it at
// the same place, and its stored pixels are still on the screen at the place
// where they were taken: both stayed while the document moved.
// Each such pixel also counts for its column: a margin can be narrow.
fn proves(marks: &[u8], columns: &mut [u16]) -> bool {
    let (mut run, mut wide) = (0, false);
    for (mark, column) in marks.iter().zip(columns) {
        let proven = *mark == DIFFERS | STAYS | KEPT;
        run = if proven { run + 1 } else { 0 };
        wide |= run >= RUN;
        *column += u16::from(proven);
    }
    wide
}

// Copy the stored pixel over each difference that a backdrop can make. A
// control stays with the screen too, and it has larger differences: the
// pixels between them in a span that is as the last view showed it stay as
// received. The result is the number of replaced pixels.
fn settle(old: &[Px], new: &mut [Px], marks: &[u8], large: bool) -> usize {
    if !large {
        new.copy_from_slice(old);
        return marks.iter().filter(|&mark| mark & DIFFERS != 0).count();
    }
    let mut replaced = 0;
    let mut replace = |new: &mut [Px], span: Range<usize>| {
        for x in span {
            if marks[x] & (DIFFERS | LARGE) == DIFFERS {
                new[x] = old[x];
                replaced += 1;
            }
        }
    };
    let mut x = 0;
    while x < old.len() {
        let stays = marks[x] & STAYS;
        let end = x + marks[x..]
            .iter()
            .take_while(|&mark| mark & STAYS == stays)
            .count();
        let strong = |i: &usize| marks[*i] & LARGE != 0;
        match (stays != 0, (x..end).find(strong), (x..end).rfind(strong)) {
            (true, Some(first), Some(last)) => {
                replace(new, x..first);
                replace(new, last + 1..end);
            }
            _ => replace(new, x..end),
        }
        x = end;
    }
    replaced
}

// A difference of the two rows is larger than a backdrop can make.
fn strong(old: &[u8], new: &[u8]) -> bool {
    let most = old
        .iter()
        .zip(new)
        .fold(0, |most, (a, b)| a.abs_diff(*b).max(most));
    let any = quads(old, &(0..old.len()))
        .iter()
        .zip(quads(new, &(0..new.len())))
        .fold(0, |any, (a, b)| {
            any | (u32::from_ne_bytes(*a) ^ u32::from_ne_bytes(*b))
        });
    most > LIMIT || any.to_ne_bytes()[3] != 0
}

// A pixel differs from the stored row and from the last view at the same
// place.
fn strays(old: &[u8], new: &[u8], here: &[u8]) -> bool {
    let all = 0..old.len();
    quads(old, &all)
        .iter()
        .zip(quads(new, &all))
        .zip(quads(here, &all))
        .fold(false, |any, ((old, new), here)| {
            any | ((old != new) & (new != here))
        })
}

// A view without the offsets of its backdrop.
struct Bare {
    view: Bgra8Image,
    // The position that its edges prove.
    pos: i32,
    // The rows that take the pixels of the view as it was received.
    fresh: Vec<(i32, Vec<u8>)>,
    // The backdrop has its proof.
    proven: bool,
}

// A row of the overlap that differs from its stored row.
struct Changed {
    y: i32,
    // No difference is larger than a backdrop can make.
    pale: bool,
    // A difference is not as the last view showed it at the same place.
    moved: bool,
}

impl Stitcher {
    // A row of the last joined view as the screen showed it.
    pub(super) fn shown(&self, y: i32) -> Option<&[u8]> {
        match &self.screen {
            Some((at, pixels)) => (*at == self.offset)
                .then(|| &pixels[y as usize * self.rows.stride..][..self.rows.stride]),
            None => Some(self.aligned_row(y)),
        }
    }

    // The screen is as it was at the last view that joined without its
    // backdrop. The stored rows have the backdrop of older views.
    pub(super) fn as_shown(&self, f: &Bgra8Image) -> bool {
        let (head, foot) = self.fixed.unwrap_or_default();
        self.screen.is_some()
            && f.width() as usize * 4 == self.rows.stride
            && f.height() == self.height as u32
            && (head..self.height - foot).all(|y| {
                self.shown(y).is_some_and(|shown| {
                    self.compare()
                        .matches(self.active(shown), self.active(f.row(y as u32)))
                })
            })
    }

    // The screen as it was at the view that joined without its backdrop.
    pub(super) fn keep_screen(&mut self, frame: &Bgra8Image) {
        let (_, mut pixels) = self.screen.take().unwrap_or_default();
        pixels.clear();
        pixels.reserve(self.rows.stride * self.height as usize);
        for y in 0..self.height as u32 {
            pixels.extend_from_slice(&frame.row(y)[..self.rows.stride]);
        }
        self.screen = Some((self.offset, pixels));
    }

    // The rows at the top and at the bottom that stay with the screen and
    // have a form: a band that the exact join finds only after the backdrop
    // is removed. These rows stay as received.
    fn bands_shown(
        &self,
        f: &Bgra8Image,
        cols: &Range<usize>,
        known: (i32, i32),
    ) -> ((i32, i32), (i32, i32)) {
        let h = self.height;
        let stays = |y: &i32| {
            self.shown(*y)
                .is_some_and(|shown| shown[cols.clone()] == f.row(*y as u32)[cols.clone()])
        };
        let formed = |y: i32| {
            let row = &f.row(y as u32)[cols.clone()];
            row.as_chunks::<4>().0.iter().any(|px| px != &row[..4])
        };
        let top = (0..h).take_while(stays).count() as i32;
        let head = if top > known.0 && (0..top).any(formed) {
            top
        } else {
            known.0
        };
        let bottom = (head..h).rev().take_while(stays).count() as i32;
        let foot = if bottom > known.1 && (h - bottom..h).any(formed) {
            bottom
        } else {
            known.1
        };
        let stays = (top.max(known.0), bottom.max(known.1));
        if bands_fit(h, head, foot) {
            ((head, foot), stays)
        } else {
            (known, stays)
        }
    }

    // The rows of a view at a position that have a stored row, as the exact
    // join takes them.
    fn overlap(&self, pos: i32, head: i32, foot: i32) -> Range<i32> {
        let (prior_head, prior_foot) = self.fixed.unwrap_or_default();
        let stored_head = if self.offset == self.rows.start {
            head.max(prior_head)
        } else {
            head
        };
        let stored_foot = if self.offset + self.height == self.rows.end {
            foot.max(prior_foot)
        } else {
            foot
        };
        head.max(self.rows.start + stored_head - pos)
            ..(self.height - foot).min(self.rows.end - stored_foot - pos)
    }

    // The edges of the stored rows from base to top in the columns.
    fn stored_edges(
        &self,
        old: Option<Stored>,
        cols: &Range<usize>,
        base: i32,
        top: i32,
    ) -> Stored {
        let old = old.filter(|old| old.cols == *cols);
        let mut edges = Edges::new(cols.len() / 4, (top - base) as usize);
        let mut versions = vec![0; (top - base) as usize];
        for y in base..top {
            let i = (y - base) as usize;
            let version = self.versions[(y - self.rows.start) as usize] + 1;
            versions[i] = version;
            match &old {
                Some(old)
                    if (old.base..old.base + old.versions.len() as i32).contains(&y)
                        && old.versions[(y - old.base) as usize] == version =>
                {
                    edges.copy(i, &old.edges, (y - old.base) as usize)
                }
                _ => edges.set(i, &self.rows.get(y)[cols.clone()]),
            }
        }
        Stored {
            cols: cols.clone(),
            base,
            versions,
            edges,
        }
    }

    // The positions at which the edges of the view fit the stored rows: the
    // first two, with the number of rows that fit. A position fits with a
    // few changed rows, as in the exact join.
    fn fits(&self, new: &Edges, old: &Edges, base: i32, head: i32, foot: i32) -> Vec<(i32, usize)> {
        let h = self.height;
        let least = self.minimum(h - head - foot) as usize;
        let mut found = Vec::new();
        for pos in self.offset - h + 1..self.offset + h {
            let rows = self.overlap(pos, head, foot);
            if rows.len() < least {
                continue;
            }
            let (mut matched, mut bad, mut run) = (0, 0, 0);
            let fits = rows.clone().all(|y| {
                let (a, b) = (y as usize, (pos + y - base) as usize);
                if self.excluded(y, pos + y) || !(new.detailed(a) || old.detailed(b)) {
                    return true;
                }
                if new.fits(a, old, b) {
                    matched += usize::from(new.detailed(a) && old.detailed(b));
                    run = 0;
                    true
                } else {
                    bad += 1;
                    run += 1;
                    run <= 5 && bad * 30 <= rows.len()
                }
            });
            if fits && matched >= MIN_ANCHORS {
                found.push((pos, matched));
                if found.len() == 2 {
                    break;
                }
            }
        }
        found
    }

    // The edges of the page around the position repeat at one distance: many
    // rows with detail occur again that far away. A view of one copy of
    // such a form fits at the place of another copy.
    fn repeats(
        &self,
        new: &Edges,
        old: &Edges,
        base: i32,
        pos: i32,
        (head, foot): (i32, i32),
    ) -> bool {
        let view = pos + head..pos + self.height - foot;
        let stored = base..base + old.count.len() as i32;
        let at = |q: i32| {
            if view.contains(&q) {
                Some((new, (q - pos) as usize))
            } else if stored.contains(&q) {
                Some((old, (q - base) as usize))
            } else {
                None
            }
        };
        let mut seen = HashMap::new();
        let mut runs: HashMap<i32, usize> = HashMap::new();
        for q in stored.start.min(view.start)..stored.end.max(view.end) {
            if let Some((edges, i)) = at(q).filter(|(edges, i)| edges.detailed(*i))
                && let Some(last) = seen.insert(edges.key(i), q)
                && q - last >= 96
            {
                *runs.entry(q - last).or_default() += 1;
            }
        }
        runs.values().any(|&rows| rows >= 8)
    }

    // A view that the exact join places is at that place also by its edges.
    // Each row is as it was stored, no second position fits the edges, and
    // the edges do not repeat. Else the session joins exact views only.
    pub(super) fn placed(
        &mut self,
        f: &Bgra8Image,
        pos: i32,
        rows: Range<i32>,
        old_tint: &Range<i32>,
        new_tint: &Range<i32>,
        (head, foot): (i32, i32),
    ) -> bool {
        let same = |y: i32| {
            old_tint.contains(&y)
                || new_tint.contains(&y)
                || self.body(self.rows.get(pos + y)) == self.body(f.row(y as u32))
        };
        if !rows.clone().all(same) {
            return false;
        }
        let h = self.height;
        let cols = self.columns.start..self.columns.end.min(self.inner().end - self.strip);
        if cols.len() < 4 * 64 || self.offset < self.rows.start || self.offset + h > self.rows.end {
            return true;
        }
        let base = self.rows.start.max(self.offset - h + 1);
        let top = self.rows.end.min(self.offset + 2 * h - 1);
        let mut new = Edges::new(cols.len() / 4, h as usize);
        for y in head..h - foot {
            new.set(y as usize, &f.row(y as u32)[cols.clone()]);
        }
        let old = self.edges.take();
        let stored = self.stored_edges(old, &cols, base, top);
        self.plain = self.fits(&new, &stored.edges, base, head, foot).len() == 2
            || self.repeats(&new, &stored.edges, base, pos, (head, foot));
        self.edges = Some(stored);
        !self.plain
    }

    // A scrollbar with a thin thumb in the view and in the last joined view:
    // its width in bytes, and how far each end of the thumb moved.
    fn thumbs(&self, f: &Bgra8Image, head: i32, foot: i32) -> Option<(usize, i32, i32)> {
        let right = self.inner().end;
        if self.strip != 0 || self.columns.end != right {
            return None;
        }
        let zone = self.sample.0 / 4;
        self.shown(0)?;
        let shown = |y: u32| self.shown(y as i32).unwrap_or_default();
        let found = |rows: Range<u32>| {
            let (strip, new) = thumb(zone, right / 4, rows.clone(), |y| f.row(y))?;
            let (width, old) = thumb(zone, right / 4, rows, shown)?;
            (strip == width).then_some((
                strip,
                new.start as i32 - old.start as i32,
                new.end as i32 - old.end as i32,
            ))
        };
        // The known bands can be too large, and a band can cut the track.
        let rows = head as u32..(self.height - foot) as u32;
        let track = track(|y| f.row(y), right, 0..self.height as u32);
        found(rows.clone()).or_else(|| found(track.clone()).filter(|_| track != rows))
    }

    // The columns between the panes at the sides. A pane stays with the
    // screen and has a form in most of its rows, in two lanes or more. Its
    // edges are not the edges of the document.
    fn between_panes(
        &self,
        f: &Bgra8Image,
        cols: &Range<usize>,
        body: &Range<i32>,
    ) -> Range<usize> {
        let lanes = cols.len() / LANE;
        let mut kinds = Vec::with_capacity(lanes);
        for x in (cols.start..).step_by(LANE).take(lanes) {
            let (mut formed, mut same) = (0, 0);
            for y in body.clone().step_by(2) {
                let row = &f.row(y as u32)[x..x + LANE];
                if row.as_chunks::<4>().0.iter().any(|px| px != &row[..4]) {
                    formed += 1;
                    same += usize::from(
                        self.shown(y)
                            .is_some_and(|shown| &shown[x..x + LANE] == row),
                    );
                }
            }
            kinds.push(if formed < 16 {
                None
            } else if same * 10 >= formed * 9 {
                Some(true)
            } else if same * 2 < formed {
                Some(false)
            } else {
                None
            });
        }
        let moving = |kind: &Option<bool>| *kind == Some(false);
        let still =
            |kinds: &[Option<bool>]| kinds.iter().filter(|kind| **kind == Some(true)).count() >= 2;
        let (Some(first), Some(last)) = (
            kinds.iter().position(moving),
            kinds.iter().rposition(moving),
        ) else {
            return cols.clone();
        };
        let start = if still(&kinds[..first]) {
            cols.start + first * LANE
        } else {
            cols.start
        };
        let end = if still(&kinds[last + 1..]) {
            cols.start + (last + 1) * LANE
        } else {
            cols.end
        };
        start..end
    }

    // A part of the view is exactly as the screen showed it in the last view
    // at another place, and it is not exactly at the position of the edges. That part
    // moves on its own: the picture is not fixed, or the edges are not the
    // document.
    fn apart(&self, f: &Bgra8Image, pos: i32, cols: &Range<usize>, rows: &Range<i32>) -> bool {
        const TILE: i32 = 8;
        // No row of the last view has the tile, or more than one row has it.
        const NONE: i32 = -2;
        const MANY: i32 = -1;
        let (h, d) = (self.height, pos - self.offset);
        if cols.len() < LANE || self.shown(0).is_none_or(|row| row.len() < cols.end) {
            return false;
        }
        // Each row is read one time, for all its lanes.
        let lanes = cols.len() / LANE;
        let lane = |row: &[u8], i: usize| -> u64 {
            self.sample.signature(&row[cols.start + i * LANE..][..LANE])
        };
        let mut keys = Vec::with_capacity(h as usize * lanes);
        for y in 0..h {
            let row = self.shown(y).unwrap_or_default();
            keys.extend((0..lanes).map(|i| lane(row, i)));
        }
        let tile = |a: u64, b: u64, c: u64| a ^ b.rotate_left(17) ^ c.rotate_left(39);
        let starts = (rows.start..=rows.end - TILE).step_by(TILE as usize);
        let mut view = Vec::with_capacity(starts.clone().count() * lanes);
        for y in starts.clone() {
            let full = |i: i32| f.row((y + i) as u32);
            view.extend(
                (0..lanes).map(|i| tile(lane(full(0), i), lane(full(3), i), lane(full(7), i))),
            );
        }
        // The rows of each lane with a small difference from the stored rows.
        let mut small = vec![Vec::new(); lanes];
        for y in rows.clone() {
            let (new, old) = (f.row(y as u32), self.rows.get(pos + y));
            if new[cols.clone()] == old[cols.clone()] {
                continue;
            }
            for (i, small) in small.iter_mut().enumerate() {
                let at = cols.start + i * LANE..cols.start + (i + 1) * LANE;
                let (a, b) = (&new[at.clone()], &old[at]);
                // A larger difference is a change that the join examines.
                if a != b && !strong(a, b) {
                    small.push(y);
                }
            }
        }
        let mut votes: HashMap<i32, usize> = HashMap::new();
        // The tiles of the view in one lane: the key, the row, and the row
        // of the last view with the same key.
        let mut tiles: Vec<(u64, i32, i32)> = Vec::new();
        let mut drifts = false;
        for (i, small) in small.iter().enumerate() {
            let x = cols.start + i * LANE;
            let key = |y: i32| keys[y as usize * lanes + i];
            tiles.clear();
            tiles.extend(
                starts
                    .clone()
                    .enumerate()
                    .map(|(n, y)| (view[n * lanes + i], y, NONE)),
            );
            tiles.sort_unstable();
            // Most tiles of the last view are not in the view: one bit of a
            // small table says so.
            let mut known = [0u64; 64];
            for tile in &tiles {
                known[(tile.0 >> 6 & 63) as usize] |= 1 << (tile.0 & 63);
            }
            for y in 0..=h - TILE {
                let shown = tile(key(y), key(y + 3), key(y + 7));
                if known[(shown >> 6 & 63) as usize] >> (shown & 63) & 1 == 0 {
                    continue;
                }
                let from = tiles.partition_point(|tile| tile.0 < shown);
                for tile in tiles[from..].iter_mut().take_while(|tile| tile.0 == shown) {
                    tile.2 = if tile.2 == NONE { y } else { MANY };
                }
            }
            for &(_, y, old) in &tiles {
                if old < 0 || old == y || old - y == d {
                    continue;
                }
                let new = |i: i32| &f.row((y + i) as u32)[x..x + LANE];
                let formed = new(0)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|px| px != &new(0)[..4])
                    || (1..TILE).any(|i| new(i) != new(0));
                let shown = (0..TILE).all(|i| {
                    self.shown(old + i)
                        .is_some_and(|row| row[x..x + LANE] == *new(i))
                });
                let stored = (0..TILE).all(|i| self.rows.get(pos + y + i)[x..x + LANE] == *new(i));
                if formed && shown && !stored {
                    *votes.entry(old - y).or_default() += 1;
                }
            }
            drifts = drifts || self.drifts(f, d, x, small, &key);
        }
        drifts || votes.values().any(|&n| n >= 4)
    }

    // The rows of one lane with a small difference from the stored rows are,
    // all of them, in the last view at one other distance than that of the
    // document, and they have a form from row to row. They moved on their
    // own, and no edge shows it.
    // The keys are the rows of the last view in the lane.
    fn drifts(
        &self,
        f: &Bgra8Image,
        d: i32,
        x: usize,
        new: &[i32],
        old: &dyn Fn(i32) -> u64,
    ) -> bool {
        const ROWS: usize = 16;
        const TURNS: usize = 6;
        let h = self.height;
        // A form is a change of more than a few levels from row to row: a
        // slope of the backdrop has less.
        let turn = |a: i32, b: i32| {
            let lane = |y: i32| quads(&f.row(y as u32)[x..x + LANE], &(0..LANE));
            let far = |a: &Px, b: &Px| (0..3).any(|c| a[c].abs_diff(b[c]) > 4);
            lane(a).iter().zip(lane(b)).any(|(a, b)| far(a, b))
        };
        let turns = |least: usize| {
            (1..new.len())
                .filter(|&i| turn(new[i - 1], new[i]))
                .take(least)
                .collect::<Vec<_>>()
        };
        if new.len() < ROWS || turns(TURNS).len() < TURNS {
            return false;
        }
        let key = |y: i32| self.sample.signature(&f.row(y as u32)[x..x + LANE]);
        let (first, last) = (new[0], new[new.len() - 1]);
        let ends = (key(first), key(last));
        // All the turns and the keys of the rows: for the few distances at
        // which an end of the rows is in the last view.
        let mut detail: Option<(Vec<usize>, Vec<u64>)> = None;
        let mut seen = |d2: i32| {
            // The last view has one span of the rows at a distance. The first
            // row is in a span below, the last row in a span above.
            let (y, end) = if d2 > 0 {
                (first, ends.0)
            } else {
                (last, ends.1)
            };
            if !(0..h).contains(&(y + d2)) || old(y + d2) != end {
                return false;
            }
            let (from, to) = (
                new.partition_point(|y| y + d2 < 0),
                new.partition_point(|y| y + d2 < h),
            );
            if to - from < ROWS {
                return false;
            }
            let (turns, keys) = detail
                .get_or_insert_with(|| (turns(new.len()), new.iter().map(|&y| key(y)).collect()));
            // The rows at the turns are the rows with a form: they come first.
            let inside = turns.partition_point(|&i| i <= from);
            let same = |i: usize| old(new[i] + d2) == keys[i];
            turns.get(inside + TURNS - 1).is_some_and(|&i| i < to)
                && turns[inside..inside + TURNS]
                    .iter()
                    .all(|&i| same(i - 1) && same(i))
                && (from..to).all(same)
                && new[from..to].iter().all(|&y| {
                    self.shown(y + d2)
                        .is_some_and(|row| row[x..x + LANE] == f.row(y as u32)[x..x + LANE])
                })
        };
        (1 - h..h).any(|d2| d2 != 0 && d2 != d && seen(d2))
    }

    // The view with the backdrop offsets removed, and the position that its
    // edges prove.
    fn unveil(&mut self, f: &Bgra8Image, pointer: Option<i32>) -> Option<Bare> {
        let mut stored = self.edges.take();
        let view = self.unveil_with(f, pointer, &mut stored);
        self.edges = stored;
        view
    }

    fn unveil_with(
        &mut self,
        f: &Bgra8Image,
        pointer: Option<i32>,
        stored: &mut Option<Stored>,
    ) -> Option<Bare> {
        let h = self.height;
        let stride = self.rows.stride;
        if h < 240
            || stride < 4 * 256
            || f.width() as usize * 4 != stride
            || f.height() != h as u32
            || self.offset < self.rows.start
            || self.offset + h > self.rows.end
            // After a loss the view must be at the last joined place again.
            // After an undo, only on a page that has shown its backdrop before.
            || self.plain
            || (self.recovery && !self.veiled && !self.astray)
        {
            return None;
        }
        self.shown(0)?;
        self.index_views(f, pointer);
        // The bands that the exact join has found.
        let known = if self.scoped || self.movements.seeking {
            self.fixed.unwrap_or_default()
        } else {
            self.bands(f)
        };
        // A band with a part that changed was a band in the last joined
        // view, or the layout shows it at the top. Its rows are tried when
        // the rows that stay fit no position.
        let base = self.rows.start.max(self.offset - h + 1);
        let top = self.rows.end.min(self.offset + 2 * h - 1);
        let last = self
            .fixed
            .filter(|last| last.0 >= known.0 && last.1 >= known.1 && *last != known);
        let layout = self
            .detected
            .filter(|found| found.0 > known.0 && found.0 <= h / 4)
            .map(|found| (found.0, known.1));
        let mut found = None;
        'bands: for known in [Some(known), last, layout].into_iter().flatten() {
            let mut bar = self.thumbs(f, known.0, known.1);
            let mut sought = bar.is_some();
            loop {
                let strip = self.strip.max(bar.map_or(0, |bar| bar.0));
                let cols = self.columns.start..self.columns.end.min(self.inner().end - strip);
                if cols.len() < 4 * 64 {
                    continue 'bands;
                }
                let ((head, foot), stays) = self.bands_shown(f, &cols, known);
                // The rows of a band cut the track, so the thumb shows only
                // between the bands.
                if !sought {
                    sought = true;
                    bar = self.thumbs(f, head, foot);
                    if bar.is_some() {
                        continue;
                    }
                }
                let body = head..h - foot;
                let vote = self.between_panes(f, &cols, &body);
                if vote.len() < 4 * 64 {
                    continue 'bands;
                }
                let mut new = Edges::new(vote.len() / 4, h as usize);
                for y in body.clone() {
                    new.set(y as usize, &f.row(y as u32)[vote.clone()]);
                }
                let kept = stored.take();
                let old = &stored
                    .insert(self.stored_edges(kept, &vote, base, top))
                    .edges;
                // Many independent rows with detail must prove the one
                // position. Two positions that fit are a repeat: no colour
                // can select one, because the backdrop changes the colours.
                let pos = match self.fits(&new, old, base, head, foot)[..] {
                    [(pos, matched)] if matched >= 24 && pos == self.offset && self.astray => {
                        // After a loss the view is back at the last joined
                        // place. It joins nothing: the next view can.
                        self.plain = self.repeats(&new, old, base, pos, (head, foot));
                        self.back = !self.plain;
                        return None;
                    }
                    [(pos, matched)] if matched >= 24 && pos != self.offset && !self.astray => pos,
                    [] => continue 'bands,
                    [_, _] => {
                        self.plain = true;
                        return None;
                    }
                    // A position fits: other bands cannot help.
                    _ => return None,
                };
                // A thumb moves against the document, by less, or stays. A
                // shape that moves with the document is a part of it.
                let d = pos - self.offset;
                let against = |moved: i32| {
                    moved == 0 || (moved.signum() == d.signum() && moved.abs() <= d.abs())
                };
                match bar {
                    Some((_, start, end)) if !(against(start) && against(end)) => bar = None,
                    _ => {
                        found = Some((pos, cols, ((head, foot), stays), new, bar));
                        break 'bands;
                    }
                }
            }
        }
        let (pos, cols, ((head, foot), stays), new, bar) = found?;
        let old = &stored.as_ref()?.edges;
        let body = head..h - foot;
        let rows = self.overlap(pos, head, foot);
        if self.repeats(&new, old, base, pos, (head, foot)) {
            self.plain = true;
            return None;
        }
        // The view after the end of a loss joins only near that place.
        if self.returned && (pos - self.offset).abs() * 3 > body.len() as i32 {
            return None;
        }
        let mut pixels = std::mem::take(&mut self.spare);
        pixels.clear();
        pixels.reserve(stride * h as usize);
        for y in 0..h {
            pixels.extend_from_slice(&f.row(y as u32)[..stride]);
        }
        let mut columns = vec![0u16; cols.len() / 4];
        // A highlight stays with the screen at the pointer. Its rows, and the
        // rows that have left it, prove no backdrop.
        let shift = pos - self.offset;
        let lit = |y: i32| {
            pointer.is_some_and(|p| (y - p).abs() < HOVER || (y - (p - shift)).abs() < HOVER)
        };
        let (mut replaced, mut proved) = (0, 0);
        let mut differ = Vec::new();
        let mut marks = vec![0; cols.len() / 4];
        for y in rows.clone() {
            let doc = pos + y;
            let old = &self.rows.get(doc)[cols.clone()];
            let new = &f.row(y as u32)[cols.clone()];
            if old == new {
                continue;
            }
            let at = y as usize * stride;
            // The backdrop has its proof. A row with small differences only
            // takes its stored pixels.
            if (self.veiled || proved >= RUN) && !strong(old, new) {
                let here = self.shown(y).map(|row| &row[cols.clone()]);
                let moved = here.is_none_or(|here| here != new && strays(old, new, here));
                differ.push(Changed {
                    y,
                    pale: true,
                    moved,
                });
                pixels[at + cols.start..at + cols.end].copy_from_slice(old);
                replaced += 1;
                continue;
            }
            let taken = doc - self.patches.evidence[(doc - self.rows.start) as usize].origin;
            let line = Line {
                old: quads(self.rows.get(doc), &cols),
                new: quads(f.row(y as u32), &cols),
                here: self.shown(y).map(|row| quads(row, &cols)),
                there: (taken != y && body.contains(&taken))
                    .then(|| quads(f.row(taken as u32), &cols)),
            };
            let (large, moved) = line.marks(&mut marks);
            differ.push(Changed {
                y,
                pale: !large,
                moved,
            });
            let both = line.here.is_some() && line.there.is_some();
            proved += usize::from(both && !lit(y) && proves(&marks, &mut columns));
            replaced += settle(
                line.old,
                pixels[at + cols.start..at + cols.end]
                    .as_chunks_mut::<4>()
                    .0,
                &marks,
                large,
            );
        }
        let apart = self.apart(f, pos, &cols, &rows);
        // Nothing to remove but a thumb: the exact join decides alone.
        if (replaced == 0 && bar.is_none()) || apart {
            self.spare = pixels;
            return None;
        }
        // A backdrop stayed with the screen in this view or in a view before
        // it. A narrow margin shows it in few columns of many rows.
        let proven = self.veiled || proved >= RUN || columns.iter().any(|&n| i32::from(n) >= REACH);
        // The rows with differences are in parts, between exact rows. A part
        // with differences only where the last view showed the same pixels
        // at the same place stays with the screen: a control or a backdrop.
        // It stays as it was stored. Another part with small differences
        // only can be a part of the page that changed.
        if !proven && !differ.iter().all(|row| row.pale) {
            self.spare = pixels;
            return None;
        }
        let left = if pos > self.offset {
            rows.start..rows.start + REACH
        } else {
            rows.end - REACH..rows.end
        };
        let again = |row: &Changed| self.renewed.binary_search(&(pos + row.y)).is_ok();
        // Such a part takes the pixels of this view when it begins inside
        // the view: then all its rows change together. Rows of a part that
        // have left the view cannot change with it. That part keeps its
        // stored pixels, which needs a backdrop, or newer pixels that it
        // took before.
        // A row shows the backdrop: a wide span of it stayed with the screen
        // while the document moved.
        let veiled = |row: &Changed| {
            let (y, doc) = (row.y, pos + row.y);
            let taken = doc - self.patches.evidence[(doc - self.rows.start) as usize].origin;
            let (Some(here), true) = (self.shown(y), taken != y && body.contains(&taken)) else {
                return false;
            };
            let (old, new) = (
                quads(self.rows.get(doc), &cols),
                quads(f.row(y as u32), &cols),
            );
            let (here, there) = (quads(here, &cols), quads(f.row(taken as u32), &cols));
            let mut run = 0;
            !lit(y)
                && (0..old.len()).any(|x| {
                    let stayed = old[x] != new[x]
                        && !large(&old[x], &new[x])
                        && new[x] == here[x]
                        && old[x] == there[x];
                    run = if stayed { run + 1 } else { 0 };
                    run >= RUN
                })
        };
        let mut fresh = Vec::new();
        for part in differ.chunk_by(|a, b| a.y + 1 == b.y) {
            if !part.iter().any(|row| row.moved) {
                continue;
            }
            if !part.iter().any(|row| left.contains(&row.y)) {
                // Below a proven backdrop, a part that shows it keeps its
                // first look.
                if part.iter().all(|row| row.pale) && !(proven && part.iter().any(veiled)) {
                    let raw = |row: &Changed| (row.y, f.row(row.y as u32)[..stride].to_vec());
                    fresh.extend(part.iter().map(raw));
                }
            } else if !proven && !part.iter().all(again) {
                self.spare = pixels;
                return None;
            }
        }
        // The shadow of a band: the rows next to it in which each remaining
        // difference is as the last view showed it at the same place.
        let shadow = |y: i32| {
            let at = y as usize * stride;
            let new = quads(&pixels[at..at + stride], &cols);
            let old = quads(self.rows.get(pos + y), &cols);
            old != new
                && self.shown(y).is_some_and(|here| {
                    let here = quads(here, &cols);
                    (0..old.len()).all(|x| old[x] == new[x] || new[x] == here[x])
                })
        };
        let (mut above, mut below) = (head, foot);
        if head > 0 && rows.start == head {
            above += rows.clone().take_while(|&y| shadow(y)).count() as i32;
        }
        if foot > 0 && rows.end == h - foot {
            below += rows.clone().rev().take_while(|&y| shadow(y)).count() as i32;
        }
        let (head, foot) = if bands_fit(h, above, below) {
            (above, below)
        } else {
            (head, foot)
        };
        let rows = rows.start.max(head)..rows.end.min(h - foot);
        if let Some((strip, ..)) = bar {
            let right = self.inner().end;
            let bar = right - strip..right;
            for y in rows.clone() {
                let at = y as usize * stride;
                pixels[at + bar.start..at + bar.end]
                    .copy_from_slice(&self.rows.get(pos + y)[bar.clone()]);
            }
            for (y, row) in &mut fresh {
                row[bar.clone()].copy_from_slice(&self.rows.get(pos + *y)[bar.clone()]);
            }
        }
        // The backdrop makes each stored row different from all others. Only
        // a row with edges that no other stored row has can prove a position.
        let mut keys: HashMap<u64, u32> = HashMap::with_capacity((top - base) as usize);
        for i in 0..(top - base) as usize {
            *keys.entry(old.key(i)).or_default() += 1;
        }
        let mut plain = vec![true; h as usize];
        for y in rows.clone() {
            let i = (pos + y - base) as usize;
            plain[y as usize] =
                !(new.detailed(y as usize) && old.detailed(i) && keys[&old.key(i)] == 1);
        }
        self.unveiled = Some(Unveiled {
            bands: (head, foot),
            stays,
            plain,
        });
        fresh.retain(|(y, _)| rows.contains(y));
        let view = Bgra8Image::from_vec(f.width(), f.height(), f.width() * 4, pixels).ok()?;
        Some(Bare {
            view,
            pos,
            fresh,
            proven: proven && replaced > 0,
        })
    }

    // A stored row takes the pixels of the view that has joined.
    fn renew(&mut self, y: i32, row: &[u8]) {
        let doc = self.offset + y;
        self.save_evidence(doc, true);
        let i = (doc - self.rows.start) as usize;
        let hash = self.key(row);
        self.revision += 1;
        self.versions[i] = self.revision;
        self.patches.evidence[i].origin = self.offset;
        self.patches.evidence[i].confirmed = 0;
        let old = std::mem::replace(&mut self.hashes[i], hash);
        let (count, at) = self.index.get_mut(&old).expect("stored signature");
        *count -= 1;
        *at ^= doc;
        if *count == 0 {
            self.index.remove(&old);
        }
        let (count, at) = self.index.entry(hash).or_default();
        *count += 1;
        *at ^= doc;
        self.rows.set(doc, row);
        self.previous[y as usize] = hash;
    }

    // Last attempt for a refused view. The result is the view to remember.
    pub(super) fn join_unveiled(
        &mut self,
        frame: &Bgra8Image,
        pointer: Option<i32>,
        direction: Option<Direction>,
        mark: &undo::Mark,
        request: Option<prediction::Forward>,
    ) -> Option<(Option<Bgra8Image>, State)> {
        let old = self.rejection;
        let unveiled = self.unveil(frame, pointer);
        let Bare {
            mut view,
            pos: expected,
            fresh,
            proven,
        } = unveiled?;
        // The wheel says which way the page went, and a forward request how
        // far. Without them only the exact join places a view above the
        // first row.
        let shift = expected - self.offset;
        let wheel = self.wheel.against(direction, shift);
        if wheel == Some(true)
            || self.against_thumb(shift)
            || request.is_some_and(|request| !request.allows(shift))
            || (wheel.is_none() && request.is_none() && expected < self.rows.start)
        {
            self.spare = view.into_pixels();
            self.unveiled = None;
            return None;
        }
        self.inspected = false;
        self.hashed = None;
        // The rules for a view after a loss stay in force.
        let state = self.attempt(&view, frame, pointer, Some(expected), direction, mark, None);
        self.hashed = None;
        self.unveiled = None;
        match state {
            State::Good if fresh.is_empty() => {
                self.veiled |= proven;
                Some((Some(view), state))
            }
            State::Good => {
                self.veiled |= proven;
                let stride = self.rows.stride;
                for (y, row) in &fresh {
                    self.renew(*y, row);
                    view.pixels_mut()[*y as usize * stride..][..stride].copy_from_slice(row);
                }
                self.renewed
                    .extend(fresh.iter().map(|(y, _)| self.offset + y));
                self.renewed.sort_unstable();
                self.renewed.dedup();
                Some((Some(view), state))
            }
            State::Blank(_) => Some((None, state)),
            _ => {
                if !self.vetoed {
                    self.rejection = old;
                }
                self.overlays.locate(frame);
                self.spare = view.into_pixels();
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(values: &[u8]) -> Vec<u8> {
        values.iter().flat_map(|&v| [v, v, v, 255]).collect()
    }

    #[test]
    fn the_edges_of_text_fit_over_another_backdrop_only() {
        let edges = |values: &[u8]| {
            let mut edges = Edges::new(values.len(), 1);
            edges.set(0, &row(values));
            edges
        };
        let mut text = [250u8; 200];
        for x in (10..190).step_by(6) {
            text[x..x + 2].fill(40);
        }
        // The backdrop adds a slope and one step of its own.
        let mut veiled = text;
        for (x, v) in veiled.iter_mut().enumerate() {
            *v = v.saturating_sub((x / 20) as u8 + if x > 100 { 25 } else { 0 });
        }
        // One stem is at another place.
        let mut other = text;
        other[100..102].fill(250);
        other[103..105].fill(40);
        let (a, b, c) = (edges(&text), edges(&veiled), edges(&other));
        assert!(a.detailed(0) && a.fits(0, &b, 0) && b.fits(0, &a, 0));
        assert!(!a.fits(0, &c, 0) && !c.fits(0, &b, 0));
        assert!(!edges(&[250; 200]).detailed(0) && !a.fits(0, &edges(&[250; 200]), 0));
    }
}

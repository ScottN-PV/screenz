use super::{Bgra8Image, Range, Stitcher};

// Only accept a flat background change. Strong changes to the glyphs
// or to unrelated content still have to pass the normal overlap checks.
fn tint(a: &[u8], b: &[u8]) -> Option<([u8; 4], [u8; 4])> {
    let a = a.as_chunks::<4>().0;
    let b = b.as_chunks::<4>().0;
    let pair = (a[0], b[0]);
    if pair.0 == pair.1 || (0..3).any(|i| pair.0[i].abs_diff(pair.1[i]) > 80) {
        return None;
    }
    let mut fill = 0;
    for (&x, &y) in a.iter().zip(b) {
        if (x, y) == pair {
            fill += 1;
            continue;
        }
        for i in 0..3 {
            if x[i].abs_diff(y[i]) > pair.0[i].abs_diff(pair.1[i]).saturating_add(8) {
                return None;
            }
        }
    }
    (fill * 2 >= a.len()).then_some(pair)
}

// Only keep the connected background under the cursor. A one-row
// separator can belong to the item above it.
pub(super) fn background<'a>(
    y: i32,
    height: i32,
    pixel: impl Fn(i32) -> &'a [u8],
) -> Option<Range<i32>> {
    for i in [y, y - 1] {
        if i < 0 {
            continue;
        }
        let color = pixel(i);
        let mut r = i..i + 1;
        while r.start > 0 && r.len() <= 160 && pixel(r.start - 1) == color {
            r.start -= 1;
        }
        while r.end < height && r.len() <= 160 && pixel(r.end) == color {
            r.end += 1;
        }
        if r.len() > 160 {
            return None;
        }
        if r.len() >= 6 {
            return Some(r);
        }
        if r.len() != 1 {
            return None;
        }
    }
    None
}

// The cursor sample and the duplicated frame can disagree by one item.
// Include the row separator in the pitch of a bordered item.
pub(super) fn excluded<'a>(
    area: Range<i32>,
    height: i32,
    pixel: impl Fn(i32) -> &'a [u8],
) -> Range<i32> {
    // A single flat tint bounded by the same document background on
    // both sides identifies the item independently of pointer timing.
    if area.start >= 2 && area.end + 1 < height {
        let base = pixel(area.start - 2);
        let tint = pixel(area.start);
        let pitch = area.end - area.start + 1;
        if base != tint
            && (0..3).all(|c| base[c].abs_diff(tint[c]) <= 80)
            && area.start >= pitch
            && area.end + pitch <= height
            && area
                .clone()
                .all(|i| pixel(i - pitch) == base && pixel(i + pitch) == base)
            && (0..height).filter(|&i| pixel(i) == base).count() * 3 > height as usize
            && (0..height).all(|i| area.contains(&i) || pixel(i) != tint)
        {
            return area;
        }
    }
    let pitch = area.end - area.start + 1;
    (area.start - pitch).max(0)..(area.end + pitch).min(height)
}

impl Stitcher {
    pub(super) fn hover_spans(
        &self,
        frame: &Bgra8Image,
        pos: i32,
        overlap: Range<i32>,
        pointer: Option<i32>,
        max: i32,
    ) -> (Range<i32>, Range<i32>) {
        let cap = max.min(160);

        let color = |y: i32| {
            tint(
                self.body(self.rows.get(pos + y)),
                self.body(frame.row(y as u32)),
            )
        };
        let span = |at: i32, overlap: Range<i32>| {
            if overlap.is_empty() {
                return None;
            }
            let anchor = at.clamp(overlap.start, overlap.end - 1);
            if at.abs_diff(anchor) >= cap as u32 {
                return None;
            }
            // The bottom separator of a list item can keep its original color.
            let (y, pair) = [anchor, anchor - 1].into_iter().find_map(|y| {
                if overlap.contains(&y) {
                    color(y).map(|p| (y, p))
                } else {
                    None
                }
            })?;
            let mut r = y..y + 1;
            while r.start > overlap.start
                && r.end - r.start <= cap
                && color(r.start - 1) == Some(pair)
            {
                r.start -= 1;
            }
            while r.end < overlap.end && r.end - r.start <= cap && color(r.end) == Some(pair) {
                r.end += 1;
            }
            let clipped = r.start == overlap.start || r.end == overlap.end;
            (r.end.max(at + 1) - r.start.min(at) <= cap && (clipped || r.len() >= 6)).then_some(r)
        };
        let new = pointer
            .and_then(|p| {
                let area = background(p, self.height, |i| &self.active(frame.row(i as u32))[..4])?;
                if area.len() > cap as usize {
                    return None;
                }
                span(p, overlap.start.max(area.start)..overlap.end.min(area.end))
            })
            .unwrap_or(0..0);
        let old = self
            .highlights
            .iter()
            .find_map(|(p, r)| {
                let clip = overlap.start.max(r.start - pos)..overlap.end.min(r.end - pos);
                span(*p - pos, clip).filter(|r| r.end <= new.start || r.start >= new.end)
            })
            .unwrap_or(0..0);
        (old, new)
    }

    // A selection can cut through the highlighted item. Remember only initially
    // copied pixels. A later hover must never overwrite a clean stored row.
    pub(super) fn record_pointer(
        &mut self,
        frame: &Bgra8Image,
        pos: i32,
        pointer: Option<i32>,
        overlap: Range<i32>,
        exposed: Range<i32>,
        repair: Range<i32>,
    ) {
        let visible = pos + overlap.start..pos + overlap.end;
        self.highlights.retain_mut(|(p, r)| {
            if !repair.is_empty() {
                let clean = pos + repair.start..pos + repair.end;
                if clean.contains(&r.start) {
                    r.start = clean.end;
                }
                if clean.contains(&(r.end - 1)) {
                    r.end = clean.start;
                }
                if clean.contains(p) {
                    return false;
                }
            }
            if visible.start <= r.start
                && visible.end >= r.end
                && pointer.is_none_or(|y| (*p - pos - y).abs() >= 160)
            {
                return false;
            }
            r.start < r.end
        });
        if let Some(y) = pointer
            && !exposed.is_empty()
            && let Some(area) =
                background(y, self.height, |i| &self.active(frame.row(i as u32))[..4])
        {
            let range = exposed.start.max(area.start)..exposed.end.min(area.end);
            if !range.is_empty() {
                self.highlights
                    .push((pos + y, pos + range.start..pos + range.end));
            }
        }
    }
}

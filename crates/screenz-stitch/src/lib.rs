//! Conservative integer translation for a vertically scrolling BGRA viewport.
use screenz_core::Bgra8Image;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
mod hover;
mod layout;
mod outer;
mod overlay;
mod patch;
mod prediction;
use patch::{Evidence, Patches};
mod undo;
mod veil;
use std::time::Duration;

pub const MAX_HEIGHT: usize = 60_000;
pub const MAX_BYTES: usize = 400_000_000;
const BLOCK: i32 = 64;
const MIN_ANCHORS: usize = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum State {
    Good,
    Blank(i32),
    Waiting,
    Lost,
}

/// Reason for the last refused frame. Discriminants are scroll.csv column offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    Anchors,
    Still,
    Ambiguous,
    Overlap,
    Pixels,
    Fixed,
    Run,
    Proof,
    Bounds,
    Wheel,
}
impl Rejection {
    pub const COUNT: usize = Self::Wheel as usize + 1;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

#[derive(Clone, Copy, Default)]
enum WheelSign {
    #[default]
    Unknown,
    Learning(bool),
    Known(bool),
    Disabled,
}
impl WheelSign {
    // Two independently verified moves establish the hardware polarity.
    // A conflict can veto once, never a sequence of subsequent frames.
    fn veto(&mut self, raw: Option<Direction>, shift: i32) -> bool {
        let Some(raw) = raw.filter(|_| shift != 0) else {
            return false;
        };
        let aligned = (raw == Direction::Up) == (shift < 0);
        match *self {
            Self::Unknown => *self = Self::Learning(aligned),
            Self::Learning(a) if a == aligned => *self = Self::Known(a),
            Self::Learning(_) => *self = Self::Disabled,
            Self::Known(a) if a != aligned => {
                *self = Self::Disabled;
                return true;
            }
            _ => {}
        }
        false
    }

    // What the moves that joined say about this move: it is against an
    // established polarity, or it is as they were.
    fn against(&self, raw: Option<Direction>, shift: i32) -> Option<bool> {
        let aligned = (raw? == Direction::Up) == (shift < 0);
        match *self {
            Self::Known(a) => Some(a != aligned),
            Self::Learning(a) if a == aligned => Some(false),
            _ => None,
        }
    }
}

pub struct Rows {
    blocks: VecDeque<Vec<u8>>,
    stride: usize,
    start: i32,
    end: i32,
}

impl Rows {
    fn new(stride: usize) -> Self {
        Self {
            blocks: VecDeque::new(),
            stride,
            start: 0,
            end: 0,
        }
    }
    pub fn width(&self) -> u32 {
        (self.stride / 4) as u32
    }
    pub fn row(&self, y: u32) -> &[u8] {
        assert!((y as usize) < self.height());
        self.get(self.start + y as i32)
    }
    /// Consume the capture in document order. Release each block after the callback.
    pub fn drain<E>(mut self, mut write: impl FnMut(&[u8]) -> Result<(), E>) -> Result<(), E> {
        while let Some(block) = self.blocks.pop_front() {
            let skip = self.start.rem_euclid(BLOCK) as usize;
            let n = (BLOCK as usize - skip).min(self.height());
            write(&block[skip * self.stride..(skip + n) * self.stride])?;
            self.start += n as i32;
        }
        Ok(())
    }
    pub fn height(&self) -> usize {
        (self.end - self.start) as usize
    }
    fn index(&self, y: i32) -> (usize, usize) {
        let block = y.div_euclid(BLOCK) - self.start.div_euclid(BLOCK);
        (block as usize, y.rem_euclid(BLOCK) as usize * self.stride)
    }
    fn get(&self, y: i32) -> &[u8] {
        let (b, p) = self.index(y);
        &self.blocks[b][p..p + self.stride]
    }
    fn set(&mut self, y: i32, row: &[u8]) {
        if y < self.start {
            debug_assert_eq!(y, self.start - 1);
            if self.start.rem_euclid(BLOCK) == 0 {
                self.blocks
                    .push_front(vec![0; self.stride * BLOCK as usize]);
            }
            self.start = y;
        } else if y == self.end {
            if y.rem_euclid(BLOCK) == 0 {
                self.blocks.push_back(vec![0; self.stride * BLOCK as usize]);
            }
            self.end += 1;
        }
        let (b, p) = self.index(y);
        self.blocks[b][p..p + self.stride].copy_from_slice(row);
    }
}

#[derive(Clone, Copy)]
struct Sample(usize);
impl Sample {
    // A flat track with a single solid thumb. Text, narrow borders and
    // unbroken margins must not erase evidence at the right edge.
    fn scrollbar(self, frame: &Bgra8Image) -> usize {
        self.scrollbar_at(frame, frame.width() as usize)
    }
    fn scrollbar_at(self, frame: &Bgra8Image, right: usize) -> usize {
        self.scrollbar_in(frame, right, 0..frame.height())
    }
    fn scrollbar_in(self, frame: &Bgra8Image, right: usize, rows: Range<u32>) -> usize {
        if rows.end.saturating_sub(rows.start) < 24 || right == 0 {
            return 0;
        }
        let mut width = self.0;
        let mut spans = [0usize; 3];
        let mut colors = [[0; 4]; 3];
        let mut n = 0;
        for y in rows {
            let row = &frame.row(y).as_chunks::<4>().0[..right];
            let color = row[row.len() - 1];
            if n == 0 || colors[n - 1] != color {
                if n == 3 {
                    return 0;
                }
                colors[n] = color;
                n += 1;
            }
            spans[n - 1] += 1;
            width = width.min(
                4 * row
                    .iter()
                    .rev()
                    .take(width / 4)
                    .take_while(|&&px| px == color)
                    .count(),
            );
            if width < 16 {
                return 0;
            }
        }
        if (n == 2 && spans[0].min(spans[1]) >= 8)
            || (n == 3 && colors[0] == colors[2] && spans[1] >= 8)
        {
            width
        } else {
            0
        }
    }
    fn signature(self, row: &[u8]) -> u64 {
        let (chunks, tail) = row.as_chunks::<32>();
        let mut acc = [1u64, 3, 5, 7];
        const M: u64 = 0x9e3779b185ebca87;
        for c in chunks {
            for (a, x) in acc.iter_mut().zip(c.as_chunks::<8>().0) {
                *a = (*a ^ u64::from_ne_bytes(*x))
                    .wrapping_mul(M)
                    .rotate_left(23);
            }
        }
        let mut hash = acc.into_iter().fold(0u64, |v, a| (v ^ a).wrapping_mul(M));
        for x in tail.as_chunks::<4>().0 {
            hash = (hash ^ u64::from(u32::from_ne_bytes(*x))).wrapping_mul(M);
        }
        hash
    }

    fn differences(self, a: &[u8], b: &[u8]) -> usize {
        if a == b {
            return 0;
        }
        let split = a.len() - self.0;
        let mut count = a[..split]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b[..split].as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        let mut bar = 0;
        // Ignore only solid right-edge runs consistent with a scrollbar thumb.
        for (left, right) in a[split..]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b[split..].as_chunks::<4>().0)
            .rev()
        {
            if *left != a[a.len() - 4..] && *right != b[b.len() - 4..] {
                break;
            }
            bar += 1;
        }
        let end = if bar >= 4 && a[a.len() - 4..] != b[b.len() - 4..] {
            a.len() - bar * 4
        } else {
            a.len()
        };
        count += a[split..end]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(b[split..end].as_chunks::<4>().0)
            .filter(|(a, b)| a != b)
            .count();
        count
    }
    fn matches(self, a: &[u8], b: &[u8]) -> bool {
        self.differences(a, b) <= a.len() / 400
    }
}

pub struct Stitcher {
    movements: undo::Movements,
    patches: Patches,
    overlays: overlay::Overlays,
    // One search for new overlays is enough for each view.
    inspected: bool,
    // The columns behind the hashes of the current view.
    hashed: Option<Range<usize>>,
    sample: Sample,
    strip: usize,
    // The last joined view as the screen showed it, and its position, when
    // the remembered view has the pixels of older views in it.
    screen: Option<(i32, Vec<u8>)>,
    columns: Range<usize>,
    // The bytes at the left and at the right of the box that are outside the page.
    outer: [usize; 2],
    // The bytes at each side that were equal in all views, and those of the last view.
    still: [usize; 2],
    rim: Vec<u8>,
    scoped: bool,
    rejection: Rejection,
    recovery: bool,
    // A fixed backdrop was replaced in a view that joined without a loss.
    veiled: bool,
    // The document rows that took the pixels of a newer view when their
    // first small difference showed no backdrop.
    renewed: Vec<i32>,
    // A view was lost, and no view since then has joined.
    astray: bool,
    // The last view ended a loss at the last joined place. The next view
    // must be near it.
    returned: bool,
    // The edges of this view fit at the last joined place, after a loss.
    back: bool,
    // The edges of the page repeat, or a view fitted two places: the session
    // joins exact views only.
    plain: bool,
    // The edges of stored rows, kept from view to view.
    edges: Option<veil::Stored>,
    // The pixels of the last view without its backdrop, for the next one.
    spare: Vec<u8>,
    // The views in a row that joined only without their backdrop, after the
    // retries.
    veils: u8,
    // The bands that the layout of this view shows, when its join failed.
    detected: Option<(i32, i32)>,
    // What the raw view says about the view without its backdrop, during
    // the attempt to join that view.
    unveiled: Option<veil::Unveiled>,
    wheel: WheelSign,
    vetoed: bool,
    // The step of the thumb of the scrollbar at the side, while a view tries
    // to join.
    thumb: Option<outer::Step>,
    // The rows of that thumb at the last joined view, and the first steps
    // of the page and of the thumb between two joined views.
    bar: Option<Range<u32>>,
    rate: Option<(i32, i32)>,
    // The page step of the last joined view, for keep_thumb.
    last_step: i32,
    highlights: Vec<(i32, Range<i32>)>,
    previous_hover: Range<i32>,
    next_hover: Range<i32>,
    stored_hover: VecDeque<bool>,
    // A row replacement cancels its old coordinate by XOR. A count of one identifies a unique row.
    index: HashMap<u64, (usize, i32)>,
    hashes: VecDeque<u64>,
    // A comparison hash excludes side panes and changes when detection
    // narrows the viewport. Preview validity depends on full-row writes.
    revision: u64,
    versions: VecDeque<u64>,
    rows: Rows,
    height: i32,
    limit: usize,
    offset: i32,
    fixed: Option<(i32, i32)>,
    previous: Vec<u64>,
    next: Vec<u64>,
    locations: HashMap<u64, i32>,
    votes: HashMap<i32, usize>,
}

impl Stitcher {
    pub fn new(first: &Bgra8Image) -> Option<Self> {
        Self::with_dpi(first, 96)
    }
    pub fn with_dpi(first: &Bgra8Image, dpi: u32) -> Option<Self> {
        let sample = Sample((first.width() as usize / 4).min((dpi as usize + 2) / 4) * 4);
        let stride = first.width() as usize * 4;
        let limit = MAX_HEIGHT.min(MAX_BYTES.checked_div(stride)?);
        let h = first.height() as usize;
        if h == 0 || h > limit || stride > MAX_BYTES / BLOCK as usize {
            return None;
        }
        let strip = sample.scrollbar(first);
        let mut rows = Rows::new(stride);
        let mut index = HashMap::with_capacity(h);
        let mut previous = Vec::with_capacity(h);
        for y in 0..h {
            let row = first.row(y as u32);
            rows.set(y as i32, row);
            let hash = sample.signature(&row[..stride - strip]);
            let (count, pos) = index.entry(hash).or_insert((0, 0));
            *count += 1;
            *pos ^= y as i32;
            previous.push(hash);
        }
        Some(Self {
            rows,
            movements: Default::default(),
            patches: Patches::new(h),
            overlays: Default::default(),
            inspected: false,
            hashed: None,
            sample,
            strip,
            screen: None,
            columns: 0..stride,
            outer: [0; 2],
            still: [outer::RIM * usize::from(stride >= 16 * outer::RIM); 2],
            rim: Vec::new(),
            scoped: false,
            rejection: Rejection::Bounds,
            recovery: false,
            veiled: false,
            renewed: Vec::new(),
            astray: false,
            returned: false,
            back: false,
            plain: false,
            edges: None,
            spare: Vec::new(),
            veils: 0,
            detected: None,
            unveiled: None,
            wheel: WheelSign::default(),
            thumb: None,
            bar: None,
            rate: None,
            last_step: 0,
            vetoed: false,
            highlights: Vec::new(),
            previous_hover: 0..0,
            next_hover: 0..0,
            stored_hover: VecDeque::from(vec![false; h]),
            index,
            hashes: previous.iter().copied().collect(),
            revision: 0,
            versions: vec![0; h].into(),
            height: h as i32,
            limit,
            offset: 0,
            fixed: None,
            previous,
            next: Vec::with_capacity(h),
            locations: HashMap::with_capacity(h),
            votes: HashMap::with_capacity(h),
        })
    }
    pub fn body_height(&self) -> i32 {
        let (head, foot) = self.fixed.unwrap_or_default();
        self.height - head - foot
    }
    pub fn height(&self) -> usize {
        self.rows.height()
    }
    pub fn full(&self) -> bool {
        self.height() >= self.limit
    }
    pub fn position(&self) -> i32 {
        self.offset
    }
    pub fn assembled(&self) -> &Rows {
        &self.rows
    }
    /// Stable row coordinates let the preview reuse scaled rows after a prepend.
    pub fn first_row(&self) -> i32 {
        self.rows.start
    }
    pub fn row_version(&self, y: usize) -> u64 {
        self.versions[y]
    }

    pub fn pixel_capacity(&self) -> usize {
        self.rows.blocks.iter().map(Vec::capacity).sum()
    }

    fn active<'a>(&self, row: &'a [u8]) -> &'a [u8] {
        &row[self.columns.clone()]
    }
    fn body<'a>(&self, row: &'a [u8]) -> &'a [u8] {
        let end = self.columns.end.min(self.inner().end - self.strip);
        &row[self.columns.start..end]
    }
    fn key(&self, row: &[u8]) -> u64 {
        self.sample.signature(self.body(row))
    }
    fn compare(&self) -> Sample {
        if self.columns.end == self.inner().end {
            self.sample
        } else {
            Sample(0)
        }
    }
    fn write(&mut self, y: i32, src: i32, frame: &Bgra8Image) {
        let hash = self.next[src as usize];
        let (veil, fringe) = self.overlays.tiles(src);
        self.store(
            y,
            frame.row(src as u32),
            hash,
            self.next_hover.contains(&src),
            Evidence {
                origin: y - src,
                confirmed: 0,
                veil,
                fringe,
            },
        );
    }
    fn store(&mut self, y: i32, row: &[u8], hash: u64, excluded: bool, evidence: Evidence) {
        if (self.rows.start..self.rows.end).contains(&y) {
            let locked = self.patches.evidence[(y - self.rows.start) as usize].confirmed;
            if locked != 0
                && (locked & !evidence.confirmed != 0
                    || locked & self.changed_tiles(self.rows.get(y), row) != 0)
            {
                return;
            }
            self.save_evidence(y, true);
        }
        self.revision += 1;
        if y < self.rows.start {
            self.patches.evidence.push_front(evidence);
            self.versions.push_front(self.revision);
            self.hashes.push_front(hash);
            self.stored_hover.push_front(excluded);
        } else if y == self.rows.end {
            self.patches.evidence.push_back(evidence);
            self.versions.push_back(self.revision);
            self.hashes.push_back(hash);
            self.stored_hover.push_back(excluded);
        } else {
            self.patches.evidence[(y - self.rows.start) as usize] = evidence;
            self.versions[(y - self.rows.start) as usize] = self.revision;
            self.stored_hover[(y - self.rows.start) as usize] = excluded;
            let old = std::mem::replace(&mut self.hashes[(y - self.rows.start) as usize], hash);
            let (count, pos) = self.index.get_mut(&old).expect("stored signature");
            *count -= 1;
            *pos ^= y;
            if *count == 0 {
                self.index.remove(&old);
            }
        }
        let (count, pos) = self.index.entry(hash).or_default();
        *count += 1;
        *pos ^= y;
        self.rows.set(y, row);
    }

    fn excluded(&self, y: i32, document_y: i32) -> bool {
        self.next_hover.contains(&y)
            || self.previous_hover.contains(&(document_y - self.offset))
            || (self.recovery && self.stored_hover[(document_y - self.rows.start) as usize])
    }

    fn bands(&self, frame: &Bgra8Image) -> (i32, i32) {
        let same = |&y: &i32| self.previous[y as usize] == self.next[y as usize];
        let edge = |y: i32| {
            let row = self.active(frame.row(y as u32));
            !self.next_hover.contains(&y)
                && self.overlays.tiles(y) == (0, 0)
                && self.locations.get(&self.next[y as usize]) == Some(&y)
                && row.as_chunks::<4>().0.iter().any(|px| px != &row[..4])
        };
        let prefix = (0..self.height).take_while(same).count() as i32;
        let top = if (0..prefix).any(edge) { prefix } else { 0 };
        let suffix = (top..self.height).rev().take_while(same).count() as i32;
        let bottom = if (self.height - suffix..self.height).any(edge) {
            suffix
        } else {
            0
        };
        // A later blank line can touch the padding. It cannot grow a known
        // band unless a new unique stationary row also appeared there.
        let (old_head, old_foot) = self.fixed.unwrap_or_default();
        let top = if old_head > 0 && top > old_head && !(old_head..top).any(edge) {
            old_head
        } else {
            top
        };
        let bottom = if old_foot > 0
            && bottom > old_foot
            && !(self.height - bottom..self.height - old_foot).any(edge)
        {
            old_foot
        } else {
            bottom
        };
        if !bands_fit(self.height, top, bottom) {
            self.fixed.unwrap_or_default()
        } else {
            (top, bottom)
        }
    }

    fn update_body_scrollbar(&mut self, frame: &Bgra8Image, head: i32, foot: i32) -> bool {
        let right = self.inner().end;
        if self.strip != 0 || self.columns.end != right || (head == 0 && foot == 0) {
            return false;
        }
        let body_end = self.height - foot;
        if body_end <= head {
            return false;
        }
        let strip = self
            .sample
            .scrollbar_in(frame, right / 4, head as u32..body_end as u32);
        if strip > 0 {
            self.set_strip(strip);
            true
        } else {
            false
        }
    }

    fn motion(
        &mut self,
        frame: &Bgra8Image,
        head: i32,
        foot: i32,
        pointer: Option<i32>,
    ) -> Result<i32, State> {
        let body = head as usize..(self.height - foot) as usize;
        self.votes.clear();
        let mut stationary = 0;
        let mut still = 0;
        let mut peak = 0;
        let mut pos = 0;
        for i in body.clone() {
            if self.next_hover.contains(&(i as i32)) {
                continue;
            }
            let hash = self.next[i];
            if hash == self.previous[i] {
                if self.previous_hover.contains(&(i as i32)) {
                    continue;
                }
                stationary += 1;
                if self.locations.get(&hash) == Some(&(i as i32)) {
                    still += 1;
                }
                continue;
            }
            let prior = if self.recovery {
                self.index.get(&hash).and_then(|&(count, p)| {
                    (count == 1 && p >= self.rows.start + head && p < self.rows.end - foot)
                        .then_some(p)
                })
            } else {
                self.locations
                    .get(&hash)
                    .and_then(|&p| (p >= head && p < self.height - foot).then_some(self.offset + p))
            };
            if let Some(p) = prior
                && !self.excluded(i as i32, p)
            {
                let candidate = p - i as i32;
                let votes = self.votes.entry(candidate).or_default();
                *votes += 1;
                if *votes > peak {
                    peak = *votes;
                    pos = candidate;
                }
            }
        }
        if peak < MIN_ANCHORS {
            self.rejection = Rejection::Anchors;
            let sparse = self
                .locations
                .values()
                .filter(|p| **p >= 0)
                .take(MIN_ANCHORS)
                .count()
                < MIN_ANCHORS;
            return Err(if sparse || stationary * 2 >= body.len() {
                State::Waiting
            } else {
                State::Lost
            });
        }
        if still >= peak || stationary * 10 >= body.len() * 9 {
            self.rejection = Rejection::Still;
            return Err(State::Waiting);
        }
        self.rejection = Rejection::Ambiguous;
        let mut rivals = 0;
        let mut best_error = None;
        for (&other, &votes) in &self.votes {
            if pos == other {
                continue;
            }
            // A short movement can have a strong rival in a second card.
            // Resolve it only on a complete pixel match, before masking.
            if votes * 2 > peak {
                let d = pos - self.offset;
                if self.recovery
                    || d.abs() * 4 > self.height - head - foot
                    || pointer.is_some()
                    || !(head.max(head - d)..(self.height - foot).min(self.height - foot - d)).all(
                        |y| self.active(self.rows.get(pos + y)) == self.active(frame.row(y as u32)),
                    )
                {
                    return Err(State::Waiting);
                }
            }
            if votes >= 2 && votes * 10 > peak {
                rivals += 1;
                if rivals > 2 {
                    return Err(State::Waiting);
                }
                let best = *best_error
                    .get_or_insert_with(|| self.error_rate(frame, pos, head, foot, pointer));
                if self.error_rate(frame, other, head, foot, pointer) <= best {
                    return Err(State::Waiting);
                }
            }
        }
        Ok(pos)
    }
    // Colour changes alone cannot identify successive copies of the same
    // form. Check the predominant long period in the proposed local image.
    fn repeated_form(&self, f: &Bgra8Image, pos: i32, head: i32, foot: i32) -> bool {
        let h = self.height;
        let lo = pos.min(self.rows.start.max(pos - h / 2)) + head;
        let hi = (pos + h).max(self.rows.end.min(pos + h + h / 2)) - foot;
        let count = (hi - lo) as usize;
        if !(128..=4096).contains(&count) {
            return false;
        }
        let key = |y: i32| {
            if (pos + head..pos + h - foot).contains(&y) {
                self.next[(y - pos) as usize]
            } else {
                self.hashes[(y - self.rows.start) as usize]
            }
        };
        let row = |y: i32| {
            if (pos + head..pos + h - foot).contains(&y) {
                self.active(f.row((y - pos) as u32))
            } else {
                self.active(self.rows.get(y))
            }
        };
        let mut seen = HashMap::with_capacity(count);
        let mut runs = vec![0u16; count];
        let mut peak = 0;
        let mut period = 0;
        for y in lo..hi {
            if let Some(previous) = seen.insert(key(y), y) {
                let d = (y - previous) as usize;
                if d >= 96 && count - d >= 48 {
                    runs[d] += 1;
                    if runs[d] > peak {
                        peak = runs[d];
                        period = d;
                    }
                }
            }
        }
        if peak < 8 {
            return false;
        }
        let detailed = |y| {
            row(y)
                .as_chunks::<4>()
                .0
                .windows(2)
                .filter(|x| x[0] != x[1])
                .take(8)
                .count()
                == 8
        };
        let mut evidence = 0;
        let mut changed = 0;
        for y in lo + period as i32..hi {
            let prior = y - period as i32;
            if key(y) != key(prior) {
                changed += 1;
                if changed * 2 > count - period {
                    return false;
                }
                let mut paint = None;
                let mut transitions = 0;
                for (a, b) in row(y)
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(row(prior).as_chunks::<4>().0)
                {
                    if a != b {
                        if paint != Some((a, b)) {
                            transitions += 1;
                            if transitions > 4 {
                                return false;
                            }
                        }
                        paint = Some((a, b));
                    }
                }
            } else if evidence < 8 && key(y) != key(y - 1) && detailed(y) {
                evidence += 1;
            }
        }
        evidence >= 8
    }

    fn minimum(&self, body: i32) -> i32 {
        if self.recovery {
            16.max((body + 3) / 4)
        } else {
            (body / 16).clamp(16, 64)
        }
    }

    fn error_rate(
        &self,
        frame: &Bgra8Image,
        pos: i32,
        head: i32,
        foot: i32,
        pointer: Option<i32>,
    ) -> f64 {
        let start = head.max(self.rows.start + head - pos);
        let end = (self.height - foot).min(self.rows.end - foot - pos);
        if end - start < self.minimum(self.height - head - foot) {
            return f64::INFINITY;
        }
        let (old, new) = self.hover_spans(
            frame,
            pos,
            start..end,
            pointer,
            (self.height - head - foot) / 4,
        );
        let mut compared = 0usize;
        let errors: usize = (start..end)
            .filter(|y| !old.contains(y) && !new.contains(y) && !self.excluded(*y, pos + *y))
            .map(|y| {
                compared += 1;
                self.compare().differences(
                    self.active(self.rows.get(pos + y)),
                    self.active(frame.row(y as u32)),
                )
            })
            .sum();
        if compared < MIN_ANCHORS {
            return f64::INFINITY;
        }
        errors as f64 / compared as f64
    }

    pub fn at_reference(&self, frame: &Bgra8Image) -> bool {
        self.at_reference_at(frame, None)
    }

    pub fn at_reference_at(&self, frame: &Bgra8Image, pointer: Option<i32>) -> bool {
        if self.rows.stride != frame.width() as usize * 4
            || self.height != frame.height() as i32
            || self.rows.start > self.offset
            || self.offset + self.height > self.rows.end
        {
            return false;
        }
        if self.as_shown(frame) {
            return true;
        }
        let (head, foot) = self.fixed.unwrap_or_default();
        let body = head..self.height - foot;
        let (old, new) = self.hover_spans(
            frame,
            self.offset,
            body.clone(),
            pointer.filter(|y| body.contains(y)),
            (self.height - head - foot) / 4,
        );
        let matches = |y| {
            old.contains(&y)
                || new.contains(&y)
                || self.compare().matches(
                    self.active(self.rows.get(self.offset + y)),
                    self.active(frame.row(y as u32)),
                )
                || self.changed_tiles(self.rows.get(self.offset + y), frame.row(y as u32))
                    & !self.covered(y, self.offset + y)
                    == 0
        };
        if body.clone().all(matches) || self.same_aligned_view(frame, body.clone()) {
            return true;
        }
        if !self.scoped {
            return false;
        }
        let plan = self.plan(frame, self.offset, body.clone(), &old, &new);
        let mut unique = 0;
        for y in body {
            if plan.excludes(y) {
                continue;
            }
            if !matches(y) {
                return false;
            }
            let p = self.offset + y;
            if !self.excluded(y, p)
                && !old.contains(&y)
                && !new.contains(&y)
                && self.index.get(&self.hashes[(p - self.rows.start) as usize]) == Some(&(1, p))
                && self.active(frame.row(y as u32)) == self.active(self.rows.get(p))
            {
                unique += 1;
            }
        }
        unique >= MIN_ANCHORS
    }

    pub fn push(&mut self, frame: &Bgra8Image) -> State {
        self.push_at(frame, None)
    }
    pub fn with_pointer(mut self, row: Option<i32>) -> Self {
        if let Some(y) = row.filter(|y| (0..self.height).contains(y))
            && let Some(span) =
                hover::background(y, self.height, |i| &self.active(self.rows.get(i))[..4])
        {
            self.previous_hover = hover::excluded(span.clone(), self.height, |i| {
                &self.active(self.rows.get(i))[..4]
            });
            for i in self.previous_hover.clone() {
                self.stored_hover[i as usize] = true;
            }
            self.highlights.push((y, span));
        }
        self
    }
    /// Pass a viewport row only if the cursor is inside this capture.
    pub fn push_at(&mut self, frame: &Bgra8Image, row: Option<i32>) -> State {
        self.push_directed(frame, row, None)
    }
    pub fn vetoed(&self) -> bool {
        self.vetoed
    }
    pub fn push_directed(
        &mut self,
        frame: &Bgra8Image,
        row: Option<i32>,
        direction: Option<Direction>,
    ) -> State {
        self.push_timed(frame, row, direction, Duration::ZERO)
    }
    pub fn push_timed(
        &mut self,
        frame: &Bgra8Image,
        row: Option<i32>,
        direction: Option<Direction>,
        time: Duration,
    ) -> State {
        self.push_frame(frame, row, direction, time, None)
    }
    // The exact join, the retries and the join without the backdrop.
    fn pass(
        &mut self,
        frame: &Bgra8Image,
        pointer: Option<i32>,
        direction: Option<Direction>,
        mark: &undo::Mark,
        request: Option<prediction::Forward>,
    ) -> (State, Option<(Option<Bgra8Image>, State)>) {
        let refused = |state: State| matches!(state, State::Lost | State::Waiting);
        let old_strip = self.strip;
        let mut state = self.join(frame, pointer, None, direction, mark, request);
        if refused(state) && self.strip != old_strip {
            self.set_strip(old_strip);
        }
        // Pages that join exactly never reach this, so their result is unchanged.
        let veil = |s: &Self, state: State| refused(state) && !s.vetoed && !s.full();
        // The last views joined only without their backdrop: this comes
        // before the retries, which cost more.
        let early = self.veils >= 2 && veil(self, state);
        let mut unveiled = if early {
            self.join_unveiled(frame, pointer, direction, mark, request)
        } else {
            None
        };
        if unveiled.is_none() {
            state = self.retry(frame, frame, pointer, None, direction, mark, request, state);
            // The layout can show a band that the first attempt did not have.
            if veil(self, state) && (!early || self.detected.is_some()) {
                unveiled = self.join_unveiled(frame, pointer, direction, mark, request);
            }
        }
        self.veils = match (&unveiled, state) {
            (Some(_), _) if early => self.veils,
            (Some(_), _) => self.veils.saturating_add(1),
            (None, State::Good | State::Blank(_)) => 0,
            (None, _) => self.veils,
        };
        (state, unveiled)
    }

    fn push_frame(
        &mut self,
        frame: &Bgra8Image,
        row: Option<i32>,
        direction: Option<Direction>,
        time: Duration,
        request: Option<prediction::Forward>,
    ) -> State {
        let mark = self.checkpoint(time);
        self.detected = None;
        self.back = false;
        self.vetoed = false;
        self.inspected = false;
        self.hashed = None;
        self.keep_rim(frame);
        let pointer = row.filter(|y| (0..self.height).contains(y));
        let refused = |state: State, view: &Option<(Option<Bgra8Image>, State)>| {
            let state = view.as_ref().map_or(state, |view| view.1);
            matches!(state, State::Lost | State::Waiting)
        };
        let plain = self.plain;
        self.thumb = self.thumb_step(frame);
        let (mut state, mut unveiled) = self.pass(frame, pointer, direction, &mark, request);
        let mut moved = self.thumb.take().map(|thumb| thumb.moved);
        // The view can join without the columns that are outside the page.
        // What the first pass found with them says nothing about the page.
        if refused(state, &unveiled)
            && !self.vetoed
            && let Some((outer, thumb)) = self.outside(frame)
        {
            let before = self.before();
            self.set_outer(outer);
            (self.plain, self.back, self.thumb) = (plain, false, thumb);
            let again = self.pass(frame, pointer, direction, &mark, request);
            let trial = self.thumb.take();
            if refused(again.0, &again.1) {
                self.restore(before);
            } else {
                (state, unveiled) = again;
                moved = trial.map(|thumb| thumb.moved);
            }
        }
        if let Some((view, joined)) = &unveiled {
            state = *joined;
            if view.is_some() {
                self.keep_screen(frame);
            }
        } else if state == State::Good {
            self.screen = None;
        } else if state == State::Lost && !self.vetoed && (self.back || self.as_shown(frame)) {
            // The screen is as the last joined view left it.
            state = State::Waiting;
            self.rejection = Rejection::Still;
        }
        if self.outer[1] != 0 && state == State::Good {
            self.keep_thumb(frame, self.last_step, moved);
        }
        let view = unveiled.and_then(|(view, _)| view);
        let frame = view.as_ref().unwrap_or(frame);
        self.recovery = match state {
            State::Good | State::Blank(_) => false,
            State::Lost => true,
            State::Waiting => !(self.back || self.at_reference_at(frame, pointer)),
        };
        // A view at the last joined place ends a loss. A view that waits
        // away from that place starts none.
        (self.astray, self.returned) = match state {
            State::Good | State::Blank(_) => (false, false),
            State::Lost => (true, false),
            State::Waiting => (self.astray && self.recovery, self.astray && !self.recovery),
        };
        if self.plain {
            self.screen = None;
        }
        self.remember_view(frame, state);
        self.patches.refused = if self.recovery {
            self.patches.refused + 1
        } else {
            0
        };
        if !self.recovery {
            self.movements.seeking = false;
        }
        if let Some(view) = view {
            self.spare = view.into_pixels();
        }
        state
    }
    // Join, then retry with a learned overlay, then with a detected layout.
    #[allow(clippy::too_many_arguments)]
    fn attempt(
        &mut self,
        frame: &Bgra8Image,
        raw: &Bgra8Image,
        pointer: Option<i32>,
        expected: Option<i32>,
        direction: Option<Direction>,
        mark: &undo::Mark,
        request: Option<prediction::Forward>,
    ) -> State {
        let old_strip = self.strip;
        let state = self.join(frame, pointer, expected, direction, mark, request);
        let refused = |state: State| matches!(state, State::Lost | State::Waiting);
        if refused(state) && self.strip != old_strip {
            self.set_strip(old_strip);
        }
        self.retry(
            frame, raw, pointer, expected, direction, mark, request, state,
        )
    }

    // The retries of a refused view: with a learned overlay, then with a
    // detected layout.
    #[allow(clippy::too_many_arguments)]
    fn retry(
        &mut self,
        frame: &Bgra8Image,
        raw: &Bgra8Image,
        pointer: Option<i32>,
        expected: Option<i32>,
        direction: Option<Direction>,
        mark: &undo::Mark,
        request: Option<prediction::Forward>,
        mut state: State,
    ) -> State {
        let open = !(request.is_some() && self.rejection == Rejection::Ambiguous)
            && !self.movements.seeking
            && !self.full()
            && frame.width() as usize * 4 == self.rows.stride
            && frame.height() == self.height as u32;
        let refused = |state: State| matches!(state, State::Lost | State::Waiting);
        if open && refused(state) && !self.vetoed {
            let reason = self.rejection;
            let old = (self.fixed, self.scoped, self.strip);
            if self.reveal(frame) {
                self.replay(raw, mark);
                state = self.join(frame, pointer, expected, direction, mark, request);
                if refused(state) && self.patches.unplaced {
                    (self.fixed, self.scoped) = (old.0, old.1);
                    self.set_strip(old.2);
                }
            } else {
                self.rejection = reason;
            }
        }
        if open
            && refused(state)
            && !self.vetoed
            && let Some(retry) = self.join_layout(frame, raw, pointer, direction, mark)
        {
            state = retry;
        }
        state
    }
    /// Read only after Lost or Waiting away from the reference.
    pub fn rejection(&self) -> Rejection {
        self.rejection
    }

    // Retry between the fixed panes and bands that this view shows.
    fn join_layout(
        &mut self,
        frame: &Bgra8Image,
        raw: &Bgra8Image,
        pointer: Option<i32>,
        direction: Option<Direction>,
        mark: &undo::Mark,
    ) -> Option<State> {
        let (layout, expected) = self.detect(frame)?;
        if self.unveiled.is_none() && layout.columns == self.columns {
            self.detected = Some(layout.bands);
        }
        // Below a backdrop, only rows that stay as received can be a band.
        if let Some(view) = &self.unveiled
            && (layout.bands.0 > view.stays.0 || layout.bands.1 > view.stays.1)
        {
            return None;
        }
        let old = (self.columns.clone(), self.fixed, self.scoped, self.strip);
        let narrowed = layout.columns != old.0;
        self.reindex(layout.columns);
        self.fixed = Some(layout.bands);
        self.scoped = true;
        self.update_body_scrollbar(frame, layout.bands.0, layout.bands.1);
        let mut retry = self.join(frame, pointer, Some(expected), direction, mark, None);
        if narrowed && matches!(retry, State::Lost | State::Waiting) && !self.vetoed {
            let reason = self.rejection;
            if self.reveal(frame) {
                self.replay(raw, mark);
                retry = self.join(frame, pointer, Some(expected), direction, mark, None);
            } else {
                self.rejection = reason;
            }
        }
        if matches!(retry, State::Good | State::Blank(_)) {
            return Some(retry);
        }
        self.reindex(old.0);
        self.set_strip(old.3);
        self.fixed = old.1;
        self.scoped = old.2;
        self.vetoed.then_some(State::Lost)
    }

    fn hash_view(&mut self, frame: &Bgra8Image) {
        if self.hashed.as_ref() != Some(&self.columns) {
            self.next.clear();
            for y in 0..frame.height() {
                self.next.push(self.key(frame.row(y)));
            }
            self.hashed = Some(self.columns.clone());
        }
    }

    // Hash the rows of the new view and count the distinct rows of the last one.
    fn index_views(&mut self, frame: &Bgra8Image, pointer: Option<i32>) -> usize {
        self.hash_view(frame);
        self.next_hover = pointer
            .and_then(|p| {
                hover::background(p, self.height, |i| &self.active(frame.row(i as u32))[..4])
            })
            .map_or(0..0, |area| {
                hover::excluded(area, self.height, |i| {
                    &self.active(frame.row(i as u32))[..4]
                })
            });
        self.locations.clear();
        // Keep duplicate hashes ambiguous even if just one occurrence is masked.
        for (i, &hash) in self.previous.iter().enumerate() {
            self.locations
                .entry(hash)
                .and_modify(|p| *p = -1)
                .or_insert(i as i32);
        }
        let mut distinct_hashes = self.locations.len();
        for i in self.previous_hover.clone() {
            if let Some(p) = self.locations.get_mut(&self.previous[i as usize])
                && *p >= 0
            {
                *p = -1;
                distinct_hashes -= 1;
            }
        }
        distinct_hashes
    }

    // A refused view became useful when an overlay explained it. Join it first,
    // or the next view can be too far from the known rows.
    fn replay(&mut self, raw: &Bgra8Image, mark: &undo::Mark) {
        if !self.patches.unplaced {
            return;
        }
        let pixels = std::mem::take(&mut self.patches.received);
        let (w, h) = (self.rows.width(), self.height as u32);
        let Ok(view) = Bgra8Image::from_vec(w, h, w * 4, pixels) else {
            return;
        };
        // Continue from the last joined view if only the overlay stopped the first refused ones.
        let recovery = std::mem::replace(&mut self.recovery, self.patches.refused > 3);
        let saved = self.thumb;
        self.thumb = self.thumb_step(&view);
        self.patches.raw = false;
        self.hashed = None;
        let replayed = self.join(&view, None, None, None, mark, None);
        self.hashed = None;
        if replayed == State::Good {
            let moved = self.thumb.take().map(|thumb| thumb.moved);
            if self.outer[1] != 0 {
                self.keep_thumb(&view, self.last_step, moved);
            }
            self.thumb = self.thumb_step(raw);
            self.recovery = false;
            self.remember_view(&view, State::Good);
        } else {
            self.thumb = saved;
            self.recovery = recovery;
            self.patches.raw = true;
            self.patches.received = view.pixels().to_vec();
        }
    }

    fn join(
        &mut self,
        frame: &Bgra8Image,
        pointer: Option<i32>,
        expected: Option<i32>,
        direction: Option<Direction>,
        mark: &undo::Mark,
        request: Option<prediction::Forward>,
    ) -> State {
        self.rejection = Rejection::Bounds;
        if self.full() {
            return State::Waiting;
        }
        if frame.width() as usize * 4 != self.rows.stride || frame.height() != self.height as u32 {
            return State::Lost;
        }
        self.overlays.locate(frame);
        let mut distinct_hashes = self.index_views(frame, pointer);
        let current = self.fixed.unwrap_or_default();
        let exact = request
            .filter(|_| pointer.is_none() && expected.is_none())
            .and_then(|request| {
                self.exact_forward(frame, current.0..self.height - current.1, request)
            });
        let exact = match exact.transpose() {
            Ok(step) => step,
            Err(reason) => {
                self.rejection = reason;
                return State::Lost;
            }
        };
        let (head, foot) = if let Some(view) = &self.unveiled {
            view.bands
        } else if exact.is_some() || self.scoped || self.movements.seeking {
            current
        } else {
            self.bands(frame)
        };
        if exact.is_none() && self.update_body_scrollbar(frame, head, foot) {
            distinct_hashes = self.index_views(frame, pointer);
        }
        let pos = if let Some(step) = exact {
            self.offset + step
        } else {
            match self.motion(frame, head, foot, pointer) {
                Ok(pos) => pos,
                Err(state) => return state,
            }
        };
        if expected.is_some_and(|e| e != pos) {
            self.rejection = Rejection::Ambiguous;
            return State::Lost;
        }
        if self.movements.seeking && (pos < self.rows.start || pos + self.height > self.rows.end) {
            self.rejection = Rejection::Overlap;
            return State::Lost;
        }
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
        let start = head.max(self.rows.start + stored_head - pos);
        let end = (self.height - foot).min(self.rows.end - stored_foot - pos);
        let overlap = end - start;
        if overlap < self.minimum(self.height - head - foot) {
            self.rejection = Rejection::Overlap;
            return State::Lost;
        }
        let (old_tint, new_tint) = self.hover_spans(
            frame,
            pos,
            start..end,
            pointer,
            (self.height - head - foot) / 4,
        );
        let plan = self.plan(frame, pos, start..end, &old_tint, &new_tint);
        let mut disputed_pixels = 0;
        let mut exact_anchors = 0;
        let mut informative = 0;
        let mut first = None;
        let mut last = 0;
        let mut bad = 0;
        let mut changed = 0;
        let mut run = 0;
        for y in start..end {
            if plan.excludes(y) || old_tint.contains(&y) || new_tint.contains(&y) {
                run = 0;
                continue;
            }
            let differences = self.compare().differences(
                self.active(self.rows.get(pos + y)),
                self.active(frame.row(y as u32)),
            );
            // An unplaced change is negative evidence, even for solid fills.
            // It cannot supply an anchor or a run of matching rows.
            if plan.disputed(y) {
                disputed_pixels += differences;
                continue;
            }
            let key = self.hashes[(pos + y - self.rows.start) as usize];
            let distinct = if exact.is_some() {
                self.next[y as usize] == key
                    && self
                        .active(frame.row(y as u32))
                        .as_chunks::<4>()
                        .0
                        .windows(2)
                        .filter(|p| p[0] != p[1])
                        .take(12)
                        .count()
                        == 12
            } else if self.recovery {
                self.index.get(&key) == Some(&(1, pos + y)) && self.next[y as usize] == key
            } else {
                self.locations.get(&key).is_some_and(|&p| p >= 0)
            };
            let plain = self
                .unveiled
                .as_ref()
                .is_some_and(|view| view.plain[y as usize]);
            if distinct && !plain && !self.excluded(y, pos + y) {
                informative += 1;
                exact_anchors += usize::from(differences == 0 && self.next[y as usize] == key);
                first.get_or_insert(y);
                last = y;
            }
            if differences > self.columns.len() / 8 || (self.recovery && differences != 0) {
                self.rejection = Rejection::Pixels;
                return State::Lost;
            }
            if differences > 1 {
                changed += 1;
                let old_y = pos + y - self.offset;
                if self.previous[y as usize] == self.next[y as usize]
                    || ((head..self.height - foot).contains(&old_y)
                        && self.previous[old_y as usize] == self.next[old_y as usize])
                {
                    self.rejection = Rejection::Fixed;
                    return State::Lost;
                }
            }
            if differences > self.columns.len() / 400 {
                run += 1;
                bad += 1;
                if y == start || y == end - 1 || run > 5 || bad * 30 > overlap {
                    self.rejection = Rejection::Run;
                    return State::Lost;
                }
            } else {
                run = 0;
            }
        }
        // Charge every changed pixel against independent unchanged rows.
        // A moving panel also needs evidence outside the damaged area.
        let width = self.columns.len() / 4;
        // One far jump with a known overlay can return near the last view. Then the text
        // only has to rule out repeated cards. Those have few rows that occur once.
        let near_return = self.overlays.any()
            && self.patches.refused <= 1
            && self
                .votes
                .iter()
                .all(|(&d, &n)| d == pos || n * 5 <= exact_anchors)
            && changed == 0
            && disputed_pixels == 0
            && exact_anchors >= 48
            && last - first.unwrap_or(last) >= 128
            && (pos - self.offset).abs() * 2 <= self.height - head - foot;
        let sparse_return = pos != self.offset
            && self.recovery
            && informative * 5 < self.height as usize * 2
            && !near_return;
        let support = exact_anchors * width;
        let area = overlap as usize * width;
        if disputed_pixels > 0
            && (self.recovery
                || support < area / 5 + disputed_pixels
                || (!self.scoped && (support * 3 < 2 * area || disputed_pixels * 6 > support)))
        {
            self.rejection = Rejection::Proof;
            return State::Lost;
        }
        if sparse_return || informative < MIN_ANCHORS || changed * 6 > informative {
            self.rejection = Rejection::Proof;
            return State::Lost;
        }
        // One heading between blank margins cannot identify a page. Repeated code
        // lines can corroborate unique text only across an exact overlap.
        if distinct_hashes * 5 < self.previous.len() * 4 && last - first.unwrap_or(last) < 64 {
            if self.recovery && (pos < self.rows.start || pos + self.height > self.rows.end) {
                self.rejection = Rejection::Proof;
                return State::Lost;
            }
            let anchor = first.unwrap_or(last);
            let corroborated = changed == 0
                && overlap >= 100
                && (start..end).any(|y| {
                    if self.excluded(y, pos + y)
                        || plan.excludes(y)
                        || plan.disputed(y)
                        || old_tint.contains(&y)
                        || new_tint.contains(&y)
                        || (anchor - y).abs() < 64
                        || self.active(self.rows.get(pos + y)) != self.active(frame.row(y as u32))
                    {
                        return false;
                    }
                    let pixels = self.active(frame.row(y as u32)).as_chunks::<4>().0;
                    pixels
                        .windows(2)
                        .filter(|pair| pair[0] != pair[1])
                        .take(12)
                        .count()
                        == 12
                });
            if !corroborated {
                self.rejection = Rejection::Proof;
                return State::Lost;
            }
        }
        if exact.is_none()
            && distinct_hashes * 5 < self.previous.len() * 4
            && self.repeated_form(frame, pos, head, foot)
        {
            self.rejection = Rejection::Ambiguous;
            return State::Lost;
        }
        // Below a backdrop each row hash occurs once, so a view of a later
        // copy of a form has all its votes at the place of an older copy.
        // After a loss, or where the edges repeat, nothing tells the two
        // apart.
        if self.unveiled.is_none()
            && exact.is_none()
            && (self.veiled || !self.renewed.is_empty())
            && (self.plain
                || self.astray
                || !self.placed(frame, pos, start..end, &old_tint, &new_tint, (head, foot)))
        {
            self.rejection = Rejection::Ambiguous;
            return State::Lost;
        }
        let room = (self.limit - self.height()) as i32;
        let before = (self.rows.start - pos).clamp(0, room);
        let after = (pos + self.height - self.rows.end).clamp(0, room);
        let new_start = self.rows.start - before;
        let new_body = after + stored_foot - foot;
        let exposed = if before > 0 {
            new_start - pos + head..new_start - pos + stored_head + before
        } else if after > 0 {
            end..end + new_body
        } else {
            0..0
        };
        // Validate both source spans before changing any block, including at a size limit.
        if exposed.start < 0 || exposed.end > self.height || exposed.end < exposed.start {
            self.rejection = Rejection::Bounds;
            return State::Lost;
        }
        if self.against_thumb(pos - self.offset) {
            self.rejection = Rejection::Proof;
            return State::Lost;
        }
        if exact.is_none()
            && !exposed.is_empty()
            && exposed.clone().all(|y| {
                let row = self.active(frame.row(y as u32));
                row.as_chunks::<4>()
                    .0
                    .iter()
                    .all(|px| px == &self.active(frame.row(exposed.start as u32))[..4])
            })
        {
            return State::Blank(pos);
        }
        // An unknown translucent control can pass as a small patch. Learn it before
        // its pixels become confirmed content.
        if plan.patched && !std::mem::replace(&mut self.inspected, true) {
            if self.reveal(frame) {
                let state = self.join(frame, pointer, expected, direction, mark, request);
                if state == State::Good {
                    return state;
                }
                self.overlays = Default::default();
                self.patches.marks.clear();
            }
            return self.join(frame, pointer, expected, direction, mark, request);
        }
        if self.wheel.veto(direction, pos - self.offset) {
            self.vetoed = true;
            self.rejection = Rejection::Wheel;
            return State::Lost;
        }
        self.remember(mark, pos, (before, after), (stored_head, stored_foot));
        self.record_pointer(frame, pos, pointer, start..end, exposed, old_tint.clone());
        self.apply_plan(frame, pos, start..end, plan);
        self.extend_edges(
            frame,
            pos,
            (before, after),
            (stored_head, stored_foot),
            (head, foot),
        );
        self.last_step = pos - self.offset;
        self.offset = pos;
        self.fixed = Some((head, foot));
        std::mem::swap(&mut self.previous, &mut self.next);
        self.hashed = None;
        std::mem::swap(&mut self.previous_hover, &mut self.next_hover);
        State::Good
    }

    // An edge belongs to the frame that extended it. Interior views cannot
    // refresh it. Every body row uses its document coordinate, even at a limit.
    fn extend_edges(
        &mut self,
        frame: &Bgra8Image,
        pos: i32,
        (before, after): (i32, i32),
        (old_head, old_foot): (i32, i32),
        (head, foot): (i32, i32),
    ) {
        if before > 0 {
            let first = self.rows.start - before;
            for y in (first..self.rows.start + old_head).rev() {
                let src = if y < first + head { y - first } else { y - pos };
                self.write(y, src, frame);
            }
        }
        if after > 0 {
            let last = self.rows.end + after;
            for y in self.rows.end - old_foot..last {
                let src = if y >= last - foot {
                    self.height - (last - y)
                } else {
                    y - pos
                };
                self.write(y, src, frame);
            }
        }
    }

    pub fn into_rows(self) -> Rows {
        self.rows
    }

    pub fn finish(self) -> Bgra8Image {
        let mut pixels = Vec::with_capacity(self.rows.stride * self.height());
        for y in self.rows.start..self.rows.end {
            pixels.extend_from_slice(self.rows.get(y));
        }
        Bgra8Image::from_vec(
            (self.rows.stride / 4) as u32,
            self.height() as u32,
            self.rows.stride as u32,
            pixels,
        )
        .unwrap()
    }
}

/// Checks whether fixed top/bottom bands leave enough contiguous scrolling body.
/// Small viewports (`h < 480`) keep the strict `<= h / 2` cap; larger viewports
/// allow stacked headers or two-pane layouts when at least 25% of the viewport
/// and 180px of scrolling body remain.
fn bands_fit(h: i32, top: i32, bottom: i32) -> bool {
    if top < 0 || bottom < 0 {
        return false;
    }
    let fixed = top + bottom;
    if h < 480 {
        fixed * 2 <= h
    } else {
        let body = h - fixed;
        body >= 180 && body * 4 >= h
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod edge;

use super::*;

// Keep at least the most recent movement, even for an unusually large band.
const EDGE_BUDGET: usize = 32 * 1024 * 1024;
#[derive(Default)]
pub(super) struct Movements {
    cuts: VecDeque<Cut>,
    bytes: usize,
    last: Option<Duration>,
    pub(super) seeking: bool,
}

#[derive(Clone)]
pub(super) struct Mark {
    time: Duration,
    start: i32,
    end: i32,
    offset: i32,
    fixed: Option<(i32, i32)>,
    columns: Range<usize>,
    outer: [usize; 2],
    bar: Option<Range<u32>>,
    rate: Option<(i32, i32)>,
    scoped: bool,
    strip: usize,
    veiled: bool,
    plain: bool,
}

struct Cut {
    mark: Mark,
    hover: Range<i32>,
    highlights: Vec<(i32, Range<i32>)>,
    changes: HashMap<i32, Change>,
    // The screen at the mark, when the stored rows do not show it.
    screen: Option<(i32, Vec<u8>)>,
    // The rows that had taken the pixels of a newer view at the mark.
    renewed: Vec<i32>,
    bytes: usize,
}
struct Change {
    prior: Evidence,
    hover: bool,
    pixels: Option<Box<[u8]>>,
}
impl Stitcher {
    pub(super) fn checkpoint(&self, time: Duration) -> Mark {
        Mark {
            time,
            start: self.rows.start,
            end: self.rows.end,
            offset: self.offset,
            columns: self.columns.clone(),
            outer: self.outer,
            bar: self.bar.clone(),
            rate: self.rate,
            fixed: self.fixed,
            scoped: self.scoped,
            strip: self.strip,
            veiled: self.veiled,
            plain: self.plain,
        }
    }

    // A reversal can displace controls at both document edges in one movement.
    pub(super) fn remember(
        &mut self,
        mark: &Mark,
        pos: i32,
        (before, after): (i32, i32),
        (head, foot): (i32, i32),
    ) {
        if pos == mark.offset {
            return;
        }
        if self
            .movements
            .last
            .is_some_and(|t| mark.time.saturating_sub(t) >= Duration::from_millis(400))
        {
            self.movements.last = None;
        }
        if before == 0 && after == 0 {
            if self.movements.last.is_some() {
                self.movements.last = Some(mark.time);
            }
            return;
        }
        if self.movements.last.is_none() {
            let mut saved = mark.clone();
            if saved.fixed.is_none() {
                saved.fixed = Some((head, foot));
                saved.columns = self.columns.clone();
                saved.outer = self.outer;
                saved.scoped = self.scoped;
                saved.strip = self.strip;
            }
            let screen = self.screen.clone().filter(|(at, _)| *at == saved.offset);
            let bytes = screen.as_ref().map_or(0, |(_, pixels)| pixels.len());
            self.movements.cuts.push_back(Cut {
                mark: saved,
                hover: self.previous_hover.clone(),
                highlights: self.highlights.clone(),
                changes: HashMap::new(),
                screen,
                renewed: self.renewed.clone(),
                bytes,
            });
            self.movements.bytes += bytes;
            self.trim_undo();
        }
        self.movements.last = Some(mark.time);
    }

    // Save the pre-movement values once, even if many views refine a tile.
    pub(super) fn save_evidence(&mut self, y: i32, pixels: bool) {
        let Some(cut) = self.movements.cuts.back_mut() else {
            return;
        };
        if !(cut.mark.start..cut.mark.end).contains(&y) {
            return;
        }
        let i = (y - self.rows.start) as usize;
        let mut cost = 0;
        let change = cut.changes.entry(y).or_insert_with(|| {
            cost += size_of::<(i32, Change)>();
            Change {
                prior: self.patches.evidence[i],
                hover: self.stored_hover[i],
                pixels: None,
            }
        });
        if pixels && change.pixels.is_none() {
            change.pixels = Some(self.rows.get(y).into());
            cost += self.rows.stride;
        }
        cut.bytes += cost;
        self.movements.bytes += cost;
        self.trim_undo();
    }
    fn trim_undo(&mut self) {
        while self.movements.bytes > EDGE_BUDGET && self.movements.cuts.len() > 1 {
            self.movements.bytes -= self.movements.cuts.pop_front().unwrap().bytes;
        }
    }

    /// Cut additions at either end and put the displaced edge controls back.
    pub fn undo(&mut self) -> bool {
        let Some(saved) = self.movements.cuts.pop_back() else {
            return false;
        };
        self.movements.bytes -= saved.bytes;
        let cut = saved.mark;
        let start = self.rows.start;
        self.fixed = cut.fixed;
        self.scoped = cut.scoped;
        self.patches.reset_view();
        for (y, change) in saved.changes {
            let i = (y - start) as usize;
            self.patches.evidence[i] = change.prior;
            self.stored_hover[i] = change.hover;
            if let Some(bytes) = change.pixels {
                self.rows.set(y, &bytes);
                self.hashes[i] = self.key(&bytes);
                self.versions[i] = self.revision + 1;
            }
        }
        let (first, _) = self.rows.index(cut.start);
        let (last, _) = self.rows.index(cut.end - 1);
        self.rows.blocks.truncate(last + 1);
        self.rows.blocks.drain(..first);
        self.rows.start = cut.start;
        self.rows.end = cut.end;
        self.offset = cut.offset;
        self.patches.evidence.truncate((cut.end - start) as usize);
        self.patches.evidence.drain(..(cut.start - start) as usize);
        self.stored_hover.truncate((cut.end - start) as usize);
        self.stored_hover.drain(..(cut.start - start) as usize);
        self.versions.truncate((cut.end - start) as usize);
        self.versions.drain(..(cut.start - start) as usize);
        self.revision += 1;
        self.hashes.truncate((cut.end - start) as usize);
        self.hashes.drain(..(cut.start - start) as usize);
        self.index.clear();
        for (y, &key) in (cut.start..cut.end).zip(&self.hashes) {
            let (n, pos) = self.index.entry(key).or_default();
            *n += 1;
            *pos ^= y;
        }
        self.outer = cut.outer;
        (self.bar, self.rate) = (cut.bar, cut.rate);
        self.reindex(cut.columns);
        self.set_strip(cut.strip);
        self.previous.clear();
        self.previous.extend(
            self.hashes
                .iter()
                .skip((cut.offset - cut.start) as usize)
                .take(self.height as usize),
        );
        self.screen = saved.screen;
        self.veiled = cut.veiled;
        self.plain = cut.plain;
        self.renewed = saved.renewed;
        // The screen is still where it was, away from the restored place.
        self.astray = true;
        self.returned = false;
        self.veils = 0;
        self.highlights = saved.highlights;
        self.previous_hover = saved.hover;
        self.next_hover = 0..0;
        self.recovery = true;
        self.vetoed = false;
        self.movements.last = None;
        self.movements.seeking = true;
        true
    }
}

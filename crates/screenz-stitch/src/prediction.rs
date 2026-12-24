use super::*;

#[derive(Clone, Copy)]
pub(super) struct Forward {
    estimate: Option<i32>,
}

impl Forward {
    // A forward request moves the page down, by about its measured step.
    pub(super) fn allows(self, shift: i32) -> bool {
        shift > 0
            && self
                .estimate
                .is_none_or(|step| step <= 0 || shift <= step + step / 2)
    }
}

impl Stitcher {
    /// Call only for a settled forward wheel request. The first notch has no estimate.
    pub fn push_forward(
        &mut self,
        frame: &Bgra8Image,
        estimate: Option<i32>,
        time: Duration,
    ) -> State {
        self.push_frame(frame, None, None, time, Some(Forward { estimate }))
    }

    pub(super) fn exact_forward(
        &self,
        frame: &Bgra8Image,
        body: Range<i32>,
        request: Forward,
    ) -> Option<Result<i32, Rejection>> {
        if self.recovery
            || !self.previous_hover.is_empty()
            || self.movements.seeking
            || self.offset < self.rows.start
            || self.offset + self.height != self.rows.end
            || body.len() < 128
        {
            return None;
        }
        let prior = &self.previous[body.start as usize..body.end as usize];
        let next = &self.next[body.start as usize..body.end as usize];
        if prior == next {
            return None;
        }
        // The first exact overlap is the longest. Any shorter match repeats
        // its prefix, so only independent rows can distinguish the two.
        let step = (1..=body.len() * 3 / 5).find(|&d| prior[d..] == next[..body.len() - d])?;
        // Near the ends of a finite viewport some rows of a periodic page
        // occur only once. They cannot rule out an extra whole period.
        // Require a quarter viewport of repeated content in each frame and
        // room for the longer alignment. Short card borders also repeat.
        let max_period = (body.len() * 3 / 4).min(body.len() - step - MIN_ANCHORS);
        if (1..=max_period).any(|period| {
            prior[period..] == prior[..body.len() - period]
                && next[period..] == next[..body.len() - period]
                && prior[period..].iter().any(|&hash| hash != prior[0])
                && next[period..].iter().any(|&hash| hash != next[0])
        }) {
            return Some(Err(Rejection::Ambiguous));
        }
        let mut counts = HashMap::with_capacity(next.len());
        for &key in next {
            *counts.entry(key).or_insert(0usize) += 1;
        }
        let anchors = prior[step..]
            .iter()
            .filter(|&key| {
                self.locations.get(key).is_some_and(|&p| p >= 0) && counts.get(key) == Some(&1)
            })
            .take(MIN_ANCHORS)
            .count();
        if anchors < MIN_ANCHORS {
            // For sparse cards, require unique rows in the previous frame,
            // an accurate measured rate and no other detailed alignment,
            // even beyond the usual search range (a jump over a repeat).
            let Some(at) = request.estimate.and_then(|d| usize::try_from(d).ok()) else {
                return Some(Err(Rejection::Ambiguous));
            };
            if step.abs_diff(at) > (at / 50).clamp(1, 4)
                || prior[step..]
                    .iter()
                    .filter(|&key| self.locations.get(key).is_some_and(|&p| p >= 0))
                    .take(MIN_ANCHORS)
                    .count()
                    < MIN_ANCHORS
            {
                return Some(Err(Rejection::Ambiguous));
            }
            let mut distinct = Vec::with_capacity(MIN_ANCHORS);
            let required = next.iter().position(|key| {
                if !distinct.contains(key) {
                    distinct.push(*key);
                }
                distinct.len() == MIN_ANCHORS
            })? + 1;
            if (step + 1..=body.len() - required).any(|d| prior[d..] == next[..body.len() - d]) {
                return Some(Err(Rejection::Ambiguous));
            }
        }
        let step = step as i32;
        (body.start..body.end - step)
            .all(|y| {
                self.active(self.rows.get(self.offset + y + step))
                    == self.active(frame.row(y as u32))
            })
            .then_some(Ok(step))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn page(offset: u32, period: u32) -> Bgra8Image {
        let mut f = Bgra8Image::new_zeroed(192, 500).unwrap();
        for (y, row) in f
            .pixels_mut()
            .as_chunks_mut::<{ 192 * 4 }>()
            .0
            .iter_mut()
            .enumerate()
        {
            let value = (y as u32 + offset) % period;
            for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                p.copy_from_slice(
                    &(value.wrapping_mul(7543).rotate_left((x % 29) as u32) | 0xff000000)
                        .to_ne_bytes(),
                );
            }
        }
        f
    }
    #[test]
    fn a_badge_proves_the_probe_even_when_a_shorter_overlap_is_identical() {
        let mut first = page(0, 260);
        let mut next = page(30, 260);
        let badge = page(600, 10000);
        let pitch = 192 * 4;
        for (dest, y) in [(&mut first, 260), (&mut next, 230)] {
            dest.pixels_mut()[y * pitch..(y + 24) * pitch]
                .copy_from_slice(&badge.pixels()[..24 * pitch]);
        }
        assert_eq!(
            &first.pixels()[290 * pitch..],
            &next.pixels()[..210 * pitch]
        );
        for estimate in [None, Some(290)] {
            let mut s = Stitcher::new(&first).unwrap();
            assert_eq!(s.push_forward(&next, estimate, Duration::ZERO), State::Good);
            assert_eq!(s.position(), 30);
        }
    }

    #[test]
    fn a_settled_short_last_step_can_end_in_white_space() {
        let first = page(0, 10000);
        let mut last = page(35, 10000);
        last.pixels_mut()[465 * 192 * 4..].fill(255);
        assert_eq!(Stitcher::new(&first).unwrap().push(&last), State::Blank(35));
        let mut s = Stitcher::new(&first).unwrap();
        assert_eq!(
            s.push_forward(&last, Some(200), Duration::ZERO),
            State::Good
        );
        assert_eq!(s.height(), 535);
        assert_eq!(s.assembled().row(534), last.row(499));
    }

    #[test]
    fn repeated_documents_never_advance_to_an_alias() {
        for period in [18, 32, 42, 84, 130, 200, 250, 260, 300] {
            let first = page(0, period);
            for d in [23, 70, 116, 171, 200, 300, 330, 390] {
                let mut stitch = Stitcher::new(&first).unwrap();
                let state = stitch.push_forward(
                    &page(d, period),
                    Some((d % period) as i32),
                    Duration::ZERO,
                );
                if state == State::Good {
                    assert_eq!(stitch.position(), d as i32, "period {period} step {d}");
                } else {
                    assert_eq!(stitch.height(), 500);
                }
            }
        }
    }
    #[test]
    fn short_final_step_must_not_add_a_period() {
        let mut s = Stitcher::new(&page(0, 42)).unwrap();
        assert_ne!(
            s.push_forward(&page(116, 42), Some(200), Duration::ZERO),
            State::Good
        );
        assert_eq!(s.height(), 500);
    }

    #[test]
    fn long_step_needs_unique_rows() {
        let mut s = Stitcher::new(&page(0, 260)).unwrap();
        assert_ne!(
            s.push_forward(&page(330, 260), Some(70), Duration::ZERO),
            State::Good
        );
        assert_eq!(s.height(), 500);
    }

    #[test]
    fn prediction_cannot_prove_a_repeated_page() {
        let first = page(0, 42);
        let shifted = page(200, 42);
        let new = || Stitcher::new(&first).unwrap();
        assert_ne!(new().push(&shifted), State::Good);
        assert_ne!(
            new().push_forward(&shifted, None, Duration::ZERO),
            State::Good
        );
        assert_ne!(
            new().push_forward(&shifted, Some(202), Duration::ZERO),
            State::Good
        );
        assert_ne!(
            new().push_forward(&shifted, Some(207), Duration::ZERO),
            State::Good
        );
        assert_ne!(
            new().push_forward(&first, Some(210), Duration::ZERO),
            State::Good
        );
        let mut changed = shifted.clone();
        changed.pixels_mut()[800] ^= 12;
        assert_ne!(
            new().push_forward(&changed, Some(200), Duration::ZERO),
            State::Good
        );
        let mut plain = Stitcher::new(&page(0, 10000)).unwrap();
        assert_eq!(
            plain.push_forward(&page(87, 10000), Some(200), Duration::ZERO),
            State::Good
        );
        assert_eq!(plain.position(), 87);
    }
}

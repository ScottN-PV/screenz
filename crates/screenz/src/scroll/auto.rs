//! Automatic movement is a sequence of individual, observed wheel requests.
use std::time::Duration;

pub(super) const NOTCH: i32 = 120;
const MAX_STEPS: u32 = 1024;
const NO_RESPONSE: Duration = Duration::from_millis(300);
const BUSY: Duration = Duration::from_millis(850);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Method {
    Posted,
    Wheel,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Pause {
    Manual,
    Elevated,
    Target,
    Unavailable,
    Lost,
    Limit,
}
impl Pause {
    pub fn text(self) -> &'static str {
        match self {
            Self::Manual => "Paused · Scroll manually",
            Self::Elevated => "Admin app · Auto off",
            Self::Target => "Target changed · Paused",
            Self::Unavailable => "Use manual scrolling here",
            Self::Lost => "Paused · Scroll back",
            Self::Limit => "Step limit · Auto off",
        }
    }
}
pub(super) trait Input {
    fn check(&self) -> Result<(), Pause>;
    // Positive values move toward the bottom of the document.
    fn send(&mut self, method: Method, units: i32) -> Result<bool, Pause>;
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Action {
    Sent(Method),
    Wait,
    Join(Option<i32>),
    Publish,
    Pause(Pause),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Observation {
    Moved(i32),
    Still,
    Lost,
}

pub(super) struct Run<I> {
    input: I,
    method: Method,
    quiet: Duration,
    sent: Option<Duration>,
    change: Option<Duration>,
    dirty_since: Option<Duration>,
    now: Duration,
    steps: u32,
    stationary: u8,
    retries: u8,
    units: i32,
    rate: Option<f64>,
    prediction: Option<i32>,
}

impl<I: Input> Run<I> {
    pub fn new(input: I, hz: u32) -> Self {
        Self {
            input,
            method: Method::Posted,
            quiet: Duration::from_secs_f64(2.0 / f64::from(hz.clamp(24, 240))),
            sent: None,
            change: None,
            dirty_since: None,
            now: Duration::ZERO,
            steps: 0,
            stationary: 0,
            retries: 0,
            units: NOTCH,
            rate: None,
            prediction: None,
        }
    }

    pub fn recovering(&self) -> bool {
        self.units < 0
    }
    pub fn forward_request(&self) -> bool {
        self.sent.is_some() && self.units > 0 && self.retries == 0
    }
    pub fn buffered(&self) -> bool {
        self.change.is_some()
    }

    pub fn tick(
        &mut self,
        now: Duration,
        changed: bool,
        pending: bool,
        interrupted: bool,
    ) -> Action {
        if interrupted {
            return Action::Pause(Pause::Manual);
        }
        if let Err(reason) = self.input.check() {
            return Action::Pause(reason);
        }
        self.now = now;
        if changed {
            self.dirty_since.get_or_insert(now);
            self.change = Some(now);
        }
        if let Some(at) = self.change {
            if (now.saturating_sub(at) >= self.quiet && !pending)
                || now.saturating_sub(self.sent.or(self.dirty_since).unwrap_or(at)) >= BUSY
            {
                self.change = None;
                self.dirty_since = None;
                return Action::Join(self.prediction);
            }
            return Action::Wait;
        }
        if pending {
            return Action::Wait;
        }
        if let Some(sent) = self.sent {
            if now.saturating_sub(sent) < NO_RESPONSE {
                return Action::Wait;
            }
            let action = self.observe(
                if self.recovering() {
                    Observation::Lost
                } else {
                    Observation::Still
                },
                0,
            );
            if action != Action::Wait {
                return action;
            }
        }
        if self.steps >= MAX_STEPS {
            return Action::Pause(Pause::Limit);
        }
        match self.input.send(self.method, self.units) {
            Ok(true) => (),
            Ok(false) => return Action::Wait,
            Err(reason) => return Action::Pause(reason),
        }
        self.sent = Some(now);
        self.steps += 1;
        self.prediction = self
            .rate
            .filter(|_| self.units > 0 && self.retries == 0)
            .map(|rate| (rate * f64::from(self.units) / f64::from(NOTCH)).round() as i32);
        Action::Sent(self.method)
    }

    pub fn observe(&mut self, sample: Observation, body: i32) -> Action {
        if sample == Observation::Still
            && !self.recovering()
            && self
                .sent
                .is_some_and(|sent| self.now.saturating_sub(sent) < NO_RESPONSE)
        {
            return Action::Wait;
        }
        let requested = self.sent.take().is_some();
        self.prediction = None;
        if !requested {
            return match sample {
                Observation::Lost => Action::Pause(Pause::Lost),
                Observation::Moved(_) => {
                    self.stationary = 0;
                    self.rate = None;
                    self.units = NOTCH;
                    Action::Wait
                }
                Observation::Still => Action::Wait,
            };
        }
        match sample {
            Observation::Lost => {
                if self.retries >= 3 {
                    return Action::Pause(Pause::Lost);
                }
                self.retries += 1;
                self.stationary = 0;
                self.units = -(self.units.abs() / 2).max(NOTCH / 2);
            }
            Observation::Still if self.recovering() => {
                self.units = NOTCH;
                self.rate = None;
            }
            Observation::Still => {
                if self.steps == 1 && self.method == Method::Posted {
                    self.method = Method::Wheel;
                    self.units = NOTCH;
                } else {
                    self.stationary += 1;
                    if self.stationary == 3 {
                        return Action::Publish;
                    }
                    self.units = NOTCH;
                }
            }
            Observation::Moved(d) => {
                self.stationary = 0;
                if self.recovering() {
                    self.units = NOTCH;
                    self.rate = None;
                } else if d <= 0 {
                    return Action::Pause(Pause::Manual);
                } else {
                    self.retries = 0;
                    let observed = f64::from(d) * f64::from(NOTCH) / f64::from(self.units);
                    let rate = self.rate.map_or(observed, |old| {
                        if observed < old * 0.65 { old } else { observed }
                    });
                    self.rate = Some(rate);
                    let count = (f64::from(body) * 0.41 / rate).round().clamp(1., 12.) as i32;
                    self.units = count * NOTCH;
                }
            }
        }
        Action::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Page {
        blocked: Option<Pause>,
        events: Vec<(Method, i32)>,
    }
    impl Input for Page {
        fn check(&self) -> Result<(), Pause> {
            self.blocked.map_or(Ok(()), Err)
        }
        fn send(&mut self, method: Method, units: i32) -> Result<bool, Pause> {
            self.events.push((method, units));
            Ok(true)
        }
    }
    fn ms(t: u64) -> Duration {
        Duration::from_millis(t)
    }
    #[test]
    fn direct_and_smooth_steps_learn_and_wait_for_settle() {
        for hz in [60, 120] {
            for px in [42, 75, 100, 130] {
                for frames in [1, 7] {
                    let mut run = Run::new(Page::default(), hz);
                    let mut time = 0;
                    let mut position = 0;
                    for n in 0..5 {
                        assert_eq!(
                            run.tick(ms(time), false, false, false),
                            Action::Sent(Method::Posted)
                        );
                        assert_eq!(run.input.events.len(), n + 1);
                        let (method, units) = run.input.events[n];
                        assert_eq!(method, Method::Posted);
                        let step = px * units / NOTCH;
                        if n == 0 {
                            assert_eq!(step, px)
                        } else {
                            assert!((step - 328).abs() <= px / 2);
                        }
                        for _ in 0..frames {
                            time += 12;
                            assert_eq!(run.tick(ms(time), true, false, false), Action::Wait);
                        }
                        time += 36;
                        assert_eq!(run.tick(ms(time), false, true, false), Action::Wait);
                        let predicted = (n != 0).then_some(step);
                        assert_eq!(
                            run.tick(ms(time), false, false, false),
                            Action::Join(predicted)
                        );
                        position += step;
                        assert_eq!(run.observe(Observation::Moved(step), 800), Action::Wait);
                    }
                    assert!(position > 1200);
                }
            }
        }
    }
    #[test]
    fn lazy_page_resets_the_end_checks() {
        let mut r = Run::new(Page::default(), 60);
        r.tick(ms(0), false, false, false);
        r.observe(Observation::Moved(100), 800);
        for t in [100, 400, 700] {
            assert_eq!(
                r.tick(ms(t), false, false, false),
                Action::Sent(Method::Posted)
            );
        }
        assert_eq!(r.tick(ms(970), true, false, false), Action::Wait);
        assert_eq!(
            r.tick(ms(1010), false, false, false),
            Action::Join(Some(100))
        );
        r.observe(Observation::Moved(100), 800);
        for t in [1020, 1320, 1620] {
            assert_eq!(
                r.tick(ms(t), false, false, false),
                Action::Sent(Method::Posted)
            );
        }
        assert_eq!(r.tick(ms(1920), false, false, false), Action::Publish);
        assert!(r.input.events.iter().all(|e| e.0 == Method::Posted));
    }
    #[test]
    fn fallback_only_after_a_failed_probe_then_three_checks() {
        let mut r = Run::new(Page::default(), 60);
        for (t, expected) in [
            (0, Action::Sent(Method::Posted)),
            (299, Action::Wait),
            (300, Action::Sent(Method::Wheel)),
            (600, Action::Sent(Method::Wheel)),
            (900, Action::Sent(Method::Wheel)),
        ] {
            assert_eq!(r.tick(ms(t), false, false, false), expected);
        }
        assert_eq!(r.tick(ms(1200), false, false, false), Action::Publish);
        assert_eq!(
            r.input.events,
            [
                (Method::Posted, 120),
                (Method::Wheel, 120),
                (Method::Wheel, 120),
                (Method::Wheel, 120)
            ]
        );
    }
    #[test]
    fn interrupted_or_blocked_never_sends_the_next_step() {
        for reason in [
            Pause::Manual,
            Pause::Target,
            Pause::Elevated,
            Pause::Unavailable,
        ] {
            let mut r = Run::new(Page::default(), 60);
            r.tick(ms(0), false, false, false);
            if reason != Pause::Manual {
                r.input.blocked = Some(reason);
            }
            assert_eq!(
                r.tick(ms(340), false, false, reason == Pause::Manual),
                Action::Pause(reason)
            );
            assert_eq!(r.input.events.len(), 1);
        }
    }
    #[test]
    fn recovery_never_enables_fallback_after_a_moving_probe() {
        let mut r = Run::new(Page::default(), 60);
        r.tick(ms(0), false, false, false);
        r.observe(Observation::Lost, 800);
        r.tick(ms(40), false, false, false);
        r.observe(Observation::Still, 800);
        r.tick(ms(90), false, false, false);
        r.tick(ms(400), false, false, false);
        assert_eq!(
            r.input.events,
            [
                (Method::Posted, 120),
                (Method::Posted, -60),
                (Method::Posted, 120),
                (Method::Posted, 120)
            ]
        );
    }
    #[test]
    fn changed_frames_have_a_deadline_and_pending_reads_block_new_steps() {
        let mut r = Run::new(Page::default(), 60);
        r.tick(ms(0), false, false, false);
        assert_eq!(r.tick(ms(500), false, true, false), Action::Wait);
        assert_eq!(r.tick(ms(510), true, false, false), Action::Wait);
        assert_eq!(r.tick(ms(850), true, false, false), Action::Join(None));
        assert_eq!(r.input.events.len(), 1);
    }
    #[test]
    fn forward_proof_requires_an_outstanding_forward_request() {
        let mut r = Run::new(Page::default(), 60);
        assert!(!r.forward_request());
        r.tick(ms(0), false, false, false);
        assert!(r.forward_request());
        r.observe(Observation::Lost, 800);
        assert!(!r.forward_request());
        r.tick(ms(30), false, false, false);
        assert!(r.recovering());
        assert!(!r.forward_request());
        r.observe(Observation::Moved(-60), 800);
        r.tick(ms(60), false, false, false);
        assert!(!r.forward_request());
        assert_eq!(
            r.tick(ms(70), true, true, true),
            Action::Pause(Pause::Manual)
        );
        assert_eq!(r.input.events.len(), 3);
    }

    #[test]
    fn three_backoffs_then_manual_and_a_hard_limit() {
        let mut r = Run::new(Page::default(), 60);
        r.tick(ms(0), false, false, false);
        r.observe(Observation::Moved(100), 800);
        for i in 1..=4 {
            r.tick(ms(20 * i), false, false, false);
            let state = r.observe(Observation::Lost, 800);
            if i == 4 {
                assert_eq!(state, Action::Pause(Pause::Lost));
            }
        }
        assert_eq!(
            r.input.events.iter().map(|p| p.1).collect::<Vec<_>>(),
            [120, 360, -180, -90, -60]
        );
        r.steps = MAX_STEPS;
        assert_eq!(
            r.tick(ms(2000), false, false, false),
            Action::Pause(Pause::Limit)
        );
    }
}

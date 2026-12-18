use super::{Rect, State, Status, auto::Method};
use screenz_stitch::Rejection;
use std::fmt::Write;
use std::{
    fs, io,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub enum Stop {
    Interrupted,
    Done,
    Cancel,
    Limit,
    Timeout,
    Clipboard,
    Quit,
    SignOut,
}

pub struct Record {
    time: u64,
    rect: Rect,
    dpi: u32,
    height: usize,
    joins: u64,
    undos: u64,
    periods: u64,
    frames: u64,
    rejected: [u64; Rejection::COUNT],
    micros: Box<[u64]>,
    pub stop: Stop,
    pub duration: Duration,
    pub auto_runs: u32,
    pub auto_finished: bool,
    posted: u32,
    fallback: u32,
}

impl Record {
    pub fn new(rect: Rect, dpi: u32) -> Self {
        Self {
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            rect,
            dpi,
            height: rect.height as usize,
            joins: 0,
            undos: 0,
            periods: 0,
            frames: 0,
            rejected: [0; Rejection::COUNT],
            micros: vec![0; 10001].into_boxed_slice(),
            stop: Stop::Interrupted,
            duration: Duration::ZERO,
            auto_runs: 0,
            auto_finished: false,
            posted: 0,
            fallback: 0,
        }
    }
    pub fn sent(&mut self, method: Method) {
        match method {
            Method::Posted => self.posted += 1,
            Method::Wheel => self.fallback += 1,
        }
    }
    pub fn undo(&mut self, height: usize, prior: Status) {
        self.undos += 1;
        self.height = height;
        self.periods += u64::from(prior != Status::Lost);
    }
    pub fn frame(
        &mut self,
        elapsed: Duration,
        state: State,
        transition: (Status, Status),
        reason: Rejection,
        height: usize,
    ) {
        self.frames += 1;
        self.micros[(elapsed.as_micros().div_ceil(10)).min(10000) as usize] += 1;
        self.height = height;
        self.joins += u64::from(state == State::Good);
        if transition.1 == Status::Lost {
            self.rejected[reason as usize] += 1;
            self.periods += u64::from(transition.0 != Status::Lost);
        }
    }
    fn percentile(&self, p: u64) -> usize {
        let mut left = (self.frames * p).div_ceil(100);
        for (i, n) in self.micros.iter().enumerate() {
            if *n >= left {
                return i * 10;
            }
            left -= n;
        }
        0
    }
    fn line(&self) -> String {
        let mut line = format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{}",
            self.time,
            self.rect.width,
            self.rect.height,
            self.dpi,
            self.frames,
            self.joins,
            self.periods,
            self.rejected[Rejection::Wheel as usize],
            self.undos,
            self.height,
            self.stop as u8,
            self.percentile(50),
            self.percentile(95)
        );
        for n in &self.rejected[..Rejection::Wheel as usize] {
            line.push(',');
            line.push_str(&n.to_string());
        }
        writeln!(
            line,
            ",{},{},{},{},{}",
            self.duration.as_millis(),
            self.auto_runs,
            self.posted,
            self.fallback,
            u8::from(self.auto_finished)
        )
        .expect("write to String");
        line
    }
    fn save(&self, path: &Path) -> io::Result<()> {
        let old = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let mut data = String::new();
        for row in old.lines().skip(old.lines().count().saturating_sub(999)) {
            if !row.is_empty() && row.bytes().all(|b| b.is_ascii_digit() || b == b',') {
                data.push_str(row);
                data.push('\n');
            }
        }
        data.push_str(&self.line());
        let temp = path.with_extension("csv.new");
        fs::write(&temp, data)?;
        fs::rename(temp, path)
    }
}
impl Drop for Record {
    fn drop(&mut self) {
        if !cfg!(test)
            && let Err(e) =
                crate::config::path("LOCALAPPDATA", "scroll.csv").and_then(|path| self.save(&path))
        {
            crate::log::recovered(format!("scroll trace: {e}"));
        }
    }
}

#[test]
fn bounded_numeric_session_record() {
    let temp = crate::history::files::Temp::new();
    let file = temp.0.join("scroll.csv");
    fs::write(&file, "1,2\n".repeat(1001)).unwrap();
    let mut r = Record::new(Rect::new(-40, 120, 800, 600), 144);
    use Status::{Lost, Tracking};
    for (n, (a, b)) in [
        (Tracking, Lost),
        (Lost, Lost),
        (Lost, Tracking),
        (Tracking, Lost),
    ]
    .into_iter()
    .enumerate()
    {
        r.frame(
            Duration::from_micros(100 * (n + 1) as u64),
            if b == Lost { State::Lost } else { State::Good },
            (a, b),
            Rejection::Pixels,
            710,
        );
    }
    r.stop = Stop::Done;
    r.save(&file).unwrap();
    let text = fs::read_to_string(file).unwrap();
    assert_eq!(text.lines().count(), 1000);
    let fields: Vec<u64> = text
        .lines()
        .last()
        .unwrap()
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert_eq!(
        &fields[1..13],
        &[800, 600, 144, 4, 1, 2, 0, 0, 710, 1, 200, 400]
    );
    assert_eq!(fields[13 + Rejection::Pixels as usize], 3);
    r.frame(
        Duration::from_micros(50),
        State::Lost,
        (Lost, Lost),
        Rejection::Wheel,
        710,
    );
    assert_eq!(&fields[22..], &[0; 5]);
    r.undo(600, Lost);
    r.duration = Duration::from_millis(4567);
    r.auto_runs = 2;
    r.auto_finished = true;
    r.sent(Method::Posted);
    r.sent(Method::Posted);
    r.sent(Method::Wheel);
    let updated: Vec<u64> = r
        .line()
        .trim()
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert_eq!(&updated[22..], &[4567, 2, 2, 1, 1]);
    assert_eq!(&updated[7..10], &[1, 1, 600]);
}

use crate::config::path;
use screenz_core::summarize;
use screenz_win::QpcClock;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
};

#[derive(Default)]
pub struct Trace {
    pub trigger: i64,
    pub present: i64,
    pub reveal: i64,
    pub up: i64,
    pub crop: i64,
    pub closed: i64,
    pub hidden: i64,
    pub sound_returned: i64,
    pub stage_timeouts: u32,
}

impl Trace {
    pub fn save(&self) {
        if let Err(error) = self.append() {
            crate::log::recovered(format!("trace: {error}"));
        }
    }
    fn append(&self) -> io::Result<()> {
        static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = WRITER
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let file = path("LOCALAPPDATA", "trace.csv")?;
        let row = format!(
            "{},{},{},{},{},{},{},{},{}\n",
            self.trigger,
            self.present,
            self.up,
            self.crop,
            self.closed,
            self.hidden,
            self.reveal,
            self.sound_returned,
            self.stage_timeouts
        );
        append_row(&file, &row)
    }
}

const CAPACITY: usize = 5000;
const HEADER: &str = "trigger,present,mouse_up,crop,clipboard_closed,hidden,reveal,sound_call_returned,stage_timeouts";

fn append_row(path: &std::path::Path, row: &str) -> io::Result<()> {
    let previous = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if previous.starts_with(HEADER)
        && previous.ends_with('\n')
        && previous.lines().count() <= CAPACITY
    {
        return OpenOptions::new()
            .append(true)
            .open(path)?
            .write_all(row.as_bytes());
    }
    let keep: Vec<_> = previous
        .lines()
        .rev()
        .filter(|l| !l.is_empty() && !l.starts_with("trigger,"))
        .take(CAPACITY - 1)
        .collect();
    let mut data = String::from(HEADER);
    data.push('\n');
    for line in keep.into_iter().rev() {
        data.push_str(line);
        data.push('\n');
    }
    data.push_str(row);
    let tmp = path.with_extension("csv.new");
    fs::write(&tmp, data)?;
    fs::rename(tmp, path)
}

fn stages(row: &str, clock: QpcClock) -> Option<[f64; 9]> {
    let t = row
        .split(',')
        .map(str::parse::<i64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if !(6..=9).contains(&t.len()) || t[0] < 0 || !t[..6].is_sorted() {
        return None;
    }
    let reveal = match t.get(6) {
        Some(&time) if (t[1]..=t[2]).contains(&time) => clock.elapsed_ms(t[0], time),
        Some(_) => return None,
        // summarize ignores nonfinite samples from rows written before reveal timing.
        None => f64::NAN,
    };
    let sound = match t.get(7) {
        None | Some(0) => f64::NAN,
        Some(&time) if time >= t[5] => clock.elapsed_ms(t[5], time),
        _ => return None,
    };
    let elapsed = |a: usize, b: usize| clock.elapsed_ms(t[a], t[b]);
    Some([
        elapsed(0, 1),
        elapsed(1, 2),
        elapsed(2, 3),
        elapsed(3, 4),
        elapsed(4, 5),
        elapsed(2, 4),
        elapsed(0, 1) + elapsed(2, 4),
        reveal,
        sound,
    ])
}

pub fn summary(clock: QpcClock) -> io::Result<()> {
    let rows = match fs::read_to_string(path("LOCALAPPDATA", "trace.csv")?) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };
    let samples: Vec<_> = rows.lines().filter_map(|row| stages(row, clock)).collect();
    println!("{} captures (ms)", samples.len());
    let timeouts: u64 = rows
        .lines()
        .filter_map(|line| line.split(',').nth(8)?.parse::<u32>().ok())
        .map(u64::from)
        .sum();
    println!("Stage timeouts: {timeouts}");
    for (i, name) in [
        "Trigger to present return",
        "Present return to release",
        "Release to crop",
        "Crop to clipboard close",
        "Close to hidden",
        "Release to clipboard close",
        "Total excluding selection",
        "Trigger to reveal",
        "Hidden to sound call return",
    ]
    .iter()
    .enumerate()
    {
        if let Some(s) = summarize(&samples.iter().map(|row| row[i]).collect::<Vec<_>>()) {
            println!("{name:<28} median {:8.3}   p95 {:8.3}", s.median, s.p95);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reveal_uses_the_seventh_timestamp_and_ignores_legacy_samples() {
        let clock = QpcClock::new().unwrap();
        let old = stages("1,3,23,26,29,30", clock).unwrap();
        let new = stages("1,3,23,26,29,30,9", clock).unwrap();
        assert_eq!(&old[..7], &new[..7]);
        let stats = summarize(&[old[7], new[7]]).unwrap();
        assert_eq!(stats.count, 1);
        assert_eq!(stats.median, clock.elapsed_ms(1, 9));
        assert!(stages("1,3,23,26,29,30,24", clock).is_none());
    }

    #[test]
    fn rolling_trace_keeps_last_5000_rows_and_upgrades_old_header() {
        let path =
            std::env::temp_dir().join(format!("screenz-trace-test-{}.csv", std::process::id()));
        let mut text =
            String::from("trigger,present,mouse_up,crop,clipboard_closed,hidden,reveal\n");
        for i in 0..5001 {
            text.push_str(&format!("{i},5002,5004,5005,5006,5007,5003\n"));
        }
        fs::write(&path, text).unwrap();
        let latest = "5002,5002,5004,5005,5006,5007,5003,5008,1\n";
        append_row(&path, latest).unwrap();
        append_row(&path, latest).unwrap();
        let result = fs::read_to_string(&path).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(result.lines().count(), 5001);
        assert_eq!(result.lines().next(), Some(HEADER));
        assert!(result.lines().nth(1).unwrap().starts_with("3,"));
        assert!(result.ends_with(latest));
        assert!(stages(latest.trim(), QpcClock::new().unwrap()).is_some());
    }
    #[test]
    fn sound_time_excludes_disabled_and_legacy_rows() {
        let clock = QpcClock::new().unwrap();
        for row in ["1,2,10,11,12,13,3", "1,2,10,11,12,13,3,0"] {
            assert!(stages(row, clock).unwrap()[8].is_nan());
        }
        assert_eq!(
            stages("1,2,10,11,12,13,3,15", clock).unwrap()[8],
            clock.elapsed_ms(13, 15)
        );
        assert!(stages("1,2,10,11,12,13,3,11", clock).is_none());
    }
    #[test]
    fn summary_excludes_drag_and_skips_incomplete_rows() {
        let clock = QpcClock::new().unwrap();
        assert!(stages("1,3,2,4,5,6", clock).is_none());
        assert!(stages("1,3,2", clock).is_none());
        let row = stages("1,3,23,26,29,30", clock).unwrap();
        assert_eq!(row[5], clock.elapsed_ms(23, 29));
        assert_eq!(row[6], row[0] + row[5]);
    }
}

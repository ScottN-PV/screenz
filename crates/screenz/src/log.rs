use crate::config;
use std::{
    cell::RefCell,
    collections::HashMap,
    fmt,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};
use windows::Win32::System::SystemInformation::GetLocalTime;

static EXIT: OnceLock<ExitLog> = OnceLock::new();
static LOG: OnceLock<PathBuf> = OnceLock::new();
#[cfg(test)]
static TEST_SINK: std::sync::Mutex<Option<Vec<String>>> = std::sync::Mutex::new(None);
thread_local! {
    static RECENT: RefCell<HashMap<String, Instant>> = RefCell::default();
}

#[cfg(test)]
pub fn capture_for_test<R>(f: impl FnOnce() -> R) -> (R, Vec<String>) {
    static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
    *TEST_SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Vec::new());
    let out = f();
    let lines = TEST_SINK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    (out, lines)
}

pub fn attach() {
    if let Ok(path) = config::path("LOCALAPPDATA", "screenz.log") {
        let _ = LOG.set(path);
    }
}

pub fn start() {
    match config::path("LOCALAPPDATA", "screenz.log") {
        Ok(path) => {
            let previous = ExitLog::open(&path).is_some_and(|(log, previous)| {
                let _ = EXIT.set(log);
                previous
            });
            let _ = LOG.set(path);
            record(format!(
                "start version={} pid={}",
                env!("CARGO_PKG_VERSION"),
                std::process::id()
            ));
            if previous {
                record("previous run ended without a recorded reason");
            }
        }
        Err(error) => {
            let _ = writeln!(io::stderr(), "Screenz log: {error}");
        }
    }
}

pub fn recovered(message: String) {
    RECENT.with_borrow_mut(|recent| {
        let now = Instant::now();
        recent.retain(|_, last| now.duration_since(*last) < Duration::from_secs(30));
        if !recent.contains_key(&message) && recent.len() < 64 {
            record(&message);
            recent.insert(message, now);
        }
    });
}

pub fn record(message: impl AsRef<str>) {
    #[cfg(test)]
    if let Ok(mut guard) = TEST_SINK.lock()
        && let Some(lines) = guard.as_mut()
    {
        lines.push(message.as_ref().to_owned());
    }
    let Some(path) = LOG.get() else { return };
    let result = (|| -> io::Result<()> {
        let mut file = if path.metadata().is_ok_and(|meta| meta.len() >= 128 * 1024) {
            std::fs::File::create(path)?
        } else {
            OpenOptions::new().create(true).append(true).open(path)?
        };
        let t = unsafe { GetLocalTime() };
        writeln!(
            file,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {}",
            t.wYear,
            t.wMonth,
            t.wDay,
            t.wHour,
            t.wMinute,
            t.wSecond,
            t.wMilliseconds,
            message.as_ref()
        )
    })();
    if let Err(error) = result {
        let _ = writeln!(io::stderr(), "Screenz log: {error}");
    }
}

// Open both handles before starting workers. Fatal paths must not enter RECENT,
// format an owned String or wait for another thread to release a logger lock.
struct ExitLog {
    output: File,
    marker: Option<File>,
}

impl ExitLog {
    fn open(path: &Path) -> Option<(Self, bool)> {
        let output = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok()?;
        let state = path.with_extension("state");
        let previous = state.metadata().is_ok_and(|m| m.len() == 1);
        let marker = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(state)
            .ok()
            .filter(|f| f.set_len(1).and_then(|_| f.sync_all()).is_ok());
        Some((Self { output, marker }, previous))
    }

    fn write(&self, reason: fmt::Arguments<'_>, ends: bool) -> io::Result<()> {
        use fmt::Write as _;
        let mut line = Line {
            data: [0; 1024],
            len: 0,
        };
        let t = unsafe { GetLocalTime() };
        let _ = write!(
            line,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {} {}",
            t.wYear,
            t.wMonth,
            t.wDay,
            t.wHour,
            t.wMinute,
            t.wSecond,
            t.wMilliseconds,
            if ends { "exit" } else { "session" },
            reason
        );
        line.data[line.len] = b'\n';
        (&self.output).write_all(&line.data[..=line.len])?;
        self.output.sync_all()?;
        if ends && let Some(marker) = &self.marker {
            marker.set_len(0)?;
            marker.sync_all()?;
        }
        Ok(())
    }
}

struct Line {
    data: [u8; 1024],
    len: usize,
}
impl fmt::Write for Line {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for c in text.chars() {
            if self.len + c.len_utf8() >= self.data.len() {
                return Err(fmt::Error);
            }
            let c = if c.is_control() { ' ' } else { c };
            self.len += c.encode_utf8(&mut self.data[self.len..]).len();
        }
        Ok(())
    }
}

pub fn end(reason: fmt::Arguments<'_>) {
    if let Some(log) = EXIT.get() {
        let _ = log.write(reason, true);
    }
}

pub fn session(message: &str, flags: isize, ends: bool) {
    if let Some(log) = EXIT.get() {
        let _ = log.write(
            format_args!("{message} ending={ends} flags={flags:#x}"),
            ends,
        );
    }
}

pub fn panic_exit(info: &std::panic::PanicHookInfo<'_>) {
    let message = info.payload_as_str().unwrap_or("non-string payload");
    if let Some(at) = info.location() {
        end(format_args!("panic {at} {message}"));
    } else {
        end(format_args!("panic {message}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_final_reasons_clear_the_run_marker() {
        let dir = std::env::temp_dir().join(format!("screenz-exit-{}", std::process::id()));
        let path = dir.join("screenz.log");
        assert!(ExitLog::open(&path).is_none());
        std::fs::create_dir(&dir).unwrap();
        let (first, previous) = ExitLog::open(&path).unwrap();
        assert!(!previous);
        first
            .write(format_args!("WM_QUERYENDSESSION"), false)
            .unwrap();
        first
            .write(format_args!("WM_ENDSESSION ending=false"), false)
            .unwrap();
        drop(first);
        let (second, previous) = ExitLog::open(&path).unwrap();
        assert!(previous);
        second.write(format_args!("watchdog"), true).unwrap();
        drop(second);
        let (third, previous) = ExitLog::open(&path).unwrap();
        assert!(!previous);
        third
            .write(
                format_args!("panic file.rs:12:1 line\n{}", "é".repeat(1024)),
                true,
            )
            .unwrap();
        drop(third);
        let lines = std::fs::read_to_string(&path).unwrap();
        assert_eq!(lines.lines().count(), 4);
        assert!(lines.contains("exit watchdog\n"));
        assert!(lines.contains("panic file.rs:12:1 line é"));
        std::fs::remove_file(path.with_extension("state")).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}

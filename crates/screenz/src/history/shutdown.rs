use super::*;
use std::{
    os::windows::io::AsRawHandle,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::*, Graphics::Gdi::UpdateWindow, System::Threading::*,
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, HSTRING, PCWSTR, w},
};

windows::core::link!("user32.dll" "system" fn ShutdownBlockReasonCreate(hwnd: HWND, reason: PCWSTR) -> BOOL);
windows::core::link!("user32.dll" "system" fn ShutdownBlockReasonDestroy(hwnd: HWND) -> BOOL);

pub const DRAINED: u32 = WM_APP + 86;

impl Shared {
    pub(super) fn track_export(&self, worker: thread::JoinHandle<()>) {
        let mut slot = self.export_thread.lock().unwrap();
        if !self.stopping.load(Ordering::Acquire) {
            let _ = unsafe {
                SetThreadPriority(HANDLE(worker.as_raw_handle()), THREAD_PRIORITY_BELOW_NORMAL)
            };
        }
        *slot = Some(worker);
    }
    fn boost_export(&self) {
        if let Some(worker) = self.export_thread.lock().unwrap().as_ref()
            && let Err(e) =
                unsafe { SetThreadPriority(HANDLE(worker.as_raw_handle()), THREAD_PRIORITY_NORMAL) }
        {
            log::recovered(format!("export drain priority: {e}"));
        }
    }
    fn unsaved(&self) -> (usize, usize) {
        (
            self.pending_history.load(Ordering::Acquire)
                + self.drain_errors.load(Ordering::Acquire),
            self.pending_exports.load(Ordering::Acquire)
                + self.export_errors.load(Ordering::Acquire)
                + usize::from(self.file_error.load(Ordering::Acquire)),
        )
    }
    pub fn set_tab(&self, hwnd: HWND) {
        self.tab.store(hwnd.0 as isize, Ordering::Release)
    }
    pub fn post(&self, target: &AtomicIsize, msg: u32) -> Result<()> {
        let handle = target.load(Ordering::Acquire);
        if handle != 0 && handle != -1 {
            unsafe {
                PostMessageW(Some(HWND(handle as _)), msg, WPARAM(0), LPARAM(0))?;
            }
        }
        Ok(())
    }
    pub fn spawn(&self, name: &str, job: impl FnOnce() + Send + 'static) -> Result<()> {
        let mut jobs = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        if self.stopping.load(Ordering::Acquire) {
            return Err("history is closing".into());
        }
        jobs.retain(|job| !job.is_finished());
        jobs.push(thread::Builder::new().name(name.into()).spawn(job)?);
        Ok(())
    }
    pub fn sync_reason(&self, finished: bool) {
        let hwnd = HWND(self.tab.load(Ordering::Acquire) as _);
        let needed = !finished
            && (self.pending.load(Ordering::Acquire) > 0
                || self.pending_exports.load(Ordering::Acquire) > 0);
        if hwnd.0.is_null() || self.blocked.load(Ordering::Acquire) == needed {
            return;
        }
        let changed = unsafe {
            if needed {
                ShutdownBlockReasonCreate(hwnd, w!("Screenz is saving captures."))
            } else {
                ShutdownBlockReasonDestroy(hwnd)
            }
        };
        if changed.as_bool() {
            self.blocked.store(needed, Ordering::Release);
        } else {
            log::recovered(format!(
                "shutdown reason: {}",
                windows::core::Error::from_thread()
            ));
        }
    }
    pub(super) fn finish_job(&self) {
        if self.pending.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = self.post(&self.tab, DRAINED);
        }
    }
}

fn join_until(thread: thread::JoinHandle<()>, deadline: Instant) -> bool {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u32;
    if unsafe { WaitForSingleObject(HANDLE(thread.as_raw_handle()), remaining) } != WAIT_OBJECT_0 {
        return false;
    }
    thread.join().is_ok()
}
impl History {
    pub fn shutdown(&self) {
        self.shutdown_with(|message| {
            if self.shared.tab.load(Ordering::Acquire) != 0 {
                show_notice(message);
            }
        });
    }
    fn shutdown_with(&self, notice: impl FnOnce(&str)) {
        let shared = &self.shared;
        if shared.stopping.swap(true, Ordering::AcqRel) {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        shared.ocr.wake_all();
        if let Some(ocr_worker) = self.ocr_worker.take() {
            ocr_worker.stop_and_join(shared, Duration::from_millis(800));
        }
        shared.flat.stop_and_join(Duration::from_millis(1500));
        shared.boost_export();
        let _ = shared.post(&shared.window, WM_CLOSE);
        if let Some(writer) = self.writer.take() {
            if let Err(e) = unsafe {
                SetThreadPriority(
                    HANDLE(writer.thread.as_raw_handle()),
                    THREAD_PRIORITY_NORMAL,
                )
            } {
                log::recovered(format!("history drain priority: {e}"));
            }
            drop(writer.tx);
            if !join_until(writer.thread, deadline) {
                log::record("history drain timed out");
            }
        }
        let export = shared.export_thread.lock().unwrap().take();
        if let Some(worker) = export
            && !join_until(worker, deadline)
        {
            log::record("automatic export drain timed out");
        }
        shared.sync_reason(true);
        let threads =
            std::mem::take(&mut *shared.threads.lock().unwrap_or_else(|e| e.into_inner()));
        for thread in threads {
            if !join_until(thread, deadline) {
                log::record("history window or file action did not finish before exit");
            }
        }
        let (count, exports) = shared.unsaved();
        if count > 0 || exports > 0 {
            let message = match (count, exports) {
                (0, n) => format!("Screenz could not finish {n} file export(s)."),
                (n, 0) => format!("Screenz could not save {n} capture(s) to history."),
                (n, m) => {
                    format!("Screenz could not finish {n} History save(s) and {m} file export(s).")
                }
            };
            log::record(&message);
            notice(&message);
        }
    }
}

pub(super) fn show_notice(message: &str) {
    unsafe {
        if let Ok(hwnd) = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            &HSTRING::from(message),
            WS_POPUP | WS_VISIBLE | WS_BORDER,
            32,
            32,
            520,
            56,
            None,
            None,
            None,
            None,
        ) {
            let _ = UpdateWindow(hwnd);
            thread::sleep(Duration::from_secs(2));
            let _ = DestroyWindow(hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shutdown_joins_window_and_save_and_rejects_late_work() {
        let history = History::default();
        let (tx, rx) = mpsc::channel();
        for name in ["window", "save"] {
            let tx = tx.clone();
            history
                .shared
                .spawn(name, move || {
                    tx.send(name).unwrap();
                })
                .unwrap();
        }
        history.clone().shutdown();
        history.shutdown();
        assert_eq!(rx.try_iter().count(), 2);
        assert!(history.shared.spawn("late", || {}).is_err());
    }
    #[test]
    fn quit_reports_blocked_export_and_raises_priority() {
        let history = History::default();
        let shared = history.shared.clone();
        shared.pending_exports.store(1, Ordering::Release);
        let (tx, rx) = mpsc::channel();
        let (finish, wait) = mpsc::channel();
        let (done, ended) = mpsc::channel();
        shared.track_export(thread::spawn(move || {
            let _ = wait.recv_timeout(Duration::from_secs(12));
            done.send(()).unwrap();
        }));
        let worker = shared.export_thread.lock().unwrap();
        let raw = worker.as_ref().unwrap().as_raw_handle() as usize;
        assert_eq!(
            unsafe { GetThreadPriority(HANDLE(raw as _)) },
            THREAD_PRIORITY_BELOW_NORMAL.0
        );
        drop(worker);
        let observe = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if unsafe { GetThreadPriority(HANDLE(raw as _)) } == THREAD_PRIORITY_NORMAL.0 {
                    tx.send(()).unwrap();
                    return;
                }
                thread::yield_now();
            }
        });
        let start = Instant::now();
        let mut shown = String::new();
        history.shutdown_with(|msg| shown = msg.to_owned());
        finish.send(()).unwrap();
        ended.recv_timeout(Duration::from_secs(2)).unwrap();
        observe.join().unwrap();
        assert!(rx.try_recv().is_ok());
        assert!(shown.contains("1 file export"), "{shown}");
        assert!(!shown.contains("History"));
        assert!(start.elapsed() < Duration::from_secs(7));
    }

    #[test]
    #[ignore = "short CPU saturation test"]
    fn quit_with_full_cpu_saves_only_disk_copy() -> Result<()> {
        use crate::config::Config;
        let tmp = files::Temp::new();
        let mut c = Config {
            history: false,
            ..Default::default()
        };
        c.after.file = true;
        c.after.editor = true;
        c.after.folder = tmp.0.join("output");
        let mut h = History::in_temp_folder(&tmp.0, &c)?;
        let cpus = thread::available_parallelism()?.get();
        let gate = Arc::new(std::sync::Barrier::new(cpus + 1));
        let image = Arc::new(Bgra8Image::new_zeroed(800, 600)?);
        thread::scope(|s| {
            for _ in 0..cpus {
                s.spawn(|| {
                    gate.wait();
                    let end = Instant::now() + Duration::from_millis(350);
                    while Instant::now() < end {
                        std::hint::spin_loop();
                    }
                });
            }
            gate.wait();
            for _ in 0..4 {
                h.enqueue(image.clone());
            }
            h.shutdown_with(|m| panic!("{m}"));
        });
        assert_eq!(h.shared.unsaved(), (0, 0));
        assert_eq!(std::fs::read_dir(&c.after.folder)?.count(), 4);
        assert!(Folder::open(&tmp.0)?.scan()?.is_empty());
        Ok(())
    }

    #[test]
    fn blocked_job_cannot_extend_deadline() {
        let (tx, rx) = mpsc::channel::<()>();
        let worker = thread::spawn(move || {
            let _ = rx.recv();
        });
        assert!(!join_until(worker, Instant::now()));
        drop(tx);
    }
}

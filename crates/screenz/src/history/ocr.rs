//! Windows OCR reader (`Windows.Media.Ocr.OcrEngine`) and background MTA indexing worker.
//!
//! Privacy invariant: recognized capture text and search queries are never written to any log,
//! trace, crash output, clipboard, share payload, CLI, or MCP response.

use super::{
    Shared,
    codec::Codec,
    files::{Folder, Key},
};
use crate::{Result, log};
use screenz_core::{
    Bgra8Image,
    ocr::{decode, decode_text_only, encode, encode_failed},
};
pub use screenz_win::ocr::{
    OcrAvailability, OcrBudget, OcrError, RecognizeOutcome, RoMta, StepControl, WinOcrEngine,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, Once,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use windows::Win32::System::{
    Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
    Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        THREAD_MODE_BACKGROUND_END, THREAD_PRIORITY_LOWEST,
    },
};

const MAX_PRIORITY_QUEUE: usize = 128;
const MAX_RECENT_NOTIFICATIONS: usize = 256;
const BACKFILL_YIELD_MS: u64 = 15;
const BATTERY_BACKFILL_YIELD_MS: u64 = 250;
const BATTERY_SAVER_POLL_MS: u64 = 1000;
/// Decoded captures larger than 32 MiB are dropped and requeued if capture/editor pause begins.
pub const LARGE_IMAGE_DROP_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PowerState {
    Ac,
    Battery,
    BatterySaver,
}

fn system_power_state() -> PowerState {
    let mut status = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
        return PowerState::Ac;
    }
    if status.SystemStatusFlag & 1 != 0 {
        PowerState::BatterySaver
    } else if status.ACLineStatus == 0 {
        PowerState::Battery
    } else {
        PowerState::Ac
    }
}

struct BackgroundPriorityGuard {
    background_mode: bool,
}

impl BackgroundPriorityGuard {
    fn enter() -> Self {
        let background_mode =
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }.is_ok();
        if !background_mode
            && let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) }
        {
            log::recovered(format!("history ocr priority: {e}"));
        }
        Self { background_mode }
    }
}

impl Drop for BackgroundPriorityGuard {
    fn drop(&mut self) {
        if self.background_mode {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
        }
    }
}

fn error_backoff(consecutive_errors: usize) -> Duration {
    match consecutive_errors {
        0 => Duration::ZERO,
        1 => Duration::from_millis(250),
        2 => Duration::from_secs(1),
        _ => Duration::from_secs(2),
    }
}

trait OcrBackend: Send {
    fn recognize(
        &self,
        image: &Bgra8Image,
        budget: OcrBudget,
        before_tile: &mut dyn FnMut() -> StepControl,
    ) -> std::result::Result<RecognizeOutcome, OcrError>;
}

impl OcrBackend for WinOcrEngine {
    fn recognize(
        &self,
        image: &Bgra8Image,
        budget: OcrBudget,
        before_tile: &mut dyn FnMut() -> StepControl,
    ) -> std::result::Result<RecognizeOutcome, OcrError> {
        self.recognize_image(image, budget, before_tile)
    }
}

fn error_code(err: &(dyn std::error::Error + 'static)) -> i32 {
    if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
        return io_err.raw_os_error().unwrap_or(-1);
    }
    if let Some(win_err) = err.downcast_ref::<windows::core::Error>() {
        return win_err.code().0;
    }
    -1
}

fn log_capture_not_read(stage: &str, code: i32, key: Key) {
    log::recovered(format!(
        "history ocr: capture not read stage={stage} code={code} size={}x{}",
        key.width, key.height
    ));
}

#[derive(Default)]
struct QueueState {
    priority: VecDeque<Key>,
    recent: Vec<Key>,
    reset_signal: bool,
    done: usize,
    total: usize,
    failed_keys: HashSet<Key>,
    battery_saver_paused: bool,
    ticks_gen: HashMap<u64, u64>,
    recheck_keys: HashSet<Key>,
}

/// Shared OCR coordination state owned by `history::Shared`.
#[derive(Default)]
pub struct OcrState {
    availability: AtomicU8,
    enabled: AtomicBool,
    capture_depth: AtomicUsize,
    editor_active: AtomicBool,
    logged_unavailable: Once,
    write_gate: Mutex<()>,
    queue: Mutex<QueueState>,
    wake: Condvar,
}

/// RAII guard that pauses background OCR for the duration of a region or scrolling capture.
pub struct CapturePauseGuard {
    shared: Arc<Shared>,
}

impl Drop for CapturePauseGuard {
    fn drop(&mut self) {
        self.shared.ocr.end_capture();
        self.shared.flat.wake_all();
    }
}

impl OcrState {
    pub fn availability(&self) -> OcrAvailability {
        OcrAvailability::from_u8(self.availability.load(Ordering::Acquire))
    }

    pub fn set_availability(&self, avail: OcrAvailability) {
        self.availability.store(avail as u8, Ordering::Release);
        if avail.is_unavailable() {
            self.logged_unavailable.call_once(|| {
                let msg = match avail {
                    OcrAvailability::NoLanguage => "history ocr: no language pack installed",
                    _ => "history ocr: engine unavailable",
                };
                log::record(msg);
            });
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) {
        {
            // Lock `queue` while toggling `enabled` so any backoff `wait_timeout` wakes at once.
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            self.enabled.store(enabled, Ordering::Release);
            if !enabled {
                q.failed_keys.clear();
                q.battery_saver_paused = false;
            }
        }
        self.wake.notify_all();
    }

    /// True when search UI should be active (user enabled and OCR engine not unavailable).
    pub fn search_active(&self) -> bool {
        self.enabled() && !self.availability().is_unavailable()
    }

    pub fn begin_capture(&self) {
        self.capture_depth.fetch_add(1, Ordering::AcqRel);
    }

    pub fn end_capture(&self) {
        let prev = self.capture_depth.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            self.wake.notify_all();
        }
    }

    pub fn set_editor_active(&self, active: bool) {
        let prev = self.editor_active.swap(active, Ordering::AcqRel);
        if prev && !active {
            self.wake.notify_all();
        }
    }

    pub fn is_capture_active(&self) -> bool {
        self.capture_depth.load(Ordering::Acquire) > 0
    }

    pub fn is_paused(&self) -> bool {
        self.capture_depth.load(Ordering::Acquire) > 0 || self.editor_active.load(Ordering::Acquire)
    }

    /// Serializes sidecar/marker writes with `delete_all_ocr` on OFF so a slow worker
    /// past the join timeout cannot write a sidecar after deletion.
    pub fn lock_write_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.write_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns `(done, total)` while captures still remain to be read.
    pub fn progress(&self) -> (usize, usize) {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        (q.done, q.total)
    }

    #[cfg(test)]
    pub fn unread_errors(&self) -> usize {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed_keys
            .len()
    }

    /// Counts only failed keys that still exist in `existing_keys`.
    pub fn unread_errors_in(&self, existing_keys: &[Key]) -> usize {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.failed_keys
            .iter()
            .filter(|k| existing_keys.contains(k))
            .count()
    }

    /// Prunes deleted captures from `failed_keys` and returns the remaining unread count.
    pub fn retain_failed_keys(&self, existing_keys: &[Key]) -> usize {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.failed_keys.retain(|k| existing_keys.contains(k));
        q.failed_keys.len()
    }

    pub fn record_failed_key(&self, key: Key) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed_keys
            .insert(key);
    }

    pub fn clear_failed_key(&self, key: Key) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed_keys
            .remove(&key);
    }

    /// Returns the current per-ticks generation counter (incremented under `write_gate`
    /// whenever a permanent edit replaces or clears OCR state for `ticks`).
    pub fn ticks_generation(&self, ticks: u64) -> u64 {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ticks_gen
            .get(&ticks)
            .copied()
            .unwrap_or(0)
    }

    fn drain_recheck_keys(&self) -> Vec<Key> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recheck_keys
            .drain()
            .collect()
    }

    /// Removes `key` from all in-memory OCR queues, recent notifications, and failure sets,
    /// and advances the per-ticks generation so any in-flight OCR read of old pixels is dropped.
    /// Callers must hold `lock_write_gate()`.
    pub fn forget_key(&self, key: Key) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.priority.retain(|k| *k != key);
        q.recent.retain(|k| *k != key);
        q.failed_keys.remove(&key);
        let next_gen = q.ticks_gen.entry(key.ticks).or_insert(0);
        *next_gen = next_gen.wrapping_add(1);
        q.recheck_keys.insert(key);
        self.wake.notify_all();
    }

    #[cfg(test)]
    pub fn take_priority_for_test(&self) -> Option<Key> {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .priority
            .pop_front()
    }

    pub fn clear_failed_keys(&self) {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .failed_keys
            .clear();
    }

    pub fn battery_saver_paused(&self) -> bool {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .battery_saver_paused
    }

    pub fn set_progress(&self, done: usize, total: usize) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.done = done;
        q.total = total;
    }

    fn init_backfill_progress(&self, already_done: usize, backfill_len: usize) -> bool {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let pending = backfill_len.saturating_add(q.priority.len());
        if pending == 0 {
            q.done = 0;
            q.total = 0;
            false
        } else {
            q.done = already_done;
            q.total = already_done.saturating_add(pending);
            true
        }
    }

    fn advance_progress(&self, backfill_empty: bool) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.total > 0 {
            let next_done = q.done.saturating_add(1).min(q.total);
            if next_done >= q.total && backfill_empty && q.priority.is_empty() {
                q.done = 0;
                q.total = 0;
            } else {
                q.done = next_done;
            }
        }
    }

    pub fn enqueue(&self, key: Key) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if !self.enabled() {
            return;
        }
        if !q.priority.contains(&key) {
            let dropped = if q.priority.len() >= MAX_PRIORITY_QUEUE {
                q.priority.pop_back().is_some()
            } else {
                false
            };
            q.priority.push_front(key);
            // Do not inflate progress total for a key that replaced a dropped queue entry.
            if !dropped {
                q.total = q.total.saturating_add(1);
            }
            self.wake.notify_all();
        }
    }

    pub fn notify_indexed(&self, key: Key) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.recent.len() >= MAX_RECENT_NOTIFICATIONS {
            q.reset_signal = true;
            q.recent.clear();
        } else {
            q.recent.push(key);
        }
    }

    pub fn mark_reset(&self) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.priority.clear();
        q.recent.clear();
        q.reset_signal = true;
        q.done = 0;
        q.total = 0;
        q.failed_keys.clear();
        q.battery_saver_paused = false;
    }

    /// Drains newly indexed keys and whether a full index reload/clear is needed.
    pub fn take_updates(&self) -> (bool, Vec<Key>) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let reset = std::mem::take(&mut q.reset_signal);
        let keys = std::mem::take(&mut q.recent);
        (reset, keys)
    }

    pub fn wake_all(&self) {
        self.wake.notify_all();
    }

    /// Checks pause/stop before a tile step. If `drop_on_pause` is true and a pause is active,
    /// returns `StepControl::PauseDrop` immediately so the caller can drop a >32 MiB image.
    #[cfg(test)]
    fn check_step(&self, shared: &Shared, stop: &AtomicBool, drop_on_pause: bool) -> StepControl {
        if stop.load(Ordering::Acquire)
            || shared.stopping.load(Ordering::Acquire)
            || !self.enabled()
        {
            return StepControl::Stop;
        }
        if self.is_paused() {
            if drop_on_pause {
                return StepControl::PauseDrop;
            }
            return self.wait_until_ready(shared, stop);
        }
        StepControl::Continue
    }

    /// Blocks while paused; returns `StepControl::Stop` if disabled or stopping.
    fn wait_until_ready(&self, shared: &Shared, stop: &AtomicBool) -> StepControl {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop.load(Ordering::Acquire)
                || shared.stopping.load(Ordering::Acquire)
                || !self.enabled()
            {
                return StepControl::Stop;
            }
            if !self.is_paused() {
                return StepControl::Continue;
            }
            let (guard, _) = self
                .wake
                .wait_timeout(q, Duration::from_millis(250))
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
        }
    }
}

impl Shared {
    pub fn pause_ocr_for_capture(self: &Arc<Self>) -> CapturePauseGuard {
        self.ocr.begin_capture();
        CapturePauseGuard {
            shared: self.clone(),
        }
    }
}

struct ProgressClearGuard<'a> {
    shared: &'a Shared,
}

impl Drop for ProgressClearGuard<'_> {
    fn drop(&mut self) {
        {
            let mut q = self
                .shared
                .ocr
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            q.done = 0;
            q.total = 0;
            q.battery_saver_paused = false;
        }
        let _ = self
            .shared
            .post(&self.shared.window, crate::library::OCR_UPDATED);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BusyWrite {
    Ok,
    Stopped,
    Stale,
    Failed(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OcrWrite {
    Ok,
    Stopped,
    Stale,
    Failed(i32),
}

/// Owned handle to a single background OCR worker thread with its own stop token.
pub struct OcrWorker {
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<()>,
}

impl OcrWorker {
    pub fn spawn(path: PathBuf, shared: Arc<Shared>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let thread = thread::Builder::new()
            .name("Screenz ocr".into())
            .spawn(move || Self::run_win(path, shared, worker_stop, OcrBudget::default()))?;
        Ok(Self { stop, thread })
    }

    #[cfg(test)]
    fn spawn_with_backend(
        path: PathBuf,
        shared: Arc<Shared>,
        backend: Box<dyn OcrBackend>,
        budget: OcrBudget,
    ) -> Result<Self> {
        Self::spawn_with_backend_version(
            path,
            shared,
            backend,
            budget,
            env!("CARGO_PKG_VERSION").to_string(),
        )
    }

    #[cfg(test)]
    fn spawn_with_backend_version(
        path: PathBuf,
        shared: Arc<Shared>,
        backend: Box<dyn OcrBackend>,
        budget: OcrBudget,
        app_version: String,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let thread = thread::Builder::new()
            .name("Screenz ocr test".into())
            .spawn(move || {
                Self::run_loop(
                    path,
                    shared,
                    worker_stop,
                    backend.as_ref(),
                    budget,
                    &app_version,
                )
            })?;
        Ok(Self { stop, thread })
    }

    pub fn stop_and_join(self, shared: &Shared, timeout: Duration) {
        {
            // Lock `queue` while setting `stop` so any backoff `wait_timeout` wakes at once.
            let _q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
            self.stop.store(true, Ordering::Release);
        }
        shared.ocr.wake_all();
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::{HANDLE, WAIT_OBJECT_0},
            System::Threading::WaitForSingleObject,
        };
        let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        if unsafe { WaitForSingleObject(HANDLE(self.thread.as_raw_handle()), ms) } == WAIT_OBJECT_0
        {
            let _ = self.thread.join();
        }
    }

    fn run_win(path: PathBuf, shared: Arc<Shared>, stop: Arc<AtomicBool>, budget: OcrBudget) {
        let _prio = BackgroundPriorityGuard::enter();
        let _ro = RoMta::enter();
        let _clear = ProgressClearGuard { shared: &shared };

        // Wait before probing if a capture is currently active so startup never contends with capture.
        if shared.ocr.wait_until_ready(&shared, &stop) == StepControl::Stop {
            return;
        }

        let engine = match WinOcrEngine::open() {
            Ok(e) => {
                shared.ocr.set_availability(OcrAvailability::Available);
                let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                e
            }
            Err(avail) => {
                shared.ocr.set_availability(avail);
                return;
            }
        };

        Self::run_loop(
            path,
            shared.clone(),
            stop,
            &engine,
            budget,
            env!("CARGO_PKG_VERSION"),
        );
    }

    fn write_gated_ocr(
        shared: &Shared,
        stop: &AtomicBool,
        folder: &Folder,
        key: Key,
        bytes: &[u8],
        expected_gen: u64,
    ) -> OcrWrite {
        let _gate = shared.ocr.lock_write_gate();
        if stop.load(Ordering::Acquire)
            || shared.stopping.load(Ordering::Acquire)
            || !shared.ocr.enabled()
        {
            folder.remove_ocr_busy(key);
            return OcrWrite::Stopped;
        }
        if shared.ocr.ticks_generation(key.ticks) != expected_gen
            || shared.permanent.is_active(key.ticks)
            || folder.has_permanent_pending(key.ticks)
        {
            return OcrWrite::Stale;
        }
        let res = folder.write_ocr(key, bytes);
        folder.remove_ocr_busy(key);
        match res {
            Ok(()) => {
                shared.ocr.notify_indexed(key);
                OcrWrite::Ok
            }
            Err(e) => OcrWrite::Failed(error_code(e.as_ref())),
        }
    }

    fn write_gated_busy(
        shared: &Shared,
        stop: &AtomicBool,
        folder: &Folder,
        key: Key,
        attempt: u32,
        expected_gen: u64,
    ) -> BusyWrite {
        let _gate = shared.ocr.lock_write_gate();
        if stop.load(Ordering::Acquire)
            || shared.stopping.load(Ordering::Acquire)
            || !shared.ocr.enabled()
        {
            return BusyWrite::Stopped;
        }
        if shared.ocr.ticks_generation(key.ticks) != expected_gen
            || shared.permanent.is_active(key.ticks)
            || folder.has_permanent_pending(key.ticks)
        {
            return BusyWrite::Stale;
        }
        match folder.write_ocr_busy(key, attempt) {
            Ok(()) => BusyWrite::Ok,
            Err(e) => BusyWrite::Failed(error_code(e.as_ref())),
        }
    }

    fn maybe_retry_failed_on_version_change(
        shared: &Shared,
        stop: &AtomicBool,
        folder: &Folder,
        app_version: &str,
    ) -> bool {
        let saved = folder.read_ocr_version();
        if matches!(saved, Ok(Some(ref v)) if v == app_version) {
            return true;
        }
        let version_changed = matches!(saved, Ok(Some(_)));
        if version_changed && let Ok(keys) = folder.scan() {
            for key in keys {
                if stop.load(Ordering::Acquire)
                    || shared.stopping.load(Ordering::Acquire)
                    || !shared.ocr.enabled()
                {
                    return false;
                }
                if folder.ocr_path(key).is_file()
                    && let Ok(Some(bytes)) = folder.read_ocr(key)
                    && decode_text_only(key.ticks, key.width, key.height, &bytes)
                        .is_some_and(|d| d.failed)
                {
                    folder.remove_ocr_if_present(key);
                }
            }
        }
        let _gate = shared.ocr.lock_write_gate();
        if stop.load(Ordering::Acquire)
            || shared.stopping.load(Ordering::Acquire)
            || !shared.ocr.enabled()
        {
            return false;
        }
        let _ = folder.write_ocr_version(app_version);
        true
    }

    fn run_loop(
        path: PathBuf,
        shared: Arc<Shared>,
        stop: Arc<AtomicBool>,
        engine: &dyn OcrBackend,
        budget: OcrBudget,
        app_version: &str,
    ) {
        let _clear = ProgressClearGuard { shared: &shared };
        let Ok(folder) = Folder::open(&path) else {
            return;
        };
        let Ok(codec) = Codec::new() else {
            log::recovered("history ocr: image decoder unavailable".into());
            return;
        };

        // Retry previously failed sidecars once after a Screenz version change.
        if !Self::maybe_retry_failed_on_version_change(&shared, &stop, &folder, app_version) {
            return;
        }

        // Initial backfill scan (newest first):
        // - Validate existing `.ocr` sidecar first. If valid and `.ocr.busy` also
        //   exists, remove only the marker. If invalid (checksum, size, version), delete and queue.
        // - The marker stores an attempt number only. Attempt 1 retries as attempt 2; attempt >= 2
        //   stores an empty failed sidecar so only the second unclean end marks a capture.
        let mut backfill: VecDeque<Key> = VecDeque::new();
        let mut retry_queue: VecDeque<Key> = VecDeque::new();
        let mut retried_keys: HashSet<Key> = HashSet::new();
        let mut attempts: HashMap<Key, u32> = HashMap::new();
        let mut attempted_this_run: HashSet<Key> = HashSet::new();
        let mut consecutive_engine_errors: usize = 0;
        shared.ocr.clear_failed_keys();

        if let Ok(keys) = folder.scan() {
            let mut already_done = 0usize;
            for key in keys {
                if stop.load(Ordering::Acquire)
                    || shared.stopping.load(Ordering::Acquire)
                    || !shared.ocr.enabled()
                {
                    return;
                }
                let has_ocr_file = folder.ocr_path(key).is_file();
                let valid_ocr =
                    has_ocr_file
                        && folder.read_ocr(key).ok().flatten().is_some_and(|b| {
                            decode(key.ticks, key.width, key.height, &b).is_some()
                        });
                if shared.permanent.is_active(key.ticks) || folder.has_permanent_pending(key.ticks)
                {
                    continue;
                }
                if valid_ocr {
                    if folder.ocr_busy_path(key).is_file() {
                        folder.remove_ocr_busy(key);
                    }
                    already_done += 1;
                    continue;
                }
                if has_ocr_file {
                    folder.remove_ocr_if_present(key);
                }
                if folder.ocr_busy_path(key).is_file() {
                    let prior_attempt = folder.read_ocr_busy_attempt(key).unwrap_or(2);
                    if prior_attempt >= 2 {
                        let expected_gen = shared.ocr.ticks_generation(key.ticks);
                        if let Some(failed_bytes) = encode_failed(key.ticks, key.width, key.height)
                        {
                            if Self::write_gated_ocr(
                                &shared,
                                &stop,
                                &folder,
                                key,
                                &failed_bytes,
                                expected_gen,
                            ) == OcrWrite::Stopped
                            {
                                return;
                            }
                        } else {
                            folder.remove_ocr_busy(key);
                        }
                        already_done += 1;
                    } else {
                        folder.remove_ocr_busy(key);
                        attempts.insert(key, prior_attempt.saturating_add(1));
                        backfill.push_back(key);
                    }
                } else {
                    backfill.push_back(key);
                }
            }
            if shared
                .ocr
                .init_backfill_progress(already_done, backfill.len())
            {
                let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
            }
        }

        loop {
            let next_key = {
                let mut q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if stop.load(Ordering::Acquire)
                        || shared.stopping.load(Ordering::Acquire)
                        || !shared.ocr.enabled()
                    {
                        return;
                    }
                    if shared.ocr.is_paused() {
                        let (guard, _) = shared
                            .ocr
                            .wake
                            .wait_timeout(q, Duration::from_millis(250))
                            .unwrap_or_else(|e| e.into_inner());
                        q = guard;
                        continue;
                    }
                    if let Some(k) = q.priority.pop_front() {
                        if q.battery_saver_paused {
                            q.battery_saver_paused = false;
                            drop(q);
                            let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                        }
                        break Some((k, false));
                    }
                    if !backfill.is_empty() || !retry_queue.is_empty() {
                        if system_power_state() == PowerState::BatterySaver {
                            // Battery Saver pauses backfill while still letting new captures run.
                            if !q.battery_saver_paused {
                                q.battery_saver_paused = true;
                                drop(q);
                                let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                                q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
                                continue;
                            }
                            let (guard, _) = shared
                                .ocr
                                .wake
                                .wait_timeout(q, Duration::from_millis(BATTERY_SAVER_POLL_MS))
                                .unwrap_or_else(|e| e.into_inner());
                            q = guard;
                            continue;
                        }
                        if q.battery_saver_paused {
                            q.battery_saver_paused = false;
                            drop(q);
                            let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                            q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
                            continue;
                        }
                        if let Some(k) = backfill.pop_front() {
                            break Some((k, true));
                        }
                        if let Some(k) = retry_queue.pop_front() {
                            break Some((k, true));
                        }
                    }
                    // All known items (including retries) are complete; clear progress indicator.
                    if q.total > 0 || q.battery_saver_paused {
                        q.done = 0;
                        q.total = 0;
                        q.battery_saver_paused = false;
                        drop(q);
                        let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                        q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    q = shared.ocr.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                }
            };

            let Some((key, is_backfill)) = next_key else {
                continue;
            };
            let queues_empty = backfill.is_empty() && retry_queue.is_empty();

            for k in shared.ocr.drain_recheck_keys() {
                attempted_this_run.remove(&k);
            }
            // Skip keys with an active permanent-edit job or unresolved pending marker.
            if shared.permanent.is_active(key.ticks) || folder.has_permanent_pending(key.ticks) {
                continue;
            }
            let expected_gen = shared.ocr.ticks_generation(key.ticks);

            // Skip captures that were deleted, already validly indexed, or already tried in this run.
            let has_ocr_file = folder.ocr_path(key).is_file();
            let has_valid_ocr = has_ocr_file
                && folder
                    .read_ocr(key)
                    .ok()
                    .flatten()
                    .is_some_and(|b| decode(key.ticks, key.width, key.height, &b).is_some());
            if !folder.path(key, false).is_file() {
                shared.ocr.clear_failed_key(key);
                shared.ocr.advance_progress(queues_empty);
                let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                continue;
            }
            if has_valid_ocr || attempted_this_run.contains(&key) {
                if has_valid_ocr {
                    shared.ocr.clear_failed_key(key);
                }
                shared.ocr.advance_progress(queues_empty);
                let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                continue;
            }
            if has_ocr_file {
                folder.remove_ocr_if_present(key);
            }

            if shared.ocr.wait_until_ready(&shared, &stop) == StepControl::Stop {
                return;
            }

            let attempt = attempts.get(&key).copied().unwrap_or(1);
            attempted_this_run.insert(key);
            match Self::write_gated_busy(&shared, &stop, &folder, key, attempt, expected_gen) {
                BusyWrite::Ok => {}
                BusyWrite::Stopped => return,
                BusyWrite::Stale => {
                    attempted_this_run.remove(&key);
                    if !shared.permanent.is_active(key.ticks)
                        && !folder.has_permanent_pending(key.ticks)
                        && folder.path(key, false).is_file()
                    {
                        shared.ocr.enqueue(key);
                    }
                    continue;
                }
                BusyWrite::Failed(code) => {
                    // If the marker cannot be written, skip this key in this run, record unread & log.
                    shared.ocr.record_failed_key(key);
                    log_capture_not_read("marker", code, key);
                    shared.ocr.advance_progress(queues_empty);
                    let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                    continue;
                }
            }

            let png_bytes = match folder.read(key, false) {
                Ok(b) => b,
                Err(e) => {
                    // Temporary file read error -> store nothing, remove marker,
                    // record unread & log; retried at next start.
                    folder.remove_ocr_busy(key);
                    shared.ocr.record_failed_key(key);
                    log_capture_not_read("file", error_code(e.as_ref()), key);
                    shared.ocr.advance_progress(queues_empty);
                    let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                    continue;
                }
            };
            let image = match codec.decode(&png_bytes, false) {
                Ok(img) => img,
                Err(_) => {
                    // Complete, readable PNG failed to decode -> store failed sidecar.
                    if let Some(failed_bytes) = encode_failed(key.ticks, key.width, key.height) {
                        match Self::write_gated_ocr(
                            &shared,
                            &stop,
                            &folder,
                            key,
                            &failed_bytes,
                            expected_gen,
                        ) {
                            OcrWrite::Stopped => return,
                            OcrWrite::Stale => {
                                attempted_this_run.remove(&key);
                                if !shared.permanent.is_active(key.ticks)
                                    && !folder.has_permanent_pending(key.ticks)
                                    && folder.path(key, false).is_file()
                                {
                                    shared.ocr.enqueue(key);
                                }
                                continue;
                            }
                            OcrWrite::Ok | OcrWrite::Failed(_) => {}
                        }
                    } else {
                        folder.remove_ocr_busy(key);
                    }
                    shared.ocr.advance_progress(queues_empty);
                    let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                    continue;
                }
            };

            let large_image = image.pixels().len() > LARGE_IMAGE_DROP_BYTES;
            let mut marker_resume_err: Option<i32> = None;
            let mut stale_during_step = false;
            let mut step = || -> StepControl {
                if stop.load(Ordering::Acquire)
                    || shared.stopping.load(Ordering::Acquire)
                    || !shared.ocr.enabled()
                {
                    return StepControl::Stop;
                }
                if shared.ocr.ticks_generation(key.ticks) != expected_gen
                    || shared.permanent.is_active(key.ticks)
                    || folder.has_permanent_pending(key.ticks)
                {
                    stale_during_step = true;
                    return StepControl::Stop;
                }
                if shared.ocr.is_paused() {
                    // Remove marker before waiting in a pause.
                    folder.remove_ocr_busy(key);
                    if large_image {
                        return StepControl::PauseDrop;
                    }
                    if shared.ocr.wait_until_ready(&shared, &stop) == StepControl::Stop {
                        return StepControl::Stop;
                    }
                    // Re-write marker before resuming work.
                    match Self::write_gated_busy(
                        &shared,
                        &stop,
                        &folder,
                        key,
                        attempt,
                        expected_gen,
                    ) {
                        BusyWrite::Ok => return StepControl::Continue,
                        BusyWrite::Stopped => return StepControl::Stop,
                        BusyWrite::Stale => {
                            stale_during_step = true;
                            return StepControl::Stop;
                        }
                        BusyWrite::Failed(code) => {
                            marker_resume_err = Some(code);
                            return StepControl::Stop;
                        }
                    }
                }
                StepControl::Continue
            };
            let ocr_res = engine.recognize(&image, budget, &mut step);
            drop(image);

            if stale_during_step || shared.ocr.ticks_generation(key.ticks) != expected_gen {
                attempted_this_run.remove(&key);
                if !shared.permanent.is_active(key.ticks)
                    && !folder.has_permanent_pending(key.ticks)
                    && folder.path(key, false).is_file()
                {
                    shared.ocr.enqueue(key);
                }
                continue;
            }

            match ocr_res {
                Ok(RecognizeOutcome::Done(doc)) => {
                    consecutive_engine_errors = 0;
                    attempts.remove(&key);
                    if let Some(bytes) = encode(key.ticks, &doc) {
                        match Self::write_gated_ocr(
                            &shared,
                            &stop,
                            &folder,
                            key,
                            &bytes,
                            expected_gen,
                        ) {
                            OcrWrite::Ok => shared.ocr.clear_failed_key(key),
                            OcrWrite::Stopped => return,
                            OcrWrite::Stale => {
                                attempted_this_run.remove(&key);
                                if !shared.permanent.is_active(key.ticks)
                                    && !folder.has_permanent_pending(key.ticks)
                                    && folder.path(key, false).is_file()
                                {
                                    shared.ocr.enqueue(key);
                                }
                                continue;
                            }
                            OcrWrite::Failed(code) => {
                                // Sidecar write failed -> record unread & log; retried next start.
                                shared.ocr.record_failed_key(key);
                                log_capture_not_read("sidecar", code, key);
                            }
                        }
                    } else {
                        folder.remove_ocr_busy(key);
                        shared.ocr.record_failed_key(key);
                        log_capture_not_read("sidecar", -1, key);
                    }
                }
                Ok(RecognizeOutcome::PausedDrop) => {
                    // Large decoded image was dropped on pause; remove marker and requeue front.
                    folder.remove_ocr_busy(key);
                    attempted_this_run.remove(&key);
                    if is_backfill {
                        backfill.push_front(key);
                    } else {
                        let mut q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
                        q.priority.push_front(key);
                    }
                    continue;
                }
                Ok(RecognizeOutcome::Stopped) => {
                    folder.remove_ocr_busy(key);
                    if let Some(code) = marker_resume_err {
                        // Marker write failed after pause -> record unread & log; retried next start.
                        shared.ocr.record_failed_key(key);
                        log_capture_not_read("marker_resume", code, key);
                        shared.ocr.advance_progress(queues_empty);
                        let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                        continue;
                    }
                    return;
                }
                Err(err) => {
                    // Temporary engine error -> store nothing, remove marker, log numbers
                    // only, continue backfill with bounded backoff, and retry once at end of run.
                    folder.remove_ocr_busy(key);
                    log::recovered(format!(
                        "history ocr: recognition failed stage={} hr=0x{:08x} size={}x{}",
                        err.stage.as_str(),
                        err.hr as u32,
                        key.width,
                        key.height
                    ));
                    consecutive_engine_errors = consecutive_engine_errors.saturating_add(1);
                    if retried_keys.insert(key) {
                        attempted_this_run.remove(&key);
                        retry_queue.push_back(key);
                    } else {
                        shared.ocr.record_failed_key(key);
                        shared
                            .ocr
                            .advance_progress(backfill.is_empty() && retry_queue.is_empty());
                    }
                    let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);
                    let backoff = error_backoff(consecutive_engine_errors);
                    if !backoff.is_zero() {
                        let q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
                        if !stop.load(Ordering::Acquire)
                            && !shared.stopping.load(Ordering::Acquire)
                            && shared.ocr.enabled()
                        {
                            let _ = shared.ocr.wake.wait_timeout(q, backoff);
                        }
                        if stop.load(Ordering::Acquire)
                            || shared.stopping.load(Ordering::Acquire)
                            || !shared.ocr.enabled()
                        {
                            return;
                        }
                    }
                    continue;
                }
            }

            shared
                .ocr
                .advance_progress(backfill.is_empty() && retry_queue.is_empty());
            let _ = shared.post(&shared.window, crate::library::OCR_UPDATED);

            if is_backfill && (!backfill.is_empty() || !retry_queue.is_empty()) {
                let yield_ms = match system_power_state() {
                    PowerState::Battery => BATTERY_BACKFILL_YIELD_MS,
                    _ => BACKFILL_YIELD_MS,
                };
                let q = shared.ocr.queue.lock().unwrap_or_else(|e| e.into_inner());
                if !stop.load(Ordering::Acquire) && q.priority.is_empty() {
                    let _ = shared
                        .ocr
                        .wake
                        .wait_timeout(q, Duration::from_millis(yield_ms));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        history::files::{Temp, utc_now},
        library::{layout::Area, paint::Surface},
    };
    use screenz_core::ocr::{OcrDocument, SearchQuery, decode, normalize_text, should_upscale_2x};
    use screenz_win::ocr::OcrStage;
    use std::time::Instant;
    use windows::Win32::{Foundation::E_FAIL, Graphics::Gdi::DT_LEFT};

    fn render_synthetic_lines(w: i32, h: i32, lines: &[(i32, i32, i32, &str)]) -> Bgra8Image {
        let mut s = Surface::new(w, h).unwrap();
        s.fill(Area::new(0, 0, w, h), 0xffffff, 0);
        for &(x, y, size, text) in lines {
            s.text(
                Area::new(x, y, (w - x - 16).max(32), size + 20),
                text,
                size,
                0x111111,
                500,
                DT_LEFT,
            );
        }
        s.pixels()
    }

    fn open_test_engine() -> Option<(WinOcrEngine, RoMta)> {
        let mta = RoMta::enter();
        match WinOcrEngine::open() {
            Ok(engine) => Some((engine, mta)),
            Err(avail) => {
                let reason = avail.unavailable_reason().unwrap_or("OCR unavailable");
                if std::env::var_os("SCREENZ_REQUIRE_OCR").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
                {
                    panic!(
                        "SCREENZ_REQUIRE_OCR=1 set but Windows OCR unavailable: {reason} ({avail:?})"
                    );
                }
                eprintln!("SKIP OCR test: {reason} ({avail:?})");
                None
            }
        }
    }

    #[test]
    fn win_ocr_reads_synthetic_small_and_1080p_images_with_word_rects() {
        let Some((engine, _mta)) = open_test_engine() else {
            return;
        };
        assert!(engine.max_dimension() >= 2048);

        // Small synthetic UI capture (exercises 2x upscale path).
        let small = render_synthetic_lines(
            640,
            240,
            &[
                (32, 32, 20, "Quarterly Budget Report"),
                (32, 88, 18, "Subtotal 4820 confirmed"),
            ],
        );
        assert!(should_upscale_2x(
            small.width(),
            small.height(),
            engine.max_dimension()
        ));
        let RecognizeOutcome::Done(doc) = engine
            .recognize_image(&small, OcrBudget::default(), || StepControl::Continue)
            .unwrap()
        else {
            panic!("expected Done");
        };
        assert!(!doc.partial);
        let q = SearchQuery::parse("budget 4820");
        assert!(
            q.matches_normalized(&normalize_text(&doc.text)),
            "expected 'budget 4820' in {:?}",
            doc.text
        );
        let matches = doc.matching_word_rects(&q);
        assert!(matches.len() >= 2);
        for [x, y, w, h] in matches {
            assert!(w > 0 && h > 0);
            assert!(x + w <= small.width());
            assert!(y + h <= small.height());
        }

        // 1080p capture (exercises 1x path).
        let hd = render_synthetic_lines(
            1920,
            1080,
            &[
                (80, 120, 32, "Architecture Overview"),
                (80, 220, 28, "Latency median twenty milliseconds"),
            ],
        );
        assert!(!should_upscale_2x(
            hd.width(),
            hd.height(),
            engine.max_dimension()
        ));
        let RecognizeOutcome::Done(doc_hd) = engine
            .recognize_image(&hd, OcrBudget::default(), || StepControl::Continue)
            .unwrap()
        else {
            panic!("expected Done");
        };
        assert!(!doc_hd.partial);
        let q_hd = SearchQuery::parse("architecture latency");
        assert!(
            q_hd.matches_normalized(&normalize_text(&doc_hd.text)),
            "expected 'architecture latency' in {:?}",
            doc_hd.text
        );
    }

    #[test]
    fn win_ocr_tiled_seam_join_and_partial_budget() {
        let Some((engine, _mta)) = open_test_engine() else {
            return;
        };
        // Tall 1200x4600 synthetic image spanning 3 vertical tiles (2048px tiles with 192px overlap).
        let tall = render_synthetic_lines(
            1200,
            4600,
            &[
                (60, 120, 32, "Header Alpha Section"),
                (60, 1980, 32, "SeamOne BridgeToken"),
                (60, 3840, 32, "SeamTwo FinalMarker"),
            ],
        );
        let RecognizeOutcome::Done(doc) = engine
            .recognize_image(&tall, OcrBudget::default(), || StepControl::Continue)
            .unwrap()
        else {
            panic!("expected Done");
        };
        assert!(!doc.partial);
        let norm = normalize_text(&doc.text);
        for token in ["alpha", "seamone", "bridgetoken", "seamtwo", "finalmarker"] {
            let count = doc
                .words
                .iter()
                .filter(|w| {
                    let s = w.text_off as usize;
                    let e = s + w.text_len as usize;
                    normalize_text(&doc.text[s..e]) == token
                })
                .count();
            assert_eq!(
                count, 1,
                "expected exactly 1 occurrence of {token} across tile seams, got {count} in {norm:?}"
            );
        }

        // Tight pixel budget must finish cleanly and mark the capture partial (not an error).
        let tight = OcrBudget {
            max_pixels: 1200 * 2048,
            max_time: Duration::from_secs(30),
        };
        let RecognizeOutcome::Done(partial_doc) = engine
            .recognize_image(&tall, tight, || StepControl::Continue)
            .unwrap()
        else {
            panic!("expected Done");
        };
        assert!(
            partial_doc.partial,
            "tight pixel budget must mark partial=true"
        );
        assert!(
            SearchQuery::parse("alpha").matches_normalized(&normalize_text(&partial_doc.text)),
            "first tile text must still be preserved in partial doc"
        );
    }

    #[test]
    fn ocr_worker_respects_pause_gates_and_never_logs_capture_text() {
        let Some((_probe, _mta)) = open_test_engine() else {
            return;
        };
        drop(_probe);
        drop(_mta);

        let canary = "ZEBRA_CANARY_98421";
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let now = utc_now();

        let img1 = render_synthetic_lines(
            800,
            300,
            &[(40, 60, 36, canary), (40, 140, 28, "Confidential Invoice")],
        );
        let img2 = render_synthetic_lines(800, 300, &[(40, 60, 36, "Second Capture Summary")]);
        let k_old = folder
            .save(
                Key {
                    ticks: now - 10_000_000,
                    width: img1.width(),
                    height: img1.height(),
                },
                &img1,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let k_new = folder
            .save(
                Key {
                    ticks: now,
                    width: img2.width(),
                    height: img2.height(),
                },
                &img2,
                &codec,
                u64::MAX,
            )
            .unwrap();
        // Also place a corrupt PNG so the worker hits its decode error path while logs are captured.
        let k_bad = Key {
            ticks: now - 20_000_000,
            width: 64,
            height: 64,
        };
        std::fs::write(folder.path(k_bad, false), b"not-a-valid-png").unwrap();

        let ((), logged_lines) = crate::log::capture_for_test(|| {
            let shared = Arc::new(Shared::default());
            shared.ocr.set_enabled(true);

            // Pause via capture guard AND editor flag BEFORE spawning worker.
            let capture_guard = shared.pause_ocr_for_capture();
            shared.ocr.set_editor_active(true);
            let worker = OcrWorker::spawn(dir.0.clone(), shared.clone()).unwrap();

            // Wait briefly and prove neither capture was indexed while paused.
            thread::sleep(Duration::from_millis(200));
            assert!(
                !folder.ocr_path(k_old).exists() && !folder.ocr_path(k_new).exists(),
                "worker must not index while capture/editor pause is active"
            );

            // Release capture pause only; editor is still active -> still paused.
            drop(capture_guard);
            thread::sleep(Duration::from_millis(120));
            assert!(
                !folder.ocr_path(k_old).exists() && !folder.ocr_path(k_new).exists(),
                "worker must stay paused while editor is active"
            );

            // Release editor pause -> worker indexes both captures.
            shared.ocr.set_editor_active(false);
            let mut indexed = std::collections::HashSet::new();
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                let (_, recent) = shared.ocr.take_updates();
                indexed.extend(recent);
                if indexed.contains(&k_old) && indexed.contains(&k_new) {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            assert!(
                indexed.contains(&k_old) && folder.ocr_path(k_old).is_file(),
                "k_old .ocr must be created and notified"
            );
            assert!(
                indexed.contains(&k_new) && folder.ocr_path(k_new).is_file(),
                "k_new .ocr must be created and notified"
            );

            let bytes = folder.read_ocr(k_old).unwrap().unwrap();
            let doc = decode(k_old.ticks, k_old.width, k_old.height, &bytes).unwrap();
            let norm = normalize_text(&doc.text);
            assert!(
                norm.contains("98421") || norm.contains("zebra") || norm.contains("invoice"),
                "expected recognized canary/invoice text in {norm:?}"
            );

            // Also run a search query against the loaded text to confirm search never logs either.
            let mut search = crate::library::search::SearchState {
                enabled: true,
                all_keys: vec![k_new, k_old],
                ..Default::default()
            };
            assert!(search.load_key_text(&folder, k_old, None));
            assert!(search.load_key_text(&folder, k_new, None));
            search.set_query("invoice".into());
            assert_eq!(search.filtered_keys(), vec![k_old]);

            worker.stop_and_join(&shared, Duration::from_secs(3));
        });

        let canary_lower = canary.to_ascii_lowercase();
        for line in &logged_lines {
            let lower = line.to_ascii_lowercase();
            assert!(
                !lower.contains(&canary_lower)
                    && !lower.contains("zebra")
                    && !lower.contains("98421")
                    && !lower.contains("confidential")
                    && !lower.contains("invoice"),
                "capture text leaked into log output: {line:?}"
            );
        }
    }

    struct FakeBackend {
        calls: Arc<AtomicUsize>,
        delay: Duration,
        entered: Option<Arc<std::sync::Barrier>>,
        step_after_delay: bool,
    }

    impl OcrBackend for FakeBackend {
        fn recognize(
            &self,
            image: &Bgra8Image,
            _budget: OcrBudget,
            before_tile: &mut dyn FnMut() -> StepControl,
        ) -> std::result::Result<RecognizeOutcome, OcrError> {
            self.calls.fetch_add(1, Ordering::AcqRel);
            if let Some(b) = &self.entered {
                b.wait();
            }
            if !self.delay.is_zero() {
                thread::sleep(self.delay);
            }
            if self.step_after_delay {
                match before_tile() {
                    StepControl::Stop => return Ok(RecognizeOutcome::Stopped),
                    StepControl::PauseDrop => return Ok(RecognizeOutcome::PausedDrop),
                    StepControl::Continue => {}
                }
            }
            Ok(RecognizeOutcome::Done(OcrDocument {
                width: image.width(),
                height: image.height(),
                partial: false,
                failed: false,
                text: "FakeToken".into(),
                words: vec![screenz_core::ocr::OcrWord {
                    x: 1,
                    y: 1,
                    w: image.width().saturating_sub(1).clamp(1, 10),
                    h: image.height().saturating_sub(1).clamp(1, 10),
                    text_off: 0,
                    text_len: 9,
                }],
            }))
        }
    }

    #[test]
    fn busy_marker_at_start_skips_key_and_writes_failed_sidecar() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let now = utc_now();
        let k_poison = folder
            .save(
                Key {
                    ticks: now - 10,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let k_good = folder
            .save(
                Key {
                    ticks: now,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        // Also place a 0-byte bad PNG to verify normal decode failure writes FLAG_FAILED sidecar.
        let k_zero = Key {
            ticks: now - 20,
            width: 40,
            height: 30,
        };
        std::fs::write(folder.path(k_zero, false), b"").unwrap();

        // Simulate a prior second unclean crash leaving `.ocr.busy` (attempt 2) for k_poison.
        folder.write_ocr_busy(k_poison, 2).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.ocr_busy_path(k_poison)).unwrap(),
            "2"
        );
        assert!(folder.ocr_busy_path(k_poison).is_file());

        let calls = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if folder.ocr_path(k_poison).is_file()
                && folder.ocr_path(k_good).is_file()
                && folder.ocr_path(k_zero).is_file()
            {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        worker.stop_and_join(&shared, Duration::from_secs(2));

        // Only k_good should have invoked the OCR backend (k_poison skipped via marker, k_zero failed decode).
        assert_eq!(calls.load(Ordering::Acquire), 1);
        assert!(!folder.ocr_busy_path(k_poison).exists());
        let poison_doc = decode(
            k_poison.ticks,
            k_poison.width,
            k_poison.height,
            &folder.read_ocr(k_poison).unwrap().unwrap(),
        )
        .unwrap();
        assert!(poison_doc.failed, "poison key must get FLAG_FAILED sidecar");
        let zero_doc = decode(
            k_zero.ticks,
            k_zero.width,
            k_zero.height,
            &folder.read_ocr(k_zero).unwrap().unwrap(),
        )
        .unwrap();
        assert!(zero_doc.failed, "0-byte PNG must get FLAG_FAILED sidecar");
    }

    #[test]
    fn off_during_slow_read_prevents_late_sidecar_write() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let k = folder
            .save(
                Key {
                    ticks: utc_now(),
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();

        let entered = Arc::new(std::sync::Barrier::new(2));
        let calls = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: calls.clone(),
                delay: Duration::from_millis(250),
                entered: Some(entered.clone()),
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();

        // Wait until the slow fake engine is mid-read, then flip OFF with a tiny join timeout (5 ms).
        entered.wait();
        shared.ocr.set_enabled(false);
        worker.stop_and_join(&shared, Duration::from_millis(5));
        {
            let _gate = shared.ocr.lock_write_gate();
            folder.delete_all_ocr().unwrap();
        }
        // Wait well past the slow read duration and verify NO late sidecar or busy marker appeared.
        thread::sleep(Duration::from_millis(400));
        assert!(
            !folder.ocr_path(k).exists() && !folder.ocr_busy_path(k).exists(),
            "slow worker must not commit sidecar or marker after OFF + delete_all_ocr"
        );
    }

    #[test]
    fn fast_off_on_with_slow_worker_runs_cleanly() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let k = folder
            .save(
                Key {
                    ticks: utc_now(),
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();

        let entered = Arc::new(std::sync::Barrier::new(2));
        let slow_calls = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let w1 = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: slow_calls,
                delay: Duration::from_millis(250),
                entered: Some(entered.clone()),
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();

        // Wait until w1 is busy, then immediately toggle OFF (short timeout) -> delete -> ON (w2).
        entered.wait();
        shared.ocr.set_enabled(false);
        w1.stop_and_join(&shared, Duration::from_millis(5));
        {
            let _gate = shared.ocr.lock_write_gate();
            folder.delete_all_ocr().unwrap();
        }
        shared.ocr.set_enabled(true);
        let fast_calls = Arc::new(AtomicUsize::new(0));
        let w2 = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: fast_calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !folder.ocr_path(k).is_file() {
            thread::sleep(Duration::from_millis(15));
        }
        thread::sleep(Duration::from_millis(300));
        w2.stop_and_join(&shared, Duration::from_secs(2));
        assert!(folder.ocr_path(k).is_file());
        assert_eq!(fast_calls.load(Ordering::Acquire), 1);
    }

    #[test]
    fn progress_ignores_dropped_items_and_clears_on_early_exit() {
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let now = utc_now();
        for i in 0..(MAX_PRIORITY_QUEUE + 25) {
            shared.ocr.enqueue(Key {
                ticks: now + i as u64,
                width: 64,
                height: 64,
            });
        }
        let (_, total) = shared.ocr.progress();
        assert_eq!(
            total, MAX_PRIORITY_QUEUE,
            "dropped queue items must not inflate progress total"
        );

        // Worker exiting early on an invalid folder path must clear progress to (0, 0).
        let worker = OcrWorker::spawn_with_backend(
            PathBuf::from("relative/invalid/path"),
            shared.clone(),
            Box::new(FakeBackend {
                calls: Arc::new(AtomicUsize::new(0)),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();
        worker.stop_and_join(&shared, Duration::from_secs(2));
        assert_eq!(shared.ocr.progress(), (0, 0));
    }

    #[test]
    fn pause_drops_large_image_and_requeues_key() {
        // Verify check_step returns PauseDrop when paused with drop_on_pause=true (>32 MiB image),
        // and verify worker requeues cleanly when backend returns PausedDrop.
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let stop = AtomicBool::new(false);
        let guard = shared.pause_ocr_for_capture();
        assert_eq!(
            shared.ocr.check_step(&shared, &stop, true),
            StepControl::PauseDrop
        );
        drop(guard);
        assert_eq!(
            shared.ocr.check_step(&shared, &stop, true),
            StepControl::Continue
        );

        struct DropOnceBackend {
            calls: Arc<AtomicUsize>,
        }
        impl OcrBackend for DropOnceBackend {
            fn recognize(
                &self,
                image: &Bgra8Image,
                _budget: OcrBudget,
                _before_tile: &mut dyn FnMut() -> StepControl,
            ) -> std::result::Result<RecognizeOutcome, OcrError> {
                let n = self.calls.fetch_add(1, Ordering::AcqRel);
                if n == 0 {
                    return Ok(RecognizeOutcome::PausedDrop);
                }
                Ok(RecognizeOutcome::Done(OcrDocument {
                    width: image.width(),
                    height: image.height(),
                    partial: false,
                    failed: false,
                    text: "RequeuedOk".into(),
                    words: vec![screenz_core::ocr::OcrWord {
                        x: 1,
                        y: 1,
                        w: 10,
                        h: 10,
                        text_off: 0,
                        text_len: 10,
                    }],
                }))
            }
        }

        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let k = folder
            .save(
                Key {
                    ticks: utc_now(),
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(DropOnceBackend {
                calls: calls.clone(),
            }),
            OcrBudget::default(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !folder.ocr_path(k).is_file() {
            thread::sleep(Duration::from_millis(15));
        }
        worker.stop_and_join(&shared, Duration::from_secs(2));
        assert_eq!(calls.load(Ordering::Acquire), 2);
        let doc = decode(
            k.ticks,
            k.width,
            k.height,
            &folder.read_ocr(k).unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(doc.text, "RequeuedOk");
        assert!(!folder.ocr_busy_path(k).exists());
    }

    #[test]
    fn pause_gate_works_without_windows_ocr_language() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let k = folder
            .save(
                Key {
                    ticks: utc_now(),
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();

        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let capture_guard = shared.pause_ocr_for_capture();
        shared.ocr.set_editor_active(true);
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: true,
            }),
            OcrBudget::default(),
        )
        .unwrap();

        thread::sleep(Duration::from_millis(150));
        assert_eq!(calls.load(Ordering::Acquire), 0);
        drop(capture_guard);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(calls.load(Ordering::Acquire), 0);

        shared.ocr.set_editor_active(false);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !folder.ocr_path(k).is_file() {
            thread::sleep(Duration::from_millis(15));
        }
        worker.stop_and_join(&shared, Duration::from_secs(2));
        assert_eq!(calls.load(Ordering::Acquire), 1);
        assert!(folder.ocr_path(k).is_file());
    }

    #[test]
    fn marker_valid_sidecar_attempt_retry_pause_and_version_change() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let now = utc_now();

        let make_key = |offset: u64| {
            folder
                .save(
                    Key {
                        ticks: now - offset,
                        width: 40,
                        height: 30,
                    },
                    &img,
                    &codec,
                    u64::MAX,
                )
                .unwrap()
        };

        // Valid sidecar + marker -> remove only the marker, keep sidecar, never re-read.
        let k_valid = make_key(30);
        let valid_doc = OcrDocument {
            width: 40,
            height: 30,
            partial: false,
            failed: false,
            text: "KeepMe".into(),
            words: vec![screenz_core::ocr::OcrWord {
                x: 1,
                y: 1,
                w: 10,
                h: 10,
                text_off: 0,
                text_len: 6,
            }],
        };
        folder
            .write_ocr(k_valid, &encode(k_valid.ticks, &valid_doc).unwrap())
            .unwrap();
        folder.write_ocr_busy(k_valid, 2).unwrap();

        // Marker with attempt 1 -> retries as attempt 2 (payload is number only).
        let k_retry = make_key(20);
        folder.write_ocr_busy(k_retry, 1).unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.ocr_busy_path(k_retry)).unwrap(),
            "1"
        );

        // Failed sidecar + older ocr-version.v1 -> retried once on version change.
        let k_ver_retry = make_key(10);
        folder
            .write_ocr(
                k_ver_retry,
                &encode_failed(k_ver_retry.ticks, k_ver_retry.width, k_ver_retry.height).unwrap(),
            )
            .unwrap();
        folder.write_ocr_version("0.15.0").unwrap();

        // Pause on a small image removes marker before wait and re-writes before resume.
        let observed_attempts = Arc::new(Mutex::new(Vec::<u32>::new()));
        let paused_saw_no_marker = Arc::new(AtomicBool::new(false));
        let resumed_saw_marker = Arc::new(AtomicBool::new(false));
        let pause_entered = Arc::new(std::sync::Barrier::new(2));
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);

        struct MarkerPauseBackend {
            dir: PathBuf,
            k_retry: Key,
            observed_attempts: Arc<Mutex<Vec<u32>>>,
            resumed_saw_marker: Arc<AtomicBool>,
            pause_entered: Arc<std::sync::Barrier>,
            did_pause: AtomicBool,
            shared: Arc<Shared>,
        }
        impl OcrBackend for MarkerPauseBackend {
            fn recognize(
                &self,
                image: &Bgra8Image,
                _budget: OcrBudget,
                before_tile: &mut dyn FnMut() -> StepControl,
            ) -> std::result::Result<RecognizeOutcome, OcrError> {
                let folder = Folder::open(&self.dir).unwrap();
                if let Some(att) = folder.read_ocr_busy_attempt(self.k_retry) {
                    self.observed_attempts.lock().unwrap().push(att);
                }
                if !self.did_pause.swap(true, Ordering::AcqRel) {
                    // Trigger pause from inside first tile, then observe marker removal during wait.
                    self.shared.ocr.begin_capture();
                    self.pause_entered.wait();
                    let ctrl = before_tile();
                    assert_eq!(ctrl, StepControl::Continue);
                    // After unpause, marker must have been rewritten before resuming.
                    let has_any_marker = std::fs::read_dir(&self.dir)
                        .unwrap()
                        .flatten()
                        .any(|e| e.file_name().to_string_lossy().ends_with(".ocr.busy"));
                    self.resumed_saw_marker
                        .store(has_any_marker, Ordering::Release);
                }
                Ok(RecognizeOutcome::Done(OcrDocument {
                    width: image.width(),
                    height: image.height(),
                    partial: false,
                    failed: false,
                    text: "FreshOk".into(),
                    words: vec![screenz_core::ocr::OcrWord {
                        x: 1,
                        y: 1,
                        w: 10,
                        h: 10,
                        text_off: 0,
                        text_len: 7,
                    }],
                }))
            }
        }

        let worker = OcrWorker::spawn_with_backend_version(
            dir.0.clone(),
            shared.clone(),
            Box::new(MarkerPauseBackend {
                dir: dir.0.clone(),
                k_retry,
                observed_attempts: observed_attempts.clone(),
                resumed_saw_marker: resumed_saw_marker.clone(),
                pause_entered: pause_entered.clone(),
                did_pause: AtomicBool::new(false),
                shared: shared.clone(),
            }),
            OcrBudget::default(),
            "0.16.0".into(),
        )
        .unwrap();

        pause_entered.wait();
        // Poll briefly until worker enters `before_tile()` and removes `.ocr.busy` before wait.
        let pause_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < pause_deadline {
            let any_busy = std::fs::read_dir(&dir.0)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(".ocr.busy"));
            if !any_busy {
                paused_saw_no_marker.store(true, Ordering::Release);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        shared.ocr.end_capture();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if folder.ocr_path(k_retry).is_file()
                && folder.ocr_path(k_ver_retry).is_file()
                && !folder.ocr_busy_path(k_retry).exists()
                && !folder.ocr_busy_path(k_ver_retry).exists()
            {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        worker.stop_and_join(&shared, Duration::from_secs(2));

        // k_valid kept its original text and its stale marker was removed.
        assert!(!folder.ocr_busy_path(k_valid).exists());
        let valid_after = decode(
            k_valid.ticks,
            k_valid.width,
            k_valid.height,
            &folder.read_ocr(k_valid).unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(valid_after.text, "KeepMe");

        // Marker was removed before pause wait and rewritten before resume.
        assert!(
            paused_saw_no_marker.load(Ordering::Acquire),
            "marker must not remain on disk during pause wait"
        );
        assert!(
            resumed_saw_marker.load(Ordering::Acquire),
            "marker must be rewritten before work resumes after pause"
        );

        // k_retry was retried with attempt 2.
        assert_eq!(*observed_attempts.lock().unwrap(), vec![2]);

        // k_ver_retry was retried once and version file updated to 0.16.0.
        let ver_doc = decode(
            k_ver_retry.ticks,
            k_ver_retry.width,
            k_ver_retry.height,
            &folder.read_ocr(k_ver_retry).unwrap().unwrap(),
        )
        .unwrap();
        assert!(!ver_doc.failed && ver_doc.text == "FreshOk");
        assert_eq!(
            folder.read_ocr_version().unwrap().as_deref(),
            Some("0.16.0")
        );

        // Starting again with the SAME version ("0.16.0") must NOT retry a failed sidecar.
        let k_stay_failed = make_key(5);
        folder
            .write_ocr(
                k_stay_failed,
                &encode_failed(
                    k_stay_failed.ticks,
                    k_stay_failed.width,
                    k_stay_failed.height,
                )
                .unwrap(),
            )
            .unwrap();
        let same_ver_calls = Arc::new(AtomicUsize::new(0));
        let w2 = OcrWorker::spawn_with_backend_version(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: same_ver_calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
            "0.16.0".into(),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(120));
        w2.stop_and_join(&shared, Duration::from_secs(2));
        assert_eq!(same_ver_calls.load(Ordering::Acquire), 0);
    }

    #[test]
    fn engine_errors_continue_retry_once_and_report_status_and_log() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_NONE;

        assert_eq!(error_backoff(0), Duration::ZERO);
        assert_eq!(error_backoff(1), Duration::from_millis(250));
        assert_eq!(error_backoff(2), Duration::from_secs(1));
        assert_eq!(error_backoff(3), Duration::from_secs(2));
        assert_eq!(error_backoff(8), Duration::from_secs(2));

        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let now = utc_now();

        // 1. File read error (exclusive lock on PNG) -> no failed sidecar, marker removed.
        let k_locked = folder
            .save(
                Key {
                    ticks: now - 100,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(FILE_SHARE_NONE.0)
            .open(folder.path(k_locked, false))
            .unwrap();
        let shared_lock = Arc::new(Shared::default());
        shared_lock.ocr.set_enabled(true);
        let lock_calls = Arc::new(AtomicUsize::new(0));
        let w_lock = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared_lock.clone(),
            Box::new(FakeBackend {
                calls: lock_calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(150));
        w_lock.stop_and_join(&shared_lock, Duration::from_secs(2));
        drop(lock);
        assert_eq!(lock_calls.load(Ordering::Acquire), 0);
        assert!(
            !folder.ocr_path(k_locked).exists(),
            "file read error must not store failed sidecar"
        );
        assert!(
            !folder.ocr_busy_path(k_locked).exists(),
            "file read error must remove marker"
        );

        // 2. Six captures: fake engine fails the first 3 keys in sequence, succeeds on the
        // remaining 3, then on the single end-of-run retry pass: 1 of the 3 recovers and 2 fail
        // again (verifying no silent stop, one retry pass, exact unread count, status text, and log).
        let dir2 = Temp::new();
        let folder2 = Folder::open(&dir2.0).unwrap();
        let mut keys = Vec::new();
        // Distinct widths so backend can identify each capture unambiguously without reading ticks.
        let widths = [40u32, 41, 42, 43, 44, 45];
        for (i, &w) in widths.iter().enumerate() {
            let im = Bgra8Image::new_zeroed(w, 30).unwrap();
            keys.push(
                folder2
                    .save(
                        Key {
                            ticks: now + i as u64,
                            width: w,
                            height: 30,
                        },
                        &im,
                        &codec,
                        u64::MAX,
                    )
                    .unwrap(),
            );
        }
        // Backfill order is newest-first: keys[5], keys[4], keys[3] are the first 3 keys tried.
        // Fail those 3 on first pass; on retry pass recover keys[5] and fail keys[4], keys[3].
        struct FlakyThreeBackend {
            calls: Arc<AtomicUsize>,
            seen_per_width: Arc<Mutex<HashMap<u32, usize>>>,
        }
        impl OcrBackend for FlakyThreeBackend {
            fn recognize(
                &self,
                image: &Bgra8Image,
                _budget: OcrBudget,
                _before_tile: &mut dyn FnMut() -> StepControl,
            ) -> std::result::Result<RecognizeOutcome, OcrError> {
                self.calls.fetch_add(1, Ordering::AcqRel);
                let w = image.width();
                let n = {
                    let mut m = self.seen_per_width.lock().unwrap();
                    let c = m.entry(w).or_insert(0);
                    *c += 1;
                    *c
                };
                // First 3 captures in newest-first order have widths 45, 44, 43.
                if (w == 45 && n == 1) || w == 44 || w == 43 {
                    return Err(OcrError {
                        stage: OcrStage::Recognize,
                        hr: E_FAIL.0,
                    });
                }
                Ok(RecognizeOutcome::Done(OcrDocument {
                    width: image.width(),
                    height: image.height(),
                    partial: false,
                    failed: false,
                    text: "RecoveredOk".into(),
                    words: vec![screenz_core::ocr::OcrWord {
                        x: 1,
                        y: 1,
                        w: 10,
                        h: 10,
                        text_off: 0,
                        text_len: 11,
                    }],
                }))
            }
        }

        let err_calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);

        let ((), logged_lines) = crate::log::capture_for_test(|| {
            let worker = OcrWorker::spawn_with_backend(
                dir2.0.clone(),
                shared.clone(),
                Box::new(FlakyThreeBackend {
                    calls: err_calls.clone(),
                    seen_per_width: seen.clone(),
                }),
                OcrBudget::default(),
            )
            .unwrap();

            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline
                && (err_calls.load(Ordering::Acquire) < 9 || shared.ocr.progress() != (0, 0))
            {
                thread::sleep(Duration::from_millis(25));
            }
            thread::sleep(Duration::from_millis(150));
            worker.stop_and_join(&shared, Duration::from_secs(2));
        });

        // 6 first tries + 3 retries = 9 calls total (no endless loop).
        assert_eq!(err_calls.load(Ordering::Acquire), 9);
        assert_eq!(shared.ocr.progress(), (0, 0));
        assert_eq!(shared.ocr.unread_errors(), 2);
        {
            let m = seen.lock().unwrap();
            assert_eq!(m.get(&45), Some(&2), "keys[5] retried once and recovered");
            assert_eq!(m.get(&44), Some(&2), "keys[4] retried once then stopped");
            assert_eq!(m.get(&43), Some(&2), "keys[3] retried once then stopped");
            assert_eq!(m.get(&42), Some(&1));
            assert_eq!(m.get(&41), Some(&1));
            assert_eq!(m.get(&40), Some(&1));
        }
        // Remaining 3 keys + recovered keys[5] have sidecars; failed keys[4] & keys[3] store nothing.
        for &k in &[keys[0], keys[1], keys[2], keys[5]] {
            assert!(folder2.ocr_path(k).is_file());
        }
        for &k in &[keys[3], keys[4]] {
            assert!(!folder2.ocr_path(k).exists());
            assert!(!folder2.ocr_busy_path(k).exists());
        }

        // Status texts for unread errors (plural & singular) and Battery Saver pause.
        let mut search = crate::library::search::SearchState {
            enabled: true,
            unread_errors: shared.ocr.unread_errors(),
            ..Default::default()
        };
        assert_eq!(
            search.status_text().as_deref(),
            Some("Text not read for 2 captures")
        );
        search.unread_errors = 1;
        assert_eq!(
            search.status_text().as_deref(),
            Some("Text not read for 1 capture")
        );
        search.battery_saver_paused = true;
        assert_eq!(
            search.status_text().as_deref(),
            Some("Reading text paused (Battery Saver)")
        );

        // Log lines contain stage, HRESULT, and size only (never capture text or ticks).
        // `log::recovered` deduplicates identical messages within 30 s, so the 3 distinct sizes
        // (`45x30`, `44x30`, `43x30`) each appear once.
        let ocr_logs: Vec<&String> = logged_lines
            .iter()
            .filter(|l| l.contains("history ocr: recognition failed"))
            .collect();
        assert_eq!(
            ocr_logs.len(),
            3,
            "expected 3 distinct failing capture sizes"
        );
        for sz in ["size=45x30", "size=44x30", "size=43x30"] {
            assert!(
                ocr_logs
                    .iter()
                    .any(|l| l.contains("stage=recognize hr=0x80004005") && l.contains(sz)),
                "missing recognition failure log line for {sz}: {ocr_logs:?}"
            );
        }
        for line in ocr_logs {
            assert!(!line.contains("RecoveredOk"));
            assert!(!line.contains(&now.to_string()));
        }
    }

    #[test]
    fn damaged_oversized_and_unknown_version_sidecars_requeued_once() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let now = utc_now();

        let k_bad_crc = folder
            .save(
                Key {
                    ticks: now - 30,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let k_oversize = folder
            .save(
                Key {
                    ticks: now - 20,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let k_bad_ver = folder
            .save(
                Key {
                    ticks: now - 10,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();

        // Write invalid sidecars: bad checksum, >2 MiB, unknown format version.
        let mut bad_crc = encode(
            k_bad_crc.ticks,
            &OcrDocument {
                width: 40,
                height: 30,
                partial: false,
                failed: false,
                text: "Old".into(),
                words: vec![],
            },
        )
        .unwrap();
        let last = bad_crc.len() - 1;
        bad_crc[last] ^= 0xff;
        std::fs::write(folder.ocr_path(k_bad_crc), &bad_crc).unwrap();

        let oversize = vec![0u8; screenz_core::ocr::MAX_OCR_FILE_BYTES + 16];
        std::fs::write(folder.ocr_path(k_oversize), &oversize).unwrap();

        let mut bad_ver = encode(
            k_bad_ver.ticks,
            &OcrDocument {
                width: 40,
                height: 30,
                partial: false,
                failed: false,
                text: "OldVer".into(),
                words: vec![],
            },
        )
        .unwrap();
        bad_ver[3] = 99; // unknown version
        std::fs::write(folder.ocr_path(k_bad_ver), &bad_ver).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && calls.load(Ordering::Acquire) < 3 {
            thread::sleep(Duration::from_millis(15));
        }
        thread::sleep(Duration::from_millis(100));
        worker.stop_and_join(&shared, Duration::from_secs(2));

        assert_eq!(calls.load(Ordering::Acquire), 3);
        for k in [k_bad_crc, k_oversize, k_bad_ver] {
            let bytes = folder.read_ocr(k).unwrap().unwrap();
            let doc = decode(k.ticks, k.width, k.height, &bytes).unwrap();
            assert_eq!(doc.text, "FakeToken");
        }

        // Write failure on a damaged sidecar must not loop within one run.
        let k_ro = folder
            .save(
                Key {
                    ticks: now - 5,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let ro_path = folder.ocr_path(k_ro);
        std::fs::write(&ro_path, b"corrupt-readonly").unwrap();
        let mut perms = std::fs::metadata(&ro_path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&ro_path, perms).unwrap();

        let ro_calls = Arc::new(AtomicUsize::new(0));
        let shared2 = Arc::new(Shared::default());
        shared2.ocr.set_enabled(true);
        let w_ro = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared2.clone(),
            Box::new(FakeBackend {
                calls: ro_calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && ro_calls.load(Ordering::Acquire) < 1 {
            thread::sleep(Duration::from_millis(15));
        }
        // Re-enqueue the same key within the same run: must NOT trigger a second read loop.
        shared2.ocr.enqueue(k_ro);
        thread::sleep(Duration::from_millis(150));
        w_ro.stop_and_join(&shared2, Duration::from_secs(2));
        assert_eq!(
            ro_calls.load(Ordering::Acquire),
            1,
            "failed write must not loop within one run"
        );
        let mut perms = std::fs::metadata(&ro_path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&ro_path, perms).unwrap();
    }

    #[test]
    fn unwritable_busy_marker_skips_key_in_run() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let now = utc_now();

        let k_blocked = folder
            .save(
                Key {
                    ticks: now - 10,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let k_ok = folder
            .save(
                Key {
                    ticks: now,
                    width: 40,
                    height: 30,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();

        // Create a directory at `<k_blocked>.ocr.busy` so `write_ocr_busy` fails.
        std::fs::create_dir(folder.ocr_busy_path(k_blocked)).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(FakeBackend {
                calls: calls.clone(),
                delay: Duration::ZERO,
                entered: None,
                step_after_delay: false,
            }),
            OcrBudget::default(),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && !folder.ocr_path(k_ok).is_file() {
            thread::sleep(Duration::from_millis(15));
        }
        thread::sleep(Duration::from_millis(120));
        worker.stop_and_join(&shared, Duration::from_secs(2));

        assert_eq!(
            calls.load(Ordering::Acquire),
            1,
            "only k_ok must be read; k_blocked must be skipped when marker write fails"
        );
        assert!(folder.ocr_path(k_ok).is_file());
        assert!(!folder.ocr_path(k_blocked).exists());
    }

    #[test]
    fn win_ocr_reads_non_multiple_of_4_widths_tile_and_2x() {
        let Some((engine, _mta)) = open_test_engine() else {
            return;
        };
        type SizeCase = (i32, i32, bool, &'static [(&'static str, i32)]);
        let cases: &[SizeCase] = &[
            // Tile path: w % 4 in {1, 2, 3}
            (
                1139,
                5310,
                false,
                &[("Bolometer", 120), ("Pyrometer", 2400), ("Cryostat", 4900)],
            ),
            (
                897,
                6206,
                false,
                &[("Autoclave", 120), ("Cyclotron", 3000), ("Heliostat", 5800)],
            ),
            (
                1095,
                4437,
                false,
                &[("Coelostat", 120), ("Thyristor", 2100), ("Magnetron", 4100)],
            ),
            (1366, 768, false, &[("Planarity", 120)]),
            (1919, 1079, false, &[("Orthotope", 160)]),
            // 2x upscale path: odd widths -> 2*w % 4 == 2
            (1023, 1023, true, &[("Hypercube", 120)]),
            (801, 601, true, &[("Manifolds", 120)]),
            (333, 777, true, &[("Lemniscate", 120)]),
        ];

        for &(w, h, expect_2x, words) in cases {
            assert_eq!(
                should_upscale_2x(w as u32, h as u32, engine.max_dimension()),
                expect_2x,
                "path mismatch for {w}x{h}"
            );
            let sentences: Vec<(i32, String)> = words
                .iter()
                .map(|&(txt, y)| (y, format!("Label {txt} check")))
                .collect();
            let lines: Vec<(i32, i32, i32, &str)> = sentences
                .iter()
                .map(|(y, s)| (24, *y, 30, s.as_str()))
                .collect();
            let img = render_synthetic_lines(w, h, &lines);
            let RecognizeOutcome::Done(doc) = engine
                .recognize_image(&img, OcrBudget::default(), || StepControl::Continue)
                .unwrap_or_else(|e| panic!("OCR failed for {w}x{h}: {e:?}"))
            else {
                panic!("expected Done for {w}x{h}");
            };
            assert!(!doc.failed, "failed flag set for {w}x{h}");
            let norm = normalize_text(&doc.text);
            for &(word, _) in words {
                assert!(
                    SearchQuery::parse(word).matches_normalized(&norm),
                    "planted word {word:?} missing in {w}x{h}: got {norm:?}"
                );
            }
        }
    }

    #[test]
    fn end_to_end_40_synthetic_captures_real_worker_and_search() {
        let Some((_probe, _mta)) = open_test_engine() else {
            return;
        };
        drop(_probe);
        drop(_mta);

        const WORDS: [&str; 40] = [
            "Bolometer",
            "Pyrometer",
            "Cryostat",
            "Autoclave",
            "Klystrons",
            "Cyclotron",
            "Betatrons",
            "Synchrotron",
            "Tokamaks",
            "Heliostat",
            "Coelostat",
            "Siderostat",
            "Rheostats",
            "Varistors",
            "Thyristor",
            "Solenoids",
            "Magnetron",
            "Planarity",
            "Orthotope",
            "Hypercube",
            "Telescope",
            "Simplices",
            "Manifolds",
            "Holonomic",
            "Ergodicity",
            "Stochastic",
            "Anisotropy",
            "Vorticity",
            "Helicity",
            "Chirality",
            "Isotropism",
            "Birefringence",
            "Epicycloid",
            "Hypocycloid",
            "Lemniscate",
            "Isochrone",
            "Geodesics",
            "Loxodrome",
            "Azimuthal",
            "Ephemeris",
        ];

        // Fixed-seed real-like sizes: 4 tall (>4000 px) + 36 mixed, >=25 with w % 4 != 0.
        let mut sizes: Vec<(i32, i32)> =
            vec![(1139, 4205), (897, 4511), (1095, 4317), (1218, 4103)];
        let mut seed: u64 = 0x2026_1228_0330_u64;
        let mut next = || -> u32 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 32) as u32
        };
        for i in 0..36 {
            let mut w = (360 + (next() % 1400)) as i32;
            if i < 24 && w % 4 == 0 {
                w += (i % 3) + 1;
            }
            let h = (260 + (next() % 860)) as i32;
            sizes.push((w, h));
        }
        let non_mod4 = sizes.iter().filter(|&&(w, _)| w % 4 != 0).count();
        let tall_count = sizes.iter().filter(|&&(_, h)| h > 4000).count();
        assert!(
            non_mod4 >= 25,
            "expected >=25 non-mod4 widths, got {non_mod4}"
        );
        assert!(
            tall_count >= 4,
            "expected >=4 tall captures, got {tall_count}"
        );

        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let base_ticks = utc_now() - 1000;
        let mut keys = Vec::with_capacity(40);
        for (i, (&(w, h), &word)) in sizes.iter().zip(WORDS.iter()).enumerate() {
            let y = if h > 4000 { h - 420 } else { 80 };
            let line = format!("Report {word} verified");
            let img = render_synthetic_lines(w, h, &[(24, y, 30, &line)]);
            let key = folder
                .save(
                    Key {
                        ticks: base_ticks + i as u64,
                        width: img.width(),
                        height: img.height(),
                    },
                    &img,
                    &codec,
                    u64::MAX,
                )
                .unwrap();
            keys.push(key);
        }

        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let worker = OcrWorker::spawn(dir.0.clone(), shared.clone()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            let all_written = keys.iter().all(|&k| folder.ocr_path(k).is_file());
            if all_written && shared.ocr.progress() == (0, 0) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        worker.stop_and_join(&shared, Duration::from_secs(3));

        assert_eq!(
            shared.ocr.unread_errors(),
            0,
            "all 40 captures must be read"
        );
        assert_eq!(shared.ocr.progress(), (0, 0));

        let mut search = crate::library::search::SearchState {
            enabled: true,
            all_keys: keys.clone(),
            ..Default::default()
        };
        for &k in &keys {
            let bytes = folder
                .read_ocr(k)
                .unwrap()
                .unwrap_or_else(|| panic!("missing .ocr for {k:?}"));
            let doc = decode(k.ticks, k.width, k.height, &bytes)
                .unwrap_or_else(|| panic!("invalid .ocr for {k:?}"));
            assert!(!doc.failed, "capture {k:?} marked failed");
            assert!(!doc.words.is_empty(), "capture {k:?} has 0 words");
            assert!(search.load_key_text(&folder, k, None));
        }

        for (i, (&k, &word)) in keys.iter().zip(WORDS.iter()).enumerate() {
            search.set_query(word.to_string());
            let hits = search.filtered_keys();
            assert_eq!(
                hits,
                vec![k],
                "capture {i} ({}x{}, word={word}) expected exact match",
                k.width,
                k.height
            );
        }
    }

    #[test]
    fn four_file_and_marker_failures_record_unread_and_log_numbers_only() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{
            DELETE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        };

        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let now = utc_now();

        let save_w = |offset: u64, w: u32| {
            let im = Bgra8Image::new_zeroed(w, 30).unwrap();
            folder
                .save(
                    Key {
                        ticks: now + offset,
                        width: w,
                        height: 30,
                    },
                    &im,
                    &codec,
                    u64::MAX,
                )
                .unwrap()
        };

        // Distinct widths so each stage produces a distinct log message within 30 s.
        let k_marker = save_w(1, 41);
        let k_file = save_w(2, 42);
        let k_sidecar = save_w(3, 43);
        let k_resume = save_w(4, 44);

        // 1. marker: directory at `.ocr.busy` blocks initial marker write.
        std::fs::create_dir(folder.ocr_busy_path(k_marker)).unwrap();
        // 2. file: hold DELETE access with READ|DELETE sharing so `write_ocr_busy` succeeds
        //    (shares READ|DELETE) while `folder.read` (shares READ only) fails with code 32.
        let file_lock = std::fs::OpenOptions::new()
            .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
            .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
            .open(folder.path(k_file, false))
            .unwrap();
        // 3. sidecar: directory at `.ocr` blocks `folder.write_ocr` (`is_file()` is false).
        std::fs::create_dir(folder.ocr_path(k_sidecar)).unwrap();

        // 4. marker_resume: backend triggers pause on k_resume (width 44), waits until marker is
        //    removed on pause, creates a directory at `.ocr.busy`, then releases pause.
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let resume_busy_path = folder.ocr_busy_path(k_resume);
        let shared_bg = shared.clone();

        struct StageFaultBackend {
            shared: Arc<Shared>,
            resume_busy_path: PathBuf,
        }
        impl OcrBackend for StageFaultBackend {
            fn recognize(
                &self,
                image: &Bgra8Image,
                _budget: OcrBudget,
                before_tile: &mut dyn FnMut() -> StepControl,
            ) -> std::result::Result<RecognizeOutcome, OcrError> {
                if image.width() == 44 {
                    self.shared.ocr.begin_capture();
                    let busy_path = self.resume_busy_path.clone();
                    let s = self.shared.clone();
                    let t = thread::spawn(move || {
                        let deadline = Instant::now() + Duration::from_secs(3);
                        while Instant::now() < deadline && busy_path.exists() {
                            thread::sleep(Duration::from_millis(5));
                        }
                        let _ = std::fs::create_dir(&busy_path);
                        s.ocr.end_capture();
                    });
                    let ctrl = before_tile();
                    let _ = t.join();
                    assert_eq!(ctrl, StepControl::Stop);
                    return Ok(RecognizeOutcome::Stopped);
                }
                Ok(RecognizeOutcome::Done(OcrDocument {
                    width: image.width(),
                    height: image.height(),
                    partial: false,
                    failed: false,
                    text: "SecretCaptureWords".into(),
                    words: vec![screenz_core::ocr::OcrWord {
                        x: 1,
                        y: 1,
                        w: 10,
                        h: 10,
                        text_off: 0,
                        text_len: 18,
                    }],
                }))
            }
        }

        let ((), logged_lines) = crate::log::capture_for_test(|| {
            let worker = OcrWorker::spawn_with_backend(
                dir.0.clone(),
                shared.clone(),
                Box::new(StageFaultBackend {
                    shared: shared_bg,
                    resume_busy_path,
                }),
                OcrBudget::default(),
            )
            .unwrap();

            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline
                && (shared.ocr.unread_errors() < 4 || shared.ocr.progress() != (0, 0))
            {
                thread::sleep(Duration::from_millis(15));
            }
            thread::sleep(Duration::from_millis(80));
            worker.stop_and_join(&shared, Duration::from_secs(2));
        });
        drop(file_lock);

        assert_eq!(shared.ocr.unread_errors(), 4);
        assert_eq!(shared.ocr.progress(), (0, 0));
        // None of the 4 failed captures got a sidecar file, so all 4 will retry at next start.
        for k in [k_marker, k_file, k_sidecar, k_resume] {
            assert!(!folder.ocr_path(k).is_file());
        }

        let stage_logs: Vec<&String> = logged_lines
            .iter()
            .filter(|l| l.contains("history ocr: capture not read"))
            .collect();
        for (stage, sz) in [
            ("stage=marker ", "size=41x30"),
            ("stage=file ", "size=42x30"),
            ("stage=sidecar ", "size=43x30"),
            ("stage=marker_resume ", "size=44x30"),
        ] {
            assert!(
                stage_logs
                    .iter()
                    .any(|l| l.contains(stage) && l.contains("code=") && l.contains(sz)),
                "missing failure log for {stage} {sz}: {stage_logs:?}"
            );
        }
        for line in stage_logs {
            assert!(!line.contains("SecretCaptureWords"));
            assert!(!line.contains(&now.to_string()));
        }
    }

    #[test]
    fn backoff_wakes_immediately_on_stop_and_off() {
        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec = Codec::new().unwrap();
        let img = Bgra8Image::new_zeroed(40, 30).unwrap();
        let now = utc_now();
        for i in 0..4u64 {
            folder
                .save(
                    Key {
                        ticks: now + i,
                        width: 40,
                        height: 30,
                    },
                    &img,
                    &codec,
                    u64::MAX,
                )
                .unwrap();
        }

        struct AlwaysErrBackend {
            calls: Arc<AtomicUsize>,
        }
        impl OcrBackend for AlwaysErrBackend {
            fn recognize(
                &self,
                _image: &Bgra8Image,
                _budget: OcrBudget,
                _before_tile: &mut dyn FnMut() -> StepControl,
            ) -> std::result::Result<RecognizeOutcome, OcrError> {
                self.calls.fetch_add(1, Ordering::AcqRel);
                Err(OcrError {
                    stage: OcrStage::Recognize,
                    hr: E_FAIL.0,
                })
            }
        }

        // 1. Wake immediately on stop_and_join during the 2-second backoff (after 3 errors).
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(AlwaysErrBackend {
                calls: calls.clone(),
            }),
            OcrBudget::default(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && calls.load(Ordering::Acquire) < 3 {
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(30)); // now inside 2 s backoff
        let t0 = Instant::now();
        worker.stop_and_join(&shared, Duration::from_secs(2));
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "stop must wake backoff sleep immediately, took {:?}",
            t0.elapsed()
        );

        // 2. Wake immediately on set_enabled(false) (OFF) during the 2-second backoff.
        let shared2 = Arc::new(Shared::default());
        shared2.ocr.set_enabled(true);
        let calls2 = Arc::new(AtomicUsize::new(0));
        let worker2 = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared2.clone(),
            Box::new(AlwaysErrBackend {
                calls: calls2.clone(),
            }),
            OcrBudget::default(),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && calls2.load(Ordering::Acquire) < 3 {
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(30)); // now inside 2 s backoff
        let t1 = Instant::now();
        shared2.ocr.set_enabled(false);
        worker2.stop_and_join(&shared2, Duration::from_secs(2));
        assert!(
            t1.elapsed() < Duration::from_millis(500),
            "OFF must wake backoff sleep immediately, took {:?}",
            t1.elapsed()
        );
    }

    #[test]
    fn t_f_ocr_worker_blocked_in_recognition_never_writes_old_text_and_reindexes_new_picture() {
        use crate::history::{files::Temp, permanent};
        use crate::library::editor::{self, Doc, Mark, Style, Tool};
        use screenz_core::ocr::OcrWord;
        use std::sync::mpsc;

        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec =
            Codec::with_mode(windows::Win32::System::Com::COINIT_APARTMENTTHREADED).unwrap();

        // Build synthetic image with bright red region (R=240, G=10, B=10) at (20..60, 20..60)
        // on a blue background (R=20, G=40, B=200). After blur over (15..65, 15..65), pixel (30,30)
        // loses the bright red R>220 value!
        let mut img = Bgra8Image::new_zeroed(120, 100).unwrap();
        for y in 0..100usize {
            for x in 0..120usize {
                let off = (y * 120 + x) * 4;
                if (20..60).contains(&x) && (20..60).contains(&y) {
                    img.pixels_mut()[off..off + 4].copy_from_slice(&[10, 10, 240, 255]);
                } else {
                    img.pixels_mut()[off..off + 4].copy_from_slice(&[200, 40, 20, 255]);
                }
            }
        }
        let key = folder
            .save(
                Key {
                    ticks: 133_900_000_000_075_001,
                    width: 120,
                    height: 100,
                },
                &img,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let doc = Doc(vec![Mark::new(
            Tool::Blur,
            (10, 10),
            (90, 90),
            Style::default_for(key),
        )]);
        let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img))
            .unwrap()
            .unwrap();

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let calls = Arc::new(AtomicUsize::new(0));

        struct BlockingBackend {
            entered_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
            release_rx: Arc<Mutex<mpsc::Receiver<()>>>,
            calls: Arc<AtomicUsize>,
        }
        impl OcrBackend for BlockingBackend {
            fn recognize(
                &self,
                image: &Bgra8Image,
                _budget: OcrBudget,
                _before_tile: &mut dyn FnMut() -> StepControl,
            ) -> std::result::Result<RecognizeOutcome, OcrError> {
                let n = self.calls.fetch_add(1, Ordering::AcqRel);
                let off = (30 * image.width() as usize + 30) * 4;
                let red = image.pixels()[off + 2];
                if n == 0 {
                    // First call MUST see the unblurred old picture (R == 240) and block until
                    // make_edits_permanent completes on the main test thread!
                    assert!(red > 220, "expected old unblurred pixel, got R={red}");
                    if let Some(tx) = self.entered_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let _ = self
                        .release_rx
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10));
                    return Ok(RecognizeOutcome::Done(OcrDocument {
                        width: image.width(),
                        height: image.height(),
                        partial: false,
                        failed: false,
                        text: "OLD_SECRET_OCR_TOKEN".into(),
                        words: vec![OcrWord {
                            x: 20,
                            y: 20,
                            w: 40,
                            h: 16,
                            text_off: 0,
                            text_len: 20,
                        }],
                    }));
                }
                // Second call (same run!) sees the new blurred picture (R < 220).
                assert!(red < 220, "expected new blurred pixel, got R={red}");
                Ok(RecognizeOutcome::Done(OcrDocument {
                    width: image.width(),
                    height: image.height(),
                    partial: false,
                    failed: false,
                    text: "CLEAN_REDACTED_TEXT".into(),
                    words: vec![OcrWord {
                        x: 20,
                        y: 20,
                        w: 40,
                        h: 16,
                        text_off: 0,
                        text_len: 19,
                    }],
                }))
            }
        }

        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(BlockingBackend {
                entered_tx,
                release_rx,
                calls: calls.clone(),
            }),
            OcrBudget::default(),
        )
        .unwrap();

        // Wait until OCR worker is blocked inside recognition of the OLD picture.
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must enter recognize on old picture");

        // Run same-key permanent edit while worker holds the old bitmap in memory!
        let outcome = permanent::make_edits_permanent(&shared, &folder, key, None).unwrap();
        assert!(matches!(
            outcome,
            permanent::PermanentOutcome::Completed { .. }
        ));

        // Release the blocked OCR worker; it MUST drop OLD_SECRET_OCR_TOKEN and re-read new picture in the same run.
        release_tx.send(()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut final_text = None;
        while Instant::now() < deadline {
            if let Ok(Some(bytes)) = folder.read_ocr(key)
                && let Some(decoded) = decode(key.ticks, key.width, key.height, &bytes)
            {
                assert_ne!(
                    decoded.text, "OLD_SECRET_OCR_TOKEN",
                    "stale OCR from old pixels must NEVER be written to disk"
                );
                if decoded.text == "CLEAN_REDACTED_TEXT" {
                    final_text = Some(decoded.text);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(15));
        }
        worker.stop_and_join(&shared, Duration::from_secs(2));
        assert_eq!(final_text.as_deref(), Some("CLEAN_REDACTED_TEXT"));
        assert!(calls.load(Ordering::Acquire) >= 2);
    }

    #[test]
    fn idle_ocr_worker_indexes_new_picture_and_recovers_after_failed_permanent_job() {
        use crate::history::permanent;
        use crate::library::editor::{self, Doc, Mark, Style, Tool};
        use screenz_core::ocr::OcrWord;
        use std::os::windows::fs::OpenOptionsExt;
        use std::sync::mpsc;

        struct PixelTextBackend;

        impl OcrBackend for PixelTextBackend {
            fn recognize(
                &self,
                image: &Bgra8Image,
                _budget: OcrBudget,
                _before_tile: &mut dyn FnMut() -> StepControl,
            ) -> std::result::Result<RecognizeOutcome, OcrError> {
                let red = image.pixels()[((30 * image.width() + 30) * 4 + 2) as usize];
                let text = if red >= 220 {
                    "ORIG_PICTURE_TEXT"
                } else {
                    "NEW_PERMANENT_TEXT"
                };
                Ok(RecognizeOutcome::Done(OcrDocument {
                    width: image.width(),
                    height: image.height(),
                    partial: false,
                    failed: false,
                    text: text.into(),
                    words: vec![OcrWord {
                        x: 20,
                        y: 20,
                        w: 40,
                        h: 16,
                        text_off: 0,
                        text_len: text.len() as u32,
                    }],
                }))
            }
        }

        let dir = Temp::new();
        let folder = Folder::open(&dir.0).unwrap();
        let codec =
            Codec::with_mode(windows::Win32::System::Com::COINIT_APARTMENTTHREADED).unwrap();
        let shared = Arc::new(Shared::default());
        shared.ocr.set_enabled(true);

        // Start OCR worker on an empty folder so it settles into the idle wait state.
        let worker = OcrWorker::spawn_with_backend(
            dir.0.clone(),
            shared.clone(),
            Box::new(PixelTextBackend),
            OcrBudget::default(),
        )
        .unwrap();

        let make_red_image = || {
            let mut img = Bgra8Image::new_zeroed(160, 120).unwrap();
            for y in 0..120u32 {
                for x in 0..160u32 {
                    let i = ((y * 160 + x) * 4) as usize;
                    let px = if (16..64).contains(&x) && (16..64).contains(&y) {
                        [0, 0, 255, 255]
                    } else {
                        [0, 0, 0, 255]
                    };
                    img.pixels_mut()[i..i + 4].copy_from_slice(&px);
                }
            }
            img
        };

        let wait_for_text = |key: Key, want: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if let Ok(Some(bytes)) = folder.read_ocr(key)
                    && let Some(decoded) = decode(key.ticks, key.width, key.height, &bytes)
                    && decoded.text == want
                {
                    return;
                }
                thread::sleep(Duration::from_millis(15));
            }
            panic!("timed out waiting for OCR text '{want}' on key {key:?}");
        };

        // Part 1: idle OCR worker + permanent edit from grid -> new picture indexed in the same run.
        let img1 = make_red_image();
        let key1 = folder
            .save(
                Key {
                    ticks: 133_900_000_000_981_001,
                    width: 160,
                    height: 120,
                },
                &img1,
                &codec,
                u64::MAX,
            )
            .unwrap();
        shared.ocr.enqueue(key1);
        wait_for_text(key1, "ORIG_PICTURE_TEXT");

        let doc1 = Doc(vec![Mark::new(
            Tool::Blur,
            (0, 0),
            (159, 119),
            Style::default_for(key1),
        )]);
        let _ = editor::save_returning_marks(&folder, key1, &doc1, Some(&img1))
            .unwrap()
            .unwrap();
        let outcome = permanent::make_edits_permanent(&shared, &folder, key1, None).unwrap();
        assert!(matches!(
            outcome,
            permanent::PermanentOutcome::Completed { .. }
        ));
        wait_for_text(key1, "NEW_PERMANENT_TEXT");

        // Part 2: failed permanent job while worker drops key2 -> after failure, key2 is queued and read.
        let img2 = make_red_image();
        let key2 = folder
            .save(
                Key {
                    ticks: 133_900_000_000_981_002,
                    width: 160,
                    height: 120,
                },
                &img2,
                &codec,
                u64::MAX,
            )
            .unwrap();
        let doc2 = Doc(vec![Mark::new(
            Tool::Blur,
            (0, 0),
            (159, 119),
            Style::default_for(key2),
        )]);
        let _ = editor::save_returning_marks(&folder, key2, &doc2, Some(&img2))
            .unwrap()
            .unwrap();
        let lock_orig = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(folder.path(key2, false))
            .unwrap();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let shared_bg = Arc::clone(&shared);
        let folder_bg = Folder::open(&dir.0).unwrap();
        let handle = thread::spawn(move || {
            permanent::set_before_commit_hook(Some(Box::new(move |_, _| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
            })));
            let res = permanent::make_edits_permanent(&shared_bg, &folder_bg, key2, None);
            permanent::set_before_commit_hook(None);
            res
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("permanent job must pause while active");
        assert!(shared.permanent.is_active(key2.ticks));

        // Enqueue key2 while the job is active; the idle OCR worker wakes, pops key2, and drops it.
        shared.ocr.enqueue(key2);
        let drop_deadline = Instant::now() + Duration::from_secs(5);
        while shared
            .ocr
            .queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .priority
            .contains(&key2)
        {
            assert!(Instant::now() < drop_deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!folder.ocr_path(key2).exists());

        // Release permanent job -> commit fails -> guard dropped -> old key2 re-enqueued -> OCR reads key2!
        release_tx.send(()).unwrap();
        assert!(handle.join().unwrap().is_err());
        drop(lock_orig);

        wait_for_text(key2, "ORIG_PICTURE_TEXT");
        worker.stop_and_join(&shared, Duration::from_secs(2));
    }
}

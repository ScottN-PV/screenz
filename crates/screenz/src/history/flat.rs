//! Background flat-PNG materialization for edited History captures.
//!
//! When an editor saves non-empty marks, a coalesced background worker renders the
//! full-size edited PNG in 32-row bands, injects the `szMk` SHA-256 binding chunk before
//! `IDAT`, and atomically commits `<name>.flat.png` only if `.marks` on disk still matches.
//! A separate lowest-priority bounded backfill pass creates missing flat files after startup
//! is idle and whenever History opens, pausing whenever a capture is active.
//!
//! Peak memory note: for the largest permitted capture (`2048x32768`, 256 MiB BGRA),
//! the flat worker temporarily peaks at about 600 MiB working set for about 1.3 s while
//! decoding the source image, rendering in 32-row bands, and WIC-encoding the PNG.

use super::{
    Shared,
    codec::{Codec, Format},
    files::{Folder, Key},
};
use crate::{Result, library::editor, log};
use screenz_core::{
    Bgra8Image,
    history_edits::{
        CaptureDecision, FsHistoryReader, MAX_FLAT_PNG_BYTES, decide_capture, sha256,
        write_png_with_marks_chunk,
    },
};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::{
        Com::COINIT_APARTMENTTHREADED,
        Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            THREAD_PRIORITY_LOWEST, WaitForSingleObject,
        },
    },
};

/// Maximum number of missing/stale flat files materialized in one background backfill pass.
pub const MAX_BACKFILL_PER_PASS: usize = 50;
/// Idle settle delay after startup before background backfill begins scanning History.
pub const BACKFILL_STARTUP_IDLE_DELAY: Duration = Duration::from_secs(3);
/// Maximum time "Copy file path" waits for an in-flight flat render before refusing.
pub const COPY_PATH_WAIT_LIMIT: Duration = Duration::from_secs(2);
/// Cooldown before `View::sync` re-queues a key whose previous flat write failed (unless marks change).
pub const SYNC_FAILURE_COOLDOWN: Duration = Duration::from_secs(30);
/// Brief pause between consecutive backfill items so disk and CPU stay gentle.
const BACKFILL_ITEM_YIELD: Duration = Duration::from_millis(10);
/// Maximum re-render rounds for a single live job when marks change mid-render before re-queuing.
const MAX_LIVE_RERENDER_ROUNDS: usize = 4;
/// Delay before retrying a live job that was re-queued after exhausting its bounded rounds.
const LIVE_REQUEUE_BACKOFF: Duration = Duration::from_millis(150);

struct TempPartGuard(File);
impl Drop for TempPartGuard {
    fn drop(&mut self) {
        Folder::discard_temp_part(&self.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlatWriteOutcome {
    Committed,
    SkippedForLimit {
        staged_len: u64,
        total_at_refusal: u64,
    },
    SkippedStaleOrCancelled,
}

/// Renders `doc` onto the capture `key` in 32-row bands, injects the `szMk` SHA-256 binding
/// chunk for `expected_marks`, and atomically commits `<name>.flat.png` iff `.marks` on disk
/// still matches `expected_marks` under the edit write lock.
#[cfg(test)]
pub fn write_flat_sync(
    folder: &Folder,
    key: Key,
    doc: &editor::Doc,
    expected_marks: &[u8],
    image: Option<&Bgra8Image>,
    codec: &Codec,
) -> Result<bool> {
    Ok(write_flat_sync_checked(
        folder,
        key,
        doc,
        expected_marks,
        image,
        codec,
        None,
        None,
        || false,
    )? == FlatWriteOutcome::Committed)
}

#[allow(clippy::too_many_arguments)]
fn write_flat_sync_checked(
    folder: &Folder,
    key: Key,
    doc: &editor::Doc,
    expected_marks: &[u8],
    image: Option<&Bgra8Image>,
    codec: &Codec,
    backfill_byte_limit: Option<u64>,
    hook_state: Option<&FlatState>,
    is_cancelled: impl Fn() -> bool,
) -> Result<FlatWriteOutcome> {
    if folder.has_session(key) || folder.has_permanent_pending(key.ticks) || is_cancelled() {
        return Ok(FlatWriteOutcome::SkippedStaleOrCancelled);
    }
    if doc.0.is_empty() {
        folder.remove_flat_if_present(key);
        return Ok(FlatWriteOutcome::SkippedStaleOrCancelled);
    }

    let decoded;
    let src = match image {
        Some(img) => img,
        None => {
            decoded = editor::original(codec, folder, key)?;
            &decoded
        }
    };
    let render = editor::render::Render::new(src, doc)?;
    let marks_hash = sha256(expected_marks);

    let (_stage_path, stage_file) = folder.open_temp_part(key)?;
    let mut stage = TempPartGuard(stage_file);
    codec.write_edit(&stage.0, Format::Png, &render)?;
    stage.0.seek(SeekFrom::Start(0))?;

    if let Some(st) = hook_state {
        st.record_and_run_render_hook(key);
    }

    let mut over_limit: Option<(u64, u64)> = None;
    let committed = folder.write_flat_committed(
        key,
        |dest_file| {
            write_png_with_marks_chunk(&mut stage.0, dest_file, &marks_hash)?;
            Ok(())
        },
        |staged_len, rename| {
            editor::with_edit_write_lock(|| {
                if folder.has_session(key)
                    || folder.has_permanent_pending(key.ticks)
                    || is_cancelled()
                {
                    return Ok(false);
                }
                let current = folder.read_marks(key)?;
                if current.as_deref() != Some(expected_marks) {
                    return Ok(false);
                }
                if let Some(limit) = backfill_byte_limit {
                    let existing_flat = std::fs::symlink_metadata(folder.flat_path(key))
                        .map(|m| m.len())
                        .unwrap_or(0);
                    let current_total = folder.total_bytes()?;
                    if current_total
                        .saturating_sub(existing_flat)
                        .saturating_add(staged_len)
                        > limit
                    {
                        over_limit = Some((staged_len, current_total));
                        return Ok(false);
                    }
                }
                rename()?;
                Ok(true)
            })
        },
    )?;

    if committed {
        Ok(FlatWriteOutcome::Committed)
    } else if let Some((staged_len, total_at_refusal)) = over_limit {
        Ok(FlatWriteOutcome::SkippedForLimit {
            staged_len,
            total_at_refusal,
        })
    } else {
        Ok(FlatWriteOutcome::SkippedStaleOrCancelled)
    }
}

fn is_transient_busy(err: &(dyn std::error::Error + 'static)) -> bool {
    let code = err
        .downcast_ref::<std::io::Error>()
        .and_then(|e| e.raw_os_error())
        .or_else(|| {
            err.downcast_ref::<windows::core::Error>()
                .map(|e| e.code().0 & 0xffff)
        });
    matches!(code, Some(5 | 32 | 33))
}

struct LiveFlatJob {
    dir: PathBuf,
    image: Option<Arc<Bgra8Image>>,
    generation: u64,
    not_before: Option<Instant>,
}

struct BackfillRequest {
    dir: PathBuf,
    not_before: Instant,
    remaining: usize,
    byte_limit: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct BackfillRefused {
    marks_hash: [u8; 32],
    staged_len: u64,
    total_at_refusal: u64,
}

#[cfg(test)]
type RenderHook = Arc<dyn Fn(Key, usize) + Send + Sync>;

#[derive(Default)]
struct FlatQueue {
    pending_live: HashMap<Key, LiveFlatJob>,
    in_flight: HashSet<Key>,
    cancel_gen: HashMap<Key, u64>,
    failed_sync: HashMap<Key, (Instant, Option<[u8; 32]>)>,
    backfill_refused: HashMap<Key, BackfillRefused>,
    next_gen: u64,
    backfill: Option<BackfillRequest>,
    backfill_running: bool,
    stop: bool,
    worker: Option<thread::JoinHandle<()>>,
    #[cfg(test)]
    after_render_hook: Option<RenderHook>,
    #[cfg(test)]
    render_attempts: Arc<std::sync::atomic::AtomicUsize>,
}

/// Shared coalescing live-edit and bounded backfill flat-file worker state.
#[derive(Default)]
pub struct FlatState {
    queue: Mutex<FlatQueue>,
    wake: Condvar,
}

impl FlatState {
    fn ensure_worker_locked(shared: &Arc<Shared>, q: &mut FlatQueue) {
        if q.stop || shared.stopping.load(Ordering::Acquire) {
            return;
        }
        if let Some(handle) = q.worker.as_ref()
            && !handle.is_finished()
        {
            return;
        }
        if let Some(old) = q.worker.take() {
            let _ = old.join();
        }
        let state = Arc::clone(shared);
        let policy_inherit = crate::policy::capture_for_worker();
        match thread::Builder::new()
            .name("Screenz flat".into())
            .spawn(move || {
                let _policy_guard = crate::policy::install_for_worker(policy_inherit);
                run_worker(state)
            }) {
            Ok(handle) => q.worker = Some(handle),
            Err(e) => log::recovered(format!("history flat worker spawn: {e}")),
        }
    }

    /// Enqueues or coalesces a key-only live flat-PNG render for `key`.
    /// The worker always reads the current marks on disk under the edit lock, so out-of-order
    /// enqueues can never overwrite newer marks with older state. Never enqueues session keys.
    pub fn enqueue_live(
        &self,
        shared: &Arc<Shared>,
        dir: PathBuf,
        key: Key,
        image: Option<Arc<Bgra8Image>>,
    ) {
        if shared.permanent.is_active(key.ticks)
            || shared
                .session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&key)
        {
            return;
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.stop || shared.stopping.load(Ordering::Acquire) {
            return;
        }
        q.failed_sync.remove(&key);
        q.backfill_refused.remove(&key);
        q.next_gen = q.next_gen.wrapping_add(1);
        let generation = q.next_gen;
        let merged_image = image.or_else(|| {
            q.pending_live
                .get(&key)
                .and_then(|existing| existing.image.clone())
        });
        q.pending_live.insert(
            key,
            LiveFlatJob {
                dir,
                image: merged_image,
                generation,
                not_before: None,
            },
        );
        Self::ensure_worker_locked(shared, &mut q);
        self.wake.notify_all();
    }

    /// Enqueues a missing flat render from `View::sync`, respecting `SYNC_FAILURE_COOLDOWN`
    /// after a prior flat-write failure unless the `.marks` bytes on disk changed.
    pub fn enqueue_from_sync(
        &self,
        shared: &Arc<Shared>,
        folder: &Folder,
        key: Key,
        image: Option<Arc<Bgra8Image>>,
    ) -> bool {
        if shared.permanent.is_active(key.ticks)
            || folder.has_permanent_pending(key.ticks)
            || folder.has_session(key)
            || shared
                .session
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&key)
        {
            return false;
        }
        let failure_entry = {
            let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.stop
                || shared.stopping.load(Ordering::Acquire)
                || q.pending_live.contains_key(&key)
                || q.in_flight.contains(&key)
            {
                return false;
            }
            q.failed_sync.get(&key).copied()
        };
        if let Some((failed_at, failed_hash)) = failure_entry
            && failed_at.elapsed() < SYNC_FAILURE_COOLDOWN
        {
            let current_hash = match folder.read_marks(key) {
                Ok(Some(bytes)) => Some(sha256(&bytes)),
                Ok(None) => None,
                Err(_) => return false,
            };
            if current_hash == failed_hash {
                return false;
            }
        }
        self.enqueue_live(shared, folder.path_root().to_path_buf(), key, image);
        true
    }

    /// Clears any recorded sync-failure cooldown for `key` (for example on Copy file path).
    pub fn clear_failure_cooldown(&self, key: Key) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.failed_sync.remove(&key);
    }

    /// Clears any recorded backfill real-size refusal for `key` (for example when the user opens it).
    pub fn clear_backfill_refusal(&self, key: Key) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.backfill_refused.remove(&key);
    }

    #[cfg(test)]
    fn record_and_run_render_hook(&self, key: Key) {
        let (attempt, hook) = {
            let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            let attempt = q.render_attempts.fetch_add(1, Ordering::AcqRel) + 1;
            (attempt, q.after_render_hook.clone())
        };
        if let Some(h) = hook {
            h(key, attempt);
        }
    }

    #[cfg(not(test))]
    fn record_and_run_render_hook(&self, _key: Key) {}

    #[cfg(test)]
    pub fn set_after_render_hook(&self, hook: Option<RenderHook>) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.after_render_hook = hook;
    }

    #[cfg(test)]
    pub fn render_attempts(&self) -> usize {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.render_attempts.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn expire_failure_cooldown(&self, key: Key) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((failed_at, _)) = q.failed_sync.get_mut(&key) {
            *failed_at = Instant::now() - SYNC_FAILURE_COOLDOWN - Duration::from_secs(1);
        }
    }

    /// Cancels any queued or in-flight live flat render for `key` (for example on delete or reset).
    pub fn cancel_live(&self, key: Key) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.next_gen = q.next_gen.wrapping_add(1);
        let generation = q.next_gen;
        q.cancel_gen.insert(key, generation);
        q.pending_live.remove(&key);
        q.failed_sync.remove(&key);
        q.backfill_refused.remove(&key);
        self.wake.notify_all();
    }

    fn is_cancelled(&self, key: Key, job_gen: u64) -> bool {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.cancel_gen.get(&key).is_some_and(|&cg| cg > job_gen)
    }

    /// Schedules a bounded lowest-priority backfill pass for `dir` after `delay`.
    pub fn request_backfill(&self, shared: &Arc<Shared>, dir: PathBuf, delay: Duration) {
        self.request_backfill_with_limit(shared, dir, delay, MAX_BACKFILL_PER_PASS, None);
    }

    /// Schedules a bounded backfill pass capped at `max_items` files written per pass.
    #[cfg(test)]
    pub fn request_backfill_bounded(
        &self,
        shared: &Arc<Shared>,
        dir: PathBuf,
        delay: Duration,
        max_items: usize,
    ) {
        self.request_backfill_with_limit(shared, dir, delay, max_items, None);
    }

    /// Schedules a bounded backfill pass with an explicit History byte cap override (uses
    /// `confirmed-limits.v1` or default `Limits::default().bytes` when `byte_limit` is `None`).
    pub fn request_backfill_with_limit(
        &self,
        shared: &Arc<Shared>,
        dir: PathBuf,
        delay: Duration,
        max_items: usize,
        byte_limit: Option<u64>,
    ) {
        if max_items == 0 {
            return;
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.stop || shared.stopping.load(Ordering::Acquire) {
            return;
        }
        let not_before = Instant::now() + delay;
        match &mut q.backfill {
            Some(existing) if existing.dir == dir => {
                existing.not_before = existing.not_before.min(not_before);
                existing.remaining = existing.remaining.max(max_items);
                if byte_limit.is_some() {
                    existing.byte_limit = byte_limit;
                }
            }
            slot => {
                *slot = Some(BackfillRequest {
                    dir,
                    not_before,
                    remaining: max_items,
                    byte_limit,
                });
            }
        }
        Self::ensure_worker_locked(shared, &mut q);
        self.wake.notify_all();
    }

    /// Waits up to `timeout` until `key` is no longer queued or rendering on the flat worker.
    pub fn wait_for_key(&self, key: Key, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        while q.pending_live.contains_key(&key) || q.in_flight.contains(&key) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if rem.is_zero() {
                return false;
            }
            let (guard, wait_res) = self
                .wake
                .wait_timeout(q, rem)
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
            if wait_res.timed_out() {
                break;
            }
        }
        !q.pending_live.contains_key(&key) && !q.in_flight.contains(&key)
    }

    /// Returns `true` when `key` is currently queued or rendering on the flat worker.
    pub fn is_busy_for_key(&self, key: Key) -> bool {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.pending_live.contains_key(&key) || q.in_flight.contains(&key)
    }

    /// Waits up to `timeout` until all queued live jobs and backfill passes are idle.
    #[cfg(test)]
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        while !q.pending_live.is_empty()
            || !q.in_flight.is_empty()
            || q.backfill.is_some()
            || q.backfill_running
        {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            if rem.is_zero() {
                return false;
            }
            let (guard, wait_res) = self
                .wake
                .wait_timeout(q, rem)
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
            if wait_res.timed_out() {
                break;
            }
        }
        q.pending_live.is_empty()
            && q.in_flight.is_empty()
            && q.backfill.is_none()
            && !q.backfill_running
    }

    pub fn wake_all(&self) {
        let _q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.notify_all();
    }

    pub fn stop_and_join(&self, timeout: Duration) {
        let handle = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.stop = true;
            q.backfill = None;
            q.worker.take()
        };
        self.wake.notify_all();
        if let Some(handle) = handle {
            use std::os::windows::io::AsRawHandle;
            let ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            if unsafe { WaitForSingleObject(HANDLE(handle.as_raw_handle()), ms) } == WAIT_OBJECT_0 {
                let _ = handle.join();
            }
        }
    }
}

enum LiveJobOutcome {
    Succeeded,
    Failed(Option<[u8; 32]>),
    Requeue,
}

fn run_worker(shared: Arc<Shared>) {
    let codec = match Codec::with_mode(COINIT_APARTMENTTHREADED) {
        Ok(c) => c,
        Err(e) => {
            log::recovered(format!("history flat codec init: {e}"));
            return;
        }
    };

    loop {
        let next_live = {
            let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let key = q
                .pending_live
                .iter()
                .find(|(_, job)| job.not_before.is_none_or(|t| t <= now))
                .map(|(&k, _)| k);
            if let Some(k) = key {
                let job = q.pending_live.remove(&k).unwrap();
                q.in_flight.insert(k);
                Some((k, job))
            } else {
                None
            }
        };

        if let Some((key, mut job)) = next_live {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let outcome = run_live_job(
                &shared,
                &job.dir,
                key,
                job.image.as_deref(),
                job.generation,
                &codec,
            );
            {
                let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.in_flight.remove(&key);
                let cancelled = q
                    .cancel_gen
                    .get(&key)
                    .is_some_and(|&cg| cg > job.generation);
                match outcome {
                    LiveJobOutcome::Succeeded => {
                        q.failed_sync.remove(&key);
                    }
                    LiveJobOutcome::Failed(marks_hash) => {
                        if !cancelled {
                            q.failed_sync.insert(key, (Instant::now(), marks_hash));
                        }
                    }
                    LiveJobOutcome::Requeue => {
                        if !cancelled
                            && !q.stop
                            && !shared.stopping.load(Ordering::Acquire)
                            && !q.pending_live.contains_key(&key)
                        {
                            job.not_before = Some(Instant::now() + LIVE_REQUEUE_BACKOFF);
                            q.pending_live.insert(key, job);
                        }
                    }
                }
            }
            shared.flat.wake.notify_all();
            continue;
        }

        // No live job ready right now: wait for delayed live job, stop, or backfill.
        let backfill_req = {
            let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.stop || shared.stopping.load(Ordering::Acquire) {
                break;
            }
            if let Some(earliest_live) = q
                .pending_live
                .values()
                .filter_map(|job| job.not_before)
                .min()
            {
                let now = Instant::now();
                if now < earliest_live {
                    let wait = earliest_live.saturating_duration_since(now);
                    let _ = shared
                        .flat
                        .wake
                        .wait_timeout(q, wait)
                        .unwrap_or_else(|e| e.into_inner());
                }
                continue;
            }
            if let Some(req) = q.backfill.as_ref() {
                if shared.ocr.is_capture_active() {
                    let _ = shared
                        .flat
                        .wake
                        .wait_timeout(q, Duration::from_millis(100))
                        .unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let now = Instant::now();
                if now < req.not_before {
                    let wait = req.not_before.saturating_duration_since(now);
                    let _ = shared
                        .flat
                        .wake
                        .wait_timeout(q, wait)
                        .unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let req = q.backfill.take().unwrap();
                q.backfill_running = true;
                Some(req)
            } else {
                drop(shared.flat.wake.wait(q).unwrap_or_else(|e| e.into_inner()));
                continue;
            }
        };

        if let Some(req) = backfill_req {
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
            run_backfill_pass(&shared, req, &codec);
            {
                let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
                q.backfill_running = false;
            }
            shared.flat.wake.notify_all();
        }
    }
}

fn run_live_job(
    shared: &Arc<Shared>,
    dir: &Path,
    key: Key,
    image: Option<&Bgra8Image>,
    job_gen: u64,
    codec: &Codec,
) -> LiveJobOutcome {
    let mut folder = match Folder::open(dir) {
        Ok(f) => f,
        Err(e) => {
            log::recovered(format!("history flat open folder: {e}"));
            return LiveJobOutcome::Failed(None);
        }
    };
    folder.session = Arc::clone(&shared.session);
    if folder.has_session(key) {
        return LiveJobOutcome::Succeeded;
    }

    let is_cancelled = || {
        shared.stopping.load(Ordering::Acquire)
            || folder.has_session(key)
            || shared.permanent.is_active(key.ticks)
            || folder.has_permanent_pending(key.ticks)
            || shared.flat.is_cancelled(key, job_gen)
    };

    for _round in 0..MAX_LIVE_RERENDER_ROUNDS {
        if is_cancelled() {
            return LiveJobOutcome::Succeeded;
        }
        // Always read the CURRENT marks on disk under the edit write lock.
        let mut current_marks: Option<Vec<u8>> = None;
        let mut read_ok = false;
        for wait in [15u64, 40, 100, 0] {
            match editor::with_edit_write_lock(|| folder.read_marks(key)) {
                Ok(m) => {
                    current_marks = m;
                    read_ok = true;
                    break;
                }
                Err(e) if wait != 0 && is_transient_busy(e.as_ref()) => {
                    thread::sleep(Duration::from_millis(wait));
                }
                Err(e) => {
                    log::recovered(format!("history flat read marks failed: {e}"));
                    return LiveJobOutcome::Failed(None);
                }
            }
        }
        if !read_ok {
            return LiveJobOutcome::Failed(None);
        }
        let Some(marks_bytes) = current_marks else {
            folder.remove_flat_if_present(key);
            return LiveJobOutcome::Succeeded;
        };
        let marks_hash = sha256(&marks_bytes);
        let Some(loaded) = editor::decode_validated(key, &marks_bytes) else {
            // Damaged or unsupported marks version: do not touch disk.
            return LiveJobOutcome::Failed(Some(marks_hash));
        };
        if loaded.doc.0.is_empty() {
            folder.remove_flat_if_present(key);
            return LiveJobOutcome::Succeeded;
        }

        let mut changed_mid_render = false;
        for wait in [15u64, 40, 100, 0] {
            if is_cancelled() {
                return LiveJobOutcome::Succeeded;
            }
            match write_flat_sync_checked(
                &folder,
                key,
                &loaded.doc,
                &marks_bytes,
                image,
                codec,
                None,
                Some(&shared.flat),
                is_cancelled,
            ) {
                Ok(FlatWriteOutcome::Committed) => return LiveJobOutcome::Succeeded,
                Ok(
                    FlatWriteOutcome::SkippedStaleOrCancelled
                    | FlatWriteOutcome::SkippedForLimit { .. },
                ) => {
                    if is_cancelled() {
                        return LiveJobOutcome::Succeeded;
                    }
                    changed_mid_render = true;
                    break;
                }
                Err(e) if wait != 0 && is_transient_busy(e.as_ref()) => {
                    thread::sleep(Duration::from_millis(wait));
                }
                Err(e) => {
                    // If original capture was removed concurrently, ignore silently.
                    if std::fs::symlink_metadata(folder.path(key, false))
                        .is_err_and(|ioe| ioe.kind() == std::io::ErrorKind::NotFound)
                    {
                        return LiveJobOutcome::Succeeded;
                    }
                    log::recovered(format!("history flat write failed: {e}"));
                    return LiveJobOutcome::Failed(Some(marks_hash));
                }
            }
        }
        if !changed_mid_render {
            return LiveJobOutcome::Failed(Some(marks_hash));
        }
    }
    // Exhausted bounded re-render rounds while marks kept changing: leave key queued with backoff.
    LiveJobOutcome::Requeue
}

fn run_backfill_pass(shared: &Arc<Shared>, req: BackfillRequest, codec: &Codec) {
    let Ok(mut folder) = Folder::open(&req.dir) else {
        return;
    };
    folder.session = Arc::clone(&shared.session);
    let Ok(keys) = folder.scan() else {
        return;
    };
    let policy = crate::policy::current();
    let damaged = shared.config_damaged.load(Ordering::Acquire);
    let user_enabled = req.byte_limit.is_some() || !damaged || policy.history_max_bytes.is_none();
    let base_byte_limit = req
        .byte_limit
        .or_else(|| folder.confirmed().map(|l| l.bytes))
        .unwrap_or_else(|| crate::history::Limits::default().bytes);
    let byte_limit = policy
        .effective_history_limits(user_enabled, u64::MAX, base_byte_limit)
        .bytes;

    let mut processed = 0usize;
    let mut skipped_for_limit = 0usize;
    let mut reader = FsHistoryReader;
    for key in keys {
        if processed >= req.remaining {
            break;
        }
        // Pause during active capture and yield immediately to live editor commits or shutdown.
        loop {
            let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.stop || shared.stopping.load(Ordering::Acquire) {
                return;
            }
            if !q.pending_live.is_empty() {
                let left = req.remaining.saturating_sub(processed);
                if left > 0 {
                    q.backfill = Some(BackfillRequest {
                        dir: req.dir,
                        not_before: Instant::now(),
                        remaining: left,
                        byte_limit: req.byte_limit,
                    });
                }
                return;
            }
            if !shared.ocr.is_capture_active() {
                break;
            }
            let _ = shared
                .flat
                .wake
                .wait_timeout(q, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner());
        }

        if folder.has_session(key)
            || shared.permanent.is_active(key.ticks)
            || folder.has_permanent_pending(key.ticks)
        {
            continue;
        }
        match decide_capture(
            &mut reader,
            folder.path_root(),
            key.core_key(),
            MAX_FLAT_PNG_BYTES,
        ) {
            CaptureDecision::Original
            | CaptureDecision::Flat { .. }
            | CaptureDecision::Refuse(
                screenz_core::history_edits::RefuseReason::PermanentPending,
            ) => {
                continue;
            }
            CaptureDecision::Refuse(_) => {}
        }

        let marks_bytes = match editor::with_edit_write_lock(|| folder.read_marks(key)) {
            Ok(Some(b)) => b,
            _ => continue,
        };
        let marks_hash = sha256(&marks_bytes);
        let Some(loaded) = editor::decode_validated(key, &marks_bytes) else {
            // Damaged or unsupported marks version: skip without modifying anything.
            continue;
        };
        if loaded.doc.0.is_empty() {
            continue;
        }

        // Never let automatic backfill push History over its size limit and cause eviction.
        let estimated_flat = std::fs::symlink_metadata(folder.path(key, false))
            .map(|m| m.len())
            .unwrap_or(0);
        let existing_flat = std::fs::symlink_metadata(folder.flat_path(key))
            .map(|m| m.len())
            .unwrap_or(0);
        let current_total = match folder.total_bytes() {
            Ok(total) => total,
            Err(_) => continue,
        };

        // Do not re-render a key previously discarded by the real-size gate unless its marks
        // changed or History total dropped by more than the refused staged size; still count it
        // against the per-pass item budget.
        let skip_cached_refusal = {
            let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(&entry) = q.backfill_refused.get(&key) {
                if entry.marks_hash != marks_hash
                    || entry.total_at_refusal.saturating_sub(current_total) > entry.staged_len
                {
                    q.backfill_refused.remove(&key);
                    false
                } else {
                    true
                }
            } else {
                false
            }
        };
        if skip_cached_refusal {
            skipped_for_limit += 1;
            processed += 1;
            continue;
        }

        if estimated_flat == 0
            || current_total
                .saturating_sub(existing_flat)
                .saturating_add(estimated_flat)
                > byte_limit
        {
            skipped_for_limit += 1;
            continue;
        }

        let job_gen = {
            let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.pending_live.contains_key(&key) || q.in_flight.contains(&key) {
                continue;
            }
            q.next_gen = q.next_gen.wrapping_add(1);
            let generation = q.next_gen;
            q.in_flight.insert(key);
            generation
        };
        let res = write_flat_sync_checked(
            &folder,
            key,
            &loaded.doc,
            &marks_bytes,
            None,
            codec,
            Some(byte_limit),
            Some(&shared.flat),
            || {
                shared.stopping.load(Ordering::Acquire)
                    || folder.has_session(key)
                    || shared.permanent.is_active(key.ticks)
                    || folder.has_permanent_pending(key.ticks)
                    || shared.flat.is_cancelled(key, job_gen)
            },
        );
        {
            let mut q = shared.flat.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.in_flight.remove(&key);
            match res {
                Ok(FlatWriteOutcome::Committed) => {
                    q.backfill_refused.remove(&key);
                }
                Ok(FlatWriteOutcome::SkippedForLimit {
                    staged_len,
                    total_at_refusal,
                }) => {
                    q.backfill_refused.insert(
                        key,
                        BackfillRefused {
                            marks_hash,
                            staged_len,
                            total_at_refusal,
                        },
                    );
                }
                _ => {}
            }
        }
        shared.flat.wake.notify_all();

        match res {
            Ok(FlatWriteOutcome::Committed) => {
                processed += 1;
                thread::sleep(BACKFILL_ITEM_YIELD);
            }
            Ok(FlatWriteOutcome::SkippedForLimit { .. }) => {
                skipped_for_limit += 1;
                processed += 1;
            }
            Ok(FlatWriteOutcome::SkippedStaleOrCancelled) => {}
            Err(e) => {
                log::recovered(format!("history flat backfill: {e}"));
            }
        }
    }
    if skipped_for_limit > 0 {
        log::recovered(format!(
            "history flat backfill skipped {skipped_for_limit} item(s) to stay within size limit ({byte_limit} bytes)"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{Limits, files::Temp};
    use screenz_core::history_edits::{
        CaptureBytesDecision, RefuseReason, decide_capture_with_bytes,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    fn solid_bgra(w: u32, h: u32, b: u8, g: u8, r: u8) -> Bgra8Image {
        let mut img = Bgra8Image::new_zeroed(w, h).unwrap();
        for px in img.pixels_mut().as_chunks_mut::<4>().0 {
            px[0] = b;
            px[1] = g;
            px[2] = r;
            px[3] = 255;
        }
        img
    }

    fn save_synthetic_capture(folder: &Folder, ticks: u64, img: &Bgra8Image, codec: &Codec) -> Key {
        let key = Key {
            ticks,
            width: img.width(),
            height: img.height(),
        };
        folder.save(key, img, codec, 1 << 30).unwrap()
    }

    fn box_doc(key: Key, color: u8, x1: i32, y1: i32, x2: i32, y2: i32) -> editor::Doc {
        let mut style = editor::Style::default_for(key);
        style.color = color;
        editor::Doc(vec![editor::Mark::new(
            editor::Tool::Box,
            (x1, y1),
            (x2, y2),
            style,
        )])
    }

    #[test]
    fn commit_writes_bound_flat_replaces_without_stale_leak_and_clears_on_reset() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        // Bright green background with a red block at (10..50, 10..50).
        let mut img = solid_bgra(160, 120, 0, 220, 0);
        for y in 10..50 {
            for x in 10..50 {
                let off = (y * 160 + x) * 4;
                img.pixels_mut()[off..off + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let key = save_synthetic_capture(&folder, 133_800_000_000_000_001, &img, &codec);

        let mut reader = FsHistoryReader;
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Original
        );

        // First commit: box mark (color 0) + flat write.
        let doc1 = box_doc(key, 0, 10, 10, 70, 70);
        let marks1 = editor::save_returning_marks(&folder, key, &doc1, Some(&img))?.unwrap();
        assert!(write_flat_sync(
            &folder,
            key,
            &doc1,
            &marks1,
            Some(&img),
            &codec
        )?);
        let hash1 = sha256(&marks1);
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat {
                path: folder.flat_path(key),
                width: 160,
                height: 120,
                marks_sha256: hash1,
            }
        );

        // Second commit removes old flat 1 before committing marks 2:
        // a reader between commits MUST refuse (never return flat 1).
        let doc2 = box_doc(key, 2, 20, 20, 120, 90);
        let marks2 = editor::save_returning_marks(&folder, key, &doc2, Some(&img))?.unwrap();
        assert_ne!(marks1, marks2);
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Refuse(RefuseReason::FlatMissing)
        );

        // Stale flat render from marks1 must NOT overwrite marks2's state (and marks2 already
        // removed the old flat1 file before committing marks2).
        assert!(!folder.flat_path(key).exists());
        assert!(!write_flat_sync(
            &folder,
            key,
            &doc1,
            &marks1,
            Some(&img),
            &codec
        )?);
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Refuse(RefuseReason::FlatMissing)
        );

        // Render flat 2 via the coalescing background FlatState worker.
        let shared = Arc::new(Shared::default());
        shared
            .flat
            .enqueue_live(&shared, temp.0.clone(), key, Some(Arc::new(img.clone())));
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(5)));
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat {
                path: folder.flat_path(key),
                width: 160,
                height: 120,
                marks_sha256: sha256(&marks2),
            }
        );

        // "Remove all edits" (empty document commit) deletes BOTH .marks and .flat.png.
        let cleared =
            editor::save_returning_marks(&folder, key, &editor::Doc::default(), Some(&img))?;
        assert!(cleared.is_none());
        assert!(!folder.marks_path(key).exists());
        assert!(!folder.flat_path(key).exists());
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Original
        );

        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn write_edits_removes_old_flat_before_marks_commit_and_handles_locked_flat() -> Result<()> {
        use std::os::windows::fs::OpenOptionsExt;

        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = solid_bgra(120, 90, 30, 120, 200);
        let key = save_synthetic_capture(&folder, 133_800_000_000_000_005, &img, &codec);
        let mut reader = FsHistoryReader;

        let doc1 = box_doc(key, 1, 5, 5, 40, 40);
        let marks1 = editor::save_returning_marks(&folder, key, &doc1, Some(&img))?.unwrap();
        assert!(write_flat_sync(
            &folder,
            key,
            &doc1,
            &marks1,
            Some(&img),
            &codec
        )?);
        assert!(folder.flat_path(key).is_file());

        // Normal case: committing doc2 removes old flat1 BEFORE new marks2 exist.
        let doc2 = box_doc(key, 2, 10, 10, 80, 60);
        let marks2 = editor::save_returning_marks(&folder, key, &doc2, Some(&img))?.unwrap();
        assert!(
            !folder.flat_path(key).exists(),
            "old flat file must be removed before committing newer marks"
        );
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Refuse(RefuseReason::FlatMissing)
        );

        // Write valid flat2, then hold a reader handle without FILE_SHARE_DELETE on flat2.
        assert!(write_flat_sync(
            &folder,
            key,
            &doc2,
            &marks2,
            Some(&img),
            &codec
        )?);
        let locked_flat = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0)
            .open(folder.flat_path(key))?;

        // Committing doc3 STILL succeeds even though old flat2 cannot be deleted yet, and
        // decide_capture immediately refuses the stale flat2 with FlatHashMismatch.
        let doc3 = box_doc(key, 3, 15, 15, 100, 75);
        let marks3 = editor::save_returning_marks(&folder, key, &doc3, Some(&img))?.unwrap();
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Refuse(RefuseReason::FlatHashMismatch)
        );
        drop(locked_flat);

        // Once unlocked, writing flat3 replaces the old flat cleanly.
        assert!(write_flat_sync(
            &folder,
            key,
            &doc3,
            &marks3,
            Some(&img),
            &codec
        )?);
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat {
                path: folder.flat_path(key),
                width: 120,
                height: 90,
                marks_sha256: sha256(&marks3),
            }
        );
        Ok(())
    }

    #[test]
    fn retention_clean_parts_and_uninstall_purge_handle_flat_files() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = solid_bgra(120, 90, 40, 80, 120);

        let k1 = save_synthetic_capture(&folder, 133_800_000_000_000_010, &img, &codec);
        let k2 = save_synthetic_capture(&folder, 133_800_000_000_000_020, &img, &codec);
        for k in [k1, k2] {
            let doc = box_doc(k, 1, 5, 5, 80, 60);
            let marks = editor::save_returning_marks(&folder, k, &doc, Some(&img))?.unwrap();
            assert!(write_flat_sync(
                &folder,
                k,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);
            assert!(folder.flat_path(k).exists());
        }

        // Forecast must count flat bytes in total size.
        let flat1_len = std::fs::metadata(folder.flat_path(k1))?.len();
        let flat2_len = std::fs::metadata(folder.flat_path(k2))?.len();
        let (totals, _) = folder.forecast(Limits {
            items: 10,
            bytes: 1 << 30,
        })?;
        assert!(totals.bytes > flat1_len + flat2_len);

        // Retaining max 1 item deletes k1 along with k1's .flat.png.
        let pinned = Mutex::new(None);
        folder.retain(
            Limits {
                items: 1,
                bytes: 1 << 30,
            },
            &pinned,
        )?;
        assert!(!folder.path(k1, false).exists());
        assert!(!folder.marks_path(k1).exists());
        assert!(!folder.flat_path(k1).exists());
        assert!(folder.flat_path(k2).exists());

        // Orphan .flat.png and .flat.png.<pid>.<seq>.part are removed by clean_parts.
        let orphan_key = Key {
            ticks: 133_800_000_000_000_099,
            width: 120,
            height: 90,
        };
        let orphan_flat = folder.flat_path(orphan_key);
        let orphan_part = temp.0.join(format!("{}.99999.1.part", orphan_key.flat()));
        std::fs::write(&orphan_flat, b"orphan-flat")?;
        std::fs::write(&orphan_part, b"orphan-part")?;
        folder.clean_parts()?;
        assert!(!orphan_flat.exists());
        assert!(!orphan_part.exists());

        // purge_on_uninstall deletes k2 including its .flat.png so History folder can be removed.
        folder.purge_on_uninstall(&pinned)?;
        assert!(!folder.path(k2, false).exists());
        assert!(!folder.flat_path(k2).exists());
        assert!(!folder.marks_path(k2).exists());
        Ok(())
    }

    #[test]
    fn background_backfill_creates_missing_flat_files_and_stops_at_bound() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = solid_bgra(100, 80, 10, 140, 200);

        let mut keys = Vec::new();
        for i in 0..5u64 {
            let k = save_synthetic_capture(&folder, 133_800_000_000_001_000 + i, &img, &codec);
            let doc = box_doc(k, (i % 5) as u8, 5, 5, 70, 60);
            let _marks = editor::save_returning_marks(&folder, k, &doc, Some(&img))?.unwrap();
            assert!(!folder.flat_path(k).exists());
            keys.push(k);
        }

        let shared = Arc::new(Shared::default());
        shared
            .flat
            .request_backfill_bounded(&shared, temp.0.clone(), Duration::ZERO, 2);
        assert!(shared.flat.wait_until_idle(Duration::from_secs(10)));

        let mut reader = FsHistoryReader;
        let ready_after_pass1 = keys
            .iter()
            .filter(|&&k| {
                matches!(
                    decide_capture(&mut reader, &temp.0, k.core_key(), MAX_FLAT_PNG_BYTES),
                    CaptureDecision::Flat { .. }
                )
            })
            .count();
        assert_eq!(
            ready_after_pass1, 2,
            "bounded backfill pass with max_items=2 must create exactly 2 flat files"
        );

        // A second pass with bound 5 finishes the remaining 3.
        shared
            .flat
            .request_backfill_bounded(&shared, temp.0.clone(), Duration::ZERO, 5);
        assert!(shared.flat.wait_until_idle(Duration::from_secs(10)));
        let ready_after_pass2 = keys
            .iter()
            .filter(|&&k| {
                matches!(
                    decide_capture(&mut reader, &temp.0, k.core_key(), MAX_FLAT_PNG_BYTES),
                    CaptureDecision::Flat { .. }
                )
            })
            .count();
        assert_eq!(ready_after_pass2, 5);

        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn race_200_fast_commits_never_serve_mismatched_or_stale_flat_picture() -> Result<()> {
        use screenz_core::history_edits::{FlatHeaderOutcome, HistoryFileReader, ReadOutcome};

        struct RecordingFsReader {
            inner: FsHistoryReader,
            last_marks: Option<Vec<u8>>,
        }
        impl HistoryFileReader for RecordingFsReader {
            fn read_marks(&mut self, path: &Path) -> ReadOutcome {
                let out = self.inner.read_marks(path);
                self.last_marks = match &out {
                    ReadOutcome::Bytes(b) => Some(b.clone()),
                    _ => None,
                };
                out
            }
            fn inspect_flat(
                &mut self,
                path: &Path,
                expected_dims: (u32, u32),
                max_bytes: u64,
            ) -> FlatHeaderOutcome {
                self.inner.inspect_flat(path, expected_dims, max_bytes)
            }
            fn read_flat_bytes(&mut self, path: &Path, max_bytes: u64) -> ReadOutcome {
                self.inner.read_flat_bytes(path, max_bytes)
            }
            fn read_original_bytes(&mut self, path: &Path, max_bytes: u64) -> ReadOutcome {
                self.inner.read_original_bytes(path, max_bytes)
            }
        }

        let temp = Temp::new();
        let folder = Arc::new(Folder::open(&temp.0)?);
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = Arc::new(solid_bgra(240, 48, 20, 20, 20));
        let key = save_synthetic_capture(&folder, 133_800_000_000_002_000, &img, &codec);

        // Commit #1..#200 encode commit_id uniquely as the left edge x = 10 + commit_id of a Box.
        let make_commit_doc = |commit_id: usize| -> editor::Doc {
            let x = 10 + commit_id as i32;
            editor::Doc(vec![editor::Mark::new(
                editor::Tool::Box,
                (x, 8),
                (x + 12, 36),
                editor::Style { color: 0, width: 0 },
            )])
        };
        let decode_commit_from_png = |dec_codec: &Codec, png: &[u8]| -> Option<usize> {
            let decoded = dec_codec.decode(png, false).ok()?;
            let stride = decoded.stride() as usize;
            let row = &decoded.pixels()[22 * stride..23 * stride];
            for x in 0..decoded.width() as usize {
                let off = x * 4;
                if row[off] != 20 || row[off + 1] != 20 || row[off + 2] != 20 {
                    return x.checked_sub(10);
                }
            }
            None
        };

        let expected_hashes: Arc<Mutex<HashMap<[u8; 32], usize>>> =
            Arc::new(Mutex::new(HashMap::new()));
        // Commit #1 before starting reader so Original is never allowed after the first commit.
        let first_doc = make_commit_doc(1);
        let first_marks = editor::save_returning_marks(&folder, key, &first_doc, None)?.unwrap();
        expected_hashes
            .lock()
            .unwrap()
            .insert(sha256(&first_marks), 1);

        let done = Arc::new(AtomicBool::new(false));
        let flat_reads = Arc::new(AtomicUsize::new(0));
        let refuse_reads = Arc::new(AtomicUsize::new(0));
        let original_reads = Arc::new(AtomicUsize::new(0));
        let mismatches = Arc::new(AtomicUsize::new(0));

        let reader_dir = temp.0.clone();
        let reader_done = Arc::clone(&done);
        let reader_hashes = Arc::clone(&expected_hashes);
        let reader_flat_cnt = Arc::clone(&flat_reads);
        let reader_ref_cnt = Arc::clone(&refuse_reads);
        let reader_orig_cnt = Arc::clone(&original_reads);
        let reader_mismatch = Arc::clone(&mismatches);

        let reader_thread = thread::spawn(move || {
            let reader_codec = Codec::with_mode(COINIT_APARTMENTTHREADED).unwrap();
            let mut r = RecordingFsReader {
                inner: FsHistoryReader,
                last_marks: None,
            };
            while !reader_done.load(Ordering::Acquire) {
                match decide_capture_with_bytes(
                    &mut r,
                    &reader_dir,
                    key.core_key(),
                    MAX_FLAT_PNG_BYTES,
                ) {
                    CaptureBytesDecision::Original { .. } => {
                        reader_orig_cnt.fetch_add(1, Ordering::Relaxed);
                    }
                    CaptureBytesDecision::Refuse(_) => {
                        reader_ref_cnt.fetch_add(1, Ordering::Relaxed);
                    }
                    CaptureBytesDecision::Flat {
                        marks_sha256,
                        png_bytes,
                        ..
                    } => {
                        let second_ok = r
                            .last_marks
                            .as_deref()
                            .is_some_and(|b| sha256(b) == marks_sha256);
                        let expected_commit =
                            reader_hashes.lock().unwrap().get(&marks_sha256).copied();
                        let decoded_commit = decode_commit_from_png(&reader_codec, &png_bytes);
                        if !second_ok
                            || expected_commit.is_none()
                            || decoded_commit != expected_commit
                        {
                            reader_mismatch.fetch_add(1, Ordering::Relaxed);
                        } else {
                            reader_flat_cnt.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        });

        let shared = Arc::new(Shared::default());
        shared
            .flat
            .enqueue_live(&shared, temp.0.clone(), key, Some(Arc::clone(&img)));
        for i in 2..=200usize {
            let doc = make_commit_doc(i);
            // Insert the expected marks hash BEFORE committing to disk so the concurrent reader
            // can never observe a freshly committed flat before its hash is registered.
            let expected_marks = editor::encode_marks(key, &doc, 0)?;
            expected_hashes
                .lock()
                .unwrap()
                .insert(sha256(&expected_marks), i);
            let marks = {
                let mut saved = None;
                for attempt in 0..20 {
                    match editor::save_returning_marks(&folder, key, &doc, None) {
                        Ok(Some(m)) => {
                            saved = Some(m);
                            break;
                        }
                        Err(e) if attempt < 19 && is_transient_busy(e.as_ref()) => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(e) => return Err(e),
                        Ok(None) => return Err("unexpected empty marks".into()),
                    }
                }
                saved.unwrap()
            };
            assert_eq!(marks, expected_marks);
            shared
                .flat
                .enqueue_live(&shared, temp.0.clone(), key, Some(Arc::clone(&img)));
            if i % 25 == 0 {
                let _ = shared.flat.wait_for_key(key, Duration::from_secs(2));
            }
        }
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(10)));
        thread::sleep(Duration::from_millis(25));
        done.store(true, Ordering::Release);
        reader_thread.join().unwrap();

        assert_eq!(
            original_reads.load(Ordering::Relaxed),
            0,
            "reader must never observe Original after the first edit is committed"
        );
        assert_eq!(
            mismatches.load(Ordering::Relaxed),
            0,
            "reader must never observe a hash or marker-pixel mismatch"
        );
        assert!(
            flat_reads.load(Ordering::Relaxed) > 0,
            "reader must have observed valid decoded Flat states during the 200-commit race"
        );

        let final_marks = folder.read_marks(key)?.unwrap();
        let mut r = FsHistoryReader;
        let final_dec =
            decide_capture_with_bytes(&mut r, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES);
        match final_dec {
            CaptureBytesDecision::Flat {
                marks_sha256,
                png_bytes,
                ..
            } => {
                assert_eq!(marks_sha256, sha256(&final_marks));
                assert_eq!(decode_commit_from_png(&codec, &png_bytes), Some(200));
            }
            other => panic!("expected final Flat for commit 200, got {other:?}"),
        }

        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn flat_pixels_match_copy_image_render_pixel_by_pixel_for_all_mark_types_and_multi_band()
    -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;

        // 200x160 image (> 32-row render band = 5 bands) with gradient + bright red block.
        let mut img = Bgra8Image::new_zeroed(200, 160).unwrap();
        let stride = img.stride() as usize;
        for y in 0..160usize {
            for x in 0..200usize {
                let off = y * stride + x * 4;
                let px = if (24..88).contains(&x) && (24..88).contains(&y) {
                    [0, 0, 255, 255]
                } else {
                    [((x * 3) % 255) as u8, ((y * 5) % 255) as u8, 80, 255]
                };
                img.pixels_mut()[off..off + 4].copy_from_slice(&px);
            }
        }
        let key = save_synthetic_capture(&folder, 133_800_000_000_004_000, &img, &codec);
        let style = editor::Style::default_for(key);

        let docs = vec![
            (
                "blur",
                editor::Doc(vec![editor::Mark::new(
                    editor::Tool::Blur,
                    (20, 20),
                    (92, 92),
                    style,
                )]),
            ),
            (
                "crop",
                editor::Doc(vec![editor::Mark::new(
                    editor::Tool::Crop,
                    (16, 12),
                    (155, 139),
                    style,
                )]),
            ),
            (
                "text",
                editor::Doc(vec![editor::Mark {
                    tool: editor::Tool::Text,
                    a: (20, 40),
                    b: (180, 96),
                    style,
                    text: "Label Text".into(),
                }]),
            ),
            (
                "arrow",
                editor::Doc(vec![editor::Mark::new(
                    editor::Tool::Arrow,
                    (10, 10),
                    (185, 145),
                    style,
                )]),
            ),
            (
                "combined_multi_band",
                editor::Doc(vec![
                    editor::Mark::new(editor::Tool::Blur, (24, 24), (88, 88), style),
                    editor::Mark::new(editor::Tool::Arrow, (10, 10), (185, 148), style),
                    editor::Mark {
                        tool: editor::Tool::Text,
                        a: (95, 105),
                        b: (190, 150),
                        style,
                        text: "Band 4-5".into(),
                    },
                ]),
            ),
        ];

        for (label, doc) in docs {
            let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
            assert!(write_flat_sync(
                &folder,
                key,
                &doc,
                &marks,
                Some(&img),
                &codec
            )?);

            // Compute reference "Copy image" pixels via Render::new + Render::row.
            let render = editor::render::Render::new(&img, &doc)?;
            let rw = render.region.w as usize;
            let rh = render.region.h as usize;
            let mut expected = vec![0u8; rw * rh * 4];
            for y in 0..rh {
                render.row(y as u32, &mut expected[y * rw * 4..(y + 1) * rw * 4]);
            }

            let flat_bytes = std::fs::read(folder.flat_path(key))?;
            let decoded = codec.decode(&flat_bytes, false)?;
            assert_eq!(
                (decoded.width() as usize, decoded.height() as usize),
                (rw, rh),
                "{label}: dimensions mismatch"
            );
            assert_eq!(
                decoded.pixels(),
                expected.as_slice(),
                "{label}: flat PNG pixels differ from Copy image Render::new output"
            );
            if (rw, rh) == (img.width() as usize, img.height() as usize) {
                assert_ne!(
                    decoded.pixels(),
                    img.pixels(),
                    "{label}: flat PNG must differ from unedited original pixels"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn recycle_and_restore_all_parts_serves_edited_while_png_only_serves_original() -> Result<()> {
        let temp = Temp::new();
        let bin = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let mut img = solid_bgra(120, 90, 200, 40, 20);
        let stride = img.stride() as usize;
        for y in 20..50usize {
            for x in 20..50usize {
                let off = y * stride + x * 4;
                img.pixels_mut()[off..off + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let key = save_synthetic_capture(&folder, 133_800_000_000_004_100, &img, &codec);
        let doc = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (16, 16),
            (54, 54),
            editor::Style::default_for(key),
        )]);
        let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();
        assert!(write_flat_sync(
            &folder,
            key,
            &doc,
            &marks,
            Some(&img),
            &codec
        )?);

        let parts = [
            folder.path(key, false),
            folder.path(key, true),
            folder.marks_path(key),
            folder.share_path(key),
            folder.ocr_path(key),
            folder.flat_path(key),
        ];

        // Move all existing parts to simulated Recycle Bin.
        let mut moved = Vec::new();
        for p in &parts {
            if p.is_file() {
                let dst = bin.0.join(p.file_name().unwrap());
                std::fs::rename(p, &dst)?;
                moved.push((dst, p.clone()));
            }
        }
        assert!(!folder.path(key, false).exists());
        assert!(!folder.flat_path(key).exists());

        // 1. Restore ALL parts -> edited flat picture is served.
        for (src, dst) in &moved {
            std::fs::rename(src, dst)?;
        }
        let mut reader = FsHistoryReader;
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat {
                path: folder.flat_path(key),
                width: 120,
                height: 90,
                marks_sha256: sha256(&marks),
            }
        );

        // 2. Move all parts to bin again, restore ONLY the original PNG -> Original (no marks,
        //    matching what the GUI displays when only the PNG is restored).
        for (bin_dst, hist_src) in &moved {
            std::fs::rename(hist_src, bin_dst)?;
        }
        let orig_name = folder.path(key, false).file_name().unwrap().to_os_string();
        std::fs::rename(bin.0.join(&orig_name), folder.path(key, false))?;
        assert!(!folder.marks_path(key).exists());
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Original
        );
        Ok(())
    }

    #[test]
    fn key_only_flat_jobs_never_lose_newer_marks_on_out_of_order_enqueue() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = Arc::new(solid_bgra(128, 96, 30, 60, 90));
        let key = save_synthetic_capture(&folder, 133_800_000_000_003_001, &img, &codec);

        let doc1 = box_doc(key, 1, 5, 5, 40, 40);
        let doc2 = box_doc(key, 2, 20, 20, 90, 70);
        let _marks1 = editor::save_returning_marks(&folder, key, &doc1, Some(&img))?.unwrap();
        let marks2 = editor::save_returning_marks(&folder, key, &doc2, Some(&img))?.unwrap();

        // Simulate two out-of-order callers (newer save enqueues first, older preview cache
        // enqueues second). Because jobs carry only the key and read current marks under the
        // edit lock, the worker always materializes flat for marks2 (never stays stuck).
        let shared = Arc::new(Shared::default());
        shared
            .flat
            .enqueue_live(&shared, temp.0.clone(), key, Some(Arc::clone(&img)));
        shared.flat.enqueue_live(&shared, temp.0.clone(), key, None);
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(5)));

        let mut reader = FsHistoryReader;
        assert_eq!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat {
                path: folder.flat_path(key),
                width: 128,
                height: 96,
                marks_sha256: sha256(&marks2),
            }
        );
        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn session_only_capture_edit_never_creates_any_file_in_history_folder() -> Result<()> {
        let temp = Temp::new();
        let shared = Arc::new(Shared::default());
        let mut folder = Folder::open(&temp.0)?;
        folder.session = Arc::clone(&shared.session);

        let key = Key {
            ticks: 133_800_000_000_003_010,
            width: 80,
            height: 60,
        };
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = Arc::new(solid_bgra(80, 60, 10, 50, 90));
        let png_bytes = codec.encode(&img, Format::Png, false)?;
        shared
            .session
            .lock()
            .unwrap()
            .insert(key, crate::history::files::SessionImage::new(png_bytes));

        let stop_poll = Arc::new(AtomicBool::new(false));
        let saw_any_file = Arc::new(AtomicBool::new(false));
        let poll_dir = temp.0.clone();
        let poll_stop = Arc::clone(&stop_poll);
        let poll_saw = Arc::clone(&saw_any_file);
        let poller = thread::spawn(move || {
            while !poll_stop.load(Ordering::Acquire) {
                if let Ok(mut entries) = std::fs::read_dir(&poll_dir)
                    && entries.next().is_some()
                {
                    poll_saw.store(true, Ordering::Release);
                }
                thread::yield_now();
            }
        });

        let doc = box_doc(key, 1, 5, 5, 50, 40);
        let _ = editor::save_returning_marks(&folder, key, &doc, Some(&img))?;
        shared
            .flat
            .enqueue_live(&shared, temp.0.clone(), key, Some(Arc::clone(&img)));
        shared
            .flat
            .request_backfill_bounded(&shared, temp.0.clone(), Duration::ZERO, 5);
        assert!(shared.flat.wait_until_idle(Duration::from_secs(3)));
        thread::sleep(Duration::from_millis(25));

        stop_poll.store(true, Ordering::Release);
        poller.join().unwrap();
        assert!(
            !saw_any_file.load(Ordering::Acquire),
            "session-only edit must never create any file or temp part in the History folder"
        );
        assert_eq!(std::fs::read_dir(&temp.0)?.count(), 0);
        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn backfill_skips_items_over_size_limit_without_evicting_and_live_edit_or_open_still_writes()
    -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = solid_bgra(160, 120, 25, 110, 190);

        let k1 = save_synthetic_capture(&folder, 133_800_000_000_003_100, &img, &codec);
        let k2 = save_synthetic_capture(&folder, 133_800_000_000_003_101, &img, &codec);
        for k in [k1, k2] {
            let doc = box_doc(k, 1, 5, 5, 90, 70);
            let _ = editor::save_returning_marks(&folder, k, &doc, Some(&img))?.unwrap();
        }
        let baseline_total = folder.total_bytes()?;

        // Set size limit to baseline_total + 1 byte so ANY backfill flat write would exceed it.
        let tight_limit = baseline_total + 1;
        let shared = Arc::new(Shared::default());
        shared.flat.request_backfill_with_limit(
            &shared,
            temp.0.clone(),
            Duration::ZERO,
            10,
            Some(tight_limit),
        );
        assert!(shared.flat.wait_until_idle(Duration::from_secs(5)));

        // Both original captures remain intact (zero evictions), and backfill skipped both flats.
        assert!(folder.path(k1, false).is_file());
        assert!(folder.path(k2, false).is_file());
        assert!(!folder.flat_path(k1).exists());
        assert!(!folder.flat_path(k2).exists());

        // Live edit / opening k1 in the editor queues a live flat write that DOES succeed.
        shared
            .flat
            .enqueue_live(&shared, temp.0.clone(), k1, Some(Arc::new(img)));
        assert!(shared.flat.wait_for_key(k1, Duration::from_secs(5)));
        let mut reader = FsHistoryReader;
        assert!(matches!(
            decide_capture(&mut reader, &temp.0, k1.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat { .. }
        ));
        assert!(folder.path(k2, false).is_file());

        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    #[ignore = "synthetic flat-write, peak-memory, and hotkey-to-overlay release measurements run on demand"]
    fn measure_flat_write_and_hotkey_to_overlay() -> Result<()> {
        use screenz_core::summarize;
        use screenz_win::{
            CaptureEngine, EngineConfig, MessagePump, OverlayConfig, OverlayScene, OverlaySurface,
            PumpStatus, QpcClock,
        };
        use windows::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
        };
        use windows::Win32::System::Threading::GetCurrentProcess;

        let proc_mem = || -> (usize, usize, usize) {
            let mut pmc = PROCESS_MEMORY_COUNTERS_EX::default();
            let ok = unsafe {
                K32GetProcessMemoryInfo(
                    GetCurrentProcess(),
                    (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                    std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
                )
            }
            .as_bool();
            if ok {
                (pmc.WorkingSetSize, pmc.PeakWorkingSetSize, pmc.PrivateUsage)
            } else {
                (0, 0, 0)
            }
        };

        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;

        // 1. Flat write time for 1920x1080 capture (5 runs median).
        let img_hd = Arc::new(solid_bgra(1920, 1080, 30, 120, 210));
        let key_hd = save_synthetic_capture(&folder, 133_800_000_000_010_001, &img_hd, &codec);
        let doc_hd = editor::Doc(vec![
            editor::Mark::new(
                editor::Tool::Blur,
                (100, 100),
                (500, 350),
                editor::Style::default_for(key_hd),
            ),
            editor::Mark::new(
                editor::Tool::Arrow,
                (600, 200),
                (1100, 600),
                editor::Style::default_for(key_hd),
            ),
        ]);
        let marks_hd =
            editor::save_returning_marks(&folder, key_hd, &doc_hd, Some(&img_hd))?.unwrap();
        let mut hd_times = Vec::new();
        for _ in 0..5 {
            let t0 = Instant::now();
            assert!(write_flat_sync(
                &folder,
                key_hd,
                &doc_hd,
                &marks_hd,
                Some(&img_hd),
                &codec
            )?);
            hd_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let hd_bytes = std::fs::metadata(folder.flat_path(key_hd))?.len();

        // 2. Flat write time for 1400x20000 scrolling capture (3 runs median).
        let mut img_scroll = Bgra8Image::new_zeroed(1400, 20_000).unwrap();
        for y in 0..20_000usize {
            let band = ((y / 64) % 255) as u8;
            let row = &mut img_scroll.pixels_mut()[y * 1400 * 4..(y + 1) * 1400 * 4];
            for px in row.as_chunks_mut::<4>().0 {
                px[0] = band;
                px[1] = band.wrapping_add(40);
                px[2] = band.wrapping_add(90);
                px[3] = 255;
            }
        }
        let key_scroll = Key {
            ticks: 133_800_000_000_010_002,
            width: 1400,
            height: 20_000,
        };
        let key_scroll = folder.save(key_scroll, &img_scroll, &codec, 1 << 30)?;
        let doc_scroll = editor::Doc(vec![editor::Mark::new(
            editor::Tool::Blur,
            (100, 200),
            (600, 800),
            editor::Style::default_for(key_scroll),
        )]);
        let marks_scroll =
            editor::save_returning_marks(&folder, key_scroll, &doc_scroll, Some(&img_scroll))?
                .unwrap();
        let mut scroll_times = Vec::new();
        for _ in 0..3 {
            let t0 = Instant::now();
            assert!(write_flat_sync(
                &folder,
                key_scroll,
                &doc_scroll,
                &marks_scroll,
                Some(&img_scroll),
                &codec
            )?);
            scroll_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let scroll_bytes = std::fs::metadata(folder.flat_path(key_scroll))?.len();

        // 3. Hotkey-to-overlay time (20 runs each, synthetic offscreen overlay — NO visible window)
        //    baseline vs while the flat worker actively renders 1400x20000 captures.
        let clock = QpcClock::new()?;
        let mut engine = CaptureEngine::new(EngineConfig::default())?;
        let mut pump = MessagePump::new()?;
        let wait_end = Instant::now() + Duration::from_secs(5);
        while !engine.all_displays_ready() {
            assert!(Instant::now() < wait_end);
            assert_ne!(
                pump.step(&mut engine, Duration::from_micros(250))?,
                PumpStatus::Quit
            );
        }
        let display = engine
            .displays()
            .into_iter()
            .find(|d| d.is_primary)
            .ok_or("no primary display")?;
        let overlay = engine.create_overlay(
            &display.device_name,
            OverlayConfig {
                surface: OverlaySurface::Offscreen,
                measure_draw_completion: true,
                ..OverlayConfig::default()
            },
        )?;

        let measure_20 = |engine: &mut CaptureEngine,
                          pump: &mut MessagePump,
                          shared: Option<&Arc<Shared>>|
         -> Result<Vec<f64>> {
            let mut out = Vec::with_capacity(20);
            for n in 0..23 {
                let _pause = shared.map(|s| s.pause_ocr_for_capture());
                let start = clock.now();
                let id = engine.trigger_desktop(&display.device_name)?;
                let dl = Instant::now() + Duration::from_secs(3);
                while !engine.stage_overlay(overlay, id, &OverlayScene::default())? {
                    assert!(Instant::now() < dl);
                    pump.step(engine, Duration::from_micros(250))?;
                }
                while !engine.overlay_draw_completed(overlay)? {
                    assert!(Instant::now() < dl);
                    pump.step(engine, Duration::from_micros(250))?;
                }
                let elapsed = clock.since_ms(start);
                engine.end_capture(id)?;
                if n >= 3 {
                    out.push(elapsed);
                }
            }
            Ok(out)
        };

        let before_overlay = measure_20(&mut engine, &mut pump, None)?;

        // Prepare 8 synthetic 1400x20000 edited captures missing .flat.png and launch worker rendering.
        let bf_temp = Temp::new();
        let bf_folder = Folder::open(&bf_temp.0)?;
        let mut scroll_keys = Vec::new();
        for i in 0..8u64 {
            let k = Key {
                ticks: 133_800_000_000_020_000 + i,
                width: 1400,
                height: 20_000,
            };
            let k = bf_folder.save(k, &img_scroll, &codec, 1 << 30)?;
            let d = editor::Doc(vec![editor::Mark::new(
                editor::Tool::Blur,
                (100, 200),
                (600, 800),
                editor::Style::default_for(k),
            )]);
            let _ = editor::save_returning_marks(&bf_folder, k, &d, Some(&img_scroll))?.unwrap();
            scroll_keys.push(k);
        }
        let bf_shared = Arc::new(Shared::default());
        for &k in &scroll_keys {
            bf_shared
                .flat
                .enqueue_live(&bf_shared, bf_temp.0.clone(), k, None);
        }
        thread::sleep(Duration::from_millis(30));
        let worker_active_during = scroll_keys
            .iter()
            .any(|&k| bf_shared.flat.is_busy_for_key(k));
        let after_overlay = measure_20(&mut engine, &mut pump, Some(&bf_shared))?;
        bf_shared.flat.stop_and_join(Duration::from_secs(5));
        drop(img_scroll);

        // 4. Peak memory of the flat worker for the largest permitted capture (2048x32768 = exact 256 MiB BGRA).
        let max_temp = Temp::new();
        let max_folder = Folder::open(&max_temp.0)?;
        let key_max = {
            let mut img_max = Bgra8Image::new_zeroed(2048, 32_768).unwrap();
            for y in 0..32_768usize {
                let band = ((y / 128) % 255) as u8;
                let row = &mut img_max.pixels_mut()[y * 2048 * 4..(y + 1) * 2048 * 4];
                for px in row.as_chunks_mut::<4>().0 {
                    px[0] = band;
                    px[1] = band.wrapping_add(30);
                    px[2] = band.wrapping_add(60);
                    px[3] = 255;
                }
            }
            let k = Key {
                ticks: 133_800_000_000_030_001,
                width: 2048,
                height: 32_768,
            };
            let k = max_folder.save(k, &img_max, &codec, 1 << 30)?;
            let doc_max = editor::Doc(vec![editor::Mark::new(
                editor::Tool::Blur,
                (100, 100),
                (600, 600),
                editor::Style::default_for(k),
            )]);
            let _ =
                editor::save_returning_marks(&max_folder, k, &doc_max, Some(&img_max))?.unwrap();
            k
        };
        // Original image dropped; worker must decode from disk + render in 32-row bands + encode.
        let (ws_before, _peak_before, priv_before) = proc_mem();
        let max_marks = max_folder.read_marks(key_max)?.unwrap();
        let max_doc = editor::decode_validated(key_max, &max_marks).unwrap().doc;
        let t_max = Instant::now();
        assert!(write_flat_sync(
            &max_folder,
            key_max,
            &max_doc,
            &max_marks,
            None,
            &codec
        )?);
        let max_ms = t_max.elapsed().as_secs_f64() * 1000.0;
        let (ws_after, peak_ws, priv_after) = proc_mem();
        let max_flat_bytes = std::fs::metadata(max_folder.flat_path(key_max))?.len();

        let sb = summarize(&before_overlay).unwrap();
        let sa = summarize(&after_overlay).unwrap();
        println!(
            "FLAT_MEASURE hd_1920x1080_median_ms={:.2} hd_bytes={} scroll_1400x20000_median_ms={:.2} scroll_bytes={}",
            summarize(&hd_times).unwrap().median,
            hd_bytes,
            summarize(&scroll_times).unwrap().median,
            scroll_bytes,
        );
        println!(
            "MAX_CAPTURE_MEASURE elapsed_ms={:.2} flat_bytes={} ws_before_mib={:.1} ws_after_mib={:.1} peak_ws_mib={:.1} priv_before_mib={:.1} priv_after_mib={:.1}",
            max_ms,
            max_flat_bytes,
            ws_before as f64 / (1024.0 * 1024.0),
            ws_after as f64 / (1024.0 * 1024.0),
            peak_ws as f64 / (1024.0 * 1024.0),
            priv_before as f64 / (1024.0 * 1024.0),
            priv_after as f64 / (1024.0 * 1024.0),
        );
        println!(
            "OVERLAY_MEASURE worker_active={} before_median_ms={:.3} before_p95_ms={:.3} after_median_ms={:.3} after_p95_ms={:.3}",
            worker_active_during, sb.median, sb.p95, sa.median, sa.p95
        );
        Ok(())
    }

    #[test]
    #[allow(clippy::permissions_set_readonly_false)]
    fn sync_enqueue_backs_off_after_write_failure_until_marks_change_or_cooldown_cleared()
    -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = Arc::new(solid_bgra(80, 60, 20, 120, 40));
        let key = save_synthetic_capture(&folder, 133_800_000_000_040_001, &img, &codec);
        let doc1 = box_doc(key, 0, 4, 4, 30, 30);
        let _marks1 = editor::save_returning_marks(&folder, key, &doc1, Some(&img))?.unwrap();

        // Create a read-only placeholder at flat_path so every flat write fails deterministically
        // without waiting on transient share retries.
        let flat_path = folder.flat_path(key);
        std::fs::write(&flat_path, b"readonly-blocker")?;
        let mut perms = std::fs::metadata(&flat_path)?.permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&flat_path, perms)?;

        let shared = Arc::new(Shared::default());

        // First sync enqueue runs 1 render attempt, fails on the read-only flat path, and records cooldown.
        assert!(
            shared
                .flat
                .enqueue_from_sync(&shared, &folder, key, Some(Arc::clone(&img)))
        );
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(3)));
        assert_eq!(shared.flat.render_attempts(), 1);

        // 20 repeated sync calls within the 30 s cooldown must NOT re-queue or trigger another render.
        for _ in 0..20 {
            assert!(
                !shared
                    .flat
                    .enqueue_from_sync(&shared, &folder, key, Some(Arc::clone(&img)))
            );
        }
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(1)));
        assert_eq!(shared.flat.render_attempts(), 1);

        // Changing marks bypasses the cooldown immediately.
        let doc2 = box_doc(key, 1, 8, 8, 50, 40);
        // Remove read-only briefly to allow write_edits to remove old flat, then restore read-only
        // so the second render attempt also fails and records a fresh cooldown.
        let mut rw = std::fs::metadata(&flat_path)?.permissions();
        rw.set_readonly(false);
        std::fs::set_permissions(&flat_path, rw)?;
        let _marks2 = editor::save_returning_marks(&folder, key, &doc2, Some(&img))?.unwrap();
        std::fs::write(&flat_path, b"readonly-blocker-2")?;
        let mut ro = std::fs::metadata(&flat_path)?.permissions();
        ro.set_readonly(true);
        std::fs::set_permissions(&flat_path, ro)?;

        assert!(
            shared
                .flat
                .enqueue_from_sync(&shared, &folder, key, Some(Arc::clone(&img)))
        );
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(3)));
        assert_eq!(shared.flat.render_attempts(), 2);

        // Still cooled down for the new marks until 30 s elapses or Copy path clears cooldown.
        assert!(
            !shared
                .flat
                .enqueue_from_sync(&shared, &folder, key, Some(Arc::clone(&img)))
        );

        // Expiring the 30 s cooldown allows retry; clearing read-only lets it succeed.
        let mut rw2 = std::fs::metadata(&flat_path)?.permissions();
        rw2.set_readonly(false);
        std::fs::set_permissions(&flat_path, rw2)?;
        shared.flat.expire_failure_cooldown(key);
        assert!(
            shared
                .flat
                .enqueue_from_sync(&shared, &folder, key, Some(Arc::clone(&img)))
        );
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(3)));
        assert_eq!(shared.flat.render_attempts(), 3);

        let mut reader = FsHistoryReader;
        assert!(matches!(
            decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES),
            CaptureDecision::Flat { .. }
        ));

        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn backfill_real_staged_size_gate_discards_oversize_flat_without_eviction() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;

        // Solid 400x300 capture compresses to a very small original PNG (~1-2 KiB).
        let img = solid_bgra(400, 300, 240, 240, 240);
        let key = save_synthetic_capture(&folder, 133_800_000_000_041_001, &img, &codec);

        // Add varied diagonal arrows and boxes in multiple colors so the rendered flat PNG is
        // substantially larger than the tightly compressed solid original PNG.
        let mut marks_list = Vec::new();
        for i in 0..16i32 {
            marks_list.push(editor::Mark::new(
                editor::Tool::Arrow,
                (10 + (i % 8) * 44, 15 + (i / 8) * 140),
                (55 + (i % 8) * 44, 130 + (i / 8) * 140),
                editor::Style {
                    color: (i % 4) as u8,
                    width: 1,
                },
            ));
        }
        for i in 0..6i32 {
            marks_list.push(editor::Mark::new(
                editor::Tool::Box,
                (16 + i * 56, 25 + (i % 3) * 70),
                (90 + i * 56, 110 + (i % 3) * 70),
                editor::Style {
                    color: ((i + 1) % 4) as u8,
                    width: 1,
                },
            ));
        }
        let doc = editor::Doc(marks_list);
        let marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();

        // Measure the real flat size in a separate scratch folder first so we can choose a
        // byte_limit that the original-size estimate passes, while the real staged flat exceeds it.
        let scratch = Temp::new();
        let scratch_folder = Folder::open(&scratch.0)?;
        let scratch_key =
            save_synthetic_capture(&scratch_folder, 133_800_000_000_041_001, &img, &codec);
        let scratch_marks =
            editor::save_returning_marks(&scratch_folder, scratch_key, &doc, Some(&img))?.unwrap();
        assert!(write_flat_sync(
            &scratch_folder,
            scratch_key,
            &doc,
            &scratch_marks,
            Some(&img),
            &codec
        )?);
        let orig_size = std::fs::metadata(folder.path(key, false))?.len();
        let real_flat_size = std::fs::metadata(scratch_folder.flat_path(scratch_key))?.len();
        assert!(
            real_flat_size > orig_size + 512,
            "test setup requires rendered flat ({real_flat_size} B) > original ({orig_size} B)"
        );

        let initial_total = folder.total_bytes()?;
        // Estimate check passes: initial_total + orig_size <= byte_limit.
        // Real staged-size check fails: initial_total + real_flat_size > byte_limit.
        let byte_limit = initial_total + orig_size + (real_flat_size - orig_size) / 2;
        assert!(initial_total + orig_size <= byte_limit);
        assert!(initial_total + real_flat_size > byte_limit);
        assert_eq!(marks.len(), scratch_marks.len());

        let shared = Arc::new(Shared::default());
        shared.flat.request_backfill_with_limit(
            &shared,
            temp.0.clone(),
            Duration::ZERO,
            10,
            Some(byte_limit),
        );
        assert!(shared.flat.wait_until_idle(Duration::from_secs(10)));
        assert_eq!(shared.flat.render_attempts(), 1);
        assert!(
            !folder.flat_path(key).exists(),
            "oversize backfill flat must be discarded in the commit gate"
        );

        // Second backfill pass with unchanged marks and total must NOT render the discarded item again.
        shared.flat.request_backfill_with_limit(
            &shared,
            temp.0.clone(),
            Duration::ZERO,
            10,
            Some(byte_limit),
        );
        assert!(shared.flat.wait_until_idle(Duration::from_secs(10)));
        assert_eq!(
            shared.flat.render_attempts(),
            1,
            "second backfill pass must skip previously refused item without re-rendering"
        );
        assert!(!folder.flat_path(key).exists());

        // Cached refusal also counts against a pass's item cap (cap = 1 skips a second eligible item).
        let small_key = save_synthetic_capture(
            &folder,
            133_800_000_000_041_000,
            &solid_bgra(40, 40, 10, 10, 10),
            &codec,
        );
        let small_doc = box_doc(small_key, 0, 2, 2, 20, 20);
        let _ = editor::save_returning_marks(&folder, small_key, &small_doc, None)?.unwrap();
        let big_limit = folder.total_bytes()? + real_flat_size * 4;
        shared.flat.request_backfill_with_limit(
            &shared,
            temp.0.clone(),
            Duration::ZERO,
            1,
            Some(big_limit),
        );
        assert!(shared.flat.wait_until_idle(Duration::from_secs(10)));
        assert_eq!(shared.flat.render_attempts(), 1);
        assert!(!folder.flat_path(small_key).exists());

        // Clearing the refusal (as when the user opens the capture) allows backfill to render again.
        shared.flat.clear_backfill_refusal(key);
        shared.flat.request_backfill_with_limit(
            &shared,
            temp.0.clone(),
            Duration::ZERO,
            1,
            Some(big_limit),
        );
        assert!(shared.flat.wait_until_idle(Duration::from_secs(10)));
        assert_eq!(shared.flat.render_attempts(), 2);
        assert!(folder.flat_path(key).is_file());
        shared.flat.stop_and_join(Duration::from_secs(2));

        // Clean up extra capture and verify no orphan .part files remain.
        let _ = std::fs::remove_file(folder.flat_path(key));
        let _ = std::fs::remove_file(folder.path(small_key, false));
        let _ = std::fs::remove_file(folder.path(small_key, true));
        let _ = std::fs::remove_file(folder.marks_path(small_key));
        assert!(folder.path(key, false).is_file());
        assert!(folder.marks_path(key).is_file());
        assert!(folder.total_bytes()? <= byte_limit);
        let part_count = std::fs::read_dir(&temp.0)?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .count();
        assert_eq!(
            part_count, 0,
            "discarded backfill .part file must be removed"
        );
        Ok(())
    }

    #[test]
    fn live_worker_rerenders_when_marks_change_mid_render_and_requeues_without_spinning()
    -> Result<()> {
        let temp = Temp::new();
        let folder = Arc::new(Folder::open(&temp.0)?);
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = Arc::new(solid_bgra(80, 60, 30, 30, 30));
        let key = save_synthetic_capture(&folder, 133_800_000_000_042_001, &img, &codec);

        // Variant 1: hook commits new marks once during render 1 WITHOUT calling enqueue_live.
        // Bounded re-render rounds catch the change and commit a flat bound to doc2.
        let doc1 = box_doc(key, 0, 4, 4, 24, 24);
        let doc2 = box_doc(key, 1, 12, 12, 60, 48);
        let _marks1 = editor::save_returning_marks(&folder, key, &doc1, None)?.unwrap();

        let shared1 = Arc::new(Shared::default());
        let hook_folder1 = Arc::clone(&folder);
        let hook_doc2 = doc2.clone();
        let committed_marks2: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let hook_marks2 = Arc::clone(&committed_marks2);
        shared1
            .flat
            .set_after_render_hook(Some(Arc::new(move |k, attempt| {
                if attempt == 1 {
                    let m = editor::save_returning_marks(&hook_folder1, k, &hook_doc2, None)
                        .unwrap()
                        .unwrap();
                    *hook_marks2.lock().unwrap() = Some(m);
                }
            })));
        shared1
            .flat
            .enqueue_live(&shared1, temp.0.clone(), key, Some(Arc::clone(&img)));
        assert!(shared1.flat.wait_for_key(key, Duration::from_secs(5)));
        assert_eq!(shared1.flat.render_attempts(), 2);

        let marks2 = committed_marks2.lock().unwrap().clone().unwrap();
        let mut reader = FsHistoryReader;
        match decide_capture(&mut reader, &temp.0, key.core_key(), MAX_FLAT_PNG_BYTES) {
            CaptureDecision::Flat { marks_sha256, .. } => {
                assert_eq!(marks_sha256, sha256(&marks2));
            }
            other => panic!("expected Flat bound to mid-render doc2, got {other:?}"),
        }
        shared1.flat.stop_and_join(Duration::from_secs(2));

        // Variant 2: marks change in EVERY round (first 4 rounds). After exhausting
        // MAX_LIVE_RERENDER_ROUNDS the key stays queued with backoff (no hot spin) and then
        // converges cleanly once mutations stop.
        let key2 = save_synthetic_capture(&folder, 133_800_000_000_042_002, &img, &codec);
        let _ = editor::save_returning_marks(&folder, key2, &box_doc(key2, 0, 2, 2, 20, 20), None)?
            .unwrap();

        let shared2 = Arc::new(Shared::default());
        let hook_folder2 = Arc::clone(&folder);
        let (done4_tx, done4_rx) = std::sync::mpsc::channel();
        let done4_tx = Mutex::new(Some(done4_tx));
        let latest_marks: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let hook_latest = Arc::clone(&latest_marks);
        shared2
            .flat
            .set_after_render_hook(Some(Arc::new(move |k, attempt| {
                if attempt <= MAX_LIVE_RERENDER_ROUNDS {
                    let x = 4 + (attempt as i32) * 4;
                    let d = box_doc(k, 2, x, 4, x + 20, 30);
                    let m = editor::save_returning_marks(&hook_folder2, k, &d, None)
                        .unwrap()
                        .unwrap();
                    *hook_latest.lock().unwrap() = Some(m);
                    if attempt == MAX_LIVE_RERENDER_ROUNDS
                        && let Some(tx) = done4_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(());
                    }
                }
            })));
        shared2
            .flat
            .enqueue_live(&shared2, temp.0.clone(), key2, Some(Arc::clone(&img)));
        done4_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker must reach MAX_LIVE_RERENDER_ROUNDS");
        // Give the worker a brief moment to return Requeue and enter the backoff sleep.
        thread::sleep(Duration::from_millis(35));
        assert!(
            shared2.flat.is_busy_for_key(key2),
            "key must remain queued after exhausting bounded re-render rounds"
        );
        assert_eq!(
            shared2.flat.render_attempts(),
            MAX_LIVE_RERENDER_ROUNDS,
            "re-queued key must back off instead of hot-spinning"
        );
        // Once the backoff elapses, round 5 runs with no further mutations and commits cleanly.
        assert!(shared2.flat.wait_for_key(key2, Duration::from_secs(5)));
        assert_eq!(shared2.flat.render_attempts(), MAX_LIVE_RERENDER_ROUNDS + 1);
        let final_m = latest_marks.lock().unwrap().clone().unwrap();
        match decide_capture(&mut reader, &temp.0, key2.core_key(), MAX_FLAT_PNG_BYTES) {
            CaptureDecision::Flat { marks_sha256, .. } => {
                assert_eq!(marks_sha256, sha256(&final_m));
            }
            other => panic!("expected Flat bound to final marks after backoff, got {other:?}"),
        }
        shared2.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn delete_path_cancels_in_flight_flat_render_and_writes_no_flat_file() -> Result<()> {
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;
        let img = Arc::new(solid_bgra(80, 60, 50, 90, 140));
        let key = save_synthetic_capture(&folder, 133_800_000_000_043_001, &img, &codec);
        let doc = box_doc(key, 0, 5, 5, 40, 40);
        let _marks = editor::save_returning_marks(&folder, key, &doc, None)?.unwrap();

        let shared = Arc::new(Shared::default());
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let entered_tx = Mutex::new(Some(entered_tx));
        let release_rx = Mutex::new(release_rx);
        shared
            .flat
            .set_after_render_hook(Some(Arc::new(move |_k, _attempt| {
                if let Some(tx) = entered_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            })));

        shared
            .flat
            .enqueue_live(&shared, temp.0.clone(), key, Some(Arc::clone(&img)));
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("flat worker must enter render hook");

        // Invoke the production delete cancel helper while the render is paused right before commit.
        // Keep the original PNG on disk during the check so we prove cancellation itself (not the
        // missing-original cleanup) prevented the flat file from being written.
        let msg = crate::library::actions::run_delete_with_cancel(&shared, &folder, key, || {
            Ok("Deleted")
        })?;
        assert_eq!(msg, "Deleted");

        release_tx.send(()).unwrap();
        assert!(shared.flat.wait_for_key(key, Duration::from_secs(5)));
        assert!(
            !folder.flat_path(key).exists(),
            "delete cancellation must stop an in-flight flat render from committing .flat.png"
        );
        shared.flat.stop_and_join(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn backfill_respects_policy_history_max_megabytes_effective_limit() -> Result<()> {
        use crate::policy::{PolicyHive, test_support::TestPolicyGuard};

        let guard = TestPolicyGuard::new();
        let temp = Temp::new();
        let folder = Folder::open(&temp.0)?;
        let codec = Codec::with_mode(COINIT_APARTMENTTHREADED)?;

        // Confirmed user limit is 2 GiB (default), while policy caps History at 64 MiB.
        folder.confirm(crate::history::Limits::default())?;

        // Seed 64 MiB of existing captures so History total + flat exceeds the 64 MiB policy cap
        // while remaining well under both the 2 GiB user cap and the 128 MiB policy cap tested below.
        let filler_chunk = vec![0u8; 32 * 1024 * 1024];
        for i in 0..2u64 {
            let fk = Key {
                ticks: 133_800_000_000_055_000 + i,
                width: 16,
                height: 16,
            };
            std::fs::write(folder.path(fk, false), &filler_chunk)?;
        }

        // Seed an edited capture whose original + flat PNG exceeds the remaining 1 MiB headroom
        // under the 64 MiB policy cap (63 MiB + ~2 MiB > 64 MiB), while well under the 2 GiB user cap.
        let mut img = Bgra8Image::new_zeroed(1024, 1024).unwrap();
        for (i, px) in img
            .pixels_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            // Pseudo-random incompressible pattern so original and flat PNG are ~2-3 MiB.
            let v = (i as u32).wrapping_mul(2654435761);
            px[0] = (v >> 24) as u8;
            px[1] = (v >> 16) as u8;
            px[2] = (v >> 8) as u8;
            px[3] = 255;
        }
        let key = save_synthetic_capture(&folder, 133_800_000_000_055_100, &img, &codec);
        let doc = box_doc(key, 0, 20, 20, 200, 200);
        let _marks = editor::save_returning_marks(&folder, key, &doc, Some(&img))?.unwrap();

        // 1. Policy HistoryMaxMegabytes=64 -> effective limit is 64 MiB -> backfill skips flat write.
        guard.set_dword(PolicyHive::Hklm, "HistoryMaxMegabytes", 64);
        let shared = Arc::new(Shared::default());
        shared
            .flat
            .request_backfill_with_limit(&shared, temp.0.clone(), Duration::ZERO, 10, None);
        assert!(shared.flat.wait_until_idle(Duration::from_secs(10)));
        assert!(
            !folder.flat_path(key).exists(),
            "backfill must skip flat write when History total + flat exceeds policy HistoryMaxMegabytes"
        );
        shared.flat.stop_and_join(Duration::from_secs(2));

        // 2. Raise policy to 128 MiB -> effective limit is 128 MiB -> backfill writes the flat file.
        guard.set_dword(PolicyHive::Hklm, "HistoryMaxMegabytes", 128);
        let shared2 = Arc::new(Shared::default());
        shared2.flat.request_backfill_with_limit(
            &shared2,
            temp.0.clone(),
            Duration::ZERO,
            10,
            None,
        );
        assert!(shared2.flat.wait_until_idle(Duration::from_secs(10)));
        assert!(
            folder.flat_path(key).is_file(),
            "backfill must write flat file when within policy HistoryMaxMegabytes"
        );
        shared2.flat.stop_and_join(Duration::from_secs(2));

        // 3. Damaged settings state:
        //    (a) With no policy or an items-only policy, backfill keeps the confirmed/default
        //        byte gate (stale 32 MiB confirmed limit is respected, matching pre-policy behavior).
        let _ = std::fs::remove_file(folder.flat_path(key));
        folder.confirm(Limits {
            items: 100,
            bytes: 32 * 1024 * 1024,
        })?;
        guard.clear_hive(PolicyHive::Hklm);
        let shared_dmg_no_policy = Arc::new(Shared::default());
        shared_dmg_no_policy
            .config_damaged
            .store(true, std::sync::atomic::Ordering::Release);
        shared_dmg_no_policy.flat.request_backfill_with_limit(
            &shared_dmg_no_policy,
            temp.0.clone(),
            Duration::ZERO,
            10,
            None,
        );
        assert!(
            shared_dmg_no_policy
                .flat
                .wait_until_idle(Duration::from_secs(10))
        );
        assert!(
            !folder.flat_path(key).exists(),
            "damaged state with no policy must still respect the confirmed 32 MiB byte gate"
        );
        shared_dmg_no_policy
            .flat
            .stop_and_join(Duration::from_secs(2));

        guard.set_dword(PolicyHive::Hklm, "HistoryMaxItems", 100);
        let shared_dmg_items_only = Arc::new(Shared::default());
        shared_dmg_items_only
            .config_damaged
            .store(true, std::sync::atomic::Ordering::Release);
        shared_dmg_items_only.flat.request_backfill_with_limit(
            &shared_dmg_items_only,
            temp.0.clone(),
            Duration::ZERO,
            10,
            None,
        );
        assert!(
            shared_dmg_items_only
                .flat
                .wait_until_idle(Duration::from_secs(10))
        );
        assert!(
            !folder.flat_path(key).exists(),
            "damaged state with items-only policy must still respect the confirmed 32 MiB byte gate"
        );
        shared_dmg_items_only
            .flat
            .stop_and_join(Duration::from_secs(2));

        //    (b) With a valid HistoryMaxMegabytes policy, the policy byte cap replaces the stale
        //        user cap: 64 MiB blocks backfill, 128 MiB allows it despite stale 32 MiB confirmed cap.
        guard.clear_hive(PolicyHive::Hklm);
        guard.set_dword(PolicyHive::Hklm, "HistoryMaxMegabytes", 64);
        let shared_dmg_blocked = Arc::new(Shared::default());
        shared_dmg_blocked
            .config_damaged
            .store(true, std::sync::atomic::Ordering::Release);
        shared_dmg_blocked.flat.request_backfill_with_limit(
            &shared_dmg_blocked,
            temp.0.clone(),
            Duration::ZERO,
            10,
            None,
        );
        assert!(
            shared_dmg_blocked
                .flat
                .wait_until_idle(Duration::from_secs(10))
        );
        assert!(
            !folder.flat_path(key).exists(),
            "damaged state must still enforce 64 MiB policy byte cap in backfill"
        );
        shared_dmg_blocked
            .flat
            .stop_and_join(Duration::from_secs(2));

        guard.set_dword(PolicyHive::Hklm, "HistoryMaxMegabytes", 128);
        let shared_dmg_allowed = Arc::new(Shared::default());
        shared_dmg_allowed
            .config_damaged
            .store(true, std::sync::atomic::Ordering::Release);
        shared_dmg_allowed.flat.request_backfill_with_limit(
            &shared_dmg_allowed,
            temp.0.clone(),
            Duration::ZERO,
            10,
            None,
        );
        assert!(
            shared_dmg_allowed
                .flat
                .wait_until_idle(Duration::from_secs(10))
        );
        assert!(
            folder.flat_path(key).is_file(),
            "damaged state must ignore stale 32 MiB confirmed user cap and allow backfill under 128 MiB policy"
        );
        shared_dmg_allowed
            .flat
            .stop_and_join(Duration::from_secs(2));
        Ok(())
    }
}

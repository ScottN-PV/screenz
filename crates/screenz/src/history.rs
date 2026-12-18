pub mod codec;
pub mod files;
mod outputs;
mod publication;
mod shutdown;
pub use shutdown::DRAINED;

use crate::{Result, log};
use files::{Folder, Key};
use screenz_core::Bgra8Image;
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering},
        mpsc::{self, Sender},
    },
    thread,
};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

const MAX_BYTES: usize = 256 << 20;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub items: u64,
    pub bytes: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            items: 1000,
            bytes: 2 << 30,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LimitReview {
    #[default]
    None,
    Paused,
    Active(Limits),
}

#[derive(Default)]
pub struct Shared {
    pub session: files::SessionImages,
    pub show: Mutex<Option<Key>>,
    pub deferred: Mutex<Option<Key>>,
    edit_ready: AtomicBool,
    pub tab: AtomicIsize,
    pub file_error: AtomicBool,
    review_limits: Mutex<LimitReview>,
    review_notified: std::sync::Once,
    pub limits_notice: AtomicBool,
    pub pinned: Mutex<Option<Key>>,
    pub window: AtomicIsize,
    pub changed: AtomicBool,
    pub requested: AtomicBool,
    pub stopping: AtomicBool,
    threads: Mutex<Vec<thread::JoinHandle<()>>>,
    pending: AtomicUsize,
    pending_history: AtomicUsize,
    pending_exports: AtomicUsize,
    export_thread: Mutex<Option<thread::JoinHandle<()>>>,
    export_errors: AtomicUsize,
    drain_errors: AtomicUsize,
    blocked: AtomicBool,

    generation: AtomicUsize,
    copy: Mutex<Option<publication::Request>>,
    pick: Mutex<Option<crate::library::picker::PickRequest>>,
    failed: AtomicBool,
    bytes: AtomicUsize,
    scroll_bytes: AtomicUsize,
}

impl Shared {
    fn request_review(&self, review: LimitReview) {
        *self.review_limits.lock().unwrap() = review;
        self.review_notified.call_once(|| {
            self.limits_notice.store(true, Ordering::Release);
            log::record("Retention change deferred. Review limits in Settings > History.");
            let _ = self.post(&self.tab, DRAINED);
        });
    }
    pub fn limit_review(&self) -> LimitReview {
        *self.review_limits.lock().unwrap()
    }
    pub fn request_pick(&self, req: crate::library::picker::PickRequest) -> Result<()> {
        let mut slot = self.pick.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() || self.stopping.load(Ordering::Acquire) {
            return Err("eyedropper busy".into());
        }
        *slot = Some(req);
        if let Err(e) = self.post(&self.tab, windows::Win32::UI::WindowsAndMessaging::WM_NULL) {
            slot.take();
            return Err(e);
        }
        Ok(())
    }
    pub fn take_pick(&self) -> Option<crate::library::picker::PickRequest> {
        self.pick.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
    pub fn clear_review(&self) {
        *self.review_limits.lock().unwrap() = LimitReview::None;
        self.limits_notice.store(false, Ordering::Release);
    }
    pub fn stable_revision(&self) -> Option<usize> {
        let revision = self.capture_number();
        (self.pending.load(Ordering::Acquire) == 0).then_some(revision)
    }
    pub fn setup_busy(&self) -> bool {
        self.pending.load(Ordering::Acquire) > 0
            || self.pending_exports.load(Ordering::Acquire) > 0
            || self.edit_ready.load(Ordering::Acquire)
            || self.window.load(Ordering::Acquire) != 0
            || self
                .threads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|job| !job.is_finished())
    }
    fn reserve(&self, n: usize) -> bool {
        self.bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(n).filter(|v| *v <= MAX_BYTES)
            })
            .is_ok()
    }
    fn reserve_scroll(&self, n: usize) -> bool {
        self.scroll_bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(n)
                    .filter(|v| *v <= screenz_stitch::MAX_BYTES)
            })
            .is_ok()
    }
    fn release(&self, scroll: bool, bytes: usize) {
        let counter = if scroll {
            &self.scroll_bytes
        } else {
            &self.bytes
        };
        counter.fetch_sub(bytes, Ordering::Relaxed);
    }
    fn fail(&self, error: impl std::fmt::Display) {
        self.failed.store(true, Ordering::Release);
        log::record(format!("history save failed: {error}"));
    }
}

enum Image {
    Region(Arc<Bgra8Image>),
    Scroll(Arc<screenz_stitch::Rows>, Option<mpsc::Receiver<()>>),
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum SaveState {
    Off,
    Queued,
    Saved,
    Failed,
}
pub struct Receipt {
    result: mpsc::Receiver<bool>,
    state: SaveState,
}
impl Receipt {
    pub fn state(&mut self) -> SaveState {
        if self.state == SaveState::Queued {
            self.state = match self.result.try_recv() {
                Ok(true) => SaveState::Saved,
                Err(mpsc::TryRecvError::Empty) => SaveState::Queued,
                _ => SaveState::Failed,
            };
        }
        self.state
    }
}
struct Job {
    receipt: Option<Sender<bool>>,
    path_reply: Option<Sender<Option<PathBuf>>>,
    key: Key,
    bytes: usize,
    image: Image,
}
enum Work {
    Capture(Job),
    Configure(outputs::Options, Option<Vec<Key>>),
}
struct Writer {
    tx: Sender<Work>,
    thread: thread::JoinHandle<()>,
}
#[derive(Default, Clone)]
pub struct History {
    writer: Rc<RefCell<Option<Writer>>>,
    pub shared: Arc<Shared>,
    enabled: bool,
    history_error: bool,
    session_only: bool,
    export_file: bool,
    last_ticks: u64,
}
pub fn directory() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("missing local data folder")?)
            .join(crate::identity::NAME)
            .join("history"),
    )
}

impl History {
    pub fn start(config: &crate::config::Config, smoke: bool, maintenance: bool) -> Self {
        let enabled = !smoke && (config.history || config.after.file || config.after.editor);
        let limits = (config.history && config.retention).then_some(config.limits);
        if !enabled {
            let h = Self {
                history_error: !smoke && config.history_error,
                ..Default::default()
            };
            h.shared.failed.store(h.history_error, Ordering::Release);
            return h;
        }
        let history = Self {
            enabled,
            session_only: !config.history,
            export_file: config.after.file,
            history_error: config.history_error,
            ..Default::default()
        };
        history
            .shared
            .failed
            .store(config.history_error, Ordering::Release);
        match directory()
            .and_then(|path| Writer::spawn(path, limits, history.shared.clone(), maintenance))
        {
            Ok(writer) => {
                let _ = writer.tx.send(Work::Configure(config.into(), None));
                *history.writer.borrow_mut() = Some(writer)
            }
            Err(e) => history.shared.fail(e),
        }
        history
    }
    #[cfg(test)]
    pub fn in_temp_folder(dir: &std::path::Path, c: &crate::config::Config) -> Result<Self> {
        let mut h = Self::default();
        let writer = Writer::start(
            dir.to_owned(),
            (c.history && c.retention).then_some(c.limits),
            h.shared.clone(),
        )?;
        h.writer.replace(Some(writer));
        h.configure(c, None)?;
        Ok(h)
    }
    pub fn needs_pixels(&self) -> bool {
        if self.history_error {
            self.shared.failed.store(true, Ordering::Release);
        }
        self.enabled
    }
    pub fn enqueue(&mut self, image: Arc<Bgra8Image>) {
        self.submit(Image::Region(image), None, None);
    }
    pub fn enqueue_with_path(
        &mut self,
        image: Arc<Bgra8Image>,
    ) -> Option<mpsc::Receiver<Option<PathBuf>>> {
        if self.session_only || self.history_error || !self.enabled {
            self.submit(Image::Region(image), None, None);
            return None;
        }
        let (tx, rx) = mpsc::channel();
        if self.submit(Image::Region(image), None, Some(tx)) == SaveState::Queued {
            Some(rx)
        } else {
            None
        }
    }
    pub fn enqueue_scroll(&mut self, image: screenz_stitch::Rows) -> Receipt {
        self.submit_scroll(image, None, None)
    }
    pub fn protect_scroll(&mut self, image: screenz_stitch::Rows) -> (Receipt, Sender<()>) {
        let (guard, wait) = mpsc::channel();
        (self.submit_scroll(image, Some(wait), None), guard)
    }
    pub fn enqueue_scroll_with_path(
        &mut self,
        image: screenz_stitch::Rows,
    ) -> (Receipt, Option<mpsc::Receiver<Option<PathBuf>>>) {
        if self.session_only || self.history_error || !self.enabled {
            return (self.submit_scroll(image, None, None), None);
        }
        let (tx, rx) = mpsc::channel();
        let receipt = self.submit_scroll(image, None, Some(tx));
        let path_rx = (receipt.state == SaveState::Queued).then_some(rx);
        (receipt, path_rx)
    }
    fn submit_scroll(
        &mut self,
        image: screenz_stitch::Rows,
        wait: Option<mpsc::Receiver<()>>,
        path_reply: Option<Sender<Option<PathBuf>>>,
    ) -> Receipt {
        let (tx, result) = mpsc::channel();
        let state = self.submit(Image::Scroll(Arc::new(image), wait), Some(tx), path_reply);
        let state = if self.session_only && state == SaveState::Queued {
            if self.history_error {
                SaveState::Failed
            } else {
                SaveState::Off
            }
        } else {
            state
        };
        Receipt { result, state }
    }
    fn submit(
        &mut self,
        image: Image,
        receipt: Option<Sender<bool>>,
        path_reply: Option<Sender<Option<PathBuf>>>,
    ) -> SaveState {
        if self.history_error {
            self.shared.failed.store(true, Ordering::Release);
        }
        if !self.enabled {
            return if self.history_error {
                SaveState::Failed
            } else {
                SaveState::Off
            };
        }
        let guard = self.writer.borrow();
        let Some(writer) = guard.as_ref() else {
            self.shared.fail("writer unavailable");
            return SaveState::Failed;
        };
        let (width, height, bytes, scroll) = match &image {
            Image::Region(i) => (i.width(), i.height(), i.pixels().len(), false),
            Image::Scroll(i, _) => (
                i.width(),
                i.height() as u32,
                i.height() * i.width() as usize * 4,
                true,
            ),
        };
        let reserved = if scroll {
            self.shared.reserve_scroll(bytes)
        } else {
            self.shared.reserve(bytes)
        };
        if !reserved {
            self.shared.fail("history queue limit");
            return SaveState::Failed;
        }
        self.last_ticks = files::utc_now().max(self.last_ticks + 1);
        let key = Key {
            ticks: self.last_ticks,
            width,
            height,
        };
        self.shared.pending.fetch_add(1, Ordering::AcqRel);
        if !self.session_only {
            self.shared.pending_history.fetch_add(1, Ordering::AcqRel);
        }
        if self.export_file {
            self.shared.pending_exports.fetch_add(1, Ordering::AcqRel);
        }
        if writer
            .tx
            .send(Work::Capture(Job {
                key,
                bytes,
                image,
                receipt,
                path_reply,
            }))
            .is_err()
        {
            self.shared.release(scroll, bytes);
            self.shared.pending.fetch_sub(1, Ordering::AcqRel);
            if !self.session_only {
                self.shared.pending_history.fetch_sub(1, Ordering::AcqRel);
            }
            if self.export_file {
                self.shared.pending_exports.fetch_sub(1, Ordering::AcqRel);
            }
            self.shared.fail("writer stopped");
            return SaveState::Failed;
        }
        drop(guard);
        self.shared.sync_reason(false);
        SaveState::Queued
    }
    pub fn remap_failed(&self) {
        if self.enabled {
            self.shared.fail("could not read back the published image");
        }
    }
    pub fn failed(&self) -> bool {
        self.shared.failed.swap(false, Ordering::AcqRel)
    }
}

impl Writer {
    fn start(
        path: PathBuf,
        limits: impl Into<Option<Limits>>,
        shared: Arc<Shared>,
    ) -> Result<Self> {
        Self::spawn(path, limits.into(), shared, true)
    }
    fn spawn(
        path: PathBuf,
        limits: Option<Limits>,
        shared: Arc<Shared>,
        maintenance: bool,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Work>();
        let thread = thread::Builder::new()
            .name("Screenz history".into())
            .spawn(move || Self::run(path, limits, shared, rx, None, maintenance))?;
        Ok(Self { tx, thread })
    }

    fn run(
        path: PathBuf,
        limits: Option<Limits>,
        shared: Arc<Shared>,
        rx: mpsc::Receiver<Work>,
        mut exports: Option<outputs::Exports>,
        maintenance: bool,
    ) {
        if let Err(e) =
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) }
        {
            log::recovered(format!("history priority: {e}"))
        }
        if shared.stopping.load(Ordering::Acquire) {
            let _ = unsafe {
                SetThreadPriority(
                    GetCurrentThread(),
                    windows::Win32::System::Threading::THREAD_PRIORITY_NORMAL,
                )
            };
        }
        let mut codec = None;
        if maintenance && let Err(e) = Folder::open(&path).and_then(|dir| dir.clean_parts()) {
            log::recovered(format!("history temporary files: {e}"));
        }
        let limits = limits.and_then(|cap| {
            Folder::open(&path)
                .and_then(|dir| dir.startup_limits(cap, &shared, maintenance))
                .unwrap_or_else(|e| {
                    log::recovered(format!("history retention: {e}"));
                    shared.request_review(LimitReview::Paused);
                    None
                })
        });
        let mut options = outputs::Options {
            keep: true,
            limits,
            after: Default::default(),
        };
        for work in rx {
            let job = match work {
                Work::Capture(j) => j,
                Work::Configure(mut next, approved) => {
                    if let Some(cap) = next.limits {
                        if let Some(keys) = approved {
                            let result = (|| -> Result<()> {
                                let dir = Folder::open(&path)?;
                                if dir.forecast(cap)?.1 != keys {
                                    return Err("history changed after confirmation".into());
                                }
                                dir.confirm(cap)?;
                                if !keys.is_empty() {
                                    dir.retain_approved(cap, &shared.pinned, None, Some(&keys))?;
                                    shared.changed.store(true, Ordering::Release);
                                    let _ = shared.post(&shared.window, crate::library::CHANGED);
                                }
                                Ok(())
                            })();
                            if let Err(e) = result {
                                next.limits = None;
                                shared.request_review(LimitReview::Paused);
                                log::recovered(format!("history confirmation: {e}"));
                            }
                        } else {
                            next.limits = options.limits;
                        }
                    }
                    options = next;
                    continue;
                }
            };
            let limits = options.limits;
            // The writer owns the rows before EmptyClipboard can block the capture thread.
            let stalled = matches!(&job.image,Image::Scroll(_,Some(wait)) if matches!(wait.recv_timeout(std::time::Duration::from_secs(2)),Err(mpsc::RecvTimeoutError::Timeout)));
            let mut source = Some(job.image);
            // With History off the export is the only durable copy. Queue it before encoding a preview.
            if !options.keep && options.after.file {
                let copy = match source.as_ref().unwrap() {
                    Image::Scroll(rows, _) => Image::Scroll(rows.clone(), None),
                    Image::Region(image) => Image::Region(image.clone()),
                };
                outputs::Exports::submit(
                    &mut exports,
                    &shared,
                    &options.after,
                    job.key,
                    copy,
                    job.bytes,
                );
            }
            let mut saved_path: Option<PathBuf> = None;
            let result = (|| -> Result<()> {
                if codec.is_none() {
                    codec = Some(codec::Codec::new()?)
                }
                let key = job.key;
                let codec = codec.as_ref().ok_or("codec unavailable")?;
                let image = source.as_ref().ok_or("missing capture")?;
                if !options.keep {
                    if options.after.editor && !shared.stopping.load(Ordering::Acquire) {
                        outputs::transient(&shared, key, image, codec)?;
                        shared.request_editor()?;
                    }
                    return Ok(());
                }
                let folder = Folder::open(&path)?;
                let key = folder.next_key(key)?;
                let limit = limits.map_or(u64::MAX, |l| l.bytes);
                let key = match image {
                    Image::Scroll(rows, _) if options.after.file => {
                        folder.save_scroll(key, rows.as_ref(), codec, limit)?
                    }
                    Image::Scroll(..) => {
                        let Some(Image::Scroll(rows, _)) = source.take() else {
                            return Err("missing scroll".into());
                        };
                        folder.save_scroll(
                            key,
                            Arc::try_unwrap(rows).map_err(|_| "unexpected shared rows")?,
                            codec,
                            limit,
                        )?
                    }
                    Image::Region(image) => folder.save(key, image, codec, limit)?,
                };
                saved_path = Some(folder.path(key, false));
                if let Some(limits) = limits
                    && let Err(e) = folder.retain_except(limits, &shared.pinned, Some(key))
                {
                    log::recovered(format!("history retention: {e}"))
                }
                if options.after.editor {
                    shared.deferred.lock().unwrap().replace(key);
                    shared.request_editor()?;
                }
                shared.changed.store(true, Ordering::Release);
                if let Err(e) = shared.post(&shared.window, crate::library::CHANGED) {
                    log::recovered(format!("history refresh message: {e}"));
                }
                Ok(())
            })();
            if let Some(reply) = job.path_reply {
                let _ = reply.send(if result.is_ok() { saved_path } else { None });
            }
            if stalled {
                let notice = if !options.keep {
                    "Clipboard delayed. History off."
                } else if result.is_ok() {
                    "Clipboard delayed. Scroll saved in history."
                } else {
                    "Clipboard delayed. History save failed."
                };
                log::record(notice);
                if shared.tab.load(Ordering::Acquire) != 0 && crate::safety::on_input_desktop() {
                    shutdown::show_notice(notice);
                }
            }
            shared.release(job.receipt.is_some(), job.bytes);
            if let Some(tx) = job.receipt {
                let _ = tx.send(result.is_ok());
                let _ = shared.post(&shared.tab, DRAINED);
            }
            if let Err(e) = result {
                if options.keep && shared.stopping.load(Ordering::Acquire) {
                    shared.drain_errors.fetch_add(1, Ordering::Relaxed);
                }
                shared.fail(e)
            }
            if options.keep {
                shared.pending_history.fetch_sub(1, Ordering::AcqRel);
                if options.after.file
                    && let Some(image) = source.take()
                {
                    outputs::Exports::submit(
                        &mut exports,
                        &shared,
                        &options.after,
                        job.key,
                        image,
                        job.bytes,
                    );
                }
            }
            shared.finish_job();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setup_launch_does_not_sweep_history() -> Result<()> {
        let dir = files::Temp::new();
        let folder = Folder::open(&dir.0)?;
        for i in 0..3 {
            let key = Key {
                ticks: 133000000000000000 + i,
                width: 10,
                height: 10,
            };
            std::fs::write(folder.path(key, false), b"synthetic")?;
        }
        let cap = Limits { items: 1, bytes: 1 };
        folder.confirm(cap)?;
        let shared = Arc::new(Shared::default());
        let writer = Writer::spawn(dir.0.clone(), Some(cap), shared.clone(), false)?;
        drop(writer.tx);
        writer.thread.join().unwrap();
        assert_eq!(folder.scan()?.len(), 3);
        let record = dir.0.join("confirmed-limits.v1");
        assert!(record.exists());
        folder.clear_limits_on_uninstall()?;
        assert!(!record.exists());
        assert_eq!(folder.scan()?.len(), 3);
        shared.pending_exports.store(1, Ordering::Release);
        assert!(shared.setup_busy());
        Ok(())
    }
    #[test]
    fn unsafe_limit_skips_retention_on_start_and_after_save() {
        let temp = files::Temp::new();
        let folder = Folder::open(&temp.0).unwrap();
        for i in 0..3000 {
            let key = Key {
                ticks: 133000000000000000 + i,
                width: 20,
                height: 20,
            };
            std::fs::File::create(folder.path(key, false)).unwrap();
        }
        let cfg = crate::config::Config::parse("history=on\nhistory_max_items=bad\nedge=Left");
        let shared = Arc::new(Shared::default());
        let mut h = History {
            writer: Rc::new(RefCell::new(Some(
                Writer::start(
                    temp.0.clone(),
                    cfg.retention.then_some(cfg.limits),
                    shared.clone(),
                )
                .unwrap(),
            ))),
            shared,
            enabled: true,
            history_error: false,
            session_only: false,
            export_file: false,
            last_ticks: 0,
        };
        h.enqueue(Arc::new(Bgra8Image::new_zeroed(20, 20).unwrap()));
        h.shutdown();
        assert_eq!(folder.scan().unwrap().len(), 3001);
        let bad = crate::config::Config::parse("history=invalid");
        let mut off = History::start(&bad, false, true);
        assert!(off.failed());
        off.enqueue(Arc::new(Bgra8Image::new_zeroed(1, 1).unwrap()));
        assert!(off.failed());
        assert_eq!(off.shared.pending.load(Ordering::Acquire), 0);
    }
    #[test]
    fn large_scroll_leaves_space_for_a_normal_capture() {
        let s = Shared::default();
        assert!(!s.reserve_scroll(screenz_stitch::MAX_BYTES + 1));
        assert!(s.reserve_scroll(screenz_stitch::MAX_BYTES));
        assert!(s.reserve(MAX_BYTES));
        assert!(!s.reserve(1));
        s.release(true, screenz_stitch::MAX_BYTES);
        assert!(s.reserve_scroll(1));
        assert!(!s.reserve_scroll(screenz_stitch::MAX_BYTES));
    }
    #[test]
    fn interruptions_preserve_verified_rows() {
        let dir = files::Temp::new();
        let mut h = History {
            enabled: true,
            ..Default::default()
        };
        *h.writer.borrow_mut() =
            Some(Writer::start(dir.0.clone(), Limits::default(), h.shared.clone()).unwrap());
        let mut receipts = Vec::new();
        for why in [
            "lost desktop",
            "device removed",
            "display change",
            "quit during scroll",
        ] {
            let mut doc = Bgra8Image::new_zeroed(50, 180).unwrap();
            for (y, row) in doc
                .pixels_mut()
                .as_chunks_mut::<200>()
                .0
                .iter_mut()
                .enumerate()
            {
                row.fill(y as u8);
                row[5] = 9;
            }
            let frame = |pos| doc.crop(screenz_core::Rect::new(0, pos, 50, 120)).unwrap();
            let mut s = screenz_stitch::Stitcher::new(&frame(0)).unwrap();
            assert_eq!(s.push(&frame(60)), screenz_stitch::State::Good);
            let revision = h.shared.capture_number();
            receipts.push(crate::scroll::keep_interrupted(&mut h, s, &why));
            assert_ne!(revision, h.shared.capture_number());
        }
        h.shutdown();
        assert!(receipts.iter_mut().all(|r| r.state() == SaveState::Saved));
        let keys = Folder::open(&dir.0).unwrap().scan().unwrap();
        assert_eq!(keys.len(), 4);
        assert!(keys.iter().all(|key| key.height == 180));
    }
    #[test]
    fn writer_saves_even_if_the_clipboard_guard_never_returns() {
        let dir = files::Temp::new();
        let mut h = History {
            enabled: true,
            ..Default::default()
        };
        *h.writer.borrow_mut() =
            Some(Writer::start(dir.0.clone(), Limits::default(), h.shared.clone()).unwrap());
        let rows = screenz_stitch::Stitcher::new(&Bgra8Image::new_zeroed(42, 80).unwrap())
            .unwrap()
            .into_rows();
        let (mut receipt, blocked) = h.protect_scroll(rows);
        assert_eq!(receipt.state(), SaveState::Queued);
        h.shutdown();
        assert_eq!(receipt.state(), SaveState::Saved);
        assert_eq!(Folder::open(&dir.0).unwrap().scan().unwrap().len(), 1);
        drop(blocked);
    }
    #[test]
    fn scroll_receipt_distinguishes_disabled_failed_and_committed_saves() {
        let rows = || {
            screenz_stitch::Stitcher::new(&Bgra8Image::new_zeroed(42, 80).unwrap())
                .unwrap()
                .into_rows()
        };
        let dir = files::Temp::new();
        let mut h = History::default();
        assert_eq!(h.enqueue_scroll(rows()).state(), SaveState::Off);
        h.enabled = true;
        assert_eq!(h.enqueue_scroll(rows()).state(), SaveState::Failed);
        for (bytes, expect) in [(1, SaveState::Failed), (100000, SaveState::Saved)] {
            let mut h = History {
                enabled: true,
                ..Default::default()
            };
            *h.writer.borrow_mut() = Some(
                Writer::start(dir.0.clone(), Limits { items: 3, bytes }, h.shared.clone()).unwrap(),
            );
            let mut receipt = h.enqueue_scroll(rows());
            h.shutdown();
            assert_eq!(receipt.state(), expect);
            assert_eq!(h.shared.scroll_bytes.load(Ordering::Relaxed), 0);
        }
    }
    #[test]
    fn scroll_strips_publish_as_one_opaque_png_and_preview() {
        let d = files::Temp::new();
        let f = Folder::open(&d.0).unwrap();
        let codec = codec::Codec::new().unwrap();
        let key = Key {
            ticks: 133000000000000000,
            width: 517,
            height: 333,
        };
        let mut image = Bgra8Image::new_zeroed(key.width, key.height).unwrap();
        for (i, p) in image
            .pixels_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            *p = [(i >> 4) as u8, (i >> 8) as u8, 43, 0];
        }
        let rows = || screenz_stitch::Stitcher::new(&image).unwrap().into_rows();
        assert!(f.save_scroll(key, rows(), &codec, 1).is_err());
        assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 0);
        f.save_scroll(key, rows(), &codec, u64::MAX).unwrap();
        let decoded = codec.decode(&f.read(key, false).unwrap(), false).unwrap();
        for p in image.pixels_mut().as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
        assert!(decoded.pixels() == image.pixels());
        let thumb = codec.decode(&f.read(key, true).unwrap(), true).unwrap();
        assert_eq!((thumb.width(), thumb.height()), (447, 288));
        assert!(
            thumb
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[2..] == [43, 255])
        );
    }

    #[test]
    fn tall_capture_round_trip() {
        let d = files::Temp::new();
        let f = Folder::open(&d.0).unwrap();
        let codec = codec::Codec::new().unwrap();
        let key = Key {
            ticks: 133000000000000000,
            width: 16,
            height: 60000,
        };
        let image = Bgra8Image::new_zeroed(16, 60000).unwrap();
        f.save(key, &image, &codec, u64::MAX).unwrap();
        assert_eq!(f.scan().unwrap(), [key]);
        assert_eq!(
            codec
                .decode(&f.read(key, false).unwrap(), false)
                .unwrap()
                .height(),
            60000
        );
    }
    #[test]
    fn byte_limit_includes_work_in_progress() {
        let s = Shared::default();
        assert!(s.reserve(MAX_BYTES - 1));
        assert!(!s.reserve(2));
        assert!(s.reserve(1));
        assert!(!s.reserve(usize::MAX));
    }
    #[test]
    fn rejected_saves_notify_the_tab_and_the_next_save_succeeds() {
        let dir = files::Temp::new();
        let shared = Arc::new(Shared::default());
        let mut h = History {
            writer: Rc::new(RefCell::new(Some(
                Writer::start(
                    dir.0.clone(),
                    Limits {
                        items: 3,
                        bytes: 1024,
                    },
                    shared.clone(),
                )
                .unwrap(),
            ))),
            shared,
            enabled: true,
            history_error: false,
            session_only: false,
            export_file: false,
            last_ticks: 0,
        };
        let small = Arc::new(Bgra8Image::new_zeroed(1, 1).unwrap());
        assert!(h.shared.reserve(MAX_BYTES));
        h.enqueue(small.clone());
        assert!(h.failed());
        assert!(!h.failed());
        h.shared.bytes.store(0, Ordering::Relaxed);
        let mut large = Bgra8Image::new_zeroed(400, 300).unwrap();
        for (i, p) in large.pixels_mut().iter_mut().enumerate() {
            *p = (i.wrapping_mul(i >> 8) >> 3) as u8;
        }
        h.enqueue(Arc::new(large));
        h.enqueue(small);
        h.shutdown();
        assert!(h.failed());
        let keys = Folder::open(&dir.0).unwrap().scan().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].width, 1);
    }

    #[test]
    fn end_session_drains_before_window_procedure_returns() {
        use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
        let _status = crate::update::set_status_for_test(Default::default());
        let tab = crate::tab::Tab::new(
            screenz_win::QpcClock::new().unwrap(),
            Default::default(),
            true,
        )
        .unwrap();
        let dir = files::Temp::new();
        let mut h = History {
            enabled: true,
            ..Default::default()
        };
        *h.writer.borrow_mut() =
            Some(Writer::start(dir.0.clone(), Limits::default(), h.shared.clone()).unwrap());
        tab.attach_history(h.clone());
        let send = |msg, wp| unsafe { SendMessageW(tab.hwnd, msg, Some(WPARAM(wp)), None) };
        h.enqueue(Arc::new(Bgra8Image::new_zeroed(30, 30).unwrap()));
        *tab.live().borrow_mut() =
            screenz_stitch::Stitcher::new(&Bgra8Image::new_zeroed(38, 81).unwrap());
        assert_eq!(send(WM_QUERYENDSESSION, 0).0, 1);
        send(WM_ENDSESSION, 0);
        assert!(!h.shared.stopping.load(Ordering::Acquire));
        send(WM_ENDSESSION, 1);
        assert!(h.shared.stopping.load(Ordering::Acquire));
        assert!(!h.shared.blocked.load(Ordering::Acquire));
        assert_eq!(h.shared.pending.load(Ordering::Acquire), 0);
        assert_eq!(Folder::open(&dir.0).unwrap().scan().unwrap().len(), 2);
        assert!(tab.live().borrow().is_none());
    }
    #[test]
    fn shutdown_drains_queue_and_preserves_shared_pixels() {
        let dir = files::Temp::new();
        let shared = Arc::new(Shared::default());
        let mut h = History {
            writer: Rc::new(RefCell::new(Some(
                Writer::start(dir.0.clone(), Limits::default(), shared.clone()).unwrap(),
            ))),
            shared,
            enabled: true,
            history_error: false,
            session_only: false,
            export_file: false,
            last_ticks: 0,
        };
        let image = Arc::new(Bgra8Image::new_zeroed(41, 25).unwrap());
        for _ in 0..3 {
            h.enqueue(image.clone())
        }
        h.shutdown();
        assert!(!h.failed());
        assert_eq!(h.shared.bytes.load(Ordering::Relaxed), 0);
        let folder = Folder::open(&dir.0).unwrap();
        let keys = folder.scan().unwrap();
        assert_eq!(keys.len(), 3);
        for key in keys {
            for thumb in [true, false] {
                assert!(folder.read(key, thumb).unwrap().starts_with(b"\x89PNG"));
            }
        }
    }
    #[test]
    fn enqueue_with_path_returns_existing_history_file_only_when_history_is_on() {
        let dir = files::Temp::new();
        let mut on = crate::config::Config::default();
        on.after.copy_path = true;
        let mut h = History::in_temp_folder(&dir.0, &on).unwrap();
        let img = Arc::new(Bgra8Image::new_zeroed(33, 21).unwrap());
        let rx = h
            .enqueue_with_path(img.clone())
            .expect("path channel when history is on");
        let saved = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
            .expect("saved history path");
        assert!(saved.is_file());
        assert!(std::fs::read(&saved).unwrap().starts_with(b"\x89PNG"));
        h.shutdown();

        let mut off = on;
        off.history = false;
        let mut h_off = History::in_temp_folder(&dir.0, &off).unwrap();
        assert!(h_off.enqueue_with_path(img).is_none());
        h_off.shutdown();
    }
}

use super::*;
use crate::config::{After, Config};
use codec::{Codec, Format};
pub(super) struct Options {
    pub keep: bool,
    pub damaged: bool,
    pub limits: Option<Limits>,
    pub after: After,
}
impl From<&Config> for Options {
    fn from(c: &Config) -> Self {
        let damaged = c.history_error || !c.retention;
        Self {
            keep: c.history,
            damaged,
            limits: (c.history && !damaged).then_some(c.limits),
            after: c.after.clone(),
        }
    }
}
impl History {
    pub fn configure(&mut self, c: &Config, approved: Option<Vec<Key>>) -> Result<()> {
        self.configure_in(None, c, approved, true)
    }
    pub(super) fn configure_in(
        &mut self,
        folder_override: Option<&std::path::Path>,
        c: &Config,
        approved: Option<Vec<Key>>,
        manage_ocr: bool,
    ) -> Result<()> {
        self.enabled = c.history || c.after.file || c.after.editor;
        self.session_only = !c.history;
        self.export_file = c.after.file;
        self.history_error = c.history_error;
        self.shared
            .config_damaged
            .store(c.history_error || !c.retention, Ordering::Release);
        let dir_path = folder_override
            .map(std::path::Path::to_path_buf)
            .or_else(|| self.writer.borrow().as_ref().map(|w| w.path.clone()));
        if self.enabled && self.writer.borrow().is_none() {
            let dir = match dir_path.clone() {
                Some(p) => p,
                None => directory()?,
            };
            let writer = Writer::start(
                dir,
                c.history,
                c.history_error || !c.retention,
                None,
                self.shared.clone(),
            )?;
            self.writer.replace(Some(writer));
        }
        if let Some(w) = self.writer.borrow().as_ref() {
            w.tx.send(Work::Configure(c.into(), approved))
                .map_err(|_| "history worker stopped")?;
        }
        if manage_ocr {
            self.deferred_ocr.set(false);
            if c.history
                && !c.history_error
                && let Some(path) = ocr_directory(dir_path.clone())
            {
                self.shared.flat.request_backfill(
                    &self.shared,
                    path,
                    flat::BACKFILL_STARTUP_IDLE_DELAY,
                );
            }
            let ocr_on = c.history && !c.history_error && c.history_search;
            let was_on = self.shared.ocr.enabled();
            self.shared.ocr.set_enabled(ocr_on);
            if !ocr_on {
                if let Some(worker) = self.ocr_worker.take() {
                    worker.stop_and_join(&self.shared, std::time::Duration::from_secs(2));
                }
                if !c.history_search && !c.history_error {
                    if let Some(path) = ocr_directory(dir_path.clone()) {
                        // Exclude any late write from a slow worker that passed the 2 s join limit.
                        let _gate = self.shared.ocr.lock_write_gate();
                        if !self.shared.ocr.enabled()
                            && let Ok(folder) = Folder::open(&path)
                            && let Err(e) = folder.delete_all_ocr()
                        {
                            log::recovered(format!("history ocr cleanup: {e}"));
                        }
                    }
                    self.shared.ocr.mark_reset();
                } else {
                    self.shared.ocr.set_progress(0, 0);
                }
                let _ = self
                    .shared
                    .post(&self.shared.window, crate::library::OCR_UPDATED);
            } else if (!was_on || self.ocr_worker.borrow().is_none())
                && !self.shared.ocr.availability().is_unavailable()
            {
                if let Some(worker) = self.ocr_worker.take() {
                    worker.stop_and_join(&self.shared, std::time::Duration::from_secs(2));
                }
                if let Some(path) = ocr_directory(dir_path)
                    && let Ok(worker) = ocr::OcrWorker::spawn(path, self.shared.clone())
                {
                    *self.ocr_worker.borrow_mut() = Some(worker);
                }
                let _ = self
                    .shared
                    .post(&self.shared.window, crate::library::OCR_UPDATED);
            }
        }
        Ok(())
    }
}
impl Shared {
    pub(super) fn request_editor(&self) -> Result<()> {
        self.edit_ready.store(true, Ordering::Release);
        self.post(&self.tab, DRAINED)
    }
    fn release_editor(&self) -> bool {
        if !self.edit_ready.swap(false, Ordering::AcqRel) {
            return false;
        }
        let mut deferred = self.deferred.lock().unwrap();
        if let Some(key) = deferred.take() {
            self.show.lock().unwrap().replace(key);
            return true;
        }
        false
    }
    pub fn edit_idle(self: &Arc<Self>) -> Result<()> {
        if !self.release_editor() {
            return Ok(());
        }
        if self.stopping.load(Ordering::Acquire) {
            return Ok(());
        }
        self.changed.store(true, Ordering::Release);
        crate::library::open(self.clone(), String::new())?;
        self.post(&self.window, crate::library::CHANGED)
    }
}
struct FileJob {
    after: After,
    key: Key,
    image: Image,
    bytes: usize,
}

// A slow destination must not hold up the next History save or its receipt.
pub(super) struct Exports {
    tx: Sender<FileJob>,
    bytes: Arc<AtomicUsize>,
}
impl Shared {
    fn finish_export(&self) {
        if self.pending_exports.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = self.post(&self.tab, DRAINED);
        }
    }
    fn file_failed(&self, e: impl std::fmt::Display) {
        if self.stopping.load(Ordering::Acquire) {
            self.export_errors.fetch_add(1, Ordering::Release);
        } else {
            self.file_error.store(true, Ordering::Release);
        }
        log::record(format!("automatic export failed: {e}"));
        let _ = self.post(&self.tab, DRAINED);
    }
}
impl Exports {
    fn start(shared: Arc<Shared>) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<FileJob>();
        let bytes = Arc::new(AtomicUsize::new(0));
        let used = bytes.clone();
        let owner = shared.clone();
        let worker = thread::Builder::new()
            .name("Screenz export".into())
            .spawn(move || {
                for job in rx {
                    if let Err(e) =
                        Codec::new().and_then(|c| export(&job.after, job.key, &job.image, &c))
                    {
                        shared.file_failed(e);
                    }
                    drop(job.image);
                    used.fetch_sub(job.bytes, Ordering::Relaxed);
                    shared.finish_export();
                }
            })?;
        owner.track_export(worker);
        Ok(Self { tx, bytes })
    }
    pub(super) fn submit(
        slot: &mut Option<Self>,
        shared: &Arc<Shared>,
        after: &After,
        key: Key,
        image: Image,
        bytes: usize,
    ) {
        if let Err(e) = Self::queue(slot, shared, after, key, image, bytes) {
            shared.file_failed(e);
            shared.finish_export();
        }
    }
    fn queue(
        slot: &mut Option<Self>,
        shared: &Arc<Shared>,
        after: &After,
        key: Key,
        image: Image,
        bytes: usize,
    ) -> Result<()> {
        if slot.is_none() {
            *slot = Some(Self::start(shared.clone())?);
        }
        let worker = slot.as_ref().ok_or("export unavailable")?;
        worker
            .bytes
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                v.checked_add(bytes)
                    .filter(|&n| n <= screenz_stitch::MAX_BYTES)
            })
            .map_err(|_| "export queue full")?;
        if worker
            .tx
            .send(FileJob {
                after: after.clone(),
                key,
                image,
                bytes,
            })
            .is_err()
        {
            worker.bytes.fetch_sub(bytes, Ordering::Relaxed);
            return Err("export worker stopped".into());
        }
        Ok(())
    }
}
pub(super) fn export(after: &After, key: Key, image: &Image, codec: &Codec) -> Result<()> {
    let dir = after.directory()?;
    if !dir.is_absolute() {
        return Err("select an absolute folder".into());
    }
    std::fs::create_dir_all(&dir)?;
    let (format, ext) = if after.jpg {
        (Format::Jpg, "jpg")
    } else {
        (Format::Png, "png")
    };
    let dest = dir.join(format!("Screenz {}.{ext}", key.ticks));
    let temp = dest.with_extension("tmp");
    match image {
        Image::Region(i) => {
            files::atomic_write(&temp, &dest, &codec.encode(i, format, false)?, false)?;
        }
        Image::Scroll(rows, _) => {
            files::atomic_stream(&temp, &dest, false, |f| {
                codec.export_scroll(f, rows, format)
            })?;
        }
    }
    Ok(())
}
#[test]
fn history_commits_before_blocked_export() -> Result<()> {
    use std::time::Duration;
    let temp = files::Temp::new();
    let path = temp.0.clone();
    let dir = Folder::open(&path)?;
    let (tx, rx) = mpsc::channel::<FileJob>();
    let (arrive, first) = mpsc::channel();
    let (unblock, wait) = mpsc::channel();
    let timeout = Duration::from_secs(60);
    let worker = thread::spawn(move || {
        let job = rx.recv_timeout(timeout).unwrap();
        arrive.send(job.key).unwrap();
        wait.recv_timeout(timeout).unwrap();
        assert!(rx.recv_timeout(timeout).is_ok());
    });
    let exports = Exports {
        tx,
        bytes: Default::default(),
    };
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(Shared::default());
    shared.track_export(worker);
    let state = shared.clone();
    let worker_path = path.clone();
    let thread = thread::spawn(move || {
        Writer::run(
            worker_path,
            true,
            false,
            None,
            state,
            rx,
            Some(exports),
            true,
        )
    });
    let mut h = History {
        shared,
        writer: Rc::new(RefCell::new(Some(Writer { path, tx, thread }))),
        ..Default::default()
    };
    let mut c = Config::default();
    c.after.file = true;
    h.configure_in(None, &c, None, false)?;
    let image = Bgra8Image::new_zeroed(80, 45)?;
    h.enqueue(Arc::new(image.clone()));
    let first = first.recv_timeout(timeout)?;
    assert!(dir.path(first, false).exists() && dir.path(first, true).exists());
    let receipt = h.enqueue_scroll(screenz_stitch::Stitcher::new(&image).unwrap().into_rows());
    assert!(receipt.result.recv_timeout(timeout)?);
    assert_eq!(dir.scan()?.len(), 2);
    assert_eq!(h.shared.pending_exports.load(Ordering::Acquire), 2);
    unblock.send(()).unwrap();
    h.shutdown();
    Ok(())
}
#[test]
fn editor_waits_for_idle_after_capture() -> Result<()> {
    let shared = Shared::default();
    let key = Key {
        ticks: files::utc_now(),
        width: 4,
        height: 5,
    };
    shared.deferred.lock().unwrap().replace(key);
    shared.request_editor()?;
    assert!(shared.show.lock().unwrap().is_none());
    assert!(shared.release_editor());
    assert_eq!(shared.show.lock().unwrap().take(), Some(key));
    assert!(!shared.release_editor());
    Ok(())
}
#[test]
fn invalid_history_notice_survives_optional_outputs() {
    for (file, editor) in [(true, false), (false, true), (true, true)] {
        let c = Config::parse(&format!(
            "history=bad\nafter_file={}\nafter_editor={}",
            if file { "on" } else { "off" },
            if editor { "on" } else { "off" }
        ));
        let h = History {
            enabled: c.after.file || c.after.editor,
            history_error: c.history_error,
            ..Default::default()
        };
        assert!(h.needs_pixels());
        assert!(h.failed());
    }
}
#[test]
fn export_and_editor_without_history() -> Result<()> {
    let tmp = files::Temp::new();
    let shared = Shared::default();
    let c = Codec::new()?;
    let mut folder = Folder::open(&tmp.0)?;
    folder.session = shared.session.clone();
    for i in 0..4 {
        let key = Key {
            ticks: files::utc_now() + i,
            width: 80,
            height: 45,
        };
        let image = Bgra8Image::new_zeroed(80, 45)?;
        let img = if i < 2 {
            Image::Region(Arc::new(image))
        } else {
            Image::Scroll(
                Arc::new(screenz_stitch::Stitcher::new(&image).unwrap().into_rows()),
                None,
            )
        };
        let a = After {
            file: true,
            jpg: i % 2 != 0,
            folder: tmp.0.clone(),
            ..Default::default()
        };
        export(&a, key, &img, &c)?;
        assert!(export(&a, key, &img, &c).is_err());
        let file = tmp.0.join(format!(
            "Screenz {}.{}",
            key.ticks,
            if a.jpg { "jpg" } else { "png" }
        ));
        assert_eq!(c.decode(&std::fs::read(file)?, false)?.width(), 80);
        transient(&shared, key, &img, &c)?;
        let original = folder.original_png(key)?;
        assert!(Arc::ptr_eq(&original, &folder.original_png(key)?));
        assert_eq!(c.decode(&original, false)?.height(), 45);
        folder.write_edits(key, b"sample", None)?;
        assert!(!folder.path(key, false).exists() && !folder.marks_path(key).exists());
    }
    assert_eq!(folder.scan()?.len(), 4);
    shared.session.lock().unwrap().clear();
    assert!(folder.scan()?.is_empty());
    Ok(())
}
pub(super) fn transient(shared: &Shared, key: Key, image: &Image, codec: &Codec) -> Result<()> {
    let png = match image {
        Image::Region(i) => codec.encode(i, Format::Png, false)?,
        Image::Scroll(rows, _) => codec.session_png(rows)?,
    };
    let mut show = shared.deferred.lock().unwrap();
    let mut session = shared.session.lock().unwrap();
    if session.values().map(|v| v.png.len()).sum::<usize>() + png.len() > screenz_stitch::MAX_BYTES
    {
        return Err("session editor memory limit".into());
    }
    show.replace(key);
    session.insert(key, files::SessionImage::new(png));
    Ok(())
}

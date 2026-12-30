use super::*;
use std::sync::mpsc::{self, Receiver, TryRecvError};

const RETRY: Duration = Duration::from_secs(2);
const NOTICE: &str = "Edits not saved. Retrying…";
const DISCARD: &str = "Edits not saved. Close again to discard.";

fn save_existing_with_flat(
    shared: &Arc<Shared>,
    folder: &Folder,
    key: Key,
    doc: &editor::Doc,
    image: Option<&Arc<Bgra8Image>>,
) -> Result<()> {
    if shared.permanent.is_active(key.ticks) || folder.has_permanent_pending(key.ticks) {
        shared.flat.cancel_live(key);
        return Ok(());
    }
    let result = editor::save_returning_marks(folder, key, doc, image.map(Arc::as_ref));
    match result {
        Ok(Some(_marks_bytes)) => {
            if !folder.has_session(key) {
                shared.flat.enqueue_live(
                    shared,
                    folder.path_root().to_path_buf(),
                    key,
                    image.cloned(),
                );
            }
            Ok(())
        }
        Ok(None) => {
            shared.flat.cancel_live(key);
            Ok(())
        }
        Err(_)
            if std::fs::symlink_metadata(folder.path(key, false))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            shared.flat.cancel_live(key);
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[derive(Default)]
pub(super) struct Saves {
    pub pending: HashMap<Key, Instant>,
    active: Option<Write>,
    close: Option<CloseRequest>,
}
struct CloseRequest {
    requested: Instant,
    shown: Option<Instant>,
    failed: bool,
}
struct Write {
    started: Instant,
    key: Key,
    doc: editor::Doc,
    result: Receiver<bool>,
    check: Instant,
}
impl Saves {
    pub fn deadline(&self) -> Option<Instant> {
        if let Some(work) = &self.active {
            return Some(work.check);
        }
        self.pending.values().min().copied()
    }
}

impl View {
    pub(super) fn notice_deadline(&self) -> Option<Instant> {
        self.notice.filter(|n| n.0 != DISCARD).map(|n| n.1)
    }

    pub(super) fn queue_edit(&mut self, key: Key) {
        if self.notice.is_some_and(|n| n.0 == DISCARD) {
            self.notice = None;
        }
        self.saves.close = None;
        self.saves.pending.insert(key, Instant::now());
    }

    pub(super) fn warning_painted(&mut self, visible: bool) {
        if let Some(close) = &mut self.saves.close {
            if visible && self.notice.is_some_and(|n| n.0 == DISCARD) {
                close.shown.get_or_insert_with(Instant::now);
            } else {
                close.shown = None;
            }
        }
    }

    pub(super) fn request_close(&mut self) -> bool {
        if self.saves.pending.is_empty() {
            return false;
        }
        if let Some(close) = &self.saves.close {
            if close.failed
                && self.notice.is_some_and(|n| n.0 == DISCARD)
                && close
                    .shown
                    .is_some_and(|t| t.elapsed() >= Duration::from_secs(1))
            {
                self.saves.pending.clear();
                self.saves.close = None;
                return false;
            }
        } else {
            let requested = Instant::now();
            self.saves.close = Some(CloseRequest {
                requested,
                shown: None,
                failed: false,
            });
            for time in self.saves.pending.values_mut() {
                *time = requested;
            }
        }
        self.notify(DISCARD);
        true
    }
}

impl Session {
    fn save_failed(&mut self, key: Key, started: Instant) {
        let mut retry = Instant::now() + RETRY;
        if let Some(close) = &mut self.view.saves.close {
            if started >= close.requested {
                close.failed = true;
            } else {
                // A write already in flight cannot count as the close retry.
                retry = Instant::now();
            }
            self.view.notify(DISCARD);
        } else {
            self.view.notify(NOTICE);
        }
        self.view.saves.pending.insert(key, retry);
    }

    // Only one revision can write at a time. Later edits replace the queued
    // document, never the revision already in use by the writer.
    pub(super) fn advance_saves(&mut self) -> bool {
        let mut redraw = false;
        if let Some(job) = self.view.saves.active.take() {
            let ok = match job.result.try_recv() {
                Ok(ok) => ok,
                Err(TryRecvError::Empty) => {
                    let mut job = job;
                    if job.check <= Instant::now() {
                        job.check = Instant::now() + RETRY;
                    }
                    self.view.saves.active = Some(job);
                    return false;
                }
                Err(TryRecvError::Disconnected) => false,
            };
            if self.view.saves.pending.contains_key(&job.key)
                && self.view.docs[&job.key].doc == job.doc
            {
                if ok {
                    self.view.saves.pending.remove(&job.key);
                    self.loader.invalidate();
                    if self.view.saves.pending.is_empty()
                        && self
                            .view
                            .notice
                            .is_some_and(|n| matches!(n.0, NOTICE | DISCARD))
                    {
                        self.view.notice = None;
                    }
                } else {
                    self.save_failed(job.key, job.started);
                }
                redraw = true;
            }
        }
        if self.shared.stopping.load(Ordering::Acquire) {
            return redraw;
        }
        // Drop any pending edit save for a capture whose permanent-edit job is in flight or pending.
        let blocked: Vec<Key> = self
            .view
            .saves
            .pending
            .keys()
            .copied()
            .filter(|&k| self.permanent_blocking_key(k))
            .collect();
        for k in blocked {
            self.view.saves.pending.remove(&k);
        }
        let Some((&key, _)) = self.view.saves.pending.iter().min_by_key(|(_, t)| **t) else {
            if self.view.saves.close.take().is_some() {
                unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            return redraw;
        };
        if self.view.saves.pending[&key] > Instant::now() {
            return redraw;
        }
        let doc = self.view.docs[&key].doc.clone();
        let image = self
            .view
            .large
            .as_ref()
            .filter(|(k, _)| *k == key)
            .and_then(|(_, img)| img.clone());
        let folder = self.folder.clone();
        let shared = self.shared.clone();
        let hwnd = self.hwnd.0 as isize;
        let (tx, result) = mpsc::channel();
        let revision = doc.clone();
        let started = Instant::now();
        if let Err(err) = self.shared.spawn("Screenz edit save", move || {
            let r = save_existing_with_flat(&shared, &folder, key, &revision, image.as_ref());
            if let Err(e) = &r {
                crate::log::recovered(format!("cannot save edits: {e}"));
            }
            if tx.send(r.is_ok()).is_ok() && hwnd != 0 {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd as _)),
                        window::EDIT_SAVED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }) {
            crate::log::recovered(format!("cannot start edit save: {err}"));
            self.save_failed(key, started);
            return true;
        }
        self.view.saves.active = Some(Write {
            started,
            key,
            doc,
            result,
            check: Instant::now() + RETRY,
        });
        redraw
    }

    // Normal window close defers until the final save. During shutdown the
    // application already bounds the join and no longer accepts new workers.
    pub(super) fn drain_edits(&mut self) -> Result<()> {
        if let Some(job) = self.view.saves.active.take()
            && job.result.recv().unwrap_or(false)
            && self.view.saves.pending.contains_key(&job.key)
            && self.view.docs[&job.key].doc == job.doc
        {
            self.view.saves.pending.remove(&job.key);
        }
        let mut failure = None;
        for key in self.view.saves.pending.keys().copied().collect::<Vec<_>>() {
            let img = self
                .view
                .large
                .as_ref()
                .filter(|(k, _)| *k == key)
                .and_then(|(_, i)| i.as_ref());
            if let Err(err) = save_existing_with_flat(
                &self.shared,
                &self.folder,
                key,
                &self.view.docs[&key].doc,
                img,
            ) {
                failure = Some(err);
            } else {
                self.view.saves.pending.remove(&key);
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

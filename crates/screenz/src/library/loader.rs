use super::editor::{self, Loaded, render::Render};
use crate::{
    Result,
    history::{
        codec::Codec,
        files::{Folder, Key},
    },
};
use screenz_core::Bgra8Image;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{PostMessageW, WM_APP},
};
pub const DECODED: u32 = WM_APP + 81;
pub type Request = (Key, bool);
type Decoded = (Bgra8Image, Loaded);
pub struct Loader {
    tx: Sender<Vec<(u64, Request)>>,
    pub generation: u64,
    pub rx: Receiver<(u64, Request, Option<Decoded>)>,
    last: Vec<Request>,
    stop: Arc<AtomicBool>,
    #[cfg(test)]
    finished: Receiver<()>,
}
impl Drop for Loader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
impl Loader {
    #[cfg(test)]
    pub fn new(path: PathBuf, window: HWND) -> Result<Self> {
        Self::with_shared(path, window, None)
    }
    pub fn with_shared(
        path: PathBuf,
        window: HWND,
        shared: Option<Arc<crate::history::Shared>>,
    ) -> Result<Self> {
        let hwnd = window.0 as isize;
        let session = shared
            .as_ref()
            .map(|s| s.session.clone())
            .unwrap_or_default();
        Self::spawn(hwnd, move || {
            let mut folder = Folder::open(&path)?;
            folder.session = session;
            let codec = Codec::new()?;
            Ok(move |(key, thumb): Request| {
                let pending_permanent = folder.has_permanent_pending(key.ticks)
                    || shared
                        .as_ref()
                        .is_some_and(|sh| sh.permanent.is_active(key.ticks));
                // Always load the real edit state from disk; never return an empty document for an
                // edited capture while a permanent job is active or a pending marker exists.
                let real = editor::load(&folder, key);
                let data = if pending_permanent && (real.damaged || !real.doc.0.is_empty()) {
                    Loaded {
                        damaged: true,
                        ..Default::default()
                    }
                } else {
                    real.clone()
                };
                if thumb
                    && let Ok(bytes) = folder.read(key, true)
                    && real.matches_thumbnail(&bytes)
                    && let Ok(image) = codec.decode(&bytes, true)
                {
                    return Ok((image, data));
                }
                let image = editor::original(&codec, &folder, key)?;
                let image = if thumb {
                    let small = Render::new(&image, &real.doc)?.thumbnail()?;
                    if !pending_permanent && real.thumbnail.is_some() && !real.damaged {
                        let result = codec
                            .encode(&small, crate::history::codec::Format::Png, false)
                            .and_then(|bytes| editor::cache_preview(&folder, key, &real, &bytes));
                        match result {
                            Ok(Some(_new_marks)) => {
                                if let Some(sh) = &shared
                                    && !folder.has_session(key)
                                    && !folder.has_permanent_pending(key.ticks)
                                {
                                    sh.flat.enqueue_live(
                                        sh,
                                        folder.path_root().to_path_buf(),
                                        key,
                                        Some(Arc::new(image)),
                                    );
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                crate::log::recovered(format!("preview cache: {e}"));
                            }
                        }
                    }
                    small
                } else {
                    // When the user opens an edited capture in the editor whose flat file is
                    // missing or stale (for example skipped by size-bounded backfill), queue a
                    // live flat render so agents and Copy file path can serve it.
                    if let Some(sh) = &shared
                        && !pending_permanent
                        && !folder.has_session(key)
                        && !folder.has_permanent_pending(key.ticks)
                        && !real.damaged
                        && !real.doc.0.is_empty()
                    {
                        let mut reader = screenz_core::history_edits::FsHistoryReader;
                        if !matches!(
                            screenz_core::history_edits::decide_capture(
                                &mut reader,
                                folder.path_root(),
                                key.core_key(),
                                screenz_core::history_edits::MAX_FLAT_PNG_BYTES,
                            ),
                            screenz_core::history_edits::CaptureDecision::Flat { .. }
                        ) {
                            sh.flat
                                .enqueue_live(sh, folder.path_root().to_path_buf(), key, None);
                        }
                    }
                    image
                };
                Ok((image, data))
            })
        })
    }
    fn spawn<F: FnMut(Request) -> Result<Decoded> + 'static>(
        hwnd: isize,
        setup: impl FnOnce() -> Result<F> + Send + 'static,
    ) -> Result<Self> {
        let (tx, requests) = mpsc::channel::<Vec<(u64, Request)>>();
        let (results, rx) = mpsc::sync_channel(12);
        let stop = Arc::new(AtomicBool::new(false));
        let closed = stop.clone();
        #[cfg(test)]
        let (end, finished) = mpsc::channel();
        thread::Builder::new()
            .name("Screenz previews".into())
            .spawn(move || {
                let mut decode = setup();
                let mut pending = Vec::new();
                let mut batch = 0;
                while !closed.load(Ordering::Acquire) {
                    if pending.is_empty() {
                        let Ok(next) = requests.recv() else { break };
                        pending = next;
                    }
                    for next in requests.try_iter() {
                        pending = next
                    }
                    let Some((generation, request)) = pending.pop() else {
                        continue;
                    };
                    let image = match &mut decode {
                        Ok(load) => load(request)
                            .map_err(|e| crate::log::recovered(format!("history decode: {e}")))
                            .ok(),
                        Err(e) => {
                            crate::log::recovered(format!("history decoder: {e}"));
                            None
                        }
                    };
                    if closed.load(Ordering::Acquire)
                        || results.send((generation, request, image)).is_err()
                    {
                        break;
                    }
                    batch += 1;
                    if hwnd != 0
                        && !closed.load(Ordering::Acquire)
                        && (pending.is_empty() || batch >= 8)
                    {
                        batch = 0;
                        let _ = unsafe {
                            PostMessageW(
                                Some(HWND(hwnd as _)),
                                DECODED,
                                Default::default(),
                                Default::default(),
                            )
                        };
                    }
                }
                #[cfg(test)]
                let _ = end.send(());
            })?;
        Ok(Self {
            tx,
            rx,
            stop,
            last: Vec::new(),
            generation: 0,
            #[cfg(test)]
            finished,
        })
    }
    pub fn invalidate(&mut self) {
        // A decode can finish before the next draw updates the visible requests.
        self.generation = self.generation.wrapping_add(1);
        self.last.clear();
    }
    pub fn set(&mut self, visible: Vec<Request>, missing: impl Fn(&Request) -> bool) {
        if self.last != visible {
            self.generation = self.generation.wrapping_add(1);
            let _ = self.tx.send(
                visible
                    .iter()
                    .rev()
                    .filter(|r| missing(r))
                    .map(|&r| (self.generation, r))
                    .collect(),
            );
            self.last = visible;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closing_during_decode_discards_the_result_and_exits() {
        let (entered, started) = mpsc::channel();
        let (resume, paused) = mpsc::channel();
        let mut loader = Loader::spawn(0, move || {
            Ok(move |_| {
                entered.send(()).unwrap();
                paused.recv().unwrap();
                Ok((Bgra8Image::new_zeroed(32, 32).unwrap(), Loaded::default()))
            })
        })
        .unwrap();
        let deadline = std::time::Duration::from_secs(2);
        loader.set(
            vec![(
                Key {
                    ticks: 0,
                    width: 32,
                    height: 32,
                },
                false,
            )],
            |_| true,
        );
        started.recv_timeout(deadline).unwrap();
        let (_, dummy) = mpsc::channel();
        let finished = std::mem::replace(&mut loader.finished, dummy);
        drop(loader);
        resume.send(()).unwrap();
        finished.recv_timeout(deadline).unwrap();
    }
}

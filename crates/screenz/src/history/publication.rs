use super::*;
use crate::clipboard::Publication;
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::WM_NULL};

pub(super) struct Request {
    item: Publication,
    reply: Sender<&'static str>,
}

impl Shared {
    pub fn capture_number(&self) -> usize {
        self.generation.load(Ordering::Acquire)
    }
    pub fn request_copy(
        &self,
        generation: usize,
        item: Publication,
        reply: Sender<&'static str>,
    ) -> Result<()> {
        let mut slot = self.copy.lock().unwrap_or_else(|e| e.into_inner());
        if generation != self.capture_number() {
            drop(slot);
            self.complete(reply, "Copy canceled by capture");
            return Ok(());
        }
        if slot.is_some() || self.stopping.load(Ordering::Acquire) {
            return Err("copy unavailable".into());
        }
        *slot = Some(Request { item, reply });
        if let Err(e) = self.post(&self.tab, WM_NULL) {
            slot.take();
            return Err(e);
        }
        Ok(())
    }
    pub fn copy_wait(&self, wait: Duration) -> Duration {
        self.copy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(wait, |r| {
                wait.min(r.item.next_try.saturating_duration_since(Instant::now()))
            })
    }
    pub fn complete(&self, tx: Sender<&'static str>, message: &'static str) {
        if tx.send(message).is_ok() {
            let _ = self.post(&self.window, crate::library::DONE);
        }
    }
    pub fn cancel_copy(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let req = self.copy.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(r) = req {
            self.complete(r.reply, "Copy canceled by capture");
        }
    }
    pub fn publish_idle(&self) {
        self.publish_with(Publication::try_publish);
    }
    fn publish_with(
        &self,
        publish: impl FnOnce(&mut Publication, HWND) -> windows::core::Result<bool>,
    ) {
        let req = self.copy.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(mut req) = req else { return };
        let owner = HWND(self.tab.load(Ordering::Acquire) as _);
        match publish(&mut req.item, owner) {
            Ok(true) => self.complete(req.reply, "Copied"),
            Ok(false) => {
                let mut slot = self.copy.lock().unwrap_or_else(|e| e.into_inner());
                if slot.is_none() {
                    *slot = Some(req);
                } else {
                    self.complete(req.reply, "Copy superseded");
                }
            }
            Err(e) => {
                log::recovered(format!("history copy: {e}"));
                self.complete(req.reply, "Copy failed");
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_publish_uses_tab_and_capture_supersedes_pending_copy() {
        let shared = Shared::default();
        let image = Bgra8Image::new_zeroed(2, 3).unwrap();
        let (tx, rx) = mpsc::channel();
        shared
            .request_copy(0, Publication::from_image(&image).unwrap(), tx.clone())
            .unwrap();
        shared.tab.store(423, Ordering::Release);
        shared.publish_with(|_, owner| {
            assert_eq!(owner.0 as isize, 423);
            Ok(false)
        });
        assert!(rx.try_recv().is_err());
        shared.publish_with(|_, owner| {
            assert_eq!(owner.0 as isize, 423);
            Ok(true)
        });
        assert_eq!(rx.try_recv().unwrap(), "Copied");
        shared.tab.store(0, Ordering::Release);
        shared
            .request_copy(0, Publication::from_image(&image).unwrap(), tx)
            .unwrap();
        shared.cancel_copy();
        let (slow, done) = mpsc::channel();
        shared
            .request_copy(0, Publication::from_image(&image).unwrap(), slow)
            .unwrap();
        assert_eq!(done.try_recv().unwrap(), "Copy canceled by capture");
        shared.publish_with(|_, _| panic!("stale request"));
        assert_eq!(rx.try_recv().unwrap(), "Copy canceled by capture");
    }
}

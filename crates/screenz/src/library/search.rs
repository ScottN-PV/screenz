//! History window search state, background `.ocr` index loader, edit-aware word filtering,
//! and cached picture highlight lookup.

use super::{
    editor::{self, Tool},
    layout::Area,
};
use crate::{
    Result,
    history::files::{Folder, Key},
};
use screenz_core::ocr::{
    OcrDocument, OcrWord, SearchQuery, decode, decode_text_only, normalize_text,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::PostMessageW};

const MAX_QUERY_CHARS: usize = 256;

/// Stored OCR completion status for one History capture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureOcrStatus {
    #[default]
    Full,
    Partial,
    Failed,
}

impl CaptureOcrStatus {
    pub fn from_flags(partial: bool, failed: bool) -> Self {
        if failed {
            Self::Failed
        } else if partial {
            Self::Partial
        } else {
            Self::Full
        }
    }

    pub fn picture_label(self) -> Option<&'static str> {
        match self {
            Self::Full => None,
            Self::Partial => Some("Text read in part"),
            Self::Failed => Some("Text not read"),
        }
    }
}

/// Entry sent from `IndexLoader` to the History UI thread.
#[derive(Clone, Debug)]
pub struct IndexEntry {
    pub text: String,
    pub status: CaptureOcrStatus,
}

/// Returns true if an OCR word remains visible after applying editor `edits`:
/// - any word whose rectangle intersects a `Tool::Blur` or `Tool::Text` (opaque filled box) is hidden;
/// - any word not fully inside `Tool::Crop` is hidden.
pub fn word_visible_with_edits(word: &OcrWord, edits: &editor::Doc) -> bool {
    let wr = Area::new(word.x as i32, word.y as i32, word.w as i32, word.h as i32);
    if let Some(ci) = edits.crop() {
        let crop = edits.0[ci].rect();
        if wr.x < crop.x
            || wr.y < crop.y
            || wr.right() > crop.right()
            || wr.bottom() > crop.bottom()
        {
            return false;
        }
    }
    for mark in &edits.0 {
        if matches!(mark.tool, Tool::Blur | Tool::Text)
            && editor::intersect(wr, mark.rect()).is_some()
        {
            return false;
        }
    }
    true
}

/// Builds normalized searchable text for `doc`, excluding words hidden by `edits`.
pub fn normalized_visible_text(doc: &OcrDocument, edits: Option<&editor::Doc>) -> String {
    if doc.failed {
        return String::new();
    }
    let Some(edits) = edits.filter(|d| !d.0.is_empty()) else {
        return normalize_text(&doc.text);
    };
    let mut visible = String::new();
    for w in &doc.words {
        if word_visible_with_edits(w, edits) {
            if !visible.is_empty() {
                visible.push(' ');
            }
            visible.push_str(doc.word_text(w));
        }
    }
    normalize_text(&visible)
}

/// Loads one capture's searchable text and OCR status from disk, applying `live_edits` if
/// provided or any persisted `.marks` file on disk. Fails closed (empty text) if `.marks`
/// exists on disk and cannot be read or is damaged.
pub fn load_capture_entry(
    folder: &Folder,
    key: Key,
    live_edits: Option<&editor::Doc>,
) -> Option<IndexEntry> {
    if folder.has_permanent_pending(key.ticks) {
        return None;
    }
    let bytes = folder.read_ocr(key).ok()??;
    let disk_edits;
    let edits: Option<&editor::Doc> = match live_edits {
        Some(doc) => (!doc.0.is_empty()).then_some(doc),
        None => {
            let marks_present = !matches!(
                std::fs::symlink_metadata(folder.marks_path(key)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
            );
            if marks_present {
                let loaded = editor::load(folder, key);
                if loaded.damaged {
                    let decoded = decode_text_only(key.ticks, key.width, key.height, &bytes)?;
                    let status = CaptureOcrStatus::from_flags(decoded.partial, decoded.failed);
                    return Some(IndexEntry {
                        text: String::new(),
                        status,
                    });
                }
                if !loaded.doc.0.is_empty() {
                    disk_edits = loaded.doc;
                    Some(&disk_edits)
                } else {
                    None
                }
            } else {
                None
            }
        }
    };
    if let Some(edits) = edits {
        let doc = decode(key.ticks, key.width, key.height, &bytes)?;
        let status = CaptureOcrStatus::from_flags(doc.partial, doc.failed);
        let text = normalized_visible_text(&doc, Some(edits));
        Some(IndexEntry { text, status })
    } else {
        let decoded = decode_text_only(key.ticks, key.width, key.height, &bytes)?;
        let status = CaptureOcrStatus::from_flags(decoded.partial, decoded.failed);
        let text = if decoded.failed {
            String::new()
        } else {
            normalize_text(&decoded.text)
        };
        Some(IndexEntry { text, status })
    }
}

/// Asynchronous loader that reads `.ocr` sidecars off the UI thread so History window open time
/// stays unchanged even with 1,000 indexed captures.
pub struct IndexLoader {
    pub rx: Receiver<Vec<(Key, IndexEntry)>>,
    stop: Arc<AtomicBool>,
}

impl Drop for IndexLoader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

impl IndexLoader {
    pub fn spawn(path: PathBuf, keys: Vec<Key>, hwnd: HWND) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let closed = stop.clone();
        let raw_hwnd = hwnd.0 as isize;
        thread::Builder::new()
            .name("Screenz search index".into())
            .spawn(move || {
                let Ok(folder) = Folder::open(&path) else {
                    return;
                };
                let mut batch = Vec::with_capacity(64);
                for key in keys {
                    if closed.load(Ordering::Acquire) {
                        return;
                    }
                    if let Some(entry) = load_capture_entry(&folder, key, None) {
                        batch.push((key, entry));
                        if batch.len() >= 64 {
                            if tx.send(std::mem::take(&mut batch)).is_err() {
                                return;
                            }
                            post_ocr_updated(raw_hwnd);
                        }
                    }
                }
                if !batch.is_empty() && tx.send(batch).is_ok() {
                    post_ocr_updated(raw_hwnd);
                }
            })?;
        Ok(Self { rx, stop })
    }
}

fn post_ocr_updated(raw_hwnd: isize) {
    if raw_hwnd != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw_hwnd as _)),
                super::OCR_UPDATED,
                Default::default(),
                Default::default(),
            );
        }
    }
}

type RectCache = Option<(Key, String, u64, Vec<Area>)>;

#[derive(Default)]
pub struct SearchState {
    pub enabled: bool,
    pub query: String,
    pub cursor: usize,
    pub selected_all: bool,
    pub focused: bool,
    pub parsed: SearchQuery,
    pub all_keys: Vec<Key>,
    pub texts: HashMap<Key, String>,
    pub statuses: HashMap<Key, CaptureOcrStatus>,
    pub current_doc: Option<(Key, Option<OcrDocument>)>,
    pub reading: Option<(usize, usize)>,
    pub battery_saver_paused: bool,
    pub unread_errors: usize,
    pub clear_hover: bool,
    pub(crate) edits_gen: u64,
    pub(crate) cached_rects: RefCell<RectCache>,
}

impl SearchState {
    pub fn has_query(&self) -> bool {
        !self.parsed.is_empty()
    }

    pub fn invalidate_rects(&mut self) {
        self.edits_gen = self.edits_gen.wrapping_add(1);
        *self.cached_rects.borrow_mut() = None;
    }

    #[cfg(test)]
    pub fn set_query(&mut self, next: String) -> bool {
        let clamped: String = next
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_QUERY_CHARS)
            .collect();
        if clamped == self.query {
            self.selected_all = false;
            return false;
        }
        self.cursor = clamped.len();
        self.query = clamped;
        self.selected_all = false;
        self.parsed = SearchQuery::parse(&self.query);
        *self.cached_rects.borrow_mut() = None;
        true
    }

    pub fn clear(&mut self) -> bool {
        let had = !self.query.is_empty();
        self.query.clear();
        self.cursor = 0;
        self.selected_all = false;
        self.parsed = SearchQuery::default();
        *self.cached_rects.borrow_mut() = None;
        had
    }

    pub fn focus_and_select_all(&mut self) {
        self.focused = true;
        self.cursor = self.query.len();
        self.selected_all = !self.query.is_empty();
    }

    pub fn insert_char(&mut self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        if self.selected_all {
            self.query.clear();
            self.cursor = 0;
            self.selected_all = false;
        }
        if self.query.chars().count() >= MAX_QUERY_CHARS {
            return false;
        }
        let pos = self.cursor.min(self.query.len());
        self.query.insert(pos, ch);
        self.cursor = pos + ch.len_utf8();
        self.parsed = SearchQuery::parse(&self.query);
        *self.cached_rects.borrow_mut() = None;
        true
    }

    pub fn paste(&mut self, text: &str) -> bool {
        let mut changed = false;
        if self.selected_all {
            self.query.clear();
            self.cursor = 0;
            self.selected_all = false;
            changed = true;
        }
        let mut count = self.query.chars().count();
        for ch in text.chars() {
            if ch.is_control() {
                continue;
            }
            if count >= MAX_QUERY_CHARS {
                break;
            }
            let pos = self.cursor.min(self.query.len());
            self.query.insert(pos, ch);
            self.cursor = pos + ch.len_utf8();
            count += 1;
            changed = true;
        }
        if changed {
            self.parsed = SearchQuery::parse(&self.query);
            *self.cached_rects.borrow_mut() = None;
        }
        changed
    }

    pub fn backspace(&mut self) -> bool {
        if self.selected_all {
            return self.clear();
        }
        if self.cursor == 0 || self.query.is_empty() {
            return false;
        }
        let pos = self.cursor.min(self.query.len());
        let prev = self.query[..pos]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        self.query.drain(prev..pos);
        self.cursor = prev;
        self.parsed = SearchQuery::parse(&self.query);
        *self.cached_rects.borrow_mut() = None;
        true
    }

    pub fn delete_forward(&mut self) -> bool {
        if self.selected_all {
            return self.clear();
        }
        let pos = self.cursor.min(self.query.len());
        if pos >= self.query.len() {
            return false;
        }
        let next = pos + self.query[pos..].chars().next().map_or(0, char::len_utf8);
        self.query.drain(pos..next);
        self.parsed = SearchQuery::parse(&self.query);
        *self.cached_rects.borrow_mut() = None;
        true
    }

    pub fn move_left(&mut self) -> bool {
        let was_sel = self.selected_all;
        self.selected_all = false;
        if was_sel {
            self.cursor = 0;
            return true;
        }
        if self.cursor == 0 {
            return false;
        }
        self.cursor = self.query[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
        true
    }

    pub fn move_right(&mut self) -> bool {
        let was_sel = self.selected_all;
        self.selected_all = false;
        if was_sel {
            self.cursor = self.query.len();
            return true;
        }
        if self.cursor >= self.query.len() {
            return false;
        }
        self.cursor += self.query[self.cursor..]
            .chars()
            .next()
            .map_or(0, char::len_utf8);
        true
    }

    pub fn move_home(&mut self) -> bool {
        let changed = self.cursor != 0 || self.selected_all;
        self.cursor = 0;
        self.selected_all = false;
        changed
    }

    pub fn move_end(&mut self) -> bool {
        let len = self.query.len();
        let changed = self.cursor != len || self.selected_all;
        self.cursor = len;
        self.selected_all = false;
        changed
    }

    pub fn select_all(&mut self) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.selected_all = true;
        self.cursor = self.query.len();
        true
    }

    pub fn filtered_keys(&self) -> Vec<Key> {
        self.filtered_keys_preserving(None)
    }

    /// Returns keys matching the active query while preserving `pinned` (if still present in
    /// `all_keys`) so an open picture cannot be switched to another capture during a refresh.
    pub fn filtered_keys_preserving(&self, pinned: Option<Key>) -> Vec<Key> {
        if !self.enabled || self.parsed.is_empty() {
            return self.all_keys.clone();
        }
        self.all_keys
            .iter()
            .copied()
            .filter(|k| {
                pinned == Some(*k)
                    || self
                        .texts
                        .get(k)
                        .is_some_and(|t| self.parsed.matches_normalized(t))
            })
            .collect()
    }

    pub fn insert_entry(&mut self, key: Key, entry: IndexEntry) {
        self.texts.insert(key, entry.text);
        self.statuses.insert(key, entry.status);
    }

    pub fn load_key_text(
        &mut self,
        folder: &Folder,
        key: Key,
        live_edits: Option<&editor::Doc>,
    ) -> bool {
        if let Some(entry) = load_capture_entry(folder, key, live_edits) {
            self.insert_entry(key, entry);
            if self.current_doc.as_ref().is_some_and(|(k, _)| *k == key) {
                self.current_doc = None;
            }
            self.invalidate_rects();
            true
        } else {
            // Fail closed when sidecar cannot be read; never keep stale text.
            let changed = self
                .texts
                .insert(key, String::new())
                .is_some_and(|old| !old.is_empty());
            if self.current_doc.as_ref().is_some_and(|(k, _)| *k == key) {
                self.current_doc = None;
            }
            self.invalidate_rects();
            changed
        }
    }

    /// Rebuilds the cached search text and invalidates highlight rectangles for `key`
    /// immediately after edits are applied or removed (no window reopen required).
    /// Fails closed (empty text) if the sidecar cannot be read.
    pub fn rebuild_key_with_edits(&mut self, folder: &Folder, key: Key, edits: &editor::Doc) {
        self.invalidate_rects();
        if let Some((k, Some(doc))) = &self.current_doc
            && *k == key
        {
            let status = CaptureOcrStatus::from_flags(doc.partial, doc.failed);
            let text = normalized_visible_text(doc, Some(edits));
            self.texts.insert(key, text);
            self.statuses.insert(key, status);
            return;
        }
        if let Some(entry) = load_capture_entry(folder, key, Some(edits)) {
            self.insert_entry(key, entry);
        } else {
            self.texts.insert(key, String::new());
        }
    }

    pub fn ensure_doc_loaded(&mut self, folder: &Folder, key: Key) {
        if !self.enabled {
            return;
        }
        if folder.has_permanent_pending(key.ticks) {
            self.current_doc = Some((key, None));
            *self.cached_rects.borrow_mut() = None;
            return;
        }
        if self.current_doc.as_ref().is_some_and(|(k, _)| *k == key) {
            return;
        }
        let doc = folder
            .read_ocr(key)
            .ok()
            .flatten()
            .and_then(|bytes| decode(key.ticks, key.width, key.height, &bytes));
        if let Some(ref d) = doc {
            self.statuses
                .insert(key, CaptureOcrStatus::from_flags(d.partial, d.failed));
        }
        self.current_doc = Some((key, doc));
        *self.cached_rects.borrow_mut() = None;
    }

    pub fn picture_status_label(&self, key: Key) -> Option<&'static str> {
        if !self.enabled {
            return None;
        }
        if let Some(&st) = self.statuses.get(&key) {
            return st.picture_label();
        }
        if let Some((k, Some(doc))) = &self.current_doc
            && *k == key
        {
            return CaptureOcrStatus::from_flags(doc.partial, doc.failed).picture_label();
        }
        None
    }

    /// Cached image-space highlight rectangles for matching visible words (never on blurred/opaque
    /// marks or outside crop).
    pub fn match_rects(&self, key: Key, edits: Option<&editor::Doc>) -> Vec<Area> {
        if !self.enabled || !self.has_query() {
            return Vec::new();
        }
        if let Some((ck, ref cq, cgen, ref cached)) = *self.cached_rects.borrow()
            && ck == key
            && *cq == self.query
            && cgen == self.edits_gen
        {
            return cached.clone();
        }
        let Some((k, Some(doc))) = &self.current_doc else {
            return Vec::new();
        };
        if *k != key || doc.failed {
            return Vec::new();
        }
        let active_edits = edits.filter(|d| !d.0.is_empty());
        let rects: Vec<Area> = doc
            .words
            .iter()
            .filter(|w| {
                self.parsed.word_matches(doc.word_text(w))
                    && active_edits.is_none_or(|e| word_visible_with_edits(w, e))
            })
            .map(|w| Area::new(w.x as i32, w.y as i32, w.w as i32, w.h as i32))
            .collect();
        *self.cached_rects.borrow_mut() =
            Some((key, self.query.clone(), self.edits_gen, rects.clone()));
        rects
    }

    pub fn status_text(&self) -> Option<String> {
        if self.battery_saver_paused {
            return Some("Reading text paused (Battery Saver)".into());
        }
        if let Some((done, total)) = self.reading
            && total > 0
            && done < total
        {
            return Some(format!("Reading text: {done} of {total}"));
        }
        if self.unread_errors > 0 {
            return Some(if self.unread_errors == 1 {
                "Text not read for 1 capture".into()
            } else {
                format!("Text not read for {} captures", self.unread_errors)
            });
        }
        None
    }

    pub fn hits_text(&self, shown: usize) -> Option<String> {
        if !self.has_query() {
            return None;
        }
        Some(if shown == 1 {
            "1 match".into()
        } else {
            format!("{shown} matches")
        })
    }
}

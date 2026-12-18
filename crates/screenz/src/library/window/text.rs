use super::*;
use crate::library::editor::MAX_TEXT;
use windows::{
    Win32::UI::{
        Controls::{EM_SETLIMITTEXT, EM_SETSEL},
        Input::KeyboardAndMouse::*,
    },
    core::HSTRING,
};

// A native Unicode edit owns the IME context, caret, selection and text undo.
pub(super) struct TextBox {
    hwnd: HWND,
    font: HFONT,
    dpi: u32,
    key: crate::history::files::Key,
}
impl TextBox {
    fn set_font(&mut self, v: &View) -> Result<()> {
        if self.dpi == v.grid.dpi && !self.font.is_invalid() {
            return Ok(());
        }
        unsafe {
            let font = CreateFontW(
                -v.grid.dp(16),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            );
            if font.is_invalid() {
                return Err("cannot create text font".into());
            }
            SendMessageW(
                self.hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
            let old = std::mem::replace(&mut self.font, font);
            if !old.is_invalid() {
                let _ = DeleteObject(old.into());
            }
            self.dpi = v.grid.dpi;
        }
        Ok(())
    }
}
impl Drop for TextBox {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}
fn position(v: &View) -> Option<Area> {
    let e = v
        .editor
        .as_ref()
        .filter(|e| e.typing && v.grid.key() == Some(e.key))?;
    let area = v.canvas_area();
    let map = e.map(v.canvas.as_ref()?, area);
    let mut r = map.rect(e.draft.as_ref()?.rect());
    r.w = r.w.max(v.grid.dp(212)).min(area.w);
    r.h = r.h.max(v.grid.dp(80)).min(area.h);
    r.x = r.x.clamp(area.x, area.right() - r.w);
    r.y = r.y.clamp(area.y, area.bottom() - r.h);
    Some(r)
}
impl Window {
    pub(super) fn restore_text_focus(&self) {
        let child = self
            .text
            .try_borrow()
            .ok()
            .and_then(|t| t.as_ref().map(|e| e.hwnd));
        if !cfg!(test)
            && let Some(hwnd) = child
        {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }
    pub(super) fn update_text(&self, v: &View) -> Result<()> {
        let Some(r) = position(v) else {
            self.text.take();
            return Ok(());
        };
        if self
            .text
            .borrow()
            .as_ref()
            .is_some_and(|t| Some(t.key) != v.grid.key())
        {
            self.text.take();
        }
        let existing = self
            .text
            .borrow()
            .as_ref()
            .map(|t| (t.hwnd, t.dpi != v.grid.dpi || t.font.is_invalid()));
        if let Some((hwnd, needs_font)) = existing {
            if needs_font {
                let font = unsafe {
                    CreateFontW(
                        -v.grid.dp(16),
                        0,
                        0,
                        0,
                        400,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_DEFAULT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        CLEARTYPE_QUALITY,
                        0,
                        w!("Segoe UI"),
                    )
                };
                if font.is_invalid() {
                    return Err("cannot create text font".into());
                }
                unsafe {
                    SendMessageW(
                        hwnd,
                        WM_SETFONT,
                        Some(WPARAM(font.0 as usize)),
                        Some(LPARAM(1)),
                    );
                }
                let old = {
                    let mut slot = self.text.borrow_mut();
                    if let Some(t) = slot.as_mut().filter(|t| t.hwnd == hwnd) {
                        t.dpi = v.grid.dpi;
                        std::mem::replace(&mut t.font, font)
                    } else {
                        font
                    }
                };
                if !old.is_invalid() {
                    unsafe {
                        let _ = DeleteObject(old.into());
                    }
                }
            }
            unsafe {
                MoveWindow(hwnd, r.x, r.y, r.w, r.h, true)?;
            }
            return Ok(());
        }
        let e = v.editor.as_ref().ok_or("missing text editor")?;
        let draft = e.active().ok_or("missing text mark")?;
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                &HSTRING::from(draft.text.replace('\n', "\r\n")),
                WS_CHILD
                    | WS_VISIBLE
                    | WS_VSCROLL
                    | WINDOW_STYLE((ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32),
                r.x,
                r.y,
                r.w,
                r.h,
                Some(self.hwnd),
                None,
                None,
                None,
            )?;
            let mut edit = TextBox {
                hwnd,
                font: HFONT::default(),
                dpi: 0,
                key: e.key,
            };
            edit.set_font(v)?;
            self.text.replace(Some(edit));
            SendMessageW(hwnd, EM_SETLIMITTEXT, Some(WPARAM(MAX_TEXT)), None);
            SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            if !cfg!(test) {
                let _ = SetFocus(Some(hwnd));
            }
        }
        Ok(())
    }
    pub(super) fn commit_text(&self) -> Result<()> {
        let Some((key, hwnd)) = self.text.borrow().as_ref().map(|t| (t.key, t.hwnd)) else {
            return Ok(());
        };
        let value = {
            let mut buf = [0u16; MAX_TEXT + 1];
            let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
            String::from_utf16_lossy(&buf[..n as usize])
        };
        let committed = self.with_session(|s| {
            if s.view.grid.key() != Some(key) || s.view.canvas.is_none() {
                return Ok(false);
            }
            let Some(e) = s
                .view
                .editor
                .as_mut()
                .filter(|e| e.key == key && e.typing && e.draft.is_some())
            else {
                return Ok(false);
            };
            e.finish_text(&value)?;
            Ok(true)
        })?;
        self.text.take();
        if !committed {
            return Ok(());
        }
        if !cfg!(test) {
            unsafe {
                let _ = SetFocus(Some(self.hwnd));
            }
        }
        self.with_session(|s| {
            s.persist()?;
            if s.view.editor.is_none() {
                return Err("text commit failed".into());
            }
            Ok(())
        })
    }
    pub(super) fn finish_draft(&self) -> Result<bool> {
        if let Err(error) = self.commit_text() {
            if self.text.borrow().is_none() {
                log::recovered(format!("history text: {error}"));
            } else {
                self.with_session(|s| {
                    s.view.notify("Too large. Shift+Esc discards the draft.");
                    Ok(())
                })?;
                self.restore_text_focus();
            }
            return Ok(false);
        }
        Ok(true)
    }
    pub(super) fn text_key(&self, msg: &mut MSG) -> Result<bool> {
        if msg.message != WM_KEYDOWN || self.text.borrow().is_none() {
            return Ok(false);
        }
        self.route_text_key(msg, unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0)
    }
    fn route_text_key(&self, msg: &mut MSG, ctrl: bool) -> Result<bool> {
        let Some(child) = self.text.borrow().as_ref().map(|t| t.hwnd) else {
            return Ok(false);
        };
        if msg.hwnd == self.hwnd {
            self.restore_text_focus();
            msg.hwnd = child;
        }
        if msg.hwnd != child {
            return Ok(false);
        }
        let key = VIRTUAL_KEY(msg.wParam.0 as u16);
        if key == VK_ESCAPE && unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0 {
            self.with_session(|s| {
                if let Some(e) = s.view.editor.as_mut() {
                    e.clear_selection();
                }
                Ok(())
            })?;
            self.text.take();
            if !cfg!(test) {
                unsafe {
                    let _ = SetFocus(Some(self.hwnd));
                }
            }
            self.service(SIZE_CHANGED)?;
            return Ok(true);
        }
        if ctrl && key == VK_S {
            return Ok(true);
        }
        // Native EDIT handles copy, selection, composition and undo.
        if key != VK_ESCAPE && !(ctrl && key == VK_RETURN) {
            return Ok(false);
        }
        self.finish_draft()?;
        self.service(SIZE_CHANGED)?;
        Ok(true)
    }
}

#[cfg(test)]
fn hidden_editor() -> (Box<Window>, crate::history::files::Temp) {
    use crate::{
        history::files::{Key, Temp},
        library::{canvas::Canvas, editor::*},
    };
    let temp = Temp::new();
    let window = Window::new(Area::new(0, 0, 800, 600)).unwrap();
    let key = Key {
        ticks: 133000000000000001,
        width: 640,
        height: 480,
    };
    let mut view = View::default();
    view.grid.layout(800, 600, 120);
    view.grid.update(vec![key]);
    view.canvas = Some(Canvas::default());
    let mut ed = Editor::new(key, Doc::default());
    ed.choose(Tool::Text);
    let mut mark = Mark::new(Tool::Text, (32, 34), (310, 130), ed.style);
    mark.text = "Écran\n日本語 🦀".into();
    ed.draft = Some(mark.clone());
    ed.typing = true;
    view.editor = Some(ed);
    view.docs.insert(key, Loaded::default());
    window.update_text(&view).unwrap();
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(window.text.borrow().as_ref().unwrap().hwnd, &mut buf) };
    assert_eq!(
        String::from_utf16(&buf[..n as usize]).unwrap(),
        "Écran\r\n日本語 🦀"
    );
    let folder = Arc::new(Folder::open(&temp.0).unwrap());
    window.session.replace(Some(Session {
        last_mark_delete: None,
        hwnd: window.hwnd,
        view,
        folder: folder.clone(),
        shared: Arc::default(),
        loader: Loader::new(temp.0.clone(), HWND::default()).unwrap(),
        actions: Default::default(),
        last: Default::default(),
    }));
    (window, temp)
}
#[test]
fn hidden_edit_control_keeps_unicode_on_failed_write() {
    let (window, _temp) = hidden_editor();
    let (folder, key) = window
        .with_session(|s| Ok((s.folder.clone(), s.view.grid.key().unwrap())))
        .unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let _lock = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(folder.path(key, false))
        .unwrap();
    window.commit_text().unwrap();
    window
        .with_session(|s| {
            assert!(s.drain_edits().is_err());
            assert_eq!(s.view.docs[&key].doc.0[0].text.as_ref(), "Écran\n日本語 🦀");
            assert!(s.view.saves.pending.contains_key(&key));
            Ok(())
        })
        .unwrap();
    assert!(window.text.borrow().is_none());
    assert!(folder.read_marks(key).unwrap().is_none());
    assert!(!unsafe { IsWindowVisible(window.hwnd) }.as_bool());
}

#[cfg(test)]
mod draft_focus_tests {
    use super::*;
    #[test]
    fn focus_and_stale_draft() {
        let (w, _temp) = hidden_editor();
        let child = w.text.borrow().as_ref().unwrap().hwnd;
        for vk in [VK_V, VK_DELETE, VK_A] {
            let mut msg = MSG {
                hwnd: w.hwnd,
                message: WM_KEYDOWN,
                wParam: WPARAM(vk.0 as usize),
                ..Default::default()
            };
            assert!(w.route_text_key(&mut msg, false).unwrap() || msg.hwnd == child);
        }
        w.with_session(|s| {
            let e = s.view.editor.as_mut().unwrap();
            assert!(e.typing && e.draft.is_some());
            e.clear_selection();
            w.update_text(&s.view)
        })
        .unwrap();
        assert!(w.text.borrow().is_none());
        assert!(w.commit_text().is_ok());
    }
    #[test]
    fn oversized_draft_blocks_navigation() {
        use crate::library::editor::{Doc, Mark, Tool};
        let (w, _temp) = hidden_editor();
        w.with_session(|s| {
            let e = s.view.editor.as_mut().unwrap();
            e.changes.apply(Doc(vec![Mark::new(
                Tool::Crop,
                (30, 30),
                (55, 60),
                e.style,
            )]));
            Ok(())
        })
        .unwrap();
        assert!(!w.finish_draft().unwrap());
        assert!(w.text.borrow().is_some());
        w.with_session(|s| {
            assert!(s.view.editor.as_ref().unwrap().typing);
            assert!(s.view.notice.unwrap().0.contains("Shift+Esc"));
            Ok(())
        })
        .unwrap();
    }
    #[test]
    fn native_copy_keeps_draft() {
        let (w, _temp) = hidden_editor();
        let child = w.text.borrow().as_ref().unwrap().hwnd;
        for vk in [VK_C, VK_S] {
            let mut msg = MSG {
                hwnd: child,
                message: WM_KEYDOWN,
                wParam: WPARAM(vk.0 as usize),
                ..Default::default()
            };
            let handled = w.route_text_key(&mut msg, true).unwrap();
            assert_eq!(handled, vk == VK_S);
            assert_eq!(msg.hwnd, child);
            assert!(w.text.borrow().is_some());
        }
    }
    #[test]
    fn font_tracks_dpi() {
        let (w, _temp) = hidden_editor();
        let font = w.text.borrow().as_ref().unwrap().font;
        w.with_session(|s| {
            s.view.grid.layout(1024, 768, 144);
            w.update_text(&s.view)
        })
        .unwrap();
        assert_ne!(font, w.text.borrow().as_ref().unwrap().font);
    }
}

#[test]
fn quit_drains_before_text_error() {
    use crate::library::editor::{self, Doc, Loaded, Mark, Tool};
    let (w, temp) = hidden_editor();
    let (folder, key, doc) = w
        .with_session(|s| {
            let e = s.view.editor.as_mut().unwrap();
            e.changes.apply(Doc(vec![Mark::new(
                Tool::Crop,
                (30, 30),
                (55, 60),
                e.style,
            )]));
            let key = crate::history::files::Key {
                ticks: e.key.ticks - 1,
                ..e.key
            };
            fs::write(s.folder.path(key, false), b"original")?;
            let doc = Doc(vec![Mark::new(Tool::Box, (1, 2), (20, 30), e.style)]);
            s.view.docs.insert(
                key,
                Loaded {
                    doc: doc.clone(),
                    ..Default::default()
                },
            );
            s.view.saves.pending.insert(key, Instant::now());
            s.shared.stopping.store(true, Ordering::Release);
            Ok((s.folder.clone(), key, doc))
        })
        .unwrap();
    assert!(w.finish(&temp.0.join("settings")).is_err());
    assert_eq!(editor::load(&folder, key).doc, doc);
}

#[test]
fn update_save_blocks_when_edit_cannot_save_and_closes_when_clean() {
    use std::os::windows::fs::OpenOptionsExt;
    let (w, _temp) = hidden_editor();
    let (folder, key) = w
        .with_session(|s| Ok((s.folder.clone(), s.view.grid.key().unwrap())))
        .unwrap();
    // Lock the image file exclusively so saving edits fails.
    let lock = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(folder.path(key, false))
        .unwrap();
    unsafe {
        proc(w.hwnd, crate::update::SAVE, WPARAM(0), LPARAM(0));
    }
    assert!(!w.closing.get());
    w.with_session(|s| {
        assert_eq!(
            s.view.notice.map(|n| n.0),
            Some("Cannot update. Save edits first.")
        );
        Ok(())
    })
    .unwrap();
    drop(lock);
    // Once unlocked, update SAVE commits pending edits and closes History normally.
    unsafe {
        proc(w.hwnd, crate::update::SAVE, WPARAM(0), LPARAM(0));
    }
    assert!(w.closing.get());
    assert!(folder.read_marks(key).unwrap().is_some());
}

#[test]
fn update_save_refuses_in_memory_captures_and_modal_dialogs() {
    let (w, _temp) = hidden_editor();
    let key = w.with_session(|s| Ok(s.view.grid.key().unwrap())).unwrap();
    // 1. In-memory capture (history=off, after_editor=on) must not be discarded.
    w.with_session(|s| {
        s.shared
            .session
            .lock()
            .unwrap()
            .insert(key, crate::history::files::SessionImage::new(vec![1, 2, 3]));
        Ok(())
    })
    .unwrap();
    unsafe {
        proc(w.hwnd, crate::update::SAVE, WPARAM(0), LPARAM(0));
    }
    assert!(!w.closing.get());
    w.with_session(|s| {
        assert_eq!(
            s.view.notice.map(|n| n.0),
            Some("Save your captures first.")
        );
        assert!(!s.shared.session.lock().unwrap().is_empty());
        s.shared.session.lock().unwrap().clear();
        Ok(())
    })
    .unwrap();

    // 2. Active modal dialog (Save As) must refuse SAVE.
    w.modal.set(true);
    unsafe {
        proc(w.hwnd, crate::update::SAVE, WPARAM(0), LPARAM(0));
    }
    assert!(!w.closing.get());
    w.with_session(|s| {
        assert_eq!(
            s.view.notice.map(|n| n.0),
            Some("Finish saving before updating.")
        );
        Ok(())
    })
    .unwrap();
    w.modal.set(false);
}

pub(crate) mod actions;
mod canvas;
pub(crate) mod editor;
pub(crate) mod layout;
mod loader;
pub(crate) mod paint;
pub(crate) mod picker;
#[cfg(test)]
mod samples;
mod saves;
mod window;
pub use window::{CHANGED, DONE, PICK_DONE};

use crate::{
    Result,
    history::{
        Shared,
        files::{Folder, Key},
    },
};
use canvas::Canvas;
use editor::{Editor, Tool, bar::Bar};
use layout::{Action, Area, Grid};
use loader::Loader;
use screenz_core::Bgra8Image;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

fn claim(shared: &Shared) -> bool {
    shared
        .window
        .compare_exchange(0, -1, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
}

fn closed(shared: &Shared) -> bool {
    *shared.pinned.lock().unwrap_or_else(|e| e.into_inner()) = None;
    {
        let deferred = shared.deferred.lock().unwrap();
        let show = shared.show.lock().unwrap();
        if deferred.is_none() && show.is_none() {
            shared.session.lock().unwrap().clear();
        }
    }
    shared.window.store(0, Ordering::Release);
    shared.requested.load(Ordering::Acquire)
        && !shared.stopping.load(Ordering::Acquire)
        && claim(shared)
}

pub fn open(shared: Arc<Shared>, hotkey: String) -> Result<()> {
    shared.requested.store(true, Ordering::Release);
    if !claim(&shared) {
        return shared.post(&shared.window, window::FRONT);
    }
    let state = shared.clone();
    if let Err(e) = shared.spawn("Screenz history window", move || {
        loop {
            state.requested.store(false, Ordering::Release);
            if let Err(error) = crate::history::directory()
                .and_then(|dir| window::run(dir, &state, hotkey.clone(), None))
            {
                crate::log::record(format!("history window: {error}"));
            }
            if !closed(&state) {
                break;
            }
        }
    }) {
        if shared.deferred.lock().unwrap().is_none() && shared.show.lock().unwrap().is_none() {
            shared.session.lock().unwrap().clear();
        }
        shared.window.store(0, Ordering::Release);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unhandled_front_during_close_reopens_once() {
        let shared = Shared::default();
        assert!(claim(&shared));
        shared.requested.store(true, Ordering::Release);
        assert!(!claim(&shared));
        assert!(closed(&shared));
        shared.requested.store(false, Ordering::Release);
        assert!(!closed(&shared));
        assert!(claim(&shared));
        shared.requested.store(true, Ordering::Release);
        shared.stopping.store(true, Ordering::Release);
        assert!(!closed(&shared));
    }
}

#[derive(Default)]
struct View {
    saves: saves::Saves,
    grid: Grid,
    canvas: Option<Canvas>,
    thumbs: HashMap<Key, Option<Bgra8Image>>,
    large: Option<(Key, Option<Arc<Bgra8Image>>)>,
    docs: HashMap<Key, editor::Loaded>,
    shared_keys: HashMap<Key, bool>,
    editor: Option<Editor>,
    loading_tool: Option<(Key, Tool)>,
    previous: HashMap<Key, editor::Changes>,
    button: Option<Action>,
    pressed: Option<Action>,
    focus: Option<Action>,
    notice: Option<(&'static str, Instant)>,
    empty: String,
}

impl View {
    fn canvas_area(&self) -> Area {
        let mut r = self.grid.viewport.inset(self.grid.dp(16));
        let extra = if self.grid.second_row() {
            self.grid.dp(52)
        } else {
            0
        };
        r.y += extra;
        r.h = (r.h - self.grid.dp(52) - extra).max(1);
        r
    }
    fn full(&self) -> Option<&Arc<Bgra8Image>> {
        self.large
            .as_ref()
            .filter(|(key, _)| Some(*key) == self.grid.key())?
            .1
            .as_ref()
    }
    fn unavailable(&self) -> bool {
        matches!(&self.large,Some((key,None)) if Some(*key)==self.grid.key())
    }
    fn sync(&mut self, loader: &mut Loader, shared: &Shared) {
        let key = self.grid.key();
        self.bind();
        *shared.pinned.lock().unwrap_or_else(|e| e.into_inner()) = key;
        if let Some(key) = key
            && self.canvas.is_some()
        {
            if self.large.as_ref().is_some_and(|(k, _)| *k != key) {
                self.large = None
            }
            loader.set(vec![(key, false)], |_| self.large.is_none());
        } else {
            self.large = None;
            self.canvas = None;
            let visible = self
                .grid
                .visible()
                .map(|(i, _)| (self.grid.items[i].key, true))
                .collect::<Vec<_>>();
            self.docs.retain(|k, _| {
                self.saves.pending.contains_key(k)
                    || Some(*k) == key
                    || visible.contains(&(*k, true))
            });
            self.thumbs.retain(|k, _| visible.contains(&(*k, true)));
            loader.set(visible, |(k, _)| {
                !self.saves.pending.contains_key(k) && !self.thumbs.contains_key(k)
            });
        }
    }
    fn receive(&mut self, loader: &Loader) -> bool {
        let mut changed = false;
        while let Ok((generation, (key, thumb), image)) = loader.rx.try_recv() {
            if generation != loader.generation {
                continue;
            }
            if thumb
                && !self.saves.pending.contains_key(&key)
                && self.canvas.is_none()
                && self
                    .grid
                    .visible()
                    .any(|(i, _)| self.grid.items[i].key == key)
            {
                self.thumbs.insert(
                    key,
                    image.map(|(image, doc)| {
                        self.docs.insert(key, doc);
                        image
                    }),
                );
                changed = true;
            } else if !thumb && self.canvas.is_some() && self.grid.key() == Some(key) {
                self.large = Some((
                    key,
                    image.map(|(image, doc)| {
                        if !self.saves.pending.contains_key(&key) {
                            if doc.damaged {
                                self.notify("Unreadable edits · original only");
                            }
                            self.docs.insert(key, doc);
                        }
                        Arc::new(image)
                    }),
                ));
                changed = true;
            }
        }
        changed
    }
    fn bind(&mut self) {
        let key = self.grid.key();
        if self.editor.as_ref().is_some_and(|e| Some(e.key) != key)
            && let Some(e) = self.editor.take()
        {
            self.loading_tool = Some((e.key, e.tool));
            if !e.changes.undo.is_empty() || !e.changes.redo.is_empty() {
                self.previous.insert(e.key, e.changes);
            }
        }
        if let (Some(key), Some(_)) = (key, &self.canvas) {
            if let Some((previous, tool)) = &mut self.loading_tool
                && *previous != key
            {
                *previous = key;
                if *tool == Tool::Crop {
                    *tool = Tool::Select;
                }
            }
            if self.full().is_none() {
                self.loading_tool.get_or_insert((key, Tool::Select));
                return;
            }
        } else {
            self.loading_tool = None;
        }
        if let Some(key) = key
            && let Some(data) = self.docs.get(&key)
        {
            if self
                .editor
                .as_ref()
                .is_none_or(|e| e.changes.doc != data.doc)
            {
                let mut editor = Editor::new(key, data.doc.clone());
                if let Some(history) = self.previous.remove(&key)
                    && history.doc == data.doc
                {
                    editor.changes = history
                }
                self.editor = Some(editor);
            }
            if let Some(e) = &mut self.editor {
                if self.canvas.is_none() {
                    e.choose(Tool::Select);
                    e.backing.take();
                    e.hot = None;
                    e.pressed = None;
                    e.focus = None;
                    e.color_panel = None;
                    e.pick_requested = false;
                } else if let Some((_, tool)) = self.loading_tool.take() {
                    e.choose(tool);
                }
            }
        }
    }
    fn notify(&mut self, text: &'static str) {
        self.notice = Some((text, Instant::now() + Duration::from_millis(1600)))
    }
    fn clear_focus(&mut self) -> bool {
        let mut cleared = self.focus.take().is_some();
        if let Some(e) = &mut self.editor {
            cleared |= e.focus.take().is_some();
        }
        cleared
    }
    fn move_by(&mut self, delta: isize) {
        self.clear_focus();
        self.grid
            .select(self.grid.selected.saturating_add_signed(delta));
        if self.canvas.is_some() {
            self.canvas = Some(Canvas::default())
        }
    }
    pub(super) fn share_enabled(&self) -> bool {
        crate::share::active_config().enabled
    }
    pub(super) fn selected_shared(&self) -> bool {
        self.grid
            .key()
            .and_then(|k| self.shared_keys.get(&k).copied())
            .unwrap_or(false)
    }
    fn button_at(&self, p: (i32, i32)) -> Option<Action> {
        if self.canvas.is_none()
            && self
                .grid
                .install_button()
                .is_some_and(|(a, _)| a.contains(p))
        {
            return Some(Action::Install);
        }
        if self.canvas.is_none() && self.grid.gear().contains(p) {
            return Some(Action::Settings);
        }
        if self.grid.items.is_empty() {
            return None;
        }
        self.grid
            .buttons_with_share(
                self.canvas.is_some(),
                self.share_enabled(),
                self.selected_shared(),
            )
            .into_iter()
            .find_map(|(action, r)| r.contains(p).then_some(action))
    }
}

enum Command {
    Menu(Key),
    Save(Key, String, PathBuf),
    Delete(Key),
    Copy(Key, usize),
    CopyPath(Key),
    Share(Key),
    DeleteShare(Key),
    Pick,
}
#[derive(Default)]
struct Actions {
    command: Option<Command>,
    response: Option<std::sync::mpsc::Receiver<&'static str>>,
    pick_rx: Option<std::sync::mpsc::Receiver<picker::PickOutcome>>,
}

struct Session {
    last_mark_delete: Option<Instant>,
    actions: Actions,
    hwnd: HWND,
    folder: Arc<Folder>,
    shared: Arc<Shared>,
    view: View,
    loader: Loader,
    last: PathBuf,
}

impl Session {
    fn persist(&mut self) -> Result<()> {
        let v = &mut self.view;
        if let Some(message) = v.editor.as_mut().and_then(|e| e.warning.take()) {
            v.notify(message);
        }
        let Some(e) = v.editor.as_ref() else {
            return Ok(());
        };
        let key = e.key;
        let Some(data) = v.docs.get(&key) else {
            return Ok(());
        };
        if e.changes.doc == data.doc {
            return Ok(());
        }
        if data.damaged {
            return Err("edits are read-only".into());
        }
        let doc = e.changes.doc.clone();
        v.queue_edit(key);
        v.docs.insert(
            key,
            editor::Loaded {
                doc,
                ..Default::default()
            },
        );
        v.thumbs.remove(&key);
        self.loader.invalidate();
        self.advance_saves();
        Ok(())
    }
    fn refresh(&mut self) -> Result<()> {
        self.shared.changed.store(false, Ordering::Release);
        self.view.shared_keys.clear();
        self.view.grid.update(self.folder.scan()?);
        self.view.clear_focus();
        self.open_pending();
        Ok(())
    }
    fn open_pending(&mut self) {
        let v = &mut self.view;
        let mut pending = self.shared.show.lock().unwrap();
        if let Some(key) = *pending
            && let Some(i) = v.grid.items.iter().position(|item| item.key == key)
        {
            pending.take();
            if v.editor
                .as_ref()
                .is_some_and(|e| e.draft.is_some() || e.dragging())
            {
                v.notify("Capture ready. Finish the edit first");
            } else {
                v.grid.select(i);
                v.canvas = Some(Canvas::default());
                v.clear_focus();
                if self.shared.session.lock().unwrap().contains_key(&key) {
                    v.notify("History off. Save as to keep this capture.")
                }
            }
        }
    }
    fn menu_action(&mut self, key: Key, action: Action) -> Result<()> {
        if self.view.grid.key() == Some(key) {
            self.action(action)?;
            self.persist()
        } else {
            self.view.notify("Selection changed");
            Ok(())
        }
    }
    fn action(&mut self, action: Action) -> Result<()> {
        use Action::*;
        self.view.clear_focus();
        if action == Install {
            return crate::update::request_with(crate::update::INSTALL, 1);
        }
        if action == Settings {
            return self.shared.post(&self.shared.tab, crate::tab::SETTINGS);
        }
        let v = &mut self.view;
        let Some(key) = v.grid.key() else {
            return Ok(());
        };
        if matches!(action, Copy | Save)
            && let Some(e) = &v.editor
            && (e.draft.is_some() || e.dragging())
        {
            v.notify("Finish the edit first");
            return Ok(());
        }
        match action {
            Settings | Install => unreachable!(),
            Reset => {
                if let Some(e) = &mut v.editor {
                    e.remove_all();
                }
            }
            Back => {
                v.canvas = None;
                v.clear_focus();
            }
            Prev => v.move_by(-1),
            Next => v.move_by(1),
            Fit | Actual => {
                v.canvas = Some(Canvas {
                    actual: action == Actual,
                    ..Default::default()
                })
            }
            Copy | CopyPath | Save | Delete | Share | DeleteShare
                if self.actions.response.is_some() =>
            {
                v.notify("Action in progress")
            }
            Copy => self.actions.command = Some(Command::Copy(key, self.shared.capture_number())),
            CopyPath => self.actions.command = Some(Command::CopyPath(key)),
            Share => self.actions.command = Some(Command::Share(key)),
            DeleteShare => self.actions.command = Some(Command::DeleteShare(key)),
            Save => {
                self.actions.command = Some(Command::Save(
                    key,
                    v.grid.items[v.grid.selected].stamp.clone(),
                    self.last.clone(),
                ))
            }
            Delete if v.saves.pending.contains_key(&key) => v.notify("Finish saving edits first"),
            Delete if self.shared.session.lock().unwrap().remove(&key).is_some() => {
                self.refresh()?;
            }
            Delete => self.actions.command = Some(Command::Delete(key)),
        }
        Ok(())
    }
    #[cfg(test)]
    fn key(&mut self, vk: VIRTUAL_KEY, ctrl: bool) -> Result<bool> {
        let shift = unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0;
        self.key_with_shift(vk, ctrl, shift)
    }
    fn key_with_shift(&mut self, vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> Result<bool> {
        let single = self.view.canvas.is_some();
        if single && let Some(e) = &mut self.view.editor {
            if vk == VK_ESCAPE && e.color_panel.is_some() {
                e.color_panel = None;
                return Ok(true);
            }
            if vk == VK_I && !ctrl && !e.typing {
                e.color_panel = None;
                e.popup = false;
                e.pick_requested = true;
                return Ok(true);
            }
        }
        let edit_key = single && self.view.full().is_some() || ctrl && matches!(vk, VK_Z | VK_Y);
        if edit_key
            && let Some(e) = &mut self.view.editor
            && !self.view.docs.get(&e.key).is_some_and(|d| d.damaged)
        {
            let marks = e.changes.doc.0.len();
            if e.key(vk, ctrl) {
                if vk == VK_DELETE && e.changes.doc.0.len() < marks {
                    self.last_mark_delete = Some(Instant::now());
                }
                if !e.dragging() && unsafe { GetCapture() } == self.hwnd {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                return Ok(true);
            }
        }
        if vk == VK_DELETE
            && ((single && (ctrl || self.view.editor.is_none()))
                || self
                    .last_mark_delete
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(700)))
        {
            return Ok(true);
        }
        if vk == VK_TAB {
            self.cycle_focus(!shift);
            return Ok(true);
        }
        if matches!(vk, VK_SPACE | VK_RETURN) && self.activate_focus()? {
            return Ok(true);
        }
        let grid = &self.view.grid;
        let row = if single { 1 } else { grid.cols as isize };
        let page = if single {
            1
        } else {
            grid.visible().count().max(1) as isize
        };
        match vk {
            VK_ESCAPE if !single => unsafe {
                PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))?
            },
            VK_ESCAPE => {
                self.view.canvas = None;
                self.view.clear_focus();
            }
            VK_RETURN if !single && grid.key().is_some() => {
                self.view.canvas = Some(Canvas::default());
                self.view.clear_focus();
            }
            VK_OEM_COMMA if ctrl => self.action(Action::Settings)?,
            VK_C if ctrl && shift => self.action(Action::CopyPath)?,
            VK_U if ctrl && shift && self.view.share_enabled() => self.action(Action::Share)?,
            VK_C if ctrl => self.action(Action::Copy)?,
            VK_S if ctrl => self.action(Action::Save)?,
            VK_DELETE => self.action(Action::Delete)?,
            VK_LEFT => self.view.move_by(-1),
            VK_RIGHT => self.view.move_by(1),
            VK_UP => self.view.move_by(-row),
            VK_DOWN => self.view.move_by(row),
            VK_HOME => self.view.move_by(-(grid.selected as isize)),
            VK_END => self.view.move_by(grid.items.len() as isize),
            VK_PRIOR => self.view.move_by(-page),
            VK_NEXT => self.view.move_by(page),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn input(&mut self, msg: &MSG) -> Result<bool> {
        let changed = self.route(msg)?;
        if self.view.editor.as_mut().is_some_and(|e| {
            let req = std::mem::take(&mut e.pick_requested);
            if req {
                e.pressed = None;
                e.hot = None;
            }
            req
        }) {
            self.actions.command = Some(Command::Pick);
        }
        if self.actions.command.is_some() {
            self.view.clear_focus();
        }
        if changed {
            self.persist()?;
        }
        Ok(changed)
    }
    fn route(&mut self, msg: &MSG) -> Result<bool> {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0.into()) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0;
        self.route_with_mods(msg, ctrl, shift)
    }
    fn route_with_mods(&mut self, msg: &MSG, ctrl: bool, shift: bool) -> Result<bool> {
        // One rule for keyboard button focus: valid only directly after Tab or Shift+Tab.
        // Every mouse press, wheel, window focus loss, command, or other handled key clears it;
        // modifier keys alone do not. Repeated Enter/Space are ignored so held keys cannot repeat.
        match msg.message {
            WM_KILLFOCUS | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_NCMBUTTONDOWN
            | WM_NCXBUTTONDOWN | WM_XBUTTONDOWN | WM_ENTERMENULOOP | WM_INITMENUPOPUP
            | WM_SYSCOMMAND => Ok(self.view.clear_focus()),
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN
            | WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let cleared = self.view.clear_focus();
                if matches!(
                    msg.message,
                    WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_MOUSEHWHEEL
                ) {
                    return Ok(cleared);
                }
                Ok(self.route_inner(msg)? || cleared)
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
                if is_modifier_key(vk) {
                    return Ok(false);
                }
                let repeated = msg.lParam.0 & (1 << 30) != 0;
                if repeated
                    && (matches!(vk, VK_DELETE | VK_RETURN | VK_SPACE)
                        || (self.view.canvas.is_none() && vk == VK_ESCAPE))
                {
                    return Ok(false);
                }
                let handled = self.key_with_shift(vk, ctrl, shift)?;
                if handled && vk != VK_TAB {
                    self.view.clear_focus();
                }
                Ok(handled)
            }
            _ => self.route_inner(msg),
        }
    }
    fn route_inner(&mut self, msg: &MSG) -> Result<bool> {
        let point = (
            msg.lParam.0 as i16 as i32,
            (msg.lParam.0 >> 16) as i16 as i32,
        );
        let v = &mut self.view;
        if v.canvas.is_some()
            && msg.message == WM_LBUTTONDOWN
            && let Some((_, tool)) = &mut v.loading_tool
            && let Some(editor::bar::Button::Tool(t)) = Bar::new(&v.grid).hit(point, false)
        {
            *tool = t;
            return Ok(true);
        }
        if v.canvas.is_some()
            && matches!(msg.message, WM_LBUTTONDOWN | WM_LBUTTONDBLCLK)
            && let Some(e) = &mut v.editor
            && e.color_panel.is_some()
        {
            let layout = Bar::new(&v.grid).color_panel_layout(&v.grid);
            if let Some(panel) = &mut e.color_panel {
                if let Some(btn) = panel.hit(layout, point) {
                    panel.pressed = Some(btn);
                    if msg.message == WM_LBUTTONDOWN {
                        let mut clip = crate::clipboard::WinClipboard { owner: self.hwnd };
                        if panel.copy(btn, Instant::now(), &mut clip).is_err() {
                            v.notify("Copy failed");
                        }
                    }
                    return Ok(true);
                }
                if layout.box_r.contains(point) {
                    return Ok(true);
                }
            }
            e.color_panel = None;
            return Ok(true);
        }
        if v.canvas.is_some()
            && v.full().is_some()
            && msg.message == WM_LBUTTONDOWN
            && let Some(e) = &mut v.editor
        {
            let open = e.popup;
            if let Some(button) = Bar::new(&v.grid).hit(point, open) {
                if button == editor::bar::Button::Eyedropper {
                    e.pressed = None;
                    e.button(button);
                } else {
                    e.pressed = Some(button);
                    if v.docs.get(&e.key).is_some_and(|d| d.damaged) {
                        v.notify("Unreadable edits · original only")
                    } else if !open
                        || matches!(
                            button,
                            editor::bar::Button::Width(_)
                                | editor::bar::Button::Color(_)
                                | editor::bar::Button::Tool(_)
                        )
                    {
                        e.button(button)
                    } else {
                        e.popup = false
                    }
                }
                return Ok(true);
            }
            if open {
                e.popup = false;
                if Bar::new(&v.grid).menu.contains(point) || !v.canvas_area().contains(point) {
                    return Ok(true);
                }
            }
        }
        match msg.message {
            WM_MOUSEWHEEL if v.canvas.is_none() => {
                let delta = (msg.wParam.0 >> 16) as i16 as i32;
                v.grid.offset = (v.grid.offset - delta * v.grid.dp(88) / 120).clamp(0, v.grid.max);
                v.grid.hover = None;
            }
            WM_LBUTTONUP => {
                let mut released = v.pressed.take().is_some();
                if let Some(e) = &mut v.editor {
                    released |= e.pressed.take().is_some();
                    if let Some(panel) = &mut e.color_panel {
                        released |= panel.pressed.take().is_some();
                    }
                }
                let area = v.canvas_area();
                if let (Some(c), Some(e)) = (&v.canvas, &mut v.editor)
                    && e.dragging()
                {
                    e.release(e.map(c, area), point);
                    if unsafe { GetCapture() } == self.hwnd {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                    return Ok(true);
                }
                if let Some(canvas) = &mut v.canvas
                    && canvas.drag.take().is_some()
                    && unsafe { GetCapture() } == self.hwnd
                {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                return Ok(released);
            }
            WM_MOUSEMOVE => {
                let area = v.canvas_area();
                let mut tool_changed = false;
                if let (Some(c), Some(e)) = (&v.canvas, &mut v.editor) {
                    if e.dragging() {
                        e.hot = None;
                        e.motion(e.map(c, area), point);
                        return Ok(true);
                    }
                    let bar = Bar::new(&v.grid);
                    if let Some(panel) = &mut e.color_panel {
                        let layout = bar.color_panel_layout(&v.grid);
                        let p_hot = panel.hit(layout, point);
                        if panel.hot != p_hot {
                            panel.hot = p_hot;
                            tool_changed = true;
                        }
                        if layout.box_r.contains(point) {
                            if e.hot.is_some() {
                                e.hot = None;
                                tool_changed = true;
                            }
                        } else {
                            let hot = bar.hit(point, e.popup);
                            tool_changed |= e.hot != hot;
                            e.hot = hot;
                        }
                    } else {
                        let hot = bar.hit(point, e.popup);
                        tool_changed = e.hot != hot;
                        e.hot = hot;
                    }
                }
                if let Some(c) = &mut v.canvas
                    && c.drag.is_some()
                    && let Some(key) = v.grid.key()
                {
                    let r = v
                        .editor
                        .as_ref()
                        .map_or_else(|| editor::bounds(key), Editor::region);
                    c.move_to(point, area, r.w as u32, r.h as u32);
                } else {
                    let hover = if v.canvas.is_none() {
                        v.grid.hit(point)
                    } else {
                        None
                    };
                    let button = v.button_at(point);
                    if !tool_changed && hover == v.grid.hover && button == v.button {
                        return Ok(false);
                    }
                    v.grid.hover = hover;
                    v.button = button;
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        ..Default::default()
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut track);
                    }
                }
            }
            0x02a3 => {
                if let Some(e) = &mut v.editor {
                    e.hot = None;
                    e.pressed = None;
                    if let Some(panel) = &mut e.color_panel {
                        panel.hot = None;
                        panel.pressed = None;
                    }
                }
                v.grid.hover = None;
                v.button = None;
                v.pressed = None;
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONUP => {
                if msg.message == WM_RBUTTONUP
                    && let Some(e) = &mut v.editor
                    && (e.popup || e.color_panel.is_some())
                {
                    e.popup = false;
                    e.color_panel = None;
                    return Ok(true);
                }
                if msg.message == WM_LBUTTONDBLCLK
                    && v.canvas.is_some()
                    && !v.canvas_area().contains(point)
                {
                    return Ok(false);
                }
                if msg.message == WM_LBUTTONDOWN
                    && let Some(action) = v.button_at(point)
                {
                    v.pressed = Some(action);
                    self.action(action)?;
                    return Ok(true);
                }
                let area = v.canvas_area();
                let loaded = v.full().is_some();
                if v.canvas.is_none() {
                    let Some(i) = v.grid.hit(point) else {
                        return Ok(false);
                    };
                    v.grid.selected = i;
                    if msg.message == WM_LBUTTONDBLCLK {
                        v.canvas = Some(Canvas::default());
                        v.clear_focus();
                    }
                } else if v.canvas_area().contains(point)
                    && let Some(canvas) = &mut v.canvas
                {
                    if loaded
                        && msg.message != WM_RBUTTONUP
                        && let Some(e) = &mut v.editor
                        && !v.docs.get(&e.key).is_some_and(|d| d.damaged)
                        && e.press(
                            e.map(canvas, area),
                            point,
                            v.grid.dp(7),
                            msg.message == WM_LBUTTONDBLCLK,
                        )
                    {
                        if e.dragging() && unsafe { GetCapture() } != self.hwnd {
                            unsafe {
                                SetCapture(self.hwnd);
                            }
                        }
                        return Ok(true);
                    }
                    if msg.message == WM_LBUTTONDBLCLK {
                        canvas.actual = !canvas.actual;
                        canvas.pan = (0, 0);
                    }
                    if msg.message == WM_LBUTTONDOWN && canvas.actual {
                        canvas.drag = Some(point);
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                    }
                }
                v.bind();
                *self.shared.pinned.lock().unwrap_or_else(|e| e.into_inner()) = v.grid.key();
                if msg.message == WM_RBUTTONUP {
                    self.actions.command = v.grid.key().map(Command::Menu);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
    fn cycle_focus(&mut self, forward: bool) {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Target {
            Act(Action),
            Tool(editor::bar::Button),
        }
        let v = &mut self.view;
        let single = v.canvas.is_some();
        let mut list = Vec::new();
        if single {
            list.push(Target::Act(Action::Back));
            if v.editor.is_some() {
                for b in editor::bar::BUTTONS {
                    list.push(Target::Tool(b));
                }
            }
            if !v.grid.items.is_empty() {
                for a in [
                    Action::Copy,
                    Action::CopyPath,
                    Action::Save,
                    Action::Delete,
                    Action::Prev,
                    Action::Fit,
                    Action::Actual,
                    Action::Next,
                ] {
                    list.push(Target::Act(a));
                }
            }
        } else {
            list.push(Target::Act(Action::Settings));
            if v.grid.install_button().is_some() {
                list.push(Target::Act(Action::Install));
            }
            if !v.grid.items.is_empty() {
                for a in [Action::Copy, Action::CopyPath, Action::Save, Action::Delete] {
                    list.push(Target::Act(a));
                }
            }
        }
        if list.is_empty() {
            return;
        }
        let current = v
            .focus
            .map(Target::Act)
            .or_else(|| v.editor.as_ref().and_then(|e| e.focus).map(Target::Tool));
        let next = match current.and_then(|c| list.iter().position(|t| *t == c)) {
            Some(i) if forward => list[(i + 1) % list.len()],
            Some(i) => list[(i + list.len() - 1) % list.len()],
            None if forward => list[0],
            None => *list.last().unwrap(),
        };
        v.focus = None;
        if let Some(e) = &mut v.editor {
            e.focus = None;
        }
        match next {
            Target::Act(a) => v.focus = Some(a),
            Target::Tool(b) => {
                if let Some(e) = &mut v.editor {
                    e.focus = Some(b);
                }
            }
        }
    }
    fn activate_focus(&mut self) -> Result<bool> {
        if let Some(a) = self.view.focus.take() {
            self.view.clear_focus();
            self.action(a)?;
            return Ok(true);
        }
        if let Some(b) = self.view.editor.as_ref().and_then(|e| e.focus) {
            self.view.clear_focus();
            let damaged = self
                .view
                .editor
                .as_ref()
                .is_some_and(|e| self.view.docs.get(&e.key).is_some_and(|d| d.damaged));
            if b != editor::bar::Button::Eyedropper && damaged {
                self.view.notify("Unreadable edits · original only");
            } else if let Some(e) = &mut self.view.editor {
                e.button(b);
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn is_modifier_key(vk: VIRTUAL_KEY) -> bool {
    matches!(
        vk,
        VK_SHIFT
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_CONTROL
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_MENU
            | VK_LMENU
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

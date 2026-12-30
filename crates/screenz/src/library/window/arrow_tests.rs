use super::*;
use crate::history::{
    codec::Codec,
    files::{Key, Temp},
};
use crate::library::{
    Bgra8Image, Canvas,
    editor::{self, Doc, Editor, Tool, bar::Bar},
};
use std::{os::windows::fs::OpenOptionsExt, time::Duration};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_RETURN};
type Point = (i32, i32);

fn post(w: &Window, id: u32, p: Point) {
    let lp = LPARAM(((p.1 as u16 as isize) << 16) | p.0 as u16 as isize);
    unsafe {
        PostMessageW(
            Some(w.hwnd),
            id,
            WPARAM(usize::from(id != WM_LBUTTONUP)),
            lp,
        )
        .unwrap()
    };
}
fn pump(w: &Window) {
    let mut msg = MSG::default();
    while unsafe { PeekMessageW(&mut msg, Some(w.hwnd), 0, 0, PM_REMOVE) }.as_bool() {
        w.dispatch(msg, true).unwrap();
    }
}
fn click(w: &Window, i: usize) {
    let b = Bar::new(&w.session.borrow().as_ref().unwrap().view.grid).tools[i];
    for id in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
        post(w, id, (b.x + b.w / 2, b.y + b.h / 2));
    }
    pump(w);
}
fn fixture(dir: &Temp, width: u32, height: u32, actual: bool) -> (Box<Window>, Key) {
    let w = Window::new(Area::new(20, 20, 1040, 720)).unwrap();
    let folder = Arc::new(Folder::open(&dir.0).unwrap());
    let key = Key {
        ticks: 133000000000000001,
        width,
        height,
    };
    let mut img = Bgra8Image::new_zeroed(width, height).unwrap();
    for p in img.pixels_mut().as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    let img = Arc::new(img);
    let codec = Codec::with_mode(COINIT_APARTMENTTHREADED).unwrap();
    fs::write(
        folder.path(key, false),
        codec
            .encode(&img, crate::history::codec::Format::Png, false)
            .unwrap(),
    )
    .unwrap();
    editor::save(&folder, key, &Doc::default(), Some(&img)).unwrap();
    let mut view = View::default();
    view.grid.update(vec![key]);
    view.large = Some((key, Some(img)));
    view.canvas = Some(Canvas {
        actual,
        ..Default::default()
    });
    view.docs.insert(key, editor::Loaded::default());
    w.session.replace(Some(Session {
        hwnd: w.hwnd,
        shared: Default::default(),
        folder,
        view,
        loader: Loader::new(dir.0.clone(), w.hwnd).unwrap(),
        actions: Default::default(),
        last: Default::default(),
        last_mark_delete: None,
    }));
    w.service(SIZE_CHANGED).unwrap();
    pump(&w);
    assert!(!unsafe { IsWindowVisible(w.hwnd) }.as_bool());
    (w, key)
}
fn map(w: &Window) -> editor::Map {
    let slot = w.session.borrow();
    let v = &slot.as_ref().unwrap().view;
    v.editor
        .as_ref()
        .unwrap()
        .map(v.canvas.as_ref().unwrap(), v.canvas_area())
}
fn run_case(w: &Window, key: Key, case: usize, seed: u32) -> (bool, bool, bool) {
    let (folder, area) = w
        .with_session(|s| {
            let v = &mut s.view;
            v.notice = None;
            v.docs.insert(key, editor::Loaded::default());
            v.editor = Some(Editor::new(key, Doc::default()));
            Ok((s.folder.clone(), v.canvas_area()))
        })
        .unwrap();
    click(w, 2);
    let m = map(w);
    let r = editor::intersect(area, m.target).unwrap();
    let mut p = (r.x + r.w / 3, r.y + r.h / 3);
    let q = (r.x + r.w * 2 / 3, r.y + r.h * 2 / 3);
    let repeat = case == 1 || case == 6;
    if repeat {
        post(w, WM_LBUTTONDOWN, p);
        post(w, WM_MOUSEMOVE, (p.0 + 6, p.1 + 8));
        post(w, WM_MOUSEMOVE, (q.0, p.1));
        post(w, WM_LBUTTONUP, (q.0, p.1));
        if case == 6 {
            p.1 += 30;
            post(w, WM_LBUTTONDOWN, p);
        }
        pump(w);
    }
    if case == 2 {
        click(w, 7);
    }
    if case == 3 {
        assert!(r.x > area.x);
        p.0 = r.x - 1;
    }
    if case != 6 {
        post(w, WM_LBUTTONDOWN, p);
    }
    let first = (p.0 + (q.0 - p.0) / 3, p.1 + (q.1 - p.1) / 3);
    post(w, WM_MOUSEMOVE, first);
    pump(w);
    let started = w
        .with_session(|s| {
            let e = s.view.editor.as_ref().unwrap();
            Ok(e.dragging()
                && e.draft
                    .as_ref()
                    .is_some_and(|d| d.a == m.at(p) && d.b == m.at(first)))
        })
        .unwrap();
    post(w, WM_MOUSEMOVE, ((p.0 + q.0) / 2, (p.1 + q.1) / 2));
    post(w, WM_MOUSEMOVE, (q.0 - 3, q.1 - 4));
    pump(w);
    let lock = if case == 4 || case == 5 {
        let path = if case == 4 {
            folder.path(key, true)
        } else {
            folder.marks_path(key)
        };
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(path)
            .unwrap();
        Some(std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25 + (seed % 46) as u64));
            drop(file);
        }))
    } else {
        None
    };
    post(w, WM_LBUTTONUP, q);
    pump(w);
    let (saved, active) = w
        .with_session(|s| {
            let e = s.view.editor.as_ref().unwrap();
            let marks = &e.changes.doc.0;
            Ok((
                marks.len() == 1 + usize::from(repeat)
                    && marks
                        .last()
                        .is_some_and(|a| a.tool == Tool::Arrow && a.a == m.at(p) && a.b == m.at(q)),
                e.tool == Tool::Arrow,
            ))
        })
        .unwrap();
    if let Some(lock) = lock {
        lock.join().unwrap();
    }
    until(w, |s| s.view.saves.pending.is_empty());
    let stored = editor::load(&folder, key);
    assert!(!stored.damaged);
    assert_eq!(
        stored.doc,
        w.session.borrow().as_ref().unwrap().view.docs[&key].doc
    );
    (started, saved, active)
}

#[test]
fn quick_next_arrow() {
    let d = Temp::new();
    let (w, key) = fixture(&d, 240, 220, false);
    let a = run_case(&w, key, 6, 0);
    let b = run_case(&w, key, 0, 1);
    let c = run_case(&w, key, 0, 2);
    assert_eq!([a, b, c], [(true, true, true); 3]);
}

#[test]
#[ignore = "280 real message-loop trials in hidden History windows"]
fn arrow_message_matrix() {
    let mut scores = [[0; 3]; 7];
    let mut seed = 0x5e77u32;
    for (width, height) in [(240, 220), (280, 490), (320, 1200), (340, 2400)] {
        for actual in [false, true] {
            let d = Temp::new();
            let (w, key) = fixture(&d, width, height, actual);
            for _ in 0..5 {
                for (case, score) in scores.iter_mut().enumerate() {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let (started, saved, active) = run_case(&w, key, case, seed);
                    use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture};
                    if unsafe { GetCapture() } == w.hwnd {
                        unsafe {
                            ReleaseCapture().unwrap();
                        }
                        pump(&w);
                    }
                    score[0] += usize::from(started);
                    score[1] += usize::from(saved);
                    score[2] += usize::from(active);
                }
            }
        }
    }
    println!("draft, committed, tool active: {scores:?}");
    assert_eq!(scores, [[40; 3]; 7]);
}

fn until(w: &Window, ready: impl Fn(&Session) -> bool) {
    let limit = Instant::now() + Duration::from_secs(10);
    loop {
        pump(w);
        if ready(w.session.borrow().as_ref().unwrap()) {
            return;
        }
        assert!(Instant::now() < limit, "save deadline");
        unsafe {
            MsgWaitForMultipleObjectsEx(None, 25, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}
fn draw(w: &Window, tool: usize, offset: i32) {
    click(w, tool);
    let t = map(w).target;
    let p = (t.x + t.w / 4 + offset, t.y + t.h / 4);
    let q = (t.x + 3 * t.w / 4, t.y + 3 * t.h / 4);
    post(w, WM_LBUTTONDOWN, p);
    post(w, WM_MOUSEMOVE, (p.0 + 10, p.1 + 30));
    post(w, WM_LBUTTONUP, q);
    pump(w);
}
#[test]
fn busy_thumbnail_never_exposes_old_preview() {
    let dir = Temp::new();
    let (w, key) = fixture(&dir, 240, 220, false);
    let folder = w.session.borrow().as_ref().unwrap().folder.clone();
    let old = folder.read(key, true).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(folder.path(key, true))
        .unwrap();
    draw(&w, 5, 0);
    until(&w, |s| s.view.notice.is_some());
    assert!(!editor::load(&folder, key).matches_thumbnail(&old));
    w.with_session(|s| {
        assert!(s.view.saves.pending.contains_key(&key));
        s.action(crate::library::Action::Back)
    })
    .unwrap();
    w.service(SIZE_CHANGED).unwrap();
    assert!(
        !w.session
            .borrow()
            .as_ref()
            .unwrap()
            .view
            .thumbs
            .contains_key(&key)
    );
    drop(lock);
    until(&w, |s| {
        s.view.saves.pending.is_empty() && s.view.thumbs.contains_key(&key)
    });
    assert_eq!(editor::load(&folder, key).doc.0[0].tool, Tool::Blur);
    assert!(w.session.borrow().as_ref().unwrap().view.thumbs[&key].is_some());
}
fn lock_marks(folder: &Folder, key: Key) -> fs::File {
    // Seed a valid empty SZM\x01 sidecar so locking it simulates a busy marks file on disk.
    let mut bytes = b"SZM\x01".to_vec();
    bytes.extend(key.ticks.to_le_bytes());
    bytes.extend(0u64.to_le_bytes());
    bytes.extend(key.width.to_le_bytes());
    bytes.extend(key.height.to_le_bytes());
    bytes.extend(0u32.to_le_bytes());
    let sum = screenz_core::history_edits::fnv1a_64(&bytes);
    bytes.extend(sum.to_le_bytes());
    fs::write(folder.marks_path(key), bytes).unwrap();
    fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(folder.marks_path(key))
        .unwrap()
}

#[test]
fn busy_marks_keep_latest_revision_and_export() {
    let dir = Temp::new();
    let out = Temp::new();
    let (w, key) = fixture(&dir, 240, 220, false);
    let folder = w.session.borrow().as_ref().unwrap().folder.clone();
    let lock = lock_marks(&folder, key);
    draw(&w, 2, 0);
    draw(&w, 2, 5);
    until(&w, |s| s.view.notice.is_some());
    let source = w
        .with_session(|s| {
            assert_eq!(s.view.editor.as_ref().unwrap().tool, Tool::Arrow);
            assert_eq!(s.view.docs[&key].doc.0.len(), 2);
            actions::Source::current(&s.view, &s.folder, key)
        })
        .unwrap();
    let path = out.0.join("result.png");
    actions::save(
        &folder,
        key,
        &path,
        crate::history::codec::Format::Png,
        source,
    )
    .unwrap();
    let codec = Codec::with_mode(COINIT_APARTMENTTHREADED).unwrap();
    let result = codec.decode(&fs::read(path).unwrap(), false).unwrap();
    let expected = w
        .with_session(|s| {
            editor::render::Render::new(s.view.full().unwrap(), &s.view.docs[&key].doc)?
                .scaled(240, 220)
        })
        .unwrap();
    assert!(result.pixels() == expected.pixels());
    drop(lock);
    draw(&w, 2, 10);
    until(&w, |s| s.view.saves.pending.is_empty());
    assert_eq!(editor::load(&folder, key).doc.0.len(), 3);
}
#[test]
fn close_retries_failed_save() {
    let dir = Temp::new();
    let (w, key) = fixture(&dir, 240, 220, false);
    let folder = w.session.borrow().as_ref().unwrap().folder.clone();
    let lock = lock_marks(&folder, key);
    draw(&w, 2, 0);
    until(&w, |s| s.view.notice.is_some());
    drop(lock);
    unsafe {
        SendMessageW(w.hwnd, WM_CLOSE, None, None);
    }
    assert!(!w.closing.get());
    until(&w, |_| w.closing.get());
    assert_eq!(editor::load(&folder, key).doc.0.len(), 1);
}
#[test]
fn tall_fit_arrow_has_visible_shaft_and_head() {
    let dir = Temp::new();
    let (w, _) = fixture(&dir, 400, 8000, false);
    click(&w, 2);
    let m = map(&w);
    let r = m.target;
    let x = r.x + r.w / 2;
    post(&w, WM_LBUTTONDOWN, (x, r.y + 20));
    post(&w, WM_MOUSEMOVE, (x, r.bottom() - 25));
    pump(&w);
    let p = w
        .session
        .borrow()
        .as_ref()
        .unwrap()
        .view
        .editor
        .as_ref()
        .unwrap()
        .active()
        .unwrap()
        .b;
    let (x, y) = m.screen(p);
    let img = w.frame.borrow().as_ref().unwrap().pixels();
    let red = |a: i32, b: i32| img.row(b as u32)[a as usize * 4 + 2] > 225;
    assert!((x - 2..=x + 2).filter(|&a| red(a, y - 40)).count() >= 2);
    assert!((x - 8..=x - 3).any(|a| red(a, y - 9)) && (x + 3..=x + 8).any(|a| red(a, y - 9)));
    post(&w, WM_LBUTTONUP, (x, y));
    pump(&w);
    until(&w, |s| s.view.saves.pending.is_empty());
}

#[test]
fn menu_tool_click() {
    let dir = Temp::new();
    let (w, _) = fixture(&dir, 240, 220, false);
    click(&w, 7);
    click(&w, 2);
    let slot = w.session.borrow();
    let e = slot.as_ref().unwrap().view.editor.as_ref().unwrap();
    assert!(!e.popup);
    assert_eq!(e.tool, Tool::Arrow);
}

fn change_capture(loading_click: bool) {
    use crate::library::Action;
    let dir = Temp::new();
    let (w, k) = fixture(&dir, 240, 220, false);
    click(&w, 2);
    w.with_session(|s| {
        let other = Key {
            ticks: k.ticks - 1,
            ..k
        };
        let img = s.view.full().unwrap().clone();
        s.view.grid.update(vec![k, other]);
        s.action(Action::Next)?;
        s.view.bind();
        assert!(s.view.full().is_none());
        if loading_click {
            let b = Bar::new(&s.view.grid).tools[3];
            s.input(&MSG {
                message: WM_LBUTTONDOWN,
                lParam: LPARAM((((b.y + 5) as isize) << 16) | (b.x + 5) as isize),
                ..Default::default()
            })?;
        }
        s.view.docs.insert(other, editor::Loaded::default());
        s.view.large = Some((other, Some(img.clone())));
        s.view.bind();
        let expected = if loading_click {
            Tool::Box
        } else {
            Tool::Arrow
        };
        assert_eq!(s.view.editor.as_ref().unwrap().tool, expected);
        s.action(Action::Prev)?;
        s.view.bind();
        s.view.large = Some((k, Some(img.clone())));
        s.view.bind();
        assert_eq!(s.view.editor.as_ref().unwrap().tool, expected);
        s.view.editor.as_mut().unwrap().choose(Tool::Crop);
        s.action(Action::Next)?;
        s.view.bind();
        s.view.large = Some((other, Some(img)));
        s.view.bind();
        assert_eq!(s.view.editor.as_ref().unwrap().tool, Tool::Select);
        s.view.editor.as_mut().unwrap().choose(Tool::Text);
        s.action(Action::Back)?;
        s.view.bind();
        s.key(VK_RETURN, false)?;
        s.view.bind();
        assert_eq!(s.view.editor.as_ref().unwrap().tool, Tool::Select);
        Ok(())
    })
    .unwrap()
}
#[test]
fn navigation_tool() {
    change_capture(false)
}
#[test]
fn loading_tool_click() {
    change_capture(true)
}

#[test]
fn missing_original() {
    let dir = Temp::new();
    let (w, k) = fixture(&dir, 240, 220, false);
    let folder = w.session.borrow().as_ref().unwrap().folder.clone();
    fs::remove_file(folder.path(k, false)).unwrap();
    draw(&w, 2, 0);
    until(&w, |s| {
        s.view.notice.is_some() || s.view.saves.pending.is_empty()
    });
    assert!(
        w.session
            .borrow()
            .as_ref()
            .unwrap()
            .view
            .saves
            .pending
            .is_empty()
    );
}
fn close_history(w: &Window) {
    unsafe {
        SendMessageW(w.hwnd, WM_CLOSE, None, None);
    }
    pump(w);
}

fn locked_blur(dir: &Temp) -> (Box<Window>, Key, fs::File) {
    let (w, key) = fixture(dir, 240, 220, false);
    let folder = w.session.borrow().as_ref().unwrap().folder.clone();
    let lock = lock_marks(&folder, key);
    draw(&w, 5, 0);
    (w, key, lock)
}

#[test]
fn double_close_retries_short_locks() {
    for ms in [60, 200, 2500] {
        let dir = Temp::new();
        let (w, key, lock) = locked_blur(&dir);
        let folder = w.session.borrow().as_ref().unwrap().folder.clone();
        let start = Instant::now();
        close_history(&w);
        close_history(&w);
        assert!(!w.closing.get(), "{ms} ms");
        until(&w, |_| start.elapsed() >= Duration::from_millis(ms));
        drop(lock);
        until(&w, |_| w.closing.get());
        w.finish(&dir.0.join("settings")).unwrap();
        let saved = editor::load(&folder, key);
        assert_eq!(saved.doc.0.len(), 1);
        assert_eq!(saved.doc.0[0].tool, Tool::Blur);
    }
}

#[test]
fn close_twice() {
    let dir = Temp::new();
    let (w, key, _lock) = locked_blur(&dir);
    let folder = w.session.borrow().as_ref().unwrap().folder.clone();
    until(&w, |s| s.view.notice.is_some());
    close_history(&w);
    // A hidden warning cannot authorize discard even after the save fails.
    let hidden = Instant::now();
    until(&w, |_| hidden.elapsed() >= Duration::from_millis(1050));
    close_history(&w);
    assert!(!w.closing.get());
    // Acknowledge the rendered warning without showing the test window.
    w.session
        .borrow_mut()
        .as_mut()
        .unwrap()
        .view
        .warning_painted(true);
    let start = Instant::now();
    until(&w, |_| start.elapsed() >= Duration::from_millis(200));
    close_history(&w);
    assert!(!w.closing.get());
    until(&w, |_| start.elapsed() >= Duration::from_millis(1100));
    w.with_session(|s| {
        assert!(s.view.notice.unwrap().0.contains("discard"));
        assert!(s.view.saves.pending.contains_key(&key));
        Ok(())
    })
    .unwrap();
    close_history(&w);
    assert!(w.closing.get());
    assert!(
        w.session
            .borrow()
            .as_ref()
            .unwrap()
            .view
            .saves
            .pending
            .is_empty()
    );
    w.finish(&dir.0.join("settings")).unwrap();
    assert_eq!(editor::load(&folder, key).doc, Doc::default());
}

#[test]
fn close_needs_failure() {
    let dir = Temp::new();
    let (w, key) = fixture(&dir, 240, 220, false);
    w.with_session(|s| {
        s.view.queue_edit(key);
        assert!(s.view.request_close());
        s.view.warning_painted(true);
        std::thread::sleep(Duration::from_millis(1050));
        assert!(s.view.request_close());
        assert!(s.view.saves.pending.contains_key(&key));
        Ok(())
    })
    .unwrap();
}

#[test]
fn held_escape_cannot_discard() {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    let dir = Temp::new();
    let (w, key, _lock) = locked_blur(&dir);
    w.session.borrow_mut().as_mut().unwrap().view.canvas = None;
    let esc = |repeat| {
        w.dispatch(
            MSG {
                hwnd: w.hwnd,
                message: WM_KEYDOWN,
                wParam: WPARAM(VK_ESCAPE.0 as usize),
                lParam: LPARAM(if repeat { 1 << 30 } else { 0 }),
                ..Default::default()
            },
            true,
        )
        .unwrap();
        pump(&w);
    };
    esc(false);
    w.session
        .borrow_mut()
        .as_mut()
        .unwrap()
        .view
        .warning_painted(true);
    let start = Instant::now();
    until(&w, |_| start.elapsed() >= Duration::from_millis(1150));
    for _ in 0..4 {
        esc(true);
    }
    assert!(!w.closing.get());
    assert!(
        w.session
            .borrow()
            .as_ref()
            .unwrap()
            .view
            .saves
            .pending
            .contains_key(&key)
    );
    esc(false);
    assert!(w.closing.get());
}

#[test]
fn single_ctrl_delete() {
    let dir = Temp::new();
    let (w, _) = fixture(&dir, 240, 220, false);
    w.with_session(|s| {
        for tool in [
            Tool::Arrow,
            Tool::Box,
            Tool::Text,
            Tool::Blur,
            Tool::Crop,
            Tool::Select,
        ] {
            let e = s.view.editor.as_mut().unwrap();
            e.choose(tool);
            assert_eq!(e.selected, None);
            s.key(VK_DELETE, true)?;
            assert!(s.actions.command.is_none(), "{tool:?}");
        }
        s.view.large = None;
        s.view.bind();
        s.key(VK_DELETE, true)?;
        assert!(s.actions.command.is_none());
        Ok(())
    })
    .unwrap();
}

#[test]
fn selected_ctrl_delete() {
    let dir = Temp::new();
    let (w, _) = fixture(&dir, 240, 220, false);
    draw(&w, 2, 0);
    until(&w, |s| s.view.saves.pending.is_empty());
    w.with_session(|s| {
        assert!(s.view.editor.as_ref().unwrap().selected.is_some());
        s.key(VK_DELETE, true)?;
        assert!(s.actions.command.is_none());
        assert_eq!(s.view.editor.as_ref().unwrap().changes.doc.0.len(), 1);
        Ok(())
    })
    .unwrap()
}

#[test]
fn copy_path_refuses_open_text_draft_with_finish_edit_notice() {
    let dir = Temp::new();
    let (w, key) = fixture(&dir, 300, 200, true);
    w.with_session(|s| {
        let mut ed = Editor::new(key, Doc::default());
        ed.draft = Some(editor::Mark {
            tool: Tool::Text,
            a: (40, 40),
            b: (120, 64),
            style: editor::Style::default_for(key),
            text: "unsaved text".into(),
        });
        s.view.editor = Some(ed);
        s.action(crate::library::Action::CopyPath)?;
        assert!(
            s.actions.command.is_none(),
            "CopyPath must not spawn a command while a text draft is open"
        );
        assert_eq!(s.view.notice.map(|n| n.0), Some("Finish the edit first"));
        Ok(())
    })
    .unwrap();
}

#[test]
fn close_during_copy_path_wait_completes_after_result() {
    for msg in [
        "Path copied",
        "Copy path failed",
        "History off · no saved file",
        "File not found",
        "Edits still saving · try again",
        "Unreadable edits · path not copied",
    ] {
        assert!(
            completes_stored_close(msg),
            "copy-path end message must complete stored close: {msg}"
        );
    }

    let dir = Temp::new();
    let (w, _) = fixture(&dir, 240, 220, false);
    let (tx, rx) = std::sync::mpsc::channel();
    w.with_session(|s| {
        s.actions.response = Some(rx);
        Ok(())
    })
    .unwrap();
    unsafe {
        SendMessageW(w.hwnd, WM_CLOSE, None, None);
    }
    assert!(
        !w.closing.get(),
        "close must defer while copy-path action is in flight"
    );
    assert!(w.close_after_action.get());
    tx.send("Path copied").unwrap();
    w.service(DONE).unwrap();
    until(&w, |_| w.closing.get());
}

#[test]
#[ignore = "real Session::persist UI-thread timing measurement run on demand in release mode"]
fn measure_session_persist_ui_thread() {
    use screenz_core::summarize;
    use std::time::Instant;

    let dir = Temp::new();
    let (w, key) = fixture(&dir, 1920, 1080, false);

    // Measure 20 real Session::persist() calls on the UI thread:
    // - baseline ("before"): shared.stopping = true so no background edit/flat workers spawn;
    // - active ("after"): normal path spawning background save + flat workers off the UI thread.
    let run_20 = |enable_workers: bool| -> Vec<f64> {
        let mut samples = Vec::with_capacity(20);
        for i in 0..23i32 {
            let elapsed_ms = w
                .with_session(|s| {
                    s.shared
                        .stopping
                        .store(!enable_workers, std::sync::atomic::Ordering::Release);
                    let mut ed = Editor::new(key, Doc::default());
                    ed.changes.doc = Doc(vec![editor::Mark::new(
                        Tool::Blur,
                        (20 + i * 4, 20),
                        (220 + i * 4, 180),
                        editor::Style::default_for(key),
                    )]);
                    s.view.editor = Some(ed);
                    let t0 = Instant::now();
                    s.persist()?;
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    Ok(ms)
                })
                .unwrap();
            if enable_workers {
                until(&w, |s| s.view.saves.pending.is_empty());
            } else {
                w.with_session(|s| {
                    s.view.saves.pending.clear();
                    Ok(())
                })
                .unwrap();
            }
            if i >= 3 {
                samples.push(elapsed_ms);
            }
        }
        w.with_session(|s| {
            s.shared.flat.wait_for_key(key, Duration::from_secs(5));
            Ok(())
        })
        .unwrap();
        samples
    };

    let before = run_20(false);
    let after = run_20(true);
    let sb = summarize(&before).unwrap();
    let sa = summarize(&after).unwrap();
    println!(
        "SESSION_PERSIST_MEASURE before_median_ms={:.4} before_p95_ms={:.4} after_median_ms={:.4} after_p95_ms={:.4}",
        sb.median, sb.p95, sa.median, sa.p95
    );
}
